//! Conversion of the framework-neutral `dockyard_ui` theme into GPUI colours, plus font loading.

use std::borrow::Cow;
use std::path::PathBuf;

use dockyard_ui::theme::{FONT_FILES, Rgba, Theme};
use gpui::{App, Hsla};

/// `dockyard_ui::Rgba` to GPUI `Hsla`.
pub fn c(rgba: Rgba) -> Hsla {
    let [r, g, b, a] = rgba.to_f32();
    gpui::Rgba { r, g, b, a }.into()
}

/// The shared dark theme.
pub fn theme() -> Theme {
    Theme::dark()
}

/// Reads `assets/fonts/<file>` for every entry of `FONT_FILES` and registers them with GPUI.
pub fn load_fonts(cx: &App) -> Result<(), String> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
    let mut fonts: Vec<Cow<'static, [u8]>> = Vec::new();
    for f in FONT_FILES {
        let bytes = std::fs::read(dir.join(f)).map_err(|e| format!("reading font {f}: {e}"))?;
        fonts.push(Cow::Owned(bytes));
    }
    cx.text_system()
        .add_fonts(fonts)
        .map_err(|e| format!("registering fonts: {e}"))?;
    Ok(())
}
