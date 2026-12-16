//! Connection profiles, persistence, endpoint validation, and local host discovery.

use std::collections::HashSet;
use std::io::Write;
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

const SCHEMA_VERSION: u32 = 1;
const MAX_DISCOVERED_CONTEXTS: usize = 64;
const MAX_CONTEXT_META_BYTES: u64 = 64 * 1024;
const MAX_SSH_CONFIG_BYTES: u64 = 256 * 1024;
const MAX_SSH_HOSTS: usize = 64;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionSource {
    Default,
    #[default]
    Saved,
    DockerContext,
    SshConfig,
    Fake,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionProfile {
    pub id: String,
    pub name: String,
    pub host: String,
    #[serde(default)]
    pub source: ConnectionSource,
    #[serde(default)]
    pub production: bool,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stacks_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ConnectionTestResult {
    Ok {
        server: String,
        version: String,
        latency_ms: u64,
    },
    Err {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hint: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedConnections {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_id: Option<String>,
    #[serde(default)]
    pub connections: Vec<ConnectionProfile>,
}

impl Default for SavedConnections {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            active_id: None,
            connections: Vec::new(),
        }
    }
}

/// Platform default Docker socket / named pipe URI.
pub fn default_platform_host() -> &'static str {
    #[cfg(unix)]
    {
        "unix:///var/run/docker.sock"
    }
    #[cfg(windows)]
    {
        "npipe:////./pipe/docker_engine"
    }
}

/// OS-appropriate per-user configuration directory for Dockyard.
pub fn default_config_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("dockyard"));
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Some(
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("dockyard"),
        );
    }
    #[cfg(unix)]
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(home).join(".config").join("dockyard"));
    }
    #[cfg(windows)]
    if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(appdata).join("dockyard"));
    }
    None
}

/// Path to the persisted connections registry (`connections.json`).
pub fn default_connections_path() -> Option<PathBuf> {
    default_config_dir().map(|dir| dir.join("connections.json"))
}

/// Validates and normalizes a Docker endpoint URI without leaking embedded credentials in errors.
pub fn validate_connection_host(host: &str) -> Result<String, String> {
    let trimmed = host.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b < 0x20 || b == 0x7f)
    {
        return Err("Endpoint URI cannot be empty or contain spaces or control characters".into());
    }
    if let Some(rest) = trimmed.strip_prefix("ssh://") {
        return validate_ssh_host(trimmed, rest);
    }
    if let Some(rest) = trimmed.strip_prefix("unix://") {
        if !rest.starts_with('/') || rest.len() <= 1 {
            return Err("Unix socket URI must look like unix:///var/run/docker.sock".into());
        }
        return Ok(trimmed.to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("npipe://") {
        if rest.is_empty() {
            return Err("Named pipe URI must look like npipe:////./pipe/docker_engine".into());
        }
        return Ok(trimmed.to_owned());
    }
    for scheme in ["tcp://", "http://", "https://"] {
        if let Some(rest) = trimmed.strip_prefix(scheme) {
            if rest.is_empty() || rest.contains('@') || rest.contains('?') || rest.contains('#') {
                return Err(format!(
                    "Use {scheme}host[:port][/path] without embedded credentials or queries"
                ));
            }
            return Ok(trimmed.to_owned());
        }
    }
    Err(
        "Unsupported endpoint scheme; use unix://, npipe://, ssh://, tcp://, http:// or https://"
            .into(),
    )
}

fn validate_ssh_host(full: &str, rest: &str) -> Result<String, String> {
    if !cfg!(unix) {
        return Err("Direct Docker SSH connections require macOS or Linux".into());
    }
    const INVALID: &str = "Use ssh://[user@]host[:port] without a password, socket path or query";
    if rest.is_empty() || rest.contains('/') || rest.contains('?') || rest.contains('#') {
        return Err(INVALID.into());
    }
    let plain = |value: &str| {
        !value.starts_with('-')
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    let host_port = match rest.split_once('@') {
        Some((user, hp)) => {
            if user.is_empty() || hp.is_empty() || hp.contains('@') || !plain(user) {
                return Err(INVALID.into());
            }
            hp
        }
        None => rest,
    };
    let host = if let Some(after_bracket) = host_port.strip_prefix('[') {
        let (addr, tail) = after_bracket.split_once(']').ok_or(INVALID)?;
        if addr.parse::<Ipv6Addr>().is_err() {
            return Err(INVALID.into());
        }
        if !tail.is_empty() {
            let port_str = tail.strip_prefix(':').ok_or(INVALID)?;
            parse_valid_port(port_str, INVALID)?;
        }
        addr
    } else if let Some((hostname, port_str)) = host_port.rsplit_once(':') {
        parse_valid_port(port_str, INVALID)?;
        if hostname.is_empty() || hostname.contains(':') || !plain(hostname) {
            return Err(INVALID.into());
        }
        hostname
    } else {
        if host_port.is_empty() || !plain(host_port) {
            return Err(INVALID.into());
        }
        host_port
    };
    if host.is_empty() {
        return Err(INVALID.into());
    }
    Ok(full.to_owned())
}

fn parse_valid_port(port_str: &str, err_msg: &str) -> Result<u16, String> {
    if port_str.is_empty() || port_str.starts_with('0') {
        return Err(err_msg.into());
    }
    let port: u16 = port_str.parse().map_err(|_| err_msg)?;
    if port == 0 || port.to_string() != port_str {
        return Err(err_msg.into());
    }
    Ok(port)
}

impl SavedConnections {
    /// Load saved connections from `path`. Missing files return an empty default registry.
    pub fn load_from(path: &Path) -> Result<Self, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(format!("reading {}: {err}", path.display())),
        };
        let mut parsed: Self = serde_json::from_str(&text)
            .map_err(|err| format!("parsing {}: {err}", path.display()))?;
        parsed.version = SCHEMA_VERSION;
        let mut kept = Vec::with_capacity(parsed.connections.len());
        for mut profile in parsed.connections {
            let Ok(host) = validate_connection_host(&profile.host) else {
                continue;
            };
            let id = profile.id.trim().to_owned();
            let name = profile.name.trim().to_owned();
            if id.is_empty() || name.is_empty() {
                continue;
            }
            profile.id = id;
            profile.name = name;
            profile.host = host;
            profile.source = ConnectionSource::Saved;
            profile.stacks_root = profile
                .stacks_root
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            kept.push(profile);
        }
        parsed.connections = kept;
        Ok(parsed)
    }

    /// Atomically persist saved connections to `path`, validating hosts before writing.
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let mut normalized = Self {
            version: SCHEMA_VERSION,
            active_id: self.active_id.clone(),
            connections: Vec::with_capacity(self.connections.len()),
        };
        for profile in &self.connections {
            let host = validate_connection_host(&profile.host)?;
            let id = profile.id.trim();
            let name = profile.name.trim();
            if id.is_empty() || name.is_empty() {
                return Err("Connection profile id and name cannot be empty".into());
            }
            normalized.connections.push(ConnectionProfile {
                id: id.to_owned(),
                name: name.to_owned(),
                host,
                source: ConnectionSource::Saved,
                production: profile.production,
                read_only: profile.read_only,
                stacks_root: profile
                    .stacks_root
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            });
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("creating {}: {err}", parent.display()))?;
        let json = serde_json::to_string_pretty(&normalized)
            .map_err(|err| format!("serializing connections: {err}"))?;
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".connections.json.tmp.{}.{seq}", std::process::id());
        let tmp_path = parent.join(tmp_name);
        let write_result = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.write_all(b"\n")?;
            file.flush()?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("writing {}: {err}", tmp_path.display()));
        }
        if let Err(err) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("replacing {}: {err}", path.display()));
        }
        Ok(())
    }
}

/// Extract concrete SSH host aliases from an OpenSSH config file.
pub fn parse_ssh_config_hosts(contents: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw_line in contents.lines() {
        let no_comment = raw_line.split('#').next().unwrap_or("").trim();
        if no_comment.is_empty() {
            continue;
        }
        let mut parts = no_comment.split_whitespace();
        let Some(keyword) = parts.next() else {
            continue;
        };
        let (keyword_only, attached) = if let Some((k, v)) = keyword.split_once('=') {
            (k, Some(v))
        } else {
            (keyword, None)
        };
        if !keyword_only.eq_ignore_ascii_case("Host") {
            continue;
        }
        let iter = attached.into_iter().chain(parts);
        for token in iter {
            let token = token.trim_matches('"');
            if token.is_empty()
                || token.contains('*')
                || token.contains('?')
                || token.contains('!')
                || token.starts_with('-')
            {
                continue;
            }
            if validate_connection_host(&format!("ssh://{token}")).is_ok()
                && seen.insert(token.to_owned())
            {
                out.push(token.to_owned());
                if out.len() >= MAX_SSH_HOSTS {
                    return out;
                }
            }
        }
    }
    out
}

/// Extract `(context_name, validated_docker_host)` from a Docker CLI context `meta.json`.
pub fn parse_docker_context_meta(json: &str) -> Option<(String, String)> {
    let val: serde_json::Value = serde_json::from_str(json).ok()?;
    let name = val.get("Name")?.as_str()?.trim();
    if name.is_empty() {
        return None;
    }
    let host = val.get("Endpoints")?.get("docker")?.get("Host")?.as_str()?;
    let validated = validate_connection_host(host).ok()?;
    Some((name.to_owned(), validated))
}

/// Discover Docker CLI contexts from `docker_dir` (`contexts/meta/*/meta.json` and `config.json`).
pub fn discover_docker_contexts_in(docker_dir: &Path) -> (Vec<ConnectionProfile>, Option<String>) {
    let current = std::fs::read_to_string(docker_dir.join("config.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| {
            v.get("currentContext")?
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
    let meta_root = docker_dir.join("contexts").join("meta");
    let Ok(entries) = std::fs::read_dir(meta_root) else {
        return (Vec::new(), current);
    };
    let default_host = default_platform_host();
    let mut profiles = Vec::new();
    for entry in entries.flatten().take(MAX_DISCOVERED_CONTEXTS) {
        let meta_path = entry.path().join("meta.json");
        let Ok(meta) = std::fs::metadata(&meta_path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_CONTEXT_META_BYTES {
            continue;
        }
        let Ok(json) = std::fs::read_to_string(&meta_path) else {
            continue;
        };
        let Some((name, host)) = parse_docker_context_meta(&json) else {
            continue;
        };
        if name == "default" && host == default_host {
            continue;
        }
        profiles.push(ConnectionProfile {
            id: format!("context:{name}"),
            name,
            host,
            source: ConnectionSource::DockerContext,
            production: false,
            read_only: false,
            stacks_root: None,
        });
    }
    profiles.sort_by(|a, b| a.name.cmp(&b.name));
    (profiles, current)
}

/// Discover SSH host aliases from `ssh_config_path` (Unix only).
pub fn discover_ssh_hosts_from(ssh_config_path: &Path) -> Vec<ConnectionProfile> {
    if !cfg!(unix) {
        return Vec::new();
    }
    let Ok(meta) = std::fs::metadata(ssh_config_path) else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() > MAX_SSH_CONFIG_BYTES {
        return Vec::new();
    }
    let Ok(contents) = std::fs::read_to_string(ssh_config_path) else {
        return Vec::new();
    };
    parse_ssh_config_hosts(&contents)
        .into_iter()
        .map(|alias| ConnectionProfile {
            id: format!("ssh:{alias}"),
            name: alias.clone(),
            host: format!("ssh://{alias}"),
            source: ConnectionSource::SshConfig,
            production: false,
            read_only: false,
            stacks_root: None,
        })
        .collect()
}

/// Discover Docker CLI contexts and SSH config hosts from the user's standard directories.
pub fn discover_all() -> (Vec<ConnectionProfile>, Option<String>) {
    let docker_dir = std::env::var_os("DOCKER_CONFIG")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".docker"))
        });
    let (mut profiles, current_context) = docker_dir
        .as_deref()
        .map(discover_docker_contexts_in)
        .unwrap_or((Vec::new(), None));
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        profiles.extend(discover_ssh_hosts_from(
            &PathBuf::from(home).join(".ssh").join("config"),
        ));
    }
    (profiles, current_context)
}

/// Merge built-in local default, user-saved profiles, and discovered contexts/SSH hosts without duplicates.
pub fn merge_connections(
    saved: &[ConnectionProfile],
    discovered: &[ConnectionProfile],
) -> Vec<ConnectionProfile> {
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut seen_hosts = HashSet::new();

    let default_host = default_platform_host();
    let saved_overrides_local = saved
        .iter()
        .any(|p| p.id == "local" || p.host == default_host);
    if !saved_overrides_local {
        let local = ConnectionProfile {
            id: "local".into(),
            name: "Local Docker".into(),
            host: default_host.into(),
            source: ConnectionSource::Default,
            production: false,
            read_only: false,
            stacks_root: None,
        };
        seen_ids.insert(local.id.clone());
        seen_hosts.insert(local.host.clone());
        out.push(local);
    }

    for profile in saved {
        if seen_ids.insert(profile.id.clone()) {
            seen_hosts.insert(profile.host.clone());
            out.push(profile.clone());
        }
    }

    for source_filter in [ConnectionSource::DockerContext, ConnectionSource::SshConfig] {
        for profile in discovered {
            if profile.source != source_filter {
                continue;
            }
            if !seen_ids.contains(&profile.id) && !seen_hosts.contains(&profile.host) {
                seen_ids.insert(profile.id.clone());
                seen_hosts.insert(profile.host.clone());
                out.push(profile.clone());
            }
        }
    }

    out
}

/// Generate a unique `"saved:<slug>"` id derived from `name`.
pub fn slugify_connection_id(name: &str, existing: &[String]) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        slug = "host".into();
    }
    let base = format!("saved:{slug}");
    if !existing.iter().any(|id| id == &base) {
        return base;
    }
    for suffix in 2..=9999 {
        let candidate = format!("{base}-{suffix}");
        if !existing.iter().any(|id| id == &candidate) {
            return candidate;
        }
    }
    format!("{base}-new")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "dockyard-conn-test-{label}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validates_endpoints_and_rejects_credentials() {
        assert_eq!(
            validate_connection_host("  unix:///var/run/docker.sock ").unwrap(),
            "unix:///var/run/docker.sock"
        );
        assert_eq!(
            validate_connection_host("tcp://127.0.0.1:2375").unwrap(),
            "tcp://127.0.0.1:2375"
        );
        assert_eq!(
            validate_connection_host("npipe:////./pipe/docker_engine").unwrap(),
            "npipe:////./pipe/docker_engine"
        );
        if cfg!(unix) {
            assert_eq!(
                validate_connection_host("ssh://dev@rocky:2222").unwrap(),
                "ssh://dev@rocky:2222"
            );
            assert_eq!(
                validate_connection_host("ssh://[::1]:22").unwrap(),
                "ssh://[::1]:22"
            );
        }

        for bad in [
            "",
            "   ",
            "ftp://example.com",
            "unix://",
            "unix://relative.sock",
            "tcp://user:secret@host:2375",
            "http://secret@host:2375",
            "tcp://host:2375?foo=bar",
            "ssh://user:secret@rocky",
            "ssh://rocky/var/run/docker.sock",
            "ssh://rocky?a=b",
            "ssh://rocky#frag",
            "ssh://-bad",
            "ssh://rocky:0",
            "ssh://rocky:65536",
        ] {
            let err = validate_connection_host(bad).unwrap_err();
            assert!(
                !err.contains("secret"),
                "error leaked secret for {bad}: {err}"
            );
        }
    }

    #[test]
    fn atomic_save_and_load_roundtrip() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("nested").join("connections.json");
        let saved = SavedConnections {
            version: 1,
            active_id: Some("saved:rocky".into()),
            connections: vec![ConnectionProfile {
                id: "saved:rocky".into(),
                name: "Rocky Server".into(),
                host: if cfg!(unix) {
                    "ssh://rocky".into()
                } else {
                    "tcp://127.0.0.1:2375".into()
                },
                source: ConnectionSource::Saved,
                production: true,
                read_only: false,
                stacks_root: Some(" /app/data/stacks ".into()),
            }],
        };
        saved.save_to(&path).unwrap();
        let loaded = SavedConnections::load_from(&path).unwrap();
        assert_eq!(loaded.active_id.as_deref(), Some("saved:rocky"));
        assert_eq!(loaded.connections.len(), 1);
        assert_eq!(
            loaded.connections[0].stacks_root.as_deref(),
            Some("/app/data/stacks")
        );
        assert!(loaded.connections[0].production);

        // Missing file loads empty default without error.
        let missing = SavedConnections::load_from(&dir.join("missing.json")).unwrap();
        assert_eq!(missing, SavedConnections::default());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_ssh_config_hosts_ignoring_wildcards_comments_and_duplicates() {
        let cfg = r#"
            # Global defaults
            Host *
                ServerAliveInterval 60

            Host rocky staging-1 *.internal !bastion -bad
                User ops

            Host=prod-eu rocky # inline comment
                Port 2222
        "#;
        assert_eq!(
            parse_ssh_config_hosts(cfg),
            vec!["rocky", "staging-1", "prod-eu"]
        );
    }

    #[test]
    fn discovers_docker_contexts_and_skips_default_socket() {
        let dir = temp_dir("contexts");
        std::fs::write(dir.join("config.json"), r#"{"currentContext": "lab"}"#).unwrap();
        let c1 = dir.join("contexts/meta/aaa");
        let c2 = dir.join("contexts/meta/bbb");
        std::fs::create_dir_all(&c1).unwrap();
        std::fs::create_dir_all(&c2).unwrap();
        std::fs::write(
            c1.join("meta.json"),
            format!(
                r#"{{"Name":"default","Endpoints":{{"docker":{{"Host":"{}"}}}}}}"#,
                default_platform_host()
            ),
        )
        .unwrap();
        std::fs::write(
            c2.join("meta.json"),
            r#"{"Name":"lab","Endpoints":{"docker":{"Host":"tcp://10.0.0.5:2375"}}}"#,
        )
        .unwrap();

        let (contexts, current) = discover_docker_contexts_in(&dir);
        assert_eq!(current.as_deref(), Some("lab"));
        assert_eq!(contexts.len(), 1);
        assert_eq!(contexts[0].id, "context:lab");
        assert_eq!(contexts[0].host, "tcp://10.0.0.5:2375");
        assert_eq!(contexts[0].source, ConnectionSource::DockerContext);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_connections_deduplicates_by_priority() {
        let saved = vec![ConnectionProfile {
            id: "saved:rocky".into(),
            name: "Rocky Prod".into(),
            host: "ssh://rocky".into(),
            source: ConnectionSource::Saved,
            production: true,
            read_only: false,
            stacks_root: None,
        }];
        let discovered = vec![
            ConnectionProfile {
                id: "ssh:rocky".into(),
                name: "rocky".into(),
                host: "ssh://rocky".into(),
                source: ConnectionSource::SshConfig,
                production: false,
                read_only: false,
                stacks_root: None,
            },
            ConnectionProfile {
                id: "context:staging".into(),
                name: "staging".into(),
                host: "tcp://10.0.0.9:2375".into(),
                source: ConnectionSource::DockerContext,
                production: false,
                read_only: false,
                stacks_root: None,
            },
            ConnectionProfile {
                id: "ssh:dev".into(),
                name: "dev".into(),
                host: "ssh://dev".into(),
                source: ConnectionSource::SshConfig,
                production: false,
                read_only: false,
                stacks_root: None,
            },
        ];
        let merged = merge_connections(&saved, &discovered);
        let ids: Vec<&str> = merged.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["local", "saved:rocky", "context:staging", "ssh:dev"]
        );
    }

    #[test]
    fn slugifies_unique_connection_ids() {
        let existing = vec!["saved:my-host".into(), "saved:my-host-2".into()];
        assert_eq!(
            slugify_connection_id("My Host!", &existing),
            "saved:my-host-3"
        );
        assert_eq!(slugify_connection_id("---", &[]), "saved:host");
    }
}
