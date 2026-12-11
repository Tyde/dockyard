//! Dockyard application entry point (Phase 0: runs the store against `FakeBackend`).

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use dockyard_core::{
    Backend, BackendId, EventSink, FakeBackend, FakeOptions, ResourceId, Store, StoreConfig, pump,
};
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    if std::env::args().any(|a| a == "--fake") {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("building tokio runtime")?;
        rt.block_on(run_fake())
    } else {
        tracing::info!("only --fake is supported in Phase 0");
        Ok(())
    }
}

async fn run_fake() -> Result<()> {
    let store = Store::new(StoreConfig::default());
    let (sink, rx) = EventSink::channel(4096);
    tokio::spawn(pump(store.clone(), rx));

    // Keep the command senders alive so the backends keep running while we observe.
    let mut command_senders = Vec::new();
    for backend in FakeBackend::mockup(FakeOptions::default()) {
        let (tx, crx) = mpsc::channel(64);
        command_senders.push(tx);
        let sink = sink.clone();
        let backend = Arc::new(backend);
        tokio::spawn(async move { backend.run(sink, crx).await });
    }

    // Wait until the store version stops growing (or ~200ms).
    let deadline = tokio::time::Instant::now() + Duration::from_millis(200);
    let mut last = store.version();
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let v = store.version();
        if v == last && v > 0 {
            break;
        }
        last = v;
    }

    let mut backends = store.backends();
    backends.sort();
    for b in &backends {
        log_backend(&store, b);
    }
    tracing::info!(
        version = store.version(),
        dropped = sink.dropped(),
        "fake backends loaded"
    );
    Ok(())
}

fn log_backend(store: &Store, backend: &BackendId) {
    tracing::info!(%backend, connection = ?store.connection(backend), "backend");
    for root in store.roots(backend) {
        log_tree(store, &root, 1);
    }
}

fn log_tree(store: &Store, id: &ResourceId, depth: usize) {
    let Some(snap) = store.get(id) else { return };
    let kids = store.children(id);
    tracing::info!(
        "{}{:?} {} [{:?}] logs={} children={}",
        "  ".repeat(depth),
        id.kind,
        snap.name,
        snap.health,
        store.logs(id).len(),
        kids.len()
    );
    for kid in kids {
        log_tree(store, &kid, depth + 1);
    }
}
