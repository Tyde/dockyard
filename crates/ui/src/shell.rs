use crate::{
    T, color, compose, diagnostics, editor, inspector, lifecycle, logs, problems, remote, terminal,
    tree,
};
use dockyard_core::{BackendId, ConnState, Health, ResourceId, ResourceKind, Store, StoreChange};
use iced::widget::{Space, button, canvas, column, container, row, text, tooltip};
use iced::{Center, Element, Fill, Font, Point, Size, Task};
use tokio::sync::broadcast::error::TryRecvError;

use dockyard_editor::Provider;
use std::sync::Arc;
type Providers = Vec<Arc<dyn Provider>>;

const U: f32 = T.sizes.unit;

pub fn run(store: Store, backend: BackendId) -> iced::Result {
    open(store, backend, None, None)
}

pub fn run_demo(store: Store, backend: BackendId) -> iced::Result {
    run_demo_with(store, backend, vec![])
}

pub fn run_demo_with(store: Store, backend: BackendId, providers: Providers) -> iced::Result {
    open(
        store,
        backend,
        Some(Workspace::Examples(providers, None)),
        None,
    )
}

#[derive(Clone)]
pub struct DockerActions {
    pub commands: tokio::sync::mpsc::Sender<dockyard_core::CommandEnvelope>,
    pub endpoint: String,
    pub fake: bool,
}

pub fn run_docker(store: Store, backend: BackendId, docker: DockerActions) -> iced::Result {
    open(store, backend, None, Some(docker))
}

pub fn run_ssh(
    store: Store,
    backend: BackendId,
    docker: DockerActions,
    provider: fn(String) -> Arc<dyn Provider>,
) -> iced::Result {
    open(
        store,
        backend,
        Some(Workspace::Remote(provider)),
        Some(docker),
    )
}

pub fn run_simulation(
    store: Store,
    backend: BackendId,
    providers: Providers,
    commands: tokio::sync::mpsc::Sender<dockyard_core::CommandEnvelope>,
) -> iced::Result {
    let actions = ComposeActions {
        project: dockyard_core::ProjectRef {
            name: "dev-stack".into(),
            files: vec![],
            workdir: Default::default(),
        },
        commands: commands.clone(),
        endpoint: "Fixture".into(),
    };
    open(
        store,
        backend,
        Some(Workspace::Examples(providers, Some(actions))),
        Some(DockerActions {
            commands,
            endpoint: "Fixture".into(),
            fake: true,
        }),
    )
}

#[derive(Clone)]
pub struct ComposeActions {
    pub project: dockyard_core::ProjectRef,
    pub commands: tokio::sync::mpsc::Sender<dockyard_core::CommandEnvelope>,
    pub endpoint: String,
}

pub type SaveFn = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

pub struct LocalCompose {
    pub name: String,
    pub source: String,
    pub save: Option<SaveFn>,
}

#[derive(Clone)]
enum Workspace {
    Remote(remote::ProviderFor),
    Examples(Providers, Option<ComposeActions>),
    Compose {
        name: String,
        source: Arc<str>,
        providers: Providers,
        fake: bool,
        actions: Option<ComposeActions>,
        save: Option<SaveFn>,
    },
}

/// Open a single in-memory file alongside either backend. Only embedded examples
/// are automatically shared with an external language server.
pub fn run_compose(
    store: Store,
    backend: BackendId,
    file: LocalCompose,
    providers: Providers,
    docker: DockerActions,
    actions: Option<ComposeActions>,
) -> iced::Result {
    open(
        store,
        backend,
        Some(Workspace::Compose {
            name: file.name,
            source: file.source.into(),
            providers,
            fake: docker.fake,
            actions,
            save: file.save,
        }),
        Some(docker),
    )
}

fn open(
    store: Store,
    backend: BackendId,
    workspace: Option<Workspace>,
    docker: Option<DockerActions>,
) -> iced::Result {
    iced::application(
        move || {
            Shell::boot(
                store.clone(),
                backend.clone(),
                workspace.clone(),
                docker.clone(),
            )
        },
        Shell::update,
        Shell::view,
    )
    .subscription(|_| iced::window::resize_events().map(|(_, size)| Message::Resize(size)))
    .title("Dockyard")
    .theme(|_: &Shell| iced::Theme::Dark)
    .style(|_, _| iced::theme::Style {
        background_color: color(T.bg.editor),
        text_color: color(T.text.primary),
    })
    .default_font(Font::with_name(T.fonts.ui_family))
    .font(include_bytes!("../../../assets/fonts/Inter-Regular.ttf").as_slice())
    .font(include_bytes!("../../../assets/fonts/Inter-Medium.ttf").as_slice())
    .font(include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf").as_slice())
    .font(include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf").as_slice())
    .font(include_bytes!("../../../assets/fonts/JetBrainsMono-Medium.ttf").as_slice())
    .window(iced::window::Settings {
        size: Size::new(T.sizes.window_width, T.sizes.window_height),
        min_size: Some(Size::new(
            T.sizes.tree_width * 2.5,
            T.sizes.logs_height * 2.5,
        )),
        position: iced::window::Position::Centered,
        ..Default::default()
    })
    .run()
}

struct Shell {
    store: Store,
    backend: BackendId,
    editor: Option<editor::Editor>,
    remote: Option<remote::Preview>,
    fake: bool,
    save: Option<SaveFn>,
    save_error: Option<String>,
    controls: Option<compose::Controls>,
    terminals: Option<terminal::Tabs>,
    lifecycle: Option<lifecycle::Controls>,
    endpoint: Option<String>,
    focus_target: Option<compose::Focus>,
    tree: tree::Tree,
    diagnostics: diagnostics::Diagnostics,
    logs: logs::Logs,
    selected: Option<ResourceId>,
    counts: [Vec<ResourceId>; 5],
    width: f32,
    prefer_inspector: bool,
    show_tree: bool,
    show_logs: bool,
    show_problems: bool,
}

#[derive(Clone, Debug)]
enum Message {
    Refresh {
        resources: bool,
        logs: bool,
        stats: bool,
    },
    Editor(editor::Message),
    Remote(remote::Message),
    /// Show the editor diagnostic whose message starts with this prefix.
    ShowFix(String),
    ShowDefinition(ResourceId),
    Save,
    Compose(compose::Message),
    Lifecycle(lifecycle::Message),
    Terminal(terminal::Message),
    Tree(tree::Message),
    Logs(logs::Message),
    Tool(Tool),
    Problems(problems::Message),
    All,
    Resize(Size),
    SwitchPane,
    Reload,
    Navigate(ResourceId),
    NextStatus(usize),
}

impl Shell {
    fn boot(
        store: Store,
        backend: BackendId,
        workspace: Option<Workspace>,
        docker: Option<DockerActions>,
    ) -> (Self, Task<Message>) {
        let rx = store.subscribe();
        // Wake on changes and coalesce bursts to one view update per frame.
        let remote = match (&workspace, &docker) {
            (Some(Workspace::Remote(provider)), Some(docker)) => {
                Some(remote::Preview::new(docker.clone(), *provider))
            }
            _ => None,
        };
        let editor_enabled = workspace.is_some();
        let changes = iced::futures::stream::unfold(rx, move |mut rx| async move {
            let first = rx.recv().await;
            if matches!(first, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                return None;
            }
            tokio::time::sleep(std::time::Duration::from_millis(16)).await;
            let mut resources = false;
            let mut logs = false;
            let mut stats = false;
            let mut change = first.ok();
            loop {
                match change {
                    Some(StoreChange::Stats(_)) if editor_enabled => {
                        resources = true;
                        break;
                    }
                    Some(StoreChange::Stats(_)) => stats = true,
                    Some(StoreChange::Exec(_) | StoreChange::CommandDone(_)) => {}
                    Some(StoreChange::Logs(_)) => logs = true,
                    Some(StoreChange::Lifecycle(_)) => {
                        resources = true;
                        break;
                    }
                    _ => {
                        resources = true;
                        break;
                    }
                }
                change = match rx.try_recv() {
                    Ok(c) => Some(c),
                    Err(TryRecvError::Lagged(_)) => None,
                    Err(_) => break,
                }
            }
            if resources {
                rx = rx.resubscribe();
            }
            Some((
                Message::Refresh {
                    resources,
                    logs,
                    stats,
                },
                rx,
            ))
        });
        let (editor, yaml, fake, actions, save) = match workspace {
            Some(Workspace::Examples(providers, actions)) => {
                let mut editor = editor::Editor::examples(providers);
                let yaml = editor.start_yaml();
                (Some(editor), yaml, true, actions, None)
            }
            Some(Workspace::Compose {
                name,
                source,
                providers,
                fake,
                actions,
                save,
            }) => (
                Some(editor::Editor::compose(&name, &source, providers)),
                Task::none(),
                fake,
                actions,
                save,
            ),
            None | Some(Workspace::Remote(_)) => (None, Task::none(), false, None, None),
        };
        (
            Self {
                store,
                backend,
                editor,
                remote,
                fake,
                save,
                save_error: None,
                endpoint: docker
                    .as_ref()
                    .map(|a| a.endpoint.clone())
                    .or_else(|| actions.as_ref().map(|a| a.endpoint.clone())),
                terminals: docker.clone().map(terminal::Tabs::new),
                lifecycle: docker.map(lifecycle::Controls::new),
                controls: actions.map(|a| compose::Controls::new(a.project, a.commands, fake)),
                focus_target: None,
                tree: Default::default(),
                diagnostics: Default::default(),
                logs: Default::default(),
                selected: None,
                counts: Default::default(),
                width: T.sizes.window_width,
                prefer_inspector: false,
                show_tree: true,
                show_logs: true,
                show_problems: false,
            },
            Task::batch([
                Task::done(Message::Refresh {
                    resources: true,
                    logs: true,
                    stats: false,
                }),
                Task::run(changes, |m| m),
                yaml.map(Message::Editor),
            ]),
        )
    }
    fn lifecycle_enabled(&self) -> bool {
        matches!(
            self.store.connection(&self.backend),
            Some(ConnState::Connected { .. })
        ) && !self.controls.as_ref().is_some_and(compose::Controls::busy)
    }
    fn actions_enabled(&self) -> bool {
        matches!(
            self.store.connection(&self.backend),
            Some(ConnState::Connected { .. })
        ) && !self
            .lifecycle
            .as_ref()
            .is_some_and(lifecycle::Controls::busy)
            && self.editor.as_ref().is_some_and(|editor| !editor.dirty())
    }

    fn compact(&self) -> bool {
        let sidebar = if self.show_tree {
            T.sizes.tree_width
        } else {
            0.
        };
        self.width - sidebar - T.sizes.strip_icon_width - U * 2. < T.sizes.tree_width * 2.6
            && (self.editor.is_some() || self.remote.as_ref().is_some_and(remote::Preview::visible))
    }

    fn select(&mut self, id: ResourceId, reveal: bool) {
        if self.store.get(&id).is_none() {
            return;
        }
        if reveal {
            self.tree.reveal(&id);
        }
        if let Some(remote) = &mut self.remote {
            remote.select(&self.store, &id);
        }
        self.logs.select(&self.store, Some(&id));
        self.selected = Some(id);
        self.focus_target = None;
    }

    fn definition_target(&self, id: &ResourceId) -> Option<ResourceId> {
        match id.kind {
            ResourceKind::ComposeProject | ResourceKind::ComposeService => Some(id.clone()),
            ResourceKind::Container => self
                .store
                .get(id)?
                .parent
                .filter(|p| p.kind == ResourceKind::ComposeService),
            _ => None,
        }
    }

    fn has_definition(&self, id: &ResourceId) -> bool {
        let Some(target) = self.definition_target(id) else {
            return false;
        };
        self.editor
            .as_ref()
            .is_some_and(|e| e.has_definition(&target))
            || self
                .remote
                .as_ref()
                .is_some_and(|r| r.has_definition(&target))
    }

    fn jump_to_definition(&mut self, id: &ResourceId) -> Option<Task<Message>> {
        let target = self.definition_target(id)?;
        let task = self
            .editor
            .as_mut()
            .and_then(|e| e.focus_definition(&target))
            .map(|t| t.map(Message::Editor))
            .or_else(|| {
                self.remote
                    .as_mut()
                    .and_then(|r| r.focus_definition(&target))
                    .map(|t| t.map(Message::Remote))
            })?;
        self.prefer_inspector = false;
        Some(task)
    }

    fn selected_compose_service(&self) -> Option<String> {
        let project = self.controls.as_ref()?.project_name();
        let selected = self.selected.as_ref()?;
        let service_id = match selected.kind {
            ResourceKind::ComposeService => selected.clone(),
            ResourceKind::Container => self
                .store
                .get(selected)?
                .parent
                .filter(|p| p.kind == ResourceKind::ComposeService)?,
            _ => return None,
        };
        let service = self.store.get(&service_id)?;
        let parent = service
            .parent
            .as_ref()
            .and_then(|p| self.store.get(p))
            .filter(|p| p.id.kind == ResourceKind::ComposeProject)?;
        (parent.name == project).then_some(service.name)
    }

    fn save_compose(&mut self) {
        if self.controls.as_ref().is_some_and(compose::Controls::busy) {
            return;
        }
        let (Some(save), Some(editor)) = (&self.save, &mut self.editor) else {
            return;
        };
        if !editor.dirty() {
            return;
        }
        match save(editor.text()) {
            Ok(()) => {
                editor.mark_saved();
                editor.refresh(&self.store, &self.backend);
                self.save_error = None;
                if let Some(controls) = &mut self.controls {
                    controls.saved();
                }
            }
            Err(error) => {
                if let Some(controls) = &mut self.controls {
                    controls.save_failed(error);
                } else {
                    self.save_error = Some(error);
                }
            }
        }
    }

    fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::Resize(size) => self.width = size.width,
            Message::SwitchPane => self.prefer_inspector = !self.prefer_inspector,
            Message::Reload => {
                if let Some(remote) = &mut self.remote {
                    remote.reload(&self.store);
                    self.prefer_inspector = false;
                }
            }
            Message::Navigate(id) => self.select(id, true),
            Message::NextStatus(group) => {
                let ids = &self.counts[group];
                if !ids.is_empty() {
                    let index = ids
                        .iter()
                        .position(|id| Some(id) == self.selected.as_ref())
                        .map_or(0, |i| (i + 1) % ids.len());
                    self.select(ids[index].clone(), true);
                    self.prefer_inspector = true;
                    self.show_tree = true;
                    self.show_logs = true;
                    self.show_problems = false;
                    if let Some(tabs) = &mut self.terminals {
                        tabs.show_logs();
                    }
                }
            }
            Message::Terminal(terminal::Message::Logs(logs::Message::Problems))
            | Message::Logs(logs::Message::Problems) => {
                self.show_problems = true;
                self.show_logs = true;
            }
            Message::Problems(problems::Message::Logs) => {
                return self.update(Message::Tool(Tool::Logs));
            }
            Message::Problems(problems::Message::Open(problems::Target::Container(id))) => {
                self.select(id, true);
                self.prefer_inspector = true;
            }
            Message::Problems(problems::Message::Open(problems::Target::File(index))) => {
                if self.editor.is_some() {
                    self.prefer_inspector = false;
                    return self.update(Message::Editor(editor::Message::Problem(index)));
                }
            }

            Message::Terminal(terminal::Message::Logs(msg)) => self.logs.update(msg),
            Message::Terminal(msg) => {
                let enabled = self.lifecycle_enabled()
                    && !self
                        .lifecycle
                        .as_ref()
                        .is_some_and(lifecycle::Controls::busy);
                if let Some(tabs) = &mut self.terminals {
                    if matches!(msg, terminal::Message::Open(..)) {
                        self.show_logs = true;
                        self.show_problems = false;
                    }
                    tabs.update(msg, &self.store, self.selected.as_ref(), enabled);
                }
            }
            Message::Lifecycle(msg) => {
                let enabled = self.lifecycle_enabled();
                if let Some(controls) = &mut self.lifecycle {
                    controls.update(msg, &self.store, self.selected.as_ref(), enabled);
                }
            }
            Message::Save => self.save_compose(),
            Message::Compose(compose::Message::Save) => self.save_compose(),
            Message::Compose(msg) => {
                self.focus_target = None;
                let enabled = self.actions_enabled();
                if let Some(controls) = &mut self.controls {
                    controls.update(msg, enabled);
                }
            }
            Message::Refresh {
                resources,
                logs,
                stats,
            } => {
                if let Some(remote) = &mut self.remote {
                    remote.refresh(&self.store, resources);
                }
                if let Some(tabs) = &mut self.terminals {
                    tabs.refresh(&self.store);
                }
                if let Some(controls) = &mut self.controls
                    && let Some(focus) = controls.refresh(&self.store)
                {
                    self.focus_target = Some(focus);
                }
                // Memory pressure depends on stats, so stats-only changes recompute findings and
                // rebuild the tree only when a finding changed. With the editor enabled, stats
                // arrive as `resources` instead.
                let changed = (resources || stats)
                    && self
                        .diagnostics
                        .refresh(&self.store, &self.backend, jiff::Timestamp::now());
                if resources || changed {
                    self.tree
                        .refresh(&self.store, &self.backend, &self.diagnostics);
                }
                let focus = match &self.focus_target {
                    Some(compose::Focus::Project(name)) => self
                        .store
                        .by_kind(&self.backend, ResourceKind::ComposeProject)
                        .into_iter()
                        .find(|id| self.store.get(id).is_some_and(|s| s.name == *name)),
                    Some(compose::Focus::Service(project, service)) => {
                        let key = format!("{project}/{service}");
                        self.store
                            .by_kind(&self.backend, ResourceKind::ComposeService)
                            .into_iter()
                            .find(|id| id.key == key)
                            .map(|sid| {
                                let children = self.store.children(&sid);
                                if children.len() == 1 {
                                    children.into_iter().next().unwrap_or(sid)
                                } else {
                                    sid
                                }
                            })
                    }
                    None => None,
                };
                if let Some(id) = focus {
                    self.select(id, true);
                    self.show_logs = true;
                    self.show_problems = false;
                    if let Some(tabs) = &mut self.terminals {
                        tabs.show_logs();
                    }
                }
                if let Some(editor) = &mut self.editor
                    && resources
                {
                    editor.refresh(&self.store, &self.backend);
                }
                if resources {
                    self.counts = counts(&self.store, &self.backend);
                    if self
                        .selected
                        .as_ref()
                        .is_some_and(|id| self.store.get(id).is_none())
                    {
                        self.selected = None;
                        self.logs.select(&self.store, None);
                    }
                    if self.selected.is_none() {
                        self.selected = self
                            .store
                            .by_kind(&self.backend, ResourceKind::Container)
                            .into_iter()
                            .next();
                    }
                }
                if resources || logs {
                    self.logs.refresh(&self.store, &self.backend)
                }
            }
            Message::Remote(msg) => {
                if let Some(remote) = &mut self.remote {
                    let (target, task) = remote.update(msg, &self.store);
                    if let Some(id) = target {
                        return self.update(Message::Editor(editor::Message::Inspect(id)));
                    }
                    return task.map(Message::Remote);
                }
            }
            Message::Editor(editor::Message::Inspect(id)) => {
                if self.store.get(&id).is_some() {
                    self.tree.reveal(&id);
                    self.logs.select(&self.store, Some(&id));
                    self.selected = Some(id);
                    self.focus_target = None;
                }
            }
            Message::Editor(editor::Message::Save) => self.save_compose(),
            Message::ShowFix(prefix) => {
                if let Some(editor) = &mut self.editor
                    && let Some(task) = editor.focus_diagnostic(&prefix, &self.store, &self.backend)
                {
                    self.prefer_inspector = false;
                    return task.map(Message::Editor);
                }
            }
            Message::ShowDefinition(id) => {
                if let Some(task) = self.jump_to_definition(&id) {
                    return task;
                }
            }
            Message::Editor(msg) => {
                if let Some(editor) = &mut self.editor {
                    return editor
                        .update(msg, &self.store, &self.backend)
                        .map(Message::Editor);
                }
            }
            Message::Tree(msg) => match self.tree.update(msg) {
                Some(tree::Action::Select(id)) => {
                    self.prefer_inspector = !matches!(
                        id.kind,
                        ResourceKind::ComposeProject | ResourceKind::ComposeService
                    );
                    self.select(id, false);
                }
                Some(tree::Action::Open(id)) => {
                    self.select(id.clone(), false);
                    if let Some(task) = self.jump_to_definition(&id) {
                        return task;
                    }
                    self.prefer_inspector = !matches!(
                        id.kind,
                        ResourceKind::ComposeProject | ResourceKind::ComposeService
                    );
                }
                None => {}
            },
            Message::Logs(msg) => self.logs.update(msg),
            Message::All => {
                if let Some(tabs) = &mut self.terminals {
                    tabs.show_logs();
                }
                self.focus_target = None;
                self.logs.select(&self.store, None);
                self.show_logs = true;
                self.show_problems = false;
            }
            Message::Tool(Tool::Services) => self.show_tree = !self.show_tree,
            Message::Tool(Tool::Problems) => {
                self.show_problems = !(self.show_problems && self.show_logs);
                self.show_logs = self.show_problems;
            }
            Message::Tool(Tool::Logs) => {
                let was_problems = std::mem::take(&mut self.show_problems);
                self.show_logs = was_problems
                    || !self.show_logs
                    || self
                        .terminals
                        .as_ref()
                        .is_some_and(terminal::Tabs::showing_shell);
                if let Some(tabs) = &mut self.terminals {
                    tabs.show_logs();
                }
            }
            Message::Tool(Tool::Terminal) => {
                let was_problems = std::mem::take(&mut self.show_problems);
                if let Some(tabs) = &mut self.terminals {
                    self.show_logs = was_problems || !self.show_logs || !tabs.showing_shell();
                    if !tabs.showing_shell() {
                        tabs.update(
                            terminal::Message::Select(tabs.last()),
                            &self.store,
                            None,
                            false,
                        );
                    }
                }
            }
            Message::Tool(Tool::Folder(kind)) => {
                self.show_tree = true;
                self.tree.focus_kind(kind);
            }
        }
        if let Some(controls) = &mut self.lifecycle {
            controls.refresh(&self.store, self.selected.as_ref());
        }
        Task::none()
    }

    fn problem_rows(&self) -> Vec<problems::Row> {
        let file = self.editor.as_ref().and_then(editor::Editor::issues);
        problems::rows(
            &self.store,
            &self.backend,
            &self.diagnostics,
            file.as_ref()
                .map(|(name, list)| (name.as_str(), list.as_slice())),
        )
    }

    fn view(&self) -> Element<'_, Message> {
        let target = self
            .backend
            .0
            .strip_prefix("docker:")
            .unwrap_or(&self.backend.0);
        let state = self.store.connection(&self.backend);
        let (connection, dot) = match &state {
            Some(ConnState::Connected { server, version }) => {
                (format!("{server} {version} · {target}"), T.status.ok)
            }
            Some(ConnState::Disconnected { .. }) => {
                ("Docker · Disconnected".into(), T.status.error)
            }
            _ => ("Docker · Connecting…".into(), T.status.warn),
        };
        let logo = container(
            text("DY")
                .font(Font::with_name(T.fonts.code_family))
                .size(T.fonts.log_size)
                .color(color(T.text.on_accent)),
        )
        .center(T.sizes.tree_row)
        .style(|_| {
            container::rounded_box(&iced::Theme::Dark)
                .background(color(T.bg.brand))
                .border(iced::border::rounded(U))
        });
        let dirty = self.editor.as_ref().is_some_and(editor::Editor::dirty);
        let service = self.selected_compose_service();
        let actions: Element<'_, Message> = if let Some(controls) = &self.controls {
            controls
                .view(
                    self.actions_enabled(),
                    dirty,
                    self.save.is_some(),
                    service.as_deref(),
                )
                .map(Message::Compose)
        } else {
            Space::new().into()
        };
        let compact = self.compact();
        let show_inspector = !compact || self.prefer_inspector;
        let show_editor = !compact || !self.prefer_inspector;
        let toolbar_note = if self.controls.is_none()
            && let Some(err) = &self.save_error
        {
            err.as_str()
        } else if self.controls.is_some() && dirty {
            if self.save.is_some() {
                "Unsaved edits · save to run Compose"
            } else {
                "Undo Compose edits to run"
            }
        } else if self.save.is_some() {
            ""
        } else if self.fake {
            "Demo · edits in memory only"
        } else if self.editor.is_some() {
            "Edits in memory only"
        } else if self.lifecycle.is_some() {
            ""
        } else {
            "Read only"
        };
        let toolbar = row![
            logo,
            text("Dockyard").size(T.fonts.ui_size).font(Font {
                weight: iced::font::Weight::Semibold,
                ..Font::with_name(T.fonts.ui_family)
            }),
            text("/").color(color(T.text.muted)).size(T.fonts.ui_size),
            text(format!(
                "Docker · {}",
                self.endpoint.as_deref().unwrap_or(target)
            ))
            .size(T.fonts.ui_size),
            Space::new().width(Fill),
            text(toolbar_note).size(T.fonts.log_size).color(color(
                if self.controls.is_none() && self.save_error.is_some() {
                    T.text.error
                } else {
                    T.text.secondary
                }
            )),
            (self.controls.is_none() && self.save.is_some()).then(|| {
                button(text("Save").size(T.fonts.ui_size))
                    .on_press_maybe(dirty.then_some(Message::Save))
                    .style(tool_style(false))
            }),
            self.remote
                .as_ref()
                .filter(|remote| remote.visible())
                .map(|remote| button(text("Reload YAML").size(T.fonts.ui_size))
                    .on_press_maybe(remote.can_reload(&self.store).then_some(Message::Reload))
                    .style(tool_style(false))),
            compact.then(|| button(
                text(if show_inspector {
                    "Show editor"
                } else {
                    "Show inspector"
                })
                .size(T.fonts.ui_size)
            )
            .style(tool_style(true))
            .on_press(Message::SwitchPane)),
            button(text("All logs").size(T.fonts.ui_size))
                .on_press(Message::All)
                .style(tool_style(false))
        ]
        .align_y(Center)
        .spacing(U * 3.)
        .padding([0., U * 3.])
        .height(T.sizes.toolbar);
        let showing_shell = self
            .terminals
            .as_ref()
            .is_some_and(terminal::Tabs::showing_shell);
        let strip = column![
            tool(Tool::Services, "Services", self.show_tree),
            tool(Tool::Folder(ResourceKind::Image), "Images", false),
            tool(Tool::Folder(ResourceKind::Volume), "Volumes", false),
            tool(Tool::Folder(ResourceKind::Network), "Networks", false),
            Space::new().height(Fill),
            self.terminals
                .as_ref()
                .and_then(terminal::Tabs::last)
                .map(|_| tool(
                    Tool::Terminal,
                    "Terminal",
                    self.show_logs && showing_shell && !self.show_problems
                )),
            tool(
                Tool::Logs,
                "Logs",
                self.show_logs && !showing_shell && !self.show_problems
            ),
            tool(
                Tool::Problems,
                "Problems",
                self.show_logs && self.show_problems
            )
        ]
        .spacing(U)
        .padding(U)
        .height(Fill);
        let mut upper = row![].height(Fill).spacing(U / 4.);
        if self.show_tree {
            upper = upper.push(self.tree.view(self.selected.as_ref()).map(Message::Tree));
        }
        if show_editor && let Some(editor) = &self.editor {
            upper = upper.push(editor.view().map(Message::Editor));
        }
        if show_editor
            && let Some(preview) = self
                .remote
                .as_ref()
                .and_then(|remote| remote.view(&self.store))
        {
            upper = upper.push(preview.map(Message::Remote));
        }
        upper = match &state {
            Some(ConnState::Disconnected { reason }) => {
                let guidance = if self.backend.0 == "docker:unavailable" {
                    "Check the Docker context or DOCKER_HOST, then relaunch Dockyard."
                } else {
                    "Retrying automatically. Dockyard will reconnect when this endpoint is available."
                };
                upper.push(
                    container(
                        column![
                            text("Docker disconnected")
                                .size(T.fonts.ui_size + U)
                                .color(color(T.text.error)),
                            text(reason.clone())
                                .size(T.fonts.ui_size)
                                .color(color(T.text.secondary)),
                            text(guidance)
                                .size(T.fonts.ui_size)
                                .color(color(T.text.muted)),
                        ]
                        .spacing(U * 3.)
                        .max_width(T.sizes.tree_width * 1.5),
                    )
                    .padding(U * 4.)
                    .center(Fill),
                )
            }
            _ if !show_inspector => upper,
            _ => upper.push(inspector::view(
                &self.store,
                &self.diagnostics,
                self.selected.as_ref(),
                (!show_editor
                    || (self.editor.is_none()
                        && !self.remote.as_ref().is_some_and(remote::Preview::visible)))
                    && self.width > T.sizes.tree_width * 3.,
                inspector::Links {
                    navigate: Message::Navigate,
                    show_fix: |service: &str| {
                        let prefix = format!("{service} · ");
                        self.editor
                            .as_ref()
                            .is_some_and(|editor| editor.fix_index(&prefix).is_some())
                            .then_some(Message::ShowFix(prefix))
                    },
                    show_definition: |id: &ResourceId| {
                        self.has_definition(id)
                            .then(|| Message::ShowDefinition(id.clone()))
                    },
                },
                |snapshot| {
                    self.lifecycle.as_ref().map(|controls| {
                        let launch = self.terminals.as_ref().map(|tabs| {
                            tabs.launch(
                                &self.store,
                                snapshot,
                                self.lifecycle_enabled() && !controls.busy(),
                            )
                            .map(Message::Terminal)
                        });
                        column![
                            launch,
                            controls
                                .view(&self.store, snapshot, self.lifecycle_enabled())
                                .map(Message::Lifecycle)
                        ]
                        .spacing(U * 2.)
                        .into()
                    })
                },
            )),
        };
        let problem_rows = self.problem_rows();
        let mut workspace = column![upper].spacing(U / 4.).width(Fill);
        if self.show_logs {
            workspace = workspace.push(if self.show_problems {
                problems::view(&problem_rows).map(Message::Problems)
            } else {
                match &self.terminals {
                    Some(tabs) => tabs
                        .view(
                            self.logs
                                .view(
                                    tabs.last()
                                        .is_none()
                                        .then(|| problems::count(&problem_rows)),
                                )
                                .map(terminal::Message::Logs),
                            problems::count(&problem_rows),
                        )
                        .map(Message::Terminal),
                    None => self
                        .logs
                        .view(Some(problems::count(&problem_rows)))
                        .map(Message::Logs),
                }
            });
        }
        let status = row![
            container(Space::new())
                .width(U * 2.)
                .height(U * 2.)
                .style(move |_| container::Style::default()
                    .background(color(dot))
                    .border(iced::border::rounded(U))),
            text(connection).size(T.fonts.log_size),
            Space::new().width(Fill),
            matches!(state, Some(ConnState::Connected { .. })).then(|| self.status_links())
        ]
        .align_y(Center)
        .spacing(U * 2.)
        .padding([0., U * 3.])
        .height(T.sizes.status_bar);
        column![
            container(toolbar).style(panel),
            actions,
            row![container(strip).style(panel), workspace]
                .spacing(U / 4.)
                .height(Fill),
            container(status).style(panel)
        ]
        .spacing(U / 4.)
        .into()
    }
    fn status_links(&self) -> Element<'_, Message> {
        let mut links = row![].align_y(Center).spacing(U);
        for (index, (ids, name)) in self
            .counts
            .iter()
            .zip(["running", "exited", "restarting", "starting", "other"])
            .enumerate()
        {
            if ids.is_empty() && index != 0 {
                continue;
            }
            let dot = match index {
                0 => T.status.ok,
                1 => T.status.error,
                2 | 3 => T.status.warn,
                _ => T.text.muted,
            };
            let link = button(
                row![
                    text("●").size(T.fonts.log_size).color(color(dot)),
                    text(format!("{} {name}", ids.len())).size(T.fonts.log_size)
                ]
                .align_y(Center)
                .spacing(U),
            )
            .padding([U / 2., U * 1.5])
            .style(tool_style(false))
            .on_press_maybe((!ids.is_empty()).then_some(Message::NextStatus(index)));
            links = if ids.is_empty() {
                links.push(link)
            } else {
                links.push(tooltip(
                    link,
                    container(text(format!("Show next {name} container")).size(T.fonts.log_size))
                        .padding(U * 2.)
                        .style(panel),
                    tooltip::Position::Top,
                ))
            };
        }
        links.into()
    }
}

fn counts(store: &Store, backend: &BackendId) -> [Vec<ResourceId>; 5] {
    let mut totals: [Vec<ResourceId>; 5] = Default::default();
    for id in store.by_kind(backend, ResourceKind::Container) {
        if let Some(s) = store.get(&id) {
            totals[match s.health {
                Health::Running | Health::Healthy => 0,
                Health::Degraded { .. } if s.detail["running"] == true => 0,
                Health::Exited { .. } | Health::Completed => 1,
                Health::Restarting => 2,
                Health::Starting => 3,
                _ => 4,
            }]
            .push(id);
        }
    }
    totals
}

fn panel(_: &iced::Theme) -> container::Style {
    container::Style::default().background(color(T.bg.panel))
}

#[derive(Debug, Clone, Copy)]
enum Tool {
    Services,
    Folder(ResourceKind),
    Terminal,
    Logs,
    Problems,
}

pub(crate) fn tool_style(active: bool) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_, status| button::Style {
        text_color: color(T.text.primary),
        background: Some(
            color(if active {
                T.bg.active
            } else if status == button::Status::Hovered {
                T.bg.hover
            } else {
                T.bg.panel
            })
            .into(),
        ),
        border: iced::border::rounded(U * 1.5),
        ..Default::default()
    }
}
fn tool(id: Tool, title: &'static str, active: bool) -> Element<'static, Message> {
    let size = U * 4.5;
    let icon = canvas(id).width(size).height(size);
    tooltip(
        button(
            container(icon)
                .center_x(T.sizes.strip_icon_width)
                .center_y(T.sizes.strip_icon_height),
        )
        .padding(0)
        .style(tool_style(active))
        .on_press(Message::Tool(id)),
        container(text(title).size(T.fonts.ui_size))
            .padding(U)
            .style(panel),
        tooltip::Position::Right,
    )
    .into()
}

impl canvas::Program<Message> for Tool {
    type State = ();
    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &iced::Theme,
        bounds: iced::Rectangle,
        _: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let p = |x: f32, y: f32| Point::new(x * bounds.width / 16., y * bounds.height / 16.);
        let path = canvas::Path::new(|b| {
            let line = |b: &mut canvas::path::Builder, x, y, u, v| {
                b.move_to(p(x, y));
                b.line_to(p(u, v));
            };
            match self {
                Tool::Services => {
                    for y in [2., 10.] {
                        b.rectangle(p(2., y), Size::new(bounds.width * 0.75, bounds.height / 4.));
                        line(b, 4., y + 2., 5., y + 2.);
                    }
                }
                Tool::Terminal => {
                    line(b, 2., 4., 6., 8.);
                    b.line_to(p(2., 12.));
                    line(b, 8., 12., 14., 12.);
                }
                Tool::Logs => {
                    for (i, x) in [14., 14., 11., 8.].into_iter().enumerate() {
                        let y = 3. + 3. * i as f32;
                        line(b, 2., y, x, y);
                    }
                }
                Tool::Problems => {
                    b.move_to(p(14., 8.));
                    b.circle(p(8., 8.), bounds.width * 6. / 16.);
                    line(b, 8., 4.5, 8., 9.);
                    line(b, 8., 11.5, 8., 12.);
                }
                Tool::Folder(ResourceKind::Image) => {
                    b.move_to(p(8., 1.));
                    for (x, y) in [(14., 4.), (14., 12.), (8., 15.), (2., 12.), (2., 4.)] {
                        b.line_to(p(x, y))
                    }
                    b.close();
                    line(b, 2., 4., 8., 7.);
                    b.line_to(p(14., 4.));
                    line(b, 8., 7., 8., 15.);
                }
                Tool::Folder(ResourceKind::Volume) => {
                    for y in [3., 8., 13.] {
                        b.move_to(p(2., y));
                        b.bezier_curve_to(p(2., y + 3.), p(14., y + 3.), p(14., y));
                    }
                    b.move_to(p(2., 3.));
                    b.bezier_curve_to(p(2., 0.), p(14., 0.), p(14., 3.));
                    for x in [2., 14.] {
                        line(b, x, 3., x, 13.);
                    }
                }
                Tool::Folder(_) => {
                    for (x, y) in [(8., 3.), (3., 13.), (13., 13.)] {
                        b.move_to(p(x + 1.5, y));
                        b.circle(p(x, y), bounds.width * 1.5 / 16.);
                    }
                    line(b, 8., 5., 8., 8.);
                    line(b, 4., 11., 8., 8.);
                    b.line_to(p(12., 11.));
                }
            }
        });
        frame.stroke(
            &path,
            canvas::Stroke::default()
                .with_width(U / 3.)
                .with_color(color(T.text.primary)),
        );
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendEvent, FakeBackend};

    #[test]
    fn compose_requires_connection_and_clean_file_then_focuses_new_project() {
        use compose::Message::{Confirm, Up};
        use iced::widget::text_editor::{Action, Edit};
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        let (commands, mut rx) = tokio::sync::mpsc::channel(1);
        let workspace = Workspace::Compose {
            name: "compose.yaml".into(),
            source: "name: dev-stack\nservices: {}\n".into(),
            fake: true,
            providers: vec![],
            actions: Some(ComposeActions {
                commands,
                endpoint: "Fixture".into(),
                project: dockyard_core::ProjectRef {
                    name: "dev-stack".into(),
                    files: vec![],
                    workdir: Default::default(),
                },
            }),
            save: None,
        };
        let (mut shell, _) = Shell::boot(store.clone(), backend.id(), Some(workspace), None);
        assert!(!shell.actions_enabled());
        store.apply(BackendEvent::Connection(
            backend.id(),
            backend.data().connection.clone(),
        ));
        assert!(shell.actions_enabled());
        let _ = shell.update(Message::Editor(editor::Message::Action(Action::Edit(
            Edit::Insert('#'),
        ))));
        assert!(!shell.actions_enabled());
        let _ = shell.update(Message::Editor(editor::Message::Undo));
        let _ = shell.update(Message::Compose(Up));
        let _ = shell.update(Message::Compose(Confirm));
        let command = rx.try_recv().unwrap();
        store.apply(BackendEvent::CommandDone(command.id, Ok(())));
        shell.show_logs = false;
        let _ = shell.update(Message::Refresh {
            resources: false,
            logs: false,
            stats: false,
        });
        assert!(shell.selected.is_none());
        let project = backend
            .data()
            .resources
            .iter()
            .find(|r| r.id.kind == ResourceKind::ComposeProject)
            .unwrap();
        store.apply(BackendEvent::Upsert(project.clone()));
        let _ = shell.update(Message::Refresh {
            resources: true,
            logs: false,
            stats: false,
        });
        assert_eq!(shell.selected.as_ref(), Some(&project.id));
        assert!(shell.show_logs);
    }

    #[test]
    fn save_local_compose_enables_recreate_and_handles_conflict() {
        use compose::Message::{Confirm, Recreate};
        use iced::widget::text_editor::{Action, Edit};
        use std::sync::atomic::{AtomicBool, Ordering};

        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        store.apply(BackendEvent::Connection(
            backend.id(),
            backend.data().connection.clone(),
        ));
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let (commands, mut rx) = tokio::sync::mpsc::channel(2);
        let allow_save = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&allow_save);
        let saved_text = Arc::new(std::sync::Mutex::new(String::new()));
        let saved_slot = Arc::clone(&saved_text);
        let save: SaveFn = Arc::new(move |text: &str| {
            if !flag.load(Ordering::SeqCst) {
                return Err("Compose file changed on disk".into());
            }
            *saved_slot.lock().unwrap() = text.to_owned();
            Ok(())
        });
        let workspace = Workspace::Compose {
            name: "compose.yaml".into(),
            source: "name: dev-stack\nservices:\n  redis: {}\n".into(),
            fake: false,
            providers: vec![],
            actions: Some(ComposeActions {
                commands,
                endpoint: "unix:///var/run/docker.sock".into(),
                project: dockyard_core::ProjectRef {
                    name: "dev-stack".into(),
                    files: vec![],
                    workdir: Default::default(),
                },
            }),
            save: Some(save),
        };
        let (mut shell, _) = Shell::boot(store.clone(), backend.id(), Some(workspace), None);
        let redis_container = backend
            .data()
            .resources
            .iter()
            .find(|r| r.name == "dev-stack-redis-1")
            .unwrap()
            .id
            .clone();
        shell.select(redis_container.clone(), false);
        assert_eq!(shell.selected_compose_service().as_deref(), Some("redis"));

        // Edit makes buffer dirty and disables Compose actions.
        let _ = shell.update(Message::Editor(editor::Message::Action(Action::Edit(
            Edit::Insert('#'),
        ))));
        assert!(!shell.actions_enabled());

        // Conflicting save keeps buffer dirty and actions disabled.
        let _ = shell.update(Message::Editor(editor::Message::Save));
        assert!(shell.editor.as_ref().unwrap().dirty());
        assert!(!shell.actions_enabled());

        // Successful save marks clean, stores text, and enables Recreate.
        allow_save.store(true, Ordering::SeqCst);
        let _ = shell.update(Message::Compose(compose::Message::Save));
        assert!(!shell.editor.as_ref().unwrap().dirty());
        assert!(shell.actions_enabled());
        assert!(saved_text.lock().unwrap().starts_with('#'));

        // Recreate dispatches single-service ComposeUp and focuses redis on completion.
        let _ = shell.update(Message::Compose(Recreate("redis".into())));
        let _ = shell.update(Message::Compose(Confirm));
        let command = rx.try_recv().unwrap();
        assert_eq!(
            command.cmd,
            dockyard_core::Command::ComposeUp(
                dockyard_core::ProjectRef {
                    name: "dev-stack".into(),
                    files: vec![],
                    workdir: Default::default(),
                },
                vec!["redis".into()],
            )
        );
        store.apply(BackendEvent::CommandDone(command.id, Ok(())));
        shell.selected = None;
        shell.show_logs = false;
        let _ = shell.update(Message::Refresh {
            resources: true,
            logs: false,
            stats: false,
        });
        assert_eq!(shell.selected, Some(redis_container));
        assert!(shell.show_logs);
    }

    #[test]
    fn fixture_counts_only_containers_and_removes_stale_selection() {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let (mut shell, _) = Shell::boot(
            store.clone(),
            backend.id(),
            Some(Workspace::Examples(vec![], None)),
            None,
        );
        let refresh = Message::Refresh {
            resources: true,
            logs: true,
            stats: false,
        };
        let _ = shell.update(refresh.clone());
        assert_eq!(shell.counts.each_ref().map(Vec::len), [3, 1, 1, 0, 0]);
        shell.show_tree = false;
        shell.show_logs = false;
        let _ = shell.update(Message::Resize(Size::new(
            T.sizes.tree_width * 2.5,
            T.sizes.window_height,
        )));
        let _ = shell.update(Message::NextStatus(1));
        assert!(shell.show_tree && shell.show_logs && shell.compact() && shell.prefer_inspector);
        assert_eq!(shell.selected.as_ref(), shell.counts[1].first());
        let _ = shell.update(Message::SwitchPane);
        assert!(!shell.prefer_inspector);
        for i in [0, 1, 2, 0] {
            let _ = shell.update(Message::NextStatus(0));
            assert_eq!(shell.selected.as_ref(), shell.counts[0].get(i));
        }
        let selected = shell.selected.clone().unwrap();
        store.apply(BackendEvent::Removed(selected.clone()));
        let _ = shell.update(refresh);
        assert_ne!(shell.selected, Some(selected));
    }

    #[test]
    fn problems_tool_toggles_and_rows_select_containers() {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let (mut shell, _) = Shell::boot(
            store.clone(),
            backend.id(),
            Some(Workspace::Examples(vec![], None)),
            None,
        );
        let _ = shell.update(Message::Refresh {
            resources: true,
            logs: true,
            stats: false,
        });
        shell.show_logs = false;
        let _ = shell.update(Message::Tool(Tool::Problems));
        assert!(shell.show_problems && shell.show_logs);
        let _ = shell.update(Message::Tool(Tool::Problems));
        assert!(!shell.show_problems && !shell.show_logs);
        let _ = shell.update(Message::Tool(Tool::Problems));
        let _ = shell.update(Message::Tool(Tool::Logs));
        assert!(!shell.show_problems && shell.show_logs);
        let _ = shell.update(Message::Logs(logs::Message::Problems));
        assert!(shell.show_problems && shell.show_logs);
        let _ = shell.update(Message::All);
        assert!(!shell.show_problems);
        let rows = shell.problem_rows();
        let Some(problems::Target::Container(id)) = rows.first().map(|r| r.target.clone()) else {
            panic!("expected a runtime row first: {rows:?}");
        };
        let other = shell.counts[1].first().cloned().unwrap();
        shell.select(other, false);
        let _ = shell.update(Message::Problems(problems::Message::Open(
            problems::Target::Container(id.clone()),
        )));
        assert_eq!(shell.selected, Some(id));
        assert!(shell.prefer_inspector);
    }

    #[test]
    fn double_click_and_show_definition_jump_to_compose_service() {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let (mut shell, _) = Shell::boot(
            store.clone(),
            backend.id(),
            Some(Workspace::Examples(
                vec![Arc::new(dockyard_compose::DemoServices)],
                None,
            )),
            None,
        );
        let _ = shell.update(Message::Refresh {
            resources: true,
            logs: false,
            stats: false,
        });
        let redis = store
            .by_kind(&backend.id(), ResourceKind::Container)
            .into_iter()
            .find(|id| store.get(id).is_some_and(|s| s.name == "dev-stack-redis-1"))
            .unwrap();
        let image = store
            .by_kind(&backend.id(), ResourceKind::Image)
            .into_iter()
            .next()
            .unwrap();
        assert!(shell.has_definition(&redis));
        assert!(!shell.has_definition(&image));

        // Switch away to Dockerfile tab and show inspector on compact pane, then jump via ShowDefinition.
        let _ = shell.update(Message::Editor(editor::Message::Select(1)));
        assert_eq!(shell.editor.as_ref().unwrap().active_tab(), 1);
        shell.prefer_inspector = true;
        let _ = shell.update(Message::ShowDefinition(redis.clone()));
        assert!(!shell.prefer_inspector);
        assert_eq!(shell.editor.as_ref().unwrap().active_tab(), 0);

        // Double-click the redis row in Services tree while viewing tab 1.
        let _ = shell.update(Message::Editor(editor::Message::Select(1)));
        shell.prefer_inspector = true;
        let _ = shell.update(Message::Tree(tree::Message::Filter("redis".into())));
        assert_eq!(shell.tree.update(tree::Message::Select(0)), None);
        // Locate the redis row index in the unfiltered tree.
        let _ = shell.update(Message::Tree(tree::Message::ClearFilter));
        let redis_idx = (0..20)
            .find(|&i| matches!(shell.tree.update(tree::Message::Select(i)), Some(tree::Action::Select(ref id)) if id == &redis))
            .unwrap();
        // Reset last_click so the next two clicks simulate a clean double-click.
        let _ = shell.update(Message::Tree(tree::Message::ClearFilter));
        let _ = shell.update(Message::Tree(tree::Message::Select(redis_idx)));
        assert!(shell.prefer_inspector);
        let _ = shell.update(Message::Tree(tree::Message::Select(redis_idx)));
        assert!(!shell.prefer_inspector);
        assert_eq!(shell.editor.as_ref().unwrap().active_tab(), 0);
    }
}
