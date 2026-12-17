//! Each tab owns its emulator and stays bound to its original container.
pub(crate) mod screen;
use crate::{
    T, color, lifecycle::can_exec, primary_button_style, secondary_button_style,
    shell::DockerActions,
};
use dockyard_core::{
    Command, CommandEnvelope, CommandId, ConnState, ExecOpts, ExecSessionId as Id, ResourceId,
    ResourceSnapshot, Store,
};
use dockyard_terminal::Terminal;
use iced::{
    Element, Fill,
    widget::{button, canvas, column, container, row, text, text_input},
};
const U: f32 = T.sizes.unit;

/// Default shells offered by the Exec picker after the configured default.
const PICKER_SHELLS: [&str; 3] = ["/bin/sh", "/bin/bash", "/bin/ash"];

#[derive(Clone, Debug)]
pub(crate) enum Message {
    /// Opens a shell with the configured default command and user.
    Open(ResourceId, u64),
    /// Opens a shell with a command line (split on whitespace) and an optional user; `None`
    /// uses the configured default user.
    OpenWith {
        target: ResourceId,
        version: u64,
        command: String,
        user: Option<String>,
    },
    /// Shows or hides the shell menu beside the Exec button.
    ToggleMenu(ResourceId),
    ShowCustom(ResourceId, u64),
    CustomCommand(String),
    CustomUser(String),
    CustomCancel,
    CustomRun,
    Select(Option<Id>),
    Close(Id),
    Input(Id, Vec<u8>),
    Resize(Id, u16, u16),
    Scroll(Id, i32),
}

/// The Exec custom-shell form: a command line and an optional user.
#[derive(Clone, Debug)]
struct Custom {
    target: ResourceId,
    version: u64,
    command: String,
    user: String,
}

struct Tab {
    id: Id,
    target: ResourceId,
    version: u64,
    name: String,
    /// Shell command line used by this session (for the status line).
    shell: String,
    /// Tab label: container name and the shell's program name.
    label: String,
    terminal: Terminal,
    size: (u16, u16),
    opening: Option<CommandId>,
    pending: Vec<CommandId>,
    input_blocked: bool,
    ended: Option<String>,
    warning: Option<String>,
}

impl Tab {
    fn send(&mut self, docker: &DockerActions, cmd: Command) -> Option<CommandId> {
        let id = crate::next_command_id();
        match docker.commands.try_send(CommandEnvelope { id, cmd }) {
            Ok(()) => Some(id),
            Err(error) => {
                self.warning = Some(format!("Command unsent · {error}"));
                None
            }
        }
    }

    fn refresh(&mut self, store: &Store, docker: &DockerActions) {
        if self.ended.is_some() {
            return;
        }
        if let Some(batch) = store.take_exec(self.id) {
            self.terminal.feed(&batch.bytes);
            if let Some(result) = batch.closed {
                self.ended = Some(match result {
                    Ok(()) => "Shell closed".into(),
                    Err(error) => {
                        self.send(docker, Command::ExecClose(self.id));
                        error.to_string()
                    }
                });
                return;
            }
        }
        if let Some(result) = self.opening.and_then(|id| store.command_result(id)) {
            self.opening = None;
            if let Err(error) = result {
                self.ended = Some(error.to_string());
            }
        }
        if store.first_seen_version(&self.target) != Some(self.version)
            || !matches!(
                store.connection(&self.target.backend),
                Some(ConnState::Connected { .. })
            )
        {
            self.ended = Some("Container disconnected".into());
        }
        if self.ended.is_some() {
            store.forget_exec(self.id);
        }
        self.pending.retain(|id| match store.command_result(*id) {
            None => true,
            Some(result) => {
                if let Err(error) = result {
                    self.warning = Some(error.to_string());
                }
                false
            }
        });
    }
}

pub(crate) struct Tabs {
    docker: DockerActions,
    tabs: Vec<Tab>,
    active: Option<Id>,
    /// Command line for new shells, from `settings.exec.default_shell`.
    shell: Vec<String>,
    /// User for new shells, from `settings.exec.user`.
    user: Option<String>,
    /// Container whose Exec shell menu is open.
    menu_for: Option<ResourceId>,
    custom: Option<Custom>,
}

/// Program name of a shell command line, for tab labels (`/bin/bash -l` → `bash`).
fn shell_name(cmd: &[String]) -> &str {
    cmd.first()
        .and_then(|program| program.rsplit('/').next())
        .filter(|name| !name.is_empty())
        .unwrap_or("sh")
}

impl Tabs {
    pub fn new(docker: DockerActions) -> Self {
        Self {
            docker,
            tabs: vec![],
            active: None,
            shell: vec![dockyard_core::DEFAULT_EXEC_SHELL.into()],
            user: None,
            menu_for: None,
            custom: None,
        }
    }

    /// Uses `user` for shells opened after this call (`None` or blank: the image default).
    pub fn set_user(&mut self, user: Option<&str>) {
        self.user = user
            .map(str::trim)
            .filter(|user| !user.is_empty())
            .map(str::to_owned);
    }

    /// Shell command lines offered by the Exec menu: the configured default first, then the
    /// common shells that are not already listed.
    fn shell_choices(&self) -> Vec<String> {
        let mut choices = vec![self.shell.join(" ")];
        for shell in PICKER_SHELLS {
            if !choices.iter().any(|choice| choice == shell) {
                choices.push(shell.to_owned());
            }
        }
        choices
    }

    /// Uses `command` (split on whitespace) for shells opened after this call.
    pub fn set_shell(&mut self, command: &str) {
        let parts: Vec<String> = command.split_whitespace().map(str::to_owned).collect();
        self.shell = if parts.is_empty() {
            vec![dockyard_core::DEFAULT_EXEC_SHELL.into()]
        } else {
            parts
        };
    }
    pub fn showing_shell(&self) -> bool {
        self.active.is_some()
    }
    pub fn show_logs(&mut self) {
        self.active = None;
    }
    pub fn last(&self) -> Option<Id> {
        self.tabs.last().map(|t| t.id)
    }
    pub fn launch(
        &self,
        store: &Store,
        s: &ResourceSnapshot,
        enabled: bool,
        primary: bool,
    ) -> Element<'static, Message> {
        let version = store.first_seen_version(&s.id);
        let ready = enabled && can_exec(s);
        let open = version
            .filter(|_| ready)
            .map(|version| Message::Open(s.id.clone(), version));
        let style = if primary && open.is_some() {
            primary_button_style
        } else {
            secondary_button_style
        };
        let main = button(
            container(
                text("Exec shell")
                    .size(T.fonts.log_size)
                    .font(crate::font_ui_medium()),
            )
            .center_x(Fill)
            .center_y(U * 7.5),
        )
        .padding(0)
        .width(Fill)
        .height(U * 7.5)
        .style(style)
        .on_press_maybe(open);
        let menu = button(
            container(text("▾").size(T.fonts.log_size))
                .center_x(Fill)
                .center_y(U * 7.5),
        )
        .padding(0)
        .width(U * 4.0)
        .height(U * 7.5)
        .style(secondary_button_style)
        .on_press_maybe(
            version
                .filter(|_| ready)
                .map(|_| Message::ToggleMenu(s.id.clone())),
        );
        let mut stack = column![row![main, menu].spacing(U * 0.5).width(Fill)].spacing(U);
        let Some(version) = version.filter(|_| ready) else {
            return stack.into();
        };
        if self.menu_for.as_ref() == Some(&s.id) {
            let mut items = column![].spacing(U * 0.5);
            for choice in self.shell_choices() {
                items = items.push(
                    button(
                        text(choice.clone())
                            .size(T.fonts.log_size)
                            .font(crate::font_code()),
                    )
                    .padding([U * 1.0, U * 2.0])
                    .width(Fill)
                    .style(secondary_button_style)
                    .on_press(Message::OpenWith {
                        target: s.id.clone(),
                        version,
                        command: choice,
                        user: None,
                    }),
                );
            }
            items = items.push(
                button(text("Custom…").size(T.fonts.log_size))
                    .padding([U * 1.0, U * 2.0])
                    .width(Fill)
                    .style(secondary_button_style)
                    .on_press(Message::ShowCustom(s.id.clone(), version)),
            );
            stack = stack.push(items);
        }
        if let Some(custom) = self
            .custom
            .as_ref()
            .filter(|c| c.target == s.id && c.version == version)
        {
            let runnable = !custom.command.trim().is_empty();
            let form = column![
                text_input("/bin/sh -l", &custom.command)
                    .style(crate::filter_style)
                    .size(T.fonts.log_size)
                    .font(crate::font_code())
                    .padding([U * 1.0, U * 2.0])
                    .on_input(Message::CustomCommand)
                    .on_submit(Message::CustomRun),
                text_input("Default user", &custom.user)
                    .style(crate::filter_style)
                    .size(T.fonts.log_size)
                    .padding([U * 1.0, U * 2.0])
                    .on_input(Message::CustomUser)
                    .on_submit(Message::CustomRun),
                row![
                    button(text("Cancel").size(T.fonts.log_size))
                        .padding([U * 1.0, U * 2.0])
                        .style(secondary_button_style)
                        .on_press(Message::CustomCancel),
                    button(text("Open shell").size(T.fonts.log_size))
                        .padding([U * 1.0, U * 2.0])
                        .style(primary_button_style)
                        .on_press_maybe(runnable.then_some(Message::CustomRun)),
                ]
                .spacing(U),
            ]
            .spacing(U * 0.75);
            stack = stack.push(form);
        }
        stack.into()
    }
    pub fn refresh(&mut self, store: &Store) {
        for tab in &mut self.tabs {
            tab.refresh(store, &self.docker);
        }
    }

    pub fn update(
        &mut self,
        msg: Message,
        store: &Store,
        selected: Option<&ResourceId>,
        enabled: bool,
    ) {
        match msg {
            Message::Open(target, version) => {
                let shell = self.shell.clone();
                let user = self.user.clone();
                self.open(store, target, version, shell, user, selected, enabled);
            }
            Message::OpenWith {
                target,
                version,
                command,
                user,
            } => {
                self.menu_for = None;
                self.custom = None;
                let mut shell: Vec<String> =
                    command.split_whitespace().map(str::to_owned).collect();
                if shell.is_empty() {
                    shell = self.shell.clone();
                }
                let user = user.or_else(|| self.user.clone());
                self.open(store, target, version, shell, user, selected, enabled);
            }
            Message::ToggleMenu(id) => {
                self.menu_for = if self.menu_for.as_ref() == Some(&id) {
                    None
                } else {
                    Some(id)
                };
            }
            Message::ShowCustom(target, version) => {
                self.menu_for = None;
                self.custom = Some(Custom {
                    target,
                    version,
                    command: self.shell.join(" "),
                    user: String::new(),
                });
            }
            Message::CustomCommand(value) => {
                if let Some(custom) = &mut self.custom {
                    custom.command = value;
                }
            }
            Message::CustomUser(value) => {
                if let Some(custom) = &mut self.custom {
                    custom.user = value;
                }
            }
            Message::CustomCancel => self.custom = None,
            Message::CustomRun => {
                if let Some(custom) = self.custom.clone()
                    && !custom.command.trim().is_empty()
                {
                    let user = Some(custom.user).filter(|user| !user.trim().is_empty());
                    self.update(
                        Message::OpenWith {
                            target: custom.target,
                            version: custom.version,
                            command: custom.command,
                            user,
                        },
                        store,
                        selected,
                        enabled,
                    );
                }
            }
            Message::Select(id) => {
                self.active = id.filter(|id| self.tabs.iter().any(|t| t.id == *id))
            }
            Message::Close(id) => {
                let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
                    return;
                };
                if tab.ended.is_none()
                    && tab.send(&self.docker, Command::ExecClose(id)).is_none()
                    && !self.docker.commands.is_closed()
                {
                    self.active = Some(id);
                    return;
                }
                store.forget_exec(id);
                self.tabs.retain(|t| t.id != id);
                if self.active == Some(id) {
                    self.active = self.last();
                }
            }
            _ => self.route_session(msg),
        }
    }

    /// Opens a shell session on `target` running `shell` as `user`, if the container is still
    /// selected, running and at the same version.
    #[allow(clippy::too_many_arguments)]
    fn open(
        &mut self,
        store: &Store,
        target: ResourceId,
        version: u64,
        shell: Vec<String>,
        user: Option<String>,
        selected: Option<&ResourceId>,
        enabled: bool,
    ) {
        let Some(snapshot) = store.get(&target) else {
            return;
        };
        if !enabled
            || selected != Some(&target)
            || store.first_seen_version(&target) != Some(version)
            || !can_exec(&snapshot)
        {
            return;
        }
        let id = Id(crate::next_command_id().0);
        let mut tab = Tab {
            id,
            target: target.clone(),
            version,
            label: format!("{} · {}", snapshot.name, shell_name(&shell)),
            shell: shell.join(" "),
            name: snapshot.name,
            terminal: Terminal::new(80, 24),
            size: (0, 0),
            opening: None,
            pending: vec![],
            input_blocked: false,
            ended: None,
            warning: None,
        };
        store.watch_exec(id);
        tab.opening = tab.send(
            &self.docker,
            Command::Exec(
                target,
                ExecOpts {
                    session: id,
                    cmd: shell,
                    tty: true,
                    user,
                },
            ),
        );
        if tab.opening.is_none() {
            store.forget_exec(id);
            tab.ended = tab.warning.take();
        }
        self.tabs.push(tab);
        self.active = Some(id);
    }

    /// Routes keystrokes, resizes and scrolling to the session named by the message.
    fn route_session(&mut self, msg: Message) {
        match msg {
            Message::Input(id, _) | Message::Resize(id, ..) | Message::Scroll(id, _) => {
                let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
                    return;
                };
                if let Message::Scroll(_, lines) = msg {
                    tab.terminal.scroll(lines);
                    return;
                }
                if tab.ended.is_some() || tab.opening.is_some() {
                    return;
                }
                let input = matches!(msg, Message::Input(..));
                let cmd = match msg {
                    Message::Input(_, bytes) => {
                        if tab.input_blocked && bytes != [3] {
                            return;
                        }
                        tab.terminal.bottom();
                        Command::ExecInput(id, bytes)
                    }
                    Message::Resize(_, cols, rows) => {
                        tab.terminal.resize(cols, rows);
                        tab.size = (cols, rows);
                        Command::ExecResize(id, cols, rows)
                    }
                    _ => unreachable!(),
                };
                if let Some(command) = tab.send(&self.docker, cmd) {
                    tab.pending.push(command);
                    if input && tab.input_blocked {
                        tab.input_blocked = false;
                        tab.warning = None;
                    }
                } else if input {
                    // Never let an Enter submit a command with missing keystrokes.
                    tab.input_blocked = true;
                    tab.warning = Some("Input queue full · press Ctrl+C to cancel the line".into());
                }
            }
            _ => {}
        }
    }

    pub fn tab_entries(&self) -> Vec<(Id, &str, bool)> {
        self.tabs
            .iter()
            .map(|tab| (tab.id, tab.label.as_str(), self.active == Some(tab.id)))
            .collect()
    }

    pub fn status(&self, id: Id) -> Option<(String, bool)> {
        let tab = self.tabs.iter().find(|t| t.id == id)?;
        let is_error = tab.ended.is_some() || tab.warning.is_some();
        let status =
            tab.ended
                .as_deref()
                .or(tab.warning.as_deref())
                .unwrap_or(if tab.opening.is_some() {
                    "Opening…"
                } else {
                    "Click terminal to type"
                });
        Some((
            format!(
                "{} · {} · {} · {status}",
                self.docker.endpoint, tab.name, tab.shell
            ),
            is_error,
        ))
    }

    pub fn body(&self, id: Id) -> Option<Element<'_, Message>> {
        let tab = self.tabs.iter().find(|t| t.id == id)?;
        Some(
            container(canvas(screen::Screen(tab)).width(Fill).height(Fill))
                .padding(U * 2.)
                .width(Fill)
                .height(Fill)
                .style(|_| container::Style::default().background(color(T.bg.editor)))
                .into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendEvent, FakeBackend, Health, ResourceKind};
    use tokio::sync::mpsc;
    #[test]
    fn exec_uses_the_configured_shell_command() {
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        let s = backend
            .data()
            .resources
            .iter()
            .find(|s| s.id.kind == ResourceKind::Container && s.health == Health::Healthy)
            .unwrap();
        let store = Store::new(Default::default());
        store.apply(BackendEvent::Connection(
            backend.id(),
            backend.data().connection.clone(),
        ));
        store.apply(BackendEvent::Upsert(s.clone()));
        let version = store.first_seen_version(&s.id).unwrap();
        let (commands, mut rx) = mpsc::channel(4);
        let mut tabs = Tabs::new(DockerActions {
            commands,
            endpoint: "Fixture".into(),
            fake: true,
        });
        tabs.set_shell("  /bin/bash   -l ");
        let open = Message::Open(s.id.clone(), version);
        tabs.update(open.clone(), &store, None, true);
        tabs.update(open, &store, Some(&s.id), true);
        let Command::Exec(_, opts) = rx.try_recv().unwrap().cmd else {
            panic!()
        };
        assert_eq!(opts.cmd, ["/bin/bash", "-l"]);

        tabs.set_shell("   ");
        assert_eq!(tabs.shell, ["/bin/sh"]);
    }

    #[test]
    fn sessions_keep_their_own_input_and_close_on_disconnect() {
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        let s = backend
            .data()
            .resources
            .iter()
            .find(|s| s.id.kind == ResourceKind::Container && s.health == Health::Healthy)
            .unwrap();
        let store = Store::new(Default::default());
        store.apply(BackendEvent::Connection(
            backend.id(),
            backend.data().connection.clone(),
        ));
        store.apply(BackendEvent::Upsert(s.clone()));
        let version = store.first_seen_version(&s.id).unwrap();
        let (commands, mut rx) = mpsc::channel(1);
        let mut tabs = Tabs::new(DockerActions {
            commands,
            endpoint: "Fixture".into(),
            fake: true,
        });
        let open = Message::Open(s.id.clone(), version);
        tabs.update(open.clone(), &store, None, true);
        assert!(rx.try_recv().is_err());
        for prompt in *b"ab" {
            tabs.update(open.clone(), &store, Some(&s.id), true);
            let request = rx.try_recv().unwrap();
            let Command::Exec(target, opts) = request.cmd else {
                panic!()
            };
            assert_eq!(target, s.id);
            assert!(opts.tty);
            assert_eq!(opts.cmd, ["/bin/sh"]);
            store.apply(BackendEvent::ExecOutput(opts.session, vec![prompt]));
            store.apply(BackendEvent::CommandDone(request.id, Ok(())));
            tabs.refresh(&store);
        }
        let first = tabs.tabs[0].id;
        let second = tabs.tabs[1].id;
        assert_ne!(first, second);
        assert_eq!(tabs.tabs[0].terminal.cells().next().unwrap().ch, 'a');
        assert_eq!(tabs.tabs[1].terminal.cells().next().unwrap().ch, 'b');
        let input = |id| Message::Input(id, b"x".to_vec());
        tabs.update(input(first), &store, None, true);
        assert_eq!(
            rx.try_recv().unwrap().cmd,
            Command::ExecInput(first, vec![b'x'])
        );
        tabs.update(input(second), &store, None, true);
        tabs.update(input(second), &store, None, true);
        assert_eq!(
            rx.try_recv().unwrap().cmd,
            Command::ExecInput(second, vec![b'x'])
        );
        tabs.update(Message::Input(second, vec![13]), &store, None, true);
        assert!(rx.try_recv().is_err());
        tabs.update(Message::Close(second), &store, None, true);
        assert_eq!(rx.try_recv().unwrap().cmd, Command::ExecClose(second));
        assert_eq!(tabs.active, Some(first));
        store.apply(BackendEvent::Removed(s.id.clone()));
        store.apply(BackendEvent::Upsert(s.clone()));
        tabs.refresh(&store);
        assert!(tabs.tabs[0].ended.is_some());
        tabs.update(open, &store, Some(&s.id), true);
        tabs.update(input(first), &store, None, true);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn exec_picker_and_custom_form_dispatch_chosen_command_and_user() {
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        let s = backend
            .data()
            .resources
            .iter()
            .find(|s| s.id.kind == ResourceKind::Container && s.health == Health::Healthy)
            .unwrap();
        let store = Store::new(Default::default());
        store.apply(BackendEvent::Connection(
            backend.id(),
            backend.data().connection.clone(),
        ));
        store.apply(BackendEvent::Upsert(s.clone()));
        let version = store.first_seen_version(&s.id).unwrap();
        let (commands, mut rx) = mpsc::channel(8);
        let mut tabs = Tabs::new(DockerActions {
            commands,
            endpoint: "Fixture".into(),
            fake: true,
        });
        tabs.set_user(Some("  root "));
        let selected = Some(&s.id);
        let exec_of = |rx: &mut mpsc::Receiver<CommandEnvelope>| match rx.try_recv().unwrap().cmd {
            Command::Exec(_, opts) => opts,
            other => panic!("unexpected {other:?}"),
        };

        // Picker choice: explicit command, configured user.
        tabs.update(Message::ToggleMenu(s.id.clone()), &store, selected, true);
        assert_eq!(tabs.menu_for.as_ref(), Some(&s.id));
        tabs.update(
            Message::OpenWith {
                target: s.id.clone(),
                version,
                command: "/bin/bash -l".into(),
                user: None,
            },
            &store,
            selected,
            true,
        );
        assert_eq!(tabs.menu_for, None);
        let opts = exec_of(&mut rx);
        assert_eq!(opts.cmd, ["/bin/bash", "-l"]);
        assert_eq!(opts.user.as_deref(), Some("root"));
        assert_eq!(tabs.tab_entries()[0].1, format!("{} · bash", s.name));

        // Custom form: blank user falls back to the configured user.
        tabs.update(
            Message::ShowCustom(s.id.clone(), version),
            &store,
            selected,
            true,
        );
        tabs.update(
            Message::CustomCommand("/bin/ash".into()),
            &store,
            selected,
            true,
        );
        tabs.update(Message::CustomUser("  ".into()), &store, selected, true);
        tabs.update(Message::CustomRun, &store, selected, true);
        let opts = exec_of(&mut rx);
        assert_eq!(opts.cmd, ["/bin/ash"]);
        assert_eq!(opts.user.as_deref(), Some("root"));
        assert!(tabs.custom.is_none());

        // Custom form with an explicit user; an empty command is not run.
        tabs.update(
            Message::ShowCustom(s.id.clone(), version),
            &store,
            selected,
            true,
        );
        tabs.update(Message::CustomCommand("  ".into()), &store, selected, true);
        tabs.update(Message::CustomRun, &store, selected, true);
        assert!(rx.try_recv().is_err());
        tabs.update(
            Message::CustomCommand("/bin/sh".into()),
            &store,
            selected,
            true,
        );
        tabs.update(
            Message::CustomUser("postgres".into()),
            &store,
            selected,
            true,
        );
        tabs.update(Message::CustomRun, &store, selected, true);
        let opts = exec_of(&mut rx);
        assert_eq!(opts.cmd, ["/bin/sh"]);
        assert_eq!(opts.user.as_deref(), Some("postgres"));

        // Nothing opens for an unselected container.
        tabs.update(
            Message::OpenWith {
                target: s.id.clone(),
                version,
                command: "/bin/sh".into(),
                user: None,
            },
            &store,
            None,
            true,
        );
        assert!(rx.try_recv().is_err());
    }
}
