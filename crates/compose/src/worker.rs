//! Serialize project commands independently of Docker's event and log streams.
use dockyard_core::{
    BackendError, BackendEvent, BackendId, Command, CommandEnvelope, CommandId, ConnState,
    EventSink, ProjectRef, Store,
};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Local Compose file shared between editor saves and the Compose CLI worker.
#[derive(Clone)]
pub struct TrackedFile {
    path: PathBuf,
    baseline: Arc<Mutex<String>>,
}

impl TrackedFile {
    pub fn new(path: PathBuf, initial: String) -> Self {
        Self {
            path,
            baseline: Arc::new(Mutex::new(initial)),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn baseline(&self) -> String {
        self.baseline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Write `updated` atomically if the file on disk still matches our last baseline.
    pub fn save(&self, updated: &str) -> Result<(), String> {
        if !self.path.is_absolute() {
            return Err("Compose file path must be absolute".into());
        }
        let parent = self
            .path
            .parent()
            .ok_or_else(|| "Compose file has no parent directory".to_owned())?;
        let mut baseline = self.baseline.lock().unwrap_or_else(|e| e.into_inner());
        let disk = std::fs::read_to_string(&self.path)
            .map_err(|error| format!("Cannot read Compose file: {error}"))?;
        if disk != *baseline {
            return Err(
                "Compose file changed on disk since it was opened. Reopen it before saving.".into(),
            );
        }
        if updated == *baseline {
            return Ok(());
        }
        let pid = std::process::id();
        let (temp, mut file) = loop {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".dockyard-save-{pid}-{seq}.tmp"));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => break (candidate, file),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(format!("Cannot create temporary Compose file: {err}"));
                }
            }
        };
        let write_result = (|| -> std::io::Result<()> {
            file.write_all(updated.as_bytes())?;
            file.sync_all()?;
            if let Ok(meta) = std::fs::metadata(&self.path) {
                let _ = file.set_permissions(meta.permissions());
            }
            drop(file);
            std::fs::rename(&temp, &self.path)?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = std::fs::remove_file(&temp);
            return Err(format!("Could not save Compose file: {error}"));
        }
        *baseline = updated.to_owned();
        Ok(())
    }
}

pub struct Session {
    pub backend: BackendId,
    pub host: String,
    pub project: ProjectRef,
    pub file: TrackedFile,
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
        if source != self.file.baseline() {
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
            file: file.clone(),
        };
        let store = Store::new(Default::default());
        let (noop_sink, _noop_rx) = EventSink::channel(2);
        let down = Command::ComposeDown(project.clone());
        assert!(
            matches!(session.dispatch(&store, CommandId(1), &down, &noop_sink).await, Err(BackendError::Failed(msg)) if msg.contains("changed"))
        );
        session.file = TrackedFile::new(
            file.path().to_path_buf(),
            include_str!("../Cargo.toml").into(),
        );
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
            file: tracked.clone(),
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
}
