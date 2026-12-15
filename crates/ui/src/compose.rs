//! Confirmed Compose project controls for one open project.

use crate::{
    T, color, danger_button_style, font_ui_medium, font_ui_semibold, ghost_button_style, h_divider,
    primary_button_style, secondary_button_style, tooltip_box,
};
use dockyard_core::{Command, CommandEnvelope, CommandId, ProjectRef, Store};
use iced::{
    Alignment, Element, Length,
    widget::{Space, button, column, container, row, text, text_input, tooltip},
};
use tokio::sync::mpsc;

const U: f32 = T.sizes.unit;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Focus {
    Project(String),
    Service(String, String),
}

#[derive(Clone, Debug)]
pub enum Message {
    Save,
    Up,
    Recreate(String),
    Down,
    Confirm,
    Cancel,
    TypeProject(String),
    DismissStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Intent {
    Up,
    Recreate(String),
    Down,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Status {
    Idle,
    Pending { summary: String, detail: String },
    Success { summary: String, detail: String },
    Error { summary: String, detail: String },
}

/// Safe, confirmation-gated Compose controls for a single project.
pub struct Controls {
    project: ProjectRef,
    commands: mpsc::Sender<CommandEnvelope>,
    fake: bool,
    confirmation: Option<Intent>,
    typed_project: String,
    pending: Option<CommandId>,
    pending_intent: Option<Intent>,
    status: Status,
    just_saved: bool,
}

impl Controls {
    pub fn new(project: ProjectRef, commands: mpsc::Sender<CommandEnvelope>, fake: bool) -> Self {
        Self {
            project,
            commands,
            fake,
            confirmation: None,
            typed_project: String::new(),
            pending: None,
            pending_intent: None,
            status: Status::Idle,
            just_saved: false,
        }
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn has_confirmation(&self) -> bool {
        self.confirmation.is_some()
    }

    pub fn project_name(&self) -> &str {
        &self.project.name
    }

    pub fn saved(&mut self) {
        self.just_saved = true;
        self.status = Status::Success {
            summary: "Saved Compose file".into(),
            detail: format!("Saved changes for project {}.", self.project.name),
        };
    }

    pub fn save_failed(&mut self, detail: String) {
        self.just_saved = false;
        self.status = Status::Error {
            summary: "Could not save Compose file".into(),
            detail,
        };
    }

    pub fn toolbar_items(
        &self,
        enabled: bool,
        dirty: bool,
        can_save: bool,
        service: Option<&str>,
    ) -> Element<'_, Message> {
        let busy = self.pending.is_some();
        let project_pill = container(
            row![
                text(&self.project.name)
                    .size(T.fonts.log_size)
                    .font(font_ui_medium())
                    .color(color(T.text.primary)),
                text(" (compose)")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            ]
            .align_y(Alignment::Center),
        )
        .padding([U, U * 2.5])
        .style(|_| container::Style {
            background: Some(color(T.bg.hover).into()),
            border: iced::border::rounded(U * 1.5),
            ..Default::default()
        });
        let mut toolbar = row![project_pill]
            .spacing(U * 1.5)
            .align_y(Alignment::Center);
        if can_save {
            let can_press_save = dirty && !busy;
            let save_style = if can_press_save {
                primary_button_style
            } else {
                secondary_button_style
            };
            let save_label = if can_press_save { "Save •" } else { "Save" };
            let save_tip = if cfg!(target_os = "macos") {
                "Save Compose file (⌘S)"
            } else {
                "Save Compose file (Ctrl+S)"
            };
            toolbar = toolbar.push(tooltip(
                button(
                    text(save_label)
                        .size(T.fonts.log_size)
                        .font(font_ui_medium()),
                )
                .padding([U * 1.25, U * 2.5])
                .style(save_style)
                .on_press_maybe(can_press_save.then_some(Message::Save)),
                tooltip_box(save_tip),
                tooltip::Position::Bottom,
            ));
        }
        let up_tip = if busy {
            "Compose action in progress"
        } else if !enabled {
            "Connect Docker and save edits to run Compose up"
        } else {
            "Compose up"
        };
        toolbar = toolbar.push(tooltip(
            button(
                row![
                    text("▶")
                        .size(T.fonts.log_size)
                        .color(color(if enabled && !busy {
                            T.status.ok
                        } else {
                            T.text.muted
                        })),
                    text("Up").size(T.fonts.log_size),
                ]
                .spacing(U)
                .align_y(Alignment::Center),
            )
            .padding([U * 1.25, U * 2.])
            .style(ghost_button_style(false))
            .on_press_maybe((enabled && !busy).then_some(Message::Up)),
            tooltip_box(up_tip),
            tooltip::Position::Bottom,
        ));
        if let Some(service) = service {
            toolbar = toolbar.push(
                button(text(format!("Recreate {service}")).size(T.fonts.log_size))
                    .padding([U * 1.25, U * 2.5])
                    .style(secondary_button_style)
                    .on_press_maybe(
                        (enabled && !busy).then(|| Message::Recreate(service.to_owned())),
                    ),
            );
        }
        let down_tip = if busy {
            "Compose action in progress"
        } else if !enabled {
            "Connect Docker and save edits to run Compose down"
        } else {
            "Compose down"
        };
        toolbar = toolbar.push(tooltip(
            button(
                row![
                    text("■")
                        .size(T.fonts.log_size - 1.0)
                        .color(color(if enabled && !busy {
                            T.status.error
                        } else {
                            T.text.muted
                        })),
                    text("Down").size(T.fonts.log_size),
                ]
                .spacing(U)
                .align_y(Alignment::Center),
            )
            .padding([U * 1.25, U * 2.])
            .style(ghost_button_style(false))
            .on_press_maybe((enabled && !busy).then_some(Message::Down)),
            tooltip_box(down_tip),
            tooltip::Position::Bottom,
        ));
        toolbar.into()
    }

    pub fn banner(&self, enabled: bool, service: Option<&str>) -> Option<Element<'_, Message>> {
        let busy = self.pending.is_some();
        if let Some(intent) = &self.confirmation {
            let is_down = matches!(intent, Intent::Down);
            let (title, impact) = match intent {
                Intent::Up => (
                    format!("Start project {}?", self.project.name),
                    "Creates or recreates the project's service containers.",
                ),
                Intent::Recreate(service) => (
                    format!("Recreate service {service}?"),
                    if self.fake {
                        "Simulates docker compose up --detach for this service."
                    } else {
                        "Runs docker compose up --detach for this service using the saved file."
                    },
                ),
                Intent::Down => (
                    format!("Take down project {}?", self.project.name),
                    "Stops and removes the project's containers and networks. Named volumes are kept.",
                ),
            };
            let title_color = if is_down {
                T.text.warn_card_title
            } else {
                T.text.primary
            };
            let impact_color = if is_down {
                T.text.warn_card_text
            } else {
                T.text.secondary
            };
            let mut row_items = row![
                column![
                    text(title)
                        .size(T.fonts.ui_size)
                        .font(font_ui_semibold())
                        .color(color(title_color)),
                    text(impact)
                        .size(T.fonts.log_size)
                        .color(color(impact_color)),
                ]
                .spacing(U * 0.5)
                .width(Length::FillPortion(2)),
            ]
            .spacing(U * 2.0)
            .align_y(Alignment::Center);
            if is_down {
                row_items = row_items.push(
                    column![
                        text("Type the project name to confirm")
                            .size(T.fonts.log_size)
                            .color(color(T.text.warn_card_text)),
                        text_input("project name", &self.typed_project)
                            .on_input(Message::TypeProject)
                            .style(crate::filter_style)
                            .size(T.fonts.log_size)
                            .padding(U * 1.5)
                            .width(Length::Fill),
                    ]
                    .spacing(U)
                    .width(Length::Fill),
                );
            }
            let confirm_style = if is_down {
                danger_button_style
            } else {
                primary_button_style
            };
            row_items = row_items
                .push(
                    button(
                        text("Confirm")
                            .size(T.fonts.log_size)
                            .font(font_ui_medium()),
                    )
                    .padding([U * 1.5, U * 3.])
                    .style(confirm_style)
                    .on_press_maybe(
                        (enabled && !busy && (!is_down || self.typed_project == self.project.name))
                            .then_some(Message::Confirm),
                    ),
                )
                .push(
                    button(text("Cancel").size(T.fonts.log_size))
                        .padding([U * 1.5, U * 3.])
                        .style(secondary_button_style)
                        .on_press(Message::Cancel),
                );
            let bg = if is_down { T.bg.warn } else { T.bg.panel };
            return Some(
                column![
                    container(row_items)
                        .padding([U * 2., U * 3.])
                        .width(Length::Fill)
                        .style(move |_| container::Style {
                            background: Some(color(bg).into()),
                            ..Default::default()
                        }),
                    h_divider(),
                ]
                .into(),
            );
        }

        let (bg, summary, summary_color, detail, detail_color) = match &self.status {
            Status::Idle => return None,
            Status::Pending { summary, detail } => (
                T.bg.panel,
                summary.as_str(),
                T.text.primary,
                detail.as_str(),
                T.text.secondary,
            ),
            Status::Success { summary, detail } => (
                T.bg.ok,
                summary.as_str(),
                T.status.ok,
                detail.as_str(),
                T.text.primary,
            ),
            Status::Error { summary, detail } => (
                T.bg.error,
                summary.as_str(),
                T.text.error,
                detail.as_str(),
                T.text.primary,
            ),
        };
        let mut status_row = row![
            text(summary)
                .size(T.fonts.log_size)
                .font(font_ui_semibold())
                .color(color(summary_color)),
            text(detail)
                .size(T.fonts.log_size)
                .color(color(detail_color)),
            Space::new().width(Length::Fill),
        ]
        .spacing(U * 2.)
        .align_y(Alignment::Center);
        if self.just_saved && enabled && !busy {
            let (cta_label, cta_msg) = match service {
                Some(service) => (
                    format!("Recreate {service}"),
                    Message::Recreate(service.to_owned()),
                ),
                None => ("Compose Up".to_owned(), Message::Up),
            };
            status_row = status_row.push(
                button(
                    text(cta_label)
                        .size(T.fonts.log_size)
                        .font(font_ui_medium()),
                )
                .padding([U, U * 2.5])
                .style(primary_button_style)
                .on_press(cta_msg),
            );
        }
        if !busy {
            status_row = status_row.push(
                button(text("×").size(T.fonts.ui_size))
                    .padding([U * 0.5, U * 1.5])
                    .style(ghost_button_style(false))
                    .on_press(Message::DismissStatus),
            );
        }
        Some(
            column![
                container(status_row)
                    .padding([U * 1.5, U * 3.])
                    .width(Length::Fill)
                    .style(move |_| container::Style {
                        background: Some(color(bg).into()),
                        ..Default::default()
                    }),
                h_divider(),
            ]
            .into(),
        )
    }

    pub fn update(&mut self, msg: Message, enabled: bool) {
        match msg {
            Message::Save => {}
            Message::Up if enabled && self.pending.is_none() => {
                self.confirmation = Some(Intent::Up);
                self.status = Status::Idle;
                self.just_saved = false;
            }
            Message::Recreate(service)
                if enabled && self.pending.is_none() && !service.is_empty() =>
            {
                self.confirmation = Some(Intent::Recreate(service));
                self.status = Status::Idle;
                self.just_saved = false;
            }
            Message::Down if enabled && self.pending.is_none() => {
                self.confirmation = Some(Intent::Down);
                self.typed_project.clear();
                self.status = Status::Idle;
                self.just_saved = false;
            }
            Message::TypeProject(value) if matches!(self.confirmation, Some(Intent::Down)) => {
                self.typed_project = value;
            }
            Message::Cancel => {
                self.confirmation = None;
                self.typed_project.clear();
            }
            Message::DismissStatus => {
                if self.pending.is_none() {
                    self.status = Status::Idle;
                    self.just_saved = false;
                }
            }
            Message::Confirm if enabled && self.pending.is_none() => {
                let Some(intent) = self.confirmation.clone() else {
                    return;
                };
                if matches!(intent, Intent::Down) && self.typed_project != self.project.name {
                    return;
                }
                self.send(intent);
            }
            _ => {}
        }
    }

    fn send(&mut self, intent: Intent) {
        let id = crate::next_command_id();
        let command = match &intent {
            Intent::Up => Command::ComposeUp(self.project.clone(), Vec::new()),
            Intent::Recreate(service) => {
                Command::ComposeUp(self.project.clone(), vec![service.clone()])
            }
            Intent::Down => Command::ComposeDown(self.project.clone()),
        };
        let summary = match &intent {
            Intent::Up => format!("Starting {}…", self.project.name),
            Intent::Recreate(service) => format!("Recreating {service}…"),
            Intent::Down => format!("Taking down {}…", self.project.name),
        };
        let detail = match &intent {
            Intent::Up => format!(
                "Waiting for Compose up to complete for {}.",
                self.project.name
            ),
            Intent::Recreate(service) => format!(
                "Waiting for Compose up to recreate {service} in {}.",
                self.project.name
            ),
            Intent::Down => format!(
                "Waiting for Compose down to complete for {}.",
                self.project.name
            ),
        };
        match self.commands.try_send(CommandEnvelope { id, cmd: command }) {
            Ok(()) => {
                self.pending = Some(id);
                self.pending_intent = Some(intent);
                self.status = Status::Pending { summary, detail };
                self.confirmation = None;
                self.typed_project.clear();
            }
            Err(error) => {
                let detail = match error {
                    mpsc::error::TrySendError::Full(_) => "Command queue is full.".to_owned(),
                    mpsc::error::TrySendError::Closed(_) => {
                        "Backend command channel is closed.".to_owned()
                    }
                };
                self.status = Status::Error {
                    summary: "Could not send Compose command".into(),
                    detail,
                };
            }
        }
    }

    pub fn refresh(&mut self, store: &Store) -> Option<Focus> {
        let id = self.pending?;
        let result = store.command_result(id)?;
        let intent = self.pending_intent.take();
        self.pending = None;
        self.just_saved = false;
        let focus = match (&result, &intent) {
            (Ok(()), Some(Intent::Up)) => Some(Focus::Project(self.project.name.clone())),
            (Ok(()), Some(Intent::Recreate(service))) => {
                Some(Focus::Service(self.project.name.clone(), service.clone()))
            }
            _ => None,
        };
        self.status = match (result, intent) {
            (Ok(()), Some(Intent::Recreate(service))) => Status::Success {
                summary: format!("Recreated {service}"),
                detail: format!(
                    "Compose up completed for service {service} in {}.",
                    self.project.name
                ),
            },
            (Ok(()), Some(Intent::Up)) => Status::Success {
                summary: "Compose up completed".into(),
                detail: format!(
                    "Compose up completed successfully for project {}.",
                    self.project.name
                ),
            },
            (Ok(()), _) => Status::Success {
                summary: "Compose down completed".into(),
                detail: format!(
                    "Compose down completed successfully for project {}.",
                    self.project.name
                ),
            },
            (Err(error), _) => Status::Error {
                summary: "Compose command failed".into(),
                detail: error.to_string(),
            },
        };
        focus
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{BackendError, BackendEvent};

    fn controls() -> (Controls, mpsc::Receiver<CommandEnvelope>) {
        let (tx, rx) = mpsc::channel(2);
        (
            Controls::new(
                ProjectRef {
                    name: "dev-stack".into(),
                    files: vec![],
                    workdir: ".".into(),
                },
                tx,
                false,
            ),
            rx,
        )
    }

    #[tokio::test]
    async fn up_requires_confirmation_and_respects_disabled_state() {
        let (mut controls, mut rx) = controls();
        controls.update(Message::Up, false);
        assert!(rx.try_recv().is_err());
        controls.update(Message::Up, true);
        assert!(rx.try_recv().is_err());
        controls.update(Message::Confirm, false);
        assert!(rx.try_recv().is_err());
        controls.update(Message::Confirm, true);
        let command = rx.recv().await.unwrap();
        assert!(command.id.0 > u64::MAX / 2);
        assert!(matches!(command.cmd, Command::ComposeUp(_, _)));
        assert!(controls.pending.is_some());

        let store = Store::new(Default::default());
        store.apply(BackendEvent::CommandDone(command.id, Ok(())));
        assert_eq!(
            controls.refresh(&store),
            Some(Focus::Project("dev-stack".into()))
        );
        assert!(matches!(controls.status, Status::Success { .. }));
    }

    #[tokio::test]
    async fn recreate_service_confirms_dispatches_single_service_and_focuses_it() {
        let (mut controls, mut rx) = controls();
        controls.saved();
        assert!(matches!(controls.status, Status::Success { .. }));
        controls.save_failed("changed on disk".into());
        assert!(matches!(
            &controls.status,
            Status::Error { detail, .. } if detail == "changed on disk"
        ));

        controls.update(Message::Recreate("redis".into()), false);
        assert!(controls.confirmation.is_none());
        controls.update(Message::Recreate("redis".into()), true);
        assert_eq!(
            controls.confirmation,
            Some(Intent::Recreate("redis".into()))
        );
        controls.update(Message::Confirm, true);
        let command = rx.recv().await.unwrap();
        assert_eq!(
            command.cmd,
            Command::ComposeUp(
                ProjectRef {
                    name: "dev-stack".into(),
                    files: vec![],
                    workdir: ".".into(),
                },
                vec!["redis".into()]
            )
        );
        let store = Store::new(Default::default());
        store.apply(BackendEvent::CommandDone(command.id, Ok(())));
        assert_eq!(
            controls.refresh(&store),
            Some(Focus::Service("dev-stack".into(), "redis".into()))
        );
        assert!(matches!(
            &controls.status,
            Status::Success { summary, .. } if summary == "Recreated redis"
        ));
    }

    #[tokio::test]
    async fn down_requires_exact_project_name_and_results_refresh_busy_state() {
        let (mut controls, mut rx) = controls();
        controls.update(Message::Down, true);
        controls.update(Message::Confirm, true);
        assert!(rx.try_recv().is_err());
        controls.update(Message::TypeProject("dev-stackx".into()), true);
        controls.update(Message::Confirm, true);
        assert!(rx.try_recv().is_err());
        controls.update(Message::TypeProject("dev-stack".into()), true);
        controls.update(Message::Confirm, true);
        let command = rx.recv().await.unwrap();
        assert!(matches!(command.cmd, Command::ComposeDown(_)));
        controls.update(Message::Up, true);
        assert!(controls.confirmation.is_none());

        let store = Store::new(Default::default());
        store.apply(BackendEvent::CommandDone(
            command.id,
            Err(BackendError::Failed("compose failed".into())),
        ));
        assert_eq!(controls.refresh(&store), None);
        assert!(controls.pending.is_none());
        assert!(matches!(
            &controls.status,
            Status::Error { detail, .. } if detail == "failed: compose failed"
        ));
        controls.update(Message::DismissStatus, true);
        assert_eq!(controls.status, Status::Idle);
    }
}
