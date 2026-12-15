//! Docker Engine adapter. All I/O runs on the backend runtime.
mod compose_files;
mod compose_paths;
mod compose_ssh;
mod endpoint;
mod exec;
mod mapping;
mod streams;

use std::{collections::HashMap, sync::Arc, time::Duration};

const MAX_CONCURRENT_READS: usize = 4;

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
    ExecSessionId, LogOpts, ResourceId, ResourceKind, ResourceSnapshot,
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
        // Replay changes from before the list so nothing can fall into the list/watch gap.
        let since = docker
            .info()
            .await
            .map_err(reason)?
            .system_time
            .as_deref()
            .and_then(|s| s.parse::<jiff::Timestamp>().ok())
            .unwrap_or_else(jiff::Timestamp::now)
            .as_second()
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
        let mut reads = tokio::task::JoinSet::new();
        let read_permits = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_READS));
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
                    let Some(id) = state.reads.remove(&task_id) else {
                        continue;
                    };
                    let result = match result {
                        Ok(files) => {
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
                envelope = commands.recv() => {
                    let Some(envelope) = envelope else { return Ok(()) };
                    let result = if let Command::ReadCompose(project) = envelope.cmd {
                        let host = self.host().unwrap_or_default();
                        match compose_files::Request::new(host, &project, &state.inventory) {
                            Ok(request) => {
                                let permits = Arc::clone(&read_permits);
                                let client = docker.clone();
                                let handle = reads.spawn(async move {
                                    let _permit = permits.acquire_owned().await.ok();
                                    request.read(client).await
                                });
                                state.reads.insert(handle.id(), envelope.id);
                                continue;
                            }
                            Err(error) => Err(error),
                        }
                    } else {
                        state.command(&docker, sink, envelope.cmd, &finished).await
                    };
                    sink.send(BackendEvent::CommandDone(envelope.id, result)).await.map_err(reason)?;
                }
                batch = events.next() => {
                    let mut changes = Changes::default();
                    for event in batch.ok_or("Docker event stream ended")? {
                        changes.record(event.map_err(reason)?);
                    }
                    if changes != Changes::default() {
                        state.refresh(&docker, sink, &self.id(), changes).await?;
                    }
                }
            }
        }
    }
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
            let Err(mut reason) = self.session(&sink, &mut commands, &mut state).await else {
                return;
            };
            // A server that immediately closes /events should also back off.
            if state
                .connected_at
                .is_some_and(|start| start.elapsed() >= Duration::from_secs(30))
            {
                delay = Duration::from_secs(1);
            }
            for (_, id) in state.reads.drain() {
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
                    | Command::Exec(_, _)
                    | Command::ExecInput(_, _)
                    | Command::ExecResize(_, _, _)
                    | Command::ExecClose(_) => BackendError::Disconnected,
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
        "Docker backend supports container start, stop, restart, exec and logs only".into(),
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
    reads: HashMap<tokio::task::Id, dockyard_core::CommandId>,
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
        let (tx, rx) = mpsc::channel(2);
        for (n, cmd) in [Command::Remove(id.clone()), Command::UnfollowLogs(id)]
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
        assert_eq!(
            events.recv().await,
            Some(BackendEvent::CommandDone(
                CommandId(1),
                Err(BackendError::Disconnected)
            ))
        );
        assert!(events.recv().await.is_none());
    }
}
