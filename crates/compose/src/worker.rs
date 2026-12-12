//! Serialize project commands independently of Docker's event and log streams.
use dockyard_core::{
    BackendError, BackendEvent, BackendId, Command, CommandEnvelope, ConnState, EventSink,
    ProjectRef, Store,
};
use tokio::sync::mpsc;

pub struct Session {
    pub backend: BackendId,
    pub host: String,
    pub project: ProjectRef,
    pub original: String,
}

impl Session {
    async fn dispatch(&self, store: &Store, command: &Command) -> Result<(), BackendError> {
        let project = match command {
            Command::ComposeUp(project, _) | Command::ComposeDown(project) => project,
            _ => {
                return Err(BackendError::Unsupported(
                    "expected a Compose command".into(),
                ));
            }
        };
        if project != &self.project || project.files.len() != 1 {
            return Err(BackendError::Failed(
                "Command does not match the open project".into(),
            ));
        }
        let source = tokio::fs::read_to_string(&project.files[0])
            .await
            .map_err(|error| BackendError::Failed(format!("Cannot read Compose file: {error}")))?;
        if source != self.original {
            return Err(BackendError::Failed(
                "Compose file changed on disk. Reopen it before running commands.".into(),
            ));
        }
        if !matches!(
            store.connection(&self.backend),
            Some(ConnState::Connected { .. })
        ) {
            return Err(BackendError::Disconnected);
        }
        super::runner::execute(command, &self.host).await
    }
}

pub async fn run(
    session: Session,
    store: Store,
    events: EventSink,
    mut commands: mpsc::Receiver<CommandEnvelope>,
) {
    while let Some(envelope) = commands.recv().await {
        let result = session.dispatch(&store, &envelope.cmd).await;
        if events
            .send(BackendEvent::CommandDone(envelope.id, result))
            .await
            .is_err()
        {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::CommandId;
    #[tokio::test]
    async fn rejects_changed_disconnected_and_mismatched_projects_once_each() {
        let workdir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let project = ProjectRef {
            name: "test".into(),
            files: vec![workdir.join("Cargo.toml")],
            workdir,
        };
        let mut session = Session {
            backend: BackendId("test".into()),
            host: "unused".into(),
            project: project.clone(),
            original: String::new(),
        };
        let store = Store::new(Default::default());
        let down = Command::ComposeDown(project.clone());
        assert!(
            matches!(session.dispatch(&store, &down).await, Err(BackendError::Failed(msg)) if msg.contains("changed"))
        );
        session.original = include_str!("../Cargo.toml").into();
        let (tx, rx) = mpsc::channel(2);
        let (sink, mut results) = EventSink::channel(2);
        tx.send(CommandEnvelope {
            id: CommandId(7),
            cmd: down,
        })
        .await
        .unwrap();
        tx.send(CommandEnvelope {
            id: CommandId(8),
            cmd: Command::ComposeUp(
                ProjectRef {
                    name: "other".into(),
                    ..project
                },
                vec![],
            ),
        })
        .await
        .unwrap();
        drop(tx);
        run(session, store, sink, rx).await;
        assert!(matches!(
            results.recv().await,
            Some(BackendEvent::CommandDone(
                CommandId(7),
                Err(BackendError::Disconnected)
            ))
        ));
        assert!(matches!(
            results.recv().await,
            Some(BackendEvent::CommandDone(
                CommandId(8),
                Err(BackendError::Failed(_))
            ))
        ));
        assert!(results.recv().await.is_none());
    }
}
