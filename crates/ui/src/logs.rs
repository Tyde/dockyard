//! Combined, selection-aware log stream.
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use dockyard_core::{BackendId, LogLevel, LogLine, ResourceId, ResourceKind, Store};
use iced::advanced::text::{Alignment, LineHeight, Shaping, Text, Wrapping};
use iced::advanced::widget::Tree;
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, renderer};
use iced::widget::{button, column, container, row, scrollable, text, text_input, tooltip};
use iced::{Element, Event, Font, Length, Pixels, Point, Rectangle, Size, alignment};

use crate::{T, color};

#[derive(Debug, Clone)]
pub(crate) enum Message {
    Filter(String),
    Toggle(ResourceId),
    AllSources,
    Follow,
    Scroll(f32),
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
    entries: Vec<Entry>,
    cursors: HashMap<ResourceId, u64>,
    source_meta: HashMap<ResourceId, (Option<u64>, ResourceId)>,
    services: Vec<(ResourceId, String)>,
    disabled: HashSet<ResourceId>,
    query: String,
    hits: Vec<usize>,
    offset: f32,
    follow: bool,
    viewport: Rc<Cell<Size>>,
}

impl Default for Logs {
    fn default() -> Self {
        Self {
            backend: None,
            selected: None,
            entries: Vec::new(),
            cursors: HashMap::new(),
            source_meta: HashMap::new(),
            services: Vec::new(),
            disabled: HashSet::new(),
            query: String::new(),
            hits: Vec::new(),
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

    pub(crate) fn select(&mut self, store: &Store, id: Option<&ResourceId>) {
        if let Some(id) = id {
            self.backend = Some(id.backend.clone());
        }
        self.selected = id.cloned();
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
        !self.disabled.contains(&entry.id)
            && (query.is_empty()
                || entry.line.text.to_lowercase().contains(query)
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
        self.offset = if self.follow {
            self.max_offset()
        } else {
            self.offset.min(self.max_offset())
        };
    }
    pub(crate) fn update(&mut self, msg: Message) {
        match msg {
            Message::Filter(q) => {
                self.query = q;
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
            Message::Problems => {}
        }
    }
    pub(crate) fn view(&self, problems: Option<crate::problems::Count>) -> Element<'_, Message> {
        let mut chips = row![]
            .spacing(T.sizes.unit)
            .align_y(alignment::Vertical::Center);
        for (id, name) in &self.services {
            let enabled = !self.disabled.contains(id);
            let label = source_label(name);
            let shortened = &label != name;
            let chip = button(text(label).size(T.fonts.log_size))
                .padding([T.sizes.unit, T.sizes.unit * 2.0])
                .style(move |_, _| button::Style {
                    background: Some(
                        color(if enabled { T.bg.selection } else { T.bg.panel }).into(),
                    ),
                    text_color: color(if enabled {
                        T.text.primary
                    } else {
                        T.text.secondary
                    }),
                    border: iced::Border {
                        color: color(T.border.button),
                        width: T.sizes.unit / 4.,
                        radius: T.sizes.unit.into(),
                    },
                    ..button::Style::default()
                })
                .on_press(Message::Toggle(id.clone()));
            chips = if shortened {
                chips.push(tooltip(
                    chip,
                    container(text(name).size(T.fonts.log_size))
                        .padding(T.sizes.unit * 2.)
                        .style(|_| container::Style::default().background(color(T.bg.hover))),
                    tooltip::Position::Top,
                ))
            } else {
                chips.push(chip)
            };
        }
        let mut bar = row![
            column![
                container(text("Logs").size(T.fonts.ui_size))
                    .center_x(T.sizes.unit * 14.)
                    .center_y(T.sizes.panel_header - T.sizes.unit * 0.5),
                container(iced::widget::Space::new())
                    .width(T.sizes.unit * 14.)
                    .height(T.sizes.unit * 0.5)
                    .style(|_| container::Style::default().background(color(T.border.accent)))
            ],
            problems.map(crate::problems::header_button),
            scrollable(chips)
                .direction(scrollable::Direction::Horizontal(
                    scrollable::Scrollbar::default()
                ))
                .width(Length::Fill)
        ]
        .spacing(T.sizes.unit)
        .align_y(alignment::Vertical::Center);
        bar = bar.push(
            text_input("Filter logs", &self.query)
                .on_input(Message::Filter)
                .padding(T.sizes.unit)
                .style(crate::filter_style)
                .size(T.fonts.log_size)
                .width(T.sizes.unit * 34.0),
        );
        if !self.query.is_empty() {
            bar = bar.push(crate::clear_filter(Message::Filter(String::new())));
        }
        if !self.services.is_empty() && !self.disabled.is_empty() {
            bar = bar.push(
                button(text("All sources").size(T.fonts.log_size))
                    .padding([T.sizes.unit, T.sizes.unit * 1.5])
                    .style(|_, _| button::Style {
                        background: Some(color(T.bg.hover).into()),
                        text_color: color(T.text.primary),
                        border: iced::border::rounded(T.sizes.unit),
                        ..Default::default()
                    })
                    .on_press(Message::AllSources),
            );
        }
        let following = self.follow;
        bar = bar.push(
            button(
                text(if self.follow {
                    "Pause follow"
                } else {
                    "Resume follow"
                })
                .size(T.fonts.log_size),
            )
            .padding([T.sizes.unit, T.sizes.unit * 2.])
            .style(move |_, _| button::Style {
                background: Some(
                    color(if following {
                        T.bg.accent_button
                    } else {
                        T.bg.hover
                    })
                    .into(),
                ),
                text_color: color(if following {
                    T.text.on_accent
                } else {
                    T.text.primary
                }),
                border: iced::border::rounded(T.sizes.unit),
                ..Default::default()
            })
            .on_press(Message::Follow),
        );
        let rows: Element<'_, Message> = if self.hits.is_empty() {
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
            } else if !self.query.is_empty() {
                "No matching lines. Try a different filter or clear the search."
            } else {
                "No log lines are available yet."
            };
            container(
                text(message)
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            )
            .padding(T.sizes.unit * 3.)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        } else {
            Element::new(LogRows {
                entries: &self.entries,
                hits: &self.hits,
                services: &self.services,
                offset: self.offset,
                follow: self.follow,
                viewport: self.viewport.clone(),
            })
        };
        let panel = column![
            container(bar)
                .padding([0., T.sizes.unit * 2.])
                .height(T.sizes.panel_header),
            rows
        ]
        .height(T.sizes.logs_height);
        container(panel)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(color(T.bg.panel).into()),
                ..container::Style::default()
            })
            .into()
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
        if let Event::Mouse(mouse::Event::WheelScrolled { delta }) = event
            && cursor.is_over(layout.bounds())
        {
            let d = match delta {
                mouse::ScrollDelta::Lines { y, .. } => -y * T.sizes.log_row * 3.0,
                mouse::ScrollDelta::Pixels { y, .. } => -y,
            };
            shell.publish(Message::Scroll(d));
            shell.capture_event();
        }
    }
    fn draw(
        &self,
        _: &Tree,
        renderer: &mut iced::Renderer,
        _: &iced::Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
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
                let entry = &self.entries[self.hits[i]];
                let y = b.y + i as f32 * h - offset;
                let (tint, level_color) = match entry.line.level {
                    LogLevel::Warn => (Some(T.bg.warn), T.status.warn),
                    LogLevel::Error => (Some(T.bg.error), T.text.error),
                    _ => (None, T.text.link),
                };
                if let Some(bg) = tint {
                    r.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle::new(Point::new(b.x, y), Size::new(b.width, h)),
                            ..Default::default()
                        },
                        color(bg),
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
                        if tint.is_some() {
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
                    (level, level_x, 5.0 * cw, level_color),
                    (
                        without_leading_timestamp(&entry.line.text).to_owned(),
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
        });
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
}
