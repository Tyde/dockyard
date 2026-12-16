//! In-app connection switcher dropdown, Manage Connections modal, and host-controller boundary.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use dockyard_core::{
    BackendId, ConnState, ConnectionProfile, ConnectionSource, ConnectionTestResult,
    default_platform_host, slugify_connection_id,
};
use iced::widget::{
    Space, button, checkbox, column, container, mouse_area, row, scrollable, text, text_input,
};
use iced::{Alignment, Element, Fill, Length, Padding, Rectangle, Size, Task, mouse};

use crate::{
    T, click_anchor, color, danger_button_style,
    files::pointer_shield,
    font_code, font_ui_medium, font_ui_semibold, ghost_button_style, h_divider,
    primary_button_style, secondary_button_style,
    shell::{ComposeActions, DockerActions},
};

const U: f32 = T.sizes.unit;

/// Outcome of a backend connection switch delivered back to `Shell`.
#[derive(Clone)]
pub struct SwitchedBackend {
    pub profile: ConnectionProfile,
    pub backend: BackendId,
    pub docker: DockerActions,
    pub compose_actions: Option<ComposeActions>,
    pub remote_compose: bool,
}

/// Host controller implemented by `app` to manage saved profiles, discovery, and live hot-swaps.
pub trait ConnectionHost: Send + Sync {
    fn snapshot(&self) -> (Vec<ConnectionProfile>, String);
    fn save_profile(
        &self,
        profile: ConnectionProfile,
    ) -> Result<(Vec<ConnectionProfile>, String), String>;
    fn delete_profile(&self, id: &str) -> Result<(Vec<ConnectionProfile>, String), String>;
    fn rediscover(&self) -> (Vec<ConnectionProfile>, String);
    fn connect(&self, profile_id: &str) -> Result<SwitchedBackend, String>;
    fn validate_host(&self, host: &str) -> Result<String, String>;
    fn test_connection(
        &self,
        host: String,
    ) -> Pin<Box<dyn Future<Output = ConnectionTestResult> + Send>>;
}

#[derive(Clone, Debug)]
pub(crate) enum Message {
    SetAnchor(Rectangle),
    ToggleDropdown,
    CloseDropdown,
    OpenModal,
    CloseModal,
    RequestSwitch(String),
    ConfirmDiscardSwitch,
    CancelPendingSwitch,
    Reconnect,
    Rediscover,
    SelectFormProfile(String),
    NewProfile,
    EditName(String),
    EditHost(String),
    EditStacksRoot(String),
    ToggleProduction(bool),
    ToggleReadOnly(bool),
    SaveProfile,
    SaveAndConnect,
    AskDelete,
    ConfirmDelete,
    CancelDelete,
    TestConnection,
    TestFinished(u64, ConnectionTestResult),
    Noop,
}

pub(crate) enum Outcome {
    None,
    Switched(SwitchedBackend),
    ActiveMetadataUpdated(ConnectionProfile),
}

pub(crate) struct Manager {
    host: Arc<dyn ConnectionHost>,
    profiles: Vec<ConnectionProfile>,
    active_id: String,
    dropdown_open: bool,
    dropdown_selected: usize,
    anchor: Option<Rectangle>,
    modal_open: bool,
    editing_id: Option<String>,
    form_source: ConnectionSource,
    is_new: bool,
    name: String,
    host_url: String,
    stacks_root: String,
    production: bool,
    read_only: bool,
    host_error: Option<String>,
    save_error: Option<String>,
    confirm_delete: bool,
    testing: bool,
    test_generation: u64,
    test_result: Option<ConnectionTestResult>,
    pending_switch: Option<(String, String)>,
    error_banner: Option<String>,
}

impl Manager {
    pub(crate) fn new(host: Arc<dyn ConnectionHost>) -> Self {
        let (profiles, active_id) = host.snapshot();
        let mut manager = Self {
            host,
            profiles,
            active_id,
            dropdown_open: false,
            dropdown_selected: 0,
            anchor: None,
            modal_open: false,
            editing_id: None,
            form_source: ConnectionSource::Saved,
            is_new: false,
            name: String::new(),
            host_url: String::new(),
            stacks_root: String::new(),
            production: false,
            read_only: false,
            host_error: None,
            save_error: None,
            confirm_delete: false,
            testing: false,
            test_generation: 0,
            test_result: None,
            pending_switch: None,
            error_banner: None,
        };
        manager.sync_dropdown_selection();
        if let Some(active) = manager.active_profile().cloned() {
            manager.load_form(&active);
        }
        manager
    }

    pub(crate) fn is_overlay_open(&self) -> bool {
        self.dropdown_open || self.modal_open
    }

    pub(crate) fn is_modal_open(&self) -> bool {
        self.modal_open
    }

    pub(crate) fn is_dropdown_open(&self) -> bool {
        self.dropdown_open
    }

    pub(crate) fn active_profile(&self) -> Option<&ConnectionProfile> {
        self.profiles.iter().find(|p| p.id == self.active_id)
    }

    pub(crate) fn profiles(&self) -> &[ConnectionProfile] {
        &self.profiles
    }

    pub(crate) fn active_id(&self) -> &str {
        &self.active_id
    }

    pub(crate) fn move_dropdown(&mut self, delta: isize) {
        if self.profiles.is_empty() {
            self.dropdown_selected = 0;
            return;
        }
        let len = self.profiles.len() as isize;
        self.dropdown_selected = (self.dropdown_selected as isize + delta).rem_euclid(len) as usize;
    }

    pub(crate) fn accept_dropdown(&mut self, has_unsaved_edits: bool) -> Outcome {
        let Some(profile) = self.profiles.get(self.dropdown_selected) else {
            return Outcome::None;
        };
        let id = profile.id.clone();
        self.update(Message::RequestSwitch(id), has_unsaved_edits).0
    }

    pub(crate) fn handle_modal_escape(&mut self) {
        if self.pending_switch.is_some() {
            self.pending_switch = None;
        } else if self.confirm_delete {
            self.confirm_delete = false;
        } else {
            self.close_modal();
        }
    }

    fn sync_dropdown_selection(&mut self) {
        self.dropdown_selected = self
            .profiles
            .iter()
            .position(|p| p.id == self.active_id)
            .unwrap_or(0);
    }

    fn load_form(&mut self, profile: &ConnectionProfile) {
        self.editing_id = Some(profile.id.clone());
        self.form_source = profile.source;
        self.is_new = false;
        self.name = profile.name.clone();
        self.host_url = profile.host.clone();
        self.stacks_root = profile.stacks_root.clone().unwrap_or_default();
        self.production = profile.production;
        self.read_only = profile.read_only;
        self.host_error = None;
        self.save_error = None;
        self.confirm_delete = false;
        self.test_result = None;
        self.testing = false;
    }

    fn start_new_form(&mut self) {
        self.editing_id = None;
        self.form_source = ConnectionSource::Saved;
        self.is_new = true;
        self.name.clear();
        self.host_url.clear();
        self.stacks_root.clear();
        self.production = false;
        self.read_only = false;
        self.host_error = None;
        self.save_error = None;
        self.confirm_delete = false;
        self.test_result = None;
        self.testing = false;
    }

    fn close_modal(&mut self) {
        self.modal_open = false;
        self.confirm_delete = false;
        self.pending_switch = None;
        self.save_error = None;
    }

    fn build_form_profile(&mut self) -> Result<ConnectionProfile, String> {
        let name = self.name.trim().to_owned();
        if name.is_empty() {
            let err = "Display name cannot be empty".to_owned();
            self.save_error = Some(err.clone());
            return Err(err);
        }
        let validated_host = match self.host.validate_host(&self.host_url) {
            Ok(h) => {
                self.host_error = None;
                h
            }
            Err(err) => {
                self.host_error = Some(err.clone());
                self.save_error = Some(err.clone());
                return Err(err);
            }
        };
        let existing_ids: Vec<String> = self.profiles.iter().map(|p| p.id.clone()).collect();
        let id = if self.is_new {
            slugify_connection_id(&name, &existing_ids)
        } else if let Some(editing) = &self.editing_id {
            match self.form_source {
                ConnectionSource::Saved | ConnectionSource::Fake => editing.clone(),
                ConnectionSource::Default if validated_host == default_platform_host() => {
                    "local".to_owned()
                }
                ConnectionSource::Default
                | ConnectionSource::DockerContext
                | ConnectionSource::SshConfig => slugify_connection_id(&name, &existing_ids),
            }
        } else {
            slugify_connection_id(&name, &existing_ids)
        };
        let stacks_root = Some(self.stacks_root.trim().to_owned()).filter(|s| !s.is_empty());
        let source = if self.form_source == ConnectionSource::Fake {
            ConnectionSource::Fake
        } else {
            ConnectionSource::Saved
        };
        Ok(ConnectionProfile {
            id,
            name,
            host: validated_host,
            source,
            production: self.production,
            read_only: self.read_only,
            stacks_root,
        })
    }

    fn save_current_form(
        &mut self,
    ) -> Result<(ConnectionProfile, Option<ConnectionProfile>), String> {
        let previous_active = self.active_profile().cloned();
        let profile = self.build_form_profile()?;
        match self.host.save_profile(profile.clone()) {
            Ok((profiles, active_id)) => {
                self.profiles = profiles;
                self.active_id = active_id;
                self.sync_dropdown_selection();
                if let Some(saved) = self.profiles.iter().find(|p| p.id == profile.id).cloned() {
                    self.load_form(&saved);
                    Ok((saved, previous_active))
                } else {
                    self.load_form(&profile);
                    Ok((profile, previous_active))
                }
            }
            Err(err) => {
                self.save_error = Some(err.clone());
                Err(err)
            }
        }
    }

    fn perform_switch(&mut self, id: &str, close_overlays: bool) -> Outcome {
        self.error_banner = None;
        self.pending_switch = None;
        match self.host.connect(id) {
            Ok(switched) => {
                let (profiles, active_id) = self.host.snapshot();
                self.profiles = profiles;
                self.active_id = active_id;
                self.sync_dropdown_selection();
                if close_overlays {
                    self.dropdown_open = false;
                    self.modal_open = false;
                }
                self.load_form(&switched.profile);
                Outcome::Switched(switched)
            }
            Err(err) => {
                self.error_banner = Some(err.clone());
                self.save_error = Some(err);
                Outcome::None
            }
        }
    }

    pub(crate) fn update(
        &mut self,
        msg: Message,
        has_unsaved_edits: bool,
    ) -> (Outcome, Task<Message>) {
        match msg {
            Message::SetAnchor(rect) => {
                self.anchor = Some(rect);
                (Outcome::None, Task::none())
            }
            Message::ToggleDropdown => {
                self.dropdown_open = !self.dropdown_open;
                if self.dropdown_open {
                    self.modal_open = false;
                    self.pending_switch = None;
                    self.error_banner = None;
                    self.sync_dropdown_selection();
                }
                (Outcome::None, Task::none())
            }
            Message::CloseDropdown => {
                self.dropdown_open = false;
                self.pending_switch = None;
                self.error_banner = None;
                (Outcome::None, Task::none())
            }
            Message::OpenModal => {
                self.dropdown_open = false;
                self.modal_open = true;
                self.pending_switch = None;
                self.confirm_delete = false;
                self.error_banner = None;
                self.save_error = None;
                let (profiles, active_id) = self.host.rediscover();
                self.profiles = profiles;
                self.active_id = active_id;
                self.sync_dropdown_selection();
                if let Some(selected) = self
                    .editing_id
                    .as_deref()
                    .and_then(|id| self.profiles.iter().find(|p| p.id == id))
                    .cloned()
                    .or_else(|| self.active_profile().cloned())
                {
                    self.load_form(&selected);
                } else {
                    self.start_new_form();
                }
                (Outcome::None, Task::none())
            }
            Message::CloseModal => {
                self.close_modal();
                (Outcome::None, Task::none())
            }
            Message::RequestSwitch(id) => {
                if id == self.active_id {
                    self.dropdown_open = false;
                    self.pending_switch = None;
                    return (Outcome::None, Task::none());
                }
                let Some(target) = self.profiles.iter().find(|p| p.id == id) else {
                    return (Outcome::None, Task::none());
                };
                if has_unsaved_edits {
                    self.pending_switch = Some((target.id.clone(), target.name.clone()));
                    (Outcome::None, Task::none())
                } else {
                    (self.perform_switch(&id, true), Task::none())
                }
            }
            Message::ConfirmDiscardSwitch => {
                let Some((id, _)) = self.pending_switch.take() else {
                    return (Outcome::None, Task::none());
                };
                (self.perform_switch(&id, true), Task::none())
            }
            Message::CancelPendingSwitch => {
                self.pending_switch = None;
                (Outcome::None, Task::none())
            }
            Message::Reconnect => {
                let id = self.active_id.clone();
                (self.perform_switch(&id, true), Task::none())
            }
            Message::Rediscover => {
                let (profiles, active_id) = self.host.rediscover();
                self.profiles = profiles;
                self.active_id = active_id;
                self.sync_dropdown_selection();
                (Outcome::None, Task::none())
            }
            Message::SelectFormProfile(id) => {
                if let Some(profile) = self.profiles.iter().find(|p| p.id == id).cloned() {
                    self.load_form(&profile);
                }
                (Outcome::None, Task::none())
            }
            Message::NewProfile => {
                self.start_new_form();
                (Outcome::None, Task::none())
            }
            Message::EditName(value) => {
                self.name = value;
                self.save_error = None;
                (Outcome::None, Task::none())
            }
            Message::EditHost(value) => {
                self.host_url = value;
                self.host_error = if self.host_url.trim().is_empty() {
                    None
                } else {
                    self.host.validate_host(&self.host_url).err()
                };
                self.save_error = None;
                self.test_result = None;
                (Outcome::None, Task::none())
            }
            Message::EditStacksRoot(value) => {
                self.stacks_root = value;
                self.save_error = None;
                (Outcome::None, Task::none())
            }
            Message::ToggleProduction(value) => {
                self.production = value;
                self.save_error = None;
                (Outcome::None, Task::none())
            }
            Message::ToggleReadOnly(value) => {
                self.read_only = value;
                self.save_error = None;
                (Outcome::None, Task::none())
            }
            Message::SaveProfile => {
                let Ok((saved, previous_active)) = self.save_current_form() else {
                    return (Outcome::None, Task::none());
                };
                if saved.id == self.active_id {
                    let host_changed = previous_active
                        .as_ref()
                        .is_some_and(|prev| prev.host != saved.host);
                    if host_changed {
                        if has_unsaved_edits {
                            self.pending_switch = Some((saved.id.clone(), saved.name.clone()));
                            (Outcome::None, Task::none())
                        } else {
                            (self.perform_switch(&saved.id, false), Task::none())
                        }
                    } else {
                        (Outcome::ActiveMetadataUpdated(saved), Task::none())
                    }
                } else {
                    (Outcome::None, Task::none())
                }
            }
            Message::SaveAndConnect => {
                let Ok((saved, previous_active)) = self.save_current_form() else {
                    return (Outcome::None, Task::none());
                };
                let is_different = saved.id != self.active_id
                    || previous_active.is_some_and(|prev| prev.host != saved.host);
                if is_different && has_unsaved_edits {
                    self.pending_switch = Some((saved.id.clone(), saved.name.clone()));
                    return (Outcome::None, Task::none());
                }
                (self.perform_switch(&saved.id, true), Task::none())
            }
            Message::AskDelete => {
                if self.can_delete_current() {
                    self.confirm_delete = true;
                }
                (Outcome::None, Task::none())
            }
            Message::ConfirmDelete => {
                self.confirm_delete = false;
                let Some(id) = self.editing_id.clone() else {
                    return (Outcome::None, Task::none());
                };
                if id == self.active_id {
                    self.save_error = Some("Switch to another connection before deleting".into());
                    return (Outcome::None, Task::none());
                }
                match self.host.delete_profile(&id) {
                    Ok((profiles, active_id)) => {
                        self.profiles = profiles;
                        self.active_id = active_id;
                        self.sync_dropdown_selection();
                        if let Some(next) = self.active_profile().cloned() {
                            self.load_form(&next);
                        } else {
                            self.start_new_form();
                        }
                    }
                    Err(err) => self.save_error = Some(err),
                }
                (Outcome::None, Task::none())
            }
            Message::CancelDelete => {
                self.confirm_delete = false;
                (Outcome::None, Task::none())
            }
            Message::TestConnection => {
                let host = match self.host.validate_host(&self.host_url) {
                    Ok(h) => {
                        self.host_error = None;
                        h
                    }
                    Err(err) => {
                        self.host_error = Some(err.clone());
                        self.test_result = Some(ConnectionTestResult::Err {
                            message: err,
                            hint: None,
                        });
                        return (Outcome::None, Task::none());
                    }
                };
                self.test_generation = self.test_generation.wrapping_add(1);
                let generation = self.test_generation;
                self.testing = true;
                self.test_result = None;
                let fut = self.host.test_connection(host);
                (
                    Outcome::None,
                    Task::perform(fut, move |res| Message::TestFinished(generation, res)),
                )
            }
            Message::TestFinished(generation, res) => {
                if generation == self.test_generation {
                    self.testing = false;
                    self.test_result = Some(res);
                }
                (Outcome::None, Task::none())
            }
            Message::Noop => (Outcome::None, Task::none()),
        }
    }

    fn can_delete_current(&self) -> bool {
        !self.is_new
            && self.form_source == ConnectionSource::Saved
            && self.editing_id.as_deref() != Some(self.active_id.as_str())
    }

    pub(crate) fn toolbar_chip<'a>(
        &self,
        state: Option<&ConnState>,
        fallback: &str,
    ) -> Element<'a, Message> {
        let profile = self.active_profile();
        let label = profile
            .map(|p| p.name.clone())
            .unwrap_or_else(|| fallback.to_owned());
        let dot_color = match state {
            Some(ConnState::Connected { .. }) => T.status.ok,
            Some(ConnState::Disconnected { .. }) => T.status.error,
            _ => T.status.warn,
        };
        let is_prod = profile.is_some_and(|p| p.production);
        let is_ro = profile.is_some_and(|p| p.read_only);

        let mut content = row![
            container(Space::new())
                .width(U * 1.75)
                .height(U * 1.75)
                .style(move |_| container::Style::default()
                    .background(color(dot_color))
                    .border(iced::border::rounded(U))),
            text(label)
                .size(T.fonts.log_size)
                .font(font_ui_medium())
                .color(color(T.text.primary)),
            crate::icons::chevron_down(T.text.secondary),
        ]
        .spacing(U * 1.5)
        .align_y(Alignment::Center);

        if is_prod {
            content = content.push(badge("PROD", T.text.error, T.bg.error, T.border.error_hint));
        }
        if is_ro {
            content = content.push(badge(
                "RO",
                T.text.warn_card_title,
                T.bg.warn,
                T.border.divider,
            ));
        }

        let dropdown_open = self.dropdown_open;
        click_anchor(
            button(content)
                .padding([U * 1.25, U * 2.5])
                .style(move |_, status| button::Style {
                    background: Some(
                        color(if dropdown_open || status == button::Status::Hovered {
                            T.bg.active
                        } else if is_prod {
                            T.bg.error
                        } else {
                            T.bg.hover
                        })
                        .into(),
                    ),
                    border: iced::Border {
                        color: color(if is_prod {
                            T.border.error_hint
                        } else if dropdown_open {
                            T.border.accent
                        } else {
                            T.border.divider
                        }),
                        width: 1.0,
                        radius: (U * 1.5).into(),
                    },
                    ..Default::default()
                })
                .on_press(Message::ToggleDropdown),
            Message::SetAnchor,
        )
    }

    pub(crate) fn dropdown_view(&self, window: Size) -> Element<'_, Message> {
        let mut items = column![].spacing(U * 0.5).padding([U * 1.5, U * 1.5]);
        let mut last_group = None;
        for (idx, profile) in self.profiles.iter().enumerate() {
            let group = source_group_label(profile.source);
            if last_group != Some(group) {
                last_group = Some(group);
                items = items.push(
                    container(
                        text(group)
                            .size(10.5)
                            .font(font_ui_semibold())
                            .color(color(T.text.muted)),
                    )
                    .padding([U * 1.0, U * 2.0]),
                );
            }
            let active = profile.id == self.active_id;
            let selected = idx == self.dropdown_selected;
            let mut row_items = row![
                text(if active { "✓" } else { " " })
                    .size(T.fonts.log_size)
                    .color(color(T.status.ok))
                    .width(U * 3.5),
                column![
                    row![
                        text(&profile.name)
                            .size(T.fonts.ui_size)
                            .font(font_ui_medium())
                            .color(color(T.text.primary)),
                        profile.production.then(|| {
                            badge("PROD", T.text.error, T.bg.error, T.border.error_hint)
                        }),
                        profile.read_only.then(|| {
                            badge("RO", T.text.warn_card_title, T.bg.warn, T.border.divider)
                        }),
                    ]
                    .spacing(U * 1.5)
                    .align_y(Alignment::Center),
                    text(&profile.host)
                        .size(11.0)
                        .font(font_code())
                        .color(color(if selected {
                            T.text.secondary
                        } else {
                            T.text.muted
                        })),
                ]
                .spacing(U * 0.5)
                .width(Fill),
            ]
            .spacing(U * 1.0)
            .align_y(Alignment::Center);
            if profile.stacks_root.is_some() {
                row_items = row_items.push(text("stacks").size(10.5).color(color(T.text.muted)));
            }
            items = items.push(
                button(row_items)
                    .width(Fill)
                    .padding([U * 1.25, U * 2.0])
                    .style(move |_, status| button::Style {
                        background: Some(
                            color(if selected {
                                T.bg.selection
                            } else if status == button::Status::Hovered {
                                T.bg.hover
                            } else {
                                T.bg.panel
                            })
                            .into(),
                        ),
                        border: iced::border::rounded(U),
                        ..Default::default()
                    })
                    .on_press(Message::RequestSwitch(profile.id.clone())),
            );
        }

        let pending_box = self.pending_switch.as_ref().map(|(_, target_name)| {
            container(
                column![
                    text(format!(
                        "Unsaved Compose edits will be discarded when switching to {target_name}."
                    ))
                    .size(T.fonts.log_size)
                    .color(color(T.text.warn_card_text)),
                    row![
                        button(
                            text("Discard & Switch")
                                .size(T.fonts.log_size)
                                .font(font_ui_medium())
                        )
                        .padding([U, U * 2.0])
                        .style(danger_button_style)
                        .on_press(Message::ConfirmDiscardSwitch),
                        button(text("Cancel").size(T.fonts.log_size))
                            .padding([U, U * 2.0])
                            .style(secondary_button_style)
                            .on_press(Message::CancelPendingSwitch),
                    ]
                    .spacing(U * 1.5),
                ]
                .spacing(U * 1.5),
            )
            .padding(U * 2.0)
            .width(Fill)
            .style(|_| container::Style {
                background: Some(color(T.bg.warn).into()),
                ..Default::default()
            })
        });

        let error_box = self.error_banner.as_ref().map(|err| {
            container(text(err).size(T.fonts.log_size).color(color(T.text.error)))
                .padding([U * 1.5, U * 2.0])
                .width(Fill)
                .style(|_| container::Style {
                    background: Some(color(T.bg.error).into()),
                    ..Default::default()
                })
        });

        let footer = container(
            row![
                button(text("Reconnect").size(T.fonts.log_size))
                    .padding([U, U * 2.0])
                    .style(ghost_button_style(false))
                    .on_press(Message::Reconnect),
                button(text("Refresh").size(T.fonts.log_size))
                    .padding([U, U * 2.0])
                    .style(ghost_button_style(false))
                    .on_press(Message::Rediscover),
                Space::new().width(Fill),
                button(
                    text("Manage Connections…")
                        .size(T.fonts.log_size)
                        .font(font_ui_medium()),
                )
                .padding([U, U * 2.5])
                .style(secondary_button_style)
                .on_press(Message::OpenModal),
            ]
            .spacing(U * 1.0)
            .align_y(Alignment::Center),
        )
        .padding([U * 1.5, U * 2.0])
        .width(Fill);

        let card = mouse_area(
            container(column![
                scrollable(items).height(Length::Shrink).width(Fill),
                pending_box,
                error_box,
                h_divider(),
                footer,
            ])
            .width(360.0)
            .max_height(420.0)
            .clip(true)
            .style(|_| container::Style {
                background: Some(color(T.bg.panel).into()),
                border: iced::Border {
                    color: color(T.border.button),
                    width: 1.0,
                    radius: (U * 2.0).into(),
                },
                shadow: iced::Shadow {
                    color: iced::Color::from_rgba(0., 0., 0., 0.5),
                    offset: iced::Vector::new(0., 8.),
                    blur_radius: 24.,
                },
                ..Default::default()
            }),
        )
        .on_press(Message::Noop)
        .on_right_press(Message::Noop)
        .on_middle_press(Message::Noop)
        .on_scroll(|_| Message::Noop);

        let top = self
            .anchor
            .map(|r| r.y + r.height + U)
            .unwrap_or(T.sizes.toolbar + U * 0.5);
        let left = self
            .anchor
            .map(|r| r.x)
            .unwrap_or(U * 12.0)
            .clamp(8.0, (window.width - 360.0 - 8.0).max(8.0));
        let backdrop = mouse_area(
            container(card)
                .padding(Padding::new(0.).top(top).left(left))
                .width(Fill)
                .height(Fill),
        )
        .on_press(Message::CloseDropdown)
        .on_right_press(Message::CloseDropdown)
        .on_middle_press(Message::CloseDropdown)
        .on_scroll(|_| Message::Noop)
        .interaction(mouse::Interaction::Idle);

        pointer_shield(backdrop)
    }

    pub(crate) fn modal_view(&self, viewport: Size) -> Element<'_, Message> {
        let card_w = (viewport.width - 48.0).clamp(520.0, 780.0);
        let card_h = (viewport.height - 64.0).clamp(380.0, 560.0);

        let header = container(
            row![
                text("Manage Connections")
                    .size(T.fonts.ui_size + 1.0)
                    .font(font_ui_semibold())
                    .color(color(T.text.primary)),
                Space::new().width(Fill),
                button(text("+ New").size(T.fonts.log_size).font(font_ui_medium()))
                    .padding([U * 0.75, U * 2.0])
                    .style(secondary_button_style)
                    .on_press(Message::NewProfile),
                button(text("Refresh").size(T.fonts.log_size))
                    .padding([U * 0.75, U * 2.0])
                    .style(ghost_button_style(false))
                    .on_press(Message::Rediscover),
                button(text("×").size(T.fonts.ui_size + 1.0))
                    .padding([U * 0.5, U * 1.5])
                    .style(ghost_button_style(false))
                    .on_press(Message::CloseModal),
            ]
            .spacing(U * 1.5)
            .align_y(Alignment::Center),
        )
        .padding([U * 2.0, U * 3.0])
        .width(Fill);

        let mut list = column![].spacing(U * 0.5).padding(U * 1.5);
        for profile in &self.profiles {
            let is_editing =
                !self.is_new && self.editing_id.as_deref() == Some(profile.id.as_str());
            let is_active = profile.id == self.active_id;
            let row_content = column![
                row![
                    text(if is_active { "●" } else { "○" })
                        .size(10.0)
                        .color(color(if is_active { T.status.ok } else { T.text.muted })),
                    text(&profile.name)
                        .size(T.fonts.log_size)
                        .font(font_ui_medium())
                        .color(color(T.text.primary)),
                    Space::new().width(Fill),
                    profile.production.then(|| badge(
                        "PROD",
                        T.text.error,
                        T.bg.error,
                        T.border.error_hint
                    )),
                    profile.read_only.then(|| badge(
                        "RO",
                        T.text.warn_card_title,
                        T.bg.warn,
                        T.border.divider
                    )),
                ]
                .spacing(U * 1.0)
                .align_y(Alignment::Center),
                text(format!(
                    "{} · {}",
                    source_short_label(profile.source),
                    profile.host
                ))
                .size(11.0)
                .color(color(if is_editing {
                    T.text.secondary
                } else {
                    T.text.muted
                })),
            ]
            .spacing(U * 0.5);

            list = list.push(
                button(row_content)
                    .width(Fill)
                    .padding([U * 1.5, U * 2.0])
                    .style(move |_, status| button::Style {
                        background: Some(
                            color(if is_editing {
                                T.bg.selection
                            } else if status == button::Status::Hovered {
                                T.bg.hover
                            } else {
                                T.bg.panel
                            })
                            .into(),
                        ),
                        border: iced::border::rounded(U),
                        ..Default::default()
                    })
                    .on_press(Message::SelectFormProfile(profile.id.clone())),
            );
        }

        let form_heading = if self.is_new {
            "New Connection"
        } else {
            match self.form_source {
                ConnectionSource::Saved => "Saved Connection",
                ConnectionSource::Default => "Local Default (saving creates custom override)",
                ConnectionSource::DockerContext => {
                    "Docker CLI Context (saving creates saved profile)"
                }
                ConnectionSource::SshConfig => "SSH Config Host (saving creates saved profile)",
                ConnectionSource::Fake => "Demo Fixture Connection",
            }
        };

        let mut form = column![
            text(form_heading)
                .size(T.fonts.ui_size)
                .font(font_ui_semibold())
                .color(color(T.text.primary)),
            field_label("Display Name"),
            text_input("e.g. Rocky Production", &self.name)
                .on_input(Message::EditName)
                .padding([U * 1.5, U * 2.0])
                .size(T.fonts.log_size)
                .style(crate::filter_style)
                .width(Fill),
            field_label("Docker Endpoint URI"),
            text_input(
                "unix:///var/run/docker.sock or ssh://user@host[:port]",
                &self.host_url
            )
            .on_input(Message::EditHost)
            .padding([U * 1.5, U * 2.0])
            .size(T.fonts.log_size)
            .font(font_code())
            .style(crate::filter_style)
            .width(Fill),
            self.host_error
                .as_ref()
                .map(|err| { text(err).size(11.0).color(color(T.text.error)) }),
            field_label("Remote Stacks Root (optional)"),
            text_input("/app/data/stacks", &self.stacks_root)
                .on_input(Message::EditStacksRoot)
                .padding([U * 1.5, U * 2.0])
                .size(T.fonts.log_size)
                .font(font_code())
                .style(crate::filter_style)
                .width(Fill),
            column![
                checkbox(self.production)
                    .label("Production host (tinted toolbar + typed project confirmation)")
                    .on_toggle(Message::ToggleProduction)
                    .size(15.0)
                    .text_size(T.fonts.log_size),
                checkbox(self.read_only)
                    .label("Read-only mode (disable start, stop, restart, save & Compose writes)")
                    .on_toggle(Message::ToggleReadOnly)
                    .size(15.0)
                    .text_size(T.fonts.log_size),
            ]
            .spacing(U * 1.5),
        ]
        .spacing(U * 1.5);

        if let Some(res) = &self.test_result {
            let (bg, title_color, heading, detail) = match res {
                ConnectionTestResult::Ok {
                    server,
                    version,
                    latency_ms,
                } => (
                    T.bg.ok,
                    T.status.ok,
                    format!("Connected · {server} {version} ({latency_ms} ms)"),
                    None,
                ),
                ConnectionTestResult::Err { message, hint } => {
                    (T.bg.error, T.text.error, message.clone(), hint.clone())
                }
            };
            form = form.push(
                container(
                    column![
                        text(heading)
                            .size(T.fonts.log_size)
                            .font(font_ui_medium())
                            .color(color(title_color)),
                        detail.map(|h| { text(h).size(11.0).color(color(T.text.secondary)) }),
                    ]
                    .spacing(U * 0.75),
                )
                .padding(U * 2.0)
                .width(Fill)
                .style(move |_| container::Style {
                    background: Some(color(bg).into()),
                    border: iced::border::rounded(U * 1.5),
                    ..Default::default()
                }),
            );
        }

        if let Some(err) = &self.save_error {
            form = form.push(text(err).size(T.fonts.log_size).color(color(T.text.error)));
        }

        if let Some((_, target_name)) = &self.pending_switch {
            form = form.push(
                container(
                    column![
                        text(format!(
                            "Unsaved Compose edits will be discarded when switching to {target_name}."
                        ))
                        .size(T.fonts.log_size)
                        .color(color(T.text.warn_card_text)),
                        row![
                            button(
                                text("Discard & Switch")
                                    .size(T.fonts.log_size)
                                    .font(font_ui_medium())
                            )
                            .padding([U, U * 2.0])
                            .style(danger_button_style)
                            .on_press(Message::ConfirmDiscardSwitch),
                            button(text("Cancel").size(T.fonts.log_size))
                                .padding([U, U * 2.0])
                                .style(secondary_button_style)
                                .on_press(Message::CancelPendingSwitch),
                        ]
                        .spacing(U * 1.5),
                    ]
                    .spacing(U * 1.5),
                )
                .padding(U * 2.0)
                .width(Fill)
                .style(|_| container::Style {
                    background: Some(color(T.bg.warn).into()),
                    border: iced::border::rounded(U * 1.5),
                    ..Default::default()
                }),
            );
        }

        let delete_ctrl: Option<Element<'_, Message>> = if self.confirm_delete {
            Some(
                row![
                    button(
                        text("Confirm Delete")
                            .size(T.fonts.log_size)
                            .font(font_ui_medium()),
                    )
                    .padding([U * 1.25, U * 2.5])
                    .style(danger_button_style)
                    .on_press(Message::ConfirmDelete),
                    button(text("Cancel").size(T.fonts.log_size))
                        .padding([U * 1.25, U * 2.0])
                        .style(secondary_button_style)
                        .on_press(Message::CancelDelete),
                ]
                .spacing(U * 1.0)
                .into(),
            )
        } else if self.can_delete_current() {
            Some(
                button(text("Delete").size(T.fonts.log_size))
                    .padding([U * 1.25, U * 2.5])
                    .style(danger_button_style)
                    .on_press(Message::AskDelete)
                    .into(),
            )
        } else {
            None
        };

        let form_actions = row![
            button(
                text(if self.testing {
                    "Testing…"
                } else {
                    "Test Connection"
                })
                .size(T.fonts.log_size),
            )
            .padding([U * 1.25, U * 2.5])
            .style(secondary_button_style)
            .on_press_maybe((!self.testing).then_some(Message::TestConnection)),
            delete_ctrl,
            Space::new().width(Fill),
            button(text("Save").size(T.fonts.log_size))
                .padding([U * 1.25, U * 2.5])
                .style(secondary_button_style)
                .on_press(Message::SaveProfile),
            button(
                text("Save & Connect")
                    .size(T.fonts.log_size)
                    .font(font_ui_medium()),
            )
            .padding([U * 1.25, U * 3.0])
            .style(primary_button_style)
            .on_press(Message::SaveAndConnect),
        ]
        .spacing(U * 1.5)
        .align_y(Alignment::Center);

        let v_div = container(Space::new())
            .width(1.0)
            .height(Fill)
            .style(|_| container::Style::default().background(color(T.border.divider)));

        let body = row![
            container(scrollable(list).height(Fill).width(Fill))
                .width(Length::FillPortion(4))
                .height(Fill),
            v_div,
            container(
                column![
                    scrollable(container(form).padding(U * 3.0).width(Fill))
                        .height(Fill)
                        .width(Fill),
                    h_divider(),
                    container(form_actions)
                        .padding([U * 2.0, U * 3.0])
                        .width(Fill),
                ]
                .height(Fill),
            )
            .width(Length::FillPortion(7))
            .height(Fill),
        ]
        .height(Fill)
        .width(Fill);

        let card = mouse_area(
            container(column![header, h_divider(), body].height(Fill))
                .width(card_w)
                .height(card_h)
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
                        offset: iced::Vector::new(0., 8.),
                        blur_radius: 24.,
                    },
                    ..Default::default()
                }),
        )
        .on_press(Message::Noop)
        .on_right_press(Message::Noop)
        .on_middle_press(Message::Noop)
        .on_scroll(|_| Message::Noop)
        .interaction(mouse::Interaction::Idle);

        let backdrop = mouse_area(container(card).center(Fill).style(|_| container::Style {
            background: Some(iced::Color::from_rgba(0., 0., 0., 0.55).into()),
            ..Default::default()
        }))
        .on_press(Message::CloseModal)
        .on_right_press(Message::Noop)
        .on_middle_press(Message::Noop)
        .on_scroll(|_| Message::Noop)
        .interaction(mouse::Interaction::Idle);

        pointer_shield(backdrop)
    }
}

fn field_label<'a>(label: &'a str) -> Element<'a, Message> {
    text(label)
        .size(11.0)
        .font(font_ui_medium())
        .color(color(T.text.secondary))
        .into()
}

fn badge<'a>(
    label: &'a str,
    fg: crate::theme::Rgba,
    bg: crate::theme::Rgba,
    border: crate::theme::Rgba,
) -> Element<'a, Message> {
    container(
        text(label)
            .size(10.0)
            .font(font_ui_semibold())
            .color(color(fg)),
    )
    .padding([U * 0.25, U * 1.25])
    .style(move |_| container::Style {
        background: Some(color(bg).into()),
        border: iced::Border {
            color: color(border),
            width: 1.0,
            radius: U.into(),
        },
        ..Default::default()
    })
    .into()
}

fn source_group_label(source: ConnectionSource) -> &'static str {
    match source {
        ConnectionSource::Default | ConnectionSource::Saved => "Saved Connections",
        ConnectionSource::DockerContext => "Docker CLI Contexts",
        ConnectionSource::SshConfig => "SSH Config Hosts",
        ConnectionSource::Fake => "Demo Connections",
    }
}

fn source_short_label(source: ConnectionSource) -> &'static str {
    match source {
        ConnectionSource::Default => "default",
        ConnectionSource::Saved => "saved",
        ConnectionSource::DockerContext => "context",
        ConnectionSource::SshConfig => "ssh config",
        ConnectionSource::Fake => "demo",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Store, validate_connection_host};
    use std::sync::Mutex;
    use tokio::sync::mpsc;

    struct MockHost {
        inner: Mutex<MockState>,
    }

    struct MockState {
        profiles: Vec<ConnectionProfile>,
        active_id: String,
    }

    impl MockHost {
        fn new() -> Self {
            Self {
                inner: Mutex::new(MockState {
                    profiles: vec![
                        ConnectionProfile {
                            id: "local".into(),
                            name: "Local Docker".into(),
                            host: "unix:///var/run/docker.sock".into(),
                            source: ConnectionSource::Default,
                            production: false,
                            read_only: false,
                            stacks_root: None,
                        },
                        ConnectionProfile {
                            id: "saved:staging".into(),
                            name: "Staging".into(),
                            host: "tcp://10.0.0.5:2375".into(),
                            source: ConnectionSource::Saved,
                            production: false,
                            read_only: false,
                            stacks_root: None,
                        },
                    ],
                    active_id: "local".into(),
                }),
            }
        }
    }

    impl ConnectionHost for MockHost {
        fn snapshot(&self) -> (Vec<ConnectionProfile>, String) {
            let g = self.inner.lock().unwrap();
            (g.profiles.clone(), g.active_id.clone())
        }

        fn save_profile(
            &self,
            profile: ConnectionProfile,
        ) -> Result<(Vec<ConnectionProfile>, String), String> {
            let mut g = self.inner.lock().unwrap();
            if let Some(slot) = g.profiles.iter_mut().find(|p| p.id == profile.id) {
                *slot = profile;
            } else {
                g.profiles.push(profile);
            }
            Ok((g.profiles.clone(), g.active_id.clone()))
        }

        fn delete_profile(&self, id: &str) -> Result<(Vec<ConnectionProfile>, String), String> {
            let mut g = self.inner.lock().unwrap();
            g.profiles.retain(|p| p.id != id);
            Ok((g.profiles.clone(), g.active_id.clone()))
        }

        fn rediscover(&self) -> (Vec<ConnectionProfile>, String) {
            self.snapshot()
        }

        fn connect(&self, profile_id: &str) -> Result<SwitchedBackend, String> {
            let mut g = self.inner.lock().unwrap();
            let profile = g
                .profiles
                .iter()
                .find(|p| p.id == profile_id)
                .cloned()
                .ok_or_else(|| format!("unknown {profile_id}"))?;
            g.active_id = profile.id.clone();
            let (tx, _) = mpsc::channel(4);
            let backend = BackendId(format!("docker:{}", profile.host));
            Ok(SwitchedBackend {
                docker: DockerActions {
                    commands: tx,
                    endpoint: profile.host.clone(),
                    fake: true,
                },
                compose_actions: None,
                remote_compose: profile.host.starts_with("ssh://"),
                profile,
                backend,
            })
        }

        fn validate_host(&self, host: &str) -> Result<String, String> {
            validate_connection_host(host)
        }

        fn test_connection(
            &self,
            host: String,
        ) -> Pin<Box<dyn Future<Output = ConnectionTestResult> + Send>> {
            Box::pin(async move {
                match validate_connection_host(&host) {
                    Ok(_) => ConnectionTestResult::Ok {
                        server: "Docker Engine".into(),
                        version: "27.3.0".into(),
                        latency_ms: 5,
                    },
                    Err(message) => ConnectionTestResult::Err {
                        message,
                        hint: None,
                    },
                }
            })
        }
    }

    #[test]
    fn dirty_edit_guard_prompts_and_then_switches() {
        let _ = Store::new(Default::default());
        let host = Arc::new(MockHost::new());
        let mut mgr = Manager::new(host);
        assert_eq!(mgr.active_id(), "local");

        let (outcome, _) = mgr.update(Message::RequestSwitch("saved:staging".into()), true);
        assert!(matches!(outcome, Outcome::None));
        assert!(mgr.pending_switch.is_some());
        assert_eq!(mgr.active_id(), "local");

        let (outcome, _) = mgr.update(Message::ConfirmDiscardSwitch, true);
        match outcome {
            Outcome::Switched(switched) => assert_eq!(switched.profile.id, "saved:staging"),
            _ => panic!("expected Switched outcome"),
        }
        assert_eq!(mgr.active_id(), "saved:staging");
    }

    #[test]
    fn editing_active_metadata_updates_live_without_reconnecting() {
        let host = Arc::new(MockHost::new());
        let mut mgr = Manager::new(host);
        let _ = mgr.update(Message::OpenModal, false);
        let _ = mgr.update(Message::SelectFormProfile("saved:staging".into()), false);
        let (outcome, _) = mgr.update(Message::RequestSwitch("saved:staging".into()), false);
        assert!(matches!(outcome, Outcome::Switched(_)));

        let _ = mgr.update(Message::OpenModal, false);
        let _ = mgr.update(Message::ToggleProduction(true), false);
        let _ = mgr.update(Message::ToggleReadOnly(true), false);
        let (outcome, _) = mgr.update(Message::SaveProfile, false);
        match outcome {
            Outcome::ActiveMetadataUpdated(profile) => {
                assert!(profile.production);
                assert!(profile.read_only);
            }
            _ => panic!("expected ActiveMetadataUpdated"),
        }
    }

    #[test]
    fn stale_test_generation_results_are_ignored() {
        let host = Arc::new(MockHost::new());
        let mut mgr = Manager::new(host);
        let _ = mgr.update(Message::OpenModal, false);
        let _ = mgr.update(Message::EditHost("tcp://10.0.0.8:2375".into()), false);
        let _ = mgr.update(Message::TestConnection, false);
        let first_gen = mgr.test_generation;
        assert!(mgr.testing);

        // Start a second test before the first finishes.
        let _ = mgr.update(Message::TestConnection, false);
        let _ = mgr.update(
            Message::TestFinished(
                first_gen,
                ConnectionTestResult::Err {
                    message: "stale".into(),
                    hint: None,
                },
            ),
            false,
        );
        assert!(mgr.testing);
        assert!(mgr.test_result.is_none());

        let _ = mgr.update(
            Message::TestFinished(
                first_gen + 1,
                ConnectionTestResult::Ok {
                    server: "Docker Engine".into(),
                    version: "27.4.0".into(),
                    latency_ms: 9,
                },
            ),
            false,
        );
        assert!(!mgr.testing);
        assert!(matches!(
            mgr.test_result,
            Some(ConnectionTestResult::Ok { .. })
        ));
    }

    #[test]
    fn save_new_profile_validates_host_and_allows_delete_when_inactive() {
        let host = Arc::new(MockHost::new());
        let mut mgr = Manager::new(host);
        let _ = mgr.update(Message::NewProfile, false);
        let _ = mgr.update(Message::EditName("Lab".into()), false);
        let _ = mgr.update(Message::EditHost("ssh://user:secret@lab".into()), false);
        let (outcome, _) = mgr.update(Message::SaveProfile, false);
        assert!(matches!(outcome, Outcome::None));
        assert!(mgr.save_error.is_some());

        let _ = mgr.update(Message::EditHost("tcp://10.0.0.12:2375".into()), false);
        let (outcome, _) = mgr.update(Message::SaveProfile, false);
        assert!(matches!(outcome, Outcome::None));
        assert!(mgr.profiles().iter().any(|p| p.name == "Lab"));

        let _ = mgr.update(Message::AskDelete, false);
        assert!(mgr.confirm_delete);
        let _ = mgr.update(Message::ConfirmDelete, false);
        assert!(!mgr.profiles().iter().any(|p| p.name == "Lab"));
    }
}
