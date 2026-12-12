use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::time::timeout;

const TIMEOUT: Duration = Duration::from_secs(20);
// Paths and limits arrive as data on stdin. The remote shell parses only this fixed script.
const REMOTE_SCRIPT: &str = r#"sh -c '
IFS= read -r path || exit 20
IFS= read -r limit || exit 20
case "$path" in /*) ;; *) exit 20 ;; esac
case "$limit" in ""|*[!0-9]*) exit 20 ;; esac
[ -f "$path" ] && [ ! -L "$path" ] && [ -r "$path" ] || exit 21
exec head -c "$((limit + 1))" "$path"
'"#;

pub(super) async fn read(host: &str, path: &str, limit: usize) -> Result<Vec<u8>, String> {
    crate::endpoint::validate(host.to_owned())?;
    let url = url::Url::parse(host).map_err(|_| "Invalid SSH endpoint".to_owned())?;
    if url.scheme() != "ssh" {
        return Err("Compose file reads require an SSH endpoint".into());
    }
    if !path.starts_with('/') || path.chars().any(char::is_control) {
        return Err("Compose file path must be absolute and contain no control characters".into());
    }
    let cap = limit
        .checked_add(1)
        .ok_or_else(|| "Compose file size limit is invalid".to_owned())?;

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
        .arg(REMOTE_SCRIPT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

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
        assert!(
            read("ssh://user:secret@host", "/etc/compose.yaml", 4096)
                .await
                .unwrap_err()
                .contains("without a password")
        );
        assert!(read("ssh://host", "relative.yaml", 4096).await.is_err());
        assert!(
            read("tcp://host:2375", "/etc/compose.yaml", 4096)
                .await
                .is_err()
        );
    }
}
