//! Read-only access to files inside a container through Docker's archive endpoint.
//!
//! Archives are parsed incrementally over the response stream so file bodies are never
//! buffered unless they are the requested file (and then at most [`MAX_FILE_BYTES`]).
use std::collections::{BTreeSet, HashMap, HashSet};
use std::pin::Pin;
use std::time::Duration;

use bollard::{
    Docker,
    container::PathStatResponse,
    errors::Error as BollardError,
    exec::{CreateExecOptions, StartExecOptions, StartExecResults},
    models::{ChangeType, ContainerInspectResponse, FilesystemChange},
    query_parameters::{
        ContainerArchiveInfoOptionsBuilder, DownloadFromContainerOptionsBuilder,
        InspectContainerOptions,
    },
};
use dockyard_core::{
    BackendError, ContainerEntry, ContainerEntryKind, ContainerFile, ContainerFilesResponse,
    ContainerListing, ResourceId, ResourceKind, ResourceSnapshot,
};
use futures_util::{Stream, StreamExt, TryStreamExt};

const BLOCK: usize = 512;
const OP_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_ENTRIES: usize = 2000;
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;
const MAX_NAME_BYTES: usize = 255;
const MAX_LINK_BYTES: usize = 4096;
const MAX_METADATA_BYTES: u64 = 64 * 1024;
const MAX_LISTING_STRING_BYTES: usize = 1024 * 1024;
const MAX_EXEC_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
const ARCHIVE_LIST_SOFT_TIMEOUT: Duration = Duration::from_secs(6);
const ARCHIVE_LIST_MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_METADATA_PROBES: usize = 64;
const METADATA_PROBE_CONCURRENCY: usize = 6;
const METADATA_FALLBACK_NOTE: &str = "Partial metadata-only listing (archive exceeded limit) — open a smaller subdirectory for full contents";

// Go io/fs.FileMode type bits serialized by Docker's X-Docker-Container-Path-Stat header.
const GO_MODE_DIR: u32 = 1 << 31;
const GO_MODE_SYMLINK: u32 = 1 << 27;
const GO_MODE_DEVICE: u32 = 1 << 26;
const GO_MODE_NAMED_PIPE: u32 = 1 << 25;
const GO_MODE_SOCKET: u32 = 1 << 24;
const GO_MODE_CHAR_DEVICE: u32 = 1 << 21;
const GO_MODE_IRREGULAR: u32 = 1 << 19;
const GO_MODE_TYPE: u32 = GO_MODE_DIR
    | GO_MODE_SYMLINK
    | GO_MODE_DEVICE
    | GO_MODE_NAMED_PIPE
    | GO_MODE_SOCKET
    | GO_MODE_CHAR_DEVICE
    | GO_MODE_IRREGULAR;

/// Fixed read-only script used for running containers. The requested path is passed as
/// positional argument `$1` and never interpolated into this script.
const LIST_SCRIPT: &str = r#"LC_ALL=C
export LC_ALL
cd "$1" 2>/dev/null || exit 3
count=0
for p in * .[!.]* ..?*; do
  f="./$p"
  [ -e "$f" ] || [ -L "$f" ] || continue
  count=$((count + 1))
  if [ "$count" -gt 2001 ]; then break; fi
  if [ -L "$f" ]; then
    t=l
    size=
    link=$(readlink "$f" 2>/dev/null) || link=
  elif [ -d "$f" ]; then
    t=d
    size=
    link=
  elif [ -f "$f" ]; then
    t=f
    link=
    size=$(stat -c %s "$f" 2>/dev/null) || size=$(wc -c < "$f" 2>/dev/null) || size=
  else
    t=o
    size=
    link=
  fi
  printf '%s\000' "$t" "$size" "$link" "$p"
done
"#;

pub(super) enum Operation {
    List,
    Read,
}

pub(super) struct Request {
    container: String,
    path: String,
    operation: Operation,
    running: bool,
}

impl Request {
    pub fn new(
        target: &ResourceId,
        path: &str,
        operation: Operation,
        inventory: &HashMap<ResourceId, ResourceSnapshot>,
    ) -> Result<Self, BackendError> {
        if target.kind != ResourceKind::Container {
            return Err(BackendError::Unsupported(
                "Container files are only available for containers".into(),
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
            && snapshot
                .detail
                .get("status")
                .and_then(serde_json::Value::as_str)
                .is_none_or(|status| status == "running");
        let path = normalize_path(path).map_err(BackendError::Failed)?;
        Ok(Self {
            container: target.key.clone(),
            path,
            operation,
            running,
        })
    }

    pub async fn execute(self, docker: Docker) -> Result<ContainerFilesResponse, BackendError> {
        match self.operation {
            Operation::List => {
                list_container_directory(&docker, &self.container, &self.path, self.running).await
            }
            Operation::Read => read_file(&docker, &self.container, &self.path).await,
        }
    }
}

/// Validates and canonicalizes an absolute container path.
pub(super) fn normalize_path(path: &str) -> Result<String, String> {
    if path.is_empty() {
        return Err("Container path is empty".into());
    }
    if path.contains('\0') {
        return Err("Container path contains a NUL byte".into());
    }
    if !path.starts_with('/') {
        return Err("Container path must be absolute".into());
    }
    if path.len() > MAX_PATH_BYTES {
        return Err("Container path is too long".into());
    }
    let mut segments = Vec::new();
    for segment in path.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." {
            return Err("Container path may not contain '.' or '..' segments".into());
        }
        if segment.len() > MAX_NAME_BYTES {
            return Err("Container path segment is too long".into());
        }
        segments.push(segment);
    }
    if segments.is_empty() {
        Ok("/".into())
    } else {
        Ok(format!("/{}", segments.join("/")))
    }
}

async fn list_container_directory(
    docker: &Docker,
    container: &str,
    path: &str,
    running: bool,
) -> Result<ContainerFilesResponse, BackendError> {
    let path = normalize_path(path).map_err(BackendError::Failed)?;
    let future = async {
        if running {
            match exec_list_directory(docker, container, &path).await? {
                ExecListOutcome::Listing(listing) => Ok(ContainerFilesResponse::Listing(listing)),
                ExecListOutcome::Fallback => Ok(ContainerFilesResponse::Listing(
                    archive_listing_with_fallback(
                        docker,
                        container,
                        &path,
                        Some(ARCHIVE_LIST_MAX_BYTES),
                        Some(ARCHIVE_LIST_SOFT_TIMEOUT),
                    )
                    .await?,
                )),
            }
        } else {
            Ok(ContainerFilesResponse::Listing(
                archive_listing_with_fallback(
                    docker,
                    container,
                    &path,
                    Some(ARCHIVE_LIST_MAX_BYTES),
                    Some(ARCHIVE_LIST_SOFT_TIMEOUT),
                )
                .await?,
            ))
        }
    };
    match tokio::time::timeout(OP_TIMEOUT, future).await {
        Ok(result) => result,
        Err(_) => Err(BackendError::Failed(format!(
            "Container directory request timed out: {path}"
        ))),
    }
}

async fn archive_listing_with_fallback(
    docker: &Docker,
    container: &str,
    path: &str,
    max_bytes: Option<u64>,
    soft_timeout: Option<Duration>,
) -> Result<ContainerListing, BackendError> {
    let options = DownloadFromContainerOptionsBuilder::default()
        .path(path)
        .build();
    let stream = docker
        .download_from_container(container, Some(options))
        .map_err(|error| transport_message(&error, path));
    match list_archive_bounded(stream, path, max_bytes, soft_timeout)
        .await
        .map_err(BackendError::Failed)?
    {
        ArchiveListOutcome::Complete(listing) => Ok(listing),
        ArchiveListOutcome::Partial {
            listing,
            confirmed_dir,
        } => metadata_fallback_listing(docker, container, path, listing, confirmed_dir).await,
    }
}

fn stat_entry_kind(mode: u32) -> ContainerEntryKind {
    if mode & GO_MODE_DIR != 0 {
        ContainerEntryKind::Directory
    } else if mode & GO_MODE_SYMLINK != 0 {
        ContainerEntryKind::Symlink
    } else if mode & GO_MODE_TYPE == 0 {
        ContainerEntryKind::File
    } else {
        ContainerEntryKind::Other
    }
}

fn immediate_child_under<'a>(dir: &str, target: &'a str) -> Option<&'a str> {
    if target == dir {
        return None;
    }
    let rest = if dir == "/" {
        target.strip_prefix('/')?
    } else {
        target.strip_prefix(dir)?.strip_prefix('/')?
    };
    let child = rest.split('/').next()?;
    if valid_child_name(child) {
        Some(child)
    } else {
        None
    }
}

fn add_candidate_path(out: &mut BTreeSet<String>, dir: &str, raw_path: &str) {
    let Ok(normalized) = normalize_path(raw_path) else {
        return;
    };
    if let Some(child) = immediate_child_under(dir, &normalized) {
        out.insert(child.to_owned());
    }
}

fn extract_inspect_candidates(inspect: &ContainerInspectResponse, dir: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(mounts) = inspect.mounts.as_deref() {
        for mount in mounts {
            if let Some(destination) = mount.destination.as_deref() {
                add_candidate_path(&mut out, dir, destination);
            }
        }
    }
    if let Some(config) = inspect.config.as_ref() {
        if let Some(working_dir) = config.working_dir.as_deref() {
            add_candidate_path(&mut out, dir, working_dir);
        }
        if let Some(volumes) = config.volumes.as_deref() {
            for volume in volumes {
                add_candidate_path(&mut out, dir, volume);
            }
        }
        for args in [config.entrypoint.as_deref(), config.cmd.as_deref()]
            .into_iter()
            .flatten()
        {
            for arg in args {
                if arg.starts_with('/') {
                    add_candidate_path(&mut out, dir, arg);
                }
            }
        }
    }
    out
}

fn is_deleted_or_under_deleted(path: &str, deleted: &HashSet<String>) -> bool {
    if deleted.is_empty() {
        return false;
    }
    if deleted.contains(path) {
        return true;
    }
    let mut current = path;
    while let Some((parent, _)) = current.rsplit_once('/') {
        if parent.is_empty() {
            break;
        }
        if deleted.contains(parent) {
            return true;
        }
        current = parent;
    }
    false
}

fn extract_change_candidates(changes: &[FilesystemChange], dir: &str) -> BTreeSet<String> {
    let deleted: HashSet<String> = changes
        .iter()
        .filter(|change| change.kind == ChangeType::_2)
        .filter_map(|change| normalize_path(&change.path).ok())
        .collect();
    let mut out = BTreeSet::new();
    for change in changes {
        if change.kind == ChangeType::_2 {
            continue;
        }
        let Ok(normalized) = normalize_path(&change.path) else {
            continue;
        };
        if is_deleted_or_under_deleted(&normalized, &deleted) {
            continue;
        }
        if let Some(child) = immediate_child_under(dir, &normalized) {
            out.insert(child.to_owned());
        }
    }
    out
}

fn standard_fhs_candidates(dir: &str) -> &'static [&'static str] {
    match dir {
        "/" => &[
            "app", "bin", "boot", "config", "data", "dev", "etc", "home", "lib", "lib64", "media",
            "mnt", "opt", "proc", "root", "run", "sbin", "srv", "sys", "tmp", "usr", "var",
        ],
        "/usr" => &[
            "bin", "include", "lib", "lib64", "libexec", "local", "sbin", "share", "src",
        ],
        "/var" => &[
            "cache", "lib", "local", "lock", "log", "opt", "run", "spool", "tmp", "www",
        ],
        _ => &[],
    }
}

fn collect_probe_candidates(
    partial: &ContainerListing,
    inspect: Option<&ContainerInspectResponse>,
    changes: Option<&[FilesystemChange]>,
    dir: &str,
) -> Vec<String> {
    let mut seen: HashSet<String> = partial
        .entries
        .iter()
        .map(|entry| entry.name.clone())
        .collect();
    let mut candidates = Vec::new();
    let push_name = |name: &str, seen: &mut HashSet<String>, out: &mut Vec<String>| {
        if out.len() >= MAX_METADATA_PROBES {
            return;
        }
        if valid_child_name(name) && seen.insert(name.to_owned()) {
            out.push(name.to_owned());
        }
    };

    if let Some(inspect) = inspect {
        for name in extract_inspect_candidates(inspect, dir) {
            push_name(&name, &mut seen, &mut candidates);
        }
    }
    if let Some(changes) = changes {
        for name in extract_change_candidates(changes, dir) {
            push_name(&name, &mut seen, &mut candidates);
        }
    }
    for &name in standard_fhs_candidates(dir) {
        push_name(name, &mut seen, &mut candidates);
    }
    candidates
}

async fn stat_container_path(
    docker: &Docker,
    container: &str,
    path: &str,
) -> Result<PathStatResponse, BollardError> {
    let options = ContainerArchiveInfoOptionsBuilder::default()
        .path(path)
        .build();
    docker
        .get_container_archive_info(container, Some(options))
        .await
}

async fn metadata_fallback_listing(
    docker: &Docker,
    container: &str,
    path: &str,
    partial: ContainerListing,
    confirmed_dir: bool,
) -> Result<ContainerListing, BackendError> {
    if !confirmed_dir {
        let stat = stat_container_path(docker, container, path)
            .await
            .map_err(|error| BackendError::Failed(transport_message(&error, path)))?;
        if stat_entry_kind(stat.file_mode) != ContainerEntryKind::Directory {
            return Err(BackendError::Failed(format!(
                "Path is not a directory: {path}"
            )));
        }
    }

    let (inspect_res, changes_res) = tokio::join!(
        docker.inspect_container(container, None::<InspectContainerOptions>),
        docker.container_changes(container)
    );
    let inspect = inspect_res.ok();
    let changes = changes_res.ok().flatten();
    let candidates = collect_probe_candidates(&partial, inspect.as_ref(), changes.as_deref(), path);

    let probed: Vec<(String, Option<PathStatResponse>)> = futures_util::stream::iter(candidates)
        .map(|name| async move {
            let child_path = join_child(path, &name);
            let stat = stat_container_path(docker, container, &child_path)
                .await
                .ok();
            (name, stat)
        })
        .buffer_unordered(METADATA_PROBE_CONCURRENCY)
        .collect()
        .await;

    let mut collector = ChildCollector::new();
    for entry in partial.entries {
        collector.add(
            path,
            &entry.name,
            entry.kind,
            entry.size,
            entry.link_target.as_deref().unwrap_or(""),
        );
    }
    for (name, stat) in probed {
        let Some(stat) = stat else {
            continue;
        };
        let kind = stat_entry_kind(stat.file_mode);
        let size = u64::try_from(stat.size).unwrap_or(0);
        collector.add(path, &name, kind, size, &stat.link_target);
    }
    let mut listing = collector.finish(path);
    listing.truncated = true;
    listing.note = Some(METADATA_FALLBACK_NOTE.to_owned());
    Ok(listing)
}

enum ExecListOutcome {
    Listing(ContainerListing),
    Fallback,
}

async fn exec_list_directory(
    docker: &Docker,
    container: &str,
    path: &str,
) -> Result<ExecListOutcome, BackendError> {
    let cmd = vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        LIST_SCRIPT.to_owned(),
        "sh".to_owned(),
        path.to_owned(),
    ];
    let created = match docker
        .create_exec(
            container,
            CreateExecOptions::<String> {
                attach_stdin: Some(false),
                attach_stdout: Some(true),
                attach_stderr: Some(false),
                tty: Some(false),
                cmd: Some(cmd),
                ..Default::default()
            },
        )
        .await
    {
        Ok(created) => created,
        Err(_) => return Ok(ExecListOutcome::Fallback),
    };
    let output = match docker
        .start_exec(
            &created.id,
            Some(StartExecOptions {
                tty: false,
                ..Default::default()
            }),
        )
        .await
    {
        Ok(StartExecResults::Attached { output, .. }) => output,
        Ok(StartExecResults::Detached) | Err(_) => return Ok(ExecListOutcome::Fallback),
    };
    let mut bytes = Vec::new();
    let mut output = output;
    while let Some(chunk) = output.next().await {
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(_) => return Ok(ExecListOutcome::Fallback),
        };
        let chunk = chunk.into_bytes();
        if bytes.len().saturating_add(chunk.len()) > MAX_EXEC_OUTPUT_BYTES {
            return Err(BackendError::Failed(
                "Container directory listing output exceeded 16 MiB".into(),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    let inspected = match docker.inspect_exec(&created.id).await {
        Ok(inspected) => inspected,
        Err(_) => return Ok(ExecListOutcome::Fallback),
    };
    interpret_exec_result(&bytes, inspected.exit_code, path)
}

fn interpret_exec_result(
    output: &[u8],
    exit_code: Option<i64>,
    path: &str,
) -> Result<ExecListOutcome, BackendError> {
    match exit_code {
        Some(0) => {
            let listing = parse_exec_listing(output, path).map_err(BackendError::Failed)?;
            Ok(ExecListOutcome::Listing(listing))
        }
        Some(3) => Err(BackendError::Failed(format!(
            "Path is not a directory, was not found, or cannot be read: {path}"
        ))),
        Some(125..=127) | None => Ok(ExecListOutcome::Fallback),
        Some(code) => Err(BackendError::Failed(format!(
            "Container directory listing failed with exit code {code}"
        ))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExecRecord {
    name: String,
    kind: ContainerEntryKind,
    size: u64,
    link: String,
}

fn parse_exec_listing(output: &[u8], requested: &str) -> Result<ContainerListing, String> {
    let records = parse_exec_records(output)?;
    let mut collector = ChildCollector::new();
    for record in records {
        collector.add(
            requested,
            &record.name,
            record.kind,
            record.size,
            &record.link,
        );
    }
    Ok(collector.finish(requested))
}

fn parse_exec_records(output: &[u8]) -> Result<Vec<ExecRecord>, String> {
    if output.is_empty() {
        return Ok(Vec::new());
    }
    let Some((&0, body)) = output.split_last() else {
        return Err("Container directory listing has an incomplete record".into());
    };
    let fields: Vec<&[u8]> = body.split(|&byte| byte == 0).collect();
    let (chunks, remainder) = fields.as_chunks::<4>();
    if !remainder.is_empty() {
        return Err("Container directory listing has a malformed record".into());
    }
    let mut records = Vec::with_capacity(chunks.len());
    for fields in chunks {
        let kind = match fields[0] {
            [b'd'] => ContainerEntryKind::Directory,
            [b'l'] => ContainerEntryKind::Symlink,
            [b'f'] => ContainerEntryKind::File,
            [b'o'] => ContainerEntryKind::Other,
            _ => return Err("Container directory listing has an invalid entry type".into()),
        };
        let size = parse_exec_size(fields[1])?;
        let link = String::from_utf8_lossy(fields[2]).into_owned();
        let name = String::from_utf8_lossy(fields[3]).into_owned();
        if !valid_child_name(&name) {
            return Err("Container directory listing has an invalid entry name".into());
        }
        records.push(ExecRecord {
            name,
            kind,
            size,
            link,
        });
    }
    Ok(records)
}

fn parse_exec_size(field: &[u8]) -> Result<u64, String> {
    let trimmed = trim_ascii_whitespace(field);
    if trimmed.is_empty() {
        return Ok(0);
    }
    if !trimmed.iter().all(u8::is_ascii_digit) {
        return Err("Container directory listing has an invalid entry size".into());
    }
    std::str::from_utf8(trimmed)
        .map_err(|_| "Container directory listing has an invalid entry size".to_owned())?
        .parse::<u64>()
        .map_err(|_| "Container directory listing has an invalid entry size".to_owned())
}

fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(start, |index| index + 1);
    &bytes[start..end]
}

async fn read_file(
    docker: &Docker,
    container: &str,
    path: &str,
) -> Result<ContainerFilesResponse, BackendError> {
    let path = normalize_path(path).map_err(BackendError::Failed)?;
    if path == "/" {
        return Err(BackendError::Failed("Path is a directory: /".into()));
    }
    let future = async {
        let options = DownloadFromContainerOptionsBuilder::default()
            .path(&path)
            .build();
        let stream = docker
            .download_from_container(container, Some(options))
            .map_err(|error| transport_message(&error, &path));
        let file = read_archive(stream, &path)
            .await
            .map_err(BackendError::Failed)?;
        Ok(ContainerFilesResponse::File(file))
    };
    match tokio::time::timeout(OP_TIMEOUT, future).await {
        Ok(result) => result,
        Err(_) => Err(BackendError::Failed(format!(
            "Container file request timed out: {path}"
        ))),
    }
}

/// Reads a single regular file from a container archive, returning `Ok(None)` when the path is
/// missing, a symlink, or not a regular file. Never extracts or writes to disk.
pub(super) async fn read_regular_file_if_present(
    docker: &Docker,
    container: &str,
    path: &str,
) -> Result<Option<Vec<u8>>, BackendError> {
    let path = normalize_path(path).map_err(BackendError::Failed)?;
    if path == "/" {
        return Ok(None);
    }
    let future = async {
        let options = DownloadFromContainerOptionsBuilder::default()
            .path(&path)
            .build();
        let stream = docker
            .download_from_container(container, Some(options))
            .map_err(|error| match error {
                BollardError::DockerResponseServerError {
                    status_code: 404, ..
                } => String::new(),
                _ => transport_message(&error, &path),
            });
        match read_archive(stream, &path).await {
            Ok(file) => Ok(Some(file.bytes)),
            Err(err)
                if err.is_empty()
                    || err.starts_with("Path not found")
                    || err.starts_with("Path is a symbolic link")
                    || err.starts_with("Path is a directory") =>
            {
                Ok(None)
            }
            Err(err) => Err(BackendError::Failed(err)),
        }
    };
    match tokio::time::timeout(Duration::from_secs(8), future).await {
        Ok(result) => result,
        Err(_) => Err(BackendError::Failed(format!(
            "Timed out reading {path} from container"
        ))),
    }
}

/// Streams regular files immediately inside `dir_path` (used for Distroless `dpkg/status.d`).
pub(super) async fn read_dir_regular_files(
    docker: &Docker,
    container: &str,
    dir_path: &str,
    max_files: usize,
    max_total_bytes: usize,
) -> Result<Vec<Vec<u8>>, BackendError> {
    let dir_path = normalize_path(dir_path).map_err(BackendError::Failed)?;
    let future = async {
        let options = DownloadFromContainerOptionsBuilder::default()
            .path(&dir_path)
            .build();
        let stream = docker
            .download_from_container(container, Some(options))
            .map_err(|error| match error {
                BollardError::DockerResponseServerError {
                    status_code: 404, ..
                } => String::new(),
                _ => transport_message(&error, &dir_path),
            });
        let mut reader = ArchiveStream::with_limit(stream, Some(ARCHIVE_LIST_MAX_BYTES));
        let mut overrides = PendingOverrides::default();
        let mut out = Vec::new();
        let mut total_bytes = 0usize;
        while out.len() < max_files {
            let header = match next_entry(&mut reader, &mut overrides).await {
                Ok(Some(h)) => h,
                Ok(None) => break,
                Err(ArchiveStreamError::BudgetExceeded) => break,
                Err(ArchiveStreamError::Failed(err)) if err.is_empty() => return Ok(Vec::new()),
                Err(ArchiveStreamError::Failed(err)) => return Err(BackendError::Failed(err)),
            };
            if entry_kind(header.typeflag) == ContainerEntryKind::File
                && header.size <= MAX_FILE_BYTES as u64
            {
                let size = header.size as usize;
                if total_bytes.saturating_add(size) > max_total_bytes {
                    break;
                }
                let bytes = reader
                    .read_required(size)
                    .await
                    .map_err(|e| BackendError::Failed(e.into_string()))?;
                reader
                    .skip_padding(header.size)
                    .await
                    .map_err(|e| BackendError::Failed(e.into_string()))?;
                total_bytes += bytes.len();
                out.push(bytes);
            } else {
                reader
                    .skip(header.size)
                    .await
                    .map_err(|e| BackendError::Failed(e.into_string()))?;
                reader
                    .skip_padding(header.size)
                    .await
                    .map_err(|e| BackendError::Failed(e.into_string()))?;
            }
        }
        Ok(out)
    };
    match tokio::time::timeout(Duration::from_secs(8), future).await {
        Ok(result) => result,
        Err(_) => Ok(Vec::new()),
    }
}

fn transport_message(error: &BollardError, path: &str) -> String {
    match error {
        BollardError::DockerResponseServerError {
            status_code: 404, ..
        } => format!("Path not found in container: {path}"),
        BollardError::DockerResponseServerError { status_code, .. } => {
            format!("Docker could not read {path} from the container (status {status_code})")
        }
        _ => format!("Docker could not read {path} from the container"),
    }
}

enum ArchiveStreamError {
    BudgetExceeded,
    Failed(String),
}

impl ArchiveStreamError {
    fn into_string(self) -> String {
        match self {
            Self::BudgetExceeded => "Container archive exceeded limit".into(),
            Self::Failed(message) => message,
        }
    }
}

struct ArchiveStream<S, B> {
    stream: Pin<Box<S>>,
    current: Option<B>,
    pos: usize,
    bytes_read: u64,
    max_bytes: Option<u64>,
}

impl<S, B> ArchiveStream<S, B>
where
    S: Stream<Item = Result<B, String>>,
    B: AsRef<[u8]>,
{
    fn new(stream: S) -> Self {
        Self::with_limit(stream, None)
    }

    fn with_limit(stream: S, max_bytes: Option<u64>) -> Self {
        Self {
            stream: Box::pin(stream),
            current: None,
            pos: 0,
            bytes_read: 0,
            max_bytes,
        }
    }

    fn check_budget(&self) -> Result<(), ArchiveStreamError> {
        if self.max_bytes.is_some_and(|limit| self.bytes_read > limit) {
            Err(ArchiveStreamError::BudgetExceeded)
        } else {
            Ok(())
        }
    }

    fn record_bytes(&mut self, count: u64) -> Result<(), ArchiveStreamError> {
        self.bytes_read = self.bytes_read.saturating_add(count);
        self.check_budget()
    }

    async fn next_chunk(&mut self) -> Result<Option<B>, ArchiveStreamError> {
        match self.stream.as_mut().next().await {
            Some(Ok(chunk)) => Ok(Some(chunk)),
            Some(Err(error)) => Err(ArchiveStreamError::Failed(error)),
            None => Ok(None),
        }
    }

    async fn ensure_current(&mut self) -> Result<bool, ArchiveStreamError> {
        loop {
            if let Some(chunk) = self.current.as_ref()
                && self.pos < chunk.as_ref().len()
            {
                return Ok(true);
            }
            self.check_budget()?;
            self.current = None;
            self.pos = 0;
            match self.next_chunk().await? {
                Some(chunk) => {
                    if chunk.as_ref().is_empty() {
                        continue;
                    }
                    self.current = Some(chunk);
                    return Ok(true);
                }
                None => return Ok(false),
            }
        }
    }

    /// Reads exactly `n` bytes. Returns `Ok(None)` when the stream ends at a clean boundary
    /// before any byte of the request is available.
    async fn read_exact(&mut self, mut n: usize) -> Result<Option<Vec<u8>>, ArchiveStreamError> {
        let mut out = Vec::with_capacity(n.min(64 * 1024));
        while n > 0 {
            if !self.ensure_current().await? {
                if out.is_empty() {
                    return Ok(None);
                }
                return Err(ArchiveStreamError::Failed(
                    "Container archive ended unexpectedly".into(),
                ));
            }
            let (take, chunk_len) = {
                let chunk = self.current.as_ref().ok_or_else(|| {
                    ArchiveStreamError::Failed("Container archive reader lost its chunk".into())
                })?;
                let bytes = chunk.as_ref();
                let available = bytes.len() - self.pos;
                let take = available.min(n);
                out.extend_from_slice(&bytes[self.pos..self.pos + take]);
                (take, bytes.len())
            };
            self.record_bytes(take as u64)?;
            self.pos += take;
            n -= take;
            if self.pos >= chunk_len {
                self.current = None;
                self.pos = 0;
            }
        }
        Ok(Some(out))
    }

    async fn read_required(&mut self, n: usize) -> Result<Vec<u8>, ArchiveStreamError> {
        match self.read_exact(n).await? {
            Some(bytes) => Ok(bytes),
            None => Err(ArchiveStreamError::Failed(
                "Container archive ended unexpectedly".into(),
            )),
        }
    }

    async fn skip(&mut self, mut n: u64) -> Result<(), ArchiveStreamError> {
        while n > 0 {
            if !self.ensure_current().await? {
                return Err(ArchiveStreamError::Failed(
                    "Container archive ended unexpectedly".into(),
                ));
            }
            let (take, chunk_len) = {
                let chunk = self.current.as_ref().ok_or_else(|| {
                    ArchiveStreamError::Failed("Container archive reader lost its chunk".into())
                })?;
                let bytes = chunk.as_ref();
                let available = (bytes.len() - self.pos) as u64;
                let take = available.min(n);
                (take, bytes.len() as u64)
            };
            self.record_bytes(take)?;
            self.pos += take as usize;
            n -= take;
            if self.pos as u64 >= chunk_len {
                self.current = None;
                self.pos = 0;
            }
        }
        Ok(())
    }

    async fn skip_padding(&mut self, size: u64) -> Result<(), ArchiveStreamError> {
        let pad = (BLOCK as u64 - (size % BLOCK as u64)) % BLOCK as u64;
        self.skip(pad).await
    }
}

struct EntryHeader {
    typeflag: u8,
    name: String,
    link_name: String,
    size: u64,
}

#[derive(Default)]
struct PendingOverrides {
    path: Option<String>,
    link: Option<String>,
    size: Option<u64>,
    skip: bool,
}

async fn next_entry<S, B>(
    reader: &mut ArchiveStream<S, B>,
    overrides: &mut PendingOverrides,
) -> Result<Option<EntryHeader>, ArchiveStreamError>
where
    S: Stream<Item = Result<B, String>>,
    B: AsRef<[u8]>,
{
    loop {
        let Some(block) = reader.read_exact(BLOCK).await? else {
            return Ok(None);
        };
        let block: [u8; BLOCK] = block.try_into().map_err(|_| {
            ArchiveStreamError::Failed("Container archive has a truncated header".into())
        })?;
        if block.iter().all(|&byte| byte == 0) {
            return Ok(None);
        }
        let header = parse_header(&block).map_err(ArchiveStreamError::Failed)?;
        match header.typeflag {
            b'x' => {
                if header.size > MAX_METADATA_BYTES {
                    reader.skip(header.size).await?;
                    reader.skip_padding(header.size).await?;
                    overrides.skip = true;
                } else {
                    let payload = read_metadata(reader, header.size).await?;
                    parse_pax_records(&payload, overrides).map_err(ArchiveStreamError::Failed)?;
                    reader.skip_padding(header.size).await?;
                }
            }
            b'g' => {
                reader.skip(header.size).await?;
                reader.skip_padding(header.size).await?;
            }
            b'L' => {
                if header.size > MAX_PATH_BYTES as u64 + 1 {
                    reader.skip(header.size).await?;
                    reader.skip_padding(header.size).await?;
                    overrides.skip = true;
                } else {
                    let payload = read_metadata(reader, header.size).await?;
                    let name = c_string_lossy(&payload);
                    if name.len() > MAX_PATH_BYTES {
                        overrides.skip = true;
                    } else {
                        overrides.path = Some(name);
                    }
                    reader.skip_padding(header.size).await?;
                }
            }
            b'K' => {
                if header.size > MAX_LINK_BYTES as u64 + 1 {
                    reader.skip(header.size).await?;
                    reader.skip_padding(header.size).await?;
                    overrides.skip = true;
                } else {
                    let payload = read_metadata(reader, header.size).await?;
                    let link = c_string_lossy(&payload);
                    if link.len() > MAX_LINK_BYTES {
                        overrides.skip = true;
                    } else {
                        overrides.link = Some(link);
                    }
                    reader.skip_padding(header.size).await?;
                }
            }
            _ => {
                let skip = std::mem::take(&mut overrides.skip);
                let path_override = overrides.path.take();
                let link_override = overrides.link.take();
                let size = overrides.size.take().unwrap_or(header.size);
                let (name, link_name) = if skip {
                    (String::new(), String::new())
                } else {
                    let name = path_override.unwrap_or(header.name);
                    let link_name = link_override.unwrap_or(header.link_name);
                    if name.len() > MAX_PATH_BYTES || link_name.len() > MAX_LINK_BYTES {
                        (String::new(), String::new())
                    } else {
                        (name, link_name)
                    }
                };
                return Ok(Some(EntryHeader {
                    typeflag: header.typeflag,
                    name,
                    link_name,
                    size,
                }));
            }
        }
    }
}

async fn read_metadata<S, B>(
    reader: &mut ArchiveStream<S, B>,
    size: u64,
) -> Result<Vec<u8>, ArchiveStreamError>
where
    S: Stream<Item = Result<B, String>>,
    B: AsRef<[u8]>,
{
    if size > MAX_METADATA_BYTES {
        return Err(ArchiveStreamError::Failed(
            "Container archive metadata is too large".into(),
        ));
    }
    reader.read_required(size as usize).await
}

fn parse_header(block: &[u8; BLOCK]) -> Result<EntryHeader, String> {
    let stored_checksum = parse_tar_number(&block[148..156])?;
    let computed_checksum: u64 = block
        .iter()
        .enumerate()
        .map(|(index, &byte)| {
            if (148..156).contains(&index) {
                32
            } else {
                u64::from(byte)
            }
        })
        .sum();
    if stored_checksum != computed_checksum {
        return Err("Container archive has an invalid header checksum".into());
    }

    let typeflag = block[156];
    let size = parse_tar_number(&block[124..136])?;
    let mut name = c_string_lossy(&block[0..100]);
    if &block[257..263] == b"ustar\0" {
        let prefix = c_string_lossy(&block[345..500]);
        if !prefix.is_empty() {
            name = if name.is_empty() {
                prefix
            } else {
                format!("{prefix}/{name}")
            };
        }
    }
    let link_name = c_string_lossy(&block[157..257]);
    Ok(EntryHeader {
        typeflag,
        name,
        link_name,
        size,
    })
}

fn parse_tar_number(field: &[u8]) -> Result<u64, String> {
    let Some(&first) = field.first() else {
        return Ok(0);
    };
    if first & 0x80 != 0 {
        if first & 0x40 != 0 {
            return Err("Container archive has a negative numeric field".into());
        }
        let mut value = u64::from(first & 0x3f);
        for &byte in &field[1..] {
            value = value
                .checked_mul(256)
                .and_then(|value| value.checked_add(u64::from(byte)))
                .ok_or_else(|| "Container archive numeric field overflows".to_owned())?;
        }
        return Ok(value);
    }

    let mut value = 0u64;
    let mut saw_digit = false;
    for &byte in field {
        if byte == 0 || byte == b' ' {
            if saw_digit {
                break;
            }
            continue;
        }
        if !(b'0'..=b'7').contains(&byte) {
            return Err("Container archive has an invalid numeric field".into());
        }
        saw_digit = true;
        value = value
            .checked_mul(8)
            .and_then(|value| value.checked_add(u64::from(byte - b'0')))
            .ok_or_else(|| "Container archive numeric field overflows".to_owned())?;
    }
    Ok(value)
}

fn parse_pax_records(payload: &[u8], overrides: &mut PendingOverrides) -> Result<(), String> {
    let mut rest = payload;
    while !rest.is_empty() {
        if rest.iter().all(|&byte| byte == 0) {
            break;
        }
        let space = rest
            .iter()
            .position(|&byte| byte == b' ')
            .ok_or_else(|| "Container archive has a malformed PAX record".to_owned())?;
        let length_text = std::str::from_utf8(&rest[..space])
            .map_err(|_| "Container archive has a malformed PAX record".to_owned())?;
        let length: usize = length_text
            .parse()
            .map_err(|_| "Container archive has a malformed PAX record".to_owned())?;
        if length <= space + 1 || length > rest.len() {
            return Err("Container archive has a malformed PAX record".into());
        }
        let record = &rest[space + 1..length];
        let record = record
            .strip_suffix(b"\n")
            .ok_or_else(|| "Container archive has a malformed PAX record".to_owned())?;
        let equals = record
            .iter()
            .position(|&byte| byte == b'=')
            .ok_or_else(|| "Container archive has a malformed PAX record".to_owned())?;
        let key = &record[..equals];
        let value = &record[equals + 1..];
        if value.contains(&0) {
            return Err("Container archive has a malformed PAX record".into());
        }
        match key {
            b"size" => overrides.size = Some(parse_pax_size(value)?),
            b"path" => {
                if value.len() > MAX_PATH_BYTES {
                    overrides.skip = true;
                } else {
                    overrides.path = Some(String::from_utf8_lossy(value).into_owned());
                }
            }
            b"linkpath" => {
                if value.len() > MAX_LINK_BYTES {
                    overrides.skip = true;
                } else {
                    overrides.link = Some(String::from_utf8_lossy(value).into_owned());
                }
            }
            _ => {}
        }
        rest = &rest[length..];
    }
    Ok(())
}

fn parse_pax_size(value: &[u8]) -> Result<u64, String> {
    if value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
        return Err("Container archive has an invalid PAX size".into());
    }
    std::str::from_utf8(value)
        .map_err(|_| "Container archive has an invalid PAX size".to_owned())?
        .parse::<u64>()
        .map_err(|_| "Container archive has an invalid PAX size".to_owned())
}

fn c_string_lossy(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn entry_kind(typeflag: u8) -> ContainerEntryKind {
    match typeflag {
        b'5' => ContainerEntryKind::Directory,
        0 | b'0' => ContainerEntryKind::File,
        b'2' => ContainerEntryKind::Symlink,
        _ => ContainerEntryKind::Other,
    }
}

fn archive_segments(path: &str) -> Option<Vec<String>> {
    if path.is_empty() || path.contains('\0') {
        return None;
    }
    let mut segments = Vec::new();
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return None;
        }
        segments.push(segment.to_owned());
    }
    Some(segments)
}

fn requested_segments(requested: &str) -> Vec<String> {
    if requested == "/" {
        return Vec::new();
    }
    requested
        .trim_start_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
        .collect()
}

fn valid_child_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\0')
}

struct ChildCollector {
    entries: Vec<ContainerEntry>,
    seen: HashSet<String>,
    string_bytes: usize,
    truncated: bool,
}

impl ChildCollector {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            seen: HashSet::new(),
            string_bytes: 0,
            truncated: false,
        }
    }

    /// Adds a child once; duplicate names keep the first entry. New children beyond the
    /// entry or string-byte budget set `truncated` instead of allocating more metadata.
    fn add(
        &mut self,
        requested: &str,
        name: &str,
        kind: ContainerEntryKind,
        header_size: u64,
        link_name: &str,
    ) {
        if !valid_child_name(name) || self.seen.contains(name) {
            return;
        }
        let link_target = if kind == ContainerEntryKind::Symlink {
            if link_name.len() > MAX_LINK_BYTES {
                return;
            }
            Some(link_name.to_owned())
        } else {
            None
        };
        let path = join_child(requested, name);
        let string_bytes = name.len() + path.len() + link_target.as_ref().map_or(0, String::len);
        if self.entries.len() >= MAX_ENTRIES
            || self.string_bytes.saturating_add(string_bytes) > MAX_LISTING_STRING_BYTES
        {
            self.truncated = true;
            return;
        }
        self.seen.insert(name.to_owned());
        self.string_bytes += string_bytes;
        self.entries.push(ContainerEntry {
            name: name.to_owned(),
            path,
            kind,
            size: if kind == ContainerEntryKind::File {
                header_size
            } else {
                0
            },
            link_target,
        });
    }

    fn finish(mut self, requested: &str) -> ContainerListing {
        self.entries.sort_by(|a, b| {
            let a_not_dir = a.kind != ContainerEntryKind::Directory;
            let b_not_dir = b.kind != ContainerEntryKind::Directory;
            a_not_dir.cmp(&b_not_dir).then_with(|| a.name.cmp(&b.name))
        });
        ContainerListing {
            path: requested.to_owned(),
            entries: self.entries,
            truncated: self.truncated,
            note: None,
        }
    }
}

fn join_child(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else {
        format!("{dir}/{name}")
    }
}

fn is_requested_file(entry: &[String], requested: &[String]) -> bool {
    !entry.is_empty()
        && entry.len() <= requested.len()
        && requested[requested.len() - entry.len()..] == *entry
}

enum ArchiveListOutcome {
    Complete(ContainerListing),
    Partial {
        listing: ContainerListing,
        confirmed_dir: bool,
    },
}

struct ArchiveListState<'a> {
    requested: &'a str,
    is_root: bool,
    root: Vec<String>,
    basename: Option<String>,
    has_base_variant: bool,
    relative: ChildCollector,
    full: ChildCollector,
    base: Option<ChildCollector>,
    saw_relative_marker: bool,
    saw_unprefixed: bool,
    saw_full: bool,
    saw_base: bool,
    full_root_not_dir: bool,
    base_root_not_dir: bool,
}

impl<'a> ArchiveListState<'a> {
    fn new(requested: &'a str) -> Self {
        let is_root = requested == "/";
        let root = requested_segments(requested);
        let basename = root.last().cloned();
        let has_base_variant = !is_root && root.len() > 1;
        Self {
            requested,
            is_root,
            root,
            basename,
            has_base_variant,
            relative: ChildCollector::new(),
            full: ChildCollector::new(),
            base: has_base_variant.then(ChildCollector::new),
            saw_relative_marker: false,
            saw_unprefixed: false,
            saw_full: false,
            saw_base: false,
            full_root_not_dir: false,
            base_root_not_dir: false,
        }
    }

    fn process_header(&mut self, header: &EntryHeader) {
        let kind = entry_kind(header.typeflag);
        if header.name == "." || header.name.starts_with("./") {
            self.saw_relative_marker = true;
        }
        let Some(segments) = archive_segments(&header.name) else {
            return;
        };
        if self.is_root {
            if segments.len() == 1 {
                self.relative.add(
                    self.requested,
                    &segments[0],
                    kind,
                    header.size,
                    &header.link_name,
                );
            }
            return;
        }
        if segments.is_empty() {
            return;
        }
        let starts_full = segments.len() >= self.root.len()
            && segments
                .iter()
                .zip(&self.root)
                .all(|(segment, root_segment)| segment == root_segment);
        let starts_base = self.has_base_variant
            && self
                .basename
                .as_deref()
                .is_some_and(|base| segments.first().is_some_and(|segment| segment == base));
        if !starts_full && !starts_base {
            self.saw_unprefixed = true;
        }
        if segments.len() == 1 {
            self.relative.add(
                self.requested,
                &segments[0],
                kind,
                header.size,
                &header.link_name,
            );
        }
        if starts_full {
            self.saw_full = true;
            if segments.len() == self.root.len() {
                if kind != ContainerEntryKind::Directory {
                    self.full_root_not_dir = true;
                }
            } else if segments.len() == self.root.len() + 1 {
                self.full.add(
                    self.requested,
                    &segments[self.root.len()],
                    kind,
                    header.size,
                    &header.link_name,
                );
            }
        } else if starts_base {
            self.saw_base = true;
            if segments.len() == 1 {
                if kind != ContainerEntryKind::Directory {
                    self.base_root_not_dir = true;
                }
            } else if segments.len() == 2
                && let Some(collector) = self.base.as_mut()
            {
                collector.add(
                    self.requested,
                    &segments[1],
                    kind,
                    header.size,
                    &header.link_name,
                );
            }
        }
    }

    fn finish(self) -> Result<(ContainerListing, bool), String> {
        let (listing, root_not_dir) =
            if self.is_root || self.saw_relative_marker || self.saw_unprefixed {
                (self.relative.finish(self.requested), false)
            } else if self.saw_full {
                (self.full.finish(self.requested), self.full_root_not_dir)
            } else if self.has_base_variant && self.saw_base {
                (
                    self.base
                        .unwrap_or_else(ChildCollector::new)
                        .finish(self.requested),
                    self.base_root_not_dir,
                )
            } else {
                (self.relative.finish(self.requested), false)
            };
        if root_not_dir {
            return Err(format!("Path is not a directory: {}", self.requested));
        }
        let confirmed_dir = self.is_root
            || (self.saw_full && !self.full_root_not_dir)
            || (self.has_base_variant && self.saw_base && !self.base_root_not_dir)
            || !listing.entries.is_empty();
        Ok((listing, confirmed_dir))
    }
}

async fn parse_archive_entries<S, B>(
    reader: &mut ArchiveStream<S, B>,
    state: &mut ArchiveListState<'_>,
) -> Result<(), ArchiveStreamError>
where
    S: Stream<Item = Result<B, String>>,
    B: AsRef<[u8]>,
{
    let mut overrides = PendingOverrides::default();
    while let Some(header) = next_entry(reader, &mut overrides).await? {
        state.process_header(&header);
        if state.is_root && state.relative.truncated {
            break;
        }
        reader.skip(header.size).await?;
        reader.skip_padding(header.size).await?;
    }
    Ok(())
}

async fn list_archive_bounded<S, B>(
    stream: S,
    requested: &str,
    max_bytes: Option<u64>,
    soft_timeout: Option<Duration>,
) -> Result<ArchiveListOutcome, String>
where
    S: Stream<Item = Result<B, String>>,
    B: AsRef<[u8]>,
{
    let mut reader = ArchiveStream::with_limit(stream, max_bytes);
    let mut state = ArchiveListState::new(requested);
    let outcome = match soft_timeout {
        Some(limit) => {
            match tokio::time::timeout(limit, parse_archive_entries(&mut reader, &mut state)).await
            {
                Ok(result) => result,
                Err(_) => Err(ArchiveStreamError::BudgetExceeded),
            }
        }
        None => parse_archive_entries(&mut reader, &mut state).await,
    };
    match outcome {
        Ok(()) => {
            let (listing, _) = state.finish()?;
            Ok(ArchiveListOutcome::Complete(listing))
        }
        Err(ArchiveStreamError::Failed(message)) => Err(message),
        Err(ArchiveStreamError::BudgetExceeded) => {
            let (mut listing, confirmed_dir) = state.finish()?;
            listing.truncated = true;
            Ok(ArchiveListOutcome::Partial {
                listing,
                confirmed_dir,
            })
        }
    }
}

#[cfg(test)]
async fn list_archive<S, B>(stream: S, requested: &str) -> Result<ContainerListing, String>
where
    S: Stream<Item = Result<B, String>>,
    B: AsRef<[u8]>,
{
    match list_archive_bounded(stream, requested, None, None).await? {
        ArchiveListOutcome::Complete(listing) => Ok(listing),
        ArchiveListOutcome::Partial { listing, .. } => Ok(listing),
    }
}

async fn read_archive<S, B>(stream: S, requested: &str) -> Result<ContainerFile, String>
where
    S: Stream<Item = Result<B, String>>,
    B: AsRef<[u8]>,
{
    if requested == "/" {
        return Err("Path is a directory: /".into());
    }
    let root = requested_segments(requested);
    let mut reader = ArchiveStream::new(stream);
    let mut overrides = PendingOverrides::default();

    while let Some(header) = next_entry(&mut reader, &mut overrides)
        .await
        .map_err(ArchiveStreamError::into_string)?
    {
        let matches = archive_segments(&header.name)
            .is_some_and(|segments| is_requested_file(&segments, &root));
        if !matches {
            reader
                .skip(header.size)
                .await
                .map_err(ArchiveStreamError::into_string)?;
            reader
                .skip_padding(header.size)
                .await
                .map_err(ArchiveStreamError::into_string)?;
            continue;
        }
        match entry_kind(header.typeflag) {
            ContainerEntryKind::File => {
                let size = header.size;
                let truncated = size > MAX_FILE_BYTES as u64;
                let take = if truncated {
                    MAX_FILE_BYTES
                } else {
                    size as usize
                };
                let bytes = reader
                    .read_required(take)
                    .await
                    .map_err(ArchiveStreamError::into_string)?;
                return Ok(ContainerFile {
                    path: requested.to_owned(),
                    size,
                    bytes,
                    truncated,
                });
            }
            ContainerEntryKind::Directory => {
                return Err(format!("Path is a directory: {requested}"));
            }
            ContainerEntryKind::Symlink => {
                return Err(format!(
                    "Path is a symbolic link, not a regular file: {requested}"
                ));
            }
            ContainerEntryKind::Other => {
                return Err(format!("Path is not a regular file: {requested}"));
            }
        }
    }
    Err(format!("Path not found in container: {requested}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    fn chunks(bytes: &[u8]) -> Vec<Result<Vec<u8>, String>> {
        bytes.chunks(37).map(|chunk| Ok(chunk.to_vec())).collect()
    }

    async fn list_bytes(bytes: &[u8], path: &str) -> Result<ContainerListing, String> {
        list_archive(stream::iter(chunks(bytes)), path).await
    }

    async fn read_bytes(bytes: &[u8], path: &str) -> Result<ContainerFile, String> {
        read_archive(stream::iter(chunks(bytes)), path).await
    }

    fn append_file(builder: &mut tar::Builder<Vec<u8>>, path: &str, data: &[u8]) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        builder.append_data(&mut header, path, data).unwrap();
    }

    fn append_dir(builder: &mut tar::Builder<Vec<u8>>, path: &str) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_size(0);
        header.set_mode(0o755);
        builder.append_data(&mut header, path, &[][..]).unwrap();
    }

    fn append_symlink(builder: &mut tar::Builder<Vec<u8>>, path: &str, target: &str) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        builder.append_link(&mut header, path, target).unwrap();
    }

    fn append_other(builder: &mut tar::Builder<Vec<u8>>, path: &str, entry_type: tar::EntryType) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(entry_type);
        header.set_size(0);
        builder.append_data(&mut header, path, &[][..]).unwrap();
    }

    fn finish(builder: tar::Builder<Vec<u8>>) -> Vec<u8> {
        builder.into_inner().unwrap()
    }

    fn raw_tar_header(name: &str, typeflag: u8, size: u64) -> [u8; BLOCK] {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::new(typeflag));
        header.set_size(size);
        header.set_mode(0o644);
        let bytes = header.as_mut_bytes();
        bytes[0..100].fill(0);
        let name = name.as_bytes();
        assert!(name.len() <= 100);
        bytes[..name.len()].copy_from_slice(name);
        header.set_cksum();
        *header.as_bytes()
    }

    fn raw_tar_entry(name: &str, typeflag: u8, data: &[u8]) -> Vec<u8> {
        let mut archive = Vec::new();
        archive.extend_from_slice(&raw_tar_header(name, typeflag, data.len() as u64));
        archive.extend_from_slice(data);
        let pad = (BLOCK - data.len() % BLOCK) % BLOCK;
        archive.extend(std::iter::repeat_n(0u8, pad));
        archive
    }

    fn pax_record(key: &str, value: &str) -> String {
        let rest = format!(" {key}={value}\n");
        let mut length = rest.len() + 1;
        loop {
            let record = format!("{length}{rest}");
            if record.len() == length {
                return record;
            }
            length = record.len();
        }
    }

    fn append_pax(builder: &mut tar::Builder<Vec<u8>>, path: &str, payload: &str) {
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::XHeader);
        header.set_size(payload.len() as u64);
        header.set_mode(0o644);
        builder
            .append_data(&mut header, path, payload.as_bytes())
            .unwrap();
    }

    fn append_exec_record(output: &mut Vec<u8>, kind: &str, size: &str, link: &str, name: &str) {
        for field in [kind, size, link, name] {
            output.extend_from_slice(field.as_bytes());
            output.push(0);
        }
    }

    fn exec_log_frame(stream: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![stream, 0, 0, 0];
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    fn sample_archive() -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        append_dir(&mut builder, "app/");
        append_file(&mut builder, "app/README.md", b"hello");
        append_dir(&mut builder, "app/src/");
        append_file(&mut builder, "app/src/main.js", b"console.log(1);");
        append_symlink(&mut builder, "app/current", "/app");
        append_other(&mut builder, "app/pipe", tar::EntryType::Fifo);
        append_dir(&mut builder, "etc/");
        append_file(&mut builder, "etc/hostname", b"container\n");
        append_dir(&mut builder, "var/");
        append_dir(&mut builder, "var/log/");
        append_file(&mut builder, "var/log/app.log", b"log line\n");
        finish(builder)
    }

    #[test]
    fn normalizes_valid_paths_and_rejects_unsafe_paths() {
        assert_eq!(normalize_path("/").unwrap(), "/");
        assert_eq!(normalize_path("///").unwrap(), "/");
        assert_eq!(normalize_path("/app//src/").unwrap(), "/app/src");
        assert_eq!(normalize_path("///app//").unwrap(), "/app");

        for bad in [
            "",
            "app",
            "./app",
            "/app/../etc",
            "/app/./x",
            "/..",
            "/.",
            "/app/\0x",
            "/a//../b",
        ] {
            assert!(normalize_path(bad).is_err(), "expected rejection: {bad:?}");
        }
        assert!(normalize_path(&format!("/{}", "a".repeat(MAX_PATH_BYTES))).is_err());
        assert!(normalize_path(&format!("/{}", "a".repeat(MAX_NAME_BYTES + 1))).is_err());
        assert!(normalize_path(&format!("/{}", "a".repeat(MAX_NAME_BYTES))).is_ok());
    }

    #[test]
    fn request_validates_target_kind_existence_and_path() {
        let backend = dockyard_core::BackendId("docker:local".into());
        let container = ResourceId::new(&backend, ResourceKind::Container, "c1");
        let service = ResourceId::new(&backend, ResourceKind::ComposeService, "p/s");
        let missing = ResourceId::new(&backend, ResourceKind::Container, "missing");
        let snapshot = |id: ResourceId| ResourceSnapshot {
            id,
            parent: None,
            name: "x".into(),
            health: dockyard_core::Health::Running,
            labels: Default::default(),
            detail: serde_json::Value::Null,
        };
        let inventory = HashMap::from([
            (container.clone(), snapshot(container.clone())),
            (service.clone(), snapshot(service.clone())),
        ]);

        assert!(matches!(
            Request::new(&service, "/", Operation::List, &inventory),
            Err(BackendError::Unsupported(_))
        ));
        assert_eq!(
            Request::new(&missing, "/", Operation::List, &inventory)
                .err()
                .unwrap(),
            BackendError::NotFound(missing)
        );
        assert!(matches!(
            Request::new(&container, "../etc", Operation::Read, &inventory),
            Err(BackendError::Failed(_))
        ));
        let request = Request::new(&container, "/app//", Operation::List, &inventory).unwrap();
        assert!(!request.running);

        let running_target = ResourceId::new(&backend, ResourceKind::Container, "running");
        let mut running_snapshot = snapshot(running_target.clone());
        running_snapshot.detail = serde_json::json!({"running": true});
        let running_inventory = HashMap::from([(running_target.clone(), running_snapshot)]);
        let request =
            Request::new(&running_target, "/", Operation::List, &running_inventory).unwrap();
        assert!(request.running);
    }

    #[tokio::test]
    async fn lists_root_immediate_children_only() {
        let archive = sample_archive();
        let listing = list_bytes(&archive, "/").await.unwrap();
        assert_eq!(listing.path, "/");
        assert!(!listing.truncated);
        let entries: Vec<_> = listing
            .entries
            .iter()
            .map(|entry| (entry.name.as_str(), entry.kind, entry.path.as_str()))
            .collect();
        assert_eq!(
            entries,
            vec![
                ("app", ContainerEntryKind::Directory, "/app"),
                ("etc", ContainerEntryKind::Directory, "/etc"),
                ("var", ContainerEntryKind::Directory, "/var"),
            ]
        );
    }

    #[tokio::test]
    async fn lists_directory_with_prefix_paths_sorted_and_kinds() {
        let mut builder = tar::Builder::new(Vec::new());
        append_dir(&mut builder, "app/");
        append_file(&mut builder, "app/zeta.txt", b"zeta");
        append_dir(&mut builder, "app/bdir/");
        append_file(&mut builder, "app/Alpha.txt", b"alpha");
        append_dir(&mut builder, "app/adir/");
        append_symlink(&mut builder, "app/link", "/target");
        append_other(&mut builder, "app/pipe", tar::EntryType::Fifo);
        append_file(&mut builder, "app/adir/nested.txt", b"nested");
        let listing = list_bytes(&finish(builder), "/app").await.unwrap();
        assert_eq!(listing.path, "/app");
        let summary: Vec<_> = listing
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.name.as_str(),
                    entry.kind,
                    entry.path.as_str(),
                    entry.size,
                    entry.link_target.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("adir", ContainerEntryKind::Directory, "/app/adir", 0, None),
                ("bdir", ContainerEntryKind::Directory, "/app/bdir", 0, None),
                (
                    "Alpha.txt",
                    ContainerEntryKind::File,
                    "/app/Alpha.txt",
                    5,
                    None
                ),
                (
                    "link",
                    ContainerEntryKind::Symlink,
                    "/app/link",
                    0,
                    Some("/target")
                ),
                ("pipe", ContainerEntryKind::Other, "/app/pipe", 0, None),
                (
                    "zeta.txt",
                    ContainerEntryKind::File,
                    "/app/zeta.txt",
                    4,
                    None
                ),
            ]
        );
    }

    #[tokio::test]
    async fn lists_relative_root_and_basename_prefixed_archives() {
        let mut relative = tar::Builder::new(Vec::new());
        append_file(&mut relative, "foo.txt", b"foo");
        append_dir(&mut relative, "sub/");
        append_file(&mut relative, "sub/bar.txt", b"bar");
        let listing = list_bytes(&finish(relative), "/app").await.unwrap();
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|entry| (entry.name.as_str(), entry.kind))
                .collect::<Vec<_>>(),
            vec![
                ("sub", ContainerEntryKind::Directory),
                ("foo.txt", ContainerEntryKind::File),
            ]
        );

        let mut basename = tar::Builder::new(Vec::new());
        append_dir(&mut basename, "src/");
        append_file(&mut basename, "src/main.js", b"main");
        append_dir(&mut basename, "src/deep/");
        let listing = list_bytes(&finish(basename), "/app/src").await.unwrap();
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["deep", "main.js"]
        );

        // Full-path headers also work for arbitrary depth.
        let mut full = tar::Builder::new(Vec::new());
        append_dir(&mut full, "app/src/");
        append_dir(&mut full, "app/src/nested/");
        append_file(&mut full, "app/src/nested/file.txt", b"n");
        append_file(&mut full, "app/src/top.txt", b"t");
        let listing = list_bytes(&finish(full), "/app/src").await.unwrap();
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["nested", "top.txt"]
        );
    }

    #[tokio::test]
    async fn listing_uses_canonical_requested_path() {
        let archive = sample_archive();
        let canonical = normalize_path("/app//").unwrap();
        assert_eq!(canonical, "/app");
        let listing = list_bytes(&archive, &canonical).await.unwrap();
        assert_eq!(listing.path, "/app");
    }

    #[tokio::test]
    async fn listing_rejects_non_directory_and_skips_unsafe_entries() {
        let mut builder = tar::Builder::new(Vec::new());
        append_file(&mut builder, "README.md", b"x");
        let err = list_bytes(&finish(builder), "/app/README.md")
            .await
            .unwrap_err();
        assert!(err.contains("not a directory"));

        // Handcrafted archive entries with traversal components are ignored.
        let mut archive = raw_tar_entry("app/../evil", b'0', b"bad");
        archive.extend(raw_tar_entry("app/good.txt", b'0', b"ok"));
        archive.extend(raw_tar_entry("app/nested/ignored.txt", b'0', b"ignored"));
        archive.extend_from_slice(&[0u8; 1024]);
        let listing = list_bytes(&archive, "/app").await.unwrap();
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["good.txt"]
        );
    }

    #[tokio::test]
    async fn long_names_links_pax_and_ustar_prefixes_are_supported() {
        // GNU long path via L header.
        let long_name = format!("app/{}.txt", "long".repeat(40));
        let mut builder = tar::Builder::new(Vec::new());
        append_dir(&mut builder, "app/");
        append_file(&mut builder, &long_name, b"long");
        let listing = list_bytes(&finish(builder), "/app").await.unwrap();
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(
            listing.entries[0].name,
            format!("{}.txt", "long".repeat(40))
        );

        // GNU long symlink target via K header.
        let long_target = format!("/{}", "target/".repeat(25));
        let mut builder = tar::Builder::new(Vec::new());
        append_symlink(&mut builder, "app/longlink", &long_target);
        let listing = list_bytes(&finish(builder), "/app").await.unwrap();
        assert_eq!(
            listing.entries[0].link_target.as_deref(),
            Some(long_target.as_str())
        );

        // PAX path and linkpath records.
        let mut builder = tar::Builder::new(Vec::new());
        let mut pax = pax_record("path", "app/pax-file.txt");
        pax.push_str(&pax_record("linkpath", "/pax/target"));
        append_pax(&mut builder, "PaxHeaders/1", &pax);
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        builder
            .append_data(&mut header, "placeholder", &[][..])
            .unwrap();
        let listing = list_bytes(&finish(builder), "/app").await.unwrap();
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].name, "pax-file.txt");
        assert_eq!(listing.entries[0].kind, ContainerEntryKind::Symlink);
        assert_eq!(
            listing.entries[0].link_target.as_deref(),
            Some("/pax/target")
        );

        let mut builder = tar::Builder::new(Vec::new());
        append_pax(
            &mut builder,
            "PaxHeaders/2",
            &pax_record("path", "app/pax-content.txt"),
        );
        append_file(&mut builder, "placeholder", b"content");
        let file = read_bytes(&finish(builder), "/app/pax-content.txt")
            .await
            .unwrap();
        assert_eq!(file.size, 7);
        assert_eq!(file.bytes, b"content");

        // Ustar prefix header.
        let mut header = tar::Header::new_ustar();
        let long_path = format!("app/{}file.txt", "directory/".repeat(10));
        header.set_path(&long_path).unwrap();
        header.set_size(0);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        let parsed = parse_header(header.as_bytes()).unwrap();
        assert_eq!(parsed.name, long_path);
    }

    #[test]
    fn parses_octal_and_base256_numbers() {
        assert_eq!(parse_tar_number(b"00000000012\0").unwrap(), 10);
        assert_eq!(parse_tar_number(b"   123 \0").unwrap(), 0o123);
        assert_eq!(parse_tar_number(b"\0").unwrap(), 0);
        assert!(parse_tar_number(b"00000000008\0").is_err());

        let mut base256 = [0u8; 12];
        base256[0] = 0x80;
        base256[11] = 1;
        assert_eq!(parse_tar_number(&base256).unwrap(), 1);
        base256[10] = 1;
        assert_eq!(parse_tar_number(&base256).unwrap(), 257);
        base256[0] = 0xc0;
        assert!(parse_tar_number(&base256).is_err());
        let mut overflow = [0xffu8; 12];
        overflow[0] = 0x80;
        assert!(parse_tar_number(&overflow).is_err());
    }

    #[tokio::test]
    async fn reads_regular_files_in_basename_and_prefixed_archives() {
        let mut builder = tar::Builder::new(Vec::new());
        append_file(&mut builder, "README.md", b"hello world");
        let file = read_bytes(&finish(builder), "/app/README.md")
            .await
            .unwrap();
        assert_eq!(file.path, "/app/README.md");
        assert_eq!(file.size, 11);
        assert_eq!(file.bytes, b"hello world");
        assert!(!file.truncated);

        let mut builder = tar::Builder::new(Vec::new());
        append_dir(&mut builder, "app/");
        append_file(&mut builder, "app/src/main.js", b"main");
        let file = read_bytes(&finish(builder), "/app/src/main.js")
            .await
            .unwrap();
        assert_eq!(file.size, 4);
        assert_eq!(file.bytes, b"main");

        let mut builder = tar::Builder::new(Vec::new());
        append_file(&mut builder, "src/main.js", b"main");
        let file = read_bytes(&finish(builder), "/app/src/main.js")
            .await
            .unwrap();
        assert_eq!(file.bytes, b"main");

        // Base-256 size field in a regular header.
        let data = b"base256";
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0o644);
        header.set_size(data.len() as u64);
        header.set_path("data.bin").unwrap();
        let mut encoded = [0u8; 12];
        encoded[0] = 0x80;
        let mut value = data.len() as u64;
        for byte in encoded.iter_mut().skip(1).rev() {
            *byte = (value & 0xff) as u8;
            value >>= 8;
        }
        header.as_mut_bytes()[124..136].copy_from_slice(&encoded);
        header.set_cksum();
        let mut archive = Vec::new();
        archive.extend_from_slice(header.as_bytes());
        archive.extend_from_slice(data);
        archive.resize(archive.len() + (512 - data.len() % 512) % 512, 0);
        archive.extend_from_slice(&[0u8; 1024]);
        let file = read_bytes(&archive, "/app/data.bin").await.unwrap();
        assert_eq!(file.size, data.len() as u64);
        assert_eq!(file.bytes, data);
    }

    #[tokio::test]
    async fn file_read_truncates_at_four_mib() {
        let size = MAX_FILE_BYTES + 17;
        let data = vec![b'a'; size];
        let mut builder = tar::Builder::new(Vec::new());
        append_file(&mut builder, "app/big.bin", &data);
        let file = read_bytes(&finish(builder), "/app/big.bin").await.unwrap();
        assert_eq!(file.size, size as u64);
        assert_eq!(file.bytes.len(), MAX_FILE_BYTES);
        assert!(file.truncated);
        assert!(file.bytes.iter().all(|&byte| byte == b'a'));
    }

    #[tokio::test]
    async fn file_read_rejects_directories_symlinks_and_other_entries() {
        let mut builder = tar::Builder::new(Vec::new());
        append_dir(&mut builder, "app/");
        append_symlink(&mut builder, "app/current", "/app");
        append_other(&mut builder, "app/pipe", tar::EntryType::Fifo);
        let archive = finish(builder);
        let directory = read_bytes(&archive, "/app").await.unwrap_err();
        assert!(directory.contains("directory"));
        let symlink = read_bytes(&archive, "/app/current").await.unwrap_err();
        assert!(symlink.contains("symbolic link"));
        let other = read_bytes(&archive, "/app/pipe").await.unwrap_err();
        assert!(other.contains("not a regular file"));
        let missing = read_bytes(&archive, "/app/missing").await.unwrap_err();
        assert!(missing.contains("not found"));
        let root = read_bytes(&archive, "/").await.unwrap_err();
        assert!(root.contains("directory"));
    }

    #[tokio::test]
    async fn malformed_and_truncated_archives_fail_readably() {
        let valid = sample_archive();

        let truncated_header = list_bytes(&valid[..100], "/").await.unwrap_err();
        assert!(truncated_header.contains("ended unexpectedly"));

        let mut bad_checksum = valid.clone();
        bad_checksum[0] ^= 0xff;
        let err = list_bytes(&bad_checksum, "/").await.unwrap_err();
        assert!(err.contains("checksum"));

        let random = vec![0x5a; 512];
        let err = list_bytes(&random, "/").await.unwrap_err();
        assert!(err.contains("Container archive"));

        let mut builder = tar::Builder::new(Vec::new());
        append_file(&mut builder, "app/file.bin", &[b'x'; 100]);
        let full = finish(builder);
        let truncated_payload = &full[..512 + 10];
        let err = read_bytes(truncated_payload, "/app/file.bin")
            .await
            .unwrap_err();
        assert!(err.contains("ended unexpectedly"));
        let err = list_bytes(truncated_payload, "/app").await.unwrap_err();
        assert!(err.contains("ended unexpectedly"));

        let mut builder = tar::Builder::new(Vec::new());
        append_pax(&mut builder, "PaxHeaders/bad", "not a pax record");
        append_file(&mut builder, "app/file.txt", b"x");
        let err = list_bytes(&finish(builder), "/app").await.unwrap_err();
        assert!(err.contains("PAX"));

        let err = list_archive::<_, Vec<u8>>(stream::iter(vec![Err("stream failed".into())]), "/")
            .await
            .unwrap_err();
        assert_eq!(err, "stream failed");
    }

    #[tokio::test]
    async fn entry_cap_marks_truncation_and_stops_early() {
        let mut builder = tar::Builder::new(Vec::new());
        for index in 0..=MAX_ENTRIES {
            append_file(&mut builder, &format!("app/file-{index:04}.txt"), b"");
        }
        let listing = list_bytes(&finish(builder), "/app").await.unwrap();
        assert_eq!(listing.entries.len(), MAX_ENTRIES);
        assert!(listing.truncated);
        assert_eq!(listing.entries[0].name, "file-0000.txt");
        assert_eq!(
            listing.entries.last().unwrap().name,
            format!("file-{:04}.txt", MAX_ENTRIES - 1)
        );

        let mut builder = tar::Builder::new(Vec::new());
        for index in 0..MAX_ENTRIES {
            append_file(&mut builder, &format!("app/file-{index:04}.txt"), b"");
        }
        let listing = list_bytes(&finish(builder), "/app").await.unwrap();
        assert_eq!(listing.entries.len(), MAX_ENTRIES);
        assert!(!listing.truncated);
    }

    #[test]
    fn gnu_magic_does_not_use_ustar_prefix_field() {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(0);
        header.set_mode(0o644);
        header.set_path("gnu-name.txt").unwrap();
        {
            let bytes = header.as_mut_bytes();
            assert_ne!(&bytes[257..263], b"ustar\0");
            bytes[345..500].fill(b'X');
        }
        header.set_cksum();
        let parsed = parse_header(header.as_bytes()).unwrap();
        assert_eq!(parsed.name, "gnu-name.txt");
    }

    #[tokio::test]
    async fn pax_size_records_override_header_size() {
        let pax = pax_record("size", "5");
        let mut archive = Vec::new();
        archive.extend(raw_tar_entry("PaxHeaders/size", b'x', pax.as_bytes()));
        archive.extend_from_slice(&raw_tar_header("app/data.txt", b'0', 0));
        archive.extend_from_slice(b"hello");
        let pad = (BLOCK - 5 % BLOCK) % BLOCK;
        archive.extend(std::iter::repeat_n(0u8, pad));
        archive.extend_from_slice(&[0u8; 1024]);

        let listing = list_bytes(&archive, "/app").await.unwrap();
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].name, "data.txt");
        assert_eq!(listing.entries[0].kind, ContainerEntryKind::File);
        assert_eq!(listing.entries[0].size, 5);

        let file = read_bytes(&archive, "/app/data.txt").await.unwrap();
        assert_eq!(file.size, 5);
        assert_eq!(file.bytes, b"hello");
        assert!(!file.truncated);

        for invalid in ["not-a-number", "", "-1", "+5"] {
            let bad = pax_record("size", invalid);
            let mut bad_archive = Vec::new();
            bad_archive.extend(raw_tar_entry("PaxHeaders/size", b'x', bad.as_bytes()));
            bad_archive.extend(raw_tar_entry("app/data.txt", b'0', b""));
            bad_archive.extend_from_slice(&[0u8; 1024]);
            let err = list_bytes(&bad_archive, "/app").await.unwrap_err();
            assert!(
                err.contains("PAX size"),
                "unexpected error for {invalid:?}: {err}"
            );
        }
    }

    #[tokio::test]
    async fn basename_and_relative_root_layouts_keep_same_named_child() {
        // Docker basename-rooted archive of /app containing /app/app/notes.txt.
        let mut builder = tar::Builder::new(Vec::new());
        append_dir(&mut builder, "app/");
        append_dir(&mut builder, "app/app/");
        append_file(&mut builder, "app/app/notes.txt", b"notes");
        append_file(&mut builder, "app/top.txt", b"top");
        let listing = list_bytes(&finish(builder), "/app").await.unwrap();
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|entry| (entry.name.as_str(), entry.kind, entry.path.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("app", ContainerEntryKind::Directory, "/app/app"),
                ("top.txt", ContainerEntryKind::File, "/app/top.txt"),
            ]
        );

        // Contents-rooted archive with both the same-named child and a sibling.
        let mut builder = tar::Builder::new(Vec::new());
        append_dir(&mut builder, "app/");
        append_file(&mut builder, "app/notes.txt", b"notes");
        append_file(&mut builder, "README.md", b"readme");
        let listing = list_bytes(&finish(builder), "/app").await.unwrap();
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|entry| (entry.name.as_str(), entry.kind, entry.path.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("app", ContainerEntryKind::Directory, "/app/app"),
                ("README.md", ContainerEntryKind::File, "/app/README.md"),
            ]
        );

        // An explicit "./" marker identifies a contents-rooted archive even when
        // the only child has the same name as the requested directory basename.
        let mut archive = raw_tar_entry(".", b'5', b"");
        archive.extend(raw_tar_entry("app/", b'5', b""));
        archive.extend(raw_tar_entry("app/notes.txt", b'0', b"notes"));
        archive.extend_from_slice(&[0u8; 1024]);
        let listing = list_bytes(&archive, "/app").await.unwrap();
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|entry| (entry.name.as_str(), entry.kind, entry.path.as_str()))
                .collect::<Vec<_>>(),
            vec![("app", ContainerEntryKind::Directory, "/app/app")]
        );

        // Root listings always treat top-level entries as immediate children.
        let root_listing = list_bytes(&archive, "/").await.unwrap();
        assert_eq!(
            root_listing
                .entries
                .iter()
                .map(|entry| (entry.name.as_str(), entry.kind, entry.path.as_str()))
                .collect::<Vec<_>>(),
            vec![("app", ContainerEntryKind::Directory, "/app")]
        );
    }

    #[tokio::test]
    async fn oversized_metadata_is_skipped_without_desyncing_the_archive() {
        let mut archive = Vec::new();

        archive.extend(raw_tar_entry("longname", b'L', &vec![b'a'; 5000]));
        archive.extend(raw_tar_entry("app/ignored-l.txt", b'0', b""));

        archive.extend(raw_tar_entry("longlink", b'K', &vec![b'b'; 5000]));
        archive.extend(raw_tar_entry("app/ignored-k", b'2', b""));

        let huge_pax = vec![b'c'; MAX_METADATA_BYTES as usize + 1];
        archive.extend(raw_tar_entry("PaxHeaders/huge", b'x', &huge_pax));
        archive.extend(raw_tar_entry("app/ignored-pax-meta.txt", b'0', b""));

        let pax_long_path = pax_record("path", &format!("app/{}", "p".repeat(MAX_PATH_BYTES)));
        archive.extend(raw_tar_entry(
            "PaxHeaders/path",
            b'x',
            pax_long_path.as_bytes(),
        ));
        archive.extend(raw_tar_entry("app/ignored-pax-path.txt", b'0', b""));

        let pax_long_link = pax_record("linkpath", &format!("/{}", "l".repeat(MAX_LINK_BYTES)));
        archive.extend(raw_tar_entry(
            "PaxHeaders/link",
            b'x',
            pax_long_link.as_bytes(),
        ));
        archive.extend(raw_tar_entry("app/ignored-pax-link", b'2', b""));

        let pax_long_name = pax_record("path", &format!("app/{}", "n".repeat(MAX_NAME_BYTES + 1)));
        archive.extend(raw_tar_entry(
            "PaxHeaders/name",
            b'x',
            pax_long_name.as_bytes(),
        ));
        archive.extend(raw_tar_entry("placeholder", b'0', b""));

        archive.extend(raw_tar_entry("app/kept.txt", b'0', b"kept"));
        archive.extend_from_slice(&[0u8; 1024]);

        let listing = list_bytes(&archive, "/app").await.unwrap();
        assert!(!listing.truncated);
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["kept.txt"]
        );

        let file = read_bytes(&archive, "/app/kept.txt").await.unwrap();
        assert_eq!(file.size, 4);
        assert_eq!(file.bytes, b"kept");
    }

    #[tokio::test]
    async fn duplicate_headers_are_deduplicated_before_the_entry_cap() {
        let mut builder = tar::Builder::new(Vec::new());
        for index in 0..MAX_ENTRIES {
            append_file(&mut builder, &format!("app/file-{index:04}.txt"), b"x");
        }
        // Duplicate names keep the first header and do not count toward the cap.
        append_dir(&mut builder, "app/file-0000.txt");
        append_file(&mut builder, "app/file-1999.txt", b"longer");
        for index in 0..50 {
            append_file(&mut builder, &format!("app/file-{index:04}.txt"), b"dup");
        }
        let listing = list_bytes(&finish(builder), "/app").await.unwrap();
        assert_eq!(listing.entries.len(), MAX_ENTRIES);
        assert!(!listing.truncated);
        let first = listing
            .entries
            .iter()
            .find(|entry| entry.name == "file-0000.txt")
            .unwrap();
        assert_eq!(first.kind, ContainerEntryKind::File);
        assert_eq!(first.size, 1);
        let last = listing
            .entries
            .iter()
            .find(|entry| entry.name == "file-1999.txt")
            .unwrap();
        assert_eq!(last.kind, ContainerEntryKind::File);
        assert_eq!(last.size, 1);
    }

    #[tokio::test]
    async fn listing_caps_total_string_bytes() {
        let long_target = format!("/{}", "t".repeat(MAX_LINK_BYTES - 1));
        let pax = pax_record("linkpath", &long_target);
        let mut archive = Vec::with_capacity(300 * 6000);
        for index in 0..300 {
            archive.extend(raw_tar_entry("PaxHeaders/link", b'x', pax.as_bytes()));
            archive.extend(raw_tar_entry(&format!("app/link-{index:04}"), b'2', b""));
        }
        archive.extend_from_slice(&[0u8; 1024]);

        let listing = list_bytes(&archive, "/app").await.unwrap();
        assert!(listing.truncated);
        assert!(!listing.entries.is_empty());
        assert!(listing.entries.len() < 300);
        let total_bytes: usize = listing
            .entries
            .iter()
            .map(|entry| {
                entry.name.len()
                    + entry.path.len()
                    + entry.link_target.as_ref().map_or(0, String::len)
            })
            .sum();
        assert!(total_bytes <= MAX_LISTING_STRING_BYTES);
        assert!(listing.entries.iter().all(|entry| {
            entry
                .link_target
                .as_ref()
                .is_some_and(|t| t.len() == MAX_LINK_BYTES)
        }));
    }

    #[test]
    fn exec_record_parser_handles_kinds_odd_names_sizes_and_trailing_nul() {
        let mut output = Vec::new();
        append_exec_record(&mut output, "d", "", "", "src");
        append_exec_record(
            &mut output,
            "l",
            "",
            "/link target\nwith newline",
            "current",
        );
        append_exec_record(&mut output, "f", "  123\t\n", "", "file.txt");
        append_exec_record(&mut output, "f", "", "", "empty");
        append_exec_record(&mut output, "o", "", "", "..odd");
        append_exec_record(&mut output, "f", " 7 ", "", "line\nbreak space.txt");
        assert_eq!(output.last(), Some(&0));

        let listing = parse_exec_listing(&output, "/app").unwrap();
        assert_eq!(listing.path, "/app");
        assert!(!listing.truncated);
        let summary: Vec<_> = listing
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.name.as_str(),
                    entry.kind,
                    entry.path.as_str(),
                    entry.size,
                    entry.link_target.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("src", ContainerEntryKind::Directory, "/app/src", 0, None),
                ("..odd", ContainerEntryKind::Other, "/app/..odd", 0, None),
                (
                    "current",
                    ContainerEntryKind::Symlink,
                    "/app/current",
                    0,
                    Some("/link target\nwith newline")
                ),
                ("empty", ContainerEntryKind::File, "/app/empty", 0, None),
                (
                    "file.txt",
                    ContainerEntryKind::File,
                    "/app/file.txt",
                    123,
                    None
                ),
                (
                    "line\nbreak space.txt",
                    ContainerEntryKind::File,
                    "/app/line\nbreak space.txt",
                    7,
                    None
                ),
            ]
        );

        assert!(parse_exec_listing(b"", "/app").unwrap().entries.is_empty());
        assert_eq!(parse_exec_size(b" 42\n").unwrap(), 42);
        assert_eq!(parse_exec_size(b"\t ").unwrap(), 0);
    }

    #[test]
    fn exec_record_parser_rejects_malformed_records() {
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("incomplete", b"d\0\0\0name".to_vec()),
            ("short fields", b"d\0\0\0name\0\0".to_vec()),
            ("only nul", b"\0".to_vec()),
            ("invalid type", b"x\0\0\0name\0".to_vec()),
            ("invalid size", b"f\0abc\0\0name\0".to_vec()),
            ("negative size", b"f\0-1\0\0name\0".to_vec()),
            ("empty name", b"d\0\0\0\0".to_vec()),
            ("slash name", b"f\0\0\0a/b\0".to_vec()),
            ("dotdot name", b"d\0\0\0..\0".to_vec()),
            ("overlong name", {
                let mut bytes = b"f\0\0\0".to_vec();
                bytes.extend(std::iter::repeat_n(b'n', MAX_NAME_BYTES + 1));
                bytes.push(0);
                bytes
            }),
        ];
        for (label, bytes) in cases {
            let err = parse_exec_listing(&bytes, "/app").unwrap_err();
            assert!(!err.is_empty(), "missing error for {label}");
        }
        let err = interpret_exec_result(b"d\0\0\0name", Some(0), "/app")
            .err()
            .unwrap();
        assert!(matches!(err, BackendError::Failed(message) if message.contains("incomplete")));
    }

    #[test]
    fn exec_listing_dedups_before_cap_and_marks_overflow() {
        let mut output = Vec::new();
        for index in 1..=MAX_ENTRIES {
            append_exec_record(&mut output, "f", "1", "", &format!("file-{index:04}"));
        }
        append_exec_record(&mut output, "d", "", "", "file-0001");
        let listing = parse_exec_listing(&output, "/app").unwrap();
        assert_eq!(listing.entries.len(), MAX_ENTRIES);
        assert!(!listing.truncated);
        let first = listing
            .entries
            .iter()
            .find(|entry| entry.name == "file-0001")
            .unwrap();
        assert_eq!(first.kind, ContainerEntryKind::File);
        assert_eq!(first.size, 1);

        let mut overflow = Vec::new();
        for index in 1..=MAX_ENTRIES + 1 {
            append_exec_record(&mut overflow, "f", "0", "", &format!("file-{index:04}"));
        }
        let listing = parse_exec_listing(&overflow, "/app").unwrap();
        assert_eq!(listing.entries.len(), MAX_ENTRIES);
        assert!(listing.truncated);
    }

    #[test]
    fn exec_exit_codes_map_to_listing_errors_and_fallback() {
        let ok = interpret_exec_result(b"", Some(0), "/app").unwrap();
        assert!(matches!(ok, ExecListOutcome::Listing(listing) if listing.entries.is_empty()));
        for code in [125, 126, 127] {
            let outcome = interpret_exec_result(b"", Some(code), "/app").unwrap();
            assert!(matches!(outcome, ExecListOutcome::Fallback));
        }
        assert!(matches!(
            interpret_exec_result(b"", None, "/app").unwrap(),
            ExecListOutcome::Fallback
        ));
        let err = interpret_exec_result(b"", Some(3), "/missing")
            .err()
            .unwrap();
        assert!(
            matches!(err, BackendError::Failed(message) if message.contains("directory") && message.contains("not found"))
        );
        let err = interpret_exec_result(b"", Some(2), "/app").err().unwrap();
        assert!(matches!(err, BackendError::Failed(message) if message.contains("exit code 2")));
    }

    #[test]
    fn fixed_listing_script_is_read_only_and_bounded() {
        assert!(LIST_SCRIPT.contains("LC_ALL=C"));
        assert!(LIST_SCRIPT.contains("cd \"$1\""));
        assert!(LIST_SCRIPT.contains("for p in * .[!.]* ..?*;"));
        assert!(LIST_SCRIPT.contains("-gt 2001"));
        assert!(LIST_SCRIPT.contains("readlink"));
        assert!(LIST_SCRIPT.contains("stat -c %s"));
        assert!(LIST_SCRIPT.contains("wc -c"));
        assert!(LIST_SCRIPT.contains("printf '%s\\000'"));
        assert!(LIST_SCRIPT.contains("exit 3"));
        assert!(!LIST_SCRIPT.contains("/app"));
    }

    #[tokio::test]
    async fn container_file_debug_redacts_bytes() {
        let mut builder = tar::Builder::new(Vec::new());
        append_file(&mut builder, "app/secret.txt", b"TOP-SECRET-CONTENT");
        let file = read_bytes(&finish(builder), "/app/secret.txt")
            .await
            .unwrap();
        let debug = format!("{file:?}");
        assert!(!debug.contains("TOP-SECRET"));
        let response = ContainerFilesResponse::File(file);
        let debug = format!("{response:?}");
        assert!(!debug.contains("TOP-SECRET"));
    }

    #[tokio::test]
    async fn http_standin_lists_reads_and_reports_missing_paths() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let mut list_builder = tar::Builder::new(Vec::new());
        append_dir(&mut list_builder, "app/");
        append_file(&mut list_builder, "app/README.md", b"hello");
        let list_tar = finish(list_builder);
        let mut file_builder = tar::Builder::new(Vec::new());
        append_file(&mut file_builder, "README.md", b"hello");
        let file_tar = finish(file_builder);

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
                    if path.contains("missing") {
                        (
                            "404 Not Found",
                            "application/json",
                            br#"{"message":"Could not find the file in container"}"#.to_vec(),
                        )
                    } else if path.contains("README.md") {
                        ("200 OK", "application/x-tar", file_tar.clone())
                    } else {
                        ("200 OK", "application/x-tar", list_tar.clone())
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

        let listing = list_container_directory(&docker, "c1", "/app//", false)
            .await
            .unwrap();
        let ContainerFilesResponse::Listing(listing) = listing else {
            panic!("expected listing");
        };
        assert_eq!(listing.path, "/app");
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].name, "README.md");
        assert_eq!(listing.entries[0].size, 5);

        let file = read_file(&docker, "c1", "/app/README.md").await.unwrap();
        let ContainerFilesResponse::File(file) = file else {
            panic!("expected file");
        };
        assert_eq!(file.path, "/app/README.md");
        assert_eq!(file.bytes, b"hello");

        let err = list_container_directory(&docker, "c1", "/missing", false)
            .await
            .unwrap_err();
        assert!(matches!(err, BackendError::Failed(message) if message.contains("not found")));
        let err = read_file(&docker, "c1", "/app/missing").await.unwrap_err();
        assert!(matches!(err, BackendError::Failed(message) if message.contains("not found")));

        server.abort();
    }

    #[tokio::test]
    async fn http_standin_running_container_uses_exec_and_falls_back_to_archive() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let mut payload = Vec::new();
        append_exec_record(&mut payload, "d", "", "", "src");
        append_exec_record(&mut payload, "f", " 5 \n", "", "hello.txt");
        append_exec_record(&mut payload, "l", "", "/target", "link");
        let mut frames = exec_log_frame(1, &payload[..payload.len() / 2]);
        frames.extend(exec_log_frame(1, &payload[payload.len() / 2..]));

        let mut builder = tar::Builder::new(Vec::new());
        append_dir(&mut builder, "app/");
        append_file(&mut builder, "app/fallback.txt", b"ok");
        let archive = finish(builder);

        let server = tokio::spawn(async move {
            let mut created = 0u32;
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap() == 0 {
                    continue;
                }
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or("").to_owned();
                let path = parts.next().unwrap_or("/").to_owned();
                let mut content_len = 0usize;
                let mut header = String::new();
                while reader.read_line(&mut header).await.unwrap() > 0 && header != "\r\n" {
                    if let Some((key, value)) = header.split_once(':')
                        && key.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_len = value.trim().parse().unwrap_or(0);
                    }
                    header.clear();
                }
                let mut body = vec![0u8; content_len];
                if content_len > 0 {
                    reader.read_exact(&mut body).await.unwrap();
                }

                if method == "POST" && path.ends_with("/containers/c1/exec") {
                    created += 1;
                    let response = format!(r#"{{"Id":"exec-{created}"}}"#);
                    let head = format!(
                        "HTTP/1.1 201 Created\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                        response.len()
                    );
                    socket.write_all(head.as_bytes()).await.unwrap();
                    socket.write_all(response.as_bytes()).await.unwrap();
                } else if method == "POST" && path.ends_with("/exec/exec-1/start") {
                    socket
                        .write_all(
                            b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n",
                        )
                        .await
                        .unwrap();
                    socket.write_all(&frames).await.unwrap();
                    socket.shutdown().await.unwrap();
                } else if method == "POST" && path.ends_with("/exec/exec-2/start") {
                    socket
                        .write_all(
                            b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n",
                        )
                        .await
                        .unwrap();
                    socket.shutdown().await.unwrap();
                } else if method == "GET" && path.ends_with("/exec/exec-1/json") {
                    let response = r#"{"ID":"exec-1","Running":false,"ExitCode":0}"#;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                        response.len()
                    );
                    socket.write_all(head.as_bytes()).await.unwrap();
                    socket.write_all(response.as_bytes()).await.unwrap();
                } else if method == "GET" && path.ends_with("/exec/exec-2/json") {
                    let response = r#"{"ID":"exec-2","Running":false,"ExitCode":127}"#;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                        response.len()
                    );
                    socket.write_all(head.as_bytes()).await.unwrap();
                    socket.write_all(response.as_bytes()).await.unwrap();
                } else if method == "GET"
                    && path
                        .split('?')
                        .next()
                        .is_some_and(|p| p.ends_with("/containers/c1/archive"))
                {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-tar\r\nContent-Length: {}\r\n\r\n",
                        archive.len()
                    );
                    socket.write_all(head.as_bytes()).await.unwrap();
                    socket.write_all(&archive).await.unwrap();
                } else {
                    panic!("unexpected request: {method} {path}");
                }
            }
        });

        let docker =
            Docker::connect_with_http(&format!("http://{addr}"), 5, bollard::API_DEFAULT_VERSION)
                .unwrap();
        let backend = dockyard_core::BackendId("docker:local".into());
        let container = ResourceId::new(&backend, ResourceKind::Container, "c1");
        let snapshot = ResourceSnapshot {
            id: container.clone(),
            parent: None,
            name: "c1".into(),
            health: dockyard_core::Health::Running,
            labels: Default::default(),
            detail: serde_json::json!({"running": true}),
        };
        let inventory = HashMap::from([(container.clone(), snapshot)]);

        let first = Request::new(&container, "/app//", Operation::List, &inventory)
            .unwrap()
            .execute(docker.clone())
            .await
            .unwrap();
        let ContainerFilesResponse::Listing(first) = first else {
            panic!("expected exec listing");
        };
        assert_eq!(first.path, "/app");
        assert_eq!(
            first
                .entries
                .iter()
                .map(|entry| (
                    entry.name.as_str(),
                    entry.kind,
                    entry.size,
                    entry.link_target.as_deref()
                ))
                .collect::<Vec<_>>(),
            vec![
                ("src", ContainerEntryKind::Directory, 0, None),
                ("hello.txt", ContainerEntryKind::File, 5, None),
                ("link", ContainerEntryKind::Symlink, 0, Some("/target")),
            ]
        );

        let second = Request::new(&container, "/app", Operation::List, &inventory)
            .unwrap()
            .execute(docker)
            .await
            .unwrap();
        let ContainerFilesResponse::Listing(second) = second else {
            panic!("expected fallback archive listing");
        };
        assert_eq!(
            second
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["fallback.txt"]
        );

        server.abort();
    }

    fn encode_base64(input: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
        for chunk in input.chunks(3) {
            let b0 = chunk[0];
            let b1 = chunk.get(1).copied().unwrap_or(0);
            let b2 = chunk.get(2).copied().unwrap_or(0);
            let triple = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
            out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
            out.push(if chunk.len() > 1 {
                TABLE[((triple >> 6) & 0x3f) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                TABLE[(triple & 0x3f) as usize] as char
            } else {
                '='
            });
        }
        out
    }

    fn path_stat_header(name: &str, size: i64, mode: u32, link_target: &str) -> String {
        let json = serde_json::json!({
            "name": name,
            "size": size,
            "mode": mode,
            "linkTarget": link_target,
        });
        encode_base64(json.to_string().as_bytes())
    }

    fn decode_archive_query_path(raw_target: &str) -> String {
        url::Url::parse(&format!("http://localhost{raw_target}"))
            .ok()
            .and_then(|parsed| {
                parsed
                    .query_pairs()
                    .find(|(k, _)| k == "path")
                    .map(|(_, v)| v.into_owned())
            })
            .unwrap_or_default()
    }

    #[test]
    fn stat_mode_decodes_go_file_modes() {
        assert_eq!(
            stat_entry_kind(GO_MODE_DIR | 0o755),
            ContainerEntryKind::Directory
        );
        assert_eq!(
            stat_entry_kind(GO_MODE_SYMLINK | 0o777),
            ContainerEntryKind::Symlink
        );
        assert_eq!(stat_entry_kind(0o644), ContainerEntryKind::File);
        assert_eq!(stat_entry_kind(0o4755), ContainerEntryKind::File);
        for other_bit in [
            GO_MODE_DEVICE,
            GO_MODE_NAMED_PIPE,
            GO_MODE_SOCKET,
            GO_MODE_CHAR_DEVICE,
            GO_MODE_IRREGULAR,
        ] {
            assert_eq!(stat_entry_kind(other_bit), ContainerEntryKind::Other);
        }
    }

    #[test]
    fn request_skips_exec_for_paused_and_restarting_containers() {
        let backend = dockyard_core::BackendId("docker:local".into());
        let id = ResourceId::new(&backend, ResourceKind::Container, "c1");
        let make_inventory = |detail: serde_json::Value| {
            HashMap::from([(
                id.clone(),
                ResourceSnapshot {
                    id: id.clone(),
                    parent: None,
                    name: "c1".into(),
                    health: dockyard_core::Health::Running,
                    labels: Default::default(),
                    detail,
                },
            )])
        };

        let running_no_status = make_inventory(serde_json::json!({"running": true}));
        assert!(
            Request::new(&id, "/", Operation::List, &running_no_status)
                .unwrap()
                .running
        );

        let running = make_inventory(serde_json::json!({"running": true, "status": "running"}));
        assert!(
            Request::new(&id, "/", Operation::List, &running)
                .unwrap()
                .running
        );

        for status in ["paused", "restarting", "exited"] {
            let inv = make_inventory(serde_json::json!({"running": true, "status": status}));
            assert!(
                !Request::new(&id, "/", Operation::List, &inv)
                    .unwrap()
                    .running,
                "expected running=false for status={status}"
            );
        }
    }

    #[test]
    fn extracts_candidates_from_inspect_and_changes_excluding_deleted() {
        let inspect: ContainerInspectResponse = serde_json::from_value(serde_json::json!({
            "Mounts": [
                { "Destination": "/data" },
                { "Destination": "/var/lib/db" }
            ],
            "Config": {
                "WorkingDir": "/app",
                "Volumes": { "/cache": {} },
                "Entrypoint": ["/usr/local/bin/entrypoint.sh"],
                "Cmd": ["serve", "/etc/app.conf"]
            }
        }))
        .unwrap();

        let root_inspect = extract_inspect_candidates(&inspect, "/");
        assert_eq!(
            root_inspect.into_iter().collect::<Vec<_>>(),
            vec!["app", "cache", "data", "etc", "usr", "var"]
        );
        let var_inspect = extract_inspect_candidates(&inspect, "/var");
        assert_eq!(var_inspect.into_iter().collect::<Vec<_>>(), vec!["lib"]);

        let changes: Vec<FilesystemChange> = serde_json::from_value(serde_json::json!([
            { "Path": "/etc/hosts", "Kind": 0 },
            { "Path": "/tmp/new.txt", "Kind": 1 },
            { "Path": "/gone", "Kind": 2 },
            { "Path": "/gone/nested.txt", "Kind": 1 },
            { "Path": "/var/log/app.log", "Kind": 1 },
            { "Path": "/var/deleted", "Kind": 2 }
        ]))
        .unwrap();
        let root_changes = extract_change_candidates(&changes, "/");
        assert_eq!(
            root_changes.into_iter().collect::<Vec<_>>(),
            vec!["etc", "tmp", "var"]
        );
        let var_changes = extract_change_candidates(&changes, "/var");
        assert_eq!(var_changes.into_iter().collect::<Vec<_>>(), vec!["log"]);
    }

    #[tokio::test]
    async fn bounded_archive_stops_at_byte_budget_and_keeps_partial_entries() {
        let mut builder = tar::Builder::new(Vec::new());
        append_dir(&mut builder, "app/");
        append_file(&mut builder, "app/README.md", b"hello");
        append_file(&mut builder, "big.bin", &vec![b'x'; 8192]);
        let archive = finish(builder);

        let outcome = list_archive_bounded(stream::iter(chunks(&archive)), "/", Some(1536), None)
            .await
            .unwrap();
        let ArchiveListOutcome::Partial {
            listing,
            confirmed_dir,
        } = outcome
        else {
            panic!("expected partial listing");
        };
        assert!(confirmed_dir);
        assert!(listing.truncated);
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["app"]
        );
    }

    #[tokio::test]
    async fn root_listing_breaks_early_when_entry_cap_reached() {
        let mut builder = tar::Builder::new(Vec::new());
        for index in 0..=MAX_ENTRIES {
            append_file(&mut builder, &format!("file-{index:04}.txt"), b"");
        }
        let mut bytes = finish(builder);
        // Append corrupt non-zero bytes after the cap; early break must not read them.
        bytes.extend(vec![0x5a; 4096]);

        let listing = list_bytes(&bytes, "/").await.unwrap();
        assert_eq!(listing.entries.len(), MAX_ENTRIES);
        assert!(listing.truncated);
    }

    #[tokio::test]
    async fn http_standin_stopped_large_directory_uses_metadata_fallback() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let mut builder = tar::Builder::new(Vec::new());
        append_dir(&mut builder, "app/");
        append_file(&mut builder, "app/blob.bin", &vec![b'z'; 16 * 1024]);
        let large_tar = finish(builder);

        let inspect_json = serde_json::json!({
            "Id": "c1",
            "Mounts": [{ "Destination": "/data" }],
            "Config": {
                "WorkingDir": "/app",
                "Volumes": { "/cache": {} },
                "Entrypoint": ["/bin/sh"],
                "Cmd": ["-c", "echo"]
            }
        })
        .to_string();
        let changes_json = serde_json::json!([
            { "Path": "/etc/hosts", "Kind": 0 },
            { "Path": "/tmp/new.txt", "Kind": 1 },
            { "Path": "/gone", "Kind": 2 },
            { "Path": "/gone/child", "Kind": 1 }
        ])
        .to_string();

        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap() == 0 {
                    continue;
                }
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or("").to_owned();
                let target = parts.next().unwrap_or("/").to_owned();
                let mut header = String::new();
                while reader.read_line(&mut header).await.unwrap() > 0 && header != "\r\n" {
                    header.clear();
                }

                if method == "GET" && target.contains("/containers/c1/archive") {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-tar\r\nContent-Length: {}\r\n\r\n",
                        large_tar.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&large_tar).await;
                } else if method == "GET" && target.ends_with("/containers/c1/json") {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                        inspect_json.len()
                    );
                    socket.write_all(head.as_bytes()).await.unwrap();
                    socket.write_all(inspect_json.as_bytes()).await.unwrap();
                } else if method == "GET" && target.ends_with("/containers/c1/changes") {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                        changes_json.len()
                    );
                    socket.write_all(head.as_bytes()).await.unwrap();
                    socket.write_all(changes_json.as_bytes()).await.unwrap();
                } else if method == "HEAD" && target.contains("/containers/c1/archive") {
                    let query_path = decode_archive_query_path(&target);
                    let stat = match query_path.as_str() {
                        "/data" => Some(path_stat_header("data", 0, GO_MODE_DIR | 0o755, "")),
                        "/cache" => Some(path_stat_header("cache", 0, GO_MODE_DIR | 0o755, "")),
                        "/etc" => Some(path_stat_header("etc", 0, GO_MODE_DIR | 0o755, "")),
                        "/tmp" => Some(path_stat_header("tmp", 0, GO_MODE_DIR | 0o755, "")),
                        "/bin" => Some(path_stat_header(
                            "bin",
                            0,
                            GO_MODE_SYMLINK | 0o777,
                            "/usr/bin",
                        )),
                        _ => None,
                    };
                    if let Some(stat) = stat {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nConnection: close\r\nX-Docker-Container-Path-Stat: {stat}\r\nContent-Length: 0\r\n\r\n"
                        );
                        socket.write_all(head.as_bytes()).await.unwrap();
                    } else {
                        let head = "HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
                        socket.write_all(head.as_bytes()).await.unwrap();
                    }
                } else {
                    panic!("unexpected request: {method} {target}");
                }
            }
        });

        let docker =
            Docker::connect_with_http(&format!("http://{addr}"), 5, bollard::API_DEFAULT_VERSION)
                .unwrap();
        let listing = archive_listing_with_fallback(&docker, "c1", "/", Some(2048), None)
            .await
            .unwrap();
        assert!(listing.truncated);
        assert_eq!(listing.note.as_deref(), Some(METADATA_FALLBACK_NOTE));
        let summary: Vec<_> = listing
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.name.as_str(),
                    entry.kind,
                    entry.link_target.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("app", ContainerEntryKind::Directory, None),
                ("cache", ContainerEntryKind::Directory, None),
                ("data", ContainerEntryKind::Directory, None),
                ("etc", ContainerEntryKind::Directory, None),
                ("tmp", ContainerEntryKind::Directory, None),
                ("bin", ContainerEntryKind::Symlink, Some("/usr/bin")),
            ]
        );

        server.abort();
    }

    #[tokio::test]
    async fn http_standin_stopped_soft_timeout_triggers_metadata_fallback() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let inspect_json = serde_json::json!({
            "Id": "c1",
            "Mounts": [{ "Destination": "/var/data" }],
            "Config": {}
        })
        .to_string();

        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap() == 0 {
                    continue;
                }
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or("").to_owned();
                let target = parts.next().unwrap_or("/").to_owned();
                let mut header = String::new();
                while reader.read_line(&mut header).await.unwrap() > 0 && header != "\r\n" {
                    header.clear();
                }

                if method == "GET" && target.contains("/containers/c1/archive") {
                    // Send headers and stall body past soft_timeout.
                    let head = "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-tar\r\n\r\n";
                    let _ = socket.write_all(head.as_bytes()).await;
                    tokio::time::sleep(Duration::from_millis(300)).await;
                } else if method == "GET" && target.ends_with("/containers/c1/json") {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                        inspect_json.len()
                    );
                    socket.write_all(head.as_bytes()).await.unwrap();
                    socket.write_all(inspect_json.as_bytes()).await.unwrap();
                } else if method == "GET" && target.ends_with("/containers/c1/changes") {
                    let head = "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 4\r\n\r\nnull";
                    socket.write_all(head.as_bytes()).await.unwrap();
                } else if method == "HEAD" && target.contains("/containers/c1/archive") {
                    let query_path = decode_archive_query_path(&target);
                    let stat = match query_path.as_str() {
                        "/var" => Some(path_stat_header("var", 0, GO_MODE_DIR | 0o755, "")),
                        "/var/data" => Some(path_stat_header("data", 0, GO_MODE_DIR | 0o755, "")),
                        "/var/log" => Some(path_stat_header("log", 0, GO_MODE_DIR | 0o755, "")),
                        "/etc/hosts" => Some(path_stat_header("hosts", 12, 0o644, "")),
                        _ => None,
                    };
                    if let Some(stat) = stat {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nConnection: close\r\nX-Docker-Container-Path-Stat: {stat}\r\nContent-Length: 0\r\n\r\n"
                        );
                        socket.write_all(head.as_bytes()).await.unwrap();
                    } else {
                        let head = "HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
                        socket.write_all(head.as_bytes()).await.unwrap();
                    }
                } else {
                    panic!("unexpected request: {method} {target}");
                }
            }
        });

        let docker =
            Docker::connect_with_http(&format!("http://{addr}"), 5, bollard::API_DEFAULT_VERSION)
                .unwrap();

        let listing = archive_listing_with_fallback(
            &docker,
            "c1",
            "/var",
            Some(ARCHIVE_LIST_MAX_BYTES),
            Some(Duration::from_millis(50)),
        )
        .await
        .unwrap();
        assert!(listing.truncated);
        assert_eq!(listing.note.as_deref(), Some(METADATA_FALLBACK_NOTE));
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["data", "log"]
        );

        let not_dir = archive_listing_with_fallback(
            &docker,
            "c1",
            "/etc/hosts",
            Some(ARCHIVE_LIST_MAX_BYTES),
            Some(Duration::from_millis(50)),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(not_dir, BackendError::Failed(message) if message.contains("not a directory"))
        );

        let missing = archive_listing_with_fallback(
            &docker,
            "c1",
            "/does-not-exist",
            Some(ARCHIVE_LIST_MAX_BYTES),
            Some(Duration::from_millis(50)),
        )
        .await
        .unwrap_err();
        assert!(matches!(missing, BackendError::Failed(message) if message.contains("not found")));

        server.abort();
    }

    #[tokio::test]
    async fn http_standin_shellless_running_container_falls_back_to_archive_and_metadata() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let mut small_builder = tar::Builder::new(Vec::new());
        append_dir(&mut small_builder, "small/");
        append_file(&mut small_builder, "small/cfg.json", b"{}");
        let small_tar = finish(small_builder);

        let mut large_builder = tar::Builder::new(Vec::new());
        append_dir(&mut large_builder, "etc/");
        append_file(&mut large_builder, "etc/large.bin", &vec![b'y'; 20 * 1024]);
        let large_tar = finish(large_builder);

        let inspect_json = serde_json::json!({
            "Id": "c1",
            "Mounts": [{ "Destination": "/data" }],
            "Config": { "WorkingDir": "/app" }
        })
        .to_string();

        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap() == 0 {
                    continue;
                }
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or("").to_owned();
                let target = parts.next().unwrap_or("/").to_owned();
                let mut content_len = 0usize;
                let mut header = String::new();
                while reader.read_line(&mut header).await.unwrap() > 0 && header != "\r\n" {
                    if let Some((key, value)) = header.split_once(':')
                        && key.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_len = value.trim().parse().unwrap_or(0);
                    }
                    header.clear();
                }
                if content_len > 0 {
                    let mut body = vec![0u8; content_len];
                    reader.read_exact(&mut body).await.unwrap();
                }

                if method == "POST" && target.ends_with("/containers/c1/exec") {
                    let response = r#"{"Id":"exec-1"}"#;
                    let head = format!(
                        "HTTP/1.1 201 Created\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                        response.len()
                    );
                    socket.write_all(head.as_bytes()).await.unwrap();
                    socket.write_all(response.as_bytes()).await.unwrap();
                } else if method == "POST" && target.ends_with("/exec/exec-1/start") {
                    // Simulate missing /bin/sh in distroless/scratch container.
                    let head = "HTTP/1.1 500 Internal Server Error\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
                    socket.write_all(head.as_bytes()).await.unwrap();
                } else if method == "GET" && target.contains("/containers/c1/archive") {
                    let query_path = decode_archive_query_path(&target);
                    let body = if query_path == "/small" {
                        &small_tar
                    } else {
                        &large_tar
                    };
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-tar\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(body).await;
                } else if method == "GET" && target.ends_with("/containers/c1/json") {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                        inspect_json.len()
                    );
                    socket.write_all(head.as_bytes()).await.unwrap();
                    socket.write_all(inspect_json.as_bytes()).await.unwrap();
                } else if method == "GET" && target.ends_with("/containers/c1/changes") {
                    let head = "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 4\r\n\r\nnull";
                    socket.write_all(head.as_bytes()).await.unwrap();
                } else if method == "HEAD" && target.contains("/containers/c1/archive") {
                    let query_path = decode_archive_query_path(&target);
                    let stat = match query_path.as_str() {
                        "/app" => Some(path_stat_header("app", 0, GO_MODE_DIR | 0o755, "")),
                        "/data" => Some(path_stat_header("data", 0, GO_MODE_DIR | 0o755, "")),
                        _ => None,
                    };
                    if let Some(stat) = stat {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nConnection: close\r\nX-Docker-Container-Path-Stat: {stat}\r\nContent-Length: 0\r\n\r\n"
                        );
                        socket.write_all(head.as_bytes()).await.unwrap();
                    } else {
                        let head = "HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
                        socket.write_all(head.as_bytes()).await.unwrap();
                    }
                } else {
                    panic!("unexpected request: {method} {target}");
                }
            }
        });

        let docker =
            Docker::connect_with_http(&format!("http://{addr}"), 5, bollard::API_DEFAULT_VERSION)
                .unwrap();
        let backend = dockyard_core::BackendId("docker:local".into());
        let container = ResourceId::new(&backend, ResourceKind::Container, "c1");
        let snapshot = ResourceSnapshot {
            id: container.clone(),
            parent: None,
            name: "c1".into(),
            health: dockyard_core::Health::Running,
            labels: Default::default(),
            detail: serde_json::json!({"running": true, "status": "running"}),
        };
        let inventory = HashMap::from([(container.clone(), snapshot)]);

        // Small subdirectory still returns complete listing via archive fallback.
        let small = Request::new(&container, "/small", Operation::List, &inventory)
            .unwrap()
            .execute(docker.clone())
            .await
            .unwrap();
        let ContainerFilesResponse::Listing(small) = small else {
            panic!("expected listing");
        };
        assert!(!small.truncated);
        assert_eq!(small.note, None);
        assert_eq!(
            small
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["cfg.json"]
        );

        // Exec failure + bounded archive listing triggers metadata fallback when limit is hit.
        assert!(matches!(
            exec_list_directory(&docker, "c1", "/").await.unwrap(),
            ExecListOutcome::Fallback
        ));
        let large = archive_listing_with_fallback(&docker, "c1", "/", Some(2048), None)
            .await
            .unwrap();
        assert!(large.truncated);
        assert_eq!(large.note.as_deref(), Some(METADATA_FALLBACK_NOTE));
        assert_eq!(
            large
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["app", "data", "etc"]
        );

        server.abort();
    }
}
