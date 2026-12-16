//! `FakeBackend`: serves fixture data (the mockup screen) so the UI runs without Docker or a
//! cluster. Also acts as the reference implementation of the [`Backend`] contract.

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::mpsc;

use crate::backend::Backend;
use crate::command::{Command, CommandEnvelope, ProjectRef};
use crate::event::{
    BackendError, BackendEvent, ConnState, ContainerEntry, ContainerEntryKind, ContainerFile,
    ContainerFilesResponse, ContainerListing, EventSink, LifecycleEvent, LogLine, ResourceSnapshot,
    SinkClosed, StatsSample,
};
use crate::health::Health;
use crate::ids::{BackendId, CommandId, ExecSessionId, ResourceId, ResourceKind};

const MOCKUP_JSON: &str = include_str!("../fixtures/mockup.json");

/// Errors while loading a fixture.
#[derive(Debug, Error)]
pub enum FakeError {
    #[error("invalid fixture json: {0}")]
    Parse(#[from] serde_json::Error),
}

/// Top-level fixture document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fixture {
    pub backends: Vec<FakeBackendData>,
}

/// Fixture data for one backend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FakeBackendData {
    pub id: BackendId,
    pub connection: ConnState,
    /// Parents listed before children.
    pub resources: Vec<ResourceSnapshot>,
    #[serde(default)]
    pub logs: Vec<FakeLog>,
    #[serde(default)]
    pub stats: Vec<FakeStats>,
    #[serde(default)]
    pub lifecycle: Vec<FakeLifecycle>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FakeLog {
    pub resource: ResourceId,
    pub line: LogLine,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FakeStats {
    pub resource: ResourceId,
    pub samples: Vec<StatsSample>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FakeLifecycle {
    pub resource: ResourceId,
    pub event: LifecycleEvent,
}

/// Behaviour switches for [`FakeBackend`].
#[derive(Debug, Clone, Copy, Default)]
pub struct FakeOptions {
    /// Emit a jittered stats sample for every running container at this interval.
    /// `None` disables ticking (use in tests).
    pub stats_interval: Option<Duration>,
}

pub struct FakeBackend {
    id: BackendId,
    data: FakeBackendData,
    opts: FakeOptions,
}

impl FakeBackend {
    pub fn new(data: FakeBackendData, opts: FakeOptions) -> Self {
        Self {
            id: data.id.clone(),
            data,
            opts,
        }
    }

    /// Parses a fixture document and builds one backend per entry.
    pub fn load_all(fixture_json: &str, opts: FakeOptions) -> Result<Vec<FakeBackend>, FakeError> {
        let fixture: Fixture = serde_json::from_str(fixture_json)?;
        Ok(fixture
            .backends
            .into_iter()
            .map(|d| FakeBackend::new(d, opts))
            .collect())
    }

    /// The embedded mockup fixture (a Docker backend and a Kubernetes backend).
    pub fn mockup(opts: FakeOptions) -> Vec<FakeBackend> {
        // Invariant: the embedded fixture is valid; `mockup_fixture_parses` guards it.
        Self::load_all(MOCKUP_JSON, opts).expect("embedded mockup fixture is valid")
    }

    pub fn data(&self) -> &FakeBackendData {
        &self.data
    }

    /// Shifts container `started_at` and `finished_at` details so the latest one is `now`.
    /// Keeps the simulated exits recent however long ago the fixture was written.
    pub fn with_recent_times(mut self, now: jiff::Timestamp) -> Self {
        const KEYS: [&str; 2] = ["started_at", "finished_at"];
        let stamp = |v: &serde_json::Value| v.as_str()?.parse::<jiff::Timestamp>().ok();
        let latest = self
            .data
            .resources
            .iter()
            .flat_map(|r| KEYS.iter().filter_map(|k| r.detail.get(*k).and_then(stamp)))
            .max();
        let Some(shift) = latest.and_then(|l| now.since(l).ok()) else {
            return self;
        };
        for r in &mut self.data.resources {
            for key in KEYS {
                if let Some(at) = r.detail.get(key).and_then(stamp)
                    && let Ok(moved) = at.checked_add(shift)
                {
                    r.detail[key] = serde_json::Value::String(moved.to_string());
                }
            }
        }
        for entry in &mut self.data.lifecycle {
            if let Ok(moved) = entry.event.at.checked_add(shift) {
                entry.event.at = moved;
            }
        }
        self
    }

    /// Applies a command to `state` and returns the events to publish before `CommandDone`.
    fn apply_command(
        &self,
        state: &mut HashMap<ResourceId, ResourceSnapshot>,
        cmd_id: CommandId,
        cmd: &Command,
    ) -> Result<Vec<BackendEvent>, BackendError> {
        match cmd {
            Command::ComposeUp(project, services) => {
                return self.compose_up(state, cmd_id, project, services);
            }
            Command::ComposeDown(project) => return self.compose_down(state, cmd_id, project),
            Command::ListContainerDir(target, path) | Command::ReadContainerFile(target, path) => {
                if target.kind != ResourceKind::Container {
                    return Err(BackendError::Unsupported(
                        "Container files are only available for containers".into(),
                    ));
                }
                if target.backend != self.id || !state.contains_key(target) {
                    return Err(BackendError::NotFound(target.clone()));
                }
                let name = &state[target].name;
                let response = if matches!(cmd, Command::ListContainerDir(..)) {
                    fake_container_listing(name, path)?
                } else {
                    fake_container_file(name, path)?
                };
                return Ok(vec![BackendEvent::ContainerFiles(cmd_id, response)]);
            }
            _ => {}
        }
        let Some(target) = cmd.target() else {
            return Err(BackendError::Unsupported(
                "this command is not simulated".into(),
            ));
        };
        if target.backend != self.id || !state.contains_key(target) {
            return Err(BackendError::NotFound(target.clone()));
        }
        match cmd {
            Command::Start(id) => {
                let current = &state[id].health;
                if matches!(
                    current,
                    Health::Running | Health::Healthy | Health::Starting
                ) {
                    return Ok(Vec::new());
                }
                set_container_health(state, id, Health::Running)
            }
            Command::Restart(id) => set_container_health(state, id, Health::Running),
            Command::Stop(id) => set_container_health(
                state,
                id,
                Health::Exited {
                    code: 0,
                    oom: false,
                },
            ),
            Command::Remove(id) => {
                let mut doomed = vec![id.clone()];
                let mut i = 0;
                while i < doomed.len() {
                    let parent = doomed[i].clone();
                    doomed.extend(
                        state
                            .values()
                            .filter(|s| s.parent.as_ref() == Some(&parent))
                            .map(|s| s.id.clone()),
                    );
                    i += 1;
                }
                for d in &doomed {
                    state.remove(d);
                }
                Ok(vec![BackendEvent::Removed(id.clone())])
            }
            Command::Scale(id, n) => {
                let snap = deployment_mut(state, id)?;
                set_detail(snap, "replicas", (*n).into());
                set_detail(snap, "ready", (*n).into());
                snap.health = Health::Healthy;
                Ok(vec![BackendEvent::Upsert(snap.clone())])
            }
            Command::RolloutRestart(id) => {
                let mut events = Vec::new();
                let snap = deployment_mut(state, id)?;
                let replicas = snap.detail.get("replicas").cloned().unwrap_or(0.into());
                set_detail(snap, "ready", replicas);
                snap.health = Health::Healthy;
                events.push(BackendEvent::Upsert(snap.clone()));
                let owned: Vec<ResourceId> = state
                    .values()
                    .filter(|s| {
                        s.id.kind == ResourceKind::Pod
                            && matches!(s.health, Health::CrashLoop { .. })
                            && s.detail.get("owner").and_then(|o| o.as_str()) == Some(&id.key)
                    })
                    .map(|s| s.id.clone())
                    .collect();
                for pod in owned {
                    if let Some(p) = state.get_mut(&pod) {
                        p.health = Health::Running;
                        events.push(BackendEvent::Upsert(p.clone()));
                    }
                }
                Ok(events)
            }
            _ => Err(BackendError::Unsupported(format!("{cmd:?}"))),
        }
    }

    fn compose_up(
        &self,
        state: &mut HashMap<ResourceId, ResourceSnapshot>,
        cmd_id: CommandId,
        project: &ProjectRef,
        requested: &[String],
    ) -> Result<Vec<BackendEvent>, BackendError> {
        let project_template = self
            .data
            .resources
            .iter()
            .find(|r| r.id.kind == ResourceKind::ComposeProject && r.name == project.name)
            .ok_or_else(|| {
                BackendError::NotFound(ResourceId::new(
                    &self.id,
                    ResourceKind::ComposeProject,
                    &project.name,
                ))
            })?;
        let project_id = project_template.id.clone();
        let services: Vec<_> = self
            .data
            .resources
            .iter()
            .filter(|r| {
                r.id.kind == ResourceKind::ComposeService && r.parent.as_ref() == Some(&project_id)
            })
            .collect();

        let selected: Vec<_> = if requested.is_empty() {
            services.clone()
        } else {
            let mut selected = Vec::with_capacity(requested.len());
            for name in requested {
                let Some(service) = services.iter().find(|service| service.name == *name) else {
                    return Err(BackendError::NotFound(ResourceId::new(
                        &self.id,
                        ResourceKind::ComposeService,
                        format!("{}/{}", project.name, name),
                    )));
                };
                if !selected
                    .iter()
                    .any(|existing: &&ResourceSnapshot| existing.id == service.id)
                {
                    selected.push(*service);
                }
            }
            selected
        };

        let mut restored = Vec::with_capacity(1 + selected.len() * 2);
        let mut project_snapshot = project_template.clone();
        let mut ready = 0u32;
        let mut want = 0u32;
        for service in &services {
            if selected.iter().any(|s| s.id == service.id) {
                ready += 1;
                want += 1;
            } else if let Some(existing) = state.get(&service.id) {
                want += 1;
                if matches!(existing.health, Health::Running | Health::Healthy) {
                    ready += 1;
                }
            }
        }
        project_snapshot.health = if want > 0 && ready == want {
            Health::Running
        } else {
            Health::Degraded { ready, want }
        };
        restored.push(project_snapshot);
        for service in selected {
            let mut service_snapshot = service.clone();
            service_snapshot.health = Health::Running;
            restored.push(service_snapshot);
            restored.extend(
                self.data
                    .resources
                    .iter()
                    .filter(|r| {
                        r.id.kind == ResourceKind::Container
                            && r.parent.as_ref() == Some(&service.id)
                    })
                    .cloned()
                    .map(|mut container| {
                        container.health = Health::Running;
                        set_detail(&mut container, "running", true.into());
                        set_detail(&mut container, "oom_killed", false.into());
                        set_detail(&mut container, "exit_code", 0.into());
                        set_detail(&mut container, "restart_count", 0.into());
                        set_detail(
                            &mut container,
                            "started_at",
                            jiff::Timestamp::now().to_string().into(),
                        );
                        if let Some(o) = container.detail.as_object_mut() {
                            o.remove("finished_at");
                        }
                        container
                    }),
            );
        }

        let mut events = Vec::new();
        let container_count = restored
            .iter()
            .filter(|s| s.id.kind == ResourceKind::Container)
            .count();
        let mut cli_out = format!(
            "[+] Running {total}/{total}\n \u{2714} Network {name}_default  Created\n",
            total = container_count + 1,
            name = project.name
        );
        for snapshot in &restored {
            if snapshot.id.kind == ResourceKind::Container {
                let verb = if state.contains_key(&snapshot.id) {
                    "Recreated"
                } else {
                    "Started"
                };
                cli_out.push_str(&format!(" \u{2714} Container {}  {verb}\n", snapshot.name));
            }
        }
        events.push(BackendEvent::CommandOutput(cmd_id, cli_out.into_bytes()));
        for snapshot in restored {
            let id = snapshot.id.clone();
            state.insert(id.clone(), snapshot.clone());
            events.push(BackendEvent::Upsert(snapshot));
            if id.kind == ResourceKind::Container {
                events.push(BackendEvent::Log(
                    id,
                    LogLine {
                        at: jiff::Timestamp::now(),
                        stream: crate::event::LogStream::System,
                        level: crate::event::LogLevel::Info,
                        tag: Some("DEMO".into()),
                        text: "Compose up simulated · container running".into(),
                    },
                ));
            }
        }
        Ok(events)
    }

    fn compose_down(
        &self,
        state: &mut HashMap<ResourceId, ResourceSnapshot>,
        cmd_id: CommandId,
        project: &ProjectRef,
    ) -> Result<Vec<BackendEvent>, BackendError> {
        let project_id = self
            .data
            .resources
            .iter()
            .find(|r| r.id.kind == ResourceKind::ComposeProject && r.name == project.name)
            .map(|r| r.id.clone())
            .ok_or_else(|| {
                BackendError::NotFound(ResourceId::new(
                    &self.id,
                    ResourceKind::ComposeProject,
                    &project.name,
                ))
            })?;
        if !state.contains_key(&project_id) {
            return Ok(Vec::new());
        }
        let mut containers: Vec<String> = state
            .values()
            .filter(|s| {
                s.id.kind == ResourceKind::Container
                    && s.parent
                        .as_ref()
                        .and_then(|svc| state.get(svc))
                        .is_some_and(|svc| svc.parent.as_ref() == Some(&project_id))
            })
            .map(|s| s.name.clone())
            .collect();
        containers.sort();
        let total = containers.len() + 1;
        let mut cli_out = format!("[+] Running {total}/{total}\n");
        for name in containers {
            cli_out.push_str(&format!(" \u{2714} Container {name}  Removed\n"));
        }
        cli_out.push_str(&format!(
            " \u{2714} Network {}_default  Removed\n",
            project.name
        ));
        let mut events = vec![BackendEvent::CommandOutput(cmd_id, cli_out.into_bytes())];
        events.extend(self.apply_command(state, cmd_id, &Command::Remove(project_id))?);
        Ok(events)
    }

    fn tick_samples(
        &self,
        state: &HashMap<ResourceId, ResourceSnapshot>,
        base: &HashMap<ResourceId, StatsSample>,
        n: u64,
    ) -> Vec<BackendEvent> {
        let mut ids: Vec<&ResourceId> = state
            .values()
            .filter(|s| {
                s.id.kind == ResourceKind::Container
                    && matches!(s.health, Health::Running | Health::Healthy)
            })
            .map(|s| &s.id)
            .collect();
        ids.sort();
        ids.into_iter()
            .enumerate()
            .filter_map(|(idx, id)| {
                let b = base.get(id)?;
                // Deterministic jitter in -5..=5.
                let j = ((n * 7 + idx as u64 * 3) % 11) as i64 - 5;
                let mem = (b.mem_bytes as i64 + j * 256 * 1024).max(0) as u64;
                let sample = StatsSample {
                    at: jiff::Timestamp::now(),
                    cpu_percent: (b.cpu_percent + j as f32 * 0.4).max(0.0),
                    mem_bytes: mem,
                    mem_limit_bytes: b.mem_limit_bytes,
                    net_rx_bytes: b.net_rx_bytes + n * 18_400,
                    net_tx_bytes: b.net_tx_bytes + n * 9_200,
                };
                Some(BackendEvent::Stats(id.clone(), sample))
            })
            .collect()
    }

    async fn publish_initial(&self, events: &EventSink) -> Result<(), SinkClosed> {
        events
            .send(BackendEvent::Connection(
                self.id.clone(),
                self.data.connection.clone(),
            ))
            .await?;
        for r in &self.data.resources {
            events.send(BackendEvent::Upsert(r.clone())).await?;
        }
        for l in &self.data.logs {
            events.send_lossy(BackendEvent::Log(l.resource.clone(), l.line.clone()));
        }
        for s in &self.data.stats {
            for sample in &s.samples {
                events.send_lossy(BackendEvent::Stats(s.resource.clone(), sample.clone()));
            }
        }
        for entry in &self.data.lifecycle {
            events
                .send(BackendEvent::Lifecycle(
                    entry.resource.clone(),
                    entry.event.clone(),
                ))
                .await?;
        }
        Ok(())
    }
}

/// A deliberately small line editor and command set. It never invokes a process.
struct FakeShell {
    target: ResourceId,
    line: Vec<u8>,
}

impl FakeShell {
    fn new(target: ResourceId) -> Self {
        Self {
            target,
            line: Vec::new(),
        }
    }
    fn prompt() -> &'static str {
        "dockyard@simulated:/app$ "
    }

    fn input(&mut self, bytes: &[u8]) -> (Vec<u8>, bool) {
        let mut out = Vec::new();
        let mut closed = false;
        for &byte in bytes {
            match byte {
                0x03 => {
                    // Ctrl-C
                    out.extend_from_slice(b"^C\r\n");
                    self.line.clear();
                    out.extend_from_slice(Self::prompt().as_bytes());
                }
                0x04 if self.line.is_empty() => {
                    out.extend_from_slice(b"logout\r\n");
                    closed = true;
                    break;
                }
                b'\r' | b'\n' => {
                    out.extend_from_slice(b"\r\n");
                    let line = String::from_utf8_lossy(&self.line).trim().to_owned();
                    self.line.clear();
                    if line == "exit" {
                        out.extend_from_slice(b"logout\r\n");
                        closed = true;
                        break;
                    }
                    match line.as_str() {
                        "" => (),
                        "help" => out.extend_from_slice(
                            b"Simulated commands: help, echo TEXT, clear, pwd, whoami, exit\r\n",
                        ),
                        "pwd" => out.extend_from_slice(b"/app\r\n"),
                        "whoami" => out.extend_from_slice(b"dockyard\r\n"),
                        "clear" => out.extend_from_slice(b"\x1b[2J\x1b[H"),
                        _ if line == "echo" => out.extend_from_slice(b"\r\n"),
                        _ if line.starts_with("echo ") => {
                            out.extend_from_slice(&line.as_bytes()[5..]);
                            out.extend_from_slice(b"\r\n");
                        }
                        _ => {
                            out.extend_from_slice(
                                b"dockyard: command is not available in the simulated shell\r\n",
                            );
                        }
                    }
                    if !closed {
                        out.extend_from_slice(Self::prompt().as_bytes());
                    }
                }
                0x08 | 0x7f => {
                    if self.line.pop().is_some() {
                        out.extend_from_slice(b"\x08 \x08");
                    }
                }
                0x00..=0x1f => (),
                _ => {
                    self.line.push(byte);
                    out.push(byte);
                }
            }
        }
        (out, closed)
    }
}

enum FakeNode {
    Directory,
    File(Vec<u8>),
    Symlink(&'static str),
}

fn fake_filesystem(container_name: &str) -> Vec<(&'static str, FakeNode)> {
    vec![
        ("/app", FakeNode::Directory),
        ("/app/src", FakeNode::Directory),
        ("/etc", FakeNode::Directory),
        ("/var", FakeNode::Directory),
        ("/var/log", FakeNode::Directory),
        (
            "/app/README.md",
            FakeNode::File(
                format!(
                    "# {container_name}\n\nDockyard's simulated container file browser fixture.\n"
                )
                .into_bytes(),
            ),
        ),
        (
            "/app/config.yml",
            FakeNode::File(b"server:\n  port: 8080\nlogging:\n  level: info\n".to_vec()),
        ),
        (
            "/app/src/main.js",
            FakeNode::File(b"console.log('Dockyard simulated container');\n".to_vec()),
        ),
        (
            "/etc/hostname",
            FakeNode::File(format!("{container_name}\n").into_bytes()),
        ),
        (
            "/var/log/app.log",
            FakeNode::File(
                b"info: simulated application started\ninfo: listening on :8080\n".to_vec(),
            ),
        ),
        (
            "/app/logo.bin",
            FakeNode::File(vec![
                0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0xff, 0xfe, 0x00, 0x80,
            ]),
        ),
        ("/app/current", FakeNode::Symlink("/app")),
    ]
}

const FAKE_MAX_PATH_BYTES: usize = 4096;
const FAKE_MAX_NAME_BYTES: usize = 255;

fn normalize_fake_container_path(path: &str) -> Result<String, String> {
    if path.is_empty() {
        return Err("Container path is empty".into());
    }
    if path.contains('\0') {
        return Err("Container path contains a NUL byte".into());
    }
    if !path.starts_with('/') {
        return Err("Container path must be absolute".into());
    }
    if path.len() > FAKE_MAX_PATH_BYTES {
        return Err("Container path is too long".into());
    }
    let mut segments = Vec::new();
    for segment in path.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." {
            return Err("Container path may not contain '.' or '..' segments".into());
        }
        if segment.len() > FAKE_MAX_NAME_BYTES {
            return Err("Container path segment is too long".into());
        }
        segments.push(segment);
    }
    if segments.is_empty() {
        Ok("/".into())
    } else {
        Ok(format!("/{}", segments.join("/")))
    }
}

fn fake_container_listing(
    container_name: &str,
    path: &str,
) -> Result<ContainerFilesResponse, BackendError> {
    let path = normalize_fake_container_path(path).map_err(BackendError::Failed)?;
    let filesystem = fake_filesystem(container_name);
    if path != "/" {
        match filesystem.iter().find(|(entry, _)| *entry == path) {
            Some((_, FakeNode::Directory)) => {}
            Some(_) => {
                return Err(BackendError::Failed(format!(
                    "Path is not a directory: {path}"
                )));
            }
            None => {
                return Err(BackendError::Failed(format!(
                    "Path not found in container: {path}"
                )));
            }
        }
    }
    let prefix = if path == "/" {
        "/".to_owned()
    } else {
        format!("{path}/")
    };
    let mut entries = Vec::new();
    for (entry_path, node) in &filesystem {
        let Some(rest) = entry_path.strip_prefix(&prefix) else {
            continue;
        };
        if rest.is_empty() || rest.contains('/') {
            continue;
        }
        let (kind, size, link_target) = match node {
            FakeNode::Directory => (ContainerEntryKind::Directory, 0, None),
            FakeNode::File(bytes) => (ContainerEntryKind::File, bytes.len() as u64, None),
            FakeNode::Symlink(target) => {
                (ContainerEntryKind::Symlink, 0, Some((*target).to_owned()))
            }
        };
        entries.push(ContainerEntry {
            name: rest.to_owned(),
            path: (*entry_path).to_owned(),
            kind,
            size,
            link_target,
        });
    }
    entries.sort_by(|a, b| {
        let a_not_dir = a.kind != ContainerEntryKind::Directory;
        let b_not_dir = b.kind != ContainerEntryKind::Directory;
        a_not_dir.cmp(&b_not_dir).then_with(|| a.name.cmp(&b.name))
    });
    Ok(ContainerFilesResponse::Listing(ContainerListing {
        path,
        entries,
        truncated: false,
    }))
}

fn fake_container_file(
    container_name: &str,
    path: &str,
) -> Result<ContainerFilesResponse, BackendError> {
    let path = normalize_fake_container_path(path).map_err(BackendError::Failed)?;
    if path == "/" {
        return Err(BackendError::Failed("Path is a directory: /".into()));
    }
    let filesystem = fake_filesystem(container_name);
    match filesystem.iter().find(|(entry, _)| *entry == path) {
        Some((_, FakeNode::File(bytes))) => Ok(ContainerFilesResponse::File(ContainerFile {
            size: bytes.len() as u64,
            bytes: bytes.clone(),
            path,
            truncated: false,
        })),
        Some((_, FakeNode::Directory)) => {
            Err(BackendError::Failed(format!("Path is a directory: {path}")))
        }
        Some((_, FakeNode::Symlink(_))) => Err(BackendError::Failed(format!(
            "Path is a symbolic link, not a regular file: {path}"
        ))),
        None => Err(BackendError::Failed(format!(
            "Path not found in container: {path}"
        ))),
    }
}

fn set_detail(snap: &mut ResourceSnapshot, key: &str, value: serde_json::Value) {
    if let Some(o) = snap.detail.as_object_mut() {
        o.insert(key.to_owned(), value);
    }
}

fn deployment_mut<'a>(
    state: &'a mut HashMap<ResourceId, ResourceSnapshot>,
    id: &ResourceId,
) -> Result<&'a mut ResourceSnapshot, BackendError> {
    match state.get_mut(id) {
        Some(s) if s.id.kind == ResourceKind::Deployment => Ok(s),
        Some(_) => Err(BackendError::Unsupported(
            "only deployments support this command".into(),
        )),
        None => Err(BackendError::NotFound(id.clone())),
    }
}

/// Sets a container's health and mirrors it to its compose service.
fn set_container_health(
    state: &mut HashMap<ResourceId, ResourceSnapshot>,
    id: &ResourceId,
    health: Health,
) -> Result<Vec<BackendEvent>, BackendError> {
    if id.kind != ResourceKind::Container {
        return Err(BackendError::Unsupported(
            "only containers support this command".into(),
        ));
    }
    let mut events = Vec::new();
    let mut parent = None;
    let running = matches!(
        &health,
        Health::Running | Health::Healthy | Health::Starting
    );
    if let Some(c) = state.get_mut(id) {
        c.health = health.clone();
        set_detail(c, "running", running.into());
        parent = c.parent.clone();
        events.push(BackendEvent::Upsert(c.clone()));
    }
    if let Some(p) = parent
        && p.kind == ResourceKind::ComposeService
        && let Some(svc) = state.get_mut(&p)
    {
        svc.health = health;
        events.push(BackendEvent::Upsert(svc.clone()));
    }
    Ok(events)
}

#[async_trait]
impl Backend for FakeBackend {
    fn id(&self) -> BackendId {
        self.id.clone()
    }

    async fn run(&self, events: EventSink, mut commands: mpsc::Receiver<CommandEnvelope>) {
        if self.publish_initial(&events).await.is_err() {
            return;
        }
        let mut state: HashMap<ResourceId, ResourceSnapshot> = self
            .data
            .resources
            .iter()
            .map(|r| (r.id.clone(), r.clone()))
            .collect();
        let base: HashMap<ResourceId, StatsSample> = self
            .data
            .stats
            .iter()
            .filter_map(|s| Some((s.resource.clone(), s.samples.last()?.clone())))
            .collect();
        let mut ticker = self
            .opts
            .stats_interval
            .map(|period| tokio::time::interval_at(tokio::time::Instant::now() + period, period));
        let mut n: u64 = 0;
        let mut shells: HashMap<ExecSessionId, FakeShell> = HashMap::new();
        loop {
            tokio::select! {
                cmd = commands.recv() => {
                    let Some(env) = cmd else { break };
                    if matches!(env.cmd, Command::Exec(..) | Command::ExecInput(..) | Command::ExecResize(..) | Command::ExecClose(..)) {
                        if !handle_shell_command(self, &env, &state, &events, &mut shells).await { return; }
                        continue;
                    }
                    let result = self.apply_command(&mut state, env.id, &env.cmd);
                    let done = match result {
                        Ok(evs) => {
                            for ev in evs {
                                if events.send(ev).await.is_err() {
                                    return;
                                }
                            }
                            let closed: Vec<_> = shells.iter().filter(|(_, s)| {
                                !state.contains_key(&s.target) ||
                                matches!(&env.cmd, Command::Stop(id) | Command::Restart(id) if *id == s.target)
                            }).map(|(id, _)| *id).collect();
                            for session in closed {
                                shells.remove(&session);
                                if events.send(BackendEvent::ExecClosed(session, Ok(()))).await.is_err() { return; }
                            }
                            Ok(())
                        }
                        Err(e) => Err(e),
                    };
                    if events.send(BackendEvent::CommandDone(env.id, done)).await.is_err() {
                        return;
                    }
                }
                () = async {
                    match ticker.as_mut() {
                        Some(t) => { t.tick().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    n += 1;
                    for ev in self.tick_samples(&state, &base, n) {
                        events.send_lossy(ev);
                    }
                }
            }
        }
        tracing::debug!(backend = %self.id, "fake backend stopped");
    }
}

/// Handles interactive commands separately from the backend's normal resource command path.
async fn handle_shell_command(
    backend: &FakeBackend,
    env: &CommandEnvelope,
    state: &HashMap<ResourceId, ResourceSnapshot>,
    events: &EventSink,
    shells: &mut HashMap<ExecSessionId, FakeShell>,
) -> bool {
    let result = match &env.cmd {
        Command::Exec(target, opts) => {
            if target.backend != backend.id || !state.contains_key(target) {
                Err(BackendError::NotFound(target.clone()))
            } else if target.kind != ResourceKind::Container {
                Err(BackendError::Unsupported(
                    "exec is only available for containers".into(),
                ))
            } else if !matches!(state[target].health, Health::Running | Health::Healthy) {
                Err(BackendError::Failed("container is not running".into()))
            } else if let std::collections::hash_map::Entry::Vacant(slot) =
                shells.entry(opts.session)
            {
                slot.insert(FakeShell::new(target.clone()));
                let output = format!(
                    "Dockyard simulated shell on {}. Type 'help' for available commands.\r\n{}",
                    state[target].name,
                    FakeShell::prompt()
                );
                if events
                    .send(BackendEvent::ExecOutput(opts.session, output.into_bytes()))
                    .await
                    .is_err()
                {
                    return false;
                }
                Ok(())
            } else {
                Err(BackendError::Failed("exec session already exists".into()))
            }
        }
        Command::ExecInput(session, bytes) => {
            if let Some(shell) = shells.get_mut(session) {
                let (output, closed) = shell.input(bytes);
                if !output.is_empty()
                    && events
                        .send(BackendEvent::ExecOutput(*session, output))
                        .await
                        .is_err()
                {
                    return false;
                }
                if closed {
                    shells.remove(session);
                    if events
                        .send(BackendEvent::ExecClosed(*session, Ok(())))
                        .await
                        .is_err()
                    {
                        return false;
                    }
                }
                Ok(())
            } else {
                Err(BackendError::Failed("exec session is not attached".into()))
            }
        }
        Command::ExecClose(session) => {
            if shells.remove(session).is_some() {
                if events
                    .send(BackendEvent::ExecClosed(*session, Ok(())))
                    .await
                    .is_err()
                {
                    return false;
                }
                Ok(())
            } else {
                Err(BackendError::Failed("exec session is not attached".into()))
            }
        }
        Command::ExecResize(session, _, _) => {
            if shells.contains_key(session) {
                Ok(())
            } else {
                Err(BackendError::Failed("exec session is not attached".into()))
            }
        }
        _ => return true,
    };
    if events
        .send(BackendEvent::CommandDone(env.id, result))
        .await
        .is_err()
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    #[test]
    fn recent_times_move_the_latest_fixture_time_to_now() {
        let now: jiff::Timestamp = "2030-01-01T00:00:00Z".parse().unwrap();
        let fake = FakeBackend::mockup(Default::default())
            .remove(0)
            .with_recent_times(now);
        let times: Vec<jiff::Timestamp> = fake
            .data()
            .resources
            .iter()
            .flat_map(|r| ["started_at", "finished_at"].map(|k| r.detail.get(k).cloned()))
            .flatten()
            .filter_map(|v| v.as_str()?.parse().ok())
            .collect();
        assert_eq!(times.iter().max(), Some(&now));
        assert!(times.iter().all(|t| *t <= now));
    }

    use std::sync::Arc;

    use super::*;
    use crate::ids::CommandId;
    use crate::store::{Store, StoreConfig, pump};

    const MIB: u64 = 1024 * 1024;

    fn docker() -> BackendId {
        BackendId("docker:local".into())
    }
    fn k8s() -> BackendId {
        BackendId("k8s:prod-eu-1".into())
    }
    fn rid(b: &BackendId, kind: ResourceKind, key: &str) -> ResourceId {
        ResourceId::new(b, kind, key)
    }

    fn project_ref(name: &str) -> ProjectRef {
        ProjectRef {
            name: name.into(),
            files: Vec::new(),
            workdir: ".".into(),
        }
    }

    struct Harness {
        store: Store,
        cmds: HashMap<BackendId, mpsc::Sender<CommandEnvelope>>,
    }

    async fn settle() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    async fn harness(opts: FakeOptions) -> Harness {
        let store = Store::new(StoreConfig::default());
        let (sink, rx) = EventSink::channel(4096);
        tokio::spawn(pump(store.clone(), rx));
        let mut cmds = HashMap::new();
        for b in FakeBackend::mockup(opts) {
            let (tx, crx) = mpsc::channel(16);
            cmds.insert(b.id(), tx);
            let sink = sink.clone();
            let b = Arc::new(b);
            tokio::spawn(async move { b.run(sink, crx).await });
        }
        settle().await;
        Harness { store, cmds }
    }

    impl Harness {
        async fn send(&self, b: &BackendId, id: u64, cmd: Command) {
            self.cmds[b]
                .send(CommandEnvelope {
                    id: CommandId(id),
                    cmd,
                })
                .await
                .unwrap();
            settle().await;
        }
    }

    #[test]
    fn mockup_fixture_parses() {
        let all = FakeBackend::load_all(MOCKUP_JSON, FakeOptions::default()).unwrap();
        assert_eq!(all.len(), 2);
        assert!(FakeBackend::load_all("{", FakeOptions::default()).is_err());
    }

    #[test]
    fn simulated_shell_echo_controls_and_exit() {
        let mut shell = FakeShell::new(rid(&docker(), ResourceKind::Container, "demo"));
        let (initial, closed) = shell.input(b"");
        assert!(initial.is_empty());
        assert!(!closed);
        let (out, closed) = shell.input(b"echo hello\r");
        assert!(!closed);
        let output = String::from_utf8(out).unwrap();
        assert!(output.contains("hello\r\n"));
        assert!(output.contains(FakeShell::prompt()));
        let (out, closed) = shell.input(b"ab\x7fc\r");
        assert!(!closed);
        let edited = String::from_utf8(out).unwrap();
        assert!(edited.contains("\x08 \x08"));
        assert!(edited.contains("c\r\n"));
        let (_, closed) = shell.input(b"\x03");
        assert!(!closed);
        let (out, closed) = shell.input(b"exit\r");
        assert!(closed);
        assert!(String::from_utf8(out).unwrap().contains("logout"));
    }

    #[tokio::test]
    async fn exec_dispatch_emits_output_done_and_close_events() {
        let backend = FakeBackend::mockup(FakeOptions::default())
            .into_iter()
            .find(|b| b.id() == docker())
            .unwrap();
        let container = backend
            .data
            .resources
            .iter()
            .find(|r| {
                r.id.kind == ResourceKind::Container
                    && matches!(r.health, Health::Running | Health::Healthy)
            })
            .unwrap()
            .id
            .clone();
        let state: HashMap<_, _> = backend
            .data
            .resources
            .iter()
            .cloned()
            .map(|r| (r.id.clone(), r))
            .collect();
        let (sink, mut rx) = EventSink::channel(16);
        let mut shells = HashMap::new();
        let session = ExecSessionId(707);
        let attach = CommandEnvelope {
            id: CommandId(1),
            cmd: Command::Exec(
                container.clone(),
                crate::command::ExecOpts {
                    session,
                    cmd: vec![],
                    tty: true,
                },
            ),
        };
        assert!(handle_shell_command(&backend, &attach, &state, &sink, &mut shells).await);
        assert!(matches!(rx.recv().await, Some(BackendEvent::ExecOutput(id, _)) if id == session));
        assert!(matches!(
            rx.recv().await,
            Some(BackendEvent::CommandDone(CommandId(1), Ok(())))
        ));
        let input = CommandEnvelope {
            id: CommandId(2),
            cmd: Command::ExecInput(session, b"exit\r".to_vec()),
        };
        assert!(handle_shell_command(&backend, &input, &state, &sink, &mut shells).await);
        assert!(matches!(rx.recv().await, Some(BackendEvent::ExecOutput(id, _)) if id == session));
        assert!(
            matches!(rx.recv().await, Some(BackendEvent::ExecClosed(id, Ok(()))) if id == session)
        );
        assert!(matches!(
            rx.recv().await,
            Some(BackendEvent::CommandDone(CommandId(2), Ok(())))
        ));
    }

    #[test]
    fn mockup_gives_two_backends() {
        let ids: Vec<_> = FakeBackend::mockup(FakeOptions::default())
            .iter()
            .map(|b| b.id())
            .collect();
        assert_eq!(ids, vec![docker(), k8s()]);
    }

    #[test]
    fn fixture_is_internally_consistent() {
        for b in FakeBackend::mockup(FakeOptions::default()) {
            let d = b.data();
            let known: std::collections::HashSet<_> = d.resources.iter().map(|r| &r.id).collect();
            assert_eq!(known.len(), d.resources.len(), "duplicate ids");
            for r in &d.resources {
                assert_eq!(r.id.backend, d.id);
                if let Some(p) = &r.parent {
                    assert!(known.contains(p), "missing parent {p:?} of {:?}", r.id);
                }
            }
            for l in &d.logs {
                assert!(known.contains(&l.resource));
            }
            for s in &d.stats {
                assert!(known.contains(&s.resource));
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn tree_logs_and_stats_reach_store() {
        let h = harness(FakeOptions::default()).await;
        let s = &h.store;
        assert_eq!(s.backends().len(), 2);
        assert!(matches!(
            s.connection(&k8s()),
            Some(ConnState::Connected { .. })
        ));

        let project = rid(&docker(), ResourceKind::ComposeProject, "dev-stack");
        assert_eq!(s.children(&project).len(), 5);

        let payments = s
            .get(&rid(&k8s(), ResourceKind::Deployment, "checkout/payments"))
            .unwrap();
        assert_eq!(payments.health, Health::Degraded { ready: 2, want: 3 });

        let redis = s
            .by_kind(&docker(), ResourceKind::Container)
            .into_iter()
            .find(|id| s.get(id).is_some_and(|r| r.name == "dev-stack-redis-1"))
            .unwrap();
        assert!(
            s.logs(&redis)
                .iter()
                .any(|l| l.text.contains("Out of memory"))
        );
        assert_eq!(s.stats_peak_mem(&redis), Some(212 * MIB));
        // Service logs include its container's lines.
        let svc = rid(&docker(), ResourceKind::ComposeService, "dev-stack/redis");
        assert_eq!(s.logs_subtree(&svc).len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn start_stop_restart_keep_container_running_detail_and_command_results_in_sync() {
        let h = harness(FakeOptions::default()).await;
        let redis = rid(&docker(), ResourceKind::Container, "adef13485ae5");

        h.send(&docker(), 40, Command::Start(redis.clone())).await;
        let started = h.store.get(&redis).unwrap();
        assert_eq!(started.health, Health::Running);
        assert_eq!(started.detail["running"], true);
        assert_eq!(h.store.command_result(CommandId(40)), Some(Ok(())));

        h.send(&docker(), 41, Command::Stop(redis.clone())).await;
        let stopped = h.store.get(&redis).unwrap();
        assert_eq!(
            stopped.health,
            Health::Exited {
                code: 0,
                oom: false
            }
        );
        assert_eq!(stopped.detail["running"], false);
        assert_eq!(h.store.command_result(CommandId(41)), Some(Ok(())));

        h.send(&docker(), 42, Command::Restart(redis.clone())).await;
        let restarted = h.store.get(&redis).unwrap();
        assert_eq!(restarted.health, Health::Running);
        assert_eq!(restarted.detail["running"], true);
        assert_eq!(h.store.command_result(CommandId(42)), Some(Ok(())));
    }

    #[tokio::test(start_paused = true)]
    async fn start_redis_runs_it_and_mirrors_to_service() {
        let h = harness(FakeOptions::default()).await;
        let redis = h
            .store
            .by_kind(&docker(), ResourceKind::Container)
            .into_iter()
            .find(|id| {
                h.store
                    .get(id)
                    .is_some_and(|r| r.name == "dev-stack-redis-1")
            })
            .unwrap();
        h.send(&docker(), 1, Command::Start(redis.clone())).await;
        assert_eq!(h.store.get(&redis).unwrap().health, Health::Running);
        let svc = rid(&docker(), ResourceKind::ComposeService, "dev-stack/redis");
        assert_eq!(h.store.get(&svc).unwrap().health, Health::Running);
        assert_eq!(h.store.command_result(CommandId(1)), Some(Ok(())));
    }

    #[tokio::test(start_paused = true)]
    async fn start_unknown_is_not_found() {
        let h = harness(FakeOptions::default()).await;
        let nope = rid(&docker(), ResourceKind::Container, "nope");
        h.send(&docker(), 2, Command::Start(nope.clone())).await;
        assert_eq!(
            h.store.command_result(CommandId(2)),
            Some(Err(BackendError::NotFound(nope)))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn compose_down_removes_only_the_named_project_subtree_and_up_restores_it() {
        let h = harness(FakeOptions::default()).await;
        let project = rid(&docker(), ResourceKind::ComposeProject, "dev-stack");
        let image = rid(&docker(), ResourceKind::Image, "sha256:ff0d6ee13a4b");

        h.send(
            &docker(),
            20,
            Command::ComposeDown(project_ref("dev-stack")),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(20)), Some(Ok(())));
        assert!(h.store.get(&project).is_none());
        assert!(
            h.store
                .get(&rid(
                    &docker(),
                    ResourceKind::ComposeService,
                    "dev-stack/api"
                ))
                .is_none()
        );
        assert!(
            h.store
                .get(&rid(&docker(), ResourceKind::Container, "fc40fd8b1bfd"))
                .is_none()
        );
        assert!(h.store.get(&image).is_some());

        h.send(
            &docker(),
            21,
            Command::ComposeUp(project_ref("dev-stack"), Vec::new()),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(21)), Some(Ok(())));
        assert_eq!(h.store.children(&project).len(), 5);
        assert_eq!(h.store.logs_subtree(&project).len(), 5);
        assert_eq!(h.store.by_kind(&docker(), ResourceKind::Container).len(), 5);
        for id in h.store.by_kind(&docker(), ResourceKind::ComposeService) {
            assert_eq!(h.store.get(&id).unwrap().health, Health::Running);
        }
        for id in h.store.by_kind(&docker(), ResourceKind::Container) {
            assert_eq!(h.store.get(&id).unwrap().health, Health::Running);
        }
        assert!(h.store.get(&image).is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn compose_up_filters_services_and_rejects_unknown_names_without_changes() {
        let h = harness(FakeOptions::default()).await;
        h.send(
            &docker(),
            22,
            Command::ComposeDown(project_ref("dev-stack")),
        )
        .await;
        h.send(
            &docker(),
            23,
            Command::ComposeUp(project_ref("dev-stack"), vec!["api".into()]),
        )
        .await;

        let project = rid(&docker(), ResourceKind::ComposeProject, "dev-stack");
        let api = rid(&docker(), ResourceKind::ComposeService, "dev-stack/api");
        let web = rid(&docker(), ResourceKind::ComposeService, "dev-stack/web");
        assert_eq!(h.store.command_result(CommandId(23)), Some(Ok(())));
        assert!(h.store.get(&project).is_some());
        assert_eq!(h.store.children(&project), vec![api.clone()]);
        assert_eq!(h.store.get(&api).unwrap().health, Health::Running);
        assert!(h.store.get(&web).is_none());
        assert_eq!(h.store.by_kind(&docker(), ResourceKind::Container).len(), 1);

        let unknown = rid(&docker(), ResourceKind::ComposeService, "dev-stack/missing");
        h.send(
            &docker(),
            24,
            Command::ComposeUp(project_ref("dev-stack"), vec!["missing".into()]),
        )
        .await;
        assert_eq!(
            h.store.command_result(CommandId(24)),
            Some(Err(BackendError::NotFound(unknown)))
        );
        assert_eq!(h.store.children(&project), vec![api]);
        assert!(h.store.get(&web).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn compose_up_single_service_clears_oom_and_keeps_other_services() {
        let h = harness(FakeOptions::default()).await;
        h.send(
            &docker(),
            27,
            Command::ComposeUp(project_ref("dev-stack"), vec!["redis".into()]),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(27)), Some(Ok(())));
        let redis = rid(&docker(), ResourceKind::Container, "adef13485ae5");
        let snap = h.store.get(&redis).unwrap();
        assert_eq!(snap.health, Health::Running);
        assert_eq!(snap.detail["oom_killed"], false);
        assert_eq!(snap.detail["exit_code"], 0);
        assert!(snap.detail.get("finished_at").is_none());
        let worker = rid(&docker(), ResourceKind::Container, "8c50613b59ea");
        assert_eq!(h.store.get(&worker).unwrap().health, Health::Restarting);
        let project = rid(&docker(), ResourceKind::ComposeProject, "dev-stack");
        assert_eq!(
            h.store.get(&project).unwrap().health,
            Health::Degraded { ready: 4, want: 5 }
        );
    }

    #[tokio::test(start_paused = true)]
    async fn compose_commands_emit_command_output_before_done() {
        let h = harness(FakeOptions::default()).await;
        h.store.watch_command_output(CommandId(30));
        h.send(
            &docker(),
            30,
            Command::ComposeUp(project_ref("dev-stack"), vec!["redis".into()]),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(30)), Some(Ok(())));
        let up_out =
            String::from_utf8(h.store.take_command_output(CommandId(30)).unwrap()).unwrap();
        assert!(up_out.contains("dev-stack-redis-1"));
        assert!(up_out.contains("Recreated"));

        h.store.watch_command_output(CommandId(31));
        h.send(
            &docker(),
            31,
            Command::ComposeDown(project_ref("dev-stack")),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(31)), Some(Ok(())));
        let down_out =
            String::from_utf8(h.store.take_command_output(CommandId(31)).unwrap()).unwrap();
        assert!(down_out.contains("Removed"));
    }

    #[tokio::test(start_paused = true)]
    async fn compose_commands_reject_unknown_fixture_projects() {
        let h = harness(FakeOptions::default()).await;
        let unknown = rid(&docker(), ResourceKind::ComposeProject, "not-in-fixture");
        h.send(
            &docker(),
            25,
            Command::ComposeDown(project_ref("not-in-fixture")),
        )
        .await;
        assert_eq!(
            h.store.command_result(CommandId(25)),
            Some(Err(BackendError::NotFound(unknown.clone())))
        );
        h.send(
            &docker(),
            26,
            Command::ComposeUp(project_ref("not-in-fixture"), Vec::new()),
        )
        .await;
        assert_eq!(
            h.store.command_result(CommandId(26)),
            Some(Err(BackendError::NotFound(unknown)))
        );
        assert!(
            h.store
                .get(&rid(&docker(), ResourceKind::ComposeProject, "dev-stack"))
                .is_some()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn unsupported_and_wrong_backend() {
        let h = harness(FakeOptions::default()).await;
        let api = rid(&k8s(), ResourceKind::Pod, "checkout/checkout-api-7d4b-h5jn");
        h.send(&k8s(), 3, Command::UnfollowLogs(api.clone())).await;
        assert!(matches!(
            h.store.command_result(CommandId(3)),
            Some(Err(BackendError::Unsupported(_)))
        ));
        // A docker id sent to the k8s backend is NotFound.
        let c = rid(&docker(), ResourceKind::Container, "x");
        h.send(&k8s(), 4, Command::Stop(c.clone())).await;
        assert_eq!(
            h.store.command_result(CommandId(4)),
            Some(Err(BackendError::NotFound(c)))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn stop_and_remove() {
        let h = harness(FakeOptions::default()).await;
        let svc = rid(&docker(), ResourceKind::ComposeService, "dev-stack/web");
        let web = h.store.children(&svc)[0].clone();
        h.send(&docker(), 5, Command::Stop(web.clone())).await;
        assert_eq!(
            h.store.get(&web).unwrap().health,
            Health::Exited {
                code: 0,
                oom: false
            }
        );
        h.send(&docker(), 6, Command::Remove(svc.clone())).await;
        assert!(h.store.get(&svc).is_none());
        assert!(h.store.get(&web).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn scale_and_rollout_restart() {
        let h = harness(FakeOptions::default()).await;
        let dep = rid(&k8s(), ResourceKind::Deployment, "checkout/payments");
        let pod = rid(&k8s(), ResourceKind::Pod, "checkout/payments-7f9c-x2kq");
        h.send(&k8s(), 7, Command::RolloutRestart(dep.clone()))
            .await;
        assert_eq!(h.store.get(&pod).unwrap().health, Health::Running);
        assert_eq!(h.store.get(&dep).unwrap().health, Health::Healthy);
        h.send(&k8s(), 8, Command::Scale(dep.clone(), 5)).await;
        let d = h.store.get(&dep).unwrap();
        assert_eq!(d.detail["replicas"], 5);
        assert_eq!(h.store.command_result(CommandId(8)), Some(Ok(())));
    }

    #[tokio::test(start_paused = true)]
    async fn ticker_emits_stats_for_running_containers() {
        let h = harness(FakeOptions {
            stats_interval: Some(Duration::from_secs(1)),
        })
        .await;
        let api = h
            .store
            .by_kind(&docker(), ResourceKind::Container)
            .into_iter()
            .find(|id| h.store.get(id).is_some_and(|r| r.name == "dev-stack-api-1"))
            .unwrap();
        let before = h.store.stats(&api).len();
        tokio::time::sleep(Duration::from_millis(3500)).await;
        assert_eq!(h.store.stats(&api).len(), before + 3);
    }

    #[tokio::test(start_paused = true)]
    async fn replays_lifecycle_events_and_shifts_timestamps() {
        let mut fake = FakeBackend::mockup(FakeOptions::default()).remove(0);
        let api = fake
            .data()
            .resources
            .iter()
            .find(|r| r.name == "dev-stack-api-1")
            .unwrap()
            .id
            .clone();
        fake.data.lifecycle.push(FakeLifecycle {
            resource: api.clone(),
            event: LifecycleEvent {
                at: "2026-12-10T23:16:00Z".parse().unwrap(),
                kind: crate::event::LifecycleKind::Oom,
                exit_code: None,
                detail: None,
            },
        });
        let now: jiff::Timestamp = "2026-12-20T00:00:00Z".parse().unwrap();
        let fake = fake.with_recent_times(now);
        let store = Store::new(StoreConfig::default());
        let (sink, rx) = EventSink::channel(512);
        let (_tx, commands) = mpsc::channel(8);
        tokio::spawn(pump(store.clone(), rx));
        tokio::spawn(async move { fake.run(sink, commands).await });
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        let events = store.lifecycle(&api);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, crate::event::LifecycleKind::Oom);
        assert!(events[0].at > "2026-12-19T00:00:00Z".parse().unwrap());
    }

    async fn container_files_command(
        h: &Harness,
        id: u64,
        cmd: Command,
    ) -> (Result<(), BackendError>, Option<ContainerFilesResponse>) {
        let command_id = CommandId(id);
        h.store.watch_container_files(command_id);
        h.send(&docker(), id, cmd).await;
        let result = h.store.command_result(command_id).unwrap();
        let response = h.store.take_container_files(command_id);
        (result, response)
    }

    #[tokio::test(start_paused = true)]
    async fn container_files_lists_virtual_filesystem() {
        let h = harness(FakeOptions::default()).await;
        let api = rid(&docker(), ResourceKind::Container, "fc40fd8b1bfd");

        let (result, response) =
            container_files_command(&h, 50, Command::ListContainerDir(api.clone(), "/".into()))
                .await;
        assert_eq!(result, Ok(()));
        let Some(ContainerFilesResponse::Listing(root)) = response else {
            panic!("expected root listing");
        };
        assert_eq!(root.path, "/");
        assert!(!root.truncated);
        assert_eq!(
            root.entries
                .iter()
                .map(|entry| (entry.name.as_str(), entry.kind, entry.path.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("app", ContainerEntryKind::Directory, "/app"),
                ("etc", ContainerEntryKind::Directory, "/etc"),
                ("var", ContainerEntryKind::Directory, "/var"),
            ]
        );

        let (result, response) = container_files_command(
            &h,
            51,
            Command::ListContainerDir(api.clone(), "/app//".into()),
        )
        .await;
        assert_eq!(result, Ok(()));
        let Some(ContainerFilesResponse::Listing(app)) = response else {
            panic!("expected /app listing");
        };
        assert_eq!(app.path, "/app");
        assert_eq!(
            app.entries
                .iter()
                .map(|entry| (entry.name.as_str(), entry.kind, entry.path.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("src", ContainerEntryKind::Directory, "/app/src"),
                ("README.md", ContainerEntryKind::File, "/app/README.md"),
                ("config.yml", ContainerEntryKind::File, "/app/config.yml"),
                ("current", ContainerEntryKind::Symlink, "/app/current"),
                ("logo.bin", ContainerEntryKind::File, "/app/logo.bin"),
            ]
        );
        let symlink = app
            .entries
            .iter()
            .find(|entry| entry.name == "current")
            .unwrap();
        assert_eq!(symlink.link_target.as_deref(), Some("/app"));
        assert_eq!(
            app.entries
                .iter()
                .find(|entry| entry.name == "README.md")
                .unwrap()
                .size,
            "# dev-stack-api-1\n\nDockyard's simulated container file browser fixture.\n".len()
                as u64
        );

        let (result, response) = container_files_command(
            &h,
            52,
            Command::ListContainerDir(api.clone(), "/app/src/".into()),
        )
        .await;
        assert_eq!(result, Ok(()));
        let Some(ContainerFilesResponse::Listing(src)) = response else {
            panic!("expected /app/src listing");
        };
        assert_eq!(src.path, "/app/src");
        assert_eq!(
            src.entries
                .iter()
                .map(|entry| (entry.name.as_str(), entry.kind))
                .collect::<Vec<_>>(),
            vec![("main.js", ContainerEntryKind::File)]
        );

        // Containers that are not running still expose the fixture filesystem.
        h.send(&docker(), 53, Command::Stop(api.clone())).await;
        assert_eq!(h.store.command_result(CommandId(53)), Some(Ok(())));
        let (result, response) =
            container_files_command(&h, 54, Command::ListContainerDir(api, "/var/log".into()))
                .await;
        assert_eq!(result, Ok(()));
        let Some(ContainerFilesResponse::Listing(log)) = response else {
            panic!("expected /var/log listing");
        };
        assert_eq!(
            log.entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["app.log"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn container_files_reads_text_binary_and_hostname() {
        let h = harness(FakeOptions::default()).await;
        let api = rid(&docker(), ResourceKind::Container, "fc40fd8b1bfd");

        let (result, response) = container_files_command(
            &h,
            60,
            Command::ReadContainerFile(api.clone(), "/app/README.md".into()),
        )
        .await;
        assert_eq!(result, Ok(()));
        let Some(ContainerFilesResponse::File(readme)) = response else {
            panic!("expected README file");
        };
        assert_eq!(readme.path, "/app/README.md");
        assert_eq!(readme.size, readme.bytes.len() as u64);
        assert!(!readme.truncated);
        let readme_text = String::from_utf8(readme.bytes).unwrap();
        assert!(readme_text.contains("dev-stack-api-1"));
        assert!(readme_text.contains("Dockyard"));

        let (result, response) = container_files_command(
            &h,
            61,
            Command::ReadContainerFile(api.clone(), "/app/logo.bin".into()),
        )
        .await;
        assert_eq!(result, Ok(()));
        let Some(ContainerFilesResponse::File(logo)) = response else {
            panic!("expected logo file");
        };
        assert_eq!(logo.path, "/app/logo.bin");
        assert_eq!(logo.size, logo.bytes.len() as u64);
        assert!(std::str::from_utf8(&logo.bytes).is_err());
        assert!(logo.bytes.contains(&0xff));
        assert!(logo.bytes.contains(&0x00));

        let (result, response) = container_files_command(
            &h,
            62,
            Command::ReadContainerFile(api.clone(), "/etc/hostname".into()),
        )
        .await;
        assert_eq!(result, Ok(()));
        let Some(ContainerFilesResponse::File(hostname)) = response else {
            panic!("expected hostname file");
        };
        assert_eq!(
            String::from_utf8(hostname.bytes).unwrap(),
            "dev-stack-api-1\n"
        );

        let (result, response) = container_files_command(
            &h,
            63,
            Command::ReadContainerFile(api.clone(), "/app/src/main.js".into()),
        )
        .await;
        assert_eq!(result, Ok(()));
        let Some(ContainerFilesResponse::File(main_js)) = response else {
            panic!("expected main.js file");
        };
        assert!(
            String::from_utf8(main_js.bytes)
                .unwrap()
                .contains("console.log")
        );

        // Reading works on stopped containers too.
        h.send(&docker(), 64, Command::Stop(api.clone())).await;
        assert_eq!(h.store.command_result(CommandId(64)), Some(Ok(())));
        let (result, response) = container_files_command(
            &h,
            65,
            Command::ReadContainerFile(api, "/etc/hostname".into()),
        )
        .await;
        assert_eq!(result, Ok(()));
        assert!(matches!(response, Some(ContainerFilesResponse::File(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn container_files_reports_errors_and_validates_paths() {
        let h = harness(FakeOptions::default()).await;
        let api = rid(&docker(), ResourceKind::Container, "fc40fd8b1bfd");

        let (result, response) = container_files_command(
            &h,
            70,
            Command::ReadContainerFile(api.clone(), "/app".into()),
        )
        .await;
        assert!(
            matches!(result, Err(BackendError::Failed(message)) if message.contains("directory"))
        );
        assert!(response.is_none());

        let (result, response) = container_files_command(
            &h,
            71,
            Command::ReadContainerFile(api.clone(), "/app/current".into()),
        )
        .await;
        assert!(
            matches!(result, Err(BackendError::Failed(message)) if message.contains("symbolic link"))
        );
        assert!(response.is_none());

        let (result, response) = container_files_command(
            &h,
            72,
            Command::ReadContainerFile(api.clone(), "/app/missing".into()),
        )
        .await;
        assert!(
            matches!(result, Err(BackendError::Failed(message)) if message.contains("not found"))
        );
        assert!(response.is_none());

        let (result, response) = container_files_command(
            &h,
            73,
            Command::ListContainerDir(api.clone(), "/missing".into()),
        )
        .await;
        assert!(
            matches!(result, Err(BackendError::Failed(message)) if message.contains("not found"))
        );
        assert!(response.is_none());

        let (result, response) = container_files_command(
            &h,
            74,
            Command::ListContainerDir(api.clone(), "/app/README.md".into()),
        )
        .await;
        assert!(
            matches!(result, Err(BackendError::Failed(message)) if message.contains("not a directory"))
        );
        assert!(response.is_none());

        for (offset, bad_path) in ["app", "/app/../etc", "/a\0b", "", "/."]
            .into_iter()
            .enumerate()
        {
            let (result, response) = container_files_command(
                &h,
                75 + offset as u64,
                Command::ListContainerDir(api.clone(), bad_path.into()),
            )
            .await;
            assert!(
                matches!(result, Err(BackendError::Failed(_))),
                "expected invalid path failure for {bad_path:?}"
            );
            assert!(response.is_none());
        }

        for (offset, bad_path) in [
            format!("/{}", "a".repeat(FAKE_MAX_NAME_BYTES + 1)),
            format!("/{}", "a".repeat(FAKE_MAX_PATH_BYTES)),
        ]
        .into_iter()
        .enumerate()
        {
            let (result, response) = container_files_command(
                &h,
                87 + offset as u64,
                Command::ListContainerDir(api.clone(), bad_path.clone()),
            )
            .await;
            assert!(
                matches!(result, Err(BackendError::Failed(_))),
                "expected invalid path failure for length {}",
                bad_path.len()
            );
            assert!(response.is_none());
        }

        let service = rid(&docker(), ResourceKind::ComposeService, "dev-stack/api");
        let (result, response) =
            container_files_command(&h, 85, Command::ListContainerDir(service, "/".into())).await;
        assert!(matches!(result, Err(BackendError::Unsupported(_))));
        assert!(response.is_none());

        let missing = rid(&docker(), ResourceKind::Container, "no-such-container");
        let (result, response) = container_files_command(
            &h,
            86,
            Command::ReadContainerFile(missing.clone(), "/etc/hostname".into()),
        )
        .await;
        assert_eq!(result, Err(BackendError::NotFound(missing)));
        assert!(response.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn container_files_response_is_stored_before_command_done() {
        let h = harness(FakeOptions::default()).await;
        let api = rid(&docker(), ResourceKind::Container, "fc40fd8b1bfd");
        let id = CommandId(90);
        h.store.watch_container_files(id);
        let mut changes = h.store.subscribe();
        h.cmds[&docker()]
            .send(CommandEnvelope {
                id,
                cmd: Command::ListContainerDir(api, "/app".into()),
            })
            .await
            .unwrap();
        loop {
            if let crate::store::StoreChange::CommandDone(done) = changes.recv().await.unwrap()
                && done == id
            {
                break;
            }
        }
        assert_eq!(h.store.command_result(id), Some(Ok(())));
        let response = h
            .store
            .take_container_files(id)
            .expect("ContainerFiles response must be stored before CommandDone");
        assert!(matches!(response, ContainerFilesResponse::Listing(_)));
    }
}
