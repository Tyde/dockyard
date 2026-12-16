//! Live host-switching controller (`LiveConnectionHost`) and in-memory demo controller (`FakeConnectionHost`).

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use dockyard_core::{
    Backend, BackendId, CommandEnvelope, ConnectionProfile, ConnectionSource, ConnectionTestResult,
    EventSink, FakeBackend, FakeOptions, OVERRIDE_COMPOSE_FILENAMES, ProjectRef, RecentStack,
    RecentStacks, SavedConnections, Store, default_platform_host, detect_compose_file_in_dir,
    detect_override_file_in_dir, discover_all, is_allowed_compose_filename,
    is_allowed_sibling_filename, merge_connections, pump, validate_connection_host,
    validate_stack_project_name,
};
use dockyard_docker::DockerBackend;
use dockyard_ui::{
    ComposeActions, ConnectionHost, CreateLocalStackRequest, DockerActions, LocalCompose,
    LocalFile, OpenedLocalStack, SaveFn, SiblingFileCreated, StackHost, SwitchedBackend,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

#[derive(Clone)]
pub(crate) struct LocalComposeSpec {
    pub project: ProjectRef,
    pub files: Vec<dockyard_compose::TrackedFile>,
}

pub(crate) fn load_local_compose(
    path: &Path,
    project_override: Option<String>,
    fake: bool,
) -> Result<(OpenedLocalStack, Option<LocalComposeSpec>), String> {
    let compose_path = if path.is_dir() {
        detect_compose_file_in_dir(path).ok_or_else(|| {
            format!(
                "No compose.yaml, compose.yml, docker-compose.yaml, or docker-compose.yml found in {}",
                path.display()
            )
        })?
    } else {
        path.to_path_buf()
    };
    let canonical = compose_path
        .canonicalize()
        .map_err(|err| format!("resolving {}: {err}", compose_path.display()))?;
    let file_name = canonical
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "Missing Compose file name".to_owned())?
        .to_owned();
    let workdir = canonical
        .parent()
        .ok_or_else(|| "Missing Compose directory".to_owned())?
        .to_path_buf();
    let source = std::fs::read_to_string(&canonical)
        .map_err(|err| format!("opening {}: {err}", canonical.display()))?;
    let fallback = workdir
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_owned);
    let services = dockyard_compose::Services::new(project_override, fallback.clone())
        .with_fake_registry(fake);
    let resolved_project = services
        .project_name(&source)
        .filter(|name| dockyard_compose::valid_project_name(name));
    let display_name = resolved_project
        .clone()
        .or(fallback)
        .unwrap_or_else(|| "stack".into());

    let mut project_files = vec![canonical.clone()];
    let mut tracked_files = vec![canonical.clone()];
    let mut spec_tracked = vec![dockyard_compose::TrackedFile::new(
        canonical.clone(),
        source.clone(),
    )];
    let mut extra_files = Vec::new();
    let mut combined_yaml = source.clone();

    if let Some(ov_path) = detect_override_file_in_dir(&workdir, &canonical)
        && let Ok(ov_src) = std::fs::read_to_string(&ov_path)
    {
        let ov_canon = ov_path.canonicalize().unwrap_or(ov_path);
        let ov_name = ov_canon
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("compose.override.yaml")
            .to_owned();
        let ov_save = (!fake).then(|| {
            let tracked = dockyard_compose::TrackedFile::new(ov_canon.clone(), ov_src.clone());
            let save_fn: SaveFn = Arc::new(move |text: &str| tracked.save(text));
            save_fn
        });
        extra_files.push(LocalFile {
            name: ov_name,
            source: ov_src.clone(),
            save: ov_save,
        });
        combined_yaml.push('\n');
        combined_yaml.push_str(&ov_src);
        project_files.push(ov_canon.clone());
        tracked_files.push(ov_canon.clone());
        spec_tracked.push(dockyard_compose::TrackedFile::new(ov_canon, ov_src));
    }

    for (rel_name, env_path, env_src) in discover_local_env_files(&workdir, &combined_yaml) {
        let save = (!fake).then(|| {
            let tracked_env = dockyard_compose::TrackedFile::new(env_path.clone(), env_src.clone());
            let save_env: SaveFn = Arc::new(move |text: &str| tracked_env.save(text));
            save_env
        });
        extra_files.push(LocalFile {
            name: rel_name,
            source: env_src,
            save,
        });
        if !tracked_files.contains(&env_path) {
            tracked_files.push(env_path);
        }
    }

    let save = (!fake).then(|| {
        let tracked = dockyard_compose::TrackedFile::new(canonical.clone(), source.clone());
        let save_fn: SaveFn = Arc::new(move |text: &str| tracked.save(text));
        save_fn
    });
    let spec = resolved_project.map(|name| LocalComposeSpec {
        project: ProjectRef {
            name,
            files: project_files,
            workdir: workdir.clone(),
        },
        files: spec_tracked,
    });
    let opened = OpenedLocalStack {
        project_name: display_name,
        compose_path: canonical,
        workdir,
        compose: LocalCompose {
            name: file_name,
            source,
            save,
            extra_files,
        },
        providers: vec![Arc::new(services) as Arc<dyn dockyard_ui::Provider>],
        actions: None,
        tracked_files,
    };
    Ok((opened, spec))
}

/// Discover existing env files in `workdir` (`.env` plus declared `env_file:` paths) without escaping `workdir`.
pub(crate) fn discover_local_env_files(
    workdir: &Path,
    compose_source: &str,
) -> Vec<(String, PathBuf, String)> {
    const LIMIT: u64 = 1024 * 1024;
    let Ok(base) = workdir.canonicalize() else {
        return Vec::new();
    };
    let mut candidates = vec![".env".to_owned()];
    for path in dockyard_compose::extract_env_files(compose_source) {
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    }
    let mut found = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();
    for raw in candidates {
        let candidate = Path::new(&raw);
        if candidate
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            continue;
        }
        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            base.join(candidate)
        };
        let Ok(canonical) = joined.canonicalize() else {
            continue;
        };
        if !canonical.starts_with(&base)
            || canonical == base
            || !seen_paths.insert(canonical.clone())
        {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&canonical) else {
            continue;
        };
        if !meta.is_file() || meta.len() > LIMIT {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(&canonical) else {
            continue;
        };
        let display = canonical
            .strip_prefix(&base)
            .unwrap_or(&canonical)
            .to_string_lossy()
            .into_owned();
        found.push((display, canonical, contents));
    }
    found
}

fn epoch_secs_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn validate_removal_paths(
    workdir: &Path,
    files: &[PathBuf],
) -> Result<(PathBuf, Vec<PathBuf>), String> {
    let canon_dir = workdir
        .canonicalize()
        .map_err(|err| format!("resolving {}: {err}", workdir.display()))?;
    let mut verified = Vec::with_capacity(files.len());
    for file in files {
        let meta = match std::fs::symlink_metadata(file) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(format!("checking {}: {err}", file.display())),
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!(
                "Refusing to remove non-regular or symlink file {}",
                file.display()
            ));
        }
        let canon_file = file
            .canonicalize()
            .map_err(|err| format!("resolving {}: {err}", file.display()))?;
        if !canon_file.starts_with(&canon_dir) || canon_file == canon_dir {
            return Err("Refusing to remove a file outside the stack directory".into());
        }
        verified.push(canon_file);
    }
    Ok((canon_dir, verified))
}

fn remove_verified_files(canon_dir: &Path, files: &[PathBuf]) -> Result<(), String> {
    for file in files {
        std::fs::remove_file(file).map_err(|err| format!("removing {}: {err}", file.display()))?;
    }
    let _ = std::fs::remove_dir(canon_dir);
    Ok(())
}

type DiscoverFn = Arc<dyn Fn() -> (Vec<ConnectionProfile>, Option<String>) + Send + Sync>;

struct LiveState {
    saved: SavedConnections,
    recent_stacks: RecentStacks,
    discovered: Vec<ConnectionProfile>,
    ephemeral: Option<ConnectionProfile>,
    local_compose: Option<LocalComposeSpec>,
    active_id: String,
    active_backend: Option<BackendId>,
    active_endpoint: Option<String>,
    event_sink: Option<EventSink>,
    pump_task: Option<JoinHandle<()>>,
    backend_task: Option<JoinHandle<()>>,
    follower_task: Option<JoinHandle<()>>,
    compose_task: Option<JoinHandle<()>>,
    security: Option<Arc<crate::security::LiveSecurityHost>>,
}

impl LiveState {
    fn merged_profiles(&self) -> Vec<ConnectionProfile> {
        let mut profiles = merge_connections(&self.saved.connections, &self.discovered);
        if let Some(ephemeral) = &self.ephemeral
            && !profiles.iter().any(|p| p.id == ephemeral.id)
        {
            profiles.insert(0, ephemeral.clone());
        }
        profiles
    }

    fn abort_tasks(&mut self) {
        for task in [
            self.compose_task.take(),
            self.follower_task.take(),
            self.backend_task.take(),
            self.pump_task.take(),
        ]
        .into_iter()
        .flatten()
        {
            task.abort();
        }
    }
}

pub(crate) struct LiveConnectionHost {
    rt: tokio::runtime::Handle,
    store: Store,
    config_path: Option<PathBuf>,
    recent_path: Option<PathBuf>,
    discover: DiscoverFn,
    state: Mutex<LiveState>,
}

impl LiveConnectionHost {
    pub(crate) fn bind_security(&self, host: Arc<crate::security::LiveSecurityHost>) {
        self.state.lock().unwrap().security = Some(host);
    }

    pub(crate) fn boot(
        rt: tokio::runtime::Handle,
        store: Store,
        config_path: Option<PathBuf>,
        recent_path: Option<PathBuf>,
        cli_host: Option<String>,
        env_host: Option<String>,
        local_compose: Option<LocalComposeSpec>,
    ) -> Result<(Arc<Self>, SwitchedBackend)> {
        Self::boot_with_discovery(
            rt,
            store,
            config_path,
            recent_path,
            cli_host,
            env_host,
            local_compose,
            Arc::new(discover_all),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn boot_with_discovery(
        rt: tokio::runtime::Handle,
        store: Store,
        config_path: Option<PathBuf>,
        recent_path: Option<PathBuf>,
        cli_host: Option<String>,
        env_host: Option<String>,
        local_compose: Option<LocalComposeSpec>,
        discover: DiscoverFn,
    ) -> Result<(Arc<Self>, SwitchedBackend)> {
        let saved = match &config_path {
            Some(path) => match SavedConnections::load_from(path) {
                Ok(saved) => saved,
                Err(err) => {
                    tracing::warn!("ignoring unreadable connections registry: {err}");
                    SavedConnections::default()
                }
            },
            None => SavedConnections::default(),
        };
        let mut recent_stacks = match &recent_path {
            Some(path) => match RecentStacks::load_from(path) {
                Ok(recent) => recent,
                Err(err) => {
                    tracing::warn!("ignoring unreadable recent stacks registry: {err}");
                    RecentStacks::default()
                }
            },
            None => RecentStacks::default(),
        };
        if let Some(spec) = &local_compose
            && let Some(first_file) = spec.project.files.first()
        {
            recent_stacks.record(RecentStack {
                name: spec.project.name.clone(),
                compose_file: first_file.clone(),
                workdir: spec.project.workdir.clone(),
                last_opened_epoch_secs: epoch_secs_now(),
            });
            if let Some(rp) = &recent_path
                && let Err(err) = recent_stacks.save_to(rp)
            {
                tracing::warn!("could not save recent stacks: {err}");
            }
        }
        let (discovered, current_context) = discover();
        let mut state = LiveState {
            saved,
            recent_stacks,
            discovered,
            ephemeral: None,
            local_compose,
            active_id: String::new(),
            active_backend: None,
            active_endpoint: None,
            event_sink: None,
            pump_task: None,
            backend_task: None,
            follower_task: None,
            compose_task: None,
            security: None,
        };

        let override_host = cli_host.or(env_host);
        let initial_id = if let Some(host_url) = override_host {
            let normalized = dockyard_docker::validate_host(&host_url)
                .unwrap_or_else(|_| host_url.trim().to_owned());
            let merged = state.merged_profiles();
            if let Some(existing) = merged.iter().find(|p| p.host == normalized) {
                existing.id.clone()
            } else {
                let id = "cli:override".to_owned();
                state.ephemeral = Some(ConnectionProfile {
                    id: id.clone(),
                    name: normalized.clone(),
                    host: normalized,
                    source: ConnectionSource::Default,
                    production: false,
                    read_only: false,
                    stacks_root: None,
                });
                id
            }
        } else {
            let merged = state.merged_profiles();
            if let Some(saved_active) = state
                .saved
                .active_id
                .as_deref()
                .filter(|id| merged.iter().any(|p| p.id == *id))
            {
                saved_active.to_owned()
            } else if let Some(ctx) = current_context
                .as_deref()
                .map(|name| format!("context:{name}"))
                .filter(|id| merged.iter().any(|p| p.id == *id))
            {
                ctx
            } else if let Some(resolved) = DockerBackend::resolve_host()
                .ok()
                .and_then(|h| merged.iter().find(|p| p.host == h).map(|p| p.id.clone()))
            {
                resolved
            } else {
                merged
                    .first()
                    .map(|p| p.id.clone())
                    .unwrap_or_else(|| "local".into())
            }
        };

        let is_ephemeral = initial_id == "cli:override";
        let host = Arc::new(Self {
            rt,
            store,
            config_path,
            recent_path,
            discover,
            state: Mutex::new(state),
        });
        let switched = host
            .switch_locked(&initial_id, !is_ephemeral)
            .map_err(|e| anyhow::anyhow!(e))?;
        Ok((host, switched))
    }

    fn rebind_compose_worker(&self, g: &mut LiveState) -> Option<ComposeActions> {
        if let Some(t) = g.compose_task.take() {
            t.abort();
        }
        let spec = g.local_compose.as_ref()?.clone();
        let backend_id = g.active_backend.as_ref()?.clone();
        let endpoint = g.active_endpoint.as_ref()?.clone();
        let sink = g.event_sink.as_ref()?.clone();
        if endpoint.is_empty() || backend_id.0 == "docker:unavailable" {
            return None;
        }
        let (tx, compose_rx) = mpsc::channel(1);
        let session = dockyard_compose::Session {
            backend: backend_id,
            host: endpoint.clone(),
            project: spec.project.clone(),
            files: spec.files,
        };
        g.compose_task = Some(self.rt.spawn(dockyard_compose::run(
            session,
            self.store.clone(),
            sink,
            compose_rx,
        )));
        Some(ComposeActions {
            project: spec.project,
            commands: tx,
            endpoint,
        })
    }

    fn switch_locked(
        &self,
        profile_id: &str,
        persist_active: bool,
    ) -> Result<SwitchedBackend, String> {
        let mut g = self.state.lock().unwrap();
        let profiles = g.merged_profiles();
        let profile = profiles
            .into_iter()
            .find(|p| p.id == profile_id)
            .ok_or_else(|| format!("Connection profile {profile_id:?} no longer exists"))?;

        g.abort_tasks();
        if let Some(old_backend) = g.active_backend.take() {
            self.store.clear_backend(&old_backend);
        }

        let backend = DockerBackend::at(&profile.host);
        let backend_id = backend.id();
        let endpoint = backend.host().unwrap_or(&profile.host).to_owned();
        let (sink, rx) = EventSink::channel(4096);
        let (commands, crx) = mpsc::channel(64);

        let pump_store = self.store.clone();
        g.pump_task = Some(self.rt.spawn(pump(pump_store, rx)));

        let follower_store = self.store.clone();
        let follower_id = backend_id.clone();
        let follower_cmds = commands.clone();
        g.follower_task = Some(self.rt.spawn(crate::follow_containers(
            follower_store,
            follower_id,
            follower_cmds,
        )));

        let backend_sink = sink.clone();
        g.backend_task = Some(
            self.rt
                .spawn(async move { backend.run(backend_sink, crx).await }),
        );

        g.active_id = profile.id.clone();
        g.active_backend = Some(backend_id.clone());
        g.active_endpoint = Some(endpoint.clone());
        g.event_sink = Some(sink);
        let compose_actions = self.rebind_compose_worker(&mut g);

        if persist_active && profile.id != "cli:override" {
            g.saved.active_id = Some(profile.id.clone());
            if let Some(path) = &self.config_path
                && let Err(err) = g.saved.save_to(path)
            {
                tracing::warn!("could not save active connection id: {err}");
            }
        }

        let remote_compose = profile.host.starts_with("ssh://");
        if let Some(sec) = &g.security {
            sec.set_active(commands.clone(), remote_compose);
        }
        Ok(SwitchedBackend {
            profile,
            backend: backend_id,
            docker: DockerActions {
                commands,
                endpoint,
                fake: false,
            },
            compose_actions,
            remote_compose,
        })
    }
}

impl ConnectionHost for LiveConnectionHost {
    fn snapshot(&self) -> (Vec<ConnectionProfile>, String) {
        let g = self.state.lock().unwrap();
        (g.merged_profiles(), g.active_id.clone())
    }

    fn save_profile(
        &self,
        mut profile: ConnectionProfile,
    ) -> Result<(Vec<ConnectionProfile>, String), String> {
        profile.host = dockyard_docker::validate_host(&profile.host)?;
        profile.source = ConnectionSource::Saved;
        let mut g = self.state.lock().unwrap();
        let mut next = g.saved.clone();
        if let Some(slot) = next.connections.iter_mut().find(|p| p.id == profile.id) {
            *slot = profile;
        } else {
            next.connections.push(profile);
        }
        if let Some(path) = &self.config_path {
            next.save_to(path)?;
        }
        g.saved = next;
        Ok((g.merged_profiles(), g.active_id.clone()))
    }

    fn delete_profile(&self, id: &str) -> Result<(Vec<ConnectionProfile>, String), String> {
        let mut g = self.state.lock().unwrap();
        if id == g.active_id {
            return Err("Switch to another connection before deleting".into());
        }
        let mut next = g.saved.clone();
        next.connections.retain(|p| p.id != id);
        if next.active_id.as_deref() == Some(id) {
            next.active_id = None;
        }
        if let Some(path) = &self.config_path {
            next.save_to(path)?;
        }
        g.saved = next;
        Ok((g.merged_profiles(), g.active_id.clone()))
    }

    fn rediscover(&self) -> (Vec<ConnectionProfile>, String) {
        let (discovered, _) = (self.discover)();
        let mut g = self.state.lock().unwrap();
        g.discovered = discovered;
        (g.merged_profiles(), g.active_id.clone())
    }

    fn connect(&self, profile_id: &str) -> Result<SwitchedBackend, String> {
        self.switch_locked(profile_id, true)
    }

    fn validate_host(&self, host: &str) -> Result<String, String> {
        dockyard_docker::validate_host(host)
    }

    fn test_connection(
        &self,
        host: String,
    ) -> Pin<Box<dyn Future<Output = ConnectionTestResult> + Send>> {
        Box::pin(async move { dockyard_docker::test_connection(&host).await })
    }
}

impl StackHost for LiveConnectionHost {
    fn recent_stacks(&self) -> Vec<RecentStack> {
        self.state.lock().unwrap().recent_stacks.stacks.clone()
    }

    fn open_local_stack(&self, path: PathBuf) -> Result<OpenedLocalStack, String> {
        let (mut opened, spec) = load_local_compose(&path, None, false)?;
        let mut g = self.state.lock().unwrap();
        g.local_compose = spec;
        opened.actions = self.rebind_compose_worker(&mut g);
        g.recent_stacks.record(RecentStack {
            name: opened.project_name.clone(),
            compose_file: opened.compose_path.clone(),
            workdir: opened.workdir.clone(),
            last_opened_epoch_secs: epoch_secs_now(),
        });
        if let Some(rp) = &self.recent_path
            && let Err(err) = g.recent_stacks.save_to(rp)
        {
            tracing::warn!("could not save recent stacks: {err}");
        }
        Ok(opened)
    }

    fn create_local_stack(&self, req: CreateLocalStackRequest) -> Result<OpenedLocalStack, String> {
        validate_stack_project_name(&req.project_name)?;
        if !is_allowed_compose_filename(&req.compose_filename) {
            return Err(format!(
                "Disallowed Compose filename {:?}",
                req.compose_filename
            ));
        }
        if !req.directory.is_absolute() {
            return Err("Stack directory must be an absolute path".into());
        }
        if req.compose_content.trim().is_empty() {
            return Err("Compose YAML cannot be empty".into());
        }
        let compose_path = req.directory.join(&req.compose_filename);
        let _ =
            dockyard_compose::TrackedFile::create_new(compose_path.clone(), req.compose_content)?;
        if let Some(env_text) = req.env_content {
            let env_path = req.directory.join(".env");
            if let Err(err) = dockyard_compose::TrackedFile::create_new(env_path, env_text) {
                let _ = std::fs::remove_file(&compose_path);
                let _ = std::fs::remove_dir(&req.directory);
                return Err(err);
            }
        }
        self.open_local_stack(compose_path)
    }

    fn create_local_sibling(
        &self,
        workdir: PathBuf,
        filename: String,
        content: String,
    ) -> Result<SiblingFileCreated, String> {
        if !is_allowed_sibling_filename(&filename) {
            return Err(format!("Disallowed sibling filename {filename:?}"));
        }
        let canon_dir = workdir
            .canonicalize()
            .map_err(|err| format!("resolving {}: {err}", workdir.display()))?;
        let target = canon_dir.join(&filename);
        let tracked = dockyard_compose::TrackedFile::create_new(target.clone(), content.clone())?;
        let tracked_for_save = tracked.clone();
        let save: SaveFn = Arc::new(move |text: &str| tracked_for_save.save(text));
        let mut actions = None;
        if OVERRIDE_COMPOSE_FILENAMES.contains(&filename.as_str()) {
            let mut g = self.state.lock().unwrap();
            if let Some(spec) = &mut g.local_compose
                && spec.project.workdir == canon_dir
            {
                if !spec.project.files.contains(&target) {
                    spec.project.files.push(target.clone());
                    spec.files.push(tracked);
                }
                actions = self.rebind_compose_worker(&mut g);
            }
        }
        Ok(SiblingFileCreated {
            file: LocalFile {
                name: filename,
                source: content,
                save: Some(save),
            },
            path: target,
            actions,
        })
    }

    fn close_local_stack(&self) {
        let mut g = self.state.lock().unwrap();
        if let Some(t) = g.compose_task.take() {
            t.abort();
        }
        g.local_compose = None;
    }

    fn remove_local_stack(&self, workdir: PathBuf, files: Vec<PathBuf>) -> Result<(), String> {
        let (canon_dir, verified) = validate_removal_paths(&workdir, &files)?;
        remove_verified_files(&canon_dir, &verified)?;
        let mut g = self.state.lock().unwrap();
        if let Some(t) = g.compose_task.take() {
            t.abort();
        }
        g.local_compose = None;
        for f in &verified {
            g.recent_stacks.remove(f);
        }
        if let Some(rp) = &self.recent_path
            && let Err(err) = g.recent_stacks.save_to(rp)
        {
            tracing::warn!("could not save recent stacks: {err}");
        }
        Ok(())
    }

    fn forget_recent_stack(&self, compose_file: PathBuf) {
        let mut g = self.state.lock().unwrap();
        if g.recent_stacks.remove(&compose_file)
            && let Some(rp) = &self.recent_path
            && let Err(err) = g.recent_stacks.save_to(rp)
        {
            tracing::warn!("could not save recent stacks: {err}");
        }
    }
}

struct FakeState {
    profiles: Vec<ConnectionProfile>,
    recent_stacks: RecentStacks,
    local_compose: Option<ProjectRef>,
    active_commands: Option<mpsc::Sender<CommandEnvelope>>,
    active_id: String,
    active_backend: Option<BackendId>,
    pump_task: Option<JoinHandle<()>>,
    backend_task: Option<JoinHandle<()>>,
}

pub(crate) struct FakeConnectionHost {
    rt: tokio::runtime::Handle,
    store: Store,
    state: Mutex<FakeState>,
}

impl FakeConnectionHost {
    pub(crate) fn boot(
        rt: tokio::runtime::Handle,
        store: Store,
        local_compose: Option<ProjectRef>,
    ) -> Result<(Arc<Self>, SwitchedBackend)> {
        let profiles = vec![
            ConnectionProfile {
                id: "fake-local".into(),
                name: "Local Docker (Demo)".into(),
                host: default_platform_host().into(),
                source: ConnectionSource::Fake,
                production: false,
                read_only: false,
                stacks_root: None,
            },
            ConnectionProfile {
                id: "fake-staging".into(),
                name: "Staging SSH (Demo)".into(),
                host: "ssh://staging.internal".into(),
                source: ConnectionSource::Fake,
                production: false,
                read_only: false,
                stacks_root: Some("/srv/stacks".into()),
            },
            ConnectionProfile {
                id: "fake-prod".into(),
                name: "Prod EU (Demo)".into(),
                host: "ssh://prod-eu.internal".into(),
                source: ConnectionSource::Fake,
                production: true,
                read_only: true,
                stacks_root: Some("/app/data/stacks".into()),
            },
        ];
        let mut recent_stacks = RecentStacks::default();
        if let Some(proj) = &local_compose
            && let Some(first_file) = proj.files.first()
        {
            recent_stacks.record(RecentStack {
                name: proj.name.clone(),
                compose_file: first_file.clone(),
                workdir: proj.workdir.clone(),
                last_opened_epoch_secs: epoch_secs_now(),
            });
        }
        let host = Arc::new(Self {
            rt,
            store,
            state: Mutex::new(FakeState {
                profiles,
                recent_stacks,
                local_compose,
                active_commands: None,
                active_id: "fake-local".into(),
                active_backend: None,
                pump_task: None,
                backend_task: None,
            }),
        });
        let switched = host
            .connect("fake-local")
            .map_err(|e| anyhow::anyhow!(e))
            .context("booting fake Docker connection")?;
        Ok((host, switched))
    }
}

impl ConnectionHost for FakeConnectionHost {
    fn snapshot(&self) -> (Vec<ConnectionProfile>, String) {
        let g = self.state.lock().unwrap();
        (g.profiles.clone(), g.active_id.clone())
    }

    fn save_profile(
        &self,
        profile: ConnectionProfile,
    ) -> Result<(Vec<ConnectionProfile>, String), String> {
        let _ = validate_connection_host(&profile.host)?;
        let mut g = self.state.lock().unwrap();
        if let Some(slot) = g.profiles.iter_mut().find(|p| p.id == profile.id) {
            *slot = profile;
        } else {
            g.profiles.push(profile);
        }
        Ok((g.profiles.clone(), g.active_id.clone()))
    }

    fn delete_profile(&self, id: &str) -> Result<(Vec<ConnectionProfile>, String), String> {
        let mut g = self.state.lock().unwrap();
        if id == g.active_id {
            return Err("Switch to another connection before deleting".into());
        }
        g.profiles.retain(|p| p.id != id);
        Ok((g.profiles.clone(), g.active_id.clone()))
    }

    fn rediscover(&self) -> (Vec<ConnectionProfile>, String) {
        self.snapshot()
    }

    fn connect(&self, profile_id: &str) -> Result<SwitchedBackend, String> {
        let mut g = self.state.lock().unwrap();
        let profile = g
            .profiles
            .iter()
            .find(|p| p.id == profile_id)
            .cloned()
            .ok_or_else(|| format!("Unknown demo profile {profile_id:?}"))?;
        if let Some(t) = g.backend_task.take() {
            t.abort();
        }
        if let Some(t) = g.pump_task.take() {
            t.abort();
        }
        if let Some(old_backend) = g.active_backend.take() {
            self.store.clear_backend(&old_backend);
        }

        let backend = FakeBackend::mockup(FakeOptions::default())
            .into_iter()
            .find(|b| b.id().0.starts_with("docker:"))
            .ok_or_else(|| "Missing Docker fixture".to_owned())?
            .with_recent_times(jiff::Timestamp::now());
        let backend_id = backend.id();
        let (sink, rx) = EventSink::channel(4096);
        let (commands, crx) = mpsc::channel(64);
        let store = self.store.clone();
        g.pump_task = Some(self.rt.spawn(pump(store, rx)));
        g.backend_task = Some(self.rt.spawn(async move { backend.run(sink, crx).await }));
        g.active_id = profile.id.clone();
        g.active_backend = Some(backend_id.clone());
        g.active_commands = Some(commands.clone());

        let compose_actions = g.local_compose.clone().map(|project| ComposeActions {
            project,
            commands: commands.clone(),
            endpoint: "Fixture".into(),
        });
        let remote_compose = profile.host.starts_with("ssh://");

        Ok(SwitchedBackend {
            profile,
            backend: backend_id,
            docker: DockerActions {
                commands,
                endpoint: "Fixture".into(),
                fake: true,
            },
            compose_actions,
            remote_compose,
        })
    }

    fn validate_host(&self, host: &str) -> Result<String, String> {
        validate_connection_host(host)
    }

    fn test_connection(
        &self,
        host: String,
    ) -> Pin<Box<dyn Future<Output = ConnectionTestResult> + Send>> {
        Box::pin(async move {
            match validate_connection_host(&host) {
                Ok(_) => ConnectionTestResult::Ok {
                    server: "Docker Engine (Demo)".into(),
                    version: "27.3.1".into(),
                    latency_ms: 14,
                },
                Err(message) => ConnectionTestResult::Err {
                    message,
                    hint: None,
                },
            }
        })
    }
}

impl StackHost for FakeConnectionHost {
    fn recent_stacks(&self) -> Vec<RecentStack> {
        self.state.lock().unwrap().recent_stacks.stacks.clone()
    }

    fn open_local_stack(&self, path: PathBuf) -> Result<OpenedLocalStack, String> {
        let (mut opened, spec) = load_local_compose(&path, None, false)?;
        let project = spec.map(|s| s.project).unwrap_or_else(|| ProjectRef {
            name: opened.project_name.clone(),
            files: vec![opened.compose_path.clone()],
            workdir: opened.workdir.clone(),
        });
        let mut g = self.state.lock().unwrap();
        g.local_compose = Some(project.clone());
        opened.actions = g.active_commands.clone().map(|commands| ComposeActions {
            project,
            commands,
            endpoint: "Fixture".into(),
        });
        g.recent_stacks.record(RecentStack {
            name: opened.project_name.clone(),
            compose_file: opened.compose_path.clone(),
            workdir: opened.workdir.clone(),
            last_opened_epoch_secs: epoch_secs_now(),
        });
        Ok(opened)
    }

    fn create_local_stack(&self, req: CreateLocalStackRequest) -> Result<OpenedLocalStack, String> {
        validate_stack_project_name(&req.project_name)?;
        if !is_allowed_compose_filename(&req.compose_filename) {
            return Err(format!(
                "Disallowed Compose filename {:?}",
                req.compose_filename
            ));
        }
        if !req.directory.is_absolute() {
            return Err("Stack directory must be an absolute path".into());
        }
        if req.compose_content.trim().is_empty() {
            return Err("Compose YAML cannot be empty".into());
        }
        let compose_path = req.directory.join(&req.compose_filename);
        let _ =
            dockyard_compose::TrackedFile::create_new(compose_path.clone(), req.compose_content)?;
        if let Some(env_text) = req.env_content {
            let env_path = req.directory.join(".env");
            if let Err(err) = dockyard_compose::TrackedFile::create_new(env_path, env_text) {
                let _ = std::fs::remove_file(&compose_path);
                let _ = std::fs::remove_dir(&req.directory);
                return Err(err);
            }
        }
        self.open_local_stack(compose_path)
    }

    fn create_local_sibling(
        &self,
        workdir: PathBuf,
        filename: String,
        content: String,
    ) -> Result<SiblingFileCreated, String> {
        if !is_allowed_sibling_filename(&filename) {
            return Err(format!("Disallowed sibling filename {filename:?}"));
        }
        let canon_dir = workdir
            .canonicalize()
            .map_err(|err| format!("resolving {}: {err}", workdir.display()))?;
        let target = canon_dir.join(&filename);
        let tracked = dockyard_compose::TrackedFile::create_new(target.clone(), content.clone())?;
        let save: SaveFn = Arc::new(move |text: &str| tracked.save(text));
        let mut actions = None;
        if OVERRIDE_COMPOSE_FILENAMES.contains(&filename.as_str()) {
            let mut g = self.state.lock().unwrap();
            let active_cmds = g.active_commands.clone();
            if let Some(proj) = &mut g.local_compose
                && proj.workdir == canon_dir
            {
                if !proj.files.contains(&target) {
                    proj.files.push(target.clone());
                }
                let updated_proj = proj.clone();
                actions = active_cmds.map(|commands| ComposeActions {
                    project: updated_proj,
                    commands,
                    endpoint: "Fixture".into(),
                });
            }
        }
        Ok(SiblingFileCreated {
            file: LocalFile {
                name: filename,
                source: content,
                save: Some(save),
            },
            path: target,
            actions,
        })
    }

    fn close_local_stack(&self) {
        self.state.lock().unwrap().local_compose = None;
    }

    fn remove_local_stack(&self, workdir: PathBuf, files: Vec<PathBuf>) -> Result<(), String> {
        let (canon_dir, verified) = validate_removal_paths(&workdir, &files)?;
        remove_verified_files(&canon_dir, &verified)?;
        let mut g = self.state.lock().unwrap();
        g.local_compose = None;
        for f in &verified {
            g.recent_stacks.remove(f);
        }
        Ok(())
    }

    fn forget_recent_stack(&self, compose_file: PathBuf) {
        self.state
            .lock()
            .unwrap()
            .recent_stacks
            .remove(&compose_file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_config_path(label: &str) -> PathBuf {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir()
            .join(format!(
                "dockyard-app-conn-{label}-{}-{seq}",
                std::process::id()
            ))
            .join("connections.json")
    }

    fn no_discovery() -> DiscoverFn {
        Arc::new(|| (Vec::new(), None))
    }

    #[tokio::test]
    async fn boot_prefers_cli_host_over_saved_active_id_without_overwriting_file() {
        let path = temp_config_path("cli-override");
        let saved = SavedConnections {
            version: 1,
            active_id: Some("saved:staging".into()),
            connections: vec![ConnectionProfile {
                id: "saved:staging".into(),
                name: "Staging".into(),
                host: "tcp://10.0.0.5:2375".into(),
                source: ConnectionSource::Saved,
                production: false,
                read_only: false,
                stacks_root: None,
            }],
        };
        saved.save_to(&path).unwrap();

        let store = Store::new(Default::default());
        let (host, switched) = LiveConnectionHost::boot_with_discovery(
            tokio::runtime::Handle::current(),
            store,
            Some(path.clone()),
            None,
            Some("tcp://10.0.0.99:2375".into()),
            None,
            None,
            no_discovery(),
        )
        .unwrap();

        assert_eq!(switched.profile.host, "tcp://10.0.0.99:2375");
        assert_eq!(switched.profile.id, "cli:override");
        let reloaded = SavedConnections::load_from(&path).unwrap();
        assert_eq!(reloaded.active_id.as_deref(), Some("saved:staging"));
        host.state.lock().unwrap().abort_tasks();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test]
    async fn boot_restores_saved_active_id_when_no_cli_or_env_override() {
        let path = temp_config_path("restore-saved");
        let saved = SavedConnections {
            version: 1,
            active_id: Some("saved:staging".into()),
            connections: vec![ConnectionProfile {
                id: "saved:staging".into(),
                name: "Staging".into(),
                host: "tcp://10.0.0.5:2375".into(),
                source: ConnectionSource::Saved,
                production: true,
                read_only: false,
                stacks_root: None,
            }],
        };
        saved.save_to(&path).unwrap();

        let store = Store::new(Default::default());
        let (host, switched) = LiveConnectionHost::boot_with_discovery(
            tokio::runtime::Handle::current(),
            store,
            Some(path.clone()),
            None,
            None,
            None,
            None,
            no_discovery(),
        )
        .unwrap();

        assert_eq!(switched.profile.id, "saved:staging");
        assert!(switched.profile.production);
        host.state.lock().unwrap().abort_tasks();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test]
    async fn fake_host_hot_swap_clears_old_store_and_switches_profile() {
        let store = Store::new(Default::default());
        let (host, first) =
            FakeConnectionHost::boot(tokio::runtime::Handle::current(), store.clone(), None)
                .unwrap();
        assert_eq!(first.profile.id, "fake-local");

        // Wait briefly for FakeBackend initial events to arrive.
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert!(
            !store
                .by_kind(&first.backend, dockyard_core::ResourceKind::Container)
                .is_empty()
        );

        let second = host.connect("fake-prod").unwrap();
        assert_eq!(second.profile.id, "fake-prod");
        assert!(second.profile.production);
        assert!(second.profile.read_only);

        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert!(
            !store
                .by_kind(&second.backend, dockyard_core::ResourceKind::Container)
                .is_empty()
        );

        let mut g = host.state.lock().unwrap();
        if let Some(t) = g.backend_task.take() {
            t.abort();
        }
        if let Some(t) = g.pump_task.take() {
            t.abort();
        }
    }

    #[tokio::test]
    async fn save_and_delete_profile_persists_to_config_path() {
        let path = temp_config_path("save-del");
        let store = Store::new(Default::default());
        let (host, _) = LiveConnectionHost::boot_with_discovery(
            tokio::runtime::Handle::current(),
            store,
            Some(path.clone()),
            None,
            None,
            None,
            None,
            no_discovery(),
        )
        .unwrap();

        let created = ConnectionProfile {
            id: "saved:lab".into(),
            name: "Lab".into(),
            host: "tcp://10.0.0.10:2375".into(),
            source: ConnectionSource::Saved,
            production: false,
            read_only: true,
            stacks_root: None,
        };
        let (profiles, _) = host.save_profile(created).unwrap();
        assert!(profiles.iter().any(|p| p.id == "saved:lab"));

        let loaded = SavedConnections::load_from(&path).unwrap();
        assert_eq!(loaded.connections.len(), 1);
        assert!(loaded.connections[0].read_only);

        let (profiles, _) = host.delete_profile("saved:lab").unwrap();
        assert!(!profiles.iter().any(|p| p.id == "saved:lab"));

        let loaded = SavedConnections::load_from(&path).unwrap();
        assert!(loaded.connections.is_empty());

        host.state.lock().unwrap().abort_tasks();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test]
    async fn stack_host_create_open_sibling_recent_and_remove_roundtrip() {
        let dir = temp_config_path("stacks-cfg")
            .parent()
            .unwrap()
            .to_path_buf();
        let cfg = dir.join("connections.json");
        let recent = dir.join("recent_stacks.json");
        let stack_dir = dir.join("my-app");
        let store = Store::new(Default::default());
        let (host, _) = LiveConnectionHost::boot_with_discovery(
            tokio::runtime::Handle::current(),
            store,
            Some(cfg),
            Some(recent.clone()),
            None,
            None,
            None,
            no_discovery(),
        )
        .unwrap();

        let opened = host
            .create_local_stack(CreateLocalStackRequest {
                project_name: "my-app".into(),
                directory: stack_dir.clone(),
                compose_filename: "compose.yaml".into(),
                compose_content: "services:\n  web:\n    image: nginx:1.27\n".into(),
                env_content: Some("PORT=8080\n".into()),
            })
            .unwrap();
        assert_eq!(opened.project_name, "my-app");
        assert!(opened.compose.extra_files.iter().any(|f| f.name == ".env"));
        assert_eq!(host.recent_stacks().len(), 1);

        // Creating again at the same location refuses overwrite.
        let dup = host.create_local_stack(CreateLocalStackRequest {
            project_name: "my-app".into(),
            directory: stack_dir.clone(),
            compose_filename: "compose.yaml".into(),
            compose_content: "overwrite".into(),
            env_content: None,
        });
        assert!(dup.is_err());

        // Add sibling override file and check worker spec tracks it.
        let ov = host
            .create_local_sibling(
                stack_dir.clone(),
                "compose.override.yaml".into(),
                "services:\n  web:\n    restart: always\n".into(),
            )
            .unwrap();
        assert!(ov.actions.is_some());
        assert_eq!(ov.actions.unwrap().project.files.len(), 2);

        // Unrelated note survives stack removal; empty folder check keeps dir when non-empty.
        let note = stack_dir.join("notes.txt");
        std::fs::write(&note, "keep me").unwrap();
        let tracked = vec![
            stack_dir.join("compose.yaml"),
            stack_dir.join(".env"),
            ov.path.clone(),
        ];
        host.remove_local_stack(stack_dir.clone(), tracked).unwrap();
        assert!(!stack_dir.join("compose.yaml").exists());
        assert!(!stack_dir.join(".env").exists());
        assert!(note.exists());
        assert!(host.recent_stacks().is_empty());

        host.state.lock().unwrap().abort_tasks();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
