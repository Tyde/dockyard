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
    widget::{button, canvas, container, text},
};
const U: f32 = T.sizes.unit;

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Open(ResourceId, u64),
    Select(Option<Id>),
    Close(Id),
    Input(Id, Vec<u8>),
    Resize(Id, u16, u16),
    Scroll(Id, i32),
}

struct Tab {
    id: Id,
    target: ResourceId,
    version: u64,
    name: String,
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
}

impl Tabs {
    pub fn new(docker: DockerActions) -> Self {
        Self {
            docker,
            tabs: vec![],
            active: None,
            shell: vec![dockyard_core::DEFAULT_EXEC_SHELL.into()],
        }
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
        let open = store
            .first_seen_version(&s.id)
            .filter(|_| enabled && can_exec(s))
            .map(|version| Message::Open(s.id.clone(), version));
        let style = if primary && open.is_some() {
            primary_button_style
        } else {
            secondary_button_style
        };
        button(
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
        .on_press_maybe(open)
        .into()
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
                            cmd: self.shell.clone(),
                            tty: true,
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
        }
    }

    pub fn tab_entries(&self) -> Vec<(Id, &str, bool)> {
        self.tabs
            .iter()
            .map(|tab| (tab.id, tab.name.as_str(), self.active == Some(tab.id)))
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
                self.docker.endpoint,
                tab.name,
                self.shell.first().map_or("", String::as_str)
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
}
