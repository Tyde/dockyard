//! Context menu for Services tree rows.

use crate::{T, color, font_ui_semibold, h_divider, lifecycle, resources};
use dockyard_core::ResourceId;
use iced::widget::{Space, button, column, container, mouse_area, row, text};
use iced::{Alignment, Element, Fill, Padding, Point, Size};

const U: f32 = T.sizes.unit;
const MENU_WIDTH: f32 = 224.0;
const EDGE_MARGIN: f32 = 8.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ContextAction {
    ExecShell(ResourceId, u64),
    ContainerAction(lifecycle::Request),
    /// Confirmation for removing an image or untagging one of its references.
    ResourceAction(resources::Request),
    RunImage(ResourceId),
    EditContainer(ResourceId),
    PullLatest(ResourceId),
    ShowLogs(ResourceId),
    Investigate(ResourceId),
    ScanSecurity(ResourceId),
    ShowDefinition(ResourceId),
    ShowDiff(ResourceId),
    RecreateService(String),
    ComposeUp,
    ComposePull,
    ComposeStart,
    ComposeStop,
    ComposeRestart,
    ComposeDown,
    RemoveStack,
    ReloadYaml,
    ToggleExpand(ResourceId),
    Inspect(ResourceId),
    Copy(String, String),
    /// Opens the connect dialog for a container, choosing a network.
    ConnectNetwork(ResourceId),
    /// Asks to disconnect a container (second id) from a network (first id).
    DisconnectNetwork(ResourceId, ResourceId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    Action {
        label: String,
        hint: Option<String>,
        danger: bool,
        enabled: bool,
        action: ContextAction,
    },
    Separator,
}

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Pick(usize),
    Close,
    Noop,
}

struct State {
    target: ResourceId,
    title: String,
    position: Point,
    entries: Vec<Entry>,
    selected: Option<usize>,
}

#[derive(Default)]
pub(crate) struct Menu {
    open: Option<State>,
}

impl Menu {
    pub(crate) fn open(
        &mut self,
        target: ResourceId,
        title: String,
        position: Point,
        entries: Vec<Entry>,
    ) {
        if entries.is_empty() {
            self.open = None;
            return;
        }
        let selected = entries
            .iter()
            .position(|e| matches!(e, Entry::Action { enabled: true, .. }));
        self.open = Some(State {
            target,
            title,
            position,
            entries,
            selected,
        });
    }

    pub(crate) fn close(&mut self) {
        self.open = None;
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub(crate) fn target(&self) -> Option<&ResourceId> {
        self.open.as_ref().map(|s| &s.target)
    }

    pub(crate) fn move_by(&mut self, delta: isize) {
        let Some(state) = &mut self.open else {
            return;
        };
        let enabled: Vec<usize> = state
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| matches!(e, Entry::Action { enabled: true, .. }).then_some(i))
            .collect();
        if enabled.is_empty() {
            state.selected = None;
            return;
        }
        let current = state
            .selected
            .and_then(|sel| enabled.iter().position(|&i| i == sel));
        let next = match current {
            Some(pos) => (pos as isize + delta).rem_euclid(enabled.len() as isize) as usize,
            None if delta < 0 => enabled.len() - 1,
            None => 0,
        };
        state.selected = Some(enabled[next]);
    }

    pub(crate) fn accept(&mut self) -> Option<ContextAction> {
        let index = self.open.as_ref()?.selected?;
        self.accept_at(index)
    }

    pub(crate) fn accept_at(&mut self, index: usize) -> Option<ContextAction> {
        let state = self.open.as_ref()?;
        let action = match state.entries.get(index) {
            Some(Entry::Action {
                enabled: true,
                action,
                ..
            }) => Some(action.clone()),
            _ => None,
        };
        if action.is_some() {
            self.open = None;
        }
        action
    }

    pub(crate) fn view(&self, window: Size) -> Option<Element<'_, Message>> {
        let state = self.open.as_ref()?;
        let mut list = column![
            container(
                text(&state.title)
                    .size(T.fonts.log_size)
                    .font(font_ui_semibold())
                    .color(color(T.text.secondary))
                    .wrapping(text::Wrapping::None),
            )
            .padding([U * 1.5, U * 2.5])
            .width(Fill),
            h_divider(),
        ]
        .spacing(U * 0.5)
        .padding([U, 0.0]);

        for (index, entry) in state.entries.iter().enumerate() {
            match entry {
                Entry::Separator => {
                    list = list.push(container(h_divider()).padding([U * 0.5, 0.0]));
                }
                Entry::Action {
                    label,
                    hint,
                    danger,
                    enabled,
                    ..
                } => {
                    let selected = state.selected == Some(index);
                    let enabled = *enabled;
                    let danger = *danger;
                    let text_tint = if !enabled {
                        T.text.muted
                    } else if danger {
                        T.text.error
                    } else if selected {
                        T.text.on_accent
                    } else {
                        T.text.primary
                    };
                    let mut row_items = row![
                        text(label)
                            .size(T.fonts.log_size)
                            .color(color(text_tint))
                            .wrapping(text::Wrapping::None),
                        Space::new().width(Fill),
                    ]
                    .spacing(U * 2.)
                    .align_y(Alignment::Center);
                    if let Some(hint) = hint {
                        row_items = row_items.push(
                            text(hint)
                                .size(11.0)
                                .color(color(T.text.muted))
                                .wrapping(text::Wrapping::None),
                        );
                    }
                    let btn = button(row_items)
                        .width(Fill)
                        .padding([U * 1.25, U * 2.5])
                        .style(move |_, status| button::Style {
                            background: Some(
                                color(if selected && enabled {
                                    T.bg.selection
                                } else if enabled && status == button::Status::Hovered {
                                    T.bg.hover
                                } else {
                                    T.bg.panel
                                })
                                .into(),
                            ),
                            text_color: color(text_tint),
                            border: iced::border::rounded(U),
                            ..Default::default()
                        })
                        .on_press_maybe(enabled.then_some(Message::Pick(index)));
                    list = list.push(container(btn).padding([0.0, U]));
                }
            }
        }

        let card = mouse_area(
            container(list)
                .width(MENU_WIDTH)
                .style(|_| container::Style {
                    background: Some(color(T.bg.panel).into()),
                    border: iced::Border {
                        color: color(T.border.button),
                        width: 1.0,
                        radius: (U * 1.5).into(),
                    },
                    shadow: iced::Shadow {
                        color: iced::Color::from_rgba(0., 0., 0., 0.45),
                        offset: iced::Vector::new(0., 6.),
                        blur_radius: 18.,
                    },
                    ..Default::default()
                }),
        )
        .on_press(Message::Noop)
        .on_right_press(Message::Noop);

        let est_height = estimated_height(&state.entries);
        let (x, y) = clamp_position(state.position, window, MENU_WIDTH, est_height);

        Some(
            mouse_area(
                container(card)
                    .padding(Padding {
                        top: y,
                        right: 0.0,
                        bottom: 0.0,
                        left: x,
                    })
                    .width(Fill)
                    .height(Fill),
            )
            .on_press(Message::Close)
            .on_right_press(Message::Close)
            .into(),
        )
    }
}

fn estimated_height(entries: &[Entry]) -> f32 {
    let header = 32.0;
    let body: f32 = entries
        .iter()
        .map(|e| match e {
            Entry::Separator => 7.0,
            Entry::Action { .. } => 28.0,
        })
        .sum();
    header + body + U * 3.0
}

fn clamp_position(pos: Point, window: Size, width: f32, height: f32) -> (f32, f32) {
    let max_x = (window.width - width - EDGE_MARGIN).max(EDGE_MARGIN);
    let max_y = (window.height - height - EDGE_MARGIN).max(EDGE_MARGIN);
    (
        pos.x.clamp(EDGE_MARGIN, max_x),
        pos.y.clamp(EDGE_MARGIN, max_y),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{BackendId, ResourceKind};

    fn target() -> ResourceId {
        ResourceId::new(
            &BackendId("docker:test".into()),
            ResourceKind::Container,
            "api",
        )
    }

    #[test]
    fn keyboard_navigation_skips_separators_and_disabled_items() {
        let id = target();
        let mut menu = Menu::default();
        menu.open(
            id.clone(),
            "api".into(),
            Point::new(100.0, 100.0),
            vec![
                Entry::Action {
                    label: "Disabled".into(),
                    hint: None,
                    danger: false,
                    enabled: false,
                    action: ContextAction::ShowLogs(id.clone()),
                },
                Entry::Separator,
                Entry::Action {
                    label: "First".into(),
                    hint: None,
                    danger: false,
                    enabled: true,
                    action: ContextAction::ShowLogs(id.clone()),
                },
                Entry::Action {
                    label: "Second".into(),
                    hint: None,
                    danger: true,
                    enabled: true,
                    action: ContextAction::Inspect(id.clone()),
                },
            ],
        );
        assert!(menu.is_open());
        assert_eq!(menu.open.as_ref().unwrap().selected, Some(2));
        menu.move_by(-1);
        assert_eq!(menu.open.as_ref().unwrap().selected, Some(3));
        menu.move_by(1);
        assert_eq!(menu.open.as_ref().unwrap().selected, Some(2));

        assert_eq!(menu.accept_at(0), None);
        assert!(menu.is_open());
        assert_eq!(menu.accept(), Some(ContextAction::ShowLogs(id)));
        assert!(!menu.is_open());
    }

    #[test]
    fn clamp_position_keeps_menu_inside_window_bounds() {
        let (x, y) = clamp_position(
            Point::new(1400.0, 880.0),
            Size::new(1440.0, 900.0),
            224.0,
            180.0,
        );
        assert!(x <= 1440.0 - 224.0 - EDGE_MARGIN + 0.01);
        assert!(y <= 900.0 - 180.0 - EDGE_MARGIN + 0.01);
        let (x0, y0) = clamp_position(
            Point::new(-20.0, -5.0),
            Size::new(1440.0, 900.0),
            224.0,
            180.0,
        );
        assert_eq!((x0, y0), (EDGE_MARGIN, EDGE_MARGIN));
    }
}
