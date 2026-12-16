//! Commands sent from the UI to backends.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ids::{CommandId, ExecSessionId, ResourceId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecOpts {
    pub session: ExecSessionId,
    #[serde(default)]
    pub cmd: Vec<String>,
    #[serde(default)]
    pub tty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogOpts {
    #[serde(default)]
    pub tail: Option<u32>,
    #[serde(default)]
    pub since: Option<jiff::Timestamp>,
    #[serde(default)]
    pub previous: bool,
    #[serde(default)]
    pub timestamps: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRef {
    pub name: String,
    #[serde(default)]
    pub files: Vec<PathBuf>,
    pub workdir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestRef {
    pub path: PathBuf,
    pub context: String,
    #[serde(default)]
    pub namespace: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeWrite {
    pub project: ResourceId,
    pub path: String,
    pub expected: String,
    pub content: String,
}

impl std::fmt::Debug for ComposeWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComposeWrite")
            .field("project", &self.project)
            .field("path", &self.path)
            .field("expected_bytes", &self.expected.len())
            .field("content_bytes", &self.content.len())
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", content = "service", rename_all = "snake_case")]
pub enum RemoteComposeAction {
    Up,
    Recreate(String),
    Down,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "args", rename_all = "snake_case")]
pub enum Command {
    Start(ResourceId),
    Stop(ResourceId),
    Restart(ResourceId),
    Remove(ResourceId),
    Exec(ResourceId, ExecOpts),
    ExecInput(ExecSessionId, Vec<u8>),
    /// Terminal size in columns, then rows.
    ExecResize(ExecSessionId, u16, u16),
    ExecClose(ExecSessionId),
    FollowLogs(ResourceId, LogOpts),
    UnfollowLogs(ResourceId),
    ListContainerDir(ResourceId, String),
    ReadContainerFile(ResourceId, String),
    ReadCompose(ResourceId),
    WriteCompose(ComposeWrite),
    RemoteCompose(ResourceId, RemoteComposeAction),
    ComposeUp(ProjectRef, Vec<String>),
    ComposeDown(ProjectRef),
    Apply(ManifestRef),
    Scale(ResourceId, u32),
    RolloutRestart(ResourceId),
    RolloutUndo(ResourceId),
}

impl Command {
    /// The resource the command acts on, if addressed directly.
    pub fn target(&self) -> Option<&ResourceId> {
        match self {
            Command::Start(id)
            | Command::Stop(id)
            | Command::Restart(id)
            | Command::ReadCompose(id)
            | Command::RemoteCompose(id, _)
            | Command::Remove(id)
            | Command::Exec(id, _)
            | Command::FollowLogs(id, _)
            | Command::UnfollowLogs(id)
            | Command::ListContainerDir(id, _)
            | Command::ReadContainerFile(id, _)
            | Command::Scale(id, _)
            | Command::RolloutRestart(id)
            | Command::RolloutUndo(id) => Some(id),
            Command::WriteCompose(write) => Some(&write.project),
            Command::ExecInput(..)
            | Command::ExecResize(..)
            | Command::ExecClose(_)
            | Command::ComposeUp(..)
            | Command::ComposeDown(_)
            | Command::Apply(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandEnvelope {
    pub id: CommandId,
    pub cmd: Command,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{BackendId, ResourceKind};

    #[test]
    fn target() {
        let id = ResourceId::new(
            &BackendId("docker:local".into()),
            ResourceKind::Container,
            "c1",
        );
        assert_eq!(Command::Start(id.clone()).target(), Some(&id));
        assert_eq!(Command::Scale(id.clone(), 3).target(), Some(&id));
        let p = ProjectRef {
            name: "p".into(),
            files: vec![],
            workdir: PathBuf::from("."),
        };
        assert_eq!(Command::ComposeUp(p.clone(), vec![]).target(), None);
        assert_eq!(Command::ComposeDown(p).target(), None);
        let m = ManifestRef {
            path: "a.yaml".into(),
            context: "c".into(),
            namespace: None,
        };
        assert_eq!(Command::Apply(m).target(), None);
    }

    #[test]
    fn serde_roundtrip() {
        let id = ResourceId::new(&BackendId("k8s:x".into()), ResourceKind::Deployment, "ns/d");
        let env = CommandEnvelope {
            id: CommandId(9),
            cmd: Command::Scale(id, 2),
        };
        let json = serde_json::to_string(&env).unwrap();
        assert_eq!(serde_json::from_str::<CommandEnvelope>(&json).unwrap(), env);
    }

    #[test]
    fn write_compose_redacts_source_in_debug_and_roundtrips() {
        let project = ResourceId::new(
            &BackendId("docker:ssh://rocky".into()),
            ResourceKind::ComposeProject,
            "immich",
        );
        let write = ComposeWrite {
            project: project.clone(),
            path: "/app/data/stacks/immich/compose.yaml".into(),
            expected: "SECRET_EXPECTED_TOKEN=abc".into(),
            content: "SECRET_NEW_TOKEN=xyz".into(),
        };
        let dbg = format!("{write:?}");
        assert!(!dbg.contains("SECRET_EXPECTED_TOKEN"));
        assert!(!dbg.contains("SECRET_NEW_TOKEN"));
        assert!(dbg.contains("expected_bytes"));
        assert!(dbg.contains("content_bytes"));

        let write_cmd = Command::WriteCompose(write);
        assert_eq!(write_cmd.target(), Some(&project));
        let json = serde_json::to_string(&write_cmd).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), write_cmd);

        let remote_cmd = Command::RemoteCompose(
            project.clone(),
            RemoteComposeAction::Recreate("redis".into()),
        );
        assert_eq!(remote_cmd.target(), Some(&project));
        let json = serde_json::to_string(&remote_cmd).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), remote_cmd);
    }

    #[test]
    fn container_files_commands_target_and_roundtrip() {
        let container = ResourceId::new(
            &BackendId("docker:local".into()),
            ResourceKind::Container,
            "c1",
        );
        for cmd in [
            Command::ListContainerDir(container.clone(), "/app".into()),
            Command::ReadContainerFile(container.clone(), "/app/README.md".into()),
        ] {
            assert_eq!(cmd.target(), Some(&container));
            let json = serde_json::to_string(&cmd).unwrap();
            assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), cmd);
        }
    }
}
