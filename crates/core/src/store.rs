//! In-memory store of the unified resource tree, fed by [`BackendEvent`]s.
//!
//! All methods are synchronous and callable from any thread. Views subscribe to
//! [`StoreChange`] notifications and re-read what they display. A subscriber that falls
//! behind receives `RecvError::Lagged`; on that error the view must do a full re-read
//! instead of relying on individual notifications.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use parking_lot::RwLock;
use tokio::sync::{broadcast, mpsc};

use crate::event::{
    BackendError, BackendEvent, ComposeFile, ConnState, ContainerFilesResponse, DiskUsageReport,
    LifecycleEvent, LogLine, PruneReport, ResourceSnapshot, StatsSample,
};
use crate::health::HealthClass;
use crate::ids::{BackendId, CommandId, ExecSessionId, ResourceId, ResourceKind};
use crate::security::ContainerPackageInventory;

#[derive(Debug, Clone)]
pub struct StoreConfig {
    pub log_cap: usize,
    pub stats_cap: usize,
    pub lifecycle_cap: usize,
    pub change_buffer: usize,
    /// Max stored command results; oldest evicted first.
    pub command_cap: usize,
    /// Max remembered removed ids (late Log/Stats/Lifecycle for them are ignored).
    pub tombstone_cap: usize,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            log_cap: 20_000,
            stats_cap: 600,
            lifecycle_cap: 128,
            change_buffer: 1024,
            command_cap: 1024,
            tombstone_cap: 4096,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum StoreChange {
    Upserted(ResourceId),
    Removed(ResourceId),
    Stats(ResourceId),
    Logs(ResourceId),
    Lifecycle(ResourceId),
    Connection(BackendId),
    CommandOutput(CommandId),
    CommandDone(CommandId),
    Exec(ExecSessionId),
}

/// A consistent read of one resource's log ring. Sequence numbers are store-wide
/// and increase in arrival order, even when timestamps repeat or go backwards.
#[derive(Debug, Clone, PartialEq)]
pub struct LogBatch {
    /// Pass this to the next read of this resource.
    pub cursor: u64,
    /// Discard cached entries before this sequence, or all entries if empty.
    pub oldest: Option<u64>,
    pub lines: Vec<(u64, LogLine)>,
}

/// Single-consumer inbox. A slow renderer must never silently lose escape sequences.
#[derive(Default)]
pub struct ExecBatch {
    pub bytes: Vec<u8>,
    pub closed: Option<Result<(), BackendError>>,
}

const EXEC_LIMIT: usize = 4 * 1024 * 1024;
const COMMAND_OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Default)]
struct Inner {
    compose: HashMap<CommandId, Vec<ComposeFile>>,
    container_configs: HashMap<CommandId, Option<crate::ContainerConfig>>,
    container_files: HashMap<CommandId, ContainerFilesResponse>,
    watched_container_files: HashSet<CommandId>,
    container_packages: HashMap<CommandId, ContainerPackageInventory>,
    watched_container_packages: HashSet<CommandId>,
    disk_usage: HashMap<CommandId, DiskUsageReport>,
    watched_disk_usage: HashSet<CommandId>,
    prune: HashMap<CommandId, PruneReport>,
    watched_prune: HashSet<CommandId>,
    command_output: HashMap<CommandId, Vec<u8>>,
    exec: HashMap<ExecSessionId, ExecBatch>,
    resources: HashMap<ResourceId, ResourceSnapshot>,
    first_seen: HashMap<ResourceId, u64>,
    roots: HashMap<BackendId, BTreeSet<(ResourceKind, String, ResourceId)>>,
    kinds: HashMap<(BackendId, ResourceKind), BTreeSet<(String, ResourceId)>>,
    /// parent -> children. The parent need not exist (yet).
    children: HashMap<ResourceId, BTreeSet<ResourceId>>,
    logs: HashMap<ResourceId, VecDeque<(u64, LogLine)>>,
    stats: HashMap<ResourceId, VecDeque<StatsSample>>,
    lifecycle: HashMap<ResourceId, VecDeque<LifecycleEvent>>,
    connections: BTreeMap<BackendId, ConnState>,
    commands: HashMap<CommandId, Result<(), BackendError>>,
    command_order: VecDeque<CommandId>,
    tombstones: HashSet<ResourceId>,
    tombstone_order: VecDeque<ResourceId>,
    version: u64,
}

impl Inner {
    fn index_resource(&mut self, snap: &ResourceSnapshot) {
        let id = &snap.id;
        if snap.parent.is_none() {
            self.roots.entry(id.backend.clone()).or_default().insert((
                id.kind,
                snap.name.clone(),
                id.clone(),
            ));
        }
        self.kinds
            .entry((id.backend.clone(), id.kind))
            .or_default()
            .insert((snap.name.clone(), id.clone()));
    }

    fn unindex_resource(&mut self, snap: &ResourceSnapshot) {
        let id = &snap.id;
        if let Some(set) = self.roots.get_mut(&id.backend) {
            set.remove(&(id.kind, snap.name.clone(), id.clone()));
            if set.is_empty() {
                self.roots.remove(&id.backend);
            }
        }
        let key = (id.backend.clone(), id.kind);
        if let Some(set) = self.kinds.get_mut(&key) {
            set.remove(&(snap.name.clone(), id.clone()));
            if set.is_empty() {
                self.kinds.remove(&key);
            }
        }
    }

    fn unindex(&mut self, parent: &ResourceId, child: &ResourceId) {
        if let Some(set) = self.children.get_mut(parent) {
            set.remove(child);
            if set.is_empty() {
                self.children.remove(parent);
            }
        }
    }

    /// All descendants of `id` (excluding `id`), depth first, cycle safe.
    fn descendants(&self, id: &ResourceId) -> Vec<ResourceId> {
        let mut out = Vec::new();
        let mut seen: HashSet<&ResourceId> = HashSet::new();
        seen.insert(id);
        let mut stack = vec![id];
        while let Some(cur) = stack.pop() {
            if let Some(kids) = self.children.get(cur) {
                for k in kids.iter().rev() {
                    if seen.insert(k) {
                        out.push(k.clone());
                        stack.push(k);
                    }
                }
            }
        }
        out
    }

    fn bury(&mut self, id: ResourceId, cap: usize) {
        if self.tombstones.insert(id.clone()) {
            self.tombstone_order.push_back(id);
            while self.tombstone_order.len() > cap.max(1) {
                if let Some(old) = self.tombstone_order.pop_front() {
                    self.tombstones.remove(&old);
                }
            }
        }
    }

    fn sorted(&self, mut ids: Vec<ResourceId>) -> Vec<ResourceId> {
        ids.sort_by(|a, b| {
            let name = |i: &ResourceId| self.resources.get(i).map(|r| r.name.clone());
            (a.kind, name(a), a).cmp(&(b.kind, name(b), b))
        });
        ids
    }
}

fn push_capped<T>(q: &mut VecDeque<T>, item: T, cap: usize) {
    q.push_back(item);
    while q.len() > cap {
        q.pop_front();
    }
}

#[derive(Clone)]
pub struct Store {
    inner: Arc<RwLock<Inner>>,
    changes: broadcast::Sender<StoreChange>,
    cfg: Arc<StoreConfig>,
}

impl Store {
    pub fn new(cfg: StoreConfig) -> Self {
        let (changes, _) = broadcast::channel(cfg.change_buffer.max(1));
        Self {
            inner: Arc::new(RwLock::new(Inner::default())),
            changes,
            cfg: Arc::new(cfg),
        }
    }

    /// Applies one event, bumps the version, then notifies subscribers.
    pub fn apply(&self, ev: BackendEvent) {
        let mut notes: Vec<StoreChange> = Vec::new();
        {
            let mut g = self.inner.write();
            self.apply_locked(&mut g, ev, &mut notes);
        }
        for n in notes {
            // No receivers is fine.
            let _ = self.changes.send(n);
        }
    }

    /// Applies all events under one write lock, then notifies subscribers. `Logs(id)`,
    /// `Stats(id)` and `Lifecycle(id)` are sent once per id per batch; other changes are kept in order.
    pub fn apply_batch(&self, events: impl IntoIterator<Item = BackendEvent>) {
        let mut notes: Vec<StoreChange> = Vec::new();
        {
            let mut g = self.inner.write();
            for ev in events {
                self.apply_locked(&mut g, ev, &mut notes);
            }
        }
        let mut seen: HashSet<StoreChange> = HashSet::new();
        for n in notes {
            if matches!(
                n,
                StoreChange::Logs(_)
                    | StoreChange::Stats(_)
                    | StoreChange::Lifecycle(_)
                    | StoreChange::CommandOutput(_)
            ) && !seen.insert(n.clone())
            {
                continue;
            }
            let _ = self.changes.send(n);
        }
    }

    fn apply_locked(&self, g: &mut Inner, ev: BackendEvent, notes: &mut Vec<StoreChange>) {
        {
            g.version += 1;
            match ev {
                BackendEvent::Upsert(snap) => {
                    let id = snap.id.clone();
                    g.first_seen.entry(id.clone()).or_insert(g.version);
                    let old = g.resources.remove(&id);
                    let old_parent = old.as_ref().and_then(|r| r.parent.clone());
                    if old.as_ref().is_none_or(|r| {
                        r.name != snap.name || r.parent.is_none() != snap.parent.is_none()
                    }) {
                        if let Some(old) = &old {
                            g.unindex_resource(old);
                        }
                        g.index_resource(&snap);
                    }
                    if old_parent != snap.parent {
                        if let Some(p) = old_parent {
                            g.unindex(&p, &id);
                        }
                        if let Some(p) = &snap.parent {
                            g.children.entry(p.clone()).or_default().insert(id.clone());
                        }
                    }
                    g.tombstones.remove(&id);
                    g.resources.insert(id.clone(), snap);
                    notes.push(StoreChange::Upserted(id));
                }
                BackendEvent::Removed(id) => {
                    let mut all = g.descendants(&id);
                    all.insert(0, id);
                    for rid in all {
                        g.first_seen.remove(&rid);
                        let existed = g.resources.remove(&rid);
                        if let Some(snap) = &existed {
                            g.unindex_resource(snap);
                        }
                        if let Some(parent) = existed.and_then(|r| r.parent) {
                            g.unindex(&parent, &rid);
                        }
                        g.children.remove(&rid);
                        g.logs.remove(&rid);
                        g.stats.remove(&rid);
                        g.lifecycle.remove(&rid);
                        g.bury(rid.clone(), self.cfg.tombstone_cap);
                        notes.push(StoreChange::Removed(rid));
                    }
                }
                BackendEvent::Stats(id, _)
                | BackendEvent::Log(id, _)
                | BackendEvent::Lifecycle(id, _)
                    if g.tombstones.contains(&id) =>
                {
                    tracing::trace!(?id, "ignoring late event for removed resource");
                }
                BackendEvent::Stats(id, sample) => {
                    let cap = self.cfg.stats_cap;
                    push_capped(g.stats.entry(id.clone()).or_default(), sample, cap);
                    notes.push(StoreChange::Stats(id));
                }
                BackendEvent::Log(id, line) => {
                    let cap = self.cfg.log_cap;
                    push_capped(
                        g.logs.entry(id.clone()).or_default(),
                        (g.version, line),
                        cap,
                    );
                    notes.push(StoreChange::Logs(id));
                }
                BackendEvent::Lifecycle(id, ev) => {
                    let cap = self.cfg.lifecycle_cap;
                    push_capped(g.lifecycle.entry(id.clone()).or_default(), ev, cap);
                    notes.push(StoreChange::Lifecycle(id));
                }
                BackendEvent::Connection(b, state) => {
                    g.connections.insert(b.clone(), state);
                    notes.push(StoreChange::Connection(b));
                }
                BackendEvent::ExecOutput(id, bytes) => {
                    if let Some(inbox) = g.exec.get_mut(&id)
                        && inbox.closed.is_none()
                    {
                        if bytes.len() > EXEC_LIMIT - inbox.bytes.len() {
                            inbox.closed = Some(Err(BackendError::Failed(
                                "Terminal output exceeded the display buffer".into(),
                            )));
                        } else {
                            inbox.bytes.extend(bytes);
                        }
                        notes.push(StoreChange::Exec(id));
                    }
                }
                BackendEvent::ExecClosed(id, result) => {
                    if let Some(inbox) = g.exec.get_mut(&id) {
                        inbox.closed.get_or_insert(result);
                        notes.push(StoreChange::Exec(id));
                    }
                }
                BackendEvent::ComposeFiles(id, files) => {
                    // The following CommandDone wakes the view. Ignore unwatched reads.
                    if let Some(slot) = g.compose.get_mut(&id) {
                        *slot = files;
                    }
                }
                BackendEvent::ContainerConfig(id, config) => {
                    if let Some(slot) = g.container_configs.get_mut(&id) {
                        *slot = Some(config);
                    }
                }
                BackendEvent::ContainerFiles(id, data) => {
                    // The following CommandDone wakes the view. Ignore unwatched reads.
                    if g.watched_container_files.contains(&id) {
                        g.container_files.insert(id, data);
                    }
                }
                BackendEvent::ContainerPackages(id, inv) => {
                    if g.watched_container_packages.contains(&id) {
                        g.container_packages.insert(id, inv);
                    }
                }
                BackendEvent::DiskUsage(id, report) => {
                    if g.watched_disk_usage.contains(&id) {
                        g.disk_usage.insert(id, report);
                    }
                }
                BackendEvent::Pruned(id, report) => {
                    if g.watched_prune.contains(&id) {
                        g.prune.insert(id, report);
                    }
                }
                BackendEvent::CommandOutput(id, bytes) => {
                    if let Some(buf) = g.command_output.get_mut(&id)
                        && !bytes.is_empty()
                    {
                        let remaining = COMMAND_OUTPUT_LIMIT.saturating_sub(buf.len());
                        if remaining > 0 {
                            let take = bytes.len().min(remaining);
                            buf.extend_from_slice(&bytes[..take]);
                            notes.push(StoreChange::CommandOutput(id));
                        }
                    }
                }
                BackendEvent::CommandDone(id, res) => {
                    if g.commands.insert(id, res).is_none() {
                        g.command_order.push_back(id);
                        while g.command_order.len() > self.cfg.command_cap.max(1) {
                            if let Some(old) = g.command_order.pop_front() {
                                g.commands.remove(&old);
                            }
                        }
                    }
                    notes.push(StoreChange::CommandDone(id));
                }
            }
        }
    }

    /// Store version when this resource appeared. Stable across updates, but
    /// changes on removal and re-addition even if a subscriber missed both.
    pub fn first_seen_version(&self, id: &ResourceId) -> Option<u64> {
        self.inner.read().first_seen.get(id).copied()
    }

    pub fn get(&self, id: &ResourceId) -> Option<ResourceSnapshot> {
        self.inner.read().resources.get(id).cloned()
    }

    /// Children of `parent` that exist, sorted by (kind, name).
    pub fn children(&self, parent: &ResourceId) -> Vec<ResourceId> {
        let g = self.inner.read();
        let ids = g
            .children
            .get(parent)
            .map(|s| {
                s.iter()
                    .filter(|i| g.resources.contains_key(i))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        g.sorted(ids)
    }

    /// Resources of `backend` without a parent, sorted by (kind, name).
    pub fn roots(&self, backend: &BackendId) -> Vec<ResourceId> {
        let g = self.inner.read();
        g.roots
            .get(backend)
            .into_iter()
            .flatten()
            .map(|(_, _, id)| id.clone())
            .collect()
    }

    pub fn by_kind(&self, backend: &BackendId, kind: ResourceKind) -> Vec<ResourceId> {
        let g = self.inner.read();
        g.kinds
            .get(&(backend.clone(), kind))
            .into_iter()
            .flatten()
            .map(|(_, id)| id.clone())
            .collect()
    }

    /// Backends known through resources or connection state.
    pub fn backends(&self) -> Vec<BackendId> {
        let g = self.inner.read();
        let mut set: BTreeSet<BackendId> = g.connections.keys().cloned().collect();
        set.extend(g.resources.keys().map(|i| i.backend.clone()));
        set.into_iter().collect()
    }

    pub fn connection(&self, backend: &BackendId) -> Option<ConnState> {
        self.inner.read().connections.get(backend).cloned()
    }

    /// Clears all state associated with `backend` and notifies subscribers.
    pub fn clear_backend(&self, backend: &BackendId) {
        {
            let mut g = self.inner.write();
            let ids: Vec<ResourceId> = g
                .resources
                .keys()
                .filter(|id| id.backend == *backend)
                .cloned()
                .collect();
            for rid in &ids {
                g.resources.remove(rid);
                g.first_seen.remove(rid);
                g.children.remove(rid);
                g.logs.remove(rid);
                g.stats.remove(rid);
                g.lifecycle.remove(rid);
                g.tombstones.remove(rid);
            }
            g.tombstone_order.retain(|id| id.backend != *backend);
            g.roots.remove(backend);
            g.kinds.retain(|(b, _), _| b != backend);
            g.children.retain(|parent, _| parent.backend != *backend);
            g.connections.remove(backend);
            g.compose.clear();
            g.container_files.clear();
            g.watched_container_files.clear();
            g.container_packages.clear();
            g.watched_container_packages.clear();
            g.disk_usage.clear();
            g.watched_disk_usage.clear();
            g.prune.clear();
            g.watched_prune.clear();
            g.command_output.clear();
            g.exec.clear();
            g.version += 1;
        }
        let _ = self.changes.send(StoreChange::Connection(backend.clone()));
    }

    /// Log lines of one resource, oldest first.
    pub fn logs(&self, id: &ResourceId) -> Vec<LogLine> {
        let g = self.inner.read();
        g.logs
            .get(id)
            .map(|q| q.iter().map(|(_, l)| l.clone()).collect())
            .unwrap_or_default()
    }

    /// Start with zero. Only retained entries strictly after the cursor are cloned.
    pub fn logs_after(&self, id: &ResourceId, cursor: u64) -> LogBatch {
        let g = self.inner.read();
        let q = g.logs.get(id);
        LogBatch {
            cursor: g.version,
            oldest: q.and_then(|q| q.front()).map(|(seq, _)| *seq),
            lines: q
                .map(|q| {
                    let start = q.partition_point(|(seq, _)| *seq <= cursor);
                    q.range(start..).cloned().collect()
                })
                .unwrap_or_default(),
        }
    }

    /// Logs of the resource and all its descendants merged, sorted by time (stable).
    pub fn logs_subtree(&self, id: &ResourceId) -> Vec<(ResourceId, LogLine)> {
        let g = self.inner.read();
        let mut ids = vec![id.clone()];
        ids.extend(g.descendants(id));
        let mut out: Vec<(ResourceId, LogLine)> = Vec::new();
        for rid in ids {
            if let Some(q) = g.logs.get(&rid) {
                out.extend(q.iter().map(|(_, l)| (rid.clone(), l.clone())));
            }
        }
        out.sort_by_key(|(_, l)| l.at);
        out
    }

    pub fn stats(&self, id: &ResourceId) -> Vec<StatsSample> {
        let g = self.inner.read();
        g.stats
            .get(id)
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn stats_peak_mem(&self, id: &ResourceId) -> Option<u64> {
        let g = self.inner.read();
        g.stats.get(id)?.iter().map(|s| s.mem_bytes).max()
    }

    pub fn latest_stats(&self, id: &ResourceId) -> Option<StatsSample> {
        let g = self.inner.read();
        g.stats.get(id)?.back().cloned()
    }

    /// Lifecycle events of one resource, oldest first.
    pub fn lifecycle(&self, id: &ResourceId) -> Vec<LifecycleEvent> {
        let g = self.inner.read();
        g.lifecycle
            .get(id)
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn counts_by_health(
        &self,
        backend: &BackendId,
        kind: ResourceKind,
    ) -> BTreeMap<HealthClass, usize> {
        let g = self.inner.read();
        let mut out = BTreeMap::new();
        for r in g.resources.values() {
            if &r.id.backend == backend && r.id.kind == kind {
                *out.entry(r.health.class()).or_insert(0) += 1;
            }
        }
        out
    }

    /// Register a per-command inbox before dispatching ReadCompose so its files are retained.
    pub fn watch_compose(&self, id: CommandId) {
        self.inner.write().compose.insert(id, Vec::new());
    }

    /// Consume and return the Compose files buffered for `id`, if any.
    pub fn take_compose(&self, id: CommandId) -> Vec<ComposeFile> {
        self.inner.write().compose.remove(&id).unwrap_or_default()
    }

    /// Discard a watched Compose inbox without consuming its files.
    pub fn forget_compose(&self, id: CommandId) {
        self.inner.write().compose.remove(&id);
    }

    /// Only retain a sensitive configuration while its editor is waiting for it.
    pub fn watch_container_config(&self, id: CommandId) {
        self.inner.write().container_configs.insert(id, None);
    }

    pub fn take_container_config(&self, id: CommandId) -> Option<crate::ContainerConfig> {
        self.inner.write().container_configs.remove(&id).flatten()
    }

    /// Register a per-command inbox before dispatching a container file request.
    pub fn watch_container_files(&self, id: CommandId) {
        let mut inner = self.inner.write();
        inner.container_files.remove(&id);
        inner.watched_container_files.insert(id);
    }

    /// Consume and return the container files response buffered for `id`, if any.
    pub fn take_container_files(&self, id: CommandId) -> Option<ContainerFilesResponse> {
        let mut inner = self.inner.write();
        inner.watched_container_files.remove(&id);
        inner.container_files.remove(&id)
    }

    /// Discard a watched container files inbox without consuming its response.
    pub fn forget_container_files(&self, id: CommandId) {
        let mut inner = self.inner.write();
        inner.watched_container_files.remove(&id);
        inner.container_files.remove(&id);
    }

    /// Register a per-command inbox before dispatching a container package inspection.
    pub fn watch_container_packages(&self, id: CommandId) {
        let mut inner = self.inner.write();
        inner.container_packages.remove(&id);
        inner.watched_container_packages.insert(id);
    }

    /// Consume and return the container package inventory buffered for `id`, if any.
    pub fn take_container_packages(&self, id: CommandId) -> Option<ContainerPackageInventory> {
        let mut inner = self.inner.write();
        inner.watched_container_packages.remove(&id);
        inner.container_packages.remove(&id)
    }

    /// Discard a watched container packages inbox without consuming its inventory.
    pub fn forget_container_packages(&self, id: CommandId) {
        let mut inner = self.inner.write();
        inner.watched_container_packages.remove(&id);
        inner.container_packages.remove(&id);
    }

    /// Register a per-command inbox before dispatching a disk usage query.
    pub fn watch_disk_usage(&self, id: CommandId) {
        let mut inner = self.inner.write();
        inner.disk_usage.remove(&id);
        inner.watched_disk_usage.insert(id);
    }

    /// Consume and return the disk usage report buffered for `id`, if any.
    pub fn take_disk_usage(&self, id: CommandId) -> Option<DiskUsageReport> {
        let mut inner = self.inner.write();
        inner.watched_disk_usage.remove(&id);
        inner.disk_usage.remove(&id)
    }

    /// Discard a watched disk usage inbox without consuming its report.
    pub fn forget_disk_usage(&self, id: CommandId) {
        let mut inner = self.inner.write();
        inner.watched_disk_usage.remove(&id);
        inner.disk_usage.remove(&id);
    }

    /// Register a per-command inbox before dispatching a prune.
    pub fn watch_prune(&self, id: CommandId) {
        let mut inner = self.inner.write();
        inner.prune.remove(&id);
        inner.watched_prune.insert(id);
    }

    /// Consume and return the prune report buffered for `id`, if any.
    pub fn take_prune(&self, id: CommandId) -> Option<PruneReport> {
        let mut inner = self.inner.write();
        inner.watched_prune.remove(&id);
        inner.prune.remove(&id)
    }

    /// Discard a watched prune inbox without consuming its report.
    pub fn forget_prune(&self, id: CommandId) {
        let mut inner = self.inner.write();
        inner.watched_prune.remove(&id);
        inner.prune.remove(&id);
    }

    /// Register a per-command output buffer before dispatching a command so live output is retained.
    pub fn watch_command_output(&self, id: CommandId) {
        self.inner.write().command_output.entry(id).or_default();
    }

    /// Drain buffered output bytes for `id` while keeping its inbox registered.
    pub fn take_command_output(&self, id: CommandId) -> Option<Vec<u8>> {
        let mut inner = self.inner.write();
        let buf = inner.command_output.get_mut(&id)?;
        Some(std::mem::take(buf))
    }

    /// Discard a watched command output inbox.
    pub fn forget_command_output(&self, id: CommandId) {
        self.inner.write().command_output.remove(&id);
    }

    pub fn command_result(&self, id: CommandId) -> Option<Result<(), BackendError>> {
        self.inner.read().commands.get(&id).cloned()
    }

    /// Monotonic counter bumped on every applied event.
    pub fn version(&self) -> u64 {
        self.inner.read().version
    }

    /// Register before dispatching Exec so even an immediate prompt is retained.
    pub fn watch_exec(&self, id: ExecSessionId) {
        self.inner.write().exec.entry(id).or_default();
    }

    /// Drain bytes independently of broadcast delivery. Closure consumes the inbox.
    pub fn take_exec(&self, id: ExecSessionId) -> Option<ExecBatch> {
        let mut inner = self.inner.write();
        let inbox = inner.exec.get_mut(&id)?;
        if inbox.closed.is_some() {
            inner.exec.remove(&id)
        } else {
            Some(std::mem::take(inbox))
        }
    }

    pub fn forget_exec(&self, id: ExecSessionId) {
        self.inner.write().exec.remove(&id);
    }

    /// Subscribes to change notifications. On `RecvError::Lagged` do a full re-read.
    pub fn subscribe(&self) -> broadcast::Receiver<StoreChange> {
        self.changes.subscribe()
    }
}

/// Applies events from `rx` to `store` until the channel closes.
pub async fn pump(store: Store, mut rx: mpsc::Receiver<BackendEvent>) {
    while let Some(first) = rx.recv().await {
        let mut batch = vec![first];
        while batch.len() < 257 {
            match rx.try_recv() {
                Ok(ev) => batch.push(ev),
                Err(_) => break,
            }
        }
        store.apply_batch(batch);
    }
    tracing::debug!("store pump finished: event channel closed");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{LogLevel, LogStream};
    use crate::health::Health;
    use pretty_assertions::assert_eq;
    use tokio::sync::broadcast::error::RecvError;

    fn bid() -> BackendId {
        BackendId("docker:local".into())
    }

    fn rid(kind: ResourceKind, key: &str) -> ResourceId {
        ResourceId::new(&bid(), kind, key)
    }

    fn snap(
        kind: ResourceKind,
        key: &str,
        parent: Option<&ResourceId>,
        health: Health,
    ) -> ResourceSnapshot {
        ResourceSnapshot {
            id: rid(kind, key),
            parent: parent.cloned(),
            name: key.to_string(),
            health,
            labels: BTreeMap::new(),
            detail: serde_json::Value::Null,
        }
    }

    fn at(sec: i64) -> jiff::Timestamp {
        jiff::Timestamp::from_second(sec).unwrap()
    }

    fn line(sec: i64, text: &str) -> LogLine {
        LogLine {
            at: at(sec),
            stream: LogStream::Stdout,
            level: LogLevel::Info,
            tag: None,
            text: text.into(),
        }
    }

    fn sample(sec: i64, mem: u64) -> StatsSample {
        StatsSample {
            at: at(sec),
            cpu_percent: 1.0,
            mem_bytes: mem,
            mem_limit_bytes: None,
            net_rx_bytes: 0,
            net_tx_bytes: 0,
        }
    }

    fn store() -> Store {
        Store::new(StoreConfig::default())
    }

    /// project -> svc -> container
    fn tree(s: &Store) -> (ResourceId, ResourceId, ResourceId) {
        let p = snap(ResourceKind::ComposeProject, "proj", None, Health::Running);
        let sv = snap(
            ResourceKind::ComposeService,
            "proj/api",
            Some(&p.id),
            Health::Healthy,
        );
        let c = snap(ResourceKind::Container, "c1", Some(&sv.id), Health::Healthy);
        let ids = (p.id.clone(), sv.id.clone(), c.id.clone());
        for x in [p, sv, c] {
            s.apply(BackendEvent::Upsert(x));
        }
        ids
    }

    #[test]
    fn get_children_roots() {
        let s = store();
        let (p, sv, c) = tree(&s);
        assert_eq!(s.get(&c).unwrap().name, "c1");
        assert_eq!(s.roots(&bid()), vec![p.clone()]);
        assert_eq!(s.children(&p), vec![sv.clone()]);
        assert_eq!(s.children(&sv), vec![c.clone()]);
        assert_eq!(s.by_kind(&bid(), ResourceKind::Container), vec![c]);
        assert_eq!(s.backends(), vec![bid()]);
        assert_eq!(s.version(), 3);
    }

    #[test]
    fn children_sorted_by_kind_then_name() {
        let s = store();
        let p = snap(ResourceKind::Namespace, "ns", None, Health::Running);
        s.apply(BackendEvent::Upsert(p.clone()));
        for (k, n) in [
            (ResourceKind::Pod, "b"),
            (ResourceKind::Deployment, "z"),
            (ResourceKind::Pod, "a"),
        ] {
            s.apply(BackendEvent::Upsert(snap(
                k,
                n,
                Some(&p.id),
                Health::Running,
            )));
        }
        let keys: Vec<_> = s.children(&p.id).into_iter().map(|i| i.key).collect();
        assert_eq!(keys, vec!["z", "a", "b"]);
    }

    #[test]
    fn reparent_moves_in_index() {
        let s = store();
        let (p, sv, c) = tree(&s);
        let other = snap(
            ResourceKind::ComposeService,
            "proj/web",
            Some(&p),
            Health::Running,
        );
        s.apply(BackendEvent::Upsert(other.clone()));
        let mut moved = s.get(&c).unwrap();
        moved.parent = Some(other.id.clone());
        s.apply(BackendEvent::Upsert(moved));
        assert_eq!(s.children(&sv), vec![]);
        assert_eq!(s.children(&other.id), vec![c]);
    }

    #[test]
    fn child_before_parent() {
        let s = store();
        let p = rid(ResourceKind::ComposeProject, "late");
        let c = snap(ResourceKind::Container, "c", Some(&p), Health::Running);
        s.apply(BackendEvent::Upsert(c.clone()));
        assert_eq!(s.children(&p), vec![c.id.clone()]);
        s.apply(BackendEvent::Upsert(snap(
            ResourceKind::ComposeProject,
            "late",
            None,
            Health::Running,
        )));
        assert_eq!(s.roots(&bid()), vec![p.clone()]);
        assert_eq!(s.children(&p), vec![c.id]);
    }

    #[test]
    fn remove_cascades() {
        let s = store();
        let (p, sv, c) = tree(&s);
        s.apply(BackendEvent::Log(c.clone(), line(1, "x")));
        s.apply(BackendEvent::Stats(c.clone(), sample(1, 5)));
        let mut rx = s.subscribe();
        s.apply(BackendEvent::Removed(sv.clone()));
        assert!(s.get(&sv).is_none());
        assert!(s.get(&c).is_none());
        assert!(s.get(&p).is_some());
        assert_eq!(s.children(&p), vec![]);
        assert_eq!(s.logs(&c), vec![]);
        assert_eq!(s.stats(&c), vec![]);
        assert_eq!(s.stats_peak_mem(&c), None);
        let mut removed = vec![];
        while let Ok(ch) = rx.try_recv() {
            removed.push(ch);
        }
        assert_eq!(
            removed,
            vec![StoreChange::Removed(sv), StoreChange::Removed(c)]
        );
    }

    #[test]
    fn cursor_survives_eviction_removal_and_reuse() {
        let s = Store::new(StoreConfig {
            log_cap: 2,
            ..Default::default()
        });
        let c = snap(ResourceKind::Container, "c", None, Health::Running);
        let id = &c.id;
        let append = |text| s.apply(BackendEvent::Log(id.clone(), line(1, text)));
        append("a");
        let first = s.logs_after(id, 0);
        assert_eq!(first.lines.len(), 1);
        assert!(s.logs_after(id, first.cursor).lines.is_empty());
        append("b");
        append("c");
        append("d");
        let next = s.logs_after(id, first.cursor);
        assert_eq!(next.oldest, Some(next.lines[0].0));
        assert_eq!(
            next.lines
                .iter()
                .map(|(_, l)| l.text.as_str())
                .collect::<Vec<_>>(),
            ["c", "d"]
        );
        s.apply(BackendEvent::Removed(id.clone()));
        assert_eq!(s.logs_after(id, next.cursor).oldest, None);
        s.apply(BackendEvent::Upsert(c.clone()));
        append("e");
        assert_eq!(s.logs_after(id, next.cursor).lines[0].1.text, "e");
    }

    #[test]
    fn log_cap() {
        let s = Store::new(StoreConfig {
            log_cap: 3,
            ..StoreConfig::default()
        });
        let id = rid(ResourceKind::Container, "c");
        for i in 0..5 {
            s.apply(BackendEvent::Log(id.clone(), line(i, &i.to_string())));
        }
        let texts: Vec<_> = s.logs(&id).into_iter().map(|l| l.text).collect();
        assert_eq!(texts, vec!["2", "3", "4"]);
    }

    #[test]
    fn stats_cap_and_peak() {
        let s = Store::new(StoreConfig {
            stats_cap: 3,
            ..StoreConfig::default()
        });
        let id = rid(ResourceKind::Container, "c");
        for (i, m) in [100u64, 900, 200, 300, 400].into_iter().enumerate() {
            s.apply(BackendEvent::Stats(id.clone(), sample(i as i64, m)));
        }
        assert_eq!(s.stats(&id).len(), 3);
        // 900 has been evicted from the ring.
        assert_eq!(s.stats_peak_mem(&id), Some(400));
        assert_eq!(s.latest_stats(&id).unwrap().mem_bytes, 400);
    }

    #[test]
    fn peak_mem_within_cap() {
        let s = store();
        let id = rid(ResourceKind::Container, "c");
        for (i, m) in [100u64, 900, 200].into_iter().enumerate() {
            s.apply(BackendEvent::Stats(id.clone(), sample(i as i64, m)));
        }
        assert_eq!(s.stats_peak_mem(&id), Some(900));
    }

    #[tokio::test]
    async fn subscription_in_order() {
        let s = store();
        let mut rx = s.subscribe();
        let c = snap(ResourceKind::Container, "c", None, Health::Running);
        s.apply(BackendEvent::Upsert(c.clone()));
        s.apply(BackendEvent::Log(c.id.clone(), line(1, "a")));
        s.apply(BackendEvent::Stats(c.id.clone(), sample(1, 1)));
        s.apply(BackendEvent::Connection(bid(), ConnState::Connecting));
        s.apply(BackendEvent::CommandDone(CommandId(1), Ok(())));
        s.apply(BackendEvent::Removed(c.id.clone()));
        let want = vec![
            StoreChange::Upserted(c.id.clone()),
            StoreChange::Logs(c.id.clone()),
            StoreChange::Stats(c.id.clone()),
            StoreChange::Connection(bid()),
            StoreChange::CommandDone(CommandId(1)),
            StoreChange::Removed(c.id),
        ];
        for w in want {
            assert_eq!(rx.recv().await.unwrap(), w);
        }
    }

    #[tokio::test]
    async fn lagged_receiver() {
        let s = Store::new(StoreConfig {
            change_buffer: 2,
            ..StoreConfig::default()
        });
        let mut rx = s.subscribe();
        let id = rid(ResourceKind::Container, "c");
        for i in 0..10 {
            s.apply(BackendEvent::Log(id.clone(), line(i, "x")));
        }
        assert!(matches!(rx.recv().await, Err(RecvError::Lagged(_))));
        // Full re-read still works.
        assert_eq!(s.logs(&id).len(), 10);
    }

    #[test]
    fn logs_subtree_merge_order() {
        let s = store();
        let (p, sv, c) = tree(&s);
        s.apply(BackendEvent::Log(c.clone(), line(5, "c-5")));
        s.apply(BackendEvent::Log(sv.clone(), line(3, "sv-3")));
        s.apply(BackendEvent::Log(p.clone(), line(7, "p-7")));
        s.apply(BackendEvent::Log(c.clone(), line(3, "c-3")));
        let got: Vec<_> = s
            .logs_subtree(&p)
            .into_iter()
            .map(|(_, l)| l.text)
            .collect();
        // Equal timestamps keep resource-first order (sv before c).
        assert_eq!(got, vec!["sv-3", "c-3", "c-5", "p-7"]);
        let got: Vec<_> = s
            .logs_subtree(&sv)
            .into_iter()
            .map(|(i, _)| i.key)
            .collect();
        assert_eq!(got, vec!["proj/api", "c1", "c1"]);
    }

    #[test]
    fn counts_by_health() {
        let s = store();
        for (k, h) in [
            ("a", Health::Running),
            ("b", Health::Healthy),
            ("c", Health::Restarting),
            (
                "d",
                Health::Exited {
                    code: 1,
                    oom: false,
                },
            ),
            ("e", Health::Unknown),
        ] {
            s.apply(BackendEvent::Upsert(snap(
                ResourceKind::Container,
                k,
                None,
                h,
            )));
        }
        s.apply(BackendEvent::Upsert(snap(
            ResourceKind::Image,
            "i",
            None,
            Health::Unknown,
        )));
        let counts = s.counts_by_health(&bid(), ResourceKind::Container);
        assert_eq!(
            counts,
            BTreeMap::from([
                (HealthClass::Ok, 2),
                (HealthClass::Warn, 1),
                (HealthClass::Error, 1),
                (HealthClass::Neutral, 1),
            ])
        );
    }

    #[test]
    fn command_result_and_connection() {
        let s = store();
        assert_eq!(s.command_result(CommandId(1)), None);
        s.apply(BackendEvent::CommandDone(CommandId(1), Ok(())));
        s.apply(BackendEvent::CommandDone(
            CommandId(2),
            Err(BackendError::Disconnected),
        ));
        assert_eq!(s.command_result(CommandId(1)), Some(Ok(())));
        assert_eq!(
            s.command_result(CommandId(2)),
            Some(Err(BackendError::Disconnected))
        );
        assert_eq!(s.connection(&bid()), None);
        s.apply(BackendEvent::Connection(bid(), ConnState::Connecting));
        assert_eq!(s.connection(&bid()), Some(ConnState::Connecting));
    }

    #[test]
    fn command_results_capped() {
        let s = Store::new(StoreConfig {
            command_cap: 3,
            ..StoreConfig::default()
        });
        for i in 0..5 {
            s.apply(BackendEvent::CommandDone(CommandId(i), Ok(())));
        }
        assert_eq!(s.command_result(CommandId(0)), None);
        assert_eq!(s.command_result(CommandId(1)), None);
        for i in 2..5 {
            assert_eq!(s.command_result(CommandId(i)), Some(Ok(())));
        }
    }

    #[test]
    fn late_events_after_removed_ignored() {
        let s = store();
        let c = snap(ResourceKind::Container, "c", None, Health::Running);
        s.apply(BackendEvent::Upsert(c.clone()));
        s.apply(BackendEvent::Removed(c.id.clone()));
        s.apply(BackendEvent::Log(c.id.clone(), line(1, "late")));
        s.apply(BackendEvent::Stats(c.id.clone(), sample(1, 1)));
        assert_eq!(s.logs(&c.id), vec![]);
        assert_eq!(s.stats(&c.id), vec![]);
        // Re-upsert clears the tombstone.
        s.apply(BackendEvent::Upsert(c.clone()));
        s.apply(BackendEvent::Log(c.id.clone(), line(2, "new")));
        s.apply(BackendEvent::Stats(c.id.clone(), sample(2, 2)));
        assert_eq!(s.logs(&c.id).len(), 1);
        assert_eq!(s.stats(&c.id).len(), 1);
        // Never-seen ids are still stored.
        let n = rid(ResourceKind::Container, "never");
        s.apply(BackendEvent::Log(n.clone(), line(1, "x")));
        assert_eq!(s.logs(&n).len(), 1);
    }

    #[test]
    fn tombstones_capped() {
        let s = Store::new(StoreConfig {
            tombstone_cap: 2,
            ..StoreConfig::default()
        });
        let ids: Vec<_> = (0..3)
            .map(|i| rid(ResourceKind::Container, &format!("c{i}")))
            .collect();
        for id in &ids {
            s.apply(BackendEvent::Removed(id.clone()));
        }
        // Oldest tombstone evicted, so its logs are accepted again.
        s.apply(BackendEvent::Log(ids[0].clone(), line(1, "x")));
        s.apply(BackendEvent::Log(ids[2].clone(), line(1, "x")));
        assert_eq!(s.logs(&ids[0]).len(), 1);
        assert_eq!(s.logs(&ids[2]).len(), 0);
    }

    #[test]
    fn batch_dedups_logs_and_stats() {
        let s = store();
        let id = rid(ResourceKind::Container, "c");
        let mut rx = s.subscribe();
        let mut evs: Vec<_> = (0..100)
            .map(|i| BackendEvent::Log(id.clone(), line(i, "x")))
            .collect();
        evs.push(BackendEvent::Stats(id.clone(), sample(1, 1)));
        evs.push(BackendEvent::Stats(id.clone(), sample(2, 2)));
        evs.push(BackendEvent::CommandDone(CommandId(1), Ok(())));
        s.apply_batch(evs);
        assert_eq!(s.logs(&id).len(), 100);
        assert_eq!(s.stats(&id).len(), 2);
        assert_eq!(s.version(), 103);
        let mut got = vec![];
        while let Ok(ch) = rx.try_recv() {
            got.push(ch);
        }
        assert_eq!(
            got,
            vec![
                StoreChange::Logs(id.clone()),
                StoreChange::Stats(id),
                StoreChange::CommandDone(CommandId(1)),
            ]
        );
    }

    #[tokio::test]
    async fn pump_batches_and_applies_everything() {
        let s = store();
        let id = rid(ResourceKind::Container, "c");
        let (sink, rx) = crate::event::EventSink::channel(1000);
        for i in 0..600 {
            sink.send(BackendEvent::Log(id.clone(), line(i, "x")))
                .await
                .unwrap();
        }
        drop(sink);
        pump(s.clone(), rx).await;
        assert_eq!(s.logs(&id).len(), 600);
    }

    #[test]
    fn remove_self_parent_and_cycle() {
        let s = store();
        let a = rid(ResourceKind::Container, "a");
        s.apply(BackendEvent::Upsert(snap(
            ResourceKind::Container,
            "a",
            Some(&a),
            Health::Running,
        )));
        s.apply(BackendEvent::Removed(a.clone()));
        assert!(s.get(&a).is_none());

        let x = rid(ResourceKind::Container, "x");
        let y = rid(ResourceKind::Container, "y");
        s.apply(BackendEvent::Upsert(snap(
            ResourceKind::Container,
            "x",
            Some(&y),
            Health::Running,
        )));
        s.apply(BackendEvent::Upsert(snap(
            ResourceKind::Container,
            "y",
            Some(&x),
            Health::Running,
        )));
        s.apply(BackendEvent::Removed(x.clone()));
        assert!(s.get(&x).is_none());
        assert!(s.get(&y).is_none());
    }

    #[tokio::test]
    async fn pump_applies_until_closed() {
        let s = store();
        let (sink, rx) = crate::event::EventSink::channel(8);
        let h = tokio::spawn(pump(s.clone(), rx));
        sink.send(BackendEvent::Upsert(snap(
            ResourceKind::Container,
            "c",
            None,
            Health::Running,
        )))
        .await
        .unwrap();
        drop(sink);
        h.await.unwrap();
        assert!(s.get(&rid(ResourceKind::Container, "c")).is_some());
    }
}

#[cfg(test)]
mod resource_index_tests {
    use super::*;
    use crate::health::Health;

    fn snapshot(
        backend: &BackendId,
        kind: ResourceKind,
        key: &str,
        name: &str,
        parent: Option<ResourceId>,
    ) -> ResourceSnapshot {
        ResourceSnapshot {
            id: ResourceId::new(backend, kind, key),
            parent,
            name: name.into(),
            health: Health::Running,
            labels: Default::default(),
            detail: Default::default(),
        }
    }

    #[test]
    fn rename_reparent_cascade_and_backend_isolation() {
        let store = Store::new(StoreConfig::default());
        let a = BackendId("docker:a".into());
        let b = BackendId("docker:b".into());
        let project = snapshot(&a, ResourceKind::ComposeProject, "p", "project", None);
        let mut first = snapshot(&a, ResourceKind::Container, "1", "z", None);
        let second = snapshot(&a, ResourceKind::Container, "2", "m", None);
        let other = snapshot(&b, ResourceKind::Container, "3", "other", None);
        for snap in [&project, &first, &second, &other] {
            store.apply(BackendEvent::Upsert(snap.clone()));
        }
        assert_eq!(
            store.by_kind(&a, ResourceKind::Container),
            vec![second.id.clone(), first.id.clone()]
        );
        first.name = "a".into();
        store.apply(BackendEvent::Upsert(first.clone()));
        assert_eq!(
            store.by_kind(&a, ResourceKind::Container),
            vec![first.id.clone(), second.id.clone()]
        );
        assert_eq!(
            store.roots(&a),
            vec![first.id.clone(), second.id.clone(), project.id.clone()]
        );
        first.parent = Some(project.id.clone());
        store.apply(BackendEvent::Upsert(first.clone()));
        assert_eq!(store.roots(&a), vec![second.id.clone(), project.id.clone()]);
        assert_eq!(store.by_kind(&a, ResourceKind::Container).len(), 2);
        store.apply(BackendEvent::Removed(project.id));
        assert_eq!(
            store.by_kind(&a, ResourceKind::Container),
            vec![second.id.clone()]
        );
        assert_eq!(store.roots(&a), vec![second.id]);
        assert_eq!(
            store.by_kind(&b, ResourceKind::Container),
            vec![other.id.clone()]
        );
        assert_eq!(store.roots(&b), vec![other.id]);
    }
}

#[cfg(test)]
mod exec_tests {
    use super::*;
    #[test]
    fn exec_inboxes_preserve_order_and_ignore_late_bytes() {
        let store = Store::new(StoreConfig::default());
        let id = ExecSessionId(1);
        store.watch_exec(id);
        store.apply(BackendEvent::ExecOutput(id, vec![0x1b]));
        store.apply(BackendEvent::ExecOutput(id, b"[m".to_vec()));
        store.apply(BackendEvent::ExecClosed(id, Ok(())));
        store.apply(BackendEvent::ExecOutput(id, vec![0]));
        let batch = store.take_exec(id).unwrap();
        assert_eq!(batch.bytes, b"\x1b[m");
        assert_eq!(batch.closed, Some(Ok(())));
        assert!(store.take_exec(id).is_none());
        store.watch_exec(id);
        store.apply(BackendEvent::ExecOutput(id, vec![0; EXEC_LIMIT + 1]));
        assert!(matches!(store.take_exec(id).unwrap().closed, Some(Err(_))));
    }
}

#[cfg(test)]
mod compose_tests {
    use super::*;

    fn file(path: &str, source: &str) -> ComposeFile {
        ComposeFile {
            path: path.into(),
            source: Ok(source.into()),
        }
    }

    #[test]
    fn per_command_inboxes_handle_concurrent_fetches_and_cleanup() {
        let store = Store::new(StoreConfig::default());
        store.watch_compose(CommandId(1));
        store.watch_compose(CommandId(2));
        store.apply(BackendEvent::ComposeFiles(
            CommandId(2),
            vec![file("/b/compose.yaml", "b")],
        ));
        store.apply(BackendEvent::ComposeFiles(
            CommandId(1),
            vec![file("/a/compose.yaml", "a")],
        ));

        assert_eq!(
            store.take_compose(CommandId(1)),
            vec![file("/a/compose.yaml", "a")]
        );
        assert_eq!(
            store.take_compose(CommandId(2)),
            vec![file("/b/compose.yaml", "b")]
        );
        assert!(store.take_compose(CommandId(1)).is_empty());
        assert!(store.take_compose(CommandId(2)).is_empty());

        store.apply(BackendEvent::ComposeFiles(
            CommandId(3),
            vec![file("/c/compose.yaml", "c")],
        ));
        assert!(store.take_compose(CommandId(3)).is_empty());

        store.watch_compose(CommandId(4));
        store.watch_compose(CommandId(5));
        store.forget_compose(CommandId(4));
        store.apply(BackendEvent::ComposeFiles(
            CommandId(4),
            vec![file("/d/compose.yaml", "d")],
        ));
        store.apply(BackendEvent::ComposeFiles(
            CommandId(5),
            vec![file("/e/compose.yaml", "e")],
        ));
        assert!(store.take_compose(CommandId(4)).is_empty());
        assert_eq!(
            store.take_compose(CommandId(5)),
            vec![file("/e/compose.yaml", "e")]
        );
    }

    #[test]
    fn command_output_inboxes_drain_incrementally_cap_and_cleanup() {
        let store = Store::new(StoreConfig::default());
        let unwatched = CommandId(99);
        store.apply(BackendEvent::CommandOutput(unwatched, b"ignored".to_vec()));
        assert!(store.take_command_output(unwatched).is_none());

        let id = CommandId(100);
        store.watch_command_output(id);
        assert_eq!(store.take_command_output(id), Some(Vec::new()));

        let mut rx = store.subscribe();
        store.apply_batch([
            BackendEvent::CommandOutput(id, b"line 1\n".to_vec()),
            BackendEvent::CommandOutput(id, b"line 2\n".to_vec()),
        ]);
        assert_eq!(rx.try_recv().unwrap(), StoreChange::CommandOutput(id));
        assert!(rx.try_recv().is_err());

        assert_eq!(
            store.take_command_output(id),
            Some(b"line 1\nline 2\n".to_vec())
        );
        assert_eq!(store.take_command_output(id), Some(Vec::new()));

        store.apply(BackendEvent::CommandOutput(
            id,
            vec![b'x'; COMMAND_OUTPUT_LIMIT + 16],
        ));
        assert_eq!(
            store.take_command_output(id).unwrap().len(),
            COMMAND_OUTPUT_LIMIT
        );

        store.forget_command_output(id);
        store.apply(BackendEvent::CommandOutput(id, b"late".to_vec()));
        assert!(store.take_command_output(id).is_none());
    }
}

#[cfg(test)]
mod container_files_tests {
    use super::*;
    use crate::event::{ContainerEntry, ContainerEntryKind, ContainerListing};

    fn listing(path: &str) -> ContainerFilesResponse {
        ContainerFilesResponse::Listing(ContainerListing {
            path: path.into(),
            entries: vec![ContainerEntry {
                name: "readme.md".into(),
                path: format!("{path}/readme.md"),
                kind: ContainerEntryKind::File,
                size: 3,
                link_target: None,
            }],
            truncated: false,
            note: None,
        })
    }

    #[test]
    fn watched_container_files_inbox_is_consumed_and_unwatched_is_ignored() {
        let store = Store::new(StoreConfig::default());
        let unwatched = CommandId(9);
        store.apply(BackendEvent::ContainerFiles(unwatched, listing("/")));
        assert_eq!(store.take_container_files(unwatched), None);

        let id = CommandId(10);
        store.watch_container_files(id);
        let mut rx = store.subscribe();
        store.apply(BackendEvent::ContainerFiles(id, listing("/app")));
        assert!(rx.try_recv().is_err());
        store.apply(BackendEvent::CommandDone(id, Ok(())));
        assert_eq!(rx.try_recv().unwrap(), StoreChange::CommandDone(id));
        assert!(rx.try_recv().is_err());

        assert_eq!(store.take_container_files(id), Some(listing("/app")));
        assert_eq!(store.take_container_files(id), None);
        // A consumed inbox no longer accepts late responses.
        store.apply(BackendEvent::ContainerFiles(id, listing("/late")));
        assert_eq!(store.take_container_files(id), None);
    }

    #[test]
    fn forget_container_files_discards_pending_response_and_allows_reuse() {
        let store = Store::new(StoreConfig::default());
        let id = CommandId(11);
        store.watch_container_files(id);
        store.forget_container_files(id);
        store.apply(BackendEvent::ContainerFiles(id, listing("/ignored")));
        assert_eq!(store.take_container_files(id), None);

        // Watching the same id again replaces any previous buffered response.
        store.watch_container_files(id);
        store.apply(BackendEvent::ContainerFiles(id, listing("/old")));
        store.watch_container_files(id);
        assert_eq!(store.take_container_files(id), None);
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use crate::event::LifecycleKind;
    use crate::health::Health;

    fn bid() -> BackendId {
        BackendId("docker:local".into())
    }

    fn cid(key: &str) -> ResourceId {
        ResourceId::new(&bid(), ResourceKind::Container, key)
    }

    fn snap(id: &ResourceId) -> ResourceSnapshot {
        ResourceSnapshot {
            id: id.clone(),
            parent: None,
            name: id.key.clone(),
            health: Health::Running,
            labels: BTreeMap::new(),
            detail: serde_json::Value::Null,
        }
    }

    fn ev(sec: i64, kind: LifecycleKind, exit_code: Option<i64>) -> LifecycleEvent {
        LifecycleEvent {
            at: jiff::Timestamp::from_second(sec).unwrap(),
            kind,
            exit_code,
            detail: None,
        }
    }

    #[test]
    fn lifecycle_cap_removal_tombstones_and_batch_dedup() {
        let s = Store::new(StoreConfig {
            lifecycle_cap: 2,
            ..Default::default()
        });
        let id = cid("c");
        s.apply(BackendEvent::Upsert(snap(&id)));

        let mut rx = s.subscribe();
        s.apply_batch([
            BackendEvent::Lifecycle(id.clone(), ev(1, LifecycleKind::Die, Some(1))),
            BackendEvent::Lifecycle(id.clone(), ev(2, LifecycleKind::Restart, None)),
            BackendEvent::Lifecycle(id.clone(), ev(3, LifecycleKind::Oom, None)),
        ]);
        let retained = s.lifecycle(&id);
        assert_eq!(retained.len(), 2);
        assert_eq!(retained[0].kind, LifecycleKind::Restart);
        assert_eq!(retained[1].kind, LifecycleKind::Oom);
        assert_eq!(rx.try_recv().unwrap(), StoreChange::Lifecycle(id.clone()));
        assert!(rx.try_recv().is_err());

        s.apply(BackendEvent::Removed(id.clone()));
        assert!(s.lifecycle(&id).is_empty());
        // Late events while tombstoned are ignored.
        s.apply(BackendEvent::Lifecycle(
            id.clone(),
            ev(4, LifecycleKind::Oom, None),
        ));
        assert!(s.lifecycle(&id).is_empty());

        // Re-upsert clears the tombstone.
        s.apply(BackendEvent::Upsert(snap(&id)));
        s.apply(BackendEvent::Lifecycle(
            id.clone(),
            ev(5, LifecycleKind::Die, Some(137)),
        ));
        assert_eq!(s.lifecycle(&id).len(), 1);
    }

    #[test]
    fn clear_backend_removes_only_target_backend_and_notifies() {
        let s = Store::new(StoreConfig::default());
        let a = BackendId("docker:local".into());
        let b = BackendId("docker:other".into());
        let ca = ResourceId::new(&a, ResourceKind::Container, "c1");
        let cb = ResourceId::new(&b, ResourceKind::Container, "c2");
        s.apply(BackendEvent::Connection(
            a.clone(),
            ConnState::Connected {
                server: "Docker".into(),
                version: "27.0".into(),
            },
        ));
        s.apply(BackendEvent::Connection(
            b.clone(),
            ConnState::Connected {
                server: "Docker".into(),
                version: "27.0".into(),
            },
        ));
        s.apply(BackendEvent::Upsert(snap(&ca)));
        s.apply(BackendEvent::Upsert(snap(&cb)));
        s.apply(BackendEvent::Log(
            ca.clone(),
            LogLine {
                at: jiff::Timestamp::UNIX_EPOCH,
                stream: crate::event::LogStream::Stdout,
                level: crate::event::LogLevel::Info,
                tag: None,
                text: "hello".into(),
            },
        ));

        let mut rx = s.subscribe();
        s.clear_backend(&a);

        assert!(s.get(&ca).is_none());
        assert!(s.roots(&a).is_empty());
        assert!(s.by_kind(&a, ResourceKind::Container).is_empty());
        assert!(s.logs(&ca).is_empty());
        assert!(s.connection(&a).is_none());

        assert!(s.get(&cb).is_some());
        assert!(s.connection(&b).is_some());
        assert_eq!(rx.try_recv().unwrap(), StoreChange::Connection(a));
    }

    #[test]
    fn container_packages_inbox_watches_takes_forgets_and_clears() {
        let s = Store::new(StoreConfig::default());
        let inv = ContainerPackageInventory {
            os_name: Some("debian".into()),
            os_version: Some("12".into()),
            packages: vec![crate::security::InstalledPackage {
                ecosystem: "Debian:12".into(),
                name: "openssl".into(),
                version: "3.0.11-1".into(),
            }],
            note: None,
        };

        // Unwatched responses are dropped.
        s.apply(BackendEvent::ContainerPackages(CommandId(1), inv.clone()));
        assert!(s.take_container_packages(CommandId(1)).is_none());

        // Watched response is retained without emitting a StoreChange.
        let mut rx = s.subscribe();
        s.watch_container_packages(CommandId(2));
        s.apply(BackendEvent::ContainerPackages(CommandId(2), inv.clone()));
        assert!(rx.try_recv().is_err());
        assert_eq!(s.take_container_packages(CommandId(2)), Some(inv.clone()));
        assert!(s.take_container_packages(CommandId(2)).is_none());

        // Forget discards any buffered inventory.
        s.watch_container_packages(CommandId(3));
        s.apply(BackendEvent::ContainerPackages(CommandId(3), inv.clone()));
        s.forget_container_packages(CommandId(3));
        assert!(s.take_container_packages(CommandId(3)).is_none());

        // clear_backend clears pending package inboxes.
        s.watch_container_packages(CommandId(4));
        s.apply(BackendEvent::ContainerPackages(CommandId(4), inv));
        s.clear_backend(&bid());
        assert!(s.take_container_packages(CommandId(4)).is_none());
    }

    #[test]
    fn disk_usage_inbox_watches_takes_forgets_and_clears() {
        let s = Store::new(StoreConfig::default());
        let report = DiskUsageReport {
            networks_total: 2,
            ..DiskUsageReport::default()
        };

        // Unwatched reports are dropped.
        s.apply(BackendEvent::DiskUsage(CommandId(1), report.clone()));
        assert!(s.take_disk_usage(CommandId(1)).is_none());

        // Watched report is retained without emitting a StoreChange.
        let mut rx = s.subscribe();
        s.watch_disk_usage(CommandId(2));
        s.apply(BackendEvent::DiskUsage(CommandId(2), report.clone()));
        assert!(rx.try_recv().is_err());
        assert_eq!(s.take_disk_usage(CommandId(2)), Some(report.clone()));
        assert!(s.take_disk_usage(CommandId(2)).is_none());

        // Forget discards any buffered report.
        s.watch_disk_usage(CommandId(3));
        s.apply(BackendEvent::DiskUsage(CommandId(3), report.clone()));
        s.forget_disk_usage(CommandId(3));
        assert!(s.take_disk_usage(CommandId(3)).is_none());

        // clear_backend clears pending inboxes.
        s.watch_disk_usage(CommandId(4));
        s.apply(BackendEvent::DiskUsage(CommandId(4), report));
        s.clear_backend(&bid());
        assert!(s.take_disk_usage(CommandId(4)).is_none());
    }

    #[test]
    fn prune_inbox_watches_takes_forgets_and_clears() {
        let s = Store::new(StoreConfig::default());
        let report = PruneReport {
            containers: 1,
            reclaimed_bytes: 4096,
            ..PruneReport::default()
        };

        s.apply(BackendEvent::Pruned(CommandId(1), report));
        assert!(s.take_prune(CommandId(1)).is_none());

        let mut rx = s.subscribe();
        s.watch_prune(CommandId(2));
        s.apply(BackendEvent::Pruned(CommandId(2), report));
        assert!(rx.try_recv().is_err());
        assert_eq!(s.take_prune(CommandId(2)), Some(report));
        assert!(s.take_prune(CommandId(2)).is_none());

        s.watch_prune(CommandId(3));
        s.apply(BackendEvent::Pruned(CommandId(3), report));
        s.forget_prune(CommandId(3));
        assert!(s.take_prune(CommandId(3)).is_none());

        s.watch_prune(CommandId(4));
        s.apply(BackendEvent::Pruned(CommandId(4), report));
        s.clear_backend(&bid());
        assert!(s.take_prune(CommandId(4)).is_none());
    }
}
