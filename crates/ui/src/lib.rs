//! Native Dockyard window. iced stays behind this boundary.
mod compose;
mod editor;
mod inspector;
mod lifecycle;
mod logs;
mod remote;
mod shell;
mod terminal;
pub mod theme;
mod tree;

use theme::{Rgba, Theme};
const T: Theme = Theme::dark();
fn color(c: Rgba) -> iced::Color {
    let [r, g, b, a] = c.to_f32();
    iced::Color::from_rgba(r, g, b, a)
}
pub use shell::{
    ComposeActions, DockerActions, run, run_compose, run_demo, run_demo_with, run_docker,
    run_simulation, run_ssh,
};

// UI actions share the upper end of the ID space. Log subscriptions count up from 1.
fn next_command_id() -> dockyard_core::CommandId {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(u64::MAX);
    dockyard_core::CommandId(NEXT.fetch_sub(1, Ordering::Relaxed))
}
