//! Keep server results scoped to the YAML tab, document version and caret.
use super::{INPUT_ID, Message, Tab, U};
use crate::{T, color, ghost_button_style, secondary_button_style};
use dockyard_editor::{
    Diagnostic,
    lsp::{Client, Completion, Event},
};
use iced::{
    Center, Element, Fill, Task,
    widget::{Space, button, container, operation, row, text},
};

#[derive(Default)]
pub(super) struct Yaml {
    client: Option<Client>,
    version: u64,
    status: Status,
    pub diagnostics: Vec<Diagnostic>,
    next_id: u64,
    pending: Option<u64>,
    items: Vec<Completion>,
    selected: usize,
    empty: bool,
}

#[derive(Default, PartialEq)]
enum Status {
    #[default]
    Starting,
    Ready,
    Unavailable,
    Stopped,
}

impl Yaml {
    pub fn started(&self) -> bool {
        self.client.is_some() || self.status != Status::Starting
    }

    pub fn start(&mut self, source: String) -> Task<Message> {
        if !crate::prefs::yaml_lsp() {
            return Task::none();
        }
        let (client, rx, worker) = Client::start(source);
        self.client = Some(client);
        self.version = 1;
        let events = iced::futures::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|event| (event, rx))
        });
        Task::batch([
            Task::run(events, Message::Server),
            Task::future(worker).map(Message::Server),
        ])
    }

    pub fn change(&mut self, source: &str) {
        self.dismiss();
        self.diagnostics.clear();
        self.version += 1;
        if let Some(client) = &self.client {
            client.change(self.version, source.to_owned());
        }
    }

    pub fn dismiss(&mut self) {
        self.pending = None;
        self.items.clear();
        self.selected = 0;
        self.empty = false;
    }

    pub fn receive(&mut self, event: Event) {
        match event {
            Event::Ready => self.status = Status::Ready,
            Event::Unavailable | Event::Stopped => {
                self.status = if matches!(event, Event::Unavailable) {
                    Status::Unavailable
                } else {
                    Status::Stopped
                };
                self.client = None;
                self.diagnostics.clear();
                self.dismiss();
            }
            Event::Diagnostics {
                version,
                diagnostics,
            } if version == self.version => self.diagnostics = diagnostics,
            Event::Completions { id, items } if Some(id) == self.pending => {
                self.pending = None;
                self.empty = items.is_empty();
                self.items = items;
            }
            _ => {}
        }
    }

    pub fn request(&mut self, tab: &Tab) -> Task<Message> {
        self.dismiss();
        if self.status == Status::Ready
            && let Some(client) = &self.client
        {
            let pos = tab.content.cursor().position;
            let byte = tab
                .source
                .split_inclusive('\n')
                .take(pos.line)
                .map(str::len)
                .sum::<usize>()
                + pos.column;
            self.next_id += 1;
            self.pending = Some(self.next_id);
            client.complete(self.next_id, byte);
        }
        operation::focus(INPUT_ID)
    }

    pub fn move_by(&mut self, delta: isize) {
        if !self.items.is_empty() {
            self.selected =
                (self.selected as isize + delta).rem_euclid(self.items.len() as isize) as usize;
        }
    }

    pub fn active(&self) -> bool {
        !self.items.is_empty()
    }

    pub fn take(&mut self) -> Option<Completion> {
        let result = self.items.get(self.selected).cloned();
        self.dismiss();
        result
    }

    pub fn control(&self) -> Element<'_, Message> {
        let label = match self.status {
            Status::Starting => "YAML starting…",
            Status::Unavailable => "YAML server unavailable",
            Status::Stopped => "YAML server stopped",
            Status::Ready if self.pending.is_some() => "Completing…",
            Status::Ready if self.empty => "No matches",
            Status::Ready => "✓ Complete",
        };
        let label_color = if self.status == Status::Ready && self.pending.is_none() && !self.empty {
            T.status.ok
        } else {
            T.text.secondary
        };
        let mut control = button(text(label).size(T.fonts.log_size).color(color(label_color)))
            .padding([U, U * 2.])
            .style(ghost_button_style(false));
        if self.status == Status::Ready {
            control = control.on_press(Message::Complete);
        }
        control.into()
    }

    pub fn choices(&self) -> Element<'_, Message> {
        let small = |s: &'static str| {
            button(text(s).size(T.fonts.log_size))
                .padding([U * 0.75, U * 2.])
                .style(secondary_button_style)
        };
        let ghost = |s: &'static str| {
            button(text(s).size(T.fonts.log_size))
                .padding([U * 0.75, U * 1.5])
                .style(ghost_button_style(false))
        };
        container(
            row![
                text(format!("{} / {}", self.selected + 1, self.items.len()))
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
                ghost("‹").on_press(Message::Cycle(-1)),
                ghost("›").on_press(Message::Cycle(1)),
                button(
                    container(
                        text(&self.items[self.selected].label)
                            .size(T.fonts.ui_size)
                            .color(color(T.text.primary)),
                    )
                    .padding([U * 0.75, U * 2.])
                    .style(|_| container::Style {
                        background: Some(color(T.bg.selection).into()),
                        border: iced::border::rounded(U),
                        ..Default::default()
                    }),
                )
                .padding(0)
                .style(ghost_button_style(false))
                .on_press(Message::Accept),
                Space::new().width(Fill),
                small("Insert").on_press(Message::Accept),
                ghost("Dismiss").on_press(Message::Dismiss),
            ]
            .spacing(U * 1.5)
            .align_y(Center),
        )
        .padding([U, U * 3.])
        .width(Fill)
        .style(|_| container::Style::default().background(color(T.bg.panel)))
        .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::Editor;
    use dockyard_core::{BackendId, Store};
    use iced::widget::text_editor::{Action, Edit};

    fn completion(id: u64) -> Message {
        Message::Server(Event::Completions {
            id,
            items: vec![Completion {
                label: "image".into(),
                range: 0..3,
                replacement: "image: ".into(),
            }],
        })
    }

    #[test]
    fn only_current_suggestions_can_edit_the_yaml_tab() {
        let mut editor = Editor::examples(vec![]);
        let _worker = editor.start_yaml();
        let store = Store::new(Default::default());
        let backend = BackendId("demo".into());
        let send = |e: &mut Editor, msg| {
            let _ = e.update(msg, &store, &backend);
        };
        send(&mut editor, Message::Server(Event::Ready));
        send(&mut editor, Message::Action(Action::SelectAll));
        send(
            &mut editor,
            Message::Action(Action::Edit(Edit::Paste(std::sync::Arc::new("ima".into())))),
        );
        send(&mut editor, Message::Complete);
        send(&mut editor, Message::Select(1));
        send(&mut editor, completion(1));
        assert!(!editor.yaml.active());
        send(&mut editor, Message::Select(0));
        send(&mut editor, Message::Complete);
        send(&mut editor, completion(2));
        assert!(editor.yaml.active());
        send(&mut editor, Message::Accept);
        assert_eq!(editor.tabs[0].source, "image: ");
        send(&mut editor, Message::Undo);
        assert_eq!(editor.tabs[0].source, "ima");
        send(&mut editor, Message::Server(Event::Stopped));
        assert!(!editor.yaml.active());
        assert!(editor.yaml.client.is_none());
    }

    #[test]
    fn outdated_diagnostics_and_dismissed_requests_are_ignored() {
        let mut yaml = Yaml::default();
        yaml.change("é");
        let diagnostics = |version| Event::Diagnostics {
            version,
            diagnostics: vec![Diagnostic {
                message: "test".into(),
                range: 0..2,
                fix: None,
            }],
        };
        yaml.receive(diagnostics(1));
        assert_eq!(yaml.diagnostics.len(), 1);
        yaml.change("updated");
        yaml.receive(diagnostics(1));
        assert!(yaml.diagnostics.is_empty());
        yaml.pending = Some(3);
        yaml.dismiss();
        yaml.receive(Event::Completions {
            id: 3,
            items: vec![],
        });
        assert!(!yaml.empty);
    }
}
