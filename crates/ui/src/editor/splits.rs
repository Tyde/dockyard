//! Shared tab gestures and recursive layout for local and SSH workspaces.
//! Only inactive panes need a stored file. The focused pane follows the host's
//! selection, including navigation from search, diagnostics and the tree.
use super::drop_zone;
use crate::{T, color, ghost_button_style};
use iced::{
    Element, Fill, Point, Rectangle, Size, keyboard, mouse,
    widget::{
        button, canvas, column, container, mouse_area,
        pane_grid::{self, Axis, Edge, Pane},
        stack, text,
    },
};
use std::cell::Cell;

const GAP: f32 = 5.;
const MIN: f32 = 64.;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Event<K> {
    Press(Pane, K),
    Menu(Pane, K),
    Focus(Pane),
    Resize(pane_grid::ResizeEvent),
    Split(Pane, K, Edge),
    Close(Pane),
    Click,
    Cancel,
}

pub(crate) struct Grid<K> {
    state: pane_grid::State<Option<K>>,
    pub(crate) focus: Pane,
    drag: Option<(Pane, K)>,
    menu: Option<(Pane, K)>,
    press: Cell<Point>,
}

impl<K> Default for Grid<K> {
    fn default() -> Self {
        let (state, focus) = pane_grid::State::new(None);
        Self {
            state,
            focus,
            drag: None,
            menu: None,
            press: Cell::new(Point::ORIGIN),
        }
    }
}

impl Grid<usize> {
    pub(super) fn remove_tab(&mut self, index: usize) {
        self.forget(|file| file == index);
        for file in self.state.panes.values_mut().flatten() {
            if *file > index {
                *file -= 1;
            }
        }
    }
}

impl<K: Copy + Eq> Grid<K> {
    pub(crate) fn file(&self, pane: Pane, current: K) -> K {
        if pane == self.focus {
            current
        } else {
            self.state.get(pane).copied().flatten().unwrap_or(current)
        }
    }

    pub(crate) fn multiple(&self) -> bool {
        self.state.len() > 1
    }

    /// Keep a file's tab next to its visible document. Files not on screen
    /// remain available in each pane, including after closing a split.
    pub(crate) fn show_tab(&self, key: K, selected: K, current: K) -> bool {
        key == selected
            || (key != current && !self.state.panes.values().any(|file| *file == Some(key)))
    }

    pub(crate) fn alternate(
        &self,
        current: K,
        key: K,
        files: impl Iterator<Item = K>,
    ) -> Option<K> {
        files
            .filter(|&file| file != key)
            .min_by_key(|&file| !self.show_tab(file, key, current))
    }

    pub(crate) fn forget(&mut self, matches: impl Fn(K) -> bool) {
        let remove: Vec<_> = self
            .state
            .iter()
            .filter_map(|(&p, key)| key.filter(|k| matches(*k)).map(|_| p))
            .collect();
        for p in remove {
            self.state.close(p);
        }
        self.drag = None;
        self.menu = None;
    }

    // The host selects the returned file and remains responsible for its buffer.
    pub(crate) fn update(
        &mut self,
        event: Event<K>,
        current: K,
        alternate: Option<K>,
    ) -> Option<K> {
        let mut next = None;
        match event {
            Event::Press(p, key) => self.drag = Some((p, key)),
            Event::Menu(p, key) => {
                self.drag = None;
                self.menu = Some((p, key));
            }
            Event::Resize(e) => self.state.resize(e.split, e.ratio),
            Event::Focus(p) if p != self.focus => next = Some((p, self.file(p, current))),
            Event::Focus(_) => {}
            Event::Click => {
                next = self.drag.take();
            }
            Event::Cancel => {
                self.drag = None;
                self.menu = None;
            }
            Event::Close(p) => {
                self.menu = None;
                let (_, sibling) = self.state.close(p)?;
                if self.focus == p {
                    next = Some((sibling, self.file(sibling, current)));
                }
            }
            Event::Split(p, key, edge) => {
                self.menu = None;
                self.drag = None;
                let axis = match edge {
                    Edge::Left | Edge::Right => Axis::Vertical,
                    _ => Axis::Horizontal,
                };
                let (new, _) = self.state.split(axis, p, Some(key))?;
                if matches!(edge, Edge::Left | Edge::Top) {
                    self.state.swap(p, new);
                }
                // Splitting the selected tab should immediately show two different files.
                if self.file(p, current) == key
                    && let Some(other) = alternate
                {
                    *self.state.get_mut(p)? = Some(other);
                }
                next = Some((new, key));
            }
        }
        let (pane, file) = next?;
        if let Some(old) = self.state.get_mut(self.focus)
            && old.is_none()
        {
            *old = Some(current);
        }
        *self.state.get_mut(pane)? = None;
        self.focus = pane;
        Some(file)
    }

    pub(crate) fn view<'a, M: Clone + 'a>(
        &'a self,
        current: K,
        wrap: fn(Event<K>) -> M,
        render: impl Fn(Pane, K, bool) -> Element<'a, M>,
    ) -> Element<'a, M>
    where
        K: 'a,
    {
        let panes = pane_grid::PaneGrid::new(&self.state, |pane, _, _| {
            let body = render(pane, self.file(pane, current), pane == self.focus);
            pane_grid::Content::new(container(body).width(Fill).height(Fill).clip(true))
        })
        .spacing(GAP)
        .min_size(MIN)
        .on_resize(2., move |e| wrap(Event::Resize(e)))
        .on_click(move |p| wrap(Event::Focus(p)));
        let gestures = canvas(Tracker(self)).width(Fill).height(Fill);
        let mut layers = stack![panes, Element::from(gestures).map(wrap)]
            .width(iced::Length::FillPortion(2))
            .height(Fill)
            .clip(true);
        if let Some((pane, key)) = self.menu {
            let at = self.press.get();
            let multiple = self.multiple();
            layers = layers.push(iced::widget::responsive(move |size| {
                let item = |label: &'static str, event| {
                    button(text(label).size(T.fonts.ui_size))
                        .width(Fill)
                        .padding([6, 10])
                        .style(ghost_button_style(false))
                        .on_press(wrap(event))
                };
                let menu = column![
                    item("Split Right", Event::Split(pane, key, Edge::Right)),
                    item("Split Down", Event::Split(pane, key, Edge::Bottom)),
                    multiple.then(|| item("Close Split", Event::Close(pane))),
                ]
                .padding(4)
                .width(156);
                let card = container(menu).style(|_| container::Style {
                    background: Some(color(T.bg.panel).into()),
                    border: iced::border::rounded(6)
                        .width(1)
                        .color(color(T.border.button)),
                    ..Default::default()
                });
                mouse_area(
                    container(card).width(Fill).height(Fill).padding(
                        iced::Padding::ZERO
                            .left(at.x.min((size.width - 160.).max(0.)))
                            .top(at.y.min((size.height - 108.).max(0.))),
                    ),
                )
                .on_press(wrap(Event::Cancel))
                .on_right_press(wrap(Event::Cancel))
                .into()
            }));
        }
        layers.into()
    }
}

// Observe the whole grid so a drag keeps working outside its source tab and pane.
struct Tracker<'a, K>(&'a Grid<K>);
impl<K: Copy> Tracker<'_, K> {
    fn hit(&self, size: Size, point: Point) -> Option<(Pane, Edge, Rectangle)> {
        let (source, _) = self.0.drag?;
        if point.distance(self.0.press.get()) < 5. {
            return None;
        }
        self.0
            .state
            .layout()
            .pane_regions(GAP, MIN, size)
            .into_iter()
            .find_map(|(pane, rect)| {
                if source == pane && point.y < rect.y + T.sizes.panel_header {
                    return None;
                }
                let edge = drop_zone::target(rect, point)?;
                Some((pane, edge, drop_zone::preview(rect, edge)))
            })
    }
}
impl<K: Copy> canvas::Program<Event<K>> for Tracker<'_, K> {
    type State = ();
    fn update(
        &self,
        _: &mut (),
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Event<K>>> {
        use canvas::{Action, Event as Input};
        let grid = self.0;
        match event {
            Input::Mouse(mouse::Event::ButtonPressed(_))
                if grid.menu.is_some() && !cursor.is_over(bounds) =>
            {
                Some(Action::publish(Event::Cancel))
            }
            Input::Mouse(mouse::Event::ButtonPressed(_)) if grid.menu.is_none() => {
                grid.press.set(cursor.position_in(bounds)?);
                grid.drag.map(|_| Action::publish(Event::Cancel))
            }
            Input::Mouse(mouse::Event::CursorMoved { .. }) if grid.drag.is_some() => {
                Some(Action::request_redraw().and_capture())
            }
            Input::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let (_, key) = grid.drag?;
                let outcome = match cursor.position_in(bounds) {
                    None => Event::Cancel,
                    Some(pt) => self
                        .hit(bounds.size(), pt)
                        .map_or(Event::Click, |(p, edge, _)| Event::Split(p, key, edge)),
                };
                Some(Action::publish(outcome).and_capture())
            }
            Input::Window(iced::window::Event::Unfocused)
            | Input::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(keyboard::key::Named::Escape),
                ..
            }) if grid.menu.is_some() || grid.drag.is_some() => {
                Some(Action::publish(Event::Cancel).and_capture())
            }
            _ => None,
        }
    }
    fn mouse_interaction(&self, _: &(), _: Rectangle, _: mouse::Cursor) -> mouse::Interaction {
        if self.0.drag.is_some() {
            mouse::Interaction::Grabbing
        } else {
            mouse::Interaction::None
        }
    }
    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &iced::Theme,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let Some((_, _, rect)) = cursor
            .position_in(bounds)
            .and_then(|pt| self.hit(bounds.size(), pt))
        else {
            return vec![];
        };
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let mut tint = color(T.border.accent);
        tint.a = 0.26;
        frame.fill_rectangle(rect.position(), rect.size(), tint);
        vec![frame.into_geometry()]
    }
}

pub(crate) fn tab<'a, K: Copy + 'a, M: Clone + 'a>(
    content: impl Into<Element<'a, M>>,
    pane: Pane,
    key: K,
    wrap: fn(Event<K>) -> M,
) -> Element<'a, M> {
    mouse_area(content)
        .on_press(wrap(Event::Press(pane, key)))
        .on_right_press(wrap(Event::Menu(pane, key)))
        .interaction(mouse::Interaction::Pointer)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{Editor, Message};
    use dockyard_core::{BackendId, Store};
    use iced::advanced::{Layout, Shell, clipboard, layout, renderer::Headless, widget::Tree};
    use iced::widget::text_editor::{Action, Edit};

    #[test]
    fn closing_a_tab_renumbers_files_in_other_panes() {
        let mut grid = Grid::<usize>::default();
        let left = grid.focus;
        grid.update(Event::Split(left, 1, Edge::Right), 2, None);
        grid.remove_tab(1);
        assert_eq!(grid.file(left, 0), 1);
        grid.remove_tab(1);
        assert!(!grid.multiple());
    }

    #[tokio::test]
    async fn tab_drag_then_context_menu_creates_nested_panes_and_preserves_edits() {
        let renderer =
            iced::Renderer::new(iced::Font::DEFAULT, iced::Pixels(14.), Some("tiny-skia"))
                .await
                .unwrap();
        let mut tree = Tree::empty();
        let size = Size::new(960., 600.);
        let store = Store::new(Default::default());
        let backend = BackendId("demo".into());
        let mut editor = Editor::examples(vec![]);
        let initial = editor.splits.focus;
        let mut mouse = |editor: &mut Editor, event: mouse::Event, x: f32, y: f32| {
            let mut messages = vec![];
            {
                let mut view = editor.view();
                tree.diff(view.as_widget());
                let widget = view.as_widget_mut();
                let node =
                    widget.layout(&mut tree, &renderer, &layout::Limits::new(Size::ZERO, size));
                widget.update(
                    &mut tree,
                    &iced::Event::Mouse(event),
                    Layout::new(&node),
                    mouse::Cursor::Available(Point::new(x, y)),
                    &renderer,
                    &mut clipboard::Null,
                    &mut Shell::new(&mut messages),
                    &Rectangle::new(Point::ORIGIN, size),
                );
            }
            for message in messages {
                let _ = editor.update(message, &store, &backend);
            }
        };
        use mouse::{
            Button::{Left, Right},
            Event::{ButtonPressed, ButtonReleased, CursorMoved},
        };
        mouse(&mut editor, ButtonPressed(Left), 25., 16.);
        assert!(editor.splits.drag.is_some());
        mouse(
            &mut editor,
            CursorMoved {
                position: Point::new(760., 300.),
            },
            760.,
            300.,
        );
        mouse(&mut editor, ButtonReleased(Left), 760., 300.);
        let right = editor.splits.focus;
        assert_ne!(right, initial);
        assert_eq!(editor.splits.file(initial, editor.active), 1);
        assert_eq!(editor.active, 0);
        assert!(!editor.splits.show_tab(1, 0, 0));
        assert!(editor.splits.show_tab(1, 1, 0));
        mouse(&mut editor, ButtonPressed(Right), 505., 16.);
        mouse(&mut editor, ButtonReleased(Right), 505., 16.);
        assert!(editor.splits.menu.is_some());
        mouse(&mut editor, ButtonPressed(Left), 540., 65.);
        mouse(&mut editor, ButtonReleased(Left), 540., 65.);
        assert_eq!(editor.splits.state.len(), 3);
        let regions = editor.splits.state.layout().pane_regions(GAP, MIN, size);
        assert!(regions[&editor.splits.focus].y > regions[&right].y);
        mouse(&mut editor, ButtonPressed(Left), 480., 200.);
        mouse(
            &mut editor,
            CursorMoved {
                position: Point::new(380., 200.),
            },
            380.,
            200.,
        );
        mouse(&mut editor, ButtonReleased(Left), 380., 200.);
        let resized = editor.splits.state.layout().pane_regions(GAP, MIN, size);
        assert!(resized[&initial].width < regions[&initial].width);
        mouse(&mut editor, ButtonPressed(Left), 120., 110.);
        mouse(&mut editor, ButtonReleased(Left), 120., 110.);
        assert_eq!(editor.splits.focus, initial);
        let _ = editor.update(
            Message::InPane(
                initial,
                Box::new(Message::Action(Action::Edit(Edit::Insert('x')))),
            ),
            &store,
            &backend,
        );
        assert_eq!(editor.active, 1);
        assert!(editor.tab_dirty(1));
        assert!(!editor.tab_dirty(0));
        let _ = editor.update(Message::Layout(Event::Close(initial)), &store, &backend);
        assert_eq!(editor.splits.state.len(), 2);
        assert!(editor.tab_dirty(1));
    }
}
