//! Read-only extraction of installed OS packages from a container for vulnerability scanning.
//!
//! Reads `/etc/os-release` (fallback `/usr/lib/os-release`) and APK/DPKG metadata via Docker's
//! archive stream, or runs a bounded read-only `rpm -qa` exec on running RPM containers.
//! Never extracts or writes files to disk, and never logs file contents.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use bollard::{
    Docker,
    exec::{CreateExecOptions, StartExecOptions, StartExecResults},
};
use dockyard_core::{
    BackendError, ContainerPackageInventory, InstalledPackage, ResourceId, ResourceKind,
    ResourceSnapshot,
};
use futures_util::StreamExt;

use crate::container_files::{read_dir_regular_files, read_regular_file_if_present};

const INSPECT_TIMEOUT: Duration = Duration::from_secs(15);
const RPM_EXEC_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PACKAGES: usize = 4000;
const MAX_RPM_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_STATUS_D_FILES: usize = 512;
const MAX_STATUS_D_BYTES: usize = 4 * 1024 * 1024;

pub(super) struct Request {
    container: String,
    running: bool,
}

impl Request {
    pub fn new(
        target: &ResourceId,
        inventory: &HashMap<ResourceId, ResourceSnapshot>,
    ) -> Result<Self, BackendError> {
        if target.kind != ResourceKind::Container {
            return Err(BackendError::Unsupported(
                "Container package inspection is only available for containers".into(),
            ));
        }
        let snapshot = inventory
            .get(target)
            .ok_or_else(|| BackendError::NotFound(target.clone()))?;
        let running = snapshot
            .detail
            .get("running")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
            && snapshot.detail.get("status").and_then(|v| v.as_str()) == Some("running");
        Ok(Self {
            container: target.key.clone(),
            running,
        })
    }

    pub async fn execute(self, docker: Docker) -> Result<ContainerPackageInventory, BackendError> {
        match tokio::time::timeout(INSPECT_TIMEOUT, inspect(&docker, &self)).await {
            Ok(result) => result,
            Err(_) => Err(BackendError::Failed(
                "Container package inspection timed out".into(),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OsInfo {
    id: Option<String>,
    version_id: Option<String>,
    osv_ecosystem: Option<String>,
    is_rpm_family: bool,
}

async fn inspect(
    docker: &Docker,
    req: &Request,
) -> Result<ContainerPackageInventory, BackendError> {
    let os_bytes = match read_regular_file_if_present(docker, &req.container, "/etc/os-release")
        .await?
    {
        Some(bytes) => Some(bytes),
        None => read_regular_file_if_present(docker, &req.container, "/usr/lib/os-release").await?,
    };
    let os = os_bytes
        .as_deref()
        .map(|b| parse_os_release(&String::from_utf8_lossy(b)))
        .unwrap_or(OsInfo {
            id: None,
            version_id: None,
            osv_ecosystem: None,
            is_rpm_family: false,
        });

    let mut note: Option<String> = None;
    let mut packages: Vec<InstalledPackage> = Vec::new();

    if let Some(apk_bytes) =
        read_regular_file_if_present(docker, &req.container, "/lib/apk/db/installed").await?
    {
        let eco = os.osv_ecosystem.as_deref().unwrap_or("Alpine");
        packages = parse_apk_installed(&String::from_utf8_lossy(&apk_bytes), eco);
    } else if let Some(dpkg_bytes) =
        read_regular_file_if_present(docker, &req.container, "/var/lib/dpkg/status").await?
    {
        let eco = os.osv_ecosystem.as_deref().unwrap_or("Debian");
        packages = parse_dpkg_status(&String::from_utf8_lossy(&dpkg_bytes), eco);
    } else {
        let status_d = read_dir_regular_files(
            docker,
            &req.container,
            "/var/lib/dpkg/status.d",
            MAX_STATUS_D_FILES,
            MAX_STATUS_D_BYTES,
        )
        .await?;
        if !status_d.is_empty() {
            let eco = os.osv_ecosystem.as_deref().unwrap_or("Debian");
            let mut combined = String::new();
            for bytes in status_d {
                combined.push_str(&String::from_utf8_lossy(&bytes));
                if !combined.ends_with("\n\n") {
                    combined.push_str("\n\n");
                }
            }
            packages = parse_dpkg_status(&combined, eco);
        } else if os.is_rpm_family {
            if req.running {
                let eco = os.osv_ecosystem.as_deref().unwrap_or("Red Hat");
                match exec_rpm_query(docker, &req.container).await {
                    Ok(output) => {
                        packages = parse_rpm_output(&output, eco);
                    }
                    Err(msg) => {
                        note = Some(msg);
                    }
                }
            } else {
                note = Some(
                    "RPM package inspection requires a running container with rpm installed."
                        .into(),
                );
            }
        }
    }

    if packages.len() > MAX_PACKAGES {
        packages.truncate(MAX_PACKAGES);
        note = Some(format!(
            "Package list truncated to {MAX_PACKAGES} entries for bounded scanning."
        ));
    }

    Ok(ContainerPackageInventory {
        os_name: os.id,
        os_version: os.version_id,
        packages,
        note,
    })
}

async fn exec_rpm_query(docker: &Docker, container: &str) -> Result<String, String> {
    let created = docker
        .create_exec(
            container,
            CreateExecOptions {
                attach_stdout: Some(true),
                attach_stderr: Some(true),
                tty: Some(false),
                cmd: Some(vec![
                    "rpm",
                    "-qa",
                    "--qf",
                    "%{NAME}\\t%{EVR}\\t%{SOURCERPM}\\n",
                ]),
                ..Default::default()
            },
        )
        .await
        .map_err(|_| "Could not run rpm inside container".to_owned())?;

    let output_fut = async {
        let started = docker
            .start_exec(
                &created.id,
                Some(StartExecOptions {
                    detach: false,
                    ..Default::default()
                }),
            )
            .await
            .map_err(|_| "Could not start rpm query inside container".to_owned())?;
        let mut out = Vec::new();
        if let StartExecResults::Attached { mut output, .. } = started {
            while let Some(item) = output.next().await {
                let chunk = item.map_err(|_| "Failed reading rpm query output".to_owned())?;
                if matches!(chunk, bollard::container::LogOutput::StdOut { .. }) {
                    let bytes = chunk.into_bytes();
                    let remaining = MAX_RPM_OUTPUT_BYTES.saturating_sub(out.len());
                    if remaining == 0 {
                        break;
                    }
                    let take = bytes.len().min(remaining);
                    out.extend_from_slice(&bytes[..take]);
                }
            }
        }
        Ok::<Vec<u8>, String>(out)
    };

    let bytes = tokio::time::timeout(RPM_EXEC_TIMEOUT, output_fut)
        .await
        .map_err(|_| "RPM package query timed out".to_owned())??;
    if let Ok(inspect) = docker.inspect_exec(&created.id).await
        && inspect.exit_code.is_some_and(|code| code != 0)
    {
        return Err("rpm binary unavailable or exited non-zero inside container".into());
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn unquote_os_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn parse_os_release(text: &str) -> OsInfo {
    let mut id: Option<String> = None;
    let mut version_id: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            match k.trim() {
                "ID" => id = Some(unquote_os_value(v).to_ascii_lowercase()),
                "VERSION_ID" => version_id = Some(unquote_os_value(v)),
                _ => {}
            }
        }
    }

    fn major(v: &str) -> &str {
        v.split('.').next().unwrap_or(v).trim()
    }
    fn major_minor(v: &str) -> String {
        let mut parts = v.split('.');
        match (parts.next(), parts.next()) {
            (Some(a), Some(b)) => format!("{a}.{b}"),
            (Some(a), None) => a.to_owned(),
            _ => v.to_owned(),
        }
    }

    let osv_ecosystem = match (id.as_deref(), version_id.as_deref()) {
        (Some("alpine"), Some(v)) => Some(format!("Alpine:v{}", major_minor(v))),
        (Some("alpine"), None) => Some("Alpine".into()),
        (Some("debian"), Some(v)) => Some(format!("Debian:{}", major(v))),
        (Some("debian"), None) => Some("Debian".into()),
        (Some("ubuntu"), Some(v)) => Some(format!("Ubuntu:{}", major_minor(v))),
        (Some("ubuntu"), None) => Some("Ubuntu".into()),
        (Some("wolfi"), _) => Some("Wolfi".into()),
        (Some("chainguard"), _) => Some("Chainguard".into()),
        (Some("rocky"), Some(v)) => Some(format!("Rocky Linux:{}", major(v))),
        (Some("almalinux"), Some(v)) => Some(format!("AlmaLinux:{}", major(v))),
        (Some("rhel"), Some(v)) => Some(format!("Red Hat:{}", major(v))),
        (Some("amzn"), Some(v)) => Some(format!("Amazon Linux:{v}")),
        (Some("centos"), Some(v)) => Some(format!("Red Hat:{}", major(v))),
        _ => None,
    };

    let is_rpm_family = matches!(
        id.as_deref(),
        Some("rocky" | "almalinux" | "rhel" | "amzn" | "centos" | "fedora")
    );

    OsInfo {
        id,
        version_id,
        osv_ecosystem,
        is_rpm_family,
    }
}

fn parse_apk_installed(text: &str, ecosystem: &str) -> Vec<InstalledPackage> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut pkg: Option<&str> = None;
    let mut ver: Option<&str> = None;
    let mut origin: Option<&str> = None;

    let flush = |pkg: &mut Option<&str>,
                 ver: &mut Option<&str>,
                 origin: &mut Option<&str>,
                 out: &mut Vec<InstalledPackage>,
                 seen: &mut HashSet<(String, String)>| {
        if let (Some(p), Some(v)) = (pkg.take(), ver.take()) {
            let name = origin.take().filter(|o| !o.is_empty()).unwrap_or(p);
            let key = (name.to_owned(), v.to_owned());
            if seen.insert(key.clone()) {
                out.push(InstalledPackage {
                    ecosystem: ecosystem.to_owned(),
                    name: key.0,
                    version: key.1,
                });
            }
        } else {
            *pkg = None;
            *ver = None;
            *origin = None;
        }
    };

    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            flush(&mut pkg, &mut ver, &mut origin, &mut out, &mut seen);
            continue;
        }
        if let Some(rest) = line.strip_prefix("P:") {
            pkg = Some(rest.trim());
        } else if let Some(rest) = line.strip_prefix("V:") {
            ver = Some(rest.trim());
        } else if let Some(rest) = line.strip_prefix("o:") {
            origin = Some(rest.trim());
        }
    }
    flush(&mut pkg, &mut ver, &mut origin, &mut out, &mut seen);
    out
}

fn parse_dpkg_status(text: &str, ecosystem: &str) -> Vec<InstalledPackage> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut package: Option<String> = None;
    let mut source: Option<String> = None;
    let mut version: Option<String> = None;
    let mut installed = false;

    let flush = |package: &mut Option<String>,
                 source: &mut Option<String>,
                 version: &mut Option<String>,
                 installed: &mut bool,
                 out: &mut Vec<InstalledPackage>,
                 seen: &mut HashSet<(String, String)>| {
        if *installed && let (Some(pkg), Some(ver)) = (package.take(), version.take()) {
            let name = source.take().unwrap_or(pkg);
            let key = (name, ver);
            if seen.insert(key.clone()) {
                out.push(InstalledPackage {
                    ecosystem: ecosystem.to_owned(),
                    name: key.0,
                    version: key.1,
                });
            }
        }
        *package = None;
        *source = None;
        *version = None;
        *installed = false;
    };

    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            flush(
                &mut package,
                &mut source,
                &mut version,
                &mut installed,
                &mut out,
                &mut seen,
            );
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            let val = value.trim();
            match key.trim() {
                "Package" if !val.is_empty() => package = Some(val.to_owned()),
                "Source" if !val.is_empty() => {
                    let src_name = val.split_whitespace().next().unwrap_or(val);
                    if !src_name.is_empty() {
                        source = Some(src_name.to_owned());
                    }
                }
                "Version" if !val.is_empty() => version = Some(val.to_owned()),
                "Status" => installed = val.contains("install ok installed"),
                _ => {}
            }
        }
    }
    flush(
        &mut package,
        &mut source,
        &mut version,
        &mut installed,
        &mut out,
        &mut seen,
    );
    out
}

fn parse_rpm_output(text: &str, ecosystem: &str) -> Vec<InstalledPackage> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split('\t');
        let Some(name) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(evr) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if name == "gpg-pubkey" {
            continue;
        }
        let key = (name.to_owned(), evr.to_owned());
        if seen.insert(key.clone()) {
            out.push(InstalledPackage {
                ecosystem: ecosystem.to_owned(),
                name: key.0,
                version: key.1,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_os_release_variants() {
        let alpine = parse_os_release("NAME=\"Alpine Linux\"\nID=alpine\nVERSION_ID=3.20.3\n");
        assert_eq!(alpine.osv_ecosystem.as_deref(), Some("Alpine:v3.20"));
        assert!(!alpine.is_rpm_family);

        let debian = parse_os_release("ID=debian\nVERSION_ID=\"12\"\n");
        assert_eq!(debian.osv_ecosystem.as_deref(), Some("Debian:12"));

        let ubuntu = parse_os_release("ID=ubuntu\nVERSION_ID=\"24.04\"\n");
        assert_eq!(ubuntu.osv_ecosystem.as_deref(), Some("Ubuntu:24.04"));

        let rocky = parse_os_release("ID=\"rocky\"\nVERSION_ID=\"9.4\"\n");
        assert_eq!(rocky.osv_ecosystem.as_deref(), Some("Rocky Linux:9"));
        assert!(rocky.is_rpm_family);
    }

    #[test]
    fn parses_apk_installed_prefers_origin_and_dedups() {
        let db = "\
P:libssl3
V:3.3.0-r0
o:openssl

P:libcrypto3
V:3.3.0-r0
o:openssl

P:busybox
V:1.36.1-r26
";
        let pkgs = parse_apk_installed(db, "Alpine:v3.20");
        assert_eq!(pkgs.len(), 2);
        assert_eq!(pkgs[0].name, "openssl");
        assert_eq!(pkgs[0].version, "3.3.0-r0");
        assert_eq!(pkgs[1].name, "busybox");
    }

    #[test]
    fn parses_dpkg_status_filters_installed_and_extracts_source() {
        let status = "\
Package: libssl3
Status: install ok installed
Source: openssl (3.0.11-1~deb12u2)
Version: 3.0.11-1~deb12u2

Package: removed-pkg
Status: deinstall ok config-files
Version: 1.0.0

Package: zlib1g
Status: install ok installed
Version: 1:1.2.13.dfsg-1
";
        let pkgs = parse_dpkg_status(status, "Debian:12");
        assert_eq!(pkgs.len(), 2);
        assert_eq!(pkgs[0].name, "openssl");
        assert_eq!(pkgs[0].version, "3.0.11-1~deb12u2");
        assert_eq!(pkgs[1].name, "zlib1g");
    }

    #[test]
    fn parses_rpm_output_skips_gpg_keys() {
        let rpm = "gpg-pubkey\t12345\t(none)\nopenssl-libs\t1:3.0.7-27.el9\topenssl-3.0.7-27.el9.src.rpm\n";
        let pkgs = parse_rpm_output(rpm, "Rocky Linux:9");
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].name, "openssl-libs");
        assert_eq!(pkgs[0].version, "1:3.0.7-27.el9");
    }

    fn tar_file(entry_name: &str, content: &[u8]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, entry_name, content)
            .unwrap();
        builder.into_inner().unwrap()
    }

    #[tokio::test]
    async fn http_standin_inspects_alpine_packages_and_ignores_404() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let os_tar = tar_file(
            "os-release",
            b"NAME=\"Alpine Linux\"\nID=alpine\nVERSION_ID=3.20.3\n",
        );
        let apk_tar = tar_file(
            "installed",
            b"P:libssl3\nV:3.3.0-r0\no:openssl\n\nP:zlib\nV:1.3.1-r0\n\n",
        );

        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap() == 0 {
                    continue;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let mut header = String::new();
                while reader.read_line(&mut header).await.unwrap() > 0 && header != "\r\n" {
                    header.clear();
                }
                let (status, content_type, body): (&str, &str, Vec<u8>) =
                    if path.contains("os-release") {
                        ("200 OK", "application/x-tar", os_tar.clone())
                    } else if path.contains("apk") {
                        ("200 OK", "application/x-tar", apk_tar.clone())
                    } else {
                        (
                            "404 Not Found",
                            "application/json",
                            br#"{"message":"not found"}"#.to_vec(),
                        )
                    };
                let head = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                socket.write_all(head.as_bytes()).await.unwrap();
                socket.write_all(&body).await.unwrap();
            }
        });

        let docker =
            Docker::connect_with_http(&format!("http://{addr}"), 5, bollard::API_DEFAULT_VERSION)
                .unwrap();

        let bid = dockyard_core::BackendId("docker:local".into());
        let cid = ResourceId::new(&bid, ResourceKind::Container, "c1");
        let mut inventory = HashMap::new();
        inventory.insert(
            cid.clone(),
            ResourceSnapshot {
                id: cid.clone(),
                parent: None,
                name: "db".into(),
                health: dockyard_core::Health::Running,
                labels: Default::default(),
                detail: serde_json::json!({"running": true, "status": "running"}),
            },
        );
        let req = Request::new(&cid, &inventory).unwrap();
        let result = req.execute(docker).await.unwrap();
        assert_eq!(result.os_name.as_deref(), Some("alpine"));
        assert_eq!(result.os_version.as_deref(), Some("3.20.3"));
        assert_eq!(result.packages.len(), 2);
        assert_eq!(result.packages[0].ecosystem, "Alpine:v3.20");
        assert_eq!(result.packages[0].name, "openssl");

        server.abort();
    }
}
