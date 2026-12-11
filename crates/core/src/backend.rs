//! The contract every backend implements.

use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::command::CommandEnvelope;
use crate::event::EventSink;
use crate::ids::BackendId;

#[async_trait]
pub trait Backend: Send + Sync {
    fn id(&self) -> BackendId;

    /// Runs the backend: publishes events to `events` and executes `commands`.
    /// Returns when the command receiver closes.
    async fn run(&self, events: EventSink, commands: mpsc::Receiver<CommandEnvelope>);
}
