//! The native editor owns shaping, selection, clipboard and viewport state per tab.
use crate::{T, color};
use dockyard_editor::{EXAMPLES, History, Language, Syntax, Token};
use iced::{
    Center, Element, Fill, Font, Length,
    advanced::text::{Highlighter, highlighter::Format},
    keyboard::{Key, key::Named},
    widget::{Space, button, column, container, row, text, text_editor},
};
use std::{ops::Range, sync::Arc};

const U: f32 = T.sizes.unit;

type Span = (Range<usize>, Token);

#[derive(Clone)]
struct Highlights(Arc<Vec<Vec<Span>>>);

impl PartialEq for Highlights {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

struct Lines {
    spans: Highlights,
    next: usize,
}

impl Highlighter for Lines {
    type Settings = Highlights;
    type Highlight = Token;
    type Iterator<'a> = std::iter::Cloned<std::slice::Iter<'a, Span>>;

    fn new(settings: &Highlights) -> Self {
        Self {
            spans: settings.clone(),
            next: 0,
        }
    }
    fn update(&mut self, settings: &Highlights) {
        *self = Self::new(settings);
    }
    fn change_line(&mut self, line: usize) {
        self.next = self.next.min(line);
    }
    fn current_line(&self) -> usize {
        self.next
    }
    fn highlight_line(&mut self, _: &str) -> Self::Iterator<'_> {
        let line = self.next;
        self.next += 1;
        self.spans
            .0
            .get(line)
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .cloned()
    }
}

fn format_token(token: &Token, _: &iced::Theme) -> Format<Font> {
    Format {
        color: Some(color(match token {
            Token::Key => T.syntax.key,
            Token::String => T.syntax.string,
            Token::Number => T.syntax.number,
            Token::Comment => T.syntax.comment,
        })),
        font: None,
    }
}

struct Tab {
    name: &'static str,
    content: text_editor::Content,
    history: History<text_editor::Cursor>,
    syntax: Syntax,
    source: String,
    spans: Highlights,
}

impl Tab {
    fn new((name, language, source): (&'static str, Language, &str)) -> Self {
        let content = text_editor::Content::with_text(source);
        let source = content.text();
        let mut syntax = Syntax::new(language);
        Self {
            name,
            content,
            history: History::new(&source),
            spans: Highlights(Arc::new(syntax.highlight(&source))),
            syntax,
            source,
        }
    }

    fn perform(&mut self, action: text_editor::Action) {
        let before = self.content.cursor();
        let edit = action.is_edit();
        self.content.perform(action);
        if edit {
            let source = self.content.text();
            if self.history.record(&source, before) {
                self.reparse(source);
            }
        }
    }

    fn reparse(&mut self, source: String) {
        self.spans = Highlights(Arc::new(self.syntax.highlight(&source)));
        self.source = source;
    }

    fn restore(&mut self, redo: bool) {
        let cursor = self.content.cursor();
        let change = if redo {
            self.history.redo(cursor)
        } else {
            self.history.undo(cursor)
        };
        if let Some((source, cursor)) = change {
            self.content = text_editor::Content::with_text(&source);
            self.content.move_to(cursor);
            self.reparse(source);
        }
    }
}

pub struct Editor {
    tabs: [Tab; EXAMPLES.len()],
    active: usize,
}

#[derive(Clone, Debug)]
pub enum Message {
    Select(usize),
    Action(text_editor::Action),
    Undo,
    Redo,
}

fn binding(key: text_editor::KeyPress) -> Option<text_editor::Binding<Message>> {
    use text_editor::{Binding, Status};
    if matches!(key.status, Status::Focused { .. }) {
        if key.modifiers.command() && key.key.to_latin(key.physical_key) == Some('z') {
            return Some(Binding::Custom(if key.modifiers.shift() {
                Message::Redo
            } else {
                Message::Undo
            }));
        }
        if key.key == Key::Named(Named::Tab) && key.modifiers.is_empty() {
            return Some(Binding::Custom(Message::Action(text_editor::Action::Edit(
                text_editor::Edit::Paste(Arc::new("  ".into())),
            ))));
        }
    }
    Binding::from_key_press(key)
}

impl Editor {
    pub fn examples() -> Self {
        Self {
            tabs: EXAMPLES.map(Tab::new),
            active: 0,
        }
    }

    pub fn update(&mut self, message: Message) {
        match message {
            Message::Select(index) => self.active = index,
            Message::Action(action) => self.tabs[self.active].perform(action),
            Message::Undo => self.tabs[self.active].restore(false),
            Message::Redo => self.tabs[self.active].restore(true),
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let mut tabs = row![].height(T.sizes.panel_header).align_y(Center);
        for (index, tab) in self.tabs.iter().enumerate() {
            let active = index == self.active;
            let title = format!(
                "{}{}",
                tab.name,
                if tab.history.is_dirty() { "  •" } else { "" }
            );
            tabs = tabs.push(
                button(text(title).size(T.fonts.ui_size))
                    .padding([U * 2., U * 3.])
                    .style(move |_, status| button::Style {
                        background: Some(
                            color(if active {
                                T.bg.editor
                            } else if status == button::Status::Hovered {
                                T.bg.hover
                            } else {
                                T.bg.panel
                            })
                            .into(),
                        ),
                        text_color: color(if active {
                            T.text.primary
                        } else {
                            T.text.secondary
                        }),
                        ..Default::default()
                    })
                    .on_press(Message::Select(index)),
            );
        }
        let tab = &self.tabs[self.active];
        let editor = text_editor(&tab.content)
            .height(Fill)
            .padding(U * 3.)
            .font(Font::with_name(T.fonts.code_family))
            .size(T.fonts.code_size)
            .line_height(iced::widget::text::LineHeight::Absolute(
                T.sizes.log_row.into(),
            ))
            .highlight_with::<Lines>(tab.spans.clone(), format_token)
            .style(|_, _| text_editor::Style {
                background: color(T.bg.editor).into(),
                border: Default::default(),
                placeholder: color(T.text.muted),
                value: color(T.text.editor),
                selection: color(T.bg.selection),
            })
            .key_binding(binding)
            .on_action(Message::Action);
        let pos = tab.content.cursor().position;
        let path = tab.syntax.breadcrumb(&tab.source, pos.line, pos.column);
        let path = if path.is_empty() {
            tab.name.into()
        } else {
            path.join("  ›  ")
        };
        let column = tab
            .content
            .line(pos.line)
            .and_then(|line| line.text.get(..pos.column).map(|s| s.chars().count()))
            .unwrap_or(0);
        let footer = row![
            text(path)
                .size(T.fonts.log_size)
                .color(color(T.text.secondary))
                .wrapping(text::Wrapping::None),
            Space::new().width(Fill),
            text(format!("Ln {}, Col {}", pos.line + 1, column + 1))
                .size(T.fonts.log_size)
                .color(color(T.text.secondary)),
        ]
        .spacing(U * 2.)
        .padding([0., U * 3.])
        .height(T.sizes.status_bar)
        .align_y(Center);
        container(column![tabs, editor, footer].height(Fill))
            .width(Length::FillPortion(2))
            .height(Fill)
            .style(|_| container::Style::default().background(color(T.bg.panel)))
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use text_editor::{Action, Edit};

    #[test]
    fn tabs_preserve_edits_selection_and_history() {
        let mut editor = Editor::examples();
        let yaml = editor.tabs[0].source.clone();
        editor.update(Message::Action(Action::SelectAll));
        editor.update(Message::Action(Action::Edit(Edit::Paste(Arc::new(
            "app: café".into(),
        )))));
        assert_eq!(editor.tabs[0].source, "app: café");
        assert!(editor.tabs[0].history.is_dirty());
        let cursor = editor.tabs[0].content.cursor();
        editor.update(Message::Select(1));
        assert!(editor.tabs[1].source.starts_with("FROM"));
        editor.update(Message::Undo);
        assert!(!editor.tabs[1].history.is_dirty());
        editor.update(Message::Select(0));
        assert_eq!(editor.tabs[0].content.cursor(), cursor);
        editor.update(Message::Undo);
        assert_eq!(editor.tabs[0].source, yaml);
        assert!(!editor.tabs[0].history.is_dirty());
        editor.update(Message::Redo);
        assert_eq!(editor.tabs[0].content.text(), "app: café");
        assert_eq!(editor.tabs[0].content.cursor(), cursor);
    }
}
