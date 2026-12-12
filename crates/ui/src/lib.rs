//! Native Dockyard window. iced stays behind this boundary.
mod compose;
mod editor;
mod inspector;
mod logs;
mod shell;
pub mod theme;
mod tree;

use theme::{Rgba, Theme};
const T: Theme = Theme::dark();
fn color(c: Rgba) -> iced::Color {
    let [r, g, b, a] = c.to_f32();
    iced::Color::from_rgba(r, g, b, a)
}
pub use shell::{ComposeActions, run, run_compose, run_demo, run_demo_with, run_simulation};
