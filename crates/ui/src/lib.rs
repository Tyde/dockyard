//! Native Dockyard window. iced stays behind this boundary.
mod assistant_markdown;
mod assistant_patch;
mod assistant_settings;
mod compose;
mod compose_output;
mod connections;
mod diagnostics;
mod divider;
mod editor;
mod files;
mod host_terminal;
mod icons;
mod image_actions;
mod inspector;
mod lifecycle;
mod logo;
mod logs;
mod menu;
mod prefs;
mod problems;
mod prune;
mod remote;
mod resource_forms;
mod resources;
mod search;
mod security;
mod settings_modal;
mod shell;
mod sparkline;
mod stacks;
mod switcher;
mod terminal;
pub mod theme;
mod tree;

use iced::widget::{Space, button, container, text, text_input, tooltip};
use iced::{Font, Length};
use theme::{Rgba, Theme};
const T: Theme = Theme::dark();
fn color(c: Rgba) -> iced::Color {
    let [r, g, b, a] = c.to_f32();
    iced::Color::from_rgba(r, g, b, a)
}
pub use connections::{ConnectionHost, SwitchedBackend};
pub use dockyard_editor::{Provider, local_image_context_for_container};
pub use security::{ScanTarget, SecurityHost};
pub use shell::{
    AppWorkspace, ComposeActions, DockerActions, LocalCompose, LocalFile, SaveFn, run, run_app,
    run_compose, run_demo, run_demo_with, run_docker, run_simulation, run_ssh,
};
pub use stacks::{CreateLocalStackRequest, OpenedLocalStack, SiblingFileCreated, StackHost};

/// Initial log tail for newly followed containers, mirrored from the shell's settings.
static LOG_TAIL: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(dockyard_core::DEFAULT_LOG_TAIL);

/// Initial number of log lines requested when a container's logs are followed. Reflects the
/// Settings dialog as soon as it is applied, so the backend task reads it per container.
pub fn log_tail() -> u32 {
    LOG_TAIL.load(std::sync::atomic::Ordering::Relaxed)
}

/// Replaces the value returned by [`log_tail`]. The shell calls this whenever settings apply.
pub fn set_log_tail(tail: u32) {
    LOG_TAIL.store(tail, std::sync::atomic::Ordering::Relaxed);
}

// UI actions share the upper end of the ID space. Log subscriptions count up from 1.
fn next_command_id() -> dockyard_core::CommandId {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(u64::MAX);
    dockyard_core::CommandId(NEXT.fetch_sub(1, Ordering::Relaxed))
}

pub(crate) fn font_ui_medium() -> Font {
    Font {
        weight: iced::font::Weight::Medium,
        ..Font::with_name(T.fonts.ui_family)
    }
}

pub(crate) fn font_ui_semibold() -> Font {
    Font {
        weight: iced::font::Weight::Semibold,
        ..Font::with_name(T.fonts.ui_family)
    }
}

pub(crate) fn font_code() -> Font {
    Font::with_name(T.fonts.code_family)
}

pub(crate) fn font_code_medium() -> Font {
    Font {
        weight: iced::font::Weight::Medium,
        ..Font::with_name(T.fonts.code_family)
    }
}

pub(crate) fn tooltip_box<'a, M: 'a>(label: impl Into<String>) -> iced::Element<'a, M> {
    let u = T.sizes.unit;
    container(
        text(label.into())
            .size(T.fonts.log_size)
            .color(color(T.text.primary)),
    )
    .padding([u * 1.5, u * 2.5])
    .style(move |_| container::Style {
        background: Some(color(T.bg.hover).into()),
        border: iced::Border {
            color: color(T.border.button),
            width: 1.0,
            radius: (u * 1.5).into(),
        },
        shadow: iced::Shadow {
            color: iced::Color::from_rgba(0., 0., 0., 0.35),
            offset: iced::Vector::new(0., 2.),
            blur_radius: 6.,
        },
        ..Default::default()
    })
    .into()
}

pub(crate) fn primary_button_style(_: &iced::Theme, status: button::Status) -> button::Style {
    let u = T.sizes.unit;
    button::Style {
        background: Some(
            color(match status {
                button::Status::Hovered | button::Status::Pressed => T.bg.accent_button_hover,
                button::Status::Disabled => T.bg.hover,
                button::Status::Active => T.bg.accent_button,
            })
            .into(),
        ),
        text_color: color(if status == button::Status::Disabled {
            T.text.muted
        } else {
            T.text.on_accent
        }),
        border: iced::border::rounded(u * 1.5),
        ..Default::default()
    }
}

pub(crate) fn secondary_button_style(_: &iced::Theme, status: button::Status) -> button::Style {
    let u = T.sizes.unit;
    button::Style {
        background: Some(
            color(match status {
                button::Status::Hovered => T.bg.hover,
                button::Status::Pressed => T.bg.active,
                button::Status::Active | button::Status::Disabled => T.bg.panel,
            })
            .into(),
        ),
        text_color: color(if status == button::Status::Disabled {
            T.text.muted
        } else {
            T.text.primary
        }),
        border: iced::Border {
            color: color(if status == button::Status::Disabled {
                T.border.divider
            } else {
                T.border.button
            }),
            width: 1.0,
            radius: (u * 1.5).into(),
        },
        ..Default::default()
    }
}

pub(crate) fn danger_button_style(_: &iced::Theme, status: button::Status) -> button::Style {
    let u = T.sizes.unit;
    button::Style {
        background: Some(
            color(match status {
                button::Status::Disabled => T.bg.hover,
                _ => T.bg.error,
            })
            .into(),
        ),
        text_color: color(match status {
            button::Status::Disabled => T.text.muted,
            button::Status::Hovered | button::Status::Pressed => T.text.primary,
            button::Status::Active => T.text.error,
        }),
        border: iced::Border {
            color: color(if status == button::Status::Disabled {
                T.border.divider
            } else {
                T.border.error_hint
            }),
            width: 1.0,
            radius: (u * 1.5).into(),
        },
        ..Default::default()
    }
}

pub(crate) fn link_button_style(
    tint: Rgba,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + Copy {
    move |_, status| button::Style {
        background: (status == button::Status::Hovered).then(|| color(T.bg.hover).into()),
        text_color: color(match status {
            button::Status::Disabled => T.text.muted,
            button::Status::Hovered | button::Status::Pressed => T.text.primary,
            button::Status::Active => tint,
        }),
        border: iced::border::rounded(T.sizes.unit),
        ..Default::default()
    }
}

pub(crate) fn ghost_button_style(
    active: bool,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + Copy {
    move |_, status| {
        let u = T.sizes.unit;
        button::Style {
            background: if active {
                Some(color(T.bg.active).into())
            } else {
                match status {
                    button::Status::Hovered => Some(color(T.bg.hover).into()),
                    button::Status::Pressed => Some(color(T.bg.active).into()),
                    button::Status::Active | button::Status::Disabled => None,
                }
            },
            text_color: color(if active {
                T.text.on_accent
            } else {
                match status {
                    button::Status::Disabled => T.text.muted,
                    button::Status::Hovered | button::Status::Pressed => T.text.primary,
                    button::Status::Active => T.text.secondary,
                }
            }),
            border: iced::border::rounded(u * 1.5),
            ..Default::default()
        }
    }
}

pub(crate) fn h_divider<'a, M: 'a>() -> iced::Element<'a, M> {
    container(Space::new())
        .width(Length::Fill)
        .height(1.0)
        .style(|_| container::Style::default().background(color(T.border.divider)))
        .into()
}

pub(crate) fn v_divider<'a, M: 'a>(height: f32) -> iced::Element<'a, M> {
    container(Space::new())
        .width(1.0)
        .height(height)
        .style(|_| container::Style::default().background(color(T.bg.active)))
        .into()
}

pub(crate) fn filter_style(_: &iced::Theme, status: text_input::Status) -> text_input::Style {
    text_input::Style {
        background: color(T.bg.editor).into(),
        border: iced::Border {
            color: color(if matches!(status, text_input::Status::Focused { .. }) {
                T.border.accent
            } else {
                T.border.button
            }),
            width: T.sizes.unit / 4.0,
            radius: T.sizes.unit.into(),
        },
        value: color(T.text.primary),
        placeholder: color(T.text.muted),
        icon: color(T.text.secondary),
        selection: color(T.bg.selection),
    }
}

/// Themed trigger for `pick_list`, shared by the Compose wizard and the resource modals.
pub(crate) fn pick_list_style(
    _: &iced::Theme,
    status: iced::widget::pick_list::Status,
) -> iced::widget::pick_list::Style {
    use iced::widget::pick_list;
    let open = matches!(
        status,
        pick_list::Status::Hovered | pick_list::Status::Opened { .. }
    );
    pick_list::Style {
        text_color: color(T.text.primary),
        placeholder_color: color(T.text.muted),
        handle_color: color(T.text.secondary),
        background: color(if open { T.bg.hover } else { T.bg.editor }).into(),
        border: iced::Border {
            color: color(if open {
                T.border.accent
            } else {
                T.border.button
            }),
            width: 1.0,
            radius: T.sizes.unit.into(),
        },
    }
}

/// Themed dropdown menu for `pick_list`, paired with [`pick_list_style`].
pub(crate) fn pick_list_menu_style(_: &iced::Theme) -> iced::overlay::menu::Style {
    iced::overlay::menu::Style {
        background: color(T.bg.panel).into(),
        border: iced::Border {
            color: color(T.border.button),
            width: 1.0,
            radius: (T.sizes.unit * 1.25).into(),
        },
        text_color: color(T.text.primary),
        selected_text_color: color(T.text.on_accent),
        selected_background: color(T.bg.selection).into(),
        shadow: iced::Shadow {
            color: iced::Color::from_rgba(0., 0., 0., 0.45),
            offset: iced::Vector::new(0., 6.),
            blur_radius: 16.,
        },
    }
}

pub(crate) fn checkbox_style(
    _: &iced::Theme,
    status: iced::widget::checkbox::Status,
) -> iced::widget::checkbox::Style {
    use iced::widget::checkbox::{Status, Style};
    match status {
        Status::Active { is_checked } | Status::Hovered { is_checked } => {
            let hovered = matches!(status, Status::Hovered { .. });
            Style {
                background: color(if is_checked {
                    if hovered {
                        T.bg.accent_button_hover
                    } else {
                        T.bg.accent_button
                    }
                } else {
                    T.bg.editor
                })
                .into(),
                icon_color: color(T.text.on_accent),
                border: iced::Border {
                    color: color(if is_checked {
                        if hovered {
                            T.bg.accent_button_hover
                        } else {
                            T.bg.accent_button
                        }
                    } else if hovered {
                        T.border.accent
                    } else {
                        T.border.button
                    }),
                    width: 1.0,
                    radius: T.sizes.unit.into(),
                },
                text_color: Some(color(T.text.primary)),
            }
        }
        Status::Disabled { is_checked } => Style {
            background: color(if is_checked { T.bg.active } else { T.bg.panel }).into(),
            icon_color: color(T.text.muted),
            border: iced::Border {
                color: color(T.border.divider),
                width: 1.0,
                radius: T.sizes.unit.into(),
            },
            text_color: Some(color(T.text.muted)),
        },
    }
}

fn clear_filter<'a, M: Clone + 'a>(message: M) -> iced::Element<'a, M> {
    tooltip(
        button(text("×").size(T.fonts.ui_size))
            .padding([0., T.sizes.unit * 1.5])
            .style(ghost_button_style(false))
            .on_press(message),
        tooltip_box("Clear filter"),
        tooltip::Position::Bottom,
    )
    .into()
}

pub(crate) fn click_anchor<'a, M: 'a>(
    content: impl Into<iced::Element<'a, M>>,
    on_press: impl Fn(iced::Rectangle) -> M + 'a,
) -> iced::Element<'a, M> {
    ClickAnchor {
        content: content.into(),
        on_press: Box::new(on_press),
    }
    .into()
}

struct ClickAnchor<'a, M> {
    content: iced::Element<'a, M>,
    on_press: Box<dyn Fn(iced::Rectangle) -> M + 'a>,
}

impl<M> iced::advanced::Widget<M, iced::Theme, iced::Renderer> for ClickAnchor<'_, M> {
    fn children(&self) -> Vec<iced::advanced::widget::Tree> {
        vec![iced::advanced::widget::Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut iced::advanced::widget::Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> iced::Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &iced::Renderer,
        limits: &iced::advanced::layout::Limits,
    ) -> iced::advanced::layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut iced::advanced::widget::Tree,
        event: &iced::Event,
        layout: iced::advanced::Layout<'_>,
        cursor: iced::mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn iced::advanced::Clipboard,
        shell: &mut iced::advanced::Shell<'_, M>,
        viewport: &iced::Rectangle,
    ) {
        if matches!(
            event,
            iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left))
        ) && cursor.is_over(layout.bounds())
        {
            shell.publish((self.on_press)(layout.bounds()));
        }
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'_>,
        cursor: iced::mouse::Cursor,
        viewport: &iced::Rectangle,
        renderer: &iced::Renderer,
    ) -> iced::mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &iced::advanced::widget::Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &iced::advanced::renderer::Style,
        layout: iced::advanced::Layout<'_>,
        cursor: iced::mouse::Cursor,
        viewport: &iced::Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut iced::advanced::widget::Tree,
        layout: iced::advanced::Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &iced::Rectangle,
        translation: iced::Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, M, iced::Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, M: 'a> From<ClickAnchor<'a, M>> for iced::Element<'a, M> {
    fn from(anchor: ClickAnchor<'a, M>) -> Self {
        iced::Element::new(anchor)
    }
}
