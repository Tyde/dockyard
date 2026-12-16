//! Confirm actions against the exact container shown in the inspector.
use crate::{
    T, color, danger_button_style, font_ui_medium, font_ui_semibold, primary_button_style,
    secondary_button_style, shell::DockerActions,
};
use dockyard_core::{
    Command, CommandEnvelope, CommandId, ConnState, Health, ResourceId, ResourceKind,
    ResourceSnapshot, Store,
};
use iced::{
    Element, Fill,
    widget::{Space, button, column, container, row, text},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Start,
    Stop,
    Restart,
}

fn running_state(s: &ResourceSnapshot) -> Option<bool> {
    if s.id.kind != ResourceKind::Container
        || matches!(
            s.detail["status"].as_str(),
            Some("dead" | "removing" | "paused")
        )
    {
        return None;
    }
    Some(s.detail["running"].as_bool().unwrap_or(matches!(
        s.health,
        Health::Running | Health::Healthy | Health::Starting | Health::Degraded { .. }
    )))
}

pub(crate) fn can_exec(s: &ResourceSnapshot) -> bool {
    running_state(s) == Some(true) && s.health != Health::Restarting
}

impl Action {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Stop => "Stop",
            Self::Restart => "Restart",
        }
    }
    pub(crate) fn available(self, s: &ResourceSnapshot) -> bool {
        let Some(running) = running_state(s) else {
            return false;
        };
        match self {
            Self::Start => !running && matches!(s.health, Health::Exited { .. } | Health::Starting),
            Self::Stop => running || s.health == Health::Restarting,
            Self::Restart => running && s.health != Health::Restarting,
        }
    }
    fn command(self, id: ResourceId) -> Command {
        match self {
            Self::Start => Command::Start(id),
            Self::Stop => Command::Stop(id),
            Self::Restart => Command::Restart(id),
        }
    }
}

pub(crate) fn request(action: Action, store: &Store, s: &ResourceSnapshot) -> Option<Request> {
    let version = store.first_seen_version(&s.id)?;
    action.available(s).then(|| Request {
        action,
        id: s.id.clone(),
        name: s.name.clone(),
        version,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Request {
    action: Action,
    id: ResourceId,
    name: String,
    version: u64,
}

impl Request {
    fn current(&self, store: &Store, selected: Option<&ResourceId>) -> bool {
        selected == Some(&self.id)
            && matches!(
                store.connection(&self.id.backend),
                Some(ConnState::Connected { .. })
            )
            && store.first_seen_version(&self.id) == Some(self.version)
            && store
                .get(&self.id)
                .is_some_and(|s| s.name == self.name && self.action.available(&s))
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Ask(Request),
    Confirm(Request),
    Cancel,
}

pub(crate) struct Controls {
    docker: DockerActions,
    production: bool,
    confirmation: Option<Request>,
    pending: Option<CommandId>,
    feedback: Option<(ResourceId, String, bool)>,
}

impl Controls {
    pub fn new(docker: DockerActions) -> Self {
        Self {
            docker,
            production: false,
            confirmation: None,
            pending: None,
            feedback: None,
        }
    }

    pub fn set_production(&mut self, production: bool) {
        self.production = production;
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn has_confirmation(&self) -> bool {
        self.confirmation.is_some()
    }

    pub fn refresh(&mut self, store: &Store, selected: Option<&ResourceId>) {
        self.confirmation = self
            .confirmation
            .take()
            .filter(|r| r.current(store, selected));
        if let Some(result) = self.pending.and_then(|id| store.command_result(id)) {
            self.pending = None;
            if let Some((_, label, failed)) = &mut self.feedback {
                match result {
                    Ok(()) => label.push_str(" · completed"),
                    Err(error) => {
                        *failed = true;
                        label.push_str(&format!(" · {error}"));
                    }
                }
            }
        }
        if !self.busy()
            && self
                .feedback
                .as_ref()
                .is_some_and(|(id, _, _)| Some(id) != selected)
        {
            self.feedback = None;
        }
    }

    pub fn update(
        &mut self,
        message: Message,
        store: &Store,
        selected: Option<&ResourceId>,
        enabled: bool,
    ) {
        if matches!(message, Message::Cancel) {
            self.confirmation = None;
            return;
        }
        if !enabled || self.busy() {
            return;
        }
        match message {
            Message::Ask(r) if r.current(store, selected) => {
                self.confirmation = Some(r);
                self.feedback = None;
            }
            Message::Confirm(r) if self.confirmation.as_ref() == Some(&r) => {
                self.confirmation = None;
                if !r.current(store, selected) {
                    return;
                }
                let id = crate::next_command_id();
                let cmd = r.action.command(r.id.clone());
                let label = format!("{} {}", r.action.label(), r.name);
                self.feedback = Some(
                    match self.docker.commands.try_send(CommandEnvelope { id, cmd }) {
                        Ok(()) => {
                            self.pending = Some(id);
                            (r.id, label, false)
                        }
                        Err(err) => (r.id, format!("Could not send request · {err}"), true),
                    },
                );
            }
            _ => {}
        }
    }

    pub fn view<'a, M: Clone + 'a>(
        &self,
        store: &Store,
        s: &ResourceSnapshot,
        enabled: bool,
        launch: Option<Element<'a, M>>,
        extra: Option<Element<'a, M>>,
        map: fn(Message) -> M,
    ) -> Element<'a, M> {
        let u = T.sizes.unit;
        let small = |label| text(label).size(T.fonts.log_size);
        let mut body = column![].spacing(u * 2.);
        if let Some(r) = &self.confirmation
            && r.id == s.id
        {
            let question = format!(
                "{} {} on {}?",
                r.action.label(),
                r.name,
                self.docker.endpoint
            );
            let is_interrupt = r.action != Action::Start;
            let mut card_col = column![
                self.production.then(|| {
                    small("Production host")
                        .font(font_ui_semibold())
                        .color(color(T.text.error))
                }),
                text(question)
                    .size(T.fonts.log_size)
                    .font(font_ui_semibold())
                    .color(color(if self.production {
                        T.text.error
                    } else if is_interrupt {
                        T.text.warn_card_title
                    } else {
                        T.text.primary
                    })),
            ]
            .spacing(u * 1.5);
            if is_interrupt {
                card_col = card_col.push(small("This interrupts running processes.").color(color(
                    if self.production {
                        T.text.primary
                    } else {
                        T.text.warn_card_text
                    },
                )));
            }
            let confirm_style = if self.production || r.action == Action::Stop {
                danger_button_style
            } else {
                primary_button_style
            };
            let confirm_btn = button(
                container(small("Confirm").font(font_ui_medium()))
                    .center_x(Fill)
                    .center_y(u * 7.0),
            )
            .padding(0)
            .width(Fill)
            .height(u * 7.0)
            .style(confirm_style)
            .on_press_maybe(enabled.then(|| map(Message::Confirm(r.clone()))));
            let cancel_btn = button(container(small("Cancel")).center_x(Fill).center_y(u * 7.0))
                .padding(0)
                .width(Fill)
                .height(u * 7.0)
                .style(secondary_button_style)
                .on_press(map(Message::Cancel));
            card_col = card_col.push(row![confirm_btn, cancel_btn].spacing(u * 1.5));
            let bg = if self.production {
                T.bg.error
            } else if is_interrupt {
                T.bg.warn
            } else {
                T.bg.hover
            };
            let border = if self.production {
                iced::Border {
                    color: color(T.border.error_hint),
                    width: 1.0,
                    radius: (u * 1.5).into(),
                }
            } else {
                iced::border::rounded(u * 1.5)
            };
            body = body.push(
                container(card_col)
                    .padding(u * 2.5)
                    .width(Fill)
                    .style(move |_| container::Style {
                        background: Some(color(bg).into()),
                        border,
                        ..Default::default()
                    }),
            );
        } else {
            let version = store.first_seen_version(&s.id);
            let action_btn = |action: Action, primary: bool, danger: bool| {
                let request = version
                    .filter(|_| enabled && !self.busy() && action.available(s))
                    .map(|version| {
                        map(Message::Ask(Request {
                            id: s.id.clone(),
                            name: s.name.clone(),
                            action,
                            version,
                        }))
                    });
                let style = if primary {
                    primary_button_style
                } else if danger {
                    danger_button_style
                } else {
                    secondary_button_style
                };
                let label = if primary || danger {
                    small(action.label()).font(font_ui_medium())
                } else {
                    small(action.label())
                };
                button(container(label).center_x(Fill).center_y(u * 7.5))
                    .padding(0)
                    .width(Fill)
                    .height(u * 7.5)
                    .style(style)
                    .on_press_maybe(request)
                    .into()
            };
            let mut action_btns: Vec<Element<'a, M>> = Vec::with_capacity(4);
            if Action::Start.available(s) {
                action_btns.push(action_btn(Action::Start, true, false));
                if let Some(exec) = launch {
                    action_btns.push(exec);
                }
                action_btns.push(action_btn(Action::Restart, false, false));
                action_btns.push(action_btn(Action::Stop, false, false));
            } else if s.health == Health::Restarting {
                action_btns.push(action_btn(Action::Stop, false, true));
                if let Some(exec) = launch {
                    action_btns.push(exec);
                }
                action_btns.push(action_btn(Action::Restart, false, false));
                action_btns.push(action_btn(Action::Start, false, false));
            } else {
                if let Some(exec) = launch {
                    action_btns.push(exec);
                }
                action_btns.push(action_btn(Action::Restart, false, false));
                action_btns.push(action_btn(Action::Stop, false, false));
                action_btns.push(action_btn(Action::Start, false, false));
            }
            if let Some(extra) = extra {
                action_btns.push(extra);
            }
            let mut grid = column![].spacing(u * 1.5);
            let mut iter = action_btns.into_iter();
            while let Some(left) = iter.next() {
                let right = iter
                    .next()
                    .unwrap_or_else(|| Space::new().width(Fill).into());
                grid = grid.push(row![left, right].spacing(u * 1.5));
            }
            body = body.push(grid);
        }
        if let Some((id, label, failed)) = &self.feedback
            && *id == s.id
        {
            let suffix = if self.busy() { " …" } else { "" };
            let status_color = if *failed {
                T.text.error
            } else if !self.busy() && label.ends_with(" · completed") {
                T.status.ok
            } else {
                T.text.secondary
            };
            body = body.push(
                text(format!("{label}{suffix}"))
                    .size(T.fonts.log_size)
                    .color(color(status_color)),
            );
        }
        body.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendError, BackendEvent, FakeBackend};
    use tokio::sync::mpsc;

    fn fixture() -> (Store, Controls, mpsc::Receiver<CommandEnvelope>, Request) {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        let s = backend
            .data()
            .resources
            .iter()
            .find(|s| s.id.kind == ResourceKind::Container && s.health == Health::Healthy)
            .unwrap();
        store.apply(BackendEvent::Connection(
            backend.id(),
            backend.data().connection.clone(),
        ));
        store.apply(BackendEvent::Upsert(s.clone()));
        let r = Request {
            action: Action::Stop,
            id: s.id.clone(),
            name: s.name.clone(),
            version: store.first_seen_version(&s.id).unwrap(),
        };
        let (commands, rx) = mpsc::channel(1);
        let controls = Controls::new(DockerActions {
            commands,
            endpoint: "Fixture".into(),
            fake: true,
        });
        (store, controls, rx, r)
    }

    #[test]
    fn only_confirmed_actions_dispatch_once_and_show_daemon_errors() {
        let (store, mut controls, mut rx, r) = fixture();
        let id = Some(&r.id);
        let ask = Message::Ask(r.clone());
        let confirm = Message::Confirm(r.clone());
        controls.update(ask.clone(), &store, id, true);
        controls.update(Message::Cancel, &store, id, true);
        controls.update(confirm.clone(), &store, id, true);
        assert!(rx.try_recv().is_err());
        controls.update(ask.clone(), &store, id, true);
        controls.update(confirm.clone(), &store, id, false);
        assert!(rx.try_recv().is_err());
        controls.update(confirm.clone(), &store, id, true);
        let command = rx.try_recv().unwrap();
        assert_eq!(command.cmd, Command::Stop(r.id.clone()));
        controls.update(ask, &store, id, true);
        controls.update(confirm, &store, id, true);
        assert!(rx.try_recv().is_err());
        store.apply(BackendEvent::CommandDone(
            command.id,
            Err(BackendError::Failed("permission denied".into())),
        ));
        controls.refresh(&store, id);
        assert!(!controls.busy());
        assert!(
            matches!(controls.feedback, Some((_, label, true)) if label.contains("permission denied"))
        );
    }

    #[test]
    fn stale_confirmation_never_targets_a_replacement_or_another_selection() {
        let (store, mut controls, mut rx, r) = fixture();
        let id = Some(&r.id);
        let ask = Message::Ask(r.clone());
        let confirm = Message::Confirm(r.clone());
        controls.update(ask.clone(), &store, id, true);
        controls.refresh(&store, None);
        controls.update(confirm.clone(), &store, id, true);
        controls.update(ask, &store, id, true);
        let s = store.get(&r.id).unwrap();
        store.apply(BackendEvent::Removed(r.id.clone()));
        store.apply(BackendEvent::Upsert(s));
        controls.update(confirm, &store, id, true);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn availability_follows_engine_state() {
        let (store, _, _, r) = fixture();
        let mut s = store.get(&r.id).unwrap();
        assert!(Action::Restart.available(&s) && Action::Stop.available(&s));
        assert!(!Action::Start.available(&s));
        s.health = Health::Starting;
        s.detail["running"] = false.into();
        assert!(Action::Start.available(&s));
        assert!(!Action::Stop.available(&s) && !Action::Restart.available(&s));
        s.health = Health::Restarting;
        assert!(Action::Stop.available(&s) && !Action::Restart.available(&s));
    }
}
