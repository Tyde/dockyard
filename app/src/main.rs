//! Own the backend runtime for the lifetime of the native window.
use anyhow::{Context, Result};
use dockyard_core::{Backend, EventSink, FakeBackend, FakeOptions, Store, pump};
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .init();
    if !std::env::args().any(|a| a == "--fake") {
        anyhow::bail!("Pass --fake to open the fixture workspace");
    }
    let backend = FakeBackend::mockup(FakeOptions::default())
        .into_iter()
        .find(|b| b.id().0.starts_with("docker:"))
        .context("missing Docker fixture")?;
    run(backend)
}

fn run(backend: impl Backend + 'static) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let store = Store::new(Default::default());
    let (sink, rx) = EventSink::channel(4096);
    let (_commands, crx) = mpsc::channel(64);
    let id = backend.id();
    rt.spawn(pump(store.clone(), rx));
    rt.spawn(async move { backend.run(sink, crx).await });
    dockyard_ui::run(store, id).context("opening Dockyard")
}
