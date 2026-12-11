//! Shared, framework-neutral data for the Phase 0 GPUI / iced spikes.
//!
//! Both spikes render exactly the same data and share all non-rendering logic, so their
//! measurements compare only the frameworks. See `README.md`.
#![forbid(unsafe_code)]

pub mod bench;
pub mod data;
pub mod logs;
pub mod rng;
pub mod tree;
pub mod yaml;

pub use data::{DataConfig, LOG_LINES, LOG_SERVICES, build_store, log_ids, store_config};
pub use logs::{LogModel, LogRow, fmt_time, level_label, spawn_live_feed};
pub use tree::{NodeKey, Row, RowKind, TreeModel};
pub use yaml::{ComposeDoc, Edit, ServiceHint, Underline, compose_doc, compose_yaml};
