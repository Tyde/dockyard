//! Virtualized Docker services tree.
use std::{cell::Cell, collections::HashSet, rc::Rc};

use crate::{T, color, diagnostics::Diagnostics};
use dockyard_core::{
    BackendId, ConnState, Health, HealthClass, ResourceId, ResourceKind, ResourceSnapshot, Store,
};
use dockyard_diagnostics::Severity;
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, renderer, text, widget};
use iced::widget::canvas;
use iced::{Element, Event, Length, Pixels, Point, Rectangle, Size, alignment};

const U: f32 = T.sizes.unit;
const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(400);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    Select(ResourceId),
    Open(ResourceId),
}

fn heading() -> iced::Font {
    iced::Font {
        weight: iced::font::Weight::Semibold,
        ..iced::Font::with_name(T.fonts.ui_family)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Host,
    Folder(ResourceKind),
    Resource(ResourceId),
}
#[derive(Debug, Clone)]
pub(crate) enum Message {
    Toggle(usize),
    Select(usize),
    Scroll(f32),
    Filter(String),
    ClearFilter,
    CollapseProjects(bool),
}
#[derive(Clone)]
struct Row {
    key: Key,
    label: String,
    // A single replica uses its service name but opens the actual container.
    service: Option<ResourceId>,
    search: String,
    status: String,
    health: Option<HealthClass>,
    depth: usize,
    children: Vec<Row>,
}

impl Row {
    fn represents(&self, id: &ResourceId) -> bool {
        matches!(&self.key, Key::Resource(key) if key == id) || self.service.as_ref() == Some(id)
    }

    fn project(&self) -> bool {
        matches!(&self.key, Key::Resource(id) if id.kind == ResourceKind::ComposeProject)
    }

    fn branch(&self) -> bool {
        matches!(&self.key, Key::Host | Key::Folder(_))
            || matches!(&self.key, Key::Resource(id) if matches!(id.kind, ResourceKind::ComposeProject | ResourceKind::ComposeService))
    }

    fn indent(&self) -> f32 {
        U * (2. + self.depth as f32 * 4. + if self.depth >= 2 { 2. } else { 0. })
    }
}

pub(crate) struct Tree {
    root: Option<Row>,
    rows: Vec<Row>,
    collapsed: HashSet<Key>,
    filter_collapsed: HashSet<Key>,
    offset: f32,
    viewport: Rc<Cell<f32>>,
    query: String,
    last_click: Option<(ResourceId, std::time::Instant)>,
}
impl Default for Tree {
    fn default() -> Self {
        Self {
            root: None,
            rows: Vec::new(),
            collapsed: [
                ResourceKind::Image,
                ResourceKind::Volume,
                ResourceKind::Network,
            ]
            .map(Key::Folder)
            .into(),
            filter_collapsed: HashSet::new(),
            offset: 0.0,
            viewport: Rc::new(Cell::new(T.sizes.tree_row * 10.0)),
            query: String::new(),
            last_click: None,
        }
    }
}
impl Tree {
    pub(crate) fn refresh(
        &mut self,
        store: &Store,
        backend: &BackendId,
        diagnostics: &Diagnostics,
    ) {
        let state = store.connection(backend);
        let (status, health) = match state {
            Some(ConnState::Connected { version, .. }) => (version, HealthClass::Ok),
            Some(ConnState::Disconnected { .. }) => ("Disconnected".into(), HealthClass::Error),
            _ => ("Connecting".into(), HealthClass::Warn),
        };
        let mut children = Vec::new();
        let roots = store.roots(backend);
        for id in &roots {
            if id.kind == ResourceKind::ComposeProject
                && let Some(row) = resource(store, diagnostics, id, 1, &mut HashSet::new())
            {
                children.push(row);
            }
        }
        for (kind, label) in [
            (ResourceKind::Container, "Containers"),
            (ResourceKind::Image, "Images"),
            (ResourceKind::Volume, "Volumes"),
            (ResourceKind::Network, "Networks"),
        ] {
            let ids: Vec<_> = roots.iter().filter(|id| id.kind == kind).collect();
            let rows = ids
                .into_iter()
                .filter_map(|id| resource(store, diagnostics, id, 2, &mut HashSet::new()))
                .collect::<Vec<_>>();
            if kind == ResourceKind::Container && rows.is_empty() {
                continue;
            }
            children.push(Row {
                service: None,
                search: String::new(),
                key: Key::Folder(kind),
                label: label.into(),
                status: rows.len().to_string(),
                health: None,
                depth: 1,
                children: rows,
            });
        }
        self.root = Some(Row {
            key: Key::Host,
            label: format!(
                "Docker  ·  {}",
                backend.0.strip_prefix("docker:").unwrap_or(&backend.0)
            ),
            service: None,
            search: String::new(),
            status,
            health: Some(health),
            depth: 0,
            children,
        });
        self.rebuild();
    }
    fn rebuild(&mut self) {
        fn append(row: &Row, collapsed: &HashSet<Key>, rows: &mut Vec<Row>) {
            rows.push(row.clone());
            if !collapsed.contains(&row.key) {
                for child in &row.children {
                    append(child, collapsed, rows);
                }
            }
        }
        fn filtered(row: &Row, query: &str) -> Option<Row> {
            let matches = row.label.to_lowercase().contains(query)
                || row.status.to_lowercase().contains(query)
                || row.search.contains(query);
            if matches {
                return Some(row.clone());
            }
            let children = row
                .children
                .iter()
                .filter_map(|child| filtered(child, query))
                .collect::<Vec<_>>();
            (!children.is_empty()).then(|| Row {
                children,
                ..row.clone()
            })
        }
        self.rows.clear();
        if let Some(root) = &self.root {
            if self.query.trim().is_empty() {
                append(root, &self.collapsed, &mut self.rows);
            } else if let Some(root) = filtered(root, &self.query.trim().to_lowercase()) {
                append(&root, &self.filter_collapsed, &mut self.rows);
            }
        }
        self.clamp();
    }
    fn clamp(&mut self) {
        self.offset = self.offset.clamp(
            0.0,
            (self.rows.len() as f32 * T.sizes.tree_row - self.viewport.get()).max(0.0),
        );
    }
    pub(crate) fn update(&mut self, msg: Message) -> Option<Action> {
        match msg {
            Message::CollapseProjects(collapse) => {
                self.last_click = None;
                if let Some(root) = &self.root {
                    self.collapsed.remove(&Key::Host);
                    for row in root.children.iter().filter(|row| row.project()) {
                        if collapse {
                            self.collapsed.insert(row.key.clone());
                        } else {
                            self.collapsed.remove(&row.key);
                        }
                    }
                    self.offset = 0.;
                    self.rebuild();
                }
            }
            Message::Toggle(i) => {
                self.last_click = None;
                if let Some(row) = self.rows.get(i)
                    && !row.children.is_empty()
                {
                    let key = row.key.clone();
                    let collapsed = if self.query.trim().is_empty() {
                        &mut self.collapsed
                    } else {
                        &mut self.filter_collapsed
                    };
                    if !collapsed.remove(&key) {
                        collapsed.insert(key);
                    }
                    self.rebuild();
                }
            }
            Message::Select(i) => {
                if let Some(Row {
                    key: Key::Resource(id),
                    ..
                }) = self.rows.get(i)
                {
                    let now = std::time::Instant::now();
                    if self.last_click.as_ref().is_some_and(|(prev, at)| {
                        prev == id && now.duration_since(*at) < DOUBLE_CLICK
                    }) {
                        self.last_click = None;
                        return Some(Action::Open(id.clone()));
                    }
                    self.last_click = Some((id.clone(), now));
                    return Some(Action::Select(id.clone()));
                }
                self.last_click = None;
            }
            Message::Scroll(delta) => {
                self.offset += delta;
                self.clamp();
            }
            Message::Filter(query) => {
                self.last_click = None;
                if self.query != query {
                    self.filter_collapsed.clear();
                }
                self.query = query;
                self.offset = 0.0;
                self.rebuild();
            }
            Message::ClearFilter => {
                self.last_click = None;
                self.query.clear();
                self.filter_collapsed.clear();
                self.rebuild();
            }
        }
        None
    }
    pub fn focus_kind(&mut self, kind: ResourceKind) {
        self.query.clear();
        self.filter_collapsed.clear();
        self.collapsed.remove(&Key::Host);
        self.collapsed.remove(&Key::Folder(kind));
        self.rebuild();
        if let Some(i) = self
            .rows
            .iter()
            .position(|row| row.key == Key::Folder(kind))
        {
            self.offset = i as f32 * T.sizes.tree_row;
            self.clamp();
        }
    }
    pub(crate) fn reveal(&mut self, id: &ResourceId) {
        fn path(row: &Row, id: &ResourceId, found: &mut Vec<Key>) -> bool {
            found.push(row.key.clone());
            if row.represents(id) {
                return true;
            }
            for child in &row.children {
                if path(child, id, found) {
                    return true;
                }
            }
            found.pop();
            false
        }
        self.query.clear();
        self.filter_collapsed.clear();
        if let Some(root) = &self.root {
            let mut found = Vec::new();
            if path(root, id, &mut found) {
                for key in found {
                    self.collapsed.remove(&key);
                }
            }
        }
        self.rebuild();
        if let Some(index) = self.rows.iter().position(|row| row.represents(id)) {
            let top = index as f32 * T.sizes.tree_row;
            let bottom = top + T.sizes.tree_row;
            let visible_bottom = self.offset + self.viewport.get();
            if top < self.offset || bottom > visible_bottom {
                self.offset = top;
                self.clamp();
            }
        }
    }
    pub(crate) fn view(&self, selected: Option<&ResourceId>) -> Element<'_, Message> {
        use iced::widget::{button, column, container, row, text, text_input, tooltip};
        let mut header = row![
            text("Services")
                .font(heading())
                .size(T.fonts.ui_size)
                .color(color(T.text.primary)),
            iced::widget::Space::new().width(T.sizes.unit * 2.0),
            text_input("Filter by name or status", &self.query)
                .on_input(Message::Filter)
                .padding(T.sizes.unit)
                .style(crate::filter_style)
                .size(T.fonts.log_size)
                .width(Length::Fill),
        ]
        .spacing(T.sizes.unit)
        .align_y(iced::alignment::Vertical::Center);
        if !self.query.is_empty() {
            header = header.push(crate::clear_filter(Message::ClearFilter));
        } else if let Some(root) = &self.root
            && root.children.iter().any(Row::project)
        {
            let collapse = !self.collapsed.contains(&Key::Host)
                && root
                    .children
                    .iter()
                    .any(|row| row.project() && !self.collapsed.contains(&row.key));
            let action = if collapse { "Collapse" } else { "Expand" };
            header = header.push(tooltip(
                button(text(action).size(T.fonts.log_size))
                    .padding(U)
                    .style(crate::shell::tool_style(false))
                    .on_press(Message::CollapseProjects(collapse)),
                container(text(format!("{action} all Compose projects")).size(T.fonts.log_size))
                    .padding(U * 2.)
                    .style(|_| container::Style::default().background(color(T.bg.hover))),
                tooltip::Position::Bottom,
            ));
        }
        let header = container(header)
            .padding([0, (T.sizes.unit * 3.0) as u16])
            .height(T.sizes.panel_header)
            .center_y(T.sizes.panel_header)
            .width(Length::Fill)
            .style(|_| container::Style::default().background(color(T.bg.panel)));
        column![
            header,
            TreeWidget {
                tree: self,
                selected: selected.cloned()
            }
        ]
        .width(T.sizes.tree_width)
        .height(Length::Fill)
        .into()
    }
}
fn resource(
    store: &Store,
    diagnostics: &Diagnostics,
    id: &ResourceId,
    depth: usize,
    seen: &mut HashSet<ResourceId>,
) -> Option<Row> {
    if !seen.insert(id.clone()) {
        return None;
    }
    let snap = store.get(id)?;
    let mut children: Vec<Row> = store
        .children(id)
        .iter()
        .filter(|id| {
            matches!(
                id.kind,
                ResourceKind::ComposeService | ResourceKind::Container
            )
        })
        .filter_map(|id| resource(store, diagnostics, id, depth + 1, seen))
        .collect();
    if id.kind == ResourceKind::ComposeService && children.len() == 1 {
        let mut single = children.remove(0);
        single.service = Some(id.clone());
        single.search.push(' ');
        single.search.push_str(&single.label.to_lowercase());
        single.label = snap.name;
        single.depth = depth;
        return Some(single);
    }
    let raw = status(&snap);
    let mut status = match id.kind {
        ResourceKind::ComposeProject => match snap.health {
            Health::Degraded { .. } => format!("{raw} ready"),
            _ => format!("compose · {}", children.len()),
        },
        ResourceKind::ComposeService
            if children.len() > 1 && snap.health.class() == HealthClass::Ok =>
        {
            format!("{} replicas", children.len())
        }
        ResourceKind::Container if snap.health.class() == HealthClass::Ok => snap.detail["ports"]
            .as_array()
            .and_then(|ports| ports.iter().find_map(|p| p["host_port"].as_u64()))
            .map(|port| format!(":{port}"))
            .unwrap_or_else(|| raw.clone()),
        _ => raw.clone(),
    };
    let mut health = match snap.health {
        Health::Exited {
            code: 0,
            oom: false,
        } => HealthClass::Neutral,
        _ => snap.health.class(),
    };
    let mut search = if id.kind == ResourceKind::Container {
        raw.to_lowercase()
    } else {
        String::new()
    };
    if id.kind == ResourceKind::Container
        && let Some(finding) = dockyard_diagnostics::worst(diagnostics.for_resource(id))
            .filter(|f| f.severity >= Severity::Warning)
    {
        status = finding.short.clone();
        health = match (finding.severity, health) {
            (Severity::Error, _) | (_, HealthClass::Error) => HealthClass::Error,
            _ => HealthClass::Warn,
        };
        search.push(' ');
        search.push_str(&finding.short.to_lowercase());
    }
    Some(Row {
        key: Key::Resource(id.clone()),
        label: snap.name,
        service: None,
        search,
        status,
        health: Some(health),
        depth,
        children,
    })
}
fn status(s: &ResourceSnapshot) -> String {
    match &s.health {
        Health::Running => "running".into(),
        Health::Healthy => "healthy".into(),
        Health::Starting => "starting".into(),
        Health::Restarting => "restarting".into(),
        Health::Exited { code, .. } => format!("exited {code}"),
        Health::Degraded { ready, want } => format!("{ready}/{want}"),
        Health::CrashLoop { .. } => "crash loop".into(),
        Health::Completed => "completed".into(),
        Health::Unknown => match s.id.kind {
            ResourceKind::Image => s
                .detail
                .get("size_bytes")
                .and_then(serde_json::Value::as_u64)
                .map(|bytes| format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0)))
                .unwrap_or_default(),
            ResourceKind::Volume | ResourceKind::Network => s
                .detail
                .get("driver")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            _ => "unknown".into(),
        },
    }
}
fn draw_mark(frame: &mut canvas::Frame, row: &Row, y: f32, collapsed: bool) {
    let x = row.indent();
    let stroke = |tint| {
        canvas::Stroke::default()
            .with_width(U / 3.)
            .with_color(color(tint))
            .with_line_cap(canvas::LineCap::Round)
            .with_line_join(canvas::LineJoin::Round)
    };
    if !row.children.is_empty() {
        let chevron = canvas::Path::new(|path| {
            let points = if collapsed {
                [(1., -0.75), (1.75, 0.), (1., 0.75)]
            } else {
                [(0.5, -0.4), (1.25, 0.4), (2., -0.4)]
            };
            let at = |(dx, dy)| Point::new(x + dx * U, y + dy * U);
            path.move_to(at(points[0]));
            path.line_to(at(points[1]));
            path.line_to(at(points[2]));
        });
        frame.stroke(&chevron, stroke(T.text.secondary));
    }
    let at = |dx, dy| Point::new(x + dx * U, y + dy * U);
    let tint = match row.health {
        Some(HealthClass::Ok) => T.status.ok,
        Some(HealthClass::Warn) => T.status.warn,
        Some(HealthClass::Error) => T.status.error,
        _ => T.text.muted,
    };
    match &row.key {
        Key::Host => {
            let tint = if row.health == Some(HealthClass::Ok) {
                T.text.link_on_panel
            } else {
                tint
            };
            for dy in [-1.5, 0.5] {
                frame.stroke(
                    &canvas::Path::rectangle(at(4., dy), Size::new(U * 3., U)),
                    stroke(tint),
                );
            }
        }
        Key::Resource(id) if id.kind == ResourceKind::ComposeProject => {
            let project = canvas::Path::new(|p| {
                p.rectangle(at(4., -1.25), Size::new(U * 3., U * 2.5));
                p.move_to(at(4., -0.4));
                p.line_to(at(7., -0.4));
                p.move_to(at(5., -0.4));
                p.line_to(at(5., 1.25));
            });
            frame.stroke(&project, stroke(T.text.secondary));
        }
        Key::Folder(_) => {}
        Key::Resource(_) => {
            let center = if row.branch() { 5.5 } else { 3. };
            let dot = canvas::Path::circle(at(center, 0.), U);
            if matches!(row.health, Some(HealthClass::Neutral | HealthClass::Error)) {
                frame.stroke(&dot, stroke(tint));
            } else {
                frame.fill(&dot, color(tint));
            }
        }
    }
}

struct TreeWidget<'a> {
    tree: &'a Tree,
    selected: Option<ResourceId>,
}
impl Widget<Message, iced::Theme, iced::Renderer> for TreeWidget<'_> {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }
    fn layout(
        &mut self,
        _: &mut widget::Tree,
        _: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let size = limits.max();
        self.tree.viewport.set(size.height);
        layout::Node::new(size)
    }
    fn update(
        &mut self,
        _: &mut widget::Tree,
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
                    mouse::ScrollDelta::Lines { y, .. } => -y * T.sizes.tree_row * 3.0,
                    mouse::ScrollDelta::Pixels { y, .. } => -y,
                };
                shell.publish(Message::Scroll(d));
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(p) = cursor.position_in(bounds) {
                    let i = ((p.y + self.tree.offset) / T.sizes.tree_row) as usize;
                    if let Some(row) = self.tree.rows.get(i) {
                        let x = row.indent();
                        shell.publish(
                            if !row.children.is_empty()
                                && (matches!(row.key, Key::Host | Key::Folder(_))
                                    || (p.x >= x - U && p.x < x + U * 3.))
                            {
                                Message::Toggle(i)
                            } else {
                                Message::Select(i)
                            },
                        );
                        shell.capture_event();
                    }
                }
            }
            _ => {}
        }
    }
    fn draw(
        &self,
        _: &widget::Tree,
        renderer: &mut iced::Renderer,
        _: &iced::Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
    ) {
        use iced::advanced::{
            Renderer as _, graphics::geometry::Renderer as _, text::Renderer as _,
        };
        let b = layout.bounds();
        let rh = T.sizes.tree_row;
        let offset = self.tree.offset;
        let hover = cursor
            .position_in(b)
            .map(|p| ((p.y + offset) / rh) as usize);
        let first = (offset / rh).floor() as usize;
        let last = (((offset + b.height) / rh).ceil() as usize + 1).min(self.tree.rows.len());
        renderer.with_layer(b, |r| {
            r.fill_quad(
                renderer::Quad {
                    bounds: b,
                    ..Default::default()
                },
                color(T.bg.panel),
            );
            if self.tree.rows.is_empty() && !self.tree.query.is_empty() {
                r.fill_text(
                    text::Text {
                        content: "No matching resources".into(),
                        bounds: Size::new(b.width, rh * 2.0),
                        size: Pixels(T.fonts.log_size),
                        line_height: text::LineHeight::Absolute(Pixels(rh)),
                        font: iced::Font::with_name(T.fonts.ui_family),
                        align_x: text::Alignment::Center,
                        align_y: alignment::Vertical::Center,
                        shaping: text::Shaping::Advanced,
                        wrapping: text::Wrapping::None,
                    },
                    Point::new(b.x + b.width / 2.0, b.y + rh),
                    color(T.text.muted),
                    b,
                );
            }
            let collapsed = if self.tree.query.trim().is_empty() {
                &self.tree.collapsed
            } else {
                &self.tree.filter_collapsed
            };
            let mut marks = canvas::Frame::new(r, b.size());
            for i in first..last {
                let row = &self.tree.rows[i];
                let y = b.y + i as f32 * rh - offset;
                let selected = self.selected.as_ref().is_some_and(|id| row.represents(id));
                let highlighted = selected || hover == Some(i);
                if highlighted {
                    r.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle {
                                x: b.x + U * 1.5,
                                y,
                                width: b.width - U * 3.,
                                height: rh,
                            },
                            border: iced::border::rounded(U),
                            ..Default::default()
                        },
                        color(if selected { T.bg.selection } else { T.bg.hover }),
                    );
                }
                draw_mark(
                    &mut marks,
                    row,
                    y - b.y + rh / 2.,
                    collapsed.contains(&row.key),
                );
                let label_x = b.x
                    + row.indent()
                    + U * match row.key {
                        Key::Folder(_) => 3.5,
                        _ if row.branch() => 9.,
                        _ => 5.5,
                    };
                let right = b.x + b.width - U * 3.5;
                let status_w = (row.status.chars().count() as f32 * T.fonts.log_size * 0.6 + U)
                    .min(b.width * 0.4);
                let label_w = (right - status_w - U * 2. - label_x).max(0.);
                let secondary = if highlighted {
                    T.text.secondary
                } else {
                    T.text.muted
                };
                let status_color = match row.health {
                    Some(HealthClass::Warn) if highlighted => T.text.warn_card_title,
                    Some(HealthClass::Warn) => T.status.warn,
                    Some(HealthClass::Error) if highlighted => T.text.primary,
                    Some(HealthClass::Error) => T.text.error,
                    _ => secondary,
                };
                for (value, x, width, tint, is_status) in [
                    (&row.label, label_x, label_w, T.text.primary, false),
                    (&row.status, right - status_w, status_w, status_color, true),
                ] {
                    let font = if !is_status && row.branch() {
                        heading()
                    } else {
                        iced::Font::with_name(T.fonts.ui_family)
                    };
                    let size = if is_status {
                        T.fonts.log_size
                    } else {
                        T.fonts.ui_size
                    };
                    r.fill_text(
                        text::Text {
                            content: value.clone(),
                            bounds: Size::new(width, rh),
                            size: Pixels(size),
                            line_height: text::LineHeight::Absolute(Pixels(rh)),
                            font,
                            align_x: if is_status {
                                text::Alignment::Right
                            } else {
                                text::Alignment::Left
                            },
                            align_y: alignment::Vertical::Center,
                            shaping: text::Shaping::Advanced,
                            wrapping: text::Wrapping::None,
                        },
                        Point::new(if is_status { right } else { x }, y + rh / 2.),
                        color(tint),
                        Rectangle {
                            x,
                            y: b.y,
                            width,
                            height: b.height,
                        },
                    );
                }
            }
            r.with_translation(iced::Vector::new(b.x, b.y), |r| {
                r.draw_geometry(marks.into_geometry())
            });
        });
    }
}
impl<'a> From<TreeWidget<'a>> for Element<'a, Message> {
    fn from(value: TreeWidget<'a>) -> Self {
        Element::new(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{BackendEvent, StoreConfig};
    use std::collections::BTreeMap;

    #[test]
    fn grouping_selection_and_collapse_survive_refresh() {
        let store = Store::new(StoreConfig::default());
        let backend = BackendId("docker:local".into());
        let project = ResourceId::new(&backend, ResourceKind::ComposeProject, "stack");
        let service = ResourceId::new(&backend, ResourceKind::ComposeService, "stack/api");
        let container = ResourceId::new(&backend, ResourceKind::Container, "abc");
        for (id, name, parent) in [
            (project.clone(), "stack", None),
            (service.clone(), "api", Some(project.clone())),
            (container.clone(), "abc", Some(service)),
        ] {
            store.apply(BackendEvent::Upsert(ResourceSnapshot {
                name: name.into(),
                id,
                parent,
                health: Health::Healthy,
                labels: BTreeMap::new(),
                detail: serde_json::Value::Null,
            }));
        }
        store.apply(BackendEvent::Connection(
            backend.clone(),
            ConnState::Disconnected {
                reason: "offline".into(),
            },
        ));
        let mut tree = Tree::default();
        tree.refresh(&store, &backend, &Diagnostics::default());
        assert_eq!(tree.rows[0].status, "Disconnected");
        let service_index = tree
            .rows
            .iter()
            .position(|r| r.key == Key::Resource(container.clone()))
            .unwrap();
        assert_eq!(tree.rows[service_index].label, "api");
        assert_eq!(
            tree.update(Message::Select(service_index)),
            Some(Action::Select(container))
        );
        let i = tree
            .rows
            .iter()
            .position(|r| r.key == Key::Resource(project.clone()))
            .unwrap();
        tree.update(Message::Toggle(i));
        tree.refresh(&store, &backend, &Diagnostics::default());
        assert!(!tree.rows.iter().any(|r| r.label == "api"));
        tree.focus_kind(ResourceKind::Image);
        assert!(
            tree.rows
                .iter()
                .any(|r| r.key == Key::Folder(ResourceKind::Image))
        );
    }

    #[test]
    fn filtering_preserves_collapse_and_reveal_expands_to_target() {
        let store = Store::new(StoreConfig::default());
        let backend = BackendId("docker:local".into());
        let project = ResourceId::new(&backend, ResourceKind::ComposeProject, "stack");
        let service = ResourceId::new(&backend, ResourceKind::ComposeService, "stack/api");
        let container = ResourceId::new(&backend, ResourceKind::Container, "abc");
        for (id, name, parent) in [
            (project.clone(), "stack", None),
            (service.clone(), "api", Some(project.clone())),
            (container.clone(), "api-container", Some(service.clone())),
        ] {
            store.apply(BackendEvent::Upsert(ResourceSnapshot {
                name: name.into(),
                id,
                parent,
                health: Health::Healthy,
                labels: BTreeMap::new(),
                detail: serde_json::Value::Null,
            }));
        }
        let mut tree = Tree::default();
        tree.refresh(&store, &backend, &Diagnostics::default());
        let project_row = tree
            .rows
            .iter()
            .position(|row| row.key == Key::Resource(project.clone()))
            .unwrap();
        tree.update(Message::Toggle(project_row));
        assert!(!tree.rows.iter().any(|row| row.represents(&container)));

        tree.update(Message::Filter("api-container".into()));
        assert!(tree.rows.iter().any(|row| row.label == "stack"));
        let filtered_service = tree
            .rows
            .iter()
            .find(|row| row.key == Key::Resource(container.clone()))
            .unwrap();
        assert_eq!(filtered_service.label, "api");
        assert!(filtered_service.represents(&service));
        tree.update(Message::Filter("no-such-resource".into()));
        assert!(tree.rows.is_empty());
        tree.update(Message::ClearFilter);
        assert!(!tree.rows.iter().any(|row| row.represents(&container)));

        tree.update(Message::Filter("still filtered".into()));
        tree.reveal(&service);
        assert!(tree.query.is_empty());
        assert!(
            tree.rows
                .iter()
                .any(|row| { row.key == Key::Resource(container.clone()) && row.label == "api" })
        );
        assert!(!tree.collapsed.contains(&Key::Resource(project)));
        tree.update(Message::CollapseProjects(true));
        assert!(!tree.rows.iter().any(|row| row.represents(&container)));
        tree.update(Message::CollapseProjects(false));
        assert!(tree.rows.iter().any(|row| row.represents(&container)));
    }

    #[test]
    fn published_ports_preserve_health_search_and_clean_exits_are_neutral() {
        let store = Store::new(StoreConfig::default());
        let backend = BackendId("docker:test".into());
        let id = ResourceId::new(&backend, ResourceKind::Container, "test");
        let mut snapshot = ResourceSnapshot {
            name: "web".into(),
            id: id.clone(),
            parent: None,
            health: Health::Healthy,
            labels: BTreeMap::new(),
            detail: serde_json::json!({"ports":[{"host_port":null},{"host_port":8080}]}),
        };
        store.apply(BackendEvent::Upsert(snapshot.clone()));
        let mut tree = Tree::default();
        tree.refresh(&store, &backend, &Diagnostics::default());
        tree.update(Message::Filter("healthy".into()));
        let web = tree.rows.iter().find(|row| row.represents(&id)).unwrap();
        assert_eq!(web.status, ":8080");
        for (code, expected) in [(0, HealthClass::Neutral), (137, HealthClass::Error)] {
            snapshot.health = Health::Exited { code, oom: false };
            store.apply(BackendEvent::Upsert(snapshot.clone()));
            tree.refresh(&store, &backend, &Diagnostics::default());
            tree.update(Message::Filter("exited".into()));
            let web = tree.rows.iter().find(|row| row.represents(&id)).unwrap();
            assert_eq!(web.status, format!("exited {code}"));
            assert_eq!(web.health, Some(expected));
        }
    }

    #[test]
    fn multiple_replicas_remain_distinct_children_of_service() {
        let store = Store::new(StoreConfig::default());
        let backend = BackendId("docker:local".into());
        let project = ResourceId::new(&backend, ResourceKind::ComposeProject, "stack");
        let service = ResourceId::new(&backend, ResourceKind::ComposeService, "stack/api");
        let first = ResourceId::new(&backend, ResourceKind::Container, "container-1");
        let second = ResourceId::new(&backend, ResourceKind::Container, "container-2");
        for (id, name, parent) in [
            (project.clone(), "stack", None),
            (service.clone(), "api", Some(project)),
            (first.clone(), "api-1", Some(service.clone())),
            (second.clone(), "api-2", Some(service.clone())),
        ] {
            store.apply(BackendEvent::Upsert(ResourceSnapshot {
                name: name.into(),
                id,
                parent,
                health: Health::Healthy,
                labels: BTreeMap::new(),
                detail: serde_json::Value::Null,
            }));
        }
        let mut tree = Tree::default();
        tree.refresh(&store, &backend, &Diagnostics::default());
        let service_row = tree
            .rows
            .iter()
            .find(|row| row.key == Key::Resource(service.clone()))
            .unwrap();
        assert_eq!(service_row.label, "api");
        assert_eq!(service_row.children.len(), 2);
        assert_eq!(service_row.children[0].key, Key::Resource(first));
        assert_eq!(service_row.children[1].key, Key::Resource(second));
    }

    #[test]
    fn findings_replace_status_and_stay_searchable() {
        use dockyard_core::{Backend, FakeBackend};
        let store = Store::new(StoreConfig::default());
        let fake = FakeBackend::mockup(Default::default()).remove(0);
        for snapshot in &fake.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let backend = fake.id();
        let mut diagnostics = Diagnostics::default();
        diagnostics.refresh(&store, &backend, "2026-12-11T00:00:00Z".parse().unwrap());
        let mut tree = Tree::default();
        tree.refresh(&store, &backend, &diagnostics);
        let container = |name: &str| {
            store
                .by_kind(&backend, ResourceKind::Container)
                .into_iter()
                .find(|id| store.get(id).is_some_and(|s| s.name.ends_with(name)))
                .unwrap()
        };
        let status = |tree: &Tree, name: &str| {
            let id = container(name);
            tree.rows
                .iter()
                .find(|row| row.represents(&id))
                .map(|row| (row.status.clone(), row.health))
                .unwrap()
        };
        assert_eq!(
            status(&tree, "redis-1"),
            ("OOM killed".to_string(), Some(HealthClass::Error))
        );
        let (worker, health) = status(&tree, "worker-1");
        assert!(worker.starts_with("restarting ×"), "{worker}");
        assert_eq!(health, Some(HealthClass::Error));
        tree.update(Message::Filter("oom".into()));
        assert!(
            tree.rows
                .iter()
                .any(|row| row.represents(&container("redis-1")))
        );
        tree.update(Message::Filter("restarting".into()));
        assert!(
            tree.rows
                .iter()
                .any(|row| row.represents(&container("worker-1")))
        );
    }

    #[test]
    fn double_click_row_opens_while_single_click_selects() {
        let store = Store::new(StoreConfig::default());
        let backend = BackendId("docker:local".into());
        let project = ResourceId::new(&backend, ResourceKind::ComposeProject, "stack");
        let service = ResourceId::new(&backend, ResourceKind::ComposeService, "stack/api");
        let container = ResourceId::new(&backend, ResourceKind::Container, "abc");
        for (id, name, parent) in [
            (project.clone(), "stack", None),
            (service, "api", Some(project.clone())),
            (container.clone(), "api-1", None),
        ] {
            store.apply(BackendEvent::Upsert(ResourceSnapshot {
                name: name.into(),
                id,
                parent,
                health: Health::Healthy,
                labels: BTreeMap::new(),
                detail: serde_json::Value::Null,
            }));
        }
        let mut tree = Tree::default();
        tree.refresh(&store, &backend, &Diagnostics::default());
        let p_idx = tree
            .rows
            .iter()
            .position(|r| r.key == Key::Resource(project.clone()))
            .unwrap();
        let c_idx = tree
            .rows
            .iter()
            .position(|r| r.key == Key::Resource(container.clone()))
            .unwrap();

        assert_eq!(
            tree.update(Message::Select(c_idx)),
            Some(Action::Select(container.clone()))
        );
        assert_eq!(
            tree.update(Message::Select(c_idx)),
            Some(Action::Open(container.clone()))
        );
        // Third click starts a fresh single-click selection.
        assert_eq!(
            tree.update(Message::Select(c_idx)),
            Some(Action::Select(container))
        );
        // Selecting a different row resets double-click tracking.
        assert_eq!(
            tree.update(Message::Select(p_idx)),
            Some(Action::Select(project))
        );
    }
}
