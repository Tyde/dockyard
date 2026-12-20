//! Events flowing from backends to the store, and the sink they are sent through.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::mpsc;

use crate::health::Health;
use crate::ids::{BackendId, CommandId, ExecSessionId, ResourceId};
use crate::security::ContainerPackageInventory;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceSnapshot {
    pub id: ResourceId,
    #[serde(default)]
    pub parent: Option<ResourceId>,
    pub name: String,
    pub health: Health,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub detail: serde_json::Value,
}

impl ResourceSnapshot {
    pub fn is_standalone_container(&self) -> bool {
        self.id.kind == crate::ResourceKind::Container
            && self.parent.is_none()
            && !self
                .labels
                .keys()
                .any(|key| Self::managed_container_label(key))
    }

    pub fn managed_container_label(key: &str) -> bool {
        key.starts_with("com.docker.compose.")
            || key.starts_with("com.docker.swarm.")
            || key == "com.docker.stack.namespace"
            || key.starts_with("io.kubernetes.")
    }

    pub fn can_edit_container(&self) -> bool {
        self.is_standalone_container()
            && self.detail["paused"] != true
            && !matches!(self.health, Health::Restarting)
            && !matches!(
                self.detail["status"].as_str(),
                Some("paused" | "dead" | "removing" | "restarting")
            )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatsSample {
    pub at: jiff::Timestamp,
    pub cpu_percent: f32,
    pub mem_bytes: u64,
    #[serde(default)]
    pub mem_limit_bytes: Option<u64>,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
}

/// Drives log line colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    /// Also the target for unrecognised strings from newer producers.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogStream {
    Stdout,
    Stderr,
    System,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogLine {
    pub at: jiff::Timestamp,
    pub stream: LogStream,
    pub level: LogLevel,
    /// Display label override, e.g. "LOG", "EXIT".
    #[serde(default)]
    pub tag: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConnState {
    Connecting,
    /// e.g. server "Docker Engine", version "27.3".
    Connected {
        server: String,
        version: String,
    },
    Disconnected {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[serde(tag = "type", content = "detail", rename_all = "snake_case")]
pub enum BackendError {
    #[error("resource not found: {0:?}")]
    NotFound(ResourceId),
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("failed: {0}")]
    Failed(String),
    #[error("backend disconnected")]
    Disconnected,
}

/// A single file from a project read. Do not include source in debug output.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ComposeFile {
    pub path: String,
    pub source: Result<String, String>,
}

impl std::fmt::Debug for ComposeFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComposeFile")
            .field("path", &self.path)
            .field("available", &self.source.is_ok())
            .finish()
    }
}

/// Container/resource lifecycle transition reported by a backend's event stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleKind {
    Oom,
    Die,
    Restart,
    /// Forward-compatibility for newer producers.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleEvent {
    pub at: jiff::Timestamp,
    pub kind: LifecycleKind,
    /// Exit code when reported (e.g. Docker `die` `exitCode` attribute).
    #[serde(default)]
    pub exit_code: Option<i64>,
    /// Optional short detail (e.g. signal or reason), capped by producer.
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerEntryKind {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerEntry {
    pub name: String,
    pub path: String,
    pub kind: ContainerEntryKind,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub link_target: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerListing {
    pub path: String,
    pub entries: Vec<ContainerEntry>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A single file read from a container. Never print its bytes in debug output.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerFile {
    pub path: String,
    pub size: u64,
    pub bytes: Vec<u8>,
    #[serde(default)]
    pub truncated: bool,
}

impl std::fmt::Debug for ContainerFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContainerFile")
            .field("path", &self.path)
            .field("size", &self.size)
            .field("bytes", &self.bytes.len())
            .field("truncated", &self.truncated)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ContainerFilesResponse {
    Listing(ContainerListing),
    File(ContainerFile),
}

/// Size and reclaimable space of one resource class in a `DiskUsageReport`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiskUsageCategory {
    pub total: u32,
    pub active: u32,
    pub size_bytes: u64,
    pub reclaimable_bytes: u64,
}

/// Engine disk usage, as reported by `docker system df`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiskUsageReport {
    pub images: DiskUsageCategory,
    pub containers: DiskUsageCategory,
    pub volumes: DiskUsageCategory,
    pub build_cache: DiskUsageCategory,
    pub networks_total: u32,
    pub networks_unused: u32,
}

/// Counts of what a prune removed, plus the bytes reclaimed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PruneReport {
    pub containers: u32,
    pub images: u32,
    pub volumes: u32,
    pub networks: u32,
    pub build_cache: u32,
    pub reclaimed_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum BackendEvent {
    Upsert(ResourceSnapshot),
    Removed(ResourceId),
    Stats(ResourceId, StatsSample),
    Log(ResourceId, LogLine),
    Lifecycle(ResourceId, LifecycleEvent),
    Connection(BackendId, ConnState),
    ComposeFiles(CommandId, Vec<ComposeFile>),
    ContainerFiles(CommandId, ContainerFilesResponse),
    ContainerConfig(CommandId, crate::ContainerConfig),
    ContainerPackages(CommandId, ContainerPackageInventory),
    /// Ordered raw stdout/stderr bytes from a running command. Send via EventSink::send.
    CommandOutput(CommandId, Vec<u8>),
    CommandDone(CommandId, Result<(), BackendError>),
    /// Ordered TTY bytes. Always use EventSink::send, including for partial UTF-8.
    ExecOutput(ExecSessionId, Vec<u8>),
    ExecClosed(ExecSessionId, Result<(), BackendError>),
    DiskUsage(CommandId, DiskUsageReport),
    Pruned(CommandId, PruneReport),
}

/// The receiving end of the event channel was dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("event channel closed")]
pub struct SinkClosed;

/// Sender half handed to backends. Use [`EventSink::send`] for state-bearing events
/// (Upsert/Removed/Connection/CommandDone) and [`EventSink::send_lossy`] for high-volume
/// ones (Log/Stats).
#[derive(Debug, Clone)]
pub struct EventSink {
    tx: mpsc::Sender<BackendEvent>,
    dropped: Arc<AtomicU64>,
}

impl EventSink {
    pub fn channel(cap: usize) -> (EventSink, mpsc::Receiver<BackendEvent>) {
        let (tx, rx) = mpsc::channel(cap);
        (
            EventSink {
                tx,
                dropped: Arc::new(AtomicU64::new(0)),
            },
            rx,
        )
    }

    /// True once the receiving end has been dropped.
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }

    /// Lossless send; waits for capacity.
    pub async fn send(&self, ev: BackendEvent) -> Result<(), SinkClosed> {
        self.tx.send(ev).await.map_err(|_| SinkClosed)
    }

    /// Non-blocking send. When the channel is full the event is dropped, counted, and
    /// `false` is returned. Also returns `false` if the channel is closed.
    pub fn send_lossy(&self, ev: BackendEvent) -> bool {
        match self.tx.try_send(ev) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    /// Number of events dropped by `send_lossy` because the channel was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ResourceKind;

    fn rid(key: &str) -> ResourceId {
        ResourceId::new(
            &BackendId("docker:local".into()),
            ResourceKind::Container,
            key,
        )
    }

    fn log(text: &str) -> BackendEvent {
        BackendEvent::Log(
            rid("a"),
            LogLine {
                at: jiff::Timestamp::UNIX_EPOCH,
                stream: LogStream::Stdout,
                level: LogLevel::Info,
                tag: None,
                text: text.into(),
            },
        )
    }

    #[tokio::test]
    async fn lossy_drops_and_counts_when_full() {
        let (sink, mut rx) = EventSink::channel(2);
        assert!(sink.send_lossy(log("1")));
        assert!(sink.send_lossy(log("2")));
        assert!(!sink.send_lossy(log("3")));
        assert!(!sink.send_lossy(log("4")));
        assert_eq!(sink.dropped(), 2);
        assert_eq!(sink.clone().dropped(), 2);
        assert_eq!(rx.recv().await, Some(log("1")));
        assert!(sink.send_lossy(log("5")));
    }

    #[tokio::test]
    async fn send_fails_when_closed() {
        let (sink, rx) = EventSink::channel(1);
        drop(rx);
        assert_eq!(sink.send(log("x")).await, Err(SinkClosed));
        assert!(!sink.send_lossy(log("x")));
        assert_eq!(sink.dropped(), 0);
    }

    #[tokio::test]
    async fn is_closed_reflects_receiver() {
        let (sink, rx) = EventSink::channel(1);
        assert!(!sink.is_closed());
        drop(rx);
        assert!(sink.is_closed());
        assert!(sink.clone().is_closed());
    }

    #[test]
    fn log_level_unknown_string() {
        let l: LogLevel = serde_json::from_str("\"verbose\"").unwrap();
        assert_eq!(l, LogLevel::Unknown);
        let l: LogLevel = serde_json::from_str("\"warn\"").unwrap();
        assert_eq!(l, LogLevel::Warn);
    }

    #[test]
    fn stats_and_health_roundtrip() {
        let evs = vec![
            BackendEvent::Stats(
                rid("a"),
                StatsSample {
                    at: jiff::Timestamp::UNIX_EPOCH,
                    cpu_percent: 12.5,
                    mem_bytes: 1024,
                    mem_limit_bytes: Some(4096),
                    net_rx_bytes: 1,
                    net_tx_bytes: 2,
                },
            ),
            BackendEvent::Upsert(ResourceSnapshot {
                id: rid("a"),
                parent: None,
                name: "a".into(),
                health: Health::Degraded { ready: 1, want: 3 },
                labels: BTreeMap::new(),
                detail: serde_json::Value::Null,
            }),
            BackendEvent::Upsert(ResourceSnapshot {
                id: rid("b"),
                parent: None,
                name: "b".into(),
                health: Health::CrashLoop { restarts: 7 },
                labels: BTreeMap::new(),
                detail: serde_json::Value::Null,
            }),
        ];
        for ev in evs {
            let json = serde_json::to_string(&ev).unwrap();
            let back: BackendEvent = serde_json::from_str(&json).unwrap();
            assert_eq!(ev, back, "json: {json}");
        }
    }

    #[test]
    fn missing_optional_fields_default() {
        let json = r#"{"id":{"backend":"docker:local","kind":"container","key":"a"},"name":"a","health":{"type":"running"}}"#;
        let s: ResourceSnapshot = serde_json::from_str(json).unwrap();
        assert_eq!(s.parent, None);
        assert!(s.labels.is_empty());
        assert_eq!(s.detail, serde_json::Value::Null);
    }

    #[test]
    fn backend_event_serde_roundtrip() {
        let evs = vec![
            BackendEvent::Upsert(ResourceSnapshot {
                id: rid("a"),
                parent: None,
                name: "a".into(),
                health: Health::Exited {
                    code: 137,
                    oom: true,
                },
                labels: BTreeMap::from([("k".to_string(), "v".to_string())]),
                detail: serde_json::json!({"image": "redis:7.4"}),
            }),
            BackendEvent::Removed(rid("a")),
            log("hello"),
            BackendEvent::Connection(
                BackendId("docker:local".into()),
                ConnState::Connected {
                    server: "Docker Engine".into(),
                    version: "27.3".into(),
                },
            ),
            BackendEvent::CommandOutput(CommandId(4), b"ok\n".to_vec()),
            BackendEvent::CommandDone(CommandId(1), Ok(())),
            BackendEvent::CommandDone(CommandId(2), Err(BackendError::NotFound(rid("z")))),
            BackendEvent::CommandDone(CommandId(3), Err(BackendError::Disconnected)),
            BackendEvent::Lifecycle(
                rid("a"),
                LifecycleEvent {
                    at: jiff::Timestamp::UNIX_EPOCH,
                    kind: LifecycleKind::Die,
                    exit_code: Some(137),
                    detail: Some("signal 9".into()),
                },
            ),
        ];
        for ev in evs {
            let json = serde_json::to_string(&ev).unwrap();
            let back: BackendEvent = serde_json::from_str(&json).unwrap();
            assert_eq!(ev, back, "json: {json}");
        }
    }

    #[test]
    fn lifecycle_kind_unknown_and_defaults() {
        let kind: LifecycleKind = serde_json::from_str("\"evicted\"").unwrap();
        assert_eq!(kind, LifecycleKind::Unknown);
        let ev: LifecycleEvent =
            serde_json::from_str(r#"{"at":"1970-01-01T00:00:00Z","kind":"oom"}"#).unwrap();
        assert_eq!(ev.kind, LifecycleKind::Oom);
        assert_eq!(ev.exit_code, None);
        assert_eq!(ev.detail, None);
    }

    #[test]
    fn container_files_roundtrip_and_defaults() {
        let listing = ContainerFilesResponse::Listing(ContainerListing {
            path: "/app".into(),
            entries: vec![
                ContainerEntry {
                    name: "src".into(),
                    path: "/app/src".into(),
                    kind: ContainerEntryKind::Directory,
                    size: 0,
                    link_target: None,
                },
                ContainerEntry {
                    name: "current".into(),
                    path: "/app/current".into(),
                    kind: ContainerEntryKind::Symlink,
                    size: 0,
                    link_target: Some("/app".into()),
                },
                ContainerEntry {
                    name: "README.md".into(),
                    path: "/app/README.md".into(),
                    kind: ContainerEntryKind::File,
                    size: 42,
                    link_target: None,
                },
            ],
            truncated: true,
            note: None,
        });
        let file = ContainerFilesResponse::File(ContainerFile {
            path: "/app/README.md".into(),
            size: 42,
            bytes: b"hello".to_vec(),
            truncated: false,
        });
        for response in [listing, file] {
            let json = serde_json::to_string(&response).unwrap();
            let back: ContainerFilesResponse = serde_json::from_str(&json).unwrap();
            assert_eq!(response, back, "json: {json}");
        }
        assert_eq!(
            serde_json::to_value(ContainerEntryKind::Directory).unwrap(),
            serde_json::json!("directory")
        );

        let entry: ContainerEntry =
            serde_json::from_str(r#"{"name":"x","path":"/x","kind":"other"}"#).unwrap();
        assert_eq!(entry.size, 0);
        assert_eq!(entry.link_target, None);
        let listing: ContainerListing =
            serde_json::from_str(r#"{"path":"/","entries":[]}"#).unwrap();
        assert!(!listing.truncated);
        assert_eq!(listing.note, None);
        let noted = ContainerListing {
            path: "/".into(),
            entries: vec![],
            truncated: true,
            note: Some("Partial metadata-only listing".into()),
        };
        let noted_json = serde_json::to_string(&noted).unwrap();
        let noted_back: ContainerListing = serde_json::from_str(&noted_json).unwrap();
        assert_eq!(noted, noted_back);
        let file: ContainerFile =
            serde_json::from_str(r#"{"path":"/x","size":3,"bytes":[1,2,3]}"#).unwrap();
        assert!(!file.truncated);
    }

    #[test]
    fn container_file_debug_redacts_bytes() {
        let secret = b"TOP-SECRET-CONTENT".to_vec();
        let file = ContainerFile {
            path: "/app/secret.txt".into(),
            size: secret.len() as u64,
            bytes: secret,
            truncated: false,
        };
        let dbg = format!("{file:?}");
        assert!(!dbg.contains("TOP-SECRET"));
        assert!(dbg.contains(&format!("bytes: {}", "TOP-SECRET-CONTENT".len())));
        let response = ContainerFilesResponse::File(file);
        let dbg = format!("{response:?}");
        assert!(!dbg.contains("TOP-SECRET"));
    }

    #[test]
    fn container_packages_event_roundtrips() {
        let ev = BackendEvent::ContainerPackages(
            CommandId(7),
            ContainerPackageInventory {
                os_name: Some("alpine".into()),
                os_version: Some("3.20".into()),
                packages: vec![crate::security::InstalledPackage {
                    ecosystem: "Alpine:v3.20".into(),
                    name: "openssl".into(),
                    version: "3.3.0-r0".into(),
                }],
                note: None,
            },
        );
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(serde_json::from_str::<BackendEvent>(&json).unwrap(), ev);
    }

    #[test]
    fn disk_usage_and_prune_events_roundtrip() {
        let report = DiskUsageReport {
            images: DiskUsageCategory {
                total: 6,
                active: 4,
                size_bytes: 1_000,
                reclaimable_bytes: 200,
            },
            networks_total: 3,
            networks_unused: 1,
            ..DiskUsageReport::default()
        };
        let evs = [
            BackendEvent::DiskUsage(CommandId(3), report),
            BackendEvent::Pruned(
                CommandId(4),
                PruneReport {
                    containers: 1,
                    images: 2,
                    volumes: 0,
                    networks: 1,
                    build_cache: 0,
                    reclaimed_bytes: 12_300_000,
                },
            ),
        ];
        for ev in evs {
            let json = serde_json::to_string(&ev).unwrap();
            assert_eq!(serde_json::from_str::<BackendEvent>(&json).unwrap(), ev);
        }
        let partial: PruneReport = serde_json::from_str(r#"{"containers":2}"#).unwrap();
        assert_eq!(partial.containers, 2);
        assert_eq!(partial.reclaimed_bytes, 0);
    }
}
