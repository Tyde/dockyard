use dockyard_core::{BackendError, BackendEvent, Command, CommandId, EventSink, ProjectRef};
use std::{ffi::OsString, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command as ProcessCommand};

const STDERR_TAIL: usize = 8 * 1024;
const UP_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const DOWN_TIMEOUT: Duration = Duration::from_secs(2 * 60);
const PULL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy)]
enum LocalAction<'a> {
    Up(&'a [String]),
    Down,
    DownVolumes,
    Pull,
    Start,
    Stop,
    Restart,
}

/// Execute a Compose up/down request with Docker's native Compose plugin.
#[cfg_attr(not(test), allow(dead_code))]
pub async fn execute(command: &Command, host: &str) -> Result<(), BackendError> {
    execute_streaming(command, host, CommandId(0), None).await
}

/// Execute a Compose up/down request and stream stdout/stderr chunks to `events`.
pub async fn execute_streaming(
    command: &Command,
    host: &str,
    id: CommandId,
    events: Option<&EventSink>,
) -> Result<(), BackendError> {
    execute_with(command, host, ProcessCommand::new("docker"), id, events).await
}

async fn execute_with(
    command: &Command,
    host: &str,
    mut process: ProcessCommand,
    id: CommandId,
    events: Option<&EventSink>,
) -> Result<(), BackendError> {
    if host.trim().is_empty() {
        return Err(failed("Docker host must not be empty"));
    }
    let (project, action) = match command {
        Command::ComposeUp(project, services) => (project, LocalAction::Up(services.as_slice())),
        Command::ComposeDown(project) => (project, LocalAction::Down),
        Command::ComposeDownVolumes(project) => (project, LocalAction::DownVolumes),
        Command::ComposePull(project) => (project, LocalAction::Pull),
        Command::ComposeStart(project) => (project, LocalAction::Start),
        Command::ComposeStop(project) => (project, LocalAction::Stop),
        Command::ComposeRestart(project) => (project, LocalAction::Restart),
        _ => {
            return Err(BackendError::Unsupported("not a Compose command".into()));
        }
    };
    validate_project(project)?;
    if let LocalAction::Up(services) = action {
        for service in services {
            if !valid_service(service) {
                return Err(failed(format!("invalid Compose service name {service:?}")));
            }
        }
    }

    process
        .arg("--host")
        .arg(host)
        .args(compose_args(project, action));
    process.current_dir(&project.workdir);

    process
        .env_remove("DOCKER_CONTEXT")
        .env("DOCKER_HOST", host)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = process
        .spawn()
        .map_err(|error| failed(format!("could not start docker compose: {error}")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| failed("could not capture docker compose stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| failed("could not capture docker compose stderr"))?;
    let timeout = match action {
        LocalAction::Up(_) | LocalAction::Start | LocalAction::Restart => UP_TIMEOUT,
        LocalAction::Down | LocalAction::DownVolumes | LocalAction::Stop => DOWN_TIMEOUT,
        LocalAction::Pull => PULL_TIMEOUT,
    };
    // A CLI plugin can inherit pipes. Bound the drains as well as the wait.
    let (status, _, stderr) = tokio::time::timeout(timeout, async {
        tokio::join!(
            child.wait(),
            stream_pipe(stdout, id, events.cloned(), false),
            stream_pipe(stderr, id, events.cloned(), true),
        )
    })
    .await
    .map_err(|_| {
        failed(format!(
            "docker compose timed out after {} seconds. Check project state before retrying.",
            timeout.as_secs()
        ))
    })?;
    let status =
        status.map_err(|error| failed(format!("could not wait for docker compose: {error}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(failed(format!(
            "docker compose exited with {status}{}",
            stderr_suffix(&stderr)
        )))
    }
}

fn validate_project(project: &ProjectRef) -> Result<(), BackendError> {
    if !valid_project_name(&project.name) {
        return Err(failed(format!(
            "invalid Compose project name {:?}",
            project.name
        )));
    }
    if !project.workdir.is_absolute() || !project.workdir.is_dir() {
        return Err(failed(format!(
            "Compose working directory must exist and be absolute: {}",
            project.workdir.display()
        )));
    }
    if project.files.is_empty() {
        return Err(failed("at least one Compose file is required"));
    }
    for file in &project.files {
        if !file.is_absolute() || !file.is_file() {
            return Err(failed(format!(
                "Compose file must exist and be absolute: {}",
                file.display()
            )));
        }
    }
    Ok(())
}

fn compose_args(project: &ProjectRef, action: LocalAction<'_>) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("compose"),
        OsString::from("--project-name"),
        OsString::from(&project.name),
    ];
    for file in &project.files {
        args.push(OsString::from("--file"));
        args.push(file.as_os_str().to_owned());
    }
    match action {
        LocalAction::Up(services) => {
            args.extend([OsString::from("up"), OsString::from("--detach")]);
            args.extend(services.iter().map(OsString::from));
        }
        LocalAction::Down => args.push(OsString::from("down")),
        LocalAction::DownVolumes => {
            args.extend([OsString::from("down"), OsString::from("--volumes")]);
        }
        LocalAction::Pull => args.push(OsString::from("pull")),
        LocalAction::Start => args.push(OsString::from("start")),
        LocalAction::Stop => args.push(OsString::from("stop")),
        LocalAction::Restart => args.push(OsString::from("restart")),
    }
    args
}

pub fn valid_project_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn valid_service(service: &str) -> bool {
    let mut chars = service.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

async fn stream_pipe(
    mut reader: impl tokio::io::AsyncRead + Unpin,
    id: CommandId,
    events: Option<EventSink>,
    keep_tail: bool,
) -> Vec<u8> {
    let mut tail = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                if let Some(sink) = &events {
                    let _ = sink
                        .send(BackendEvent::CommandOutput(id, buffer[..count].to_vec()))
                        .await;
                }
                if keep_tail {
                    tail.extend_from_slice(&buffer[..count]);
                    if tail.len() > STDERR_TAIL {
                        tail.drain(..tail.len() - STDERR_TAIL);
                    }
                }
            }
        }
    }
    tail
}

fn stderr_suffix(stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr).trim().to_owned();
    if stderr.is_empty() {
        String::new()
    } else {
        format!(": {stderr}")
    }
}

fn failed(message: impl Into<String>) -> BackendError {
    BackendError::Failed(message.into())
}

#[cfg(test)]
mod tests {
    use super::{LocalAction, compose_args, valid_project_name, valid_service, validate_project};
    use dockyard_core::{BackendError, ProjectRef};
    #[cfg(unix)]
    use dockyard_core::{BackendEvent, CommandId, EventSink};
    use std::{env, path::PathBuf};

    #[cfg(unix)]
    #[tokio::test]
    async fn subprocess_receives_pinned_target_and_reports_failures() {
        let workdir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let project = ProjectRef {
            name: "demo".into(),
            files: vec![workdir.join("Cargo.toml")],
            workdir,
        };
        let cli = || {
            let mut process = tokio::process::Command::new("/bin/sh");
            process
                .env("DOCKER_CONTEXT", "wrong")
                .arg("-c")
                .arg(
                    r#"
                test "$1" = --host && test "$2" = unix:///test.sock &&
                test "$DOCKER_HOST" = "$2" && test -z "$DOCKER_CONTEXT" &&
                test "$3" = compose && test "$4" = --project-name &&
                test "$5" = demo && test "$6" = --file && test "$7" = "$PWD/Cargo.toml" || exit 3
                if test "$8" = down; then echo 'fixture failure' >&2; exit 2; fi
                test "$8" = up && test "$9" = --detach
            "#,
                )
                .arg("fake-docker");
            process
        };
        let host = "unix:///test.sock";
        super::execute_with(
            &dockyard_core::Command::ComposeUp(project.clone(), vec![]),
            host,
            cli(),
            CommandId(1),
            None,
        )
        .await
        .unwrap();
        let err = super::execute_with(
            &dockyard_core::Command::ComposeDown(project),
            host,
            cli(),
            CommandId(2),
            None,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("fixture failure"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn streams_both_stdout_and_stderr_as_command_output() {
        let workdir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let project = ProjectRef {
            name: "demo".into(),
            files: vec![workdir.join("Cargo.toml")],
            workdir,
        };
        let mut process = tokio::process::Command::new("/bin/sh");
        process
            .arg("-c")
            .arg("echo 'out line'; echo 'err line' >&2; exit 2")
            .arg("fake-docker");
        let (sink, mut rx) = EventSink::channel(16);
        let err = super::execute_with(
            &dockyard_core::Command::ComposeUp(project, vec![]),
            "unix:///test.sock",
            process,
            CommandId(77),
            Some(&sink),
        )
        .await
        .unwrap_err();
        drop(sink);
        assert!(err.to_string().contains("err line"));
        let mut combined = Vec::new();
        while let Some(ev) = rx.recv().await {
            if let BackendEvent::CommandOutput(id, bytes) = ev {
                assert_eq!(id, CommandId(77));
                combined.extend_from_slice(&bytes);
            }
        }
        let text = String::from_utf8(combined).unwrap();
        assert!(text.contains("out line"));
        assert!(text.contains("err line"));
    }

    #[test]
    fn validates_project_and_service_names() {
        assert!(valid_project_name("demo-stack_2"));
        assert!(!valid_project_name("Demo"));
        assert!(!valid_project_name("-demo"));
        assert!(valid_service("web-2_api.v1"));
        assert!(!valid_service("--help"));
        assert!(!valid_service("web api"));
    }

    #[test]
    fn builds_exact_compose_up_and_down_arguments() {
        let project = ProjectRef {
            name: "demo".into(),
            files: vec![
                PathBuf::from("/tmp/compose.yml"),
                PathBuf::from("/tmp/extra.yml"),
            ],
            workdir: PathBuf::from("/tmp"),
        };
        let up = compose_args(&project, LocalAction::Up(&["web".into(), "worker".into()]))
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            up,
            [
                "compose",
                "--project-name",
                "demo",
                "--file",
                "/tmp/compose.yml",
                "--file",
                "/tmp/extra.yml",
                "up",
                "--detach",
                "web",
                "worker",
            ]
        );
        let down = compose_args(&project, LocalAction::Down)
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(&down[down.len() - 1], "down");

        let pull = compose_args(&project, LocalAction::Pull)
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(pull.last().unwrap(), "pull");

        let start = compose_args(&project, LocalAction::Start)
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(start.last().unwrap(), "start");

        let stop = compose_args(&project, LocalAction::Stop)
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(stop.last().unwrap(), "stop");

        let restart = compose_args(&project, LocalAction::Restart)
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(restart.last().unwrap(), "restart");

        let down_vols = compose_args(&project, LocalAction::DownVolumes)
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(&down_vols[down_vols.len() - 2..], ["down", "--volumes"]);
    }

    #[test]
    fn rejects_missing_or_nonabsolute_paths() {
        let project = ProjectRef {
            name: "demo".into(),
            files: vec![PathBuf::from("relative.yml")],
            workdir: env::current_dir().unwrap(),
        };
        assert!(matches!(
            validate_project(&project),
            Err(BackendError::Failed(_))
        ));

        let project = ProjectRef {
            files: vec![],
            ..project
        };
        assert!(matches!(
            validate_project(&project),
            Err(BackendError::Failed(_))
        ));
    }

    #[tokio::test]
    async fn rejects_empty_host_and_noncompose_commands_without_spawning() {
        let command = dockyard_core::Command::ComposeUp(
            ProjectRef {
                name: "demo".into(),
                files: vec![],
                workdir: PathBuf::from("/missing"),
            },
            vec![],
        );
        assert!(matches!(
            super::execute(&command, " ").await,
            Err(BackendError::Failed(_))
        ));
        assert!(matches!(
            super::execute(&dockyard_core::Command::Start(dummy_id()), "unix:///x").await,
            Err(BackendError::Unsupported(_))
        ));
    }

    fn dummy_id() -> dockyard_core::ResourceId {
        dockyard_core::ResourceId::new(
            &dockyard_core::BackendId("docker:local".into()),
            dockyard_core::ResourceKind::Container,
            "c",
        )
    }
}
