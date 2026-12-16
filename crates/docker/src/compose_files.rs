//! Read, conflict-check, write and apply paths advertised by the selected
//! project's containers. Arbitrary editor paths never reach SSH or Docker.
use super::{compose_paths, compose_ssh};
use bollard::{
    Docker,
    exec::{CreateExecOptions, StartExecOptions, StartExecResults},
    query_parameters::{DownloadFromContainerOptionsBuilder, UploadToContainerOptionsBuilder},
};
use dockyard_core::{
    BackendError, BackendEvent, CommandId, ComposeFile, ComposeWrite, EventSink,
    RemoteComposeAction, ResourceId, ResourceKind, ResourceSnapshot,
};
use futures_util::{StreamExt, stream};
use std::{collections::HashMap, io::Read, path::Path, time::Duration};

const LIMIT: usize = 1024 * 1024;
const STACKS: &str = "/app/data/stacks/";
const UP_TIMEOUT: Duration = Duration::from_secs(300);
const DOWN_TIMEOUT: Duration = Duration::from_secs(120);
const OUTPUT_CAP: usize = 8 * 1024;

fn find_dockhand(
    project: &ResourceId,
    paths: &[String],
    inventory: &HashMap<ResourceId, ResourceSnapshot>,
) -> Result<Option<String>, BackendError> {
    let mut managers = inventory.values().filter(|s| {
        s.id.kind == ResourceKind::Container
            && s.id.backend == project.backend
            && s.detail["running"] == true
            && s.detail["dockhand_data"] == true
    });
    let dockhand = managers.next().map(|s| s.id.key.clone());
    if managers.next().is_some() && paths.iter().any(|p| p.starts_with(STACKS)) {
        return Err(BackendError::Failed(
            "Multiple running Dockhand instances expose the stack directory".into(),
        ));
    }
    Ok(dockhand)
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
        let base_dir = workdir.trim_end_matches('/');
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

impl WriteRequest {
    pub fn new(
        host: &str,
        write: ComposeWrite,
        inventory: &HashMap<ResourceId, ResourceSnapshot>,
        allowed_env_paths: &[String],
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
        let is_yaml = discovered.paths.contains(&write.path);
        let is_env = compose_paths::is_allowed_env_path(&write.path, &discovered.workdir)
            && (allowed_env_paths.contains(&write.path)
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
        let dockhand = find_dockhand(&project, &discovered.paths, inventory)?;
        Ok(Self {
            host: host.to_owned(),
            project: project.key,
            workdir: discovered.workdir,
            paths: discovered.paths,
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
    };
    let created = docker
        .create_exec(
            id,
            CreateExecOptions::<String> {
                attach_stdout: Some(true),
                attach_stderr: Some(true),
                tty: Some(false),
                working_dir: Some(request.workdir.clone()),
                cmd: Some(cmd),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| format!("Starting remote Compose inside Dockhand failed: {e}"))?;
    let output = match docker
        .start_exec(
            &created.id,
            Some(StartExecOptions {
                tty: false,
                ..Default::default()
            }),
        )
        .await
        .map_err(|e| format!("Running remote Compose inside Dockhand failed: {e}"))?
    {
        StartExecResults::Attached { output, .. } => output,
        StartExecResults::Detached => {
            return Err("Docker returned a detached Compose execution".into());
        }
    };
    let mut buf = Vec::new();
    let collected = tokio::time::timeout(op_timeout, async {
        let mut output = output;
        while let Some(chunk) = output.next().await {
            let chunk = chunk.map_err(|e| format!("Remote Compose stream failed: {e}"))?;
            let bytes = chunk.into_bytes();
            if !bytes.is_empty() {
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
    .map_err(|_| "Remote docker compose timed out".to_owned())?;
    collected?;
    let inspected = docker
        .inspect_exec(&created.id)
        .await
        .map_err(|e| format!("Could not read Compose exit status: {e}"))?;
    if inspected.exit_code == Some(0) {
        Ok(())
    } else {
        let detail = String::from_utf8_lossy(&buf).trim().to_owned();
        if detail.is_empty() {
            Err(format!(
                "Remote docker compose failed (exit {:?})",
                inspected.exit_code
            ))
        } else {
            Err(detail)
        }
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
}
