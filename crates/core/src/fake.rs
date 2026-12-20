//! `FakeBackend`: serves fixture data (the mockup screen) so the UI runs without Docker or a
//! cluster. Also acts as the reference implementation of the [`Backend`] contract.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::mpsc;

use crate::backend::Backend;
use crate::command::{
    Command, CommandEnvelope, NetworkSpec, ProjectRef, PruneOpts, RemoteComposeAction, RemoveOpts,
    RunSpec, VolumeSpec, parse_port_spec,
};
use crate::event::{
    BackendError, BackendEvent, ComposeFile, ConnState, ContainerEntry, ContainerEntryKind,
    ContainerFile, ContainerFilesResponse, ContainerListing, DiskUsageCategory, DiskUsageReport,
    EventSink, LifecycleEvent, LogLine, PruneReport, ResourceSnapshot, SinkClosed, StatsSample,
};
use crate::health::Health;
use crate::ids::{BackendId, CommandId, ExecSessionId, ResourceId, ResourceKind};
use crate::security::{ContainerPackageInventory, InstalledPackage};
use crate::stack::{
    is_allowed_compose_filename, is_allowed_sibling_filename, validate_stack_project_name,
};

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

#[derive(Clone, Default)]
struct FakeStackEntry {
    workdir: String,
    /// `(full_path, content)`
    files: Vec<(String, String)>,
    /// Synthetic template snapshots for stacks created via `CreateRemoteStack`.
    template: Vec<ResourceSnapshot>,
}

#[derive(Default)]
struct FakeStackStore {
    // Never put environment values or commands in resource snapshots.
    configs: HashMap<ResourceId, RunSpec>,
    stacks: HashMap<String, FakeStackEntry>,
}

impl FakeStackStore {
    fn seed(backend: &BackendId, resources: &[ResourceSnapshot]) -> Self {
        let mut stacks = HashMap::new();
        for project in resources
            .iter()
            .filter(|r| r.id.kind == ResourceKind::ComposeProject && r.id.backend == *backend)
        {
            let workdir = format!("/app/data/stacks/{}", project.name);
            let mut yaml = String::from("services:\n");
            let services: Vec<_> = resources
                .iter()
                .filter(|r| {
                    r.id.kind == ResourceKind::ComposeService
                        && r.parent.as_ref() == Some(&project.id)
                })
                .collect();
            if services.is_empty() {
                yaml.push_str("  app:\n    image: alpine:3.20\n");
            } else {
                for svc in &services {
                    let image = svc
                        .detail
                        .get("image")
                        .and_then(|v| v.as_str())
                        .unwrap_or("alpine:3.20");
                    yaml.push_str(&format!("  {}:\n    image: {image}\n", svc.name));
                }
            }
            stacks.insert(
                project.name.clone(),
                FakeStackEntry {
                    workdir: workdir.clone(),
                    files: vec![(format!("{workdir}/compose.yaml"), yaml)],
                    template: Vec::new(),
                },
            );
        }
        Self {
            stacks,
            configs: HashMap::new(),
        }
    }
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
        stacks: &mut FakeStackStore,
        cmd_id: CommandId,
        cmd: &Command,
    ) -> Result<Vec<BackendEvent>, BackendError> {
        match cmd {
            Command::ComposeUp(project, services) => {
                return self.compose_up(state, stacks, cmd_id, project, services);
            }
            Command::ComposeDown(project) => {
                return self.compose_down(state, stacks, cmd_id, project, false);
            }
            Command::ComposeDownVolumes(project) => {
                return self.compose_down(state, stacks, cmd_id, project, true);
            }
            Command::ComposePull(project) => {
                return self.compose_pull(state, stacks, cmd_id, project);
            }
            Command::ComposeStart(project) => {
                return self.compose_state_transition(state, stacks, cmd_id, project, false, false);
            }
            Command::ComposeStop(project) => {
                return self.compose_state_transition(state, stacks, cmd_id, project, true, false);
            }
            Command::ComposeRestart(project) => {
                return self.compose_state_transition(state, stacks, cmd_id, project, false, true);
            }
            Command::ReadCompose(project) => {
                if project.kind != ResourceKind::ComposeProject {
                    return Err(BackendError::Failed(
                        "expected a Compose project resource".into(),
                    ));
                }
                let Some(entry) = stacks.stacks.get(&project.key) else {
                    return Err(BackendError::NotFound(project.clone()));
                };
                let files = entry
                    .files
                    .iter()
                    .map(|(path, content)| ComposeFile {
                        path: path.clone(),
                        source: Ok(content.clone()),
                    })
                    .collect();
                return Ok(vec![BackendEvent::ComposeFiles(cmd_id, files)]);
            }
            Command::WriteCompose(write) => {
                let Some(entry) = stacks.stacks.get_mut(&write.project.key) else {
                    return Err(BackendError::NotFound(write.project.clone()));
                };
                let Some((_, current)) = entry.files.iter_mut().find(|(p, _)| *p == write.path)
                else {
                    return Err(BackendError::Failed(
                        "Compose file path is not part of this project".into(),
                    ));
                };
                if *current != write.expected {
                    return Err(BackendError::Failed(
                        "Compose file changed on the host. Reload YAML before saving.".into(),
                    ));
                }
                *current = write.content.clone();
                return Ok(Vec::new());
            }
            Command::RemoteCompose(project, action) => {
                let pref = ProjectRef {
                    name: project.key.clone(),
                    files: Vec::new(),
                    workdir: Default::default(),
                };
                return match action {
                    RemoteComposeAction::Up => self.compose_up(state, stacks, cmd_id, &pref, &[]),
                    RemoteComposeAction::Recreate(service) => {
                        self.compose_up(state, stacks, cmd_id, &pref, std::slice::from_ref(service))
                    }
                    RemoteComposeAction::Down => {
                        self.compose_down(state, stacks, cmd_id, &pref, false)
                    }
                    RemoteComposeAction::DownVolumes => {
                        self.compose_down(state, stacks, cmd_id, &pref, true)
                    }
                    RemoteComposeAction::Pull => self.compose_pull(state, stacks, cmd_id, &pref),
                    RemoteComposeAction::Start => {
                        self.compose_state_transition(state, stacks, cmd_id, &pref, false, false)
                    }
                    RemoteComposeAction::Stop => {
                        self.compose_state_transition(state, stacks, cmd_id, &pref, true, false)
                    }
                    RemoteComposeAction::Restart => {
                        self.compose_state_transition(state, stacks, cmd_id, &pref, false, true)
                    }
                };
            }
            Command::CreateRemoteStack(spec) => {
                return self.create_remote_stack(state, stacks, cmd_id, spec);
            }
            Command::CreateRemoteStackFile(file) => {
                if !is_allowed_sibling_filename(&file.filename) {
                    return Err(BackendError::Failed(format!(
                        "Disallowed sibling filename {:?}",
                        file.filename
                    )));
                }
                let Some(entry) = stacks.stacks.get_mut(&file.project.key) else {
                    return Err(BackendError::NotFound(file.project.clone()));
                };
                let full_path =
                    format!("{}/{}", entry.workdir.trim_end_matches('/'), file.filename);
                if entry.files.iter().any(|(p, _)| *p == full_path) {
                    return Err(BackendError::Failed(
                        "File already exists on the remote host — refusing to overwrite".into(),
                    ));
                }
                entry.files.push((full_path, file.content.clone()));
                return Ok(Vec::new());
            }
            Command::DeleteRemoteStack(project) => {
                if project.kind != ResourceKind::ComposeProject {
                    return Err(BackendError::Failed(
                        "expected a Compose project resource".into(),
                    ));
                }
                let pref = ProjectRef {
                    name: project.key.clone(),
                    files: Vec::new(),
                    workdir: Default::default(),
                };
                let events = self.compose_down(state, stacks, cmd_id, &pref, false)?;
                stacks.stacks.remove(&project.key);
                return Ok(events);
            }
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
            Command::PullImage(reference) => {
                return pull_image(&self.id, state, cmd_id, reference);
            }
            Command::RunContainer(spec) => {
                return run_container(&self.id, state, &mut stacks.configs, cmd_id, spec);
            }
            Command::ReadContainerConfig(id) | Command::EditContainer(id, _) => {
                let snap = state
                    .get(id)
                    .filter(|s| id.backend == self.id && s.can_edit_container())
                    .ok_or_else(|| BackendError::NotFound(id.clone()))?;
                let current = crate::ContainerConfig {
                    spec: stacks
                        .configs
                        .get(id)
                        .cloned()
                        .ok_or_else(|| BackendError::NotFound(id.clone()))?,
                    running: snap.detail["running"] == true,
                };
                let Command::EditContainer(_, edit) = cmd else {
                    return Ok(vec![BackendEvent::ContainerConfig(cmd_id, current)]);
                };
                edit.check(&current)?;
                if state.values().any(|s| {
                    s.id.kind == ResourceKind::Container
                        && &s.id != id
                        && Some(&s.name) == edit.desired.name.as_ref()
                }) {
                    return Err(BackendError::Failed("Container name already in use".into()));
                }
                let mut updated = snap.clone();
                let mut events = Vec::new();
                if edit.recreates() {
                    let seed = format!("edit:{}:{}", id.key, cmd_id.0);
                    updated.id.key = fake_digest(&seed)[..12].to_owned();
                    state.remove(id);
                    stacks.configs.remove(id);
                    events.push(BackendEvent::Removed(id.clone()));
                }
                updated.name = edit.desired.name.clone().unwrap_or_default();
                apply_run_settings(&mut updated.detail, &edit.desired);
                stacks
                    .configs
                    .insert(updated.id.clone(), edit.desired.clone());
                state.insert(updated.id.clone(), updated.clone());
                events.push(BackendEvent::Upsert(updated));
                return Ok(events);
            }
            Command::CreateVolume(spec) => return create_volume(&self.id, state, spec),
            Command::CreateNetwork(spec) => return create_network(&self.id, state, spec),
            Command::ConnectNetwork(network, container) => {
                return connect_network(&self.id, state, network, container, true);
            }
            Command::DisconnectNetwork(network, container) => {
                return connect_network(&self.id, state, network, container, false);
            }
            Command::DiskUsage => {
                return Ok(vec![BackendEvent::DiskUsage(
                    cmd_id,
                    fake_disk_usage(state),
                )]);
            }
            Command::Prune(opts) => return Ok(prune(state, cmd_id, *opts)),
            Command::InspectContainerPackages(target) => {
                if target.kind != ResourceKind::Container {
                    return Err(BackendError::Unsupported(
                        "Container packages are only available for containers".into(),
                    ));
                }
                if target.backend != self.id || !state.contains_key(target) {
                    return Err(BackendError::NotFound(target.clone()));
                }
                let image = state[target]
                    .detail
                    .get("image")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let inv = fake_container_packages(image);
                return Ok(vec![BackendEvent::ContainerPackages(cmd_id, inv)]);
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
                remove_subtree(state, id);
                Ok(vec![BackendEvent::Removed(id.clone())])
            }
            Command::RemoveResource(id, opts) => remove_resource(state, id, *opts),
            Command::Pause(id) => set_container_paused(state, id, true),
            Command::Unpause(id) => set_container_paused(state, id, false),
            Command::UntagImage(id, tag) => untag_image(state, id, tag),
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

    fn project_template_resources<'a>(
        &'a self,
        stacks: &'a FakeStackStore,
        name: &str,
    ) -> Option<(
        &'a ResourceSnapshot,
        Vec<&'a ResourceSnapshot>,
        Vec<&'a ResourceSnapshot>,
    )> {
        let from_data = self
            .data
            .resources
            .iter()
            .find(|r| r.id.kind == ResourceKind::ComposeProject && r.name == name);
        if let Some(proj) = from_data {
            let pid = &proj.id;
            let services: Vec<_> = self
                .data
                .resources
                .iter()
                .filter(|r| {
                    r.id.kind == ResourceKind::ComposeService && r.parent.as_ref() == Some(pid)
                })
                .collect();
            let containers: Vec<_> = self
                .data
                .resources
                .iter()
                .filter(|r| {
                    r.id.kind == ResourceKind::Container
                        && r.parent
                            .as_ref()
                            .is_some_and(|svc| services.iter().any(|s| &s.id == svc))
                })
                .collect();
            return Some((proj, services, containers));
        }
        let custom = stacks.stacks.get(name)?;
        let proj = custom
            .template
            .iter()
            .find(|r| r.id.kind == ResourceKind::ComposeProject)?;
        let pid = &proj.id;
        let services: Vec<_> = custom
            .template
            .iter()
            .filter(|r| r.id.kind == ResourceKind::ComposeService && r.parent.as_ref() == Some(pid))
            .collect();
        let containers: Vec<_> = custom
            .template
            .iter()
            .filter(|r| {
                r.id.kind == ResourceKind::Container
                    && r.parent
                        .as_ref()
                        .is_some_and(|svc| services.iter().any(|s| &s.id == svc))
            })
            .collect();
        Some((proj, services, containers))
    }

    fn compose_up(
        &self,
        state: &mut HashMap<ResourceId, ResourceSnapshot>,
        stacks: &FakeStackStore,
        cmd_id: CommandId,
        project: &ProjectRef,
        requested: &[String],
    ) -> Result<Vec<BackendEvent>, BackendError> {
        let (project_template, services, all_containers) = self
            .project_template_resources(stacks, &project.name)
            .ok_or_else(|| {
                BackendError::NotFound(ResourceId::new(
                    &self.id,
                    ResourceKind::ComposeProject,
                    &project.name,
                ))
            })?;
        let project_id = project_template.id.clone();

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
                all_containers
                    .iter()
                    .filter(|r| r.parent.as_ref() == Some(&service.id))
                    .map(|&r| r.clone())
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
        let _ = project_id;
        Ok(events)
    }

    fn compose_down(
        &self,
        state: &mut HashMap<ResourceId, ResourceSnapshot>,
        stacks: &mut FakeStackStore,
        cmd_id: CommandId,
        project: &ProjectRef,
        remove_volumes: bool,
    ) -> Result<Vec<BackendEvent>, BackendError> {
        let project_id = self
            .project_template_resources(stacks, &project.name)
            .map(|(p, _, _)| p.id.clone())
            .ok_or_else(|| {
                BackendError::NotFound(ResourceId::new(
                    &self.id,
                    ResourceKind::ComposeProject,
                    &project.name,
                ))
            })?;
        if !state.contains_key(&project_id) {
            let cli_out = if remove_volumes {
                format!(
                    "[+] Running 1/1\n \u{2714} Volume {}_data  Removed\n",
                    project.name
                )
            } else {
                String::new()
            };
            return Ok(if cli_out.is_empty() {
                Vec::new()
            } else {
                vec![BackendEvent::CommandOutput(cmd_id, cli_out.into_bytes())]
            });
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
        let total = containers.len() + 1 + usize::from(remove_volumes);
        let mut cli_out = format!("[+] Running {total}/{total}\n");
        for name in containers {
            cli_out.push_str(&format!(" \u{2714} Container {name}  Removed\n"));
        }
        cli_out.push_str(&format!(
            " \u{2714} Network {}_default  Removed\n",
            project.name
        ));
        if remove_volumes {
            cli_out.push_str(&format!(
                " \u{2714} Volume {}_data  Removed\n",
                project.name
            ));
        }
        let mut events = vec![BackendEvent::CommandOutput(cmd_id, cli_out.into_bytes())];
        events.extend(self.apply_command(state, stacks, cmd_id, &Command::Remove(project_id))?);
        Ok(events)
    }

    fn compose_pull(
        &self,
        state: &HashMap<ResourceId, ResourceSnapshot>,
        stacks: &FakeStackStore,
        cmd_id: CommandId,
        project: &ProjectRef,
    ) -> Result<Vec<BackendEvent>, BackendError> {
        let (_, services, _) = self
            .project_template_resources(stacks, &project.name)
            .ok_or_else(|| {
                BackendError::NotFound(ResourceId::new(
                    &self.id,
                    ResourceKind::ComposeProject,
                    &project.name,
                ))
            })?;
        let mut cli_out = format!(
            "[+] Pulling {}/{} (simulated)\n",
            services.len(),
            services.len()
        );
        for svc in services {
            cli_out.push_str(&format!(" \u{2714} {} Pulled\n", svc.name));
        }
        let _ = state;
        Ok(vec![BackendEvent::CommandOutput(
            cmd_id,
            cli_out.into_bytes(),
        )])
    }

    fn compose_state_transition(
        &self,
        state: &mut HashMap<ResourceId, ResourceSnapshot>,
        stacks: &FakeStackStore,
        cmd_id: CommandId,
        project: &ProjectRef,
        stop: bool,
        restart: bool,
    ) -> Result<Vec<BackendEvent>, BackendError> {
        let (proj_tpl, _, _) = self
            .project_template_resources(stacks, &project.name)
            .ok_or_else(|| {
                BackendError::NotFound(ResourceId::new(
                    &self.id,
                    ResourceKind::ComposeProject,
                    &project.name,
                ))
            })?;
        let project_id = proj_tpl.id.clone();
        if !state.contains_key(&project_id) {
            return Err(BackendError::Failed(format!(
                "Project {} has no created containers",
                project.name
            )));
        }
        let service_ids: Vec<ResourceId> = state
            .values()
            .filter(|s| {
                s.id.kind == ResourceKind::ComposeService && s.parent.as_ref() == Some(&project_id)
            })
            .map(|s| s.id.clone())
            .collect();
        let container_ids: Vec<ResourceId> = state
            .values()
            .filter(|s| {
                s.id.kind == ResourceKind::Container
                    && s.parent.as_ref().is_some_and(|p| service_ids.contains(p))
            })
            .map(|s| s.id.clone())
            .collect();

        let next_health = if stop {
            Health::Exited {
                code: 0,
                oom: false,
            }
        } else {
            Health::Running
        };
        let action_word = if stop {
            "Stopped"
        } else if restart {
            "Restarted"
        } else {
            "Started"
        };
        let mut cli_out = format!("[+] Running {total}/{total}\n", total = container_ids.len());
        let mut events = Vec::new();
        for cid in &container_ids {
            if let Some(c) = state.get_mut(cid) {
                c.health = next_health.clone();
                set_detail(c, "running", (!stop).into());
                if !stop {
                    set_detail(c, "exit_code", 0.into());
                }
                cli_out.push_str(&format!(" \u{2714} Container {}  {action_word}\n", c.name));
                events.push(BackendEvent::Upsert(c.clone()));
            }
        }
        for sid in &service_ids {
            if let Some(s) = state.get_mut(sid) {
                s.health = next_health.clone();
                events.push(BackendEvent::Upsert(s.clone()));
            }
        }
        if let Some(p) = state.get_mut(&project_id) {
            p.health = if stop {
                Health::Degraded {
                    ready: 0,
                    want: service_ids.len() as u32,
                }
            } else {
                Health::Running
            };
            events.push(BackendEvent::Upsert(p.clone()));
        }
        events.insert(0, BackendEvent::CommandOutput(cmd_id, cli_out.into_bytes()));
        Ok(events)
    }

    fn create_remote_stack(
        &self,
        state: &mut HashMap<ResourceId, ResourceSnapshot>,
        stacks: &mut FakeStackStore,
        cmd_id: CommandId,
        spec: &crate::command::RemoteStackSpec,
    ) -> Result<Vec<BackendEvent>, BackendError> {
        validate_stack_project_name(&spec.project).map_err(BackendError::Failed)?;
        if !spec.workdir.starts_with('/') || spec.workdir == "/" || spec.workdir.contains("..") {
            return Err(BackendError::Failed(
                "Stack workdir must be an absolute non-root path".into(),
            ));
        }
        if !is_allowed_compose_filename(&spec.compose_file) {
            return Err(BackendError::Failed(format!(
                "Disallowed Compose filename {:?}",
                spec.compose_file
            )));
        }
        if spec.compose_content.trim().is_empty() {
            return Err(BackendError::Failed("Compose YAML cannot be empty".into()));
        }
        if stacks.stacks.contains_key(&spec.project) {
            return Err(BackendError::Failed(
                "Stack already exists — refusing to overwrite".into(),
            ));
        }
        let base = spec.workdir.trim_end_matches('/');
        let compose_path = format!("{base}/{}", spec.compose_file);
        let mut files = vec![(compose_path.clone(), spec.compose_content.clone())];
        if let Some(env_text) = &spec.env_content {
            files.push((format!("{base}/.env"), env_text.clone()));
        }

        let proj_id = ResourceId::new(&self.id, ResourceKind::ComposeProject, &spec.project);
        let svc_id = ResourceId::new(
            &self.id,
            ResourceKind::ComposeService,
            format!("{}/app", spec.project),
        );
        let ctr_id = ResourceId::new(
            &self.id,
            ResourceKind::Container,
            format!("fake-{}-app-1", spec.project),
        );
        let mut svc_labels = std::collections::BTreeMap::new();
        svc_labels.insert(
            "com.docker.compose.project.config_files".to_owned(),
            compose_path,
        );
        svc_labels.insert(
            "com.docker.compose.project.working_dir".to_owned(),
            spec.workdir.clone(),
        );
        let template = vec![
            ResourceSnapshot {
                id: proj_id,
                parent: None,
                name: spec.project.clone(),
                health: Health::Running,
                labels: Default::default(),
                detail: serde_json::json!({ "working_dir": spec.workdir }),
            },
            ResourceSnapshot {
                id: svc_id.clone(),
                parent: Some(ResourceId::new(
                    &self.id,
                    ResourceKind::ComposeProject,
                    &spec.project,
                )),
                name: "app".into(),
                health: Health::Running,
                labels: svc_labels,
                detail: serde_json::json!({ "image": "alpine:3.20" }),
            },
            ResourceSnapshot {
                id: ctr_id,
                parent: Some(svc_id),
                name: format!("{}-app-1", spec.project),
                health: Health::Running,
                labels: Default::default(),
                detail: serde_json::json!({
                    "image": "alpine:3.20",
                    "running": true,
                    "restart_count": 0,
                    "exit_code": 0,
                }),
            },
        ];

        stacks.stacks.insert(
            spec.project.clone(),
            FakeStackEntry {
                workdir: spec.workdir.clone(),
                files,
                template,
            },
        );
        if spec.start_after_create {
            let pref = ProjectRef {
                name: spec.project.clone(),
                files: Vec::new(),
                workdir: Default::default(),
            };
            self.compose_up(state, stacks, cmd_id, &pref, &[])
        } else {
            Ok(vec![BackendEvent::CommandOutput(
                cmd_id,
                format!(
                    "Created remote stack {} at {}\n",
                    spec.project, spec.workdir
                )
                .into_bytes(),
            )])
        }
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
        note: None,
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

fn fake_container_packages(image: &str) -> ContainerPackageInventory {
    if image.contains("alpine") {
        ContainerPackageInventory {
            os_name: Some("alpine".into()),
            os_version: Some("3.20".into()),
            packages: vec![
                InstalledPackage {
                    ecosystem: "Alpine:v3.20".into(),
                    name: "openssl".into(),
                    version: "3.3.0-r0".into(),
                },
                InstalledPackage {
                    ecosystem: "Alpine:v3.20".into(),
                    name: "zlib".into(),
                    version: "1.3.1-r0".into(),
                },
                InstalledPackage {
                    ecosystem: "Alpine:v3.20".into(),
                    name: "busybox".into(),
                    version: "1.36.1-r26".into(),
                },
            ],
            note: None,
        }
    } else {
        ContainerPackageInventory {
            os_name: Some("debian".into()),
            os_version: Some("12".into()),
            packages: vec![
                InstalledPackage {
                    ecosystem: "Debian:12".into(),
                    name: "openssl".into(),
                    version: "3.0.11-1~deb12u2".into(),
                },
                InstalledPackage {
                    ecosystem: "Debian:12".into(),
                    name: "glibc".into(),
                    version: "2.36-9+deb12u7".into(),
                },
            ],
            note: None,
        }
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

/// Predefined Docker networks that can never be removed.
const PREDEFINED_NETWORKS: [&str; 3] = ["bridge", "host", "none"];
/// Approximate writable-layer size per container, used for fake disk usage.
const FAKE_CONTAINER_LAYER_BYTES: u64 = 8_000_000;
/// Approximate size per volume, used for fake disk usage.
const FAKE_VOLUME_BYTES: u64 = 32_000_000;

/// Resource references held by the fake containers.
#[derive(Default)]
struct FakeUsage {
    images: HashSet<String>,
    volumes: HashSet<String>,
    networks: HashSet<String>,
}

fn remove_subtree(state: &mut HashMap<ResourceId, ResourceSnapshot>, id: &ResourceId) {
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
}

fn container_is_running(snap: &ResourceSnapshot) -> bool {
    snap.detail
        .get("running")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || matches!(
            snap.health,
            Health::Running | Health::Healthy | Health::Starting | Health::Restarting
        )
}

fn container_is_paused(snap: &ResourceSnapshot) -> bool {
    snap.detail
        .get("paused")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// Repo tags of an image. Fixtures without `repo_tags` fall back to `tag`.
fn image_tags(snap: &ResourceSnapshot) -> Vec<String> {
    if let Some(tags) = snap
        .detail
        .get("repo_tags")
        .and_then(serde_json::Value::as_array)
    {
        return tags
            .iter()
            .filter_map(|t| t.as_str().map(str::to_owned))
            .collect();
    }
    snap.detail
        .get("tag")
        .and_then(serde_json::Value::as_str)
        .filter(|t| !t.is_empty() && !t.starts_with("sha256:"))
        .map(|t| vec![t.to_owned()])
        .unwrap_or_default()
}

/// Network names attached to a container. Docker mapping joins them with ", ".
fn container_networks(snap: &ResourceSnapshot) -> Vec<String> {
    snap.detail
        .get("network")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Volume sources mounted by a container (`src:dst[:mode]` entries).
fn container_volume_sources(snap: &ResourceSnapshot) -> Vec<String> {
    snap.detail
        .get("volumes")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .filter_map(|v| v.split(':').next())
        .filter(|src| !src.is_empty())
        .map(str::to_owned)
        .collect()
}

fn container_usage(state: &HashMap<ResourceId, ResourceSnapshot>) -> FakeUsage {
    let mut usage = FakeUsage::default();
    for snap in state
        .values()
        .filter(|s| s.id.kind == ResourceKind::Container)
    {
        if let Some(image) = snap.detail.get("image").and_then(serde_json::Value::as_str) {
            usage.images.insert(image.to_owned());
        }
        usage.volumes.extend(container_volume_sources(snap));
        usage.networks.extend(container_networks(snap));
    }
    usage
}

/// Name of the first container, in name order, that matches `pred`.
fn first_container_named(
    state: &HashMap<ResourceId, ResourceSnapshot>,
    pred: impl Fn(&ResourceSnapshot) -> bool,
) -> Option<String> {
    let mut names: Vec<&ResourceSnapshot> = state
        .values()
        .filter(|s| s.id.kind == ResourceKind::Container && pred(s))
        .collect();
    names.sort_by(|a, b| a.name.cmp(&b.name));
    names.first().map(|s| s.name.clone())
}

fn remove_resource(
    state: &mut HashMap<ResourceId, ResourceSnapshot>,
    id: &ResourceId,
    opts: RemoveOpts,
) -> Result<Vec<BackendEvent>, BackendError> {
    let Some(snap) = state.get(id) else {
        return Err(BackendError::NotFound(id.clone()));
    };
    let name = snap.name.clone();
    match id.kind {
        ResourceKind::Container => {
            if container_is_running(snap) && !opts.force {
                return Err(BackendError::Failed(
                    "container is running; stop it or use force".into(),
                ));
            }
        }
        ResourceKind::Image => {
            let tags = image_tags(snap);
            let user = first_container_named(state, |c| {
                c.detail
                    .get("image")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|image| tags.iter().any(|t| t == image))
            });
            if let Some(user) = user
                && !opts.force
            {
                return Err(BackendError::Failed(format!(
                    "image is in use by container {user}"
                )));
            }
        }
        ResourceKind::Volume => {
            let key = id.key.clone();
            let user = first_container_named(state, |c| container_volume_sources(c).contains(&key));
            if let Some(user) = user
                && !opts.force
            {
                return Err(BackendError::Failed(format!(
                    "volume is in use by container {user}"
                )));
            }
        }
        ResourceKind::Network => {
            // Force never overrides these two checks.
            if PREDEFINED_NETWORKS.contains(&name.as_str()) {
                return Err(BackendError::Failed(format!(
                    "predefined network {name} cannot be removed"
                )));
            }
            if let Some(user) =
                first_container_named(state, |c| container_networks(c).contains(&name))
            {
                return Err(BackendError::Failed(format!(
                    "network {name} has active endpoints: container {user}"
                )));
            }
        }
        other => {
            return Err(BackendError::Unsupported(format!(
                "removing {other:?} resources is not simulated"
            )));
        }
    }
    remove_subtree(state, id);
    Ok(vec![BackendEvent::Removed(id.clone())])
}

fn set_container_paused(
    state: &mut HashMap<ResourceId, ResourceSnapshot>,
    id: &ResourceId,
    paused: bool,
) -> Result<Vec<BackendEvent>, BackendError> {
    if id.kind != ResourceKind::Container {
        return Err(BackendError::Unsupported(
            "only containers can be paused".into(),
        ));
    }
    let Some(snap) = state.get_mut(id) else {
        return Err(BackendError::NotFound(id.clone()));
    };
    if paused {
        if !container_is_running(snap) {
            return Err(BackendError::Failed(format!(
                "container {} is not running",
                snap.name
            )));
        }
        if container_is_paused(snap) {
            return Err(BackendError::Failed(format!(
                "container {} is already paused",
                snap.name
            )));
        }
    } else if !container_is_paused(snap) {
        return Err(BackendError::Failed(format!(
            "container {} is not paused",
            snap.name
        )));
    }
    // Docker keeps `running` true while paused; there is no paused health class.
    set_detail(snap, "paused", paused.into());
    set_detail(
        snap,
        "status",
        if paused { "paused" } else { "running" }.into(),
    );
    Ok(vec![BackendEvent::Upsert(snap.clone())])
}

fn untag_image(
    state: &mut HashMap<ResourceId, ResourceSnapshot>,
    id: &ResourceId,
    tag: &str,
) -> Result<Vec<BackendEvent>, BackendError> {
    if id.kind != ResourceKind::Image {
        return Err(BackendError::Unsupported(
            "only images can be untagged".into(),
        ));
    }
    let Some(snap) = state.get(id) else {
        return Err(BackendError::NotFound(id.clone()));
    };
    let mut tags = image_tags(snap);
    let Some(pos) = tags.iter().position(|t| t.as_str() == tag) else {
        return Err(BackendError::Failed(format!("No such image: {tag}")));
    };
    tags.remove(pos);
    if tags.is_empty() {
        state.remove(id);
        return Ok(vec![BackendEvent::Removed(id.clone())]);
    }
    let Some(snap) = state.get_mut(id) else {
        return Err(BackendError::NotFound(id.clone()));
    };
    set_detail(snap, "repo_tags", serde_json::json!(tags.clone()));
    set_detail(snap, "tag", tags[0].clone().into());
    snap.name = tags[0].clone();
    Ok(vec![BackendEvent::Upsert(snap.clone())])
}

/// Deterministic 64-hex-digit stand-in for a content digest.
fn fake_digest(seed: &str) -> String {
    (0u64..4)
        .map(|round| {
            let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ round;
            for b in seed.bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
            format!("{h:016x}")
        })
        .collect()
}

fn pull_image(
    backend: &BackendId,
    state: &mut HashMap<ResourceId, ResourceSnapshot>,
    cmd_id: CommandId,
    reference: &str,
) -> Result<Vec<BackendEvent>, BackendError> {
    if reference.is_empty() || reference.chars().any(char::is_whitespace) {
        return Err(BackendError::Failed(
            "image reference must be non-empty and contain no whitespace".into(),
        ));
    }
    let has_tag = reference
        .rsplit_once(':')
        .is_some_and(|(_, tag)| !tag.contains('/'));
    let full = if has_tag {
        reference.to_owned()
    } else {
        format!("{reference}:latest")
    };
    let (repo, tag) = full.rsplit_once(':').unwrap_or((full.as_str(), "latest"));
    let repo_path = if repo.contains('/') {
        repo.to_owned()
    } else {
        format!("library/{repo}")
    };
    let digest = fake_digest(&full);
    let existing = state
        .values()
        .find(|s| s.id.kind == ResourceKind::Image && image_tags(s).contains(&full))
        .map(|s| s.id.clone());
    let mut out = format!(
        "{tag}: Pulling from {repo_path}
Digest: sha256:{digest}
"
    );
    let snap = match existing {
        Some(id) => {
            out.push_str(&format!(
                "Status: Image is up to date for {full}
"
            ));
            state.get(&id).cloned().unwrap_or_else(|| ResourceSnapshot {
                id,
                parent: None,
                name: full.clone(),
                health: Health::Unknown,
                labels: Default::default(),
                detail: serde_json::Value::Null,
            })
        }
        None => {
            out.push_str(&format!(
                "Status: Downloaded newer image for {full}
"
            ));
            let key = format!("sha256:{}", &digest[..12]);
            let size =
                20_000_000 + u64::from_str_radix(&digest[..8], 16).unwrap_or(0) % 150_000_000;
            let snap = ResourceSnapshot {
                id: ResourceId::new(backend, ResourceKind::Image, &key),
                parent: None,
                name: full.clone(),
                health: Health::Unknown,
                labels: Default::default(),
                detail: serde_json::json!({
                    "tag": full,
                    "repo_tags": [full],
                    "repo_digests": [format!("{repo_path}@sha256:{digest}")],
                    "size_bytes": size,
                }),
            };
            state.insert(snap.id.clone(), snap.clone());
            snap
        }
    };
    Ok(vec![
        BackendEvent::CommandOutput(cmd_id, out.into_bytes()),
        BackendEvent::Upsert(snap),
    ])
}

fn apply_run_settings(detail: &mut serde_json::Value, spec: &RunSpec) {
    let ports: Vec<serde_json::Value> = spec
        .ports
        .iter()
        .filter_map(|p| parse_port_spec(p).ok())
        .filter_map(|m| {
            let host = m.host?;
            Some(serde_json::json!({
                "host": m.ip.unwrap_or_else(|| "0.0.0.0".into()),
                "host_port": host,
                "container_port": m.container,
                "proto": m.proto,
            }))
        })
        .collect();
    detail["ports"] = ports.into();
    detail["restart"] = spec.restart.as_deref().unwrap_or("no").into();
    detail["volumes"] = serde_json::json!(spec.volumes);
    detail["mounts"] = spec
        .volumes
        .iter()
        .filter_map(|v| {
            let mut parts = v.split(':');
            let source = parts.next()?;
            let dest = parts.next()?;
            Some(
                serde_json::json!({"type": if source.starts_with('/') {"bind"} else {"volume"},
            "source":source,"destination":dest,"rw":parts.next()!=Some("ro")}),
            )
        })
        .collect();
}

fn run_container(
    backend: &BackendId,
    state: &mut HashMap<ResourceId, ResourceSnapshot>,
    configs: &mut HashMap<ResourceId, RunSpec>,
    cmd_id: CommandId,
    spec: &RunSpec,
) -> Result<Vec<BackendEvent>, BackendError> {
    spec.validate().map_err(BackendError::Failed)?;
    if let Some(name) = &spec.name
        && state
            .values()
            .any(|s| s.id.kind == ResourceKind::Container && s.name == *name)
    {
        return Err(BackendError::Failed(format!(
            "Conflict. The container name \"/{name}\" is already in use"
        )));
    }
    let seed = format!(
        "run:{}:{}:{}:{}",
        cmd_id.0,
        spec.image,
        spec.name.as_deref().unwrap_or(""),
        state.len()
    );
    let digest = fake_digest(&seed);
    let name = spec
        .name
        .clone()
        .unwrap_or_else(|| format!("run-{}", &digest[12..18]));
    let mut detail = serde_json::json!({
        "image": spec.image,
        "network": "bridge",
        "status": "running",
        "running": true,
        "paused": false,
        "restart_count": 0,
        "oom_killed": false,
        "started_at": jiff::Timestamp::now().to_string(),
    });
    apply_run_settings(&mut detail, spec);
    let snap = ResourceSnapshot {
        id: ResourceId::new(backend, ResourceKind::Container, &digest[..12]),
        parent: None,
        name,
        health: Health::Running,
        labels: Default::default(),
        detail,
    };
    let mut config = spec.clone();
    config.name = Some(snap.name.clone());
    configs.insert(snap.id.clone(), config);
    state.insert(snap.id.clone(), snap.clone());
    Ok(vec![
        BackendEvent::CommandOutput(cmd_id, format!("{digest}\n").into_bytes()),
        BackendEvent::Upsert(snap),
    ])
}

fn create_volume(
    backend: &BackendId,
    state: &mut HashMap<ResourceId, ResourceSnapshot>,
    spec: &VolumeSpec,
) -> Result<Vec<BackendEvent>, BackendError> {
    spec.validate().map_err(BackendError::Failed)?;
    let id = ResourceId::new(backend, ResourceKind::Volume, &spec.name);
    if state.contains_key(&id) {
        return Err(BackendError::Failed(format!(
            "volume {} already exists",
            spec.name
        )));
    }
    let snap = ResourceSnapshot {
        id,
        parent: None,
        name: spec.name.clone(),
        health: Health::Unknown,
        labels: spec.labels.clone(),
        detail: serde_json::json!({
            "driver": spec.driver.clone().unwrap_or_else(|| "local".into()),
            "mountpoint": format!("/var/lib/docker/volumes/{}/_data", spec.name),
            "scope": "local",
        }),
    };
    state.insert(snap.id.clone(), snap.clone());
    Ok(vec![BackendEvent::Upsert(snap)])
}

fn create_network(
    backend: &BackendId,
    state: &mut HashMap<ResourceId, ResourceSnapshot>,
    spec: &NetworkSpec,
) -> Result<Vec<BackendEvent>, BackendError> {
    spec.validate().map_err(BackendError::Failed)?;
    if state
        .values()
        .any(|s| s.id.kind == ResourceKind::Network && s.name == spec.name)
    {
        return Err(BackendError::Failed(format!(
            "network {} already exists",
            spec.name
        )));
    }
    let snap = ResourceSnapshot {
        id: ResourceId::new(backend, ResourceKind::Network, &spec.name),
        parent: None,
        name: spec.name.clone(),
        health: Health::Unknown,
        labels: Default::default(),
        detail: serde_json::json!({
            "driver": spec.driver.clone().unwrap_or_else(|| "bridge".into()),
            "scope": "local",
            "internal": spec.internal,
            "attachable": false,
            "subnet": null,
            "gateway": null,
        }),
    };
    state.insert(snap.id.clone(), snap.clone());
    Ok(vec![BackendEvent::Upsert(snap)])
}

fn connect_network(
    backend: &BackendId,
    state: &mut HashMap<ResourceId, ResourceSnapshot>,
    network: &ResourceId,
    container: &ResourceId,
    connect: bool,
) -> Result<Vec<BackendEvent>, BackendError> {
    if network.kind != ResourceKind::Network || container.kind != ResourceKind::Container {
        return Err(BackendError::Unsupported(
            "connect and disconnect need a network and a container".into(),
        ));
    }
    if network.backend != *backend || container.backend != *backend {
        return Err(BackendError::NotFound(network.clone()));
    }
    let Some(net_name) = state.get(network).map(|s| s.name.clone()) else {
        return Err(BackendError::NotFound(network.clone()));
    };
    let Some(cont) = state.get(container) else {
        return Err(BackendError::NotFound(container.clone()));
    };
    let cont_name = cont.name.clone();
    let mut nets = container_networks(cont);
    let attached = nets.contains(&net_name);
    if connect && attached {
        return Err(BackendError::Failed(format!(
            "container {cont_name} is already connected to network {net_name}"
        )));
    }
    if !connect && !attached {
        return Err(BackendError::Failed(format!(
            "container {cont_name} is not connected to network {net_name}"
        )));
    }
    if connect {
        nets.push(net_name);
    } else {
        nets.retain(|n| *n != net_name);
    }
    nets.sort();
    let Some(cont) = state.get_mut(container) else {
        return Err(BackendError::NotFound(container.clone()));
    };
    set_detail(cont, "network", nets.join(", ").into());
    Ok(vec![BackendEvent::Upsert(cont.clone())])
}

fn tally(cat: &mut DiskUsageCategory, size: u64, in_use: bool) {
    cat.total += 1;
    cat.size_bytes += size;
    if in_use {
        cat.active += 1;
    } else {
        cat.reclaimable_bytes += size;
    }
}

fn fake_disk_usage(state: &HashMap<ResourceId, ResourceSnapshot>) -> DiskUsageReport {
    let usage = container_usage(state);
    let mut report = DiskUsageReport::default();
    for snap in state.values() {
        match snap.id.kind {
            ResourceKind::Image => {
                let size = snap
                    .detail
                    .get("size_bytes")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                let in_use = image_tags(snap).iter().any(|t| usage.images.contains(t));
                tally(&mut report.images, size, in_use);
            }
            ResourceKind::Container => {
                tally(
                    &mut report.containers,
                    FAKE_CONTAINER_LAYER_BYTES,
                    container_is_running(snap),
                );
            }
            ResourceKind::Volume => {
                let in_use = usage.volumes.contains(&snap.id.key);
                tally(&mut report.volumes, FAKE_VOLUME_BYTES, in_use);
            }
            ResourceKind::Network => {
                report.networks_total += 1;
                if !usage.networks.contains(&snap.name) {
                    report.networks_unused += 1;
                }
            }
            _ => {}
        }
    }
    report
}

fn human_bytes(n: u64) -> String {
    const UNITS: [(u64, &str); 3] = [(1_000_000_000, "GB"), (1_000_000, "MB"), (1_000, "kB")];
    for (scale, unit) in UNITS {
        if n >= scale {
            return format!("{:.1}{unit}", n as f64 / scale as f64);
        }
    }
    format!("{n}B")
}

/// Removes stopped containers, unused images, volumes and networks, in that order.
/// The fake keeps no build cache, so `build_cache` reports nothing.
fn prune(
    state: &mut HashMap<ResourceId, ResourceSnapshot>,
    cmd_id: CommandId,
    opts: PruneOpts,
) -> Vec<BackendEvent> {
    let mut events = Vec::new();
    let mut report = PruneReport::default();
    let mut output = String::new();
    let mut reclaimed = 0u64;

    if opts.containers {
        let mut doomed: Vec<ResourceId> = state
            .values()
            .filter(|s| s.id.kind == ResourceKind::Container && !container_is_running(s))
            .map(|s| s.id.clone())
            .collect();
        doomed.sort();
        if !doomed.is_empty() {
            output.push_str("Deleted Containers:\n");
        }
        for id in doomed {
            state.remove(&id);
            reclaimed += FAKE_CONTAINER_LAYER_BYTES;
            report.containers += 1;
            output.push_str(&format!("{}\n", id.key));
            events.push(BackendEvent::Removed(id));
        }
    }

    if opts.images {
        let usage = container_usage(state);
        let mut doomed: Vec<(ResourceId, u64)> = state
            .values()
            .filter(|s| s.id.kind == ResourceKind::Image)
            .filter(|s| {
                let tags = image_tags(s);
                if opts.all_images {
                    !tags.iter().any(|t| usage.images.contains(t))
                } else {
                    tags.is_empty()
                }
            })
            .map(|s| {
                let size = s
                    .detail
                    .get("size_bytes")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                (s.id.clone(), size)
            })
            .collect();
        doomed.sort_by(|a, b| a.0.cmp(&b.0));
        if !doomed.is_empty() {
            output.push_str("Deleted Images:\n");
        }
        for (id, size) in doomed {
            state.remove(&id);
            reclaimed += size;
            report.images += 1;
            output.push_str(&format!("deleted: {}\n", id.key));
            events.push(BackendEvent::Removed(id));
        }
    }

    if opts.volumes {
        let usage = container_usage(state);
        let mut doomed: Vec<ResourceId> = state
            .values()
            .filter(|s| s.id.kind == ResourceKind::Volume && !usage.volumes.contains(&s.id.key))
            .map(|s| s.id.clone())
            .collect();
        doomed.sort();
        if !doomed.is_empty() {
            output.push_str("Deleted Volumes:\n");
        }
        for id in doomed {
            state.remove(&id);
            reclaimed += FAKE_VOLUME_BYTES;
            report.volumes += 1;
            output.push_str(&format!("{}\n", id.key));
            events.push(BackendEvent::Removed(id));
        }
    }

    if opts.networks {
        let usage = container_usage(state);
        let mut doomed: Vec<ResourceId> = state
            .values()
            .filter(|s| {
                s.id.kind == ResourceKind::Network
                    && !PREDEFINED_NETWORKS.contains(&s.name.as_str())
                    && !usage.networks.contains(&s.name)
            })
            .map(|s| s.id.clone())
            .collect();
        doomed.sort();
        if !doomed.is_empty() {
            output.push_str("Deleted Networks:\n");
        }
        for id in doomed {
            state.remove(&id);
            report.networks += 1;
            output.push_str(&format!("{}\n", id.key));
            events.push(BackendEvent::Removed(id));
        }
    }

    report.reclaimed_bytes = reclaimed;
    output.push_str(&format!(
        "Total reclaimed space: {}\n",
        human_bytes(reclaimed)
    ));
    events.push(BackendEvent::CommandOutput(cmd_id, output.into_bytes()));
    events.push(BackendEvent::Pruned(cmd_id, report));
    events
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
        let mut stacks = FakeStackStore::seed(&self.id, &self.data.resources);
        loop {
            tokio::select! {
                cmd = commands.recv() => {
                    let Some(env) = cmd else { break };
                    if matches!(env.cmd, Command::Exec(..) | Command::ExecInput(..) | Command::ExecResize(..) | Command::ExecClose(..)) {
                        if !handle_shell_command(self, &env, &state, &events, &mut shells).await { return; }
                        continue;
                    }
                    let result = self.apply_command(&mut state, &mut stacks, env.id, &env.cmd);
                    stacks.configs.retain(|id,_| state.contains_key(id));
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
    events
        .send(BackendEvent::CommandDone(env.id, result))
        .await
        .is_ok()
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
                    user: None,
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

    #[tokio::test(start_paused = true)]
    async fn stack_lifecycle_and_remote_stack_crud_work_in_fake_backend() {
        let h = harness(FakeOptions::default()).await;
        let dev = rid(&docker(), ResourceKind::ComposeProject, "dev-stack");

        // Local Pull / Stop / Start / Restart / DownVolumes on fixture stack.
        h.store.watch_command_output(CommandId(100));
        h.send(
            &docker(),
            100,
            Command::ComposePull(project_ref("dev-stack")),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(100)), Some(Ok(())));
        let pull_out =
            String::from_utf8(h.store.take_command_output(CommandId(100)).unwrap()).unwrap();
        assert!(pull_out.contains("Pulled"));

        h.send(
            &docker(),
            101,
            Command::ComposeStop(project_ref("dev-stack")),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(101)), Some(Ok(())));
        let api = rid(&docker(), ResourceKind::Container, "fc40fd8b1bfd");
        assert!(matches!(
            h.store.get(&api).unwrap().health,
            Health::Exited { .. }
        ));

        h.send(
            &docker(),
            102,
            Command::ComposeStart(project_ref("dev-stack")),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(102)), Some(Ok(())));
        assert_eq!(h.store.get(&api).unwrap().health, Health::Running);

        h.send(
            &docker(),
            103,
            Command::ComposeRestart(project_ref("dev-stack")),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(103)), Some(Ok(())));
        assert_eq!(h.store.get(&api).unwrap().health, Health::Running);

        // ReadCompose & WriteCompose on seeded fixture stack.
        h.store.watch_compose(CommandId(104));
        h.send(&docker(), 104, Command::ReadCompose(dev.clone()))
            .await;
        assert_eq!(h.store.command_result(CommandId(104)), Some(Ok(())));
        let files = h.store.take_compose(CommandId(104));
        assert_eq!(files.len(), 1);
        let original = files[0].source.as_ref().unwrap().clone();

        h.send(
            &docker(),
            105,
            Command::WriteCompose(crate::command::ComposeWrite {
                project: dev.clone(),
                path: files[0].path.clone(),
                expected: original.clone(),
                content: format!("{original}# edited\n"),
            }),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(105)), Some(Ok(())));

        // Conflict check rejects stale baseline.
        h.send(
            &docker(),
            106,
            Command::WriteCompose(crate::command::ComposeWrite {
                project: dev,
                path: files[0].path.clone(),
                expected: original,
                content: "stale".into(),
            }),
        )
        .await;
        assert!(matches!(
            h.store.command_result(CommandId(106)),
            Some(Err(BackendError::Failed(_)))
        ));

        // CreateRemoteStack + refuse duplicate.
        let spec = crate::command::RemoteStackSpec {
            project: "new-stack".into(),
            workdir: "/app/data/stacks/new-stack".into(),
            compose_file: "compose.yaml".into(),
            compose_content: "services:\n  app:\n    image: alpine:3.20\n".into(),
            env_content: Some("FOO=bar\n".into()),
            start_after_create: true,
        };
        h.send(&docker(), 107, Command::CreateRemoteStack(spec.clone()))
            .await;
        assert_eq!(h.store.command_result(CommandId(107)), Some(Ok(())));
        let new_proj = rid(&docker(), ResourceKind::ComposeProject, "new-stack");
        assert!(h.store.get(&new_proj).is_some());

        h.send(&docker(), 108, Command::CreateRemoteStack(spec))
            .await;
        assert!(matches!(
            h.store.command_result(CommandId(108)),
            Some(Err(BackendError::Failed(msg))) if msg.contains("already exists")
        ));

        // CreateRemoteStackFile adds override file once and refuses duplicate.
        h.send(
            &docker(),
            109,
            Command::CreateRemoteStackFile(crate::command::RemoteStackFile {
                project: new_proj.clone(),
                filename: "compose.override.yaml".into(),
                content: "services: {}\n".into(),
            }),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(109)), Some(Ok(())));

        h.send(
            &docker(),
            110,
            Command::CreateRemoteStackFile(crate::command::RemoteStackFile {
                project: new_proj.clone(),
                filename: "compose.override.yaml".into(),
                content: "services: {}\n".into(),
            }),
        )
        .await;
        assert!(matches!(
            h.store.command_result(CommandId(110)),
            Some(Err(BackendError::Failed(msg))) if msg.contains("already exists")
        ));

        // RemoteCompose stop + down --volumes + DeleteRemoteStack.
        h.send(
            &docker(),
            111,
            Command::RemoteCompose(new_proj.clone(), RemoteComposeAction::Stop),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(111)), Some(Ok(())));

        h.store.watch_command_output(CommandId(112));
        h.send(&docker(), 112, Command::DeleteRemoteStack(new_proj.clone()))
            .await;
        assert_eq!(h.store.command_result(CommandId(112)), Some(Ok(())));
        assert!(h.store.get(&new_proj).is_none());

        h.store.watch_command_output(CommandId(113));
        h.send(
            &docker(),
            113,
            Command::ComposeDownVolumes(project_ref("dev-stack")),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(113)), Some(Ok(())));
        let dv_out =
            String::from_utf8(h.store.take_command_output(CommandId(113)).unwrap()).unwrap();
        assert!(dv_out.contains("Volume dev-stack_data  Removed"));
    }

    #[tokio::test]
    async fn inspect_container_packages_returns_os_and_packages() {
        let h = harness(FakeOptions::default()).await;
        let postgres = ResourceId::new(&docker(), ResourceKind::Container, "2536aed3907d");
        h.store.watch_container_packages(CommandId(1));
        h.send(&docker(), 1, Command::InspectContainerPackages(postgres))
            .await;
        assert_eq!(h.store.command_result(CommandId(1)), Some(Ok(())));
        let inv = h.store.take_container_packages(CommandId(1)).unwrap();
        assert_eq!(inv.os_name.as_deref(), Some("alpine"));
        assert!(!inv.packages.is_empty());

        let missing = ResourceId::new(&docker(), ResourceKind::Container, "does-not-exist");
        h.send(&docker(), 2, Command::InspectContainerPackages(missing))
            .await;
        assert!(matches!(
            h.store.command_result(CommandId(2)),
            Some(Err(BackendError::NotFound(_)))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn remove_resource_guards_in_use_resources_and_predefined_networks() {
        let h = harness(FakeOptions::default()).await;
        let postgres = rid(&docker(), ResourceKind::Container, "2536aed3907d");
        let plain = RemoveOpts::default();
        let forced = RemoveOpts {
            force: true,
            volumes: false,
        };

        h.send(
            &docker(),
            1,
            Command::RemoveResource(postgres.clone(), plain),
        )
        .await;
        assert!(matches!(
            h.store.command_result(CommandId(1)),
            Some(Err(BackendError::Failed(msg))) if msg.contains("stop it or use force")
        ));
        assert!(h.store.get(&postgres).is_some());

        let web_image = rid(&docker(), ResourceKind::Image, "sha256:4f0b5e14d439");
        h.send(
            &docker(),
            2,
            Command::RemoveResource(web_image.clone(), plain),
        )
        .await;
        assert!(matches!(
            h.store.command_result(CommandId(2)),
            Some(Err(BackendError::Failed(msg))) if msg.contains("in use by container dev-stack-web-1")
        ));
        assert!(h.store.get(&web_image).is_some());

        let alpine = rid(&docker(), ResourceKind::Image, "sha256:d3dfed77bb64");
        h.send(&docker(), 3, Command::RemoveResource(alpine.clone(), plain))
            .await;
        assert_eq!(h.store.command_result(CommandId(3)), Some(Ok(())));
        assert!(h.store.get(&alpine).is_none());

        // Volumes mounted by a container are refused, even with force, until it is gone.
        let pgdata = rid(&docker(), ResourceKind::Volume, "dev-stack_pgdata");
        h.send(&docker(), 4, Command::RemoveResource(pgdata.clone(), plain))
            .await;
        assert!(matches!(
            h.store.command_result(CommandId(4)),
            Some(Err(BackendError::Failed(msg))) if msg.contains("volume is in use")
        ));
        let buildcache = rid(&docker(), ResourceKind::Volume, "buildcache");
        h.send(
            &docker(),
            5,
            Command::RemoveResource(buildcache.clone(), plain),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(5)), Some(Ok(())));

        // Networks with endpoints are refused even with force; predefined ones always.
        let network = rid(&docker(), ResourceKind::Network, "dev-stack_default");
        h.send(
            &docker(),
            6,
            Command::RemoveResource(network.clone(), forced),
        )
        .await;
        assert!(matches!(
            h.store.command_result(CommandId(6)),
            Some(Err(BackendError::Failed(msg))) if msg.contains("active endpoints")
        ));
        let bridge = rid(&docker(), ResourceKind::Network, "bridge");
        h.send(
            &docker(),
            7,
            Command::RemoveResource(bridge.clone(), forced),
        )
        .await;
        assert!(matches!(
            h.store.command_result(CommandId(7)),
            Some(Err(BackendError::Failed(msg))) if msg.contains("predefined network bridge")
        ));

        // Once the container is force-removed, its volume and network become free.
        h.send(
            &docker(),
            8,
            Command::RemoveResource(postgres.clone(), forced),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(8)), Some(Ok(())));
        assert!(h.store.get(&postgres).is_none());
        h.send(&docker(), 9, Command::RemoveResource(pgdata.clone(), plain))
            .await;
        assert_eq!(h.store.command_result(CommandId(9)), Some(Ok(())));
        assert!(h.store.get(&pgdata).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn pause_and_unpause_track_running_state() {
        let h = harness(FakeOptions::default()).await;
        let web = rid(&docker(), ResourceKind::Container, "a1b0579e9739");
        h.send(&docker(), 1, Command::Pause(web.clone())).await;
        assert_eq!(h.store.command_result(CommandId(1)), Some(Ok(())));
        let snap = h.store.get(&web).unwrap();
        assert_eq!(snap.detail["status"], "paused");
        assert_eq!(snap.detail["paused"], true);

        h.send(&docker(), 2, Command::Pause(web.clone())).await;
        assert!(matches!(
            h.store.command_result(CommandId(2)),
            Some(Err(BackendError::Failed(_)))
        ));

        h.send(&docker(), 3, Command::Unpause(web.clone())).await;
        assert_eq!(h.store.command_result(CommandId(3)), Some(Ok(())));
        assert_eq!(h.store.get(&web).unwrap().detail["status"], "running");
        h.send(&docker(), 4, Command::Unpause(web.clone())).await;
        assert!(matches!(
            h.store.command_result(CommandId(4)),
            Some(Err(BackendError::Failed(_)))
        ));

        let redis = rid(&docker(), ResourceKind::Container, "adef13485ae5");
        h.send(&docker(), 5, Command::Pause(redis)).await;
        assert!(matches!(
            h.store.command_result(CommandId(5)),
            Some(Err(BackendError::Failed(msg))) if msg.contains("not running")
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn pull_image_streams_progress_and_reuses_existing_tags() {
        let h = harness(FakeOptions::default()).await;
        h.store.watch_command_output(CommandId(1));
        h.send(&docker(), 1, Command::PullImage("nginx".into()))
            .await;
        assert_eq!(h.store.command_result(CommandId(1)), Some(Ok(())));
        let out = String::from_utf8(h.store.take_command_output(CommandId(1)).unwrap()).unwrap();
        assert!(out.contains("latest: Pulling from library/nginx"));
        assert!(out.contains("Digest: sha256:"));
        assert!(out.contains("Status: Downloaded newer image for nginx:latest"));

        let before = h.store.by_kind(&docker(), ResourceKind::Image).len();
        let images = h.store.by_kind(&docker(), ResourceKind::Image);
        let nginx = images
            .iter()
            .find(|id| h.store.get(id).unwrap().name == "nginx:latest")
            .expect("pulled image is in the store")
            .clone();
        assert_eq!(
            h.store.get(&nginx).unwrap().detail["repo_tags"][0],
            "nginx:latest"
        );

        h.store.watch_command_output(CommandId(2));
        h.send(&docker(), 2, Command::PullImage("nginx:latest".into()))
            .await;
        let out = String::from_utf8(h.store.take_command_output(CommandId(2)).unwrap()).unwrap();
        assert!(out.contains("Status: Image is up to date for nginx:latest"));
        assert_eq!(
            h.store.by_kind(&docker(), ResourceKind::Image).len(),
            before
        );

        h.send(&docker(), 3, Command::PullImage("  ".into())).await;
        assert!(matches!(
            h.store.command_result(CommandId(3)),
            Some(Err(BackendError::Failed(_)))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn standalone_edit_keeps_secrets_private_and_checks_baseline() {
        let h = harness(FakeOptions::default()).await;
        let spec = RunSpec {
            image: "nginx".into(),
            name: Some("demo".into()),
            restart: None,
            ports: vec![],
            env: vec!["KEY=secret".into()],
            volumes: vec![],
            command: vec!["secret".into()],
        };
        h.send(&docker(), 1, Command::RunContainer(spec.clone()))
            .await;
        let id = h
            .store
            .by_kind(&docker(), ResourceKind::Container)
            .into_iter()
            .find(|id| h.store.get(id).unwrap().name == "demo")
            .unwrap();
        let mut snap = h.store.get(&id).unwrap();
        assert!(!snap.detail.to_string().contains("secret"));
        snap.labels
            .insert("com.docker.compose.project".into(), "stack".into());
        assert!(!snap.is_standalone_container());
        h.send(&docker(), 2, Command::ReadContainerConfig(id.clone()))
            .await;
        assert!(h.store.take_container_config(CommandId(2)).is_none());
        h.store.watch_container_config(CommandId(3));
        h.send(&docker(), 3, Command::ReadContainerConfig(id.clone()))
            .await;
        let baseline = h.store.take_container_config(CommandId(3)).unwrap();
        assert_eq!(baseline.spec, spec);
        assert!(baseline.running);
        let mut desired = spec;
        desired.name = Some("new-demo".into());
        let edit = crate::ContainerEdit {
            expected: baseline,
            desired,
        };
        assert!(!edit.recreates());
        let cmd = Command::EditContainer(id.clone(), Box::new(edit.clone()));
        assert!(!format!("{cmd:?}").contains("secret"));
        h.send(&docker(), 4, cmd.clone()).await;
        assert_eq!(h.store.get(&id).unwrap().name, "new-demo");
        h.send(&docker(), 5, cmd).await;
        assert!(matches!(h.store.command_result(CommandId(5)), Some(Err(_))));
        h.send(&docker(), 6, Command::Stop(id.clone())).await;
        let mut edit = edit;
        edit.expected.spec = edit.desired.clone();
        edit.expected.running = false;
        edit.desired.ports.push("8181:80".into());
        assert!(edit.recreates());
        h.send(
            &docker(),
            7,
            Command::EditContainer(id.clone(), Box::new(edit)),
        )
        .await;
        assert!(h.store.get(&id).is_none());
        let new = h
            .store
            .by_kind(&docker(), ResourceKind::Container)
            .into_iter()
            .map(|id| h.store.get(&id).unwrap())
            .find(|s| s.name == "new-demo")
            .unwrap();
        assert_eq!(new.detail["running"], false);
        assert_eq!(new.detail["ports"][0]["host_port"], 8181);
        let stack_id = rid(&docker(), ResourceKind::Container, "adef13485ae5");
        h.send(&docker(), 8, Command::ReadContainerConfig(stack_id))
            .await;
        assert!(matches!(h.store.command_result(CommandId(8)), Some(Err(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn run_container_creates_running_container_and_rejects_duplicates() {
        let h = harness(FakeOptions::default()).await;
        let spec = RunSpec {
            image: "nginx:1.27".into(),
            name: Some("web-test".into()),
            ports: vec!["8080:80".into(), "9000".into()],
            env: vec!["API_TOKEN=SECRET".into()],
            volumes: vec!["data:/data".into()],
            restart: Some("unless-stopped".into()),
            command: vec![],
        };
        h.send(&docker(), 1, Command::RunContainer(spec.clone()))
            .await;
        assert_eq!(h.store.command_result(CommandId(1)), Some(Ok(())));
        let web = h
            .store
            .by_kind(&docker(), ResourceKind::Container)
            .into_iter()
            .find(|id| h.store.get(id).unwrap().name == "web-test")
            .expect("container is created");
        let snap = h.store.get(&web).unwrap();
        assert_eq!(snap.parent, None);
        assert_eq!(snap.health, Health::Running);
        assert_eq!(snap.detail["image"], "nginx:1.27");
        assert_eq!(snap.detail["running"], true);
        assert_eq!(snap.detail["ports"].as_array().unwrap().len(), 1);
        assert_eq!(snap.detail["ports"][0]["host_port"], 8080);
        assert_eq!(snap.detail["volumes"][0], "data:/data");

        h.send(&docker(), 2, Command::RunContainer(spec)).await;
        assert!(matches!(
            h.store.command_result(CommandId(2)),
            Some(Err(BackendError::Failed(msg))) if msg.contains("already in use")
        ));
        let invalid = RunSpec {
            image: "alpine".into(),
            name: None,
            ports: vec!["0:80".into()],
            env: vec![],
            volumes: vec![],
            restart: None,
            command: vec![],
        };
        h.send(&docker(), 3, Command::RunContainer(invalid)).await;
        assert!(matches!(
            h.store.command_result(CommandId(3)),
            Some(Err(BackendError::Failed(_)))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn volumes_networks_and_attachments_follow_their_rules() {
        let h = harness(FakeOptions::default()).await;
        let volume = |name: &str| VolumeSpec {
            name: name.into(),
            driver: None,
            labels: Default::default(),
        };
        h.send(&docker(), 1, Command::CreateVolume(volume("scratch")))
            .await;
        assert_eq!(h.store.command_result(CommandId(1)), Some(Ok(())));
        h.send(&docker(), 2, Command::CreateVolume(volume("scratch")))
            .await;
        assert!(matches!(
            h.store.command_result(CommandId(2)),
            Some(Err(BackendError::Failed(_)))
        ));
        h.send(&docker(), 3, Command::CreateVolume(volume("bad name")))
            .await;
        assert!(matches!(
            h.store.command_result(CommandId(3)),
            Some(Err(BackendError::Failed(_)))
        ));

        let front_spec = NetworkSpec {
            name: "front".into(),
            driver: None,
            internal: true,
        };
        h.send(&docker(), 4, Command::CreateNetwork(front_spec.clone()))
            .await;
        assert_eq!(h.store.command_result(CommandId(4)), Some(Ok(())));
        h.send(&docker(), 5, Command::CreateNetwork(front_spec))
            .await;
        assert!(matches!(
            h.store.command_result(CommandId(5)),
            Some(Err(BackendError::Failed(_)))
        ));
        let dup_fixture = NetworkSpec {
            name: "bridge".into(),
            driver: None,
            internal: false,
        };
        h.send(&docker(), 6, Command::CreateNetwork(dup_fixture))
            .await;
        assert!(matches!(
            h.store.command_result(CommandId(6)),
            Some(Err(BackendError::Failed(_)))
        ));

        let front = rid(&docker(), ResourceKind::Network, "front");
        let web = rid(&docker(), ResourceKind::Container, "a1b0579e9739");
        h.send(
            &docker(),
            7,
            Command::ConnectNetwork(front.clone(), web.clone()),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(7)), Some(Ok(())));
        assert_eq!(
            h.store.get(&web).unwrap().detail["network"],
            "dev-stack_default, front"
        );
        h.send(
            &docker(),
            8,
            Command::ConnectNetwork(front.clone(), web.clone()),
        )
        .await;
        assert!(matches!(
            h.store.command_result(CommandId(8)),
            Some(Err(BackendError::Failed(_)))
        ));

        h.send(
            &docker(),
            9,
            Command::RemoveResource(
                front.clone(),
                RemoveOpts {
                    force: true,
                    volumes: false,
                },
            ),
        )
        .await;
        assert!(matches!(
            h.store.command_result(CommandId(9)),
            Some(Err(BackendError::Failed(msg))) if msg.contains("active endpoints")
        ));

        h.send(
            &docker(),
            10,
            Command::DisconnectNetwork(front.clone(), web.clone()),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(10)), Some(Ok(())));
        assert_eq!(
            h.store.get(&web).unwrap().detail["network"],
            "dev-stack_default"
        );
        h.send(
            &docker(),
            11,
            Command::DisconnectNetwork(front.clone(), web.clone()),
        )
        .await;
        assert!(matches!(
            h.store.command_result(CommandId(11)),
            Some(Err(BackendError::Failed(_)))
        ));
        h.send(
            &docker(),
            12,
            Command::RemoveResource(front.clone(), RemoveOpts::default()),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(12)), Some(Ok(())));
        assert!(h.store.get(&front).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn untag_image_removes_its_only_tag() {
        let h = harness(FakeOptions::default()).await;
        let alpine = rid(&docker(), ResourceKind::Image, "sha256:d3dfed77bb64");
        h.send(
            &docker(),
            1,
            Command::UntagImage(alpine.clone(), "missing:tag".into()),
        )
        .await;
        assert!(matches!(
            h.store.command_result(CommandId(1)),
            Some(Err(BackendError::Failed(_)))
        ));
        assert!(h.store.get(&alpine).is_some());
        h.send(
            &docker(),
            2,
            Command::UntagImage(alpine.clone(), "alpine:3.20".into()),
        )
        .await;
        assert_eq!(h.store.command_result(CommandId(2)), Some(Ok(())));
        assert!(h.store.get(&alpine).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn disk_usage_and_prune_reclaim_unused_resources() {
        let h = harness(FakeOptions::default()).await;
        h.store.watch_disk_usage(CommandId(1));
        h.send(&docker(), 1, Command::DiskUsage).await;
        let report = h.store.take_disk_usage(CommandId(1)).unwrap();
        assert_eq!(report.images.total, 6);
        assert_eq!(report.images.active, 5);
        assert_eq!(report.images.reclaimable_bytes, 145_752_064);
        assert_eq!(report.containers.total, 5);
        assert_eq!(report.volumes.total, 3);
        assert_eq!(report.volumes.active, 1);
        assert_eq!(report.volumes.reclaimable_bytes, 64_000_000);
        assert_eq!(report.networks_total, 2);
        assert_eq!(report.networks_unused, 1);

        h.store.watch_prune(CommandId(2));
        h.store.watch_command_output(CommandId(2));
        let containers_and_volumes = PruneOpts {
            containers: true,
            volumes: true,
            networks: true,
            ..PruneOpts::default()
        };
        h.send(&docker(), 2, Command::Prune(containers_and_volumes))
            .await;
        assert_eq!(h.store.command_result(CommandId(2)), Some(Ok(())));
        let pruned = h.store.take_prune(CommandId(2)).unwrap();
        assert_eq!(pruned.containers, 1, "only the exited redis container");
        assert_eq!(pruned.volumes, 2, "redis-data and buildcache, not pgdata");
        assert_eq!(
            pruned.networks, 0,
            "bridge is predefined, default is in use"
        );
        assert_eq!(pruned.reclaimed_bytes, 72_000_000);
        let out = String::from_utf8(h.store.take_command_output(CommandId(2)).unwrap()).unwrap();
        assert!(out.contains("Deleted Containers:"));
        assert!(out.contains("Total reclaimed space: 72.0MB"));
        assert!(
            h.store
                .get(&rid(&docker(), ResourceKind::Container, "adef13485ae5"))
                .is_none()
        );
        assert!(
            h.store
                .get(&rid(&docker(), ResourceKind::Volume, "buildcache"))
                .is_none()
        );
        assert!(
            h.store
                .get(&rid(&docker(), ResourceKind::Volume, "dev-stack_pgdata"))
                .is_some()
        );

        h.store.watch_prune(CommandId(3));
        h.send(
            &docker(),
            3,
            Command::Prune(PruneOpts {
                images: true,
                ..PruneOpts::default()
            }),
        )
        .await;
        assert_eq!(h.store.take_prune(CommandId(3)).unwrap().images, 0);

        h.store.watch_prune(CommandId(4));
        h.send(
            &docker(),
            4,
            Command::Prune(PruneOpts {
                images: true,
                all_images: true,
                ..PruneOpts::default()
            }),
        )
        .await;
        // alpine:3.20 is unused from the start; redis:7.4 became unused once its container was pruned.
        assert_eq!(h.store.take_prune(CommandId(4)).unwrap().images, 2);
        assert!(
            h.store
                .get(&rid(&docker(), ResourceKind::Image, "sha256:c6c54bbcd898"))
                .is_none()
        );
        assert!(
            h.store
                .get(&rid(&docker(), ResourceKind::Image, "sha256:d3dfed77bb64"))
                .is_none()
        );
    }
}
