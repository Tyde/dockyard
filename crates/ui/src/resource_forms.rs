//! Create volume, create network, and network connection dialogs, plus the Volume, Network and
//! container network sections of the inspector.
//!
//! Modelled on `image_actions`: each modal sits over a dimmed backdrop and absorbs pointer
//! input. Every command is dispatched once, with its completion reported through a `Notice`
//! that the shell shows in the status bar.
use std::{
    collections::BTreeMap,
    fmt,
    time::{Duration, Instant},
};

use crate::{
    T, color, filter_style, font_ui_medium, font_ui_semibold, h_divider, link_button_style,
    primary_button_style, resources, secondary_button_style, shell::DockerActions,
};
use dockyard_core::{
    BackendId, Command, CommandEnvelope, CommandId, NetworkSpec, ResourceId, ResourceKind,
    ResourceSnapshot, Store, VolumeSpec,
};
use iced::{
    Element, Fill, Length, Theme,
    widget::{
        Space, button, checkbox, column, container, mouse_area, pick_list, row, text, text_editor,
        text_input,
    },
};

const U: f32 = T.sizes.unit;
const MODAL_WIDTH: f32 = 480.0;
const NETWORK_DRIVERS: &[&str] = &["bridge", "overlay", "macvlan", "ipvlan"];
const NOTICE_LIFETIME: Duration = Duration::from_secs(6);

/// A short status-bar message about a command. Shown for a few seconds.
#[derive(Clone, Debug)]
pub(crate) struct Notice {
    pub text: String,
    pub failed: bool,
    at: Instant,
}

impl Notice {
    pub(crate) fn new(text: impl Into<String>, failed: bool) -> Self {
        Self {
            text: text.into(),
            failed,
            at: Instant::now(),
        }
    }

    pub(crate) fn visible(&self) -> bool {
        self.at.elapsed() < NOTICE_LIFETIME
    }
}

/// Status-bar toast for a `Notice`, styled like the copy confirmation.
pub(crate) fn notice_toast<'a, M: 'a>(notice: &Notice) -> Element<'a, M> {
    let (fg, bg) = if notice.failed {
        (T.text.error, T.bg.error)
    } else {
        (T.status.ok, T.bg.ok)
    };
    container(
        text(notice.text.clone())
            .size(11.0)
            .font(font_ui_medium())
            .color(color(fg)),
    )
    .padding([U * 0.25, U * 1.5])
    .style(move |_| container::Style {
        background: Some(color(bg).into()),
        border: iced::border::rounded(U),
        ..Default::default()
    })
    .into()
}

/// A network or container offered in a pick list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Choice {
    pub id: ResourceId,
    pub label: String,
}

impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label)
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Close,
    /// Swallows clicks on the card so they do not reach the backdrop.
    Absorb,
    OpenCreateVolume,
    OpenCreateNetwork,
    /// Container menu or inspector: pick a network to connect the container to.
    OpenConnectContainer(ResourceId),
    /// Asks to disconnect a container from a network, after a confirmation.
    AskDisconnect(ResourceId, ResourceId),
    /// Network inspector: choose the container to connect (network, container).
    InlinePick(ResourceId, Choice),
    /// Network inspector: connect the chosen container to the network.
    InlineConnect(ResourceId),
    VolumeName(String),
    VolumeDriver(String),
    VolumeLabels(text_editor::Action),
    VolumeSubmit,
    NetworkName(String),
    NetworkDriver(String),
    NetworkInternal(bool),
    NetworkSubmit,
    ConnectPick(Choice),
    ConnectSubmit,
    DisconnectSubmit,
}

enum Modal {
    Volume {
        name: String,
        driver: String,
        labels: text_editor::Content,
    },
    Network {
        name: String,
        driver: String,
        internal: bool,
    },
    /// Connect `container` to one of `options` (networks).
    ConnectContainer {
        container: ResourceId,
        container_name: String,
        options: Vec<Choice>,
        selected: Option<Choice>,
    },
    Disconnect {
        network: ResourceId,
        container: ResourceId,
        network_name: String,
        container_name: String,
    },
}

pub(crate) struct Controls {
    docker: DockerActions,
    backend: BackendId,
    modal: Option<Modal>,
    error: Option<String>,
    /// The container picked in the network inspector: (network, container).
    inline: Option<(ResourceId, ResourceId)>,
    pending: Vec<(CommandId, String)>,
}

/// Parses `KEY=VALUE` lines of the labels editor.
fn parse_labels(content: &text_editor::Content) -> Result<BTreeMap<String, String>, String> {
    let mut labels = BTreeMap::new();
    for line in content
        .text()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
    {
        match line.split_once('=') {
            Some((key, value)) if !key.trim().is_empty() => {
                labels.insert(key.trim().to_owned(), value.trim().to_owned());
            }
            _ => return Err(format!("Label {line:?} needs the form KEY=VALUE")),
        }
    }
    Ok(labels)
}

/// Volume spec from the modal fields, before the store-dependent duplicate check.
pub(crate) fn volume_spec(
    name: &str,
    driver: &str,
    labels: &text_editor::Content,
) -> Result<VolumeSpec, String> {
    let spec = VolumeSpec {
        name: name.trim().to_owned(),
        driver: Some(driver.trim().to_owned()).filter(|d| !d.is_empty()),
        labels: parse_labels(labels)?,
    };
    spec.validate()?;
    Ok(spec)
}

pub(crate) fn network_spec(
    name: &str,
    driver: &str,
    internal: bool,
) -> Result<NetworkSpec, String> {
    let spec = NetworkSpec {
        name: name.trim().to_owned(),
        driver: Some(driver.trim().to_owned()).filter(|d| !d.is_empty()),
        internal,
    };
    spec.validate()?;
    Ok(spec)
}

/// The network with this name on the container's engine.
pub(crate) fn network_id(
    store: &Store,
    container: &ResourceSnapshot,
    name: &str,
) -> Option<ResourceId> {
    store
        .by_kind(&container.id.backend, ResourceKind::Network)
        .into_iter()
        .find(|id| store.get(id).is_some_and(|n| n.name == name))
}

/// Networks a container can be connected to from the UI. Docker's host and none networks are
/// left out because they cannot be shared with another network.
fn connectable_networks(store: &Store, container: &ResourceSnapshot) -> Vec<Choice> {
    let attached = resources::container_networks(container);
    store
        .by_kind(&container.id.backend, ResourceKind::Network)
        .into_iter()
        .filter_map(|id| store.get(&id).map(|n| (id, n)))
        .filter(|(_, n)| !attached.contains(&n.name) && !matches!(n.name.as_str(), "host" | "none"))
        .map(|(id, n)| Choice { id, label: n.name })
        .collect()
}

/// Containers that are not yet attached to a network.
fn joinable_containers(store: &Store, network: &ResourceSnapshot) -> Vec<Choice> {
    store
        .by_kind(&network.id.backend, ResourceKind::Container)
        .into_iter()
        .filter_map(|id| store.get(&id))
        .filter(|c| !resources::container_networks(c).contains(&network.name))
        .map(|c| Choice {
            id: c.id.clone(),
            label: c.name,
        })
        .collect()
}

impl Controls {
    pub fn new(docker: DockerActions, backend: BackendId) -> Self {
        Self {
            docker,
            backend,
            modal: None,
            error: None,
            inline: None,
            pending: Vec::new(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.modal.is_some()
    }

    fn send(&mut self, cmd: Command, label: String) -> Notice {
        let id = crate::next_command_id();
        match self.docker.commands.try_send(CommandEnvelope { id, cmd }) {
            Ok(()) => {
                self.pending.push((id, label.clone()));
                Notice::new(format!("{label} …"), false)
            }
            Err(err) => Notice::new(format!("Could not send request · {err}"), true),
        }
    }

    /// Reports the completion of commands dispatched by this module.
    pub fn refresh(&mut self, store: &Store) -> Option<Notice> {
        let mut out = None;
        self.pending
            .retain(|(id, label)| match store.command_result(*id) {
                None => true,
                Some(Ok(())) => {
                    out = Some(Notice::new(format!("{label} · completed"), false));
                    false
                }
                Some(Err(error)) => {
                    out = Some(Notice::new(format!("{label} · {error}"), true));
                    false
                }
            });
        out
    }

    pub fn close(&mut self) {
        self.modal = None;
        self.error = None;
    }

    /// Opens a connect dialog for a container, offering every network it is not on yet.
    fn open_connect_container(&mut self, store: &Store, container: &ResourceId) {
        let Some(snapshot) = store.get(container) else {
            return;
        };
        let options = connectable_networks(store, &snapshot);
        self.modal = Some(Modal::ConnectContainer {
            container: container.clone(),
            container_name: snapshot.name,
            selected: options.first().cloned(),
            options,
        });
        self.error = None;
    }

    fn ask_disconnect(&mut self, store: &Store, network: &ResourceId, container: &ResourceId) {
        let (Some(net), Some(cont)) = (store.get(network), store.get(container)) else {
            return;
        };
        if !resources::container_networks(&cont).contains(&net.name) {
            return;
        }
        self.modal = Some(Modal::Disconnect {
            network: network.clone(),
            container: container.clone(),
            network_name: net.name,
            container_name: cont.name,
        });
        self.error = None;
    }

    /// Handles a message. Returns a notice when a command was dispatched or refused.
    pub fn update(&mut self, message: Message, store: &Store, enabled: bool) -> Option<Notice> {
        match message.clone() {
            Message::Close => {
                self.close();
                return None;
            }
            Message::Absorb => return None,
            Message::OpenCreateVolume if enabled => {
                self.modal = Some(Modal::Volume {
                    name: String::new(),
                    driver: "local".into(),
                    labels: text_editor::Content::new(),
                });
                self.error = None;
                return None;
            }
            Message::OpenCreateNetwork if enabled => {
                self.modal = Some(Modal::Network {
                    name: String::new(),
                    driver: "bridge".into(),
                    internal: false,
                });
                self.error = None;
                return None;
            }
            Message::OpenConnectContainer(id) if enabled => {
                self.open_connect_container(store, &id);
                return None;
            }
            Message::AskDisconnect(network, container) if enabled => {
                self.ask_disconnect(store, &network, &container);
                return None;
            }
            Message::InlinePick(network, choice) if enabled => {
                self.inline = Some((network, choice.id));
                return None;
            }
            Message::InlineConnect(network) if enabled => {
                let (net, container) = self.inline.clone()?;
                if net != network {
                    return None;
                }
                let names = (
                    store.get(&container).map(|c| c.name),
                    store.get(&network).map(|n| n.name),
                );
                self.inline = None;
                let (Some(cname), Some(nname)) = names else {
                    return Some(Notice::new("Container or network is gone", true));
                };
                return Some(self.send(
                    Command::ConnectNetwork(network, container),
                    format!("Connect {cname} to {nname}"),
                ));
            }
            _ => {}
        }
        if !enabled || self.modal.is_none() {
            return None;
        }
        match message {
            Message::VolumeName(value) => {
                if let Some(Modal::Volume { name, .. }) = &mut self.modal {
                    *name = value;
                }
            }
            Message::VolumeDriver(value) => {
                if let Some(Modal::Volume { driver, .. }) = &mut self.modal {
                    *driver = value;
                }
            }
            Message::VolumeLabels(action) => {
                if let Some(Modal::Volume { labels, .. }) = &mut self.modal {
                    labels.perform(action);
                }
            }
            Message::VolumeSubmit => {
                let Some(Modal::Volume {
                    name,
                    driver,
                    labels,
                }) = &self.modal
                else {
                    return None;
                };
                let spec = match volume_spec(name, driver, labels) {
                    Ok(spec) => spec,
                    Err(error) => {
                        self.error = Some(error);
                        return None;
                    }
                };
                if store
                    .by_kind(&self.backend, ResourceKind::Volume)
                    .iter()
                    .any(|id| store.get(id).is_some_and(|v| v.name == spec.name))
                {
                    self.error = Some(format!("Volume {} already exists", spec.name));
                    return None;
                }
                let label = format!("Create volume {}", spec.name);
                self.close();
                return Some(self.send(Command::CreateVolume(spec), label));
            }
            Message::NetworkName(value) => {
                if let Some(Modal::Network { name, .. }) = &mut self.modal {
                    *name = value;
                }
            }
            Message::NetworkDriver(value) => {
                if let Some(Modal::Network { driver, .. }) = &mut self.modal {
                    *driver = value;
                }
            }
            Message::NetworkInternal(value) => {
                if let Some(Modal::Network { internal, .. }) = &mut self.modal {
                    *internal = value;
                }
            }
            Message::NetworkSubmit => {
                let Some(Modal::Network {
                    name,
                    driver,
                    internal,
                }) = &self.modal
                else {
                    return None;
                };
                let spec = match network_spec(name, driver, *internal) {
                    Ok(spec) => spec,
                    Err(error) => {
                        self.error = Some(error);
                        return None;
                    }
                };
                let taken = store
                    .by_kind(&self.backend, ResourceKind::Network)
                    .iter()
                    .any(|id| store.get(id).is_some_and(|n| n.name == spec.name));
                if taken {
                    self.error = Some(format!("Network {} already exists", spec.name));
                    return None;
                }
                let label = format!("Create network {}", spec.name);
                self.close();
                return Some(self.send(Command::CreateNetwork(spec), label));
            }
            Message::ConnectPick(choice) => {
                if let Some(Modal::ConnectContainer { selected, .. }) = &mut self.modal {
                    *selected = Some(choice);
                }
            }
            Message::ConnectSubmit => {
                let Some(Modal::ConnectContainer {
                    container,
                    container_name,
                    selected: Some(network),
                    ..
                }) = &self.modal
                else {
                    self.error = Some("Choose a network".into());
                    return None;
                };
                let (container, network) = (container.clone(), network.clone());
                let label = format!("Connect {container_name} to {}", network.label);
                self.close();
                return Some(self.send(Command::ConnectNetwork(network.id, container), label));
            }
            Message::DisconnectSubmit => {
                let Some(Modal::Disconnect {
                    network,
                    container,
                    network_name,
                    container_name,
                }) = &self.modal
                else {
                    return None;
                };
                let (network, container) = (network.clone(), container.clone());
                let label = format!("Disconnect {container_name} from {network_name}");
                let still_attached = store
                    .get(&container)
                    .zip(store.get(&network))
                    .is_some_and(|(c, n)| resources::container_networks(&c).contains(&n.name));
                self.close();
                if !still_attached {
                    return Some(Notice::new(format!("{label} · no longer connected"), true));
                }
                return Some(self.send(Command::DisconnectNetwork(network, container), label));
            }
            _ => {}
        }
        None
    }

    /// The modal over a dimmed backdrop, when one is open.
    pub fn view(&self, enabled: bool) -> Option<Element<'_, Message>> {
        let current = self.modal.as_ref()?;
        let (title, body, footer, invalid) = match current {
            Modal::Volume {
                name,
                driver,
                labels,
            } => {
                let invalid = volume_spec(name, driver, labels).err();
                let body = column![
                    labelled(
                        "Name",
                        field_input("data", name)
                            .on_input(Message::VolumeName)
                            .on_submit(Message::VolumeSubmit)
                            .into(),
                    ),
                    labelled(
                        "Driver (default local)",
                        field_input("local", driver)
                            .on_input(Message::VolumeDriver)
                            .into(),
                    ),
                    labelled(
                        "Labels (KEY=VALUE per line, optional)",
                        text_editor(labels)
                            .height(Length::Fixed(T.sizes.log_row * 3.0))
                            .padding([U, U * 2.0])
                            .font(crate::font_code())
                            .size(T.fonts.code_size)
                            .style(editor_style)
                            .on_action(Message::VolumeLabels)
                            .into(),
                    ),
                ]
                .spacing(U * 1.5);
                let submit = (enabled && invalid.is_none()).then_some(Message::VolumeSubmit);
                (
                    "New volume".to_owned(),
                    body,
                    modal_footer(primary("Create", submit)),
                    invalid,
                )
            }
            Modal::Network {
                name,
                driver,
                internal,
            } => {
                let invalid = network_spec(name, driver, *internal).err();
                let drivers = pick_list(NETWORK_DRIVERS, Some(driver.as_str()), |d: &str| {
                    Message::NetworkDriver(d.to_owned())
                })
                .width(Fill)
                .padding([U * 1.25, U * 2.0])
                .text_size(T.fonts.log_size)
                .style(crate::pick_list_style)
                .menu_style(crate::pick_list_menu_style);
                let body = column![
                    labelled(
                        "Name",
                        field_input("backend", name)
                            .on_input(Message::NetworkName)
                            .on_submit(Message::NetworkSubmit)
                            .into(),
                    ),
                    labelled("Driver", drivers.into()),
                    checkbox(*internal)
                        .label("Internal (no connectivity outside the network)")
                        .on_toggle(Message::NetworkInternal)
                        .style(crate::checkbox_style)
                        .size(14.0)
                        .text_size(T.fonts.log_size),
                ]
                .spacing(U * 1.5);
                let submit = (enabled && invalid.is_none()).then_some(Message::NetworkSubmit);
                (
                    "New network".to_owned(),
                    body,
                    modal_footer(primary("Create", submit)),
                    invalid,
                )
            }
            Modal::ConnectContainer {
                container_name,
                options,
                selected,
                ..
            } => {
                let hint = options
                    .is_empty()
                    .then(|| "No other networks to connect to.".to_owned());
                let picker = pick_list(options.as_slice(), selected.clone(), Message::ConnectPick)
                    .width(Fill)
                    .padding([U * 1.25, U * 2.0])
                    .text_size(T.fonts.log_size)
                    .style(crate::pick_list_style)
                    .menu_style(crate::pick_list_menu_style);
                let body = column![
                    text(format!("Connects {container_name} to a network."))
                        .size(T.fonts.log_size)
                        .color(color(T.text.secondary)),
                    labelled("Network", picker.into()),
                ]
                .spacing(U * 1.5);
                let submit = (enabled && selected.is_some()).then_some(Message::ConnectSubmit);
                (
                    format!("Connect {container_name} to network"),
                    body,
                    modal_footer(primary("Connect", submit)),
                    hint,
                )
            }
            Modal::Disconnect {
                network_name,
                container_name,
                ..
            } => {
                let body = column![
                    text(format!(
                        "{container_name} stops sharing network {network_name} with its peers. \
                         Its other networks stay connected."
                    ))
                    .size(T.fonts.log_size)
                    .color(color(T.text.secondary)),
                ]
                .spacing(U * 1.5);
                let submit = enabled.then_some(Message::DisconnectSubmit);
                (
                    format!("Disconnect {container_name} from {network_name}?"),
                    body,
                    modal_footer(primary("Disconnect", submit)),
                    None,
                )
            }
        };
        Some(modal(
            title,
            column![body].spacing(U * 2.0).into(),
            footer,
            invalid.or_else(|| self.error.clone()),
            Message::Close,
            Message::Absorb,
        ))
    }

    /// Volume section: Remove…, the removal card and its feedback.
    pub fn volume_section<'a, M: Clone + 'a>(
        &self,
        store: &Store,
        s: &ResourceSnapshot,
        enabled: bool,
        res: &resources::Controls,
        map_resource: fn(resources::Message) -> M,
    ) -> Element<'a, M> {
        let remove = resources::request_remove(store, s)
            .filter(|_| enabled && !res.busy())
            .map(|r| map_resource(resources::Message::Ask(r)));
        let mut body = column![remove_button(remove)].spacing(U * 1.5);
        if let Some(card) = res.card(store, s, enabled, map_resource) {
            body = body.push(card);
        }
        if let Some(feedback) = res.feedback(s) {
            body = body.push(feedback);
        }
        body.into()
    }

    /// Network section: Remove… (or the predefined hint), connected containers with Disconnect
    /// links, and a container picker with Connect.
    pub fn network_section<'a, M: Clone + 'a>(
        &self,
        store: &Store,
        s: &ResourceSnapshot,
        enabled: bool,
        res: &resources::Controls,
        map_resource: fn(resources::Message) -> M,
        map_form: fn(Message) -> M,
    ) -> Element<'a, M> {
        let mut body = column![].spacing(U * 1.5);
        if let Some(hint) = resources::predefined_network_hint(s) {
            body = body.push(text(hint).size(T.fonts.log_size).color(color(T.text.muted)));
        } else {
            let remove = resources::request_remove(store, s)
                .filter(|_| enabled && !res.busy())
                .map(|r| map_resource(resources::Message::Ask(r)));
            body = body.push(remove_button(remove));
        }
        if let Some(card) = res.card(store, s, enabled, map_resource) {
            body = body.push(card);
        }
        if let Some(feedback) = res.feedback(s) {
            body = body.push(feedback);
        }
        body = body.push(caption("Connected containers"));
        let attached = resources::attached_containers(store, s);
        if attached.is_empty() {
            body = body.push(
                text("No containers connected")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            );
        }
        for container in attached {
            let disconnect = (enabled)
                .then(|| map_form(Message::AskDisconnect(s.id.clone(), container.id.clone())));
            body = body.push(
                row![
                    text(container.name.clone())
                        .size(T.fonts.log_size)
                        .color(color(T.text.primary))
                        .width(Fill),
                    link("Disconnect", disconnect),
                ]
                .spacing(U * 1.5),
            );
        }
        let joinable = joinable_containers(store, s);
        let selected = self
            .inline
            .as_ref()
            .filter(|(net, _)| *net == s.id)
            .and_then(|(_, cid)| joinable.iter().find(|c| c.id == *cid).cloned());
        let net_id = s.id.clone();
        let picker = pick_list(joinable.clone(), selected.clone(), move |choice: Choice| {
            map_form(Message::InlinePick(net_id.clone(), choice))
        })
        .width(Fill)
        .padding([U * 1.25, U * 2.0])
        .text_size(T.fonts.log_size)
        .placeholder("Connect container…")
        .style(crate::pick_list_style)
        .menu_style(crate::pick_list_menu_style);
        let connect =
            (enabled && selected.is_some()).then(|| map_form(Message::InlineConnect(s.id.clone())));
        body = body.push(
            row![
                picker,
                button(text("Connect").size(T.fonts.log_size))
                    .padding([U * 1.25, U * 2.0])
                    .style(secondary_button_style)
                    .on_press_maybe(connect),
            ]
            .spacing(U * 1.5),
        );
        body.into()
    }

    /// Container section: Connect to network… and a Disconnect link per attached network.
    /// The host and none networks are not offered.
    pub fn container_section<'a, M: Clone + 'a>(
        &self,
        store: &Store,
        s: &ResourceSnapshot,
        enabled: bool,
        map_form: fn(Message) -> M,
    ) -> Option<Element<'a, M>> {
        if s.id.kind != ResourceKind::Container {
            return None;
        }
        let can_connect = !connectable_networks(store, s).is_empty();
        let connect =
            (enabled && can_connect).then(|| map_form(Message::OpenConnectContainer(s.id.clone())));
        let mut body = column![
            caption("Networks"),
            button(
                container(text("Connect to network…").size(T.fonts.log_size))
                    .center_x(Fill)
                    .center_y(U * 6.0),
            )
            .padding(0)
            .width(Fill)
            .height(U * 6.0)
            .style(secondary_button_style)
            .on_press_maybe(connect),
        ]
        .spacing(U * 1.5);
        for name in resources::container_networks(s) {
            if matches!(name.as_str(), "host" | "none") {
                continue;
            }
            let Some(net_id) = store
                .by_kind(&s.id.backend, ResourceKind::Network)
                .into_iter()
                .find(|id| store.get(id).is_some_and(|n| n.name == name))
            else {
                continue;
            };
            let disconnect =
                enabled.then(|| map_form(Message::AskDisconnect(net_id, s.id.clone())));
            body = body.push(
                row![
                    text(format!("On {name}"))
                        .size(T.fonts.log_size)
                        .color(color(T.text.primary))
                        .width(Fill),
                    link("Disconnect", disconnect),
                ]
                .spacing(U * 1.5),
            );
        }
        Some(body.into())
    }
}

/// A dialog card over a dimmed backdrop. `close` fires on backdrop clicks, `absorb` swallows
/// clicks on the card. `error` is shown under the body in the error colour.
pub(crate) fn modal<'a, M: Clone + 'a>(
    title: String,
    body: Element<'a, M>,
    footer: Element<'a, M>,
    error: Option<String>,
    close: M,
    absorb: M,
) -> Element<'a, M> {
    modal_sized(MODAL_WIDTH, title, body, footer, error, close, absorb)
}

/// [`modal`] with a card of `width` logical pixels, for dialogs with side panels.
pub(crate) fn modal_sized<'a, M: Clone + 'a>(
    width: f32,
    title: String,
    body: Element<'a, M>,
    footer: Element<'a, M>,
    error: Option<String>,
    close: M,
    absorb: M,
) -> Element<'a, M> {
    let mut body_col = column![body].spacing(U * 2.0);
    if let Some(message) = error {
        body_col = body_col.push(
            text(message)
                .size(T.fonts.log_size)
                .color(color(T.text.error)),
        );
    }
    let header = container(
        text(title)
            .size(T.fonts.ui_size)
            .font(font_ui_semibold())
            .color(color(T.text.primary)),
    )
    .padding([U * 2.0, U * 3.0]);
    let card = container(column![
        header,
        h_divider(),
        container(body_col).padding([U * 2.5, U * 3.0]).width(Fill),
        h_divider(),
        container(footer).padding([U * 2.0, U * 3.0]).width(Fill),
    ])
    .width(width)
    .clip(true)
    .style(|_| container::Style {
        background: Some(color(T.bg.panel).into()),
        border: iced::Border {
            color: color(T.border.button),
            width: 1.0,
            radius: (U * 2.0).into(),
        },
        shadow: iced::Shadow {
            color: iced::Color::from_rgba(0., 0., 0., 0.55),
            offset: iced::Vector::new(0., 12.),
            blur_radius: 28.,
        },
        ..Default::default()
    });
    let card = mouse_area(card)
        .on_press(absorb.clone())
        .on_right_press(absorb.clone())
        .on_scroll(move |_| absorb.clone());
    mouse_area(
        container(card)
            .center(Fill)
            .width(Fill)
            .height(Fill)
            .style(|_| container::Style {
                background: Some(iced::Color::from_rgba(0., 0., 0., 0.55).into()),
                ..Default::default()
            }),
    )
    .on_press(close)
    .into()
}

fn remove_button<'a, M: Clone + 'a>(on_press: Option<M>) -> Element<'a, M> {
    button(
        container(text("Remove…").size(T.fonts.log_size))
            .center_x(Fill)
            .center_y(U * 7.5),
    )
    .padding(0)
    .width(Fill)
    .height(U * 7.5)
    .style(crate::danger_button_style)
    .on_press_maybe(on_press)
    .into()
}

fn link<'a, M: Clone + 'a>(label: &'static str, on_press: Option<M>) -> Element<'a, M> {
    button(text(label).size(T.fonts.log_size))
        .padding(0)
        .style(link_button_style(T.text.link_on_panel))
        .on_press_maybe(on_press)
        .into()
}

fn caption<'a, M: 'a>(value: &str) -> Element<'a, M> {
    text(value.to_owned())
        .size(T.fonts.log_size)
        .font(font_ui_semibold())
        .color(color(T.text.secondary))
        .into()
}

fn labelled<'a>(label: &str, field: Element<'a, Message>) -> Element<'a, Message> {
    column![caption(label), field].spacing(U * 0.75).into()
}

fn field_input<'a>(placeholder: &'a str, value: &'a str) -> text_input::TextInput<'a, Message> {
    text_input(placeholder, value)
        .style(filter_style)
        .size(T.fonts.log_size)
        .padding([U * 1.25, U * 2.0])
        .width(Fill)
}

fn editor_style(_: &Theme, _: text_editor::Status) -> text_editor::Style {
    text_editor::Style {
        background: color(T.bg.editor).into(),
        border: Default::default(),
        placeholder: color(T.text.muted),
        value: color(T.text.editor),
        selection: color(T.bg.selection),
    }
}

fn modal_footer<'a>(submit: Element<'a, Message>) -> Element<'a, Message> {
    row![
        Space::new().width(Fill),
        button(text("Cancel").size(T.fonts.log_size))
            .padding([U * 1.5, U * 3.0])
            .style(secondary_button_style)
            .on_press(Message::Close),
        submit,
    ]
    .spacing(U * 1.5)
    .into()
}

fn primary<'a>(label: &'static str, on_press: Option<Message>) -> Element<'a, Message> {
    button(text(label).size(T.fonts.log_size).font(font_ui_medium()))
        .padding([U * 1.5, U * 3.0])
        .style(primary_button_style)
        .on_press_maybe(on_press)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::BackendId;
    use tokio::sync::mpsc;

    fn controls() -> (Controls, mpsc::Receiver<CommandEnvelope>) {
        let (sender, rx) = mpsc::channel(8);
        let docker = DockerActions {
            commands: sender,
            endpoint: "Fixture".into(),
            fake: true,
        };
        (Controls::new(docker, BackendId("fixture".into())), rx)
    }

    #[test]
    fn labels_must_be_key_value_lines() {
        let ok = text_editor::Content::with_text("app=web\n\ntier = api\n");
        let labels = parse_labels(&ok).unwrap();
        assert_eq!(labels.get("app").map(String::as_str), Some("web"));
        assert_eq!(labels.get("tier").map(String::as_str), Some("api"));
        let bad = text_editor::Content::with_text("novalue");
        assert!(parse_labels(&bad).unwrap_err().contains("KEY=VALUE"));
    }

    #[test]
    fn volume_and_network_names_are_validated_before_dispatch() {
        let empty = text_editor::Content::new();
        assert!(volume_spec("bad name", "local", &empty).is_err());
        assert!(volume_spec("data", "local", &empty).is_ok());
        assert!(network_spec("front end", "bridge", false).is_err());
        assert!(network_spec("front", "overlay", true).unwrap().internal);
    }

    #[test]
    fn read_only_never_opens_or_dispatches() {
        let store = Store::new(Default::default());
        let (mut controls, mut rx) = controls();
        let _ = controls.update(Message::OpenCreateVolume, &store, false);
        assert!(!controls.is_open());
        let _ = controls.update(Message::OpenCreateNetwork, &store, false);
        assert!(!controls.is_open());
        let web = ResourceId::new(&BackendId("fixture".into()), ResourceKind::Container, "web");
        let _ = controls.update(Message::AskDisconnect(web.clone(), web), &store, false);
        assert!(!controls.is_open());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn notices_expire_and_report_command_results() {
        let store = Store::new(Default::default());
        let (mut controls, mut rx) = controls();
        let _ = controls.update(Message::OpenCreateNetwork, &store, true);
        let _ = controls.update(Message::NetworkName("front".into()), &store, true);
        let notice = controls
            .update(Message::NetworkSubmit, &store, true)
            .unwrap();
        assert!(notice.visible() && !notice.failed);
        let envelope = rx.try_recv().unwrap();
        assert!(controls.refresh(&store).is_none(), "still pending");
        store.apply(dockyard_core::BackendEvent::CommandDone(
            envelope.id,
            Ok(()),
        ));
        let done = controls.refresh(&store).unwrap();
        assert_eq!(done.text, "Create network front · completed");
    }
}
