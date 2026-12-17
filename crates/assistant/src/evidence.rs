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
}
