//! Virtualized Docker services tree.
use std::{cell::Cell, collections::HashSet, rc::Rc};

use crate::{T, color};
use dockyard_core::{
    BackendId, ConnState, Health, HealthClass, ResourceId, ResourceKind, ResourceSnapshot, Store,
};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, renderer, text, widget};
use iced::{Element, Event, Length, Pixels, Point, Rectangle, Size, alignment};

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
}
#[derive(Clone)]
struct Row {
    key: Key,
    label: String,
    status: String,
    health: Option<HealthClass>,
    depth: usize,
    children: Vec<Row>,
}

pub(crate) struct Tree {
    root: Option<Row>,
    rows: Vec<Row>,
    collapsed: HashSet<Key>,
    filter_collapsed: HashSet<Key>,
    offset: f32,
    viewport: Rc<Cell<f32>>,
    query: String,
}
impl Default for Tree {
    fn default() -> Self {
        Self {
            root: None,
            rows: Vec::new(),
            collapsed: HashSet::new(),
            filter_collapsed: HashSet::new(),
            offset: 0.0,
            viewport: Rc::new(Cell::new(T.sizes.tree_row * 10.0)),
            query: String::new(),
        }
    }
}
impl Tree {
    pub(crate) fn refresh(&mut self, store: &Store, backend: &BackendId) {
        let state = store.connection(backend);
        let (status, health) = match state {
            Some(ConnState::Connected { server, version }) => {
                (format!("{server} {version}"), HealthClass::Ok)
            }
            Some(ConnState::Disconnected { .. }) => ("Disconnected".into(), HealthClass::Error),
            _ => ("Connecting".into(), HealthClass::Warn),
        };
        let mut children = Vec::new();
        let roots = store.roots(backend);
        for id in &roots {
            if id.kind == ResourceKind::ComposeProject
                && let Some(row) = resource(store, id, 1, &mut HashSet::new())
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
                .filter_map(|id| resource(store, id, 2, &mut HashSet::new()))
                .collect::<Vec<_>>();
            children.push(Row {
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
            label: backend
                .0
                .strip_prefix("docker:")
                .unwrap_or(&backend.0)
                .to_string(),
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
                || row.status.to_lowercase().contains(query);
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
    pub(crate) fn update(&mut self, msg: Message) -> Option<ResourceId> {
        match msg {
            Message::Toggle(i) => {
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
                    return Some(id.clone());
                }
            }
            Message::Scroll(delta) => {
                self.offset += delta;
                self.clamp();
            }
            Message::Filter(query) => {
                if self.query != query {
                    self.filter_collapsed.clear();
                }
                self.query = query;
                self.offset = 0.0;
                self.rebuild();
            }
            Message::ClearFilter => {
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
            if row.key == Key::Resource(id.clone()) {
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
        if let Some(index) = self
            .rows
            .iter()
            .position(|row| row.key == Key::Resource(id.clone()))
        {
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
        use iced::widget::{column, container, row, text, text_input};
        let mut header = row![
            text("Services")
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
    id: &ResourceId,
    depth: usize,
    seen: &mut HashSet<ResourceId>,
) -> Option<Row> {
    if !seen.insert(id.clone()) {
        return None;
    }
    let snap = store.get(id)?;
    let children = store
        .children(id)
        .iter()
        .filter(|id| {
            matches!(
                id.kind,
                ResourceKind::ComposeService | ResourceKind::Container
            )
        })
        .filter_map(|id| resource(store, id, depth + 1, seen))
        .collect();
    Some(Row {
        key: Key::Resource(id.clone()),
        label: snap.name.clone(),
        status: status(&snap),
        health: Some(snap.health.class()),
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
                        let x = T.sizes.unit * (2.0 + row.depth as f32 * 4.0);
                        shell.publish(
                            if !row.children.is_empty() && p.x >= x && p.x < x + T.sizes.unit * 4.0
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
        use iced::advanced::{Renderer as _, text::Renderer as _};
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
            for i in first..last {
                let row = &self.tree.rows[i];
                let y = b.y + i as f32 * rh - offset;
                let selected =
                    matches!(&row.key, Key::Resource(id) if Some(id) == self.selected.as_ref());
                let hovered = hover == Some(i);
                if selected || hovered {
                    r.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle {
                                x: b.x,
                                y,
                                width: b.width,
                                height: rh,
                            },
                            ..Default::default()
                        },
                        color(if selected { T.bg.selection } else { T.bg.hover }),
                    );
                }
                let x = b.x + T.sizes.unit * (2.0 + row.depth as f32 * 4.0);
                let draw_text =
                    |r: &mut iced::Renderer, value: String, x: f32, width: f32, c: iced::Color| {
                        r.fill_text(
                            text::Text {
                                content: value,
                                bounds: Size::new(width.max(0.0), rh),
                                size: Pixels(T.fonts.ui_size),
                                line_height: text::LineHeight::Absolute(Pixels(rh)),
                                font: iced::Font::with_name(T.fonts.ui_family),
                                align_x: text::Alignment::Left,
                                align_y: alignment::Vertical::Center,
                                shaping: text::Shaping::Advanced,
                                wrapping: text::Wrapping::None,
                            },
                            Point::new(x, y + rh / 2.0),
                            c,
                            Rectangle {
                                x,
                                y: b.y,
                                width: width.max(0.),
                                height: b.height,
                            },
                        );
                    };
                if !row.children.is_empty() {
                    draw_text(
                        r,
                        if (if self.tree.query.trim().is_empty() {
                            &self.tree.collapsed
                        } else {
                            &self.tree.filter_collapsed
                        })
                        .contains(&row.key)
                        {
                            "▸"
                        } else {
                            "▾"
                        }
                        .into(),
                        x,
                        T.sizes.unit * 4.0,
                        color(T.text.secondary),
                    );
                }
                let dot_x = x + if row.children.is_empty() {
                    T.sizes.unit * 2.0
                } else {
                    T.sizes.unit * 4.0
                };
                if let Some(h) = row.health {
                    let c = match h {
                        HealthClass::Ok => T.status.ok,
                        HealthClass::Warn => T.status.warn,
                        HealthClass::Error => T.status.error,
                        HealthClass::Neutral => T.text.muted,
                    };
                    let d = T.sizes.unit * 2.0;
                    r.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle {
                                x: dot_x,
                                y: y + (rh - d) / 2.0,
                                width: d,
                                height: d,
                            },
                            border: iced::Border {
                                radius: (d / 2.0).into(),
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                        color(c),
                    );
                }
                let label_x = dot_x + T.sizes.unit * 4.0;
                let status_w = if row.depth == 0 {
                    b.width * 0.48
                } else {
                    b.width * 0.24
                };
                let status_x = b.x + b.width - status_w - T.sizes.unit * 2.0;
                draw_text(
                    r,
                    row.label.clone(),
                    label_x,
                    status_x - label_x,
                    color(T.text.primary),
                );
                draw_text(
                    r,
                    row.status.clone(),
                    status_x,
                    status_w,
                    color(if selected || hovered {
                        if row.health == Some(HealthClass::Warn) {
                            T.text.warn_card_title
                        } else {
                            T.text.secondary
                        }
                    } else {
                        T.text.muted
                    }),
                );
            }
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
        for (id, parent) in [
            (project.clone(), None),
            (service.clone(), Some(project.clone())),
            (container.clone(), Some(service)),
        ] {
            store.apply(BackendEvent::Upsert(ResourceSnapshot {
                name: id.key.clone(),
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
        tree.refresh(&store, &backend);
        assert_eq!(tree.rows[0].status, "Disconnected");
        let i = tree
            .rows
            .iter()
            .position(|r| r.key == Key::Resource(container.clone()))
            .unwrap();
        assert_eq!(tree.update(Message::Select(i)), Some(container));
        let i = tree
            .rows
            .iter()
            .position(|r| r.key == Key::Resource(project.clone()))
            .unwrap();
        tree.update(Message::Toggle(i));
        tree.refresh(&store, &backend);
        assert!(!tree.rows.iter().any(|r| r.label == "abc"));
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
            (container.clone(), "api-container", Some(service)),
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
        tree.refresh(&store, &backend);
        let project_row = tree
            .rows
            .iter()
            .position(|row| row.key == Key::Resource(project.clone()))
            .unwrap();
        tree.update(Message::Toggle(project_row));
        assert!(!tree.rows.iter().any(|row| row.label == "api-container"));

        tree.update(Message::Filter("api".into()));
        assert!(tree.rows.iter().any(|row| row.label == "stack"));
        assert!(tree.rows.iter().any(|row| row.label == "api-container"));
        tree.update(Message::Filter("no-such-resource".into()));
        assert!(tree.rows.is_empty());
        tree.update(Message::ClearFilter);
        assert!(!tree.rows.iter().any(|row| row.label == "api-container"));

        tree.update(Message::Filter("still filtered".into()));
        tree.reveal(&container);
        assert!(tree.query.is_empty());
        assert!(tree.rows.iter().any(|row| row.label == "api-container"));
        assert!(!tree.collapsed.contains(&Key::Resource(project)));
    }
}
