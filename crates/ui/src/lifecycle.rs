//! Confirm actions against the exact container shown in the inspector.
use crate::{
    T, color, danger_button_style, font_ui_medium, font_ui_semibold, primary_button_style,
    secondary_button_style, shell::DockerActions,
};
use dockyard_core::{
    Command, CommandEnvelope, CommandId, ConnState, Health, RemoveOpts, ResourceId, ResourceKind,
    ResourceSnapshot, Store,
};
use iced::{
    Element, Fill,
    widget::{Space, button, checkbox, column, container, row, text, text_input},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Start,
    Stop,
    Restart,
    Pause,
    Unpause,
    Remove,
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

fn small<'a>(label: impl Into<String>) -> iced::widget::Text<'a> {
    text(label.into()).size(T.fonts.log_size)
}

pub(crate) fn can_exec(s: &ResourceSnapshot) -> bool {
    running_state(s) == Some(true) && s.health != Health::Restarting
}

/// A container frozen with `docker pause`. Docker keeps it `running`, so this is checked first.
pub(crate) fn is_paused(s: &ResourceSnapshot) -> bool {
    s.id.kind == ResourceKind::Container
        && (s.detail["status"].as_str() == Some("paused") || s.detail["paused"] == true)
}

/// Running, paused or restarting: removing such a container needs `Force`.
pub(crate) fn is_active(s: &ResourceSnapshot) -> bool {
    running_state(s) == Some(true) || is_paused(s) || s.health == Health::Restarting
}

impl Action {
    /// Non-destructive actions that the `confirm_destructive` preference may run without asking.
    /// Remove always asks.
    fn skippable(self) -> bool {
        matches!(
            self,
            Action::Start | Action::Stop | Action::Restart | Action::Pause | Action::Unpause
        )
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Stop => "Stop",
            Self::Restart => "Restart",
            Self::Pause => "Pause",
            Self::Unpause => "Unpause",
            Self::Remove => "Remove",
        }
    }
    pub(crate) fn available(self, s: &ResourceSnapshot) -> bool {
        if s.id.kind != ResourceKind::Container {
            return false;
        }
        match self {
            Self::Unpause => return is_paused(s),
            Self::Remove => return s.detail["status"].as_str() != Some("removing"),
            _ => {}
        }
        let Some(running) = running_state(s) else {
            return false;
        };
        match self {
            Self::Start => !running && matches!(s.health, Health::Exited { .. } | Health::Starting),
            Self::Stop => running || s.health == Health::Restarting,
            Self::Restart => running && s.health != Health::Restarting,
            Self::Pause => running && s.health != Health::Restarting,
            Self::Unpause | Self::Remove => false,
        }
    }
    fn command(self, r: &Request) -> Command {
        let id = r.id.clone();
        match self {
            Self::Start => Command::Start(id),
            Self::Stop => Command::Stop(id),
            Self::Restart => Command::Restart(id),
            Self::Pause => Command::Pause(id),
            Self::Unpause => Command::Unpause(id),
            Self::Remove => Command::RemoveResource(id, r.remove),
        }
    }
}

pub(crate) fn request(action: Action, store: &Store, s: &ResourceSnapshot) -> Option<Request> {
    let version = store.first_seen_version(&s.id)?;
    action
        .available(s)
        .then(|| Request::new(action, s, version))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Request {
    action: Action,
    id: ResourceId,
    name: String,
    version: u64,
    /// Only meaningful for `Action::Remove`. Force starts auto-checked for active containers.
    remove: RemoveOpts,
}

impl Request {
    fn new(action: Action, s: &ResourceSnapshot, version: u64) -> Self {
        Self {
            action,
            id: s.id.clone(),
            name: s.name.clone(),
            version,
            remove: RemoveOpts {
                force: is_active(s),
                volumes: false,
            },
        }
    }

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
    SetForce(bool),
    SetVolumes(bool),
    TypedName(String),
}

pub(crate) struct Controls {
    docker: DockerActions,
    production: bool,
    confirmation: Option<Request>,
    typed: String,
    pending: Option<CommandId>,
    feedback: Option<(ResourceId, String, bool)>,
}

impl Controls {
    pub fn new(docker: DockerActions) -> Self {
        Self {
            docker,
            production: false,
            confirmation: None,
            typed: String::new(),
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

    #[cfg(test)]
    pub(crate) fn confirmation(&self) -> Option<&Request> {
        self.confirmation.as_ref()
    }

    /// Production asks for the typed name only while the Settings preference requires it.
    fn typed_required(&self) -> bool {
        self.production && crate::prefs::typed_confirm_on_production()
    }

    /// Remove needs Force while the container is active and, on Production, the typed name.
    fn confirm_ready(&self, r: &Request, store: &Store) -> bool {
        if r.action != Action::Remove {
            return true;
        }
        let Some(s) = store.get(&r.id) else {
            return false;
        };
        (!is_active(&s) || r.remove.force) && (!self.typed_required() || self.typed == r.name)
    }

    pub fn refresh(&mut self, store: &Store, selected: Option<&ResourceId>) {
        self.confirmation = self
            .confirmation
            .take()
            .filter(|r| r.current(store, selected));
        if self.confirmation.is_none() {
            self.typed.clear();
        }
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
            self.typed.clear();
            return;
        }
        if !enabled || self.busy() {
            return;
        }
        match message {
            Message::Ask(r) if r.current(store, selected) => {
                if crate::prefs::needs_confirmation(self.production, r.action.skippable()) {
                    self.confirmation = Some(r);
                    self.typed.clear();
                    self.feedback = None;
                } else {
                    self.feedback = None;
                    self.dispatch(r, store, selected);
                }
            }
            Message::SetForce(force) => {
                if let Some(r) = &mut self.confirmation {
                    r.remove.force = force;
                }
            }
            Message::SetVolumes(volumes) => {
                if let Some(r) = &mut self.confirmation {
                    r.remove.volumes = volumes;
                }
            }
            Message::TypedName(typed) => {
                if self.confirmation.is_some() {
                    self.typed = typed;
                }
            }
            Message::Confirm(r)
                if self.confirmation.as_ref() == Some(&r) && self.confirm_ready(&r, store) =>
            {
                self.confirmation = None;
                self.typed.clear();
                self.dispatch(r, store, selected);
            }
            _ => {}
        }
    }

    /// Sends a request that is confirmed or skipped past confirmation. Stale targets are dropped.
    fn dispatch(&mut self, r: Request, store: &Store, selected: Option<&ResourceId>) {
        if !r.current(store, selected) {
            return;
        }
        let id = crate::next_command_id();
        let cmd = r.action.command(&r);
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
            let is_remove = r.action == Action::Remove;
            let is_interrupt = matches!(r.action, Action::Stop | Action::Restart);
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
                    } else if is_interrupt || is_remove {
                        T.text.warn_card_title
                    } else {
                        T.text.primary
                    })),
            ]
            .spacing(u * 1.5);
            let text_color = if self.production {
                T.text.primary
            } else {
                T.text.warn_card_text
            };
            if is_interrupt {
                card_col = card_col.push(small("This interrupts running processes.").color(color(
                    if self.production {
                        T.text.primary
                    } else {
                        T.text.warn_card_text
                    },
                )));
            }
            let mut hint = None;
            if is_remove {
                card_col = card_col.push(
                    small("Deletes the container and its writable layer.").color(color(text_color)),
                );
                card_col = card_col.push(
                    checkbox(r.remove.force)
                        .label("Force (stop if running)")
                        .on_toggle(move |v| map(Message::SetForce(v)))
                        .style(crate::checkbox_style)
                        .size(14.0)
                        .text_size(T.fonts.log_size),
                );
                card_col = card_col.push(
                    checkbox(r.remove.volumes)
                        .label("Remove anonymous volumes")
                        .on_toggle(move |v| map(Message::SetVolumes(v)))
                        .style(crate::checkbox_style)
                        .size(14.0)
                        .text_size(T.fonts.log_size),
                );
                if is_active(s) && !r.remove.force {
                    hint = Some("Stop the container or check Force".to_owned());
                }
                if self.typed_required() {
                    card_col = card_col.push(
                        column![
                            small(format!("Type \"{}\" to confirm removal", r.name))
                                .font(font_ui_semibold())
                                .color(color(T.text.error)),
                            text_input(&r.name, &self.typed)
                                .on_input(move |v| map(Message::TypedName(v)))
                                .style(crate::filter_style)
                                .size(T.fonts.log_size)
                                .padding([u, u * 2.0])
                                .width(Fill),
                        ]
                        .spacing(u * 0.75),
                    );
                }
            }
            let ready = enabled && self.confirm_ready(r, store);
            if let Some(hint) = hint {
                card_col = card_col.push(small(hint).color(color(T.text.warn_card_text)));
            }
            let confirm_style =
                if self.production || matches!(r.action, Action::Stop | Action::Remove) {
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
            .on_press_maybe(ready.then(|| map(Message::Confirm(r.clone()))));
            let cancel_btn = button(container(small("Cancel")).center_x(Fill).center_y(u * 7.0))
                .padding(0)
                .width(Fill)
                .height(u * 7.0)
                .style(secondary_button_style)
                .on_press(map(Message::Cancel));
            card_col = card_col.push(row![confirm_btn, cancel_btn].spacing(u * 1.5));
            let bg = if self.production {
                T.bg.error
            } else if is_interrupt || is_remove {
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
                    .map(|version| map(Message::Ask(Request::new(action, s, version))));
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
            let pause_action = if is_paused(s) {
                Action::Unpause
            } else {
                Action::Pause
            };
            let mut action_btns: Vec<Element<'a, M>> = Vec::with_capacity(6);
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
            action_btns.push(action_btn(pause_action, false, false));
            action_btns.push(action_btn(Action::Remove, false, true));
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
            remove: RemoveOpts::default(),
        };
        let (commands, rx) = mpsc::channel(1);
        let controls = Controls::new(DockerActions {
            commands,
            endpoint: "Fixture".into(),
            fake: true,
        });
        (store, controls, rx, r)
    }

    fn remove_request(store: &Store, id: &ResourceId) -> Request {
        let s = store.get(id).unwrap();
        request(Action::Remove, store, &s).unwrap()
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

    #[test]
    fn pause_and_unpause_transition_with_container_state() {
        let (store, _, _, r) = fixture();
        let mut s = store.get(&r.id).unwrap();
        s.detail["running"] = true.into();
        assert!(Action::Pause.available(&s) && !Action::Unpause.available(&s));
        s.detail["status"] = "paused".into();
        s.detail["paused"] = true.into();
        assert!(!Action::Pause.available(&s) && Action::Unpause.available(&s));
        assert!(!Action::Start.available(&s) && !Action::Stop.available(&s));
        assert!(!Action::Restart.available(&s));
        assert!(Action::Remove.available(&s));
        s.detail["status"] = "removing".into();
        assert!(!Action::Remove.available(&s));
    }

    #[test]
    fn remove_needs_force_while_active_and_dispatches_options() {
        let (store, mut controls, mut rx, _) = fixture();
        let target = store.by_kind(&store.backends()[0], ResourceKind::Container)[0].clone();
        let id = Some(&target);
        let r = remove_request(&store, &target);
        assert!(r.remove.force, "active containers start with Force checked");
        controls.update(Message::Ask(r.clone()), &store, id, true);
        assert!(controls.has_confirmation());
        controls.update(Message::SetForce(false), &store, id, true);
        let unforced = controls.confirmation.clone().unwrap();
        assert!(!controls.confirm_ready(&unforced, &store));
        controls.update(Message::Confirm(unforced), &store, id, true);
        assert!(rx.try_recv().is_err());
        assert!(
            controls.has_confirmation(),
            "blocked confirm keeps the card"
        );
        controls.update(Message::SetForce(true), &store, id, true);
        controls.update(Message::SetVolumes(true), &store, id, true);
        let ready = controls.confirmation.clone().unwrap();
        controls.update(Message::Confirm(ready), &store, id, true);
        let command = rx.try_recv().unwrap();
        assert_eq!(
            command.cmd,
            Command::RemoveResource(
                target.clone(),
                RemoveOpts {
                    force: true,
                    volumes: true
                }
            )
        );
    }

    #[test]
    fn remove_is_never_dispatched_without_confirm_and_stale_remove_drops() {
        let (store, mut controls, mut rx, _) = fixture();
        let target = store.by_kind(&store.backends()[0], ResourceKind::Container)[0].clone();
        let id = Some(&target);
        let r = remove_request(&store, &target);
        controls.update(Message::Ask(r), &store, id, true);
        assert!(rx.try_recv().is_err());
        store.apply(BackendEvent::Removed(target.clone()));
        controls.refresh(&store, id);
        assert!(!controls.has_confirmation());
    }

    #[test]
    fn production_remove_requires_typed_container_name() {
        let (store, mut controls, mut rx, _) = fixture();
        let target = store.by_kind(&store.backends()[0], ResourceKind::Container)[0].clone();
        let id = Some(&target);
        controls.set_production(true);
        let r = remove_request(&store, &target);
        controls.update(Message::Ask(r), &store, id, true);
        let r = controls.confirmation.clone().unwrap();
        controls.update(Message::Confirm(r.clone()), &store, id, true);
        assert!(rx.try_recv().is_err());
        controls.update(Message::TypedName("wrong".into()), &store, id, true);
        assert!(!controls.confirm_ready(&r, &store));
        controls.update(Message::TypedName(r.name.clone()), &store, id, true);
        controls.update(Message::Confirm(r), &store, id, true);
        assert!(matches!(
            rx.try_recv().unwrap().cmd,
            Command::RemoveResource(..)
        ));
    }

    #[test]
    fn read_only_or_disconnected_never_asks_for_remove() {
        let (store, mut controls, _, _) = fixture();
        let target = store.by_kind(&store.backends()[0], ResourceKind::Container)[0].clone();
        let r = remove_request(&store, &target);
        controls.update(Message::Ask(r), &store, Some(&target), false);
        assert!(!controls.has_confirmation());
    }

    #[test]
    fn confirm_off_skips_stop_on_non_production_but_never_remove() {
        let (store, mut controls, mut rx, r) = fixture();
        let id = Some(&r.id);
        let mut settings = dockyard_core::Settings::default();
        settings.safety.confirm_destructive = false;
        crate::prefs::apply(&settings);

        controls.update(Message::Ask(r.clone()), &store, id, true);
        assert!(controls.confirmation().is_none());
        let stop = rx.try_recv().unwrap();
        assert_eq!(stop.cmd, Command::Stop(r.id.clone()));
        store.apply(BackendEvent::CommandDone(stop.id, Ok(())));
        controls.refresh(&store, id);

        let remove = remove_request(&store, &r.id);
        controls.update(Message::Ask(remove.clone()), &store, id, true);
        assert!(controls.confirmation().is_some());
        assert!(rx.try_recv().is_err());
        crate::prefs::apply(&dockyard_core::Settings::default());
    }

    #[test]
    fn typed_confirmation_preference_controls_production_remove_typing() {
        let (store, mut controls, mut rx, r) = fixture();
        let id = Some(&r.id);
        controls.set_production(true);
        let remove = remove_request(&store, &r.id);

        // Typed confirmation on (default): Production Remove waits for the typed name.
        controls.update(Message::Ask(remove.clone()), &store, id, true);
        controls.update(Message::SetForce(true), &store, id, true);
        controls.update(Message::Confirm(remove.clone()), &store, id, true);
        assert!(rx.try_recv().is_err());

        // Typed confirmation off: the tinted confirmation alone is enough.
        let mut settings = dockyard_core::Settings::default();
        settings.safety.typed_confirm_on_production = false;
        crate::prefs::apply(&settings);
        controls.update(Message::Confirm(remove.clone()), &store, id, true);
        assert!(rx.try_recv().is_ok());
        crate::prefs::apply(&dockyard_core::Settings::default());
    }
}
