//! Placement is independent of tool state. Unassigned tools share the bottom tab strip.
use super::*;
use iced::{Rectangle, mouse, widget::mouse_area};
use iced::{widget::pane_grid, window};
use std::cell::Cell;

const GRID_GAP: f32 = 5.;
const PANE_MIN: f32 = 120.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    Logs,
    Security,
    Problems,
    HostTerminal,
    Compose,
    Terminal(ExecSessionId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Tabs,
    Split,
    SplitLeft,
    Left,
    Right,
    Top,
    Float,
}
impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Tabs => "Move to bottom",
            Self::Split => "Split bottom right",
            Self::SplitLeft => "Split bottom left",
            Self::Left => "Dock left",
            Self::Right => "Dock right",
            Self::Top => "Dock top",
            Self::Float => "Move to new window",
        })
    }
}

struct Floating {
    tab: Tab,
    previous: Place,
    id: window::Id,
    size: Size,
    origin: Option<Point>,
}

pub(super) struct Dock {
    pub main: window::Id,
    pub origin: Option<Point>,
    floating: Vec<Floating>,
    sides: [Option<Tab>; 2],
    widths: [f32; 2],
    top: Option<Tab>,
    height: f32,
    pub grid: pane_grid::State<Option<Tab>>,
    left_splits: Vec<Tab>,
    primary: pane_grid::Pane,
    selected: Tab,
    pub press: Cell<Point>,
    pub menu: Option<(Tab, Point)>,
    pub drag: Option<(Tab, Point, Option<Place>)>,
}

impl Default for Dock {
    fn default() -> Self {
        let (grid, primary) = pane_grid::State::new(None);
        Self {
            main: window::Id::unique(),
            origin: None,
            floating: vec![],
            sides: [None; 2],
            widths: [380.; 2],
            top: None,
            height: 220.,
            grid,
            left_splits: vec![],
            primary,
            selected: Tab::Logs,
            press: Cell::default(),
            menu: None,
            drag: None,
        }
    }
}

impl Dock {
    fn floating(&self, tab: Tab) -> Option<&Floating> {
        self.floating.iter().find(|f| f.tab == tab)
    }
    pub fn place(&self, tab: Tab) -> Place {
        if self.floating(tab).is_some() {
            Place::Float
        } else if self.sides[0] == Some(tab) {
            Place::Left
        } else if self.sides[1] == Some(tab) {
            Place::Right
        } else if self.top == Some(tab) {
            Place::Top
        } else if self.left_splits.contains(&tab) {
            Place::SplitLeft
        } else if self.grid.iter().any(|(_, v)| *v == Some(tab)) {
            Place::Split
        } else {
            Place::Tabs
        }
    }
    fn remove(&mut self, tab: Tab) -> Task<Message> {
        self.left_splits.retain(|t| *t != tab);
        for slot in self.sides.iter_mut().chain([&mut self.top]) {
            if *slot == Some(tab) {
                *slot = None;
            }
        }
        let pane = self
            .grid
            .iter()
            .find_map(|(&p, v)| (*v == Some(tab)).then_some(p));
        if let Some(p) = pane {
            self.grid.close(p);
        }
        if let Some(i) = self.floating.iter().position(|f| f.tab == tab) {
            return window::close(self.floating.remove(i).id);
        }
        Task::none()
    }
    pub fn is_logs_window(&self, id: window::Id) -> bool {
        self.floating(Tab::Logs).is_some_and(|f| f.id == id)
    }
    pub fn logs_floating(&self) -> bool {
        self.floating(Tab::Logs).is_some()
    }
    pub fn title(&self, id: window::Id) -> String {
        match self.floating.iter().find(|f| f.id == id).map(|f| f.tab) {
            None => return "Dockyard".into(),
            Some(Tab::Logs) => "Logs",
            Some(Tab::Security) => "Security",
            Some(Tab::Problems) => "Problems",
            Some(Tab::HostTerminal) => "Host Terminal",
            Some(Tab::Compose) => "Compose output",
            Some(Tab::Terminal(_)) => "Terminal",
        }
        .to_owned()
            + " — Dockyard"
    }
}

impl Shell {
    pub fn tool_visible(&self, tab: Tab) -> bool {
        match self.dock.place(tab) {
            Place::Tabs => self.show_logs && self.primary_tab() == Some(tab),
            Place::Split | Place::SplitLeft => self.show_logs,
            _ => true,
        }
    }
    pub fn separate_tool(&self, tool: Tool) -> Option<Tab> {
        let tab = match tool {
            Tool::Logs => Tab::Logs,
            Tool::Problems => Tab::Problems,
            Tool::Security => Tab::Security,
            Tool::HostTerminal => Tab::HostTerminal,
            Tool::ComposeOutput => Tab::Compose,
            Tool::Terminal => Tab::Terminal(self.terminals.as_ref()?.last()?),
            _ => return None,
        };
        (self.dock.place(tab) != Place::Tabs).then_some(tab)
    }
    pub fn focus_tool(&mut self, tool: Tool) -> Task<Message> {
        let Some(tab) = self.separate_tool(tool) else {
            return Task::none();
        };
        if let Some(f) = self.dock.floating(tab) {
            return window::gain_focus(f.id);
        }
        if matches!(self.dock.place(tab), Place::Split | Place::SplitLeft) {
            self.show_logs = true;
        }
        Task::none()
    }
    fn selected_tool(&self) -> Tab {
        if self.show_problems {
            Tab::Problems
        } else if self.show_security {
            Tab::Security
        } else if self.show_host_terminal {
            Tab::HostTerminal
        } else if let Some((id, _, _)) = self
            .terminals
            .as_ref()
            .and_then(|t| t.tab_entries().into_iter().find(|e| e.2))
        {
            Tab::Terminal(id)
        } else if self.show_compose_output && self.compose_output.tab_open() {
            Tab::Compose
        } else {
            Tab::Logs
        }
    }
    fn tools(&self) -> Vec<Tab> {
        let mut tabs = vec![Tab::Logs, Tab::Security, Tab::Problems, Tab::HostTerminal];
        if self.compose_output.tab_open() {
            tabs.push(Tab::Compose);
        }
        if let Some(t) = &self.terminals {
            tabs.extend(
                t.tab_entries()
                    .into_iter()
                    .map(|(id, _, _)| Tab::Terminal(id)),
            );
        }
        tabs
    }
    fn primary_tab(&self) -> Option<Tab> {
        let tabs = self.tools();
        [self.selected_tool(), self.dock.selected]
            .into_iter()
            .chain(tabs.iter().copied())
            .find(|&t| tabs.contains(&t) && self.dock.place(t) == Place::Tabs)
    }
    pub fn place_tool(&mut self, tab: Tab, place: Place) -> Task<Message> {
        self.dock.menu = None;
        if !self.tools().contains(&tab) || self.dock.place(tab) == place {
            return Task::none();
        }
        self.logs.close_picker();
        self.show_logs = true;
        let previous = self.dock.place(tab);
        let close = self.dock.remove(tab);
        let start_host = if tab == Tab::HostTerminal {
            self.host_terminal
                .ensure_started()
                .map(Message::HostTerminal)
        } else {
            Task::none()
        };
        match place {
            Place::Tabs => {}
            Place::Split | Place::SplitLeft => {
                if let Some((pane, _)) =
                    self.dock
                        .grid
                        .split(pane_grid::Axis::Vertical, self.dock.primary, Some(tab))
                    && place == Place::SplitLeft
                {
                    self.dock.grid.swap(self.dock.primary, pane);
                    self.dock.left_splits.push(tab);
                }
            }
            Place::Left | Place::Right => {
                self.dock.sides[usize::from(place == Place::Right)] = Some(tab)
            }
            Place::Top => self.dock.top = Some(tab),
            Place::Float => {
                let size = Size::new(860., 420.);
                let (id, open) = window::open(window::Settings {
                    size,
                    min_size: Some(Size::new(330., 180.)),
                    position: window::Position::Centered,
                    icon: crate::logo::window_icon(),
                    ..Default::default()
                });
                self.dock.floating.push(Floating {
                    tab,
                    previous,
                    id,
                    size,
                    origin: None,
                });
                return Task::batch([close, open.discard(), start_host]);
            }
        }
        if place == Place::Tabs {
            return Task::batch([close, self.activate_tool(tab), start_host]);
        }
        Task::batch([close, start_host])
    }
    fn activate_tool(&mut self, tab: Tab) -> Task<Message> {
        self.update(match tab {
            Tab::Logs => Message::ShowLogsTab,
            Tab::Security => Message::SelectSecurity,
            Tab::Problems => Message::Logs(logs::Message::Problems),
            Tab::HostTerminal => Message::ShowHostTerminalTab,
            Tab::Compose => Message::ShowComposeOutputTab,
            Tab::Terminal(id) => Message::ShowTerminalTab(id),
        })
    }
    pub fn window_event(&mut self, id: window::Id, event: window::Event) -> Task<Message> {
        use window::Event::*;
        if id == self.dock.main {
            match event {
                Closed => {
                    self.flush_settings();
                    return iced::exit();
                }
                Opened { position, size } => {
                    self.dock.origin = position;
                    crate::logo::apply_macos_app_icon();
                    return self.update(Message::Resize(size));
                }
                Moved(p) => self.dock.origin = Some(p),
                Resized(size) => return self.update(Message::Resize(size)),
                _ => {}
            }
        } else if let Some(i) = self.dock.floating.iter().position(|f| f.id == id) {
            let f = &mut self.dock.floating[i];
            match event {
                Closed => {
                    let Floating { tab, previous, .. } = self.dock.floating.remove(i);
                    self.dock.drag = None;
                    self.logs.close_picker();
                    let occupied = match previous {
                        Place::Left => self.dock.sides[0].is_some(),
                        Place::Right => self.dock.sides[1].is_some(),
                        Place::Top => self.dock.top.is_some(),
                        _ => false,
                    };
                    if occupied || previous == Place::Tabs {
                        return self.activate_tool(tab);
                    }
                    return self.place_tool(tab, previous);
                }
                Opened { position, size } => {
                    f.origin = position;
                    f.size = size;
                }
                Moved(p) => f.origin = Some(p),
                Resized(size) => f.size = size,
                _ => {}
            }
        }
        Task::none()
    }

    pub fn update_windows(&mut self, msg: Message) -> Task<Message> {
        let old = self.selected_tool();
        let task = self.update(msg);
        let mut tasks = vec![task];
        let available = self.tools();
        let stale = self
            .dock
            .sides
            .into_iter()
            .chain([self.dock.top])
            .chain(self.dock.grid.iter().map(|(_, t)| *t))
            .flatten()
            .chain(self.dock.floating.iter().map(|f| f.tab))
            .filter(|t| !available.contains(t))
            .collect::<Vec<_>>();
        for tab in stale {
            tasks.push(self.dock.remove(tab));
        }
        // Keep a populated primary pane even when its last tab is dragged out.
        if self.primary_tab().is_none() {
            let promote = self.dock.grid.iter().find_map(|(_, v)| *v);
            if let Some(t) = promote {
                tasks.push(self.dock.remove(t));
            }
        }
        if let Some(t) = self.primary_tab() {
            self.dock.selected = t;
        }
        let active = self.selected_tool();
        if old != active
            && let Some(f) = self.dock.floating(active)
        {
            tasks.push(window::gain_focus(f.id));
        }
        Task::batch(tasks)
    }

    // Resolve the tab group from the same layout as PaneGrid. Its position changes
    // when the user splits to the left or moves any of the bottom dividers.
    fn primary_bounds(&self) -> Rectangle {
        let gap = U / 4.;
        let height = self.panel_sizes().bottom;
        let size = Size::new(self.window.width - 22. * U - 2. * gap, height);
        let regions = self
            .dock
            .grid
            .layout()
            .pane_regions(GRID_GAP, PANE_MIN, size);
        regions[&self.dock.primary]
            + iced::Vector::new(
                12. * U + gap,
                self.window.height - T.sizes.status_bar - gap - height,
            )
    }

    fn destination(&self, tab: Tab, p: Point) -> Option<Place> {
        let p = if let Some(f) = self.dock.floating(tab) {
            if iced::Rectangle::with_size(f.size).contains(p) {
                return None;
            }
            p + (f.origin? - self.dock.origin?)
        } else {
            p
        };
        let size = self.window;
        if !iced::Rectangle::with_size(size).contains(p) {
            return Some(Place::Float);
        }
        let top = size.height - self.panel_sizes().bottom - T.sizes.status_bar - U / 4.;
        if p.y > top {
            return Some(
                if p.y < top + T.sizes.panel_header
                    || !self.show_logs
                    || self.primary_tab().is_none()
                    || (self.dock.grid.len() > 1
                        && self.dock.place(tab) != Place::Tabs
                        && self.primary_bounds().contains(p))
                {
                    Place::Tabs
                } else if p.x > size.width * 0.5 {
                    Place::Split
                } else {
                    Place::SplitLeft
                },
            );
        }
        if p.x < size.width * 0.24 {
            Some(Place::Left)
        } else if p.x > size.width * 0.76 {
            Some(Place::Right)
        } else if p.y < size.height * 0.22 {
            Some(Place::Top)
        } else {
            None
        }
    }

    pub fn drag_tab(&mut self, tab: Tab, event: Gesture) -> Task<Message> {
        use Gesture::*;
        match event {
            Start(p) => {
                self.dock.drag = Some((tab, p, None));
                self.dock.menu = None;
            }
            Move(p) | End(p) => {
                if let Some((t, start, _)) = self.dock.drag
                    && t == tab
                {
                    let target = if p.distance(start) > 5. {
                        self.destination(tab, p)
                    } else {
                        None
                    };
                    if matches!(event, End(_)) {
                        self.dock.drag = None;
                        if p.distance(start) <= 5. {
                            return self.activate_tool(tab);
                        }
                        if let Some(place) = target {
                            return self.place_tool(tab, place);
                        }
                    } else {
                        self.dock.drag = Some((tab, start, target));
                    }
                }
            }
            Cancel => self.dock.drag = None,
        }
        Task::none()
    }

    fn content(&self, id: window::Id) -> Element<'_, Message> {
        if id == self.dock.main {
            return self.view();
        }
        let Some(f) = self.dock.floating.iter().find(|f| f.id == id) else {
            return Space::new().into();
        };
        let panel = self.tool_panel(f.tab, false);
        if f.tab == Tab::Logs
            && let Some(picker) = self.logs.picker_view(f.size, f.size.height)
        {
            stack![panel, picker.map(Message::Logs)].into()
        } else {
            panel
        }
    }
    fn tool_panel(&self, tab: Tab, group: bool) -> Element<'_, Message> {
        let problems = if group || tab == Tab::Problems {
            self.problem_rows()
        } else {
            vec![]
        };
        iced::widget::responsive(move |size| self.bottom_panel(&problems, tab, group, size.width))
            .into()
    }
    pub fn side_width(&self, index: usize) -> f32 {
        if self.dock.sides[index].is_none() {
            return 0.;
        }
        let count = self.dock.sides.iter().flatten().count() as f32;
        let budget = self.window.width - 90. - if self.show_tree { 220. } else { 0. } - 280.;
        self.dock.widths[index].clamp(200., (budget / count - 5.).max(200.))
    }
    pub fn side_space(&self) -> f32 {
        (0..2)
            .map(|i| {
                if self.dock.sides[i].is_some() {
                    self.side_width(i) + crate::divider::HIT
                } else {
                    0.
                }
            })
            .sum()
    }
    pub fn top_height(&self) -> f32 {
        if self.dock.top.is_some() {
            self.dock
                .height
                .clamp(112., (self.window.height - 440.).max(112.))
        } else {
            0.
        }
    }
    pub fn resize_dock(&mut self, idx: usize, delta: f32) {
        if idx == 2 {
            self.dock.height = self.top_height() + delta;
            self.dock.height = self.top_height();
        } else {
            self.dock.widths[idx] = self.side_width(idx) + delta;
            self.dock.widths[idx] = self.side_width(idx);
        }
    }
    pub fn workspace<'a>(
        &'a self,
        upper: Element<'a, Message>,
        height: f32,
    ) -> Element<'a, Message> {
        let mut center = iced::widget::column![].width(Fill).height(Fill);
        if let Some(t) = self.dock.top {
            center = center
                .push(container(self.tool_panel(t, false)).height(self.top_height()))
                .push(crate::divider::horizontal(|dy| Message::ResizeDock(2, dy)));
        }
        let mut middle = row![].height(Fill);
        if let Some(t) = self.dock.sides[0] {
            middle = middle
                .push(container(self.tool_panel(t, false)).width(self.side_width(0)))
                .push(crate::divider::vertical(|dx| Message::ResizeDock(0, dx)));
        }
        middle = middle.push(container(upper).width(Fill).height(Fill).clip(true));
        if let Some(t) = self.dock.sides[1] {
            middle = middle
                .push(crate::divider::vertical(|dx| Message::ResizeDock(1, -dx)))
                .push(container(self.tool_panel(t, false)).width(self.side_width(1)));
        }
        center = center.push(middle);
        if self.show_logs
            && let Some(primary) = self.primary_tab()
        {
            let grid = pane_grid::PaneGrid::new(&self.dock.grid, move |_, tab, _| {
                let panel = self.tool_panel(tab.unwrap_or(primary), tab.is_none());
                pane_grid::Content::new(container(panel).width(Fill).height(Fill).clip(true))
            })
            .spacing(GRID_GAP)
            .min_size(PANE_MIN)
            .on_resize(3., Message::ResizeTools);
            center = center
                .push(crate::divider::horizontal(|dy| {
                    Message::DragSplit(Split::Bottom, dy)
                }))
                .push(container(grid).height(height));
        }
        center.into()
    }

    fn preview<'a>(&self, root: Element<'a, Message>) -> Element<'a, Message> {
        let Some((_, _, Some(place))) = self.dock.drag else {
            return stack![root].into();
        };
        let mut hint = container(
            text(if place == Place::Tabs && self.dock.grid.len() > 1 {
                "Join tabs".to_owned()
            } else {
                place.to_string()
            })
            .color(color(T.text.primary))
            .size(14)
            .font(font_ui_semibold()),
        )
        .center(Fill)
        .style(|_| container::Style {
            background: Some(color(T.border.accent).scale_alpha(0.23).into()),
            border: iced::border::rounded(5)
                .width(2)
                .color(color(T.border.accent)),
            ..Default::default()
        });
        use iced::alignment::{Horizontal as H, Vertical as V};
        let mut inset = iced::Padding::ZERO
            .left(U * 12. + 1.)
            .right(U * 10. + 1.)
            .top(T.sizes.toolbar + 1.)
            .bottom(T.sizes.status_bar + 1.);
        let (x, y) = match place {
            Place::Left | Place::Right => {
                if self.show_logs && self.primary_tab().is_some() {
                    inset.bottom += self.panel_sizes().bottom + crate::divider::HIT;
                }
                inset.top += self.top_height();
                hint = hint.width(
                    self.dock.widths[usize::from(place == Place::Right)]
                        .min(self.window.width * 0.4),
                );
                (
                    if place == Place::Left {
                        H::Left
                    } else {
                        H::Right
                    },
                    V::Center,
                )
            }
            Place::Tabs => {
                let bounds = self.primary_bounds();
                inset.left = bounds.x;
                hint = hint.width(bounds.width).height(bounds.height);
                (H::Left, V::Bottom)
            }
            Place::SplitLeft | Place::Split => {
                hint = hint
                    .height(self.panel_sizes().bottom)
                    .width((self.window.width - inset.left - inset.right) * 0.5);
                (
                    if place == Place::SplitLeft {
                        H::Left
                    } else {
                        H::Right
                    },
                    V::Bottom,
                )
            }
            Place::Top => {
                hint = hint.height(self.window.height * 0.22);
                (H::Center, V::Top)
            }
            Place::Float => {
                hint = hint.width(180.).height(56.);
                (H::Center, V::Center)
            }
        };
        stack![
            root,
            container(hint)
                .width(Fill)
                .height(Fill)
                .padding(inset)
                .align_x(x)
                .align_y(y)
        ]
        .into()
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Gesture {
    Start(Point),
    Move(Point),
    End(Point),
    Cancel,
}

pub(super) fn tab<'a>(content: impl Into<Element<'a, Message>>, tab: Tab) -> Element<'a, Message> {
    mouse_area(content)
        .on_press(Message::PressTab(tab))
        .on_right_press(Message::TabMenu(tab))
        .interaction(mouse::Interaction::Pointer)
        .into()
}

impl Dock {
    fn owner(&self, tab: Tab) -> window::Id {
        self.floating(tab).map_or(self.main, |f| f.id)
    }
}

impl Shell {
    pub fn window_view(&self, id: window::Id) -> Element<'_, Message> {
        let content = self.content(id);
        let root = if id == self.dock.main {
            self.preview(content)
        } else {
            content
        };
        let mut layers = stack![
            root,
            canvas(Tracker(&self.dock, id)).width(Fill).height(Fill)
        ];
        if let Some((tab, at)) = self.dock.menu
            && self.dock.owner(tab) == id
        {
            let size = self.dock.floating(tab).map_or(self.window, |f| f.size);
            let mut items = iced::widget::column![].padding(4).width(190.);
            for place in [
                Place::Left,
                Place::Right,
                Place::Top,
                Place::Tabs,
                Place::SplitLeft,
                Place::Split,
                Place::Float,
            ] {
                if place != self.dock.place(tab) {
                    items = items.push(
                        button(text(place.to_string()).size(T.fonts.ui_size))
                            .padding([6, 10])
                            .width(Fill)
                            .style(ghost_button_style(false))
                            .on_press(Message::Place(tab, place)),
                    );
                }
            }
            let card = container(items).style(|_| container::Style {
                background: Some(color(T.bg.panel).into()),
                border: iced::border::rounded(6)
                    .width(1)
                    .color(color(T.border.button)),
                ..Default::default()
            });
            layers = layers.push(
                mouse_area(
                    container(card).width(Fill).height(Fill).padding(
                        iced::Padding::ZERO
                            .left(at.x.min((size.width - 195.).max(0.)))
                            .top(at.y.min((size.height - 193.).max(0.))),
                    ),
                )
                .on_press(Message::CancelTab)
                .on_right_press(Message::CancelTab),
            );
        }
        layers.into()
    }
}

// Listen across the source window so leaving a tab or its scrollable strip
// doesn't interrupt the drag. The tab itself owns the initial press.
struct Tracker<'a>(&'a Dock, window::Id);
impl Tracker<'_> {
    fn dragging(&self) -> Option<(Tab, Point)> {
        let (tab, p, _) = self.0.drag?;
        (self.0.owner(tab) == self.1).then_some((tab, p))
    }
}
impl canvas::Program<Message> for Tracker<'_> {
    type State = Option<Point>;
    fn update(
        &self,
        last: &mut Self::State,
        event: &canvas::Event,
        _: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        use canvas::{Action, Event};
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(_)) => {
                self.0.press.set(cursor.position()?);
                *last = None;
                return None;
            }
            Event::Window(window::Event::Unfocused)
            | Event::Keyboard(keyboard::Event::KeyPressed {
                key: Key::Named(Named::Escape),
                ..
            }) if self.dragging().is_some()
                || self.0.menu.is_some_and(|(t, _)| self.0.owner(t) == self.1) =>
            {
                return Some(
                    Action::publish(if let Some((t, _)) = self.dragging() {
                        Message::DragTab(t, Gesture::Cancel)
                    } else {
                        Message::CancelTab
                    })
                    .and_capture(),
                );
            }
            _ => {}
        }
        let (tab, start) = self.dragging()?;
        let gesture = match event {
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                *last = Some(*position);
                Gesture::Move(*position)
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                let p = Point::new(-10., start.y);
                *last = Some(p);
                Gesture::Move(p)
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                Gesture::End(cursor.position().or(last.take()).unwrap_or(start))
            }
            _ => return None,
        };
        Some(Action::publish(Message::DragTab(tab, gesture)).and_capture())
    }
    fn mouse_interaction(
        &self,
        _: &Self::State,
        _: Rectangle,
        _: mouse::Cursor,
    ) -> mouse::Interaction {
        if self.dragging().is_some() {
            mouse::Interaction::Grabbing
        } else {
            mouse::Interaction::None
        }
    }
    fn draw(
        &self,
        _: &Self::State,
        renderer: &iced::Renderer,
        _: &iced::Theme,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let Some((tab, start)) = self.dragging() else {
            return vec![];
        };
        let Some(p) = cursor
            .position_in(bounds)
            .filter(|p| p.distance(start) > 5.)
        else {
            return vec![];
        };
        let label = match tab {
            Tab::Logs => "Logs",
            Tab::Security => "Security",
            Tab::Problems => "Problems",
            Tab::HostTerminal => "Host Terminal",
            Tab::Terminal(_) => "Terminal",
            Tab::Compose => "Compose",
        };
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let w = 24. + label.len() as f32 * 8.;
        let pos = Point::new(
            (p.x + 12.).min(bounds.width - w),
            (p.y + 14.).min(bounds.height - 28.),
        );
        frame.fill_rectangle(pos, Size::new(w, 28.), color(T.bg.active));
        frame.fill_rectangle(pos, Size::new(w, 2.), color(T.border.accent));
        frame.fill_text(canvas::Text {
            content: label.into(),
            position: pos + iced::Vector::new(10., 6.),
            color: color(T.text.primary),
            font: font_ui_medium(),
            size: T.fonts.ui_size.into(),
            ..Default::default()
        });
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::{Layout, layout, renderer::Headless, widget::Tree};
    use iced::{Rectangle, mouse};
    fn fixture() -> Shell {
        let (mut shell, _) = Shell::boot(
            Store::new(Default::default()),
            BackendId("docker:local".into()),
            Some(Workspace::Examples(vec![], None)),
            None,
        );
        shell.window = Size::new(1440., 900.);
        shell
    }
    #[test]
    fn separate_windows_close_and_resize_independently() {
        let mut shell = fixture();
        for t in [Tab::Logs, Tab::Problems] {
            let _ = shell.update_windows(Message::Place(t, Place::Float));
        }
        let logs = shell.dock.floating(Tab::Logs).unwrap().id;
        let size = Size::new(550., 350.);
        let _ = shell.update_windows(Message::Window(logs, window::Event::Resized(size)));
        assert_eq!(shell.dock.floating(Tab::Logs).unwrap().size, size);
        assert_eq!(shell.window, Size::new(1440., 900.));
        assert_eq!(shell.primary_tab(), Some(Tab::Security));
        let _ = shell.update_windows(Message::Window(logs, window::Event::Closed));
        assert_eq!(shell.primary_tab(), Some(Tab::Logs));
        assert_eq!(shell.dock.place(Tab::Problems), Place::Float);
        let _ = shell.update_windows(Message::Place(Tab::Problems, Place::Right));
        assert_eq!(shell.dock.place(Tab::Problems), Place::Right);
        assert!(shell.dock.floating.is_empty());
    }
    #[test]
    fn drag_out_cancel_and_restore_previous_slot() {
        let mut shell = fixture();
        let _ = shell.update_windows(Message::Place(Tab::Security, Place::Right));
        let press = Point::new(1090., 60.);
        let away = Point::new(1460., 85.);
        for end in [Gesture::Cancel, Gesture::End(away)] {
            for event in [Gesture::Start(press), Gesture::Move(away), end] {
                let _ = shell.update_windows(Message::DragTab(Tab::Security, event));
            }
            if matches!(end, Gesture::Cancel) {
                assert_eq!(shell.dock.place(Tab::Security), Place::Right);
            }
        }
        let id = shell.dock.floating(Tab::Security).unwrap().id;
        let _ = shell.update_windows(Message::Window(id, window::Event::Closed));
        assert_eq!(shell.dock.place(Tab::Security), Place::Right);
        assert_eq!(shell.primary_tab(), Some(Tab::Logs));
    }
    #[test]
    fn merge_target_tracks_resized_primary_pane_on_either_side() {
        for (place, ratio, x) in [(Place::Split, 0.75, 950.), (Place::SplitLeft, 0.25, 490.)] {
            let mut shell = fixture();
            let _ = shell.update_windows(Message::Place(Tab::Problems, place));
            let split = *shell.dock.grid.layout().splits().next().unwrap();
            shell.dock.grid.resize(split, ratio);
            assert_eq!(
                shell.destination(Tab::Problems, Point::new(x, 810.)),
                Some(Place::Tabs)
            );
            assert_ne!(
                shell.destination(
                    Tab::Problems,
                    Point::new(if x > 720. { 1300. } else { 120. }, 810.)
                ),
                Some(Place::Tabs)
            );
        }
    }

    #[tokio::test]
    async fn drag_to_split_then_move_individual_tools() {
        let mut shell = fixture();
        let mut renderer =
            iced::Renderer::new(iced::Font::DEFAULT, iced::Pixels(14.), Some("tiny-skia"))
                .await
                .unwrap();
        let mut tree = Tree::empty();
        let mut render = |shell: &mut Shell, event: Option<mouse::Event>, p: Point| {
            let mut messages = vec![];
            {
                let mut view = shell.window_view(shell.dock.main);
                tree.diff(view.as_widget());
                let widget = view.as_widget_mut();
                let size = shell.window;
                let node =
                    widget.layout(&mut tree, &renderer, &layout::Limits::new(Size::ZERO, size));
                let viewport = Rectangle::with_size(size);
                let cursor = mouse::Cursor::Available(p);
                if let Some(e) = event {
                    widget.update(
                        &mut tree,
                        &iced::Event::Mouse(e),
                        Layout::new(&node),
                        cursor,
                        &renderer,
                        &mut iced::advanced::clipboard::Null,
                        &mut iced::advanced::Shell::new(&mut messages),
                        &viewport,
                    );
                }
                iced::advanced::Renderer::reset(&mut renderer, viewport);
                widget.draw(
                    &tree,
                    &mut renderer,
                    &iced::Theme::Dark,
                    &Default::default(),
                    Layout::new(&node),
                    cursor,
                    &viewport,
                );
            }
            for m in messages {
                let _ = shell.update_windows(m);
            }
        };
        use mouse::{Button::Left, Event::*};
        let tab = Point::new(
            74.,
            shell.window.height - T.sizes.status_bar - shell.panel_sizes().bottom + 12.,
        );
        // Drag Problems out of the group, then back onto its body, below the tab strip.
        let problems_tab = Point::new(215., tab.y);
        let right_body = Point::new(1100., 810.);
        render(&mut shell, Some(ButtonPressed(Left)), problems_tab);
        render(
            &mut shell,
            Some(CursorMoved {
                position: right_body,
            }),
            right_body,
        );
        render(&mut shell, Some(ButtonReleased(Left)), right_body);
        assert_eq!(shell.dock.place(Tab::Problems), Place::Split);
        let split_tab = Point::new(756., tab.y);
        let left_body = Point::new(318., 810.);
        render(&mut shell, Some(ButtonPressed(Left)), split_tab);
        render(
            &mut shell,
            Some(CursorMoved {
                position: left_body,
            }),
            left_body,
        );
        assert_eq!(shell.dock.drag.unwrap().2, Some(Place::Tabs));
        render(&mut shell, Some(ButtonReleased(Left)), left_body);
        assert_eq!(shell.dock.grid.len(), 1);
        assert_eq!(shell.primary_tab(), Some(Tab::Problems));
        render(&mut shell, Some(ButtonPressed(Left)), tab);
        render(&mut shell, Some(ButtonReleased(Left)), tab);
        render(&mut shell, Some(ButtonPressed(Left)), tab);
        assert!(shell.dock.drag.is_some());
        let target = Point::new(1100., 850.);
        render(&mut shell, Some(CursorMoved { position: target }), target);
        assert_eq!(shell.dock.drag.unwrap().2, Some(Place::Split));
        render(&mut shell, Some(ButtonReleased(Left)), target);
        assert_eq!(shell.dock.place(Tab::Logs), Place::Split);
        assert_eq!(shell.primary_tab(), Some(Tab::Security));
        render(&mut shell, None, target);
        let problems = Point::new(164., tab.y);
        render(&mut shell, Some(ButtonPressed(Left)), problems);
        render(&mut shell, Some(ButtonReleased(Left)), problems);
        assert_eq!(shell.primary_tab(), Some(Tab::Problems));
        render(&mut shell, Some(ButtonPressed(Left)), tab);
        assert_eq!(shell.dock.drag.unwrap().0, Tab::Security);
        let right = Point::new(1390., 350.);
        render(&mut shell, Some(CursorMoved { position: right }), right);
        render(&mut shell, Some(ButtonReleased(Left)), right);
        render(&mut shell, None, target);
        assert_eq!(shell.dock.place(Tab::Security), Place::Right);
        render(&mut shell, Some(ButtonPressed(mouse::Button::Right)), tab);
        assert_eq!(shell.dock.menu.unwrap().0, Tab::Problems);
        render(&mut shell, None, tab);
        assert_eq!(shell.primary_tab(), Some(Tab::Problems));
        assert_eq!(shell.dock.place(Tab::Logs), Place::Split);
    }
}
