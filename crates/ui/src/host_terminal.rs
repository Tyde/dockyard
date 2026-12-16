//! Host Terminal bottom panel: local shell or SSH host shell backed by a real PTY.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dockyard_terminal::{PtyConfig, PtyEvent, PtyTerminal, Terminal};
use iced::{
    Alignment, Element, Event, Fill, Rectangle, Task, clipboard, keyboard, mouse,
    widget::{Space, button, canvas, column, container, row, text, tooltip},
    window,
};

use crate::{
    T, color, font_ui_medium, ghost_button_style, primary_button_style, secondary_button_style,
    terminal::screen, tooltip_box,
};

const U: f32 = T.sizes.unit;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TargetMode {
    #[default]
    Auto,
    Local,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HostContext {
    pub fake: bool,
    pub endpoint_label: String,
    pub host_uri: Option<String>,
    pub workdir: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Wakeup(u64),
    Exited(u64, Option<i32>),
    Input(Vec<u8>),
    Resize(u16, u16),
    Scroll(i32),
    RequestPaste,
    Paste(Option<String>),
    Clear,
    Restart,
    SetMode(TargetMode),
}

enum Session {
    Idle,
    Live {
        pty: PtyTerminal,
        cancel: Arc<AtomicBool>,
        notify: Arc<tokio::sync::Notify>,
        label: String,
        ended: Option<String>,
    },
    Simulated(Box<FakeHostShell>),
    Error(String),
}

pub(crate) struct Panel {
    ctx: HostContext,
    mode: TargetMode,
    generation: u64,
    size: (u16, u16),
    session: Session,
    warning: Option<String>,
}

impl Panel {
    pub(crate) fn new(ctx: HostContext) -> Self {
        Self {
            ctx,
            mode: TargetMode::Auto,
            generation: 0,
            size: (80, 24),
            session: Session::Idle,
            warning: None,
        }
    }

    pub(crate) fn ensure_started(&mut self) -> Task<Message> {
        if matches!(self.session, Session::Idle) {
            self.start_session()
        } else {
            Task::none()
        }
    }

    pub(crate) fn set_context(&mut self, ctx: HostContext, visible: bool) -> Task<Message> {
        let host_changed = ctx.fake != self.ctx.fake
            || ctx.host_uri != self.ctx.host_uri
            || ctx.endpoint_label != self.ctx.endpoint_label;
        if host_changed {
            self.stop_session();
            self.mode = TargetMode::Auto;
            self.ctx = ctx;
            self.warning = None;
            if visible {
                self.start_session()
            } else {
                Task::none()
            }
        } else {
            self.ctx.workdir = ctx.workdir;
            Task::none()
        }
    }

    fn has_ssh_host(&self) -> bool {
        self.ctx
            .host_uri
            .as_deref()
            .is_some_and(|uri| uri.starts_with("ssh://"))
    }

    fn stop_session(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Session::Live {
            pty,
            cancel,
            notify,
            ..
        } = std::mem::replace(&mut self.session, Session::Idle)
        {
            cancel.store(true, Ordering::SeqCst);
            notify.notify_waiters();
            pty.shutdown();
        }
    }

    fn start_session(&mut self) -> Task<Message> {
        self.stop_session();
        self.warning = None;
        let generation = self.generation;
        let (cols, rows) = (self.size.0.max(2), self.size.1.max(1));

        if self.ctx.fake {
            let is_ssh = self.has_ssh_host() && self.mode == TargetMode::Auto;
            let host_name = if is_ssh {
                self.ctx
                    .host_uri
                    .as_deref()
                    .and_then(|uri| parse_ssh_destination(uri).ok())
                    .unwrap_or_else(|| self.ctx.endpoint_label.clone())
            } else {
                "local".to_owned()
            };
            self.session = Session::Simulated(Box::new(FakeHostShell::new(
                cols,
                rows,
                host_name,
                is_ssh,
                self.ctx.workdir.clone(),
            )));
            return Task::none();
        }

        let (label, config) = if self.has_ssh_host() && self.mode == TargetMode::Auto {
            let uri = self.ctx.host_uri.as_deref().unwrap_or_default();
            match parse_ssh_args(uri) {
                Ok((dest, args)) => (
                    format!("ssh {dest}"),
                    PtyConfig {
                        program: Some("ssh".into()),
                        args,
                        working_directory: None,
                        env: Vec::new(),
                    },
                ),
                Err(err) => {
                    self.session = Session::Error(err);
                    return Task::none();
                }
            }
        } else {
            local_shell_config(self.ctx.workdir.clone())
        };

        let notify = Arc::new(tokio::sync::Notify::new());
        let cancel = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(Mutex::new(None::<Option<i32>>));

        let notify_cb = Arc::clone(&notify);
        let exited_cb = Arc::clone(&exited);
        let on_event = Arc::new(move |ev: PtyEvent| match ev {
            PtyEvent::Wakeup => notify_cb.notify_one(),
            PtyEvent::Exited(code) => {
                if let Ok(mut slot) = exited_cb.lock() {
                    *slot = Some(code);
                }
                notify_cb.notify_one();
            }
        });

        match PtyTerminal::spawn(config, cols, rows, on_event) {
            Ok(pty) => {
                let notify_stream = Arc::clone(&notify);
                let cancel_stream = Arc::clone(&cancel);
                self.session = Session::Live {
                    pty,
                    cancel,
                    notify,
                    label,
                    ended: None,
                };
                let stream = iced::futures::stream::unfold(
                    (notify_stream, cancel_stream, exited, generation, false),
                    |(notify, cancel, exited, generation, done)| async move {
                        if done || cancel.load(Ordering::SeqCst) {
                            return None;
                        }
                        if let Some(code) = exited.lock().ok().and_then(|mut s| s.take()) {
                            return Some((
                                Message::Exited(generation, code),
                                (notify, cancel, exited, generation, true),
                            ));
                        }
                        notify.notified().await;
                        if cancel.load(Ordering::SeqCst) {
                            return None;
                        }
                        // Coalesce rapid bursts of PTY output into a single UI frame.
                        tokio::time::sleep(Duration::from_millis(16)).await;
                        if cancel.load(Ordering::SeqCst) {
                            return None;
                        }
                        if let Some(code) = exited.lock().ok().and_then(|mut s| s.take()) {
                            return Some((
                                Message::Exited(generation, code),
                                (notify, cancel, exited, generation, true),
                            ));
                        }
                        Some((
                            Message::Wakeup(generation),
                            (notify, cancel, exited, generation, false),
                        ))
                    },
                );
                Task::run(stream, |m| m)
            }
            Err(err) => {
                self.session = Session::Error(format!("Failed to start {label}: {err}"));
                Task::none()
            }
        }
    }

    pub(crate) fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::Wakeup(generation) => {
                let _ = generation == self.generation;
                Task::none()
            }
            Message::Exited(generation, code) => {
                if generation != self.generation {
                    return Task::none();
                }
                if let Session::Live { ended, .. } = &mut self.session {
                    *ended = Some(match code {
                        Some(0) | None => "Shell exited".into(),
                        Some(c) => format!("Shell exited ({c})"),
                    });
                }
                Task::none()
            }
            Message::Input(bytes) => {
                self.write_input(&bytes);
                Task::none()
            }
            Message::Resize(cols, rows) => {
                let cols = cols.max(2);
                let rows = rows.max(1);
                self.size = (cols, rows);
                match &mut self.session {
                    Session::Live { pty, ended, .. } if ended.is_none() => {
                        pty.resize(cols, rows);
                    }
                    Session::Simulated(sim) if sim.ended.is_none() => {
                        sim.resize(cols, rows);
                    }
                    _ => {}
                }
                Task::none()
            }
            Message::Scroll(lines) => {
                match &mut self.session {
                    Session::Live { pty, .. } => pty.scroll(lines),
                    Session::Simulated(sim) => sim.terminal.scroll(lines),
                    _ => {}
                }
                Task::none()
            }
            Message::RequestPaste => clipboard::read().map(Message::Paste),
            Message::Paste(Some(text)) => {
                let bracketed = match &self.session {
                    Session::Live { pty, .. } => pty.bracketed_paste(),
                    Session::Simulated(sim) => sim.terminal.bracketed_paste(),
                    _ => false,
                };
                let bytes = screen::format_paste(&text, bracketed);
                self.write_input(&bytes);
                Task::none()
            }
            Message::Paste(None) => Task::none(),
            Message::Clear => {
                match &mut self.session {
                    Session::Live { pty, .. } => pty.clear(),
                    Session::Simulated(sim) => sim.terminal.clear(),
                    _ => {}
                }
                Task::none()
            }
            Message::Restart => self.start_session(),
            Message::SetMode(mode) => {
                if self.mode == mode && !matches!(self.session, Session::Idle | Session::Error(_)) {
                    return Task::none();
                }
                self.mode = mode;
                self.start_session()
            }
        }
    }

    fn write_input(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        match &mut self.session {
            Session::Live { pty, ended, .. } if ended.is_none() => {
                pty.bottom();
                match pty.write(bytes) {
                    Ok(()) => self.warning = None,
                    Err(err) => self.warning = Some(err),
                }
            }
            Session::Simulated(sim) if sim.ended.is_none() => {
                sim.terminal.bottom();
                sim.input(bytes);
                self.warning = None;
            }
            _ => {}
        }
    }

    fn status_summary(&self) -> (String, bool) {
        match &self.session {
            Session::Idle => ("Ready · Click tab to start shell".into(), false),
            Session::Error(err) => (err.clone(), true),
            Session::Live {
                pty, label, ended, ..
            } => {
                let title_part = pty
                    .title()
                    .filter(|t| !t.trim().is_empty())
                    .map(|t| format!(" · {t}"))
                    .unwrap_or_default();
                let is_error = ended.is_some() || self.warning.is_some();
                let state = ended
                    .as_deref()
                    .or(self.warning.as_deref())
                    .unwrap_or("Click terminal to type");
                (format!("{label}{title_part} · {state}"), is_error)
            }
            Session::Simulated(sim) => {
                let is_error = sim.ended.is_some() || self.warning.is_some();
                let state = sim
                    .ended
                    .as_deref()
                    .or(self.warning.as_deref())
                    .unwrap_or("Simulated · Click terminal to type");
                (format!("{} · {state}", sim.label()), is_error)
            }
        }
    }

    pub(crate) fn toolbar_controls(&self) -> Element<'_, Message> {
        let (summary, is_error) = self.status_summary();
        let mut controls = row![
            Space::new().width(Fill),
            text(summary)
                .size(T.fonts.log_size)
                .color(color(if is_error {
                    T.text.error
                } else {
                    T.text.secondary
                })),
        ]
        .spacing(U * 1.5)
        .align_y(Alignment::Center);

        if self.has_ssh_host() {
            controls = controls
                .push(mode_button(
                    "Host",
                    TargetMode::Auto,
                    self.mode == TargetMode::Auto,
                ))
                .push(mode_button(
                    "Local",
                    TargetMode::Local,
                    self.mode == TargetMode::Local,
                ));
        }

        let can_clear = matches!(self.session, Session::Live { .. } | Session::Simulated(_));
        controls = controls.push(tooltip(
            button(text("Clear").size(T.fonts.log_size))
                .padding([U * 0.75, U * 2.])
                .style(secondary_button_style)
                .on_press_maybe(can_clear.then_some(Message::Clear)),
            tooltip_box("Clear terminal screen and scrollback"),
            tooltip::Position::Bottom,
        ));

        let restart_label = if self.has_ssh_host() && self.mode == TargetMode::Auto {
            "Reconnect"
        } else {
            "Restart"
        };
        controls = controls.push(tooltip(
            button(text(restart_label).size(T.fonts.log_size))
                .padding([U * 0.75, U * 2.])
                .style(secondary_button_style)
                .on_press(Message::Restart),
            tooltip_box("Start a fresh host shell session"),
            tooltip::Position::Bottom,
        ));

        controls.width(Fill).into()
    }

    pub(crate) fn body_view(&self, interactive: bool) -> Element<'_, Message> {
        if let Session::Error(err) = &self.session {
            return container(
                column![
                    text(err.as_str())
                        .size(T.fonts.ui_size)
                        .color(color(T.text.error)),
                    button(text("Retry").size(T.fonts.log_size).font(font_ui_medium()),)
                        .padding([U * 1.5, U * 3.])
                        .style(primary_button_style)
                        .on_press(Message::Restart),
                ]
                .spacing(U * 2.)
                .align_x(Alignment::Center),
            )
            .center(Fill)
            .style(|_| container::Style::default().background(color(T.bg.editor)))
            .into();
        }

        container(
            canvas(HostScreen {
                panel: self,
                interactive,
            })
            .width(Fill)
            .height(Fill),
        )
        .padding(U * 2.)
        .width(Fill)
        .height(Fill)
        .style(|_| container::Style::default().background(color(T.bg.editor)))
        .into()
    }

    fn is_running(&self) -> bool {
        match &self.session {
            Session::Live { ended, .. } => ended.is_none(),
            Session::Simulated(sim) => sim.ended.is_none(),
            Session::Idle | Session::Error(_) => false,
        }
    }

    fn app_cursor(&self) -> bool {
        match &self.session {
            Session::Live { pty, .. } => pty.app_cursor(),
            Session::Simulated(sim) => sim.terminal.app_cursor(),
            Session::Idle | Session::Error(_) => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool {
        matches!(self.session, Session::Idle)
    }

    #[cfg(test)]
    pub(crate) fn is_simulated(&self) -> bool {
        matches!(self.session, Session::Simulated(_))
    }

    #[cfg(test)]
    pub(crate) fn mode(&self) -> TargetMode {
        self.mode
    }

    #[cfg(test)]
    pub(crate) fn is_ended(&self) -> bool {
        match &self.session {
            Session::Live { ended, .. } => ended.is_some(),
            Session::Simulated(sim) => sim.ended.is_some(),
            Session::Idle | Session::Error(_) => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn cells_text(&self) -> String {
        match &self.session {
            Session::Live { pty, .. } => pty.cells().into_iter().map(|c| c.ch).collect(),
            Session::Simulated(sim) => sim.terminal.cells().map(|c| c.ch).collect(),
            Session::Idle | Session::Error(_) => String::new(),
        }
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.stop_session();
    }
}

fn mode_button(label: &str, mode: TargetMode, active: bool) -> Element<'_, Message> {
    button(text(label).size(T.fonts.log_size))
        .padding([U * 0.75, U * 2.])
        .style(ghost_button_style(active))
        .on_press(Message::SetMode(mode))
        .into()
}

struct HostScreen<'a> {
    panel: &'a Panel,
    interactive: bool,
}

impl canvas::Program<Message> for HostScreen<'_> {
    type State = bool;

    fn update(
        &self,
        focus: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        match event {
            Event::Window(window::Event::RedrawRequested(_)) if self.panel.is_running() => {
                let size = (
                    (bounds.width / screen::CELL).floor().max(2.) as u16,
                    (bounds.height / screen::ROW).floor().max(1.) as u16,
                );
                if size != self.panel.size {
                    return Some(canvas::Action::publish(Message::Resize(size.0, size.1)));
                }
            }
            Event::Window(window::Event::Unfocused) => *focus = false,
            _ if !self.interactive => return None,
            Event::Mouse(mouse::Event::ButtonPressed(button)) => {
                *focus = *button == mouse::Button::Left && cursor.is_over(bounds);
                return Some(canvas::Action::request_redraw());
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) if cursor.is_over(bounds) => {
                let amount = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => y * 3.,
                    mouse::ScrollDelta::Pixels { y, .. } => y / screen::ROW,
                };
                return Some(
                    canvas::Action::publish(Message::Scroll(amount.round() as i32)).and_capture(),
                );
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                text,
                modifiers,
                ..
            }) if *focus && self.panel.is_running() => {
                if screen::is_paste_shortcut(key.as_ref(), *modifiers) {
                    return Some(canvas::Action::publish(Message::RequestPaste).and_capture());
                }
                let bytes = screen::key_bytes(
                    key.as_ref(),
                    text.as_deref(),
                    *modifiers,
                    self.panel.app_cursor(),
                )?;
                return Some(canvas::Action::publish(Message::Input(bytes)).and_capture());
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
        match &self.panel.session {
            Session::Live { pty, ended, .. } => screen::draw_frame(
                renderer,
                bounds,
                pty.cells(),
                pty.cursor(),
                *focus && ended.is_none(),
            ),
            Session::Simulated(sim) => screen::draw_frame(
                renderer,
                bounds,
                sim.terminal.cells(),
                sim.terminal.cursor(),
                *focus && sim.ended.is_none(),
            ),
            Session::Idle | Session::Error(_) => {
                screen::draw_frame(renderer, bounds, std::iter::empty(), None, false)
            }
        }
    }
}

fn parse_ssh_destination(uri: &str) -> Result<String, String> {
    const INVALID: &str = "Use ssh://[user@]host[:port] without credentials, path, or query";
    let rest = uri.strip_prefix("ssh://").ok_or(INVALID)?;
    if rest.is_empty()
        || rest.contains('/')
        || rest.contains('?')
        || rest.contains('#')
        || rest.bytes().any(|b| b.is_ascii_whitespace())
    {
        return Err(INVALID.into());
    }

    let (user_part, host_port) = match rest.split_once('@') {
        Some((user, hp)) => {
            if user.is_empty()
                || user.contains(':')
                || user.starts_with('-')
                || !user
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            {
                return Err(INVALID.into());
            }
            (Some(user), hp)
        }
        None => (None, rest),
    };

    if host_port.contains('@') || host_port.is_empty() {
        return Err(INVALID.into());
    }

    let (hostname, _port) = split_host_port(host_port, INVALID)?;
    let destination = match user_part {
        Some(user) => format!("{user}@{hostname}"),
        None => hostname,
    };
    Ok(destination)
}

fn split_host_port(host_port: &str, invalid: &str) -> Result<(String, Option<String>), String> {
    if let Some(rest) = host_port.strip_prefix('[') {
        let (addr, after) = rest.split_once(']').ok_or(invalid)?;
        if addr.is_empty()
            || !addr
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
        {
            return Err(invalid.into());
        }
        let port = if after.is_empty() {
            None
        } else if let Some(p) = after.strip_prefix(':') {
            Some(validate_port(p, invalid)?)
        } else {
            return Err(invalid.into());
        };
        return Ok((addr.to_owned(), port));
    }

    let (host, port) = match host_port.split_once(':') {
        Some((h, p)) => (h, Some(validate_port(p, invalid)?)),
        None => (host_port, None),
    };
    if host.is_empty()
        || host.starts_with('-')
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(invalid.into());
    }
    Ok((host.to_owned(), port))
}

fn validate_port(raw: &str, invalid: &str) -> Result<String, String> {
    let parsed: u16 = raw.parse().map_err(|_| invalid)?;
    if parsed == 0 {
        return Err(invalid.into());
    }
    Ok(parsed.to_string())
}

fn parse_ssh_args(uri: &str) -> Result<(String, Vec<String>), String> {
    const INVALID: &str = "Use ssh://[user@]host[:port] without credentials, path, or query";
    let dest = parse_ssh_destination(uri)?;
    let rest = uri.strip_prefix("ssh://").ok_or(INVALID)?;
    let host_port = rest.split_once('@').map_or(rest, |(_, hp)| hp);
    let (_, port) = split_host_port(host_port, INVALID)?;
    let mut args = vec![
        "-tt".to_owned(),
        "-o".to_owned(),
        "StrictHostKeyChecking=yes".to_owned(),
        "-o".to_owned(),
        "ConnectTimeout=10".to_owned(),
        "-o".to_owned(),
        "ServerAliveInterval=30".to_owned(),
        "-o".to_owned(),
        "ServerAliveCountMax=3".to_owned(),
    ];
    if let Some(port) = port {
        args.push("-p".to_owned());
        args.push(port);
    }
    args.push("--".to_owned());
    args.push(dest.clone());
    Ok((dest, args))
}

fn local_shell_config(workdir: Option<PathBuf>) -> (String, PtyConfig) {
    #[cfg(unix)]
    {
        let program = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if cfg!(target_os = "macos") && std::path::Path::new("/bin/zsh").exists() {
                    "/bin/zsh".to_owned()
                } else {
                    "/bin/sh".to_owned()
                }
            });
        let base = std::path::Path::new(&program)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("sh");
        let args = if matches!(
            base,
            "zsh" | "bash" | "fish" | "sh" | "ksh" | "dash" | "ash" | "nu"
        ) {
            vec!["-l".to_owned()]
        } else {
            Vec::new()
        };
        let cwd = workdir
            .filter(|p| p.is_dir())
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from));
        (
            format!("local · {base}"),
            PtyConfig {
                program: Some(program),
                args,
                working_directory: cwd,
                env: Vec::new(),
            },
        )
    }
    #[cfg(windows)]
    {
        let cwd = workdir
            .filter(|p| p.is_dir())
            .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from));
        (
            "local".to_owned(),
            PtyConfig {
                program: None,
                args: Vec::new(),
                working_directory: cwd,
                env: Vec::new(),
            },
        )
    }
}

struct FakeHostShell {
    terminal: Terminal,
    host_name: String,
    is_ssh: bool,
    workdir: String,
    line: Vec<u8>,
    ended: Option<String>,
}

impl FakeHostShell {
    fn new(
        cols: u16,
        rows: u16,
        host_name: String,
        is_ssh: bool,
        workdir: Option<PathBuf>,
    ) -> Self {
        let mut terminal = Terminal::new(cols, rows);
        let workdir = workdir.map(|p| p.display().to_string()).unwrap_or_else(|| {
            if is_ssh {
                "/srv/stacks".into()
            } else {
                "~/dockyard".into()
            }
        });
        let banner = if is_ssh {
            format!("Simulated SSH session to {host_name}. Type 'help' for available commands.\r\n")
        } else {
            "Simulated local host shell. Type 'help' for available commands.\r\n".to_owned()
        };
        terminal.feed(banner.as_bytes());
        let shell = Self {
            terminal,
            host_name,
            is_ssh,
            workdir,
            line: Vec::new(),
            ended: None,
        };
        let prompt = shell.prompt();
        let mut shell = shell;
        shell.terminal.feed(prompt.as_bytes());
        shell
    }

    fn label(&self) -> String {
        if self.is_ssh {
            format!("ssh {}", self.host_name)
        } else {
            "local".to_owned()
        }
    }

    fn prompt(&self) -> String {
        format!("dockyard@{}:{}$ ", self.host_name, self.workdir)
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.terminal.resize(cols, rows);
    }

    fn input(&mut self, bytes: &[u8]) {
        if self.ended.is_some() {
            return;
        }
        let mut out = Vec::new();
        for &byte in bytes {
            match byte {
                0x03 => {
                    out.extend_from_slice(b"^C\r\n");
                    self.line.clear();
                    out.extend_from_slice(self.prompt().as_bytes());
                }
                0x04 if self.line.is_empty() => {
                    out.extend_from_slice(b"logout\r\n");
                    self.ended = Some("Shell exited".into());
                    break;
                }
                0x7f | 0x08 => {
                    if self.line.pop().is_some() {
                        out.extend_from_slice(b"\x08 \x08");
                    }
                }
                b'\r' | b'\n' => {
                    out.extend_from_slice(b"\r\n");
                    let cmd = String::from_utf8_lossy(&self.line).trim().to_owned();
                    self.line.clear();
                    if cmd == "exit" {
                        out.extend_from_slice(b"logout\r\n");
                        self.ended = Some("Shell exited".into());
                        break;
                    }
                    match cmd.as_str() {
                        "" => {}
                        "help" => out.extend_from_slice(
                            b"Simulated commands: help, hostname, whoami, pwd, ls, uname, uname -a, uptime, docker ps, docker info, clear, exit\r\n",
                        ),
                        "hostname" => {
                            out.extend_from_slice(self.host_name.as_bytes());
                            out.extend_from_slice(b"\r\n");
                        }
                        "whoami" => out.extend_from_slice(b"dockyard\r\n"),
                        "pwd" => {
                            out.extend_from_slice(self.workdir.as_bytes());
                            out.extend_from_slice(b"\r\n");
                        }
                        "ls" => out.extend_from_slice(b"compose.yaml  .env  data/\r\n"),
                        "uname" => out.extend_from_slice(b"Linux\r\n"),
                        "uname -a" => out.extend_from_slice(
                            format!("Linux {} 6.8.0-dockyard #1 SMP PREEMPT_DYNAMIC x86_64 GNU/Linux\r\n", self.host_name).as_bytes(),
                        ),
                        "uptime" => out.extend_from_slice(b" 21:00:00 up 14 days,  3:22,  1 user,  load average: 0.12, 0.18, 0.15\r\n"),
                        "docker ps" => out.extend_from_slice(
                            b"CONTAINER ID   IMAGE                  STATUS          NAMES\r\na1b2c3d4e5f6   postgres:16-alpine     Up 3 days       dev-stack-db-1\r\nf6e5d4c3b2a1   redis:7.4-alpine       Up 3 days       dev-stack-redis-1\r\n",
                        ),
                        "docker info" => out.extend_from_slice(
                            format!("Server: Docker Engine 27.3.1 (simulated on {})\r\n", self.host_name).as_bytes(),
                        ),
                        "clear" => out.extend_from_slice(b"\x1b[2J\x1b[H"),
                        _ => {
                            out.extend_from_slice(
                                b"dockyard: command is not available in the simulated shell\r\n",
                            );
                        }
                    }
                    out.extend_from_slice(self.prompt().as_bytes());
                }
                byte if (0x20..=0x7e).contains(&byte) => {
                    self.line.push(byte);
                    out.push(byte);
                }
                _ => {}
            }
        }
        if !out.is_empty() {
            self.terminal.feed(&out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_uri_parser_accepts_valid_and_rejects_unsafe_uris() {
        let (dest, args) = parse_ssh_args("ssh://rocky").unwrap();
        assert_eq!(dest, "rocky");
        assert!(args.starts_with(&["-tt".into()]));
        assert_eq!(args.last().map(String::as_str), Some("rocky"));

        let (dest, args) = parse_ssh_args("ssh://dev@lab.example:2222").unwrap();
        assert_eq!(dest, "dev@lab.example");
        assert!(args.windows(2).any(|w| w == ["-p", "2222"]));
        assert_eq!(args.last().map(String::as_str), Some("dev@lab.example"));

        let (dest, args) = parse_ssh_args("ssh://[::1]:22").unwrap();
        assert_eq!(dest, "::1");
        assert!(args.windows(2).any(|w| w == ["-p", "22"]));

        for bad in [
            "",
            "unix:///var/run/docker.sock",
            "ssh://",
            "ssh://-bad",
            "ssh://-user@rocky",
            "ssh://user:secret@rocky",
            "ssh://rocky:0",
            "ssh://rocky:99999",
            "ssh://rocky/var/run/docker.sock",
            "ssh://rocky?cmd=id",
            "ssh://rocky#frag",
            "ssh://rocky node",
            "ssh://a@b@rocky",
        ] {
            assert!(parse_ssh_args(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn simulated_host_terminal_starts_lazily_and_handles_commands_and_modes() {
        let mut panel = Panel::new(HostContext {
            fake: true,
            endpoint_label: "Staging SSH".into(),
            host_uri: Some("ssh://staging.internal".into()),
            workdir: None,
        });
        assert!(panel.is_idle());

        let _ = panel.ensure_started();
        assert!(panel.is_simulated());
        assert_eq!(panel.mode(), TargetMode::Auto);
        assert!(panel.cells_text().contains("staging.internal"));

        let _ = panel.update(Message::Input(b"hostname\r".to_vec()));
        assert!(panel.cells_text().contains("staging.internal"));

        let _ = panel.update(Message::Input(b"pwd\r".to_vec()));
        assert!(panel.cells_text().contains("/srv/stacks"));

        let _ = panel.update(Message::SetMode(TargetMode::Local));
        assert_eq!(panel.mode(), TargetMode::Local);
        assert!(panel.cells_text().contains("Simulated local host shell"));

        let _ = panel.update(Message::Input(b"help\r".to_vec()));
        assert!(panel.cells_text().contains("docker info"));

        let _ = panel.update(Message::Input(b"clear\r".to_vec()));
        assert!(!panel.cells_text().contains("docker info"));

        let _ = panel.update(Message::Input(b"exit\r".to_vec()));
        assert!(panel.is_ended());

        let _ = panel.update(Message::Restart);
        assert!(!panel.is_ended());
    }
}
