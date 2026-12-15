//! Confirmed Compose project controls for one open project.

use crate::{T, color};
use dockyard_core::{Command, CommandEnvelope, CommandId, ProjectRef, Store};
use iced::{
    Element, Length,
    widget::{button, column, container, row, text, text_input, tooltip},
};
use tokio::sync::mpsc;

pub(crate) fn action_style(_: &iced::Theme, status: button::Status) -> button::Style {
    let disabled = status == button::Status::Disabled;
    button::Style {
        background: Some(
            color(match status {
                button::Status::Disabled => T.bg.panel,
                button::Status::Hovered => T.bg.hover,
                _ => T.bg.active,
            })
            .into(),
        ),
        text_color: color(if disabled {
            T.text.secondary
        } else {
            T.text.primary
        }),
        border: iced::border::rounded(T.sizes.unit),
        ..Default::default()
    }
}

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
        }
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn project_name(&self) -> &str {
        &self.project.name
    }

    pub fn saved(&mut self) {
        self.status = Status::Success {
            summary: "Saved Compose file".into(),
            detail: format!("Saved changes for project {}.", self.project.name),
        };
    }

    pub fn save_failed(&mut self, detail: String) {
        self.status = Status::Error {
            summary: "Could not save Compose file".into(),
            detail,
        };
    }

    pub fn view(
        &self,
        enabled: bool,
        dirty: bool,
        can_save: bool,
        service: Option<&str>,
    ) -> Element<'_, Message> {
        let busy = self.pending.is_some();
        let mut toolbar = row![
            text(format!("Compose · {}", self.project.name))
                .size(T.fonts.ui_size)
                .color(color(T.text.primary)),
        ]
        .spacing(T.sizes.unit * 2.0)
        .align_y(iced::Alignment::Center);
        if can_save {
            toolbar = toolbar.push(
                button(text("Save").size(T.fonts.log_size))
                    .style(action_style)
                    .on_press_maybe((dirty && !busy).then_some(Message::Save)),
            );
        }
        toolbar = toolbar.push(
            button(text("Up").size(T.fonts.log_size))
                .style(action_style)
                .on_press_maybe((enabled && !busy).then_some(Message::Up)),
        );
        if let Some(service) = service {
            toolbar = toolbar.push(
                button(text(format!("Recreate {service}")).size(T.fonts.log_size))
                    .style(action_style)
                    .on_press_maybe(
                        (enabled && !busy).then(|| Message::Recreate(service.to_owned())),
                    ),
            );
        }
        toolbar = toolbar.push(
            button(text("Down").size(T.fonts.log_size))
                .style(action_style)
                .on_press_maybe((enabled && !busy).then_some(Message::Down)),
        );
        if self.fake {
            toolbar = toolbar.push(
                text("SIMULATION")
                    .size(T.fonts.log_size)
                    .color(color(T.status.warn)),
            );
        }
        let mut body = column![toolbar].spacing(T.sizes.unit * 1.5);

        if let Some(intent) = &self.confirmation {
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
            let down_confirmation: Element<'_, Message> = if matches!(intent, Intent::Down) {
                column![
                    text("Type the project name to confirm")
                        .size(T.fonts.log_size)
                        .color(color(T.text.secondary)),
                    text_input("project name", &self.typed_project)
                        .on_input(Message::TypeProject)
                        .width(Length::Fill),
                ]
                .spacing(T.sizes.unit)
                .into()
            } else {
                column![].into()
            };
            body = body.push(
                row![
                    column![
                        text(title).size(T.fonts.ui_size),
                        text(impact)
                            .size(T.fonts.log_size)
                            .color(color(T.text.secondary)),
                    ]
                    .spacing(T.sizes.unit)
                    .width(Length::FillPortion(2)),
                    down_confirmation,
                    button(text("Confirm").size(T.fonts.log_size))
                        .style(action_style)
                        .on_press_maybe(
                            (enabled
                                && !busy
                                && (!matches!(intent, Intent::Down)
                                    || self.typed_project == self.project.name))
                                .then_some(Message::Confirm),
                        ),
                    button(text("Cancel").size(T.fonts.log_size))
                        .style(action_style)
                        .on_press(Message::Cancel),
                ]
                .spacing(T.sizes.unit * 2.0)
                .align_y(iced::Alignment::Center),
            );
        }

        match &self.status {
            Status::Idle => {}
            Status::Pending { summary, detail } | Status::Success { summary, detail } => {
                body = body.push(tooltip(
                    text(summary.clone()).size(T.fonts.log_size),
                    text(detail.clone()).size(T.fonts.log_size),
                    iced::widget::tooltip::Position::Top,
                ));
            }
            Status::Error { summary, detail } => {
                body = body.push(tooltip(
                    text(summary.clone())
                        .size(T.fonts.log_size)
                        .color(color(T.text.error)),
                    text(detail.clone()).size(T.fonts.log_size),
                    iced::widget::tooltip::Position::Top,
                ));
            }
        }

        container(body)
            .padding([T.sizes.unit, T.sizes.unit * 2.0])
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(color(T.bg.panel).into()),
                ..Default::default()
            })
            .into()
    }

    pub fn update(&mut self, msg: Message, enabled: bool) {
        match msg {
            Message::Save => {}
            Message::Up if enabled && self.pending.is_none() => {
                self.confirmation = Some(Intent::Up);
                self.status = Status::Idle;
            }
            Message::Recreate(service)
                if enabled && self.pending.is_none() && !service.is_empty() =>
            {
                self.confirmation = Some(Intent::Recreate(service));
                self.status = Status::Idle;
            }
            Message::Down if enabled && self.pending.is_none() => {
                self.confirmation = Some(Intent::Down);
                self.typed_project.clear();
                self.status = Status::Idle;
            }
            Message::TypeProject(value) if matches!(self.confirmation, Some(Intent::Down)) => {
                self.typed_project = value;
            }
            Message::Cancel => {
                self.confirmation = None;
                self.typed_project.clear();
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
    }
}
