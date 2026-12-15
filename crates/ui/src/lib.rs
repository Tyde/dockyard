//! Native Dockyard window. iced stays behind this boundary.
mod compose;
mod diagnostics;
mod editor;
mod inspector;
mod lifecycle;
mod logs;
mod problems;
mod remote;
mod shell;
mod terminal;
pub mod theme;
mod tree;

use iced::widget::{button, container, text, text_input, tooltip};
use theme::{Rgba, Theme};
const T: Theme = Theme::dark();
fn color(c: Rgba) -> iced::Color {
    let [r, g, b, a] = c.to_f32();
    iced::Color::from_rgba(r, g, b, a)
}
pub use shell::{
    ComposeActions, DockerActions, LocalCompose, SaveFn, run, run_compose, run_demo, run_demo_with,
    run_docker, run_simulation, run_ssh,
};

// UI actions share the upper end of the ID space. Log subscriptions count up from 1.
fn next_command_id() -> dockyard_core::CommandId {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(u64::MAX);
    dockyard_core::CommandId(NEXT.fetch_sub(1, Ordering::Relaxed))
}

fn filter_style(_: &iced::Theme, status: text_input::Status) -> text_input::Style {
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
            .style(shell::tool_style(false))
            .on_press(message),
        container(text("Clear filter").size(T.fonts.log_size))
            .padding(T.sizes.unit * 2.)
            .style(|_| container::Style::default().background(color(T.bg.hover))),
        tooltip::Position::Bottom,
    )
    .into()
}
