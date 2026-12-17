//! Combined, selection-aware log stream.
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use dockyard_core::{BackendId, LogLevel, LogLine, ResourceId, ResourceKind, Store};
use dockyard_editor::find::{self, Query};
use iced::advanced::text::{Alignment, LineHeight, Shaping, Text, Wrapping};
use iced::advanced::widget::Tree;
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, renderer};
use iced::widget::{
    Space, button, column, container, mouse_area, pick_list, row, scrollable, text, text_input,
    tooltip,
};
use iced::{Element, Event, Font, Length, Padding, Pixels, Point, Rectangle, Size, alignment};
use jiff::Timestamp;

use crate::{
    T, click_anchor, color, font_ui_medium, ghost_button_style, h_divider, icons,
    secondary_button_style, tooltip_box, v_divider,
};

const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(400);
pub(crate) const PICKER_INPUT_ID: &str = "logs-source-picker-input";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LevelFilter {
    #[default]
    All,
    Warn,
    Error,
}

/// Time range filter: lines older than the window (measured back from now) are hidden.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TimeRange {
    #[default]
    All,
    Last5Min,
    Last15Min,
    LastHour,
    Last24Hours,
}

impl TimeRange {
    pub(crate) const ALL: [TimeRange; 5] = [
        TimeRange::All,
        TimeRange::Last5Min,
        TimeRange::Last15Min,
        TimeRange::LastHour,
        TimeRange::Last24Hours,
    ];

    /// Length of the window in milliseconds, or `None` for no limit.
    fn window_millis(self) -> Option<i64> {
        const MINUTE: i64 = 60_000;
        match self {
            TimeRange::All => None,
            TimeRange::Last5Min => Some(5 * MINUTE),
            TimeRange::Last15Min => Some(15 * MINUTE),
            TimeRange::LastHour => Some(60 * MINUTE),
            TimeRange::Last24Hours => Some(24 * 60 * MINUTE),
        }
    }
}

impl std::fmt::Display for TimeRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            TimeRange::All => "All time",
            TimeRange::Last5Min => "Last 5 min",
            TimeRange::Last15Min => "Last 15 min",
            TimeRange::LastHour => "Last 1 h",
            TimeRange::Last24Hours => "Last 24 h",
        })
    }
}

/// Whether a line stamped `at` falls inside `range` measured back from `now`.
pub(crate) fn within_range(at: Timestamp, now: Timestamp, range: TimeRange) -> bool {
    range
        .window_millis()
        .is_none_or(|window| now.as_millisecond() - at.as_millisecond() <= window)
}

/// Plain text for exported lines: optional UTC timestamp, source name, then the message with
/// ANSI escapes removed. One line per log line, each ending in `\n`.
pub(crate) fn export_text<'a>(
    lines: impl IntoIterator<Item = (Timestamp, &'a str, &'a str)>,
    timestamps: bool,
) -> String {
    let mut out = String::new();
    for (at, source, text) in lines {
        let mut parts: Vec<String> = Vec::with_capacity(3);
        if timestamps {
            parts.push(at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());
        }
        if !source.is_empty() {
            parts.push(source.to_owned());
        }
        parts.push(strip_ansi(text).into_owned());
        out.push_str(&parts.join(" "));
        out.push('\n');
    }
    out
}

/// A file-name-safe stem: anything outside ASCII letters, digits, `-`, `_` and `.` becomes `-`.
fn file_stem(name: &str) -> String {
    let stem: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if stem.trim_matches(['-', '.']).is_empty() {
        "logs".into()
    } else {
        stem
    }
}

/// How the search box matches lines for one refilter pass.
#[derive(Debug, Default)]
struct Probe {
    /// False when the search box is empty or holds an invalid regex: every visible line
    /// stays visible and nothing is highlighted.
    active: bool,
    /// Lowercased substring for plain search.
    plain: String,
    /// Compiled through `dockyard_editor::find` when regex search is on.
    regex: Option<Query>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    /// Save `text` with the native save dialog, proposing `file_name`.
    Export {
        file_name: String,
        text: String,
    },
    Inspect(ResourceId),
    Explain(ResourceId, u64),
    Copy(String),
    ClearScope,
    FocusPicker,
    /// Wrap or timestamp display changed; the shell keeps these in settings.
    DisplayChanged {
        wrap: bool,
        timestamps: bool,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum Message {
    Filter(String),
    Level(LevelFilter),
    Toggle(ResourceId),
    Solo(ResourceId),
    AllSources,
    ClearScope,
    TogglePicker,
    SetPickerAnchor(Rectangle),
    ClosePicker,
    PickerQuery(String),
    PickerAccept,
    PickerSelectAll,
    PickerSelectNone,
    Follow,
    ToggleWrap,
    ToggleTimestamps,
    Scroll(f32),
    ClickRow(usize),
    CopySelected,
    InspectSelected,
    ExplainSelected,
    /// Handled by the shell: open the Problems panel.
    Problems,
    ToggleRegex,
    ToggleOnlyMatches,
    NextMatch,
    PrevMatch,
    Range(TimeRange),
    Export,
    /// Result of the save dialog started for [`Action::Export`].
    ExportDone(Result<Option<String>, String>),
    Noop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Source {
    id: ResourceId,
    name: String,
    group: Option<String>,
}

#[derive(Clone)]
struct Entry {
    id: ResourceId,
    source: ResourceId,
    seq: u64,
    line: LogLine,
}

pub(crate) struct Logs {
    backend: Option<BackendId>,
    selected: Option<ResourceId>,
    scope_label: Option<String>,
    entries: Vec<Entry>,
    cursors: HashMap<ResourceId, u64>,
    source_meta: HashMap<ResourceId, (Option<u64>, ResourceId)>,
    services: Vec<Source>,
    disabled: HashSet<ResourceId>,
    query: String,
    level: LevelFilter,
    hits: Vec<usize>,
    /// Entry indexes of lines that match the search, ascending.
    search_hits: Vec<usize>,
    /// Position in `search_hits` of the match last navigated to.
    search_cursor: Option<usize>,
    regex: bool,
    /// When on, the search hides lines that do not match; when off, matches are only marked.
    only_matches: bool,
    /// Why the regex does not compile; set while regex search is on and the pattern is bad.
    search_error: Option<String>,
    range: TimeRange,
    /// Clock for the time range, refreshed with each refilter.
    now: Timestamp,
    selected_entry: Option<usize>,
    last_click: Option<(usize, std::time::Instant)>,
    offset: f32,
    follow: bool,
    wrap: bool,
    timestamps: bool,
    viewport: Rc<Cell<Size>>,
    picker_open: bool,
    picker_anchor: Option<Rectangle>,
    picker_query: String,
    picker_selected: usize,
}

impl Default for Logs {
    fn default() -> Self {
        Self {
            backend: None,
            selected: None,
            scope_label: None,
            entries: Vec::new(),
            cursors: HashMap::new(),
            source_meta: HashMap::new(),
            services: Vec::new(),
            disabled: HashSet::new(),
            query: String::new(),
            level: LevelFilter::All,
            hits: Vec::new(),
            search_hits: Vec::new(),
            search_cursor: None,
            regex: false,
            only_matches: true,
            search_error: None,
            range: TimeRange::All,
            now: Timestamp::now(),
            selected_entry: None,
            last_click: None,
            offset: 0.0,
            follow: true,
            wrap: false,
            timestamps: true,
            viewport: Rc::new(Cell::new(Size::ZERO)),
            picker_open: false,
            picker_anchor: None,
            picker_query: String::new(),
            picker_selected: 0,
        }
    }
}

impl Logs {
    pub(crate) fn refresh(&mut self, store: &Store, backend: &BackendId) {
        if self.backend.as_ref() != Some(backend) {
            self.backend = Some(backend.clone());
            self.selected = None;
            self.disabled.clear();
            self.close_picker();
        }
        let mut ids = if let Some(id) = &self.selected {
            vec![id.clone()]
        } else {
            store.by_kind(backend, ResourceKind::Container)
        };
        let mut seen: HashSet<_> = ids.iter().cloned().collect();
        let mut pos = 0;
        while pos < ids.len() {
            ids.extend(
                store
                    .children(&ids[pos])
                    .into_iter()
                    .filter(|id| seen.insert(id.clone())),
            );
            pos += 1;
        }
        let active = seen;
        self.cursors.retain(|id, _| active.contains(id));
        let mut metadata_changed = self.source_meta.keys().any(|id| !active.contains(id));
        self.source_meta.retain(|id, _| active.contains(id));
        let mut new_entries = Vec::new();
        let mut services: Vec<Source> = Vec::new();
        for id in ids {
            let resource = store.get(&id);
            let service = resource
                .as_ref()
                .and_then(|r| r.parent.as_ref())
                .filter(|p| p.kind == ResourceKind::ComposeService)
                .cloned()
                .unwrap_or_else(|| id.clone());
            let batch = store.logs_after(&id, self.cursors.get(&id).copied().unwrap_or(0));
            self.cursors.insert(id.clone(), batch.cursor);
            let metadata = (batch.oldest, service.clone());
            if self.source_meta.get(&id) != Some(&metadata) {
                metadata_changed = true;
                self.source_meta.insert(id.clone(), metadata);
            }
            if batch.oldest.is_some() && !services.iter().any(|existing| existing.id == service) {
                let svc_res = store.get(&service);
                let name = svc_res
                    .as_ref()
                    .map_or_else(|| service.key.clone(), |r| r.name.clone());
                let group = (service.kind == ResourceKind::ComposeService)
                    .then(|| {
                        svc_res
                            .as_ref()
                            .and_then(|r| r.parent.as_ref())
                            .filter(|p| p.kind == ResourceKind::ComposeProject)
                            .and_then(|p| store.get(p))
                            .map(|p| p.name)
                    })
                    .flatten();
                services.push(Source {
                    id: service.clone(),
                    name,
                    group,
                });
            }
            new_entries.extend(batch.lines.into_iter().map(|(seq, line)| Entry {
                id: service.clone(),
                source: id.clone(),
                seq,
                line,
            }));
        }
        // Retention and out-of-order arrivals can move the selected row.
        let selected_seq = self
            .selected_entry
            .and_then(|i| self.entries.get(i))
            .map(|e| e.seq);
        let disabled_before = self.disabled.len();
        self.disabled
            .retain(|id| services.iter().any(|existing| &existing.id == id));
        let mut changed = self.services != services || self.disabled.len() != disabled_before;
        if metadata_changed {
            let previous_len = self.entries.len();
            self.entries.retain(|entry| {
                self.source_meta
                    .get(&entry.source)
                    .is_some_and(|(first, _)| first.is_some_and(|first| entry.seq >= first))
            });
            changed |= previous_len != self.entries.len();
            for entry in &mut self.entries {
                if let Some((_, service)) = self.source_meta.get(&entry.source)
                    && entry.id != *service
                {
                    entry.id = service.clone();
                    changed = true;
                }
            }
        }
        self.services = services;
        if self.services.len() <= 1 {
            self.close_picker();
        } else {
            let max_sel = self.filtered_sources().len().saturating_sub(1);
            self.picker_selected = self.picker_selected.min(max_sel);
        }
        new_entries.sort_by_key(|e| (e.line.at, e.seq));
        if !new_entries.is_empty() {
            if self
                .entries
                .last()
                .zip(new_entries.first())
                .is_none_or(|(a, b)| (a.line.at, a.seq) <= (b.line.at, b.seq))
            {
                let first = self.entries.len();
                self.entries.extend(new_entries);
                if !changed {
                    let probe = self.search_probe().unwrap_or_default();
                    for i in first..self.entries.len() {
                        if let Some(matched) = self.classify(&self.entries[i], &probe) {
                            if matched {
                                self.search_hits.push(i);
                            }
                            if self.shows(&probe, matched) {
                                self.hits.push(i);
                            }
                        }
                    }
                }
            } else {
                let mut old = std::mem::take(&mut self.entries).into_iter().peekable();
                let mut new = new_entries.into_iter().peekable();
                let mut merged = Vec::with_capacity(old.len() + new.len());
                while let (Some(a), Some(b)) = (old.peek(), new.peek()) {
                    if (a.line.at, a.seq) <= (b.line.at, b.seq) {
                        merged.push(old.next().unwrap());
                    } else {
                        merged.push(new.next().unwrap());
                    }
                }
                merged.extend(old);
                merged.extend(new);
                self.entries = merged;
                changed = true;
            }
        }
        let now = Timestamp::now();
        let window_moved = self.range != TimeRange::All && now != self.now;
        if changed || window_moved {
            self.selected_entry =
                selected_seq.and_then(|seq| self.entries.iter().position(|e| e.seq == seq));
            self.refilter();
        } else if self.follow {
            self.offset = self.max_offset();
        }
    }

    #[cfg(test)]
    pub(crate) fn scope(&self) -> Option<&str> {
        self.scope_label.as_deref()
    }

    pub(crate) fn is_picker_open(&self) -> bool {
        self.picker_open && self.services.len() > 1
    }

    pub(crate) fn close_picker(&mut self) {
        self.picker_open = false;
        self.picker_query.clear();
        self.picker_selected = 0;
    }

    pub(crate) fn move_picker(&mut self, delta: isize) {
        let len = self.filtered_sources().len();
        if len == 0 {
            self.picker_selected = 0;
            return;
        }
        self.picker_selected =
            (self.picker_selected as isize + delta).rem_euclid(len as isize) as usize;
    }

    pub(crate) fn accept_picker(&mut self) {
        let filtered = self.filtered_sources();
        if let Some(&svc_idx) = filtered.get(self.picker_selected) {
            let id = self.services[svc_idx].id.clone();
            if !self.disabled.remove(&id) {
                self.disabled.insert(id);
            }
            self.refilter();
        }
    }

    fn filtered_sources(&self) -> Vec<usize> {
        let tokens: Vec<String> = self
            .picker_query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        self.services
            .iter()
            .enumerate()
            .filter(|(_, src)| {
                if tokens.is_empty() {
                    return true;
                }
                let name = src.name.to_lowercase();
                let group = src.group.as_deref().unwrap_or("").to_lowercase();
                tokens
                    .iter()
                    .all(|tok| name.contains(tok) || group.contains(tok))
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub(crate) fn select(&mut self, store: &Store, id: Option<&ResourceId>) {
        if let Some(id) = id {
            self.backend = Some(id.backend.clone());
        }
        self.selected = id.cloned();
        self.scope_label = id.and_then(|id| store.get(id)).map(|s| s.name);
        self.selected_entry = None;
        self.last_click = None;
        self.close_picker();
        let reset = !self.disabled.is_empty();
        self.disabled.clear();
        if let Some(backend) = self.backend.clone() {
            self.refresh(store, &backend);
            if reset {
                self.refilter();
            }
        }
    }

    /// Focus a retained log entry, clearing filters that could hide the evidence.
    pub(crate) fn focus_evidence(&mut self, target: &ResourceId, seq: u64) -> bool {
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| &entry.source == target && entry.seq == seq)
        else {
            return false;
        };
        self.query.clear();
        self.level = LevelFilter::All;
        self.disabled.clear();
        self.follow = false;
        self.refilter();
        let Some(position) = self.hits.iter().position(|&hit| hit == index) else {
            return false;
        };
        self.selected_entry = Some(index);
        self.offset = self
            .row_layout(self.viewport.get().width)
            .top(position)
            .min(self.max_offset());
        true
    }

    fn max_offset(&self) -> f32 {
        let rows = self.row_layout(self.viewport.get().width);
        (rows.total() - self.viewport.get().height).max(0.0)
    }

    fn row_layout(&self, width: f32) -> RowLayout {
        RowLayout::new(
            &self.entries,
            &self.hits,
            self.wrap,
            self.timestamps,
            source_column_width(&self.services),
            width,
        )
    }

    fn display_action(&self) -> Action {
        Action::DisplayChanged {
            wrap: self.wrap,
            timestamps: self.timestamps,
        }
    }

    /// Applies persisted display preferences without emitting an action.
    pub(crate) fn set_display(&mut self, wrap: bool, timestamps: bool) {
        self.wrap = wrap;
        self.timestamps = timestamps;
        self.clamp_offset();
    }

    /// Wrap and timestamp display as currently shown in the toolbar.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn display(&self) -> (bool, bool) {
        (self.wrap, self.timestamps)
    }

    fn clamp_offset(&mut self) {
        self.offset = if self.follow {
            self.max_offset()
        } else {
            self.offset.min(self.max_offset())
        };
    }
    /// Builds the search for the current box contents. An invalid regex is an error; an empty
    /// box is inactive.
    fn search_probe(&self) -> Result<Probe, String> {
        if self.query.is_empty() {
            return Ok(Probe::default());
        }
        if self.regex {
            let query = Query {
                text: self.query.clone(),
                case_sensitive: false,
                whole_word: false,
                regex: true,
            };
            // An empty haystack still compiles the pattern, so syntax errors surface here.
            find::find_all("", &query)?;
            return Ok(Probe {
                active: true,
                plain: String::new(),
                regex: Some(query),
            });
        }
        Ok(Probe {
            active: true,
            plain: self.query.to_lowercase(),
            regex: None,
        })
    }

    /// `None` when the line is hidden by level, source or time range; otherwise whether it
    /// matches the search.
    fn classify(&self, entry: &Entry, probe: &Probe) -> Option<bool> {
        let level_ok = match self.level {
            LevelFilter::All => true,
            LevelFilter::Warn => matches!(entry.line.level, LogLevel::Warn | LogLevel::Error),
            LevelFilter::Error => entry.line.level == LogLevel::Error,
        };
        if !level_ok
            || self.disabled.contains(&entry.id)
            || !within_range(entry.line.at, self.now, self.range)
        {
            return None;
        }
        Some(probe.active && self.line_matches(entry, probe))
    }

    fn line_matches(&self, entry: &Entry, probe: &Probe) -> bool {
        let text = strip_ansi(&entry.line.text);
        if let Some(query) = &probe.regex {
            return find::find_all(&text, query).is_ok_and(|found| !found.is_empty());
        }
        text.to_lowercase().contains(&probe.plain)
            || self
                .services
                .iter()
                .find(|src| src.id == entry.id)
                .is_some_and(|src| src.name.to_lowercase().contains(&probe.plain))
    }

    /// Whether a visible line appears in the list. With "Only matches" on, a search hides
    /// lines that do not match.
    fn shows(&self, probe: &Probe, matched: bool) -> bool {
        !probe.active || matched || !self.only_matches
    }

    fn refilter(&mut self) {
        self.now = Timestamp::now();
        self.search_error = None;
        let probe = match self.search_probe() {
            Ok(probe) => probe,
            Err(error) => {
                self.search_error = Some(error);
                Probe::default()
            }
        };
        let mut hits = Vec::new();
        let mut search_hits = Vec::new();
        for (i, entry) in self.entries.iter().enumerate() {
            let Some(matched) = self.classify(entry, &probe) else {
                continue;
            };
            if matched {
                search_hits.push(i);
            }
            if self.shows(&probe, matched) {
                hits.push(i);
            }
        }
        self.hits = hits;
        self.search_hits = search_hits;
        self.search_cursor = self
            .search_cursor
            .filter(|cursor| *cursor < self.search_hits.len());
        if let Some(sel) = self.selected_entry
            && !self.hits.contains(&sel)
        {
            self.selected_entry = None;
        }
        self.offset = if self.follow {
            self.max_offset()
        } else {
            self.offset.min(self.max_offset())
        };
    }

    /// Moves to the next or previous matching line (wrapping) and scrolls it into view.
    fn step_match(&mut self, forward: bool) {
        let len = self.search_hits.len();
        if len == 0 {
            self.search_cursor = None;
            return;
        }
        let next = match self.search_cursor {
            None if forward => 0,
            None => len - 1,
            Some(cursor) if forward => (cursor + 1) % len,
            Some(cursor) => (cursor + len - 1) % len,
        };
        self.search_cursor = Some(next);
        let entry_index = self.search_hits[next];
        if let Some(position) = self.hits.iter().position(|&hit| hit == entry_index) {
            self.selected_entry = Some(entry_index);
            self.follow = false;
            self.offset = self
                .row_layout(self.viewport.get().width)
                .top(position)
                .min(self.max_offset());
        }
    }

    /// Visible lines as `(time, source, text)` for export, oldest first.
    fn export_rows(&self) -> Vec<(Timestamp, &str, &str)> {
        self.hits
            .iter()
            .map(|&i| {
                let entry = &self.entries[i];
                let source = self
                    .services
                    .iter()
                    .find(|src| src.id == entry.id)
                    .map_or("", |src| src.name.as_str());
                (entry.line.at, source, entry.line.text.as_str())
            })
            .collect()
    }

    /// Default export name: `<container>-logs-<yyyyMMdd-HHmmss>.log` (UTC stamp).
    fn export_file_name(&self) -> String {
        let base = self
            .selected
            .as_ref()
            .and_then(|id| self.services.iter().find(|src| &src.id == id))
            .map(|src| src.name.clone())
            .or_else(|| self.scope_label.clone())
            .unwrap_or_else(|| "logs".into());
        let stamp = Timestamp::now().strftime("%Y%m%d-%H%M%S");
        format!("{}-logs-{stamp}.log", file_stem(&base))
    }

    pub(crate) fn update(&mut self, msg: Message) -> Option<Action> {
        match msg {
            Message::Filter(q) => {
                self.query = q;
                self.search_cursor = None;
                self.refilter();
            }
            Message::ToggleRegex => {
                self.regex = !self.regex;
                self.search_cursor = None;
                self.refilter();
            }
            Message::ToggleOnlyMatches => {
                self.only_matches = !self.only_matches;
                self.refilter();
            }
            Message::NextMatch => self.step_match(true),
            Message::PrevMatch => self.step_match(false),
            Message::Range(range) => {
                self.range = range;
                self.refilter();
            }
            Message::Export => {
                if self.hits.is_empty() {
                    return None;
                }
                let text = export_text(self.export_rows(), self.timestamps);
                return Some(Action::Export {
                    file_name: self.export_file_name(),
                    text,
                });
            }
            Message::ExportDone(result) => {
                if let Err(error) = result {
                    tracing::warn!(%error, "saving the log export failed");
                }
            }
            Message::Level(level) => {
                self.level = level;
                self.refilter();
            }
            Message::Toggle(id) => {
                if !self.disabled.remove(&id) {
                    self.disabled.insert(id);
                }
                self.refilter();
            }
            Message::Solo(id) => {
                let is_solo = !self.disabled.contains(&id)
                    && self
                        .services
                        .iter()
                        .all(|src| src.id == id || self.disabled.contains(&src.id));
                self.disabled.clear();
                if !is_solo {
                    for src in &self.services {
                        if src.id != id {
                            self.disabled.insert(src.id.clone());
                        }
                    }
                }
                self.refilter();
            }
            Message::AllSources => {
                self.disabled.clear();
                self.refilter();
            }
            Message::ClearScope => {
                self.close_picker();
                return Some(Action::ClearScope);
            }
            Message::TogglePicker => {
                if self.picker_open {
                    self.close_picker();
                } else if self.services.len() > 1 {
                    self.picker_open = true;
                    self.picker_query.clear();
                    self.picker_selected = 0;
                    return Some(Action::FocusPicker);
                }
            }
            Message::SetPickerAnchor(rect) => {
                self.picker_anchor = Some(rect);
            }
            Message::ClosePicker => {
                self.close_picker();
            }
            Message::PickerQuery(q) => {
                self.picker_query = q;
                self.picker_selected = 0;
            }
            Message::PickerAccept => {
                self.accept_picker();
            }
            Message::PickerSelectAll => {
                for idx in self.filtered_sources() {
                    if let Some(src) = self.services.get(idx) {
                        self.disabled.remove(&src.id);
                    }
                }
                self.refilter();
            }
            Message::PickerSelectNone => {
                for idx in self.filtered_sources() {
                    if let Some(src) = self.services.get(idx) {
                        self.disabled.insert(src.id.clone());
                    }
                }
                self.refilter();
            }
            Message::ToggleWrap => {
                self.wrap = !self.wrap;
                self.clamp_offset();
                return Some(self.display_action());
            }
            Message::ToggleTimestamps => {
                self.timestamps = !self.timestamps;
                self.clamp_offset();
                return Some(self.display_action());
            }
            Message::Follow => {
                self.follow = !self.follow;
                if self.follow {
                    self.offset = self.max_offset();
                }
            }
            Message::Scroll(delta) => {
                if self.follow {
                    self.offset = self.max_offset();
                }
                self.offset = (self.offset + delta).clamp(0.0, self.max_offset());
                self.follow = self.offset >= self.max_offset();
            }
            Message::ClickRow(hit_index) => {
                if let Some(&entry_index) = self.hits.get(hit_index) {
                    let now = std::time::Instant::now();
                    let double = self.last_click.is_some_and(|(prev, at)| {
                        prev == entry_index && now.duration_since(at) < DOUBLE_CLICK
                    });
                    self.selected_entry = Some(entry_index);
                    if double {
                        self.last_click = None;
                        return Some(Action::Inspect(self.entries[entry_index].source.clone()));
                    }
                    self.last_click = Some((entry_index, now));
                }
            }
            Message::CopySelected => {
                if let Some(entry_index) = self.selected_entry
                    && let Some(entry) = self.entries.get(entry_index)
                {
                    let time = entry.line.at.strftime("%H:%M:%S%.3f").to_string();
                    let svc = self
                        .services
                        .iter()
                        .find(|src| src.id == entry.id)
                        .map_or("", |src| src.name.as_str());
                    let level = entry
                        .line
                        .tag
                        .clone()
                        .unwrap_or_else(|| format!("{:?}", entry.line.level).to_uppercase());
                    let clean = strip_ansi(&entry.line.text);
                    let formatted =
                        format!("{time} {svc} {level} {}", without_leading_timestamp(&clean));
                    return Some(Action::Copy(formatted));
                }
            }
            Message::ExplainSelected => {
                let entry = self.entries.get(self.selected_entry?)?;
                return Some(Action::Explain(entry.source.clone(), entry.seq));
            }
            Message::InspectSelected => {
                if let Some(entry_index) = self.selected_entry
                    && let Some(entry) = self.entries.get(entry_index)
                {
                    return Some(Action::Inspect(entry.source.clone()));
                }
            }
            Message::Problems | Message::Noop => {}
        }
        None
    }
    pub(crate) fn toolbar_controls(&self) -> Element<'_, Message> {
        let u = T.sizes.unit;
        let mut bar = row![].spacing(u * 1.5).align_y(alignment::Vertical::Center);

        let has_source_controls = !self.services.is_empty() || self.scope_label.is_some();
        if has_source_controls {
            bar = bar.push(v_divider(16.0));
        }

        if self.services.len() > 1 {
            let total = self.services.len();
            let enabled: Vec<(usize, &Source)> = self
                .services
                .iter()
                .enumerate()
                .filter(|(_, src)| !self.disabled.contains(&src.id))
                .collect();
            let enabled_count = enabled.len();
            let is_subset = enabled_count < total;
            let is_scoped = self.scope_label.is_some();
            let active_surface = is_subset || is_scoped || self.picker_open;
            let picker_open = self.picker_open;

            let mut trigger_content = row![]
                .spacing(u * 1.25)
                .align_y(alignment::Vertical::Center);
            if let Some(scope) = &self.scope_label
                && is_subset
            {
                trigger_content = trigger_content.push(
                    text(format!("{}:", source_label(scope)))
                        .size(T.fonts.log_size)
                        .color(color(if picker_open {
                            T.text.primary
                        } else {
                            T.text.secondary
                        })),
                );
            }

            if !is_subset {
                if let Some(scope) = &self.scope_label {
                    trigger_content = trigger_content
                        .push(
                            text(source_label(scope))
                                .size(T.fonts.log_size)
                                .font(font_ui_medium())
                                .color(color(T.text.primary)),
                        )
                        .push(
                            text(format!("({total})"))
                                .size(T.fonts.log_size)
                                .color(color(if picker_open {
                                    T.text.primary
                                } else {
                                    T.text.secondary
                                })),
                        );
                } else {
                    trigger_content =
                        trigger_content
                            .push(
                                text("Containers")
                                    .size(T.fonts.log_size)
                                    .color(color(T.text.primary)),
                            )
                            .push(text(format!("All ({total})")).size(T.fonts.log_size).color(
                                color(if picker_open {
                                    T.text.primary
                                } else {
                                    T.text.secondary
                                }),
                            ));
                }
            } else if enabled_count == 0 {
                trigger_content = trigger_content
                    .push(
                        text("No containers")
                            .size(T.fonts.log_size)
                            .font(font_ui_medium())
                            .color(color(if picker_open {
                                T.text.primary
                            } else {
                                T.text.warn_card_title
                            })),
                    )
                    .push(
                        text(format!("(0/{total})"))
                            .size(T.fonts.log_size)
                            .color(color(if picker_open {
                                T.text.primary
                            } else {
                                T.text.secondary
                            })),
                    );
            } else if enabled_count == 1 {
                let (idx, src) = enabled[0];
                trigger_content = trigger_content
                    .push(source_dot(T.log_color(idx), 6.0))
                    .push(
                        text(source_label(&src.name))
                            .size(T.fonts.log_size)
                            .font(font_ui_medium())
                            .color(color(T.text.primary)),
                    )
                    .push(
                        text(format!("(1/{total})"))
                            .size(T.fonts.log_size)
                            .color(color(if picker_open {
                                T.text.primary
                            } else {
                                T.text.secondary
                            })),
                    );
            } else if enabled_count == 2
                && enabled[0].1.name.chars().count() + enabled[1].1.name.chars().count() <= 24
            {
                let (idx0, src0) = enabled[0];
                let (idx1, src1) = enabled[1];
                trigger_content = trigger_content
                    .push(source_dot(T.log_color(idx0), 6.0))
                    .push(
                        text(format!("{},", src0.name))
                            .size(T.fonts.log_size)
                            .font(font_ui_medium())
                            .color(color(T.text.primary)),
                    )
                    .push(source_dot(T.log_color(idx1), 6.0))
                    .push(
                        text(&src1.name)
                            .size(T.fonts.log_size)
                            .font(font_ui_medium())
                            .color(color(T.text.primary)),
                    )
                    .push(
                        text(format!("(2/{total})"))
                            .size(T.fonts.log_size)
                            .color(color(if picker_open {
                                T.text.primary
                            } else {
                                T.text.secondary
                            })),
                    );
            } else {
                let mut dots = row![].spacing(3.0).align_y(alignment::Vertical::Center);
                for &(idx, _) in enabled.iter().take(3) {
                    dots = dots.push(source_dot(T.log_color(idx), 6.0));
                }
                trigger_content = trigger_content.push(dots).push(
                    text(format!("{enabled_count} of {total} containers"))
                        .size(T.fonts.log_size)
                        .font(font_ui_medium())
                        .color(color(T.text.primary)),
                );
            }

            trigger_content = trigger_content.push(icons::chevron_down(if picker_open {
                T.text.primary
            } else {
                T.text.secondary
            }));

            let trigger_btn = button(trigger_content)
                .padding([u * 0.75, u * 2.0])
                .style(move |_, status| button::Style {
                    background: Some(
                        color(if picker_open {
                            T.bg.active
                        } else if active_surface || status == button::Status::Hovered {
                            T.bg.hover
                        } else {
                            T.bg.panel
                        })
                        .into(),
                    ),
                    text_color: color(T.text.primary),
                    border: iced::Border {
                        color: color(
                            if picker_open || (active_surface && status == button::Status::Hovered)
                            {
                                T.border.accent
                            } else if active_surface || status == button::Status::Hovered {
                                T.border.button
                            } else {
                                T.border.divider
                            },
                        ),
                        width: 1.0,
                        radius: (u * 1.5).into(),
                    },
                    ..Default::default()
                })
                .on_press(Message::TogglePicker);

            let anchored = click_anchor(trigger_btn, Message::SetPickerAnchor);
            if picker_open {
                bar = bar.push(anchored);
            } else {
                let tip = trigger_tooltip(&enabled, total, self.scope_label.as_deref());
                bar = bar.push(tooltip(anchored, tooltip_box(tip), tooltip::Position::Top));
            }

            if is_subset {
                bar = bar.push(tooltip(
                    button(text("×").size(T.fonts.log_size))
                        .padding([u * 0.5, u * 1.25])
                        .style(ghost_button_style(false))
                        .on_press(Message::AllSources),
                    tooltip_box("Show all containers"),
                    tooltip::Position::Top,
                ));
            } else if is_scoped {
                bar = bar.push(tooltip(
                    button(text("×").size(T.fonts.log_size))
                        .padding([u * 0.5, u * 1.25])
                        .style(ghost_button_style(false))
                        .on_press(Message::ClearScope),
                    tooltip_box("Show all container logs"),
                    tooltip::Position::Top,
                ));
            }
        } else if let Some(scope) = &self.scope_label {
            let mut scope_row = row![]
                .spacing(u * 1.25)
                .align_y(alignment::Vertical::Center);
            if self.services.len() == 1 {
                scope_row = scope_row.push(source_dot(T.log_color(0), 6.0));
            }
            scope_row = scope_row
                .push(
                    text(source_label(scope))
                        .size(T.fonts.log_size)
                        .font(font_ui_medium())
                        .color(color(T.text.primary)),
                )
                .push(tooltip(
                    button(text("×").size(T.fonts.log_size))
                        .padding([0., u])
                        .style(ghost_button_style(false))
                        .on_press(Message::ClearScope),
                    tooltip_box("Show all container logs"),
                    tooltip::Position::Top,
                ));
            let scope_chip = container(scope_row)
                .padding([u * 0.5, u * 1.5])
                .style(move |_| container::Style {
                    background: Some(color(T.bg.hover).into()),
                    border: iced::Border {
                        color: color(T.border.button),
                        width: 1.0,
                        radius: (u * 1.5).into(),
                    },
                    ..Default::default()
                });
            bar = bar.push(scope_chip);
        } else if self.services.len() == 1 {
            bar = bar.push(
                row![
                    source_dot(T.log_color(0), 6.0),
                    text(source_label(&self.services[0].name))
                        .size(T.fonts.log_size)
                        .color(color(T.text.secondary)),
                ]
                .spacing(u * 1.25)
                .align_y(alignment::Vertical::Center),
            );
        }

        bar = bar.push(Space::new().width(Length::Fill));

        let mut warn_count = 0usize;
        let mut error_count = 0usize;
        for entry in &self.entries {
            if self.disabled.contains(&entry.id) {
                continue;
            }
            match entry.line.level {
                LogLevel::Warn => warn_count += 1,
                LogLevel::Error => error_count += 1,
                _ => {}
            }
        }
        let level_pill = |filter: LevelFilter, title: String, tint: crate::theme::Rgba| {
            let active = self.level == filter;
            button(text(title).size(T.fonts.log_size).color(color(if active {
                T.text.on_accent
            } else {
                tint
            })))
            .padding([u * 0.75, u * 1.75])
            .style(ghost_button_style(active))
            .on_press(Message::Level(filter))
        };
        let warn_plus = warn_count + error_count;
        let warn_label = if warn_plus > 0 {
            format!("Warn+ {warn_plus}")
        } else {
            "Warn+".into()
        };
        let err_label = if error_count > 0 {
            format!("Errors {error_count}")
        } else {
            "Errors".into()
        };
        bar = bar.push(
            row![
                level_pill(LevelFilter::All, "All".into(), T.text.secondary),
                level_pill(
                    LevelFilter::Warn,
                    warn_label,
                    if warn_plus > 0 {
                        T.status.warn
                    } else {
                        T.text.secondary
                    },
                ),
                level_pill(
                    LevelFilter::Error,
                    err_label,
                    if error_count > 0 {
                        T.text.error
                    } else {
                        T.text.secondary
                    },
                ),
            ]
            .spacing(u * 0.5)
            .align_y(alignment::Vertical::Center),
        );

        if self.selected_entry.is_some_and(|i| i < self.entries.len()) {
            bar = bar
                .push(
                    button(text("Copy").size(T.fonts.log_size))
                        .padding([u, u * 1.75])
                        .style(secondary_button_style)
                        .on_press(Message::CopySelected),
                )
                .push(
                    button(text("Inspect").size(T.fonts.log_size))
                        .padding([u, u * 1.75])
                        .style(secondary_button_style)
                        .on_press(Message::InspectSelected),
                )
                .push(tooltip(
                    button(text("Explain").size(T.fonts.log_size))
                        .padding([u, u * 1.75])
                        .style(secondary_button_style)
                        .on_press(Message::ExplainSelected),
                    tooltip_box("Review this log line in Assistant"),
                    tooltip::Position::Top,
                ));
        }

        let display_pill = |label: &'static str, on: bool, msg: Message, tip: &'static str| {
            tooltip(
                button(text(label).size(T.fonts.log_size).color(color(if on {
                    T.text.on_accent
                } else {
                    T.text.secondary
                })))
                .padding([u * 0.75, u * 1.75])
                .style(ghost_button_style(on))
                .on_press(msg),
                tooltip_box(tip),
                tooltip::Position::Top,
            )
        };
        bar = bar.push(display_pill(
            "Wrap",
            self.wrap,
            Message::ToggleWrap,
            "Wrap long lines instead of scrolling sideways",
        ));
        bar = bar.push(display_pill(
            "Timestamps",
            self.timestamps,
            Message::ToggleTimestamps,
            "Show or hide the timestamp column",
        ));
        bar = bar.push(v_divider(16.0)).push(
            text_input("Search logs", &self.query)
                .on_input(Message::Filter)
                .on_submit(Message::NextMatch)
                .padding([u, u * 2.])
                .style(crate::filter_style)
                .size(T.fonts.log_size)
                .width(u * 32.0),
        );
        if !self.query.is_empty() {
            bar = bar.push(crate::clear_filter(Message::Filter(String::new())));
        }
        bar = bar.push(display_pill(
            "Regex",
            self.regex,
            Message::ToggleRegex,
            "Treat the search as a regular expression",
        ));
        bar = bar.push(display_pill(
            "Only matches",
            self.only_matches,
            Message::ToggleOnlyMatches,
            "Show only matching lines; turn off to keep every line and mark the matches",
        ));
        if !self.query.is_empty() {
            let (label, tint) = match &self.search_error {
                Some(error) => (error.clone(), T.text.error),
                None => match self.search_hits.len() {
                    0 => ("No matches".to_owned(), T.text.muted),
                    1 => ("1 match".to_owned(), T.text.secondary),
                    n => (format!("{n} matches"), T.text.secondary),
                },
            };
            let has_matches = self.search_error.is_none() && !self.search_hits.is_empty();
            let stepper = |glyph: &'static str, msg: Message| {
                button(text(glyph).size(T.fonts.log_size))
                    .padding([0.0, u * 1.5])
                    .style(secondary_button_style)
                    .on_press_maybe(has_matches.then_some(msg))
            };
            bar = bar.push(
                row![
                    text(label).size(T.fonts.log_size).color(color(tint)),
                    stepper("▲", Message::PrevMatch),
                    stepper("▼", Message::NextMatch),
                ]
                .spacing(u)
                .align_y(alignment::Vertical::Center),
            );
        }
        bar = bar.push(
            pick_list(TimeRange::ALL, Some(self.range), Message::Range)
                .text_size(T.fonts.log_size)
                .padding([u * 0.75, u * 1.5])
                .style(crate::pick_list_style),
        );
        bar = bar.push(
            button(text("Export…").size(T.fonts.log_size))
                .padding([u, u * 2.])
                .style(secondary_button_style)
                .on_press_maybe((!self.hits.is_empty()).then_some(Message::Export)),
        );
        let following = self.follow;
        let follow_btn = button(
            row![
                following.then(|| {
                    text("●")
                        .size(T.fonts.log_size - 2.0)
                        .color(color(T.status.ok))
                }),
                text(if following { "Following" } else { "Paused" }).size(T.fonts.log_size),
            ]
            .spacing(u)
            .align_y(alignment::Vertical::Center),
        )
        .padding([u, u * 2.])
        .style(move |_, status| button::Style {
            background: Some(
                color(if following {
                    if status == button::Status::Hovered {
                        T.bg.hover
                    } else {
                        T.bg.active
                    }
                } else {
                    T.bg.warn
                })
                .into(),
            ),
            text_color: color(if following {
                T.text.primary
            } else {
                T.text.warn_card_title
            }),
            border: iced::Border {
                color: color(T.border.button),
                width: 1.0,
                radius: (u * 1.5).into(),
            },
            ..Default::default()
        })
        .on_press(Message::Follow);
        bar = bar.push(tooltip(
            follow_btn,
            tooltip_box(if following {
                "Pause auto-scroll"
            } else {
                "Resume auto-scroll"
            }),
            tooltip::Position::Top,
        ));
        bar.into()
    }

    pub(crate) fn picker_view(
        &self,
        window: Size,
        panel_height: f32,
    ) -> Option<Element<'_, Message>> {
        if !self.is_picker_open() {
            return None;
        }
        let u = T.sizes.unit;
        let total = self.services.len();
        let enabled_count = self
            .services
            .iter()
            .filter(|src| !self.disabled.contains(&src.id))
            .count();

        let mut counts = vec![(0usize, 0usize, 0usize); total];
        let pos_by_id: HashMap<&ResourceId, usize> = self
            .services
            .iter()
            .enumerate()
            .map(|(i, src)| (&src.id, i))
            .collect();
        for entry in &self.entries {
            if let Some(&idx) = pos_by_id.get(&entry.id) {
                counts[idx].0 += 1;
                match entry.line.level {
                    LogLevel::Warn => counts[idx].1 += 1,
                    LogLevel::Error => counts[idx].2 += 1,
                    _ => {}
                }
            }
        }

        let mut search_row = row![
            text_input("Filter containers…", &self.picker_query)
                .id(PICKER_INPUT_ID)
                .on_input(Message::PickerQuery)
                .on_submit(Message::PickerAccept)
                .padding([u, u * 2.0])
                .style(crate::filter_style)
                .size(T.fonts.log_size)
                .width(Length::Fill),
        ]
        .spacing(u)
        .align_y(alignment::Vertical::Center);
        if !self.picker_query.is_empty() {
            search_row = search_row.push(crate::clear_filter(Message::PickerQuery(String::new())));
        }
        let search_header = container(search_row)
            .padding([u * 1.75, u * 2.0])
            .width(Length::Fill);

        let filtered = self.filtered_sources();
        let status_text = if self.picker_query.trim().is_empty() {
            format!("{enabled_count} of {total} shown")
        } else {
            format!(
                "{} matching · {enabled_count}/{total} shown",
                filtered.len()
            )
        };
        let mut quick_actions = row![
            text(status_text).size(11.0).color(color(T.text.muted)),
            Space::new().width(Length::Fill),
            button(text("All").size(11.0))
                .padding([u * 0.5, u * 1.25])
                .style(ghost_button_style(false))
                .on_press_maybe((!filtered.is_empty()).then_some(Message::PickerSelectAll)),
            button(text("None").size(11.0))
                .padding([u * 0.5, u * 1.25])
                .style(ghost_button_style(false))
                .on_press_maybe((!filtered.is_empty()).then_some(Message::PickerSelectNone)),
        ]
        .spacing(u * 0.75)
        .align_y(alignment::Vertical::Center);
        if self.scope_label.is_some() {
            quick_actions = quick_actions.push(
                button(text("All host").size(11.0))
                    .padding([u * 0.5, u * 1.25])
                    .style(crate::link_button_style(T.text.link_on_panel))
                    .on_press(Message::ClearScope),
            );
        }
        let action_bar = container(quick_actions)
            .padding([u, u * 2.0])
            .width(Length::Fill);

        let mut list = column![].spacing(u * 0.5).padding([u, u * 1.25]);
        if filtered.is_empty() {
            list = list.push(
                container(
                    text("No matching containers.")
                        .size(T.fonts.log_size)
                        .color(color(T.text.muted)),
                )
                .padding([u * 3.0, u * 2.0])
                .center_x(Length::Fill),
            );
        } else {
            for (row_pos, &svc_idx) in filtered.iter().enumerate() {
                let src = &self.services[svc_idx];
                let selected = row_pos == self.picker_selected;
                let enabled = !self.disabled.contains(&src.id);
                let is_solo = enabled && enabled_count == 1;
                let (line_count, warn_count, error_count) = counts[svc_idx];
                let dot_color = T.log_color(svc_idx);

                let checkbox = container(if enabled {
                    Element::from(text("✓").size(10.0).color(color(T.text.on_accent)).center())
                } else {
                    Space::new().into()
                })
                .width(14.0)
                .height(14.0)
                .center(14.0)
                .style(move |_| container::Style {
                    background: Some(
                        color(if enabled {
                            T.bg.accent_button
                        } else {
                            T.bg.editor
                        })
                        .into(),
                    ),
                    border: iced::Border {
                        color: color(if enabled {
                            T.bg.accent_button
                        } else {
                            T.border.button
                        }),
                        width: 1.0,
                        radius: 3.0.into(),
                    },
                    ..Default::default()
                });

                let name_color = if enabled {
                    T.text.primary
                } else {
                    T.text.secondary
                };
                let name_text = if enabled {
                    text(source_label(&src.name))
                        .size(T.fonts.log_size)
                        .font(font_ui_medium())
                        .color(color(name_color))
                } else {
                    text(source_label(&src.name))
                        .size(T.fonts.log_size)
                        .color(color(name_color))
                };

                let mut toggle_row = row![checkbox, source_dot(dot_color, 7.0), name_text]
                    .spacing(u * 1.5)
                    .align_y(alignment::Vertical::Center);

                if let Some(group) = &src.group
                    && self.scope_label.as_deref() != Some(group.as_str())
                {
                    toggle_row = toggle_row.push(
                        text(group.as_str())
                            .size(11.0)
                            .color(color(T.text.secondary)),
                    );
                }

                toggle_row = toggle_row.push(Space::new().width(Length::Fill));

                if error_count > 0 {
                    toggle_row =
                        toggle_row.push(text(format!("{error_count} err")).size(11.0).color(
                            color(if selected {
                                T.text.error_on_selection
                            } else {
                                T.text.error
                            }),
                        ));
                } else if warn_count > 0 {
                    toggle_row =
                        toggle_row.push(text(format!("{warn_count} warn")).size(11.0).color(
                            color(if selected {
                                T.text.warn_card_title
                            } else {
                                T.status.warn
                            }),
                        ));
                } else if line_count > 0 {
                    toggle_row = toggle_row.push(
                        text(format!("{line_count}"))
                            .size(11.0)
                            .color(color(T.text.secondary)),
                    );
                }

                let toggle_btn = button(toggle_row)
                    .width(Length::Fill)
                    .padding([u * 1.25, u * 1.5])
                    .style(move |_, status| button::Style {
                        background: Some(
                            color(if selected {
                                T.bg.selection
                            } else if status == button::Status::Hovered {
                                T.bg.hover
                            } else {
                                T.bg.panel
                            })
                            .into(),
                        ),
                        border: iced::border::rounded(u),
                        ..Default::default()
                    })
                    .on_press(Message::Toggle(src.id.clone()));

                let solo_btn = button(text(if is_solo { "All" } else { "Only" }).size(11.0))
                    .padding([u * 0.75, u * 1.25])
                    .style(ghost_button_style(false))
                    .on_press(Message::Solo(src.id.clone()));

                let item_row = container(
                    row![toggle_btn, solo_btn]
                        .spacing(u * 0.5)
                        .align_y(alignment::Vertical::Center),
                )
                .style(move |_| container::Style {
                    background: Some(
                        color(if selected { T.bg.selection } else { T.bg.panel }).into(),
                    ),
                    border: iced::border::rounded(u),
                    ..Default::default()
                });
                list = list.push(item_row);
            }
        }

        let card_width = 340.0_f32.min((window.width - 16.0).max(220.0));
        let edge = 8.0_f32;
        let anchor = self.picker_anchor.unwrap_or(Rectangle::new(
            Point::new(
                u * 12.0,
                (window.height - T.sizes.status_bar - panel_height).max(edge),
            ),
            Size::new(140.0, 24.0),
        ));
        let left = anchor
            .x
            .clamp(edge, (window.width - card_width - edge).max(edge));
        let open_upward = anchor.y >= 180.0;
        let max_h = if open_upward {
            (anchor.y - u - edge).clamp(140.0, 360.0)
        } else {
            (window.height - (anchor.y + anchor.height + u) - edge).clamp(140.0, 360.0)
        };

        let card = mouse_area(
            container(column![
                search_header,
                h_divider(),
                action_bar,
                h_divider(),
                scrollable(list).height(Length::Shrink).width(Length::Fill),
            ])
            .width(card_width)
            .max_height(max_h)
            .clip(true)
            .style(move |_| container::Style {
                background: Some(color(T.bg.panel).into()),
                border: iced::Border {
                    color: color(T.border.button),
                    width: 1.0,
                    radius: (u * 2.0).into(),
                },
                shadow: iced::Shadow {
                    color: iced::Color::from_rgba(0., 0., 0., 0.5),
                    offset: iced::Vector::new(0., 8.),
                    blur_radius: 24.,
                },
                ..Default::default()
            }),
        )
        .on_press(Message::Noop)
        .on_right_press(Message::Noop)
        .on_middle_press(Message::Noop)
        .on_scroll(|_| Message::Noop);

        let positioned = if open_upward {
            let bottom = (window.height - anchor.y + u).max(edge);
            container(card)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_y(alignment::Vertical::Bottom)
                .padding(Padding {
                    top: edge,
                    right: edge,
                    bottom,
                    left,
                })
        } else {
            let top = (anchor.y + anchor.height + u).max(edge);
            container(card)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_y(alignment::Vertical::Top)
                .padding(Padding {
                    top,
                    right: edge,
                    bottom: edge,
                    left,
                })
        };

        let backdrop = mouse_area(positioned)
            .on_press(Message::ClosePicker)
            .on_right_press(Message::ClosePicker)
            .on_middle_press(Message::ClosePicker)
            .on_scroll(|_| Message::Noop)
            .interaction(mouse::Interaction::Idle);

        Some(crate::files::pointer_shield(backdrop))
    }

    pub(crate) fn body_view(&self) -> Element<'_, Message> {
        if self.hits.is_empty() {
            if !self.services.is_empty()
                && !self.entries.is_empty()
                && self
                    .services
                    .iter()
                    .all(|src| self.disabled.contains(&src.id))
            {
                let u = T.sizes.unit;
                return container(
                    column![
                        text("All container log sources are hidden.")
                            .size(T.fonts.log_size)
                            .color(color(T.text.muted)),
                        button(text("Show all containers").size(T.fonts.log_size))
                            .padding([u, u * 2.0])
                            .style(secondary_button_style)
                            .on_press(Message::AllSources),
                    ]
                    .spacing(u * 2.0)
                    .align_x(alignment::Horizontal::Center),
                )
                .center(Length::Fill)
                .style(|_| container::Style::default().background(color(T.bg.editor)))
                .into();
            }
            let message = if self.services.is_empty() {
                if self.selected.is_some() {
                    "No logs are available for this selection yet."
                } else {
                    "No log sources are available yet."
                }
            } else if self.entries.is_empty() {
                "No log lines are available yet."
            } else if self.level != LevelFilter::All {
                "No log lines match this severity filter."
            } else if !self.query.is_empty() {
                "No matching lines. Try a different filter or clear the search."
            } else {
                "No log lines are available yet."
            };
            return container(
                text(message)
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            )
            .center(Length::Fill)
            .style(|_| container::Style::default().background(color(T.bg.editor)))
            .into();
        }
        Element::new(LogRows {
            entries: &self.entries,
            hits: &self.hits,
            search_hits: &self.search_hits,
            current_match: self
                .search_cursor
                .and_then(|cursor| self.search_hits.get(cursor).copied()),
            services: &self.services,
            selected_entry: self.selected_entry,
            offset: self.offset,
            follow: self.follow,
            wrap: self.wrap,
            timestamps: self.timestamps,
            viewport: self.viewport.clone(),
        })
    }
}

fn source_dot<'a>(tint: crate::theme::Rgba, size: f32) -> Element<'a, Message> {
    container(Space::new())
        .width(size)
        .height(size)
        .style(move |_| container::Style {
            background: Some(color(tint).into()),
            border: iced::border::rounded(size / 2.0),
            ..Default::default()
        })
        .into()
}

fn trigger_tooltip(enabled: &[(usize, &Source)], total: usize, scope: Option<&str>) -> String {
    if enabled.len() == total {
        return match scope {
            Some(s) => format!("Filter containers in {s}"),
            None => "Filter containers in log stream".into(),
        };
    }
    if enabled.is_empty() {
        return "No containers selected — click to choose".into();
    }
    let shown: Vec<&str> = enabled
        .iter()
        .take(6)
        .map(|(_, s)| s.name.as_str())
        .collect();
    if enabled.len() > 6 {
        format!(
            "Showing: {}, … +{} more",
            shown.join(", "),
            enabled.len() - 6
        )
    } else {
        format!("Showing: {}", shown.join(", "))
    }
}

const MAX_CHARS: usize = 22;

fn source_label(name: &str) -> String {
    let mut chars = name.chars();
    let prefix: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

/// Strips ANSI terminal escape sequences (CSI, OSC, 2-byte ESC) for plain-text display.
fn strip_ansi(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('\x1b') {
        return std::borrow::Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != 0x1b {
            i += 1;
            continue;
        }
        out.push_str(&text[last..i]);
        i = match bytes.get(i + 1) {
            Some(b'[') => {
                let mut j = i + 2;
                while j < bytes.len() && !(0x40..=0x7e).contains(&bytes[j]) {
                    j += 1;
                }
                if j < bytes.len() { j + 1 } else { bytes.len() }
            }
            Some(b']') => {
                let mut j = i + 2;
                while j < bytes.len() {
                    if bytes[j] == 0x07 {
                        j += 1;
                        break;
                    }
                    if bytes[j] == 0x1b && bytes.get(j + 1) == Some(&b'\\') {
                        j += 2;
                        break;
                    }
                    j += 1;
                }
                j
            }
            Some(_) => i + 2,
            None => bytes.len(),
        };
        last = i;
    }
    out.push_str(&text[last..]);
    std::borrow::Cow::Owned(out)
}

/// Hides a leading timestamp that repeats the row's own time column. Display only.
fn without_leading_timestamp(text: &str) -> &str {
    let b = text.as_bytes();
    let digits =
        |at: usize, n: usize| b.len() >= at + n && b[at..at + n].iter().all(u8::is_ascii_digit);
    if !(digits(0, 4)
        && digits(5, 2)
        && digits(8, 2)
        && digits(11, 2)
        && digits(14, 2)
        && digits(17, 2))
    {
        return text;
    }
    let sep = b[4];
    if !matches!(sep, b'-' | b'/') || b[7] != sep || b[13] != b':' || b[16] != b':' {
        return text;
    }
    if !(b[10] == b' ' || (b[10] == b'T' && sep == b'-')) {
        return text;
    }
    let mut end = 19;
    if b.get(end) == Some(&b'.') {
        end += 1;
        let start = end;
        while b.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        if end == start {
            return text;
        }
    }
    let rest = &text[end..];
    let zone = if rest.starts_with(" UTC") {
        4
    } else if rest.starts_with(" Z") || rest.starts_with('Z') {
        rest.find('Z').map_or(0, |i| i + 1)
    } else if matches!(b.get(end), Some(b'+' | b'-')) && digits(end + 1, 2) {
        if b.get(end + 3) == Some(&b':') && digits(end + 4, 2) {
            6
        } else if digits(end + 3, 2) {
            5
        } else {
            0
        }
    } else {
        0
    };
    let rest = &text[end + zone..];
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        rest.trim_start()
    } else {
        text
    }
}

struct LogRows<'a> {
    entries: &'a [Entry],
    hits: &'a [usize],
    /// Entry indexes that match the search, ascending.
    search_hits: &'a [usize],
    /// The match the search stepper is on (an entry index).
    current_match: Option<usize>,
    services: &'a [Source],
    selected_entry: Option<usize>,
    offset: f32,
    follow: bool,
    wrap: bool,
    timestamps: bool,
    viewport: Rc<Cell<Size>>,
}
impl LogRows<'_> {
    fn rows(&self, width: f32) -> RowLayout {
        RowLayout::new(
            self.entries,
            self.hits,
            self.wrap,
            self.timestamps,
            source_column_width(self.services),
            width,
        )
    }

    fn scroll_offset(&self, rows: &RowLayout, height: f32) -> f32 {
        if self.follow {
            (rows.total() - height).max(0.0)
        } else {
            self.offset
        }
    }
}

impl Widget<Message, iced::Theme, iced::Renderer> for LogRows<'_> {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }
    fn layout(
        &mut self,
        _: &mut Tree,
        _: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let size = limits.max();
        self.viewport.set(size);
        layout::Node::new(size)
    }
    fn update(
        &mut self,
        _: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &iced::Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        let bounds = layout.bounds();
        if !cursor.is_over(bounds) {
            return;
        }
        match event {
            Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                let d = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => -y * T.sizes.log_row * 3.0,
                    mouse::ScrollDelta::Pixels { y, .. } => -y,
                };
                shell.publish(Message::Scroll(d));
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(p) = cursor.position_in(bounds) {
                    let rows = self.rows(bounds.width);
                    let offset = self.scroll_offset(&rows, bounds.height);
                    let i = rows.index_at(p.y + offset);
                    if i < self.hits.len() {
                        shell.publish(Message::ClickRow(i));
                        shell.capture_event();
                    }
                }
            }
            _ => {}
        }
    }
    fn draw(
        &self,
        _: &Tree,
        renderer: &mut iced::Renderer,
        _: &iced::Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        let b = layout.bounds();
        let h = T.sizes.log_row;
        let rows = self.rows(b.width);
        let offset = self.scroll_offset(&rows, b.height);
        let hover = cursor.position_in(b).map(|p| rows.index_at(p.y + offset));
        let first = rows.index_at(offset);
        let last = rows
            .index_at(offset + b.height)
            .saturating_add(2)
            .min(self.hits.len());
        let font = Font {
            family: iced::font::Family::Name(T.fonts.code_family),
            ..Font::default()
        };
        let cw = char_width();
        let source_width = source_column_width(self.services);
        let source_x = b.x + T.sizes.unit * 3.0 + time_lead(self.timestamps);
        let level_x = b.x + level_offset(self.timestamps, source_width);
        let message_x = b.x + message_offset(self.timestamps, source_width);
        let columns = message_columns(b.width, self.timestamps, source_width);
        renderer.with_layer(b, |r| {
            r.fill_quad(
                renderer::Quad {
                    bounds: b,
                    ..Default::default()
                },
                color(T.bg.editor),
            );
            for i in first..last {
                let hit_idx = self.hits[i];
                let entry = &self.entries[hit_idx];
                let row_top = rows.top(i);
                let row_h = rows.top(i + 1) - row_top;
                let y = b.y + row_top - offset;
                let selected = self.selected_entry == Some(hit_idx);
                let (tint, level_color) = match entry.line.level {
                    LogLevel::Warn => (Some(T.bg.warn), T.status.warn),
                    LogLevel::Error => (Some(T.bg.error), T.text.error),
                    _ => (None, T.text.link),
                };
                if selected {
                    r.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle::new(Point::new(b.x, y), Size::new(b.width, row_h)),
                            ..Default::default()
                        },
                        color(T.bg.selection),
                    );
                    r.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle::new(Point::new(b.x, y), Size::new(2.0, row_h)),
                            ..Default::default()
                        },
                        color(T.border.accent),
                    );
                } else if let Some(bg) = tint {
                    r.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle::new(Point::new(b.x, y), Size::new(b.width, row_h)),
                            ..Default::default()
                        },
                        color(bg),
                    );
                } else if hover == Some(i) {
                    r.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle::new(Point::new(b.x, y), Size::new(b.width, row_h)),
                            ..Default::default()
                        },
                        iced::Color::from_rgba(1.0, 1.0, 1.0, 0.03),
                    );
                }
                let svc = self
                    .services
                    .iter()
                    .position(|src| src.id == entry.id)
                    .unwrap_or(0);
                let name = self.services.get(svc).map_or("", |src| src.name.as_str());
                let level = entry
                    .line
                    .tag
                    .clone()
                    .unwrap_or_else(|| format!("{:?}", entry.line.level).to_uppercase());
                if self.search_hits.binary_search(&hit_idx).is_ok() {
                    let tint = if self.current_match == Some(hit_idx) {
                        T.bg.search_match_current
                    } else {
                        T.bg.search_match
                    };
                    r.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle::new(Point::new(b.x, y), Size::new(b.width, row_h)),
                            ..Default::default()
                        },
                        color(tint),
                    );
                }
                let x = b.x + T.sizes.unit * 3.0;
                let mut cells: Vec<(String, f32, f32, crate::theme::Rgba)> = Vec::with_capacity(3);
                if self.timestamps {
                    let time = entry.line.at.strftime("%H:%M:%S%.3f").to_string();
                    cells.push((
                        time,
                        x,
                        12.0 * cw,
                        if selected {
                            T.text.secondary
                        } else if tint.is_some() {
                            T.text.muted
                        } else {
                            T.text.line_number
                        },
                    ));
                }
                cells.push((source_label(name), source_x, source_width, T.log_color(svc)));
                cells.push((
                    level,
                    level_x,
                    5.0 * cw,
                    if selected && entry.line.level == LogLevel::Error {
                        T.text.error_on_selection
                    } else if selected && entry.line.level == LogLevel::Warn {
                        T.text.warn_card_title
                    } else {
                        level_color
                    },
                ));
                let message = message_text(entry);
                let message_w = (b.x + b.width - message_x).max(0.0);
                let lines = if self.wrap {
                    wrap_lines(&message, columns)
                } else {
                    vec![message]
                };
                for (s, px, width, c) in cells {
                    draw_cell(r, font, s, px, y, width, h, c, b);
                }
                for (line_no, line) in lines.into_iter().enumerate() {
                    draw_cell(
                        r,
                        font,
                        line,
                        message_x,
                        y + line_no as f32 * h,
                        message_w,
                        h,
                        T.text.primary,
                        b,
                    );
                }
            }
            let total_h = rows.total();
            if total_h > b.height && b.height > 0.0 {
                let thumb_h = ((b.height / total_h) * b.height).max(20.0).min(b.height);
                let max_off = (total_h - b.height).max(1.0);
                let thumb_y = b.y + (offset / max_off) * (b.height - thumb_h);
                r.fill_quad(
                    renderer::Quad {
                        bounds: Rectangle {
                            x: b.x + b.width - 6.0,
                            y: thumb_y + 2.0,
                            width: 4.0,
                            height: (thumb_h - 4.0).max(8.0),
                        },
                        border: iced::border::rounded(2.0),
                        ..Default::default()
                    },
                    color(T.bg.active),
                );
            }
        });
    }
    fn mouse_interaction(
        &self,
        _: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
        _: &iced::Renderer,
    ) -> mouse::Interaction {
        let b = layout.bounds();
        if let Some(p) = cursor.position_in(b) {
            let rows = self.rows(b.width);
            let offset = self.scroll_offset(&rows, b.height);
            if rows.index_at(p.y + offset) < self.hits.len() {
                return mouse::Interaction::Pointer;
            }
        }
        mouse::Interaction::default()
    }
}

/// Paints one text cell in a row. Single-line cells sit on the row's centre line.
#[allow(clippy::too_many_arguments)]
fn draw_cell(
    r: &mut iced::Renderer,
    font: Font,
    content: String,
    px: f32,
    y: f32,
    width: f32,
    h: f32,
    c: crate::theme::Rgba,
    clip: Rectangle,
) {
    use iced::advanced::text::Renderer as _;
    r.fill_text(
        Text {
            content,
            bounds: Size::new(width, h),
            size: Pixels(T.fonts.log_size),
            line_height: LineHeight::Absolute(Pixels(h)),
            font,
            align_x: Alignment::Left,
            align_y: alignment::Vertical::Center,
            shaping: Shaping::Basic,
            wrapping: Wrapping::None,
        },
        Point::new(px, y + h / 2.0),
        color(c),
        Rectangle::new(Point::new(px, y), Size::new(width, h))
            .intersection(&clip)
            .unwrap_or(Rectangle::new(Point::ORIGIN, Size::ZERO)),
    );
}

/// Vertical placement of the visible rows. Each row is one log line tall, or one row per
/// wrapped line when wrapping. Wrapping keeps a prefix table so scrolling stays exact.
struct RowLayout {
    line: f32,
    count: usize,
    /// Top of every row followed by the total height. Present only when wrapping.
    tops: Option<Vec<f32>>,
}

impl RowLayout {
    fn new(
        entries: &[Entry],
        hits: &[usize],
        wrap: bool,
        timestamps: bool,
        source_width: f32,
        width: f32,
    ) -> Self {
        let line = T.sizes.log_row;
        let count = hits.len();
        if !wrap {
            return Self {
                line,
                count,
                tops: None,
            };
        }
        let columns = message_columns(width, timestamps, source_width);
        let mut tops = Vec::with_capacity(count + 1);
        let mut y = 0.0;
        tops.push(y);
        for &hit in hits {
            let lines = wrapped_line_count(&message_text(&entries[hit]), columns);
            y += lines as f32 * line;
            tops.push(y);
        }
        Self {
            line,
            count,
            tops: Some(tops),
        }
    }

    fn total(&self) -> f32 {
        self.top(self.count)
    }

    fn top(&self, row: usize) -> f32 {
        match &self.tops {
            Some(tops) => tops[row.min(tops.len() - 1)],
            None => row as f32 * self.line,
        }
    }

    /// Index of the row under `y`. Past the last row this returns the row count.
    fn index_at(&self, y: f32) -> usize {
        match &self.tops {
            Some(tops) => tops.partition_point(|&top| top <= y).saturating_sub(1),
            None => (y / self.line).max(0.0) as usize,
        }
    }
}

fn char_width() -> f32 {
    T.fonts.log_size * 0.6
}

fn source_column_width(services: &[Source]) -> f32 {
    services
        .iter()
        .map(|src| src.name.chars().count())
        .max()
        .unwrap_or_default()
        .clamp(8, MAX_CHARS + 1) as f32
        * char_width()
}

/// Space before the source column: the timestamp column and its gap, when shown.
fn time_lead(timestamps: bool) -> f32 {
    if timestamps { 14.0 * char_width() } else { 0.0 }
}

/// Offset of the level column from the row's left edge.
fn level_offset(timestamps: bool, source_width: f32) -> f32 {
    T.sizes.unit * 3.0 + time_lead(timestamps) + 2.0 * char_width() + source_width
}

fn message_offset(timestamps: bool, source_width: f32) -> f32 {
    level_offset(timestamps, source_width) + 7.0 * char_width()
}

fn message_columns(width: f32, timestamps: bool, source_width: f32) -> usize {
    let available = width - message_offset(timestamps, source_width);
    ((available / char_width()).floor().max(1.0)) as usize
}

fn message_text(entry: &Entry) -> String {
    without_leading_timestamp(&strip_ansi(&entry.line.text)).to_owned()
}

fn wrapped_line_count(text: &str, columns: usize) -> usize {
    text.chars().count().div_ceil(columns).max(1)
}

fn wrap_lines(text: &str, columns: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return vec![String::new()];
    }
    chars
        .chunks(columns)
        .map(|chunk| chunk.iter().collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{
        BackendEvent, Health, LogStream, ResourceKind, ResourceSnapshot, StoreConfig,
    };

    #[test]
    fn leading_timestamps_are_hidden_for_display_only() {
        for (input, shown) in [
            ("2026-12-12 15:56:36.455 UTC [64] LOG:  x", "[64] LOG:  x"),
            ("2026-12-12 15:56:36 started", "started"),
            ("2026-12-12 15:56:36.1 Z hi", "hi"),
            ("2026-12-12T15:56:36.455Z hello", "hello"),
            ("2026-12-12T15:56:36+02:00 hello", "hello"),
            ("2026-12-12T15:56:36-0500 hello", "hello"),
            ("2026/12/12 10:00:00 [error] x", "[error] x"),
            ("2026-12-12 15:56:36", ""),
            ("2026-12-12 15:56:36x nope", "2026-12-12 15:56:36x nope"),
            ("12:00:00 short", "12:00:00 short"),
            ("2026-12-12 no time", "2026-12-12 no time"),
            ("plain", "plain"),
            ("é", "é"),
        ] {
            assert_eq!(without_leading_timestamp(input), shown, "{input}");
        }
    }

    #[test]
    fn source_labels_are_short_and_preserve_short_names() {
        assert_eq!(source_label("api"), "api");
        assert_eq!(
            source_label("service-with-a-very-long-docker-name"),
            "service-with-a-very-lo…"
        );
    }

    #[test]
    fn all_sources_and_follow_controls_restore_expected_state() {
        let mut logs = Logs::default();
        let a = ResourceId::new(
            &BackendId("docker:test".into()),
            ResourceKind::ComposeService,
            "a",
        );
        let b = ResourceId::new(
            &BackendId("docker:test".into()),
            ResourceKind::ComposeService,
            "b",
        );
        logs.services = vec![
            Source {
                id: a.clone(),
                name: "api".into(),
                group: None,
            },
            Source {
                id: b.clone(),
                name: "worker".into(),
                group: None,
            },
        ];
        logs.disabled.extend([a, b]);
        logs.update(Message::AllSources);
        assert!(logs.disabled.is_empty());

        assert!(logs.follow);
        logs.update(Message::Follow);
        assert!(!logs.follow);
        logs.update(Message::Follow);
        assert!(logs.follow);

        logs.query = "needle".into();
        logs.update(Message::Filter(String::new()));
        assert!(logs.query.is_empty());
    }

    #[test]
    fn selection_filters_merge_and_controls() {
        let store = Store::new(StoreConfig::default());
        let backend = BackendId("docker:test".into());
        let root = ResourceId::new(&backend, ResourceKind::ComposeProject, "stack");
        let a = ResourceId::new(&backend, ResourceKind::Container, "a");
        let b = ResourceId::new(&backend, ResourceKind::Container, "b");
        for (id, parent) in [
            (&root, None),
            (&a, Some(root.clone())),
            (&b, Some(root.clone())),
        ] {
            store.apply(BackendEvent::Upsert(ResourceSnapshot {
                id: id.clone(),
                parent,
                name: id.key.clone(),
                health: Health::Running,
                labels: Default::default(),
                detail: Default::default(),
            }));
        }
        for (id, time, content) in [
            (&a, "2026-01-01T00:00:02Z", "later"),
            (&b, "2026-01-01T00:00:01Z", "earlier"),
        ] {
            store.apply(BackendEvent::Log(
                id.clone(),
                LogLine {
                    at: time.parse().unwrap(),
                    stream: LogStream::Stdout,
                    level: LogLevel::Info,
                    tag: None,
                    text: content.into(),
                },
            ));
        }
        let mut logs = Logs::default();
        logs.refresh(&store, &backend);
        assert_eq!(
            logs.entries
                .iter()
                .map(|e| e.line.text.as_str())
                .collect::<Vec<_>>(),
            ["earlier", "later"]
        );
        logs.update(Message::Filter("LATER".into()));
        assert_eq!(logs.hits.len(), 1);
        logs.update(Message::Filter(String::new()));
        logs.update(Message::Toggle(a.clone()));
        assert_eq!(logs.hits.len(), 1);
        logs.select(&store, Some(&a));
        assert_eq!(logs.entries.len(), 1);
        assert_eq!(logs.entries[0].id, a);
        logs.select(&store, Some(&root));
        assert_eq!(logs.entries.len(), 2);
    }
    #[test]
    fn incremental_cache_handles_out_of_order_eviction_and_removal() {
        let store = Store::new(StoreConfig {
            log_cap: 2,
            ..StoreConfig::default()
        });
        let backend = BackendId("docker:test".into());
        let service = ResourceId::new(&backend, ResourceKind::ComposeService, "stack/api");
        let container = ResourceId::new(&backend, ResourceKind::Container, "container");
        for (id, parent) in [(&service, None), (&container, Some(service.clone()))] {
            store.apply(BackendEvent::Upsert(ResourceSnapshot {
                id: id.clone(),
                parent,
                name: id.key.clone(),
                health: Health::Running,
                labels: Default::default(),
                detail: Default::default(),
            }));
        }
        let add = |time: &str, message: &str| {
            store.apply(BackendEvent::Log(
                container.clone(),
                LogLine {
                    at: time.parse().unwrap(),
                    stream: LogStream::Stdout,
                    level: LogLevel::Info,
                    tag: None,
                    text: message.into(),
                },
            ))
        };
        add("2026-01-01T00:00:02Z", "two");
        let mut logs = Logs::default();
        logs.refresh(&store, &backend);
        assert_eq!(logs.entries[0].source, container);
        assert_eq!(logs.entries[0].id, service);
        let cursor = logs.cursors[&container];
        logs.refresh(&store, &backend);
        assert_eq!(logs.entries.len(), 1);
        assert_eq!(logs.cursors[&container], cursor);
        add("2026-01-01T00:00:01Z", "one");
        logs.refresh(&store, &backend);
        assert_eq!(
            logs.entries
                .iter()
                .map(|e| e.line.text.as_str())
                .collect::<Vec<_>>(),
            ["one", "two"]
        );
        add("2026-01-01T00:00:03Z", "three");
        logs.refresh(&store, &backend);
        assert_eq!(
            logs.entries
                .iter()
                .map(|e| e.line.text.as_str())
                .collect::<Vec<_>>(),
            ["one", "three"]
        );
        store.apply(BackendEvent::Removed(container.clone()));
        logs.refresh(&store, &backend);
        assert!(logs.entries.is_empty());
        assert!(!logs.cursors.contains_key(&container));
    }

    #[test]
    fn level_filter_click_inspect_and_copy_selected_line() {
        let store = Store::new(StoreConfig::default());
        let backend = BackendId("docker:test".into());
        let api = ResourceId::new(&backend, ResourceKind::Container, "api");
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: api.clone(),
            parent: None,
            name: "api".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: Default::default(),
        }));
        for (time, level, text) in [
            ("2026-01-01T00:00:01Z", LogLevel::Info, "started"),
            ("2026-01-01T00:00:02Z", LogLevel::Warn, "slow query"),
            ("2026-01-01T00:00:03Z", LogLevel::Error, "crash"),
        ] {
            store.apply(BackendEvent::Log(
                api.clone(),
                LogLine {
                    at: time.parse().unwrap(),
                    stream: LogStream::Stdout,
                    level,
                    tag: None,
                    text: text.into(),
                },
            ));
        }
        let mut logs = Logs::default();
        logs.refresh(&store, &backend);
        assert_eq!(logs.hits.len(), 3);

        let first_seq = logs.entries[0].seq;
        logs.update(Message::Level(LevelFilter::Error));
        assert!(logs.focus_evidence(&api, first_seq));
        assert!(!logs.follow);
        assert_eq!(logs.selected_entry, Some(0));
        assert_eq!(logs.hits.len(), 3);
        assert!(!logs.focus_evidence(&api, u64::MAX));

        logs.update(Message::Level(LevelFilter::Warn));
        assert_eq!(logs.hits.len(), 2);
        logs.update(Message::Level(LevelFilter::Error));
        assert_eq!(logs.hits.len(), 1);
        assert_eq!(logs.entries[logs.hits[0]].line.text, "crash");

        assert_eq!(logs.update(Message::ClickRow(0)), None);
        assert_eq!(logs.selected_entry, Some(2));
        assert_eq!(
            logs.update(Message::ExplainSelected),
            Some(Action::Explain(api.clone(), logs.entries[2].seq))
        );
        let Some(Action::Copy(copied)) = logs.update(Message::CopySelected) else {
            panic!("expected copy action");
        };
        assert!(copied.contains("api") && copied.contains("crash"));
        assert_eq!(
            logs.update(Message::ClickRow(0)),
            Some(Action::Inspect(api.clone()))
        );
        assert_eq!(logs.update(Message::ClearScope), Some(Action::ClearScope));
    }

    #[test]
    fn strip_ansi_removes_csi_osc_and_preserves_plain_and_utf8_text() {
        assert!(matches!(
            strip_ansi("plain log line"),
            std::borrow::Cow::Borrowed("plain log line")
        ));
        let nest = "\x1b[95m[Nest] 1  - \x1b[39m12/16/2026, 7:47:00 AM \x1b[95m DEBUG\x1b[39m \x1b[38;5;3m[JobQueue] \x1b[39m\x1b[95mJob café added\x1b[39m";
        assert_eq!(
            strip_ansi(nest),
            "[Nest] 1  - 12/16/2026, 7:47:00 AM  DEBUG [JobQueue] Job café added"
        );
        assert_eq!(
            strip_ansi("\x1b]0;window title\x07hello \x1b]2;st\x1b\\world\x1bM!"),
            "hello world!"
        );
        assert_eq!(strip_ansi("dangling\x1b[38;5"), "dangling");

        let store = Store::new(StoreConfig::default());
        let backend = BackendId("docker:test".into());
        let api = ResourceId::new(&backend, ResourceKind::Container, "api");
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: api.clone(),
            parent: None,
            name: "api".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: Default::default(),
        }));
        store.apply(BackendEvent::Log(
            api,
            LogLine {
                at: "2026-01-01T00:00:01Z".parse().unwrap(),
                stream: LogStream::Stdout,
                level: LogLevel::Info,
                tag: None,
                text: nest.into(),
            },
        ));
        let mut logs = Logs::default();
        logs.refresh(&store, &backend);
        logs.update(Message::Filter("debug [jobqueue]".into()));
        assert_eq!(logs.hits.len(), 1);
        assert_eq!(logs.update(Message::ClickRow(0)), None);
        let Some(Action::Copy(copied)) = logs.update(Message::CopySelected) else {
            panic!("expected copy action");
        };
        assert!(!copied.contains('\x1b'));
        assert!(copied.contains("[JobQueue] Job café added"));
    }

    fn setup_multi_project_logs() -> (Store, BackendId, Logs, ResourceId, ResourceId, ResourceId) {
        let store = Store::new(StoreConfig::default());
        let backend = BackendId("docker:test".into());
        let alpha = ResourceId::new(&backend, ResourceKind::ComposeProject, "alpha");
        let beta = ResourceId::new(&backend, ResourceKind::ComposeProject, "beta");
        let svc_api = ResourceId::new(&backend, ResourceKind::ComposeService, "alpha/api");
        let svc_db = ResourceId::new(&backend, ResourceKind::ComposeService, "alpha/postgres");
        let svc_web = ResourceId::new(&backend, ResourceKind::ComposeService, "beta/web");
        let c_api = ResourceId::new(&backend, ResourceKind::Container, "alpha-api-1");
        let c_db = ResourceId::new(&backend, ResourceKind::Container, "alpha-postgres-1");
        let c_web = ResourceId::new(&backend, ResourceKind::Container, "beta-web-1");
        for (id, parent, name) in [
            (&alpha, None, "alpha"),
            (&beta, None, "beta"),
            (&svc_api, Some(alpha.clone()), "api"),
            (&svc_db, Some(alpha.clone()), "postgres"),
            (&svc_web, Some(beta.clone()), "web"),
            (&c_api, Some(svc_api.clone()), "alpha-api-1"),
            (&c_db, Some(svc_db.clone()), "alpha-postgres-1"),
            (&c_web, Some(svc_web.clone()), "beta-web-1"),
        ] {
            store.apply(BackendEvent::Upsert(ResourceSnapshot {
                id: id.clone(),
                parent,
                name: name.into(),
                health: Health::Running,
                labels: Default::default(),
                detail: Default::default(),
            }));
        }
        for (cid, at, msg) in [
            (&c_api, "2026-01-01T00:00:01Z", "api ready"),
            (&c_db, "2026-01-01T00:00:02Z", "pg ready"),
            (&c_web, "2026-01-01T00:00:03Z", "web ready"),
        ] {
            store.apply(BackendEvent::Log(
                cid.clone(),
                LogLine {
                    at: at.parse().unwrap(),
                    stream: LogStream::Stdout,
                    level: LogLevel::Info,
                    tag: None,
                    text: msg.into(),
                },
            ));
        }
        let mut logs = Logs::default();
        logs.refresh(&store, &backend);
        (store, backend, logs, svc_api, svc_db, svc_web)
    }

    #[test]
    fn picker_filtering_navigation_solo_and_select_all_none() {
        let (store, backend, mut logs, svc_api, svc_db, svc_web) = setup_multi_project_logs();
        assert_eq!(logs.services.len(), 3);
        assert_eq!(logs.hits.len(), 3);
        assert!(!logs.is_picker_open());

        assert_eq!(
            logs.update(Message::TogglePicker),
            Some(Action::FocusPicker)
        );
        assert!(logs.is_picker_open());
        assert!(
            logs.picker_view(Size::new(1440.0, 900.0), T.sizes.logs_height)
                .is_some()
        );

        // Filter by project group and container name tokens.
        logs.update(Message::PickerQuery("alpha post".into()));
        let filtered = logs.filtered_sources();
        assert_eq!(filtered.len(), 1);
        assert_eq!(logs.services[filtered[0]].id, svc_db);

        // Filtered SelectNone / SelectAll only touch matching items.
        logs.update(Message::PickerSelectNone);
        assert_eq!(logs.disabled.len(), 1);
        assert!(logs.disabled.contains(&svc_db));
        assert_eq!(logs.hits.len(), 2);

        logs.update(Message::PickerSelectAll);
        assert!(logs.disabled.is_empty());
        assert_eq!(logs.hits.len(), 3);

        // Clear query and navigate with move_picker + accept_picker.
        logs.update(Message::PickerQuery(String::new()));
        assert_eq!(logs.filtered_sources().len(), 3);
        logs.move_picker(-1);
        assert_eq!(logs.picker_selected, 2);
        logs.move_picker(1);
        assert_eq!(logs.picker_selected, 0);
        logs.accept_picker();
        assert_eq!(logs.disabled.len(), 1);
        assert_eq!(logs.hits.len(), 2);

        // Refreshing unscoped logs preserves disabled Compose service IDs.
        logs.refresh(&store, &backend);
        assert_eq!(logs.disabled.len(), 1);
        assert_eq!(logs.hits.len(), 2);

        // Solo isolates one source, and calling Solo again restores all.
        logs.update(Message::Solo(svc_web.clone()));
        assert_eq!(logs.hits.len(), 1);
        assert!(!logs.disabled.contains(&svc_web));
        assert!(logs.disabled.contains(&svc_api));
        assert!(logs.disabled.contains(&svc_db));

        logs.refresh(&store, &backend);
        assert_eq!(logs.hits.len(), 1);
        assert!(logs.disabled.contains(&svc_api));
        assert!(logs.disabled.contains(&svc_db));

        logs.update(Message::Solo(svc_web.clone()));
        assert!(logs.disabled.is_empty());
        assert_eq!(logs.hits.len(), 3);

        logs.update(Message::ClosePicker);
        assert!(!logs.is_picker_open());
    }

    #[test]
    fn picker_auto_closes_and_prunes_disabled_when_sources_drop() {
        let (store, backend, mut logs, svc_api, svc_db, svc_web) = setup_multi_project_logs();
        let _ = logs.update(Message::TogglePicker);
        assert!(logs.is_picker_open());

        logs.update(Message::Solo(svc_api.clone()));
        assert!(logs.disabled.contains(&svc_db));
        assert!(logs.disabled.contains(&svc_web));

        // Selecting a single container drops sources to 1 -> picker closes & disabled resets.
        let c_api = ResourceId::new(&backend, ResourceKind::Container, "alpha-api-1");
        logs.select(&store, Some(&c_api));
        assert!(!logs.is_picker_open());
        assert!(logs.disabled.is_empty());
        assert_eq!(logs.services.len(), 1);

        // Opening picker with <= 1 source is a no-op.
        assert_eq!(logs.update(Message::TogglePicker), None);
        assert!(!logs.is_picker_open());
    }

    #[test]
    fn trigger_tooltip_summarizes_all_empty_and_subset_states() {
        let (_store, _backend, logs, _svc_api, _svc_db, _svc_web) = setup_multi_project_logs();
        let all: Vec<(usize, &Source)> = logs.services.iter().enumerate().collect();
        assert_eq!(
            trigger_tooltip(&all, 3, None),
            "Filter containers in log stream"
        );
        assert_eq!(
            trigger_tooltip(&all, 3, Some("alpha")),
            "Filter containers in alpha"
        );
        assert_eq!(
            trigger_tooltip(&[], 3, None),
            "No containers selected — click to choose"
        );
        assert!(trigger_tooltip(&all[..1], 3, None).starts_with("Showing: "));
    }
}

#[cfg(test)]
mod search_tests {
    use super::*;
    use dockyard_core::{
        BackendEvent, Health, LogStream, ResourceKind, ResourceSnapshot, StoreConfig,
    };

    /// One container `api` with the given `(time, text)` lines.
    fn store_with(lines: &[(String, &str)]) -> (Store, BackendId, ResourceId) {
        let store = Store::new(StoreConfig::default());
        let backend = BackendId("docker:test".into());
        let api = ResourceId::new(&backend, ResourceKind::Container, "api");
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: api.clone(),
            parent: None,
            name: "api".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: Default::default(),
        }));
        for (time, text) in lines {
            store.apply(BackendEvent::Log(
                api.clone(),
                LogLine {
                    at: time.parse().unwrap(),
                    stream: LogStream::Stdout,
                    level: LogLevel::Info,
                    tag: None,
                    text: (*text).into(),
                },
            ));
        }
        (store, backend, api)
    }

    fn fixed_lines() -> Vec<(String, &'static str)> {
        [
            ("2026-01-01T00:00:01Z", "GET /api 200"),
            ("2026-01-01T00:00:02Z", "Error: db down"),
            ("2026-01-01T00:00:03Z", "error again"),
            ("2026-01-01T00:00:04Z", "healthy"),
        ]
        .into_iter()
        .map(|(time, text)| (time.to_owned(), text))
        .collect()
    }

    #[test]
    fn search_counts_matches_and_steps_through_them() {
        let (store, backend, api) = store_with(&fixed_lines());
        let mut logs = Logs::default();
        logs.refresh(&store, &backend);
        logs.select(&store, Some(&api));
        logs.update(Message::Filter("ERROR".into()));
        assert_eq!(logs.search_hits.len(), 2, "case-insensitive substring");
        assert_eq!(logs.hits.len(), 2, "only matches is on by default");

        logs.update(Message::ToggleOnlyMatches);
        assert_eq!(logs.hits.len(), 4, "highlight mode keeps every line");
        assert_eq!(logs.search_hits.len(), 2);

        logs.update(Message::NextMatch);
        assert_eq!(logs.search_cursor, Some(0));
        assert_eq!(logs.selected_entry, Some(logs.search_hits[0]));
        logs.update(Message::NextMatch);
        assert_eq!(logs.search_cursor, Some(1));
        logs.update(Message::NextMatch);
        assert_eq!(logs.search_cursor, Some(0), "wraps forward");
        logs.update(Message::PrevMatch);
        assert_eq!(logs.search_cursor, Some(1), "wraps backward");
    }

    #[test]
    fn regex_search_and_invalid_pattern_error_state() {
        let (store, backend, _api) = store_with(&fixed_lines());
        let mut logs = Logs::default();
        logs.refresh(&store, &backend);
        logs.update(Message::ToggleRegex);
        logs.update(Message::Filter("(".into()));
        assert!(logs.search_error.is_some());
        assert_eq!(logs.hits.len(), 4, "an invalid pattern hides nothing");
        assert!(logs.search_hits.is_empty());

        logs.update(Message::Filter("^error".into()));
        assert_eq!(logs.search_error, None);
        assert_eq!(
            logs.search_hits.len(),
            2,
            "anchored regex is case-insensitive"
        );
        logs.update(Message::Filter("err(or)".into()));
        assert_eq!(logs.hits.len(), 2);
    }

    #[test]
    fn time_range_filters_by_line_timestamp() {
        let now: Timestamp = "2026-01-01T01:00:00Z".parse().unwrap();
        let at = |t: &str| t.parse::<Timestamp>().unwrap();
        let ten_minutes_old = at("2026-01-01T00:50:00Z");
        let hour_old = at("2026-01-01T00:00:00Z");
        assert!(within_range(ten_minutes_old, now, TimeRange::All));
        assert!(!within_range(ten_minutes_old, now, TimeRange::Last5Min));
        assert!(within_range(ten_minutes_old, now, TimeRange::Last15Min));
        assert!(
            within_range(hour_old, now, TimeRange::LastHour),
            "boundary is inclusive"
        );
        assert!(!within_range(hour_old, now, TimeRange::Last15Min));
        assert!(within_range(hour_old, now, TimeRange::Last24Hours));
        // The line stamped one minute ago is inside every bounded range the Logs state uses.
        let recent = Timestamp::now() - jiff::SignedDuration::from_secs(60);
        let old = Timestamp::now() - jiff::SignedDuration::from_secs(2 * 3600);
        let (store, backend, _api) =
            store_with(&[(recent.to_string(), "recent"), (old.to_string(), "old")]);
        let mut logs = Logs::default();
        logs.refresh(&store, &backend);
        assert_eq!(logs.hits.len(), 2);
        logs.update(Message::Range(TimeRange::Last5Min));
        assert_eq!(logs.hits.len(), 1);
        logs.update(Message::Range(TimeRange::LastHour));
        assert_eq!(logs.hits.len(), 1);
        logs.update(Message::Range(TimeRange::Last24Hours));
        assert_eq!(logs.hits.len(), 2);
        assert_eq!(TimeRange::default().to_string(), "All time");
    }

    #[test]
    fn export_formats_visible_lines_without_ansi() {
        let t: Timestamp = "2026-01-01T00:00:01.250Z".parse().unwrap();
        assert_eq!(
            export_text([(t, "api", "\x1b[31mred\x1b[0m msg")], true),
            "2026-01-01T00:00:01.250Z api red msg\n"
        );
        assert_eq!(
            export_text([(t, "", "bare"), (t, "db", "two")], false),
            "bare\ndb two\n"
        );
        assert_eq!(export_text(std::iter::empty(), true), "");

        let (store, backend, api) = store_with(&fixed_lines());
        let mut logs = Logs::default();
        logs.refresh(&store, &backend);
        logs.select(&store, Some(&api));
        logs.update(Message::Filter("error".into()));
        let Some(Action::Export { file_name, text }) = logs.update(Message::Export) else {
            panic!("export should produce an action");
        };
        assert!(file_name.starts_with("api-logs-") && file_name.ends_with(".log"));
        assert_eq!(file_name.len(), "api-logs-".len() + 15 + ".log".len());
        assert_eq!(text.lines().count(), 2);
        assert!(
            text.lines()
                .all(|line| line.contains("api") && line.contains("rror"))
        );
        assert_eq!(file_stem("a/b c"), "a-b-c");
        assert_eq!(file_stem(" .. "), "logs");

        logs.update(Message::Filter("nothing matches this".into()));
        assert_eq!(logs.update(Message::Export), None, "no lines, no export");
    }
}

#[cfg(test)]
mod wrap_tests {
    use super::*;

    #[test]
    fn wrapped_rows_split_long_messages_and_keep_scroll_math_exact() {
        assert_eq!(wrap_lines("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap_lines("", 4), [""]);
        assert_eq!(wrapped_line_count("abcdefghij", 4), 3);
        assert_eq!(wrapped_line_count("", 4), 1);

        let wrapped = RowLayout {
            line: 10.0,
            count: 3,
            tops: Some(vec![0.0, 10.0, 40.0, 50.0]),
        };
        assert_eq!(wrapped.total(), 50.0);
        assert_eq!(wrapped.top(2), 40.0);
        assert_eq!(wrapped.index_at(9.9), 0);
        assert_eq!(wrapped.index_at(10.0), 1);
        assert_eq!(wrapped.index_at(45.0), 2);
        assert_eq!(wrapped.index_at(50.0), 3);

        let fixed = RowLayout {
            line: 10.0,
            count: 3,
            tops: None,
        };
        assert_eq!(fixed.total(), 30.0);
        assert_eq!(fixed.index_at(25.0), 2);
    }

    #[test]
    fn timestamp_column_only_shifts_the_columns_after_it() {
        let shown = message_offset(true, 100.0);
        let hidden = message_offset(false, 100.0);
        assert!((shown - hidden - time_lead(true)).abs() < f32::EPSILON);
        assert!(message_columns(1000.0, false, 100.0) > message_columns(1000.0, true, 100.0));
    }
}
