//! Dockyard core contracts: ids, events, commands, the backend trait and the store.

//!
//! # Serde compatibility convention
//!
//! New fields on contract structs must be `#[serde(default)]`, and new enum variants are
//! additive. Readers must tolerate fields and (where marked `#[serde(other)]`) values they
//! do not know yet.

pub mod backend;
pub mod command;
pub mod connection;
pub mod event;
pub mod fake;
pub mod health;
pub mod ids;
pub mod security;
pub mod settings;
pub mod stack;
pub mod store;
mod tracked_file;

pub use backend::Backend;
pub use command::{
    Command, CommandEnvelope, ComposeWrite, ContainerConfig, ContainerEdit, ExecOpts, LogOpts,
    ManifestRef, NetworkSpec, ProjectRef, PruneOpts, RemoteComposeAction, RemoteStackFile,
    RemoteStackSpec, RemoveOpts, RunSpec, VolumeSpec,
};
pub use connection::{
    ConnectionProfile, ConnectionSource, ConnectionTestResult, SavedConnections,
    default_config_dir, default_connections_path, default_platform_host, discover_all,
    discover_docker_contexts_in, discover_ssh_hosts_from, merge_connections,
    parse_docker_context_meta, parse_ssh_config_hosts, slugify_connection_id,
    validate_connection_host,
};
pub use event::{
    BackendError, BackendEvent, ComposeFile, ConnState, ContainerEntry, ContainerEntryKind,
    ContainerFile, ContainerFilesResponse, ContainerListing, DiskUsageCategory, DiskUsageReport,
    EventSink, LifecycleEvent, LifecycleKind, LogLevel, LogLine, LogStream, PruneReport,
    ResourceSnapshot, SinkClosed, StatsSample,
};
pub use fake::{FakeBackend, FakeError, FakeOptions};
pub use health::{Health, HealthClass};
pub use ids::{BackendId, CommandId, ExecSessionId, ResourceId, ResourceKind};
pub use security::{
    ContainerPackageInventory, ContainerScanReport, ImageUpdateSuggestion, InstalledPackage,
    ScanSource, ScannerStatus, VulnCounts, VulnSeverity, Vulnerability,
};
pub use settings::{
    DEFAULT_EXEC_SHELL, DEFAULT_LOG_TAIL, EditorPrefs, ExecPrefs, LayoutState, LogPrefs,
    MAX_LOG_TAIL, SafetyPrefs, Settings, SettingsError, WindowState, default_settings_path,
};
pub use stack::{
    OVERRIDE_COMPOSE_FILENAMES, PRIMARY_COMPOSE_FILENAMES, RecentStack, RecentStacks,
    StackTemplate, default_recent_stacks_path, detect_compose_file_in_dir,
    detect_override_file_in_dir, is_allowed_compose_filename, is_allowed_sibling_filename,
    stack_templates, validate_stack_project_name,
};
pub use store::{LogBatch, Store, StoreChange, StoreConfig, pump};
pub use tracked_file::TrackedFile;
