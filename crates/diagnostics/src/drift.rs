//! Compare a Compose service definition with the containers that are running it.
//!
//! The comparison covers fields that Docker reports back without guessing:
//! `image`, `mem_limit`, `restart` and short-syntax `ports`. Values that use
//! interpolation (`$VAR`, `${VAR}`) are skipped because Compose resolves them.

use dockyard_core::{Health, ResourceSnapshot};
use std::collections::BTreeSet;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;

/// The raw scalar values of one service in a Compose file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceSpec {
    pub image: Option<String>,
    pub mem_limit: Option<String>,
    pub restart: Option<String>,
    /// Short-syntax `ports` entries, or `None` when the key is absent or not comparable.
    pub ports: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DriftField {
    Image,
    MemLimit,
    Restart,
    Ports,
}

impl DriftField {
    pub fn key(self) -> &'static str {
        match self {
            DriftField::Image => "image",
            DriftField::MemLimit => "mem_limit",
            DriftField::Restart => "restart",
            DriftField::Ports => "ports",
        }
    }
}

/// A file value that the running containers do not use yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drift {
    pub field: DriftField,
    /// The value as written in the file, for display.
    pub file: String,
    /// The value of the first differing container, for display.
    pub live: String,
    /// A scalar that restores the running value in the file, when one exists.
    pub revert: Option<String>,
    /// Containers that differ, out of `total`.
    pub differing: usize,
    pub total: usize,
}

impl Drift {
    /// One sentence for editor diagnostics and inspector cards.
    pub fn message(&self) -> String {
        let key = self.field.key();
        let subject = if self.total > 1 {
            format!("{} of {} deployed containers", self.differing, self.total)
        } else {
            "the deployed container".to_owned()
        };
        let verb = match self.field {
            DriftField::Image | DriftField::Restart => "uses",
            DriftField::MemLimit => "has",
            DriftField::Ports => "publishes",
        };
        let verb = if self.total > 1 {
            match verb {
                "uses" => "use",
                "has" => "have",
                _ => "publish",
            }
        } else {
            verb
        };
        let be = if self.field == DriftField::Ports {
            "are"
        } else {
            "is"
        };
        format!(
            "{key} {} {be} not applied; {subject} {verb} {}.",
            self.file, self.live
        )
    }
}

/// Compare a service definition with its containers. Returns nothing for an
/// empty container list or for fields that cannot be compared.
pub fn service_drift(spec: &ServiceSpec, containers: &[ResourceSnapshot]) -> Vec<Drift> {
    if containers.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some(file) = spec.image.as_deref().map(unquote).filter(|v| comparable(v)) {
        let want = normalize_image(file);
        out.extend(compare(
            DriftField::Image,
            file,
            containers,
            |c| c.detail["image"].as_str().map(str::to_owned),
            |live| normalize_image(live) == want,
            |live| live.to_owned(),
            |live| Some(live.to_owned()),
        ));
    }
    if let Some(file) = spec
        .mem_limit
        .as_deref()
        .map(unquote)
        .filter(|v| comparable(v))
        && let Some(want) = crate::memory_limit_bytes(file)
    {
        out.extend(compare(
            DriftField::MemLimit,
            file,
            containers,
            |c| {
                Some(
                    c.detail["mem_limit_bytes"]
                        .as_u64()
                        .filter(|v| *v > 0)
                        .map_or_else(String::new, |v| v.to_string()),
                )
            },
            |live| live.parse::<u64>().ok() == Some(want),
            |live| {
                live.parse::<u64>()
                    .map_or_else(|_| "no limit".to_owned(), human_bytes)
            },
            |live| live.parse::<u64>().ok().map(compose_bytes),
        ));
    }
    if let Some(file) = spec
        .restart
        .as_deref()
        .map(unquote)
        .filter(|v| comparable(v))
        && let Some(want) = parse_restart(file)
    {
        out.extend(compare(
            DriftField::Restart,
            file,
            containers,
            |c| {
                let name = c.detail["restart"].as_str().unwrap_or_default();
                let name = if name.is_empty() { "no" } else { name };
                let retries = c.detail["restart_max_retries"].as_u64().unwrap_or(0);
                Some(if name == "on-failure" && retries > 0 {
                    format!("on-failure:{retries}")
                } else {
                    name.to_owned()
                })
            },
            |live| {
                parse_restart(live).is_some_and(|(name, retries)| {
                    name == want.0 && (want.1.is_none() || want.1 == retries)
                })
            },
            |live| live.to_owned(),
            |live| Some(live.to_owned()),
        ));
    }
    if let Some(entries) = &spec.ports
        && let Some(want) = parse_ports(entries)
    {
        let running: Vec<ResourceSnapshot> = containers
            .iter()
            .filter(|c| is_running(c))
            .cloned()
            .collect();
        if !running.is_empty() {
            let file = if entries.is_empty() {
                "none".to_owned()
            } else {
                entries
                    .iter()
                    .map(|e| unquote(e))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            out.extend(compare(
                DriftField::Ports,
                &file,
                &running,
                |c| Some(live_ports(c).join(", ")),
                |live| ports_match(&want, live),
                |live| {
                    if live.is_empty() {
                        "no ports".to_owned()
                    } else {
                        live.to_owned()
                    }
                },
                |_| None,
            ));
        }
    }
    out
}

pub(crate) fn is_running(c: &ResourceSnapshot) -> bool {
    c.detail["running"].as_bool().unwrap_or(matches!(
        c.health,
        Health::Running | Health::Healthy | Health::Starting | Health::Degraded { .. }
    ))
}

fn compare(
    field: DriftField,
    file: &str,
    containers: &[ResourceSnapshot],
    live_of: impl Fn(&ResourceSnapshot) -> Option<String>,
    matches: impl Fn(&str) -> bool,
    display: impl Fn(&str) -> String,
    revert: impl Fn(&str) -> Option<String>,
) -> Option<Drift> {
    let values: Vec<String> = containers.iter().filter_map(&live_of).collect();
    let differing: Vec<&String> = values.iter().filter(|v| !matches(v)).collect();
    let first = differing.first()?;
    Some(Drift {
        field,
        file: file.to_owned(),
        live: display(first),
        revert: revert(first),
        differing: differing.len(),
        total: values.len(),
    })
}

pub(crate) fn unquote(value: &str) -> &str {
    let v = value.trim();
    if v.len() >= 2
        && let (Some(first), Some(last)) = (v.chars().next(), v.chars().last())
        && (first == '\'' || first == '"')
        && first == last
    {
        return &v[1..v.len() - 1];
    }
    v
}

pub(crate) fn comparable(value: &str) -> bool {
    !value.is_empty() && !value.contains('$')
}

/// `redis` → `redis:latest`, `docker.io/library/redis:7` → `redis:7`.
pub(crate) fn normalize_image(image: &str) -> String {
    let mut image = image.trim();
    for prefix in [
        "docker.io/library/",
        "index.docker.io/library/",
        "docker.io/",
        "index.docker.io/",
        "library/",
    ] {
        if let Some(rest) = image.strip_prefix(prefix) {
            image = rest;
            break;
        }
    }
    let last = image.rsplit('/').next().unwrap_or(image);
    if image.contains('@') || last.contains(':') {
        image.to_owned()
    } else {
        format!("{image}:latest")
    }
}

fn parse_restart(value: &str) -> Option<(String, Option<u64>)> {
    let value = value.trim();
    let (name, retries) = match value.split_once(':') {
        Some((name, n)) => (name, Some(n.trim().parse::<u64>().ok()?)),
        None => (value, None),
    };
    let name = match name.trim() {
        "" | "no" | "\"no\"" => "no",
        "always" => "always",
        "unless-stopped" => "unless-stopped",
        "on-failure" => "on-failure",
        _ => return None,
    };
    Some((name.to_owned(), retries.filter(|n| *n > 0)))
}

fn human_bytes(bytes: u64) -> String {
    if bytes >= GIB && bytes.is_multiple_of(GIB) {
        format!("{} GiB", bytes / GIB)
    } else if bytes >= MIB {
        let mib = bytes as f64 / MIB as f64;
        if bytes.is_multiple_of(MIB) {
            format!("{mib:.0} MiB")
        } else {
            format!("{mib:.1} MiB")
        }
    } else {
        format!("{bytes} B")
    }
}

fn compose_bytes(bytes: u64) -> String {
    if bytes.is_multiple_of(GIB) {
        format!("{}g", bytes / GIB)
    } else if bytes.is_multiple_of(MIB) {
        format!("{}m", bytes / MIB)
    } else if bytes.is_multiple_of(KIB) {
        format!("{}k", bytes / KIB)
    } else {
        format!("{bytes}b")
    }
}

/// A published port: host port (`None` for an ephemeral one), container port and protocol.
type Port = (Option<u16>, u16, String);

/// Parse short-syntax entries. Returns `None` for anything not comparable.
fn parse_ports(entries: &[String]) -> Option<Vec<Port>> {
    let mut out = Vec::new();
    for entry in entries {
        let entry = unquote(entry);
        if !comparable(entry) {
            return None;
        }
        let (spec, proto) = match entry.rsplit_once('/') {
            Some((spec, proto)) => (spec, proto.to_ascii_lowercase()),
            None => (entry, "tcp".to_owned()),
        };
        // Drop a host IP, including bracketed IPv6.
        let spec = if let Some(rest) = spec.strip_prefix('[') {
            rest.split_once("]:")?.1
        } else {
            spec
        };
        let parts: Vec<&str> = spec.split(':').collect();
        let (host, container) = match parts.as_slice() {
            [container] => ("", *container),
            [host, container] => (*host, *container),
            [_ip, host, container] => (*host, *container),
            _ => return None,
        };
        let containers = port_range(container)?;
        let hosts = if host.is_empty() {
            vec![None; containers.len()]
        } else {
            let hosts = port_range(host)?;
            if hosts.len() != containers.len() {
                return None;
            }
            hosts.into_iter().map(Some).collect()
        };
        for (host, container) in hosts.into_iter().zip(containers) {
            out.push((host, container, proto.clone()));
        }
    }
    Some(out)
}

fn port_range(value: &str) -> Option<Vec<u16>> {
    match value.split_once('-') {
        Some((a, b)) => {
            let (a, b) = (a.parse::<u16>().ok()?, b.parse::<u16>().ok()?);
            (a <= b && b - a < 1024).then(|| (a..=b).collect())
        }
        None => Some(vec![value.parse().ok()?]),
    }
}

/// Published ports of a container as sorted `host:container[/proto]` strings.
fn live_ports(container: &ResourceSnapshot) -> Vec<String> {
    let mut set = BTreeSet::new();
    for port in container.detail["ports"].as_array().into_iter().flatten() {
        let (Some(host), Some(target)) =
            (port["host_port"].as_u64(), port["container_port"].as_u64())
        else {
            continue;
        };
        let proto = port["proto"].as_str().unwrap_or("tcp").to_ascii_lowercase();
        set.insert((target, host, proto));
    }
    set.into_iter()
        .map(|(target, host, proto)| {
            if proto == "tcp" {
                format!("{host}:{target}")
            } else {
                format!("{host}:{target}/{proto}")
            }
        })
        .collect()
}

fn ports_match(want: &[Port], live: &str) -> bool {
    let live: Vec<Port> = if live.is_empty() {
        Vec::new()
    } else {
        match parse_ports(&live.split(", ").map(str::to_owned).collect::<Vec<_>>()) {
            Some(ports) => ports,
            None => return true,
        }
    };
    let mut unmatched: Vec<&Port> = live.iter().collect();
    // Fixed host ports first, so an ephemeral entry cannot claim their port.
    let mut wanted: Vec<&Port> = want.iter().collect();
    wanted.sort_by_key(|p| p.0.is_none());
    for (host, target, proto) in wanted {
        let found = unmatched
            .iter()
            .position(|(h, t, p)| t == target && p == proto && (host.is_none() || h == host));
        match found {
            Some(index) => {
                unmatched.remove(index);
            }
            None => return false,
        }
    }
    unmatched.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{BackendId, Health, ResourceId, ResourceKind};
    use serde_json::json;

    fn container(name: &str, detail: serde_json::Value) -> ResourceSnapshot {
        let backend = BackendId("docker:test".into());
        ResourceSnapshot {
            id: ResourceId::new(&backend, ResourceKind::Container, name),
            parent: None,
            name: name.into(),
            health: Health::Running,
            labels: Default::default(),
            detail,
        }
    }

    fn redis() -> ResourceSnapshot {
        container(
            "redis-1",
            json!({
                "image": "redis:7.4",
                "mem_limit_bytes": 64 * MIB,
                "restart": "unless-stopped",
                "restart_max_retries": 0,
                "ports": [
                    {"host": "0.0.0.0", "host_port": 6379, "container_port": 6379, "proto": "tcp"},
                    {"host": "::", "host_port": 6379, "container_port": 6379, "proto": "tcp"}
                ]
            }),
        )
    }

    #[test]
    fn matching_spec_has_no_drift() {
        let spec = ServiceSpec {
            image: Some("docker.io/library/redis:7.4".into()),
            mem_limit: Some("'64m'".into()),
            restart: Some("unless-stopped".into()),
            ports: Some(vec!["\"6379:6379\"".into()]),
        };
        assert_eq!(service_drift(&spec, &[redis()]), Vec::new());
        assert_eq!(service_drift(&spec, &[]), Vec::new());
        assert_eq!(normalize_image("redis"), "redis:latest");
        assert_eq!(
            normalize_image("ghcr.io/a/b@sha256:1"),
            "ghcr.io/a/b@sha256:1"
        );
        assert_eq!(
            normalize_image("localhost:5000/app"),
            "localhost:5000/app:latest"
        );
    }

    #[test]
    fn reports_each_changed_field_with_revert_values() {
        let spec = ServiceSpec {
            image: Some("redis:7.4.1".into()),
            mem_limit: Some("256m".into()),
            restart: Some("always".into()),
            ports: Some(vec!["6380:6379".into(), "127.0.0.1::9121".into()]),
        };
        let drift = service_drift(&spec, &[redis()]);
        let fields: Vec<_> = drift.iter().map(|d| d.field).collect();
        assert_eq!(
            fields,
            [
                DriftField::Image,
                DriftField::MemLimit,
                DriftField::Restart,
                DriftField::Ports
            ]
        );
        assert_eq!(
            drift[0].message(),
            "image redis:7.4.1 is not applied; the deployed container uses redis:7.4."
        );
        assert_eq!(drift[0].revert.as_deref(), Some("redis:7.4"));
        assert_eq!(
            drift[1].message(),
            "mem_limit 256m is not applied; the deployed container has 64 MiB."
        );
        assert_eq!(drift[1].revert.as_deref(), Some("64m"));
        assert_eq!(drift[2].revert.as_deref(), Some("unless-stopped"));
        assert_eq!(
            drift[3].message(),
            "ports 6380:6379, 127.0.0.1::9121 are not applied; the deployed container publishes 6379:6379."
        );
        assert_eq!(drift[3].revert, None);
    }

    #[test]
    fn replicas_count_differing_containers_and_missing_limit_has_no_revert() {
        let mut stale = redis();
        stale.detail["mem_limit_bytes"] = serde_json::Value::Null;
        let spec = ServiceSpec {
            mem_limit: Some("64m".into()),
            ..Default::default()
        };
        let drift = service_drift(&spec, &[redis(), stale]);
        assert_eq!(drift.len(), 1);
        assert_eq!(
            drift[0].message(),
            "mem_limit 64m is not applied; 1 of 2 deployed containers have no limit."
        );
        assert_eq!(drift[0].revert, None);
    }

    #[test]
    fn skips_interpolation_unknown_values_and_unparsable_ports() {
        let spec = ServiceSpec {
            image: Some("redis:${TAG}".into()),
            mem_limit: Some("lots".into()),
            restart: Some("sometimes".into()),
            ports: Some(vec!["${PORT}:6379".into()]),
        };
        assert!(service_drift(&spec, &[redis()]).is_empty());
        assert_eq!(parse_ports(&["8000-8001:80-81".into()]).unwrap().len(), 2);
        assert!(parse_ports(&["8000-8002:80-81".into()]).is_none());
        assert_eq!(
            parse_ports(&["[::1]:8080:80/udp".into()]).unwrap(),
            vec![(Some(8080), 80, "udp".to_owned())]
        );
    }

    #[test]
    fn restart_retries_and_ephemeral_ports_match() {
        let worker = container(
            "worker-1",
            json!({
                "image": "shop/worker:1",
                "restart": "on-failure",
                "restart_max_retries": 5,
                "ports": [{"host": "0.0.0.0", "host_port": 49153, "container_port": 9000, "proto": "tcp"}]
            }),
        );
        let spec = ServiceSpec {
            restart: Some("on-failure".into()),
            ports: Some(vec!["9000".into()]),
            ..Default::default()
        };
        assert!(service_drift(&spec, std::slice::from_ref(&worker)).is_empty());
        let spec = ServiceSpec {
            restart: Some("on-failure:3".into()),
            ports: Some(Vec::new()),
            ..Default::default()
        };
        let drift = service_drift(&spec, &[worker]);
        assert_eq!(drift.len(), 2);
        assert_eq!(drift[0].live, "on-failure:5");
        assert_eq!(drift[1].file, "none");
        assert_eq!(drift[1].live, "49153:9000");
    }

    #[test]
    fn stopped_container_skips_ports_drift_but_keeps_other_fields() {
        let mut stopped = container(
            "api-1",
            json!({
                "image": "shop/api:1.0",
                "mem_limit_bytes": 64 * MIB,
                "restart": "unless-stopped",
                "running": false,
                "ports": []
            }),
        );
        stopped.health = Health::Exited {
            code: 0,
            oom: false,
        };
        let spec = ServiceSpec {
            image: Some("shop/api:2.0".into()),
            mem_limit: Some("128m".into()),
            restart: Some("always".into()),
            ports: Some(vec!["8080:8080".into()]),
        };
        let drift = service_drift(&spec, &[stopped]);
        let fields: Vec<_> = drift.iter().map(|d| d.field).collect();
        assert_eq!(
            fields,
            [DriftField::Image, DriftField::MemLimit, DriftField::Restart]
        );
    }
}
