//! Live Compose CLI output console tab for `Up`, `Recreate`, and `Down`.

use crate::{T, color, font_code, font_code_medium, secondary_button_style, tooltip_box};
use dockyard_core::{BackendError, CommandId, Store};
use iced::widget::{Space, button, column, container, operation, row, scrollable, text, tooltip};
use iced::{Alignment, Element, Fill, Length, Task};
use std::time::{Duration, Instant};

const U: f32 = T.sizes.unit;
const MAX_LINES: usize = 2000;
const SCROLL_ID: &str = "compose-output-scroll";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RunInfo {
    pub id: CommandId,
    /// Tab label prefix, e.g. `Compose` or `Docker`.
    pub title: String,
    /// Tab label suffix: the Compose project or the image reference being acted on.
    pub project: String,
    pub action: String,
    pub command_line: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunState {
    Running,
    Succeeded,
    Failed,
}

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Scrolled { y: f32, overflowing: bool },
    ToggleFollow,
    CopyAll,
    Clear,
    ShowLogs,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Copy(String),
    ShowLogs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineKind {
    Command,
    Success,
    Progress,
    Warning,
    Error,
    Plain,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OutputLine {
    kind: LineKind,
    text: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AnsiState {
    #[default]
    Normal,
    Esc,
    Csi,
    Osc,
    OscEsc,
}

struct ActiveRun {
    id: CommandId,
    title: String,
    project: String,
    action: String,
    state: RunState,
    started_at: Instant,
    elapsed: Option<Duration>,
}

pub(crate) struct Console {
    tab_open: bool,
    run: Option<ActiveRun>,
    lines: Vec<OutputLine>,
    truncated: usize,
    current: String,
    pending_utf8: Vec<u8>,
    pending_cr: bool,
    ansi: AnsiState,
    follow: bool,
}

impl Default for Console {
    fn default() -> Self {
        Self {
            tab_open: false,
            run: None,
            lines: Vec::new(),
            truncated: 0,
            current: String::new(),
            pending_utf8: Vec::new(),
            pending_cr: false,
            ansi: AnsiState::Normal,
            follow: true,
        }
    }
}

impl Console {
    pub fn has_run(&self) -> bool {
        self.run.is_some()
    }

    pub fn tab_open(&self) -> bool {
        self.tab_open && self.run.is_some()
    }

    pub fn is_running(&self) -> bool {
        self.run
            .as_ref()
            .is_some_and(|r| r.state == RunState::Running)
    }

    pub fn tab_label(&self) -> Option<(String, RunState)> {
        let run = self.run.as_ref()?;
        Some((format!("{} · {}", run.title, run.project), run.state))
    }

    pub fn dismiss_tab(&mut self) {
        self.tab_open = false;
    }

    pub fn reopen_tab(&mut self) {
        if self.run.is_some() {
            self.tab_open = true;
        }
    }

    pub fn snap_to_bottom(&self) -> Task<Message> {
        operation::snap_to(SCROLL_ID, scrollable::RelativeOffset { x: 0.0, y: 1.0 })
    }

    pub fn start(&mut self, store: &Store, info: RunInfo) -> Task<Message> {
        if let Some(prev) = &self.run
            && prev.state == RunState::Running
        {
            store.forget_command_output(prev.id);
        }
        self.lines.clear();
        self.truncated = 0;
        self.current.clear();
        self.pending_utf8.clear();
        self.pending_cr = false;
        self.ansi = AnsiState::Normal;
        self.follow = true;
        self.tab_open = true;
        self.push_line(LineKind::Command, format!("$ {}", info.command_line));
        self.run = Some(ActiveRun {
            id: info.id,
            title: info.title,
            project: info.project,
            action: info.action,
            state: RunState::Running,
            started_at: Instant::now(),
            elapsed: None,
        });
        self.snap_to_bottom()
    }

    pub fn refresh(&mut self, store: &Store) -> (Option<RunState>, Task<Message>) {
        let Some(run) = &self.run else {
            return (None, Task::none());
        };
        if run.state != RunState::Running {
            return (None, Task::none());
        }
        let id = run.id;
        let mut got_bytes = false;
        if let Some(bytes) = store.take_command_output(id)
            && !bytes.is_empty()
        {
            got_bytes = true;
            self.feed(&bytes);
        }

        if let Some(result) = store.command_result(id) {
            if let Some(tail) = store.take_command_output(id)
                && !tail.is_empty()
            {
                self.feed(&tail);
            }
            store.forget_command_output(id);
            self.flush();

            let elapsed = self
                .run
                .as_ref()
                .map_or(Duration::ZERO, |r| r.started_at.elapsed());
            let new_state = if result.is_ok() {
                RunState::Succeeded
            } else {
                RunState::Failed
            };
            let action = self
                .run
                .as_ref()
                .map_or_else(String::new, |r| r.action.clone());
            if let Some(run) = &mut self.run {
                run.state = new_state;
                run.elapsed = Some(elapsed);
            }
            match result {
                Ok(()) => {
                    self.push_line(
                        LineKind::Success,
                        format!(
                            "\u{2713} Compose {action} completed ({})",
                            format_duration(elapsed)
                        ),
                    );
                }
                Err(error) => {
                    let has_error_line = self.lines.iter().any(|l| l.kind == LineKind::Error);
                    if !has_error_line {
                        let detail = format_backend_error(&error);
                        if !detail.is_empty() {
                            for line in detail.lines() {
                                self.push_line(LineKind::Error, line.to_owned());
                            }
                        }
                    }
                    self.push_line(
                        LineKind::Error,
                        format!(
                            "\u{2717} Compose {action} failed ({})",
                            format_duration(elapsed)
                        ),
                    );
                }
            }
            let task = if self.follow {
                self.snap_to_bottom()
            } else {
                Task::none()
            };
            return (Some(new_state), task);
        }

        let task = if got_bytes && self.follow {
            self.snap_to_bottom()
        } else {
            Task::none()
        };
        (None, task)
    }

    pub fn update(&mut self, msg: Message) -> (Option<Action>, Task<Message>) {
        match msg {
            Message::Scrolled { y, overflowing } => {
                if overflowing {
                    self.follow = y >= 0.98;
                }
                (None, Task::none())
            }
            Message::ToggleFollow => {
                self.follow = !self.follow;
                let task = if self.follow {
                    self.snap_to_bottom()
                } else {
                    Task::none()
                };
                (None, task)
            }
            Message::CopyAll => (Some(Action::Copy(self.all_text())), Task::none()),
            Message::Clear => {
                self.lines.clear();
                self.truncated = 0;
                self.current.clear();
                (None, Task::none())
            }
            Message::ShowLogs => (Some(Action::ShowLogs), Task::none()),
        }
    }

    pub fn all_text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&line.text);
        }
        if !self.current.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&self.current);
        }
        out
    }

    pub fn toolbar_controls(&self) -> Element<'_, Message> {
        let status_el = self.run.as_ref().map(|run| {
            let (label, tint) = match run.state {
                RunState::Running => (
                    format!("Running · {} · {}", run.action, run.project),
                    T.status.warn,
                ),
                RunState::Succeeded => (
                    format!(
                        "Completed in {}",
                        format_duration(run.elapsed.unwrap_or_default())
                    ),
                    T.status.ok,
                ),
                RunState::Failed => (
                    format!(
                        "Failed in {}",
                        format_duration(run.elapsed.unwrap_or_default())
                    ),
                    T.text.error,
                ),
            };
            text(label).size(T.fonts.log_size).color(color(tint))
        });

        let has_text = !self.lines.is_empty() || !self.current.is_empty();
        let following = self.follow;
        let follow_btn = button(
            row![
                following.then(|| {
                    text("●")
                        .size(T.fonts.log_size - 2.0)
                        .color(color(T.status.ok))
                }),
                text(if following { "Following" } else { "Paused" }).size(T.fonts.log_size),
            ]
            .spacing(U)
            .align_y(Alignment::Center),
        )
        .padding([U, U * 2.])
        .style(move |_, status| button::Style {
            background: Some(
                color(if following {
                    if status == button::Status::Hovered {
                        T.bg.hover
                    } else {
                        T.bg.active
                    }
                } else {
                    T.bg.warn
                })
                .into(),
            ),
            text_color: color(if following {
                T.text.primary
            } else {
                T.text.warn_card_title
            }),
            border: iced::Border {
                color: color(T.border.button),
                width: 1.0,
                radius: (U * 1.5).into(),
            },
            ..Default::default()
        })
        .on_press(Message::ToggleFollow);

        row![
            Space::new().width(Fill),
            status_el,
            button(text("Show logs").size(T.fonts.log_size))
                .padding([U, U * 2.])
                .style(secondary_button_style)
                .on_press(Message::ShowLogs),
            button(text("Copy").size(T.fonts.log_size))
                .padding([U, U * 2.])
                .style(secondary_button_style)
                .on_press_maybe(has_text.then_some(Message::CopyAll)),
            button(text("Clear").size(T.fonts.log_size))
                .padding([U, U * 2.])
                .style(secondary_button_style)
                .on_press_maybe(has_text.then_some(Message::Clear)),
            tooltip(
                follow_btn,
                tooltip_box(if following {
                    "Pause auto-scroll"
                } else {
                    "Resume auto-scroll"
                }),
                tooltip::Position::Top,
            ),
        ]
        .spacing(U * 1.5)
        .align_y(Alignment::Center)
        .width(Fill)
        .into()
    }

    pub fn body_view(&self) -> Element<'_, Message> {
        let mut rows = column![].spacing(U * 0.5).width(Fill);
        if self.truncated > 0 {
            rows = rows.push(
                container(
                    text(format!(
                        "… {} earlier output line{} truncated …",
                        self.truncated,
                        if self.truncated == 1 { "" } else { "s" }
                    ))
                    .size(T.fonts.log_size)
                    .font(font_code())
                    .color(color(T.text.muted)),
                )
                .padding([U * 0.5, U * 2.])
                .width(Fill),
            );
        }
        for line in &self.lines {
            rows = rows.push(render_line(line.kind, line.text.clone()));
        }
        if !self.current.is_empty() {
            rows = rows.push(render_line(classify(&self.current), self.current.clone()));
        } else if self.is_running() && self.lines.len() <= 1 {
            rows = rows.push(
                container(
                    text("Waiting for Docker Compose output…")
                        .size(T.fonts.log_size)
                        .font(font_code())
                        .color(color(T.text.muted)),
                )
                .padding([U * 0.75, U * 2.])
                .width(Fill),
            );
        } else if self.lines.is_empty() {
            return container(
                text("No Compose output.")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            )
            .center(Length::Fill)
            .style(|_| container::Style::default().background(color(T.bg.editor)))
            .into();
        }

        let scroll = scrollable(container(rows).padding([U * 1.5, 0.]).width(Fill))
            .id(SCROLL_ID)
            .width(Fill)
            .height(Fill)
            .on_scroll(|vp| Message::Scrolled {
                y: vp.relative_offset().y,
                overflowing: vp.content_bounds().height > vp.bounds().height + 1.0,
            });
        container(scroll)
            .width(Fill)
            .height(Fill)
            .style(|_| container::Style::default().background(color(T.bg.editor)))
            .into()
    }

    fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut combined;
        let mut slice = if self.pending_utf8.is_empty() {
            bytes
        } else {
            combined = std::mem::take(&mut self.pending_utf8);
            combined.extend_from_slice(bytes);
            combined.as_slice()
        };
        while !slice.is_empty() {
            match std::str::from_utf8(slice) {
                Ok(valid) => {
                    self.push_text(valid);
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        // SAFETY: `valid_up_to` is guaranteed valid UTF-8 by `Utf8Error`.
                        let valid = std::str::from_utf8(&slice[..valid_up_to]).unwrap();
                        self.push_text(valid);
                    }
                    match err.error_len() {
                        None => {
                            self.pending_utf8.extend_from_slice(&slice[valid_up_to..]);
                            break;
                        }
                        Some(bad_len) => {
                            self.push_text("\u{FFFD}");
                            slice = &slice[valid_up_to + bad_len..];
                        }
                    }
                }
            }
        }
    }

    fn flush(&mut self) {
        if !self.pending_utf8.is_empty() {
            let tail = std::mem::take(&mut self.pending_utf8);
            let lossy = String::from_utf8_lossy(&tail).into_owned();
            self.push_text(&lossy);
        }
        self.ansi = AnsiState::Normal;
        self.pending_cr = false;
        if !self.current.is_empty() {
            self.commit_current();
        }
    }

    fn push_text(&mut self, text: &str) {
        for ch in text.chars() {
            if self.pending_cr {
                self.pending_cr = false;
                if ch == '\n' {
                    self.commit_current();
                    continue;
                }
                self.current.clear();
            }
            match self.ansi {
                AnsiState::Esc => {
                    self.ansi = match ch {
                        '[' => AnsiState::Csi,
                        ']' => AnsiState::Osc,
                        _ => AnsiState::Normal,
                    };
                }
                AnsiState::Csi => {
                    if ('@'..='~').contains(&ch) {
                        self.ansi = AnsiState::Normal;
                    }
                }
                AnsiState::Osc => {
                    if ch == '\x07' {
                        self.ansi = AnsiState::Normal;
                    } else if ch == '\x1b' {
                        self.ansi = AnsiState::OscEsc;
                    }
                }
                AnsiState::OscEsc => {
                    if ch == '\\' {
                        self.ansi = AnsiState::Normal;
                    } else if ch != '\x1b' {
                        self.ansi = AnsiState::Osc;
                    }
                }
                AnsiState::Normal => match ch {
                    '\x1b' => self.ansi = AnsiState::Esc,
                    '\r' => self.pending_cr = true,
                    '\n' => self.commit_current(),
                    '\t' => self.current.push_str("  "),
                    c if c.is_control() => {}
                    c => self.current.push(c),
                },
            }
        }
    }

    fn commit_current(&mut self) {
        let line = std::mem::take(&mut self.current);
        let kind = classify(&line);
        self.push_line(kind, line);
    }

    fn push_line(&mut self, kind: LineKind, text: String) {
        if self.lines.len() >= MAX_LINES {
            let drop_n = self.lines.len() + 1 - MAX_LINES;
            self.lines.drain(..drop_n);
            self.truncated += drop_n;
        }
        self.lines.push(OutputLine { kind, text });
    }
}

fn render_line<'a>(kind: LineKind, line_text: String) -> Element<'a, Message> {
    let (fg, bg, font) = match kind {
        LineKind::Command => (T.text.secondary, T.bg.editor, font_code_medium()),
        LineKind::Success => (T.status.ok, T.bg.editor, font_code()),
        LineKind::Progress => (
            if line_text.trim_start().starts_with("[+]") || line_text.trim_start().starts_with('#')
            {
                T.syntax.number
            } else {
                T.text.primary
            },
            T.bg.editor,
            font_code(),
        ),
        LineKind::Warning => (T.status.warn, T.bg.warn, font_code()),
        LineKind::Error => (T.text.error, T.bg.error, font_code()),
        LineKind::Plain => (T.text.editor, T.bg.editor, font_code()),
    };
    container(
        text(line_text)
            .size(T.fonts.log_size)
            .font(font)
            .color(color(fg))
            .wrapping(text::Wrapping::WordOrGlyph),
    )
    .padding([U * 0.25, U * 2.5])
    .width(Fill)
    .style(move |_| container::Style {
        background: (bg != T.bg.editor).then(|| color(bg).into()),
        ..Default::default()
    })
    .into()
}

fn classify(line: &str) -> LineKind {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return LineKind::Plain;
    }
    let lower = trimmed.to_ascii_lowercase();
    if ["error", "failed", "fatal", "denied", "conflict", "no such"]
        .iter()
        .any(|needle| lower.contains(needle))
        || trimmed.contains('\u{2717}')
        || trimmed.contains('\u{2718}')
    {
        return LineKind::Error;
    }
    if ["warn", "deprecated", "orphan"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return LineKind::Warning;
    }
    if trimmed.starts_with('\u{2714}')
        || trimmed.starts_with('\u{2713}')
        || [
            "Created",
            "Started",
            "Recreated",
            "Healthy",
            "Pulled",
            "Pull complete",
            "Download complete",
            "Removed",
            "Stopped",
            "Built",
            "Running",
        ]
        .iter()
        .any(|suffix| trimmed.ends_with(suffix))
    {
        return LineKind::Success;
    }
    if trimmed.starts_with("[+]")
        || trimmed.starts_with('#')
        || [
            "Pulling",
            "Downloading",
            "Extracting",
            "Building",
            "Creating",
            "Recreating",
            "Starting",
            "Waiting",
            "Stopping",
            "Removing",
        ]
        .iter()
        .any(|suffix| trimmed.ends_with(suffix))
    {
        return LineKind::Progress;
    }
    LineKind::Plain
}

fn format_duration(d: Duration) -> String {
    let secs = d.as_secs_f32();
    if secs < 10.0 {
        format!("{secs:.1}s")
    } else {
        format!("{:.0}s", secs)
    }
}

fn format_backend_error(error: &BackendError) -> String {
    match error {
        BackendError::Failed(detail) | BackendError::Unsupported(detail) => detail.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::BackendEvent;

    #[test]
    fn parses_split_utf8_ansi_and_carriage_returns() {
        let store = Store::new(Default::default());
        let id = CommandId(1);
        store.watch_command_output(id);
        let mut console = Console::default();
        let _ = console.start(
            &store,
            RunInfo {
                id,
                title: "Compose".into(),
                project: "demo".into(),
                action: "up".into(),
                command_line: "docker compose up --detach".into(),
            },
        );

        // Split multi-byte checkmark (`✔` = E2 9C 94), split CSI color, and split `\r\n`.
        let check = " \u{2714}".as_bytes();
        store.apply(BackendEvent::CommandOutput(
            id,
            [&b"\x1b[32"[..], &b"m[+] Running 1/1\x1b[0m\r"[..]].concat(),
        ));
        let _ = console.refresh(&store);
        store.apply(BackendEvent::CommandOutput(
            id,
            [&b"\n"[..], &check[..2]].concat(),
        ));
        let _ = console.refresh(&store);
        store.apply(BackendEvent::CommandOutput(
            id,
            [&check[2..], &b" Container demo-api-1  Started\n"[..]].concat(),
        ));
        let _ = console.refresh(&store);
        // Standalone CR overwrites the previous line content.
        store.apply(BackendEvent::CommandOutput(
            id,
            b"progress 10%\rprogress 100%\n\x1b]0;title\x07warning: orphan container\n".to_vec(),
        ));
        store.apply(BackendEvent::CommandDone(id, Ok(())));
        let (done, _) = console.refresh(&store);

        assert_eq!(done, Some(RunState::Succeeded));
        assert!(store.take_command_output(id).is_none());
        let texts: Vec<&str> = console.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts[0], "$ docker compose up --detach");
        assert_eq!(texts[1], "[+] Running 1/1");
        assert_eq!(console.lines[1].kind, LineKind::Progress);
        assert_eq!(texts[2], " \u{2714} Container demo-api-1  Started");
        assert_eq!(console.lines[2].kind, LineKind::Success);
        assert_eq!(texts[3], "progress 100%");
        assert_eq!(texts[4], "warning: orphan container");
        assert_eq!(console.lines[4].kind, LineKind::Warning);
        assert!(texts[5].starts_with("\u{2713} Compose up completed"));
    }

    #[test]
    fn caps_lines_and_drains_tail_on_failure() {
        let store = Store::new(Default::default());
        let id = CommandId(2);
        store.watch_command_output(id);
        let mut console = Console::default();
        let _ = console.start(
            &store,
            RunInfo {
                id,
                title: "Compose".into(),
                project: "demo".into(),
                action: "down".into(),
                command_line: "docker compose down".into(),
            },
        );

        let mut bulk = String::new();
        for i in 0..(MAX_LINES + 10) {
            bulk.push_str(&format!("line {i}\n"));
        }
        store.apply(BackendEvent::CommandOutput(id, bulk.into_bytes()));
        store.apply(BackendEvent::CommandDone(
            id,
            Err(BackendError::Failed("permission denied".into())),
        ));
        let (done, _) = console.refresh(&store);
        assert_eq!(done, Some(RunState::Failed));
        assert_eq!(console.lines.len(), MAX_LINES);
        assert!(console.truncated > 0);
        assert!(
            console
                .lines
                .iter()
                .any(|l| l.kind == LineKind::Error && l.text.contains("permission denied"))
        );
    }

    #[test]
    fn scroll_pauses_and_resumes_follow_when_overflowing() {
        let mut console = Console::default();
        assert!(console.follow);
        let _ = console.update(Message::Scrolled {
            y: 0.4,
            overflowing: false,
        });
        assert!(console.follow);
        let _ = console.update(Message::Scrolled {
            y: 0.4,
            overflowing: true,
        });
        assert!(!console.follow);
        let _ = console.update(Message::Scrolled {
            y: 0.99,
            overflowing: true,
        });
        assert!(console.follow);
    }
}
