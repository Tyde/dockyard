//! JetBrains-style Settings dialog: categories on the left, a form on the right.
//!
//! Edits go to a draft copy. Apply and OK hand the validated copy to the shell (which persists
//! it and applies it live). Cancel discards the draft. Layout and window state are not edited
//! here; the shell keeps those as they are.

use dockyard_core::{DEFAULT_EXEC_SHELL, MAX_LOG_TAIL, Settings};
use iced::widget::{Space, button, checkbox, column, container, row, scrollable, text, text_input};
use iced::{Element, Fill, Length};

use crate::resource_forms::modal_sized;
use crate::{
    T, color, filter_style, font_ui_medium, font_ui_semibold, ghost_button_style,
    primary_button_style, secondary_button_style,
};

/// Smallest log tail the Settings dialog accepts. Larger values are clamped to the maximum.
pub(crate) const MIN_LOG_TAIL: u32 = 10;
const MIN_INDENT: u8 = 1;
const MAX_INDENT: u8 = 8;
const MODAL_WIDTH: f32 = 640.0;
const BODY_HEIGHT: f32 = 380.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Category {
    #[default]
    General,
    Connections,
    Editor,
    Safety,
    Assistant,
}

impl Category {
    const ALL: [Category; 5] = [
        Category::General,
        Category::Connections,
        Category::Editor,
        Category::Safety,
        Category::Assistant,
    ];

    fn label(self) -> &'static str {
        match self {
            Category::General => "General",
            Category::Connections => "Connections",
            Category::Editor => "Editor",
            Category::Safety => "Safety",
            Category::Assistant => "Assistant",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Select(Category),
    TailInput(String),
    Wrap(bool),
    Timestamps(bool),
    ExecShell(String),
    ExecUser(String),
    Indent(i8),
    SoftWrap(bool),
    YamlLsp(bool),
    RegistryLookups(bool),
    ConfirmDestructive(bool),
    TypedConfirm(bool),
    ManageConnections,
    OpenAssistant,
    Cancel,
    Apply,
    Ok,
    /// Absorbs clicks on the card so they do not reach the backdrop.
    Noop,
}

/// Work for the shell. Settings are already validated.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Outcome {
    Apply(Settings),
    ManageConnections,
    OpenAssistant,
}

#[derive(Default)]
pub(crate) struct Controls {
    open: bool,
    production: bool,
    category: Category,
    draft: Settings,
    tail_input: String,
    error: Option<String>,
}

impl Controls {
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// Opens the dialog with a draft copy of `saved`. `production` is the active connection's
    /// Production flag, which forces destructive confirmation on.
    pub(crate) fn open(&mut self, saved: &Settings, production: bool) {
        self.open = true;
        self.production = production;
        self.category = Category::General;
        self.draft = saved.clone();
        self.tail_input = saved.logs.tail.to_string();
        self.error = None;
    }

    #[cfg(test)]
    pub(crate) fn draft(&self) -> &Settings {
        &self.draft
    }

    pub(crate) fn update(&mut self, message: Message) -> Option<Outcome> {
        match message {
            Message::Select(category) => self.category = category,
            Message::TailInput(value) => {
                self.tail_input = value;
                self.error = None;
            }
            Message::Wrap(on) => self.draft.logs.wrap = on,
            Message::Timestamps(on) => self.draft.logs.timestamps = on,
            Message::ExecShell(value) => self.draft.exec.default_shell = value,
            Message::ExecUser(value) => self.draft.exec.user = Some(value),
            Message::Indent(step) => {
                let next = i16::from(self.draft.editor.indent) + i16::from(step);
                self.draft.editor.indent = next.clamp(MIN_INDENT.into(), MAX_INDENT.into()) as u8;
            }
            Message::SoftWrap(on) => self.draft.editor.soft_wrap = on,
            Message::YamlLsp(on) => self.draft.editor.yaml_lsp = on,
            Message::RegistryLookups(on) => self.draft.editor.registry_lookups = on,
            Message::ConfirmDestructive(on) => self.draft.safety.confirm_destructive = on,
            Message::TypedConfirm(on) => self.draft.safety.typed_confirm_on_production = on,
            Message::ManageConnections => {
                self.open = false;
                return Some(Outcome::ManageConnections);
            }
            Message::OpenAssistant => {
                self.open = false;
                return Some(Outcome::OpenAssistant);
            }
            Message::Cancel => self.open = false,
            Message::Apply => return self.commit(false),
            Message::Ok => return self.commit(true),
            Message::Noop => {}
        }
        None
    }

    /// Validates the draft. Invalid input keeps the dialog open with an error; numbers outside
    /// the allowed range are clamped.
    fn commit(&mut self, close: bool) -> Option<Outcome> {
        let settings = match self.validated() {
            Ok(settings) => settings,
            Err(error) => {
                self.error = Some(error);
                return None;
            }
        };
        self.error = None;
        self.tail_input = settings.logs.tail.to_string();
        self.draft = settings.clone();
        if close {
            self.open = false;
        }
        Some(Outcome::Apply(settings))
    }

    fn validated(&self) -> Result<Settings, String> {
        let mut settings = self.draft.clone();
        let tail: u32 = self.tail_input.trim().parse().map_err(|_| {
            format!("Log tail must be a whole number from {MIN_LOG_TAIL} to {MAX_LOG_TAIL}.")
        })?;
        settings.logs.tail = tail.clamp(MIN_LOG_TAIL, MAX_LOG_TAIL);
        let shell = settings.exec.default_shell.trim();
        settings.exec.default_shell = if shell.is_empty() {
            DEFAULT_EXEC_SHELL.to_owned()
        } else {
            shell.to_owned()
        };
        settings.exec.user = settings
            .exec
            .user
            .take()
            .map(|user| user.trim().to_owned())
            .filter(|user| !user.is_empty());
        settings.editor.indent = settings.editor.indent.clamp(MIN_INDENT, MAX_INDENT);
        Ok(settings)
    }

    pub(crate) fn view(&self) -> Option<Element<'_, Message>> {
        if !self.open {
            return None;
        }
        let u = T.sizes.unit;
        let mut sidebar = column![].spacing(u * 0.5).width(u * 20.0);
        for category in Category::ALL {
            sidebar = sidebar.push(
                button(text(category.label()).size(T.fonts.log_size))
                    .width(Fill)
                    .padding([u * 1.5, u * 2.0])
                    .style(ghost_button_style(category == self.category))
                    .on_press(Message::Select(category)),
            );
        }
        let form = match self.category {
            Category::General => self.general(),
            Category::Connections => self.connections(),
            Category::Editor => self.editor(),
            Category::Safety => self.safety(),
            Category::Assistant => self.assistant(),
        };
        let body = container(
            row![
                sidebar,
                scrollable(container(form).padding([0.0, u * 2.0]).width(Fill))
                    .height(Fill)
                    .width(Fill),
            ]
            .spacing(u * 2.0),
        )
        .height(Length::Fixed(BODY_HEIGHT));
        let footer = row![
            Space::new().width(Fill),
            button(text("Cancel").size(T.fonts.log_size))
                .padding([u * 1.5, u * 3.0])
                .style(secondary_button_style)
                .on_press(Message::Cancel),
            button(text("Apply").size(T.fonts.log_size))
                .padding([u * 1.5, u * 3.0])
                .style(secondary_button_style)
                .on_press(Message::Apply),
            button(text("OK").size(T.fonts.log_size).font(font_ui_medium()))
                .padding([u * 1.5, u * 3.0])
                .style(primary_button_style)
                .on_press(Message::Ok),
        ]
        .spacing(u * 1.5);
        Some(modal_sized(
            MODAL_WIDTH,
            "Settings".into(),
            body.into(),
            footer.into(),
            self.error.clone(),
            Message::Cancel,
            Message::Noop,
        ))
    }

    fn general(&self) -> Element<'_, Message> {
        let u = T.sizes.unit;
        column![
            field(
                "Log tail lines",
                "Lines requested when a container's logs start following. Range 10–10000; applies after restart.",
                text_input("200", &self.tail_input)
                    .on_input(Message::TailInput)
                    .style(filter_style)
                    .size(T.fonts.log_size)
                    .padding([u, u * 2.0])
                    .width(u * 14.0)
                    .into(),
            ),
            toggle(
                "Wrap log lines",
                "Wrap long lines instead of scrolling them sideways.",
                self.draft.logs.wrap,
                Message::Wrap,
            ),
            toggle(
                "Show log timestamps",
                "Docker always sends timestamps. This only hides the column.",
                self.draft.logs.timestamps,
                Message::Timestamps,
            ),
            field(
                "Default exec shell",
                "Command line for new shells, split on spaces (for example /bin/bash -l).",
                text_input(DEFAULT_EXEC_SHELL, &self.draft.exec.default_shell)
                    .on_input(Message::ExecShell)
                    .style(filter_style)
                    .size(T.fonts.log_size)
                    .padding([u, u * 2.0])
                    .width(Fill)
                    .into(),
            ),
            field(
                "Exec user",
                "Optional. Empty uses the container's default user.",
                text_input(
                    "root",
                    self.draft.exec.user.as_deref().unwrap_or_default()
                )
                .on_input(Message::ExecUser)
                .style(filter_style)
                .size(T.fonts.log_size)
                .padding([u, u * 2.0])
                .width(Fill)
                .into(),
            ),
        ]
        .spacing(u * 2.5)
        .into()
    }

    fn connections(&self) -> Element<'_, Message> {
        let u = T.sizes.unit;
        column![
            text(
                "Docker hosts, contexts and SSH connections are managed in the Connections dialog."
            )
            .size(T.fonts.log_size)
            .color(color(T.text.secondary)),
            button(text("Manage Connections…").size(T.fonts.log_size))
                .padding([u * 1.5, u * 3.0])
                .style(primary_button_style)
                .on_press(Message::ManageConnections),
        ]
        .spacing(u * 2.5)
        .into()
    }

    fn editor(&self) -> Element<'_, Message> {
        let u = T.sizes.unit;
        let indent = self.draft.editor.indent;
        let stepper = row![
            button(text("−").size(T.fonts.log_size))
                .padding([u, u * 2.5])
                .style(secondary_button_style)
                .on_press_maybe((indent > MIN_INDENT).then_some(Message::Indent(-1))),
            text(indent.to_string())
                .size(T.fonts.log_size)
                .font(font_ui_semibold())
                .color(color(T.text.primary)),
            button(text("+").size(T.fonts.log_size))
                .padding([u, u * 2.5])
                .style(secondary_button_style)
                .on_press_maybe((indent < MAX_INDENT).then_some(Message::Indent(1))),
        ]
        .spacing(u * 2.0)
        .align_y(iced::Center);
        column![
            field(
                "Indent size",
                "Spaces inserted by the Tab key in the editor (1–8).",
                stepper.into(),
            ),
            toggle(
                "Soft wrap",
                "Saved preference. The editor still scrolls long lines horizontally.",
                self.draft.editor.soft_wrap,
                Message::SoftWrap,
            ),
            toggle(
                "YAML language server",
                "Off: yaml-language-server is not started. Applies when a YAML tab is next opened.",
                self.draft.editor.yaml_lsp,
                Message::YamlLsp,
            ),
            toggle(
                "Registry lookups for image hover and tags",
                "Off: hover tooltips and the tag overview do not query registries. Registry lookups are disabled in Settings.",
                self.draft.editor.registry_lookups,
                Message::RegistryLookups,
            ),
        ]
        .spacing(u * 2.5)
        .into()
    }

    fn safety(&self) -> Element<'_, Message> {
        let u = T.sizes.unit;
        // Production always confirms, so the switch shows on and cannot be turned off.
        let confirm_on = self.production || self.draft.safety.confirm_destructive;
        let confirm = checkbox(confirm_on)
            .label("Confirm Start, Stop, Restart, Pause and Unpause")
            .on_toggle_maybe(
                (!self.production).then_some(Message::ConfirmDestructive as fn(bool) -> Message),
            )
            .style(crate::checkbox_style)
            .size(14.0)
            .text_size(T.fonts.log_size);
        let confirm_note = if self.production {
            "Always on for Production connections."
        } else {
            "Remove, prune, volume deletion and Compose Down always confirm."
        };
        column![
            field("Confirm destructive actions", confirm_note, confirm.into()),
            toggle(
                "Require typed confirmation on Production",
                "Off: Production actions keep the red confirmation but do not ask you to type a name. Volume deletion and prune with volumes still ask.",
                self.draft.safety.typed_confirm_on_production,
                Message::TypedConfirm,
            ),
        ]
        .spacing(u * 2.5)
        .into()
    }

    fn assistant(&self) -> Element<'_, Message> {
        let u = T.sizes.unit;
        column![
            text("Endpoint, model and API key are edited in the Assistant settings.")
                .size(T.fonts.log_size)
                .color(color(T.text.secondary)),
            button(text("Open Assistant settings…").size(T.fonts.log_size))
                .padding([u * 1.5, u * 3.0])
                .style(secondary_button_style)
                .on_press(Message::OpenAssistant),
        ]
        .spacing(u * 2.5)
        .into()
    }
}

/// A labelled control with a muted hint underneath.
fn field<'a>(
    label: &'static str,
    hint: &'static str,
    control: Element<'a, Message>,
) -> Element<'a, Message> {
    let u = T.sizes.unit;
    column![
        text(label)
            .size(T.fonts.log_size)
            .font(font_ui_semibold())
            .color(color(T.text.primary)),
        control,
        text(hint)
            .size(T.fonts.log_size - 1.0)
            .color(color(T.text.muted)),
    ]
    .spacing(u)
    .width(Fill)
    .into()
}

fn toggle<'a>(
    label: &'static str,
    hint: &'static str,
    on: bool,
    message: fn(bool) -> Message,
) -> Element<'a, Message> {
    let u = T.sizes.unit;
    column![
        checkbox(on)
            .label(label)
            .on_toggle(message)
            .style(crate::checkbox_style)
            .size(14.0)
            .text_size(T.fonts.log_size),
        text(hint)
            .size(T.fonts.log_size - 1.0)
            .color(color(T.text.muted)),
    ]
    .spacing(u)
    .width(Fill)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opened(production: bool) -> Controls {
        let mut controls = Controls::default();
        controls.open(&Settings::default(), production);
        controls
    }

    #[test]
    fn cancel_discards_the_draft() {
        let mut controls = opened(false);
        controls.update(Message::Wrap(true));
        assert!(controls.draft().logs.wrap);
        assert_eq!(controls.update(Message::Cancel), None);
        assert!(!controls.is_open());
        controls.open(&Settings::default(), false);
        assert!(!controls.draft().logs.wrap);
    }

    #[test]
    fn apply_returns_settings_and_ok_closes() {
        let mut controls = opened(false);
        controls.update(Message::Timestamps(false));
        let Some(Outcome::Apply(applied)) = controls.update(Message::Apply) else {
            panic!("apply should produce settings");
        };
        assert!(!applied.logs.timestamps);
        assert!(controls.is_open());
        controls.update(Message::Wrap(true));
        let Some(Outcome::Apply(applied)) = controls.update(Message::Ok) else {
            panic!("ok should produce settings");
        };
        assert!(applied.logs.wrap);
        assert!(!controls.is_open());
    }

    #[test]
    fn invalid_tail_is_rejected_and_out_of_range_is_clamped() {
        let mut controls = opened(false);
        controls.update(Message::TailInput("lots".into()));
        assert_eq!(controls.update(Message::Apply), None);
        assert!(controls.error.is_some());
        assert!(controls.is_open());

        controls.update(Message::TailInput("50000".into()));
        let Some(Outcome::Apply(applied)) = controls.update(Message::Apply) else {
            panic!("clamped tail should apply");
        };
        assert_eq!(applied.logs.tail, MAX_LOG_TAIL);

        controls.update(Message::TailInput("3".into()));
        let Some(Outcome::Apply(applied)) = controls.update(Message::Apply) else {
            panic!("clamped tail should apply");
        };
        assert_eq!(applied.logs.tail, MIN_LOG_TAIL);
    }

    #[test]
    fn indent_steps_stay_within_bounds_and_blank_values_normalise() {
        let mut controls = opened(false);
        for _ in 0..20 {
            controls.update(Message::Indent(1));
        }
        assert_eq!(controls.draft().editor.indent, MAX_INDENT);
        for _ in 0..20 {
            controls.update(Message::Indent(-1));
        }
        assert_eq!(controls.draft().editor.indent, MIN_INDENT);

        controls.update(Message::ExecShell("   ".into()));
        controls.update(Message::ExecUser("  ".into()));
        let Some(Outcome::Apply(applied)) = controls.update(Message::Apply) else {
            panic!();
        };
        assert_eq!(applied.exec.default_shell, DEFAULT_EXEC_SHELL);
        assert_eq!(applied.exec.user, None);
    }

    #[test]
    fn manage_connections_and_assistant_close_and_hand_off() {
        let mut controls = opened(false);
        assert_eq!(
            controls.update(Message::ManageConnections),
            Some(Outcome::ManageConnections)
        );
        assert!(!controls.is_open());
        controls.open(&Settings::default(), false);
        assert_eq!(
            controls.update(Message::OpenAssistant),
            Some(Outcome::OpenAssistant)
        );
        assert!(!controls.is_open());
    }

    #[test]
    fn closed_dialog_renders_nothing() {
        let controls = Controls::default();
        assert!(controls.view().is_none());
        assert!(opened(false).view().is_some());
    }
}
