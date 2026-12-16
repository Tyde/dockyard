use std::process::Stdio;
use std::time::Duration;

use dockyard_core::{BackendEvent, CommandId, EventSink, RemoteComposeAction};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::time::timeout;

const TIMEOUT: Duration = Duration::from_secs(20);
const UP_TIMEOUT: Duration = Duration::from_secs(300);
const DOWN_TIMEOUT: Duration = Duration::from_secs(120);
const PULL_TIMEOUT: Duration = Duration::from_secs(600);
const STDERR_CAP: usize = 8 * 1024;
const MAX_COMPOSE_FILES: usize = 12;

// Paths and limits arrive as data on stdin. The remote shell parses only this fixed script.
const REMOTE_SCRIPT: &str = r#"sh -c '
IFS= read -r path || exit 20
IFS= read -r limit || exit 20
case "$path" in /*) ;; *) exit 20 ;; esac
case "$limit" in ""|*[!0-9]*) exit 20 ;; esac
[ -f "$path" ] && [ ! -L "$path" ] && [ -r "$path" ] || exit 21
exec head -c "$((limit + 1))" "$path"
'"#;

const WRITE_SCRIPT: &str = r#"sh -c '
IFS= read -r path || exit 20
IFS= read -r expected_crc || exit 20
IFS= read -r expected_len || exit 20
IFS= read -r new_len || exit 20
case "$path" in /*) ;; *) exit 20 ;; esac
case "$expected_crc" in ""|*[!0-9]*) exit 20 ;; esac
case "$expected_len" in ""|*[!0-9]*) exit 20 ;; esac
case "$new_len" in ""|*[!0-9]*) exit 20 ;; esac
[ -f "$path" ] && [ ! -L "$path" ] && [ -r "$path" ] && [ -w "$path" ] || exit 21
set -- $(cksum < "$path") || exit 21
[ "$1" = "$expected_crc" ] && [ "$2" = "$expected_len" ] || exit 23
dir=$(dirname "$path")
tmp=$(mktemp "$dir/.dockyard-tmp.XXXXXX") || exit 22
trap '\''rm -f "$tmp"'\'' EXIT
cp -p "$path" "$tmp" 2>/dev/null || true
cat > "$tmp" || exit 22
actual=$(wc -c < "$tmp" | tr -d " ")
[ "$actual" = "$new_len" ] || exit 24
set -- $(cksum < "$path") || exit 21
[ "$1" = "$expected_crc" ] && [ "$2" = "$expected_len" ] || exit 23
mv -f "$tmp" "$path" || exit 25
'"#;

const COMPOSE_SCRIPT: &str = r#"sh -c '
IFS= read -r project || exit 20
IFS= read -r workdir || exit 20
IFS= read -r action || exit 20
IFS= read -r service || exit 20
IFS= read -r count || exit 20
case "$workdir" in /*) ;; *) exit 20 ;; esac
case "$count" in ""|*[!0-9]*) exit 20 ;; esac
[ "$count" -ge 1 ] && [ "$count" -le 12 ] || exit 20
[ -d "$workdir" ] || exit 21
set -- compose --project-name "$project"
i=0
while [ "$i" -lt "$count" ]; do
  IFS= read -r file || exit 20
  case "$file" in /*) ;; *) exit 20 ;; esac
  [ -f "$file" ] && [ ! -L "$file" ] || exit 21
  set -- "$@" -f "$file"
  i=$((i + 1))
done
case "$action" in
  up) set -- "$@" up --detach ;;
  recreate)
    [ -n "$service" ] || exit 20
    set -- "$@" up --detach "$service"
    ;;
  down) set -- "$@" down ;;
  down_volumes) set -- "$@" down --volumes ;;
  pull) set -- "$@" pull ;;
  start) set -- "$@" start ;;
  stop) set -- "$@" stop ;;
  restart) set -- "$@" restart ;;
  *) exit 20 ;;
esac
cd "$workdir" || exit 21
exec docker "$@"
'"#;

const CREATE_FILE_SCRIPT: &str = r#"sh -c '
IFS= read -r workdir || exit 20
IFS= read -r filename || exit 20
IFS= read -r mode || exit 20
IFS= read -r new_len || exit 20
IFS= read -r allow_mkdir || exit 20
case "$workdir" in /*) ;; *) exit 20 ;; esac
case "$workdir" in /) exit 20 ;; esac
case "$filename" in ""|.|..|*/*) exit 20 ;; esac
case "$mode" in ""|*[!0-7]*) exit 20 ;; esac
case "$new_len" in ""|*[!0-9]*) exit 20 ;; esac
case "$allow_mkdir" in 0|1) ;; *) exit 20 ;; esac
if [ "$allow_mkdir" = "1" ]; then
  mkdir -p "$workdir" || exit 22
fi
[ -d "$workdir" ] && [ ! -L "$workdir" ] || exit 21
target="$workdir/$filename"
[ ! -e "$target" ] && [ ! -L "$target" ] || exit 26
tmp=$(mktemp "$workdir/.dockyard-create.XXXXXX") || exit 22
trap '\''rm -f "$tmp"'\'' EXIT
cat > "$tmp" || exit 22
actual=$(wc -c < "$tmp" | tr -d " ")
[ "$actual" = "$new_len" ] || exit 24
chmod "$mode" "$tmp" 2>/dev/null || true
if ln "$tmp" "$target" 2>/dev/null; then
  exit 0
fi
[ ! -e "$target" ] && [ ! -L "$target" ] || exit 26
(set -C && cat "$tmp" > "$target") 2>/dev/null || exit 26
chmod "$mode" "$target" 2>/dev/null || true
'"#;

const DELETE_FILES_SCRIPT: &str = r#"sh -c '
IFS= read -r workdir || exit 20
IFS= read -r count || exit 20
case "$workdir" in /*) ;; *) exit 20 ;; esac
case "$workdir" in /) exit 20 ;; esac
case "$count" in ""|*[!0-9]*) exit 20 ;; esac
[ "$count" -ge 1 ] && [ "$count" -le 32 ] || exit 20
[ -d "$workdir" ] && [ ! -L "$workdir" ] || exit 21
i=0
while [ "$i" -lt "$count" ]; do
  IFS= read -r file || exit 20
  case "$file" in "$workdir"/*) ;; *) exit 20 ;; esac
  if [ -e "$file" ]; then
    [ -f "$file" ] && [ ! -L "$file" ] || exit 21
    rm -f "$file" || exit 25
  fi
  i=$((i + 1))
done
rmdir "$workdir" 2>/dev/null || true
'"#;

fn ssh_command(host: &str, remote_script: &str, need_stderr: bool) -> Result<Command, String> {
    crate::endpoint::validate(host.to_owned())?;
    let url = url::Url::parse(host).map_err(|_| "Invalid SSH endpoint".to_owned())?;
    if url.scheme() != "ssh" {
        return Err("Compose file access requires an SSH endpoint".into());
    }
    let hostname = url
        .host_str()
        .ok_or_else(|| "Invalid SSH endpoint".to_owned())?;
    let destination = format!("{}{}", user_prefix(&url), hostname.trim_matches(['[', ']']));

    let mut command = Command::new("ssh");
    command
        .arg("-T")
        .arg("-oBatchMode=yes")
        .arg("-oStrictHostKeyChecking=yes")
        .arg("-oClearAllForwardings=yes")
        .arg("-oForwardAgent=no")
        .arg("-oForwardX11=no")
        .arg("-oConnectTimeout=10");
    if let Some(port) = url.port() {
        command.arg("-p").arg(port.to_string());
    }
    command
        .arg(destination)
        .arg(remote_script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(if need_stderr {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .kill_on_drop(true);
    Ok(command)
}

pub(super) fn validate_name(label: &str, value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 128 {
        return Err(format!("Compose {label} name is invalid"));
    }
    if value.starts_with('-')
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!("Compose {label} name {value:?} is invalid"));
    }
    Ok(())
}

/// POSIX `cksum` CRC-32 (polynomial `0x04C11DB7`, MSB-first, length appended in LE octets).
pub(super) fn posix_cksum(bytes: &[u8]) -> u32 {
    const POLY: u32 = 0x04C1_1DB7;
    let mut crc: u32 = 0;
    let step = |crc: &mut u32, byte: u8| {
        *crc ^= (byte as u32) << 24;
        for _ in 0..8 {
            if (*crc & 0x8000_0000) != 0 {
                *crc = (*crc << 1) ^ POLY;
            } else {
                *crc <<= 1;
            }
        }
    };
    for &b in bytes {
        step(&mut crc, b);
    }
    let mut n = bytes.len() as u64;
    while n > 0 {
        step(&mut crc, (n & 0xff) as u8);
        n >>= 8;
    }
    !crc
}

pub(super) async fn read(host: &str, path: &str, limit: usize) -> Result<Vec<u8>, String> {
    if !path.starts_with('/') || path.chars().any(char::is_control) {
        return Err("Compose file path must be absolute and contain no control characters".into());
    }
    let cap = limit
        .checked_add(1)
        .ok_or_else(|| "Compose file size limit is invalid".to_owned())?;

    let mut command = ssh_command(host, REMOTE_SCRIPT, false)?;
    let mut child = command
        .spawn()
        .map_err(|_| "Could not start the SSH client".to_owned())?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Could not open SSH input".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Could not read SSH output".to_owned())?;
    let input = format!("{path}\n{limit}\n");

    let operation = async {
        stdin
            .write_all(input.as_bytes())
            .await
            .map_err(|_| "Could not send the Compose file request".to_owned())?;
        drop(stdin);
        let mut bytes = Vec::with_capacity(cap.min(64 * 1024));
        stdout
            .take(cap as u64)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| "Could not read the Compose file".to_owned())?;
        let status = child
            .wait()
            .await
            .map_err(|_| "SSH file read failed".to_owned())?;
        if status.code() == Some(21) {
            return Err(
                "File is missing, unreadable or not a regular file on this SSH host".into(),
            );
        }
        if !status.success() {
            return Err(
                "SSH could not read the Compose file (check host key and remote permissions)"
                    .into(),
            );
        }
        if bytes.len() > limit {
            return Err("Compose file exceeds the configured size limit".into());
        }
        Ok(bytes)
    };
    timeout(TIMEOUT, operation)
        .await
        .map_err(|_| "SSH Compose file read timed out".to_owned())?
}

pub(super) async fn write(
    host: &str,
    path: &str,
    expected: &[u8],
    content: &[u8],
    limit: usize,
) -> Result<(), String> {
    if !path.starts_with('/') || path.chars().any(char::is_control) {
        return Err("Compose file path must be absolute and contain no control characters".into());
    }
    if expected.len() > limit || content.len() > limit {
        return Err("Compose file exceeds the configured size limit".into());
    }
    let expected_crc = posix_cksum(expected);
    let header = format!(
        "{path}\n{expected_crc}\n{}\n{}\n",
        expected.len(),
        content.len()
    );

    let mut command = ssh_command(host, WRITE_SCRIPT, false)?;
    let mut child = command
        .spawn()
        .map_err(|_| "Could not start the SSH client".to_owned())?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Could not open SSH input".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Could not read SSH output".to_owned())?;

    let operation = async {
        stdin
            .write_all(header.as_bytes())
            .await
            .map_err(|_| "Could not send Compose save header".to_owned())?;
        stdin
            .write_all(content)
            .await
            .map_err(|_| "Could not send Compose file contents".to_owned())?;
        drop(stdin);
        let mut sink = tokio::io::sink();
        let _ = tokio::io::copy(&mut stdout.take(1024), &mut sink).await;
        let status = child
            .wait()
            .await
            .map_err(|_| "SSH file write failed".to_owned())?;
        match status.code() {
            Some(0) => Ok(()),
            Some(21) => {
                Err("File is missing, unwritable or not a regular file on this SSH host".into())
            }
            Some(23) => Err("Compose file changed on the host. Reload YAML before saving.".into()),
            Some(24) => Err("Incomplete write while saving Compose file on SSH host".into()),
            _ => Err(
                "SSH could not save the Compose file (check host key and remote permissions)"
                    .into(),
            ),
        }
    };
    timeout(TIMEOUT, operation)
        .await
        .map_err(|_| "SSH Compose file save timed out".to_owned())?
}

pub(super) async fn compose(
    host: &str,
    project: &str,
    workdir: &str,
    files: &[String],
    action: &RemoteComposeAction,
    cmd_id: CommandId,
    events: Option<EventSink>,
) -> Result<(), String> {
    validate_name("project", project)?;
    if !workdir.starts_with('/') || workdir.chars().any(char::is_control) {
        return Err("Compose working directory must be absolute".into());
    }
    if files.is_empty() || files.len() > MAX_COMPOSE_FILES {
        return Err("Compose project has an invalid file count".into());
    }
    for file in files {
        if !file.starts_with('/') || file.chars().any(char::is_control) {
            return Err(
                "Compose file path must be absolute and contain no control characters".into(),
            );
        }
    }
    let (action_str, service_str, op_timeout) = match action {
        RemoteComposeAction::Up => ("up", "", UP_TIMEOUT),
        RemoteComposeAction::Recreate(service) => {
            validate_name("service", service)?;
            ("recreate", service.as_str(), UP_TIMEOUT)
        }
        RemoteComposeAction::Down => ("down", "", DOWN_TIMEOUT),
        RemoteComposeAction::DownVolumes => ("down_volumes", "", DOWN_TIMEOUT),
        RemoteComposeAction::Pull => ("pull", "", PULL_TIMEOUT),
        RemoteComposeAction::Start => ("start", "", UP_TIMEOUT),
        RemoteComposeAction::Stop => ("stop", "", DOWN_TIMEOUT),
        RemoteComposeAction::Restart => ("restart", "", UP_TIMEOUT),
    };
    let mut input = format!(
        "{project}\n{workdir}\n{action_str}\n{service_str}\n{}\n",
        files.len()
    );
    for file in files {
        input.push_str(file);
        input.push('\n');
    }

    let mut command = ssh_command(host, COMPOSE_SCRIPT, true)?;
    let mut child = command
        .spawn()
        .map_err(|_| "Could not start the SSH client".to_owned())?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Could not open SSH input".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Could not read SSH output".to_owned())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "Could not read SSH error output".to_owned())?;

    let out_events = events.clone();
    let operation = async {
        stdin
            .write_all(input.as_bytes())
            .await
            .map_err(|_| "Could not send Compose command".to_owned())?;
        drop(stdin);
        let drain_out = tokio::spawn(async move {
            stream_pipe(stdout, cmd_id, out_events, None).await;
        });
        let read_err =
            tokio::spawn(
                async move { stream_pipe(stderr, cmd_id, events, Some(STDERR_CAP)).await },
            );
        let status = child
            .wait()
            .await
            .map_err(|_| "SSH Compose command failed".to_owned())?;
        let _ = drain_out.await;
        let err_tail = read_err.await.unwrap_or_default();
        if status.success() {
            return Ok(());
        }
        if status.code() == Some(21) {
            return Err("Compose directory or file is missing on this SSH host".into());
        }
        let detail = String::from_utf8_lossy(&err_tail).trim().to_owned();
        if detail.is_empty() {
            Err(format!("Remote docker compose failed ({status})"))
        } else {
            Err(detail)
        }
    };
    timeout(op_timeout, operation)
        .await
        .map_err(|_| "Remote docker compose timed out".to_owned())?
}

pub(super) async fn create_file(
    host: &str,
    workdir: &str,
    filename: &str,
    mode: u32,
    content: &[u8],
    allow_mkdir: bool,
    limit: usize,
) -> Result<(), String> {
    if !workdir.starts_with('/') || workdir == "/" || workdir.chars().any(char::is_control) {
        return Err("Stack directory must be an absolute non-root path".into());
    }
    if filename.is_empty()
        || filename == "."
        || filename == ".."
        || filename.contains('/')
        || filename.contains('\\')
        || filename.chars().any(char::is_control)
    {
        return Err("Invalid filename for remote creation".into());
    }
    if content.len() > limit {
        return Err("Compose file exceeds the configured size limit".into());
    }
    let header = format!(
        "{workdir}\n{filename}\n{:o}\n{}\n{}\n",
        if mode == 0 { 0o644 } else { mode & 0o777 },
        content.len(),
        u8::from(allow_mkdir)
    );
    let mut command = ssh_command(host, CREATE_FILE_SCRIPT, false)?;
    let mut child = command
        .spawn()
        .map_err(|_| "Could not start the SSH client".to_owned())?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Could not open SSH input".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Could not read SSH output".to_owned())?;

    let operation = async {
        stdin
            .write_all(header.as_bytes())
            .await
            .map_err(|_| "Could not send stack creation header".to_owned())?;
        stdin
            .write_all(content)
            .await
            .map_err(|_| "Could not send stack file contents".to_owned())?;
        drop(stdin);
        let mut sink = tokio::io::sink();
        let _ = tokio::io::copy(&mut stdout.take(1024), &mut sink).await;
        let status = child
            .wait()
            .await
            .map_err(|_| "SSH file creation failed".to_owned())?;
        match status.code() {
            Some(0) => Ok(()),
            Some(21) => Err("Remote stack directory is missing or not a directory".into()),
            Some(22) => {
                Err("Could not create stack directory or temporary file on SSH host".into())
            }
            Some(24) => Err("Incomplete write while creating file on SSH host".into()),
            Some(26) => {
                Err("File already exists on the remote host — refusing to overwrite".into())
            }
            _ => Err(
                "SSH could not create the stack file (check host key and remote permissions)"
                    .into(),
            ),
        }
    };
    timeout(TIMEOUT, operation)
        .await
        .map_err(|_| "SSH stack file creation timed out".to_owned())?
}

pub(super) async fn delete_files(
    host: &str,
    workdir: &str,
    files: &[String],
) -> Result<(), String> {
    if !workdir.starts_with('/') || workdir == "/" || workdir.chars().any(char::is_control) {
        return Err("Stack directory must be an absolute non-root path".into());
    }
    if files.is_empty() || files.len() > 32 {
        return Err("Invalid stack file list for removal".into());
    }
    let clean_dir = workdir.trim_end_matches('/');
    let prefix = format!("{clean_dir}/");
    let mut input = format!("{clean_dir}\n{}\n", files.len());
    for file in files {
        if !file.starts_with(&prefix) || file.chars().any(char::is_control) || file.contains("..") {
            return Err("Refusing to delete a path outside the stack directory".into());
        }
        input.push_str(file);
        input.push('\n');
    }
    let mut command = ssh_command(host, DELETE_FILES_SCRIPT, false)?;
    let mut child = command
        .spawn()
        .map_err(|_| "Could not start the SSH client".to_owned())?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Could not open SSH input".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Could not read SSH output".to_owned())?;

    let operation = async {
        stdin
            .write_all(input.as_bytes())
            .await
            .map_err(|_| "Could not send stack removal request".to_owned())?;
        drop(stdin);
        let mut sink = tokio::io::sink();
        let _ = tokio::io::copy(&mut stdout.take(1024), &mut sink).await;
        let status = child
            .wait()
            .await
            .map_err(|_| "SSH stack removal failed".to_owned())?;
        match status.code() {
            Some(0) => Ok(()),
            Some(21) => Err("Remote stack path is missing or is a symbolic link".into()),
            _ => Err("SSH could not remove the stack files".into()),
        }
    };
    timeout(TIMEOUT, operation)
        .await
        .map_err(|_| "SSH stack removal timed out".to_owned())?
}

async fn stream_pipe(
    mut reader: impl AsyncReadExt + Unpin,
    cmd_id: CommandId,
    events: Option<EventSink>,
    tail_cap: Option<usize>,
) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if let Some(sink) = &events {
                    let _ = sink
                        .send(BackendEvent::CommandOutput(cmd_id, chunk[..n].to_vec()))
                        .await;
                }
                if let Some(cap) = tail_cap {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.len() > cap {
                        let drop_n = buf.len() - cap;
                        buf.drain(..drop_n);
                    }
                }
            }
        }
    }
    buf
}

fn user_prefix(url: &url::Url) -> String {
    if url.username().is_empty() {
        String::new()
    } else {
        format!("{}@", url.username())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn remote_script_limits_bytes_and_rejects_missing_files() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("Cargo.toml")
            .canonicalize()
            .unwrap();
        for (path, ok) in [
            (path.clone(), true),
            (path.with_extension("missing"), false),
        ] {
            let mut child = Command::new("sh")
                .arg("-c")
                .arg(REMOTE_SCRIPT)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(format!("{}\n7\n", path.display()).as_bytes())
                .await
                .unwrap();
            let output = child.wait_with_output().await.unwrap();
            assert_eq!(output.status.success(), ok);
            assert_eq!(output.stdout.len(), if ok { 8 } else { 0 });
        }
    }

    #[test]
    fn username_is_taken_from_validated_url_without_password() {
        let url = url::Url::parse("ssh://deploy@build.example:2222").unwrap();
        assert_eq!(user_prefix(&url), "deploy@");
        assert_eq!(url.port(), Some(2222));
    }

    #[tokio::test]
    async fn rejects_invalid_endpoint_or_path_before_spawning() {
        let err = read("ssh://user:secret@host", "/etc/compose.yaml", 4096)
            .await
            .unwrap_err();
        if cfg!(unix) {
            assert!(err.contains("without a password"), "{err}");
        } else {
            assert!(err.contains("require macOS or Linux"), "{err}");
        }
        assert!(read("ssh://host", "relative.yaml", 4096).await.is_err());
        assert!(
            read("tcp://host:2375", "/etc/compose.yaml", 4096)
                .await
                .is_err()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn posix_cksum_matches_system_cksum_and_write_script_checks_conflicts() {
        for sample in [
            &b""[..],
            &b"services:\n  api: {}\n"[..],
            "café 🚀\n".as_bytes(),
        ] {
            let mut child = Command::new("cksum")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(sample).await.unwrap();
            let out = child.wait_with_output().await.unwrap();
            assert!(out.status.success());
            let stdout = String::from_utf8(out.stdout).unwrap();
            let mut parts = stdout.split_whitespace();
            let expected_crc: u32 = parts.next().unwrap().parse().unwrap();
            let expected_len: usize = parts.next().unwrap().parse().unwrap();
            assert_eq!(posix_cksum(sample), expected_crc);
            assert_eq!(sample.len(), expected_len);
        }

        let dir = std::env::temp_dir().join(format!("dockyard-ssh-write-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("compose.yaml");
        let initial = b"services:\n  api: {}\n";
        std::fs::write(&file, initial).unwrap();

        let run_write = |path: &std::path::Path, expected: &[u8], content: &[u8]| {
            let path = path.to_path_buf();
            let expected = expected.to_vec();
            let content = content.to_vec();
            async move {
                let mut child = Command::new("sh")
                    .arg("-c")
                    .arg(WRITE_SCRIPT)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                let header = format!(
                    "{}\n{}\n{}\n{}\n",
                    path.display(),
                    posix_cksum(&expected),
                    expected.len(),
                    content.len()
                );
                let mut stdin = child.stdin.take().unwrap();
                stdin.write_all(header.as_bytes()).await.unwrap();
                stdin.write_all(&content).await.unwrap();
                drop(stdin);
                child.wait_with_output().await.unwrap().status.code()
            }
        };

        // Conflict when baseline mismatches.
        assert_eq!(run_write(&file, b"stale", b"new").await, Some(23));
        assert_eq!(std::fs::read(&file).unwrap(), initial);

        // Matching baseline saves atomically.
        let updated = b"services:\n  api:\n    mem_limit: 128m\n";
        assert_eq!(run_write(&file, initial, updated).await, Some(0));
        assert_eq!(std::fs::read(&file).unwrap(), updated);

        // Symlinks are rejected.
        let link = dir.join("link.yaml");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(run_write(&link, updated, initial).await, Some(21));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn compose_script_builds_expected_docker_compose_argv() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("dockyard-ssh-compose-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bin = dir.join("bin");
        let stack = dir.join("stack");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&stack).unwrap();
        let file = stack.join("compose.yaml");
        std::fs::write(&file, "services:\n  api: {}\n").unwrap();
        let log = dir.join("args.log");
        let fake_docker = bin.join("docker");
        std::fs::write(
            &fake_docker,
            format!(
                "#!/bin/sh\npwd > {}\nprintf '%s\\n' \"$@\" >> {}\n",
                log.display(),
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_docker, std::fs::Permissions::from_mode(0o755)).unwrap();

        let path_env = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(COMPOSE_SCRIPT)
            .env("PATH", &path_env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = format!(
            "immich\n{}\nrecreate\nredis\n1\n{}\n",
            stack.display(),
            file.display()
        );
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .await
            .unwrap();
        let out = child.wait_with_output().await.unwrap();
        assert!(out.status.success());
        let recorded = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<_> = recorded.lines().collect();
        assert_eq!(
            std::path::Path::new(lines[0]).canonicalize().unwrap(),
            stack.canonicalize().unwrap()
        );
        assert_eq!(
            &lines[1..],
            [
                "compose",
                "--project-name",
                "immich",
                "-f",
                file.to_str().unwrap(),
                "up",
                "--detach",
                "redis"
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stream_pipe_forwards_chunks_and_caps_tail() {
        let (sink, mut rx) = EventSink::channel(8);
        let payload = b"0123456789abcdef";
        let tail = stream_pipe(&payload[..], CommandId(42), Some(sink), Some(6)).await;
        assert_eq!(tail, b"abcdef");
        let mut streamed = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let BackendEvent::CommandOutput(id, bytes) = ev {
                assert_eq!(id, CommandId(42));
                streamed.extend_from_slice(&bytes);
            }
        }
        assert_eq!(streamed, payload);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn compose_script_supports_pull_start_stop_restart_and_down_volumes() {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("dockyard-ssh-compose-extra-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bin = dir.join("bin");
        let stack = dir.join("stack");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&stack).unwrap();
        let file = stack.join("compose.yaml");
        std::fs::write(&file, "services:\n  api: {}\n").unwrap();
        let log = dir.join("args.log");
        let fake_docker = bin.join("docker");
        std::fs::write(
            &fake_docker,
            format!(
                "#!/bin/sh\nprintf '%s ' \"$@\" >> {}\necho >> {}\n",
                log.display(),
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_docker, std::fs::Permissions::from_mode(0o755)).unwrap();

        let path_env = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        for (action, expected_tail) in [
            ("pull", "pull"),
            ("start", "start"),
            ("stop", "stop"),
            ("restart", "restart"),
            ("down_volumes", "down --volumes"),
        ] {
            let _ = std::fs::remove_file(&log);
            let mut child = Command::new("sh")
                .arg("-c")
                .arg(COMPOSE_SCRIPT)
                .env("PATH", &path_env)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let input = format!(
                "demo\n{}\n{action}\n\n1\n{}\n",
                stack.display(),
                file.display()
            );
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .await
                .unwrap();
            let out = child.wait_with_output().await.unwrap();
            assert!(out.status.success(), "action {action} failed");
            let recorded = std::fs::read_to_string(&log).unwrap();
            assert!(
                recorded.trim_end().ends_with(expected_tail),
                "got {recorded:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn create_and_delete_scripts_refuse_overwrite_and_preserve_unrelated_files() {
        let dir =
            std::env::temp_dir().join(format!("dockyard-ssh-create-del-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let stack = dir.join("new-stack");

        let run_create = |filename: &str, content: &[u8], allow_mkdir: u8| {
            let stack = stack.clone();
            let filename = filename.to_owned();
            let content = content.to_vec();
            async move {
                let mut child = Command::new("sh")
                    .arg("-c")
                    .arg(CREATE_FILE_SCRIPT)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                let header = format!(
                    "{}\n{filename}\n644\n{}\n{allow_mkdir}\n",
                    stack.display(),
                    content.len()
                );
                let mut stdin = child.stdin.take().unwrap();
                stdin.write_all(header.as_bytes()).await.unwrap();
                stdin.write_all(&content).await.unwrap();
                drop(stdin);
                child.wait_with_output().await.unwrap().status.code()
            }
        };

        assert_eq!(
            run_create("compose.yaml", b"services:\n  a: {}\n", 1).await,
            Some(0)
        );
        // Second attempt must refuse overwrite (exit 26) and keep original contents.
        assert_eq!(run_create("compose.yaml", b"overwrite", 1).await, Some(26));
        assert_eq!(
            std::fs::read_to_string(stack.join("compose.yaml")).unwrap(),
            "services:\n  a: {}\n"
        );

        // Leave an unrelated user file in the stack dir; delete_files must keep it and the dir.
        let keep = stack.join("notes.txt");
        std::fs::write(&keep, "keep me").unwrap();
        let run_delete = |paths: Vec<String>| {
            let stack = stack.clone();
            async move {
                let mut child = Command::new("sh")
                    .arg("-c")
                    .arg(DELETE_FILES_SCRIPT)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut input = format!("{}\n{}\n", stack.display(), paths.len());
                for p in paths {
                    input.push_str(&p);
                    input.push('\n');
                }
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(input.as_bytes())
                    .await
                    .unwrap();
                child.wait_with_output().await.unwrap().status.code()
            }
        };
        assert_eq!(
            run_delete(vec![stack.join("compose.yaml").display().to_string()]).await,
            Some(0)
        );
        assert!(!stack.join("compose.yaml").exists());
        assert!(keep.exists());

        // Removing the remaining file lets rmdir remove the empty directory.
        std::fs::remove_file(&keep).unwrap();
        assert_eq!(
            run_delete(vec![stack.join("missing.yaml").display().to_string()]).await,
            Some(0)
        );
        assert!(!stack.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
