//! Find & Replace for the focused editor pane: a JetBrains-style bar docked above the code.
//!
//! The bar is driven by [`Msg`]. Search itself is pure (`dockyard_editor::find`), this module only
//! keeps the matches in step with the active tab and moves the caret or edits text.

use super::{Editor, Message, U};
use crate::{
    T, color, filter_style, font_ui_medium, ghost_button_style, secondary_button_style, tooltip_box,
};
use dockyard_editor::find::{self, Query};
use iced::widget::{Space, button, container, row, text, text_editor, text_input, tooltip};
use iced::{Center, Element, Fill, Task, widget::operation};
use std::ops::Range;

/// Focus target for the find query field. Public so the shell can keep Cmd+F working.
pub(crate) const FIND_INPUT_ID: &str = "editor-find-input";
const REPLACE_INPUT_ID: &str = "editor-find-replace-input";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Flag {
    Case,
    Word,
    Regex,
}

#[derive(Clone, Debug)]
pub(crate) enum Msg {
    /// Opens the bar, pre-filling the query from a single-line selection.
    Open {
        replace: bool,
    },
    Close,
    Query(String),
    Replacement(String),
    Flag(Flag),
    ToggleReplace,
    Next,
    Prev,
    ReplaceOne,
    ReplaceAll,
}

/// Find state for one editor. Matches belong to the focused tab and are recomputed only when that
/// tab's text or the query changes.
#[derive(Default)]
pub(crate) struct State {
    pub(crate) open: bool,
    pub(crate) replace_open: bool,
    pub(crate) query: Query,
    pub(crate) replacement: String,
    pub(crate) matches: Vec<Range<usize>>,
    pub(crate) current: usize,
    pub(crate) error: Option<String>,
    stamp: Option<(usize, u64)>,
    stamp_query: Query,
}

impl Editor {
    pub(crate) fn find_open(&self) -> bool {
        self.find.open
    }

    /// Matches to paint and the current one, for the focused pane only.
    pub(super) fn find_highlights(
        &self,
        selected: usize,
        focused: bool,
    ) -> Option<(&[Range<usize>], usize)> {
        (focused && self.find.open && selected == self.active)
            .then_some((self.find.matches.as_slice(), self.find.current))
    }

    pub(super) fn update_find(&mut self, msg: Msg) -> Task<Message> {
        match msg {
            Msg::Open { replace } => {
                if let Some(selected) = self.tabs[self.active].content.selection()
                    && !selected.is_empty()
                    && !selected.contains('\n')
                {
                    self.find.query.text = selected;
                }
                self.find.open = true;
                if replace && !self.read_only {
                    self.find.replace_open = true;
                }
                self.find.stamp = None;
                self.sync_find();
                operation::focus(FIND_INPUT_ID)
            }
            Msg::Close => {
                self.find.open = false;
                let index = self.find.current;
                let select = if index < self.find.matches.len() {
                    self.select_match(index)
                } else {
                    Task::none()
                };
                Task::batch([select, operation::focus(super::INPUT_ID)])
            }
            Msg::Query(text) => {
                self.find.query.text = text;
                self.find.stamp = None;
                self.sync_find();
                self.select_current()
            }
            Msg::Replacement(text) => {
                self.find.replacement = text;
                Task::none()
            }
            Msg::Flag(flag) => {
                let query = &mut self.find.query;
                match flag {
                    Flag::Case => query.case_sensitive = !query.case_sensitive,
                    Flag::Word => query.whole_word = !query.whole_word,
                    Flag::Regex => query.regex = !query.regex,
                }
                self.find.stamp = None;
                self.sync_find();
                self.select_current()
            }
            Msg::ToggleReplace => {
                if !self.read_only {
                    self.find.replace_open = !self.find.replace_open;
                }
                Task::none()
            }
            Msg::Next => self.step_find(true),
            Msg::Prev => self.step_find(false),
            Msg::ReplaceOne => self.replace_current(),
            Msg::ReplaceAll => self.replace_everything(),
        }
    }

    /// Recomputes matches when the focused tab's text or the query changed. Cheap otherwise.
    pub(super) fn sync_find(&mut self) {
        if !self.find.open {
            return;
        }
        let active = self.active;
        let revision = self.tabs[active].revision;
        if self.find.stamp == Some((active, revision)) && self.find.stamp_query == self.find.query {
            return;
        }
        self.find.stamp = Some((active, revision));
        self.find.stamp_query = self.find.query.clone();
        match find::find_all(&self.tabs[active].source, &self.find.query) {
            Ok(matches) => {
                self.find.matches = matches;
                self.find.error = None;
            }
            Err(err) => {
                self.find.matches.clear();
                self.find.error = Some(err);
            }
        }
        let selection = self.selection_bytes();
        self.find.current = find::match_at_or_after(&self.find.matches, selection).unwrap_or(0);
    }

    fn step_find(&mut self, forward: bool) -> Task<Message> {
        self.sync_find();
        let selection = self.selection_bytes();
        match find::next_match(&self.find.matches, selection, forward) {
            Some(index) => self.select_match(index),
            None => Task::none(),
        }
    }

    /// Selects the current match while the query is edited, as incremental search does.
    fn select_current(&mut self) -> Task<Message> {
        if self.find.matches.is_empty() {
            return Task::none();
        }
        self.select_match(self.find.current)
    }

    fn select_match(&mut self, index: usize) -> Task<Message> {
        let Some(range) = self.find.matches.get(index).cloned() else {
            return Task::none();
        };
        self.find.current = index;
        self.hover.dismiss();
        self.tags_panel = None;
        self.yaml.dismiss();
        let tab = &mut self.tabs[self.active];
        tab.select_bytes(range);
        tab.reveal()
    }

    /// Replaces the current match, then moves to the match that follows the replacement.
    fn replace_current(&mut self) -> Task<Message> {
        if self.read_only {
            return Task::none();
        }
        self.sync_find();
        // The caret may have moved since the matches were last computed. Replace the match the
        // selection exactly is, otherwise the first match at or after the caret.
        let selection = self.selection_bytes();
        let caret = selection.start..selection.start;
        if let Some(index) = find::match_at_or_after(&self.find.matches, caret) {
            self.find.current = self
                .find
                .matches
                .iter()
                .position(|m| *m == selection)
                .unwrap_or(index);
        }
        let index = self.find.current;
        let replaced = find::replacement_for(
            &self.tabs[self.active].source,
            &self.find.query,
            index,
            &self.find.replacement,
        );
        match replaced {
            Ok(Some((range, text))) => {
                self.hover.dismiss();
                self.tags_panel = None;
                self.tabs[self.active].replace(range, &text);
                self.sync_find();
                let selection = self.selection_bytes();
                match find::match_at_or_after(&self.find.matches, selection) {
                    Some(next) => self.select_match(next),
                    None => Task::none(),
                }
            }
            Ok(None) => Task::none(),
            Err(err) => {
                self.find.error = Some(err);
                Task::none()
            }
        }
    }

    /// Replaces every match as one undo step.
    fn replace_everything(&mut self) -> Task<Message> {
        if self.read_only {
            return Task::none();
        }
        self.sync_find();
        let replaced = find::replace_all(
            &self.tabs[self.active].source,
            &self.find.query,
            &self.find.replacement,
        );
        match replaced {
            Ok((text, count)) => {
                if count > 0 {
                    self.hover.dismiss();
                    self.tags_panel = None;
                    self.tabs[self.active].replace_source(text);
                    self.sync_find();
                }
            }
            Err(err) => self.find.error = Some(err),
        }
        Task::none()
    }

    /// The focused tab's selection as byte offsets, ordered. An empty range is the caret.
    fn selection_bytes(&self) -> Range<usize> {
        let tab = &self.tabs[self.active];
        let cursor = tab.content.cursor();
        let head = byte_at(&tab.source, cursor.position);
        let anchor = cursor
            .selection
            .map_or(head, |position| byte_at(&tab.source, position));
        anchor.min(head)..anchor.max(head)
    }
}

/// Byte offset of a `(line, column)` position. Columns are bytes within the line, as in iced.
fn byte_at(source: &str, position: text_editor::Position) -> usize {
    let mut offset = 0;
    for (index, line) in source.split('\n').enumerate() {
        if index == position.line {
            return offset + position.column.min(line.len());
        }
        offset += line.len() + 1;
    }
    source.len()
}

/// Inverse of [`byte_at`] for the text editor's cursor.
pub(super) fn position_at(source: &str, byte: usize) -> text_editor::Position {
    let byte = byte.min(source.len());
    let prefix = &source[..byte];
    let line = prefix.bytes().filter(|b| *b == b'\n').count();
    let column = byte - prefix.rfind('\n').map_or(0, |index| index + 1);
    text_editor::Position { line, column }
}

/// The find bar. `read_only` hides the replace row, which cannot edit the document.
pub(super) fn bar(state: &State, read_only: bool) -> Element<'_, Msg> {
    let flag = |label: &'static str, flag: Flag, active: bool, tip: &'static str| {
        tooltip(
            button(
                text(label)
                    .size(T.fonts.log_size)
                    .font(font_ui_medium())
                    .color(color(if active {
                        T.text.on_accent
                    } else {
                        T.text.secondary
                    })),
            )
            .padding([U * 0.5, U * 1.5])
            .style(ghost_button_style(active))
            .on_press(Msg::Flag(flag)),
            tooltip_box(tip),
            tooltip::Position::Bottom,
        )
    };
    let icon = |label: &'static str, msg: Msg, tip: &'static str| {
        tooltip(
            button(text(label).size(T.fonts.ui_size))
                .padding([U * 0.5, U * 1.5])
                .style(ghost_button_style(false))
                .on_press(msg),
            tooltip_box(tip),
            tooltip::Position::Bottom,
        )
    };

    let chevron = button(
        text(if state.replace_open { "▾" } else { "▸" })
            .size(T.fonts.ui_size)
            .color(color(T.text.secondary)),
    )
    .padding([U * 0.5, U * 1.5])
    .style(ghost_button_style(false))
    .on_press(Msg::ToggleReplace);

    let query = text_input("Find", &state.query.text)
        .id(FIND_INPUT_ID)
        .on_input(Msg::Query)
        .size(T.fonts.ui_size)
        .padding([U, U * 1.5])
        .style(filter_style)
        .width(Fill);

    let counter: Element<'_, Msg> = if let Some(err) = &state.error {
        text(err)
            .size(T.fonts.log_size)
            .color(color(T.status.error))
            .wrapping(text::Wrapping::None)
            .into()
    } else if state.query.is_empty() {
        Space::new().width(0).into()
    } else if state.matches.is_empty() {
        text("0 results")
            .size(T.fonts.log_size)
            .color(color(T.status.error))
            .wrapping(text::Wrapping::None)
            .into()
    } else {
        let capped = if state.matches.len() >= find::MAX_MATCHES {
            "+"
        } else {
            ""
        };
        text(format!(
            "{}/{}{capped} results",
            state.current + 1,
            state.matches.len()
        ))
        .size(T.fonts.log_size)
        .color(color(T.text.secondary))
        .wrapping(text::Wrapping::None)
        .into()
    };

    let find_row = row![
        chevron,
        query,
        flag("Cc", Flag::Case, state.query.case_sensitive, "Match case"),
        flag("W", Flag::Word, state.query.whole_word, "Whole words"),
        flag(".*", Flag::Regex, state.query.regex, "Regular expression"),
        counter,
        icon("↑", Msg::Prev, "Previous match (Shift+Enter, Shift+F3)"),
        icon("↓", Msg::Next, "Next match (Enter, F3)"),
        icon("×", Msg::Close, "Close (Esc)"),
    ]
    .spacing(U)
    .align_y(Center);

    let mut content = iced::widget::column![find_row].spacing(U);
    if state.replace_open && !read_only {
        let replacement = text_input("Replace", &state.replacement)
            .id(REPLACE_INPUT_ID)
            .on_input(Msg::Replacement)
            .size(T.fonts.ui_size)
            .padding([U, U * 1.5])
            .style(filter_style)
            .width(Fill);
        content = content.push(
            row![
                Space::new().width(U * 4.),
                replacement,
                button(text("Replace").size(T.fonts.log_size))
                    .padding([U, U * 2.])
                    .style(secondary_button_style)
                    .on_press(Msg::ReplaceOne),
                button(text("Replace All").size(T.fonts.log_size))
                    .padding([U, U * 2.])
                    .style(secondary_button_style)
                    .on_press(Msg::ReplaceAll),
            ]
            .spacing(U)
            .align_y(Center),
        );
    }
    container(content)
        .padding([U * 1.5, U * 2.5])
        .width(Fill)
        .style(|_| container::Style::default().background(color(T.bg.panel)))
        .into()
}

#[cfg(test)]
impl Editor {
    pub(crate) fn find_query(&self) -> &str {
        &self.find.query.text
    }

    pub(crate) fn selected_range(&self) -> Range<usize> {
        self.selection_bytes()
    }

    pub(crate) fn selected_text(&self) -> Option<String> {
        self.tabs[self.active].content.selection()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{BackendId, Store};
    use iced::widget::text_editor::{Action, Edit, Motion};
    use std::sync::Arc;

    fn editor(text: &str) -> Editor {
        Editor::compose("docker-compose.yml", text, Vec::new())
    }

    fn send(editor: &mut Editor, msg: Msg) {
        let store = Store::new(Default::default());
        let _ = editor.update(Message::Find(msg), &store, &BackendId("demo".into()));
    }

    fn undo(editor: &mut Editor) {
        let store = Store::new(Default::default());
        let _ = editor.update(Message::Undo, &store, &BackendId("demo".into()));
    }

    fn selection(editor: &Editor) -> Range<usize> {
        editor.selection_bytes()
    }

    #[test]
    fn open_prefills_from_a_single_line_selection() {
        let mut editor = editor("alpha beta alpha\n");
        editor.tabs[0].select_bytes(6..10);
        send(&mut editor, Msg::Open { replace: false });
        assert!(editor.find.open);
        assert_eq!(editor.find.query.text, "beta");
        assert_eq!(editor.find.matches, vec![6..10]);
        assert!(!editor.find.replace_open);
    }

    #[test]
    fn multi_line_selection_does_not_prefill_the_query() {
        let mut editor = editor("ab\ncd");
        editor.tabs[0].select_bytes(1..4);
        send(&mut editor, Msg::Open { replace: false });
        assert!(editor.find.query.text.is_empty());
    }

    #[test]
    fn next_and_previous_wrap_around_the_document() {
        let mut editor = editor("x a x a x");
        send(&mut editor, Msg::Open { replace: false });
        send(&mut editor, Msg::Query("x".into()));
        assert_eq!(editor.find.matches, vec![0..1, 4..5, 8..9]);
        assert_eq!(editor.find.current, 0);
        send(&mut editor, Msg::Next);
        assert_eq!(selection(&editor), 4..5);
        send(&mut editor, Msg::Next);
        send(&mut editor, Msg::Next);
        assert_eq!(selection(&editor), 0..1, "Next wraps to the first match");
        send(&mut editor, Msg::Prev);
        assert_eq!(selection(&editor), 8..9, "Prev wraps to the last match");
    }

    #[test]
    fn replace_all_is_one_undo_step() {
        let mut editor = editor("a a a");
        send(&mut editor, Msg::Open { replace: true });
        assert!(editor.find.replace_open);
        send(&mut editor, Msg::Query("a".into()));
        send(&mut editor, Msg::Replacement("b".into()));
        send(&mut editor, Msg::ReplaceAll);
        assert_eq!(editor.tabs[0].source, "b b b");
        assert!(editor.tabs[0].history.is_dirty());
        undo(&mut editor);
        assert_eq!(editor.tabs[0].source, "a a a");
        assert!(!editor.tabs[0].history.is_dirty());
    }

    #[test]
    fn replace_expands_regex_groups_and_moves_to_the_next_match() {
        let mut editor = editor("k=1\nk=2");
        send(&mut editor, Msg::Open { replace: true });
        send(&mut editor, Msg::Flag(Flag::Regex));
        send(&mut editor, Msg::Query(r"k=(\d)".into()));
        send(&mut editor, Msg::Replacement("v$1".into()));
        assert_eq!(selection(&editor), 0..3);
        send(&mut editor, Msg::ReplaceOne);
        assert_eq!(editor.tabs[0].source, "v1\nk=2");
        assert_eq!(selection(&editor), 3..6, "moves on to the following match");
        send(&mut editor, Msg::ReplaceOne);
        assert_eq!(editor.tabs[0].source, "v1\nv2");
    }

    #[test]
    fn replace_follows_the_caret_to_a_later_match() {
        let mut editor = editor("x a x a x");
        send(&mut editor, Msg::Open { replace: true });
        send(&mut editor, Msg::Query("x".into()));
        send(&mut editor, Msg::Replacement("Y".into()));
        assert_eq!(editor.find.current, 0);
        // The caret moves to the last occurrence without a query or text change.
        editor.tabs[0].select_bytes(8..9);
        send(&mut editor, Msg::ReplaceOne);
        assert_eq!(editor.tabs[0].source, "x a x a Y");
    }

    #[test]
    fn replace_uses_the_first_match_after_a_caret_between_matches() {
        let mut editor = editor("x a x a x");
        send(&mut editor, Msg::Open { replace: true });
        send(&mut editor, Msg::Query("x".into()));
        send(&mut editor, Msg::Replacement("Y".into()));
        // Collapse the selection the way a keypress does, then place the caret between matches.
        editor.tabs[0].content.perform(Action::Move(Motion::Left));
        editor.tabs[0].content.perform(Action::Move(Motion::Right));
        editor.tabs[0].select_bytes(5..5);
        send(&mut editor, Msg::ReplaceOne);
        assert_eq!(editor.tabs[0].source, "x a x a Y");
    }

    #[test]
    fn escape_closes_and_keeps_the_selection_on_the_current_match() {
        let mut editor = editor("cat dog cat");
        send(&mut editor, Msg::Open { replace: false });
        send(&mut editor, Msg::Query("dog".into()));
        send(&mut editor, Msg::Close);
        assert!(!editor.find.open);
        assert_eq!(selection(&editor), 4..7);
        assert_eq!(editor.tabs[0].content.selection().as_deref(), Some("dog"));
    }

    #[test]
    fn invalid_regex_reports_an_error_without_panicking() {
        let mut editor = editor("text (");
        send(&mut editor, Msg::Open { replace: true });
        send(&mut editor, Msg::Flag(Flag::Regex));
        send(&mut editor, Msg::Query("(".into()));
        assert!(editor.find.matches.is_empty());
        assert!(
            editor
                .find
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with("Invalid regex"))
        );
        send(&mut editor, Msg::ReplaceAll);
        assert_eq!(editor.tabs[0].source, "text (");
    }

    #[test]
    fn matches_follow_edits_to_the_document() {
        let mut editor = editor("none here");
        send(&mut editor, Msg::Open { replace: false });
        send(&mut editor, Msg::Query("token".into()));
        assert!(editor.find.matches.is_empty());
        let store = Store::new(Default::default());
        let backend = BackendId("demo".into());
        let _ = editor.update(Message::Action(Action::SelectAll), &store, &backend);
        let _ = editor.update(
            Message::Action(Action::Edit(Edit::Paste(Arc::new("token token".into())))),
            &store,
            &backend,
        );
        assert_eq!(editor.find.matches, vec![0..5, 6..11]);
    }

    #[test]
    fn multibyte_matches_select_the_right_text() {
        let mut editor = editor("café é");
        send(&mut editor, Msg::Open { replace: false });
        send(&mut editor, Msg::Query("é".into()));
        assert_eq!(editor.find.matches.len(), 2);
        assert_eq!(selection(&editor), 3..5, "typing selects the first match");
        send(&mut editor, Msg::Next);
        assert_eq!(editor.tabs[0].content.selection().as_deref(), Some("é"));
        assert_eq!(selection(&editor), 6..8);
    }

    #[test]
    fn read_only_editors_cannot_replace() {
        let mut editor = editor("a a");
        editor.read_only = true;
        send(&mut editor, Msg::Open { replace: true });
        assert!(
            !editor.find.replace_open,
            "no replace row for read-only text"
        );
        send(&mut editor, Msg::Query("a".into()));
        send(&mut editor, Msg::Replacement("b".into()));
        send(&mut editor, Msg::ReplaceAll);
        send(&mut editor, Msg::ReplaceOne);
        assert_eq!(editor.tabs[0].source, "a a");
        send(&mut editor, Msg::Next);
        assert_eq!(selection(&editor), 2..3, "navigation still works");
    }

    #[test]
    fn highlights_only_the_focused_pane_for_the_open_bar() {
        let mut editor = editor("x x");
        assert!(editor.find_highlights(0, true).is_none());
        send(&mut editor, Msg::Open { replace: false });
        send(&mut editor, Msg::Query("x".into()));
        let (matches, current) = editor.find_highlights(0, true).expect("focused highlights");
        assert_eq!(matches.len(), 2);
        assert_eq!(current, 0);
        assert!(editor.find_highlights(0, false).is_none());
    }

    #[test]
    fn position_round_trips_through_bytes() {
        let source = "ab\ncafé\nz";
        for byte in [0, 2, 3, 5, 6, 7, source.len()] {
            if !source.is_char_boundary(byte) {
                continue;
            }
            let position = position_at(source, byte);
            assert_eq!(byte_at(source, position), byte);
        }
    }
}
