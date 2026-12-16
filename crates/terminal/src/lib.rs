//! Framework-neutral terminal emulation backed by Alacritty's terminal core.

mod pty;
pub use pty::{PtyConfig, PtyEvent, PtyTerminal};

use alacritty_terminal::{
    event::VoidListener,
    grid::{Dimensions, Scroll as GridScroll},
    index::{Column, Line},
    term::{Config, Osc52, Term, TermMode, cell::Flags},
    vte::ansi::{ClearMode, Color as AnsiColor, Handler, NamedColor},
};

/// A color as displayed by the terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Color {
    Foreground,
    Background,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// One visible terminal cell.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cell {
    pub col: u16,
    pub row: u16,
    pub ch: char,
    pub fg: Color,
    pub bg: Color,
}

/// Stateful ANSI terminal emulator.
pub struct Terminal {
    term: Term<VoidListener>,
    parser: alacritty_terminal::vte::ansi::Processor,
}

pub(crate) struct Size {
    pub(crate) cols: usize,
    pub(crate) rows: usize,
}
impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

impl Terminal {
    pub fn new(cols: u16, rows: u16) -> Self {
        let size = Size {
            cols: cols.max(2) as usize,
            rows: rows.max(1) as usize,
        };
        let config = Config {
            osc52: Osc52::Disabled,
            ..Config::default()
        };
        Self {
            term: Term::new(config, &size, VoidListener),
            parser: Default::default(),
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.term.resize(Size {
            cols: cols.max(2) as usize,
            rows: rows.max(1) as usize,
        });
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    pub fn cells(&self) -> impl Iterator<Item = Cell> + '_ {
        let grid = self.term.grid();
        let offset = grid.display_offset() as i32;
        (0..self.term.screen_lines()).flat_map(move |row| {
            (0..self.term.columns()).map(move |col| {
                let source = &grid[Line(row as i32 - offset)][Column(col)];
                let inverse = source.flags.contains(Flags::INVERSE);
                let (fg, bg) = if inverse {
                    (source.bg, source.fg)
                } else {
                    (source.fg, source.bg)
                };
                Cell {
                    col: col as u16,
                    row: row as u16,
                    ch: source.c,
                    fg: normalize(fg),
                    bg: normalize(bg),
                }
            })
        })
    }

    /// Cursor position in zero-based (column, row) screen coordinates.
    pub fn cursor(&self) -> Option<(u16, u16)> {
        if !self.term.mode().contains(TermMode::SHOW_CURSOR) {
            return None;
        }
        let point = self.term.grid().cursor.point;
        let offset = self.term.grid().display_offset() as i32;
        let row = point.line.0 + offset;
        (row >= 0 && row < self.term.screen_lines() as i32)
            .then_some((point.column.0 as u16, row as u16))
    }

    /// Scroll the viewport. Positive values move toward older output.
    pub fn scroll(&mut self, lines: i32) {
        self.term
            .grid_mut()
            .scroll_display(GridScroll::Delta(lines));
    }

    pub fn bottom(&mut self) {
        self.term.grid_mut().scroll_display(GridScroll::Bottom);
    }

    pub fn app_cursor(&self) -> bool {
        self.term.mode().contains(TermMode::APP_CURSOR)
    }

    pub fn bracketed_paste(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
    }

    pub fn clear(&mut self) {
        Handler::clear_screen(&mut self.term, ClearMode::All);
        Handler::clear_screen(&mut self.term, ClearMode::Saved);
        self.term.grid_mut().scroll_display(GridScroll::Bottom);
    }
}

pub(crate) fn normalize(color: alacritty_terminal::vte::ansi::Color) -> Color {
    match color {
        AnsiColor::Spec(rgb) => Color::Rgb(rgb.r, rgb.g, rgb.b),
        AnsiColor::Indexed(index) => Color::Indexed(index),
        AnsiColor::Named(named) => match named {
            NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::DimForeground => {
                Color::Foreground
            }
            NamedColor::Background => Color::Background,
            _ => Color::Indexed(named as u8),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_text_and_reports_cursor() {
        let mut terminal = Terminal::new(5, 2);
        terminal.feed(b"hey");
        let cells: Vec<_> = terminal.cells().collect();
        assert_eq!(cells[0].ch, 'h');
        assert_eq!(cells[2].ch, 'y');
        assert_eq!(terminal.cursor(), Some((3, 0)));
    }

    #[test]
    fn reads_colors_and_reverse_video() {
        let mut terminal = Terminal::new(4, 1);
        terminal.feed(b"\x1b[38;2;1;2;3;48;5;9mA\x1b[7mB");
        let cells: Vec<_> = terminal.cells().collect();
        assert_eq!(cells[0].fg, Color::Rgb(1, 2, 3));
        assert_eq!(cells[0].bg, Color::Indexed(9));
        assert_eq!(cells[1].fg, Color::Indexed(9));
        assert_eq!(cells[1].bg, Color::Rgb(1, 2, 3));
    }

    #[test]
    fn supports_modes_resize_and_viewport_scrolling() {
        let mut terminal = Terminal::new(4, 2);
        terminal.feed(b"one\r\ntwo\r\nthree\x1b[?1h");
        assert!(terminal.app_cursor());
        terminal.scroll(1);
        assert!(terminal.cells().any(|cell| cell.ch == 'o'));
        terminal.bottom();
        terminal.resize(6, 3);
        assert_eq!(terminal.cells().count(), 18);
    }
}
