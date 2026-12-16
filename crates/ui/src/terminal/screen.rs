use super::{Message, Tab};
use crate::{
    T, color,
    theme::{Rgba, contrast_ratio},
};
use dockyard_terminal::Color;
use iced::{
    Event, Font, Pixels, Point, Rectangle, Size, alignment,
    keyboard::{self, Key, Modifiers, key::Named},
    mouse,
    widget::canvas,
    window,
};

pub(crate) const ROW: f32 = T.sizes.log_row;
pub(crate) const CELL: f32 = T.fonts.code_size * 0.6;

pub(crate) fn is_paste_shortcut(key: Key<&str>, mods: Modifiers) -> bool {
    let is_v = matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("v"));
    if !is_v {
        return false;
    }
    if cfg!(target_os = "macos") && mods.logo() && !mods.control() && !mods.alt() {
        return true;
    }
    mods.control() && mods.shift() && !mods.alt() && !mods.logo()
}

pub(crate) fn format_paste(text: &str, bracketed: bool) -> Vec<u8> {
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    if !bracketed {
        return normalized.into_bytes();
    }
    let mut out = Vec::with_capacity(normalized.len() + 12);
    out.extend_from_slice(b"\x1b[200~");
    out.extend_from_slice(normalized.as_bytes());
    out.extend_from_slice(b"\x1b[201~");
    out
}

pub(crate) fn key_bytes(
    key: Key<&str>,
    text: Option<&str>,
    mods: Modifiers,
    app: bool,
) -> Option<Vec<u8>> {
    if mods.logo() {
        return None;
    }
    if mods.control() {
        if let Key::Character(c) = key
            && c.len() == 1
        {
            let b = c.as_bytes()[0].to_ascii_uppercase();
            if (b'@'..=b'_').contains(&b) {
                return Some(vec![b & 31]);
            }
        }
        if key == Key::Named(Named::Space) {
            return Some(vec![0]);
        }
    }
    let bytes = match key {
        Key::Named(Named::Enter) => "\r",
        Key::Named(Named::Tab) if mods.shift() => "\x1b[Z",
        Key::Named(Named::Tab) => "\t",
        Key::Named(Named::Escape) => "\x1b",
        Key::Named(Named::Backspace) => "\x7f",
        Key::Named(Named::ArrowUp) => {
            if app {
                "\x1bOA"
            } else {
                "\x1b[A"
            }
        }
        Key::Named(Named::ArrowDown) => {
            if app {
                "\x1bOB"
            } else {
                "\x1b[B"
            }
        }
        Key::Named(Named::ArrowRight) => {
            if app {
                "\x1bOC"
            } else {
                "\x1b[C"
            }
        }
        Key::Named(Named::ArrowLeft) => {
            if app {
                "\x1bOD"
            } else {
                "\x1b[D"
            }
        }
        Key::Named(Named::Home) => "\x1b[H",
        Key::Named(Named::End) => "\x1b[F",
        Key::Named(Named::Delete) => "\x1b[3~",
        Key::Named(Named::PageUp) => "\x1b[5~",
        Key::Named(Named::PageDown) => "\x1b[6~",
        _ => text.filter(|s| !s.is_empty())?,
    };
    Some(bytes.as_bytes().to_vec())
}

fn ansi(c: Color) -> Rgba {
    match c {
        Color::Foreground => T.text.editor,
        Color::Background => T.bg.editor,
        Color::Indexed(n @ 0..=15) => [
            T.bg.editor,
            T.text.error,
            T.syntax.string,
            T.status.warn,
            T.text.link,
            T.syntax.number,
            T.syntax.key,
            T.text.primary,
        ][n as usize % 8],
        Color::Indexed(n @ 16..=231) => {
            let v = n - 16;
            let scale = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
            Rgba {
                r: scale(v / 36),
                g: scale(v / 6 % 6),
                b: scale(v % 6),
                a: 255,
            }
        }
        Color::Indexed(n) => {
            let v = 8 + 10 * (n - 232);
            Rgba {
                r: v,
                g: v,
                b: v,
                a: 255,
            }
        }
        Color::Rgb(r, g, b) => Rgba { r, g, b, a: 255 },
    }
}

pub(crate) fn draw_frame(
    renderer: &iced::Renderer,
    bounds: Rectangle,
    cells: impl IntoIterator<Item = dockyard_terminal::Cell>,
    cursor: Option<(u16, u16)>,
    focused: bool,
) -> Vec<canvas::Geometry> {
    let mut frame = canvas::Frame::new(renderer, bounds.size());
    let pos = |col: u16, row: u16| Point::new(col as f32 * CELL, row as f32 * ROW);
    for cell in cells {
        let p = pos(cell.col, cell.row);
        let bg = ansi(cell.bg);
        if bg != T.bg.editor {
            frame.fill_rectangle(p, Size::new(CELL, ROW), color(bg));
        }
        if cell.ch == ' ' {
            continue;
        }
        let mut fg = ansi(cell.fg);
        if contrast_ratio(fg, bg) < 4.5 {
            fg = if contrast_ratio(T.text.on_accent, bg) >= 4.5 {
                T.text.on_accent
            } else {
                Rgba::rgb(0)
            };
        }
        frame.fill_text(canvas::Text {
            content: cell.ch.to_string(),
            position: Point::new(p.x, p.y + ROW / 2.),
            size: Pixels(T.fonts.code_size),
            font: Font::with_name(T.fonts.code_family),
            align_y: alignment::Vertical::Center,
            color: color(fg),
            ..Default::default()
        });
    }
    if focused && let Some((x, y)) = cursor {
        frame.fill_rectangle(
            pos(x, y),
            Size::new(T.sizes.unit / 2., ROW),
            color(T.border.accent),
        );
    }
    vec![frame.into_geometry()]
}

pub(super) struct Screen<'a>(pub(super) &'a Tab);
impl canvas::Program<Message> for Screen<'_> {
    type State = Option<super::Id>;
    fn update(
        &self,
        focus: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let tab = self.0;
        match event {
            Event::Window(window::Event::RedrawRequested(_))
                if tab.opening.is_none() && tab.ended.is_none() =>
            {
                let size = (
                    (bounds.width / CELL).floor().max(2.) as u16,
                    (bounds.height / ROW).floor().max(1.) as u16,
                );
                if size != tab.size {
                    return Some(canvas::Action::publish(Message::Resize(
                        tab.id, size.0, size.1,
                    )));
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(button)) => {
                *focus =
                    (*button == mouse::Button::Left && cursor.is_over(bounds)).then_some(tab.id);
                return Some(canvas::Action::request_redraw());
            }
            Event::Window(window::Event::Unfocused) => *focus = None,
            Event::Mouse(mouse::Event::WheelScrolled { delta }) if cursor.is_over(bounds) => {
                let amount = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => y * 3.,
                    mouse::ScrollDelta::Pixels { y, .. } => y / ROW,
                };
                return Some(
                    canvas::Action::publish(Message::Scroll(tab.id, amount.round() as i32))
                        .and_capture(),
                );
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                text,
                modifiers,
                ..
            }) if *focus == Some(tab.id) && tab.ended.is_none() && tab.opening.is_none() => {
                let bytes = key_bytes(
                    key.as_ref(),
                    text.as_deref(),
                    *modifiers,
                    tab.terminal.app_cursor(),
                )?;
                return Some(canvas::Action::publish(Message::Input(tab.id, bytes)).and_capture());
            }
            _ => {}
        }
        None
    }
    fn draw(
        &self,
        focus: &Self::State,
        renderer: &iced::Renderer,
        _: &iced::Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let tab = self.0;
        draw_frame(
            renderer,
            bounds,
            tab.terminal.cells(),
            tab.terminal.cursor(),
            *focus == Some(tab.id) && tab.ended.is_none(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encodes_control_text_and_application_keys() {
        assert_eq!(
            key_bytes(Key::Character("c"), Some("c"), Modifiers::CTRL, false),
            Some(vec![3])
        );
        assert_eq!(
            key_bytes(Key::Character("é"), Some("é"), Modifiers::empty(), false),
            Some("é".as_bytes().to_vec())
        );
        assert_eq!(
            key_bytes(Key::Named(Named::ArrowUp), None, Modifiers::empty(), true),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            key_bytes(Key::Character("v"), Some("v"), Modifiers::LOGO, false),
            None
        );
    }

    #[test]
    fn paste_shortcut_and_formatting() {
        assert!(is_paste_shortcut(
            Key::Character("v"),
            Modifiers::CTRL | Modifiers::SHIFT
        ));
        assert!(is_paste_shortcut(
            Key::Character("V"),
            Modifiers::CTRL | Modifiers::SHIFT
        ));
        assert!(!is_paste_shortcut(Key::Character("v"), Modifiers::CTRL));
        assert_eq!(
            is_paste_shortcut(Key::Character("v"), Modifiers::LOGO),
            cfg!(target_os = "macos")
        );
        assert_eq!(format_paste("a\r\nb\nc", false), b"a\rb\rc".to_vec());
        assert_eq!(
            format_paste("echo hi\n", true),
            b"\x1b[200~echo hi\r\x1b[201~".to_vec()
        );
    }
}
