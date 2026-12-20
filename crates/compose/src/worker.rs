//! Serialize project commands independently of Docker's event and log streams.
pub use dockyard_core::TrackedFile;
use dockyard_core::{
    BackendError, BackendEvent, BackendId, Command, CommandEnvelope, CommandId, ConnState,
    EventSink, ProjectRef, Store,
};
use tokio::sync::mpsc;

pub struct Session {
    pub backend: BackendId,
    pub host: String,
    pub project: ProjectRef,
    pub files: Vec<TrackedFile>,
}

impl Session {
    async fn dispatch(
        &self,
        store: &Store,
        id: CommandId,
        command: &Command,
        events: &EventSink,
    ) -> Result<(), BackendError> {
        let project = match command {
            Command::ComposeUp(project, _)
            | Command::ComposeDown(project)
            | Command::ComposeDownVolumes(project)
            | Command::ComposePull(project)
            | Command::ComposeStart(project)
            | Command::ComposeStop(project)
            | Command::ComposeRestart(project) => project,
            _ => {
                return Err(BackendError::Unsupported(
                    "expected a Compose command".into(),
                ));
            }
        };
        if project != &self.project
            || project.files.is_empty()
            || project.files.len() != self.files.len()
        {
            return Err(BackendError::Failed(
                "Command does not match the open project".into(),
            ));
        }
        for (path, tracked) in project.files.iter().zip(&self.files) {
            if path != tracked.path() {
                return Err(BackendError::Failed(
                    "Command does not match the open project".into(),
                ));
            }
            let source = tokio::fs::read_to_string(path).await.map_err(|error| {
                BackendError::Failed(format!("Cannot read Compose file: {error}"))
            })?;
            if source != tracked.baseline() {
                return Err(BackendError::Failed(
                    "Compose file changed on disk. Reopen it before running commands.".into(),
                ));
            }
        }
        if !matches!(
            store.connection(&self.backend),
            Some(ConnState::Connected { .. })
        ) {
            return Err(BackendError::Disconnected);
        }
        super::runner::execute_streaming(command, &self.host, id, Some(events)).await
    }
}

pub async fn run(
    session: Session,
    store: Store,
    events: EventSink,
    mut commands: mpsc::Receiver<CommandEnvelope>,
) {
    while let Some(envelope) = commands.recv().await {
        let result = session
            .dispatch(&store, envelope.id, &envelope.cmd, &events)
            .await;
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
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    #[tokio::test]
    async fn rejects_changed_disconnected_and_mismatched_projects_once_each() {
        let workdir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let path = workdir.join("Cargo.toml");
        let project = ProjectRef {
            name: "test".into(),
            files: vec![path.clone()],
            workdir,
        };
        let file = TrackedFile::new(path, String::new());
        let mut session = Session {
            backend: BackendId("test".into()),
            host: "unused".into(),
            project: project.clone(),
            files: vec![file.clone()],
        };
        let store = Store::new(Default::default());
        let (noop_sink, _noop_rx) = EventSink::channel(2);
        let down = Command::ComposeDown(project.clone());
        assert!(
            matches!(session.dispatch(&store, CommandId(1), &down, &noop_sink).await, Err(BackendError::Failed(msg)) if msg.contains("changed"))
        );
        session.files = vec![TrackedFile::new(
            file.path().to_path_buf(),
            include_str!("../Cargo.toml").into(),
        )];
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

    #[tokio::test]
    async fn tracked_file_saves_atomically_updates_baseline_and_rejects_external_changes() {
        let dir = std::env::temp_dir().join(format!(
            "dockyard-tracked-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("compose.yaml");
        let initial = "services:\n  redis:\n    mem_limit: 64m\n";
        std::fs::write(&path, initial).unwrap();

        let tracked = TrackedFile::new(path.clone(), initial.into());
        let updated = "services:\n  redis:\n    mem_limit: 256m\n";
        tracked.save(updated).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), updated);
        assert_eq!(tracked.baseline(), updated);

        // Session::dispatch accepts the saved file as clean (reaches disconnected before runner).
        let project = ProjectRef {
            name: "demo".into(),
            files: vec![path.clone()],
            workdir: dir.clone(),
        };
        let session = Session {
            backend: BackendId("docker:local".into()),
            host: "unix:///unused".into(),
            project: project.clone(),
            files: vec![tracked.clone()],
        };
        let store = Store::new(Default::default());
        let (noop_sink, _noop_rx) = EventSink::channel(2);
        assert!(matches!(
            session
                .dispatch(
                    &store,
                    CommandId(1),
                    &Command::ComposeDown(project.clone()),
                    &noop_sink,
                )
                .await,
            Err(BackendError::Disconnected)
        ));

        // External write causes both save and dispatch to reject without overwriting.
        let external = "services:\n  redis:\n    mem_limit: 512m\n";
        std::fs::write(&path, external).unwrap();
        let err = tracked
            .save("services:\n  redis:\n    mem_limit: 128m\n")
            .unwrap_err();
        assert!(err.contains("changed on disk"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), external);
        assert!(matches!(
            session
                .dispatch(&store, CommandId(2), &Command::ComposeDown(project), &noop_sink)
                .await,
            Err(BackendError::Failed(msg)) if msg.contains("changed on disk")
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn tracked_file_create_new_refuses_overwrite_and_session_checks_all_files() {
        let dir = std::env::temp_dir().join(format!(
            "dockyard-create-new-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let main_path = dir.join("compose.yaml");
        let ov_path = dir.join("compose.override.yaml");
        let main_tracked =
            TrackedFile::create_new(main_path.clone(), "services:\n  app: {}\n".into()).unwrap();
        let err = TrackedFile::create_new(main_path.clone(), "overwrite".into())
            .err()
            .unwrap();
        assert!(err.contains("already exists"));
        let ov_tracked = TrackedFile::create_new(
            ov_path.clone(),
            "services:\n  app:\n    restart: always\n".into(),
        )
        .unwrap();

        let project = ProjectRef {
            name: "multi".into(),
            files: vec![main_path.clone(), ov_path.clone()],
            workdir: dir.clone(),
        };
        let session = Session {
            backend: BackendId("docker:local".into()),
            host: "unix:///unused".into(),
            project: project.clone(),
            files: vec![main_tracked, ov_tracked],
        };
        let store = Store::new(Default::default());
        let (sink, _rx) = EventSink::channel(2);
        // Reaches Disconnected cleanly for new Compose commands when all files match baselines.
        for cmd in [
            Command::ComposePull(project.clone()),
            Command::ComposeStart(project.clone()),
            Command::ComposeStop(project.clone()),
            Command::ComposeRestart(project.clone()),
            Command::ComposeDownVolumes(project.clone()),
        ] {
            assert!(matches!(
                session.dispatch(&store, CommandId(1), &cmd, &sink).await,
                Err(BackendError::Disconnected)
            ));
        }
        // Modifying the override file causes dispatch to reject.
        std::fs::write(&ov_path, "changed externally").unwrap();
        assert!(matches!(
            session
                .dispatch(&store, CommandId(2), &Command::ComposePull(project), &sink)
                .await,
            Err(BackendError::Failed(msg)) if msg.contains("changed on disk")
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
