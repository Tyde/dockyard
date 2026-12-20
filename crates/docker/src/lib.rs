//! Docker Engine adapter. All I/O runs on the backend runtime.
mod compose_files;
mod compose_paths;
mod compose_ssh;
mod container_edit;
mod container_files;
mod container_packages;
mod endpoint;
pub use endpoint::{test_connection, validate_host};
mod exec;
mod mapping;
mod resources;
mod streams;

use std::{collections::HashMap, sync::Arc, time::Duration};

const MAX_CONCURRENT_READS: usize = 4;
const MAX_CONCURRENT_FILE_READS: usize = 4;
const MAX_CONCURRENT_PACKAGE_READS: usize = 4;
const LIFECYCLE_LOOKBACK_SECS: i64 = 600;

use async_trait::async_trait;
use bollard::{
    Docker,
    errors::Error,
    models::{ContainerInspectResponse, EventMessageTypeEnum as Kind},
    query_parameters::{
        EventsOptionsBuilder, ListContainersOptionsBuilder, ListImagesOptions, ListVolumesOptions,
    },
};
use dockyard_core::{
    Backend, BackendError, BackendEvent, BackendId, Command, CommandEnvelope, ConnState, EventSink,
    ExecSessionId, LifecycleEvent, LifecycleKind, LogOpts, RemoveOpts, ResourceId, ResourceKind,
    ResourceSnapshot,
};
use futures_util::{StreamExt, TryStreamExt, stream};
use tokio::{sync::mpsc, task::JoinHandle};

pub struct DockerBackend {
    host: Result<String, String>,
}

impl Default for DockerBackend {
    fn default() -> Self {
        match Self::resolve_host() {
            Ok(host) => Self::at(host),
            Err(error) => Self {
                host: Err(reason(error)),
            },
        }
    }
}

impl DockerBackend {
    /// Freeze the same endpoint for both the Engine API and a companion CLI.
    pub fn resolve_host() -> Result<String, Error> {
        #[cfg(unix)]
        let default = "unix:///var/run/docker.sock";
        #[cfg(windows)]
        let default = "npipe:////./pipe/docker_engine";
        bollard::context::resolve_host(default)
    }

    pub fn at(host: impl Into<String>) -> Self {
        Self {
            host: endpoint::validate(host.into()),
        }
    }

    pub fn host(&self) -> Option<&str> {
        self.host.as_deref().ok()
    }

    /// The reference inventory in the live test must use the same host key policy.
    #[cfg(feature = "integration")]
    pub async fn integration_client(&self) -> Result<Docker, String> {
        self.connect().await
    }

    async fn connect(&self) -> Result<Docker, String> {
        let host = self.host.as_ref().map_err(Clone::clone)?;
        endpoint::client(host)
            .map_err(reason)?
            .with_timeout(Duration::from_secs(15))
            .negotiate_version()
            .await
            .map_err(reason)
    }

    async fn session(
        &self,
        sink: &EventSink,
        commands: &mut mpsc::Receiver<CommandEnvelope>,
        state: &mut Session,
    ) -> Result<(), String> {
        let docker = self.connect().await?;
        let version = docker.version().await.map_err(reason)?;
        // Replay changes from before the list so nothing can fall into the list/watch gap,
        // plus a 10-minute lookback window so recent oom/die/restart bursts appear at launch.
        let daemon_now = docker
            .info()
            .await
            .map_err(reason)?
            .system_time
            .as_deref()
            .and_then(|s| s.parse::<jiff::Timestamp>().ok())
            .unwrap_or_else(jiff::Timestamp::now);
        let connected_since =
            jiff::Timestamp::from_second(daemon_now.as_second()).unwrap_or(daemon_now);
        let since = connected_since
            .as_second()
            .saturating_sub(LIFECYCLE_LOOKBACK_SECS)
            .max(0)
            .to_string();
        let options = EventsOptionsBuilder::new().since(&since).build();
        let mut events = Box::pin(docker.events(Some(options)).ready_chunks(256));
        state
            .refresh(&docker, sink, &self.id(), Changes::all())
            .await?;
        sink.send(BackendEvent::Connection(
            self.id(),
            ConnState::Connected {
                server: "Docker Engine".into(),
                version: version.version.unwrap_or_default(),
            },
        ))
        .await
        .map_err(reason)?;
        let (finished, mut exits) = mpsc::channel::<exec::Finished>(32);
        let mut reads: tokio::task::JoinSet<Vec<dockyard_core::ComposeFile>> =
            tokio::task::JoinSet::new();
        let read_permits = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_READS));
        let mut files = tokio::task::JoinSet::new();
        let file_permits = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_FILE_READS));
        let mut packages = tokio::task::JoinSet::new();
        let package_permits = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_PACKAGE_READS));
        let mut ops = tokio::task::JoinSet::new();
        let op_permits = Arc::new(tokio::sync::Semaphore::new(1));
        state.connected_at = Some(tokio::time::Instant::now());
        loop {
            tokio::select! {
                Some((id, engine_id, result)) = exits.recv() => {
                    if state.execs.get(&id).is_some_and(|s|s.engine_id==engine_id){
                        state.execs.remove(&id);
                        sink.send(BackendEvent::ExecClosed(id,result)).await.map_err(reason)?;
                    }
                }
                Some(response) = reads.join_next_with_id() => {
                    let (task_id, result) = match response {
                        Ok((task_id, files)) => (task_id, Ok(files)),
                        Err(err) => (err.id(), Err(())),
                    };
                    let Some((id, project)) = state.reads.remove(&task_id) else {
                        continue;
                    };
                    let result = match result {
                        Ok(files) => {
                            let extra_paths: Vec<String> = files
                                .iter()
                                .filter(|f| f.source.is_ok())
                                .map(|f| f.path.clone())
                                .collect();
                            state.compose_extra_paths.insert(project, extra_paths);
                            sink.send(BackendEvent::ComposeFiles(id, files))
                                .await
                                .map_err(reason)?;
                            Ok(())
                        }
                        Err(()) => Err(BackendError::Failed("Compose file reader stopped".into())),
                    };
                    sink.send(BackendEvent::CommandDone(id, result))
                        .await
                        .map_err(reason)?;
                }
                Some(response) = files.join_next_with_id() => {
                    let (task_id, result) = match response {
                        Ok((task_id, result)) => (task_id, result),
                        Err(err) => (
                            err.id(),
                            Err(BackendError::Failed("Container file worker stopped".into())),
                        ),
                    };
                    let Some(id) = state.files.remove(&task_id) else {
                        continue;
                    };
                    let done = match result {
                        Ok(response) => {
                            sink.send(BackendEvent::ContainerFiles(id, response))
                                .await
                                .map_err(reason)?;
                            Ok(())
                        }
                        Err(error) => Err(error),
                    };
                    sink.send(BackendEvent::CommandDone(id, done))
                        .await
                        .map_err(reason)?;
                }
                Some(response) = packages.join_next_with_id() => {
                    let (task_id, result) = match response {
                        Ok((task_id, result)) => (task_id, result),
                        Err(err) => (
                            err.id(),
                            Err(BackendError::Failed("Container package worker stopped".into())),
                        ),
                    };
                    let Some(id) = state.packages.remove(&task_id) else {
                        continue;
                    };
                    let done = match result {
                        Ok(inventory) => {
                            sink.send(BackendEvent::ContainerPackages(id, inventory))
                                .await
                                .map_err(reason)?;
                            Ok(())
                        }
                        Err(error) => Err(error),
                    };
                    sink.send(BackendEvent::CommandDone(id, done))
                        .await
                        .map_err(reason)?;
                }
                Some(response) = ops.join_next_with_id() => {
                    let (task_id, result) = match response {
                        Ok((task_id, res)) => (task_id, res),
                        Err(err) => (
                            err.id(),
                            Err(BackendError::Failed("Remote Compose worker stopped".into())),
                        ),
                    };
                    let Some(id) = state.ops.remove(&task_id) else {
                        continue;
                    };
                    sink.send(BackendEvent::CommandDone(id, result))
                        .await
                        .map_err(reason)?;
                }
                envelope = commands.recv() => {
                    let Some(envelope) = envelope else { return Ok(()) };
                    let result = match envelope.cmd {
                        Command::ReadCompose(project) => {
                            let host = self.host().unwrap_or_default();
                            match compose_files::Request::new(host, &project, &state.inventory) {
                                Ok(request) => {
                                    let permits = Arc::clone(&read_permits);
                                    let client = docker.clone();
                                    let handle = reads.spawn(async move {
                                        let _permit = permits.acquire_owned().await.ok();
                                        request.read(client).await
                                    });
                                    state.reads.insert(handle.id(), (envelope.id, project));
                                    continue;
                                }
                                Err(error) => Err(error),
                            }
                        }
                        Command::ListContainerDir(container, path) => {
                            match container_files::Request::new(
                                &container,
                                &path,
                                container_files::Operation::List,
                                &state.inventory,
                            ) {
                                Ok(request) => {
                                    let permits = Arc::clone(&file_permits);
                                    let client = docker.clone();
                                    let handle = files.spawn(async move {
                                        let _permit = permits.acquire_owned().await.ok();
                                        request.execute(client).await
                                    });
                                    state.files.insert(handle.id(), envelope.id);
                                    continue;
                                }
                                Err(error) => Err(error),
                            }
                        }
                        Command::ReadContainerFile(container, path) => {
                            match container_files::Request::new(
                                &container,
                                &path,
                                container_files::Operation::Read,
                                &state.inventory,
                            ) {
                                Ok(request) => {
                                    let permits = Arc::clone(&file_permits);
                                    let client = docker.clone();
                                    let handle = files.spawn(async move {
                                        let _permit = permits.acquire_owned().await.ok();
                                        request.execute(client).await
                                    });
                                    state.files.insert(handle.id(), envelope.id);
                                    continue;
                                }
                                Err(error) => Err(error),
                            }
                        }
                        Command::InspectContainerPackages(container) => {
                            match container_packages::Request::new(&container, &state.inventory) {
                                Ok(request) => {
                                    let permits = Arc::clone(&package_permits);
                                    let client = docker.clone();
                                    let handle = packages.spawn(async move {
                                        let _permit = permits.acquire_owned().await.ok();
                                        request.execute(client).await
                                    });
                                    state.packages.insert(handle.id(), envelope.id);
                                    continue;
                                }
                                Err(error) => Err(error),
                            }
                        }
                        Command::WriteCompose(write) => {
                            let host = self.host().unwrap_or_default();
                            let allowed_extra = state
                                .compose_extra_paths
                                .get(&write.project)
                                .map(Vec::as_slice)
                                .unwrap_or(&[]);
                            match compose_files::WriteRequest::new(
                                host,
                                write,
                                &state.inventory,
                                allowed_extra,
                            ) {
                                Ok(request) => {
                                    let permits = Arc::clone(&op_permits);
                                    let client = docker.clone();
                                    let handle = ops.spawn(async move {
                                        let _permit = permits.acquire_owned().await.ok();
                                        request.execute(client).await
                                    });
                                    state.ops.insert(handle.id(), envelope.id);
                                    continue;
                                }
                                Err(error) => Err(error),
                            }
                        }
                        Command::RemoteCompose(project, action) => {
                            let host = self.host().unwrap_or_default();
                            let allowed_extra = state
                                .compose_extra_paths
                                .get(&project)
                                .map(Vec::as_slice)
                                .unwrap_or(&[]);
                            match compose_files::ComposeRequest::new(
                                host,
                                project,
                                action,
                                &state.inventory,
                                allowed_extra,
                            ) {
                                Ok(request) => {
                                    let permits = Arc::clone(&op_permits);
                                    let client = docker.clone();
                                    let cmd_id = envelope.id;
                                    let cmd_sink = sink.clone();
                                    let handle = ops.spawn(async move {
                                        let _permit = permits.acquire_owned().await.ok();
                                        request.execute(client, cmd_id, cmd_sink).await
                                    });
                                    state.ops.insert(handle.id(), envelope.id);
                                    continue;
                                }
                                Err(error) => Err(error),
                            }
                        }
                        Command::CreateRemoteStack(spec) => {
                            let host = self.host().unwrap_or_default();
                            let backend_id = self.id();
                            match compose_files::CreateStackRequest::new(
                                host,
                                &backend_id,
                                spec,
                                &state.inventory,
                            ) {
                                Ok(request) => {
                                    let permits = Arc::clone(&op_permits);
                                    let client = docker.clone();
                                    let cmd_id = envelope.id;
                                    let cmd_sink = sink.clone();
                                    let handle = ops.spawn(async move {
                                        let _permit = permits.acquire_owned().await.ok();
                                        request.execute(client, cmd_id, cmd_sink).await
                                    });
                                    state.ops.insert(handle.id(), envelope.id);
                                    continue;
                                }
                                Err(error) => Err(error),
                            }
                        }
                        Command::CreateRemoteStackFile(file) => {
                            let host = self.host().unwrap_or_default();
                            match compose_files::CreateFileRequest::new(
                                host,
                                file,
                                &state.inventory,
                            ) {
                                Ok(request) => {
                                    let permits = Arc::clone(&op_permits);
                                    let client = docker.clone();
                                    let handle = ops.spawn(async move {
                                        let _permit = permits.acquire_owned().await.ok();
                                        request.execute(client).await
                                    });
                                    state.ops.insert(handle.id(), envelope.id);
                                    continue;
                                }
                                Err(error) => Err(error),
                            }
                        }
                        Command::DeleteRemoteStack(project) => {
                            let host = self.host().unwrap_or_default();
                            let allowed_extra = state
                                .compose_extra_paths
                                .get(&project)
                                .map(Vec::as_slice)
                                .unwrap_or(&[]);
                            match compose_files::DeleteStackRequest::new(
                                host,
                                project,
                                &state.inventory,
                                allowed_extra,
                            ) {
                                Ok(request) => {
                                    let permits = Arc::clone(&op_permits);
                                    let client = docker.clone();
                                    let cmd_id = envelope.id;
                                    let cmd_sink = sink.clone();
                                    let handle = ops.spawn(async move {
                                        let _permit = permits.acquire_owned().await.ok();
                                        request.execute(client, cmd_id, cmd_sink).await
                                    });
                                    state.ops.insert(handle.id(), envelope.id);
                                    continue;
                                }
                                Err(error) => Err(error),
                            }
                        }
                        Command::PullImage(reference) => {
                            let permits = Arc::clone(&op_permits);
                            let client = docker.clone();
                            let cmd_id = envelope.id;
                            let cmd_sink = sink.clone();
                            let handle = ops.spawn(async move {
                                let _permit = permits.acquire_owned().await.ok();
                                resources::pull_image(&client, &cmd_sink, cmd_id, &reference).await
                            });
                            state.ops.insert(handle.id(), envelope.id);
                            continue;
                        }
                        cmd @ (Command::ReadContainerConfig(_) | Command::EditContainer(..)) => {
                            let id = cmd.target().expect("container command has a target").clone();
                            if state.inventory.get(&id).is_some_and(ResourceSnapshot::can_edit_container) {
                                let edit = match cmd {
                                    Command::EditContainer(_, edit) => Some(edit),
                                    _ => None,
                                };
                                let permits = Arc::clone(&op_permits);
                                let client = docker.clone();
                                let cmd_sink = sink.clone();
                                let cmd_id = envelope.id;
                                let handle = ops.spawn(async move {
                                    let permit = permits.acquire_owned().await.ok();
                                    // Let an active swap finish recovery even if the event stream reconnects.
                                    tokio::spawn(async move {
                                        let _permit = permit;
                                        container_edit::execute(&client,&id.key,edit,&cmd_sink,cmd_id).await
                                    }).await.map_err(|_|BackendError::Failed("Container edit worker stopped".into()))?
                                });
                                state.ops.insert(handle.id(), cmd_id);
                                continue;
                            }
                            Err(BackendError::Failed("Select a running or stopped standalone container.".into()))
                        }
                        Command::RunContainer(spec) => {
                            let permits = Arc::clone(&op_permits);
                            let client = docker.clone();
                            let cmd_id = envelope.id;
                            let cmd_sink = sink.clone();
                            let handle = ops.spawn(async move {
                                let _permit = permits.acquire_owned().await.ok();
                                resources::run_container(&client, &cmd_sink, cmd_id, spec).await
                            });
                            state.ops.insert(handle.id(), envelope.id);
                            continue;
                        }
                        Command::DiskUsage => {
                            // Snapshot the network names now; the engine call runs off-loop.
                            let networks = resources::NetworkUsage::from_inventory(&state.inventory);
                            let permits = Arc::clone(&op_permits);
                            let client = docker.clone();
                            let cmd_id = envelope.id;
                            let cmd_sink = sink.clone();
                            let handle = ops.spawn(async move {
                                let _permit = permits.acquire_owned().await.ok();
                                resources::disk_usage(&client, &cmd_sink, cmd_id, networks).await
                            });
                            state.ops.insert(handle.id(), envelope.id);
                            continue;
                        }
                        Command::Prune(opts) => {
                            let permits = Arc::clone(&op_permits);
                            let client = docker.clone();
                            let cmd_id = envelope.id;
                            let cmd_sink = sink.clone();
                            let handle = ops.spawn(async move {
                                let _permit = permits.acquire_owned().await.ok();
                                resources::prune(&client, &cmd_sink, cmd_id, opts).await
                            });
                            state.ops.insert(handle.id(), envelope.id);
                            continue;
                        }
                        cmd => state.command(&docker, sink, cmd, &finished).await,
                    };
                    sink.send(BackendEvent::CommandDone(envelope.id, result)).await.map_err(reason)?;
                }
                batch = events.next() => {
                    let mut changes = Changes::default();
                    let mut lifecycle = Vec::new();
                    let backend = self.id();
                    for event in batch.ok_or("Docker event stream ended")? {
                        let event = event.map_err(reason)?;
                        let ts = event_timestamp(&event);
                        if let Some(item) = parse_lifecycle(&backend, &event) {
                            lifecycle.push(item);
                        }
                        if ts.is_none_or(|at| at >= connected_since) {
                            changes.record(event);
                        }
                    }
                    if changes != Changes::default() {
                        state.refresh(&docker, sink, &backend, changes).await?;
                    }
                    for (id, ev) in lifecycle {
                        if state.inventory.contains_key(&id) {
                            sink.send(BackendEvent::Lifecycle(id, ev))
                                .await
                                .map_err(reason)?;
                        }
                    }
                }
            }
        }
    }
}

fn event_timestamp(event: &bollard::models::EventMessage) -> Option<jiff::Timestamp> {
    event
        .time_nano
        .filter(|ns| *ns > 0)
        .and_then(|ns| jiff::Timestamp::from_nanosecond(i128::from(ns)).ok())
        .or_else(|| {
            event
                .time
                .filter(|s| *s > 0)
                .and_then(|s| jiff::Timestamp::from_second(s).ok())
        })
}

fn parse_lifecycle(
    backend: &BackendId,
    event: &bollard::models::EventMessage,
) -> Option<(ResourceId, LifecycleEvent)> {
    if event.typ != Some(Kind::CONTAINER) {
        return None;
    }
    let kind = match event.action.as_deref()? {
        "oom" => LifecycleKind::Oom,
        "die" => LifecycleKind::Die,
        "restart" => LifecycleKind::Restart,
        _ => return None,
    };
    let actor = event.actor.as_ref()?;
    let key = actor.id.as_deref().filter(|id| !id.is_empty())?;
    let attrs = actor.attributes.as_ref();
    let exit_code = (kind == LifecycleKind::Die)
        .then(|| attrs?.get("exitCode")?.trim().parse::<i64>().ok())
        .flatten();
    let detail = attrs
        .and_then(|a| a.get("signal"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| {
            let mut text = format!("signal {s}");
            if text.len() > 64 {
                let mut end = 64;
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
            }
            text
        });
    Some((
        ResourceId::new(backend, ResourceKind::Container, key),
        LifecycleEvent {
            at: event_timestamp(event).unwrap_or_else(jiff::Timestamp::now),
            kind,
            exit_code,
            detail,
        },
    ))
}

fn reason(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[async_trait]
impl Backend for DockerBackend {
    fn id(&self) -> BackendId {
        match self.host() {
            Some(host) if host.starts_with("ssh://") => BackendId(format!("docker:{host}")),
            Some(host)
                if host.starts_with("tcp://")
                    || host.starts_with("http://")
                    || host.starts_with("https://") =>
            {
                BackendId("docker:remote".into())
            }
            Some(_) => BackendId("docker:local".into()),
            None => BackendId("docker:unavailable".into()),
        }
    }
    async fn run(&self, sink: EventSink, mut commands: mpsc::Receiver<CommandEnvelope>) {
        let mut delay = Duration::from_secs(1);
        loop {
            if sink
                .send(BackendEvent::Connection(self.id(), ConnState::Connecting))
                .await
                .is_err()
            {
                return;
            }
            let mut state = Session::default();
            let outcome = self.session(&sink, &mut commands, &mut state).await;
            // A server that immediately closes /events should also back off.
            if state
                .connected_at
                .is_some_and(|start| start.elapsed() >= Duration::from_secs(30))
            {
                delay = Duration::from_secs(1);
            }
            for (_, id) in state
                .reads
                .drain()
                .map(|(tid, (id, _))| (tid, id))
                .chain(state.files.drain())
                .chain(state.packages.drain())
                .chain(state.ops.drain())
            {
                if sink
                    .send(BackendEvent::CommandDone(
                        id,
                        Err(BackendError::Disconnected),
                    ))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            for (id, session) in state.execs.drain() {
                drop(session);
                if sink
                    .send(BackendEvent::ExecClosed(
                        id,
                        Err(BackendError::Disconnected),
                    ))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            let Err(mut reason) = outcome else {
                return;
            };
            state.logs.clear();
            state.stats.clear();
            if self.host().is_some_and(|host| host.starts_with("ssh://")) {
                reason.push_str(
                    ". Check SSH access, the known host key and remote Docker permissions.",
                );
            }
            if sink
                .send(BackendEvent::Connection(
                    self.id(),
                    ConnState::Disconnected { reason },
                ))
                .await
                .is_err()
            {
                return;
            }
            // Store removal cascades, clearing log cursors, stats and the app's
            // subscriptions even for containers that return with the same ID.
            for snapshot in state.inventory.into_values().filter(|s| s.parent.is_none()) {
                if sink.send(BackendEvent::Removed(snapshot.id)).await.is_err() {
                    return;
                }
            }
            let retry = tokio::time::sleep(delay);
            tokio::pin!(retry);
            delay = (delay * 2).min(Duration::from_secs(30));
            loop {
                let envelope = tokio::select! {
                    _ = &mut retry, if self.host().is_some() => break,
                    next = commands.recv() => match next {
                        Some(envelope) => envelope,
                        None => return,
                    }
                };
                let error = match envelope.cmd {
                    Command::Start(_)
                    | Command::Stop(_)
                    | Command::Restart(_)
                    | Command::FollowLogs(..)
                    | Command::UnfollowLogs(_)
                    | Command::ReadCompose(_)
                    | Command::ListContainerDir(..)
                    | Command::ReadContainerFile(..)
                    | Command::InspectContainerPackages(..)
                    | Command::Exec(_, _)
                    | Command::ExecInput(_, _)
                    | Command::ExecResize(_, _, _)
                    | Command::ExecClose(_)
                    | Command::Remove(_)
                    | Command::RemoveResource(..)
                    | Command::Pause(_)
                    | Command::Unpause(_)
                    | Command::PullImage(_)
                    | Command::UntagImage(..)
                    | Command::ReadContainerConfig(_)
                    | Command::EditContainer(..)
                    | Command::RunContainer(_)
                    | Command::CreateVolume(_)
                    | Command::CreateNetwork(_)
                    | Command::ConnectNetwork(..)
                    | Command::DisconnectNetwork(..)
                    | Command::DiskUsage
                    | Command::Prune(_) => BackendError::Disconnected,
                    _ => unsupported(),
                };
                if sink
                    .send(BackendEvent::CommandDone(envelope.id, Err(error)))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
    }
}

fn unsupported() -> BackendError {
    BackendError::Unsupported(
        "Docker backend does not support this command. Supported: container start, stop, \
         restart, pause, unpause, exec and logs; resource removal; image pull and untag; run \
         container; volume and network create; network connect and disconnect; disk usage and prune"
            .into(),
    )
}

#[derive(Default, PartialEq)]
struct Changes {
    containers: bool,
    images: bool,
    volumes: bool,
    networks: bool,
}
impl Changes {
    fn record(&mut self, event: bollard::models::EventMessage) {
        match event.typ {
            Some(Kind::CONTAINER)
                if !event
                    .action
                    .as_deref()
                    .is_some_and(|s| s.starts_with("exec_")) =>
            {
                self.containers = true
            }
            Some(Kind::IMAGE) => self.images = true,
            Some(Kind::NETWORK) => {
                self.networks = true;
                self.containers = true;
            }
            Some(Kind::VOLUME) => self.volumes = true,
            _ => {}
        }
    }

    fn all() -> Self {
        Self {
            containers: true,
            images: true,
            volumes: true,
            networks: true,
        }
    }
    fn includes(&self, kind: ResourceKind) -> bool {
        match kind {
            ResourceKind::Image => self.images,
            ResourceKind::Volume => self.volumes,
            ResourceKind::Network => self.networks,
            _ => self.containers,
        }
    }
}

async fn inspect_all(docker: &Docker) -> Result<Vec<ContainerInspectResponse>, Error> {
    let list = docker
        .list_containers(Some(ListContainersOptionsBuilder::new().all(true).build()))
        .await?;
    stream::iter(list.into_iter().filter_map(|c| c.id))
        .map(|key| async move {
            match docker.inspect_container(&key, None).await {
                Ok(c) => Ok(Some(c)),
                // A container can disappear between list and inspect.
                Err(Error::DockerResponseServerError {
                    status_code: 404, ..
                }) => Ok(None),
                Err(error) => Err(error),
            }
        })
        .buffer_unordered(8)
        .try_filter_map(|c| async move { Ok(c) })
        .try_collect()
        .await
}

struct Worker(JoinHandle<()>);
impl Drop for Worker {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Default)]
struct Session {
    reads: HashMap<tokio::task::Id, (dockyard_core::CommandId, ResourceId)>,
    files: HashMap<tokio::task::Id, dockyard_core::CommandId>,
    packages: HashMap<tokio::task::Id, dockyard_core::CommandId>,
    ops: HashMap<tokio::task::Id, dockyard_core::CommandId>,
    compose_extra_paths: HashMap<ResourceId, Vec<String>>,
    connected_at: Option<tokio::time::Instant>,
    inventory: HashMap<ResourceId, ResourceSnapshot>,
    stats: HashMap<ResourceId, Worker>,
    logs: HashMap<ResourceId, (LogOpts, Worker)>,
    execs: HashMap<ExecSessionId, exec::ExecSession>,
}

enum ContainerAction {
    Start,
    Stop,
    Restart,
    Pause,
    Unpause,
}

impl Session {
    async fn command(
        &mut self,
        docker: &Docker,
        sink: &EventSink,
        cmd: Command,
        finished: &mpsc::Sender<exec::Finished>,
    ) -> Result<(), BackendError> {
        match cmd {
            Command::Start(id) => {
                self.container_action(docker, id, ContainerAction::Start)
                    .await?;
            }
            Command::Stop(id) => {
                self.container_action(docker, id, ContainerAction::Stop)
                    .await?;
            }
            Command::Restart(id) => {
                self.container_action(docker, id, ContainerAction::Restart)
                    .await?;
            }
            Command::Exec(id, opts) => {
                if self.execs.contains_key(&opts.session) {
                    return Err(BackendError::Failed(format!(
                        "exec session {:?} is already active",
                        opts.session
                    )));
                }
                if id.kind != ResourceKind::Container || !self.inventory.contains_key(&id) {
                    return Err(BackendError::NotFound(id));
                }
                if self.inventory[&id].detail["status"] != "running" {
                    return Err(BackendError::Failed("Container is not running".into()));
                }
                let session = exec::start(docker, id, opts, sink.clone(), finished.clone()).await?;
                self.execs.insert(session.id, session);
            }
            Command::ExecInput(session, bytes) => {
                let exec = self.execs.get_mut(&session).ok_or_else(|| {
                    BackendError::Failed(format!("exec session {session:?} is not active"))
                })?;
                exec.write(&bytes).await?;
            }
            Command::ExecResize(session, cols, rows) => {
                let exec = self.execs.get(&session).ok_or_else(|| {
                    BackendError::Failed(format!("exec session {session:?} is not active"))
                })?;
                docker
                    .resize_exec(
                        &exec.engine_id,
                        bollard::exec::ResizeExecOptions {
                            width: cols,
                            height: rows,
                        },
                    )
                    .await
                    .map_err(|e| BackendError::Failed(reason(e)))?;
            }
            Command::ExecClose(session) => {
                if let Some(exec) = self.execs.remove(&session) {
                    drop(exec);
                    sink.send(BackendEvent::ExecClosed(session, Ok(())))
                        .await
                        .map_err(|e| BackendError::Failed(reason(e)))?;
                }
            }
            Command::FollowLogs(id, opts)
                if id.kind == ResourceKind::Container && !opts.previous =>
            {
                if !self.inventory.contains_key(&id) {
                    return Err(BackendError::NotFound(id));
                }
                let worker = Worker(tokio::spawn(streams::logs(
                    docker.clone(),
                    id.clone(),
                    opts.clone(),
                    sink.clone(),
                )));
                self.logs.insert(id, (opts, worker));
            }
            Command::UnfollowLogs(id) if id.kind == ResourceKind::Container => {
                self.logs.remove(&id);
            }
            Command::Remove(id) => {
                resources::remove(docker, &self.inventory, &id, RemoveOpts::default()).await?;
            }
            Command::RemoveResource(id, opts) => {
                resources::remove(docker, &self.inventory, &id, opts).await?;
            }
            Command::Pause(id) => {
                self.container_action(docker, id, ContainerAction::Pause)
                    .await?;
            }
            Command::Unpause(id) => {
                self.container_action(docker, id, ContainerAction::Unpause)
                    .await?;
            }
            Command::UntagImage(id, tag) => {
                resources::untag(docker, &self.inventory, &id, &tag).await?;
            }
            Command::CreateVolume(spec) => {
                resources::create_volume(docker, &self.inventory, spec).await?;
            }
            Command::CreateNetwork(spec) => {
                resources::create_network(docker, &self.inventory, spec).await?;
            }
            Command::ConnectNetwork(network, container) => {
                resources::connect(docker, &self.inventory, &network, &container, true).await?;
            }
            Command::DisconnectNetwork(network, container) => {
                resources::connect(docker, &self.inventory, &network, &container, false).await?;
            }
            _ => return Err(unsupported()),
        }
        Ok(())
    }

    async fn container_action(
        &self,
        docker: &Docker,
        id: ResourceId,
        action: ContainerAction,
    ) -> Result<(), BackendError> {
        if id.kind != ResourceKind::Container || !self.inventory.contains_key(&id) {
            return Err(BackendError::NotFound(id));
        }
        tokio::time::timeout(Duration::from_secs(15), async {
            match action {
                ContainerAction::Start => docker.start_container(&id.key, None).await.map(|_| ()),
                ContainerAction::Stop => docker.stop_container(&id.key, None).await.map(|_| ()),
                ContainerAction::Restart => docker.restart_container(&id.key, None).await,
                ContainerAction::Pause => docker.pause_container(&id.key).await,
                ContainerAction::Unpause => docker.unpause_container(&id.key).await,
            }
        })
        .await
        .map_err(|_| {
            BackendError::Failed(
                "Docker request timed out. Check the container state before retrying.".into(),
            )
        })?
        .map_err(|error| match error {
            Error::DockerResponseServerError {
                status_code: 404, ..
            } => BackendError::NotFound(id),
            error => BackendError::Failed(reason(error)),
        })
    }

    async fn refresh(
        &mut self,
        docker: &Docker,
        sink: &EventSink,
        backend: &BackendId,
        changes: Changes,
    ) -> Result<(), String> {
        let containers = if changes.containers {
            inspect_all(docker).await.map_err(reason)?
        } else {
            vec![]
        };
        let images = if changes.images {
            docker
                .list_images(None::<ListImagesOptions>)
                .await
                .map_err(reason)?
        } else {
            vec![]
        };
        let volumes = if changes.volumes {
            docker
                .list_volumes(None::<ListVolumesOptions>)
                .await
                .map_err(reason)?
                .volumes
                .unwrap_or_default()
        } else {
            vec![]
        };
        let networks = if changes.networks {
            docker.list_networks(None).await.map_err(reason)?
        } else {
            vec![]
        };
        let mut old = std::mem::take(&mut self.inventory);
        // Reparent surviving containers before removing obsolete groups. Store removal cascades.
        for snapshot in mapping::snapshots(backend, containers, images, volumes, networks) {
            let id = snapshot.id.clone();
            let previous = old.remove(&id);
            if previous.as_ref() != Some(&snapshot) {
                sink.send(BackendEvent::Upsert(snapshot.clone()))
                    .await
                    .map_err(reason)?;
            }
            if id.kind == ResourceKind::Container {
                if snapshot.detail["running"] == true {
                    if self.stats.get(&id).is_none_or(|w| w.0.is_finished()) {
                        self.stats.insert(
                            id.clone(),
                            Worker(tokio::spawn(streams::stats(
                                docker.clone(),
                                id.clone(),
                                sink.clone(),
                            ))),
                        );
                    }
                    if previous.as_ref().is_some_and(|p| {
                        p.detail["running"] != true
                            || p.detail["started_at"] != snapshot.detail["started_at"]
                    }) && let Some((opts, _)) = self.logs.remove(&id)
                    {
                        let mut resume = opts;
                        // Include messages written before the restart event reached us.
                        resume.since = snapshot.detail["started_at"]
                            .as_str()
                            .and_then(|s| s.parse().ok());
                        resume.tail = if resume.since.is_some() {
                            None
                        } else {
                            Some(0)
                        };
                        let worker = Worker(tokio::spawn(streams::logs(
                            docker.clone(),
                            id.clone(),
                            resume.clone(),
                            sink.clone(),
                        )));
                        self.logs.insert(id.clone(), (resume, worker));
                    }
                } else {
                    self.stats.remove(&id);
                }
            }
            self.inventory.insert(id, snapshot);
        }
        for (id, snap) in old {
            if changes.includes(id.kind) {
                self.stats.remove(&id);
                self.logs.remove(&id);
                let sessions = self
                    .execs
                    .iter()
                    .filter_map(|(session, exec)| (exec.container == id).then_some(*session))
                    .collect::<Vec<_>>();
                for session in sessions {
                    self.execs.remove(&session);
                    sink.send(BackendEvent::ExecClosed(
                        session,
                        Err(BackendError::NotFound(id.clone())),
                    ))
                    .await
                    .map_err(reason)?;
                }
                sink.send(BackendEvent::Removed(id)).await.map_err(reason)?;
            } else {
                self.inventory.insert(id, snap);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{CommandId, Health};

    #[test]
    fn recorded_inspect_response() {
        let c = serde_json::from_str(include_str!("../fixtures/inspect.json")).unwrap();
        let rows = mapping::snapshots(
            &DockerBackend::default().id(),
            vec![c],
            vec![],
            vec![],
            vec![],
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "small_hodgkin");
        assert_eq!(rows[0].health, Health::Healthy);
        assert_eq!(rows[0].detail["running"], true);
    }

    #[tokio::test]
    async fn unavailable_engine_still_answers_every_command() {
        let backend = DockerBackend::at("invalid://missing");
        let id = ResourceId::new(&backend.id(), ResourceKind::Container, "c");
        let (sink, mut events) = EventSink::channel(8);
        let (tx, rx) = mpsc::channel(8);
        for (n, cmd) in [
            Command::Scale(id.clone(), 1),
            Command::Remove(id.clone()),
            Command::UnfollowLogs(id.clone()),
            Command::ListContainerDir(id.clone(), "/".into()),
            Command::ReadContainerFile(id, "/app/README.md".into()),
        ]
        .into_iter()
        .enumerate()
        {
            tx.send(CommandEnvelope {
                id: CommandId(n as u64),
                cmd,
            })
            .await
            .unwrap();
        }
        drop(tx);
        backend.run(sink, rx).await;
        assert!(matches!(
            events.recv().await,
            Some(BackendEvent::Connection(_, ConnState::Connecting))
        ));
        assert!(matches!(
            events.recv().await,
            Some(BackendEvent::Connection(_, ConnState::Disconnected { .. }))
        ));
        assert!(matches!(
            events.recv().await,
            Some(BackendEvent::CommandDone(
                CommandId(0),
                Err(BackendError::Unsupported(_))
            ))
        ));
        for id in 1..=4 {
            assert_eq!(
                events.recv().await,
                Some(BackendEvent::CommandDone(
                    CommandId(id),
                    Err(BackendError::Disconnected)
                ))
            );
        }
        assert!(events.recv().await.is_none());
    }

    #[tokio::test]
    async fn http_standin_removes_and_pauses_containers() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (seen_tx, mut seen) = mpsc::unbounded_channel::<String>();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap() == 0 {
                    continue;
                }
                let mut header = String::new();
                while reader.read_line(&mut header).await.unwrap() > 0 && header != "\r\n" {
                    header.clear();
                }
                seen_tx.send(line).unwrap();
                socket
                    .write_all(
                        b"HTTP/1.1 204 No Content\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                    )
                    .await
                    .unwrap();
            }
        });

        let docker =
            Docker::connect_with_http(&format!("http://{addr}"), 5, bollard::API_DEFAULT_VERSION)
                .unwrap();
        let backend = BackendId("docker:local".into());
        let id = ResourceId::new(&backend, ResourceKind::Container, "c1");
        let mut session = Session::default();
        session.inventory.insert(
            id.clone(),
            ResourceSnapshot {
                id: id.clone(),
                parent: None,
                name: "web".into(),
                health: Health::Running,
                labels: Default::default(),
                detail: serde_json::json!({"status": "running", "running": true}),
            },
        );
        let (sink, _events) = EventSink::channel(8);
        let (finished, _exits) = mpsc::channel::<exec::Finished>(1);

        resources::remove(
            &docker,
            &session.inventory,
            &id,
            RemoveOpts {
                force: true,
                volumes: true,
            },
        )
        .await
        .unwrap();
        session
            .command(&docker, &sink, Command::Pause(id.clone()), &finished)
            .await
            .unwrap();

        let remove = seen.recv().await.unwrap();
        assert!(remove.starts_with("DELETE "), "{remove}");
        assert!(remove.contains("/containers/c1?"), "{remove}");
        assert!(
            remove.contains("force=true") && remove.contains("v=true"),
            "{remove}"
        );
        let pause = seen.recv().await.unwrap();
        assert!(pause.starts_with("POST "), "{pause}");
        assert!(pause.contains("/containers/c1/pause "), "{pause}");

        // Unknown ids never reach the engine.
        let missing = ResourceId::new(&backend, ResourceKind::Container, "nope");
        assert_eq!(
            resources::remove(&docker, &session.inventory, &missing, RemoveOpts::default()).await,
            Err(BackendError::NotFound(missing.clone()))
        );
        server.abort();
    }

    #[test]
    fn parses_container_lifecycle_events_and_timestamps() {
        let backend = BackendId("docker:local".into());
        let oom: bollard::models::EventMessage = serde_json::from_value(serde_json::json!({
            "Type": "container",
            "Action": "oom",
            "Actor": {"ID": "c1", "Attributes": {}},
            "time": 1700000000,
            "timeNano": 1_700_000_000_123_456_789_i64
        }))
        .unwrap();
        let (id, ev) = parse_lifecycle(&backend, &oom).unwrap();
        assert_eq!(id.key, "c1");
        assert_eq!(ev.kind, LifecycleKind::Oom);
        assert_eq!(
            ev.at,
            jiff::Timestamp::from_nanosecond(1_700_000_000_123_456_789).unwrap()
        );
        assert_eq!(ev.exit_code, None);

        let die: bollard::models::EventMessage = serde_json::from_value(serde_json::json!({
            "Type": "container",
            "Action": "die",
            "Actor": {"ID": "c1", "Attributes": {"exitCode": "137", "signal": "9"}},
            "time": 1700000005
        }))
        .unwrap();
        let (_, ev) = parse_lifecycle(&backend, &die).unwrap();
        assert_eq!(ev.kind, LifecycleKind::Die);
        assert_eq!(ev.at, jiff::Timestamp::from_second(1700000005).unwrap());
        assert_eq!(ev.exit_code, Some(137));
        assert_eq!(ev.detail.as_deref(), Some("signal 9"));

        let restart: bollard::models::EventMessage = serde_json::from_value(serde_json::json!({
            "Type": "container",
            "Action": "restart",
            "Actor": {"ID": "c2"},
            "time": 1700000010
        }))
        .unwrap();
        let (id, ev) = parse_lifecycle(&backend, &restart).unwrap();
        assert_eq!(id.key, "c2");
        assert_eq!(ev.kind, LifecycleKind::Restart);

        let ignored: bollard::models::EventMessage = serde_json::from_value(serde_json::json!({
            "Type": "network",
            "Action": "destroy",
            "Actor": {"ID": "n1"}
        }))
        .unwrap();
        assert!(parse_lifecycle(&backend, &ignored).is_none());

        let missing_id: bollard::models::EventMessage = serde_json::from_value(serde_json::json!({
            "Type": "container",
            "Action": "oom",
            "Actor": {"ID": ""}
        }))
        .unwrap();
        assert!(parse_lifecycle(&backend, &missing_id).is_none());
    }
}
