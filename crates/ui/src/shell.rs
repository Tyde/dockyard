mod assistant;
mod dock;
mod dockerfile;
use crate::{
    T, color, compose, compose_output, connections, diagnostics, editor, files, font_ui_medium,
    font_ui_semibold, ghost_button_style, h_divider, host_terminal, image_actions, inspector,
    lifecycle, logs, menu, prefs, primary_button_style, problems, remote, resources, search,
    secondary_button_style, security, settings_modal, stacks, switcher, terminal, tooltip_box,
    tree, v_divider,
};
use crate::{prune, resource_forms};
use dock::{Place, Tab};
use dockyard_core::{
    BackendId, Command, CommandEnvelope, CommandId, ConnState, ConnectionProfile, ExecSessionId,
    Health, OVERRIDE_COMPOSE_FILENAMES, RemoteStackFile, ResourceId, ResourceKind, Settings, Store,
    StoreChange, WindowState,
};
use iced::keyboard::{self, Key, Modifiers, key::Named};
use iced::widget::{
    Space, button, canvas, column, container, operation, row, scrollable, stack, text, tooltip,
};
use iced::{Center, Element, Fill, Font, Point, Size, Subscription, Task, clipboard};
use std::path::PathBuf;
use tokio::sync::broadcast::error::TryRecvError;

use dockyard_editor::Provider;
use std::sync::Arc;
type Providers = Vec<Arc<dyn Provider>>;

const U: f32 = T.sizes.unit;

#[derive(Clone, Copy, Debug)]
enum Split {
    Tree,
    Inspector,
    Bottom,
}

#[derive(Clone, Copy, Debug)]
struct PanelSizes {
    tree: f32,
    inspector: f32,
    bottom: f32,
}

impl Default for PanelSizes {
    fn default() -> Self {
        Self {
            tree: T.sizes.tree_width,
            inspector: 312.,
            bottom: T.sizes.logs_height,
        }
    }
}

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

#[derive(Clone)]
pub struct LocalFile {
    pub name: String,
    pub source: String,
    pub save: Option<SaveFn>,
}

#[derive(Clone)]
pub struct LocalCompose {
    pub name: String,
    pub source: String,
    pub save: Option<SaveFn>,
    pub extra_files: Vec<LocalFile>,
}

pub struct AppWorkspace {
    /// Layout and preferences loaded at startup.
    pub settings: Settings,
    /// Where changes are saved; `None` keeps them in memory only.
    pub settings_path: Option<PathBuf>,
    pub store: Store,
    pub backend: BackendId,
    pub docker: DockerActions,
    pub compose: Option<LocalCompose>,
    pub compose_providers: Providers,
    pub compose_actions: Option<ComposeActions>,
    pub remote_compose: bool,
    pub remote_provider: Option<fn(String) -> Arc<dyn Provider>>,
    pub examples: bool,
    pub profile: Option<ConnectionProfile>,
    pub connections: Arc<dyn connections::ConnectionHost>,
    pub stacks: Option<Arc<dyn stacks::StackHost>>,
    pub security: Option<Arc<dyn security::SecurityHost>>,
    pub assistant: dockyard_assistant::Config,
    pub image_lookup: Option<dockyard_editor::ImageContextLookupFn>,
}

pub fn run_app(workspace: AppWorkspace) -> iced::Result {
    let ws = if let Some(file) = workspace.compose {
        Some(Workspace::Compose {
            name: file.name,
            source: file.source.into(),
            providers: workspace.compose_providers,
            fake: workspace.docker.fake,
            actions: workspace.compose_actions,
            save: file.save,
            extra_files: file
                .extra_files
                .into_iter()
                .map(|f| (f.name, f.source.into(), f.save))
                .collect(),
        })
    } else if workspace.examples {
        Some(Workspace::Examples(
            workspace.compose_providers,
            workspace.compose_actions,
        ))
    } else if workspace.remote_compose
        && let Some(provider) = workspace.remote_provider
    {
        Some(Workspace::Remote(provider))
    } else {
        None
    };
    open_with_connections(
        workspace.store,
        workspace.backend,
        ws,
        Some(workspace.docker),
        workspace.remote_provider,
        workspace.profile,
        Some(workspace.connections),
        workspace.stacks,
        workspace.security,
        workspace.image_lookup,
        Some(workspace.assistant),
        Some(Persistence {
            settings: workspace.settings,
            path: workspace.settings_path,
        }),
    )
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
        extra_files: Vec<(String, Arc<str>, Option<SaveFn>)>,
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
            extra_files: file
                .extra_files
                .into_iter()
                .map(|f| (f.name, f.source.into(), f.save))
                .collect(),
        }),
        Some(docker),
    )
}

/// Settings loaded at startup and the file that receives later changes.
#[derive(Clone)]
struct Persistence {
    settings: Settings,
    path: Option<PathBuf>,
}

fn min_window_size() -> Size {
    Size::new(T.sizes.tree_width * 2.5, T.sizes.logs_height * 2.5)
}

/// Saved window sizes never open below the minimum size.
fn restored_window_size(window: &WindowState) -> Size {
    let min = min_window_size();
    Size::new(window.width.max(min.width), window.height.max(min.height))
}

fn window_placement(saved: Option<&Persistence>) -> (Size, iced::window::Position) {
    let Some(saved) = saved else {
        return (
            Size::new(T.sizes.window_width, T.sizes.window_height),
            iced::window::Position::Centered,
        );
    };
    let window = &saved.settings.window;
    let position = match (window.x, window.y) {
        (Some(x), Some(y)) => iced::window::Position::Specific(Point::new(x, y)),
        _ => iced::window::Position::Centered,
    };
    (restored_window_size(window), position)
}

fn open(
    store: Store,
    backend: BackendId,
    workspace: Option<Workspace>,
    docker: Option<DockerActions>,
) -> iced::Result {
    open_with_connections(
        store, backend, workspace, docker, None, None, None, None, None, None, None, None,
    )
}

#[allow(clippy::too_many_arguments)]
fn open_with_connections(
    store: Store,
    backend: BackendId,
    workspace: Option<Workspace>,
    docker: Option<DockerActions>,
    remote_provider: Option<remote::ProviderFor>,
    active_profile: Option<ConnectionProfile>,
    connection_host: Option<Arc<dyn connections::ConnectionHost>>,
    stack_host: Option<Arc<dyn stacks::StackHost>>,
    security_host: Option<Arc<dyn security::SecurityHost>>,
    image_lookup: Option<dockyard_editor::ImageContextLookupFn>,
    assistant_host: Option<dockyard_assistant::Config>,
    persistence: Option<Persistence>,
) -> iced::Result {
    iced::daemon(
        move || {
            let (mut shell, task) = Shell::boot_with_connections(
                store.clone(),
                backend.clone(),
                workspace.clone(),
                docker.clone(),
                remote_provider,
                active_profile.clone(),
                connection_host.clone(),
                stack_host.clone(),
                security_host.clone(),
                image_lookup.clone(),
            );
            shell.assistant.settings = assistant_host
                .clone()
                .map(crate::assistant_settings::Settings::new);
            if let Some(saved) = persistence.clone() {
                shell.apply_settings(saved.settings, saved.path);
            }
            let (size, position) = window_placement(persistence.as_ref());
            let (id, open) = iced::window::open(iced::window::Settings {
                size,
                min_size: Some(min_window_size()),
                position,
                icon: crate::logo::window_icon(),
                #[cfg(target_os = "macos")]
                platform_specific: iced::window::settings::PlatformSpecific {
                    title_hidden: true,
                    titlebar_transparent: true,
                    fullsize_content_view: true,
                },
                ..Default::default()
            });
            shell.dock.main = id;
            (shell, Task::batch([open.discard(), task]))
        },
        Shell::update_windows,
        Shell::window_view,
    )
    .subscription(|shell: &Shell| {
        // Only wake once a second while a settings change is waiting to be saved.
        let settings_tick = if shell.settings_dirty {
            iced::time::every(std::time::Duration::from_secs(1)).map(|_| Message::SettingsTick)
        } else {
            Subscription::none()
        };
        Subscription::batch([
            settings_tick,
            iced::window::events().map(|(id, event)| Message::Window(id, event)),
            iced::event::listen_with(|event, status, id| {
                if let iced::Event::Keyboard(keyboard::Event::KeyPressed {
                    key,
                    physical_key,
                    modifiers,
                    ..
                }) = event
                {
                    let want = matches!(
                        key,
                        Key::Named(
                            Named::Escape
                                | Named::ArrowUp
                                | Named::ArrowDown
                                | Named::Enter
                                | Named::Backspace
                        )
                    ) || (modifiers.command()
                        && matches!(
                            key.to_latin(physical_key),
                            Some(
                                'k' | 's'
                                    | 'o'
                                    | 'n'
                                    | '1'
                                    | '4'
                                    | '5'
                                    | '6'
                                    | '7'
                                    | '8'
                                    | 'e'
                                    | 'f'
                                    | 'g'
                                    | 'h'
                                    | 'r'
                            )
                        ))
                        || key == Key::Named(Named::F3)
                        || (modifiers.control() && key == Key::Named(Named::Tab));
                    if want {
                        return Some(Message::WindowKey(
                            id,
                            key,
                            physical_key,
                            modifiers,
                            status == iced::event::Status::Captured,
                        ));
                    }
                }
                None
            }),
        ])
    })
    .title(|s: &Shell, id| s.dock.title(id))
    .theme(|_: &Shell, _| iced::Theme::Dark)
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
    .run()
}

#[derive(Clone, Debug)]
struct LocalStackInfo {
    project_name: String,
    workdir: PathBuf,
    files: Vec<PathBuf>,
}

enum PendingStackOp {
    CreateRemote {
        id: CommandId,
        project: String,
        start_after_create: bool,
    },
    CreateRemoteSibling {
        id: CommandId,
        filename: String,
    },
    RemoveRemote {
        id: CommandId,
        project_id: ResourceId,
    },
    RemoveLocalAfterDown {
        id: CommandId,
        workdir: PathBuf,
        files: Vec<PathBuf>,
    },
}

struct Shell {
    store: Store,
    backend: BackendId,
    editor: Option<editor::Editor>,
    remote: Option<remote::Preview>,
    fake: bool,
    saves: Vec<Option<SaveFn>>,
    save_error: Option<String>,
    controls: Option<compose::Controls>,
    compose_output: compose_output::Console,
    terminals: Option<terminal::Tabs>,
    host_terminal: host_terminal::Panel,
    lifecycle: Option<lifecycle::Controls>,
    resources: Option<resources::Controls>,
    image_actions: Option<image_actions::Controls>,
    resource_forms: Option<resource_forms::Controls>,
    prune: Option<prune::Controls>,
    /// Latest command outcome shown in the status bar.
    notice: Option<resource_forms::Notice>,
    docker: Option<DockerActions>,
    files: Option<files::Browser>,
    connections: Option<connections::Manager>,
    stacks: Option<stacks::Manager>,
    local_stack: Option<LocalStackInfo>,
    pending_stack_op: Option<PendingStackOp>,
    remote_compose_enabled: bool,
    remote_provider: Option<remote::ProviderFor>,
    active_profile: Option<ConnectionProfile>,
    endpoint: Option<String>,
    focus_target: Option<compose::Focus>,
    tree: tree::Tree,
    diagnostics: diagnostics::Diagnostics,
    security: security::Panel,
    image_lookup: Option<dockyard_editor::ImageContextLookupFn>,
    latest_cache:
        std::collections::HashMap<String, (std::time::Instant, dockyard_editor::ImageUpdateInfo)>,
    latest_in_flight: std::collections::HashSet<String>,
    latest_failed: std::collections::HashSet<String>,
    logs: logs::Logs,
    search: search::Palette,
    switcher: switcher::Switcher,
    menu: menu::Menu,
    selected: Option<ResourceId>,
    labels_expanded: bool,
    copied: Option<(String, std::time::Instant)>,
    counts: [Vec<ResourceId>; 5],
    window: Size,
    dock: dock::Dock,
    panels: PanelSizes,
    prefer_inspector: bool,
    assistant_selected: bool,
    assistant: assistant::Panel,

    show_tree: bool,
    show_inspector: bool,
    show_logs: bool,
    show_problems: bool,
    show_security: bool,
    show_compose_output: bool,
    show_host_terminal: bool,

    /// Layout and preferences mirrored from the window state; saved to `settings_path`.
    settings: Settings,
    settings_path: Option<PathBuf>,
    settings_dirty: bool,
    settings_modal: settings_modal::Controls,
}

#[derive(Clone, Debug)]
enum Message {
    /// Debounced save of pending settings changes.
    SettingsTick,
    /// Opens the Settings dialog (Cmd/Ctrl+, , toolbar gear, Search Everywhere).
    OpenSettings,
    SettingsModal(settings_modal::Message),
    SelectAssistant(bool),
    InvestigateAssistant(dockyard_diagnostics::FindingKind),
    Assistant(assistant::Action),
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
    ShowDiff(Option<ResourceId>),
    Save,
    Compose(compose::Message),
    ComposeOutput(compose_output::Message),
    Lifecycle(lifecycle::Message),
    Resources(resources::Message),
    ImageActions(image_actions::Message),
    ResourceForms(resource_forms::Message),
    Prune(prune::Message),
    OpenPrune,
    OpenRun(ResourceId),
    OpenEdit(ResourceId),
    /// Starts `docker pull` for the first tag of an image without a modal.
    PullLatest(ResourceId),
    /// Asks to untag one reference of an image.
    UntagAsk(ResourceId, String),
    OpenContainerFiles(ResourceId),
    Files(files::Message),
    Connections(connections::Message),
    Stacks(stacks::Message),
    PickedDockerfile(Option<Result<dockerfile::Opened, String>>),
    PickedComposeFile(Option<PathBuf>),
    PickedStackFolder(Option<PathBuf>),
    PickedWizardFolder(Option<PathBuf>),
    PickedWizardImportYaml(Option<String>),
    Terminal(terminal::Message),
    HostTerminal(host_terminal::Message),
    Tree(tree::Message),
    Menu(menu::Message),
    Logs(logs::Message),
    Tool(Tool),
    Problems(problems::Message),
    Security(security::Message),
    ScanSecurityTarget(ResourceId, bool),
    ViewSecurityTarget(Option<ResourceId>),
    LatestImageStatus(String, Box<dockyard_editor::ImageUpdateInfo>),
    RefreshLatestImage(ResourceId),
    PinLatestImage(ResourceId, String),
    BrowseLatestTags(String, Option<Box<dockyard_editor::LocalImageContext>>),
    ShowLogsTab,
    SelectSecurity,
    ShowComposeOutputTab,
    CloseComposeOutputTab,
    ShowTerminalTab(ExecSessionId),
    ShowHostTerminalTab,
    Search(search::Message),
    Switcher(switcher::Message),
    OpenSearch,
    Key {
        key: Key,
        physical_key: keyboard::key::Physical,
        modifiers: Modifiers,
        captured: bool,
    },
    CopyField(String, String),
    ToggleLabels,
    All,
    Window(iced::window::Id, iced::window::Event),
    WindowKey(
        iced::window::Id,
        Key,
        keyboard::key::Physical,
        Modifiers,
        bool,
    ),
    Place(Tab, Place),
    PressTab(Tab),
    TabMenu(Tab),
    CancelTab,
    DragTab(Tab, dock::Gesture),
    ResizeDock(usize, f32),
    ResizeTools(iced::widget::pane_grid::ResizeEvent),
    Resize(Size),
    DragSplit(Split, f32),
    #[cfg(target_os = "macos")]
    DragWindow,
    #[cfg(target_os = "macos")]
    ZoomWindow,
    SwitchPane,
    Reload,
    Navigate(ResourceId),
    NextStatus(usize),
}

impl Shell {
    #[cfg_attr(not(test), allow(dead_code))]
    fn boot(
        store: Store,
        backend: BackendId,
        workspace: Option<Workspace>,
        docker: Option<DockerActions>,
    ) -> (Self, Task<Message>) {
        Self::boot_with_connections(
            store, backend, workspace, docker, None, None, None, None, None, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn boot_with_connections(
        store: Store,
        backend: BackendId,
        workspace: Option<Workspace>,
        docker: Option<DockerActions>,
        remote_provider: Option<remote::ProviderFor>,
        active_profile: Option<ConnectionProfile>,
        connection_host: Option<Arc<dyn connections::ConnectionHost>>,
        stack_host: Option<Arc<dyn stacks::StackHost>>,
        security_host: Option<Arc<dyn security::SecurityHost>>,
        image_lookup: Option<dockyard_editor::ImageContextLookupFn>,
    ) -> (Self, Task<Message>) {
        let rx = store.subscribe();
        let prod = active_profile.as_ref().is_some_and(|p| p.production);
        let remote_compose_enabled = matches!(workspace, Some(Workspace::Remote(_)))
            || active_profile
                .as_ref()
                .is_some_and(|p| p.host.starts_with("ssh://"));
        // Wake on changes and coalesce bursts to one view update per frame.
        let mut remote = match (&workspace, &docker) {
            (Some(Workspace::Remote(provider)), Some(docker)) => {
                Some(remote::Preview::new(docker.clone(), *provider))
            }
            _ => None,
        };
        if let Some(remote) = &mut remote {
            remote.set_production(prod);
        }
        let editor_enabled = workspace.is_some() || remote_provider.is_some();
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
                    Some(
                        StoreChange::Exec(_)
                        | StoreChange::CommandOutput(_)
                        | StoreChange::CommandDone(_),
                    ) => {}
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
        let (editor, yaml, fake, actions, saves) = match workspace {
            Some(Workspace::Examples(providers, actions)) => {
                let mut editor = editor::Editor::examples(providers);
                let yaml = editor.start_yaml();
                (Some(editor), yaml, true, actions, Vec::new())
            }
            Some(Workspace::Compose {
                name,
                source,
                providers,
                fake,
                actions,
                save,
                extra_files,
            }) => {
                let mut files = vec![(name, source.to_string())];
                let mut saves = vec![save];
                for (extra_name, extra_src, extra_save) in extra_files {
                    files.push((extra_name, extra_src.to_string()));
                    saves.push(extra_save);
                }
                (
                    Some(editor::Editor::local_files(files, providers)),
                    Task::none(),
                    fake,
                    actions,
                    saves,
                )
            }
            None | Some(Workspace::Remote(_)) => (None, Task::none(), false, None, Vec::new()),
        };
        let fake = fake || docker.as_ref().is_some_and(|d| d.fake);
        let mut lifecycle = docker.clone().map(lifecycle::Controls::new);
        if let Some(lc) = &mut lifecycle {
            lc.set_production(prod);
        }
        let mut resources = docker.clone().map(resources::Controls::new);
        if let Some(rc) = &mut resources {
            rc.set_production(prod);
        }
        let image_actions = docker.clone().map(image_actions::Controls::new);
        let resource_forms = docker
            .clone()
            .map(|d| resource_forms::Controls::new(d, backend.clone()));
        let mut prune = docker.clone().map(prune::Controls::new);
        if let Some(pc) = &mut prune {
            pc.set_production(prod);
        }
        let mut controls = actions
            .clone()
            .map(|a| compose::Controls::new(a.project, a.commands, fake));
        if let Some(ctrl) = &mut controls {
            ctrl.set_production(prod);
        }
        let local_stack = actions.as_ref().and_then(|a| {
            (!a.project.files.is_empty()).then(|| LocalStackInfo {
                project_name: a.project.name.clone(),
                workdir: a.project.workdir.clone(),
                files: a.project.files.clone(),
            })
        });
        let connections = connection_host.map(connections::Manager::new);
        let stacks = stack_host.map(stacks::Manager::new);
        let endpoint = docker
            .as_ref()
            .map(|a| a.endpoint.clone())
            .or_else(|| actions.as_ref().map(|a| a.endpoint.clone()));
        let host_terminal = host_terminal::Panel::new(host_terminal::HostContext {
            fake,
            endpoint_label: endpoint
                .clone()
                .or_else(|| active_profile.as_ref().map(|p| p.name.clone()))
                .unwrap_or_else(|| "local".into()),
            host_uri: active_profile
                .as_ref()
                .map(|p| p.host.clone())
                .or_else(|| endpoint.clone().filter(|e| e.starts_with("ssh://"))),
            workdir: local_stack.as_ref().map(|s| s.workdir.clone()),
        });
        (
            Self {
                store,
                backend,
                editor,
                remote,
                fake,
                saves,
                save_error: None,
                endpoint,
                terminals: docker.clone().map(terminal::Tabs::new),
                host_terminal,
                lifecycle,
                resources,
                image_actions,
                resource_forms,
                prune,
                notice: None,
                docker,
                files: None,
                connections,
                stacks,
                local_stack,
                pending_stack_op: None,
                remote_compose_enabled,
                remote_provider,
                active_profile,
                controls,
                compose_output: Default::default(),
                focus_target: None,
                tree: Default::default(),
                diagnostics: Default::default(),
                security: security::Panel::new(security_host),
                image_lookup,
                latest_cache: Default::default(),
                latest_in_flight: Default::default(),
                latest_failed: Default::default(),
                logs: Default::default(),
                search: Default::default(),
                switcher: Default::default(),
                menu: Default::default(),
                selected: None,
                labels_expanded: false,
                copied: None,
                counts: Default::default(),
                dock: Default::default(),
                window: Size::new(T.sizes.window_width, T.sizes.window_height),
                panels: PanelSizes::default(),
                prefer_inspector: false,
                assistant_selected: false,
                assistant: assistant::Panel::default(),

                show_tree: true,
                show_inspector: true,
                show_logs: true,
                show_problems: false,
                show_security: false,
                show_compose_output: false,
                show_host_terminal: false,

                settings: Settings::default(),
                settings_path: None,
                settings_dirty: false,
                settings_modal: Default::default(),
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
    fn is_read_only(&self) -> bool {
        self.active_profile.as_ref().is_some_and(|p| p.read_only)
    }

    fn host_terminal_context(&self) -> host_terminal::HostContext {
        host_terminal::HostContext {
            fake: self.fake,
            endpoint_label: self
                .endpoint
                .clone()
                .or_else(|| self.active_profile.as_ref().map(|p| p.name.clone()))
                .unwrap_or_else(|| "local".into()),
            host_uri: self
                .active_profile
                .as_ref()
                .map(|p| p.host.clone())
                .or_else(|| self.endpoint.clone().filter(|e| e.starts_with("ssh://"))),
            workdir: self.local_stack.as_ref().map(|s| s.workdir.clone()),
        }
    }

    fn overlay_open(&self) -> bool {
        self.settings_modal.is_open()
            || self.search.open
            || self.switcher.open
            || self.menu.is_open()
            || self.logs.is_picker_open()
            || self.editor_tags_open()
            || self.files.is_some()
            || self.prune.as_ref().is_some_and(prune::Controls::is_open)
            || self
                .resource_forms
                .as_ref()
                .is_some_and(resource_forms::Controls::is_open)
            || self
                .image_actions
                .as_ref()
                .is_some_and(image_actions::Controls::is_open)
            || self
                .connections
                .as_ref()
                .is_some_and(connections::Manager::is_overlay_open)
            || self
                .stacks
                .as_ref()
                .is_some_and(stacks::Manager::is_overlay_open)
    }

    fn is_production(&self) -> bool {
        self.active_profile.as_ref().is_some_and(|p| p.production)
    }

    /// Disk usage and Prune need a connected engine. Read-only connections may still view it.
    fn prune_available(&self) -> bool {
        self.docker.is_some()
            && matches!(
                self.store.connection(&self.backend),
                Some(ConnState::Connected { .. })
            )
    }

    fn lifecycle_enabled(&self) -> bool {
        !self.is_read_only()
            && matches!(
                self.store.connection(&self.backend),
                Some(ConnState::Connected { .. })
            )
            && !self.controls.as_ref().is_some_and(compose::Controls::busy)
            && !self.remote.as_ref().is_some_and(remote::Preview::busy)
    }
    fn active_compose_controls(&self) -> Option<&compose::Controls> {
        self.controls.as_ref().or_else(|| {
            self.remote
                .as_ref()
                .and_then(remote::Preview::active_controls)
        })
    }
    fn active_compose_dirty(&self) -> bool {
        self.editor.as_ref().is_some_and(editor::Editor::any_dirty)
            || self.remote.as_ref().is_some_and(remote::Preview::any_dirty)
    }
    fn active_save_dirty(&self) -> bool {
        self.editor
            .as_ref()
            .is_some_and(editor::Editor::active_dirty)
            || self
                .remote
                .as_ref()
                .is_some_and(remote::Preview::active_dirty)
    }
    fn active_local_save(&self) -> Option<&SaveFn> {
        let active = self.editor.as_ref()?.active_tab();
        self.saves.get(active)?.as_ref()
    }
    fn actions_enabled(&self) -> bool {
        !self.is_read_only()
            && matches!(
                self.store.connection(&self.backend),
                Some(ConnState::Connected { .. })
            )
            && !self
                .lifecycle
                .as_ref()
                .is_some_and(lifecycle::Controls::busy)
            && !self.active_compose_dirty()
            && (self.editor.is_some()
                || self
                    .remote
                    .as_ref()
                    .is_some_and(|r| r.active_controls().is_some()))
    }

    // Keep the compact breakpoint independent of dragging so the active divider
    // cannot disappear mid-gesture. Clamp preferences only for the current layout.
    fn panel_sizes(&self) -> PanelSizes {
        const MIN_TREE: f32 = 220.;
        const MIN_INSPECTOR: f32 = 280.;
        let split_inspector = self.show_inspector
            && !self.compact()
            && !matches!(
                self.store.connection(&self.backend),
                Some(ConnState::Disconnected { .. })
            );
        let workspace = self.window.width - self.side_space() - U * (12. + 10.) - 2. * (U / 4.);
        let available = workspace
            - crate::divider::HIT * (u8::from(self.show_tree) + u8::from(split_inspector)) as f32;
        let min_tree = if self.show_tree { MIN_TREE } else { 0. };
        let min_inspector = if split_inspector { MIN_INSPECTOR } else { 0. };
        let side_budget = (available - 360.).max(min_tree + min_inspector);
        let tree = if self.show_tree {
            self.panels
                .tree
                .clamp(MIN_TREE, side_budget - min_inspector)
        } else {
            0.
        };
        let inspector = if split_inspector {
            self.panels
                .inspector
                .clamp(MIN_INSPECTOR, (side_budget - tree).max(MIN_INSPECTOR))
        } else {
            0.
        };
        let max_bottom =
            self.window.height - self.top_height() - T.sizes.toolbar - T.sizes.status_bar - 240.;
        PanelSizes {
            tree,
            inspector,
            bottom: self.panels.bottom.clamp(112., max_bottom.max(112.)),
        }
    }

    fn drag_split(&mut self, split: Split, delta: f32) {
        let visible = self.panel_sizes();
        match split {
            Split::Tree => {
                self.panels.tree = visible.tree + delta;
                let next = self.panel_sizes();
                // Stop at the editor minimum instead of pushing the opposite divider.
                self.panels.tree = next.tree - (visible.inspector - next.inspector).max(0.);
            }
            Split::Inspector => {
                self.panels.inspector = visible.inspector - delta;
                self.panels.inspector = self.panel_sizes().inspector;
            }
            Split::Bottom => {
                self.panels.bottom = visible.bottom - delta;
                self.panels.bottom = self.panel_sizes().bottom;
            }
        }
    }

    fn compact(&self) -> bool {
        let sidebar = if self.show_tree {
            T.sizes.tree_width
        } else {
            0.
        };
        let right_stripe = U * 10.;
        self.window.width
            - self.side_space()
            - sidebar
            - T.sizes.strip_icon_width
            - right_stripe
            - U * 2.
            < T.sizes.tree_width * 2.6
            && (self.editor.is_some() || self.remote.as_ref().is_some_and(remote::Preview::visible))
    }

    fn open_panel(&mut self, panel: tree::Panel) {
        if self.tree.set_panel(panel) {
            self.tree
                .refresh(&self.store, &self.backend, &self.diagnostics);
        }
    }

    fn reveal_resource(&mut self, id: &ResourceId) {
        self.open_panel(tree::Panel::for_kind(id.kind));
        self.tree.reveal(id);
    }

    fn select(&mut self, id: ResourceId, reveal: bool) -> Task<Message> {
        if self.store.get(&id).is_none() {
            return Task::none();
        }
        self.dismiss_editor_hover();
        if reveal {
            self.reveal_resource(&id);
        }
        let task = if let Some(remote) = &mut self.remote {
            remote.select(&self.store, &id).map(Message::Remote)
        } else {
            Task::none()
        };
        if matches!(
            id.kind,
            ResourceKind::Container | ResourceKind::ComposeService | ResourceKind::ComposeProject
        ) {
            self.logs.select(&self.store, Some(&id));
        }
        self.tree.set_selected(Some(&id));
        self.selected = Some(id);
        self.labels_expanded = false;
        self.copied = None;
        self.focus_target = None;
        let latest_task = self.maybe_check_selected_latest(false);
        Task::batch([task, latest_task])
    }

    fn search_context(&self) -> search::Context {
        let editor_tabs = self
            .editor
            .as_ref()
            .map(editor::Editor::tab_names)
            .unwrap_or_default();
        let dirty = self
            .editor
            .as_ref()
            .is_some_and(editor::Editor::active_dirty);
        let busy = self
            .active_compose_controls()
            .is_some_and(compose::Controls::busy);
        let connections = self
            .connections
            .as_ref()
            .map(|mgr| {
                let active_id = mgr.active_id();
                mgr.profiles()
                    .iter()
                    .map(|p| {
                        (
                            p.id.clone(),
                            p.name.clone(),
                            p.host.clone(),
                            p.id == active_id,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let stack_ctx = self.stack_context();
        let recent_stacks = self
            .stacks
            .as_ref()
            .map(|mgr| {
                mgr.recent_stacks()
                    .iter()
                    .map(|s| (s.name.clone(), s.compose_file.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let can_add_stack_files =
            !self.is_read_only() && stack_ctx.active.is_some() && !stack_ctx.compose_busy;
        let can_close_local_stack = matches!(
            stack_ctx.active.as_ref().map(|a| &a.kind),
            Some(stacks::StackKindInfo::Local { .. })
        ) && !stack_ctx.compose_busy;
        let can_remove_stack = !stack_ctx.dirty
            && !self.is_read_only()
            && !stack_ctx.compose_busy
            && stack_ctx.active.as_ref().is_some_and(|a| {
                matches!(a.kind, stacks::StackKindInfo::Local { .. }) || stack_ctx.connected
            });
        search::Context {
            editor_tabs,
            connections,
            recent_stacks,
            has_connections: self.connections.is_some(),
            can_find: self.editor.is_some()
                || self.remote.as_ref().is_some_and(remote::Preview::visible),
            has_stacks: self.stacks.is_some(),
            can_add_stack_files,
            can_close_local_stack,
            can_remove_stack,
            can_save: !self.is_read_only()
                && ((self.active_local_save().is_some() && dirty && !busy)
                    || self
                        .remote
                        .as_ref()
                        .is_some_and(|r| r.can_save(&self.store))),
            can_compose: self.active_compose_controls().is_some()
                && self.actions_enabled()
                && !busy,
            can_reload: self
                .remote
                .as_ref()
                .is_some_and(|r| r.visible() && r.can_reload(&self.store)),
            can_show_definition: self
                .selected
                .as_ref()
                .is_some_and(|id| self.has_definition(id)),
            can_diff: self
                .editor
                .as_ref()
                .is_some_and(editor::Editor::has_diff_context)
                || self
                    .remote
                    .as_ref()
                    .is_some_and(remote::Preview::has_diff_context),
            has_compose_output: self.compose_output.has_run(),
            can_pull_image: self.docker.is_some() && self.lifecycle_enabled(),
            can_run_image: self.lifecycle_enabled()
                && self
                    .selected
                    .as_ref()
                    .is_some_and(|id| id.kind == ResourceKind::Image),
            can_pause_container: self.selected_container_action(lifecycle::Action::Pause),
            can_unpause_container: self.selected_container_action(lifecycle::Action::Unpause),
            can_remove_container: self.selected_container_action(lifecycle::Action::Remove),
            can_create_resource: self.lifecycle_enabled() && self.resource_forms.is_some(),
            can_prune: self.prune_available(),
            can_scan_security: self.security.is_available()
                && (!security::collect_active_targets(&self.store, &self.backend).is_empty()
                    || self
                        .selected
                        .as_ref()
                        .is_some_and(|id| security::scannable_label(&self.store, id).is_some())),
            selected_scan_label: self
                .selected
                .as_ref()
                .and_then(|id| security::scannable_label(&self.store, id)),
        }
    }

    fn container_service_and_project(&self, id: &ResourceId) -> Option<(String, Option<String>)> {
        let snap = self.store.get(id)?;
        let service = snap
            .labels
            .get("com.docker.compose.service")
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| {
                let parent = self.store.get(snap.parent.as_ref()?)?;
                (parent.id.kind == ResourceKind::ComposeService).then_some(parent.name)
            })?;
        let project = snap
            .labels
            .get("com.docker.compose.project")
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| {
                let svc = self.store.get(snap.parent.as_ref()?)?;
                let proj = self.store.get(svc.parent.as_ref()?)?;
                (proj.id.kind == ResourceKind::ComposeProject).then_some(proj.name)
            });
        Some((service, project))
    }

    fn latest_service_and_project(&self, id: &ResourceId) -> Option<(String, Option<String>)> {
        let snap = self.store.get(id)?;
        if snap.id.kind == ResourceKind::ComposeService {
            let service = snap.name.clone();
            let project = snap.detail["project"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    snap.labels
                        .get("com.docker.compose.project")
                        .filter(|s| !s.is_empty())
                        .cloned()
                })
                .or_else(|| {
                    snap.parent
                        .as_ref()
                        .and_then(|pid| self.store.get(pid))
                        .filter(|p| p.id.kind == ResourceKind::ComposeProject)
                        .map(|p| p.name)
                });
            return Some((service, project));
        }
        self.container_service_and_project(id)
    }

    fn active_image_lookup(&self) -> Option<dockyard_editor::ImageContextLookupFn> {
        if !prefs::registry_lookups() {
            return None;
        }
        self.image_lookup
            .clone()
            .or_else(|| {
                self.editor
                    .as_ref()
                    .and_then(editor::Editor::image_lookup_with_context)
            })
            .or_else(|| {
                self.remote
                    .as_ref()
                    .and_then(remote::Preview::image_lookup_with_context)
            })
    }

    fn selected_latest_target(
        &self,
    ) -> Option<(
        ResourceId,
        String,
        Option<dockyard_editor::LocalImageContext>,
    )> {
        let id = self.selected.as_ref()?;
        let snap = self.store.get(id)?;
        match snap.id.kind {
            ResourceKind::Container => {
                let image_ref = snap.detail["image"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())?;
                dockyard_diagnostics::compose::unpinned_image_tag(image_ref)?;
                let ctx = dockyard_editor::local_image_context_for_container(&self.store, &snap);
                Some((
                    id.clone(),
                    image_ref.to_owned(),
                    (!ctx.is_empty()).then_some(ctx),
                ))
            }
            ResourceKind::ComposeService => {
                let first_container = self
                    .store
                    .children(id)
                    .into_iter()
                    .filter(|cid| cid.kind == ResourceKind::Container)
                    .filter_map(|cid| self.store.get(&cid))
                    .next();
                let image_ref = snap.detail["image"]
                    .as_str()
                    .or_else(|| {
                        first_container
                            .as_ref()
                            .and_then(|c| c.detail["image"].as_str())
                    })
                    .map(str::trim)
                    .filter(|s| !s.is_empty())?
                    .to_owned();
                dockyard_diagnostics::compose::unpinned_image_tag(&image_ref)?;
                let ctx = first_container
                    .map(|c| dockyard_editor::local_image_context_for_container(&self.store, &c))
                    .filter(|c| !c.is_empty());
                Some((id.clone(), image_ref, ctx))
            }
            _ => None,
        }
    }

    fn maybe_check_selected_latest(&mut self, force: bool) -> Task<Message> {
        if matches!(
            self.store.connection(&self.backend),
            Some(ConnState::Disconnected { .. })
        ) {
            return Task::none();
        }
        let Some((_, image_ref, local_ctx)) = self.selected_latest_target() else {
            return Task::none();
        };
        let cache_key = dockyard_editor::image_cache_key(&image_ref, local_ctx.as_ref());
        if force {
            self.latest_cache.remove(&cache_key);
            self.latest_failed.remove(&cache_key);
        } else if self
            .latest_cache
            .get(&cache_key)
            .is_some_and(|(at, _)| at.elapsed() < std::time::Duration::from_secs(600))
            || self.latest_failed.contains(&cache_key)
        {
            return Task::none();
        }
        if !self.latest_in_flight.insert(cache_key.clone()) {
            return Task::none();
        }
        let Some(lookup) = self.active_image_lookup() else {
            self.latest_in_flight.remove(&cache_key);
            return Task::none();
        };
        Task::perform(lookup(image_ref, local_ctx), move |info| {
            Message::LatestImageStatus(cache_key, Box::new(info))
        })
    }

    fn check_editor_latest(&mut self) -> Task<Message> {
        if let Some(editor) = &mut self.editor {
            return editor.check_latest_images().map(Message::Editor);
        }
        if let Some(remote) = &mut self.remote {
            return remote.check_latest_images().map(Message::Remote);
        }
        Task::none()
    }

    fn can_apply_security_update(&self, report: &dockyard_core::ContainerScanReport) -> bool {
        if self.is_read_only() {
            return false;
        }
        let (service, project) = match (&report.service_name, &report.project_name) {
            (Some(s), p) => (s.clone(), p.clone()),
            _ => match self.container_service_and_project(&report.container_id) {
                Some(pair) => pair,
                None => return false,
            },
        };
        self.editor
            .as_ref()
            .is_some_and(|e| e.can_apply_service_image(&service, project.as_deref()))
            || self
                .remote
                .as_ref()
                .is_some_and(|r| r.can_apply_service_image(&service, project.as_deref()))
    }

    fn stack_context(&self) -> stacks::StackContext {
        let connected = matches!(
            self.store.connection(&self.backend),
            Some(ConnState::Connected { .. })
        );
        let read_only = self.is_read_only();
        let production = self.is_production();
        let actions_enabled = self.actions_enabled();
        let dirty = self.active_compose_dirty();
        let compose_busy = self
            .active_compose_controls()
            .is_some_and(compose::Controls::busy)
            || self.pending_stack_op.is_some();

        let is_env_name = |name: &str| {
            let base = name.rsplit('/').next().unwrap_or(name);
            base == ".env" || base.ends_with(".env")
        };
        let is_override_name = |name: &str| {
            let base = name.rsplit('/').next().unwrap_or(name);
            OVERRIDE_COMPOSE_FILENAMES.contains(&base)
        };

        let active = if let (Some(editor), Some(controls)) = (&self.editor, &self.controls) {
            let tabs = editor.tab_names();
            let (workdir, files) = match &self.local_stack {
                Some(info) => (info.workdir.clone(), info.files.clone()),
                None => (PathBuf::new(), Vec::new()),
            };
            (!workdir.as_os_str().is_empty()).then(|| stacks::ActiveStackInfo {
                project_name: controls.project_name().to_owned(),
                kind: stacks::StackKindInfo::Local { workdir, files },
                has_env: tabs.iter().any(|t| is_env_name(t)),
                has_override: tabs.iter().any(|t| is_override_name(t)),
            })
        } else if let Some(remote) = &self.remote
            && let Some((id, name, tabs)) = remote.active_project()
        {
            Some(stacks::ActiveStackInfo {
                project_name: name,
                kind: stacks::StackKindInfo::Remote { id },
                has_env: tabs.iter().any(|t| is_env_name(t)),
                has_override: tabs.iter().any(|t| is_override_name(t)),
            })
        } else {
            None
        };

        let has_dockhand = self
            .store
            .by_kind(&self.backend, ResourceKind::Container)
            .into_iter()
            .any(|id| {
                self.store.get(&id).is_some_and(|s| {
                    s.detail["running"] == true && s.detail["dockhand_data"] == true
                })
            });
        let default_remote_root = self
            .active_profile
            .as_ref()
            .and_then(|p| p.stacks_root.clone())
            .unwrap_or_else(|| {
                if has_dockhand {
                    "/app/data/stacks".into()
                } else {
                    "/opt/stacks".into()
                }
            });
        let remote_ssh_available = !read_only
            && connected
            && self
                .active_profile
                .as_ref()
                .is_some_and(|p| p.host.starts_with("ssh://"));
        let remote_host_label = self
            .active_profile
            .as_ref()
            .filter(|p| p.host.starts_with("ssh://"))
            .map(|p| p.name.clone());

        stacks::StackContext {
            active,
            dockerfile: self.editor.as_ref().and_then(|e| {
                e.local_dockerfile()
                    .map(|name| (name.to_owned(), e.active_dirty()))
            }),
            selected_service: self.selected_compose_service(),
            can_reload_remote: self
                .remote
                .as_ref()
                .is_some_and(|r| r.visible() && r.can_reload(&self.store)),
            remote_host_label,
            default_remote_root,
            has_dockhand,
            remote_ssh_available,
            connected,
            read_only,
            production,
            actions_enabled,
            compose_busy,
            dirty,
        }
    }

    fn editor_hover_open(&self) -> bool {
        self.editor.as_ref().is_some_and(editor::Editor::hover_open)
            || self
                .remote
                .as_ref()
                .is_some_and(remote::Preview::hover_open)
    }

    fn editor_tags_open(&self) -> bool {
        self.editor.as_ref().is_some_and(editor::Editor::tags_open)
            || self.remote.as_ref().is_some_and(remote::Preview::tags_open)
    }

    fn focus_editor_task(&self) -> Task<Message> {
        if self.editor.is_some() || self.remote.as_ref().is_some_and(remote::Preview::visible) {
            operation::focus(editor::INPUT_ID)
        } else {
            Task::none()
        }
    }

    fn close_files(&mut self) -> Task<Message> {
        if let Some(browser) = self.files.take() {
            browser.cancel(&self.store);
        }
        self.focus_editor_task()
    }

    fn files_usable(&self) -> bool {
        self.files.as_ref().is_some_and(|browser| {
            self.store.get(browser.container_id()).is_some()
                && matches!(
                    self.store.connection(&self.backend),
                    Some(ConnState::Connected { .. })
                )
        })
    }

    fn dismiss_editor_hover(&mut self) {
        if let Some(editor) = &mut self.editor {
            editor.dismiss_hover();
        }
        if let Some(remote) = &mut self.remote {
            remote.dismiss_hover();
        }
    }

    fn find_open(&self) -> bool {
        self.editor.as_ref().is_some_and(editor::Editor::find_open)
            || self.remote.as_ref().is_some_and(remote::Preview::find_open)
    }

    /// Sends a message to the visible editor: the local Compose editor, or the active remote file.
    fn editor_command(&mut self, msg: editor::Message) -> Task<Message> {
        if self.editor.is_some() {
            return self.update(Message::Editor(msg));
        }
        let request = self
            .remote
            .as_ref()
            .and_then(remote::Preview::current_editor)
            .map(|(request, _)| request);
        match request {
            Some(request) => self.update(Message::Remote(remote::Message::Editor(request, msg))),
            None => Task::none(),
        }
    }

    fn open_find(&mut self, replace: bool) -> Task<Message> {
        self.dismiss_editor_hover();
        self.editor_command(editor::Message::Find(editor::find::Msg::Open { replace }))
    }

    fn open_switcher(&mut self) -> Task<Message> {
        let items = self.switcher_items();
        if items.is_empty() {
            return Task::none();
        }
        self.switcher.open(items);
        switcher::focus().map(Message::Switcher)
    }

    /// Open files of the active stack first (current file leading), then recent stacks.
    fn switcher_items(&self) -> Vec<switcher::Item> {
        let remote_editor = self
            .remote
            .as_ref()
            .and_then(remote::Preview::current_editor)
            .map(|(_, editor)| editor);
        let editor = self.editor.as_ref().or(remote_editor);
        let names = editor.map(editor::Editor::tab_names).unwrap_or_default();
        let active = editor.map_or(0, editor::Editor::active_tab);
        let mut order: Vec<usize> = (0..names.len()).collect();
        if active < names.len() {
            let first = order.remove(active);
            order.insert(0, first);
        }
        let mut items: Vec<switcher::Item> = order
            .into_iter()
            .map(|index| {
                let name = names[index].as_str();
                let short = name.rsplit('/').next().unwrap_or(name);
                let subtitle = if short == name {
                    "Open tab".to_owned()
                } else {
                    name.to_owned()
                };
                switcher::Item {
                    badge: "File",
                    title: short.to_owned(),
                    subtitle,
                    target: switcher::Target::Tab(index),
                }
            })
            .collect();
        if let Some(manager) = self.stacks.as_ref() {
            for recent in manager.recent_stacks() {
                items.push(switcher::Item {
                    badge: "Stack",
                    title: recent.name.clone(),
                    subtitle: recent.compose_file.display().to_string(),
                    target: switcher::Target::Stack(recent.compose_file.clone()),
                });
            }
        }
        items
    }

    fn activate_switch_target(&mut self, target: switcher::Target) -> Task<Message> {
        match target {
            switcher::Target::Tab(index) => {
                self.prefer_inspector = false;
                let select = self.editor_command(editor::Message::Select(index));
                Task::batch([select, self.focus_editor_task()])
            }
            switcher::Target::Stack(path) => {
                self.update(Message::Stacks(stacks::Message::OpenRecent(path)))
            }
        }
    }

    fn open_search(&mut self) -> Task<Message> {
        self.menu.close();
        self.logs.close_picker();
        self.dismiss_editor_hover();
        let problem_rows = self.problem_rows();
        let ctx = self.search_context();
        self.search
            .open(
                &self.store,
                &self.backend,
                &self.diagnostics,
                &problem_rows,
                ctx,
            )
            .map(Message::Search)
    }

    fn activate_search_target(&mut self, target: search::Target) -> Task<Message> {
        match target {
            search::Target::Resource(id) => {
                self.prefer_inspector = !matches!(
                    id.kind,
                    ResourceKind::ComposeProject | ResourceKind::ComposeService
                );
                self.show_tree = true;
                self.show_inspector = true;
                self.select(id, true)
            }
            search::Target::ProblemContainer(id) => self.update(Message::Problems(
                problems::Message::Open(problems::Target::Container(id)),
            )),
            search::Target::ProblemFile(index) => self.update(Message::Problems(
                problems::Message::Open(problems::Target::File(index)),
            )),
            search::Target::EditorTab(index) => {
                self.prefer_inspector = false;
                self.update(Message::Editor(editor::Message::Select(index)))
            }
            search::Target::SwitchConnection(id) => self.update(Message::Connections(
                connections::Message::RequestSwitch(id),
            )),
            search::Target::OpenRecentStack(path) => {
                self.update(Message::Stacks(stacks::Message::OpenRecent(path)))
            }
            search::Target::Action(action) => match action {
                search::QuickAction::FindInFile => self.open_find(false),
                search::QuickAction::ReplaceInFile => self.open_find(true),
                search::QuickAction::SwitchFile => self.open_switcher(),
                search::QuickAction::AllLogs => self.update(Message::All),
                search::QuickAction::ToggleServices => self.update(Message::Tool(Tool::Services)),
                search::QuickAction::Assistant => self.begin_investigation(None),
                search::QuickAction::ToggleInspector => self.update(Message::Tool(Tool::Inspector)),
                search::QuickAction::ToggleLogs => self.update(Message::Tool(Tool::Logs)),
                search::QuickAction::ToggleSecurity => self.update(Message::Tool(Tool::Security)),
                search::QuickAction::ToggleProblems => self.update(Message::Tool(Tool::Problems)),
                search::QuickAction::ToggleHostTerminal => {
                    self.update(Message::Tool(Tool::HostTerminal))
                }
                search::QuickAction::ScanVulnerabilities => {
                    self.open_security_panel();
                    self.update(Message::Security(security::Message::ScanAllActive))
                }
                search::QuickAction::ScanSelected => {
                    if let Some(id) = self.selected.clone() {
                        self.open_and_scan_resource(id, true)
                    } else {
                        Task::none()
                    }
                }
                search::QuickAction::ShowComposeOutput => {
                    self.update(Message::ShowComposeOutputTab)
                }
                search::QuickAction::ComposeUp => {
                    self.update(Message::Compose(compose::Message::Up))
                }
                search::QuickAction::ComposePull => {
                    self.update(Message::Compose(compose::Message::Pull))
                }
                search::QuickAction::ComposeStart => {
                    self.update(Message::Compose(compose::Message::Start))
                }
                search::QuickAction::ComposeStop => {
                    self.update(Message::Compose(compose::Message::Stop))
                }
                search::QuickAction::ComposeRestart => {
                    self.update(Message::Compose(compose::Message::Restart))
                }
                search::QuickAction::ComposeDown => {
                    self.update(Message::Compose(compose::Message::Down))
                }
                search::QuickAction::OpenDockerfile => {
                    self.update(Message::Stacks(stacks::Message::PickDockerfile))
                }
                search::QuickAction::OpenComposeFile => {
                    self.update(Message::Stacks(stacks::Message::PickComposeFile))
                }
                search::QuickAction::OpenStackFolder => {
                    self.update(Message::Stacks(stacks::Message::PickStackFolder))
                }
                search::QuickAction::NewStack => {
                    self.update(Message::Stacks(stacks::Message::OpenNewWizard))
                }
                search::QuickAction::CreateVolume => self.update(Message::ResourceForms(
                    resource_forms::Message::OpenCreateVolume,
                )),
                search::QuickAction::CreateNetwork => self.update(Message::ResourceForms(
                    resource_forms::Message::OpenCreateNetwork,
                )),
                search::QuickAction::Prune => self.update(Message::OpenPrune),
                search::QuickAction::PullImage => {
                    self.open_pull_modal("");
                    Task::none()
                }
                search::QuickAction::RunImage => {
                    if let Some(image) = self
                        .selected
                        .clone()
                        .and_then(|id| self.image_reference(&id))
                    {
                        self.open_run_modal(&image);
                    }
                    Task::none()
                }
                search::QuickAction::PauseContainer => {
                    self.ask_selected_container(lifecycle::Action::Pause)
                }
                search::QuickAction::UnpauseContainer => {
                    self.ask_selected_container(lifecycle::Action::Unpause)
                }
                search::QuickAction::RemoveContainer => {
                    self.ask_selected_container(lifecycle::Action::Remove)
                }
                search::QuickAction::AddEnvFile => self.update(Message::Stacks(
                    stacks::Message::OpenOrCreateSibling(stacks::SiblingKind::Env),
                )),
                search::QuickAction::AddOverrideFile => self.update(Message::Stacks(
                    stacks::Message::OpenOrCreateSibling(stacks::SiblingKind::OverrideYaml),
                )),
                search::QuickAction::CloseLocalStack => {
                    self.update(Message::Stacks(stacks::Message::CloseLocalStack))
                }
                search::QuickAction::RemoveStack => {
                    self.update(Message::Stacks(stacks::Message::OpenRemoveModal))
                }
                search::QuickAction::SaveActiveFile => self.update(Message::Save),
                search::QuickAction::ReloadYaml => self.update(Message::Reload),
                search::QuickAction::ShowDefinition => {
                    if let Some(id) = self.selected.clone() {
                        self.update(Message::ShowDefinition(id))
                    } else {
                        Task::none()
                    }
                }
                search::QuickAction::ToggleLiveDiff => {
                    let toggled = self
                        .editor
                        .as_mut()
                        .is_some_and(editor::Editor::toggle_diff)
                        || self
                            .remote
                            .as_mut()
                            .is_some_and(remote::Preview::toggle_diff);
                    if toggled {
                        self.prefer_inspector = false;
                    }
                    Task::none()
                }
                search::QuickAction::Settings => self.update(Message::OpenSettings),
                search::QuickAction::ManageConnections => {
                    self.update(Message::Connections(connections::Message::OpenModal))
                }
                search::QuickAction::Reconnect => {
                    self.update(Message::Connections(connections::Message::Reconnect))
                }
            },
        }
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
        let selected = self.selected.as_ref()?;
        self.compose_service_for(selected)
    }

    fn compose_service_for(&self, id: &ResourceId) -> Option<String> {
        let project = self.active_compose_controls()?.project_name();
        let service_id = match id.kind {
            ResourceKind::ComposeService => id.clone(),
            ResourceKind::Container => self
                .store
                .get(id)?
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

    fn service_diffs(&self, id: &ResourceId) -> Vec<dockyard_editor::DiffEntry> {
        let Some(target) = self.definition_target(id) else {
            return Vec::new();
        };
        let from_editor = self
            .editor
            .as_ref()
            .map(|e| e.diffs_for(&target))
            .unwrap_or_default();
        if !from_editor.is_empty() {
            return from_editor;
        }
        self.remote
            .as_ref()
            .map(|r| r.diffs_for(&target))
            .unwrap_or_default()
    }

    fn open_context_menu(&mut self, id: ResourceId, pos: Point) {
        self.dismiss_editor_hover();
        let _ = self.select(id.clone(), false);
        let Some(snap) = self.store.get(&id) else {
            return;
        };
        let dirty = self.active_compose_dirty();
        let compose_busy = self
            .active_compose_controls()
            .is_some_and(compose::Controls::busy);
        let actions_enabled = self.actions_enabled();
        let lifecycle_busy = self
            .lifecycle
            .as_ref()
            .is_some_and(lifecycle::Controls::busy);
        let lifecycle_enabled = self.lifecycle_enabled();
        let mut raw = Vec::new();
        match snap.id.kind {
            ResourceKind::Container => {
                if self.terminals.is_some()
                    && lifecycle::can_exec(&snap)
                    && let Some(version) = self.store.first_seen_version(&id)
                {
                    raw.push(menu::Entry::Action {
                        label: "Exec shell".into(),
                        hint: None,
                        danger: false,
                        enabled: lifecycle_enabled && !lifecycle_busy,
                        action: menu::ContextAction::ExecShell(id.clone(), version),
                    });
                }
                if snap.is_standalone_container() && self.image_actions.is_some() {
                    raw.push(menu::Entry::Action {
                        label: "Edit container…".into(),
                        hint: None,
                        danger: false,
                        enabled: lifecycle_enabled && !lifecycle_busy && snap.can_edit_container(),
                        action: menu::ContextAction::EditContainer(id.clone()),
                    });
                }
                if self.lifecycle.is_some() {
                    for action in [
                        lifecycle::Action::Start,
                        lifecycle::Action::Restart,
                        lifecycle::Action::Stop,
                        lifecycle::Action::Pause,
                        lifecycle::Action::Unpause,
                    ] {
                        if let Some(req) = lifecycle::request(action, &self.store, &snap) {
                            raw.push(menu::Entry::Action {
                                label: action.label().into(),
                                hint: None,
                                danger: action == lifecycle::Action::Stop,
                                enabled: lifecycle_enabled && !lifecycle_busy,
                                action: menu::ContextAction::ContainerAction(req),
                            });
                        }
                    }
                }
                raw.push(menu::Entry::Separator);
                raw.push(menu::Entry::Action {
                    label: "Show logs".into(),
                    hint: None,
                    danger: false,
                    enabled: true,
                    action: menu::ContextAction::ShowLogs(id.clone()),
                });
                raw.push(menu::Entry::Action {
                    label: "Investigate in Assistant".into(),
                    hint: None,
                    danger: false,
                    enabled: true,
                    action: menu::ContextAction::Investigate(id.clone()),
                });
                raw.push(menu::Entry::Action {
                    label: "Scan vulnerabilities".into(),
                    hint: None,
                    danger: false,
                    enabled: self.security.is_available()
                        && security::scannable_label(&self.store, &id).is_some(),
                    action: menu::ContextAction::ScanSecurity(id.clone()),
                });
                if self.has_definition(&id) {
                    raw.push(menu::Entry::Action {
                        label: "Show in Compose".into(),
                        hint: None,
                        danger: false,
                        enabled: true,
                        action: menu::ContextAction::ShowDefinition(id.clone()),
                    });
                }
                if !self.service_diffs(&id).is_empty() {
                    raw.push(menu::Entry::Action {
                        label: "View live diff".into(),
                        hint: None,
                        danger: false,
                        enabled: true,
                        action: menu::ContextAction::ShowDiff(id.clone()),
                    });
                }
                if let Some(svc) = self.compose_service_for(&id) {
                    raw.push(menu::Entry::Action {
                        label: format!("Recreate {svc}"),
                        hint: dirty.then(|| "save first".into()),
                        danger: false,
                        enabled: actions_enabled && !compose_busy,
                        action: menu::ContextAction::RecreateService(svc),
                    });
                }
                raw.push(menu::Entry::Separator);
                raw.push(menu::Entry::Action {
                    label: "Copy name".into(),
                    hint: None,
                    danger: false,
                    enabled: true,
                    action: menu::ContextAction::Copy("name".into(), snap.name.clone()),
                });
                if let Some(image) = snap.detail["image"].as_str().filter(|s| !s.is_empty()) {
                    raw.push(menu::Entry::Action {
                        label: "Copy image".into(),
                        hint: None,
                        danger: false,
                        enabled: true,
                        action: menu::ContextAction::Copy("image".into(), image.to_owned()),
                    });
                }
                if self.resource_forms.is_some() {
                    raw.push(menu::Entry::Action {
                        label: "Connect to network…".into(),
                        hint: None,
                        danger: false,
                        enabled: lifecycle_enabled && !lifecycle_busy,
                        action: menu::ContextAction::ConnectNetwork(id.clone()),
                    });
                    for name in resources::container_networks(&snap)
                        .into_iter()
                        .filter(|n| !matches!(n.as_str(), "host" | "none"))
                    {
                        let Some(network) = resource_forms::network_id(&self.store, &snap, &name)
                        else {
                            continue;
                        };
                        raw.push(menu::Entry::Action {
                            label: format!("Disconnect from {name}"),
                            hint: None,
                            danger: false,
                            enabled: lifecycle_enabled && !lifecycle_busy,
                            action: menu::ContextAction::DisconnectNetwork(network, id.clone()),
                        });
                    }
                }
                if let Some(req) = lifecycle::request(lifecycle::Action::Remove, &self.store, &snap)
                {
                    raw.push(menu::Entry::Separator);
                    raw.push(menu::Entry::Action {
                        label: "Remove…".into(),
                        hint: None,
                        danger: true,
                        enabled: lifecycle_enabled && !lifecycle_busy,
                        action: menu::ContextAction::ContainerAction(req),
                    });
                }
            }
            ResourceKind::ComposeService => {
                raw.push(menu::Entry::Action {
                    label: "Show logs".into(),
                    hint: None,
                    danger: false,
                    enabled: true,
                    action: menu::ContextAction::ShowLogs(id.clone()),
                });
                raw.push(menu::Entry::Action {
                    label: "Investigate in Assistant".into(),
                    hint: None,
                    danger: false,
                    enabled: true,
                    action: menu::ContextAction::Investigate(id.clone()),
                });
                raw.push(menu::Entry::Action {
                    label: "Scan vulnerabilities".into(),
                    hint: None,
                    danger: false,
                    enabled: self.security.is_available()
                        && security::scannable_label(&self.store, &id).is_some(),
                    action: menu::ContextAction::ScanSecurity(id.clone()),
                });
                if self.has_definition(&id) {
                    raw.push(menu::Entry::Action {
                        label: "Show in Compose".into(),
                        hint: None,
                        danger: false,
                        enabled: true,
                        action: menu::ContextAction::ShowDefinition(id.clone()),
                    });
                }
                if !self.service_diffs(&id).is_empty() {
                    raw.push(menu::Entry::Action {
                        label: "View live diff".into(),
                        hint: None,
                        danger: false,
                        enabled: true,
                        action: menu::ContextAction::ShowDiff(id.clone()),
                    });
                }
                if let Some(svc) = self.compose_service_for(&id) {
                    raw.push(menu::Entry::Action {
                        label: format!("Recreate {svc}"),
                        hint: dirty.then(|| "save first".into()),
                        danger: false,
                        enabled: actions_enabled && !compose_busy,
                        action: menu::ContextAction::RecreateService(svc),
                    });
                }
                if let Some(collapsed) = self.tree.is_collapsed(&id) {
                    raw.push(menu::Entry::Action {
                        label: if collapsed { "Expand" } else { "Collapse" }.into(),
                        hint: None,
                        danger: false,
                        enabled: true,
                        action: menu::ContextAction::ToggleExpand(id.clone()),
                    });
                }
                raw.push(menu::Entry::Separator);
                raw.push(menu::Entry::Action {
                    label: "Copy name".into(),
                    hint: None,
                    danger: false,
                    enabled: true,
                    action: menu::ContextAction::Copy("name".into(), snap.name.clone()),
                });
            }
            ResourceKind::ComposeProject => {
                raw.push(menu::Entry::Action {
                    label: "Show logs".into(),
                    hint: None,
                    danger: false,
                    enabled: true,
                    action: menu::ContextAction::ShowLogs(id.clone()),
                });
                raw.push(menu::Entry::Action {
                    label: "Investigate in Assistant".into(),
                    hint: None,
                    danger: false,
                    enabled: true,
                    action: menu::ContextAction::Investigate(id.clone()),
                });
                raw.push(menu::Entry::Action {
                    label: "Scan vulnerabilities".into(),
                    hint: None,
                    danger: false,
                    enabled: self.security.is_available()
                        && security::scannable_label(&self.store, &id).is_some(),
                    action: menu::ContextAction::ScanSecurity(id.clone()),
                });
                if self.has_definition(&id) {
                    raw.push(menu::Entry::Action {
                        label: "Show in Compose".into(),
                        hint: None,
                        danger: false,
                        enabled: true,
                        action: menu::ContextAction::ShowDefinition(id.clone()),
                    });
                }
                if !self.service_diffs(&id).is_empty() {
                    raw.push(menu::Entry::Action {
                        label: "View live diff".into(),
                        hint: None,
                        danger: false,
                        enabled: true,
                        action: menu::ContextAction::ShowDiff(id.clone()),
                    });
                }
                if self
                    .remote
                    .as_ref()
                    .is_some_and(|r| r.visible() && r.can_reload(&self.store))
                {
                    raw.push(menu::Entry::Action {
                        label: "Reload remote YAML".into(),
                        hint: None,
                        danger: false,
                        enabled: true,
                        action: menu::ContextAction::ReloadYaml,
                    });
                }
                if self
                    .active_compose_controls()
                    .is_some_and(|c| c.project_name() == snap.name)
                {
                    raw.push(menu::Entry::Separator);
                    raw.push(menu::Entry::Action {
                        label: "Compose Up".into(),
                        hint: dirty.then(|| "save first".into()),
                        danger: false,
                        enabled: actions_enabled && !compose_busy,
                        action: menu::ContextAction::ComposeUp,
                    });
                    raw.push(menu::Entry::Action {
                        label: "Compose Pull".into(),
                        hint: dirty.then(|| "save first".into()),
                        danger: false,
                        enabled: actions_enabled && !compose_busy,
                        action: menu::ContextAction::ComposePull,
                    });
                    raw.push(menu::Entry::Action {
                        label: "Compose Start".into(),
                        hint: dirty.then(|| "save first".into()),
                        danger: false,
                        enabled: actions_enabled && !compose_busy,
                        action: menu::ContextAction::ComposeStart,
                    });
                    raw.push(menu::Entry::Action {
                        label: "Compose Stop".into(),
                        hint: dirty.then(|| "save first".into()),
                        danger: false,
                        enabled: actions_enabled && !compose_busy,
                        action: menu::ContextAction::ComposeStop,
                    });
                    raw.push(menu::Entry::Action {
                        label: "Compose Restart".into(),
                        hint: dirty.then(|| "save first".into()),
                        danger: false,
                        enabled: actions_enabled && !compose_busy,
                        action: menu::ContextAction::ComposeRestart,
                    });
                    raw.push(menu::Entry::Action {
                        label: "Compose Down".into(),
                        hint: dirty.then(|| "save first".into()),
                        danger: true,
                        enabled: actions_enabled && !compose_busy,
                        action: menu::ContextAction::ComposeDown,
                    });
                    if self.stacks.is_some() {
                        raw.push(menu::Entry::Action {
                            label: "Remove Stack…".into(),
                            hint: None,
                            danger: true,
                            enabled: !self.is_read_only() && !compose_busy,
                            action: menu::ContextAction::RemoveStack,
                        });
                    }
                }
                if let Some(collapsed) = self.tree.is_collapsed(&id) {
                    raw.push(menu::Entry::Action {
                        label: if collapsed { "Expand" } else { "Collapse" }.into(),
                        hint: None,
                        danger: false,
                        enabled: true,
                        action: menu::ContextAction::ToggleExpand(id.clone()),
                    });
                }
                raw.push(menu::Entry::Separator);
                raw.push(menu::Entry::Action {
                    label: "Copy name".into(),
                    hint: None,
                    danger: false,
                    enabled: true,
                    action: menu::ContextAction::Copy("name".into(), snap.name.clone()),
                });
            }
            ResourceKind::Image | ResourceKind::Volume | ResourceKind::Network => {
                raw.push(menu::Entry::Action {
                    label: "Inspect".into(),
                    hint: None,
                    danger: false,
                    enabled: true,
                    action: menu::ContextAction::Inspect(id.clone()),
                });
                if snap.id.kind == ResourceKind::Image {
                    let tag = resources::repo_tags(&snap).into_iter().next();
                    raw.push(menu::Entry::Action {
                        label: "Run container…".into(),
                        hint: None,
                        danger: false,
                        enabled: lifecycle_enabled && !lifecycle_busy,
                        action: menu::ContextAction::RunImage(id.clone()),
                    });
                    raw.push(menu::Entry::Action {
                        label: "Pull latest".into(),
                        hint: tag.is_none().then(|| "no tag to pull".into()),
                        danger: false,
                        enabled: lifecycle_enabled && !lifecycle_busy && tag.is_some(),
                        action: menu::ContextAction::PullLatest(id.clone()),
                    });
                    raw.push(menu::Entry::Action {
                        label: "Copy as Compose service".into(),
                        hint: None,
                        danger: false,
                        enabled: true,
                        action: menu::ContextAction::Copy(
                            "compose service".into(),
                            image_actions::compose_snippet(tag.as_deref().unwrap_or(&snap.id.key)),
                        ),
                    });
                }
                if snap.id.kind == ResourceKind::Image {
                    raw.push(menu::Entry::Action {
                        label: "Scan vulnerabilities".into(),
                        hint: None,
                        danger: false,
                        enabled: self.security.is_available()
                            && security::scannable_label(&self.store, &id).is_some(),
                        action: menu::ContextAction::ScanSecurity(id.clone()),
                    });
                }
                raw.push(menu::Entry::Separator);
                raw.push(menu::Entry::Action {
                    label: "Copy name".into(),
                    hint: None,
                    danger: false,
                    enabled: true,
                    action: menu::ContextAction::Copy("name".into(), snap.name.clone()),
                });
                if snap.id.kind == ResourceKind::Volume
                    && let Some(mp) = snap.detail["mountpoint"].as_str().filter(|s| !s.is_empty())
                {
                    raw.push(menu::Entry::Action {
                        label: "Copy mountpoint".into(),
                        hint: None,
                        danger: false,
                        enabled: true,
                        action: menu::ContextAction::Copy("mountpoint".into(), mp.to_owned()),
                    });
                }
                if snap.id.kind != ResourceKind::Image
                    && let Some(req) = resources::request_remove(&self.store, &snap)
                {
                    raw.push(menu::Entry::Separator);
                    raw.push(menu::Entry::Action {
                        label: if snap.id.kind == ResourceKind::Volume {
                            "Remove volume…".into()
                        } else {
                            "Remove network…".into()
                        },
                        hint: None,
                        danger: true,
                        enabled: lifecycle_enabled && !lifecycle_busy,
                        action: menu::ContextAction::ResourceAction(req),
                    });
                }
                if snap.id.kind == ResourceKind::Image {
                    raw.push(menu::Entry::Action {
                        label: "Copy image ID".into(),
                        hint: None,
                        danger: false,
                        enabled: true,
                        action: menu::ContextAction::Copy("image ID".into(), snap.id.key.clone()),
                    });
                    if let Some(tag) = resources::repo_tags(&snap).into_iter().next() {
                        raw.push(menu::Entry::Action {
                            label: "Copy tag".into(),
                            hint: None,
                            danger: false,
                            enabled: true,
                            action: menu::ContextAction::Copy("tag".into(), tag),
                        });
                    }
                    if let Some(req) = resources::request_remove(&self.store, &snap) {
                        raw.push(menu::Entry::Separator);
                        raw.push(menu::Entry::Action {
                            label: "Remove image…".into(),
                            hint: None,
                            danger: true,
                            enabled: lifecycle_enabled && !lifecycle_busy,
                            action: menu::ContextAction::ResourceAction(req),
                        });
                    }
                }
            }
            _ => return,
        }

        let mut entries = Vec::with_capacity(raw.len());
        for entry in raw {
            if matches!(entry, menu::Entry::Separator)
                && (entries.is_empty() || matches!(entries.last(), Some(menu::Entry::Separator)))
            {
                continue;
            }
            entries.push(entry);
        }
        if matches!(entries.last(), Some(menu::Entry::Separator)) {
            entries.pop();
        }
        self.menu.open(id, snap.name, pos, entries);
    }

    fn open_pull_modal(&mut self, reference: &str) {
        if !self.lifecycle_enabled() {
            return;
        }
        if let Some(controls) = &mut self.image_actions {
            controls.open_pull(reference);
        }
    }

    fn open_run_modal(&mut self, image: &str) {
        if !self.lifecycle_enabled() {
            return;
        }
        if let Some(controls) = &mut self.image_actions {
            controls.open_run(image);
        }
    }

    /// The first tag of an image, or its ID when it is untagged.
    fn image_reference(&self, id: &ResourceId) -> Option<String> {
        if id.kind != ResourceKind::Image {
            return None;
        }
        let snap = self.store.get(id)?;
        Some(
            resources::repo_tags(&snap)
                .into_iter()
                .next()
                .unwrap_or_else(|| snap.id.key.clone()),
        )
    }

    /// `docker pull` of an image's first tag, opened in the output console.
    fn pull_latest(&mut self, id: &ResourceId) -> Task<Message> {
        if !self.lifecycle_enabled() {
            return Task::none();
        }
        let Some(tag) = self
            .store
            .get(id)
            .and_then(|snap| resources::repo_tags(&snap).into_iter().next())
        else {
            return Task::none();
        };
        let Some(docker) = self.docker.as_ref() else {
            return Task::none();
        };
        match image_actions::dispatch_pull(docker, &self.store, &tag) {
            Ok(info) => self.start_compose_output(info),
            Err(error) => {
                if let Some(controls) = &mut self.image_actions {
                    controls.open_pull_with_error(&tag, error);
                }
                Task::none()
            }
        }
    }

    fn selected_container_action(&self, action: lifecycle::Action) -> bool {
        self.lifecycle_enabled()
            && self
                .selected
                .as_ref()
                .and_then(|id| self.store.get(id))
                .is_some_and(|snap| lifecycle::request(action, &self.store, &snap).is_some())
    }

    /// Opens the lifecycle confirmation for the selected container, never executes it directly.
    fn ask_selected_container(&mut self, action: lifecycle::Action) -> Task<Message> {
        let Some(snap) = self.selected.as_ref().and_then(|id| self.store.get(id)) else {
            return Task::none();
        };
        let Some(req) = lifecycle::request(action, &self.store, &snap) else {
            return Task::none();
        };
        self.show_inspector = true;
        self.prefer_inspector = true;
        self.update(Message::Lifecycle(lifecycle::Message::Ask(req)))
    }

    /// Inspector section for an image: Run, Pull, Remove, Untag links and the confirmation card.
    fn image_inspector<'a>(
        &'a self,
        snapshot: &dockyard_core::ResourceSnapshot,
    ) -> Option<Element<'a, Message>> {
        let resources = self.resources.as_ref()?;
        let id = snapshot.id.clone();
        let untag_id = id.clone();
        let links = image_actions::InspectorLinks {
            run: Message::OpenRun(id.clone()),
            pull: Message::PullLatest(id),
            untag: Box::new(move |tag| Message::UntagAsk(untag_id.clone(), tag)),
        };
        Some(image_actions::inspector_section(
            &self.store,
            snapshot,
            self.lifecycle_enabled(),
            resources,
            Message::Resources,
            links,
        ))
    }

    /// Inspector section for a volume or network: removal, and for networks the connections.
    fn resource_inspector<'a>(
        &'a self,
        snapshot: &dockyard_core::ResourceSnapshot,
    ) -> Option<Element<'a, Message>> {
        let forms = self.resource_forms.as_ref()?;
        let resources = self.resources.as_ref()?;
        let enabled = self.lifecycle_enabled();
        match snapshot.id.kind {
            ResourceKind::Volume => Some(forms.volume_section(
                &self.store,
                snapshot,
                enabled,
                resources,
                Message::Resources,
            )),
            ResourceKind::Network => Some(forms.network_section(
                &self.store,
                snapshot,
                enabled,
                resources,
                Message::Resources,
                Message::ResourceForms,
            )),
            _ => None,
        }
    }

    fn activate_context_action(&mut self, action: menu::ContextAction) -> Task<Message> {
        match action {
            menu::ContextAction::ExecShell(id, version) => {
                self.update(Message::Terminal(terminal::Message::Open(id, version)))
            }
            menu::ContextAction::ContainerAction(req) => {
                self.show_inspector = true;
                self.prefer_inspector = true;
                self.update(Message::Lifecycle(lifecycle::Message::Ask(req)))
            }
            menu::ContextAction::ResourceAction(req) => {
                self.show_inspector = true;
                self.prefer_inspector = true;
                self.update(Message::Resources(resources::Message::Ask(req)))
            }
            menu::ContextAction::EditContainer(id) => self.update(Message::OpenEdit(id)),
            menu::ContextAction::RunImage(id) => {
                if let Some(image) = self.image_reference(&id) {
                    self.open_run_modal(&image);
                }
                Task::none()
            }
            menu::ContextAction::PullLatest(id) => self.pull_latest(&id),
            menu::ContextAction::ConnectNetwork(container) => self.update(Message::ResourceForms(
                resource_forms::Message::OpenConnectContainer(container),
            )),
            menu::ContextAction::DisconnectNetwork(network, container) => self.update(
                Message::ResourceForms(resource_forms::Message::AskDisconnect(network, container)),
            ),
            menu::ContextAction::Investigate(id) => self.investigate_target(Some(id), None),
            menu::ContextAction::ShowLogs(id) => {
                if let Some(tabs) = &mut self.terminals {
                    tabs.show_logs();
                }
                self.logs.select(&self.store, Some(&id));
                self.show_logs = true;
                self.show_problems = false;
                self.show_compose_output = false;
                self.show_host_terminal = false;
                Task::none()
            }
            menu::ContextAction::ScanSecurity(id) => self.open_and_scan_resource(id, true),
            menu::ContextAction::ShowDefinition(id) => self.update(Message::ShowDefinition(id)),
            menu::ContextAction::ShowDiff(id) => self.update(Message::ShowDiff(Some(id))),
            menu::ContextAction::RecreateService(svc) => {
                self.update(Message::Compose(compose::Message::Recreate(svc)))
            }
            menu::ContextAction::ComposeUp => self.update(Message::Compose(compose::Message::Up)),
            menu::ContextAction::ComposePull => {
                self.update(Message::Compose(compose::Message::Pull))
            }
            menu::ContextAction::ComposeStart => {
                self.update(Message::Compose(compose::Message::Start))
            }
            menu::ContextAction::ComposeStop => {
                self.update(Message::Compose(compose::Message::Stop))
            }
            menu::ContextAction::ComposeRestart => {
                self.update(Message::Compose(compose::Message::Restart))
            }
            menu::ContextAction::ComposeDown => {
                self.update(Message::Compose(compose::Message::Down))
            }
            menu::ContextAction::RemoveStack => {
                self.update(Message::Stacks(stacks::Message::OpenRemoveModal))
            }
            menu::ContextAction::ReloadYaml => self.update(Message::Reload),
            menu::ContextAction::ToggleExpand(id) => {
                self.tree.toggle_resource(&id);
                Task::none()
            }
            menu::ContextAction::Inspect(id) => {
                self.show_inspector = true;
                self.prefer_inspector = true;
                self.select(id, false)
            }
            menu::ContextAction::Copy(label, value) => {
                self.update(Message::CopyField(label, value))
            }
        }
    }

    fn open_security_panel(&mut self) {
        self.show_logs = true;
        self.show_security = true;
        self.show_problems = false;
        self.show_compose_output = false;
        self.show_host_terminal = false;
        if let Some(tabs) = &mut self.terminals {
            tabs.show_logs();
        }
    }

    fn open_and_scan_resource(&mut self, id: ResourceId, force: bool) -> Task<Message> {
        self.open_security_panel();
        self.update(Message::Security(security::Message::ScanResource(
            id, force,
        )))
    }

    fn save_active_file(&mut self) {
        if self.is_read_only()
            || self
                .active_compose_controls()
                .is_some_and(compose::Controls::busy)
        {
            return;
        }
        if let (Some(save), Some(editor)) = (self.active_local_save().cloned(), &mut self.editor) {
            let active = editor.active_tab();
            if !editor.active_dirty() {
                return;
            }
            match save(editor.active_text()) {
                Ok(()) => {
                    editor.mark_tab_saved(active);
                    editor.refresh(&self.store, &self.backend);
                    self.save_error = None;
                    if editor.local_dockerfile().is_some() {
                        self.notice = Some(resource_forms::Notice::new("Saved Dockerfile", false));
                    } else if let Some(controls) = &mut self.controls {
                        controls.saved();
                    }
                }
                Err(error) => {
                    if editor.local_dockerfile().is_some() {
                        self.notice = Some(resource_forms::Notice::new(
                            format!("Could not save Dockerfile · {error}"),
                            true,
                        ));
                    } else if let Some(controls) = &mut self.controls {
                        controls.save_failed(error);
                    } else {
                        self.save_error = Some(error);
                    }
                }
            }
            return;
        }
        if let Some(remote) = &mut self.remote {
            remote.save_active(&self.store);
        }
    }

    fn apply_switched_backend(&mut self, switched: connections::SwitchedBackend) -> Task<Message> {
        if let Some(browser) = self.files.take() {
            browser.cancel(&self.store);
        }
        if let Some(pending) = self.pending_stack_op.take() {
            let cmd_id = match pending {
                PendingStackOp::CreateRemote { id, .. }
                | PendingStackOp::CreateRemoteSibling { id, .. }
                | PendingStackOp::RemoveRemote { id, .. }
                | PendingStackOp::RemoveLocalAfterDown { id, .. } => id,
            };
            self.store.forget_command_output(cmd_id);
        }
        if let Some(mgr) = &mut self.stacks {
            mgr.close_dropdown();
            mgr.remote_create_done(Err("Switched connection".into()));
            mgr.remote_remove_done(Err("Switched connection".into()));
        }
        self.menu.close();
        self.search.close();
        self.dismiss_editor_hover();
        self.save_error = None;

        let prod = switched.profile.production;
        let fake = switched.docker.fake;
        self.assistant.clear();
        self.assistant_selected = false;
        self.backend = switched.backend;
        self.endpoint = Some(switched.docker.endpoint.clone());
        self.fake = fake;
        self.remote_compose_enabled = switched.remote_compose;
        self.active_profile = Some(switched.profile);
        let mut terminals = terminal::Tabs::new(switched.docker.clone());
        terminals.set_shell(&self.settings.exec.default_shell);
        terminals.set_user(self.settings.exec.user.as_deref());
        self.terminals = Some(terminals);
        let mut lc = lifecycle::Controls::new(switched.docker.clone());
        lc.set_production(prod);
        self.lifecycle = Some(lc);
        let mut rc = resources::Controls::new(switched.docker.clone());
        rc.set_production(prod);
        self.resources = Some(rc);
        if let Some(controls) = &mut self.image_actions {
            controls.update(image_actions::Message::Close, &self.store, false);
        }
        self.image_actions = Some(image_actions::Controls::new(switched.docker.clone()));
        self.resource_forms = Some(resource_forms::Controls::new(
            switched.docker.clone(),
            self.backend.clone(),
        ));
        let mut pc = prune::Controls::new(switched.docker.clone());
        pc.set_production(prod);
        self.prune = Some(pc);
        self.notice = None;
        self.docker = Some(switched.docker.clone());
        self.compose_output = Default::default();
        self.show_compose_output = false;
        self.show_security = false;
        self.show_host_terminal = false;
        self.assistant.clear();
        self.security.reset();
        self.latest_cache.clear();
        self.latest_in_flight.clear();
        self.latest_failed.clear();
        self.selected = None;
        self.labels_expanded = false;
        self.focus_target = None;
        self.counts = Default::default();
        self.diagnostics = Default::default();
        self.logs = Default::default();
        self.tree = Default::default();

        self.remote = if self.editor.is_none() && switched.remote_compose {
            self.remote_provider.map(|provider| {
                let mut r = remote::Preview::new(switched.docker.clone(), provider);
                r.set_production(prod);
                r
            })
        } else {
            None
        };

        if self.editor.is_some() {
            self.controls = switched.compose_actions.map(|a| {
                let mut c = compose::Controls::new(a.project, a.commands, fake);
                c.set_production(prod);
                c
            });
            if let Some(editor) = &mut self.editor {
                editor.refresh(&self.store, &self.backend);
            }
        } else {
            self.controls = None;
        }

        let host_task = self
            .host_terminal
            .set_context(
                self.host_terminal_context(),
                self.tool_visible(Tab::HostTerminal),
            )
            .map(Message::HostTerminal);

        Task::batch([
            Task::done(Message::Refresh {
                resources: true,
                logs: true,
                stats: false,
            }),
            host_task,
        ])
    }

    fn apply_opened_local_stack(
        &mut self,
        opened: stacks::OpenedLocalStack,
        start_after_create: bool,
    ) -> Task<Message> {
        let mut files = vec![(opened.compose.name, opened.compose.source)];
        let mut saves = vec![opened.compose.save];
        for extra in opened.compose.extra_files {
            files.push((extra.name, extra.source));
            saves.push(extra.save);
        }
        let mut editor = editor::Editor::local_files(files, opened.providers);
        editor.refresh(&self.store, &self.backend);
        self.editor = Some(editor);
        self.saves = saves;
        self.save_error = None;
        self.remote = None;
        self.local_stack = Some(LocalStackInfo {
            project_name: opened.project_name,
            workdir: opened.workdir,
            files: opened.tracked_files,
        });
        let prod = self.is_production();
        let fake = self.fake;
        self.controls = opened.actions.map(|a| {
            let mut c = compose::Controls::new(a.project, a.commands, fake);
            c.set_production(prod);
            c
        });
        self.prefer_inspector = false;
        let host_task = self
            .host_terminal
            .set_context(
                self.host_terminal_context(),
                self.tool_visible(Tab::HostTerminal),
            )
            .map(Message::HostTerminal);
        let mut task = Task::batch([
            self.focus_editor_task(),
            self.check_editor_latest(),
            host_task,
        ]);
        if start_after_create
            && self.actions_enabled()
            && let Some(controls) = &mut self.controls
            && let Some(run) = controls.dispatch_up_now(&self.store)
        {
            let out_task = self.start_compose_output(run);
            task = Task::batch([task, out_task]);
        }
        task
    }

    fn close_local_stack(&mut self) {
        self.editor = None;
        self.saves.clear();
        self.save_error = None;
        self.controls = None;
        self.local_stack = None;
        let _ = self.host_terminal.set_context(
            self.host_terminal_context(),
            self.tool_visible(Tab::HostTerminal),
        );
        if self.remote_compose_enabled
            && let Some(docker) = &self.docker
            && let Some(provider) = self.remote_provider
        {
            let mut r = remote::Preview::new(docker.clone(), provider);
            r.set_production(self.is_production());
            self.remote = Some(r);
        }
    }

    fn start_compose_output(&mut self, run: crate::compose_output::RunInfo) -> Task<Message> {
        let task = self.compose_output.start(&self.store, run);
        self.show_logs = true;
        self.show_problems = false;
        self.show_security = false;
        self.show_compose_output = true;
        self.show_host_terminal = false;
        if let Some(tabs) = &mut self.terminals {
            tabs.show_logs();
        }
        task.map(Message::ComposeOutput)
    }

    fn open_or_create_sibling(&mut self, kind: stacks::SiblingKind) -> Task<Message> {
        let filename = kind.filename();
        let read_only = self.is_read_only();
        let production = self.is_production();
        let pending_busy = self.pending_stack_op.is_some();
        let matches_kind = |name: &str| {
            let base = name.rsplit('/').next().unwrap_or(name);
            match kind {
                stacks::SiblingKind::Env => base == ".env" || base.ends_with(".env"),
                stacks::SiblingKind::OverrideYaml => OVERRIDE_COMPOSE_FILENAMES.contains(&base),
            }
        };

        if let Some(editor) = &mut self.editor
            && self.local_stack.is_some()
        {
            if editor.select_tab_matching(matches_kind).is_some() {
                self.prefer_inspector = false;
                return self.focus_editor_task();
            }
            if read_only {
                return Task::none();
            }
            let Some(local) = self.local_stack.as_mut() else {
                return Task::none();
            };
            let Some(mgr) = &self.stacks else {
                return Task::none();
            };
            match mgr.create_sibling(
                local.workdir.clone(),
                filename.to_owned(),
                kind.default_content(),
            ) {
                Ok(created) => {
                    editor.add_tab(
                        created.file.name,
                        created.file.source,
                        &self.store,
                        &self.backend,
                    );
                    self.saves.push(created.file.save);
                    if !local.files.contains(&created.path) {
                        local.files.push(created.path);
                    }
                    if let Some(actions) = created.actions {
                        let mut c =
                            compose::Controls::new(actions.project, actions.commands, self.fake);
                        c.set_production(production);
                        self.controls = Some(c);
                    }
                    self.save_error = None;
                    self.prefer_inspector = false;
                    return self.focus_editor_task();
                }
                Err(err) => {
                    self.save_error = Some(err);
                }
            }
            return Task::none();
        }

        if let Some(remote) = &mut self.remote {
            if remote.select_tab_matching(matches_kind) {
                self.prefer_inspector = false;
                return self.focus_editor_task();
            }
            if read_only || pending_busy {
                return Task::none();
            }
            let Some((project_id, _, _)) = remote.active_project() else {
                return Task::none();
            };
            let Some(docker) = &self.docker else {
                return Task::none();
            };
            let cmd_id = crate::next_command_id();
            let env = CommandEnvelope {
                id: cmd_id,
                cmd: Command::CreateRemoteStackFile(RemoteStackFile {
                    project: project_id.clone(),
                    filename: filename.to_owned(),
                    content: kind.default_content(),
                }),
            };
            if let Err(err) = docker.commands.try_send(env) {
                self.save_error = Some(format!("Could not create remote {filename} · {err}"));
            } else {
                self.pending_stack_op = Some(PendingStackOp::CreateRemoteSibling {
                    id: cmd_id,
                    filename: filename.to_owned(),
                });
                self.save_error = None;
            }
        }
        Task::none()
    }

    fn refresh_pending_stack_op(&mut self) {
        let Some(pending) = &self.pending_stack_op else {
            return;
        };
        let cmd_id = match pending {
            PendingStackOp::CreateRemote { id, .. }
            | PendingStackOp::CreateRemoteSibling { id, .. }
            | PendingStackOp::RemoveRemote { id, .. }
            | PendingStackOp::RemoveLocalAfterDown { id, .. } => *id,
        };
        let Some(result) = self.store.command_result(cmd_id) else {
            return;
        };
        let pending = self.pending_stack_op.take().unwrap();
        match pending {
            PendingStackOp::CreateRemote {
                id,
                project,
                start_after_create,
            } => {
                if !start_after_create {
                    self.store.forget_command_output(id);
                }
                match result {
                    Ok(()) => {
                        if let Some(mgr) = &mut self.stacks {
                            mgr.remote_create_done(Ok(()));
                        }
                        if start_after_create {
                            self.focus_target = Some(compose::Focus::Project(project));
                        }
                    }
                    Err(err) => {
                        if let Some(mgr) = &mut self.stacks {
                            mgr.remote_create_done(Err(err.to_string()));
                        }
                    }
                }
            }
            PendingStackOp::CreateRemoteSibling { filename, .. } => match result {
                Ok(()) => {
                    if let Some(remote) = &mut self.remote {
                        remote.reload(&self.store);
                    }
                }
                Err(err) => {
                    self.save_error = Some(format!("Could not create {filename} · {err}"));
                }
            },
            PendingStackOp::RemoveRemote { project_id, .. } => match result {
                Ok(()) => {
                    if let Some(remote) = &mut self.remote {
                        remote.close_project(&self.store, &project_id);
                    }
                    if let Some(mgr) = &mut self.stacks {
                        mgr.remote_remove_done(Ok(()));
                    }
                }
                Err(err) => {
                    if let Some(mgr) = &mut self.stacks {
                        mgr.remote_remove_done(Err(err.to_string()));
                    }
                }
            },
            PendingStackOp::RemoveLocalAfterDown { workdir, files, .. } => match result {
                Ok(()) => {
                    if let Some(mgr) = &mut self.stacks {
                        match mgr.remove_local_stack(workdir, files) {
                            Ok(()) => self.close_local_stack(),
                            Err(err) => mgr.remote_remove_done(Err(err)),
                        }
                    }
                }
                Err(err) => {
                    if let Some(mgr) = &mut self.stacks {
                        mgr.remote_remove_done(Err(format!(
                            "Compose down failed before removal: {err}"
                        )));
                    }
                }
            },
        }
    }

    fn update(&mut self, msg: Message) -> Task<Message> {
        let task = self.apply_update(msg);
        self.sync_settings();
        task
    }

    /// Applies persisted layout and preferences. `path` receives later changes when set.
    fn apply_settings(&mut self, settings: Settings, path: Option<PathBuf>) {
        let layout = &settings.layout;
        self.show_tree = layout.left_visible;
        self.show_inspector = layout.inspector_visible;
        self.show_logs = layout.bottom_visible;
        let defaults = PanelSizes::default();
        self.panels = PanelSizes {
            tree: layout.left_width.unwrap_or(defaults.tree),
            inspector: layout.inspector_width.unwrap_or(defaults.inspector),
            bottom: layout.bottom_height.unwrap_or(defaults.bottom),
        };
        self.window = restored_window_size(&settings.window);
        self.apply_runtime_settings(&settings);
        self.settings = settings;
        self.settings_path = path;
        self.settings_dirty = false;
    }

    /// Applies preferences that widgets read directly: log display, exec shell and the
    /// editor, registry and safety gates.
    fn apply_runtime_settings(&mut self, settings: &Settings) {
        prefs::apply(settings);
        crate::set_log_tail(settings.logs.tail);
        self.logs
            .set_display(settings.logs.wrap, settings.logs.timestamps);
        if let Some(terminals) = &mut self.terminals {
            terminals.set_shell(&settings.exec.default_shell);
            terminals.set_user(settings.exec.user.as_deref());
        }
    }

    /// Takes the preferences chosen in the Settings dialog. Layout and window state stay as
    /// they are, because the dialog does not edit them.
    fn commit_settings(&mut self, mut next: Settings) {
        next.version = self.settings.version;
        next.layout = self.settings.layout.clone();
        next.window = self.settings.window.clone();
        self.apply_runtime_settings(&next);
        self.replace_settings(next);
    }

    /// Edits one setting in place, marking settings dirty only when a value changes.
    fn change_settings(&mut self, change: impl FnOnce(&mut Settings)) {
        let mut next = self.settings.clone();
        change(&mut next);
        self.replace_settings(next);
    }

    fn replace_settings(&mut self, next: Settings) {
        if next != self.settings {
            self.settings = next;
            self.settings_dirty = true;
        }
    }

    /// Current settings, including layout changes made since startup.
    #[cfg_attr(not(test), allow(dead_code))]
    fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Mirrors layout and window state into `settings`, marking it dirty when it changes.
    fn sync_settings(&mut self) {
        let mut next = self.settings.clone();
        next.layout.left_visible = self.show_tree;
        next.layout.left_width = Some(self.panels.tree);
        next.layout.inspector_visible = self.show_inspector;
        next.layout.inspector_width = Some(self.panels.inspector);
        next.layout.bottom_visible = self.show_logs;
        next.layout.bottom_height = Some(self.panels.bottom);
        if self.window.width > 0. && self.window.height > 0. {
            next.window.width = self.window.width;
            next.window.height = self.window.height;
        }
        if let Some(origin) = self.dock.origin {
            next.window.x = Some(origin.x);
            next.window.y = Some(origin.y);
        }
        if next != self.settings {
            self.settings = next;
            self.settings_dirty = true;
        }
    }

    /// Saves pending changes. Without a path the changes stay in memory.
    fn flush_settings(&mut self) {
        self.sync_settings();
        if !self.settings_dirty {
            return;
        }
        self.settings_dirty = false;
        let Some(path) = self.settings_path.clone() else {
            return;
        };
        if let Err(err) = self.settings.save_to(&path) {
            tracing::warn!(%err, "saving settings failed");
        }
    }

    fn apply_update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::SettingsTick => self.flush_settings(),
            Message::OpenSettings => {
                self.menu.close();
                self.search.close();
                self.settings_modal
                    .open(&self.settings, self.is_production());
            }
            Message::SettingsModal(msg) => match self.settings_modal.update(msg) {
                Some(settings_modal::Outcome::Apply(settings)) => self.commit_settings(settings),
                Some(settings_modal::Outcome::ManageConnections) => {
                    return self.update(Message::Connections(connections::Message::OpenModal));
                }
                Some(settings_modal::Outcome::OpenAssistant) => {
                    self.assistant_selected = true;
                    return self.update(Message::Assistant(assistant::Action::Settings));
                }
                None => {}
            },
            Message::WindowKey(id, key, physical_key, modifiers, captured) => {
                if id == self.dock.main
                    || (self.dock.is_logs_window(id) && self.logs.is_picker_open())
                {
                    return self.update(Message::Key {
                        key,
                        physical_key,
                        modifiers,
                        captured,
                    });
                }
            }
            Message::Window(id, event) => return self.window_event(id, event),
            Message::Place(t, p) => return self.place_tool(t, p),
            Message::PressTab(t) => {
                return self.drag_tab(t, dock::Gesture::Start(self.dock.press.get()));
            }
            Message::TabMenu(t) => self.dock.menu = Some((t, self.dock.press.get())),
            Message::CancelTab => {
                self.dock.menu = None;
                self.dock.drag = None;
            }
            Message::DragTab(t, e) => return self.drag_tab(t, e),
            Message::ResizeDock(i, d) => self.resize_dock(i, d),
            Message::ResizeTools(e) => self.dock.grid.resize(e.split, e.ratio),
            Message::Resize(size) => {
                self.window = size;
                self.menu.close();
                self.dismiss_editor_hover();
            }
            #[cfg(target_os = "macos")]
            Message::DragWindow => return iced::window::drag(self.dock.main),
            #[cfg(target_os = "macos")]
            Message::ZoomWindow => {
                return iced::window::toggle_maximize(self.dock.main);
            }
            Message::DragSplit(split, delta) => {
                self.dismiss_editor_hover();
                self.drag_split(split, delta);
            }
            Message::SelectAssistant(selected) => self.assistant_selected = selected,
            Message::InvestigateAssistant(kind) => return self.begin_investigation(Some(kind)),
            Message::Assistant(action) => return self.assistant_update(action),
            Message::SwitchPane => self.prefer_inspector = !self.prefer_inspector,
            Message::Reload => {
                if let Some(remote) = &mut self.remote {
                    remote.reload(&self.store);
                    self.prefer_inspector = false;
                }
            }
            Message::Navigate(id) => return self.select(id, true),
            Message::NextStatus(group) => {
                let ids = &self.counts[group];
                if !ids.is_empty() {
                    let index = ids
                        .iter()
                        .position(|id| Some(id) == self.selected.as_ref())
                        .map_or(0, |i| (i + 1) % ids.len());
                    let id = ids[index].clone();
                    self.show_inspector = true;
                    self.prefer_inspector = true;
                    self.show_tree = true;
                    self.show_logs = true;
                    self.show_problems = false;
                    self.show_security = false;
                    self.show_compose_output = false;
                    self.show_host_terminal = false;
                    if let Some(tabs) = &mut self.terminals {
                        tabs.show_logs();
                    }
                    return self.select(id, true);
                }
            }
            Message::Logs(logs::Message::Problems) => {
                self.logs.close_picker();
                self.show_problems = true;
                self.show_security = false;
                self.show_logs = true;
                self.show_compose_output = false;
                self.show_host_terminal = false;
            }
            Message::ScanSecurityTarget(id, force) => {
                return self.open_and_scan_resource(id, force);
            }
            Message::ViewSecurityTarget(target_id) => {
                self.open_security_panel();
                if let Some(id) = target_id {
                    let _ = self.update(Message::Security(security::Message::Select(id)));
                }
            }
            Message::Security(msg) => {
                let (action, report) = self.security.update(msg, &self.store, &self.backend);
                if let Some(report) = report {
                    self.diagnostics.set_security_report(&report);
                    self.diagnostics
                        .refresh(&self.store, &self.backend, jiff::Timestamp::now());
                    self.tree
                        .refresh(&self.store, &self.backend, &self.diagnostics);
                }
                match action {
                    security::Action::None => {}
                    security::Action::Task(task) => return task.map(Message::Security),
                    security::Action::ApplyUpdate {
                        container_id,
                        suggested_tag,
                    } => {
                        if self.is_read_only() {
                            self.security
                                .set_notice("Connection is read-only — cannot edit Compose.", true);
                            return Task::none();
                        }
                        let Some((service, project)) =
                            self.container_service_and_project(&container_id)
                        else {
                            self.security.set_notice(
                                "This container is not managed by an open Compose stack.",
                                true,
                            );
                            return Task::none();
                        };
                        if let Some(editor) = &mut self.editor
                            && let Some((msg, task)) = editor.apply_service_image_tag(
                                &service,
                                project.as_deref(),
                                &suggested_tag,
                                &self.store,
                                &self.backend,
                            )
                        {
                            self.prefer_inspector = false;
                            self.security.set_notice(msg, false);
                            return task.map(Message::Editor);
                        }
                        if let Some(remote) = &mut self.remote
                            && let Some((msg, task)) = remote.apply_service_image_tag(
                                &service,
                                project.as_deref(),
                                &suggested_tag,
                                &self.store,
                            )
                        {
                            self.prefer_inspector = false;
                            self.security.set_notice(msg, false);
                            return task.map(Message::Remote);
                        }
                        self.security.set_notice(
                            "Open this service's writable Compose file to apply updates.",
                            true,
                        );
                    }
                    security::Action::OpenInCompose(id) => {
                        if let Some(task) = self.jump_to_definition(&id) {
                            return task;
                        }
                        if self.remote.is_some() {
                            self.prefer_inspector = false;
                            return self.select(id, false);
                        }
                        self.security.set_notice(
                            "Open the Compose file for this stack from the Stacks menu.",
                            false,
                        );
                    }
                    security::Action::BrowseTags(image_ref) => {
                        let local_ctx = self
                            .selected
                            .as_ref()
                            .and_then(|id| self.store.get(id))
                            .filter(|s| s.id.kind == ResourceKind::Container)
                            .map(|c| {
                                dockyard_editor::local_image_context_for_container(&self.store, &c)
                            })
                            .filter(|c| !c.is_empty());
                        if let Some(editor) = &mut self.editor {
                            self.prefer_inspector = false;
                            return editor
                                .open_standalone_image_tags(
                                    image_ref,
                                    local_ctx,
                                    &self.store,
                                    &self.backend,
                                )
                                .map(Message::Editor);
                        }
                        if let Some(remote) = &mut self.remote
                            && let Some(task) =
                                remote.open_standalone_image_tags(image_ref, local_ctx, &self.store)
                        {
                            self.prefer_inspector = false;
                            return task.map(Message::Remote);
                        }
                    }
                    security::Action::InspectContainer(id) => {
                        self.show_inspector = true;
                        self.prefer_inspector = true;
                        return self.select(id, true);
                    }
                    security::Action::CopyText(value) => {
                        return clipboard::write(value);
                    }
                }
            }
            Message::Problems(problems::Message::Investigate(item)) => match item.target {
                problems::Target::Container(id) => return self.investigate_problem(id, item.title),
                problems::Target::File(index) => return self.explain_diagnostic(index, item.title),
            },
            Message::Problems(problems::Message::Open(problems::Target::Container(id))) => {
                self.show_inspector = true;
                self.prefer_inspector = true;
                return self.select(id, true);
            }
            Message::Problems(problems::Message::Open(problems::Target::File(index))) => {
                if self.editor.is_some() {
                    self.prefer_inspector = false;
                    return self.update(Message::Editor(editor::Message::Problem(index)));
                }
                if let Some(remote) = &mut self.remote
                    && let Some(task) = remote.focus_problem(index, &self.store)
                {
                    self.prefer_inspector = false;
                    return task.map(Message::Remote);
                }
            }

            Message::Terminal(msg) => {
                let enabled = self.lifecycle_enabled()
                    && !self
                        .lifecycle
                        .as_ref()
                        .is_some_and(lifecycle::Controls::busy);
                if let Some(tabs) = &mut self.terminals {
                    if matches!(
                        msg,
                        terminal::Message::Open(..) | terminal::Message::OpenWith { .. }
                    ) {
                        self.show_logs = true;
                        self.show_problems = false;
                        self.show_security = false;
                        self.show_compose_output = false;
                        self.show_host_terminal = false;
                    }
                    tabs.update(msg, &self.store, self.selected.as_ref(), enabled);
                }
            }
            Message::HostTerminal(msg) => {
                return self.host_terminal.update(msg).map(Message::HostTerminal);
            }
            Message::Lifecycle(msg) => {
                let enabled = self.lifecycle_enabled();
                if let Some(controls) = &mut self.lifecycle {
                    controls.update(msg, &self.store, self.selected.as_ref(), enabled);
                }
            }
            Message::Resources(msg) => {
                let enabled = self.lifecycle_enabled();
                if let Some(controls) = &mut self.resources {
                    controls.update(msg, &self.store, self.selected.as_ref(), enabled);
                }
            }
            Message::ImageActions(msg) => {
                let enabled = self.lifecycle_enabled();
                let outcome = match &mut self.image_actions {
                    Some(controls) => controls.update(msg, &self.store, enabled),
                    None => image_actions::Outcome::None,
                };
                match outcome {
                    image_actions::Outcome::Started(info) => {
                        return self.start_compose_output(info);
                    }
                    image_actions::Outcome::Copy(text) => {
                        self.copied = Some(("compose service".into(), std::time::Instant::now()));
                        return clipboard::write(text);
                    }
                    image_actions::Outcome::None => {}
                }
            }
            Message::ResourceForms(msg) => {
                let enabled = self.lifecycle_enabled();
                let notice = match &mut self.resource_forms {
                    Some(controls) => controls.update(msg, &self.store, enabled),
                    None => None,
                };
                if let Some(notice) = notice {
                    self.notice = Some(notice);
                }
            }
            Message::Prune(msg) => {
                let enabled = self.lifecycle_enabled();
                let outcome = match &mut self.prune {
                    Some(controls) => controls.update(msg, &self.store, enabled),
                    None => prune::Outcome::None,
                };
                match outcome {
                    prune::Outcome::Started(info) => return self.start_compose_output(info),
                    prune::Outcome::Notice(notice) => self.notice = Some(notice),
                    prune::Outcome::None => {}
                }
            }
            Message::OpenPrune => {
                if self.prune_available()
                    && let Some(controls) = &mut self.prune
                {
                    controls.open(&self.store);
                }
            }
            Message::OpenEdit(id) => {
                let production = self.is_production();
                if self.lifecycle_enabled()
                    && id.backend == self.backend
                    && !self
                        .lifecycle
                        .as_ref()
                        .is_some_and(lifecycle::Controls::busy)
                    && let Some(snap) = self.store.get(&id)
                    && let Some(controls) = &mut self.image_actions
                {
                    controls.open_edit(&snap, &self.store, production);
                }
            }
            Message::OpenRun(id) => {
                if let Some(image) = self.image_reference(&id) {
                    self.open_run_modal(&image);
                }
            }
            Message::PullLatest(id) => return self.pull_latest(&id),
            Message::UntagAsk(id, tag) => {
                if let Some(snap) = self.store.get(&id)
                    && let Some(req) = resources::request_untag(&self.store, &snap, &tag)
                {
                    self.show_inspector = true;
                    self.prefer_inspector = true;
                    return self.update(Message::Resources(resources::Message::Ask(req)));
                }
            }
            Message::OpenContainerFiles(id) => {
                if !matches!(
                    self.store.connection(&self.backend),
                    Some(ConnState::Connected { .. })
                ) {
                    return Task::none();
                }
                let Some(snapshot) = (id.kind == ResourceKind::Container)
                    .then(|| self.store.get(&id))
                    .flatten()
                else {
                    return Task::none();
                };
                let Some(docker) = self.docker.clone() else {
                    return Task::none();
                };
                if let Some(previous) = self.files.take() {
                    previous.cancel(&self.store);
                }
                self.dismiss_editor_hover();
                self.menu.close();
                if let Some(stacks) = &mut self.stacks {
                    stacks.close_dropdown();
                }
                if self.search.open {
                    self.search.close();
                }
                self.files = Some(files::Browser::open(&self.store, docker, id, snapshot.name));
                // Focusing an unmatchable id clears focus from the editor behind the modal.
                return operation::focus(iced::widget::Id::unique());
            }
            Message::Files(msg) => {
                if matches!(msg, files::Message::Close) {
                    return self.close_files();
                }
                if self.files.is_some() && !self.files_usable() {
                    return self.close_files();
                }
                if matches!(msg, files::Message::Attach) {
                    if let Some(data) = self.files.as_ref().and_then(files::Browser::attachment) {
                        let close = self.close_files();
                        return Task::batch([close, self.attach_file(data)]);
                    }
                    return Task::none();
                }
                if let Some(browser) = &mut self.files {
                    return browser.update(msg, &self.store).map(Message::Files);
                }
            }
            Message::Connections(msg) => {
                if matches!(
                    msg,
                    connections::Message::ToggleDropdown | connections::Message::OpenModal
                ) {
                    self.menu.close();
                    self.search.close();
                    self.dismiss_editor_hover();
                    if let Some(stacks) = &mut self.stacks {
                        stacks.close_dropdown();
                    }
                }
                let dirty = self.active_compose_dirty();
                if let Some(mgr) = &mut self.connections {
                    let (outcome, task) = mgr.update(msg, dirty);
                    let conn_task = task.map(Message::Connections);
                    return match outcome {
                        connections::Outcome::None => conn_task,
                        connections::Outcome::Switched(switched) => {
                            Task::batch([self.apply_switched_backend(switched), conn_task])
                        }
                        connections::Outcome::ActiveMetadataUpdated(profile) => {
                            if let Some(controls) = &mut self.image_actions {
                                controls.update(image_actions::Message::Close, &self.store, false);
                            }
                            let prod = profile.production;
                            self.active_profile = Some(profile);
                            if let Some(lc) = &mut self.lifecycle {
                                lc.set_production(prod);
                            }
                            if let Some(rc) = &mut self.resources {
                                rc.set_production(prod);
                            }
                            if let Some(ctrl) = &mut self.controls {
                                ctrl.set_production(prod);
                            }
                            if let Some(remote) = &mut self.remote {
                                remote.set_production(prod);
                            }
                            conn_task
                        }
                    };
                }
            }
            Message::Stacks(msg) => {
                if matches!(
                    msg,
                    stacks::Message::ToggleDropdown
                        | stacks::Message::ToggleRunMenu
                        | stacks::Message::OpenNewWizard
                        | stacks::Message::OpenRemoveModal
                ) {
                    self.menu.close();
                    self.search.close();
                    self.dismiss_editor_hover();
                    if let Some(conn) = &mut self.connections {
                        let _ = conn.update(connections::Message::CloseDropdown, false);
                    }
                }
                let ctx = self.stack_context();
                let outcome = match &mut self.stacks {
                    Some(mgr) => mgr.update(msg, &ctx),
                    None => return Task::none(),
                };
                match outcome {
                    stacks::Outcome::None => {}
                    stacks::Outcome::PickDockerfile => {
                        return dockerfile::pick(
                            self.local_stack.as_ref().map(|s| s.workdir.clone()),
                        );
                    }
                    stacks::Outcome::CloseDockerfile(name) => return self.close_dockerfile(name),
                    stacks::Outcome::PickComposeFile => {
                        return Task::perform(
                            async {
                                rfd::AsyncFileDialog::new()
                                    .set_title("Open Compose File")
                                    .add_filter("Compose YAML", &["yml", "yaml"])
                                    .pick_file()
                                    .await
                                    .map(|h| h.path().to_path_buf())
                            },
                            Message::PickedComposeFile,
                        );
                    }
                    stacks::Outcome::PickStackFolder => {
                        return Task::perform(
                            async {
                                rfd::AsyncFileDialog::new()
                                    .set_title("Open Stack Folder")
                                    .pick_folder()
                                    .await
                                    .map(|h| h.path().to_path_buf())
                            },
                            Message::PickedStackFolder,
                        );
                    }
                    stacks::Outcome::PickWizardFolder => {
                        return Task::perform(
                            async {
                                rfd::AsyncFileDialog::new()
                                    .set_title("Select Target Directory")
                                    .pick_folder()
                                    .await
                                    .map(|h| h.path().to_path_buf())
                            },
                            Message::PickedWizardFolder,
                        );
                    }
                    stacks::Outcome::PickWizardImportYaml => {
                        return Task::perform(
                            async {
                                let handle = rfd::AsyncFileDialog::new()
                                    .set_title("Import Compose YAML")
                                    .add_filter("Compose YAML", &["yml", "yaml"])
                                    .pick_file()
                                    .await?;
                                tokio::fs::read_to_string(handle.path()).await.ok()
                            },
                            Message::PickedWizardImportYaml,
                        );
                    }
                    stacks::Outcome::OpenedLocal {
                        opened,
                        start_after_create,
                    } => {
                        return self.apply_opened_local_stack(opened, start_after_create);
                    }
                    stacks::Outcome::ClosedLocal => {
                        self.close_local_stack();
                    }
                    stacks::Outcome::ComposeAction(compose_msg) => {
                        return self.update(Message::Compose(compose_msg));
                    }
                    stacks::Outcome::ReloadRemote => {
                        return self.update(Message::Reload);
                    }
                    stacks::Outcome::OpenOrCreateSibling(kind) => {
                        return self.open_or_create_sibling(kind);
                    }
                    stacks::Outcome::CreateRemote(spec) => {
                        if let Some(docker) = &self.docker {
                            let id = crate::next_command_id();
                            let project = spec.project.clone();
                            let start_after_create = spec.start_after_create;
                            let command_line = format!(
                                "create remote stack {project} at {}/{}",
                                spec.workdir.trim_end_matches('/'),
                                spec.compose_file
                            );
                            self.store.watch_command_output(id);
                            let env = CommandEnvelope {
                                id,
                                cmd: Command::CreateRemoteStack(spec),
                            };
                            match docker.commands.try_send(env) {
                                Ok(()) => {
                                    self.pending_stack_op = Some(PendingStackOp::CreateRemote {
                                        id,
                                        project: project.clone(),
                                        start_after_create,
                                    });
                                    if start_after_create {
                                        return self.start_compose_output(
                                            crate::compose_output::RunInfo {
                                                id,
                                                title: "Compose".into(),
                                                project,
                                                action: "create & up".into(),
                                                command_line,
                                            },
                                        );
                                    }
                                }
                                Err(err) => {
                                    self.store.forget_command_output(id);
                                    if let Some(mgr) = &mut self.stacks {
                                        mgr.remote_create_done(Err(format!(
                                            "Could not send command · {err}"
                                        )));
                                    }
                                }
                            }
                        } else if let Some(mgr) = &mut self.stacks {
                            mgr.remote_create_done(Err("No active Docker backend".into()));
                        }
                    }
                    stacks::Outcome::RemoveLocal {
                        run_down,
                        workdir,
                        files,
                    } => {
                        if run_down
                            && self.actions_enabled()
                            && let Some(local) = &self.local_stack
                            && let Some(controls) = &mut self.controls
                        {
                            let project = local.project_name.clone();
                            controls.update(compose::Message::Down, true, &self.store);
                            controls.update(
                                compose::Message::TypeProject(project),
                                true,
                                &self.store,
                            );
                            if let Some(run) =
                                controls.update(compose::Message::Confirm, true, &self.store)
                            {
                                self.pending_stack_op =
                                    Some(PendingStackOp::RemoveLocalAfterDown {
                                        id: run.id,
                                        workdir: workdir.clone(),
                                        files: files.clone(),
                                    });
                                return self.start_compose_output(run);
                            }
                        }
                        if let Some(mgr) = &mut self.stacks {
                            match mgr.remove_local_stack(workdir, files) {
                                Ok(()) => self.close_local_stack(),
                                Err(err) => mgr.remote_remove_done(Err(err)),
                            }
                        }
                    }
                    stacks::Outcome::RemoveRemote(project_id) => {
                        if let Some(docker) = &self.docker {
                            let id = crate::next_command_id();
                            let project = project_id.key.clone();
                            self.store.watch_command_output(id);
                            let env = CommandEnvelope {
                                id,
                                cmd: Command::DeleteRemoteStack(project_id.clone()),
                            };
                            match docker.commands.try_send(env) {
                                Ok(()) => {
                                    self.pending_stack_op =
                                        Some(PendingStackOp::RemoveRemote { id, project_id });
                                    return self.start_compose_output(
                                        crate::compose_output::RunInfo {
                                            id,
                                            title: "Compose".into(),
                                            project: project.clone(),
                                            action: "remove".into(),
                                            command_line: format!(
                                                "docker compose --project-name {project} down && remove files"
                                            ),
                                        },
                                    );
                                }
                                Err(err) => {
                                    self.store.forget_command_output(id);
                                    if let Some(mgr) = &mut self.stacks {
                                        mgr.remote_remove_done(Err(format!(
                                            "Could not send command · {err}"
                                        )));
                                    }
                                }
                            }
                        } else if let Some(mgr) = &mut self.stacks {
                            mgr.remote_remove_done(Err("No active Docker backend".into()));
                        }
                    }
                }
            }
            Message::PickedDockerfile(Some(result)) => return self.opened_dockerfile(result),
            Message::PickedDockerfile(None) => {}
            Message::PickedComposeFile(Some(path)) | Message::PickedStackFolder(Some(path)) => {
                if let Some(mgr) = &mut self.stacks {
                    match mgr.open_path(path) {
                        Ok(opened) => return self.apply_opened_local_stack(opened, false),
                        Err(err) => mgr.set_dropdown_error(err),
                    }
                }
            }
            Message::PickedComposeFile(None) | Message::PickedStackFolder(None) => {}
            Message::PickedWizardFolder(Some(path)) => {
                if let Some(mgr) = &mut self.stacks {
                    mgr.set_wizard_directory(path);
                }
            }
            Message::PickedWizardFolder(None) => {}
            Message::PickedWizardImportYaml(Some(yaml)) => {
                if let Some(mgr) = &mut self.stacks {
                    mgr.set_wizard_compose_yaml(yaml);
                }
            }
            Message::PickedWizardImportYaml(None) => {}
            Message::Save => self.save_active_file(),
            Message::Compose(compose::Message::Save) => self.save_active_file(),
            Message::Compose(compose::Message::ShowOutput) => {
                return self.update(Message::ShowComposeOutputTab);
            }
            Message::Compose(compose::Message::SetMenuAnchor(rect)) => {
                if let Some(mgr) = &mut self.stacks {
                    mgr.set_run_anchor(rect);
                }
            }
            Message::Compose(compose::Message::ToggleMenu) => {
                return self.update(Message::Stacks(stacks::Message::ToggleRunMenu));
            }
            Message::Compose(msg) => {
                self.focus_target = None;
                let enabled = self.actions_enabled();
                let run = if let Some(controls) = &mut self.controls {
                    controls.update(msg, enabled, &self.store)
                } else if let Some(remote) = &mut self.remote {
                    remote.update_controls(msg, enabled, &self.store)
                } else {
                    None
                };
                if let Some(run) = run {
                    let task = self.compose_output.start(&self.store, run);
                    self.show_logs = true;
                    self.show_problems = false;
                    self.show_compose_output = true;
                    self.show_host_terminal = false;
                    if let Some(tabs) = &mut self.terminals {
                        tabs.show_logs();
                    }
                    return task.map(Message::ComposeOutput);
                }
            }
            Message::ComposeOutput(msg) => {
                let (action, task) = self.compose_output.update(msg);
                match action {
                    Some(compose_output::Action::Copy(text)) => {
                        self.copied = Some(("compose output".into(), std::time::Instant::now()));
                        return Task::batch([
                            clipboard::write(text),
                            task.map(Message::ComposeOutput),
                        ]);
                    }
                    Some(compose_output::Action::ShowLogs) => {
                        self.show_compose_output = false;
                        self.show_logs = true;
                        self.show_problems = false;
                        self.show_host_terminal = false;
                        if let Some(tabs) = &mut self.terminals {
                            tabs.show_logs();
                        }
                    }
                    None => {}
                }
                return task.map(Message::ComposeOutput);
            }
            Message::Refresh {
                resources,
                logs,
                stats,
            } => {
                if let Some(controls) = &mut self.image_actions {
                    controls.refresh(&self.store);
                }
                let files_gone = self.files.is_some() && !self.files_usable();
                let files_focus = if files_gone {
                    if let Some(browser) = self.files.take() {
                        browser.cancel(&self.store);
                    }
                    self.focus_editor_task()
                } else {
                    if let Some(browser) = &mut self.files {
                        browser.refresh(&self.store);
                    }
                    Task::none()
                };
                if let Some(remote) = &mut self.remote
                    && let Some(focus) = remote.refresh(&self.store, resources)
                {
                    self.focus_target = Some(focus);
                }
                if let Some(tabs) = &mut self.terminals {
                    tabs.refresh(&self.store);
                }
                if let Some(controls) = &mut self.controls
                    && let Some(focus) = controls.refresh(&self.store)
                {
                    self.focus_target = Some(focus);
                }
                self.refresh_pending_stack_op();
                let (finished, output_task) = self.compose_output.refresh(&self.store);
                if finished == Some(compose_output::RunState::Failed) {
                    self.compose_output.reopen_tab();
                    self.show_logs = true;
                    self.show_problems = false;
                    self.show_security = false;
                    self.show_compose_output = true;
                    self.show_host_terminal = false;
                    if let Some(tabs) = &mut self.terminals {
                        tabs.show_logs();
                    }
                }
                if resources {
                    if matches!(
                        self.store.connection(&self.backend),
                        Some(ConnState::Disconnected { .. })
                    ) {
                        self.assistant.clear();
                        self.security.reset();
                        self.diagnostics.clear_security();
                        self.latest_cache.clear();
                        self.latest_in_flight.clear();
                        self.latest_failed.clear();
                    } else {
                        self.security.prune(&self.store, &self.backend);
                    }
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
                let mut select_task = Task::none();
                if let Some(id) = focus {
                    select_task = self.select(id, true);
                    self.show_logs = true;
                    self.show_problems = false;
                    self.show_host_terminal = false;
                    if !self.show_compose_output
                        && let Some(tabs) = &mut self.terminals
                    {
                        tabs.show_logs();
                    }
                }
                if let Some(editor) = &mut self.editor
                    && resources
                {
                    editor.refresh(&self.store, &self.backend);
                }
                if resources {
                    if let Some((_, at)) = &self.copied
                        && at.elapsed() >= std::time::Duration::from_secs(3)
                    {
                        self.copied = None;
                    }
                    if let Some(controls) = &mut self.resource_forms
                        && let Some(notice) = controls.refresh(&self.store)
                    {
                        self.notice = Some(notice);
                    }
                    if let Some(controls) = &mut self.prune
                        && let Some(notice) = controls.refresh(&self.store)
                    {
                        self.notice = Some(notice);
                    }
                    self.counts = counts(&self.store, &self.backend);
                    if self
                        .selected
                        .as_ref()
                        .is_some_and(|id| self.store.get(id).is_none())
                    {
                        self.selected = None;
                        self.tree.set_selected(None);
                        self.logs.select(&self.store, None);
                    }
                    if self.selected.is_none() {
                        self.selected = self
                            .store
                            .by_kind(&self.backend, ResourceKind::Container)
                            .into_iter()
                            .next();
                        self.tree.set_selected(self.selected.as_ref());
                    }
                    if self
                        .menu
                        .target()
                        .is_some_and(|id| self.store.get(id).is_none())
                    {
                        self.menu.close();
                    }
                }
                if resources || logs {
                    self.logs.refresh(&self.store, &self.backend)
                }
                let (latest_task, editor_latest_task) = if resources {
                    (
                        self.maybe_check_selected_latest(false),
                        self.check_editor_latest(),
                    )
                } else {
                    (Task::none(), Task::none())
                };
                // This arm returns early, so confirmation cards are refreshed here as well.
                // A removed container must not keep its confirmation card.
                if let Some(controls) = &mut self.lifecycle {
                    controls.refresh(&self.store, self.selected.as_ref());
                }
                if let Some(controls) = &mut self.resources {
                    controls.refresh(&self.store, self.selected.as_ref());
                }
                return Task::batch([
                    files_focus,
                    select_task,
                    latest_task,
                    editor_latest_task,
                    output_task.map(Message::ComposeOutput),
                ]);
            }
            Message::LatestImageStatus(cache_key, info) => {
                self.latest_in_flight.remove(&cache_key);
                if info.status == dockyard_editor::ImageUpdateStatus::Unavailable {
                    self.latest_failed.insert(cache_key);
                } else {
                    self.latest_failed.remove(&cache_key);
                    self.latest_cache
                        .insert(cache_key, (std::time::Instant::now(), *info));
                }
            }
            Message::RefreshLatestImage(id) => {
                if self.selected.as_ref() == Some(&id) {
                    return self.maybe_check_selected_latest(true);
                }
            }
            Message::PinLatestImage(id, tag) => {
                if !self.is_read_only()
                    && let Some((service, project)) = self.latest_service_and_project(&id)
                {
                    if let Some(editor) = &mut self.editor
                        && let Some((_, task)) = editor.apply_service_image_tag(
                            &service,
                            project.as_deref(),
                            &tag,
                            &self.store,
                            &self.backend,
                        )
                    {
                        self.prefer_inspector = false;
                        return task.map(Message::Editor);
                    }
                    if let Some(remote) = &mut self.remote
                        && let Some((_, task)) = remote.apply_service_image_tag(
                            &service,
                            project.as_deref(),
                            &tag,
                            &self.store,
                        )
                    {
                        self.prefer_inspector = false;
                        return task.map(Message::Remote);
                    }
                }
            }
            Message::BrowseLatestTags(image_ref, local_context) => {
                let local_context = local_context.map(|b| *b);
                if let Some(editor) = &mut self.editor {
                    self.prefer_inspector = false;
                    return editor
                        .open_standalone_image_tags(
                            image_ref,
                            local_context,
                            &self.store,
                            &self.backend,
                        )
                        .map(Message::Editor);
                }
                if let Some(remote) = &mut self.remote
                    && let Some(task) =
                        remote.open_standalone_image_tags(image_ref, local_context, &self.store)
                {
                    self.prefer_inspector = false;
                    return task.map(Message::Remote);
                }
            }
            Message::Editor(editor::Message::Explain(index, detail))
            | Message::Remote(remote::Message::Editor(
                _,
                editor::Message::Explain(index, detail),
            )) => {
                self.dismiss_editor_hover();
                return self.explain_diagnostic(index, detail);
            }
            Message::Remote(msg) => {
                if let Some(remote) = &mut self.remote {
                    let (target, task) = remote.update(msg, &self.store);
                    if let Some(id) = target {
                        return self.update(Message::Editor(editor::Message::Inspect(id)));
                    }
                    let latest_task = self.check_editor_latest();
                    return Task::batch([task.map(Message::Remote), latest_task]);
                }
            }
            Message::Editor(editor::Message::Inspect(id)) => {
                self.dismiss_editor_hover();
                if self.store.get(&id).is_some() {
                    self.reveal_resource(&id);
                    self.tree.set_selected(Some(&id));
                    if matches!(
                        id.kind,
                        ResourceKind::Container
                            | ResourceKind::ComposeService
                            | ResourceKind::ComposeProject
                    ) {
                        self.logs.select(&self.store, Some(&id));
                    }
                    self.selected = Some(id);
                    self.labels_expanded = false;
                    self.copied = None;
                    self.focus_target = None;
                    return self.maybe_check_selected_latest(false);
                }
            }
            Message::Editor(editor::Message::Save) => self.save_active_file(),
            Message::ShowFix(prefix) => {
                if let Some(editor) = &mut self.editor
                    && let Some(task) = editor.focus_diagnostic(&prefix, &self.store, &self.backend)
                {
                    self.prefer_inspector = false;
                    return task.map(Message::Editor);
                }
                if let Some(remote) = &mut self.remote
                    && let Some(task) = remote.focus_diagnostic(&prefix, &self.store)
                {
                    self.prefer_inspector = false;
                    return task.map(Message::Remote);
                }
            }
            Message::ShowDefinition(id) => {
                if let Some(task) = self.jump_to_definition(&id) {
                    return task;
                }
            }
            Message::ShowDiff(target) => {
                let target = target.as_ref().and_then(|id| self.definition_target(id));
                let opened = self
                    .editor
                    .as_mut()
                    .is_some_and(|e| e.open_diff(target.as_ref()))
                    || self
                        .remote
                        .as_mut()
                        .is_some_and(|r| r.open_diff(target.as_ref()));
                if opened {
                    self.prefer_inspector = false;
                }
            }
            Message::Editor(msg) => {
                if let Some(editor) = &mut self.editor {
                    let task = editor.update(msg, &self.store, &self.backend);
                    let latest_task = self.check_editor_latest();
                    return Task::batch([task.map(Message::Editor), latest_task]);
                }
            }
            Message::Tree(msg) => match self.tree.update(msg) {
                Some(tree::Action::Select(id)) => {
                    self.prefer_inspector = !matches!(
                        id.kind,
                        ResourceKind::ComposeProject | ResourceKind::ComposeService
                    );
                    let select_task = self.select(id.clone(), false);
                    if id.kind == ResourceKind::Container
                        && let Some(task) = self.jump_to_definition(&id)
                    {
                        return Task::batch([select_task, task]);
                    }
                    return select_task;
                }
                Some(tree::Action::Open(id)) => {
                    let select_task = self.select(id.clone(), false);
                    if let Some(task) = self.jump_to_definition(&id) {
                        return Task::batch([select_task, task]);
                    }
                    self.tree.toggle_resource(&id);
                    self.prefer_inspector = !matches!(
                        id.kind,
                        ResourceKind::ComposeProject | ResourceKind::ComposeService
                    );
                    return select_task;
                }
                Some(tree::Action::ContextMenu(id, pos)) => self.open_context_menu(id, pos),
                Some(tree::Action::NewStack) => {
                    return self.update(Message::Stacks(stacks::Message::OpenNewWizard));
                }
                Some(tree::Action::PullImage) => {
                    self.open_pull_modal("");
                }
                Some(tree::Action::NewVolume) => {
                    return self.update(Message::ResourceForms(
                        resource_forms::Message::OpenCreateVolume,
                    ));
                }
                Some(tree::Action::NewNetwork) => {
                    return self.update(Message::ResourceForms(
                        resource_forms::Message::OpenCreateNetwork,
                    ));
                }
                Some(tree::Action::Prune) => return self.update(Message::OpenPrune),
                Some(tree::Action::OpenStack) => {
                    return self.update(Message::Stacks(stacks::Message::PickComposeFile));
                }
                None => {}
            },
            Message::Menu(msg) => match msg {
                menu::Message::Pick(index) => {
                    if let Some(action) = self.menu.accept_at(index) {
                        return self.activate_context_action(action);
                    }
                }
                menu::Message::Close => self.menu.close(),
                menu::Message::Noop => {}
            },
            Message::Logs(msg) => match self.logs.update(msg) {
                Some(logs::Action::ClearScope) => return self.update(Message::All),
                Some(logs::Action::Explain(id, seq)) => return self.explain_log(id, seq),
                Some(logs::Action::Inspect(id)) => {
                    self.assistant_selected = false;
                    if self.store.get(&id).is_some() {
                        self.reveal_resource(&id);
                        self.tree.set_selected(Some(&id));
                        self.selected = Some(id);
                        self.labels_expanded = false;
                        self.copied = None;
                        self.show_tree = true;
                        self.show_inspector = true;
                        self.prefer_inspector = true;
                        self.focus_target = None;
                    }
                }
                Some(logs::Action::Copy(text)) => {
                    self.copied = Some(("log line".into(), std::time::Instant::now()));
                    return clipboard::write(text);
                }
                Some(logs::Action::FocusPicker) => {
                    return iced::widget::operation::focus(logs::PICKER_INPUT_ID);
                }
                Some(logs::Action::Export { file_name, text }) => {
                    return Task::perform(
                        crate::files::save_to_chosen_path(file_name, text.into_bytes()),
                        |result| Message::Logs(logs::Message::ExportDone(result)),
                    );
                }
                Some(logs::Action::DisplayChanged { wrap, timestamps }) => {
                    self.change_settings(|settings| {
                        settings.logs.wrap = wrap;
                        settings.logs.timestamps = timestamps;
                    });
                }
                None => {}
            },
            Message::CopyField(label, value) => {
                self.copied = Some((label, std::time::Instant::now()));
                return clipboard::write(value);
            }
            Message::ToggleLabels => {
                self.labels_expanded = !self.labels_expanded;
            }
            Message::OpenSearch => {
                if self.search.open {
                    self.search.close();
                } else {
                    return self.open_search();
                }
            }
            Message::Switcher(msg) => match msg {
                switcher::Message::Query(query) => self.switcher.set_query(query),
                switcher::Message::Pick(index) => {
                    if let Some(target) = self.switcher.pick(index) {
                        return self.activate_switch_target(target);
                    }
                }
                switcher::Message::Close => self.switcher.close(),
                switcher::Message::Noop => {}
            },
            Message::Search(msg) => match msg {
                search::Message::Query(query) => {
                    self.search.query = query;
                    let problem_rows = self.problem_rows();
                    let ctx = self.search_context();
                    self.search.rebuild(
                        &self.store,
                        &self.backend,
                        &self.diagnostics,
                        &problem_rows,
                        ctx,
                    );
                }
                search::Message::Close => self.search.close(),
                search::Message::Accept => {
                    if let Some(target) = self.search.accept() {
                        return self.activate_search_target(target);
                    }
                }
                search::Message::Pick(index) => {
                    if let Some(target) = self.search.accept_at(index) {
                        return self.activate_search_target(target);
                    }
                }
                search::Message::Noop => {}
            },
            Message::Key {
                key,
                physical_key,
                modifiers,
                captured,
            } => {
                if self.settings_modal.is_open() {
                    if key == Key::Named(Named::Escape) {
                        return self
                            .update(Message::SettingsModal(settings_modal::Message::Cancel));
                    }
                    return Task::none();
                }
                if self
                    .stacks
                    .as_ref()
                    .is_some_and(stacks::Manager::is_modal_open)
                {
                    if key == Key::Named(Named::Escape)
                        && !captured
                        && let Some(mgr) = &mut self.stacks
                    {
                        mgr.handle_modal_escape();
                    }
                    return Task::none();
                }
                if self
                    .connections
                    .as_ref()
                    .is_some_and(connections::Manager::is_modal_open)
                {
                    if key == Key::Named(Named::Escape)
                        && let Some(mgr) = &mut self.connections
                    {
                        mgr.handle_modal_escape();
                    }
                    return Task::none();
                }
                if self.files.is_some() {
                    if key == Key::Named(Named::Escape) {
                        return self.close_files();
                    }
                    let files_message = match key {
                        Key::Named(Named::ArrowUp) => Some(files::Message::MoveSelection(-1)),
                        Key::Named(Named::ArrowDown) => Some(files::Message::MoveSelection(1)),
                        Key::Named(Named::Enter) => Some(files::Message::Activate),
                        Key::Named(Named::Backspace) => Some(files::Message::Up),
                        _ => None,
                    };
                    if let Some(message) = files_message
                        && let Some(browser) = &mut self.files
                    {
                        return browser.update(message, &self.store).map(Message::Files);
                    }
                    return Task::none();
                }
                if self
                    .stacks
                    .as_ref()
                    .is_some_and(stacks::Manager::is_dropdown_open)
                {
                    if let Some(mgr) = &mut self.stacks {
                        match key {
                            Key::Named(Named::Escape) => mgr.close_dropdown(),
                            _ if modifiers.command() && key.to_latin(physical_key) == Some('k') => {
                                mgr.close_dropdown();
                                return self.open_search();
                            }
                            _ => {}
                        }
                    }
                    return Task::none();
                }
                if self
                    .connections
                    .as_ref()
                    .is_some_and(connections::Manager::is_dropdown_open)
                {
                    let dirty = self.active_compose_dirty();
                    if let Some(mgr) = &mut self.connections {
                        match key {
                            Key::Named(Named::Escape) => {
                                let _ = mgr.update(connections::Message::CloseDropdown, dirty);
                            }
                            Key::Named(Named::ArrowUp) => mgr.move_dropdown(-1),
                            Key::Named(Named::ArrowDown) => mgr.move_dropdown(1),
                            Key::Named(Named::Enter) => {
                                if let connections::Outcome::Switched(switched) =
                                    mgr.accept_dropdown(dirty)
                                {
                                    return self.apply_switched_backend(switched);
                                }
                            }
                            _ if modifiers.command() && key.to_latin(physical_key) == Some('k') => {
                                let _ = mgr.update(connections::Message::CloseDropdown, dirty);
                                return self.open_search();
                            }
                            _ => {}
                        }
                    }
                    return Task::none();
                }
                if self.search.open {
                    match key {
                        Key::Named(Named::Escape) => self.search.close(),
                        Key::Named(Named::ArrowUp) => self.search.move_by(-1),
                        Key::Named(Named::ArrowDown) => self.search.move_by(1),
                        _ if modifiers.command() && key.to_latin(physical_key) == Some('k') => {
                            self.search.close();
                        }
                        _ => {}
                    }
                    return Task::none();
                }
                if self.switcher.open {
                    match key {
                        Key::Named(Named::Escape) => self.switcher.close(),
                        Key::Named(Named::ArrowUp) => self.switcher.move_by(-1),
                        Key::Named(Named::ArrowDown) => self.switcher.move_by(1),
                        Key::Named(Named::Tab) if modifiers.control() => {
                            self.switcher
                                .move_by(if modifiers.shift() { -1 } else { 1 });
                        }
                        Key::Named(Named::Enter) => {
                            if let Some(target) = self.switcher.accept() {
                                return self.activate_switch_target(target);
                            }
                        }
                        _ if modifiers.command() && key.to_latin(physical_key) == Some('e') => {
                            self.switcher.close();
                        }
                        _ => {}
                    }
                    return Task::none();
                }
                if self.menu.is_open() {
                    match key {
                        Key::Named(Named::Escape) => self.menu.close(),
                        Key::Named(Named::ArrowUp) => self.menu.move_by(-1),
                        Key::Named(Named::ArrowDown) => self.menu.move_by(1),
                        Key::Named(Named::Enter) => {
                            if let Some(action) = self.menu.accept() {
                                return self.activate_context_action(action);
                            }
                        }
                        _ if modifiers.command() && key.to_latin(physical_key) == Some('k') => {
                            self.menu.close();
                            return self.open_search();
                        }
                        _ => {}
                    }
                    return Task::none();
                }
                if self.logs.is_picker_open() {
                    match key {
                        Key::Named(Named::Escape) => self.logs.close_picker(),
                        Key::Named(Named::ArrowUp) => self.logs.move_picker(-1),
                        Key::Named(Named::ArrowDown) => self.logs.move_picker(1),
                        Key::Named(Named::Enter) if !captured => self.logs.accept_picker(),
                        _ if modifiers.command() && key.to_latin(physical_key) == Some('k') => {
                            self.logs.close_picker();
                            return self.open_search();
                        }
                        _ => {}
                    }
                    return Task::none();
                }
                if self.editor_tags_open() && key == Key::Named(Named::Escape) {
                    if let Some(editor) = &mut self.editor {
                        return editor
                            .update(editor::Message::CloseImageTags, &self.store, &self.backend)
                            .map(Message::Editor);
                    }
                    if let Some(remote) = &mut self.remote {
                        return remote.close_tags(&self.store).map(Message::Remote);
                    }
                    return Task::none();
                }
                if self.find_open() {
                    let backwards = modifiers.shift();
                    let step = if backwards {
                        editor::find::Msg::Prev
                    } else {
                        editor::find::Msg::Next
                    };
                    let find_message = match key {
                        Key::Named(Named::Escape) => Some(editor::find::Msg::Close),
                        // Enter reaches here uncaptured only when the find field has focus.
                        Key::Named(Named::Enter) if !captured => Some(step),
                        Key::Named(Named::F3) => Some(step),
                        _ if modifiers.command() && key.to_latin(physical_key) == Some('g') => {
                            Some(step)
                        }
                        _ => None,
                    };
                    if let Some(msg) = find_message {
                        return self.editor_command(editor::Message::Find(msg));
                    }
                }
                if modifiers.command() {
                    match key.to_latin(physical_key) {
                        Some('f') => return self.open_find(false),
                        Some('h') => return self.open_find(true),
                        Some('r') if cfg!(target_os = "macos") => return self.open_find(true),
                        Some('e') => return self.open_switcher(),
                        _ => {}
                    }
                }
                if key == Key::Named(Named::Tab) && modifiers.control() {
                    return self.open_switcher();
                }
                if modifiers.command() && key.to_latin(physical_key) == Some('k') {
                    return self.open_search();
                }
                if modifiers.command() && !captured {
                    match key.to_latin(physical_key) {
                        Some('s') => self.save_active_file(),
                        Some(',') => return self.update(Message::OpenSettings),
                        Some('o') if self.stacks.is_some() => {
                            return self.update(Message::Stacks(stacks::Message::PickComposeFile));
                        }
                        Some('n') if self.stacks.is_some() => {
                            return self.update(Message::Stacks(stacks::Message::OpenNewWizard));
                        }
                        Some('1') => return self.update(Message::Tool(Tool::Services)),
                        Some('4') => return self.update(Message::Tool(Tool::Logs)),
                        Some('5') => return self.update(Message::Tool(Tool::Security)),
                        Some('6') => return self.update(Message::Tool(Tool::Problems)),
                        Some('7') => return self.update(Message::Tool(Tool::Inspector)),
                        Some('8') => return self.update(Message::Tool(Tool::HostTerminal)),
                        _ => {}
                    }
                }
                if key == Key::Named(Named::Escape) && !captured {
                    if self.prune.as_ref().is_some_and(prune::Controls::is_open) {
                        return self.update(Message::Prune(prune::Message::Close));
                    }
                    if self
                        .resource_forms
                        .as_ref()
                        .is_some_and(resource_forms::Controls::is_open)
                    {
                        return self.update(Message::ResourceForms(resource_forms::Message::Close));
                    }
                    if self
                        .image_actions
                        .as_ref()
                        .is_some_and(image_actions::Controls::is_open)
                    {
                        return self.update(Message::ImageActions(image_actions::Message::Close));
                    }
                    if self
                        .resources
                        .as_ref()
                        .is_some_and(resources::Controls::has_confirmation)
                    {
                        return self.update(Message::Resources(resources::Message::Cancel));
                    }
                    if self.editor_hover_open() {
                        self.dismiss_editor_hover();
                        return Task::none();
                    }
                    if self
                        .active_compose_controls()
                        .is_some_and(compose::Controls::has_confirmation)
                    {
                        return self.update(Message::Compose(compose::Message::Cancel));
                    }
                    if self
                        .lifecycle
                        .as_ref()
                        .is_some_and(lifecycle::Controls::has_confirmation)
                    {
                        return self.update(Message::Lifecycle(lifecycle::Message::Cancel));
                    }
                }
            }
            Message::All => {
                if let Some(tabs) = &mut self.terminals {
                    tabs.show_logs();
                }
                self.focus_target = None;
                self.logs.select(&self.store, None);
                self.show_logs = true;
                self.show_problems = false;
                self.show_security = false;
                self.show_compose_output = false;
                self.show_host_terminal = false;
            }
            Message::SelectSecurity => self.open_security_panel(),
            Message::ShowLogsTab => {
                self.show_problems = false;
                self.show_security = false;
                self.show_logs = true;
                self.show_compose_output = false;
                self.show_host_terminal = false;
                if let Some(tabs) = &mut self.terminals {
                    tabs.show_logs();
                }
            }
            Message::ShowComposeOutputTab => {
                if self.compose_output.has_run() {
                    self.logs.close_picker();
                    self.compose_output.reopen_tab();
                    self.show_problems = false;
                    self.show_security = false;
                    self.show_logs = true;
                    self.show_compose_output = true;
                    self.show_host_terminal = false;
                    if let Some(tabs) = &mut self.terminals {
                        tabs.show_logs();
                    }
                    return self
                        .compose_output
                        .snap_to_bottom()
                        .map(Message::ComposeOutput);
                }
            }
            Message::CloseComposeOutputTab => {
                self.compose_output.dismiss_tab();
                self.show_compose_output = false;
            }
            Message::ShowTerminalTab(id) => {
                self.logs.close_picker();
                self.show_problems = false;
                self.show_security = false;
                self.show_logs = true;
                self.show_compose_output = false;
                self.show_host_terminal = false;
                if let Some(tabs) = &mut self.terminals {
                    tabs.update(
                        terminal::Message::Select(Some(id)),
                        &self.store,
                        None,
                        false,
                    );
                }
            }
            Message::ShowHostTerminalTab => {
                self.logs.close_picker();
                self.show_problems = false;
                self.show_security = false;
                self.show_compose_output = false;
                self.show_host_terminal = true;
                self.show_logs = true;
                if let Some(tabs) = &mut self.terminals {
                    tabs.show_logs();
                }
                return self
                    .host_terminal
                    .ensure_started()
                    .map(Message::HostTerminal);
            }
            Message::Tool(
                tool @ (Tool::Services | Tool::Images | Tool::Volumes | Tool::Networks),
            ) => {
                let panel = tool.panel().expect("panel tool");
                if self.show_tree && self.tree.panel() == panel {
                    self.show_tree = false;
                } else {
                    self.show_tree = true;
                    self.open_panel(panel);
                }
            }
            Message::Tool(Tool::Inspector) => {
                if self.compact() {
                    self.prefer_inspector = !self.prefer_inspector;
                } else {
                    self.show_inspector = !self.show_inspector;
                }
            }
            Message::Tool(tool) if self.separate_tool(tool).is_some() => {
                return self.focus_tool(tool);
            }
            Message::Tool(Tool::Problems) => {
                self.logs.close_picker();
                self.show_problems = !(self.show_problems && self.show_logs);
                self.show_logs = self.show_problems;
                if self.show_problems {
                    self.show_security = false;
                    self.show_compose_output = false;
                    self.show_host_terminal = false;
                }
            }
            Message::Tool(Tool::Security) => {
                self.logs.close_picker();
                self.show_security = !(self.show_security && self.show_logs);
                self.show_logs = self.show_security;
                if self.show_security {
                    self.show_problems = false;
                    self.show_compose_output = false;
                    self.show_host_terminal = false;
                    if let Some(tabs) = &mut self.terminals {
                        tabs.show_logs();
                    }
                }
            }
            Message::Tool(Tool::Logs) => {
                let was_other = std::mem::take(&mut self.show_problems)
                    || std::mem::take(&mut self.show_security)
                    || std::mem::take(&mut self.show_compose_output)
                    || std::mem::take(&mut self.show_host_terminal);
                self.show_logs = was_other
                    || !self.show_logs
                    || self
                        .terminals
                        .as_ref()
                        .is_some_and(terminal::Tabs::showing_shell);
                if !self.show_logs {
                    self.logs.close_picker();
                }
                if let Some(tabs) = &mut self.terminals {
                    tabs.show_logs();
                }
            }
            Message::Tool(Tool::ComposeOutput) => {
                self.logs.close_picker();
                let showing_shell = self
                    .terminals
                    .as_ref()
                    .is_some_and(terminal::Tabs::showing_shell);
                if self.show_logs
                    && !self.show_problems
                    && !self.show_security
                    && !self.show_host_terminal
                    && !showing_shell
                    && self.show_compose_output
                    && self.compose_output.tab_open()
                {
                    self.show_logs = false;
                } else if self.compose_output.has_run() {
                    self.compose_output.reopen_tab();
                    self.show_problems = false;
                    self.show_security = false;
                    self.show_host_terminal = false;
                    self.show_logs = true;
                    self.show_compose_output = true;
                    if let Some(tabs) = &mut self.terminals {
                        tabs.show_logs();
                    }
                    return self
                        .compose_output
                        .snap_to_bottom()
                        .map(Message::ComposeOutput);
                }
            }
            Message::Tool(Tool::Terminal) => {
                let was_other = std::mem::take(&mut self.show_problems)
                    || std::mem::take(&mut self.show_security)
                    || std::mem::take(&mut self.show_compose_output)
                    || std::mem::take(&mut self.show_host_terminal);
                if let Some(tabs) = &mut self.terminals {
                    self.show_logs = was_other || !self.show_logs || !tabs.showing_shell();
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
            Message::Tool(Tool::HostTerminal) => {
                self.logs.close_picker();
                self.show_host_terminal = !(self.show_host_terminal && self.show_logs);
                self.show_logs = self.show_host_terminal;
                if self.show_host_terminal {
                    self.show_problems = false;
                    self.show_security = false;
                    self.show_compose_output = false;
                    if let Some(tabs) = &mut self.terminals {
                        tabs.show_logs();
                    }
                    return self
                        .host_terminal
                        .ensure_started()
                        .map(Message::HostTerminal);
                }
            }
        }
        if let Some(controls) = &mut self.lifecycle {
            controls.refresh(&self.store, self.selected.as_ref());
        }
        if let Some(controls) = &mut self.resources {
            controls.refresh(&self.store, self.selected.as_ref());
        }
        Task::none()
    }

    fn problem_rows(&self) -> Vec<problems::Row> {
        let file = self
            .editor
            .as_ref()
            .and_then(editor::Editor::issues)
            .or_else(|| self.remote.as_ref().and_then(remote::Preview::issues));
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
        let logo = crate::logo::view(24.0);
        let endpoint_chip: Element<'_, Message> = if let Some(connections) = &self.connections {
            connections
                .toolbar_chip(state.as_ref(), self.endpoint.as_deref().unwrap_or(target))
                .map(Message::Connections)
        } else {
            container(
                text(format!(
                    "Docker · {}",
                    self.endpoint.as_deref().unwrap_or(target)
                ))
                .size(T.fonts.log_size)
                .color(color(T.text.primary)),
            )
            .padding([U * 1.25, U * 2.5])
            .style(|_| container::Style {
                background: Some(color(T.bg.hover).into()),
                border: iced::border::rounded(U * 1.5),
                ..Default::default()
            })
            .into()
        };
        let demo_badge = self.fake.then(|| {
            tooltip(
                container(
                    text("Demo")
                        .size(11.0)
                        .font(font_ui_medium())
                        .color(color(T.text.warn_card_title)),
                )
                .padding([U * 0.75, U * 2.0])
                .style(|_| container::Style {
                    background: Some(color(T.bg.warn).into()),
                    border: iced::border::rounded(U * 2.5),
                    ..Default::default()
                }),
                tooltip_box("Simulated Docker fixture · edits stay in memory"),
                tooltip::Position::Bottom,
            )
        });
        let active_controls = self.active_compose_controls();
        let compose_dirty = self.active_compose_dirty();
        let save_dirty = self.active_save_dirty();
        let local_can_save = !self.is_read_only() && self.active_local_save().is_some();
        let can_save = !self.is_read_only()
            && (local_can_save
                || self
                    .remote
                    .as_ref()
                    .is_some_and(|r| r.visible() && r.active_controls().is_some()));
        let service = self.selected_compose_service();
        let actions_enabled = self.actions_enabled();
        let compose_controls: Option<Element<'_, Message>> = active_controls.map(|c| {
            row![
                c.toolbar_items(actions_enabled, save_dirty, can_save, service.as_deref())
                    .map(Message::Compose),
                v_divider(20.0),
            ]
            .spacing(U * 2.)
            .align_y(Center)
            .into()
        });
        let compose_banner: Option<Element<'_, Message>> = active_controls
            .and_then(|c| c.banner(actions_enabled, service.as_deref()))
            .map(|b| b.map(Message::Compose));
        let compact = self.compact();
        let show_inspector = if compact {
            self.prefer_inspector
        } else {
            self.show_inspector
        };
        let show_editor = !compact || !self.prefer_inspector;
        let toolbar_note = if active_controls.is_none()
            && let Some(err) = &self.save_error
        {
            err.as_str()
        } else if active_controls.is_some() && compose_dirty {
            if can_save {
                "Unsaved edits · save to run Compose"
            } else {
                "Undo Compose edits to run"
            }
        } else if self.is_read_only() {
            "Read-only connection"
        } else if local_can_save
            || self.fake
            || self.lifecycle.is_some()
            || self.remote.as_ref().is_some_and(remote::Preview::visible)
        {
            ""
        } else if self.editor.is_some() {
            "Edits in memory only"
        } else {
            "Read only"
        };
        let stacks_button: Option<Element<'_, Message>> = self
            .stacks
            .as_ref()
            .map(|mgr| mgr.toolbar_button().map(Message::Stacks));
        let toolbar = row![
            logo,
            text("Dockyard")
                .size(T.fonts.ui_size)
                .font(font_ui_semibold()),
            text("/").color(color(T.text.muted)).size(T.fonts.ui_size),
            endpoint_chip,
            stacks_button,
            demo_badge,
            Space::new().width(Fill),
            (!toolbar_note.is_empty()).then(|| {
                text(toolbar_note).size(T.fonts.log_size).color(color(
                    if self.controls.is_none() && self.save_error.is_some() {
                        T.text.error
                    } else {
                        T.text.muted
                    },
                ))
            }),
            compose_controls,
            (active_controls.is_none() && local_can_save).then(|| {
                let style = if save_dirty {
                    primary_button_style
                } else {
                    secondary_button_style
                };
                button(text("Save").size(T.fonts.log_size).font(font_ui_medium()))
                    .padding([U * 1.25, U * 2.5])
                    .on_press_maybe(save_dirty.then_some(Message::Save))
                    .style(style)
            }),
            compact.then(|| {
                button(
                    text(if show_inspector {
                        "Show editor"
                    } else {
                        "Show inspector"
                    })
                    .size(T.fonts.log_size),
                )
                .padding([U * 1.25, U * 2.5])
                .style(secondary_button_style)
                .on_press(Message::SwitchPane)
            }),
            tooltip(
                button(
                    container(crate::icons::gear(if self.settings_modal.is_open() {
                        T.text.on_accent
                    } else {
                        T.text.secondary
                    }))
                    .center(26.0),
                )
                .padding(0)
                .style(ghost_button_style(self.settings_modal.is_open()))
                .on_press(Message::OpenSettings),
                tooltip_box(if cfg!(target_os = "macos") {
                    "Settings (⌘,)"
                } else {
                    "Settings (Ctrl+,)"
                }),
                tooltip::Position::Bottom,
            ),
            tooltip(
                button(
                    container(
                        canvas(SearchIcon {
                            active: self.search.open
                        })
                        .width(15.0)
                        .height(15.0)
                    )
                    .center(26.0),
                )
                .padding(0)
                .style(ghost_button_style(self.search.open))
                .on_press(Message::OpenSearch),
                tooltip_box(if cfg!(target_os = "macos") {
                    "Search everywhere (⌘K)"
                } else {
                    "Search everywhere (Ctrl+K)"
                }),
                tooltip::Position::Bottom,
            ),
        ]
        .align_y(Center)
        .spacing(U * 2.)
        // Leave the native macOS traffic lights unobstructed.
        .padding(
            iced::Padding::from([0., U * 3.]).left(if cfg!(target_os = "macos") {
                82.
            } else {
                U * 3.
            }),
        )
        .height(T.sizes.toolbar);
        #[cfg(target_os = "macos")]
        let toolbar = iced::widget::mouse_area(toolbar)
            .on_press(Message::DragWindow)
            .on_double_click(Message::ZoomWindow);
        let mod_key = if cfg!(target_os = "macos") {
            "⌘"
        } else {
            "Ctrl+"
        };
        let left_active = |panel: tree::Panel| self.show_tree && self.tree.panel() == panel;
        let strip = column![
            tool(
                Tool::Services,
                format!("Services ({mod_key}1)"),
                left_active(tree::Panel::Services)
            ),
            tool(Tool::Images, "Images", left_active(tree::Panel::Images)),
            tool(Tool::Volumes, "Volumes", left_active(tree::Panel::Volumes)),
            tool(
                Tool::Networks,
                "Networks",
                left_active(tree::Panel::Networks)
            ),
            Space::new().height(Fill),
            self.terminals
                .as_ref()
                .and_then(terminal::Tabs::last)
                .map(|_| tool(
                    Tool::Terminal,
                    "Terminal",
                    self.terminals.as_ref().is_some_and(|t| t
                        .tab_entries()
                        .iter()
                        .any(|(id, _, _)| self.tool_visible(Tab::Terminal(*id))))
                )),
            self.compose_output.has_run().then(|| tool(
                Tool::ComposeOutput,
                "Compose Output",
                self.tool_visible(Tab::Compose)
            )),
            tool(
                Tool::Logs,
                format!("Logs ({mod_key}4)"),
                self.tool_visible(Tab::Logs)
            ),
            tool(
                Tool::Security,
                format!("Security ({mod_key}5)"),
                self.tool_visible(Tab::Security)
            ),
            tool(
                Tool::Problems,
                format!("Problems ({mod_key}6)"),
                self.tool_visible(Tab::Problems)
            ),
            tool(
                Tool::HostTerminal,
                format!("Host Terminal ({mod_key}8)"),
                self.tool_visible(Tab::HostTerminal)
            )
        ]
        .spacing(U)
        .padding(U)
        .width(U * 12.)
        .height(Fill);
        let right_strip = column![tool_in_width(
            Tool::Inspector,
            format!("Inspector ({mod_key}7)"),
            show_inspector,
            U * 8.,
            tooltip::Position::Left,
        )]
        .spacing(U)
        .padding(U)
        .width(U * 10.)
        .height(Fill);
        let sizes = self.panel_sizes();
        let mut upper = row![].height(Fill);
        if self.show_tree {
            upper = upper
                .push(
                    self.tree
                        .view_with_stack_actions(
                            self.selected.as_ref(),
                            !self.overlay_open(),
                            self.stacks.is_some(),
                            tree::HeaderActions {
                                pull: self.lifecycle_enabled() && self.image_actions.is_some(),
                                create: self.lifecycle_enabled() && self.resource_forms.is_some(),
                                prune: self.prune_available(),
                            },
                            sizes.tree,
                        )
                        .map(Message::Tree),
                )
                .push(crate::divider::vertical(|dx| {
                    Message::DragSplit(Split::Tree, dx)
                }));
        }
        let disconnected = matches!(&state, Some(ConnState::Disconnected { .. }));
        if show_editor && (!disconnected || self.editor.is_some()) {
            if let Some(editor) = &self.editor {
                upper = upper.push(editor.view().map(Message::Editor));
            } else if let Some(preview) = self
                .remote
                .as_ref()
                .and_then(|remote| remote.view(&self.store))
            {
                upper = upper.push(preview.map(Message::Remote));
            } else {
                upper = upper.push(self.empty_editor_view());
            }
        }
        upper = match &state {
            Some(ConnState::Disconnected { .. })
                if show_editor && self.editor.is_some() && !show_inspector =>
            {
                upper
            }
            Some(ConnState::Disconnected { reason }) => {
                let guidance = if self.backend.0 == "docker:unavailable" {
                    if self.connections.is_some() {
                        "Choose Switch Connection… or check your Docker context / daemon."
                    } else {
                        "Check the Docker context or DOCKER_HOST, then relaunch Dockyard."
                    }
                } else {
                    "Retrying automatically. Dockyard will reconnect when this endpoint is available."
                };
                let badge = container(
                    text("!")
                        .size(16.0)
                        .font(font_ui_semibold())
                        .color(color(T.text.error)),
                )
                .center(36.0)
                .style(|_| container::Style {
                    background: Some(color(T.bg.error).into()),
                    border: iced::Border {
                        color: color(T.border.error_hint),
                        width: 1.0,
                        radius: (U * 1.5).into(),
                    },
                    ..Default::default()
                });
                let detail = container(
                    text(reason.clone())
                        .size(T.fonts.log_size)
                        .font(crate::font_code())
                        .color(color(T.text.secondary)),
                )
                .padding(U * 2.5)
                .width(Fill)
                .style(|_| container::Style {
                    background: Some(color(T.bg.editor).into()),
                    border: iced::border::rounded(U),
                    ..Default::default()
                });
                let actions_row = self.connections.as_ref().map(|_| {
                    row![
                        button(
                            text("Reconnect")
                                .size(T.fonts.log_size)
                                .font(font_ui_medium()),
                        )
                        .padding([U * 1.5, U * 3.0])
                        .style(primary_button_style)
                        .on_press(Message::Connections(connections::Message::Reconnect)),
                        button(text("Switch Connection…").size(T.fonts.log_size))
                            .padding([U * 1.5, U * 3.0])
                            .style(secondary_button_style)
                            .on_press(Message::Connections(connections::Message::OpenModal)),
                    ]
                    .spacing(U * 2.0)
                });
                upper.push(
                    container(
                        container(
                            column![
                                row![
                                    badge,
                                    column![
                                        text("Docker disconnected")
                                            .size(T.fonts.ui_size + 1.0)
                                            .font(font_ui_semibold())
                                            .color(color(T.text.primary)),
                                        text("Connection unavailable")
                                            .size(T.fonts.log_size)
                                            .color(color(T.text.error)),
                                    ]
                                    .spacing(U * 0.5)
                                ]
                                .spacing(U * 2.5)
                                .align_y(Center),
                                detail,
                                text(guidance)
                                    .size(T.fonts.log_size)
                                    .color(color(T.text.muted)),
                                actions_row,
                            ]
                            .spacing(U * 3.)
                            .max_width(440.0),
                        )
                        .padding(U * 5.)
                        .style(|_| container::Style {
                            background: Some(color(T.bg.panel).into()),
                            border: iced::Border {
                                color: color(T.border.divider),
                                width: 1.0,
                                radius: (U * 2.).into(),
                            },
                            ..Default::default()
                        }),
                    )
                    .padding(U * 4.)
                    .center(Fill),
                )
            }
            _ if !show_inspector => upper,
            _ => {
                let fill_inspector = !show_editor;
                let copied_label = self
                    .copied
                    .as_ref()
                    .filter(|(_, at)| at.elapsed() < std::time::Duration::from_secs(3))
                    .map(|(lbl, _)| lbl.as_str());
                let drift_notices: Vec<inspector::DriftNotice> = self
                    .selected
                    .as_ref()
                    .map(|id| {
                        self.service_diffs(id)
                            .into_iter()
                            .map(|d| inspector::DriftNotice {
                                field: d.field,
                                live: d.live.unwrap_or_else(|| "not deployed".into()),
                                file: d.file,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let show_diff =
                    (!drift_notices.is_empty()).then(|| Message::ShowDiff(self.selected.clone()));
                let inspector_security = self.selected.as_ref().and_then(|id| match id.kind {
                    ResourceKind::Container | ResourceKind::Image => {
                        if security::collect_targets_for_resource(&self.store, id).is_empty() {
                            return None;
                        }
                        if self.security.is_scanning_id(id) {
                            Some(inspector::SecurityState::Scanning)
                        } else if let Some(report) = self.security.report_for(id) {
                            let on_apply = (id.kind == ResourceKind::Container)
                                .then(|| {
                                    report
                                        .update
                                        .as_ref()
                                        .filter(|_| self.can_apply_security_update(report))
                                        .map(|u| {
                                            Message::Security(security::Message::ApplyUpdate(
                                                id.clone(),
                                                u.suggested_tag.clone(),
                                            ))
                                        })
                                })
                                .flatten();
                            let on_copy_pull = report.update.as_ref().map(|u| {
                                Message::Security(security::Message::CopyText(format!(
                                    "docker pull {}",
                                    u.suggested_ref
                                )))
                            });
                            Some(inspector::SecurityState::Scanned {
                                report,
                                on_view: Message::ViewSecurityTarget(Some(id.clone())),
                                on_rescan: self
                                    .security
                                    .is_available()
                                    .then(|| Message::ScanSecurityTarget(id.clone(), true)),
                                on_apply,
                                on_copy_pull,
                            })
                        } else {
                            Some(inspector::SecurityState::NotScanned {
                                on_scan: self
                                    .security
                                    .is_available()
                                    .then(|| Message::ScanSecurityTarget(id.clone(), false)),
                            })
                        }
                    }
                    ResourceKind::ComposeService | ResourceKind::ComposeProject => {
                        let targets = security::collect_targets_for_resource(&self.store, id);
                        if targets.is_empty() {
                            return None;
                        }
                        if targets
                            .iter()
                            .any(|t| self.security.is_scanning_id(&t.container_id))
                        {
                            return Some(inspector::SecurityState::Scanning);
                        }
                        let mut scanned = 0usize;
                        let mut counts = dockyard_core::VulnCounts::default();
                        let mut updates = 0usize;
                        let mut first_scanned = None;
                        for t in &targets {
                            if let Some(report) = self.security.report_for(&t.container_id) {
                                if first_scanned.is_none() {
                                    first_scanned = Some(t.container_id.clone());
                                }
                                scanned += 1;
                                let c = report.counts();
                                counts.critical += c.critical;
                                counts.high += c.high;
                                counts.medium += c.medium;
                                counts.low += c.low;
                                counts.unknown += c.unknown;
                                if report.update.is_some() {
                                    updates += 1;
                                }
                            }
                        }
                        if scanned > 0 {
                            Some(inspector::SecurityState::GroupScanned {
                                scanned,
                                total: targets.len(),
                                counts,
                                updates,
                                on_view: Message::ViewSecurityTarget(first_scanned),
                                on_rescan: self
                                    .security
                                    .is_available()
                                    .then(|| Message::ScanSecurityTarget(id.clone(), true)),
                            })
                        } else {
                            Some(inspector::SecurityState::NotScanned {
                                on_scan: self
                                    .security
                                    .is_available()
                                    .then(|| Message::ScanSecurityTarget(id.clone(), false)),
                            })
                        }
                    }
                    _ => None,
                });
                let inspector_latest =
                    self.selected_latest_target()
                        .and_then(|(id, image_ref, local_ctx)| {
                            let cache_key =
                                dockyard_editor::image_cache_key(&image_ref, local_ctx.as_ref());
                            if let Some((_, info)) =
                                self.latest_cache.get(&cache_key).filter(|(at, _)| {
                                    at.elapsed() < std::time::Duration::from_secs(600)
                                })
                            {
                                let can_pin = !self.is_read_only()
                                    && self.latest_service_and_project(&id).is_some_and(
                                        |(svc, proj)| {
                                            self.editor.as_ref().is_some_and(|e| {
                                                e.can_apply_service_image(&svc, proj.as_deref())
                                            }) || self.remote.as_ref().is_some_and(|r| {
                                                r.can_apply_service_image(&svc, proj.as_deref())
                                            })
                                        },
                                    );
                                let on_pin = can_pin
                                    .then(|| {
                                        info.recommended.clone().map(|tag| {
                                            (tag.clone(), Message::PinLatestImage(id.clone(), tag))
                                        })
                                    })
                                    .flatten();
                                let has_tags_ui = self.editor.is_some()
                                    || self.remote.as_ref().is_some_and(remote::Preview::visible);
                                let on_browse = has_tags_ui.then(|| {
                                    Message::BrowseLatestTags(
                                        image_ref.clone(),
                                        local_ctx.clone().map(Box::new),
                                    )
                                });
                                let on_copy_pull = Some(Message::CopyField(
                                    "pull command".into(),
                                    format!("docker pull {image_ref}"),
                                ));
                                Some(inspector::LatestImageState::Ready {
                                    info,
                                    on_pin,
                                    on_browse,
                                    on_copy_pull,
                                    on_refresh: Message::RefreshLatestImage(id),
                                })
                            } else if self.latest_in_flight.contains(&cache_key) {
                                Some(inspector::LatestImageState::Loading)
                            } else {
                                None
                            }
                        });
                if !fill_inspector {
                    upper = upper.push(crate::divider::vertical(|dx| {
                        Message::DragSplit(Split::Inspector, dx)
                    }));
                }
                let right_header = self.right_tabs();
                let right_body: Element<'_, Message> = if self.assistant_selected {
                    self.assistant_view()
                } else {
                    inspector::view(
                        &self.store,
                        &self.diagnostics,
                        self.selected.as_ref(),
                        fill_inspector && self.window.width > T.sizes.tree_width * 3.,
                        if fill_inspector {
                            Fill
                        } else {
                            iced::Length::Fixed(sizes.inspector)
                        },
                        self.labels_expanded,
                        copied_label,
                        (&drift_notices, show_diff),
                        inspector_security,
                        inspector_latest,
                        inspector::Links {
                            navigate: Message::Navigate,
                            show_fix: |service: &str| {
                                let prefix = format!("{service} · ");
                                let has_fix =
                                    self.editor
                                        .as_ref()
                                        .is_some_and(|editor| editor.fix_index(&prefix).is_some())
                                        || self.remote.as_ref().is_some_and(|remote| {
                                            remote.fix_index(&prefix).is_some()
                                        });
                                has_fix.then_some(Message::ShowFix(prefix))
                            },
                            show_definition: |id: &ResourceId| {
                                self.has_definition(id)
                                    .then(|| Message::ShowDefinition(id.clone()))
                            },
                            copy: Message::CopyField,
                            toggle_labels: Message::ToggleLabels,
                            investigate: Message::InvestigateAssistant,
                            investigate_stack: Message::Assistant(assistant::Action::Begin),
                        },
                        |snapshot| {
                            if snapshot.id.kind == ResourceKind::Image {
                                return self.image_inspector(snapshot);
                            }
                            if matches!(
                                snapshot.id.kind,
                                ResourceKind::Volume | ResourceKind::Network
                            ) {
                                return self.resource_inspector(snapshot);
                            }
                            self.lifecycle.as_ref().map(|controls| {
                                let launch = self.terminals.as_ref().map(|tabs| {
                                    tabs.launch(
                                        &self.store,
                                        snapshot,
                                        self.lifecycle_enabled() && !controls.busy(),
                                        lifecycle::can_exec(snapshot),
                                    )
                                    .map(Message::Terminal)
                                });
                                let files_button: Option<Element<'_, Message>> = if snapshot.id.kind
                                    == ResourceKind::Container
                                    && self.docker.is_some()
                                {
                                    let connected = matches!(
                                        self.store.connection(&self.backend),
                                        Some(ConnState::Connected { .. })
                                    );
                                    Some(
                                        button(
                                            container(text("Files…").size(T.fonts.log_size))
                                                .center_x(Fill)
                                                .center_y(U * 7.5),
                                        )
                                        .padding(0)
                                        .width(Fill)
                                        .height(U * 7.5)
                                        .style(secondary_button_style)
                                        .on_press_maybe(connected.then(|| {
                                            Message::OpenContainerFiles(snapshot.id.clone())
                                        }))
                                        .into(),
                                    )
                                } else {
                                    None
                                };
                                let base = controls.view(
                                    &self.store,
                                    snapshot,
                                    self.lifecycle_enabled(),
                                    launch,
                                    files_button,
                                    Message::Lifecycle,
                                );
                                let base = if snapshot.is_standalone_container() {
                                    let enabled = self.lifecycle_enabled()
                                        && !controls.busy()
                                        && snapshot.can_edit_container();
                                    let edit = button(
                                        container(text("Edit container…").size(T.fonts.log_size))
                                            .center_x(Fill)
                                            .center_y(U * 7.5),
                                    )
                                    .padding(0)
                                    .width(Fill)
                                    .height(U * 7.5)
                                    .style(secondary_button_style)
                                    .on_press_maybe(
                                        enabled.then(|| Message::OpenEdit(snapshot.id.clone())),
                                    );
                                    column![base, edit].spacing(U * 1.5).into()
                                } else {
                                    base
                                };
                                let networks = self.resource_forms.as_ref().and_then(|forms| {
                                    forms.container_section(
                                        &self.store,
                                        snapshot,
                                        self.lifecycle_enabled(),
                                        Message::ResourceForms,
                                    )
                                });
                                match networks {
                                    Some(section) => column![base, section].spacing(U * 2.0).into(),
                                    None => base,
                                }
                            })
                        },
                    )
                };
                upper.push(
                    container(column![right_header, h_divider(), right_body].height(Fill))
                        .width(if fill_inspector {
                            Fill
                        } else {
                            iced::Length::Fixed(sizes.inspector)
                        })
                        .height(Fill),
                )
            }
        };
        let workspace = self.workspace(upper.into(), sizes.bottom);
        let has_editor =
            self.editor.is_some() || self.remote.as_ref().is_some_and(remote::Preview::visible);
        let copied_toast = self
            .copied
            .as_ref()
            .filter(|(_, at)| at.elapsed() < std::time::Duration::from_secs(3))
            .map(|(lbl, _)| {
                container(
                    text(format!("Copied {lbl}"))
                        .size(11.0)
                        .font(font_ui_medium())
                        .color(color(T.status.ok)),
                )
                .padding([U * 0.25, U * 1.5])
                .style(|_| container::Style {
                    background: Some(color(T.bg.ok).into()),
                    border: iced::border::rounded(U),
                    ..Default::default()
                })
            });
        let status = row![
            container(Space::new())
                .width(U * 1.75)
                .height(U * 1.75)
                .style(move |_| container::Style::default()
                    .background(color(dot))
                    .border(iced::border::rounded(U))),
            text(connection)
                .size(T.fonts.log_size)
                .color(color(T.text.secondary)),
            matches!(state, Some(ConnState::Connected { .. })).then(|| self.status_links()),
            Space::new().width(Fill),
            copied_toast,
            self.notice
                .as_ref()
                .filter(|n| n.visible())
                .map(resource_forms::notice_toast),
            has_editor.then(|| {
                text("LF  ·  UTF-8  ·  2 spaces")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted))
            }),
        ]
        .align_y(Center)
        .spacing(U * 3.)
        .padding([0., U * 3.])
        .height(T.sizes.status_bar);
        let is_production = self.is_production();
        let toolbar_container: Element<'_, Message> = if is_production {
            column![
                container(toolbar).style(|_| container::Style {
                    background: Some(color(T.bg.error).into()),
                    ..Default::default()
                }),
                container(Space::new())
                    .width(Fill)
                    .height(1.0)
                    .style(|_| container::Style::default().background(color(T.border.error_hint))),
            ]
            .into()
        } else {
            container(toolbar).style(panel).into()
        };
        let root: Element<'_, Message> = column![
            toolbar_container,
            compose_banner,
            row![
                container(strip).style(panel),
                workspace,
                container(right_strip).style(panel),
            ]
            .spacing(U / 4.)
            .height(Fill),
            container(status).style(panel)
        ]
        .spacing(U / 4.)
        .into();

        if let Some(modal) = self.settings_modal.view() {
            return stack![root, modal.map(Message::SettingsModal)].into();
        }
        if let Some(stacks) = &self.stacks
            && stacks.is_modal_open()
        {
            let ctx = self.stack_context();
            if let Some(modal) = stacks.modal_view(self.window, &ctx) {
                return stack![root, modal.map(Message::Stacks)].into();
            }
        }
        if let Some(modal) = self
            .image_actions
            .as_ref()
            .and_then(|controls| controls.view(self.lifecycle_enabled()))
        {
            return stack![root, modal.map(Message::ImageActions)].into();
        }
        if let Some(modal) = self
            .prune
            .as_ref()
            .and_then(|controls| controls.view(self.lifecycle_enabled()))
        {
            return stack![root, modal.map(Message::Prune)].into();
        }
        if let Some(modal) = self
            .resource_forms
            .as_ref()
            .and_then(|controls| controls.view(self.lifecycle_enabled()))
        {
            return stack![root, modal.map(Message::ResourceForms)].into();
        }
        if let Some(connections) = &self.connections
            && connections.is_modal_open()
        {
            stack![
                root,
                connections
                    .modal_view(self.window)
                    .map(Message::Connections)
            ]
            .into()
        } else if let Some(files) = &self.files {
            stack![root, files.view(self.window).map(Message::Files)].into()
        } else if let Some(stacks) = &self.stacks
            && stacks.is_dropdown_open()
        {
            let ctx = self.stack_context();
            stack![
                root,
                stacks.dropdown_view(self.window, &ctx).map(Message::Stacks)
            ]
            .into()
        } else if let Some(connections) = &self.connections
            && connections.is_dropdown_open()
        {
            stack![
                root,
                connections
                    .dropdown_view(self.window)
                    .map(Message::Connections)
            ]
            .into()
        } else if self.switcher.open {
            stack![root, self.switcher.view().map(Message::Switcher)].into()
        } else if self.search.open {
            stack![root, self.search.view().map(Message::Search)].into()
        } else if let Some(menu) = self.menu.view(self.window) {
            stack![root, menu.map(Message::Menu)].into()
        } else if !self.dock.logs_floating()
            && let Some(picker) = self.logs.picker_view(self.window, sizes.bottom)
        {
            stack![root, picker.map(Message::Logs)].into()
        } else {
            root
        }
    }

    fn empty_editor_view(&self) -> Element<'_, Message> {
        let mod_key = if cfg!(target_os = "macos") {
            "⌘"
        } else {
            "Ctrl+"
        };
        let hint_row =
            |label: &'static str, shortcut: String, msg: Message| -> Element<'_, Message> {
                let keycap = container(
                    text(shortcut)
                        .size(11.0)
                        .font(crate::font_code())
                        .color(color(T.text.muted)),
                )
                .padding([U * 0.5, U * 1.5])
                .style(|_| container::Style {
                    background: Some(color(T.bg.panel).into()),
                    border: iced::Border {
                        color: color(T.border.divider),
                        width: 1.0,
                        radius: U.into(),
                    },
                    ..Default::default()
                });
                button(
                    row![
                        text(label)
                            .size(T.fonts.log_size)
                            .color(color(T.text.secondary)),
                        Space::new().width(Fill),
                        keycap,
                    ]
                    .align_y(Center),
                )
                .width(Fill)
                .padding([U * 1.25, U * 2.0])
                .style(ghost_button_style(false))
                .on_press(msg)
                .into()
            };

        let mut actions = column![hint_row(
            "Search Everywhere",
            format!("{mod_key}K"),
            Message::OpenSearch,
        )]
        .spacing(U * 0.75)
        .width(260.0);
        if self.stacks.is_some() {
            actions = actions
                .push(hint_row(
                    "New Compose Stack",
                    format!("{mod_key}N"),
                    Message::Stacks(stacks::Message::OpenNewWizard),
                ))
                .push(hint_row(
                    "Open Compose File",
                    format!("{mod_key}O"),
                    Message::Stacks(stacks::Message::PickComposeFile),
                ));
        }

        container(
            column![
                crate::logo::welcome_lockup("Select a Compose stack to edit its YAML"),
                actions,
            ]
            .spacing(U * 6.0)
            .align_x(Center),
        )
        .center(Fill)
        .width(Fill)
        .height(Fill)
        .clip(true)
        .style(|_| container::Style {
            background: Some(color(T.bg.editor).into()),
            ..Default::default()
        })
        .into()
    }

    fn bottom_panel<'a>(
        &'a self,
        problem_rows: &[problems::Row],
        tab: Tab,
        group: bool,
        width: f32,
    ) -> Element<'a, Message> {
        let count = problems::count(problem_rows);
        let include = |t| {
            if group {
                self.dock.place(t) == Place::Tabs
            } else {
                t == tab
            }
        };
        let compose_open = include(Tab::Compose) && self.compose_output.tab_open();
        let security_active = tab == Tab::Security;
        let compose_active = tab == Tab::Compose;
        let problems_active = tab == Tab::Problems;
        let host_terminal_active = tab == Tab::HostTerminal;
        let mut tabs = row![].align_y(Center);
        if include(Tab::Logs) {
            tabs = tabs.push(bottom_tab(
                text("Logs").size(T.fonts.ui_size).into(),
                tab == Tab::Logs,
                Tab::Logs,
            ));
        }

        if compose_open && let Some((label, run_state)) = self.compose_output.tab_label() {
            let (glyph, tint) = match run_state {
                compose_output::RunState::Running => ("●", T.status.warn),
                compose_output::RunState::Succeeded => ("\u{2713}", T.status.ok),
                compose_output::RunState::Failed => ("\u{2717}", T.text.error),
            };
            let select_btn = button(
                container(
                    row![
                        text(glyph).size(T.fonts.log_size).color(color(tint)),
                        text(label).size(T.fonts.ui_size),
                    ]
                    .spacing(U)
                    .align_y(Center),
                )
                .padding([0., U * 2.5])
                .center_y(T.sizes.panel_header - U / 2.),
            )
            .padding(0)
            .style(editor::tab_style(compose_active));
            let select_btn = dock::tab(select_btn, Tab::Compose);
            let close_btn = button(text("×").size(T.fonts.ui_size))
                .padding([U / 2., U * 1.5])
                .style(ghost_button_style(false))
                .on_press(Message::CloseComposeOutputTab);
            tabs = tabs.push(
                container(column![
                    row![select_btn, close_btn].align_y(Center),
                    editor::tab_underline(compose_active),
                ])
                .width(iced::Length::Shrink)
                .style(move |_| {
                    container::Style::default().background(color(if compose_active {
                        T.bg.editor
                    } else {
                        T.bg.panel
                    }))
                }),
            );
        }

        if let Some(terminals) = &self.terminals {
            for (id, name, _) in terminals.tab_entries() {
                if !include(Tab::Terminal(id)) {
                    continue;
                }
                let is_active = tab == Tab::Terminal(id);
                let select_btn = button(
                    container(text(name).size(T.fonts.ui_size))
                        .padding([0., U * 2.5])
                        .center_y(T.sizes.panel_header - U / 2.),
                )
                .padding(0)
                .style(editor::tab_style(is_active));
                let select_btn = dock::tab(select_btn, Tab::Terminal(id));
                let close_btn = button(text("×").size(T.fonts.ui_size))
                    .padding([U / 2., U * 1.5])
                    .style(ghost_button_style(false))
                    .on_press(Message::Terminal(terminal::Message::Close(id)));
                tabs = tabs.push(
                    container(column![
                        row![select_btn, close_btn].align_y(Center),
                        editor::tab_underline(is_active),
                    ])
                    .width(iced::Length::Shrink)
                    .style(move |_| {
                        container::Style::default().background(color(if is_active {
                            T.bg.editor
                        } else {
                            T.bg.panel
                        }))
                    }),
                );
            }
        }

        if include(Tab::Security) {
            tabs = tabs.push(bottom_tab(
                self.security.tab_label(),
                security_active,
                Tab::Security,
            ));
        }
        if include(Tab::Problems) {
            tabs = tabs.push(bottom_tab(
                problems::label(count),
                problems_active,
                Tab::Problems,
            ));
        }
        if include(Tab::HostTerminal) {
            tabs = tabs.push(bottom_tab(
                text("Host Terminal").size(T.fonts.ui_size).into(),
                host_terminal_active,
                Tab::HostTerminal,
            ));
        }
        let tab_strip =
            scrollable(tabs).direction(scrollable::Direction::Horizontal(Default::default()));
        let selected_security_target = if security_active {
            self.selected.as_ref().and_then(|id| {
                security::scannable_label(&self.store, id).map(|label| (id.clone(), label))
            })
        } else {
            None
        };

        let right_controls: Element<'a, Message> = if problems_active {
            row![
                Space::new().width(Fill),
                text(problems::summary_text(problem_rows))
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            ]
            .width(Fill)
            .align_y(Center)
            .into()
        } else if security_active {
            let active_count = security::collect_active_targets(&self.store, &self.backend).len();
            self.security
                .toolbar_controls(active_count, selected_security_target.clone())
                .map(Message::Security)
        } else if let Tab::Terminal(id) = tab
            && let Some((status, is_error)) = self.terminals.as_ref().and_then(|t| t.status(id))
        {
            row![
                Space::new().width(Fill),
                text(status)
                    .size(T.fonts.log_size)
                    .color(color(if is_error {
                        T.text.error
                    } else {
                        T.text.secondary
                    })),
            ]
            .width(Fill)
            .align_y(Center)
            .into()
        } else if host_terminal_active {
            self.host_terminal
                .toolbar_controls()
                .map(Message::HostTerminal)
        } else if compose_active {
            self.compose_output
                .toolbar_controls()
                .map(Message::ComposeOutput)
        } else {
            self.logs.toolbar_controls().map(Message::Logs)
        };

        let narrow = width < 1150.;
        let tabs = tab_strip.width(if narrow { Fill } else { iced::Length::Shrink });
        let controls = scrollable(right_controls)
            .direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new().width(2).scroller_width(2),
            ))
            .width(Fill);
        let header: Element<'a, Message> = if narrow {
            column![tabs, controls].into()
        } else {
            row![tabs, controls].spacing(4).align_y(Center).into()
        };
        let header = container(header)
            .padding(iced::Padding::default().right(4))
            .width(Fill)
            .style(panel);

        let body: Element<'a, Message> = if problems_active {
            problems::body_view(problem_rows).map(Message::Problems)
        } else if security_active {
            let can_browse_tags =
                self.editor.is_some() || self.remote.as_ref().is_some_and(remote::Preview::visible);
            self.security
                .body_view(
                    &self.store,
                    &self.backend,
                    selected_security_target,
                    &|report| self.can_apply_security_update(report),
                    &|id| self.container_service_and_project(id).is_some(),
                    can_browse_tags,
                    width < 560.,
                )
                .map(Message::Security)
        } else if let Tab::Terminal(id) = tab
            && let Some(term_body) = self.terminals.as_ref().and_then(|t| t.body(id))
        {
            term_body.map(Message::Terminal)
        } else if host_terminal_active {
            self.host_terminal
                .body_view(!self.overlay_open())
                .map(Message::HostTerminal)
        } else if compose_active {
            self.compose_output.body_view().map(Message::ComposeOutput)
        } else {
            self.logs.body_view().map(Message::Logs)
        };

        container(column![header, h_divider(), body].height(Fill))
            .width(Fill)
            .style(|_| container::Style::default().background(color(T.bg.editor)))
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
                    tooltip_box(format!("Show next {name} container")),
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

fn bottom_tab<'a>(content: Element<'a, Message>, active: bool, tab: Tab) -> Element<'a, Message> {
    dock::tab(
        button(
            column![
                container(content)
                    .padding([0., U * 3.])
                    .center_y(T.sizes.panel_header - U / 2.),
                editor::tab_underline(active),
            ]
            .width(iced::Length::Shrink),
        )
        .padding(0)
        .style(editor::tab_style(active)),
        tab,
    )
}

fn panel(_: &iced::Theme) -> container::Style {
    container::Style::default().background(color(T.bg.panel))
}

#[derive(Debug, Clone, Copy)]
enum Tool {
    Services,
    Images,
    Volumes,
    Networks,
    Inspector,
    Terminal,
    HostTerminal,
    ComposeOutput,
    Logs,
    Security,
    Problems,
}

impl Tool {
    fn panel(self) -> Option<tree::Panel> {
        match self {
            Self::Services => Some(tree::Panel::Services),
            Self::Images => Some(tree::Panel::Images),
            Self::Volumes => Some(tree::Panel::Volumes),
            Self::Networks => Some(tree::Panel::Networks),
            _ => None,
        }
    }
}

pub(crate) fn tool_style(active: bool) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    ghost_button_style(active)
}

fn tool(id: Tool, title: impl Into<String>, active: bool) -> Element<'static, Message> {
    tool_in_width(
        id,
        title,
        active,
        T.sizes.strip_icon_width,
        tooltip::Position::Right,
    )
}

fn tool_in_width(
    id: Tool,
    title: impl Into<String>,
    active: bool,
    width: f32,
    position: tooltip::Position,
) -> Element<'static, Message> {
    let size = U * 4.5;
    let icon = canvas(ToolIcon { tool: id, active })
        .width(size)
        .height(size);
    tooltip(
        button(
            container(icon)
                .center_x(width)
                .center_y(T.sizes.strip_icon_height),
        )
        .padding(0)
        .style(tool_style(active))
        .on_press(Message::Tool(id)),
        tooltip_box(title),
        position,
    )
    .into()
}

struct SearchIcon {
    active: bool,
}

impl canvas::Program<Message> for SearchIcon {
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
            b.circle(p(7., 7.), bounds.width * 4.5 / 16.);
            b.move_to(p(10.5, 10.5));
            b.line_to(p(14., 14.));
        });
        frame.stroke(
            &path,
            canvas::Stroke::default()
                .with_width(1.4)
                .with_line_cap(canvas::LineCap::Round)
                .with_color(color(if self.active {
                    T.text.on_accent
                } else {
                    T.text.secondary
                })),
        );
        vec![frame.into_geometry()]
    }
}

struct ToolIcon {
    tool: Tool,
    active: bool,
}

impl canvas::Program<Message> for ToolIcon {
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
            match self.tool {
                Tool::Services => {
                    for y in [2., 10.] {
                        b.rectangle(p(2., y), Size::new(bounds.width * 0.75, bounds.height / 4.));
                        line(b, 4., y + 2., 5., y + 2.);
                    }
                }
                Tool::Inspector => {
                    b.rectangle(
                        p(2., 2.),
                        Size::new(bounds.width * 12. / 16., bounds.height * 12. / 16.),
                    );
                    line(b, 10., 2., 10., 14.);
                }
                Tool::Terminal => {
                    b.rectangle(
                        p(1.5, 2.5),
                        Size::new(bounds.width * 13. / 16., bounds.height * 11. / 16.),
                    );
                    line(b, 4.5, 6., 6.5, 8.);
                    b.line_to(p(4.5, 10.));
                    line(b, 8., 10.5, 11.5, 10.5);
                }
                Tool::HostTerminal => {
                    b.rectangle(
                        p(1.5, 2.),
                        Size::new(bounds.width * 13. / 16., bounds.height * 9.5 / 16.),
                    );
                    line(b, 4.2, 5., 6.2, 6.75);
                    b.line_to(p(4.2, 8.5));
                    line(b, 7.8, 8.75, 11.2, 8.75);
                    line(b, 8., 11.5, 8., 14.);
                    line(b, 4.5, 14., 11.5, 14.);
                }
                Tool::ComposeOutput => {
                    b.move_to(p(2.5, 3.));
                    b.line_to(p(6., 5.5));
                    b.line_to(p(2.5, 8.));
                    b.close();
                    line(b, 8.5, 5.5, 14., 5.5);
                    line(b, 2.5, 10.5, 14., 10.5);
                    line(b, 2.5, 13.5, 11., 13.5);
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
                Tool::Security => {
                    b.move_to(p(8., 2.));
                    b.line_to(p(13.5, 4.2));
                    b.line_to(p(13.5, 8.2));
                    b.quadratic_curve_to(p(13.5, 12.2), p(8., 14.5));
                    b.quadratic_curve_to(p(2.5, 12.2), p(2.5, 8.2));
                    b.line_to(p(2.5, 4.2));
                    b.close();
                }
                Tool::Images => {
                    b.move_to(p(8., 1.));
                    for (x, y) in [(14., 4.), (14., 12.), (8., 15.), (2., 12.), (2., 4.)] {
                        b.line_to(p(x, y))
                    }
                    b.close();
                    line(b, 2., 4., 8., 7.);
                    b.line_to(p(14., 4.));
                    line(b, 8., 7., 8., 15.);
                }
                Tool::Volumes => {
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
                Tool::Networks => {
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
        let stroke_color = if self.active {
            T.text.on_accent
        } else {
            T.text.secondary
        };
        frame.stroke(
            &path,
            canvas::Stroke::default()
                .with_width(U * 0.325)
                .with_line_cap(canvas::LineCap::Round)
                .with_line_join(canvas::LineJoin::Round)
                .with_color(color(stroke_color)),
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
            extra_files: Vec::new(),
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
            extra_files: Vec::new(),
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
        let _ = shell.select(redis_container.clone(), false);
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
    fn right_panel_tabs_switch_without_changing_selection() {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        let (mut shell, _) = Shell::boot(store, backend.id(), None, None);
        assert!(!shell.assistant_selected);
        let selected = shell.selected.clone();
        let _ = shell.update(Message::SelectAssistant(true));
        assert!(shell.assistant_selected);
        assert_eq!(shell.selected, selected);
        let _ = shell.update(Message::SelectAssistant(false));
        assert!(!shell.assistant_selected);
    }

    #[test]
    fn left_strip_panels_switch_toggle_and_show_only_their_rows() {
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
            logs: false,
            stats: false,
        });
        let project = store
            .by_kind(&backend.id(), ResourceKind::ComposeProject)
            .into_iter()
            .next()
            .unwrap();
        let image = store
            .by_kind(&backend.id(), ResourceKind::Image)
            .into_iter()
            .next()
            .unwrap();
        let volume = store
            .by_kind(&backend.id(), ResourceKind::Volume)
            .into_iter()
            .next()
            .unwrap();
        let network = store
            .by_kind(&backend.id(), ResourceKind::Network)
            .into_iter()
            .next()
            .unwrap();

        assert!(shell.show_tree);
        assert_eq!(shell.tree.panel(), tree::Panel::Services);
        assert_eq!(shell.tree.panel().title(), "Services");
        assert!(shell.tree.contains(&project));
        assert!(!shell.tree.contains(&image));
        assert!(!shell.tree.contains(&volume));
        assert!(!shell.tree.contains(&network));

        for (tool, panel, id) in [
            (Tool::Images, tree::Panel::Images, &image),
            (Tool::Volumes, tree::Panel::Volumes, &volume),
            (Tool::Networks, tree::Panel::Networks, &network),
        ] {
            let _ = shell.update(Message::Tool(tool));
            assert!(shell.show_tree);
            assert_eq!(shell.tree.panel(), panel);
            assert_eq!(shell.tree.panel().title(), panel.title());
            assert!(shell.tree.contains(id));
            assert!(!shell.tree.contains(&project));
        }

        // Switching back to Services swaps the single left panel slot.
        let _ = shell.update(Message::Tool(Tool::Services));
        assert!(shell.show_tree);
        assert_eq!(shell.tree.panel(), tree::Panel::Services);
        assert!(shell.tree.contains(&project));
        assert!(!shell.tree.contains(&image));

        // Clicking the active icon closes the left panel; another icon reopens it.
        let _ = shell.update(Message::Tool(Tool::Services));
        assert!(!shell.show_tree);
        let _ = shell.update(Message::Tool(Tool::Networks));
        assert!(shell.show_tree);
        assert_eq!(shell.tree.panel(), tree::Panel::Networks);
        let _ = shell.update(Message::Tool(Tool::Networks));
        assert!(!shell.show_tree);
    }

    #[test]
    fn navigating_to_resources_opens_their_dedicated_left_panel() {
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
            logs: false,
            stats: false,
        });
        let find = |kind, name: &str| {
            store
                .by_kind(&backend.id(), kind)
                .into_iter()
                .find(|id| store.get(id).is_some_and(|s| s.name == name))
                .unwrap()
        };
        let container = find(ResourceKind::Container, "dev-stack-redis-1");
        let image = find(ResourceKind::Image, "redis:7.4");
        let volume = find(ResourceKind::Volume, "buildcache");
        let network = find(ResourceKind::Network, "bridge");

        for (id, panel) in [
            (&container, tree::Panel::Services),
            (&image, tree::Panel::Images),
            (&volume, tree::Panel::Volumes),
            (&network, tree::Panel::Networks),
        ] {
            shell.show_tree = true;
            shell.open_panel(tree::Panel::Services);
            let _ = shell.update(Message::Navigate(id.clone()));
            assert_eq!(shell.tree.panel(), panel);
            assert!(shell.show_tree);
            assert!(shell.tree.contains(id));
            assert_eq!(shell.selected.as_ref(), Some(id));
        }

        for (query, id, panel) in [
            ("image redis:7.4", &image, tree::Panel::Images),
            ("volume buildcache", &volume, tree::Panel::Volumes),
            ("network bridge", &network, tree::Panel::Networks),
        ] {
            shell.show_tree = false;
            shell.open_panel(tree::Panel::Services);
            let _ = shell.update(Message::OpenSearch);
            let _ = shell.update(Message::Search(search::Message::Query(query.into())));
            let _ = shell.update(Message::Search(search::Message::Accept));
            assert_eq!(shell.tree.panel(), panel);
            assert!(shell.show_tree);
            assert!(shell.tree.contains(id));
            assert_eq!(shell.selected.as_ref(), Some(id));
        }

        // A status-bar container jump from a resource panel returns to Services.
        let _ = shell.update(Message::Tool(Tool::Images));
        assert_eq!(shell.tree.panel(), tree::Panel::Images);
        let _ = shell.update(Message::NextStatus(0));
        assert!(shell.show_tree);
        assert_eq!(shell.tree.panel(), tree::Panel::Services);
        assert!(shell.tree.contains(shell.selected.as_ref().unwrap()));

        // Remote inspect and Problems selection switch the left panel by kind too.
        shell.open_panel(tree::Panel::Services);
        let _ = shell.update(Message::Editor(editor::Message::Inspect(volume.clone())));
        assert_eq!(shell.tree.panel(), tree::Panel::Volumes);
        assert!(shell.tree.contains(&volume));
        let _ = shell.update(Message::Problems(problems::Message::Open(
            problems::Target::Container(container.clone()),
        )));
        assert_eq!(shell.tree.panel(), tree::Panel::Services);
        assert!(shell.tree.contains(&container));
        assert_eq!(shell.selected.as_ref(), Some(&container));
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
        let _ = shell.select(other, false);
        let _ = shell.update(Message::Problems(problems::Message::Open(
            problems::Target::Container(id.clone()),
        )));
        assert_eq!(shell.selected, Some(id));
        assert!(shell.prefer_inspector);
    }

    #[test]
    fn click_and_show_definition_jump_to_compose_service() {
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

        // Clicking a Compose container row in Services jumps to its definition.
        let _ = shell.update(Message::Editor(editor::Message::Select(1)));
        shell.prefer_inspector = true;
        let _ = shell.update(Message::Tree(tree::Message::Filter("redis".into())));
        assert_eq!(shell.tree.update(tree::Message::Select(0)), None);
        // Locate the redis row index in the unfiltered tree.
        let _ = shell.update(Message::Tree(tree::Message::ClearFilter));
        let redis_idx = (0..20)
            .find(|&i| matches!(shell.tree.update(tree::Message::Select(i)), Some(tree::Action::Select(ref id)) if id == &redis))
            .unwrap();
        let _ = shell.update(Message::Tree(tree::Message::ClearFilter));
        let _ = shell.update(Message::Tree(tree::Message::Select(redis_idx)));
        assert!(!shell.prefer_inspector);
        assert_eq!(shell.selected.as_ref(), Some(&redis));
        assert_eq!(shell.editor.as_ref().unwrap().active_tab(), 0);
    }

    #[test]
    fn clicking_project_or_standalone_container_does_not_jump_to_definition() {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let standalone = ResourceId::new(&backend.id(), ResourceKind::Container, "standalone");
        let mut snapshot = backend
            .data()
            .resources
            .iter()
            .find(|r| r.name == "dev-stack-redis-1")
            .unwrap()
            .clone();
        snapshot.id = standalone.clone();
        snapshot.name = "standalone".into();
        snapshot.parent = None;
        store.apply(BackendEvent::Upsert(snapshot));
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
        let _ = shell.update(Message::Editor(editor::Message::Select(1)));
        assert_eq!(shell.editor.as_ref().unwrap().active_tab(), 1);

        let project_idx = (0..20)
            .find(|&i| {
                matches!(
                    shell.tree.update(tree::Message::Select(i)),
                    Some(tree::Action::Select(ref id)) if id.kind == ResourceKind::ComposeProject
                )
            })
            .unwrap();
        let _ = shell.update(Message::Tree(tree::Message::ClearFilter));
        let _ = shell.update(Message::Tree(tree::Message::Select(project_idx)));
        assert_eq!(
            shell.selected.as_ref().map(|id| id.kind),
            Some(ResourceKind::ComposeProject)
        );
        assert_eq!(shell.editor.as_ref().unwrap().active_tab(), 1);

        let standalone_idx = (0..40)
            .find(|&i| {
                matches!(
                    shell.tree.update(tree::Message::Select(i)),
                    Some(tree::Action::Select(ref id)) if id == &standalone
                )
            })
            .unwrap();
        let _ = shell.update(Message::Tree(tree::Message::ClearFilter));
        let _ = shell.update(Message::Tree(tree::Message::Select(standalone_idx)));
        assert_eq!(shell.selected.as_ref(), Some(&standalone));
        assert_eq!(shell.editor.as_ref().unwrap().active_tab(), 1);
    }

    #[test]
    fn split_drags_preserve_the_editor_and_restore_sizes_after_window_resize() {
        let (mut shell, _) = Shell::boot(
            Store::new(Default::default()),
            BackendId("docker:local".into()),
            Some(Workspace::Examples(vec![], None)),
            None,
        );
        let original = shell.window;
        let _ = shell.update(Message::DragSplit(Split::Tree, 40.));
        let _ = shell.update(Message::DragSplit(Split::Inspector, -30.));
        let _ = shell.update(Message::DragSplit(Split::Bottom, -60.));
        let sized = shell.panel_sizes();
        assert_eq!(sized.tree, T.sizes.tree_width + 40.);
        assert_eq!(sized.inspector, 342.);
        assert_eq!(sized.bottom, T.sizes.logs_height + 60.);
        let _ = shell.update(Message::Resize(Size::new(800., 610.)));
        let small = shell.panel_sizes();
        assert!(shell.compact());
        assert_eq!(small.inspector, 0.);
        assert!(small.bottom < sized.bottom);
        let _ = shell.update(Message::Resize(original));
        assert_eq!(shell.panel_sizes().inspector, sized.inspector);
        assert_eq!(shell.panel_sizes().bottom, sized.bottom);
        let _ = shell.update(Message::DragSplit(Split::Tree, 5000.));
        let limit = shell.panel_sizes();
        assert_eq!(limit.inspector, sized.inspector);
        assert!(limit.tree + limit.inspector <= original.width - 360.);
        let _ = shell.update(Message::DragSplit(Split::Tree, -1.));
        assert_eq!(shell.panel_sizes().tree, limit.tree - 1.);
        let _ = shell.update(Message::DragSplit(Split::Bottom, 5000.));
        assert_eq!(shell.panel_sizes().bottom, 112.);
    }

    #[test]
    fn right_stripe_inspector_toggles_wide_and_compact_and_next_status_reopens() {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let (mut shell, _) = Shell::boot(
            store,
            backend.id(),
            Some(Workspace::Examples(vec![], None)),
            None,
        );
        let _ = shell.update(Message::Refresh {
            resources: true,
            logs: true,
            stats: false,
        });
        assert!(!shell.compact());
        assert!(shell.show_inspector);
        let _ = shell.update(Message::Tool(Tool::Inspector));
        assert!(!shell.show_inspector);
        let _ = shell.update(Message::NextStatus(1));
        assert!(shell.show_inspector);
        assert!(shell.prefer_inspector);

        let _ = shell.update(Message::Resize(Size::new(
            T.sizes.tree_width * 2.5,
            T.sizes.window_height,
        )));
        assert!(shell.compact());
        let _ = shell.update(Message::Tool(Tool::Inspector));
        assert!(!shell.prefer_inspector);
        let _ = shell.update(Message::Tool(Tool::Inspector));
        assert!(shell.prefer_inspector);
    }

    #[test]
    fn inspecting_image_preserves_container_log_scope() {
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
        let _ = shell.select(redis.clone(), false);
        assert_eq!(shell.logs.scope(), Some("dev-stack-redis-1"));
        let _ = shell.select(image.clone(), false);
        assert_eq!(shell.selected.as_ref(), Some(&image));
        assert_eq!(shell.logs.scope(), Some("dev-stack-redis-1"));
    }

    #[test]
    fn cmd_k_search_everywhere_selects_resource_and_escape_cancels_confirmations() {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        store.apply(BackendEvent::Connection(
            backend.id(),
            backend.data().connection.clone(),
        ));
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let (commands, _) = tokio::sync::mpsc::channel(2);
        let (mut shell, _) = Shell::boot(
            store.clone(),
            backend.id(),
            Some(Workspace::Examples(
                vec![],
                Some(ComposeActions {
                    project: dockyard_core::ProjectRef {
                        name: "dev-stack".into(),
                        files: vec![],
                        workdir: Default::default(),
                    },
                    commands,
                    endpoint: "Fixture".into(),
                }),
            )),
            None,
        );
        let _ = shell.update(Message::Refresh {
            resources: true,
            logs: true,
            stats: false,
        });

        let _ = shell.update(Message::OpenSearch);
        assert!(shell.search.open);
        let _ = shell.update(Message::Search(search::Message::Query(
            "container redis".into(),
        )));
        let _ = shell.update(Message::Search(search::Message::Accept));
        assert!(!shell.search.open);
        assert!(
            shell
                .selected
                .as_ref()
                .and_then(|id| store.get(id))
                .is_some_and(|s| s.name == "dev-stack-redis-1")
        );

        let _ = shell.update(Message::Compose(compose::Message::Up));
        assert!(shell.controls.as_ref().unwrap().has_confirmation());
        let _ = shell.update(Message::Key {
            key: Key::Named(Named::Escape),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Escape),
            modifiers: Modifiers::empty(),
            captured: false,
        });
        assert!(!shell.controls.as_ref().unwrap().has_confirmation());
    }

    #[test]
    fn double_clicking_project_without_editor_toggles_collapse() {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let (mut shell, _) = Shell::boot(store.clone(), backend.id(), None, None);
        let _ = shell.update(Message::Refresh {
            resources: true,
            logs: false,
            stats: false,
        });
        let project = store
            .by_kind(&backend.id(), ResourceKind::ComposeProject)
            .into_iter()
            .next()
            .unwrap();
        let _ = shell.update(Message::Tree(tree::Message::Select(1)));
        let _ = shell.update(Message::Tree(tree::Message::Select(1)));
        assert_eq!(shell.selected.as_ref(), Some(&project));
        assert_eq!(shell.tree.update(tree::Message::Select(2)), None);
        // Double-click again expands it back.
        let _ = shell.update(Message::Tree(tree::Message::Select(1)));
        let _ = shell.update(Message::Tree(tree::Message::Select(1)));
        assert!(shell.tree.update(tree::Message::Select(2)).is_some());
    }

    #[test]
    fn tree_context_menu_routes_lifecycle_through_confirmation_and_escape_closes() {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        store.apply(BackendEvent::Connection(
            backend.id(),
            backend.data().connection.clone(),
        ));
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let (commands, mut rx) = tokio::sync::mpsc::channel(4);
        let (mut shell, _) = Shell::boot(
            store.clone(),
            backend.id(),
            Some(Workspace::Examples(vec![], None)),
            Some(DockerActions {
                commands,
                endpoint: "Fixture".into(),
                fake: true,
            }),
        );
        let _ = shell.update(Message::Refresh {
            resources: true,
            logs: false,
            stats: false,
        });

        let api_row = 2; // Host (0) -> dev-stack (1) -> api (2)
        let _ = shell.update(Message::Tree(tree::Message::ContextMenu(
            api_row,
            Point::new(80.0, 120.0),
        )));
        assert!(shell.menu.is_open());
        // Pick "Stop" via keyboard navigation and verify it opens the confirmation card.
        let _ = shell.update(Message::Key {
            key: Key::Named(Named::ArrowDown),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::ArrowDown),
            modifiers: Modifiers::empty(),
            captured: false,
        });
        let _ = shell.update(Message::Key {
            key: Key::Named(Named::ArrowDown),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::ArrowDown),
            modifiers: Modifiers::empty(),
            captured: false,
        });
        let _ = shell.update(Message::Key {
            key: Key::Named(Named::Enter),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Enter),
            modifiers: Modifiers::empty(),
            captured: false,
        });
        assert!(!shell.menu.is_open());
        assert!(shell.lifecycle.as_ref().unwrap().has_confirmation());
        assert!(rx.try_recv().is_err());

        // Re-open on redis and close with Escape.
        let _ = shell.update(Message::Tree(tree::Message::ContextMenu(
            6,
            Point::new(80.0, 200.0),
        )));
        assert!(shell.menu.is_open());
        let _ = shell.update(Message::Key {
            key: Key::Named(Named::Escape),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Escape),
            modifiers: Modifiers::empty(),
            captured: false,
        });
        assert!(!shell.menu.is_open());
    }

    #[test]
    fn live_diff_surface_detects_fix_drift_opens_view_and_reverts() {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        for stats in &backend.data().stats {
            for sample in &stats.samples {
                store.apply(BackendEvent::Stats(stats.resource.clone(), sample.clone()));
            }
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
        assert!(shell.service_diffs(&redis).is_empty());

        let _ = shell.update(Message::Editor(editor::Message::Apply(0)));
        assert_eq!(shell.service_diffs(&redis).len(), 1);
        let _ = shell.update(Message::ShowDiff(Some(redis.clone())));
        assert!(!shell.prefer_inspector);

        let _ = shell.update(Message::Editor(editor::Message::RevertDiff(0)));
        assert!(shell.service_diffs(&redis).is_empty());
    }

    #[test]
    fn remote_ssh_compose_edit_save_and_recreate_round_trips_through_shell() {
        use dockyard_core::{Command, ComposeFile, ComposeWrite, RemoteComposeAction};
        use iced::widget::text_editor::{Action, Edit};

        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        store.apply(BackendEvent::Connection(
            backend.id(),
            backend.data().connection.clone(),
        ));
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let project = store
            .by_kind(&backend.id(), ResourceKind::ComposeProject)
            .into_iter()
            .next()
            .unwrap();
        let redis = store
            .by_kind(&backend.id(), ResourceKind::Container)
            .into_iter()
            .find(|id| store.get(id).is_some_and(|s| s.name == "dev-stack-redis-1"))
            .unwrap();

        let (commands, mut rx) = tokio::sync::mpsc::channel(8);
        let (mut shell, _) = Shell::boot(
            store.clone(),
            backend.id(),
            Some(Workspace::Remote(|name| {
                Arc::new(dockyard_compose::Services::new(Some(name), None))
            })),
            Some(DockerActions {
                commands,
                endpoint: "ssh://rocky".into(),
                fake: false,
            }),
        );
        let _ = shell.update(Message::Refresh {
            resources: true,
            logs: false,
            stats: false,
        });

        let _ = shell.select(redis.clone(), false);
        let read_cmd = rx.try_recv().unwrap();
        let initial = "services:\n  redis:\n    image: redis:7.4\n    mem_limit: 64m\n".to_owned();
        store.apply(BackendEvent::ComposeFiles(
            read_cmd.id,
            vec![ComposeFile {
                path: "/app/data/stacks/dev-stack/compose.yaml".into(),
                source: Ok(initial.clone()),
            }],
        ));
        store.apply(BackendEvent::CommandDone(read_cmd.id, Ok(())));
        let _ = shell.update(Message::Refresh {
            resources: false,
            logs: false,
            stats: false,
        });
        assert!(shell.actions_enabled());

        // Edit via remote editor message -> dirty blocks Compose actions until saved.
        let _ = shell.update(Message::Remote(remote::Message::Editor(
            read_cmd.id,
            editor::Message::Action(Action::Edit(Edit::Paste(Arc::new("# edited\n".into())))),
        )));
        assert!(!shell.actions_enabled());

        // Cmd/Ctrl+S outside the editor triggers remote save.
        let _ = shell.update(Message::Key {
            key: Key::Character("s".into()),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::KeyS),
            modifiers: Modifiers::COMMAND,
            captured: false,
        });
        let write_cmd = rx.try_recv().unwrap();
        let expected_content = format!("# edited\n{initial}");
        assert_eq!(
            write_cmd.cmd,
            Command::WriteCompose(ComposeWrite {
                project: project.clone(),
                path: "/app/data/stacks/dev-stack/compose.yaml".into(),
                expected: initial,
                content: expected_content,
            })
        );
        store.apply(BackendEvent::CommandDone(write_cmd.id, Ok(())));
        let _ = shell.update(Message::Refresh {
            resources: false,
            logs: false,
            stats: false,
        });
        assert!(shell.actions_enabled());

        // Confirm Recreate redis -> dispatches RemoteCompose and opens Compose Output tab.
        let _ = shell.update(Message::Compose(compose::Message::Recreate("redis".into())));
        let _ = shell.update(Message::Compose(compose::Message::Confirm));
        let compose_cmd = rx.try_recv().unwrap();
        assert_eq!(
            compose_cmd.cmd,
            Command::RemoteCompose(project, RemoteComposeAction::Recreate("redis".into()))
        );
        assert!(shell.compose_output.tab_open());
        assert!(shell.show_compose_output);
        assert!(shell.compose_output.is_running());

        store.apply(BackendEvent::CommandOutput(
            compose_cmd.id,
            b"[+] Running 1/1\n \xe2\x9c\x94 Container dev-stack-redis-1  Recreated\n".to_vec(),
        ));
        store.apply(BackendEvent::CommandDone(compose_cmd.id, Ok(())));
        let _ = shell.update(Message::Refresh {
            resources: false,
            logs: false,
            stats: false,
        });
        assert!(!shell.compose_output.is_running());
        assert!(shell.show_compose_output);
        assert!(
            shell
                .compose_output
                .all_text()
                .contains("dev-stack-redis-1")
        );
    }

    #[test]
    fn compose_output_tab_switches_closes_reopens_and_surfaces_on_failure() {
        use compose::Message::{Confirm, Up};
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        store.apply(BackendEvent::Connection(
            backend.id(),
            backend.data().connection.clone(),
        ));
        let (commands, mut rx) = tokio::sync::mpsc::channel(2);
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
            extra_files: Vec::new(),
        };
        let (mut shell, _) = Shell::boot(store.clone(), backend.id(), Some(workspace), None);

        let _ = shell.update(Message::Compose(Up));
        let _ = shell.update(Message::Compose(Confirm));
        let cmd = rx.try_recv().unwrap();
        assert!(shell.compose_output.tab_open());
        assert!(shell.show_compose_output);

        // Switching to Logs or closing the tab hides Compose output, while ShowOutput reopens it.
        let _ = shell.update(Message::ShowLogsTab);
        assert!(!shell.show_compose_output);
        let _ = shell.update(Message::CloseComposeOutputTab);
        assert!(!shell.compose_output.tab_open());
        let _ = shell.update(Message::Compose(compose::Message::ShowOutput));
        assert!(shell.compose_output.tab_open());
        assert!(shell.show_compose_output);

        // Even if the user closed the tab while running, a failed command reopens and focuses it.
        let _ = shell.update(Message::CloseComposeOutputTab);
        assert!(!shell.compose_output.tab_open());
        store.apply(BackendEvent::CommandOutput(
            cmd.id,
            b"Error response from daemon: port is already allocated\n".to_vec(),
        ));
        store.apply(BackendEvent::CommandDone(
            cmd.id,
            Err(dockyard_core::BackendError::Failed("port conflict".into())),
        ));
        let _ = shell.update(Message::Refresh {
            resources: false,
            logs: false,
            stats: false,
        });
        assert!(shell.compose_output.tab_open());
        assert!(shell.show_compose_output);
        assert!(shell.show_logs);
        assert!(
            shell
                .compose_output
                .all_text()
                .contains("port is already allocated")
        );
    }
}

#[cfg(test)]
mod files_tests {
    use super::*;
    use dockyard_core::{
        BackendEvent, Command, ContainerFilesResponse, ContainerListing, ResourceSnapshot,
    };
    use tokio::sync::mpsc;

    fn fixture() -> (
        Store,
        ResourceId,
        Shell,
        mpsc::Receiver<dockyard_core::CommandEnvelope>,
    ) {
        let store = Store::new(Default::default());
        let backend = BackendId("docker:local".into());
        let id = ResourceId::new(&backend, ResourceKind::Container, "c1");
        store.apply(BackendEvent::Connection(
            backend.clone(),
            ConnState::Connected {
                server: "Docker Engine".into(),
                version: "27.3".into(),
            },
        ));
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: id.clone(),
            parent: None,
            name: "web".into(),
            health: Health::Exited {
                code: 0,
                oom: false,
            },
            labels: Default::default(),
            detail: serde_json::Value::Null,
        }));
        let (commands, rx) = mpsc::channel(8);
        let (mut shell, _) = Shell::boot(
            store.clone(),
            backend,
            None,
            Some(DockerActions {
                commands,
                endpoint: "Fixture".into(),
                fake: true,
            }),
        );
        let _ = shell.select(id.clone(), false);
        (store, id, shell, rx)
    }

    fn empty_listing() -> ContainerFilesResponse {
        ContainerFilesResponse::Listing(ContainerListing {
            path: "/".into(),
            entries: Vec::new(),
            truncated: false,
            note: None,
        })
    }

    fn key(key: Key, physical_key: keyboard::key::Physical, modifiers: Modifiers) -> Message {
        Message::Key {
            key,
            physical_key,
            modifiers,
            captured: false,
        }
    }

    fn connected() -> ConnState {
        ConnState::Connected {
            server: "Docker Engine".into(),
            version: "27.3".into(),
        }
    }

    fn file_entry(name: &str, path: &str, size: u64) -> dockyard_core::ContainerEntry {
        dockyard_core::ContainerEntry {
            name: name.into(),
            path: path.into(),
            kind: dockyard_core::ContainerEntryKind::File,
            size,
            link_target: None,
        }
    }

    fn listing_with(entries: Vec<dockyard_core::ContainerEntry>) -> ContainerFilesResponse {
        ContainerFilesResponse::Listing(ContainerListing {
            path: "/".into(),
            entries,
            truncated: false,
            note: None,
        })
    }

    fn file_with(path: &str, bytes: &[u8], truncated: bool) -> ContainerFilesResponse {
        ContainerFilesResponse::File(dockyard_core::ContainerFile {
            path: path.into(),
            size: bytes.len() as u64,
            bytes: bytes.to_vec(),
            truncated,
        })
    }

    fn refresh(shell: &mut Shell) {
        let _ = shell.update(Message::Refresh {
            resources: false,
            logs: false,
            stats: false,
        });
    }

    #[test]
    fn open_container_files_opens_modal_and_replaces_previous() {
        let (store, id, mut shell, mut rx) = fixture();
        let _ = shell.update(Message::OpenContainerFiles(id.clone()));
        assert!(shell.files.is_some());
        let first = rx.try_recv().unwrap();
        assert_eq!(first.cmd, Command::ListContainerDir(id.clone(), "/".into()));
        {
            let browser = shell.files.as_ref().unwrap();
            assert_eq!(browser.container_id(), &id);
            assert_eq!(browser.path(), "/");
            assert_eq!(browser.listing_request(), Some(first.id));
        }

        // Opening again replaces the modal and forgets the old pending inbox.
        let _ = shell.update(Message::OpenContainerFiles(id.clone()));
        let second = rx.try_recv().unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(
            shell.files.as_ref().unwrap().listing_request(),
            Some(second.id)
        );
        store.apply(BackendEvent::ContainerFiles(first.id, empty_listing()));
        assert_eq!(store.take_container_files(first.id), None);

        // Invalid resource ids do not open a browser.
        let other = ResourceId::new(&id.backend, ResourceKind::Image, "img");
        let _ = shell.update(Message::OpenContainerFiles(other));
        assert_eq!(shell.files.as_ref().unwrap().container_id(), &id);
    }

    #[test]
    fn escape_closes_files_modal_and_forgets_pending_inbox() {
        let (store, id, mut shell, mut rx) = fixture();
        let _ = shell.update(Message::OpenContainerFiles(id));
        let command = rx.try_recv().unwrap();
        assert!(shell.files.is_some());
        let _ = shell.update(key(
            Key::Named(Named::Escape),
            keyboard::key::Physical::Code(keyboard::key::Code::Escape),
            Modifiers::empty(),
        ));
        assert!(shell.files.is_none());
        store.apply(BackendEvent::ContainerFiles(command.id, empty_listing()));
        assert_eq!(store.take_container_files(command.id), None);
    }

    #[test]
    fn keys_are_blocked_while_files_modal_is_open() {
        let (_, id, mut shell, mut rx) = fixture();
        let _ = shell.update(Message::OpenContainerFiles(id));
        let _ = rx.try_recv().unwrap();
        let _ = shell.update(key(
            Key::Character("k".into()),
            keyboard::key::Physical::Code(keyboard::key::Code::KeyK),
            Modifiers::COMMAND,
        ));
        assert!(!shell.search.open);
        assert!(shell.files.is_some());
        let _ = shell.update(key(
            Key::Character("s".into()),
            keyboard::key::Physical::Code(keyboard::key::Code::KeyS),
            Modifiers::COMMAND,
        ));
        assert!(shell.files.is_some());
    }

    #[test]
    fn container_removal_closes_files_modal() {
        let (store, id, mut shell, mut rx) = fixture();
        let _ = shell.update(Message::OpenContainerFiles(id.clone()));
        let command = rx.try_recv().unwrap();
        store.apply(BackendEvent::Removed(id));
        let _ = shell.update(Message::Refresh {
            resources: false,
            logs: false,
            stats: false,
        });
        assert!(shell.files.is_none());
        store.apply(BackendEvent::ContainerFiles(command.id, empty_listing()));
        assert_eq!(store.take_container_files(command.id), None);
    }

    #[test]
    fn refresh_polls_files_browser_completion() {
        let (store, id, mut shell, mut rx) = fixture();
        let _ = shell.update(Message::OpenContainerFiles(id.clone()));
        let command = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            command.id,
            ContainerFilesResponse::Listing(ContainerListing {
                path: "/".into(),
                entries: vec![dockyard_core::ContainerEntry {
                    name: "README.md".into(),
                    path: "/README.md".into(),
                    kind: dockyard_core::ContainerEntryKind::File,
                    size: 12,
                    link_target: None,
                }],
                truncated: false,
                note: None,
            }),
        ));
        store.apply(BackendEvent::CommandDone(command.id, Ok(())));
        let _ = shell.update(Message::Refresh {
            resources: false,
            logs: false,
            stats: false,
        });
        let browser = shell.files.as_ref().unwrap();
        assert!(!browser.listing_loading());
        assert_eq!(browser.entries().len(), 1);
        assert_eq!(browser.entries()[0].name, "README.md");
        assert_eq!(browser.listing_request(), None);
    }
    #[test]
    fn open_requires_connected_backend_and_disconnect_closes_modal() {
        let (store, id, mut shell, mut rx) = fixture();
        store.apply(BackendEvent::Connection(
            id.backend.clone(),
            ConnState::Disconnected {
                reason: "gone".into(),
            },
        ));
        let _ = shell.update(Message::OpenContainerFiles(id.clone()));
        assert!(shell.files.is_none());
        assert!(rx.try_recv().is_err());

        store.apply(BackendEvent::Connection(id.backend.clone(), connected()));
        let _ = shell.update(Message::OpenContainerFiles(id.clone()));
        assert!(shell.files.is_some());
        let command = rx.try_recv().unwrap();

        store.apply(BackendEvent::Connection(
            id.backend.clone(),
            ConnState::Disconnected {
                reason: "disconnected".into(),
            },
        ));
        refresh(&mut shell);
        assert!(shell.files.is_none());
        store.apply(BackendEvent::ContainerFiles(command.id, empty_listing()));
        assert_eq!(store.take_container_files(command.id), None);
    }

    #[test]
    fn keyboard_navigation_routes_to_files_browser_and_blocks_shortcuts() {
        let (store, id, mut shell, mut rx) = fixture();
        let _ = shell.update(Message::OpenContainerFiles(id.clone()));
        let listing_cmd = rx.try_recv().unwrap();
        let directory = dockyard_core::ContainerEntry {
            name: "app".into(),
            path: "/app".into(),
            kind: dockyard_core::ContainerEntryKind::Directory,
            size: 0,
            link_target: None,
        };
        let readme = file_entry("README.md", "/README.md", 12);
        store.apply(BackendEvent::ContainerFiles(
            listing_cmd.id,
            listing_with(vec![directory, readme]),
        ));
        store.apply(BackendEvent::CommandDone(listing_cmd.id, Ok(())));
        refresh(&mut shell);
        assert_eq!(shell.files.as_ref().unwrap().active_index(), Some(0));

        let _ = shell.update(key(
            Key::Named(Named::ArrowDown),
            keyboard::key::Physical::Code(keyboard::key::Code::ArrowDown),
            Modifiers::empty(),
        ));
        assert_eq!(shell.files.as_ref().unwrap().active_index(), Some(1));
        let _ = shell.update(key(
            Key::Named(Named::ArrowUp),
            keyboard::key::Physical::Code(keyboard::key::Code::ArrowUp),
            Modifiers::empty(),
        ));
        assert_eq!(shell.files.as_ref().unwrap().active_index(), Some(0));

        let _ = shell.update(key(
            Key::Named(Named::Enter),
            keyboard::key::Physical::Code(keyboard::key::Code::Enter),
            Modifiers::empty(),
        ));
        let command = rx.try_recv().unwrap();
        assert_eq!(
            command.cmd,
            Command::ListContainerDir(id.clone(), "/app".into())
        );
        assert_eq!(shell.files.as_ref().unwrap().path(), "/app");

        store.apply(BackendEvent::ContainerFiles(
            command.id,
            ContainerFilesResponse::Listing(ContainerListing {
                path: "/app".into(),
                entries: vec![file_entry("notes.txt", "/app/notes.txt", 3)],
                truncated: false,
                note: None,
            }),
        ));
        store.apply(BackendEvent::CommandDone(command.id, Ok(())));
        refresh(&mut shell);
        let _ = shell.update(key(
            Key::Named(Named::Enter),
            keyboard::key::Physical::Code(keyboard::key::Code::Enter),
            Modifiers::empty(),
        ));
        let read = rx.try_recv().unwrap();
        assert_eq!(
            read.cmd,
            Command::ReadContainerFile(id.clone(), "/app/notes.txt".into())
        );

        let _ = shell.update(key(
            Key::Named(Named::Backspace),
            keyboard::key::Physical::Code(keyboard::key::Code::Backspace),
            Modifiers::empty(),
        ));
        let up = rx.try_recv().unwrap();
        assert_eq!(up.cmd, Command::ListContainerDir(id.clone(), "/".into()));

        let _ = shell.update(key(
            Key::Character("k".into()),
            keyboard::key::Physical::Code(keyboard::key::Code::KeyK),
            Modifiers::COMMAND,
        ));
        assert!(!shell.search.open);
        assert!(shell.files.is_some());
    }

    #[test]
    fn stale_download_done_after_reopening_is_ignored() {
        let (store, id, mut shell, mut rx) = fixture();
        let entry = file_entry("a.txt", "/a.txt", 1);
        let _ = shell.update(Message::OpenContainerFiles(id.clone()));
        let listing_cmd = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            listing_cmd.id,
            listing_with(vec![entry.clone()]),
        ));
        store.apply(BackendEvent::CommandDone(listing_cmd.id, Ok(())));
        refresh(&mut shell);
        let old_token = shell.files.as_ref().unwrap().token();

        let _ = shell.update(key(
            Key::Named(Named::Enter),
            keyboard::key::Physical::Code(keyboard::key::Code::Enter),
            Modifiers::empty(),
        ));
        let read = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            read.id,
            file_with("/a.txt", b"a", false),
        ));
        store.apply(BackendEvent::CommandDone(read.id, Ok(())));
        refresh(&mut shell);
        let _ = shell.update(Message::Files(files::Message::Download));
        assert!(shell.files.as_ref().unwrap().download_pending());

        let _ = shell.update(key(
            Key::Named(Named::Escape),
            keyboard::key::Physical::Code(keyboard::key::Code::Escape),
            Modifiers::empty(),
        ));
        assert!(shell.files.is_none());

        // Reopen and start a new download; the old completion must not affect it.
        let _ = shell.update(Message::OpenContainerFiles(id.clone()));
        let listing_cmd = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            listing_cmd.id,
            listing_with(vec![entry]),
        ));
        store.apply(BackendEvent::CommandDone(listing_cmd.id, Ok(())));
        refresh(&mut shell);
        let new_token = shell.files.as_ref().unwrap().token();
        assert_ne!(old_token, new_token);
        let _ = shell.update(key(
            Key::Named(Named::Enter),
            keyboard::key::Physical::Code(keyboard::key::Code::Enter),
            Modifiers::empty(),
        ));
        let read = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            read.id,
            file_with("/a.txt", b"a", false),
        ));
        store.apply(BackendEvent::CommandDone(read.id, Ok(())));
        refresh(&mut shell);
        let _ = shell.update(Message::Files(files::Message::Download));
        assert!(shell.files.as_ref().unwrap().download_pending());

        let _ = shell.update(Message::Files(files::Message::DownloadDone {
            token: old_token,
            outcome: Ok(Some("/stale".into())),
        }));
        assert!(shell.files.as_ref().unwrap().download_pending());
        assert_eq!(shell.files.as_ref().unwrap().notice_text(), None);

        let _ = shell.update(Message::Files(files::Message::DownloadDone {
            token: new_token,
            outcome: Ok(None),
        }));
        assert!(!shell.files.as_ref().unwrap().download_pending());
        assert_eq!(shell.files.as_ref().unwrap().notice_text(), None);
    }

    #[test]
    fn closing_with_editor_present_runs_focus_restore_path() {
        let store = Store::new(Default::default());
        let backend = BackendId("docker:local".into());
        let id = ResourceId::new(&backend, ResourceKind::Container, "c1");
        store.apply(BackendEvent::Connection(backend.clone(), connected()));
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: id.clone(),
            parent: None,
            name: "web".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: serde_json::Value::Null,
        }));
        let (commands, mut rx) = mpsc::channel(4);
        let (mut shell, _) = Shell::boot(
            store.clone(),
            backend,
            Some(Workspace::Examples(vec![], None)),
            Some(DockerActions {
                commands,
                endpoint: "Fixture".into(),
                fake: true,
            }),
        );
        assert!(shell.editor.is_some());
        let _ = shell.update(Message::OpenContainerFiles(id.clone()));
        let _ = rx.try_recv().unwrap();
        let _ = shell.update(key(
            Key::Named(Named::Escape),
            keyboard::key::Physical::Code(keyboard::key::Code::Escape),
            Modifiers::empty(),
        ));
        assert!(shell.files.is_none());

        let _ = shell.update(Message::OpenContainerFiles(id));
        let _ = rx.try_recv().unwrap();
        let _ = shell.update(Message::Files(files::Message::Close));
        assert!(shell.files.is_none());
    }

    #[test]
    fn read_only_connection_disables_writes_while_keeping_files_available() {
        let store = Store::new(Default::default());
        let backend = BackendId("docker:local".into());
        let id = ResourceId::new(&backend, ResourceKind::Container, "c1");
        store.apply(BackendEvent::Connection(backend.clone(), connected()));
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: id.clone(),
            parent: None,
            name: "web".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: serde_json::json!({"running": true}),
        }));
        let (commands, mut rx) = mpsc::channel(4);
        let save_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let save_hits_clone = Arc::clone(&save_hits);
        let save: SaveFn = Arc::new(move |_| {
            save_hits_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        });
        let profile = ConnectionProfile {
            id: "saved:ro".into(),
            name: "Prod RO".into(),
            host: "unix:///var/run/docker.sock".into(),
            source: dockyard_core::ConnectionSource::Saved,
            production: true,
            read_only: true,
            stacks_root: None,
        };
        let (mut shell, _) = Shell::boot_with_connections(
            store,
            backend.clone(),
            Some(Workspace::Compose {
                name: "compose.yaml".into(),
                source: "services:\n  web:\n    image: nginx:1.27\n".into(),
                providers: vec![],
                fake: false,
                actions: Some(ComposeActions {
                    project: dockyard_core::ProjectRef {
                        name: "demo".into(),
                        files: vec![],
                        workdir: Default::default(),
                    },
                    commands: commands.clone(),
                    endpoint: "Prod RO".into(),
                }),
                save: Some(save),
                extra_files: vec![],
            }),
            Some(DockerActions {
                commands,
                endpoint: "Prod RO".into(),
                fake: false,
            }),
            None,
            Some(profile),
            None,
            None,
            None,
            None,
        );
        assert!(shell.is_read_only());
        assert!(shell.is_production());
        assert!(!shell.lifecycle_enabled());
        assert!(!shell.actions_enabled());

        let _ = shell.update(Message::Editor(editor::Message::Action(
            iced::widget::text_editor::Action::Edit(iced::widget::text_editor::Edit::Insert('#')),
        )));
        let _ = shell.update(Message::Save);
        assert_eq!(save_hits.load(std::sync::atomic::Ordering::SeqCst), 0);

        let _ = shell.update(Message::OpenContainerFiles(id));
        assert!(shell.files.is_some());
        let cmd = rx.try_recv().unwrap();
        assert!(matches!(cmd.cmd, Command::ListContainerDir(..)));
    }

    #[test]
    fn apply_switched_backend_resets_modal_selection_and_rebinds_remote_preview() {
        let store = Store::new(Default::default());
        let backend_a = BackendId("docker:local".into());
        let id = ResourceId::new(&backend_a, ResourceKind::Container, "c1");
        store.apply(BackendEvent::Connection(backend_a.clone(), connected()));
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: id.clone(),
            parent: None,
            name: "web".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: serde_json::Value::Null,
        }));
        let (tx_a, mut rx_a) = mpsc::channel(4);
        fn dummy_provider(_: String) -> Arc<dyn Provider> {
            Arc::new(dockyard_compose::Services::new(None, None))
        }
        let (mut shell, _) = Shell::boot_with_connections(
            store.clone(),
            backend_a.clone(),
            None,
            Some(DockerActions {
                commands: tx_a,
                endpoint: "Local Docker".into(),
                fake: false,
            }),
            Some(dummy_provider),
            None,
            None,
            None,
            None,
            None,
        );
        let _ = shell.select(id.clone(), false);
        let _ = shell.update(Message::OpenContainerFiles(id));
        let old_cmd = rx_a.try_recv().unwrap();
        assert!(shell.files.is_some());
        assert!(shell.selected.is_some());
        assert!(shell.remote.is_none());

        let (tx_b, _rx_b) = mpsc::channel(4);
        let backend_b = BackendId("docker:ssh://rocky".into());
        let _ = shell.apply_switched_backend(connections::SwitchedBackend {
            profile: ConnectionProfile {
                id: "saved:rocky".into(),
                name: "Rocky".into(),
                host: "ssh://rocky".into(),
                source: dockyard_core::ConnectionSource::Saved,
                production: true,
                read_only: false,
                stacks_root: None,
            },
            backend: backend_b.clone(),
            docker: DockerActions {
                commands: tx_b,
                endpoint: "ssh://rocky".into(),
                fake: false,
            },
            compose_actions: None,
            remote_compose: true,
        });

        assert!(shell.files.is_none());
        assert!(shell.selected.is_none());
        assert_eq!(shell.backend, backend_b);
        assert!(shell.is_production());
        assert!(shell.remote.is_some());
        // Old in-flight container file inbox should have been forgotten.
        store.apply(BackendEvent::ContainerFiles(old_cmd.id, empty_listing()));
        assert_eq!(store.take_container_files(old_cmd.id), None);
    }

    #[derive(Default)]
    struct TestStackHost {
        recent: std::sync::Mutex<Vec<dockyard_core::RecentStack>>,
        created_siblings: std::sync::Mutex<Vec<(PathBuf, String)>>,
        closed: std::sync::Mutex<usize>,
        removed: std::sync::Mutex<Vec<(PathBuf, Vec<PathBuf>)>>,
    }

    impl stacks::StackHost for TestStackHost {
        fn recent_stacks(&self) -> Vec<dockyard_core::RecentStack> {
            self.recent.lock().unwrap().clone()
        }

        fn open_local_stack(&self, path: PathBuf) -> Result<stacks::OpenedLocalStack, String> {
            Ok(stacks::OpenedLocalStack {
                project_name: "demo-local".into(),
                compose_path: path.join("compose.yaml"),
                workdir: path.clone(),
                compose: LocalCompose {
                    name: "compose.yaml".into(),
                    source: "services:\n  web:\n    image: nginx:1.27\n".into(),
                    save: None,
                    extra_files: Vec::new(),
                },
                providers: Vec::new(),
                actions: None,
                tracked_files: vec![path.join("compose.yaml")],
            })
        }

        fn create_local_stack(
            &self,
            req: stacks::CreateLocalStackRequest,
        ) -> Result<stacks::OpenedLocalStack, String> {
            Ok(stacks::OpenedLocalStack {
                project_name: req.project_name,
                compose_path: req.directory.join(&req.compose_filename),
                workdir: req.directory.clone(),
                compose: LocalCompose {
                    name: req.compose_filename.clone(),
                    source: req.compose_content,
                    save: None,
                    extra_files: Vec::new(),
                },
                providers: Vec::new(),
                actions: None,
                tracked_files: vec![req.directory.join(req.compose_filename)],
            })
        }

        fn create_local_sibling(
            &self,
            workdir: PathBuf,
            filename: String,
            content: String,
        ) -> Result<stacks::SiblingFileCreated, String> {
            self.created_siblings
                .lock()
                .unwrap()
                .push((workdir.clone(), filename.clone()));
            Ok(stacks::SiblingFileCreated {
                file: LocalFile {
                    name: filename.clone(),
                    source: content,
                    save: None,
                },
                path: workdir.join(filename),
                actions: None,
            })
        }

        fn close_local_stack(&self) {
            *self.closed.lock().unwrap() += 1;
        }

        fn remove_local_stack(&self, workdir: PathBuf, files: Vec<PathBuf>) -> Result<(), String> {
            self.removed.lock().unwrap().push((workdir, files));
            Ok(())
        }

        fn forget_recent_stack(&self, compose_file: PathBuf) {
            self.recent
                .lock()
                .unwrap()
                .retain(|r| r.compose_file != compose_file);
        }
    }

    #[test]
    fn runtime_stack_open_sibling_creation_close_and_remote_stack_commands_work() {
        let store = Store::new(Default::default());
        let backend = BackendId("docker:ssh://rocky".into());
        store.apply(BackendEvent::Connection(backend.clone(), connected()));
        let (commands, mut rx) = mpsc::channel(8);
        fn dummy_provider(_: String) -> Arc<dyn Provider> {
            Arc::new(dockyard_compose::Services::new(None, None))
        }
        let host = Arc::new(TestStackHost::default());
        let profile = ConnectionProfile {
            id: "saved:rocky".into(),
            name: "Rocky".into(),
            host: "ssh://rocky".into(),
            source: dockyard_core::ConnectionSource::Saved,
            production: false,
            read_only: false,
            stacks_root: Some("/app/data/stacks".into()),
        };
        let (mut shell, _) = Shell::boot_with_connections(
            store.clone(),
            backend,
            Some(Workspace::Remote(dummy_provider)),
            Some(DockerActions {
                commands,
                endpoint: "ssh://rocky".into(),
                fake: false,
            }),
            Some(dummy_provider),
            Some(profile),
            None,
            Some(host.clone()),
            None,
            None,
        );
        assert!(shell.remote.is_some());
        assert!(shell.editor.is_none());

        // Opening a local stack switches editor into place and drops remote preview.
        let _ = shell.update(Message::PickedComposeFile(Some(PathBuf::from(
            "/tmp/demo-local",
        ))));
        assert!(shell.editor.is_some());
        assert!(shell.remote.is_none());
        assert!(shell.local_stack.is_some());

        // Creating sibling .env adds tab to local editor.
        let _ = shell.update(Message::Stacks(stacks::Message::OpenOrCreateSibling(
            stacks::SiblingKind::Env,
        )));
        assert_eq!(host.created_siblings.lock().unwrap().len(), 1);
        assert_eq!(shell.editor.as_ref().unwrap().tab_names().len(), 2);

        // Closing local stack restores remote preview on SSH connection.
        let _ = shell.update(Message::Stacks(stacks::Message::CloseLocalStack));
        assert_eq!(*host.closed.lock().unwrap(), 1);
        assert!(shell.editor.is_none());
        assert!(shell.remote.is_some());
        assert!(shell.local_stack.is_none());

        // Remote New Stack wizard dispatches CreateRemoteStack and closes modal on CommandDone.
        let _ = shell.update(Message::Stacks(stacks::Message::OpenNewWizard));
        let _ = shell.update(Message::Stacks(stacks::Message::WizardSetTarget(true)));
        let _ = shell.update(Message::Stacks(stacks::Message::WizardEditProject(
            "cache".into(),
        )));
        let _ = shell.update(Message::Stacks(stacks::Message::WizardSubmit));
        let env = rx.try_recv().unwrap();
        assert!(matches!(env.cmd, Command::CreateRemoteStack(ref spec) if spec.project == "cache"));
        store.apply(BackendEvent::CommandDone(env.id, Ok(())));
        shell.refresh_pending_stack_op();
        assert!(!shell.stacks.as_ref().unwrap().is_modal_open());
    }

    #[test]
    fn security_panel_scans_surfaces_problems_applies_compose_update_and_resets_on_switch() {
        use dockyard_core::{Backend, FakeBackend};
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct FakeSecHost {
            clears: Arc<AtomicUsize>,
        }
        impl security::SecurityHost for FakeSecHost {
            fn status(&self) -> dockyard_core::ScannerStatus {
                dockyard_core::ScannerStatus {
                    available_clis: Vec::new(),
                    builtin_osv: false,
                    simulated: true,
                }
            }
            fn scan_container(
                &self,
                target: security::ScanTarget,
                _force: bool,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = dockyard_core::ContainerScanReport> + Send>,
            > {
                Box::pin(async move {
                    dockyard_core::ContainerScanReport {
                        container_id: target.container_id,
                        container_name: target.container_name,
                        service_name: target.service_name,
                        project_name: target.project_name,
                        image_ref: target.image_ref,
                        image_digest: target.image_digest,
                        scanned_at: jiff::Timestamp::UNIX_EPOCH,
                        source: dockyard_core::ScanSource::Simulated,
                        vulnerabilities: Vec::new(),
                        update: None,
                        note: None,
                    }
                })
            }
            fn clear_cache(&self) {
                self.clears.fetch_add(1, Ordering::SeqCst);
            }
        }

        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        store.apply(BackendEvent::Connection(backend.clone(), connected()));
        for r in &fake.data().resources {
            store.apply(BackendEvent::Upsert(r.clone()));
        }
        let clears = Arc::new(AtomicUsize::new(0));
        let host = Arc::new(FakeSecHost {
            clears: clears.clone(),
        });
        let (tx, _rx) = mpsc::channel(4);
        let (mut shell, _) = Shell::boot_with_connections(
            store.clone(),
            backend.clone(),
            Some(Workspace::Examples(
                vec![Arc::new(dockyard_compose::DemoServices)],
                None,
            )),
            Some(DockerActions {
                commands: tx.clone(),
                endpoint: "Fixture".into(),
                fake: true,
            }),
            None,
            None,
            None,
            None,
            Some(host),
            None,
        );
        let _ = shell.update(Message::Refresh {
            resources: true,
            logs: false,
            stats: false,
        });

        // Cmd/Ctrl+5 toggles Security mutually exclusively with Logs and Problems.
        let _ = shell.update(Message::Key {
            key: Key::Character("5".into()),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Digit5),
            modifiers: Modifiers::COMMAND,
            captured: false,
        });
        assert!(shell.show_logs && shell.show_security && !shell.show_problems);

        // Delivering a scan report surfaces it in Diagnostics & Problems and enables Apply in Compose.
        let postgres = store
            .by_kind(&backend, ResourceKind::Container)
            .into_iter()
            .find(|id| store.get(id).is_some_and(|s| s.name.contains("postgres")))
            .unwrap();
        let report = dockyard_core::ContainerScanReport {
            container_id: postgres.clone(),
            container_name: "dev-stack-postgres-1".into(),
            service_name: Some("postgres".into()),
            project_name: Some("dev-stack".into()),
            image_ref: "postgres:16-alpine".into(),
            image_digest: None,
            scanned_at: jiff::Timestamp::UNIX_EPOCH,
            source: dockyard_core::ScanSource::Simulated,
            vulnerabilities: vec![dockyard_core::Vulnerability {
                id: "CVE-2025-1094".into(),
                aliases: Vec::new(),
                severity: dockyard_core::VulnSeverity::Critical,
                cvss: Some(9.8),
                package: "postgresql".into(),
                installed_version: "16.4-r0".into(),
                fixed_version: Some("16.8-r0".into()),
                summary: "Critical flaw".into(),
                url: None,
            }],
            update: Some(dockyard_core::ImageUpdateSuggestion {
                current_ref: "postgres:16-alpine".into(),
                current_tag: "16-alpine".into(),
                suggested_tag: "16.8-alpine".into(),
                suggested_ref: "postgres:16.8-alpine".into(),
                major_tag: None,
                reason: "fix".into(),
            }),
            note: None,
        };
        let _ = shell.update(Message::Security(security::Message::ReportReady(
            0,
            Box::new(report),
        )));
        assert!(shell.security.report_for(&postgres).is_some());
        assert!(
            shell
                .problem_rows()
                .iter()
                .any(|r| r.label.starts_with("postgres · ") && r.short == "1 crit CVE")
        );

        // Applying the update edits the demo Compose YAML and supports undo.
        let _ = shell.update(Message::Security(security::Message::ApplyUpdate(
            postgres.clone(),
            "16.8-alpine".into(),
        )));
        assert!(
            shell
                .editor
                .as_ref()
                .unwrap()
                .active_text()
                .contains("postgres:16.8-alpine")
        );
        let _ = shell.update(Message::Editor(editor::Message::Undo));
        assert!(
            shell
                .editor
                .as_ref()
                .unwrap()
                .active_text()
                .contains("postgres:16-alpine")
        );

        // Switching backend clears security reports & cache and resets show_security.
        let _ = shell.apply_switched_backend(connections::SwitchedBackend {
            profile: ConnectionProfile {
                id: "other".into(),
                name: "Other".into(),
                host: "unix:///var/run/docker.sock".into(),
                source: dockyard_core::ConnectionSource::Saved,
                production: false,
                read_only: false,
                stacks_root: None,
            },
            backend: BackendId("docker:other".into()),
            docker: DockerActions {
                commands: tx,
                endpoint: "Other".into(),
                fake: false,
            },
            compose_actions: None,
            remote_compose: false,
        });
        assert!(!shell.show_security);
        assert!(shell.security.report_for(&postgres).is_none());
        assert_eq!(clears.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn selective_security_scans_work_from_context_menu_and_search_without_polluting_problems() {
        use dockyard_core::{Backend, FakeBackend};

        struct DummyHost;
        impl security::SecurityHost for DummyHost {
            fn status(&self) -> dockyard_core::ScannerStatus {
                dockyard_core::ScannerStatus {
                    available_clis: Vec::new(),
                    builtin_osv: false,
                    simulated: true,
                }
            }
            fn scan_container(
                &self,
                target: security::ScanTarget,
                _force: bool,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = dockyard_core::ContainerScanReport> + Send>,
            > {
                Box::pin(async move {
                    dockyard_core::ContainerScanReport {
                        container_id: target.container_id,
                        container_name: target.container_name,
                        service_name: target.service_name,
                        project_name: target.project_name,
                        image_ref: target.image_ref,
                        image_digest: target.image_digest,
                        scanned_at: jiff::Timestamp::UNIX_EPOCH,
                        source: dockyard_core::ScanSource::Simulated,
                        vulnerabilities: Vec::new(),
                        update: None,
                        note: None,
                    }
                })
            }
            fn clear_cache(&self) {}
        }

        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        store.apply(BackendEvent::Connection(backend.clone(), connected()));
        for r in &fake.data().resources {
            store.apply(BackendEvent::Upsert(r.clone()));
        }
        let (tx, _rx) = mpsc::channel(4);
        let (mut shell, _) = Shell::boot_with_connections(
            store.clone(),
            backend.clone(),
            Some(Workspace::Examples(
                vec![Arc::new(dockyard_compose::DemoServices)],
                None,
            )),
            Some(DockerActions {
                commands: tx,
                endpoint: "Fixture".into(),
                fake: true,
            }),
            None,
            None,
            None,
            None,
            Some(Arc::new(DummyHost)),
            None,
        );
        let _ = shell.update(Message::Refresh {
            resources: true,
            logs: false,
            stats: false,
        });

        // 1. Stopped container (dev-stack-redis-1) can be scanned via context menu.
        let redis = store
            .by_kind(&backend, ResourceKind::Container)
            .into_iter()
            .find(|id| store.get(id).is_some_and(|s| s.name == "dev-stack-redis-1"))
            .expect("dev-stack-redis-1 container");
        shell.selected = Some(redis.clone());
        assert_eq!(
            shell.search_context().selected_scan_label.as_deref(),
            Some("dev-stack-redis-1")
        );
        shell.open_context_menu(redis.clone(), Point::ORIGIN);
        let _ = shell.activate_context_action(menu::ContextAction::ScanSecurity(redis.clone()));
        assert!(shell.show_security);
        assert!(shell.security.is_scanning_id(&redis));

        // 2. Compose stack (dev-stack) can be scanned via QuickAction::ScanSelected.
        let stack = store
            .by_kind(&backend, ResourceKind::ComposeProject)
            .into_iter()
            .next()
            .expect("dev-stack");
        shell.selected = Some(stack.clone());
        assert!(shell.search_context().selected_scan_label.is_some());
        let _ =
            shell.activate_search_target(search::Target::Action(search::QuickAction::ScanSelected));
        assert!(shell.show_security);
        let stack_targets = security::collect_targets_for_resource(&store, &stack);
        assert!(!stack_targets.is_empty());

        // 3. Standalone image can be scanned selectively and never pollutes Problems.
        let image = store
            .by_kind(&backend, ResourceKind::Image)
            .into_iter()
            .find(|id| store.get(id).is_some_and(|s| s.name.contains("postgres")))
            .expect("postgres image");
        let _ = shell.update(Message::ScanSecurityTarget(image.clone(), true));
        assert!(shell.security.is_scanning_id(&image));
        let img_report = dockyard_core::ContainerScanReport {
            container_id: image.clone(),
            container_name: "postgres:16-alpine".into(),
            service_name: None,
            project_name: None,
            image_ref: "postgres:16-alpine".into(),
            image_digest: None,
            scanned_at: jiff::Timestamp::UNIX_EPOCH,
            source: dockyard_core::ScanSource::Simulated,
            vulnerabilities: vec![dockyard_core::Vulnerability {
                id: "CVE-2025-9999".into(),
                aliases: Vec::new(),
                severity: dockyard_core::VulnSeverity::Critical,
                cvss: None,
                package: "openssl".into(),
                installed_version: "1.0".into(),
                fixed_version: Some("1.1".into()),
                summary: "critical".into(),
                url: None,
            }],
            update: None,
            note: None,
        };
        let _ = shell.update(Message::Security(security::Message::ReportReady(
            0,
            Box::new(img_report),
        )));
        assert!(shell.security.report_for(&image).is_some());
        assert!(
            !shell.problem_rows().iter().any(
                |r| r.short.contains("CVE-2025-9999") || r.label.contains("postgres:16-alpine")
            )
        );
    }

    #[test]
    fn logs_picker_keyboard_escape_cmd_k_and_panel_switches_close_picker() {
        use dockyard_core::{Backend, FakeBackend};
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        for line in &backend.data().logs {
            store.apply(BackendEvent::Log(line.resource.clone(), line.line.clone()));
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

        let _ = shell.update(Message::Logs(logs::Message::TogglePicker));
        assert!(shell.logs.is_picker_open());

        let _ = shell.update(Message::Key {
            key: Key::Named(Named::ArrowDown),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::ArrowDown),
            modifiers: Modifiers::empty(),
            captured: false,
        });
        let _ = shell.update(Message::Key {
            key: Key::Named(Named::Escape),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Escape),
            modifiers: Modifiers::empty(),
            captured: false,
        });
        assert!(!shell.logs.is_picker_open());

        // Cmd/Ctrl+K closes picker and opens Search Everywhere.
        let _ = shell.update(Message::Logs(logs::Message::TogglePicker));
        assert!(shell.logs.is_picker_open());
        let _ = shell.update(Message::Key {
            key: Key::Character("k".into()),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::KeyK),
            modifiers: Modifiers::COMMAND,
            captured: true,
        });
        assert!(!shell.logs.is_picker_open());
        assert!(shell.search.open);
        shell.search.close();

        // Switching to Problems or Security closes the picker.
        let _ = shell.update(Message::Logs(logs::Message::TogglePicker));
        assert!(shell.logs.is_picker_open());
        let _ = shell.update(Message::Logs(logs::Message::Problems));
        assert!(!shell.logs.is_picker_open());
        assert!(shell.show_problems);

        let _ = shell.update(Message::Tool(Tool::Logs));
        let _ = shell.update(Message::Logs(logs::Message::TogglePicker));
        assert!(shell.logs.is_picker_open());
        let _ = shell.update(Message::Tool(Tool::Security));
        assert!(!shell.logs.is_picker_open());
        assert!(shell.show_security);
    }

    #[test]
    fn selecting_latest_container_populates_cache_and_invalidates_when_digest_changes() {
        use dockyard_editor::{
            ClosestVersion, ImageUpdateInfo, ImageUpdateStatus, RemoteTagStatus, VersionMatchKind,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        let store = Store::new(Default::default());
        let backend = BackendId("docker:local".into());
        store.apply(BackendEvent::Connection(backend.clone(), connected()));
        let cid = ResourceId::new(&backend, ResourceKind::Container, "web-c1");
        let img1 = ResourceId::new(&backend, ResourceKind::Image, "sha256:old111111111111");
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: img1,
            parent: None,
            name: "nginx:1.26.3".into(),
            health: Health::Unknown,
            labels: Default::default(),
            detail: serde_json::json!({
                "repo_tags": ["nginx:1.26.3", "nginx:latest"],
                "repo_digests": ["nginx@sha256:digest_old"],
            }),
        }));
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: cid.clone(),
            parent: None,
            name: "web".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: serde_json::json!({
                "image": "nginx:latest",
                "image_digest": "sha256:old111111111111",
            }),
        }));

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        let lookup: dockyard_editor::ImageContextLookupFn = Arc::new(move |_, _| {
            hits_clone.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                ImageUpdateInfo {
                    status: ImageUpdateStatus::UpdateAvailable,
                    registry: "docker.io".into(),
                    repository: "nginx".into(),
                    current_tag: "latest".into(),
                    recommended: Some("1.27.4".into()),
                    newer_versions: vec!["1.27.4".into()],
                    all_tags: Vec::new(),
                    closest_version: None,
                    remote_tag: None,
                    note: None,
                }
            })
        });

        let (mut shell, _) = Shell::boot_with_connections(
            store.clone(),
            backend.clone(),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(lookup),
        );
        let _ = shell.select(cid.clone(), false);
        let (_, image_ref, ctx1) = shell.selected_latest_target().unwrap();
        let key1 = dockyard_editor::image_cache_key(&image_ref, ctx1.as_ref());
        assert!(shell.latest_in_flight.contains(&key1));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let _ = shell.select(cid.clone(), false);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let info = ImageUpdateInfo {
            status: ImageUpdateStatus::UpdateAvailable,
            registry: "docker.io".into(),
            repository: "nginx".into(),
            current_tag: "latest".into(),
            recommended: Some("1.27.4".into()),
            newer_versions: vec!["1.27.4".into()],
            all_tags: Vec::new(),
            closest_version: Some(ClosestVersion {
                tag: "1.26.3".into(),
                kind: VersionMatchKind::ExactDigest,
                reason: "Same local image is also tagged 1.26.3".into(),
                previous: None,
                next: Some("1.27.4".into()),
                image_created: None,
                revision: None,
            }),
            remote_tag: Some(RemoteTagStatus {
                tag: "latest".into(),
                remote_digest: Some("sha256:new".into()),
                remote_updated: None,
                remote_version: Some("1.27.4".into()),
                update_available: Some(true),
            }),
            note: None,
        };
        let _ = shell.update(Message::LatestImageStatus(key1.clone(), Box::new(info)));
        assert!(!shell.latest_in_flight.contains(&key1));
        assert!(shell.latest_cache.contains_key(&key1));
        let _ = shell.select(cid.clone(), false);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Container recreated with a different image digest produces a new cache key and triggers lookup.
        let img2 = ResourceId::new(&backend, ResourceKind::Image, "sha256:new222222222222");
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: img2,
            parent: None,
            name: "nginx:1.27.4".into(),
            health: Health::Unknown,
            labels: Default::default(),
            detail: serde_json::json!({
                "repo_tags": ["nginx:1.27.4", "nginx:latest"],
                "repo_digests": ["nginx@sha256:digest_new"],
            }),
        }));
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: cid,
            parent: None,
            name: "web".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: serde_json::json!({
                "image": "nginx:latest",
                "image_digest": "sha256:new222222222222",
            }),
        }));
        let _ = shell.update(Message::Refresh {
            resources: true,
            logs: false,
            stats: false,
        });
        let (_, _, ctx2) = shell.selected_latest_target().unwrap();
        let key2 = dockyard_editor::image_cache_key(&image_ref, ctx2.as_ref());
        assert_ne!(key1, key2);
        assert!(shell.latest_in_flight.contains(&key2));
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn host_terminal_toggles_docks_and_tracks_connection_context() {
        use dockyard_core::{Backend, FakeBackend};
        let store = Store::new(Default::default());
        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let backend = fake.id();
        store.apply(BackendEvent::Connection(backend.clone(), connected()));
        for snapshot in &fake.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        for line in &fake.data().logs {
            store.apply(BackendEvent::Log(line.resource.clone(), line.line.clone()));
        }
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let profile = ConnectionProfile {
            id: "fake-local".into(),
            name: "Local Docker (Demo)".into(),
            host: "unix:///var/run/docker.sock".into(),
            source: dockyard_core::ConnectionSource::Fake,
            production: false,
            read_only: false,
            stacks_root: None,
        };
        let docker = DockerActions {
            commands: tx,
            endpoint: "Local Docker (Demo)".into(),
            fake: true,
        };
        let (mut shell, _) = Shell::boot_with_connections(
            store,
            backend,
            Some(Workspace::Examples(vec![], None)),
            Some(docker),
            None,
            Some(profile),
            None,
            None,
            None,
            None,
        );
        let _ = shell.update(Message::Refresh {
            resources: true,
            logs: true,
            stats: false,
        });

        // Starts lazily in Idle state.
        assert!(!shell.show_host_terminal);
        assert!(shell.host_terminal.is_idle());

        // Tool::HostTerminal closes the Logs picker, opens Host Terminal, and starts simulated shell.
        let _ = shell.update(Message::Logs(logs::Message::TogglePicker));
        assert!(shell.logs.is_picker_open());
        let _ = shell.update_windows(Message::Tool(Tool::HostTerminal));
        assert!(!shell.logs.is_picker_open());
        assert!(shell.show_logs && shell.show_host_terminal);
        assert!(shell.host_terminal.is_simulated());
        assert!(
            shell
                .host_terminal
                .cells_text()
                .contains("Simulated local host shell")
        );

        // Cmd/Ctrl+8 toggles Host Terminal off and back on; Search Everywhere reopens cleanly.
        let _ = shell.update_windows(Message::WindowKey(
            shell.dock.main,
            Key::Character("8".into()),
            keyboard::key::Physical::Code(keyboard::key::Code::Digit8),
            Modifiers::COMMAND,
            false,
        ));
        assert!(!shell.show_host_terminal && !shell.show_logs);
        let _ = shell.update_windows(Message::WindowKey(
            shell.dock.main,
            Key::Character("8".into()),
            keyboard::key::Physical::Code(keyboard::key::Code::Digit8),
            Modifiers::COMMAND,
            false,
        ));
        assert!(shell.show_host_terminal && shell.show_logs);
        let _ = shell.update_windows(Message::Tool(Tool::HostTerminal));
        assert!(!shell.show_host_terminal && !shell.show_logs);
        let _ = shell.activate_search_target(search::Target::Action(
            search::QuickAction::ToggleHostTerminal,
        ));
        assert!(shell.show_host_terminal && shell.show_logs);

        let _ = shell.update_windows(Message::Tool(Tool::Logs));
        assert!(!shell.show_host_terminal && shell.show_logs);
        let _ = shell.update_windows(Message::ShowHostTerminalTab);
        assert!(shell.show_host_terminal && shell.show_logs);

        // Dock placement works for Split, Right, and Float.
        let _ = shell.update_windows(Message::Place(Tab::HostTerminal, Place::Split));
        assert_eq!(shell.dock.place(Tab::HostTerminal), Place::Split);
        assert!(shell.tool_visible(Tab::HostTerminal));
        let _ = shell.update_windows(Message::Place(Tab::HostTerminal, Place::Right));
        assert_eq!(shell.dock.place(Tab::HostTerminal), Place::Right);
        let _ = shell.update_windows(Message::Place(Tab::HostTerminal, Place::Float));
        assert_eq!(shell.dock.place(Tab::HostTerminal), Place::Float);

        // Switching to an SSH connection restarts a visible Host Terminal in SSH context.
        let (tx2, _rx2) = tokio::sync::mpsc::channel(4);
        let _ = shell.apply_switched_backend(connections::SwitchedBackend {
            profile: ConnectionProfile {
                id: "fake-staging".into(),
                name: "Staging SSH (Demo)".into(),
                host: "ssh://staging.internal".into(),
                source: dockyard_core::ConnectionSource::Fake,
                production: false,
                read_only: false,
                stacks_root: None,
            },
            backend: BackendId("docker:ssh://staging.internal".into()),
            docker: DockerActions {
                commands: tx2,
                endpoint: "Staging SSH (Demo)".into(),
                fake: true,
            },
            compose_actions: None,
            remote_compose: true,
        });
        assert!(shell.host_terminal.is_simulated());
        assert!(
            shell
                .host_terminal
                .cells_text()
                .contains("staging.internal")
        );
    }
}

#[cfg(test)]
mod container_and_image_action_tests {
    use super::*;
    use dockyard_core::{Backend, BackendEvent, Command, FakeBackend, RemoveOpts};
    use tokio::sync::mpsc;

    /// Docker shell over the fixture with every resource upserted. Returns the receiver of
    /// commands sent to the (fake) backend.
    fn docker_shell() -> (
        Shell,
        Store,
        dockyard_core::BackendId,
        mpsc::Receiver<dockyard_core::CommandEnvelope>,
    ) {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        store.apply(BackendEvent::Connection(
            backend.id(),
            backend.data().connection.clone(),
        ));
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let (commands, rx) = mpsc::channel(16);
        let (shell, _) = Shell::boot(
            store.clone(),
            backend.id(),
            Some(Workspace::Examples(vec![], None)),
            Some(DockerActions {
                commands,
                endpoint: "Fixture".into(),
                fake: true,
            }),
        );
        (shell, store, backend.id(), rx)
    }

    fn running_container(store: &Store, backend: &dockyard_core::BackendId) -> ResourceId {
        store
            .by_kind(backend, ResourceKind::Container)
            .into_iter()
            .find(|id| {
                store
                    .get(id)
                    .is_some_and(|s| lifecycle::is_active(&s) && !lifecycle::is_paused(&s))
            })
            .expect("fixture has a running container")
    }

    fn finish(shell: &mut Shell, store: &Store, command: &dockyard_core::CommandEnvelope) {
        store.apply(BackendEvent::CommandDone(command.id, Ok(())));
        let _ = shell.update(Message::Refresh {
            resources: false,
            logs: false,
            stats: false,
        });
    }

    #[test]
    fn standalone_edit_prefills_and_requires_current_target_and_confirmation() {
        use image_actions::{Field, Message as Edit};
        let (mut shell, store, backend, mut rx) = docker_shell();
        let id = running_container(&store, &backend);
        let _ = shell.update(Message::OpenEdit(id.clone()));
        assert!(rx.try_recv().is_err(), "Stack members use Compose");
        let mut snap = store.get(&id).unwrap();
        snap.parent = None;
        snap.labels.clear();
        snap.detail["running"] = true.into();
        store.apply(BackendEvent::Upsert(snap.clone()));
        let _ = shell.select(id.clone(), false);
        let spec = dockyard_core::RunSpec {
            image: "demo".into(),
            name: Some(snap.name.clone()),
            env: vec!["TOKEN=abc d ".into()],
            ports: vec!["8080:80/tcp".into()],
            volumes: vec!["data:/data".into()],
            command: vec!["echo".into(), "a b".into()],
            restart: Some("always".into()),
        };
        for stale in [true, false] {
            store.apply(BackendEvent::Upsert(snap.clone()));
            let _ = shell.activate_context_action(menu::ContextAction::EditContainer(id.clone()));
            let read = rx.try_recv().unwrap();
            assert_eq!(read.cmd, Command::ReadContainerConfig(id.clone()));
            store.apply(BackendEvent::ContainerConfig(
                read.id,
                dockyard_core::ContainerConfig {
                    spec: spec.clone(),
                    running: true,
                },
            ));
            finish(&mut shell, &store, &read);
            let _ = shell.update(Message::ImageActions(Edit::RunText(
                Field::Name,
                "demo-next".into(),
            )));
            let _ = shell.update(Message::ImageActions(Edit::RunSubmit));
            let _ = shell.update(Message::ImageActions(Edit::RunCopy));
            assert!(rx.try_recv().is_err());
            if stale {
                let mut changed = snap.clone();
                changed.name = "external".into();
                store.apply(BackendEvent::Upsert(changed));
            }
            let _ = shell.update(Message::ImageActions(Edit::ConfirmEdit));
            if stale {
                assert!(rx.try_recv().is_err());
                let _ = shell.update(Message::ImageActions(Edit::Close));
            }
        }
        let Command::EditContainer(target, edit) = rx.try_recv().unwrap().cmd else {
            panic!("expected edit")
        };
        assert_eq!(target, id);
        assert!(!edit.recreates());
        let mut expected = spec;
        expected.name = Some("demo-next".into());
        assert_eq!(edit.desired, expected);
    }

    #[test]
    fn container_remove_needs_force_while_running_and_never_runs_without_confirm() {
        let (mut shell, store, backend, mut rx) = docker_shell();
        let id = running_container(&store, &backend);
        let _ = shell.select(id.clone(), false);
        let snap = store.get(&id).unwrap();
        let req = lifecycle::request(lifecycle::Action::Remove, &store, &snap).unwrap();

        let _ = shell.update(Message::Lifecycle(lifecycle::Message::Ask(req.clone())));
        assert!(shell.lifecycle.as_ref().unwrap().has_confirmation());
        assert!(rx.try_recv().is_err(), "asking never dispatches");

        let _ = shell.update(Message::Lifecycle(lifecycle::Message::SetForce(false)));
        let unforced = shell
            .lifecycle
            .as_ref()
            .unwrap()
            .confirmation()
            .cloned()
            .unwrap();
        let _ = shell.update(Message::Lifecycle(lifecycle::Message::Confirm(unforced)));
        assert!(
            rx.try_recv().is_err(),
            "running container without Force cannot confirm"
        );

        let _ = shell.update(Message::Lifecycle(lifecycle::Message::SetForce(true)));
        let forced = shell
            .lifecycle
            .as_ref()
            .unwrap()
            .confirmation()
            .cloned()
            .unwrap();
        let _ = shell.update(Message::Lifecycle(lifecycle::Message::Confirm(forced)));
        let command = rx.try_recv().unwrap();
        assert_eq!(
            command.cmd,
            Command::RemoveResource(
                id.clone(),
                RemoveOpts {
                    force: true,
                    volumes: false
                }
            )
        );
    }

    #[test]
    fn removed_container_clears_selection_and_pending_confirmation() {
        let (mut shell, store, backend, _rx) = docker_shell();
        let id = running_container(&store, &backend);
        let _ = shell.select(id.clone(), false);
        let snap = store.get(&id).unwrap();
        let req = lifecycle::request(lifecycle::Action::Remove, &store, &snap).unwrap();
        let _ = shell.update(Message::Lifecycle(lifecycle::Message::Ask(req)));
        assert!(shell.lifecycle.as_ref().unwrap().has_confirmation());

        store.apply(BackendEvent::Removed(id.clone()));
        let _ = shell.update(Message::Refresh {
            resources: true,
            logs: false,
            stats: false,
        });
        assert_ne!(shell.selected.as_ref(), Some(&id));
        assert!(!shell.lifecycle.as_ref().unwrap().has_confirmation());
    }

    #[test]
    fn pause_then_unpause_availability_follows_confirmed_commands() {
        let (mut shell, store, backend, mut rx) = docker_shell();
        let id = running_container(&store, &backend);
        let _ = shell.select(id.clone(), false);
        let snap = store.get(&id).unwrap();
        let pause = lifecycle::request(lifecycle::Action::Pause, &store, &snap).unwrap();
        let _ = shell.update(Message::Lifecycle(lifecycle::Message::Ask(pause.clone())));
        let _ = shell.update(Message::Lifecycle(lifecycle::Message::Confirm(pause)));
        let command = rx.try_recv().unwrap();
        assert_eq!(command.cmd, Command::Pause(id.clone()));
        finish(&mut shell, &store, &command);

        let mut paused = store.get(&id).unwrap();
        paused.detail["status"] = "paused".into();
        paused.detail["paused"] = true.into();
        store.apply(BackendEvent::Upsert(paused.clone()));
        assert!(lifecycle::request(lifecycle::Action::Unpause, &store, &paused).is_some());
        assert!(lifecycle::request(lifecycle::Action::Pause, &store, &paused).is_none());
    }

    #[test]
    fn read_only_connection_blocks_every_new_write_action() {
        let (mut shell, store, backend, mut rx) = docker_shell();
        shell.active_profile = Some(ConnectionProfile {
            id: "saved:ro".into(),
            name: "Prod RO".into(),
            host: "unix:///var/run/docker.sock".into(),
            source: dockyard_core::ConnectionSource::Saved,
            production: true,
            read_only: true,
            stacks_root: None,
        });
        assert!(!shell.lifecycle_enabled());
        let id = running_container(&store, &backend);
        let _ = shell.select(id.clone(), false);
        let snap = store.get(&id).unwrap();
        let remove = lifecycle::request(lifecycle::Action::Remove, &store, &snap);
        assert!(
            remove.is_some(),
            "availability is state, enablement is the gate"
        );
        let _ = shell.update(Message::Lifecycle(lifecycle::Message::Ask(remove.unwrap())));
        assert!(!shell.lifecycle.as_ref().unwrap().has_confirmation());

        shell.open_pull_modal("nginx:1.27");
        assert!(!shell.image_actions.as_ref().unwrap().is_open());
        shell.open_run_modal("nginx:1.27");
        assert!(!shell.image_actions.as_ref().unwrap().is_open());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn untag_dispatches_after_confirm_and_pull_labels_the_console() {
        let (mut shell, store, backend, mut rx) = docker_shell();
        let image_id = store
            .by_kind(&backend, ResourceKind::Image)
            .into_iter()
            .next()
            .unwrap();
        let mut image = store.get(&image_id).unwrap();
        image.detail["repo_tags"] = serde_json::json!(["app:1", "app:2"]);
        store.apply(BackendEvent::Upsert(image.clone()));
        let _ = shell.select(image_id.clone(), false);

        let _ = shell.update(Message::UntagAsk(image_id.clone(), "app:2".into()));
        assert!(shell.resources.as_ref().unwrap().has_confirmation());
        assert!(rx.try_recv().is_err());
        let req = resources::request_untag(&store, &image, "app:2").unwrap();
        let _ = shell.update(Message::Resources(resources::Message::Confirm(req)));
        assert_eq!(
            rx.try_recv().unwrap().cmd,
            Command::UntagImage(image_id.clone(), "app:2".into())
        );

        shell.open_pull_modal("nginx:1.27");
        assert!(shell.image_actions.as_ref().unwrap().is_open());
        let _ = shell.update(Message::ImageActions(image_actions::Message::PullSubmit));
        assert_eq!(
            rx.try_recv().unwrap().cmd,
            Command::PullImage("nginx:1.27".into())
        );
        assert_eq!(
            shell
                .compose_output
                .tab_label()
                .map(|(label, _)| label)
                .as_deref(),
            Some("Docker · pull nginx:1.27")
        );
    }

    #[test]
    fn run_modal_dispatches_run_container_and_compose_label_is_unchanged() {
        let (mut shell, _store, _backend, mut rx) = docker_shell();
        shell.open_run_modal("nginx:1.27");
        let _ = shell.update(Message::ImageActions(image_actions::Message::RunSubmit));
        let command = rx.try_recv().unwrap();
        let Command::RunContainer(spec) = command.cmd else {
            panic!("expected RunContainer");
        };
        assert_eq!(spec.image, "nginx:1.27");
        assert!(!shell.image_actions.as_ref().unwrap().is_open());
        let _ = shell.start_compose_output(compose_output::RunInfo {
            id: command.id,
            title: "Compose".into(),
            project: "demo".into(),
            action: "up".into(),
            command_line: "docker compose up".into(),
        });
        assert_eq!(
            shell
                .compose_output
                .tab_label()
                .map(|(label, _)| label)
                .as_deref(),
            Some("Compose · demo")
        );
    }
}

#[cfg(test)]
mod resource_form_and_prune_tests {
    use super::*;
    use dockyard_core::{
        Backend, BackendEvent, BackendId, Command, CommandEnvelope, DiskUsageCategory,
        DiskUsageReport, FakeBackend, Health, PruneOpts, PruneReport, RemoveOpts, ResourceSnapshot,
    };
    use serde_json::json;
    use tokio::sync::mpsc;

    /// Docker shell over the fixture, with its resources upserted. Returns the receiver of
    /// commands sent to the fake backend.
    fn docker_shell() -> (Shell, Store, BackendId, mpsc::Receiver<CommandEnvelope>) {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        store.apply(BackendEvent::Connection(
            backend.id(),
            backend.data().connection.clone(),
        ));
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let (commands, rx) = mpsc::channel(32);
        let (shell, _) = Shell::boot(
            store.clone(),
            backend.id(),
            Some(Workspace::Examples(vec![], None)),
            Some(DockerActions {
                commands,
                endpoint: "Fixture".into(),
                fake: true,
            }),
        );
        (shell, store, backend.id(), rx)
    }

    fn snapshot(
        backend: &BackendId,
        kind: ResourceKind,
        name: &str,
        detail: serde_json::Value,
    ) -> ResourceSnapshot {
        ResourceSnapshot {
            id: ResourceId::new(backend, kind, name),
            parent: None,
            name: name.into(),
            health: Health::Unknown,
            labels: Default::default(),
            detail,
        }
    }

    fn refresh(shell: &mut Shell) {
        let _ = shell.update(Message::Refresh {
            resources: true,
            logs: false,
            stats: false,
        });
    }

    #[test]
    fn volume_in_use_cannot_confirm_and_unused_volume_dispatches_remove() {
        let (mut shell, store, backend, mut rx) = docker_shell();
        let volume = snapshot(
            &backend,
            ResourceKind::Volume,
            "data",
            json!({"driver": "local"}),
        );
        let user = snapshot(
            &backend,
            ResourceKind::Container,
            "api",
            json!({"volumes": ["data:/data"], "running": false}),
        );
        store.apply(BackendEvent::Upsert(volume.clone()));
        store.apply(BackendEvent::Upsert(user.clone()));
        let _ = shell.select(volume.id.clone(), false);
        let snap = store.get(&volume.id).unwrap();
        let req = resources::request_remove(&store, &snap).unwrap();
        let _ = shell.update(Message::Resources(resources::Message::Ask(req.clone())));
        assert!(shell.resources.as_ref().unwrap().has_confirmation());
        let _ = shell.update(Message::Resources(resources::Message::Confirm(req.clone())));
        assert!(rx.try_recv().is_err(), "a volume in use never dispatches");

        store.apply(BackendEvent::Removed(user.id.clone()));
        let _ = shell.update(Message::Resources(resources::Message::Ask(req.clone())));
        let _ = shell.update(Message::Resources(resources::Message::Confirm(req)));
        assert_eq!(
            rx.try_recv().unwrap().cmd,
            Command::RemoveResource(volume.id.clone(), RemoveOpts::default())
        );
    }

    #[test]
    fn create_volume_validates_then_dispatches_create_volume() {
        let (mut shell, store, _backend, mut rx) = docker_shell();
        let _ = shell.update(Message::ResourceForms(
            resource_forms::Message::OpenCreateVolume,
        ));
        assert!(shell.resource_forms.as_ref().unwrap().is_open());
        let _ = shell.update(Message::ResourceForms(resource_forms::Message::VolumeName(
            "bad name".into(),
        )));
        let _ = shell.update(Message::ResourceForms(
            resource_forms::Message::VolumeSubmit,
        ));
        assert!(rx.try_recv().is_err());
        assert!(shell.resource_forms.as_ref().unwrap().is_open());

        let _ = shell.update(Message::ResourceForms(resource_forms::Message::VolumeName(
            "scratch".into(),
        )));
        let _ = shell.update(Message::ResourceForms(
            resource_forms::Message::VolumeSubmit,
        ));
        match rx.try_recv().unwrap().cmd {
            Command::CreateVolume(spec) => {
                assert_eq!(spec.name, "scratch");
                assert_eq!(spec.driver.as_deref(), Some("local"));
                assert!(spec.labels.is_empty());
            }
            other => panic!("expected CreateVolume, got {other:?}"),
        }
        assert!(!shell.resource_forms.as_ref().unwrap().is_open());
        assert!(shell.notice.is_some());
        assert!(
            store
                .get(&ResourceId::new(&_backend, ResourceKind::Volume, "scratch"))
                .is_none()
        );
    }

    #[test]
    fn predefined_and_in_use_networks_cannot_be_removed() {
        let (mut shell, store, backend, mut rx) = docker_shell();
        let bridge = snapshot(
            &backend,
            ResourceKind::Network,
            "bridge",
            json!({"driver": "bridge"}),
        );
        store.apply(BackendEvent::Upsert(bridge.clone()));
        let snap = store.get(&bridge.id).unwrap();
        assert!(resources::request_remove(&store, &snap).is_none());
        assert!(resources::predefined_network_hint(&snap).is_some());

        let front = snapshot(
            &backend,
            ResourceKind::Network,
            "front",
            json!({"driver": "bridge"}),
        );
        let web = snapshot(
            &backend,
            ResourceKind::Container,
            "web",
            json!({"network": "front", "running": false}),
        );
        store.apply(BackendEvent::Upsert(front.clone()));
        store.apply(BackendEvent::Upsert(web));
        let _ = shell.select(front.id.clone(), false);
        let req = resources::request_remove(&store, &store.get(&front.id).unwrap()).unwrap();
        let _ = shell.update(Message::Resources(resources::Message::Ask(req.clone())));
        let _ = shell.update(Message::Resources(resources::Message::Confirm(req)));
        assert!(
            rx.try_recv().is_err(),
            "a network with containers never dispatches"
        );
    }

    #[test]
    fn create_network_then_connect_and_disconnect_dispatch_commands() {
        let (mut shell, store, backend, mut rx) = docker_shell();
        let _ = shell.update(Message::ResourceForms(
            resource_forms::Message::OpenCreateNetwork,
        ));
        let _ = shell.update(Message::ResourceForms(
            resource_forms::Message::NetworkName("front".into()),
        ));
        let _ = shell.update(Message::ResourceForms(
            resource_forms::Message::NetworkInternal(true),
        ));
        let _ = shell.update(Message::ResourceForms(
            resource_forms::Message::NetworkSubmit,
        ));
        match rx.try_recv().unwrap().cmd {
            Command::CreateNetwork(spec) => {
                assert_eq!(spec.name, "front");
                assert!(spec.internal);
            }
            other => panic!("expected CreateNetwork, got {other:?}"),
        }

        let front = snapshot(
            &backend,
            ResourceKind::Network,
            "front",
            json!({"driver": "bridge"}),
        );
        let web = snapshot(
            &backend,
            ResourceKind::Container,
            "web",
            json!({"network": "", "running": false}),
        );
        store.apply(BackendEvent::Upsert(front.clone()));
        store.apply(BackendEvent::Upsert(web.clone()));
        let _ = shell.update(Message::ResourceForms(
            resource_forms::Message::OpenConnectContainer(web.id.clone()),
        ));
        let _ = shell.update(Message::ResourceForms(
            resource_forms::Message::ConnectPick(resource_forms::Choice {
                id: front.id.clone(),
                label: "front".into(),
            }),
        ));
        let _ = shell.update(Message::ResourceForms(
            resource_forms::Message::ConnectSubmit,
        ));
        assert_eq!(
            rx.try_recv().unwrap().cmd,
            Command::ConnectNetwork(front.id.clone(), web.id.clone())
        );

        store.apply(BackendEvent::Upsert(snapshot(
            &backend,
            ResourceKind::Container,
            "web",
            json!({"network": "front", "running": false}),
        )));
        let _ = shell.update(Message::ResourceForms(
            resource_forms::Message::AskDisconnect(front.id.clone(), web.id.clone()),
        ));
        assert!(shell.resource_forms.as_ref().unwrap().is_open());
        let _ = shell.update(Message::ResourceForms(
            resource_forms::Message::DisconnectSubmit,
        ));
        assert_eq!(
            rx.try_recv().unwrap().cmd,
            Command::DisconnectNetwork(front.id, web.id)
        );
    }

    #[test]
    fn prune_reads_disk_usage_and_requires_typing_for_volumes() {
        let (mut shell, store, _backend, mut rx) = docker_shell();
        let _ = shell.update(Message::OpenPrune);
        let usage = rx.try_recv().unwrap();
        assert_eq!(usage.cmd, Command::DiskUsage);
        let category = |total, active, size, reclaim| DiskUsageCategory {
            total,
            active,
            size_bytes: size,
            reclaimable_bytes: reclaim,
        };
        store.apply(BackendEvent::DiskUsage(
            usage.id,
            DiskUsageReport {
                containers: category(4, 1, 1_000, 800),
                images: category(6, 2, 5_000, 3_000),
                volumes: category(2, 1, 10, 5),
                build_cache: category(3, 0, 700, 700),
                networks_total: 3,
                networks_unused: 1,
            },
        ));
        refresh(&mut shell);
        assert!(shell.prune.as_ref().unwrap().loaded());
        assert!(!shell.prune.as_ref().unwrap().selection().volumes);

        let _ = shell.update(Message::Prune(prune::Message::Toggle(
            prune::Category::Volumes,
            true,
        )));
        let _ = shell.update(Message::Prune(prune::Message::AskPrune));
        let _ = shell.update(Message::Prune(prune::Message::Run));
        assert!(rx.try_recv().is_err(), "volumes need the typed word");
        let _ = shell.update(Message::Prune(prune::Message::Typed("prune".into())));
        let _ = shell.update(Message::Prune(prune::Message::Run));
        let prune_cmd = rx.try_recv().unwrap();
        assert_eq!(
            prune_cmd.cmd,
            Command::Prune(PruneOpts {
                containers: true,
                images: true,
                all_images: false,
                build_cache: true,
                volumes: true,
                networks: true,
            })
        );
        assert!(!shell.prune.as_ref().unwrap().is_open());
        assert!(shell.show_compose_output);

        store.apply(BackendEvent::Pruned(
            prune_cmd.id,
            PruneReport {
                containers: 3,
                images: 2,
                reclaimed_bytes: 1_300_000_000,
                ..Default::default()
            },
        ));
        store.apply(BackendEvent::CommandDone(prune_cmd.id, Ok(())));
        refresh(&mut shell);
        let notice = shell.notice.as_ref().unwrap();
        assert_eq!(notice.text, "Reclaimed 1.2 GB (3 containers, 2 images)");
        assert!(!notice.failed);
    }
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    fn boot() -> Shell {
        let (shell, _) = Shell::boot(
            Store::new(Default::default()),
            BackendId("docker:local".into()),
            Some(Workspace::Examples(vec![], None)),
            None,
        );
        shell
    }

    #[test]
    fn restored_layout_and_window_size_apply_to_the_layout() {
        let mut shell = boot();
        let mut settings = Settings::default();
        settings.window.width = 1300.;
        settings.window.height = 850.;
        settings.layout.left_width = Some(300.);
        settings.layout.inspector_visible = false;
        settings.layout.bottom_height = Some(180.);
        shell.apply_settings(settings.clone(), None);
        assert_eq!(shell.window, Size::new(1300., 850.));
        assert!(!shell.show_inspector);
        assert_eq!(shell.panels.tree, 300.);
        assert_eq!(shell.panel_sizes().tree, 300.);
        assert_eq!(shell.panels.bottom, 180.);
        assert_eq!(shell.settings(), &settings);
        assert!(!shell.settings_dirty);
    }

    #[test]
    fn saved_window_sizes_never_open_below_the_minimum() {
        let small = WindowState {
            width: 100.,
            height: 100.,
            x: None,
            y: None,
            maximized: false,
        };
        assert_eq!(restored_window_size(&small), min_window_size());
        let (size, position) = window_placement(None);
        assert_eq!(size, Size::new(T.sizes.window_width, T.sizes.window_height));
        assert!(matches!(position, iced::window::Position::Centered));
        let saved = Persistence {
            settings: Settings::default(),
            path: None,
        };
        let (_, position) = window_placement(Some(&saved));
        assert!(matches!(position, iced::window::Position::Centered));
    }

    #[test]
    fn divider_drag_marks_settings_dirty_and_updates_the_value() {
        let mut shell = boot();
        shell.apply_settings(Settings::default(), None);
        assert!(!shell.settings_dirty);
        let before = shell.panels.tree;
        let _ = shell.update(Message::DragSplit(Split::Tree, 40.));
        assert!(shell.settings_dirty);
        assert_ne!(shell.panels.tree, before);
        assert_eq!(shell.settings().layout.left_width, Some(shell.panels.tree));
    }

    #[test]
    fn panel_visibility_changes_are_mirrored_into_settings() {
        let mut shell = boot();
        shell.apply_settings(Settings::default(), None);
        shell.show_inspector = false;
        shell.show_logs = false;
        let _ = shell.update(Message::Resize(Size::new(1200., 800.)));
        assert!(shell.settings_dirty);
        assert!(!shell.settings().layout.inspector_visible);
        assert!(!shell.settings().layout.bottom_visible);
        assert_eq!(shell.settings().window.width, 1200.);
    }

    #[test]
    fn flush_saves_to_the_path_and_reload_matches() {
        let dir = std::env::temp_dir().join(format!(
            "dockyard-ui-settings-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");
        let mut shell = boot();
        shell.apply_settings(Settings::default(), Some(path.clone()));
        let _ = shell.update(Message::DragSplit(Split::Bottom, -60.));
        shell.show_tree = false;
        let _ = shell.update(Message::Resize(Size::new(1200., 800.)));
        assert!(shell.settings_dirty);
        let _ = shell.update(Message::SettingsTick);
        assert!(!shell.settings_dirty);
        assert!(path.exists());

        let reloaded = Settings::load_from(&path);
        assert_eq!(&reloaded, shell.settings());
        let mut fresh = boot();
        fresh.apply_settings(reloaded, None);
        assert!(!fresh.show_tree);
        assert_eq!(fresh.panels.bottom, shell.panels.bottom);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn without_a_path_changes_stay_in_memory() {
        let mut shell = boot();
        shell.apply_settings(Settings::default(), None);
        let _ = shell.update(Message::DragSplit(Split::Inspector, 20.));
        assert!(shell.settings_dirty);
        let _ = shell.update(Message::SettingsTick);
        assert!(!shell.settings_dirty);
        assert!(shell.settings().layout.inspector_width.is_some());
    }
}

#[cfg(test)]
mod settings_modal_tests {
    use super::*;
    use dockyard_core::{Settings, Store};

    fn boot() -> Shell {
        let (mut shell, _) = Shell::boot(
            Store::new(Default::default()),
            BackendId("docker:local".into()),
            Some(Workspace::Examples(vec![], None)),
            None,
        );
        shell.apply_settings(Settings::default(), None);
        shell
    }

    fn key(key: Key, physical: keyboard::key::Code, modifiers: Modifiers) -> Message {
        Message::Key {
            key,
            physical_key: keyboard::key::Physical::Code(physical),
            modifiers,
            captured: false,
        }
    }

    #[test]
    fn ctrl_comma_opens_settings_and_escape_discards_the_draft() {
        let mut shell = boot();
        let _ = shell.update(key(
            Key::Character(",".into()),
            keyboard::key::Code::Comma,
            Modifiers::COMMAND,
        ));
        assert!(shell.settings_modal.is_open());
        let _ = shell.update(Message::SettingsModal(settings_modal::Message::Wrap(true)));
        let _ = shell.update(key(
            Key::Named(Named::Escape),
            keyboard::key::Code::Escape,
            Modifiers::empty(),
        ));
        assert!(!shell.settings_modal.is_open());
        assert!(!shell.settings().logs.wrap);
    }

    #[test]
    fn search_action_opens_settings_and_manage_connections_hands_off() {
        let mut shell = boot();
        let _ = shell.activate_search_target(search::Target::Action(search::QuickAction::Settings));
        assert!(shell.settings_modal.is_open());
        let _ = shell.update(Message::SettingsModal(
            settings_modal::Message::ManageConnections,
        ));
        assert!(!shell.settings_modal.is_open());
    }

    #[test]
    fn apply_persists_to_settings_and_ok_closes() {
        let mut shell = boot();
        let _ = shell.update(Message::OpenSettings);
        let _ = shell.update(Message::SettingsModal(settings_modal::Message::Timestamps(
            false,
        )));
        let _ = shell.update(Message::SettingsModal(settings_modal::Message::Apply));
        assert!(shell.settings_dirty);
        assert!(!shell.settings().logs.timestamps);
        assert!(shell.settings_modal.is_open());
        let _ = shell.update(Message::SettingsModal(settings_modal::Message::Ok));
        assert!(!shell.settings_modal.is_open());
    }

    #[test]
    fn invalid_tail_is_rejected_and_out_of_range_is_clamped() {
        let mut shell = boot();
        let _ = shell.update(Message::OpenSettings);
        let _ = shell.update(Message::SettingsModal(settings_modal::Message::TailInput(
            "ten".into(),
        )));
        let _ = shell.update(Message::SettingsModal(settings_modal::Message::Ok));
        assert!(shell.settings_modal.is_open());
        assert_eq!(shell.settings().logs.tail, Settings::default().logs.tail);

        let _ = shell.update(Message::SettingsModal(settings_modal::Message::TailInput(
            "99999".into(),
        )));
        let _ = shell.update(Message::SettingsModal(settings_modal::Message::Ok));
        assert_eq!(shell.settings().logs.tail, dockyard_core::MAX_LOG_TAIL);
    }

    #[test]
    fn logs_toolbar_toggles_sync_with_settings_both_ways() {
        let mut shell = boot();
        let _ = shell.update(Message::Logs(logs::Message::ToggleWrap));
        let _ = shell.update(Message::Logs(logs::Message::ToggleTimestamps));
        assert!(shell.settings().logs.wrap);
        assert!(!shell.settings().logs.timestamps);
        assert!(shell.settings_dirty);
        assert_eq!(shell.logs.display(), (true, false));

        let _ = shell.update(Message::OpenSettings);
        let _ = shell.update(Message::SettingsModal(settings_modal::Message::Wrap(false)));
        let _ = shell.update(Message::SettingsModal(settings_modal::Message::Ok));
        assert!(!shell.settings().logs.wrap);
        assert_eq!(shell.logs.display(), (false, false));
    }

    #[test]
    fn settings_round_trip_keeps_layout_and_window_state() {
        let mut shell = boot();
        shell.show_inspector = false;
        let _ = shell.update(Message::Resize(Size::new(1200., 800.)));
        let layout = shell.settings().layout.clone();
        assert!(!layout.inspector_visible);
        let _ = shell.update(Message::OpenSettings);
        let _ = shell.update(Message::SettingsModal(settings_modal::Message::Indent(1)));
        let _ = shell.update(Message::SettingsModal(settings_modal::Message::Ok));
        assert_eq!(shell.settings().layout, layout);
        assert_eq!(shell.settings().editor.indent, 3);
    }
}

#[cfg(test)]
mod find_switcher_tests {
    use super::*;
    use dockyard_core::{Backend, FakeBackend};
    use iced::widget::text_editor::Action;

    fn boot() -> Shell {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        let (commands, _rx) = tokio::sync::mpsc::channel(4);
        let (shell, _) = Shell::boot(
            store,
            backend.id(),
            Some(Workspace::Examples(vec![], None)),
            Some(DockerActions {
                commands,
                endpoint: "Fixture".into(),
                fake: true,
            }),
        );
        shell
    }

    fn press(
        shell: &mut Shell,
        key: Key,
        code: keyboard::key::Code,
        modifiers: Modifiers,
        captured: bool,
    ) {
        let _ = shell.update(Message::Key {
            key,
            physical_key: keyboard::key::Physical::Code(code),
            modifiers,
            captured,
        });
    }

    fn use_single_line_editor(shell: &mut Shell, text: &str) {
        shell.editor = Some(editor::Editor::compose("docker-compose.yml", text, vec![]));
    }

    #[test]
    fn cmd_f_opens_the_bar_prefilled_from_selection_and_escape_closes_keeping_selection() {
        let mut shell = boot();
        use_single_line_editor(&mut shell, "image: nginx");
        let _ = shell.update(Message::Editor(editor::Message::Action(Action::SelectAll)));
        press(
            &mut shell,
            Key::Character("f".into()),
            keyboard::key::Code::KeyF,
            Modifiers::COMMAND,
            false,
        );
        let editor = shell.editor.as_ref().unwrap();
        assert!(editor.find_open());
        assert_eq!(editor.find_query(), "image: nginx");

        press(
            &mut shell,
            Key::Named(Named::Escape),
            keyboard::key::Code::Escape,
            Modifiers::empty(),
            false,
        );
        let editor = shell.editor.as_ref().unwrap();
        assert!(!editor.find_open());
        assert_eq!(editor.selected_text().as_deref(), Some("image: nginx"));
    }

    #[test]
    fn enter_moves_between_matches_only_when_the_bar_has_focus() {
        let mut shell = boot();
        use_single_line_editor(&mut shell, "a b a b");
        press(
            &mut shell,
            Key::Character("f".into()),
            keyboard::key::Code::KeyF,
            Modifiers::COMMAND,
            false,
        );
        let _ = shell.update(Message::Editor(editor::Message::Find(
            editor::find::Msg::Query("a".into()),
        )));
        assert_eq!(shell.editor.as_ref().unwrap().selected_range(), 0..1);

        // The text editor consumes Enter (captured), so the bar must not move.
        press(
            &mut shell,
            Key::Named(Named::Enter),
            keyboard::key::Code::Enter,
            Modifiers::empty(),
            true,
        );
        assert_eq!(shell.editor.as_ref().unwrap().selected_range(), 0..1);

        press(
            &mut shell,
            Key::Named(Named::Enter),
            keyboard::key::Code::Enter,
            Modifiers::empty(),
            false,
        );
        assert_eq!(shell.editor.as_ref().unwrap().selected_range(), 4..5);

        press(
            &mut shell,
            Key::Named(Named::Enter),
            keyboard::key::Code::Enter,
            Modifiers::SHIFT,
            false,
        );
        assert_eq!(shell.editor.as_ref().unwrap().selected_range(), 0..1);

        press(
            &mut shell,
            Key::Named(Named::F3),
            keyboard::key::Code::F3,
            Modifiers::empty(),
            false,
        );
        assert_eq!(shell.editor.as_ref().unwrap().selected_range(), 4..5);
    }

    #[test]
    fn ctrl_tab_opens_the_switcher_and_enter_focuses_the_next_file() {
        let mut shell = boot();
        assert_eq!(shell.editor.as_ref().unwrap().active_tab(), 0);
        press(
            &mut shell,
            Key::Named(Named::Tab),
            keyboard::key::Code::Tab,
            Modifiers::CTRL,
            false,
        );
        assert!(shell.switcher.open);
        press(
            &mut shell,
            Key::Named(Named::Enter),
            keyboard::key::Code::Enter,
            Modifiers::empty(),
            false,
        );
        assert!(!shell.switcher.open);
        assert_eq!(shell.editor.as_ref().unwrap().active_tab(), 1);
    }

    #[test]
    fn switcher_filters_open_files_and_escape_closes_it() {
        let mut shell = boot();
        press(
            &mut shell,
            Key::Character("e".into()),
            keyboard::key::Code::KeyE,
            Modifiers::COMMAND,
            false,
        );
        assert!(shell.switcher.open);
        let _ = shell.update(Message::Switcher(switcher::Message::Query(
            "dockerfile".into(),
        )));
        press(
            &mut shell,
            Key::Named(Named::Enter),
            keyboard::key::Code::Enter,
            Modifiers::empty(),
            false,
        );
        assert_eq!(shell.editor.as_ref().unwrap().active_tab(), 1);

        press(
            &mut shell,
            Key::Character("e".into()),
            keyboard::key::Code::KeyE,
            Modifiers::COMMAND,
            false,
        );
        assert!(shell.switcher.open);
        press(
            &mut shell,
            Key::Named(Named::Escape),
            keyboard::key::Code::Escape,
            Modifiers::empty(),
            false,
        );
        assert!(!shell.switcher.open);
    }
}
