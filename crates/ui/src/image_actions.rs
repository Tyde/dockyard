//! Pull and Run modals for images, and the command builders shared with the context menu,
//! Search Everywhere and the inspector.
//!
//! Environment values are secrets. They reach the backend through `RunSpec` only, and never
//! reach a log line, the console command line or a `Debug` string.
use std::fmt;

use crate::{
    T, color, compose_output::RunInfo, danger_button_style, font_ui_medium, font_ui_semibold,
    h_divider, link_button_style, primary_button_style, resources, secondary_button_style,
    shell::DockerActions,
};
use dockyard_core::{Command, CommandEnvelope, ResourceSnapshot, RunSpec, Store};
use iced::{
    Element, Fill, Length, Theme,
    widget::{
        button, column, container, mouse_area, pick_list, row, text, text_editor, text_input,
    },
};

const U: f32 = T.sizes.unit;
const MODAL_WIDTH: f32 = 480.0;
const RESTART_POLICIES: &[&str] = &["no", "always", "unless-stopped", "on-failure"];

/// Checks an image reference typed into the Pull modal.
pub(crate) fn validate_reference(reference: &str) -> Result<&str, &'static str> {
    let trimmed = reference.trim();
    if trimmed.is_empty() {
        Err("Enter an image reference such as nginx:1.27")
    } else if trimmed.chars().any(char::is_whitespace) {
        Err("Image references cannot contain spaces")
    } else {
        Ok(trimmed)
    }
}

/// Compose snippet for an image with default settings ("Copy as Compose service").
pub(crate) fn compose_snippet(image: &str) -> String {
    RunSpec {
        image: image.to_owned(),
        name: None,
        ports: Vec::new(),
        env: Vec::new(),
        volumes: Vec::new(),
        restart: None,
        command: Vec::new(),
    }
    .to_compose_service(&default_service_name(None, image))
}

/// A Compose service name derived from a container name or the image repository.
pub(crate) fn default_service_name(container_name: Option<&str>, image: &str) -> String {
    let source = container_name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| {
            let without_digest = image.split('@').next().unwrap_or(image);
            let without_tag = without_digest
                .rsplit_once(':')
                .filter(|(_, tag)| !tag.contains('/'))
                .map_or(without_digest, |(repo, _)| repo);
            without_tag.rsplit('/').next().unwrap_or(without_tag)
        });
    let sanitized: String = source
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() {
        "app".into()
    } else {
        trimmed.to_owned()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Field {
    Name,
    Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lines {
    Ports,
    Env,
    Volumes,
}

/// Run form state. Multi-line fields live in `text_editor` contents.
pub(crate) struct RunForm {
    image: String,
    name: String,
    command: String,
    restart: String,
    ports: text_editor::Content,
    env: text_editor::Content,
    volumes: text_editor::Content,
}

impl fmt::Debug for RunForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Environment values never appear here, only the count of entries.
        f.debug_struct("RunForm")
            .field("image", &self.image)
            .field("name", &self.name)
            .field("restart", &self.restart)
            .field("env_entries", &lines(&self.env).len())
            .finish_non_exhaustive()
    }
}

fn lines(content: &text_editor::Content) -> Vec<String> {
    content
        .text()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

fn port_entries(content: &text_editor::Content) -> Vec<String> {
    content
        .text()
        .split(['\n', ','])
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

impl RunForm {
    fn new(image: &str) -> Self {
        Self {
            image: image.trim().to_owned(),
            name: String::new(),
            command: String::new(),
            restart: "no".into(),
            ports: text_editor::Content::new(),
            env: text_editor::Content::new(),
            volumes: text_editor::Content::new(),
        }
    }

    fn content_mut(&mut self, field: Lines) -> &mut text_editor::Content {
        match field {
            Lines::Ports => &mut self.ports,
            Lines::Env => &mut self.env,
            Lines::Volumes => &mut self.volumes,
        }
    }

    pub(crate) fn spec(&self) -> RunSpec {
        let name = self.name.trim();
        RunSpec {
            image: self.image.clone(),
            name: (!name.is_empty()).then(|| name.to_owned()),
            ports: port_entries(&self.ports),
            env: lines(&self.env),
            volumes: lines(&self.volumes),
            restart: (self.restart != "no").then(|| self.restart.clone()),
            command: self.command.split_whitespace().map(str::to_owned).collect(),
        }
    }
}

/// `docker run` line for the console. Environment values are masked.
pub(crate) fn run_command_line(spec: &RunSpec) -> String {
    let mut out = String::from("docker run");
    if let Some(name) = &spec.name {
        out.push_str(&format!(" --name {name}"));
    }
    for port in &spec.ports {
        out.push_str(&format!(" -p {port}"));
    }
    for entry in &spec.env {
        let key = entry.split_once('=').map_or(entry.as_str(), |(k, _)| k);
        out.push_str(&format!(" -e {key}=***"));
    }
    for volume in &spec.volumes {
        out.push_str(&format!(" -v {volume}"));
    }
    if let Some(restart) = &spec.restart {
        out.push_str(&format!(" --restart {restart}"));
    }
    out.push(' ');
    out.push_str(&spec.image);
    for arg in &spec.command {
        out.push(' ');
        out.push_str(arg);
    }
    out
}

pub(crate) fn send(
    docker: &DockerActions,
    store: &Store,
    cmd: Command,
    info: (String, String, String),
) -> Result<RunInfo, String> {
    let id = crate::next_command_id();
    store.watch_command_output(id);
    match docker.commands.try_send(CommandEnvelope { id, cmd }) {
        Ok(()) => {
            let (project, action, command_line) = info;
            Ok(RunInfo {
                id,
                title: "Docker".into(),
                project,
                action,
                command_line,
            })
        }
        Err(err) => {
            store.forget_command_output(id);
            Err(format!("Could not send request · {err}"))
        }
    }
}

/// Starts `docker pull` for a reference. Used by the modal and by "Pull latest".
pub(crate) fn dispatch_pull(
    docker: &DockerActions,
    store: &Store,
    reference: &str,
) -> Result<RunInfo, String> {
    let reference = validate_reference(reference).map_err(str::to_owned)?;
    send(
        docker,
        store,
        Command::PullImage(reference.to_owned()),
        (
            format!("pull {reference}"),
            "pull".into(),
            format!("docker pull {reference}"),
        ),
    )
}

/// Starts a container from a validated spec.
pub(crate) fn dispatch_run(
    docker: &DockerActions,
    store: &Store,
    spec: RunSpec,
) -> Result<RunInfo, String> {
    spec.validate()?;
    let project = format!("run {}", spec.image);
    let command_line = run_command_line(&spec);
    send(
        docker,
        store,
        Command::RunContainer(spec),
        (project, "run".into(), command_line),
    )
}

enum Modal {
    Pull(String),
    Run(RunForm),
}

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Close,
    /// Swallows clicks on the card so they do not reach the backdrop.
    Absorb,
    PullEdit(String),
    PullSubmit,
    RunText(Field, String),
    RunLines(Lines, text_editor::Action),
    RunRestart(String),
    RunSubmit,
    RunCopy,
}

pub(crate) enum Outcome {
    None,
    Started(RunInfo),
    /// Compose YAML to place on the clipboard.
    Copy(String),
}

pub(crate) struct Controls {
    docker: DockerActions,
    modal: Option<Modal>,
    error: Option<String>,
}

impl Controls {
    pub fn new(docker: DockerActions) -> Self {
        Self {
            docker,
            modal: None,
            error: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.modal.is_some()
    }

    pub fn open_pull(&mut self, reference: &str) {
        self.modal = Some(Modal::Pull(reference.trim().to_owned()));
        self.error = None;
    }

    /// Pull modal that shows why a pull could not start.
    pub fn open_pull_with_error(&mut self, reference: &str, error: String) {
        self.open_pull(reference);
        self.error = Some(error);
    }

    pub fn open_run(&mut self, image: &str) {
        self.modal = Some(Modal::Run(RunForm::new(image)));
        self.error = None;
    }

    pub fn update(&mut self, message: Message, store: &Store, enabled: bool) -> Outcome {
        match message {
            Message::Close => {
                self.modal = None;
                self.error = None;
                return Outcome::None;
            }
            Message::Absorb => return Outcome::None,
            _ => {}
        }
        let Some(modal) = &mut self.modal else {
            return Outcome::None;
        };
        match (modal, message) {
            (Modal::Pull(reference), Message::PullEdit(value)) => *reference = value,
            (Modal::Pull(reference), Message::PullSubmit) if enabled => {
                let Ok(valid) = validate_reference(reference) else {
                    return Outcome::None;
                };
                let valid = valid.to_owned();
                match dispatch_pull(&self.docker, store, &valid) {
                    Ok(info) => {
                        self.modal = None;
                        return Outcome::Started(info);
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            (Modal::Run(form), Message::RunText(field, value)) => match field {
                Field::Name => form.name = value,
                Field::Command => form.command = value,
            },
            (Modal::Run(form), Message::RunLines(field, action)) => {
                form.content_mut(field).perform(action);
            }
            (Modal::Run(form), Message::RunRestart(value)) => form.restart = value,
            (Modal::Run(form), Message::RunSubmit) if enabled => {
                let spec = form.spec();
                match dispatch_run(&self.docker, store, spec) {
                    Ok(info) => {
                        self.modal = None;
                        self.error = None;
                        return Outcome::Started(info);
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            (Modal::Run(form), Message::RunCopy) => {
                let service = default_service_name(
                    Some(form.name.as_str()).filter(|n| !n.trim().is_empty()),
                    &form.image,
                );
                return Outcome::Copy(form.spec().to_compose_service(&service));
            }
            _ => {}
        }
        Outcome::None
    }

    /// The modal card over a dimmed backdrop, when one is open.
    pub fn view(&self, enabled: bool) -> Option<Element<'_, Message>> {
        let modal = self.modal.as_ref()?;
        let (title, body, footer, invalid) = match modal {
            Modal::Pull(reference) => {
                let invalid = validate_reference(reference).err().map(str::to_owned);
                let body = column![
                    text("Downloads an image from its registry into the local engine.")
                        .size(T.fonts.log_size)
                        .color(color(T.text.secondary)),
                    caption("Image reference"),
                    field_input("nginx:1.27", reference)
                        .on_input(Message::PullEdit)
                        .on_submit(Message::PullSubmit),
                ]
                .spacing(U * 1.5);
                let submit = (enabled && invalid.is_none()).then_some(Message::PullSubmit);
                let footer = row![spacer(), cancel_button(), primary_button("Pull", submit),]
                    .spacing(U * 1.5);
                ("Pull image".to_owned(), body, footer, invalid)
            }
            Modal::Run(form) => {
                let spec = form.spec();
                let invalid = if spec.image.is_empty() {
                    Some("Choose an image to run".to_owned())
                } else {
                    spec.validate().err()
                };
                let restart = pick_list(
                    RESTART_POLICIES,
                    Some(form.restart.as_str()),
                    |selected: &str| Message::RunRestart(selected.to_owned()),
                )
                .width(Fill)
                .padding([U * 1.25, U * 2.0])
                .text_size(T.fonts.log_size)
                .style(crate::pick_list_style)
                .menu_style(crate::pick_list_menu_style);
                let body = column![
                    labelled(
                        "Name (optional)",
                        field_input("my-container", &form.name)
                            .on_input(|v| Message::RunText(Field::Name, v))
                            .into(),
                    ),
                    labelled(
                        "Ports (one per line or comma-separated, e.g. 8080:80)",
                        multi_line(&form.ports, Lines::Ports),
                    ),
                    labelled(
                        "Environment (KEY=VALUE per line)",
                        multi_line(&form.env, Lines::Env),
                    ),
                    labelled(
                        "Volumes (src:dst[:ro] per line)",
                        multi_line(&form.volumes, Lines::Volumes),
                    ),
                    labelled("Restart policy", restart.into()),
                    labelled(
                        "Command (optional, split on whitespace)",
                        field_input("", &form.command)
                            .on_input(|v| Message::RunText(Field::Command, v))
                            .into(),
                    ),
                ]
                .spacing(U * 1.5);
                let run = (enabled && invalid.is_none()).then_some(Message::RunSubmit);
                let copy = (!spec.image.is_empty()).then_some(Message::RunCopy);
                let footer = row![
                    button(text("Copy as Compose service").size(T.fonts.log_size))
                        .padding([U * 1.5, U * 3.0])
                        .style(secondary_button_style)
                        .on_press_maybe(copy),
                    spacer(),
                    cancel_button(),
                    primary_button("Run", run),
                ]
                .spacing(U * 1.5);
                (
                    format!("Run container from {}", form.image),
                    body,
                    footer,
                    invalid,
                )
            }
        };
        let mut body_col = column![body].spacing(U * 2.0);
        if let Some(message) = invalid.or_else(|| self.error.clone()) {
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
        .width(MODAL_WIDTH)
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
            .on_press(Message::Absorb)
            .on_right_press(Message::Absorb)
            .on_scroll(|_| Message::Absorb);
        let backdrop = mouse_area(container(card).center(Fill).width(Fill).height(Fill).style(
            |_| container::Style {
                background: Some(iced::Color::from_rgba(0., 0., 0., 0.55).into()),
                ..Default::default()
            },
        ))
        .on_press(Message::Close);
        Some(backdrop.into())
    }
}

/// Actions for the selected image in the inspector: Run, Pull, Remove, one Untag link per tag,
/// the open confirmation card and the result of the last command.
pub(crate) fn inspector_section<'a, M: Clone + 'a>(
    store: &Store,
    s: &ResourceSnapshot,
    enabled: bool,
    resources: &'a resources::Controls,
    map_resource: fn(resources::Message) -> M,
    on: InspectorLinks<M>,
) -> Element<'a, M> {
    let u = T.sizes.unit;
    let remove = resources::request_remove(store, s)
        .filter(|_| enabled && !resources.busy())
        .map(|r| map_resource(resources::Message::Ask(r)));
    let row_buttons = row![
        action_button("Run…", secondary_button_style, enabled.then_some(on.run)),
        action_button("Pull", secondary_button_style, enabled.then_some(on.pull)),
        action_button("Remove…", danger_button_style, remove),
    ]
    .spacing(u * 1.5);
    let mut body = column![row_buttons].spacing(u * 1.5);
    let tags = resources::repo_tags(s);
    if !tags.is_empty() {
        body = body.push(
            text("Tags")
                .size(T.fonts.log_size)
                .font(font_ui_semibold())
                .color(color(T.text.secondary)),
        );
        for tag in tags {
            let untag =
                resources::request_untag(store, s, &tag).is_some() && enabled && !resources.busy();
            let link = button(text("Untag").size(T.fonts.log_size))
                .padding(0)
                .style(link_button_style(T.text.link_on_panel))
                .on_press_maybe(untag.then(|| (on.untag)(tag.clone())));
            body = body.push(
                row![
                    text(tag)
                        .size(T.fonts.log_size)
                        .color(color(T.text.primary))
                        .width(Fill),
                    link,
                ]
                .spacing(u * 1.5),
            );
        }
    }
    if let Some(card) = resources.card(store, s, enabled, map_resource) {
        body = body.push(card);
    }
    if let Some(feedback) = resources.feedback(s) {
        body = body.push(feedback);
    }
    body.into()
}

/// Message constructors for the inspector image section.
pub(crate) struct InspectorLinks<M> {
    pub run: M,
    pub pull: M,
    pub untag: Box<dyn Fn(String) -> M>,
}

fn action_button<'a, M: Clone + 'a>(
    label: &'static str,
    style: fn(&Theme, button::Status) -> button::Style,
    on_press: Option<M>,
) -> Element<'a, M> {
    let u = T.sizes.unit;
    button(
        container(text(label).size(T.fonts.log_size))
            .center_x(Fill)
            .center_y(u * 7.5),
    )
    .padding(0)
    .width(Fill)
    .height(u * 7.5)
    .style(style)
    .on_press_maybe(on_press)
    .into()
}

fn caption<'a>(value: &str) -> Element<'a, Message> {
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
        .style(crate::filter_style)
        .size(T.fonts.log_size)
        .padding([U * 1.25, U * 2.0])
        .width(Fill)
}

fn multi_line<'a>(content: &'a text_editor::Content, which: Lines) -> Element<'a, Message> {
    text_editor(content)
        .height(Length::Fixed(T.sizes.log_row * 3.0))
        .padding([U, U * 2.0])
        .font(crate::font_code())
        .size(T.fonts.code_size)
        .style(|_, _| text_editor::Style {
            background: color(T.bg.editor).into(),
            border: Default::default(),
            placeholder: color(T.text.muted),
            value: color(T.text.editor),
            selection: color(T.bg.selection),
        })
        .on_action(move |action| Message::RunLines(which, action))
        .into()
}

fn spacer<'a>() -> Element<'a, Message> {
    iced::widget::Space::new().width(Fill).into()
}

fn cancel_button<'a>() -> Element<'a, Message> {
    button(text("Cancel").size(T.fonts.log_size))
        .padding([U * 1.5, U * 3.0])
        .style(secondary_button_style)
        .on_press(Message::Close)
        .into()
}

fn primary_button<'a>(label: &'static str, on_press: Option<Message>) -> Element<'a, Message> {
    button(text(label).size(T.fonts.log_size).font(font_ui_medium()))
        .padding([U * 1.5, U * 3.0])
        .style(primary_button_style)
        .on_press_maybe(on_press)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendEvent, FakeBackend};
    use tokio::sync::mpsc;

    fn store() -> Store {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        store.apply(BackendEvent::Connection(
            backend.id(),
            backend.data().connection.clone(),
        ));
        store
    }

    fn controls() -> (Controls, mpsc::Receiver<CommandEnvelope>) {
        let (commands, rx) = mpsc::channel(8);
        (
            Controls::new(DockerActions {
                commands,
                endpoint: "Fixture".into(),
                fake: true,
            }),
            rx,
        )
    }

    fn set_run_lines(controls: &mut Controls, _store: &Store, field: Lines, value: &str) {
        let Some(Modal::Run(form)) = &mut controls.modal else {
            panic!("run modal");
        };
        *form.content_mut(field) = text_editor::Content::with_text(value);
    }

    #[test]
    fn reference_validation_rejects_empty_and_whitespace() {
        assert!(validate_reference("  ").is_err());
        assert!(validate_reference("nginx 1").is_err());
        assert_eq!(validate_reference(" nginx:1.27 "), Ok("nginx:1.27"));
    }

    #[test]
    fn pull_dispatches_once_and_labels_the_console_as_docker() {
        let store = store();
        let (mut controls, mut rx) = controls();
        controls.open_pull("nginx:1.27");
        assert!(controls.is_open());
        controls.update(Message::PullEdit("nginx 1".into()), &store, true);
        controls.update(Message::PullSubmit, &store, true);
        assert!(rx.try_recv().is_err(), "invalid reference never dispatches");
        controls.update(Message::PullEdit("nginx:1.27".into()), &store, true);
        controls.update(Message::PullSubmit, &store, false);
        assert!(rx.try_recv().is_err(), "read-only never dispatches");
        let Outcome::Started(info) = controls.update(Message::PullSubmit, &store, true) else {
            panic!("pull should start");
        };
        assert_eq!(
            rx.try_recv().unwrap().cmd,
            Command::PullImage("nginx:1.27".into())
        );
        assert!(!controls.is_open());
        let mut console = crate::compose_output::Console::default();
        let _ = console.start(&store, info);
        assert_eq!(
            console.tab_label().map(|(label, _)| label).as_deref(),
            Some("Docker · pull nginx:1.27")
        );
    }

    #[test]
    fn invalid_port_disables_run_and_valid_spec_dispatches_run_container() {
        let store = store();
        let (mut controls, mut rx) = controls();
        controls.open_run("nginx:1.27");
        set_run_lines(&mut controls, &store, Lines::Ports, "8080:notaport");
        controls.update(Message::RunSubmit, &store, true);
        assert!(rx.try_recv().is_err());

        set_run_lines(
            &mut controls,
            &store,
            Lines::Ports,
            "8080:80, 127.0.0.1:9000:9000",
        );
        set_run_lines(
            &mut controls,
            &store,
            Lines::Env,
            "SECRET_TOKEN=s3cr3t-value",
        );
        set_run_lines(
            &mut controls,
            &store,
            Lines::Volumes,
            "data:/var/lib/data:ro",
        );
        controls.update(Message::RunRestart("always".into()), &store, true);
        controls.update(Message::RunText(Field::Name, "web".into()), &store, true);
        controls.update(
            Message::RunText(Field::Command, "nginx -g daemon".into()),
            &store,
            true,
        );

        let Outcome::Started(info) = controls.update(Message::RunSubmit, &store, true) else {
            panic!("valid run should start");
        };
        let command = rx.try_recv().unwrap().cmd;
        let Command::RunContainer(spec) = command else {
            panic!("expected RunContainer");
        };
        assert_eq!(spec.image, "nginx:1.27");
        assert_eq!(spec.name.as_deref(), Some("web"));
        assert_eq!(spec.ports.len(), 2);
        assert_eq!(spec.restart.as_deref(), Some("always"));
        assert_eq!(spec.command, vec!["nginx", "-g", "daemon"]);
        assert!(!info.command_line.contains("s3cr3t"));
        assert!(info.command_line.contains("SECRET_TOKEN=***"));
        assert_eq!(info.title, "Docker");
    }

    #[test]
    fn run_form_debug_and_error_text_never_echo_env_values() {
        let store = store();
        let (mut controls, _rx) = controls();
        controls.open_run("nginx:1.27");
        set_run_lines(&mut controls, &store, Lines::Env, "TOKEN=s3cr3t-value\nBAD");
        let Some(Modal::Run(form)) = &controls.modal else {
            panic!("run modal");
        };
        assert!(!format!("{form:?}").contains("s3cr3t"));
        let error = form.spec().validate().unwrap_err();
        assert!(!error.contains("s3cr3t"));
    }

    #[test]
    fn copy_as_compose_produces_service_yaml() {
        let store = store();
        let (mut controls, _rx) = controls();
        controls.open_run("ghcr.io/acme/web-app:2");
        set_run_lines(&mut controls, &store, Lines::Ports, "8080:80");
        let Outcome::Copy(yaml) = controls.update(Message::RunCopy, &store, true) else {
            panic!("copy should yield YAML");
        };
        assert!(yaml.starts_with("services:\n"));
        assert!(yaml.contains("  web-app:\n"));
        assert!(
            yaml.contains("image: \"ghcr.io/acme/web-app:2\"")
                || yaml.contains("image: ghcr.io/acme/web-app:2")
        );
        assert!(yaml.contains("8080:80"));
    }

    #[test]
    fn default_service_name_uses_container_name_or_repository() {
        assert_eq!(default_service_name(None, "nginx:1.27"), "nginx");
        assert_eq!(
            default_service_name(None, "ghcr.io/acme/My_App:1.2"),
            "my-app"
        );
        assert_eq!(default_service_name(Some("Cache"), "redis"), "cache");
        assert_eq!(default_service_name(None, "localhost:5000/tool"), "tool");
        assert_eq!(default_service_name(None, "---"), "app");
    }

    #[test]
    fn close_clears_the_modal() {
        let store = store();
        let (mut controls, _rx) = controls();
        controls.open_pull("nginx");
        controls.update(Message::Close, &store, true);
        assert!(!controls.is_open());
    }
}
