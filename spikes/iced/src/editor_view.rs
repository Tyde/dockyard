//! Screen 3 (view): custom widget. Only visible lines are shaped and painted.

use dockyard_core::HealthClass;
use dockyard_ui::theme::Theme;
use iced::advanced::text::{Paragraph, Shaping, Text};
use iced::advanced::widget::Tree;
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, renderer};
use iced::keyboard::{self, Key, key::Named};
use iced::{Element, Event, Length, Pixels, Rectangle, Size};

use crate::Msg;
use crate::editor::{C_COMMENT, C_KEY, C_NUMBER, C_STRING, Dir, Editor, LINE_H};
use crate::ui::{self, INTER, LEFT, MONO, color};

pub const GUTTER: f32 = 64.0;
const PAD: f32 = 10.0;

#[derive(Debug, Clone)]
pub enum EditorMsg {
    Text(String),
    Enter,
    Backspace,
    Delete,
    Tab,
    Move(Dir, bool),
    Click {
        line: usize,
        col: usize,
        shift: bool,
    },
    Drag {
        line: usize,
        col: usize,
    },
    Release,
    Scroll(f32),
}

pub struct EditorView<'a> {
    pub editor: &'a Editor,
    pub theme: Theme,
}

impl EditorView<'_> {
    fn cw(&self) -> f32 {
        self.theme.fonts.code_size * 0.6
    }

    fn hit(&self, p: iced::Point) -> (usize, usize) {
        let line = ((p.y + self.editor.scroll) / LINE_H).max(0.0) as usize;
        let col = ((p.x - GUTTER - PAD) / self.cw() + 0.5).max(0.0) as usize;
        (line.min(self.editor.line_count() - 1), col)
    }
}

fn pill_width(_renderer: &iced::Renderer, s: &str, size: f32) -> f32 {
    let p = <iced::Renderer as iced::advanced::text::Renderer>::Paragraph::with_text(Text {
        content: s,
        bounds: Size::new(f32::INFINITY, LINE_H),
        size: Pixels(size),
        line_height: iced::advanced::text::LineHeight::Absolute(Pixels(LINE_H)),
        font: INTER,
        align_x: iced::advanced::text::Alignment::Left,
        align_y: iced::alignment::Vertical::Center,
        shaping: Shaping::Basic,
        wrapping: iced::advanced::text::Wrapping::None,
    });
    p.min_bounds().width
}

impl Widget<Msg, iced::Theme, iced::Renderer> for EditorView<'_> {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let size = limits.max();
        self.editor.viewport.set(size);
        layout::Node::new(size)
    }

    fn update(
        &mut self,
        _tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Msg>,
        _viewport: &Rectangle,
    ) {
        let b = layout.bounds();
        let publish = |shell: &mut Shell<'_, Msg>, m: EditorMsg| {
            shell.publish(Msg::Editor(m));
            shell.capture_event();
        };
        if let Some(d) = ui::wheel_px(event, LINE_H)
            && cursor.is_over(b)
        {
            publish(shell, EditorMsg::Scroll(d));
            return;
        }
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(p) = cursor.position_in(b) {
                    let (line, col) = self.hit(p);
                    let shift = false;
                    publish(shell, EditorMsg::Click { line, col, shift });
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) if self.editor.dragging => {
                if let Some(p) = cursor.position_in(b) {
                    let (line, col) = self.hit(p);
                    publish(shell, EditorMsg::Drag { line, col });
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                if self.editor.dragging =>
            {
                publish(shell, EditorMsg::Release);
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                modifiers,
                text,
                ..
            }) => {
                let shift = modifiers.shift();
                let m = match key {
                    Key::Named(Named::ArrowLeft) => Some(EditorMsg::Move(Dir::Left, shift)),
                    Key::Named(Named::ArrowRight) => Some(EditorMsg::Move(Dir::Right, shift)),
                    Key::Named(Named::ArrowUp) => Some(EditorMsg::Move(Dir::Up, shift)),
                    Key::Named(Named::ArrowDown) => Some(EditorMsg::Move(Dir::Down, shift)),
                    Key::Named(Named::Home) => Some(EditorMsg::Move(Dir::Home, shift)),
                    Key::Named(Named::End) => Some(EditorMsg::Move(Dir::End, shift)),
                    Key::Named(Named::PageUp) => Some(EditorMsg::Move(Dir::PageUp, shift)),
                    Key::Named(Named::PageDown) => Some(EditorMsg::Move(Dir::PageDown, shift)),
                    Key::Named(Named::Backspace) => Some(EditorMsg::Backspace),
                    Key::Named(Named::Delete) => Some(EditorMsg::Delete),
                    Key::Named(Named::Enter) => Some(EditorMsg::Enter),
                    Key::Named(Named::Tab) => Some(EditorMsg::Tab),
                    _ => match text {
                        Some(t)
                            if !modifiers.command()
                                && !modifiers.control()
                                && !t.chars().any(char::is_control) =>
                        {
                            Some(EditorMsg::Text(t.to_string()))
                        }
                        _ => None,
                    },
                };
                if let Some(m) = m {
                    publish(shell, m);
                }
            }
            _ => {}
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        let t = &self.theme;
        let ed = self.editor;
        let b = layout.bounds();
        let cw = self.cw();
        let size = t.fonts.code_size;
        let first = (ed.scroll / LINE_H).floor() as usize;
        let last = (((ed.scroll + b.height) / LINE_H).ceil() as usize)
            .min(ed.line_count().saturating_sub(1));
        let (cur_line, cur_col) = ed.pos(ed.cursor);
        let hl = ed.highlight(first, last);
        let sel = ed.selection();
        let x0 = b.x + GUTTER + PAD;
        // widths of the inline hint pills, computed before the layer closure (needs &Renderer)
        let pill_texts: Vec<(usize, String, f32)> = ed
            .hints
            .iter()
            .filter(|h| h.line >= first && h.line <= last)
            .map(|h| {
                (
                    h.line,
                    h.status_text.clone(),
                    pill_width(renderer, &h.status_text, 11.0),
                )
            })
            .collect();
        let ul = &ed.underline;
        let ul_visible = ul.line >= first && ul.line <= last;
        let ul_w = if ul_visible {
            pill_width(renderer, &ul.message, 11.0)
        } else {
            0.0
        };

        renderer.with_layer(b, |r| {
            ui::rect(r, b.x, b.y, b.width, b.height, color(t.bg.editor));
            for line in first..=last {
                let y = b.y + line as f32 * LINE_H - ed.scroll;
                if line == cur_line {
                    ui::rect(r, b.x, y, b.width, LINE_H, color(t.bg.current_line));
                }
                // selection
                if let Some((a, e)) = sel {
                    let ls = ed.rope.line_to_char(line);
                    let len = ed.line_len(line);
                    let (s0, s1) = (a.max(ls), e.min(ls + len + 1));
                    if s0 < s1 {
                        let c0 = s0 - ls;
                        let c1 = (s1 - ls).min(len + 1);
                        ui::rect(
                            r,
                            x0 + c0 as f32 * cw,
                            y,
                            (c1 - c0) as f32 * cw,
                            LINE_H,
                            color(t.bg.selection),
                        );
                    }
                }
                // gutter
                let num_c = if line == cur_line {
                    t.text.secondary
                } else {
                    t.text.line_number
                };
                ui::text_at(
                    r,
                    (line + 1).to_string(),
                    b.x + 22.0,
                    y,
                    GUTTER - 22.0 - 8.0,
                    LINE_H,
                    size,
                    MONO,
                    color(num_c),
                    ui::RIGHT,
                    Shaping::Basic,
                    b,
                );
                if ed.run_lines.binary_search(&line).is_ok() {
                    ui::text_at(
                        r,
                        "\u{25B6}".into(),
                        b.x + 6.0,
                        y,
                        14.0,
                        LINE_H,
                        9.0,
                        INTER,
                        color(t.status.ok),
                        LEFT,
                        Shaping::Advanced,
                        b,
                    );
                }
                // text runs
                let text = ed.line_text(line);
                let classes = &hl[line - first];
                let mut run = String::new();
                let mut run_class = 0u8;
                let mut run_start = 0usize;
                let flush = |r: &mut iced::Renderer, run: &mut String, class: u8, start: usize| {
                    if run.is_empty() {
                        return;
                    }
                    let c = match class {
                        C_STRING => t.syntax.string,
                        C_NUMBER => t.syntax.number,
                        C_COMMENT => t.syntax.comment,
                        C_KEY => t.syntax.key,
                        _ => t.text.editor,
                    };
                    let w = run.chars().count() as f32 * cw + 4.0;
                    ui::text_at(
                        r,
                        std::mem::take(run),
                        x0 + start as f32 * cw,
                        y,
                        w,
                        LINE_H,
                        size,
                        MONO,
                        color(c),
                        LEFT,
                        Shaping::Basic,
                        b,
                    );
                };
                for (col, (bi, ch)) in text.char_indices().enumerate() {
                    let class = classes.get(bi).copied().unwrap_or(0);
                    if class != run_class && !run.is_empty() {
                        flush(r, &mut run, run_class, run_start);
                    }
                    if run.is_empty() {
                        run_start = col;
                    }
                    run_class = class;
                    run.push(ch);
                }
                flush(r, &mut run, run_class, run_start);
                // cursor
                if line == cur_line {
                    ui::rect(
                        r,
                        x0 + cur_col as f32 * cw - 0.5,
                        y + 2.0,
                        1.5,
                        LINE_H - 4.0,
                        color(t.text.primary),
                    );
                }
            }
            // inline hint pills after service names
            for (line, s, w) in &pill_texts {
                let y = b.y + *line as f32 * LINE_H - ed.scroll;
                let x = x0 + (ed.line_len(*line) as f32) * cw + 14.0;
                let class = ed
                    .hints
                    .iter()
                    .find(|h| h.line == *line)
                    .map(|h| h.class)
                    .unwrap_or(HealthClass::Neutral);
                let dot = match class {
                    HealthClass::Ok => t.status.ok,
                    HealthClass::Warn => t.status.warn,
                    HealthClass::Error => t.status.error,
                    HealthClass::Neutral => t.text.muted,
                };
                let ph = 16.0;
                let py = y + (LINE_H - ph) / 2.0;
                let pw = w + 8.0 + 8.0 + 6.0 + 6.0;
                ui::rrect(
                    r,
                    x,
                    py,
                    pw,
                    ph,
                    4.0,
                    color(t.bg.panel),
                    Some((color(t.border.divider), 1.0)),
                );
                ui::rrect(r, x + 8.0, py + 5.0, 6.0, 6.0, 3.0, color(dot), None);
                ui::text_at(
                    r,
                    s.clone(),
                    x + 8.0 + 6.0 + 6.0,
                    py,
                    w + 4.0,
                    ph,
                    11.0,
                    INTER,
                    color(t.text.secondary),
                    LEFT,
                    Shaping::Basic,
                    b,
                );
            }
            // wavy underline + its message hint
            if ul_visible {
                let y = b.y + ul.line as f32 * LINE_H - ed.scroll;
                let xs = x0 + ul.start_col as f32 * cw;
                let xe = x0 + ul.end_col as f32 * cw;
                let base = y + LINE_H - 5.0;
                let mut k = 0usize;
                let mut x = xs;
                const WAVE: [f32; 4] = [0.0, 1.0, 2.0, 1.0];
                let err = color(t.status.error);
                while x < xe {
                    let w = (xe - x).min(1.5);
                    ui::rect(r, x, base + WAVE[k % 4] * 0.9, w, 1.2, err);
                    x += 1.5;
                    k += 1;
                }
                let hx = x0 + (ed.line_len(ul.line) as f32) * cw + 14.0;
                let ph = 16.0;
                let py = y + (LINE_H - ph) / 2.0;
                ui::rrect(
                    r,
                    hx,
                    py,
                    ul_w + 16.0,
                    ph,
                    4.0,
                    color(t.bg.error),
                    Some((color(t.border.error_hint), 1.0)),
                );
                ui::text_at(
                    r,
                    ul.message.clone(),
                    hx + 8.0,
                    py,
                    ul_w + 4.0,
                    ph,
                    11.0,
                    INTER,
                    color(t.text.error),
                    LEFT,
                    Shaping::Basic,
                    b,
                );
            }
        });
    }
}

impl<'a> From<EditorView<'a>> for Element<'a, Msg> {
    fn from(w: EditorView<'a>) -> Self {
        Element::new(w)
    }
}
