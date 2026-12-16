//! Keep the Engine and Compose transports on the same SSH destination.
use bollard::{Docker, errors::Error};

pub(super) fn validate(host: String) -> Result<String, String> {
    if !host.starts_with("ssh://") {
        return Ok(host);
    }
    if !cfg!(unix) {
        return Err("Direct Docker SSH connections require macOS or Linux".into());
    }
    // Bollard uses only the URL authority. A socket path could make the
    // Docker CLI target a different daemon. Never echo credentials in errors.
    const INVALID: &str = "Use ssh://[user@]host[:port] without a password, socket path or query";
    let url = url::Url::parse(&host).map_err(|_| INVALID)?;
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
    Ok(host)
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
    use crate::DockerBackend;
    use dockyard_core::Backend;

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
}
