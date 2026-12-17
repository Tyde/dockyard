//! Bounded evidence drawn from the active Docker store.
use dockyard_core::{ResourceId, ResourceKind, Store};

#[derive(Clone, Debug)]
pub struct Source {
    pub target: ResourceId,
    pub label: String,
    pub detail: String,
    pub log: Option<u64>,
}

/// Collect observations for a container and, optionally, containers in its Compose project.
/// Log filtering is conservative but cannot guarantee removal of every secret.
pub fn collect(store: &Store, id: &ResourceId, related: bool, logs: bool) -> Vec<Source> {
    let Some(selected) = store
        .get(id)
        .filter(|s| s.id.kind == ResourceKind::Container)
    else {
        return vec![];
    };
    let mut ids = vec![id.clone()];
    if related && let Some(project) = selected.labels.get("com.docker.compose.project") {
        let mut siblings = store.by_kind(&id.backend, ResourceKind::Container);
        siblings.sort_by(|a, b| a.key.cmp(&b.key));
        ids.extend(
            siblings
                .into_iter()
                .filter(|other| {
                    other != id
                        && store.get(other).is_some_and(|s| {
                            s.labels.get("com.docker.compose.project") == Some(project)
                        })
                })
                .take(10),
        );
    }
    let mut out = Vec::new();
    for target in ids {
        let Some(s) = store.get(&target) else {
            continue;
        };
        let d = &s.detail;
        let value = |key: &str| {
            d.get(key)
                .filter(|v| v.is_number() || v.is_boolean())
                .map(|v| v.to_string())
                .unwrap_or_else(|| "unknown".into())
        };
        out.push(Source {target:target.clone(), label: format!("{} · container", s.name), detail:format!("Health: {:?}; exit code: {}; restarts: {}; OOM killed: {}; memory limit bytes: {}; observed peak bytes: {}", s.health, value("exit_code"), value("restart_count"), value("oom_killed"), value("mem_limit_bytes"), store.stats_peak_mem(&target).map(|v|v.to_string()).unwrap_or_else(||"unknown".into())), log:None});
        for key in [
            "image",
            "image_digest",
            "network",
            "restart",
            "health_status",
            "health_failing_streak",
            "restart_max_retries",
            "ports",
            "exposed_ports",
            "healthcheck_configured",
        ] {
            if let Some(v) = d.get(key).filter(|v| !v.is_null()) {
                let raw = v.to_string();
                out.push(Source {
                    target: target.clone(),
                    label: format!("{} · {}", s.name, key),
                    detail: redact(&raw),
                    log: None,
                });
            }
        }
        if let Some(image_id) = d.get("image_digest").and_then(|v| v.as_str()) {
            for image in store
                .by_kind(&id.backend, ResourceKind::Image)
                .into_iter()
                .filter_map(|i| store.get(&i))
                .filter(|i| i.id.key == image_id)
                .take(1)
            {
                let info = ["tag", "repo_tags", "repo_digests", "size_bytes", "created"]
                    .into_iter()
                    .filter_map(|key| {
                        image
                            .detail
                            .get(key)
                            .filter(|v| !v.is_null())
                            .map(|v| format!("{key}: {}", redact(&v.to_string())))
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                out.push(Source {
                    target: target.clone(),
                    label: format!("{} · {} · image", s.name, image.name),
                    detail: info,
                    log: None,
                });
            }
        }
        if let Some(networks) = d.get("network").and_then(|v| v.as_str()) {
            for network in store
                .by_kind(&id.backend, ResourceKind::Network)
                .into_iter()
                .filter_map(|i| store.get(&i))
                .filter(|n| networks.split(',').any(|name| name.trim() == n.name))
                .take(10)
            {
                let info = [
                    "driver",
                    "scope",
                    "internal",
                    "attachable",
                    "subnet",
                    "gateway",
                ]
                .into_iter()
                .filter_map(|key| {
                    network
                        .detail
                        .get(key)
                        .filter(|v| !v.is_null())
                        .map(|v| format!("{key}: {}", redact(&v.to_string())))
                })
                .collect::<Vec<_>>()
                .join("; ");
                out.push(Source {
                    target: target.clone(),
                    label: format!("{} · {} · network", s.name, network.name),
                    detail: info,
                    log: None,
                });
            }
        }
        for sample in store.stats(&target).into_iter().rev().take(10).rev() {
            out.push(Source {
                target: target.clone(),
                label: format!("{} · stats", s.name),
                detail: format!(
                    "{} CPU {:.1}%; memory {} bytes; limit {:?} bytes",
                    sample.at, sample.cpu_percent, sample.mem_bytes, sample.mem_limit_bytes
                ),
                log: None,
            });
        }
        for event in store.lifecycle(&target).into_iter().rev().take(10) {
            out.push(Source {
                target: target.clone(),
                label: format!("{} · lifecycle", s.name),
                detail: format!(
                    "{} {:?} exit code {:?}",
                    event.at, event.kind, event.exit_code
                ),
                log: None,
            });
        }
        if logs {
            let lines = store.logs_after(&target, 0).lines;
            for (seq, line) in lines.into_iter().rev().take(30).rev() {
                out.push(Source {
                    target: target.clone(),
                    label: format!("{} · log", s.name),
                    detail: format!("{} {}", line.at, redact(&line.text)),
                    log: Some(seq),
                });
            }
        }
    }
    out
}

/// Extract simple, allowlisted service fields without exposing arbitrary YAML values.
pub fn service_source(target: ResourceId, service: &str, yaml: &str) -> Source {
    let mut lines = vec![format!("{service}:")];
    let base_indent = yaml
        .lines()
        .next()
        .map(|line| line.len() - line.trim_start().len())
        .unwrap_or(0);
    let child_indent = yaml
        .lines()
        .skip(1)
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        .map(|line| line.len() - line.trim_start().len())
        .filter(|&n| n > base_indent)
        .min();
    let mut section = "";
    for line in yaml.lines().skip(1).take(100) {
        let indent = line.len() - line.trim_start().len();
        if child_indent.is_some_and(|child| indent > child)
            && matches!(section, "ports" | "depends_on")
        {
            let item = line.trim().trim_start_matches('-').trim();
            if !item.is_empty()
                && item.len() <= 100
                && item
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-.:'\"/ ".contains(c))
            {
                lines.push(format!("    {item}"));
            }
        }
        if Some(line.len() - line.trim_start().len()) != child_indent {
            continue;
        }
        let trimmed = line.trim();
        section = trimmed.split_once(':').map_or("", |(key, _)| key);
        if section == "healthcheck" {
            lines.push("  healthcheck: configured".into());
        }
        if matches!(section, "ports" | "depends_on")
            && let Some((_, value)) = trimmed.split_once(':')
        {
            let value = value.trim();
            if value.len() <= 200
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-.:'\"/ ,[]{}".contains(c))
            {
                lines.push(format!("  {section}: {value}"));
            }
        }
        if let Some((key, value)) = trimmed.split_once(':')
            && ["image", "mem_limit", "mem_reservation", "restart", "scale"].contains(&key)
            && !value.trim().is_empty()
            && !value.contains(['$', '\n', '\r'])
        {
            let safe = redact(value.split(" #").next().unwrap_or_default().trim());
            if !safe.starts_with("[potentially sensitive") {
                lines.push(format!("  {key}: {safe}"));
            }
        }
    }
    Source {
        target,
        label: format!("{service} · Compose"),
        detail: lines.join("\n"),
        log: None,
    }
}

pub fn selected_log(store: &Store, id: &ResourceId, seq: u64) -> Option<Source> {
    let line = store
        .logs_after(id, seq.checked_sub(1)?)
        .lines
        .into_iter()
        .find(|(n, _)| *n == seq)?
        .1;
    Some(Source {
        target: id.clone(),
        label: format!("{} · selected log", store.get(id)?.name),
        detail: format!("{} {}", line.at, redact(&line.text)),
        log: Some(seq),
    })
}

pub fn redact(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    if [
        "password",
        "passwd",
        "secret",
        "token",
        "authorization",
        "credential",
        "api_key",
        "apikey",
        "private key",
        "bearer ",
        "://",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return "[potentially sensitive log line withheld]".into();
    }
    input
        .chars()
        .filter(|c| !c.is_control() || *c == '\t')
        .take(500)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sensitive_logs_are_withheld_and_long_lines_are_bounded() {
        assert_eq!(
            redact("password=hunter2"),
            "[potentially sensitive log line withheld]"
        );
        assert_eq!(
            redact("dial tcp redis:6379: connection refused"),
            "dial tcp redis:6379: connection refused"
        );
        assert_eq!(redact(&"x".repeat(800)).len(), 500);
    }

    #[test]
    fn compose_source_omits_sensitive_and_nested_fields() {
        let target = ResourceId::new(
            &dockyard_core::BackendId("test".into()),
            ResourceKind::Container,
            "worker",
        );
        let s = service_source(
            target,
            "worker",
            "  worker:\n    image: redis:7\n    mem_limit: 64m\n    environment:\n      image: secret\n      PASSWORD: hello\n    command: echo hello\n",
        );
        assert!(s.detail.contains("image: redis:7"));
        assert!(s.detail.contains("mem_limit: 64m"));
        assert!(!s.detail.contains("secret"));
        assert!(!s.detail.contains("hello"));
    }
}
