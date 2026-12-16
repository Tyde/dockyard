//! Keep the Engine and Compose transports on the same SSH destination.
use std::time::{Duration, Instant};

use bollard::{Docker, errors::Error};
use dockyard_core::ConnectionTestResult;

/// Validates and normalizes an endpoint URI without exposing credentials.
pub fn validate_host(host: &str) -> Result<String, String> {
    let normalized = dockyard_core::validate_connection_host(host)?;
    if normalized.starts_with("ssh://") {
        validate_ssh_url(&normalized)?;
    }
    Ok(normalized)
}

pub(super) fn validate(host: String) -> Result<String, String> {
    validate_host(&host)
}

fn validate_ssh_url(host: &str) -> Result<(), String> {
    if !cfg!(unix) {
        return Err("Direct Docker SSH connections require macOS or Linux".into());
    }
    // Bollard uses only the URL authority. A socket path could make the
    // Docker CLI target a different daemon. Never echo credentials in errors.
    const INVALID: &str = "Use ssh://[user@]host[:port] without a password, socket path or query";
    let url = url::Url::parse(host).map_err(|_| INVALID)?;
    let plain = |value: &str| {
        !value.starts_with('-')
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    let hostname = url.host_str().ok_or(INVALID)?;
    if !plain(url.username())
        || (!plain(hostname) && !matches!(url.host(), Some(url::Host::Ipv6(_))))
        || url.password().is_some()
        || url.port() == Some(0)
        || url.scheme() != "ssh"
        || !url.path().is_empty()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.as_str() != host
    {
        return Err(INVALID.into());
    }
    Ok(())
}

fn endpoint_hint(host: &str) -> String {
    if let Some(authority) = host.strip_prefix("ssh://") {
        format!(
            "Verify SSH access with: ssh {authority} docker system dial-stdio (batch auth & known_hosts required)"
        )
    } else if host.starts_with("unix://") {
        "Check that the Docker daemon (or Colima/OrbStack) is running and the socket is readable"
            .into()
    } else if host.starts_with("npipe://") {
        "Check that Docker Desktop is running on Windows".into()
    } else {
        "Check that the Docker daemon is reachable and firewall/TLS settings allow access".into()
    }
}

/// Validates and probes `host` with an API version check.
pub async fn test_connection(host: &str) -> ConnectionTestResult {
    let validated = match validate_host(host) {
        Ok(host) => host,
        Err(message) => {
            return ConnectionTestResult::Err {
                message,
                hint: None,
            };
        }
    };
    let started = Instant::now();
    let base = match client(&validated) {
        Ok(c) => c.with_timeout(Duration::from_secs(8)),
        Err(err) => {
            return ConnectionTestResult::Err {
                message: err.to_string(),
                hint: Some(endpoint_hint(&validated)),
            };
        }
    };
    let probe = tokio::time::timeout(Duration::from_secs(10), async {
        let negotiated = base.negotiate_version().await?;
        let version = negotiated.version().await?;
        Ok::<_, Error>(version)
    })
    .await;
    match probe {
        Ok(Ok(version)) => ConnectionTestResult::Ok {
            server: "Docker Engine".into(),
            version: version.version.unwrap_or_default(),
            latency_ms: started.elapsed().as_millis() as u64,
        },
        Ok(Err(err)) => ConnectionTestResult::Err {
            message: err.to_string(),
            hint: Some(endpoint_hint(&validated)),
        },
        Err(_) => ConnectionTestResult::Err {
            message: "Timed out connecting to Docker Engine".into(),
            hint: Some(endpoint_hint(&validated)),
        },
    }
}

pub(super) fn client(host: &str) -> Result<Docker, Error> {
    #[cfg(unix)]
    if host.starts_with("ssh://") {
        let options = bollard::SshOptions::new()
            .with_known_hosts_check(bollard::KnownHosts::Strict)
            .with_connect_timeout(std::time::Duration::from_secs(10));
        return Docker::connect_with_ssh_options(host, 15, bollard::API_DEFAULT_VERSION, options);
    }
    Docker::connect_with_host(host)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::client;
    use super::{ConnectionTestResult, test_connection};
    use crate::DockerBackend;
    use dockyard_core::Backend;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    #[test]
    fn rejects_ambiguous_destinations_without_exposing_credentials() {
        for host in [
            "ssh://",
            "ssh://-wrong",
            "ssh://user:secret@rocky",
            "ssh://rocky:0",
            "ssh://rocky:65536",
            "ssh://rocky/run/docker.sock",
            "ssh://rocky?context=wrong",
            "ssh://rocky#other",
            "ssh://node@-bad",
            "ssh://one@two@rocky",
            "ssh://rocky node",
        ] {
            let backend = DockerBackend::at(host);
            assert!(backend.host().is_none(), "{host}");
            assert!(!backend.id().0.contains("secret"));
            assert!(!backend.host.unwrap_err().contains("secret"));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn builds_ssh_clients_without_opening_a_connection() {
        for host in [
            "ssh://rocky",
            "ssh://dev@lab.example:2222",
            "ssh://[::1]:22",
        ] {
            let backend = DockerBackend::at(host);
            assert_eq!(backend.host(), Some(host));
            assert_eq!(backend.id().0, format!("docker:{host}"));
            client(host).unwrap();
        }
    }

    #[tokio::test]
    async fn test_connection_rejects_invalid_and_credential_urls() {
        for host in [
            "",
            "ssh://user:secret@rocky",
            "tcp://user:secret@127.0.0.1:2375",
            "ftp://example.com",
        ] {
            let res = test_connection(host).await;
            match res {
                ConnectionTestResult::Err { message, hint } => {
                    assert!(hint.is_none());
                    assert!(!message.contains("secret"));
                }
                other => panic!("expected Err for {host:?}, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn http_standin_test_connection_succeeds_with_version_and_latency() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut socket);
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let path = line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("")
                        .split('?')
                        .next()
                        .unwrap_or("")
                        .to_owned();
                    let mut hdr = String::new();
                    while reader.read_line(&mut hdr).await.unwrap_or(0) > 0 && hdr != "\r\n" {
                        hdr.clear();
                    }
                    let (ctype, body) = if path.ends_with("/_ping") {
                        ("text/plain", "OK".to_owned())
                    } else {
                        (
                            "application/json",
                            r#"{"Version":"27.5.1","ApiVersion":"1.47"}"#.to_owned(),
                        )
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {ctype}\r\nApi-Version: 1.47\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });

        let host = format!("tcp://{addr}");
        let res = test_connection(&host).await;
        server.abort();
        match res {
            ConnectionTestResult::Ok {
                server, version, ..
            } => {
                assert_eq!(server, "Docker Engine");
                assert_eq!(version, "27.5.1");
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn http_standin_test_connection_reports_error_and_hint_on_closed_port() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let res = test_connection(&format!("tcp://{addr}")).await;
        match res {
            ConnectionTestResult::Err { message, hint } => {
                assert!(!message.is_empty());
                assert!(hint.is_some());
            }
            other => panic!("expected Err, got {other:?}"),
        }
    }
}
