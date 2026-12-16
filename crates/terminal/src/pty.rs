//! Cross-platform PTY-backed terminal session via `alacritty_terminal::tty`.

use std::{
    borrow::Cow,
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
};

use alacritty_terminal::{
    event::{Event, EventListener, WindowSize},
    event_loop::{EventLoop, EventLoopSender, Msg, State},
    grid::{Dimensions, Scroll as GridScroll},
    index::{Column, Line},
    sync::FairMutex,
    term::{Config, Osc52, Term, TermMode, cell::Flags},
    tty::{self, Options, Pty, Shell},
    vte::ansi::{ClearMode, Handler},
};

use crate::{Cell, Size, normalize};

/// Configuration for spawning a host PTY terminal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PtyConfig {
    /// Program to execute; `None` starts the platform's default shell.
    pub program: Option<String>,
    /// Arguments passed to `program`.
    pub args: Vec<String>,
    /// Initial working directory.
    pub working_directory: Option<PathBuf>,
    /// Extra environment variables (defaults `TERM` and `COLORTERM` are added if absent).
    pub env: Vec<(String, String)>,
}

/// Notifications emitted by [`PtyTerminal`] to its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PtyEvent {
    Wakeup,
    Exited(Option<i32>),
}

#[derive(Clone)]
struct Listener {
    on_event: Arc<dyn Fn(PtyEvent) + Send + Sync>,
    sender: Arc<OnceLock<EventLoopSender>>,
    title: Arc<Mutex<Option<String>>>,
    alive: Arc<AtomicBool>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::Wakeup => (self.on_event)(PtyEvent::Wakeup),
            Event::PtyWrite(text) => {
                if !text.is_empty()
                    && let Some(sender) = self.sender.get()
                {
                    let _ = sender.send(Msg::Input(Cow::Owned(text.into_bytes())));
                }
            }
            Event::Title(title) => {
                if let Ok(mut guard) = self.title.lock() {
                    *guard = Some(title);
                }
                (self.on_event)(PtyEvent::Wakeup);
            }
            Event::ResetTitle => {
                if let Ok(mut guard) = self.title.lock() {
                    *guard = None;
                }
                (self.on_event)(PtyEvent::Wakeup);
            }
            Event::ChildExit(status) => {
                self.alive.store(false, Ordering::SeqCst);
                (self.on_event)(PtyEvent::Exited(status.code()));
            }
            Event::Exit if self.alive.swap(false, Ordering::SeqCst) => {
                (self.on_event)(PtyEvent::Exited(None));
            }
            _ => {}
        }
    }
}

/// Live PTY-backed ANSI terminal emulator running its I/O loop on a background thread.
pub struct PtyTerminal {
    term: Arc<FairMutex<Term<Listener>>>,
    sender: EventLoopSender,
    alive: Arc<AtomicBool>,
    title: Arc<Mutex<Option<String>>>,
    _thread: Option<JoinHandle<(EventLoop<Pty, Listener>, State)>>,
}

impl PtyTerminal {
    /// Spawns a new PTY process and its Alacritty event loop.
    pub fn spawn(
        config: PtyConfig,
        cols: u16,
        rows: u16,
        on_event: Arc<dyn Fn(PtyEvent) + Send + Sync>,
    ) -> std::io::Result<Self> {
        let cols = cols.max(2);
        let rows = rows.max(1);
        let mut env: HashMap<String, String> = config.env.into_iter().collect();
        env.entry("TERM".into())
            .or_insert_with(|| "xterm-256color".into());
        env.entry("COLORTERM".into())
            .or_insert_with(|| "truecolor".into());

        #[allow(clippy::needless_update)]
        let opts = Options {
            shell: config
                .program
                .map(|program| Shell::new(program, config.args)),
            working_directory: config.working_directory,
            drain_on_exit: true,
            env,
            ..Default::default()
        };
        let window_size = WindowSize {
            num_lines: rows,
            num_cols: cols,
            cell_width: 8,
            cell_height: 18,
        };
        let pty = tty::new(&opts, window_size, 0)?;

        let alive = Arc::new(AtomicBool::new(true));
        let title = Arc::new(Mutex::new(None));
        let sender_slot = Arc::new(OnceLock::new());
        let listener = Listener {
            on_event,
            sender: Arc::clone(&sender_slot),
            title: Arc::clone(&title),
            alive: Arc::clone(&alive),
        };

        let size = Size {
            cols: cols as usize,
            rows: rows as usize,
        };
        let term_config = Config {
            osc52: Osc52::Disabled,
            ..Config::default()
        };
        let term = Arc::new(FairMutex::new(Term::new(
            term_config,
            &size,
            listener.clone(),
        )));

        let event_loop = EventLoop::new(Arc::clone(&term), listener, pty, true, false)?;
        let sender = event_loop.channel();
        let _ = sender_slot.set(sender.clone());
        let handle = event_loop.spawn();

        Ok(Self {
            term,
            sender,
            alive,
            title,
            _thread: Some(handle),
        })
    }

    pub fn write(&self, bytes: &[u8]) -> Result<(), String> {
        if bytes.is_empty() {
            return Ok(());
        }
        if !self.is_alive() {
            return Err("Shell has exited".into());
        }
        self.sender
            .send(Msg::Input(Cow::Owned(bytes.to_vec())))
            .map_err(|err| format!("Writing to PTY failed: {err}"))
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        let cols = cols.max(2);
        let rows = rows.max(1);
        self.term.lock().resize(Size {
            cols: cols as usize,
            rows: rows as usize,
        });
        if self.is_alive() {
            let _ = self.sender.send(Msg::Resize(WindowSize {
                num_lines: rows,
                num_cols: cols,
                cell_width: 8,
                cell_height: 18,
            }));
        }
    }

    pub fn cells(&self) -> Vec<Cell> {
        let term = self.term.lock();
        let grid = term.grid();
        let offset = grid.display_offset() as i32;
        let rows = term.screen_lines();
        let cols = term.columns();
        let mut out = Vec::with_capacity(rows * cols);
        for row in 0..rows {
            for col in 0..cols {
                let source = &grid[Line(row as i32 - offset)][Column(col)];
                let inverse = source.flags.contains(Flags::INVERSE);
                let (fg, bg) = if inverse {
                    (source.bg, source.fg)
                } else {
                    (source.fg, source.bg)
                };
                out.push(Cell {
                    col: col as u16,
                    row: row as u16,
                    ch: source.c,
                    fg: normalize(fg),
                    bg: normalize(bg),
                });
            }
        }
        out
    }

    pub fn cursor(&self) -> Option<(u16, u16)> {
        let term = self.term.lock();
        if !term.mode().contains(TermMode::SHOW_CURSOR) {
            return None;
        }
        let point = term.grid().cursor.point;
        let offset = term.grid().display_offset() as i32;
        let row = point.line.0 + offset;
        (row >= 0 && row < term.screen_lines() as i32)
            .then_some((point.column.0 as u16, row as u16))
    }

    pub fn scroll(&self, lines: i32) {
        self.term
            .lock()
            .grid_mut()
            .scroll_display(GridScroll::Delta(lines));
    }

    pub fn bottom(&self) {
        self.term
            .lock()
            .grid_mut()
            .scroll_display(GridScroll::Bottom);
    }

    pub fn clear(&self) {
        let mut term = self.term.lock();
        Handler::clear_screen(&mut *term, ClearMode::All);
        Handler::clear_screen(&mut *term, ClearMode::Saved);
        term.grid_mut().scroll_display(GridScroll::Bottom);
    }

    pub fn app_cursor(&self) -> bool {
        self.term.lock().mode().contains(TermMode::APP_CURSOR)
    }

    pub fn bracketed_paste(&self) -> bool {
        self.term.lock().mode().contains(TermMode::BRACKETED_PASTE)
    }

    pub fn title(&self) -> Option<String> {
        self.title.lock().ok().and_then(|guard| guard.clone())
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn shutdown(&self) {
        self.alive.store(false, Ordering::SeqCst);
        let _ = self.sender.send(Msg::Shutdown);
    }
}

impl Drop for PtyTerminal {
    fn drop(&mut self) {
        // Detach the reader thread rather than joining on the UI thread; `Msg::Shutdown`
        // instructs the event loop to exit and drop the `Pty` off-thread.
        self.shutdown();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    #[test]
    fn spawns_command_emits_wakeup_cells_and_exit() {
        let (tx, rx) = mpsc::channel();
        let cfg = PtyConfig {
            program: Some("/bin/sh".into()),
            args: vec!["-c".into(), "printf 'dockyard-pty-ok\\n'".into()],
            ..Default::default()
        };
        let pty = PtyTerminal::spawn(
            cfg,
            40,
            6,
            Arc::new(move |ev| {
                let _ = tx.send(ev);
            }),
        )
        .expect("pty spawn");

        let mut saw_wakeup = false;
        let mut exit_code = None;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(PtyEvent::Wakeup) => saw_wakeup = true,
                Ok(PtyEvent::Exited(code)) => {
                    exit_code = Some(code);
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }

        let text: String = pty.cells().into_iter().map(|c| c.ch).collect();
        assert!(text.contains("dockyard-pty-ok"), "cells: {text:?}");
        assert!(saw_wakeup);
        assert_eq!(exit_code, Some(Some(0)));
        assert!(!pty.is_alive());
    }

    #[test]
    fn interactive_write_resize_clear_and_shutdown() {
        let (tx, rx) = mpsc::channel();
        let cfg = PtyConfig {
            program: Some("/bin/sh".into()),
            args: vec![
                "-c".into(),
                "read line; printf 'got:%s\\n' \"$line\"".into(),
            ],
            ..Default::default()
        };
        let pty = PtyTerminal::spawn(
            cfg,
            40,
            6,
            Arc::new(move |ev| {
                let _ = tx.send(ev);
            }),
        )
        .expect("pty spawn");

        assert!(pty.is_alive());
        pty.resize(60, 10);
        assert_eq!(pty.cells().len(), 600);
        pty.write(b"hello\n").expect("write");

        let mut exited = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(PtyEvent::Exited(_)) => {
                    exited = true;
                    break;
                }
                Ok(PtyEvent::Wakeup) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(exited);
        let text: String = pty.cells().into_iter().map(|c| c.ch).collect();
        assert!(text.contains("got:hello"), "cells: {text:?}");

        pty.clear();
        let after_clear: String = pty.cells().into_iter().map(|c| c.ch).collect();
        assert!(!after_clear.contains("got:hello"));

        // Resizing after exit should not panic or terminate the process.
        pty.resize(50, 8);
        pty.shutdown();
    }
}
