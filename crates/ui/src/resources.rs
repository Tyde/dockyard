//! Confirmation and feedback for image, volume and network removal and tag untagging in the
//! inspector.
//!
//! Modelled on `lifecycle::Controls`: a request is only confirmable while the store still holds
//! the same resource version, and the command is dispatched exactly once on Confirm. Volumes on
//! Production hosts also require the typed name, like container removal.
use crate::{
    T, color, danger_button_style, filter_style, font_ui_medium, font_ui_semibold, lifecycle,
    primary_button_style, secondary_button_style, shell::DockerActions,
};
use dockyard_core::{
    Command, CommandEnvelope, CommandId, ConnState, RemoveOpts, ResourceId, ResourceKind,
    ResourceSnapshot, Store,
};
use iced::{
    Element, Fill,
    widget::{button, checkbox, column, container, row, text, text_input},
};

/// Networks Docker creates itself. Docker refuses to remove them.
pub(crate) const PREDEFINED_NETWORKS: &[&str] = &["bridge", "host", "none"];

pub(crate) fn is_predefined_network(name: &str) -> bool {
    PREDEFINED_NETWORKS.contains(&name)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    /// `docker rmi` of the image. Force is required while stopped containers still use it.
    Remove { force: bool },
    /// `docker rmi repo:tag` of one reference.
    Untag(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Request {
    id: ResourceId,
    name: String,
    version: u64,
    op: Op,
}

/// Containers that reference an image by one of its tags or by its ID.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Users {
    /// Every container referencing the image.
    pub all: Vec<String>,
    /// The subset whose process is running, paused or restarting.
    pub active: Vec<String>,
}

pub(crate) fn repo_tags(image: &ResourceSnapshot) -> Vec<String> {
    image.detail["repo_tags"]
        .as_array()
        .map(|tags| {
            tags.iter()
                .filter_map(|t| t.as_str().map(str::to_owned))
                .collect()
        })
        .filter(|tags: &Vec<String>| !tags.is_empty())
        .unwrap_or_else(|| {
            image.detail["tag"]
                .as_str()
                .map(|t| vec![t.to_owned()])
                .unwrap_or_default()
        })
}

pub(crate) fn users(store: &Store, image: &ResourceSnapshot) -> Users {
    let tags = repo_tags(image);
    let mut out = Users::default();
    for id in store.by_kind(&image.id.backend, ResourceKind::Container) {
        let Some(container) = store.get(&id) else {
            continue;
        };
        let reference = container.detail["image"].as_str().unwrap_or_default();
        if reference.is_empty() {
            continue;
        }
        let used = reference == image.id.key
            || tags
                .iter()
                .any(|tag| tag == reference || tag.strip_suffix(":latest") == Some(reference));
        if used {
            if lifecycle::is_active(&container) {
                out.active.push(container.name.clone());
            }
            out.all.push(container.name);
        }
    }
    out
}

/// Containers whose snapshot satisfies `uses`, split by whether their process is active.
fn containers_where(
    store: &Store,
    s: &ResourceSnapshot,
    uses: impl Fn(&ResourceSnapshot) -> bool,
) -> Users {
    let mut out = Users::default();
    for id in store.by_kind(&s.id.backend, ResourceKind::Container) {
        let Some(container) = store.get(&id) else {
            continue;
        };
        if !uses(&container) {
            continue;
        }
        if lifecycle::is_active(&container) {
            out.active.push(container.name.clone());
        }
        out.all.push(container.name);
    }
    out
}

/// Comma-separated list in a container's detail, such as `network` or `volumes` sources.
fn csv_detail(s: &ResourceSnapshot, key: &str) -> Vec<String> {
    s.detail[key]
        .as_str()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Network names attached to a container snapshot.
pub(crate) fn container_networks(container: &ResourceSnapshot) -> Vec<String> {
    csv_detail(container, "network")
}

/// Volume names mounted by a container snapshot. Fixture and `--fake` containers record their
/// `src:dst` mounts in `volumes`; live Docker snapshots do not, so the guard relies on the
/// engine refusing the removal and reporting the error.
pub(crate) fn container_volume_sources(container: &ResourceSnapshot) -> Vec<String> {
    container.detail["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .filter_map(|v| v.split(':').next())
        .filter(|src| !src.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(crate) fn volume_users(store: &Store, volume: &ResourceSnapshot) -> Users {
    containers_where(store, volume, |c| {
        container_volume_sources(c).contains(&volume.name)
    })
}

pub(crate) fn network_users(store: &Store, network: &ResourceSnapshot) -> Users {
    containers_where(store, network, |c| {
        container_networks(c).contains(&network.name)
    })
}

/// Containers attached to a network, as snapshots (stopped containers included).
pub(crate) fn attached_containers(
    store: &Store,
    network: &ResourceSnapshot,
) -> Vec<ResourceSnapshot> {
    store
        .by_kind(&network.id.backend, ResourceKind::Container)
        .into_iter()
        .filter_map(|id| store.get(&id))
        .filter(|c| container_networks(c).contains(&network.name))
        .collect()
}

fn names(list: &[String]) -> String {
    const SHOWN: usize = 3;
    let mut out = list
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if list.len() > SHOWN {
        out.push_str(&format!(" +{}", list.len() - SHOWN));
    }
    out
}

fn small<'a>(label: impl Into<String>) -> iced::widget::Text<'a> {
    text(label.into()).size(T.fonts.log_size)
}

/// Builds a removal request for an image, volume or user network that is currently selected.
/// Predefined networks have no removal request; `predefined_network_hint` explains why.
pub(crate) fn request_remove(store: &Store, s: &ResourceSnapshot) -> Option<Request> {
    match s.id.kind {
        ResourceKind::Image | ResourceKind::Volume => {}
        ResourceKind::Network if !is_predefined_network(&s.name) => {}
        _ => return None,
    }
    Some(Request {
        id: s.id.clone(),
        name: s.name.clone(),
        version: store.first_seen_version(&s.id)?,
        op: Op::Remove { force: false },
    })
}

/// Explains why a selected network cannot be removed from the inspector or menu.
pub(crate) fn predefined_network_hint(s: &ResourceSnapshot) -> Option<&'static str> {
    (s.id.kind == ResourceKind::Network && is_predefined_network(&s.name))
        .then_some("Predefined network: Docker keeps it and cannot remove it")
}

/// Builds an untag request for one reference of a selected image.
pub(crate) fn request_untag(store: &Store, s: &ResourceSnapshot, tag: &str) -> Option<Request> {
    (s.id.kind == ResourceKind::Image && repo_tags(s).iter().any(|t| t == tag)).then_some(())?;
    Some(Request {
        id: s.id.clone(),
        name: tag.to_owned(),
        version: store.first_seen_version(&s.id)?,
        op: Op::Untag(tag.to_owned()),
    })
}

impl Request {
    fn command(&self) -> Command {
        match &self.op {
            Op::Remove { force } => Command::RemoveResource(
                self.id.clone(),
                RemoveOpts {
                    force: *force,
                    volumes: false,
                },
            ),
            Op::Untag(tag) => Command::UntagImage(self.id.clone(), tag.clone()),
        }
    }

    fn label(&self) -> String {
        match &self.op {
            Op::Remove { .. } => format!("Remove {}", self.name),
            Op::Untag(tag) => format!("Untag {tag}"),
        }
    }

    /// Whether Confirm may dispatch right now, given the store's current view of the image.
    fn ready(&self, store: &Store) -> bool {
        let Some(image) = store.get(&self.id) else {
            return false;
        };
        match (&self.op, image.id.kind) {
            (_, ResourceKind::Volume) => volume_users(store, &image).all.is_empty(),
            (_, ResourceKind::Network) => {
                !is_predefined_network(&image.name) && network_users(store, &image).all.is_empty()
            }
            (Op::Remove { force }, _) => {
                let users = users(store, &image);
                users.active.is_empty() && (users.all.is_empty() || *force)
            }
            (Op::Untag(_), _) => repo_tags(&image).len() > 1 || users(store, &image).all.is_empty(),
        }
    }

    fn current(&self, store: &Store, selected: Option<&ResourceId>) -> bool {
        selected == Some(&self.id)
            && matches!(
                store.connection(&self.id.backend),
                Some(ConnState::Connected { .. })
            )
            && store.first_seen_version(&self.id) == Some(self.version)
            && store.get(&self.id).is_some_and(|s| {
                s.name == self.name
                    || matches!(&self.op, Op::Untag(tag) if repo_tags(&s).contains(tag))
            })
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Ask(Request),
    SetForce(bool),
    TypedName(String),
    Confirm(Request),
    Cancel,
}

pub(crate) struct Controls {
    docker: DockerActions,
    production: bool,
    /// Typed name for a Production volume removal.
    typed: String,
    confirmation: Option<Request>,
    pending: Option<CommandId>,
    feedback: Option<(ResourceId, String, bool)>,
}

impl Controls {
    pub fn new(docker: DockerActions) -> Self {
        Self {
            docker,
            production: false,
            typed: String::new(),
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
            self.typed.clear();
            return;
        }
        if !enabled || self.busy() {
            return;
        }
        match message {
            Message::Ask(r) if r.current(store, selected) => {
                self.confirmation = Some(r);
                self.typed.clear();
                self.feedback = None;
            }
            Message::TypedName(value) => self.typed = value,
            Message::SetForce(force) => {
                if let Some(Request {
                    op: Op::Remove { force: f },
                    ..
                }) = &mut self.confirmation
                {
                    *f = force;
                }
            }
            Message::Confirm(r)
                if self.confirmation.as_ref() == Some(&r) && self.confirm_ready(&r, store) =>
            {
                self.confirmation = None;
                self.typed.clear();
                if !r.current(store, selected) {
                    return;
                }
                let id = crate::next_command_id();
                let label = r.label();
                let cmd = r.command();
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

    /// Whether Confirm may dispatch: the request is ready, and Production volumes also match the
    /// typed name.
    fn confirm_ready(&self, r: &Request, store: &Store) -> bool {
        r.ready(store)
            && (!self.typed_required() || r.id.kind != ResourceKind::Volume || self.typed == r.name)
    }

    /// Production volume removal asks for the typed name only while the Settings preference
    /// requires it.
    fn typed_required(&self) -> bool {
        self.production && crate::prefs::typed_confirm_on_production()
    }

    /// The confirmation card for `s`, when one is open for it.
    pub fn card<'a, M: Clone + 'a>(
        &self,
        store: &Store,
        s: &ResourceSnapshot,
        enabled: bool,
        map: fn(Message) -> M,
    ) -> Option<Element<'a, M>> {
        let r = self.confirmation.as_ref().filter(|r| r.id == s.id)?;
        let u = T.sizes.unit;
        let ready = enabled && self.confirm_ready(r, store);
        let production = self.production;
        let warn_text = if production {
            T.text.primary
        } else {
            T.text.warn_card_text
        };
        let mut card_col = column![
            production.then(|| small("Production host")
                .font(font_ui_semibold())
                .color(color(T.text.error))),
            text(format!("{} on {}?", r.label(), self.docker.endpoint))
                .size(T.fonts.log_size)
                .font(font_ui_semibold())
                .color(color(if production {
                    T.text.error
                } else {
                    T.text.warn_card_title
                })),
        ]
        .spacing(u * 1.5);
        let users = match s.id.kind {
            ResourceKind::Volume => volume_users(store, s),
            ResourceKind::Network => network_users(store, s),
            _ => users(store, s),
        };
        let mut hint = None;
        match &r.op {
            Op::Remove { .. } if s.id.kind == ResourceKind::Network => {
                card_col = card_col.push(
                    small(
                        "Removes the network. Containers can no longer reach each other over it.",
                    )
                    .color(color(warn_text)),
                );
                if !users.all.is_empty() {
                    card_col = card_col.push(
                        small(format!("Connected containers: {}", names(&users.all)))
                            .color(color(warn_text)),
                    );
                    hint = Some("Disconnect containers first".to_owned());
                }
            }
            Op::Remove { force } if s.id.kind == ResourceKind::Volume => {
                card_col = card_col.push(
                    small("Deletes the volume and the data stored in it. This cannot be undone.")
                        .color(color(warn_text)),
                );
                if !users.all.is_empty() {
                    card_col = card_col.push(
                        small(format!(
                            "Used by {} container(s): {}",
                            users.all.len(),
                            names(&users.all)
                        ))
                        .color(color(warn_text)),
                    );
                    hint = Some("Remove the containers using it first".to_owned());
                }
                card_col = card_col.push(
                    checkbox(*force)
                        .label("Force")
                        .on_toggle(move |v| map(Message::SetForce(v)))
                        .style(crate::checkbox_style)
                        .size(14.0)
                        .text_size(T.fonts.log_size),
                );
                if production && crate::prefs::typed_confirm_on_production() {
                    card_col = card_col.push(
                        small(format!("Type {} to confirm", s.name)).color(color(T.text.primary)),
                    );
                    card_col = card_col.push(
                        text_input(&s.name, &self.typed)
                            .on_input(move |v| map(Message::TypedName(v)))
                            .style(filter_style)
                            .size(T.fonts.log_size)
                            .padding([T.sizes.unit * 1.25, T.sizes.unit * 2.0]),
                    );
                }
            }
            Op::Remove { force } => {
                card_col = card_col.push(
                    small("Deletes the image from the local engine. Pulling it again needs the registry.")
                        .color(color(warn_text)),
                );
                if !users.all.is_empty() {
                    card_col = card_col.push(
                        small(format!(
                            "In use by {} container(s): {}",
                            users.all.len(),
                            names(&users.all)
                        ))
                        .color(color(warn_text)),
                    );
                }
                if !users.active.is_empty() {
                    hint = Some(format!(
                        "Stop {} first. Running containers block removal.",
                        names(&users.active)
                    ));
                } else if !users.all.is_empty() && !force {
                    hint =
                        Some("Check Force to remove an image that stopped containers use".into());
                }
                card_col = card_col.push(
                    checkbox(*force)
                        .label("Force (remove even if used by stopped containers / multiple tags)")
                        .on_toggle(move |v| map(Message::SetForce(v)))
                        .style(crate::checkbox_style)
                        .size(14.0)
                        .text_size(T.fonts.log_size),
                );
            }
            Op::Untag(tag) => {
                let last = repo_tags(s).len() <= 1;
                card_col = card_col.push(
                    small(if last {
                        "This is the last tag. Removing it deletes the image when nothing uses it."
                            .to_owned()
                    } else {
                        format!("Removes the tag {tag}. The image stays under its other tags.")
                    })
                    .color(color(warn_text)),
                );
                if last && !users.all.is_empty() {
                    hint = Some(format!(
                        "In use by {}. Stop them or add another tag first.",
                        names(&users.all)
                    ));
                }
            }
        }
        if let Some(hint) = hint {
            card_col = card_col.push(small(hint).color(color(T.text.warn_card_text)));
        }
        let confirm_style = if production {
            danger_button_style
        } else {
            match r.op {
                Op::Remove { .. } => danger_button_style,
                Op::Untag(_) => primary_button_style,
            }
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
        let bg = if production { T.bg.error } else { T.bg.warn };
        let border = if production {
            iced::Border {
                color: color(T.border.error_hint),
                width: 1.0,
                radius: (u * 1.5).into(),
            }
        } else {
            iced::border::rounded(u * 1.5)
        };
        Some(
            container(card_col)
                .padding(u * 2.5)
                .width(Fill)
                .style(move |_| container::Style {
                    background: Some(color(bg).into()),
                    border,
                    ..Default::default()
                })
                .into(),
        )
    }

    /// Success or failure of the last command for `s`.
    pub fn feedback<'a, M: 'a>(&self, s: &ResourceSnapshot) -> Option<Element<'a, M>> {
        let (id, label, failed) = self.feedback.as_ref()?;
        if *id != s.id {
            return None;
        }
        let suffix = if self.busy() { " …" } else { "" };
        let status_color = if *failed {
            T.text.error
        } else if !self.busy() && label.ends_with(" · completed") {
            T.status.ok
        } else {
            T.text.secondary
        };
        Some(
            text(format!("{label}{suffix}"))
                .size(T.fonts.log_size)
                .color(color(status_color))
                .into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendError, BackendEvent, FakeBackend, Health};
    use tokio::sync::mpsc;

    /// A connected store holding one image and one container that uses its first tag.
    fn fixture(running: bool) -> (Store, ResourceId, ResourceId) {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        store.apply(BackendEvent::Connection(
            backend.id(),
            backend.data().connection.clone(),
        ));
        let mut image = backend
            .data()
            .resources
            .iter()
            .find(|s| s.id.kind == ResourceKind::Image)
            .unwrap()
            .clone();
        image.detail["repo_tags"] = serde_json::json!(["app:1", "app:latest"]);
        image.detail["tag"] = "app:1".into();
        let mut container = backend
            .data()
            .resources
            .iter()
            .find(|s| s.id.kind == ResourceKind::Container)
            .unwrap()
            .clone();
        container.name = "api".into();
        container.detail["image"] = "app:1".into();
        container.detail["status"] = if running { "running" } else { "exited" }.into();
        container.detail["running"] = running.into();
        container.health = if running {
            Health::Running
        } else {
            Health::Exited {
                code: 0,
                oom: false,
            }
        };
        let image_id = image.id.clone();
        let container_id = container.id.clone();
        store.apply(BackendEvent::Upsert(image));
        store.apply(BackendEvent::Upsert(container));
        (store, image_id, container_id)
    }

    fn controls(rx_sender: mpsc::Sender<CommandEnvelope>) -> Controls {
        Controls::new(DockerActions {
            commands: rx_sender,
            endpoint: "Fixture".into(),
            fake: true,
        })
    }

    #[test]
    fn users_match_tags_and_split_active_containers() {
        let (store, image_id, _) = fixture(true);
        let image = store.get(&image_id).unwrap();
        let users = users(&store, &image);
        assert_eq!(users.all, vec!["api".to_owned()]);
        assert_eq!(users.active, vec!["api".to_owned()]);
    }

    #[test]
    fn running_user_blocks_remove_even_with_force() {
        let (store, image_id, _) = fixture(true);
        let (sender, _rx) = mpsc::channel(4);
        let mut controls = controls(sender);
        let image = store.get(&image_id).unwrap();
        let mut r = request_remove(&store, &image).unwrap();
        controls.update(Message::Ask(r.clone()), &store, Some(&image_id), true);
        assert!(controls.has_confirmation());
        r.op = Op::Remove { force: true };
        controls.update(Message::SetForce(true), &store, Some(&image_id), true);
        assert!(!controls.confirmation.as_ref().unwrap().ready(&store));
        controls.update(Message::Confirm(r), &store, Some(&image_id), true);
        assert!(
            controls.confirmation.is_some(),
            "blocked confirm keeps the card"
        );
    }

    #[test]
    fn stopped_user_requires_force_and_then_dispatches_remove() {
        let (store, image_id, _) = fixture(false);
        let (sender, mut rx) = mpsc::channel(4);
        let mut controls = controls(sender);
        let image = store.get(&image_id).unwrap();
        let r = request_remove(&store, &image).unwrap();
        controls.update(Message::Ask(r), &store, Some(&image_id), true);
        let unforced = controls.confirmation.clone().unwrap();
        controls.update(Message::Confirm(unforced), &store, Some(&image_id), true);
        assert!(rx.try_recv().is_err());
        controls.update(Message::SetForce(true), &store, Some(&image_id), true);
        let forced = controls.confirmation.clone().unwrap();
        controls.update(Message::Confirm(forced), &store, Some(&image_id), true);
        assert_eq!(
            rx.try_recv().unwrap().cmd,
            Command::RemoveResource(
                image_id.clone(),
                RemoveOpts {
                    force: true,
                    volumes: false
                }
            )
        );
    }

    #[test]
    fn untag_dispatches_only_after_confirm_and_is_blocked_for_last_tag_in_use() {
        let (store, image_id, _) = fixture(false);
        let (sender, mut rx) = mpsc::channel(4);
        let mut controls = controls(sender);
        let image = store.get(&image_id).unwrap();
        let r = request_untag(&store, &image, "app:latest").unwrap();
        controls.update(Message::Ask(r.clone()), &store, Some(&image_id), true);
        assert!(rx.try_recv().is_err());
        controls.update(Message::Confirm(r), &store, Some(&image_id), true);
        assert_eq!(
            rx.try_recv().unwrap().cmd,
            Command::UntagImage(image_id.clone(), "app:latest".into())
        );

        let mut single = image.clone();
        single.detail["repo_tags"] = serde_json::json!(["app:1"]);
        store.apply(BackendEvent::Upsert(single.clone()));
        let r = request_untag(&store, &single, "app:1").unwrap();
        controls.update(Message::Ask(r.clone()), &store, Some(&image_id), true);
        assert!(
            !r.ready(&store),
            "last tag in use by a container is blocked"
        );
    }

    #[test]
    fn command_failure_is_reported_in_feedback() {
        let (store, image_id, _) = fixture(false);
        let (sender, mut rx) = mpsc::channel(4);
        let mut controls = controls(sender);
        let image = store.get(&image_id).unwrap();
        let r = request_untag(&store, &image, "app:latest").unwrap();
        controls.update(Message::Ask(r.clone()), &store, Some(&image_id), true);
        controls.update(Message::Confirm(r), &store, Some(&image_id), true);
        let command = rx.try_recv().unwrap();
        store.apply(BackendEvent::CommandDone(
            command.id,
            Err(BackendError::Failed("conflict".into())),
        ));
        controls.refresh(&store, Some(&image_id));
        assert!(matches!(controls.feedback, Some((_, label, true)) if label.contains("conflict")));
    }

    #[test]
    fn stale_or_read_only_requests_never_open() {
        let (store, image_id, _) = fixture(false);
        let (sender, _rx) = mpsc::channel(4);
        let mut controls = controls(sender);
        let image = store.get(&image_id).unwrap();
        let r = request_remove(&store, &image).unwrap();
        controls.update(Message::Ask(r.clone()), &store, Some(&image_id), false);
        assert!(!controls.has_confirmation());
        controls.update(Message::Ask(r), &store, None, true);
        assert!(!controls.has_confirmation());
    }
}
