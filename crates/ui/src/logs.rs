//! Combined, selection-aware log stream.
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use dockyard_core::{BackendId, LogLevel, LogLine, ResourceId, ResourceKind, Store};
use iced::advanced::text::{Alignment, LineHeight, Shaping, Text, Wrapping};
use iced::advanced::widget::Tree;
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, renderer};
use iced::widget::{button, container, row, scrollable, text, text_input, tooltip};
use iced::{Element, Event, Font, Length, Pixels, Point, Rectangle, Size, alignment};

use crate::{T, color, ghost_button_style, secondary_button_style, tooltip_box};

const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(400);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LevelFilter {
    #[default]
    All,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    Inspect(ResourceId),
    Copy(String),
    ClearScope,
}

#[derive(Debug, Clone)]
pub(crate) enum Message {
    Filter(String),
    Level(LevelFilter),
    Toggle(ResourceId),
    AllSources,
    ClearScope,
    Follow,
    Scroll(f32),
    ClickRow(usize),
    CopySelected,
    InspectSelected,
    /// Handled by the shell: open the Problems panel.
    Problems,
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
    services: Vec<(ResourceId, String)>,
    disabled: HashSet<ResourceId>,
    query: String,
    level: LevelFilter,
    hits: Vec<usize>,
    selected_entry: Option<usize>,
    last_click: Option<(usize, std::time::Instant)>,
    offset: f32,
    follow: bool,
    viewport: Rc<Cell<Size>>,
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
            selected_entry: None,
            last_click: None,
            offset: 0.0,
            follow: true,
            viewport: Rc::new(Cell::new(Size::ZERO)),
        }
    }
}

impl Logs {
    pub(crate) fn refresh(&mut self, store: &Store, backend: &BackendId) {
        if self.backend.as_ref() != Some(backend) {
            self.backend = Some(backend.clone());
            self.selected = None;
            self.disabled.clear();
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
        let mut services = Vec::new();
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
            if batch.oldest.is_some() {
                let name = store
                    .get(&service)
                    .map_or_else(|| service.key.clone(), |r| r.name);
                if !services.iter().any(|(existing, _)| existing == &service) {
                    services.push((service.clone(), name));
                }
            }
            new_entries.extend(batch.lines.into_iter().map(|(seq, line)| Entry {
                id: service.clone(),
                source: id.clone(),
                seq,
                line,
            }));
        }
        let mut changed = self.services != services;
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
                    let query = self.query.to_lowercase();
                    for i in first..self.entries.len() {
                        if self.matches(&self.entries[i], &query) {
                            self.hits.push(i);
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
        if changed {
            self.refilter();
        } else if self.follow {
            self.offset = self.max_offset();
        }
    }

    #[cfg(test)]
    pub(crate) fn scope(&self) -> Option<&str> {
        self.scope_label.as_deref()
    }

    pub(crate) fn select(&mut self, store: &Store, id: Option<&ResourceId>) {
        if let Some(id) = id {
            self.backend = Some(id.backend.clone());
        }
        self.selected = id.cloned();
        self.scope_label = id.and_then(|id| store.get(id)).map(|s| s.name);
        self.selected_entry = None;
        self.last_click = None;
        let reset = !self.disabled.is_empty();
        self.disabled.clear();
        if let Some(backend) = self.backend.clone() {
            self.refresh(store, &backend);
            if reset {
                self.refilter();
            }
        }
    }

    fn max_offset(&self) -> f32 {
        (self.hits.len() as f32 * T.sizes.log_row - self.viewport.get().height).max(0.0)
    }
    fn matches(&self, entry: &Entry, query: &str) -> bool {
        let level_ok = match self.level {
            LevelFilter::All => true,
            LevelFilter::Warn => matches!(entry.line.level, LogLevel::Warn | LogLevel::Error),
            LevelFilter::Error => entry.line.level == LogLevel::Error,
        };
        level_ok
            && !self.disabled.contains(&entry.id)
            && (query.is_empty()
                || strip_ansi(&entry.line.text).to_lowercase().contains(query)
                || self
                    .services
                    .iter()
                    .find(|(id, _)| id == &entry.id)
                    .is_some_and(|(_, name)| name.to_lowercase().contains(query)))
    }
    fn refilter(&mut self) {
        let query = self.query.to_lowercase();
        self.hits = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| self.matches(entry, &query))
            .map(|(i, _)| i)
            .collect();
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
    pub(crate) fn update(&mut self, msg: Message) -> Option<Action> {
        match msg {
            Message::Filter(q) => {
                self.query = q;
                self.refilter();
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
            Message::AllSources => {
                self.disabled.clear();
                self.refilter();
            }
            Message::ClearScope => return Some(Action::ClearScope),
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
                        .find(|(id, _)| id == &entry.id)
                        .map_or("", |(_, n)| n.as_str());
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
            Message::InspectSelected => {
                if let Some(entry_index) = self.selected_entry
                    && let Some(entry) = self.entries.get(entry_index)
                {
                    return Some(Action::Inspect(entry.source.clone()));
                }
            }
            Message::Problems => {}
        }
        None
    }
    pub(crate) fn toolbar_controls(&self) -> Element<'_, Message> {
        let mut bar = row![]
            .spacing(T.sizes.unit * 1.5)
            .align_y(alignment::Vertical::Center);
        if let Some(scope) = &self.scope_label {
            let scope_pill = container(
                row![
                    text(format!("Scope: {}", source_label(scope)))
                        .size(T.fonts.log_size)
                        .color(color(T.text.primary)),
                    tooltip(
                        button(text("×").size(T.fonts.log_size))
                            .padding([0., T.sizes.unit])
                            .style(ghost_button_style(false))
                            .on_press(Message::ClearScope),
                        tooltip_box("Show all container logs"),
                        tooltip::Position::Top,
                    ),
                ]
                .spacing(T.sizes.unit)
                .align_y(alignment::Vertical::Center),
            )
            .padding([T.sizes.unit * 0.5, T.sizes.unit * 1.5])
            .style(|_| container::Style {
                background: Some(color(T.bg.hover).into()),
                border: iced::Border {
                    color: color(T.border.button),
                    width: 1.0,
                    radius: (T.sizes.unit * 1.5).into(),
                },
                ..Default::default()
            });
            bar = bar.push(scope_pill);
        }
        if self.services.len() > 1 {
            let mut chips = row![]
                .spacing(T.sizes.unit)
                .align_y(alignment::Vertical::Center);
            for (index, (id, name)) in self.services.iter().enumerate() {
                let enabled = !self.disabled.contains(id);
                let label = source_label(name);
                let shortened = &label != name;
                let dot_color = T.log_color(index);
                let chip = button(
                    row![
                        container(iced::widget::Space::new())
                            .width(T.sizes.unit * 1.5)
                            .height(T.sizes.unit * 1.5)
                            .style(move |_| container::Style {
                                background: Some(color(dot_color).into()),
                                border: iced::border::rounded(T.sizes.unit),
                                ..Default::default()
                            }),
                        text(label).size(T.fonts.log_size),
                    ]
                    .spacing(T.sizes.unit * 1.25)
                    .align_y(alignment::Vertical::Center),
                )
                .padding([T.sizes.unit * 0.75, T.sizes.unit * 2.0])
                .style(move |_, status| button::Style {
                    background: Some(
                        color(if enabled {
                            if status == button::Status::Hovered {
                                T.bg.accent_button
                            } else {
                                T.bg.selection
                            }
                        } else if status == button::Status::Hovered {
                            T.bg.hover
                        } else {
                            T.bg.panel
                        })
                        .into(),
                    ),
                    text_color: color(if enabled {
                        if status == button::Status::Hovered {
                            T.text.on_accent
                        } else {
                            T.text.primary
                        }
                    } else if status == button::Status::Hovered {
                        T.text.primary
                    } else {
                        T.text.secondary
                    }),
                    border: iced::Border {
                        color: color(if enabled {
                            T.border.accent
                        } else {
                            T.border.button
                        }),
                        width: 1.0,
                        radius: (T.sizes.unit * 2.5).into(),
                    },
                    ..button::Style::default()
                })
                .on_press(Message::Toggle(id.clone()));
                chips = if shortened {
                    chips.push(tooltip(chip, tooltip_box(name), tooltip::Position::Top))
                } else {
                    chips.push(chip)
                };
            }
            bar = bar.push(
                scrollable(chips)
                    .direction(scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::default(),
                    ))
                    .width(Length::Fill),
            );
        } else {
            bar = bar.push(iced::widget::Space::new().width(Length::Fill));
        }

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
            .padding([T.sizes.unit * 0.75, T.sizes.unit * 1.75])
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
            .spacing(T.sizes.unit * 0.5)
            .align_y(alignment::Vertical::Center),
        );

        if self.selected_entry.is_some_and(|i| i < self.entries.len()) {
            bar = bar
                .push(
                    button(text("Copy").size(T.fonts.log_size))
                        .padding([T.sizes.unit, T.sizes.unit * 1.75])
                        .style(secondary_button_style)
                        .on_press(Message::CopySelected),
                )
                .push(
                    button(text("Inspect").size(T.fonts.log_size))
                        .padding([T.sizes.unit, T.sizes.unit * 1.75])
                        .style(secondary_button_style)
                        .on_press(Message::InspectSelected),
                );
        }

        bar = bar.push(
            text_input("Filter logs", &self.query)
                .on_input(Message::Filter)
                .padding([T.sizes.unit, T.sizes.unit * 2.])
                .style(crate::filter_style)
                .size(T.fonts.log_size)
                .width(T.sizes.unit * 32.0),
        );
        if !self.query.is_empty() {
            bar = bar.push(crate::clear_filter(Message::Filter(String::new())));
        }
        if !self.services.is_empty() && !self.disabled.is_empty() {
            bar = bar.push(
                button(text("All sources").size(T.fonts.log_size))
                    .padding([T.sizes.unit, T.sizes.unit * 2.])
                    .style(secondary_button_style)
                    .on_press(Message::AllSources),
            );
        }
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
            .spacing(T.sizes.unit)
            .align_y(alignment::Vertical::Center),
        )
        .padding([T.sizes.unit, T.sizes.unit * 2.])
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
                radius: (T.sizes.unit * 1.5).into(),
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

    pub(crate) fn body_view(&self) -> Element<'_, Message> {
        if self.hits.is_empty() {
            let message = if self.services.is_empty() {
                if self.selected.is_some() {
                    "No logs are available for this selection yet."
                } else {
                    "No log sources are available yet."
                }
            } else if self.entries.is_empty() {
                "No log lines are available yet."
            } else if self
                .services
                .iter()
                .all(|(id, _)| self.disabled.contains(id))
            {
                "All log sources are hidden. Choose All sources to restore them."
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
            services: &self.services,
            selected_entry: self.selected_entry,
            offset: self.offset,
            follow: self.follow,
            viewport: self.viewport.clone(),
        })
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
    services: &'a [(ResourceId, String)],
    selected_entry: Option<usize>,
    offset: f32,
    follow: bool,
    viewport: Rc<Cell<Size>>,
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
                    let h = T.sizes.log_row;
                    let offset = if self.follow {
                        (self.hits.len() as f32 * h - bounds.height).max(0.0)
                    } else {
                        self.offset
                    };
                    let i = ((p.y + offset) / h) as usize;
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
        use iced::advanced::text::Renderer as _;
        let b = layout.bounds();
        let h = T.sizes.log_row;
        let offset = if self.follow {
            (self.hits.len() as f32 * h - b.height).max(0.0)
        } else {
            self.offset
        };
        let hover = cursor.position_in(b).map(|p| ((p.y + offset) / h) as usize);
        let first = (offset / h).floor() as usize;
        let last = (((offset + b.height) / h).ceil() as usize + 1).min(self.hits.len());
        let font = Font {
            family: iced::font::Family::Name(T.fonts.code_family),
            ..Font::default()
        };
        let cw = T.fonts.log_size * 0.6;
        let source_width = self
            .services
            .iter()
            .map(|(_, name)| name.chars().count())
            .max()
            .unwrap_or_default()
            .clamp(8, MAX_CHARS + 1) as f32
            * cw;
        let level_x = b.x + T.sizes.unit * 3. + 16. * cw + source_width;
        let message_x = level_x + 7. * cw;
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
                let y = b.y + i as f32 * h - offset;
                let selected = self.selected_entry == Some(hit_idx);
                let (tint, level_color) = match entry.line.level {
                    LogLevel::Warn => (Some(T.bg.warn), T.status.warn),
                    LogLevel::Error => (Some(T.bg.error), T.text.error),
                    _ => (None, T.text.link),
                };
                if selected {
                    r.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle::new(Point::new(b.x, y), Size::new(b.width, h)),
                            ..Default::default()
                        },
                        color(T.bg.selection),
                    );
                    r.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle::new(Point::new(b.x, y), Size::new(2.0, h)),
                            ..Default::default()
                        },
                        color(T.border.accent),
                    );
                } else if let Some(bg) = tint {
                    r.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle::new(Point::new(b.x, y), Size::new(b.width, h)),
                            ..Default::default()
                        },
                        color(bg),
                    );
                } else if hover == Some(i) {
                    r.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle::new(Point::new(b.x, y), Size::new(b.width, h)),
                            ..Default::default()
                        },
                        iced::Color::from_rgba(1.0, 1.0, 1.0, 0.03),
                    );
                }
                let svc = self
                    .services
                    .iter()
                    .position(|(id, _)| id == &entry.id)
                    .unwrap_or(0);
                let name = self.services.get(svc).map_or("", |(_, n)| n.as_str());
                let time = entry.line.at.strftime("%H:%M:%S%.3f").to_string();
                let level = entry
                    .line
                    .tag
                    .clone()
                    .unwrap_or_else(|| format!("{:?}", entry.line.level).to_uppercase());
                let x = b.x + T.sizes.unit * 3.0;
                for (s, px, width, c) in [
                    (
                        time.to_owned(),
                        x,
                        12.0 * cw,
                        if selected {
                            T.text.secondary
                        } else if tint.is_some() {
                            T.text.muted
                        } else {
                            T.text.line_number
                        },
                    ),
                    (
                        source_label(name),
                        x + 14.0 * cw,
                        source_width,
                        T.log_color(svc),
                    ),
                    (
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
                    ),
                    (
                        without_leading_timestamp(&strip_ansi(&entry.line.text)).to_owned(),
                        message_x,
                        (b.x + b.width - message_x).max(0.0),
                        T.text.primary,
                    ),
                ] {
                    r.fill_text(
                        Text {
                            content: s,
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
                            .intersection(&b)
                            .unwrap_or(Rectangle::new(Point::ORIGIN, Size::ZERO)),
                    );
                }
            }
            let total_h = self.hits.len() as f32 * h;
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
            let h = T.sizes.log_row;
            let offset = if self.follow {
                (self.hits.len() as f32 * h - b.height).max(0.0)
            } else {
                self.offset
            };
            let i = ((p.y + offset) / h) as usize;
            if i < self.hits.len() {
                return mouse::Interaction::Pointer;
            }
        }
        mouse::Interaction::default()
    }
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
        logs.services = vec![(a.clone(), "api".into()), (b.clone(), "worker".into())];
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

        logs.update(Message::Level(LevelFilter::Warn));
        assert_eq!(logs.hits.len(), 2);
        logs.update(Message::Level(LevelFilter::Error));
        assert_eq!(logs.hits.len(), 1);
        assert_eq!(logs.entries[logs.hits[0]].line.text, "crash");

        assert_eq!(logs.update(Message::ClickRow(0)), None);
        assert_eq!(logs.selected_entry, Some(2));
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
}
