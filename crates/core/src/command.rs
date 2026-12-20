//! Commands sent from the UI to backends.

use std::collections::BTreeMap;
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
    /// User to run the command as (`docker exec --user`). `None` uses the image default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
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
    DownVolumes,
    Pull,
    Start,
    Stop,
    Restart,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteStackSpec {
    pub project: String,
    pub workdir: String,
    pub compose_file: String,
    pub compose_content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_content: Option<String>,
    #[serde(default)]
    pub start_after_create: bool,
}

impl std::fmt::Debug for RemoteStackSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteStackSpec")
            .field("project", &self.project)
            .field("workdir", &self.workdir)
            .field("compose_file", &self.compose_file)
            .field("compose_bytes", &self.compose_content.len())
            .field("env_bytes", &self.env_content.as_ref().map(String::len))
            .field("start_after_create", &self.start_after_create)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteStackFile {
    pub project: ResourceId,
    pub filename: String,
    pub content: String,
}

impl std::fmt::Debug for RemoteStackFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteStackFile")
            .field("project", &self.project)
            .field("filename", &self.filename)
            .field("content_bytes", &self.content.len())
            .finish()
    }
}

/// Options for `Command::RemoveResource`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveOpts {
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub volumes: bool,
}

/// Selects the resource classes removed by `Command::Prune`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneOpts {
    #[serde(default)]
    pub containers: bool,
    #[serde(default)]
    pub images: bool,
    /// With `images`: remove every unused image, not only dangling ones.
    #[serde(default)]
    pub all_images: bool,
    #[serde(default)]
    pub build_cache: bool,
    #[serde(default)]
    pub volumes: bool,
    #[serde(default)]
    pub networks: bool,
}

/// A standalone container to create and start, like `docker run -d`.
///
/// Env values are secrets-in-waiting, so `Debug` prints only the env keys.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSpec {
    pub image: String,
    #[serde(default)]
    pub name: Option<String>,
    /// `"8080:80"` or `"127.0.0.1:8080:80/udp"` (`host:container[/proto]`).
    #[serde(default)]
    pub ports: Vec<String>,
    /// `"KEY=VALUE"`.
    #[serde(default)]
    pub env: Vec<String>,
    /// `"src:dst[:ro]"`, where `src` is a named volume or an absolute host path.
    #[serde(default)]
    pub volumes: Vec<String>,
    /// One of `no`, `always`, `unless-stopped`, `on-failure`.
    #[serde(default)]
    pub restart: Option<String>,
    #[serde(default)]
    pub command: Vec<String>,
}

impl std::fmt::Debug for RunSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let env_keys: Vec<&str> = self
            .env
            .iter()
            .map(|entry| entry.split_once('=').map_or(entry.as_str(), |(k, _)| k))
            .collect();
        f.debug_struct("RunSpec")
            .field("image", &self.image)
            .field("name", &self.name)
            .field("ports", &self.ports)
            .field("env_keys", &env_keys)
            .field("volumes", &self.volumes)
            .field("restart", &self.restart)
            .field("command_args", &self.command.len())
            .finish()
    }
}

/// Sensitive, short-lived response for an explicit edit request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerConfig {
    pub spec: RunSpec,
    pub running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerEdit {
    pub expected: ContainerConfig,
    pub desired: RunSpec,
}

impl ContainerEdit {
    pub fn recreates(&self) -> bool {
        let old = &self.expected.spec;
        old.env != self.desired.env
            || old.ports != self.desired.ports
            || old.volumes != self.desired.volumes
            || old.command != self.desired.command
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.desired.name.is_none() {
            return Err("Enter a container name".into());
        }
        if self.expected.spec.image != self.desired.image {
            return Err("Changing the image is not supported".into());
        }
        if self.expected.spec == self.desired {
            return Err("No changes to apply".into());
        }
        self.desired.validate()
    }

    pub fn check(&self, current: &ContainerConfig) -> Result<(), crate::BackendError> {
        if &self.expected != current {
            return Err(crate::BackendError::Failed(
                "Container changed. Reopen Edit to load the latest settings.".into(),
            ));
        }
        self.validate().map_err(crate::BackendError::Failed)
    }
}

const RESTART_POLICIES: [&str; 4] = ["no", "always", "unless-stopped", "on-failure"];

impl RunSpec {
    /// Checks the spec before it is sent to a backend. Errors never echo env values.
    pub fn validate(&self) -> Result<(), String> {
        if self.image.is_empty() || self.image.chars().any(char::is_whitespace) {
            return Err("image must be a non-empty reference without whitespace".into());
        }
        if let Some(name) = &self.name
            && !is_valid_docker_name(name)
        {
            return Err(format!("invalid container name {name:?}"));
        }
        for port in &self.ports {
            parse_port_spec(port).map_err(|e| format!("invalid port {port:?}: {e}"))?;
        }
        for entry in &self.env {
            let Some((key, _)) = entry.split_once('=') else {
                return Err("environment entries must be KEY=VALUE".into());
            };
            if key.is_empty() || key.chars().any(char::is_whitespace) {
                return Err("environment keys must be non-empty without whitespace".into());
            }
        }
        for volume in &self.volumes {
            validate_volume_binding(volume)?;
        }
        if let Some(restart) = &self.restart
            && !RESTART_POLICIES.contains(&restart.as_str())
        {
            return Err(format!("unknown restart policy {restart:?}"));
        }
        Ok(())
    }

    /// A Compose snippet for "Copy as Compose service".
    pub fn to_compose_service(&self, service: &str) -> String {
        let mut out = String::from("services:\n");
        out.push_str(&format!("  {}:\n", yaml_scalar(service)));
        out.push_str(&format!("    image: {}\n", yaml_scalar(&self.image)));
        if let Some(name) = &self.name {
            out.push_str(&format!("    container_name: {}\n", yaml_scalar(name)));
        }
        if !self.ports.is_empty() {
            out.push_str("    ports:\n");
            for port in &self.ports {
                out.push_str(&format!("      - {}\n", double_quoted(port)));
            }
        }
        if !self.env.is_empty() {
            out.push_str("    environment:\n");
            for entry in &self.env {
                let (key, value) = entry.split_once('=').unwrap_or((entry.as_str(), ""));
                out.push_str(&format!(
                    "      {}: {}\n",
                    yaml_scalar(key),
                    yaml_scalar(value)
                ));
            }
        }
        if !self.volumes.is_empty() {
            out.push_str("    volumes:\n");
            for volume in &self.volumes {
                out.push_str(&format!("      - {}\n", double_quoted(volume)));
            }
        }
        if let Some(restart) = &self.restart {
            out.push_str(&format!("    restart: {}\n", yaml_scalar(restart)));
        }
        if !self.command.is_empty() {
            let args: Vec<String> = self.command.iter().map(|a| double_quoted(a)).collect();
            out.push_str(&format!("    command: [{}]\n", args.join(", ")));
        }
        out
    }
}

/// Named volume creation request, like `docker volume create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeSpec {
    pub name: String,
    #[serde(default)]
    pub driver: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

impl VolumeSpec {
    pub fn validate(&self) -> Result<(), String> {
        if is_valid_docker_name(&self.name) {
            Ok(())
        } else {
            Err(format!("invalid volume name {:?}", self.name))
        }
    }
}

/// Network creation request, like `docker network create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSpec {
    pub name: String,
    #[serde(default)]
    pub driver: Option<String>,
    #[serde(default)]
    pub internal: bool,
}

impl NetworkSpec {
    pub fn validate(&self) -> Result<(), String> {
        if is_valid_docker_name(&self.name) {
            Ok(())
        } else {
            Err(format!("invalid network name {:?}", self.name))
        }
    }
}

/// `[a-zA-Z0-9][a-zA-Z0-9_.-]*`, Docker's name charset for containers, volumes and networks.
pub(crate) fn is_valid_docker_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// A parsed `[ip:]host:container[/proto]` or `container[/proto]` port mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PortMapping {
    pub ip: Option<String>,
    /// `None` for container-only ports that are not published to the host.
    pub host: Option<u16>,
    pub container: u16,
    pub proto: &'static str,
}

pub(crate) fn parse_port_spec(spec: &str) -> Result<PortMapping, String> {
    let (body, proto) = match spec.split_once('/') {
        Some((body, "tcp")) => (body, "tcp"),
        Some((body, "udp")) => (body, "udp"),
        Some((body, "sctp")) => (body, "sctp"),
        Some(_) => return Err("protocol must be tcp, udp or sctp".into()),
        None => (spec, "tcp"),
    };
    let port = |s: &str| -> Result<u16, String> {
        match s.parse::<u16>() {
            Ok(n) if n >= 1 => Ok(n),
            _ => Err("ports must be 1-65535".into()),
        }
    };
    let parts: Vec<&str> = body.split(':').collect();
    let (ip, host, container) = match parts.as_slice() {
        [container] => (None, None, port(container)?),
        [host, container] => (None, Some(port(host)?), port(container)?),
        [ip, host, container] => {
            if ip.is_empty() {
                return Err("host IP must not be empty".into());
            }
            (Some((*ip).to_owned()), Some(port(host)?), port(container)?)
        }
        _ => return Err("expected [ip:]host:container[/proto] or container[/proto]".into()),
    };
    Ok(PortMapping {
        ip,
        host,
        container,
        proto,
    })
}

fn validate_volume_binding(binding: &str) -> Result<(), String> {
    let parts: Vec<&str> = binding.split(':').collect();
    let (source, dest, mode) = match parts.as_slice() {
        [source, dest] => (*source, *dest, None),
        [source, dest, mode] => (*source, *dest, Some(*mode)),
        _ => return Err(format!("volume {binding:?} must be src:dst[:ro|rw]")),
    };
    if source.is_empty() {
        return Err(format!("volume {binding:?} has an empty source"));
    }
    if !dest.starts_with('/') {
        return Err(format!(
            "volume destination in {binding:?} must be absolute"
        ));
    }
    match mode {
        None | Some("ro" | "rw") => Ok(()),
        Some(_) => Err(format!("volume mode in {binding:?} must be ro or rw")),
    }
}

/// Quotes a value for YAML. Plain scalars are used only when they round-trip unchanged.
fn yaml_scalar(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    let plain = !value.is_empty()
        && value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && value.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '-' | '+' | '@' | ':')
        })
        && !matches!(
            lower.as_str(),
            "true" | "false" | "yes" | "no" | "on" | "off" | "null" | "y" | "n"
        )
        && value.parse::<f64>().is_err();
    if plain {
        value.to_owned()
    } else {
        double_quoted(value)
    }
}

fn double_quoted(value: &str) -> String {
    // JSON string escaping is valid YAML double-quoted scalar syntax.
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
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
    InspectContainerPackages(ResourceId),
    ReadCompose(ResourceId),
    WriteCompose(ComposeWrite),
    RemoteCompose(ResourceId, RemoteComposeAction),
    ComposeUp(ProjectRef, Vec<String>),
    ComposeDown(ProjectRef),
    ComposePull(ProjectRef),
    ComposeStart(ProjectRef),
    ComposeStop(ProjectRef),
    ComposeRestart(ProjectRef),
    ComposeDownVolumes(ProjectRef),
    CreateRemoteStack(RemoteStackSpec),
    CreateRemoteStackFile(RemoteStackFile),
    DeleteRemoteStack(ResourceId),
    Apply(ManifestRef),
    Scale(ResourceId, u32),
    RolloutRestart(ResourceId),
    RolloutUndo(ResourceId),
    /// Container, image, volume or network removal.
    RemoveResource(ResourceId, RemoveOpts),
    Pause(ResourceId),
    Unpause(ResourceId),
    /// Image reference; progress is streamed as `CommandOutput`.
    PullImage(String),
    /// Removes one `repo:tag` reference of an image.
    UntagImage(ResourceId, String),
    RunContainer(RunSpec),
    ReadContainerConfig(ResourceId),
    EditContainer(ResourceId, Box<ContainerEdit>),
    CreateVolume(VolumeSpec),
    CreateNetwork(NetworkSpec),
    /// `(network, container)`.
    ConnectNetwork(ResourceId, ResourceId),
    /// `(network, container)`.
    DisconnectNetwork(ResourceId, ResourceId),
    DiskUsage,
    Prune(PruneOpts),
}

impl Command {
    /// The resource the command acts on, if addressed directly.
    pub fn target(&self) -> Option<&ResourceId> {
        match self {
            Command::Start(id)
            | Command::Stop(id)
            | Command::Restart(id)
            | Command::ReadCompose(id)
            | Command::ReadContainerConfig(id)
            | Command::EditContainer(id, _)
            | Command::RemoteCompose(id, _)
            | Command::DeleteRemoteStack(id)
            | Command::Remove(id)
            | Command::RemoveResource(id, _)
            | Command::Pause(id)
            | Command::Unpause(id)
            | Command::UntagImage(id, _)
            | Command::ConnectNetwork(id, _)
            | Command::DisconnectNetwork(id, _)
            | Command::Exec(id, _)
            | Command::FollowLogs(id, _)
            | Command::UnfollowLogs(id)
            | Command::ListContainerDir(id, _)
            | Command::ReadContainerFile(id, _)
            | Command::InspectContainerPackages(id)
            | Command::Scale(id, _)
            | Command::RolloutRestart(id)
            | Command::RolloutUndo(id) => Some(id),
            Command::WriteCompose(write) => Some(&write.project),
            Command::CreateRemoteStackFile(file) => Some(&file.project),
            Command::ExecInput(..)
            | Command::ExecResize(..)
            | Command::ExecClose(_)
            | Command::ComposeUp(..)
            | Command::ComposeDown(_)
            | Command::ComposePull(_)
            | Command::ComposeStart(_)
            | Command::ComposeStop(_)
            | Command::ComposeRestart(_)
            | Command::ComposeDownVolumes(_)
            | Command::CreateRemoteStack(_)
            | Command::Apply(_)
            | Command::PullImage(_)
            | Command::RunContainer(_)
            | Command::CreateVolume(_)
            | Command::CreateNetwork(_)
            | Command::DiskUsage
            | Command::Prune(_) => None,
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
    fn exec_opts_without_user_still_parse_and_skip_absent_user() {
        let legacy = r#"{"session":7,"cmd":["/bin/sh"],"tty":true}"#;
        let opts: ExecOpts = serde_json::from_str(legacy).unwrap();
        assert_eq!(opts.user, None);
        assert_eq!(opts.cmd, ["/bin/sh"]);
        assert!(!serde_json::to_string(&opts).unwrap().contains("user"));
        let with_user = ExecOpts {
            user: Some("root".into()),
            ..opts
        };
        let text = serde_json::to_string(&with_user).unwrap();
        assert_eq!(
            serde_json::from_str::<ExecOpts>(&text)
                .unwrap()
                .user
                .as_deref(),
            Some("root")
        );
    }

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
            Command::InspectContainerPackages(container.clone()),
        ] {
            assert_eq!(cmd.target(), Some(&container));
            let json = serde_json::to_string(&cmd).unwrap();
            assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), cmd);
        }
    }

    #[test]
    fn stack_commands_redact_debug_and_roundtrip() {
        let project = ResourceId::new(
            &BackendId("docker:ssh://rocky".into()),
            ResourceKind::ComposeProject,
            "my-stack",
        );
        let p = ProjectRef {
            name: "my-stack".into(),
            files: vec![PathBuf::from("/tmp/compose.yaml")],
            workdir: PathBuf::from("/tmp"),
        };
        for cmd in [
            Command::ComposePull(p.clone()),
            Command::ComposeStart(p.clone()),
            Command::ComposeStop(p.clone()),
            Command::ComposeRestart(p.clone()),
            Command::ComposeDownVolumes(p),
        ] {
            assert_eq!(cmd.target(), None);
            let json = serde_json::to_string(&cmd).unwrap();
            assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), cmd);
        }

        for action in [
            RemoteComposeAction::DownVolumes,
            RemoteComposeAction::Pull,
            RemoteComposeAction::Start,
            RemoteComposeAction::Stop,
            RemoteComposeAction::Restart,
        ] {
            let cmd = Command::RemoteCompose(project.clone(), action);
            assert_eq!(cmd.target(), Some(&project));
            let json = serde_json::to_string(&cmd).unwrap();
            assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), cmd);
        }

        let spec = RemoteStackSpec {
            project: "my-stack".into(),
            workdir: "/app/data/stacks/my-stack".into(),
            compose_file: "compose.yaml".into(),
            compose_content: "SUPER_SECRET_YAML_TOKEN".into(),
            env_content: Some("DB_PASSWORD=SECRET_ENV_VALUE".into()),
            start_after_create: true,
        };
        let dbg_spec = format!("{spec:?}");
        assert!(!dbg_spec.contains("SUPER_SECRET_YAML_TOKEN"));
        assert!(!dbg_spec.contains("SECRET_ENV_VALUE"));
        assert!(dbg_spec.contains("compose_bytes"));
        assert!(dbg_spec.contains("env_bytes"));
        let cmd = Command::CreateRemoteStack(spec);
        assert_eq!(cmd.target(), None);
        let json = serde_json::to_string(&cmd).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), cmd);

        let sibling = RemoteStackFile {
            project: project.clone(),
            filename: ".env".into(),
            content: "TOP_SECRET_KEY=123".into(),
        };
        let dbg_file = format!("{sibling:?}");
        assert!(!dbg_file.contains("TOP_SECRET_KEY"));
        assert!(dbg_file.contains("content_bytes"));
        let file_cmd = Command::CreateRemoteStackFile(sibling);
        assert_eq!(file_cmd.target(), Some(&project));
        let json = serde_json::to_string(&file_cmd).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), file_cmd);

        let del_cmd = Command::DeleteRemoteStack(project.clone());
        assert_eq!(del_cmd.target(), Some(&project));
        let json = serde_json::to_string(&del_cmd).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), del_cmd);
    }

    fn container_id(key: &str) -> ResourceId {
        ResourceId::new(
            &BackendId("docker:local".into()),
            ResourceKind::Container,
            key,
        )
    }

    #[test]
    fn lifecycle_commands_target_and_roundtrip() {
        let c = container_id("c1");
        let net = ResourceId::new(
            &BackendId("docker:local".into()),
            ResourceKind::Network,
            "front",
        );
        let image = ResourceId::new(
            &BackendId("docker:local".into()),
            ResourceKind::Image,
            "sha256:abc",
        );
        let targeted = [
            Command::RemoveResource(c.clone(), RemoveOpts::default()),
            Command::Pause(c.clone()),
            Command::Unpause(c.clone()),
            Command::UntagImage(image.clone(), "app:1".into()),
            Command::ConnectNetwork(net.clone(), c.clone()),
            Command::DisconnectNetwork(net.clone(), c.clone()),
        ];
        let expected = [&c, &c, &c, &image, &net, &net];
        for (cmd, want) in targeted.iter().zip(expected) {
            assert_eq!(cmd.target(), Some(want));
            let json = serde_json::to_string(cmd).unwrap();
            assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), *cmd);
        }

        let untargeted = [
            Command::PullImage("nginx:1.27".into()),
            Command::RunContainer(RunSpec {
                image: "nginx:1.27".into(),
                name: Some("web".into()),
                ports: vec!["8080:80".into()],
                env: vec![],
                volumes: vec![],
                restart: None,
                command: vec![],
            }),
            Command::CreateVolume(VolumeSpec {
                name: "data".into(),
                driver: None,
                labels: BTreeMap::new(),
            }),
            Command::CreateNetwork(NetworkSpec {
                name: "front".into(),
                driver: Some("bridge".into()),
                internal: true,
            }),
            Command::DiskUsage,
            Command::Prune(PruneOpts {
                containers: true,
                ..PruneOpts::default()
            }),
        ];
        for cmd in untargeted {
            assert_eq!(cmd.target(), None);
            let json = serde_json::to_string(&cmd).unwrap();
            assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), cmd);
        }
    }

    #[test]
    fn run_spec_debug_hides_env_values() {
        let spec = RunSpec {
            image: "app:1".into(),
            name: None,
            ports: vec![],
            env: vec!["DB_PASSWORD=TOP_SECRET_VALUE".into(), "FLAG".into()],
            volumes: vec![],
            restart: None,
            command: vec!["--token=HIDDEN_ARG".into()],
        };
        let dbg = format!("{spec:?}");
        assert!(dbg.contains("DB_PASSWORD"));
        assert!(!dbg.contains("TOP_SECRET_VALUE"));
        assert!(!dbg.contains("HIDDEN_ARG"));
        let cmd = Command::RunContainer(spec);
        assert!(!format!("{cmd:?}").contains("TOP_SECRET_VALUE"));
    }

    fn valid_run() -> RunSpec {
        RunSpec {
            image: "nginx:1.27".into(),
            name: Some("web-1".into()),
            ports: vec![
                "8080:80".into(),
                "127.0.0.1:8443:443/udp".into(),
                "9000".into(),
            ],
            env: vec!["KEY=VALUE".into(), "EMPTY=".into()],
            volumes: vec![
                "data:/data".into(),
                "/srv/www:/usr/share/nginx/html:ro".into(),
            ],
            restart: Some("unless-stopped".into()),
            command: vec![],
        }
    }

    #[test]
    fn run_spec_validate_accepts_good_spec() {
        assert_eq!(valid_run().validate(), Ok(()));
        let bare = RunSpec {
            image: "alpine".into(),
            name: None,
            ports: vec![],
            env: vec![],
            volumes: vec![],
            restart: None,
            command: vec![],
        };
        assert_eq!(bare.validate(), Ok(()));
    }

    #[test]
    fn run_spec_validate_rejects_bad_fields() {
        type Mutation = Box<dyn Fn(&mut RunSpec)>;
        let cases: Vec<(&str, Mutation)> = vec![
            ("empty image", Box::new(|s| s.image.clear())),
            ("image whitespace", Box::new(|s| s.image = "a b".into())),
            ("bad name", Box::new(|s| s.name = Some("-web".into()))),
            ("name with slash", Box::new(|s| s.name = Some("a/b".into()))),
            ("port zero", Box::new(|s| s.ports = vec!["0:80".into()])),
            (
                "port too big",
                Box::new(|s| s.ports = vec!["70000:80".into()]),
            ),
            (
                "port proto",
                Box::new(|s| s.ports = vec!["80:80/icmp".into()]),
            ),
            ("port shape", Box::new(|s| s.ports = vec!["a:b:c:d".into()])),
            ("env no equals", Box::new(|s| s.env = vec!["NOPE".into()])),
            ("env empty key", Box::new(|s| s.env = vec!["=x".into()])),
            ("env space key", Box::new(|s| s.env = vec!["A B=1".into()])),
            (
                "volume relative dst",
                Box::new(|s| s.volumes = vec!["data:data".into()]),
            ),
            (
                "volume bad mode",
                Box::new(|s| s.volumes = vec!["data:/d:rwx".into()]),
            ),
            (
                "volume one part",
                Box::new(|s| s.volumes = vec!["data".into()]),
            ),
            (
                "restart unknown",
                Box::new(|s| s.restart = Some("sometimes".into())),
            ),
        ];
        for (label, mutate) in cases {
            let mut spec = valid_run();
            mutate(&mut spec);
            assert!(spec.validate().is_err(), "{label} should be rejected");
        }
    }

    #[test]
    fn volume_and_network_specs_validate_names() {
        let ok = VolumeSpec {
            name: "pg_data.1".into(),
            driver: None,
            labels: BTreeMap::new(),
        };
        assert_eq!(ok.validate(), Ok(()));
        let bad = VolumeSpec {
            name: "_hidden".into(),
            ..ok.clone()
        };
        assert!(bad.validate().is_err());
        let empty = VolumeSpec {
            name: String::new(),
            ..ok
        };
        assert!(empty.validate().is_err());

        let net = NetworkSpec {
            name: "front-end".into(),
            driver: None,
            internal: false,
        };
        assert_eq!(net.validate(), Ok(()));
        let bad_net = NetworkSpec {
            name: "front end".into(),
            ..net
        };
        assert!(bad_net.validate().is_err());
    }

    #[test]
    fn to_compose_service_renders_sections_and_quotes_values() {
        let mut spec = valid_run();
        spec.env = vec!["MODE=a: b".into(), "EMPTY=".into(), "PORT=8080".into()];
        spec.command = vec!["nginx".into(), "-g".into(), "daemon off;".into()];
        let yaml = spec.to_compose_service("web");
        let expected = [
            "services:",
            "  web:",
            "    image: nginx:1.27",
            "    container_name: web-1",
            "    ports:",
            "      - \"8080:80\"",
            "      - \"127.0.0.1:8443:443/udp\"",
            "      - \"9000\"",
            "    environment:",
            "      MODE: \"a: b\"",
            "      EMPTY: \"\"",
            "      PORT: \"8080\"",
            "    volumes:",
            "      - \"data:/data\"",
            "      - \"/srv/www:/usr/share/nginx/html:ro\"",
            "    restart: unless-stopped",
            "    command: [\"nginx\", \"-g\", \"daemon off;\"]",
            "",
        ]
        .join("\n");
        assert_eq!(yaml, expected);
    }

    #[test]
    fn to_compose_service_omits_empty_sections() {
        let spec = RunSpec {
            image: "alpine:3.20".into(),
            name: None,
            ports: vec![],
            env: vec![],
            volumes: vec![],
            restart: None,
            command: vec![],
        };
        assert_eq!(
            spec.to_compose_service("job"),
            "services:\n  job:\n    image: alpine:3.20\n"
        );
    }

    #[test]
    fn parse_port_spec_handles_all_forms() {
        let p = parse_port_spec("127.0.0.1:8443:443/udp").unwrap();
        assert_eq!(p.ip.as_deref(), Some("127.0.0.1"));
        assert_eq!((p.host, p.container, p.proto), (Some(8443), 443, "udp"));
        let p = parse_port_spec("9000").unwrap();
        assert_eq!((p.host, p.container, p.proto), (None, 9000, "tcp"));
        assert!(parse_port_spec(":80:80").is_err());
    }
}
