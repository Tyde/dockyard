//! Read, conflict-check, write and apply paths advertised by the selected
//! project's containers. Arbitrary editor paths never reach SSH or Docker.
use super::{compose_paths, compose_ssh};
use bollard::{
    Docker,
    exec::{CreateExecOptions, StartExecOptions, StartExecResults},
    query_parameters::{DownloadFromContainerOptionsBuilder, UploadToContainerOptionsBuilder},
};
use dockyard_core::{
    BackendError, BackendEvent, BackendId, CommandId, ComposeFile, ComposeWrite, EventSink,
    OVERRIDE_COMPOSE_FILENAMES, RemoteComposeAction, RemoteStackFile, RemoteStackSpec, ResourceId,
    ResourceKind, ResourceSnapshot, is_allowed_compose_filename, is_allowed_sibling_filename,
    validate_stack_project_name,
};
use futures_util::{StreamExt, stream};
use std::{collections::HashMap, io::Read, path::Path, time::Duration};

const LIMIT: usize = 1024 * 1024;
const STACKS: &str = "/app/data/stacks/";
const UP_TIMEOUT: Duration = Duration::from_secs(300);
const DOWN_TIMEOUT: Duration = Duration::from_secs(120);
const PULL_TIMEOUT: Duration = Duration::from_secs(600);
const OUTPUT_CAP: usize = 8 * 1024;

fn find_dockhand_for_backend(
    backend: &BackendId,
    under_stacks: bool,
    inventory: &HashMap<ResourceId, ResourceSnapshot>,
) -> Result<Option<String>, BackendError> {
    let mut managers = inventory.values().filter(|s| {
        s.id.kind == ResourceKind::Container
            && s.id.backend == *backend
            && s.detail["running"] == true
            && s.detail["dockhand_data"] == true
    });
    let dockhand = managers.next().map(|s| s.id.key.clone());
    if managers.next().is_some() && under_stacks {
        return Err(BackendError::Failed(
            "Multiple running Dockhand instances expose the stack directory".into(),
        ));
    }
    Ok(dockhand)
}

fn find_dockhand(
    project: &ResourceId,
    paths: &[String],
    inventory: &HashMap<ResourceId, ResourceSnapshot>,
) -> Result<Option<String>, BackendError> {
    find_dockhand_for_backend(
        &project.backend,
        paths.iter().any(|p| p.starts_with(STACKS)),
        inventory,
    )
}

pub(super) struct Request {
    paths: Vec<String>,
    workdir: String,
    label_env_files: Vec<String>,
    host: String,
    dockhand: Option<String>,
}

impl Request {
    pub fn new(
        host: &str,
        project: &ResourceId,
        inventory: &HashMap<ResourceId, ResourceSnapshot>,
    ) -> Result<Self, BackendError> {
        if !host.starts_with("ssh://") {
            return Err(BackendError::Unsupported(
                "Compose discovery requires a Docker SSH connection".into(),
            ));
        }
        let discovered = compose_paths::discover_project(project, inventory)?;
        let dockhand = find_dockhand(project, &discovered.paths, inventory)?;
        Ok(Self {
            paths: discovered.paths,
            workdir: discovered.workdir,
            label_env_files: discovered.env_files,
            host: host.to_owned(),
            dockhand,
        })
    }

    pub async fn read(self, docker: Docker) -> Vec<ComposeFile> {
        let Self {
            paths,
            workdir,
            label_env_files,
            host,
            dockhand,
        } = self;
        let mut files: Vec<ComposeFile> = stream::iter(paths.iter().cloned())
            .map(|path| {
                let docker = &docker;
                let host = &host;
                let manager = dockhand.as_deref();
                async move {
                    let source = read_remote_file(docker, host, manager, &path).await;
                    ComposeFile { path, source }
                }
            })
            .buffered(3)
            .collect()
            .await;

        let base_dir = workdir.trim_end_matches('/');
        let override_candidates: Vec<String> = OVERRIDE_COMPOSE_FILENAMES
            .iter()
            .map(|name| format!("{base_dir}/{name}"))
            .filter(|candidate| !paths.contains(candidate))
            .collect();
        let override_files: Vec<ComposeFile> = stream::iter(override_candidates)
            .map(|path| {
                let docker = &docker;
                let host = &host;
                let manager = dockhand.as_deref();
                async move {
                    read_remote_file(docker, host, manager, &path)
                        .await
                        .ok()
                        .map(|source| ComposeFile {
                            path,
                            source: Ok(source),
                        })
                }
            })
            .buffered(3)
            .filter_map(std::future::ready)
            .collect()
            .await;
        files.extend(override_files);

        let mut env_candidates: Vec<String> = Vec::new();
        let mut push_candidate = |candidate: String| {
            if env_candidates.len() < 12
                && !paths.contains(&candidate)
                && compose_paths::is_allowed_env_path(&candidate, &workdir)
                && !env_candidates.contains(&candidate)
            {
                env_candidates.push(candidate);
            }
        };
        for path in label_env_files {
            push_candidate(path);
        }
        push_candidate(format!("{base_dir}/.env"));
        if dockhand.is_some() {
            push_candidate(format!("{base_dir}/stack.env"));
        }
        for file in &files {
            if let Ok(source) = &file.source {
                for env_ref in compose_paths::extract_env_file_refs(source, &file.path, &workdir) {
                    push_candidate(env_ref);
                }
            }
        }

        let env_files: Vec<ComposeFile> = stream::iter(env_candidates)
            .map(|path| {
                let docker = &docker;
                let host = &host;
                let manager = dockhand.as_deref();
                async move {
                    read_remote_file(docker, host, manager, &path)
                        .await
                        .ok()
                        .map(|source| ComposeFile {
                            path,
                            source: Ok(source),
                        })
                }
            })
            .buffered(3)
            .filter_map(std::future::ready)
            .collect()
            .await;
        files.extend(env_files);
        files
    }
}

async fn read_remote_file(
    docker: &Docker,
    host: &str,
    manager: Option<&str>,
    path: &str,
) -> Result<String, String> {
    let bytes = if let Some(id) = manager
        && path.starts_with(STACKS)
    {
        match tokio::time::timeout(Duration::from_secs(20), from_dockhand(docker, id, path)).await {
            Ok(result) => result.map(|(b, _)| b),
            Err(_) => Err("Dockhand file read timed out".into()),
        }
    } else {
        compose_ssh::read(host, path, LIMIT).await
    };
    bytes.and_then(|b| String::from_utf8(b).map_err(|_| "Compose file is not UTF-8".into()))
}

pub(super) struct WriteRequest {
    host: String,
    path: String,
    expected: Vec<u8>,
    content: Vec<u8>,
    dockhand: Option<String>,
}

fn is_override_path_in_workdir(path: &str, workdir: &str) -> bool {
    let base = workdir.trim_end_matches('/');
    OVERRIDE_COMPOSE_FILENAMES
        .iter()
        .any(|name| path == format!("{base}/{name}"))
}

impl WriteRequest {
    pub fn new(
        host: &str,
        write: ComposeWrite,
        inventory: &HashMap<ResourceId, ResourceSnapshot>,
        allowed_extra_paths: &[String],
    ) -> Result<Self, BackendError> {
        if !host.starts_with("ssh://") {
            return Err(BackendError::Unsupported(
                "Remote Compose file saving requires a Docker SSH connection".into(),
            ));
        }
        if write.expected.len() > LIMIT || write.content.len() > LIMIT {
            return Err(BackendError::Failed(
                "Compose file exceeds the 1 MiB size limit".into(),
            ));
        }
        let discovered = compose_paths::discover_project(&write.project, inventory)?;
        let default_dot_env = format!("{}/.env", discovered.workdir.trim_end_matches('/'));
        let is_yaml = discovered.paths.contains(&write.path)
            || (is_override_path_in_workdir(&write.path, &discovered.workdir)
                && allowed_extra_paths.contains(&write.path));
        let is_env = compose_paths::is_allowed_env_path(&write.path, &discovered.workdir)
            && (allowed_extra_paths.contains(&write.path)
                || discovered.env_files.contains(&write.path)
                || write.path == default_dot_env);
        if !is_yaml && !is_env {
            return Err(BackendError::Failed(
                "Compose file path is not part of this project".into(),
            ));
        }
        let dockhand = find_dockhand(&write.project, &discovered.paths, inventory)?;
        Ok(Self {
            host: host.to_owned(),
            path: write.path,
            expected: write.expected.into_bytes(),
            content: write.content.into_bytes(),
            dockhand,
        })
    }

    pub async fn execute(self, docker: Docker) -> Result<(), BackendError> {
        if let Some(id) = self.dockhand
            && self.path.starts_with(STACKS)
        {
            write_dockhand(&docker, &id, &self.path, &self.expected, &self.content)
                .await
                .map_err(BackendError::Failed)
        } else {
            compose_ssh::write(&self.host, &self.path, &self.expected, &self.content, LIMIT)
                .await
                .map_err(BackendError::Failed)
        }
    }
}

pub(super) struct ComposeRequest {
    host: String,
    project: String,
    workdir: String,
    paths: Vec<String>,
    action: RemoteComposeAction,
    dockhand: Option<String>,
}

impl ComposeRequest {
    pub fn new(
        host: &str,
        project: ResourceId,
        action: RemoteComposeAction,
        inventory: &HashMap<ResourceId, ResourceSnapshot>,
        allowed_extra_paths: &[String],
    ) -> Result<Self, BackendError> {
        if !host.starts_with("ssh://") {
            return Err(BackendError::Unsupported(
                "Remote Compose actions require a Docker SSH connection".into(),
            ));
        }
        let discovered = compose_paths::discover_project(&project, inventory)?;
        compose_ssh::validate_name("project", &project.key).map_err(BackendError::Failed)?;
        if let RemoteComposeAction::Recreate(service) = &action {
            compose_ssh::validate_name("service", service).map_err(BackendError::Failed)?;
        }
        let mut paths = discovered.paths;
        for extra in allowed_extra_paths {
            if is_override_path_in_workdir(extra, &discovered.workdir) && !paths.contains(extra) {
                paths.push(extra.clone());
            }
        }
        let dockhand = find_dockhand(&project, &paths, inventory)?;
        Ok(Self {
            host: host.to_owned(),
            project: project.key,
            workdir: discovered.workdir,
            paths,
            action,
            dockhand,
        })
    }

    pub async fn execute(
        self,
        docker: Docker,
        cmd_id: CommandId,
        events: EventSink,
    ) -> Result<(), BackendError> {
        if let Some(id) = &self.dockhand
            && self.paths.iter().all(|p| p.starts_with(STACKS))
        {
            compose_dockhand(&docker, id, &self, cmd_id, &events)
                .await
                .map_err(BackendError::Failed)
        } else {
            compose_ssh::compose(
                &self.host,
                &self.project,
                &self.workdir,
                &self.paths,
                &self.action,
                cmd_id,
                Some(events),
            )
            .await
            .map_err(BackendError::Failed)
        }
    }
}

pub(super) struct CreateStackRequest {
    host: String,
    spec: RemoteStackSpec,
    dockhand: Option<String>,
}

impl CreateStackRequest {
    pub fn new(
        host: &str,
        backend: &BackendId,
        spec: RemoteStackSpec,
        inventory: &HashMap<ResourceId, ResourceSnapshot>,
    ) -> Result<Self, BackendError> {
        if !host.starts_with("ssh://") {
            return Err(BackendError::Unsupported(
                "Creating remote stacks requires a Docker SSH connection".into(),
            ));
        }
        validate_stack_project_name(&spec.project).map_err(BackendError::Failed)?;
        validate_remote_workdir(&spec.workdir)?;
        if !is_allowed_compose_filename(&spec.compose_file) {
            return Err(BackendError::Failed(format!(
                "Disallowed Compose filename {:?}",
                spec.compose_file
            )));
        }
        if spec.compose_content.trim().is_empty() {
            return Err(BackendError::Failed("Compose YAML cannot be empty".into()));
        }
        if spec.compose_content.len() > LIMIT {
            return Err(BackendError::Failed(
                "Compose file exceeds the 1 MiB size limit".into(),
            ));
        }
        if let Some(env_text) = &spec.env_content
            && env_text.len() > LIMIT
        {
            return Err(BackendError::Failed(
                ".env file exceeds the 1 MiB size limit".into(),
            ));
        }
        let clean_workdir = spec.workdir.trim_end_matches('/').to_owned();
        let spec = RemoteStackSpec {
            workdir: clean_workdir,
            ..spec
        };
        let dockhand =
            find_dockhand_for_backend(backend, spec.workdir.starts_with(STACKS), inventory)?;
        Ok(Self {
            host: host.to_owned(),
            spec,
            dockhand,
        })
    }

    pub async fn execute(
        self,
        docker: Docker,
        cmd_id: CommandId,
        events: EventSink,
    ) -> Result<(), BackendError> {
        let compose_path = format!("{}/{}", self.spec.workdir, self.spec.compose_file);
        if let Some(id) = &self.dockhand
            && self.spec.workdir.starts_with(STACKS)
        {
            let mut files = vec![(
                self.spec.compose_file.as_str(),
                self.spec.compose_content.as_bytes(),
                0o644,
            )];
            if let Some(env) = &self.spec.env_content {
                files.push((".env", env.as_bytes(), 0o600));
            }
            create_dockhand_files(&docker, id, &self.spec.workdir, &files, true)
                .await
                .map_err(BackendError::Failed)?;
            if self.spec.start_after_create {
                let req = ComposeRequest {
                    host: self.host,
                    project: self.spec.project,
                    workdir: self.spec.workdir,
                    paths: vec![compose_path],
                    action: RemoteComposeAction::Up,
                    dockhand: self.dockhand.clone(),
                };
                compose_dockhand(&docker, id, &req, cmd_id, &events)
                    .await
                    .map_err(BackendError::Failed)?;
            }
            return Ok(());
        }

        compose_ssh::create_file(
            &self.host,
            &self.spec.workdir,
            &self.spec.compose_file,
            0o644,
            self.spec.compose_content.as_bytes(),
            true,
            LIMIT,
        )
        .await
        .map_err(BackendError::Failed)?;
        if let Some(env) = &self.spec.env_content {
            compose_ssh::create_file(
                &self.host,
                &self.spec.workdir,
                ".env",
                0o600,
                env.as_bytes(),
                false,
                LIMIT,
            )
            .await
            .map_err(BackendError::Failed)?;
        }
        if self.spec.start_after_create {
            compose_ssh::compose(
                &self.host,
                &self.spec.project,
                &self.spec.workdir,
                &[compose_path],
                &RemoteComposeAction::Up,
                cmd_id,
                Some(events),
            )
            .await
            .map_err(BackendError::Failed)?;
        }
        Ok(())
    }
}

pub(super) struct CreateFileRequest {
    host: String,
    workdir: String,
    filename: String,
    content: Vec<u8>,
    mode: u32,
    dockhand: Option<String>,
}

impl CreateFileRequest {
    pub fn new(
        host: &str,
        file: RemoteStackFile,
        inventory: &HashMap<ResourceId, ResourceSnapshot>,
    ) -> Result<Self, BackendError> {
        if !host.starts_with("ssh://") {
            return Err(BackendError::Unsupported(
                "Creating remote stack files requires a Docker SSH connection".into(),
            ));
        }
        if !is_allowed_sibling_filename(&file.filename) {
            return Err(BackendError::Failed(format!(
                "Disallowed stack sibling filename {:?}",
                file.filename
            )));
        }
        if file.content.len() > LIMIT {
            return Err(BackendError::Failed(
                "Stack file exceeds the 1 MiB size limit".into(),
            ));
        }
        let discovered = compose_paths::discover_project(&file.project, inventory)?;
        let dockhand = find_dockhand(&file.project, &discovered.paths, inventory)?;
        let mode = if file.filename.ends_with(".env") || file.filename == ".env" {
            0o600
        } else {
            0o644
        };
        Ok(Self {
            host: host.to_owned(),
            workdir: discovered.workdir.trim_end_matches('/').to_owned(),
            filename: file.filename,
            content: file.content.into_bytes(),
            mode,
            dockhand,
        })
    }

    pub async fn execute(self, docker: Docker) -> Result<(), BackendError> {
        if let Some(id) = &self.dockhand
            && self.workdir.starts_with(STACKS)
        {
            create_dockhand_files(
                &docker,
                id,
                &self.workdir,
                &[(self.filename.as_str(), &self.content, self.mode)],
                false,
            )
            .await
            .map_err(BackendError::Failed)
        } else {
            compose_ssh::create_file(
                &self.host,
                &self.workdir,
                &self.filename,
                self.mode,
                &self.content,
                false,
                LIMIT,
            )
            .await
            .map_err(BackendError::Failed)
        }
    }
}

pub(super) struct DeleteStackRequest {
    host: String,
    project: String,
    workdir: String,
    paths: Vec<String>,
    delete_files: Vec<String>,
    dockhand: Option<String>,
}

impl DeleteStackRequest {
    pub fn new(
        host: &str,
        project: ResourceId,
        inventory: &HashMap<ResourceId, ResourceSnapshot>,
        allowed_extra_paths: &[String],
    ) -> Result<Self, BackendError> {
        if !host.starts_with("ssh://") {
            return Err(BackendError::Unsupported(
                "Removing remote stacks requires a Docker SSH connection".into(),
            ));
        }
        let discovered = compose_paths::discover_project(&project, inventory)?;
        compose_ssh::validate_name("project", &project.key).map_err(BackendError::Failed)?;
        validate_remote_workdir(&discovered.workdir)?;
        let workdir = discovered.workdir.trim_end_matches('/').to_owned();
        let dockhand = find_dockhand(&project, &discovered.paths, inventory)?;

        let prefix = format!("{workdir}/");
        let mut delete_files = Vec::new();
        let mut push_if_inside = |path: String| {
            if path.starts_with(&prefix)
                && !path.contains("..")
                && !path.chars().any(char::is_control)
                && !delete_files.contains(&path)
                && delete_files.len() < 32
            {
                delete_files.push(path);
            }
        };
        for p in &discovered.paths {
            push_if_inside(p.clone());
        }
        for p in &discovered.env_files {
            push_if_inside(p.clone());
        }
        push_if_inside(format!("{workdir}/.env"));
        if dockhand.is_some() {
            push_if_inside(format!("{workdir}/stack.env"));
        }
        for name in OVERRIDE_COMPOSE_FILENAMES {
            push_if_inside(format!("{workdir}/{name}"));
        }
        for extra in allowed_extra_paths {
            push_if_inside(extra.clone());
        }
        if delete_files.is_empty() {
            return Err(BackendError::Failed(
                "No stack files found inside working directory".into(),
            ));
        }
        Ok(Self {
            host: host.to_owned(),
            project: project.key,
            workdir,
            paths: discovered.paths,
            delete_files,
            dockhand,
        })
    }

    pub async fn execute(
        self,
        docker: Docker,
        cmd_id: CommandId,
        events: EventSink,
    ) -> Result<(), BackendError> {
        if let Some(id) = &self.dockhand
            && self.workdir.starts_with(STACKS)
        {
            let compose_req = ComposeRequest {
                host: self.host.clone(),
                project: self.project.clone(),
                workdir: self.workdir.clone(),
                paths: self.paths.clone(),
                action: RemoteComposeAction::Down,
                dockhand: self.dockhand.clone(),
            };
            compose_dockhand(&docker, id, &compose_req, cmd_id, &events)
                .await
                .map_err(BackendError::Failed)?;
            delete_dockhand_files(&docker, id, &self.workdir, &self.delete_files)
                .await
                .map_err(BackendError::Failed)?;
            return Ok(());
        }

        compose_ssh::compose(
            &self.host,
            &self.project,
            &self.workdir,
            &self.paths,
            &RemoteComposeAction::Down,
            cmd_id,
            Some(events),
        )
        .await
        .map_err(BackendError::Failed)?;
        compose_ssh::delete_files(&self.host, &self.workdir, &self.delete_files)
            .await
            .map_err(BackendError::Failed)?;
        Ok(())
    }
}

fn validate_remote_workdir(workdir: &str) -> Result<(), BackendError> {
    if !workdir.starts_with('/')
        || workdir == "/"
        || workdir.len() > 4096
        || workdir.chars().any(char::is_control)
        || workdir.split('/').any(|s| s == "..")
    {
        return Err(BackendError::Failed(
            "Stack working directory must be an absolute non-root path without traversal".into(),
        ));
    }
    Ok(())
}

async fn write_dockhand(
    docker: &Docker,
    id: &str,
    path: &str,
    expected: &[u8],
    content: &[u8],
) -> Result<(), String> {
    let (current, mode) = match tokio::time::timeout(
        Duration::from_secs(20),
        from_dockhand(docker, id, path),
    )
    .await
    {
        Ok(result) => result?,
        Err(_) => return Err("Dockhand file read timed out".into()),
    };
    if current != expected {
        return Err("Compose file changed on the host. Reload YAML before saving.".into());
    }
    let file_name = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Invalid Compose file name".to_owned())?;
    let parent = Path::new(path)
        .parent()
        .and_then(|p| p.to_str())
        .filter(|p| !p.is_empty())
        .ok_or_else(|| "Invalid Compose directory".to_owned())?;
    let archive = pack_single(file_name, content, mode)?;
    let options = UploadToContainerOptionsBuilder::default()
        .path(parent)
        .build();
    tokio::time::timeout(
        Duration::from_secs(20),
        docker.upload_to_container(id, Some(options), bollard::body_full(archive.into())),
    )
    .await
    .map_err(|_| "Dockhand file save timed out".to_owned())?
    .map_err(|_| {
        "Docker could not write this file to Dockhand. Check permissions and container status."
            .to_owned()
    })
}

async fn compose_dockhand(
    docker: &Docker,
    id: &str,
    request: &ComposeRequest,
    cmd_id: CommandId,
    events: &EventSink,
) -> Result<(), String> {
    let mut cmd = vec![
        "docker".to_owned(),
        "compose".to_owned(),
        "--project-name".to_owned(),
        request.project.clone(),
    ];
    for file in &request.paths {
        cmd.push("-f".to_owned());
        cmd.push(file.clone());
    }
    let op_timeout = match &request.action {
        RemoteComposeAction::Up => {
            cmd.push("up".to_owned());
            cmd.push("--detach".to_owned());
            UP_TIMEOUT
        }
        RemoteComposeAction::Recreate(service) => {
            cmd.push("up".to_owned());
            cmd.push("--detach".to_owned());
            cmd.push(service.clone());
            UP_TIMEOUT
        }
        RemoteComposeAction::Down => {
            cmd.push("down".to_owned());
            DOWN_TIMEOUT
        }
        RemoteComposeAction::DownVolumes => {
            cmd.push("down".to_owned());
            cmd.push("--volumes".to_owned());
            DOWN_TIMEOUT
        }
        RemoteComposeAction::Pull => {
            cmd.push("pull".to_owned());
            PULL_TIMEOUT
        }
        RemoteComposeAction::Start => {
            cmd.push("start".to_owned());
            UP_TIMEOUT
        }
        RemoteComposeAction::Stop => {
            cmd.push("stop".to_owned());
            DOWN_TIMEOUT
        }
        RemoteComposeAction::Restart => {
            cmd.push("restart".to_owned());
            UP_TIMEOUT
        }
    };
    let (exit_code, buf) = run_dockhand_exec(
        docker,
        id,
        Some(request.workdir.clone()),
        cmd,
        op_timeout,
        Some((cmd_id, events)),
    )
    .await?;
    if exit_code == 0 {
        Ok(())
    } else {
        let detail = String::from_utf8_lossy(&buf).trim().to_owned();
        if detail.is_empty() {
            Err(format!("Remote docker compose failed (exit {exit_code})"))
        } else {
            Err(detail)
        }
    }
}

async fn run_dockhand_exec(
    docker: &Docker,
    id: &str,
    working_dir: Option<String>,
    cmd: Vec<String>,
    op_timeout: Duration,
    stream_to: Option<(CommandId, &EventSink)>,
) -> Result<(i64, Vec<u8>), String> {
    let created = docker
        .create_exec(
            id,
            CreateExecOptions::<String> {
                attach_stdout: Some(true),
                attach_stderr: Some(true),
                tty: Some(false),
                working_dir,
                cmd: Some(cmd),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| format!("Starting command inside Dockhand failed: {e}"))?;
    let output = match docker
        .start_exec(
            &created.id,
            Some(StartExecOptions {
                tty: false,
                ..Default::default()
            }),
        )
        .await
        .map_err(|e| format!("Running command inside Dockhand failed: {e}"))?
    {
        StartExecResults::Attached { output, .. } => output,
        StartExecResults::Detached => {
            return Err("Docker returned a detached execution".into());
        }
    };
    let mut buf = Vec::new();
    let collected = tokio::time::timeout(op_timeout, async {
        let mut output = output;
        while let Some(chunk) = output.next().await {
            let chunk = chunk.map_err(|e| format!("Dockhand exec stream failed: {e}"))?;
            let bytes = chunk.into_bytes();
            if !bytes.is_empty()
                && let Some((cmd_id, events)) = stream_to
            {
                let _ = events
                    .send(BackendEvent::CommandOutput(cmd_id, bytes.to_vec()))
                    .await;
            }
            buf.extend_from_slice(&bytes);
            if buf.len() > OUTPUT_CAP {
                let drop_n = buf.len() - OUTPUT_CAP;
                buf.drain(..drop_n);
            }
        }
        Ok::<(), String>(())
    })
    .await
    .map_err(|_| "Dockhand command timed out".to_owned())?;
    collected?;
    let inspected = docker
        .inspect_exec(&created.id)
        .await
        .map_err(|e| format!("Could not read Dockhand exec status: {e}"))?;
    Ok((inspected.exit_code.unwrap_or(-1), buf))
}

async fn create_dockhand_files(
    docker: &Docker,
    id: &str,
    workdir: &str,
    files: &[(&str, &[u8], u32)],
    allow_mkdir: bool,
) -> Result<(), String> {
    let mut cmd = vec![
        "sh".to_owned(),
        "-c".to_owned(),
        if allow_mkdir {
            r#"set -e; dir="$1"; shift; mkdir -p "$dir"; for f in "$@"; do [ ! -e "$dir/$f" ] && [ ! -L "$dir/$f" ] || exit 26; done"#
        } else {
            r#"set -e; dir="$1"; shift; [ -d "$dir" ] && [ ! -L "$dir" ] || exit 21; for f in "$@"; do [ ! -e "$dir/$f" ] && [ ! -L "$dir/$f" ] || exit 26; done"#
        }
        .to_owned(),
        "dockyard".to_owned(),
        workdir.to_owned(),
    ];
    for (name, _, _) in files {
        cmd.push((*name).to_owned());
    }
    let (code, _) = run_dockhand_exec(docker, id, None, cmd, Duration::from_secs(20), None).await?;
    match code {
        0 => {}
        21 => return Err("Remote stack directory does not exist in Dockhand".into()),
        26 => return Err("File already exists on the remote host — refusing to overwrite".into()),
        _ => return Err(format!("Dockhand preflight failed (exit {code})")),
    }
    for (name, content, mode) in files {
        let archive = pack_single(name, content, *mode)?;
        let options = UploadToContainerOptionsBuilder::default()
            .path(workdir)
            .build();
        tokio::time::timeout(
            Duration::from_secs(20),
            docker.upload_to_container(id, Some(options), bollard::body_full(archive.into())),
        )
        .await
        .map_err(|_| "Dockhand stack upload timed out".to_owned())?
        .map_err(|_| "Docker could not upload stack file to Dockhand".to_owned())?;
    }
    Ok(())
}

async fn delete_dockhand_files(
    docker: &Docker,
    id: &str,
    workdir: &str,
    files: &[String],
) -> Result<(), String> {
    let mut cmd = vec![
        "sh".to_owned(),
        "-c".to_owned(),
        r#"dir="$1"; shift; [ -d "$dir" ] && [ ! -L "$dir" ] || exit 21; for f in "$@"; do case "$f" in "$dir"/*) if [ -e "$f" ]; then [ -f "$f" ] && [ ! -L "$f" ] || exit 21; rm -f "$f" || exit 25; fi ;; *) exit 20 ;; esac; done; rmdir "$dir" 2>/dev/null || true"#.to_owned(),
        "dockyard".to_owned(),
        workdir.to_owned(),
    ];
    cmd.extend(files.iter().cloned());
    let (code, _) = run_dockhand_exec(docker, id, None, cmd, Duration::from_secs(20), None).await?;
    if code == 0 {
        Ok(())
    } else {
        Err(format!(
            "Dockhand could not remove stack files (exit {code})"
        ))
    }
}

async fn from_dockhand(docker: &Docker, id: &str, path: &str) -> Result<(Vec<u8>, u32), String> {
    let options = DownloadFromContainerOptionsBuilder::default()
        .path(path)
        .build();
    let mut download = docker.download_from_container(id, Some(options));
    let mut bytes = Vec::new();
    while let Some(chunk) = download.next().await {
        let chunk = chunk.map_err(|_| {
            "Docker could not read this file from Dockhand. Check the stack path and Docker permissions."
        })?;
        if bytes.len() + chunk.len() > LIMIT + 65536 {
            return Err("Dockhand archive exceeds the file size limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    unpack_with_mode(&bytes, path)
}

fn unpack_with_mode(bytes: &[u8], path: &str) -> Result<(Vec<u8>, u32), String> {
    const INVALID: &str = "Expected a single regular Compose file from Dockhand";
    let mut archive = tar::Archive::new(bytes);
    let mut entries = archive.entries().map_err(|_| INVALID)?;
    let mut file = entries.next().ok_or(INVALID)?.map_err(|_| INVALID)?;
    if !file.header().entry_type().is_file()
        || file.path().map_err(|_| INVALID)?.file_name() != Path::new(path).file_name()
    {
        return Err(INVALID.into());
    }
    if file.size() > LIMIT as u64 {
        return Err("Compose file exceeds 1 MiB".into());
    }
    let mode = file.header().mode().unwrap_or(0o644) & 0o777;
    let mode = if mode == 0 { 0o644 } else { mode };
    let mut source = Vec::new();
    file.read_to_end(&mut source).map_err(|_| INVALID)?;
    if entries.next().is_some() {
        return Err(INVALID.into());
    }
    Ok((source, mode))
}

fn pack_single(file_name: &str, content: &[u8], mode: u32) -> Result<Vec<u8>, String> {
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_mode(if mode == 0 { 0o644 } else { mode });
    header.set_entry_type(tar::EntryType::Regular);
    header.set_cksum();
    builder
        .append_data(&mut header, file_name, content)
        .map_err(|_| "Could not pack Compose file archive".to_owned())?;
    builder
        .into_inner()
        .map_err(|_| "Could not finalize Compose file archive".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_reads_one_regular_matching_archive_member() {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(3);
        header.set_mode(0o600);
        header.set_cksum();
        builder
            .append_data(&mut header, "compose.yaml", &b"abc"[..])
            .unwrap();
        let data = builder.into_inner().unwrap();
        assert_eq!(
            unpack_with_mode(&data, "/stack/compose.yaml").unwrap(),
            (b"abc".to_vec(), 0o600)
        );
        assert!(unpack_with_mode(&data, "/stack/other.yaml").is_err());
        assert!(unpack_with_mode(&data[..513], "/stack/compose.yaml").is_err());

        let packed = pack_single("compose.yaml", b"hello\n", 0o640).unwrap();
        assert_eq!(
            unpack_with_mode(&packed, "/stack/compose.yaml").unwrap(),
            (b"hello\n".to_vec(), 0o640)
        );
    }

    #[test]
    fn write_request_rejects_unadvertised_and_oversized_paths() {
        let backend = dockyard_core::BackendId("docker:ssh://rocky".into());
        let project = ResourceId::new(&backend, ResourceKind::ComposeProject, "immich");
        let service = ResourceId::new(&backend, ResourceKind::ComposeService, "immich/api");
        let mut inventory = HashMap::new();
        inventory.insert(
            project.clone(),
            ResourceSnapshot {
                id: project.clone(),
                parent: None,
                name: "immich".into(),
                health: dockyard_core::Health::Running,
                labels: Default::default(),
                detail: serde_json::Value::Null,
            },
        );
        inventory.insert(
            service.clone(),
            ResourceSnapshot {
                id: service,
                parent: Some(project.clone()),
                name: "api".into(),
                health: dockyard_core::Health::Running,
                labels: [
                    (
                        "com.docker.compose.project.config_files".into(),
                        "/stacks/immich/compose.yaml".into(),
                    ),
                    (
                        "com.docker.compose.project.working_dir".into(),
                        "/stacks/immich".into(),
                    ),
                ]
                .into_iter()
                .collect(),
                detail: serde_json::Value::Null,
            },
        );
        let err = WriteRequest::new(
            "ssh://rocky",
            ComposeWrite {
                project: project.clone(),
                path: "/etc/passwd".into(),
                expected: "".into(),
                content: "".into(),
            },
            &inventory,
            &[],
        )
        .err()
        .unwrap();
        assert!(err.to_string().contains("not part of this project"));

        let err = WriteRequest::new(
            "ssh://rocky",
            ComposeWrite {
                project: project.clone(),
                path: "/stacks/immich/compose.yaml".into(),
                expected: "".into(),
                content: "x".repeat(LIMIT + 1),
            },
            &inventory,
            &[],
        )
        .err()
        .unwrap();
        assert!(err.to_string().contains("1 MiB"));

        // Discovered env files and <workdir>/.env are writable, while sibling paths outside workdir are rejected.
        assert!(
            WriteRequest::new(
                "ssh://rocky",
                ComposeWrite {
                    project: project.clone(),
                    path: "/stacks/immich/.env".into(),
                    expected: "A=1\n".into(),
                    content: "A=2\n".into(),
                },
                &inventory,
                &[],
            )
            .is_ok()
        );
        assert!(
            WriteRequest::new(
                "ssh://rocky",
                ComposeWrite {
                    project: project.clone(),
                    path: "/stacks/immich/stack.env".into(),
                    expected: "A=1\n".into(),
                    content: "A=2\n".into(),
                },
                &inventory,
                &["/stacks/immich/stack.env".into()],
            )
            .is_ok()
        );
        assert!(
            WriteRequest::new(
                "ssh://rocky",
                ComposeWrite {
                    project,
                    path: "/stacks/other/stack.env".into(),
                    expected: "".into(),
                    content: "".into(),
                },
                &inventory,
                &["/stacks/other/stack.env".into()],
            )
            .is_err()
        );
    }

    #[cfg(feature = "integration")]
    #[tokio::test]
    async fn dockhand_write_and_compose_exec_use_archive_and_exec_endpoints() {
        use std::sync::{Arc, Mutex};
        use tokio::{
            io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stored = Arc::new(Mutex::new(
            b"services:\n  redis:\n    image: redis:7\n".to_vec(),
        ));
        let exec_req = Arc::new(Mutex::new(None::<serde_json::Value>));

        let stored_srv = Arc::clone(&stored);
        let exec_srv = Arc::clone(&exec_req);
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let stored = Arc::clone(&stored_srv);
                let exec_req = Arc::clone(&exec_srv);
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut socket);
                    let mut line = String::new();
                    reader.read_line(&mut line).await.unwrap();
                    let mut parts = line.split_whitespace();
                    let method = parts.next().unwrap().to_owned();
                    let path = parts.next().unwrap().split('?').next().unwrap().to_owned();
                    let path = path
                        .strip_prefix("/v")
                        .and_then(|s| s.find('/').map(|i| &s[i..]))
                        .unwrap_or(&path)
                        .to_owned();
                    let mut content_len = 0usize;
                    let mut hdr = String::new();
                    while reader.read_line(&mut hdr).await.unwrap() > 0 && hdr != "\r\n" {
                        if let Some((k, v)) = hdr.split_once(':')
                            && k.trim().eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                        hdr.clear();
                    }
                    let mut body = vec![0u8; content_len];
                    if content_len > 0 {
                        reader.read_exact(&mut body).await.unwrap();
                    }
                    if method == "GET" && path == "/containers/dockhand/archive" {
                        let data = stored.lock().unwrap().clone();
                        let tar = pack_single("compose.yaml", &data, 0o640).unwrap();
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-tar\r\nContent-Length: {}\r\n\r\n",
                            tar.len()
                        );
                        socket.write_all(head.as_bytes()).await.unwrap();
                        socket.write_all(&tar).await.unwrap();
                    } else if method == "PUT" && path == "/containers/dockhand/archive" {
                        let (bytes, mode) =
                            unpack_with_mode(&body, "/app/data/stacks/immich/compose.yaml")
                                .unwrap();
                        assert_eq!(mode, 0o640);
                        *stored.lock().unwrap() = bytes;
                        socket
                            .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
                            .await
                            .unwrap();
                    } else if method == "POST" && path == "/containers/dockhand/exec" {
                        *exec_req.lock().unwrap() = Some(serde_json::from_slice(&body).unwrap());
                        let resp = r#"{"Id":"exec-1"}"#;
                        let head = format!(
                            "HTTP/1.1 201 Created\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{resp}",
                            resp.len()
                        );
                        socket.write_all(head.as_bytes()).await.unwrap();
                    } else if method == "POST" && path == "/exec/exec-1/start" {
                        socket
                            .write_all(
                                b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n",
                            )
                            .await
                            .unwrap();
                    } else if method == "GET" && path == "/exec/exec-1/json" {
                        let resp = r#"{"ExitCode":0}"#;
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{resp}",
                            resp.len()
                        );
                        socket.write_all(head.as_bytes()).await.unwrap();
                    } else {
                        panic!("unexpected request: {method} {path}");
                    }
                });
            }
        });

        let docker =
            Docker::connect_with_http(&format!("http://{addr}"), 5, bollard::API_DEFAULT_VERSION)
                .unwrap();
        let path = "/app/data/stacks/immich/compose.yaml".to_owned();
        let conflict = WriteRequest {
            host: "ssh://rocky".into(),
            path: path.clone(),
            expected: b"stale".to_vec(),
            content: b"new".to_vec(),
            dockhand: Some("dockhand".into()),
        }
        .execute(docker.clone())
        .await
        .unwrap_err();
        assert!(conflict.to_string().contains("Reload YAML"));

        let updated = b"services:\n  redis:\n    image: redis:7.4\n".to_vec();
        WriteRequest {
            host: "ssh://rocky".into(),
            path: path.clone(),
            expected: b"services:\n  redis:\n    image: redis:7\n".to_vec(),
            content: updated.clone(),
            dockhand: Some("dockhand".into()),
        }
        .execute(docker.clone())
        .await
        .unwrap();
        assert_eq!(*stored.lock().unwrap(), updated);

        let (event_sink, _event_rx) = EventSink::channel(8);
        ComposeRequest {
            host: "ssh://rocky".into(),
            project: "immich".into(),
            workdir: "/app/data/stacks/immich".into(),
            paths: vec![path.clone()],
            action: RemoteComposeAction::Recreate("redis".into()),
            dockhand: Some("dockhand".into()),
        }
        .execute(docker, CommandId(1), event_sink)
        .await
        .unwrap();

        let payload = exec_req.lock().unwrap().take().unwrap();
        assert_eq!(payload["WorkingDir"], "/app/data/stacks/immich");
        assert_eq!(
            payload["Cmd"],
            serde_json::json!([
                "docker",
                "compose",
                "--project-name",
                "immich",
                "-f",
                path,
                "up",
                "--detach",
                "redis"
            ])
        );
        server.abort();
    }

    #[test]
    fn create_and_delete_requests_validate_inputs() {
        let backend = dockyard_core::BackendId("docker:ssh://rocky".into());
        let inventory = HashMap::new();
        assert!(
            CreateStackRequest::new(
                "ssh://rocky",
                &backend,
                RemoteStackSpec {
                    project: "BadName".into(),
                    workdir: "/app/data/stacks/bad".into(),
                    compose_file: "compose.yaml".into(),
                    compose_content: "services:\n  a: {}\n".into(),
                    env_content: None,
                    start_after_create: false,
                },
                &inventory,
            )
            .is_err()
        );

        assert!(
            CreateStackRequest::new(
                "ssh://rocky",
                &backend,
                RemoteStackSpec {
                    project: "ok-name".into(),
                    workdir: "/".into(),
                    compose_file: "compose.yaml".into(),
                    compose_content: "services:\n  a: {}\n".into(),
                    env_content: None,
                    start_after_create: false,
                },
                &inventory,
            )
            .is_err()
        );

        assert!(
            CreateStackRequest::new(
                "ssh://rocky",
                &backend,
                RemoteStackSpec {
                    project: "ok-name".into(),
                    workdir: "/app/data/stacks/ok-name".into(),
                    compose_file: "secret.yaml".into(),
                    compose_content: "services:\n  a: {}\n".into(),
                    env_content: None,
                    start_after_create: false,
                },
                &inventory,
            )
            .is_err()
        );
    }

    #[cfg(feature = "integration")]
    #[tokio::test]
    async fn dockhand_create_stack_refuses_overwrite_and_creates_and_deletes() {
        use std::sync::{Arc, Mutex};
        use tokio::{
            io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let files = Arc::new(Mutex::new(HashMap::<String, Vec<u8>>::new()));
        let exec_cmds = Arc::new(Mutex::new(HashMap::<String, Vec<String>>::new()));
        let exit_codes = Arc::new(Mutex::new(HashMap::<String, i64>::new()));
        let next_exec = Arc::new(Mutex::new(1u64));

        let files_srv = Arc::clone(&files);
        let exec_cmds_srv = Arc::clone(&exec_cmds);
        let exit_codes_srv = Arc::clone(&exit_codes);
        let next_exec_srv = Arc::clone(&next_exec);
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let files = Arc::clone(&files_srv);
                let exec_cmds = Arc::clone(&exec_cmds_srv);
                let exit_codes = Arc::clone(&exit_codes_srv);
                let next_exec = Arc::clone(&next_exec_srv);
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut socket);
                    let mut line = String::new();
                    reader.read_line(&mut line).await.unwrap();
                    let mut parts = line.split_whitespace();
                    let method = parts.next().unwrap().to_owned();
                    let raw_target = parts.next().unwrap().to_owned();
                    let (path_raw, query) = raw_target.split_once('?').unwrap_or((&raw_target, ""));
                    let path = path_raw
                        .strip_prefix("/v")
                        .and_then(|s| s.find('/').map(|i| &s[i..]))
                        .unwrap_or(path_raw)
                        .to_owned();
                    let mut content_len = 0usize;
                    let mut hdr = String::new();
                    while reader.read_line(&mut hdr).await.unwrap() > 0 && hdr != "\r\n" {
                        if let Some((k, v)) = hdr.split_once(':')
                            && k.trim().eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                        hdr.clear();
                    }
                    let mut body = vec![0u8; content_len];
                    if content_len > 0 {
                        reader.read_exact(&mut body).await.unwrap();
                    }
                    if method == "POST" && path == "/containers/dockhand/exec" {
                        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
                        let cmd: Vec<String> = json["Cmd"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|v| v.as_str().unwrap().to_owned())
                            .collect();
                        let eid = {
                            let mut n = next_exec.lock().unwrap();
                            let id = format!("exec-{}", *n);
                            *n += 1;
                            id
                        };
                        let code = if cmd.first().map(String::as_str) == Some("sh") {
                            let dir = cmd.get(4).cloned().unwrap_or_default();
                            let script = cmd.get(2).map(String::as_str).unwrap_or("");
                            if script.contains("rm -f") {
                                let mut map = files.lock().unwrap();
                                for p in &cmd[5..] {
                                    map.remove(p);
                                }
                                0
                            } else {
                                let map = files.lock().unwrap();
                                let exists = cmd[5..]
                                    .iter()
                                    .any(|f| map.contains_key(&format!("{dir}/{f}")));
                                if exists { 26 } else { 0 }
                            }
                        } else {
                            0
                        };
                        exec_cmds.lock().unwrap().insert(eid.clone(), cmd);
                        exit_codes.lock().unwrap().insert(eid.clone(), code);
                        let resp = format!(r#"{{"Id":"{eid}"}}"#);
                        let head = format!(
                            "HTTP/1.1 201 Created\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{resp}",
                            resp.len()
                        );
                        socket.write_all(head.as_bytes()).await.unwrap();
                    } else if method == "POST" && path.ends_with("/start") {
                        socket
                            .write_all(
                                b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n",
                            )
                            .await
                            .unwrap();
                    } else if method == "GET" && path.ends_with("/json") {
                        let eid = path.trim_start_matches("/exec/").trim_end_matches("/json");
                        let code = *exit_codes.lock().unwrap().get(eid).unwrap_or(&0);
                        let resp = format!(r#"{{"ExitCode":{code}}}"#);
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{resp}",
                            resp.len()
                        );
                        socket.write_all(head.as_bytes()).await.unwrap();
                    } else if method == "PUT" && path == "/containers/dockhand/archive" {
                        let dir = query
                            .strip_prefix("path=")
                            .unwrap_or("/app/data/stacks/demo");
                        let dir = dir.replace("%2F", "/");
                        let mut archive = tar::Archive::new(&body[..]);
                        for entry in archive.entries().unwrap() {
                            let mut entry = entry.unwrap();
                            let name = entry.path().unwrap().to_string_lossy().into_owned();
                            let mut data = Vec::new();
                            entry.read_to_end(&mut data).unwrap();
                            files.lock().unwrap().insert(format!("{dir}/{name}"), data);
                        }
                        socket
                            .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
                            .await
                            .unwrap();
                    } else {
                        panic!("unexpected request: {method} {path}");
                    }
                });
            }
        });

        let docker =
            Docker::connect_with_http(&format!("http://{addr}"), 5, bollard::API_DEFAULT_VERSION)
                .unwrap();
        let backend = BackendId("docker:ssh://rocky".into());
        let project = ResourceId::new(&backend, ResourceKind::ComposeProject, "demo");
        let service = ResourceId::new(&backend, ResourceKind::ComposeService, "demo/web");
        let mut inventory = HashMap::new();
        let dockhand_id = ResourceId::new(&backend, ResourceKind::Container, "dockhand");
        inventory.insert(
            dockhand_id.clone(),
            ResourceSnapshot {
                id: dockhand_id,
                parent: None,
                name: "dockhand".into(),
                health: dockyard_core::Health::Running,
                labels: Default::default(),
                detail: serde_json::json!({ "running": true, "dockhand_data": true }),
            },
        );

        let (sink, _rx) = EventSink::channel(8);
        let spec = RemoteStackSpec {
            project: "demo".into(),
            workdir: "/app/data/stacks/demo".into(),
            compose_file: "compose.yaml".into(),
            compose_content: "services:\n  web:\n    image: nginx:1.27\n".into(),
            env_content: Some("PORT=8080\n".into()),
            start_after_create: true,
        };
        CreateStackRequest::new("ssh://rocky", &backend, spec.clone(), &inventory)
            .unwrap()
            .execute(docker.clone(), CommandId(1), sink.clone())
            .await
            .unwrap();
        assert!(
            files
                .lock()
                .unwrap()
                .contains_key("/app/data/stacks/demo/compose.yaml")
        );
        assert!(
            files
                .lock()
                .unwrap()
                .contains_key("/app/data/stacks/demo/.env")
        );

        // Second create refuses overwrite (exit 26).
        let dup_err = CreateStackRequest::new("ssh://rocky", &backend, spec, &inventory)
            .unwrap()
            .execute(docker.clone(), CommandId(2), sink.clone())
            .await
            .unwrap_err();
        assert!(dup_err.to_string().contains("already exists"));

        // Add project & service to inventory for sibling create and delete.
        inventory.insert(
            project.clone(),
            ResourceSnapshot {
                id: project.clone(),
                parent: None,
                name: "demo".into(),
                health: dockyard_core::Health::Running,
                labels: Default::default(),
                detail: serde_json::Value::Null,
            },
        );
        inventory.insert(
            service.clone(),
            ResourceSnapshot {
                id: service,
                parent: Some(project.clone()),
                name: "web".into(),
                health: dockyard_core::Health::Running,
                labels: [
                    (
                        "com.docker.compose.project.config_files".into(),
                        "/app/data/stacks/demo/compose.yaml".into(),
                    ),
                    (
                        "com.docker.compose.project.working_dir".into(),
                        "/app/data/stacks/demo".into(),
                    ),
                ]
                .into_iter()
                .collect(),
                detail: serde_json::Value::Null,
            },
        );

        CreateFileRequest::new(
            "ssh://rocky",
            RemoteStackFile {
                project: project.clone(),
                filename: "compose.override.yaml".into(),
                content: "services:\n  web:\n    restart: always\n".into(),
            },
            &inventory,
        )
        .unwrap()
        .execute(docker.clone())
        .await
        .unwrap();
        assert!(
            files
                .lock()
                .unwrap()
                .contains_key("/app/data/stacks/demo/compose.override.yaml")
        );

        DeleteStackRequest::new("ssh://rocky", project, &inventory, &[])
            .unwrap()
            .execute(docker, CommandId(3), sink)
            .await
            .unwrap();
        assert!(files.lock().unwrap().is_empty());
        server.abort();
    }
}
