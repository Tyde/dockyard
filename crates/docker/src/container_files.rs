//! Read-only access to files inside a container through Docker's archive endpoint.
//!
//! Archives are parsed incrementally over the response stream so file bodies are never
//! buffered unless they are the requested file (and then at most [`MAX_FILE_BYTES`]).
use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::time::Duration;

use bollard::{
    Docker, errors::Error as BollardError, query_parameters::DownloadFromContainerOptionsBuilder,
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

pub(super) enum Operation {
    List,
    Read,
}

pub(super) struct Request {
    container: String,
    path: String,
    operation: Operation,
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
        if !inventory.contains_key(target) {
            return Err(BackendError::NotFound(target.clone()));
        }
        let path = normalize_path(path).map_err(BackendError::Failed)?;
        Ok(Self {
            container: target.key.clone(),
            path,
            operation,
        })
    }

    pub async fn execute(self, docker: Docker) -> Result<ContainerFilesResponse, BackendError> {
        match self.operation {
            Operation::List => list_directory(&docker, &self.container, &self.path).await,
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

async fn list_directory(
    docker: &Docker,
    container: &str,
    path: &str,
) -> Result<ContainerFilesResponse, BackendError> {
    let path = normalize_path(path).map_err(BackendError::Failed)?;
    let future = async {
        let options = DownloadFromContainerOptionsBuilder::default()
            .path(&path)
            .build();
        let stream = docker
            .download_from_container(container, Some(options))
            .map_err(|error| transport_message(&error, &path));
        let listing = list_archive(stream, &path)
            .await
            .map_err(BackendError::Failed)?;
        Ok(ContainerFilesResponse::Listing(listing))
    };
    match tokio::time::timeout(OP_TIMEOUT, future).await {
        Ok(result) => result,
        Err(_) => Err(BackendError::Failed(format!(
            "Container directory request timed out: {path}"
        ))),
    }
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

struct ArchiveStream<S, B> {
    stream: Pin<Box<S>>,
    current: Option<B>,
    pos: usize,
}

impl<S, B> ArchiveStream<S, B>
where
    S: Stream<Item = Result<B, String>>,
    B: AsRef<[u8]>,
{
    fn new(stream: S) -> Self {
        Self {
            stream: Box::pin(stream),
            current: None,
            pos: 0,
        }
    }

    async fn next_chunk(&mut self) -> Result<Option<B>, String> {
        match self.stream.as_mut().next().await {
            Some(Ok(chunk)) => Ok(Some(chunk)),
            Some(Err(error)) => Err(error),
            None => Ok(None),
        }
    }

    async fn ensure_current(&mut self) -> Result<bool, String> {
        loop {
            if let Some(chunk) = self.current.as_ref()
                && self.pos < chunk.as_ref().len()
            {
                return Ok(true);
            }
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
    async fn read_exact(&mut self, mut n: usize) -> Result<Option<Vec<u8>>, String> {
        let mut out = Vec::with_capacity(n.min(64 * 1024));
        while n > 0 {
            if !self.ensure_current().await? {
                if out.is_empty() {
                    return Ok(None);
                }
                return Err("Container archive ended unexpectedly".into());
            }
            let (take, chunk_len) = {
                let chunk = self
                    .current
                    .as_ref()
                    .ok_or_else(|| "Container archive reader lost its chunk".to_owned())?;
                let bytes = chunk.as_ref();
                let available = bytes.len() - self.pos;
                let take = available.min(n);
                out.extend_from_slice(&bytes[self.pos..self.pos + take]);
                (take, bytes.len())
            };
            self.pos += take;
            n -= take;
            if self.pos >= chunk_len {
                self.current = None;
                self.pos = 0;
            }
        }
        Ok(Some(out))
    }

    async fn read_required(&mut self, n: usize) -> Result<Vec<u8>, String> {
        match self.read_exact(n).await? {
            Some(bytes) => Ok(bytes),
            None => Err("Container archive ended unexpectedly".into()),
        }
    }

    async fn skip(&mut self, mut n: u64) -> Result<(), String> {
        while n > 0 {
            if !self.ensure_current().await? {
                return Err("Container archive ended unexpectedly".into());
            }
            let (take, chunk_len) = {
                let chunk = self
                    .current
                    .as_ref()
                    .ok_or_else(|| "Container archive reader lost its chunk".to_owned())?;
                let bytes = chunk.as_ref();
                let available = (bytes.len() - self.pos) as u64;
                let take = available.min(n);
                (take, bytes.len() as u64)
            };
            self.pos += take as usize;
            n -= take;
            if self.pos as u64 >= chunk_len {
                self.current = None;
                self.pos = 0;
            }
        }
        Ok(())
    }

    async fn skip_padding(&mut self, size: u64) -> Result<(), String> {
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
) -> Result<Option<EntryHeader>, String>
where
    S: Stream<Item = Result<B, String>>,
    B: AsRef<[u8]>,
{
    loop {
        let Some(block) = reader.read_exact(BLOCK).await? else {
            return Ok(None);
        };
        let block: [u8; BLOCK] = block
            .try_into()
            .map_err(|_| "Container archive has a truncated header".to_owned())?;
        if block.iter().all(|&byte| byte == 0) {
            return Ok(None);
        }
        let header = parse_header(&block)?;
        match header.typeflag {
            b'x' => {
                if header.size > MAX_METADATA_BYTES {
                    reader.skip(header.size).await?;
                    reader.skip_padding(header.size).await?;
                    overrides.skip = true;
                } else {
                    let payload = read_metadata(reader, header.size).await?;
                    parse_pax_records(&payload, overrides)?;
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

async fn read_metadata<S, B>(reader: &mut ArchiveStream<S, B>, size: u64) -> Result<Vec<u8>, String>
where
    S: Stream<Item = Result<B, String>>,
    B: AsRef<[u8]>,
{
    if size > MAX_METADATA_BYTES {
        return Err("Container archive metadata is too large".into());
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

async fn list_archive<S, B>(stream: S, requested: &str) -> Result<ContainerListing, String>
where
    S: Stream<Item = Result<B, String>>,
    B: AsRef<[u8]>,
{
    let is_root = requested == "/";
    let root = requested_segments(requested);
    let basename = root.last().map(String::as_str);
    let has_base_variant = !is_root && root.len() > 1;
    let mut relative = ChildCollector::new();
    let mut full = ChildCollector::new();
    let mut base = has_base_variant.then(ChildCollector::new);
    let mut saw_relative_marker = false;
    let mut saw_unprefixed = false;
    let mut saw_full = false;
    let mut saw_base = false;
    let mut full_root_not_dir = false;
    let mut base_root_not_dir = false;
    let mut reader = ArchiveStream::new(stream);
    let mut overrides = PendingOverrides::default();

    while let Some(header) = next_entry(&mut reader, &mut overrides).await? {
        let kind = entry_kind(header.typeflag);
        if header.name == "." || header.name.starts_with("./") {
            saw_relative_marker = true;
        }
        if let Some(segments) = archive_segments(&header.name) {
            if is_root {
                if segments.len() == 1 {
                    relative.add(
                        requested,
                        &segments[0],
                        kind,
                        header.size,
                        &header.link_name,
                    );
                }
            } else if !segments.is_empty() {
                let starts_full = segments.len() >= root.len()
                    && segments
                        .iter()
                        .zip(&root)
                        .all(|(segment, root_segment)| segment == root_segment);
                let starts_base = has_base_variant
                    && basename.is_some_and(|base| {
                        segments.first().is_some_and(|segment| segment == base)
                    });
                if !starts_full && !starts_base {
                    saw_unprefixed = true;
                }
                if segments.len() == 1 {
                    relative.add(
                        requested,
                        &segments[0],
                        kind,
                        header.size,
                        &header.link_name,
                    );
                }
                if starts_full {
                    saw_full = true;
                    if segments.len() == root.len() {
                        if kind != ContainerEntryKind::Directory {
                            full_root_not_dir = true;
                        }
                    } else if segments.len() == root.len() + 1 {
                        full.add(
                            requested,
                            &segments[root.len()],
                            kind,
                            header.size,
                            &header.link_name,
                        );
                    }
                } else if starts_base {
                    saw_base = true;
                    if segments.len() == 1 {
                        if kind != ContainerEntryKind::Directory {
                            base_root_not_dir = true;
                        }
                    } else if segments.len() == 2
                        && let Some(collector) = base.as_mut()
                    {
                        collector.add(
                            requested,
                            &segments[1],
                            kind,
                            header.size,
                            &header.link_name,
                        );
                    }
                }
            }
        }
        reader.skip(header.size).await?;
        reader.skip_padding(header.size).await?;
    }

    let (listing, root_not_dir) = if is_root || saw_relative_marker || saw_unprefixed {
        (relative.finish(requested), false)
    } else if saw_full {
        (full.finish(requested), full_root_not_dir)
    } else if has_base_variant && saw_base {
        (
            base.unwrap_or_else(ChildCollector::new).finish(requested),
            base_root_not_dir,
        )
    } else {
        (relative.finish(requested), false)
    };
    if root_not_dir {
        return Err(format!("Path is not a directory: {requested}"));
    }
    Ok(listing)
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

    while let Some(header) = next_entry(&mut reader, &mut overrides).await? {
        let matches = archive_segments(&header.name)
            .is_some_and(|segments| is_requested_file(&segments, &root));
        if !matches {
            reader.skip(header.size).await?;
            reader.skip_padding(header.size).await?;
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
                let bytes = reader.read_required(take).await?;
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
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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
        assert!(Request::new(&container, "/app//", Operation::List, &inventory).is_ok());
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

        let listing = list_directory(&docker, "c1", "/app//").await.unwrap();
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

        let err = list_directory(&docker, "c1", "/missing").await.unwrap_err();
        assert!(matches!(err, BackendError::Failed(message) if message.contains("not found")));
        let err = read_file(&docker, "c1", "/app/missing").await.unwrap_err();
        assert!(matches!(err, BackendError::Failed(message) if message.contains("not found")));

        server.abort();
    }
}
