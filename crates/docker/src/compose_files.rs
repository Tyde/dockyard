//! Read only paths advertised by the selected project's containers. No editor
//! input reaches the SSH command or the Docker archive endpoint.
use super::{compose_paths, compose_ssh};
use bollard::{Docker, query_parameters::DownloadFromContainerOptionsBuilder};
use dockyard_core::{BackendError, ComposeFile, ResourceId, ResourceKind, ResourceSnapshot};
use futures_util::{StreamExt, stream};
use std::{collections::HashMap, io::Read, path::Path, time::Duration};

const LIMIT: usize = 1024 * 1024;
const STACKS: &str = "/app/data/stacks/";

pub(super) struct Request {
    paths: Vec<String>,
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
        let paths = compose_paths::discover(project, inventory)?;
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
        Ok(Self {
            paths,
            host: host.to_owned(),
            dockhand,
        })
    }

    pub async fn read(self, docker: Docker) -> Vec<ComposeFile> {
        let Self {
            paths,
            host,
            dockhand,
        } = self;
        stream::iter(paths)
            .map(|path| {
                let docker = &docker;
                let host = &host;
                let manager = dockhand.as_deref();
                async move {
                    let bytes = if let Some(id) = manager
                        && path.starts_with(STACKS)
                    {
                        match tokio::time::timeout(
                            Duration::from_secs(20),
                            from_dockhand(docker, id, &path),
                        )
                        .await
                        {
                            Ok(result) => result,
                            Err(_) => Err("Dockhand file read timed out".into()),
                        }
                    } else {
                        compose_ssh::read(host, &path, LIMIT).await
                    };
                    let source = bytes.and_then(|b| {
                        String::from_utf8(b).map_err(|_| "Compose file is not UTF-8".into())
                    });
                    ComposeFile { path, source }
                }
            })
            .buffered(3)
            .collect()
            .await
    }
}

async fn from_dockhand(docker: &Docker, id: &str, path: &str) -> Result<Vec<u8>, String> {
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
    unpack(&bytes, path)
}

fn unpack(bytes: &[u8], path: &str) -> Result<Vec<u8>, String> {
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
    let mut source = Vec::new();
    file.read_to_end(&mut source).map_err(|_| INVALID)?;
    if entries.next().is_some() {
        return Err(INVALID.into());
    }
    Ok(source)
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
        assert_eq!(unpack(&data, "/stack/compose.yaml").unwrap(), b"abc");
        assert!(unpack(&data, "/stack/other.yaml").is_err());
        assert!(unpack(&data[..513], "/stack/compose.yaml").is_err());
    }
}
