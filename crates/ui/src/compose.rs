//! Confirmed Compose project controls for one open project.

use crate::{T, color};
use dockyard_core::{Command, CommandEnvelope, CommandId, ProjectRef, Store};
use iced::{
    Element, Length,
    widget::{button, column, container, row, text, text_input, tooltip},
};
use tokio::sync::mpsc;

fn action_style(_: &iced::Theme, status: button::Status) -> button::Style {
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

#[derive(Clone, Debug)]
pub enum Message {
    Up,
    Down,
    Confirm,
    Cancel,
    TypeProject(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Intent {
    Up,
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
    next_id: u64,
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
            next_id: u64::MAX,
            status: Status::Idle,
        }
    }

    pub fn view(&self, enabled: bool) -> Element<'_, Message> {
        let busy = self.pending.is_some();
        let mut toolbar = row![
            text(format!("Compose · {}", self.project.name))
                .size(T.fonts.ui_size)
                .color(color(T.text.primary)),
            button(text("Up").size(T.fonts.log_size))
                .style(action_style)
                .on_press_maybe((enabled && !busy).then_some(Message::Up)),
            button(text("Down").size(T.fonts.log_size))
                .style(action_style)
                .on_press_maybe((enabled && !busy).then_some(Message::Down)),
        ]
        .spacing(T.sizes.unit * 2.0)
        .align_y(iced::Alignment::Center);
        if self.fake {
            toolbar = toolbar.push(
                text("SIMULATION")
                    .size(T.fonts.log_size)
                    .color(color(T.status.warn)),
            );
        }
        let mut body = column![toolbar].spacing(T.sizes.unit * 1.5);

        if let Some(intent) = self.confirmation {
            let (title, impact) = match intent {
                Intent::Up => (
                    format!("Start project {}?", self.project.name),
                    "Creates or recreates the project's service containers.",
                ),
                Intent::Down => (
                    format!("Take down project {}?", self.project.name),
                    "Stops and removes the project's containers and networks. Named volumes are kept.",
                ),
            };
            let down_confirmation: Element<'_, Message> = if intent == Intent::Down {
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
                                && (intent != Intent::Down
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
            Message::Up if enabled && self.pending.is_none() => {
                self.confirmation = Some(Intent::Up);
                self.status = Status::Idle;
            }
            Message::Down if enabled && self.pending.is_none() => {
                self.confirmation = Some(Intent::Down);
                self.typed_project.clear();
                self.status = Status::Idle;
            }
            Message::TypeProject(value) if self.confirmation == Some(Intent::Down) => {
                self.typed_project = value;
            }
            Message::Cancel => {
                self.confirmation = None;
                self.typed_project.clear();
            }
            Message::Confirm if enabled && self.pending.is_none() => {
                let Some(intent) = self.confirmation else {
                    return;
                };
                if intent == Intent::Down && self.typed_project != self.project.name {
                    return;
                }
                self.send(intent);
            }
            _ => {}
        }
    }

    fn send(&mut self, intent: Intent) {
        let id = CommandId(self.next_id);
        let command = match intent {
            Intent::Up => Command::ComposeUp(self.project.clone(), Vec::new()),
            Intent::Down => Command::ComposeDown(self.project.clone()),
        };
        let summary = match intent {
            Intent::Up => format!("Starting {}…", self.project.name),
            Intent::Down => format!("Taking down {}…", self.project.name),
        };
        let detail = match intent {
            Intent::Up => format!(
                "Waiting for Compose up to complete for {}.",
                self.project.name
            ),
            Intent::Down => format!(
                "Waiting for Compose down to complete for {}.",
                self.project.name
            ),
        };
        match self.commands.try_send(CommandEnvelope { id, cmd: command }) {
            Ok(()) => {
                self.next_id = self.next_id.saturating_sub(1);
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

    pub fn refresh(&mut self, store: &Store) -> Option<String> {
        let id = self.pending?;
        let result = store.command_result(id)?;
        let intent = self.pending_intent.take();
        self.pending = None;
        self.status = match result {
            Ok(()) => {
                let operation = if intent == Some(Intent::Up) {
                    "up"
                } else {
                    "down"
                };
                Status::Success {
                    summary: format!("Compose {operation} completed"),
                    detail: format!(
                        "Compose {operation} completed successfully for project {}.",
                        self.project.name
                    ),
                }
            }
            Err(error) => Status::Error {
                summary: "Compose command failed".into(),
                detail: error.to_string(),
            },
        };
        if matches!(self.status, Status::Success { .. }) && intent == Some(Intent::Up) {
            Some(self.project.name.clone())
        } else {
            None
        }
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
        assert_eq!(command.id, CommandId(u64::MAX));
        assert!(matches!(command.cmd, Command::ComposeUp(_, _)));
        assert!(controls.pending.is_some());

        let store = Store::new(Default::default());
        store.apply(BackendEvent::CommandDone(command.id, Ok(())));
        assert_eq!(controls.refresh(&store).as_deref(), Some("dev-stack"));
        assert!(matches!(controls.status, Status::Success { .. }));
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
