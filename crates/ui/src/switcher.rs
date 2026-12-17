//! File switcher (`Ctrl+Tab` / `Cmd+E`): the open files of the active stack, then recent stacks.
//!
//! The list is built by the shell when the switcher opens. The first row is the file already in
//! front, so the selection starts on the next one, as Ctrl+Tab does in JetBrains.

use crate::{T, color, filter_style, h_divider};
use iced::widget::{Space, column, container, mouse_area, row, scrollable, text, text_input};
use iced::{Alignment, Element, Fill, Length, Task};
use std::path::PathBuf;

const U: f32 = T.sizes.unit;
pub(crate) const INPUT_ID: &str = "switcher-input";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// Index into the active editor's tabs.
    Tab(usize),
    /// A recent Compose stack, opened through the normal stack flow (unsaved edits are guarded).
    Stack(PathBuf),
}

#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub badge: &'static str,
    pub title: String,
    pub subtitle: String,
    pub target: Target,
}

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Query(String),
    Pick(usize),
    Close,
    Noop,
}

#[derive(Default)]
pub(crate) struct Switcher {
    pub open: bool,
    pub query: String,
    pub selected: usize,
    items: Vec<Item>,
}

impl Switcher {
    pub(crate) fn open(&mut self, items: Vec<Item>) {
        self.open = true;
        self.query.clear();
        self.items = items;
        self.selected = usize::from(self.matching().len() > 1);
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.items.clear();
        self.selected = 0;
    }

    pub(crate) fn set_query(&mut self, query: String) {
        self.query = query;
        self.selected = 0;
    }

    /// Items whose title or subtitle contain every whitespace-separated query term.
    fn matching(&self) -> Vec<&Item> {
        let terms: Vec<String> = self
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        self.items
            .iter()
            .filter(|item| {
                let haystack = format!("{} {}", item.title, item.subtitle).to_lowercase();
                terms.iter().all(|term| haystack.contains(term))
            })
            .collect()
    }

    /// Moves the selection, wrapping at both ends.
    pub(crate) fn move_by(&mut self, delta: isize) {
        let len = self.matching().len();
        if len == 0 {
            return;
        }
        self.selected = (self.selected as isize + delta).rem_euclid(len as isize) as usize;
    }

    /// The target of the selected row. Closes the switcher.
    pub(crate) fn accept(&mut self) -> Option<Target> {
        let index = self.selected;
        self.pick(index)
    }

    /// The target of the row at `index` in the filtered list. Closes the switcher.
    pub(crate) fn pick(&mut self, index: usize) -> Option<Target> {
        let target = self.matching().get(index).map(|item| item.target.clone());
        self.close();
        target
    }

    pub(crate) fn view(&self) -> Element<'_, Message> {
        let input = text_input("Switch file or stack…", &self.query)
            .id(INPUT_ID)
            .on_input(Message::Query)
            .padding([U * 2., U * 2.5])
            .size(T.fonts.ui_size)
            .style(filter_style)
            .width(Fill);

        let matches = self.matching();
        let list: Element<'_, Message> = if matches.is_empty() {
            container(
                text("No matching files or stacks")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            )
            .center_x(Fill)
            .padding(U * 6.)
            .into()
        } else {
            let mut rows = column![].spacing(U * 0.5).padding([U, U * 1.5]);
            for (index, item) in matches.iter().enumerate() {
                let selected = index == self.selected;
                let badge = container(text(item.badge).size(11.0).color(color(if selected {
                    T.text.on_accent
                } else {
                    T.syntax.key
                })))
                .padding([U * 0.5, U * 1.5])
                .style(move |_| container::Style {
                    background: Some(color(if selected { T.bg.active } else { T.bg.hover }).into()),
                    border: iced::border::rounded(U),
                    ..Default::default()
                });
                let content = row![
                    badge,
                    text(item.title.clone())
                        .size(T.fonts.ui_size)
                        .color(color(T.text.primary))
                        .wrapping(text::Wrapping::None),
                    Space::new().width(Fill),
                    text(item.subtitle.clone())
                        .size(T.fonts.log_size)
                        .color(color(if selected {
                            T.text.secondary
                        } else {
                            T.text.muted
                        }))
                        .wrapping(text::Wrapping::None),
                ]
                .spacing(U * 2.)
                .align_y(Alignment::Center);
                rows = rows.push(
                    iced::widget::button(content)
                        .width(Fill)
                        .padding([U * 1.5, U * 2.])
                        .style(move |_, status| iced::widget::button::Style {
                            background: Some(
                                color(if selected {
                                    T.bg.selection
                                } else if status == iced::widget::button::Status::Hovered {
                                    T.bg.hover
                                } else {
                                    T.bg.panel
                                })
                                .into(),
                            ),
                            text_color: color(T.text.primary),
                            border: iced::border::rounded(U),
                            ..Default::default()
                        })
                        .on_press(Message::Pick(index)),
                );
            }
            scrollable(rows).height(Fill).width(Fill).into()
        };

        let footer = container(
            row![
                text("Switch file")
                    .size(T.fonts.log_size)
                    .color(color(T.text.secondary)),
                Space::new().width(Fill),
                text("↑↓ Navigate  ·  ↵ Open  ·  Ctrl+Tab Next  ·  Esc Close")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            ]
            .align_y(Alignment::Center),
        )
        .padding([U * 1.5, U * 3.])
        .width(Fill);

        let card = mouse_area(
            container(
                column![
                    container(input).padding(U * 2.5),
                    h_divider(),
                    container(list).height(Length::Fill),
                    h_divider(),
                    footer,
                ]
                .height(Length::Fill),
            )
            .width(520.0)
            .max_height(420.0)
            .style(|_| container::Style {
                background: Some(color(T.bg.panel).into()),
                border: iced::Border {
                    color: color(T.border.button),
                    width: 1.0,
                    radius: (U * 2.).into(),
                },
                shadow: iced::Shadow {
                    color: iced::Color::from_rgba(0., 0., 0., 0.5),
                    offset: iced::Vector::new(0., 8.),
                    blur_radius: 24.,
                },
                ..Default::default()
            }),
        )
        .on_press(Message::Noop);

        mouse_area(
            container(card)
                .padding(iced::Padding::new(0.).top(U * 18.))
                .center_x(Fill)
                .height(Fill)
                .width(Fill)
                .style(|_| container::Style {
                    background: Some(iced::Color::from_rgba(0., 0., 0., 0.45).into()),
                    ..Default::default()
                }),
        )
        .on_press(Message::Close)
        .into()
    }
}

/// Focuses the query field when the switcher opens.
pub(crate) fn focus() -> Task<Message> {
    iced::widget::operation::focus(INPUT_ID)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(title: &str, target: Target) -> Item {
        Item {
            badge: "File",
            title: title.into(),
            subtitle: format!("/stack/{title}"),
            target,
        }
    }

    fn sample() -> Vec<Item> {
        vec![
            item("compose.yaml", Target::Tab(0)),
            item("override.yaml", Target::Tab(1)),
            item(".env", Target::Tab(2)),
            Item {
                badge: "Stack",
                title: "shop".into(),
                subtitle: "/work/shop/compose.yaml".into(),
                target: Target::Stack("/work/shop/compose.yaml".into()),
            },
        ]
    }

    #[test]
    fn opens_with_the_second_row_selected_and_wraps() {
        let mut switcher = Switcher::default();
        switcher.open(sample());
        assert!(switcher.open);
        assert_eq!(switcher.selected, 1);
        assert_eq!(switcher.accept(), Some(Target::Tab(1)));
        assert!(!switcher.open);
    }

    #[test]
    fn filter_narrows_the_list_and_enter_targets_the_match() {
        let mut switcher = Switcher::default();
        switcher.open(sample());
        switcher.set_query("OVER".into());
        assert_eq!(switcher.matching().len(), 1);
        assert_eq!(switcher.accept(), Some(Target::Tab(1)));
    }

    #[test]
    fn navigation_wraps_and_reaches_recent_stacks() {
        let mut switcher = Switcher::default();
        switcher.open(sample());
        switcher.move_by(1);
        switcher.move_by(1);
        assert_eq!(switcher.selected, 3);
        switcher.move_by(1);
        assert_eq!(switcher.selected, 0);
        switcher.move_by(-1);
        assert_eq!(
            switcher.accept(),
            Some(Target::Stack("/work/shop/compose.yaml".into()))
        );
    }

    #[test]
    fn escape_style_close_discards_the_list() {
        let mut switcher = Switcher::default();
        switcher.open(sample());
        switcher.close();
        assert!(!switcher.open);
        assert_eq!(switcher.accept(), None);
    }

    #[test]
    fn empty_filter_result_has_no_target() {
        let mut switcher = Switcher::default();
        switcher.open(sample());
        switcher.set_query("nothing-matches".into());
        assert_eq!(switcher.pick(0), None);
    }
}
