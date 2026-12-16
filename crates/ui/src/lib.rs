//! Native Dockyard window. iced stays behind this boundary.
mod compose;
mod compose_output;
mod diagnostics;
mod editor;
mod files;
mod inspector;
mod lifecycle;
mod logs;
mod menu;
mod problems;
mod remote;
mod search;
mod shell;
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
pub use shell::{
    ComposeActions, DockerActions, LocalCompose, LocalFile, SaveFn, run, run_compose, run_demo,
    run_demo_with, run_docker, run_simulation, run_ssh,
};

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
