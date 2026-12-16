//! Dockyard core contracts: ids, events, commands, the backend trait and the store.

//!
//! # Serde compatibility convention
//!
//! New fields on contract structs must be `#[serde(default)]`, and new enum variants are
//! additive. Readers must tolerate fields and (where marked `#[serde(other)]`) values they
//! do not know yet.

pub mod backend;
pub mod command;
pub mod event;
pub mod fake;
pub mod health;
pub mod ids;
pub mod store;

pub use backend::Backend;
pub use command::{
    Command, CommandEnvelope, ComposeWrite, ExecOpts, LogOpts, ManifestRef, ProjectRef,
    RemoteComposeAction,
};
pub use event::{
    BackendError, BackendEvent, ComposeFile, ConnState, ContainerEntry, ContainerEntryKind,
    ContainerFile, ContainerFilesResponse, ContainerListing, EventSink, LifecycleEvent,
    LifecycleKind, LogLevel, LogLine, LogStream, ResourceSnapshot, SinkClosed, StatsSample,
};
pub use fake::{FakeBackend, FakeError, FakeOptions};
pub use health::{Health, HealthClass};
pub use ids::{BackendId, CommandId, ExecSessionId, ResourceId, ResourceKind};
pub use store::{LogBatch, Store, StoreChange, StoreConfig, pump};
