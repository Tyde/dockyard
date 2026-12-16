//! Pure diagnostic helpers for Compose service definitions.

use crate::drift::{comparable, is_running, unquote};
use dockyard_core::ResourceSnapshot;

/// Classification for unpinned image references in Compose files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnpinnedTag {
    ImplicitLatest,
    ExplicitLatest,
}

/// Inspect an image reference scalar and report whether it omits a tag or uses `:latest`.
///
/// Digest-pinned (`@sha256:...`), interpolated (`${VAR}`), and empty references return `None`.
pub fn unpinned_image_tag(raw: &str) -> Option<(UnpinnedTag, String)> {
    let v = unquote(raw).trim();
    if !comparable(v) || v.contains('@') || v.starts_with("sha256:") {
        return None;
    }
    let last = v.rsplit('/').next().unwrap_or(v);
    match last.rsplit_once(':') {
        None => Some((UnpinnedTag::ImplicitLatest, v.to_owned())),
        Some((_, tag)) if tag.eq_ignore_ascii_case("latest") => {
            Some((UnpinnedTag::ExplicitLatest, v.to_owned()))
        }
        Some(_) => None,
    }
}

/// A parsed host-port binding from Compose short syntax or a live container snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostPortBinding {
    /// Specific bind IP, or `None` for wildcard (`0.0.0.0`, `::`, or omitted).
    pub ip: Option<String>,
    pub start: u16,
    pub end: u16,
    pub proto: String,
}

impl HostPortBinding {
    /// True when both bindings share a protocol, overlap in host port range, and
    /// share an IP (or at least one binds all interfaces).
    pub fn conflicts_with(&self, other: &Self) -> bool {
        if self.proto != other.proto {
            return false;
        }
        if self.start > other.end || other.start > self.end {
            return false;
        }
        match (&self.ip, &other.ip) {
            (None, _) | (_, None) => true,
            (Some(a), Some(b)) => a == b,
        }
    }

    /// Format as `8080/tcp` or `8000-8005/tcp`.
    pub fn display_port(&self) -> String {
        if self.start == self.end {
            format!("{}/{}", self.start, self.proto)
        } else {
            format!("{}-{}/{}", self.start, self.end, self.proto)
        }
    }
}

/// Parse a Compose short-syntax `ports:` entry into its host-port binding.
///
/// Returns `None` for container-only / ephemeral ports, interpolated scalars, or
/// unparsable syntax.
pub fn parse_host_port_binding(raw: &str) -> Option<HostPortBinding> {
    let entry = unquote(raw).trim();
    if !comparable(entry) {
        return None;
    }
    let (spec, proto) = match entry.rsplit_once('/') {
        Some((spec, proto)) => {
            let proto = proto.trim().to_ascii_lowercase();
            if proto.is_empty() {
                return None;
            }
            (spec, proto)
        }
        None => (entry, "tcp".to_owned()),
    };
    let (ip, host, container) = if let Some(rest) = spec.strip_prefix('[') {
        let (ip, after) = rest.split_once("]:")?;
        let parts: Vec<&str> = after.split(':').collect();
        match parts.as_slice() {
            [host, container] => (normalize_bind_ip(ip), *host, *container),
            _ => return None,
        }
    } else {
        let parts: Vec<&str> = spec.split(':').collect();
        match parts.as_slice() {
            [_container] => return None,
            [host, container] => (None, *host, *container),
            [ip, host, container] => (normalize_bind_ip(ip), *host, *container),
            _ => return None,
        }
    };
    if host.is_empty() {
        return None;
    }
    let (start, end) = parse_port_bounds(host)?;
    let (c_start, c_end) = parse_port_bounds(container)?;
    if end - start != c_end - c_start {
        return None;
    }
    Some(HostPortBinding {
        ip,
        start,
        end,
        proto,
    })
}

/// Published host-port bindings currently held by a running container snapshot.
pub fn live_container_bindings(container: &ResourceSnapshot) -> Vec<HostPortBinding> {
    if !is_running(container) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for entry in container.detail["ports"].as_array().into_iter().flatten() {
        let Some(port) = entry["host_port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p > 0)
        else {
            continue;
        };
        let ip = entry["host"].as_str().and_then(normalize_bind_ip);
        let proto = entry["proto"]
            .as_str()
            .unwrap_or("tcp")
            .trim()
            .to_ascii_lowercase();
        if proto.is_empty() {
            continue;
        }
        out.push(HostPortBinding {
            ip,
            start: port,
            end: port,
            proto,
        });
    }
    out
}

/// True when a `restart:` scalar keeps the service continuously running (`always` or `unless-stopped`).
pub fn is_always_on_restart(raw: &str) -> bool {
    matches!(unquote(raw).trim(), "always" | "unless-stopped")
}

fn normalize_bind_ip(ip: &str) -> Option<String> {
    let ip = ip.trim().trim_start_matches('[').trim_end_matches(']');
    if ip.is_empty() || ip == "0.0.0.0" || ip == "::" {
        None
    } else {
        Some(ip.to_ascii_lowercase())
    }
}

fn parse_port_bounds(value: &str) -> Option<(u16, u16)> {
    match value.trim().split_once('-') {
        Some((a, b)) => {
            let start = a.parse::<u16>().ok().filter(|&p| p > 0)?;
            let end = b.parse::<u16>().ok().filter(|&p| p > 0)?;
            (start <= end).then_some((start, end))
        }
        None => {
            let port = value.trim().parse::<u16>().ok().filter(|&p| p > 0)?;
            Some((port, port))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{BackendId, Health, ResourceId, ResourceKind};
    use serde_json::json;

    #[test]
    fn detects_implicit_and_explicit_latest_image_tags() {
        assert_eq!(
            unpinned_image_tag("nginx"),
            Some((UnpinnedTag::ImplicitLatest, "nginx".to_owned()))
        );
        assert_eq!(
            unpinned_image_tag("\"nginx:latest\""),
            Some((UnpinnedTag::ExplicitLatest, "nginx:latest".to_owned()))
        );
        assert_eq!(
            unpinned_image_tag("registry.local:5000/org/app"),
            Some((
                UnpinnedTag::ImplicitLatest,
                "registry.local:5000/org/app".to_owned()
            ))
        );
        assert_eq!(
            unpinned_image_tag("registry.local:5000/org/app:LATEST"),
            Some((
                UnpinnedTag::ExplicitLatest,
                "registry.local:5000/org/app:LATEST".to_owned()
            ))
        );
        assert_eq!(unpinned_image_tag("registry.local:5000/org/app:1.2"), None);
        assert_eq!(unpinned_image_tag("'redis:7.4'"), None);
        assert_eq!(unpinned_image_tag("nginx@sha256:abcdef"), None);
        assert_eq!(unpinned_image_tag("${IMG}"), None);
        assert_eq!(unpinned_image_tag(""), None);
    }

    #[test]
    fn parses_host_port_bindings_and_checks_conflicts() {
        let wild = parse_host_port_binding("8080:80").unwrap();
        let lo1 = parse_host_port_binding("127.0.0.1:8080:80").unwrap();
        let lo2 = parse_host_port_binding("127.0.0.2:8080:80").unwrap();
        let v6_lo = parse_host_port_binding("[::1]:8080:80").unwrap();
        let v6_wild = parse_host_port_binding("[::]:8080:80").unwrap();
        let udp = parse_host_port_binding("8080:80/udp").unwrap();
        let range = parse_host_port_binding("8075-8085:80-90").unwrap();

        assert_eq!(wild.ip, None);
        assert_eq!(v6_wild.ip, None);
        assert_eq!(v6_lo.ip.as_deref(), Some("::1"));
        assert_eq!(wild.display_port(), "8080/tcp");
        assert_eq!(range.display_port(), "8075-8085/tcp");

        assert!(wild.conflicts_with(&lo1));
        assert!(lo1.conflicts_with(&wild));
        assert!(v6_wild.conflicts_with(&lo2));
        assert!(lo1.conflicts_with(&lo1));
        assert!(!lo1.conflicts_with(&lo2));
        assert!(!lo1.conflicts_with(&v6_lo));
        assert!(!wild.conflicts_with(&udp));
        assert!(range.conflicts_with(&lo1));

        // Ephemeral and interpolated entries yield None.
        assert_eq!(parse_host_port_binding("8080"), None);
        assert_eq!(parse_host_port_binding(":8080"), None);
        assert_eq!(parse_host_port_binding("127.0.0.1::80"), None);
        assert_eq!(parse_host_port_binding("[::1]::80"), None);
        assert_eq!(parse_host_port_binding("${PORT}:80"), None);
        assert_eq!(parse_host_port_binding("0:80"), None);
    }

    #[test]
    fn extracts_live_bindings_only_for_running_containers() {
        let backend = BackendId("docker:test".into());
        let running = ResourceSnapshot {
            id: ResourceId::new(&backend, ResourceKind::Container, "api"),
            parent: None,
            name: "api-1".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: json!({
                "running": true,
                "ports": [
                    {"host": "0.0.0.0", "host_port": 8080, "container_port": 8080, "proto": "tcp"},
                    {"host": "127.0.0.1", "host_port": 9090, "container_port": 9090, "proto": "UDP"},
                    {"host": null, "host_port": null, "container_port": 5432, "proto": "tcp"}
                ]
            }),
        };
        let bindings = live_container_bindings(&running);
        assert_eq!(bindings.len(), 2);
        assert_eq!(bindings[0].ip, None);
        assert_eq!(bindings[0].start, 8080);
        assert_eq!(bindings[1].ip.as_deref(), Some("127.0.0.1"));
        assert_eq!(bindings[1].proto, "udp");

        let mut stopped = running;
        stopped.health = Health::Exited {
            code: 0,
            oom: false,
        };
        stopped.detail["running"] = json!(false);
        assert!(live_container_bindings(&stopped).is_empty());
    }

    #[test]
    fn detects_always_on_restart_policies() {
        assert!(is_always_on_restart("always"));
        assert!(is_always_on_restart("'unless-stopped'"));
        assert!(!is_always_on_restart("on-failure"));
        assert!(!is_always_on_restart("no"));
    }
}
