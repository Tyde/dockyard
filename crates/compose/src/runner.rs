use dockyard_core::{BackendError, Command, ProjectRef};
use std::{ffi::OsString, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command as ProcessCommand};

const STDERR_TAIL: usize = 8 * 1024;
const UP_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const DOWN_TIMEOUT: Duration = Duration::from_secs(2 * 60);

/// Execute a Compose up/down request with Docker's native Compose plugin.
pub async fn execute(command: &Command, host: &str) -> Result<(), BackendError> {
    execute_with(command, host, ProcessCommand::new("docker")).await
}

async fn execute_with(
    command: &Command,
    host: &str,
    mut process: ProcessCommand,
) -> Result<(), BackendError> {
    if host.trim().is_empty() {
        return Err(failed("Docker host must not be empty"));
    }
    let (project, services, up) = match command {
        Command::ComposeUp(project, services) => (project, services.as_slice(), true),
        Command::ComposeDown(project) => (project, &[][..], false),
        _ => {
            return Err(BackendError::Unsupported(
                "not a Compose up/down command".into(),
            ));
        }
    };
    validate_project(project)?;
    if up {
        for service in services {
            if !valid_service(service) {
                return Err(failed(format!("invalid Compose service name {service:?}")));
            }
        }
    }

    process
        .arg("--host")
        .arg(host)
        .args(compose_args(project, services, up));
    process.current_dir(&project.workdir);

    process
        .env_remove("DOCKER_CONTEXT")
        .env("DOCKER_HOST", host)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = process
        .spawn()
        .map_err(|error| failed(format!("could not start docker compose: {error}")))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| failed("could not capture docker compose stderr"))?;
    let timeout = if up { UP_TIMEOUT } else { DOWN_TIMEOUT };
    // A CLI plugin can inherit stderr. Bound the drain as well as the wait.
    let (status, stderr) = tokio::time::timeout(timeout, async {
        tokio::join!(child.wait(), drain_tail(stderr))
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

fn compose_args(project: &ProjectRef, services: &[String], up: bool) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("compose"),
        OsString::from("--project-name"),
        OsString::from(&project.name),
    ];
    for file in &project.files {
        args.push(OsString::from("--file"));
        args.push(file.as_os_str().to_owned());
    }
    if up {
        args.extend([OsString::from("up"), OsString::from("--detach")]);
        args.extend(services.iter().map(OsString::from));
    } else {
        args.push(OsString::from("down"));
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

async fn drain_tail(mut stderr: impl tokio::io::AsyncRead + Unpin) -> Vec<u8> {
    let mut tail = Vec::new();
    let mut buffer = [0; 1024];
    loop {
        match stderr.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                tail.extend_from_slice(&buffer[..count]);
                if tail.len() > STDERR_TAIL {
                    tail.drain(..tail.len() - STDERR_TAIL);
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
    use super::{compose_args, valid_project_name, valid_service, validate_project};
    use dockyard_core::{BackendError, ProjectRef};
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
        )
        .await
        .unwrap();
        let err = super::execute_with(&dockyard_core::Command::ComposeDown(project), host, cli())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("fixture failure"));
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
        let up = compose_args(&project, &["web".into(), "worker".into()], true)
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
        let down = compose_args(&project, &[], false)
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(&down[down.len() - 1], "down");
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
