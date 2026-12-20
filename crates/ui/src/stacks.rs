//! In-app stack lifecycle & file management: JetBrains New UI stack menus,
//! two-pane New Stack wizard (local & SSH/Dockhand), sibling files, and Remove Stack dialog.

use std::path::PathBuf;
use std::sync::Arc;

use dockyard_core::{
    RecentStack, RemoteStackSpec, ResourceId, stack_templates, validate_stack_project_name,
};
use dockyard_editor::{Language, Provider, Syntax};
use iced::widget::{
    Space, button, checkbox, column, container, mouse_area, pick_list, row, scrollable, text,
    text_editor, text_input, tooltip,
};
use iced::{Alignment, Element, Fill, Length, Padding, Rectangle, Size, mouse};

use crate::{
    T, checkbox_style, click_anchor, color, compose, danger_button_style, editor,
    files::pointer_shield,
    font_code, font_ui_medium, font_ui_semibold, ghost_button_style, h_divider, icons,
    primary_button_style, secondary_button_style,
    shell::{ComposeActions, LocalCompose, LocalFile},
    tooltip_box,
};

const U: f32 = T.sizes.unit;
const COMPOSE_FILENAMES: [&str; 3] = ["compose.yaml", "compose.yml", "docker-compose.yml"];

/// Local Compose project loaded by `StackHost::open_local_stack` or `create_local_stack`.
#[derive(Clone)]
pub struct OpenedLocalStack {
    pub project_name: String,
    pub compose_path: PathBuf,
    pub workdir: PathBuf,
    pub compose: LocalCompose,
    pub providers: Vec<Arc<dyn Provider>>,
    pub actions: Option<ComposeActions>,
    pub tracked_files: Vec<PathBuf>,
}

/// Request from the UI New Stack wizard to create a local Compose stack directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateLocalStackRequest {
    pub project_name: String,
    pub directory: PathBuf,
    pub compose_filename: String,
    pub compose_content: String,
    pub env_content: Option<String>,
}

/// Newly created local sibling file (`.env` or `compose.override.yaml`).
#[derive(Clone)]
pub struct SiblingFileCreated {
    pub file: LocalFile,
    pub path: PathBuf,
    pub actions: Option<ComposeActions>,
}

/// Host controller implemented by `app` for local filesystem stack operations and Recent Stacks.
pub trait StackHost: Send + Sync {
    fn recent_stacks(&self) -> Vec<RecentStack>;
    fn open_local_stack(&self, path: PathBuf) -> Result<OpenedLocalStack, String>;
    fn create_local_stack(&self, req: CreateLocalStackRequest) -> Result<OpenedLocalStack, String>;
    fn create_local_sibling(
        &self,
        workdir: PathBuf,
        filename: String,
        content: String,
    ) -> Result<SiblingFileCreated, String>;
    fn close_local_stack(&self);
    fn remove_local_stack(&self, workdir: PathBuf, files: Vec<PathBuf>) -> Result<(), String>;
    fn forget_recent_stack(&self, compose_file: PathBuf);
}

#[derive(Clone, Debug)]
pub(crate) enum StackKindInfo {
    Local {
        workdir: PathBuf,
        files: Vec<PathBuf>,
    },
    Remote {
        id: ResourceId,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct ActiveStackInfo {
    pub project_name: String,
    pub kind: StackKindInfo,
    pub has_env: bool,
    pub has_override: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct StackContext {
    pub active: Option<ActiveStackInfo>,
    pub selected_service: Option<String>,
    pub can_reload_remote: bool,
    pub remote_host_label: Option<String>,
    pub default_remote_root: String,
    pub has_dockhand: bool,
    pub remote_ssh_available: bool,
    pub connected: bool,
    pub read_only: bool,
    pub production: bool,
    pub actions_enabled: bool,
    pub compose_busy: bool,
    pub dirty: bool,
    pub dockerfile: Option<(String, bool)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SiblingKind {
    Env,
    OverrideYaml,
}

impl SiblingKind {
    pub(crate) fn filename(self) -> &'static str {
        match self {
            SiblingKind::Env => ".env",
            SiblingKind::OverrideYaml => "compose.override.yaml",
        }
    }

    pub(crate) fn default_content(self) -> String {
        match self {
            SiblingKind::Env => "# Stack environment variables\n".to_owned(),
            SiblingKind::OverrideYaml => "\
# Local overrides merged on top of the primary Compose file
services: {}
"
            .to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropdownMode {
    StacksLeft,
    RunActionsRight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WizardTab {
    Compose,
    Env,
}

#[derive(Clone, Debug)]
pub(crate) enum Message {
    SetLeftAnchor(Rectangle),
    ToggleDropdown,
    ToggleRunMenu,
    CloseDropdown,
    PickDockerfile,
    CloseDockerfile,
    PickComposeFile,
    PickStackFolder,
    OpenRecent(PathBuf),
    ForgetRecent(PathBuf),
    CloseLocalStack,
    ReloadRemote,
    ComposeAction(compose::Message),
    OpenOrCreateSibling(SiblingKind),
    OpenNewWizard,
    CloseNewWizard,
    WizardSetTarget(bool),
    WizardEditProject(String),
    WizardSelectComposeFilename(String),
    WizardEditDirectory(String),
    WizardBrowseFolder,
    WizardSelectTemplate(usize),
    WizardImportYaml,
    WizardSwitchTab(WizardTab),
    WizardEditCompose(text_editor::Action),
    WizardToggleEnv(bool),
    WizardEditEnv(text_editor::Action),
    WizardToggleStart(bool),
    WizardSubmit,
    OpenRemoveModal,
    CloseRemoveModal,
    RemoveToggleRunDown(bool),
    RemoveTypeConfirm(String),
    RemoveSubmit,
    ConfirmDiscardAction,
    CancelPendingAction,
    Noop,
}

pub(crate) enum Outcome {
    PickDockerfile,
    CloseDockerfile(String),
    None,
    PickComposeFile,
    PickStackFolder,
    PickWizardFolder,
    PickWizardImportYaml,
    OpenedLocal {
        opened: OpenedLocalStack,
        start_after_create: bool,
    },
    ClosedLocal,
    ReloadRemote,
    ComposeAction(compose::Message),
    OpenOrCreateSibling(SiblingKind),
    CreateRemote(RemoteStackSpec),
    RemoveLocal {
        run_down: bool,
        workdir: PathBuf,
        files: Vec<PathBuf>,
    },
    RemoveRemote(ResourceId),
}

#[derive(Clone, Debug)]
enum PendingAction {
    CloseDockerfile(String),
    PickComposeFile,
    PickStackFolder,
    OpenRecent(PathBuf),
    OpenNewWizard,
    CloseLocalStack,
}

impl PendingAction {
    fn label(&self) -> &'static str {
        match self {
            PendingAction::CloseDockerfile(_) => "Close current Dockerfile?",
            PendingAction::PickComposeFile
            | PendingAction::PickStackFolder
            | PendingAction::OpenRecent(_) => "Open another Compose stack?",
            PendingAction::OpenNewWizard => "Open New Stack wizard?",
            PendingAction::CloseLocalStack => "Close current Compose stack?",
        }
    }
}

struct WizardState {
    remote: bool,
    project_name: String,
    compose_filename: String,
    directory: String,
    dir_manually_edited: bool,
    template_index: usize,
    active_tab: WizardTab,
    compose_content: text_editor::Content,
    compose_spans: editor::Highlights,
    compose_syntax: Syntax,
    include_env: bool,
    env_content: text_editor::Content,
    start_after_create: bool,
    submitting: bool,
    error: Option<String>,
}

impl WizardState {
    fn rehighlight_compose(&mut self) {
        let source = self.compose_content.text();
        self.compose_spans = editor::Highlights(Arc::new(self.compose_syntax.highlight(&source)));
    }
}

struct RemoveModalState {
    project_name: String,
    kind: StackKindInfo,
    location: String,
    files: Vec<String>,
    run_down: bool,
    typed_confirm: String,
    submitting: bool,
    error: Option<String>,
}

pub(crate) struct Manager {
    host: Arc<dyn StackHost>,
    recent: Vec<RecentStack>,
    dropdown: Option<DropdownMode>,
    left_anchor: Option<Rectangle>,
    run_anchor: Option<Rectangle>,
    dropdown_error: Option<String>,
    pending_action: Option<PendingAction>,
    wizard: Option<WizardState>,
    remove_modal: Option<RemoveModalState>,
}

impl Manager {
    pub(crate) fn new(host: Arc<dyn StackHost>) -> Self {
        let recent = host.recent_stacks();
        Self {
            host,
            recent,
            dropdown: None,
            left_anchor: None,
            run_anchor: None,
            dropdown_error: None,
            pending_action: None,
            wizard: None,
            remove_modal: None,
        }
    }

    pub(crate) fn set_run_anchor(&mut self, rect: Rectangle) {
        self.run_anchor = Some(rect);
    }

    pub(crate) fn recent_stacks(&self) -> &[RecentStack] {
        &self.recent
    }

    pub(crate) fn refresh_recent(&mut self) {
        self.recent = self.host.recent_stacks();
    }

    pub(crate) fn is_dropdown_open(&self) -> bool {
        self.dropdown.is_some()
    }

    pub(crate) fn is_modal_open(&self) -> bool {
        self.wizard.is_some() || self.remove_modal.is_some()
    }

    pub(crate) fn is_overlay_open(&self) -> bool {
        self.dropdown.is_some() || self.is_modal_open()
    }

    pub(crate) fn close_dropdown(&mut self) {
        self.dropdown = None;
        self.pending_action = None;
        self.dropdown_error = None;
    }

    pub(crate) fn handle_modal_escape(&mut self) {
        if let Some(w) = &mut self.wizard {
            if !w.submitting {
                self.wizard = None;
            }
            return;
        }
        if let Some(r) = &self.remove_modal
            && !r.submitting
        {
            self.remove_modal = None;
        }
    }

    pub(crate) fn open_path(&mut self, path: PathBuf) -> Result<OpenedLocalStack, String> {
        let opened = self.host.open_local_stack(path)?;
        self.refresh_recent();
        self.close_dropdown();
        Ok(opened)
    }

    pub(crate) fn create_sibling(
        &self,
        workdir: PathBuf,
        filename: String,
        content: String,
    ) -> Result<SiblingFileCreated, String> {
        self.host.create_local_sibling(workdir, filename, content)
    }

    pub(crate) fn remove_local_stack(
        &mut self,
        workdir: PathBuf,
        files: Vec<PathBuf>,
    ) -> Result<(), String> {
        self.host.remove_local_stack(workdir, files)?;
        self.refresh_recent();
        self.remove_modal = None;
        Ok(())
    }

    pub(crate) fn set_wizard_directory(&mut self, path: PathBuf) {
        if let Some(w) = &mut self.wizard {
            w.directory = path.display().to_string();
            w.dir_manually_edited = true;
            w.error = None;
        }
    }

    pub(crate) fn set_wizard_compose_yaml(&mut self, yaml: String) {
        if let Some(w) = &mut self.wizard {
            w.compose_content = text_editor::Content::with_text(&yaml);
            w.rehighlight_compose();
            w.active_tab = WizardTab::Compose;
            w.error = None;
        }
    }

    pub(crate) fn remote_create_done(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.wizard = None;
            }
            Err(err) => {
                if let Some(w) = &mut self.wizard {
                    w.submitting = false;
                    w.error = Some(err);
                }
            }
        }
    }

    pub(crate) fn remote_remove_done(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.remove_modal = None;
            }
            Err(err) => {
                if let Some(r) = &mut self.remove_modal {
                    r.submitting = false;
                    r.error = Some(err);
                }
            }
        }
    }

    pub(crate) fn set_dropdown_error(&mut self, err: String) {
        self.dropdown_error = Some(err);
    }

    pub(crate) fn open_wizard(&mut self, ctx: &StackContext) {
        self.close_dropdown();
        let project = "my-stack".to_owned();
        let remote = ctx.remote_ssh_available;
        let dir = if remote {
            default_remote_stack_dir(&ctx.default_remote_root, &project)
        } else {
            default_local_stack_dir(&project)
        };
        let tpl = &stack_templates()[0];
        let compose_content = text_editor::Content::with_text(tpl.compose_yaml);
        let mut compose_syntax = Syntax::new(Language::Yaml);
        let compose_spans =
            editor::Highlights(Arc::new(compose_syntax.highlight(&compose_content.text())));
        self.wizard = Some(WizardState {
            remote,
            project_name: project,
            compose_filename: "compose.yaml".into(),
            directory: dir,
            dir_manually_edited: false,
            template_index: 0,
            active_tab: WizardTab::Compose,
            compose_content,
            compose_spans,
            compose_syntax,
            include_env: tpl.env_template.is_some(),
            env_content: text_editor::Content::with_text(tpl.env_template.unwrap_or("")),
            start_after_create: false,
            submitting: false,
            error: None,
        });
    }

    pub(crate) fn open_remove_modal(&mut self, ctx: &StackContext) {
        let Some(active) = &ctx.active else {
            return;
        };
        self.close_dropdown();
        let (location, files, run_down) = match &active.kind {
            StackKindInfo::Local { workdir, files } => (
                workdir.display().to_string(),
                files.iter().map(|p| p.display().to_string()).collect(),
                ctx.connected,
            ),
            StackKindInfo::Remote { .. } => (
                ctx.remote_host_label
                    .clone()
                    .unwrap_or_else(|| "Remote host".into()),
                Vec::new(),
                true,
            ),
        };
        self.remove_modal = Some(RemoveModalState {
            project_name: active.project_name.clone(),
            kind: active.kind.clone(),
            location,
            files,
            run_down,
            typed_confirm: String::new(),
            submitting: false,
            error: None,
        });
    }

    pub(crate) fn update(&mut self, msg: Message, ctx: &StackContext) -> Outcome {
        match msg {
            Message::Noop => Outcome::None,
            Message::SetLeftAnchor(rect) => {
                self.left_anchor = Some(rect);
                Outcome::None
            }
            Message::ToggleDropdown => {
                if self.dropdown == Some(DropdownMode::StacksLeft) {
                    self.close_dropdown();
                } else {
                    self.refresh_recent();
                    self.dropdown = Some(DropdownMode::StacksLeft);
                    self.pending_action = None;
                    self.dropdown_error = None;
                }
                Outcome::None
            }
            Message::ToggleRunMenu => {
                if self.dropdown == Some(DropdownMode::RunActionsRight) {
                    self.close_dropdown();
                } else {
                    self.dropdown = Some(DropdownMode::RunActionsRight);
                    self.pending_action = None;
                    self.dropdown_error = None;
                }
                Outcome::None
            }
            Message::CloseDropdown => {
                self.close_dropdown();
                Outcome::None
            }
            Message::PickDockerfile => {
                self.close_dropdown();
                Outcome::PickDockerfile
            }
            Message::CloseDockerfile => {
                let Some((name, dirty)) = &ctx.dockerfile else {
                    return Outcome::None;
                };
                if *dirty {
                    self.pending_action = Some(PendingAction::CloseDockerfile(name.clone()));
                    self.dropdown = Some(DropdownMode::StacksLeft);
                    Outcome::None
                } else {
                    self.close_dropdown();
                    Outcome::CloseDockerfile(name.clone())
                }
            }
            Message::PickComposeFile => {
                if ctx.dirty {
                    self.pending_action = Some(PendingAction::PickComposeFile);
                    self.dropdown = Some(DropdownMode::StacksLeft);
                    Outcome::None
                } else {
                    self.close_dropdown();
                    Outcome::PickComposeFile
                }
            }
            Message::PickStackFolder => {
                if ctx.dirty {
                    self.pending_action = Some(PendingAction::PickStackFolder);
                    self.dropdown = Some(DropdownMode::StacksLeft);
                    Outcome::None
                } else {
                    self.close_dropdown();
                    Outcome::PickStackFolder
                }
            }
            Message::OpenRecent(path) => {
                if ctx.dirty {
                    self.pending_action = Some(PendingAction::OpenRecent(path));
                    self.dropdown = Some(DropdownMode::StacksLeft);
                    Outcome::None
                } else {
                    match self.open_path(path) {
                        Ok(opened) => Outcome::OpenedLocal {
                            opened,
                            start_after_create: false,
                        },
                        Err(err) => {
                            self.dropdown_error = Some(err);
                            Outcome::None
                        }
                    }
                }
            }
            Message::ForgetRecent(path) => {
                self.host.forget_recent_stack(path);
                self.refresh_recent();
                Outcome::None
            }
            Message::CloseLocalStack => {
                if ctx.dirty {
                    self.pending_action = Some(PendingAction::CloseLocalStack);
                    self.dropdown = Some(DropdownMode::RunActionsRight);
                    Outcome::None
                } else {
                    self.host.close_local_stack();
                    self.close_dropdown();
                    Outcome::ClosedLocal
                }
            }
            Message::ReloadRemote => {
                self.close_dropdown();
                Outcome::ReloadRemote
            }
            Message::ComposeAction(msg) => {
                self.close_dropdown();
                Outcome::ComposeAction(msg)
            }
            Message::OpenOrCreateSibling(kind) => {
                self.close_dropdown();
                Outcome::OpenOrCreateSibling(kind)
            }
            Message::OpenNewWizard => {
                if ctx.dirty {
                    self.pending_action = Some(PendingAction::OpenNewWizard);
                    self.dropdown = Some(DropdownMode::StacksLeft);
                    Outcome::None
                } else {
                    self.open_wizard(ctx);
                    Outcome::None
                }
            }
            Message::ConfirmDiscardAction => {
                let Some(action) = self.pending_action.take() else {
                    return Outcome::None;
                };
                match action {
                    PendingAction::CloseDockerfile(name) => {
                        self.close_dropdown();
                        Outcome::CloseDockerfile(name)
                    }
                    PendingAction::PickComposeFile => {
                        self.close_dropdown();
                        Outcome::PickComposeFile
                    }
                    PendingAction::PickStackFolder => {
                        self.close_dropdown();
                        Outcome::PickStackFolder
                    }
                    PendingAction::OpenRecent(path) => match self.open_path(path) {
                        Ok(opened) => Outcome::OpenedLocal {
                            opened,
                            start_after_create: false,
                        },
                        Err(err) => {
                            self.dropdown_error = Some(err);
                            Outcome::None
                        }
                    },
                    PendingAction::OpenNewWizard => {
                        self.open_wizard(ctx);
                        Outcome::None
                    }
                    PendingAction::CloseLocalStack => {
                        self.host.close_local_stack();
                        self.close_dropdown();
                        Outcome::ClosedLocal
                    }
                }
            }
            Message::CancelPendingAction => {
                self.pending_action = None;
                Outcome::None
            }
            Message::CloseNewWizard => {
                if self.wizard.as_ref().is_some_and(|w| !w.submitting) {
                    self.wizard = None;
                }
                Outcome::None
            }
            Message::WizardSetTarget(remote) => {
                if let Some(w) = &mut self.wizard
                    && !w.submitting
                {
                    if remote && !ctx.remote_ssh_available {
                        return Outcome::None;
                    }
                    w.remote = remote;
                    w.error = None;
                    if !w.dir_manually_edited {
                        let slug = non_empty_slug(&w.project_name);
                        w.directory = if remote {
                            default_remote_stack_dir(&ctx.default_remote_root, slug)
                        } else {
                            default_local_stack_dir(slug)
                        };
                    }
                }
                Outcome::None
            }
            Message::WizardEditProject(name) => {
                if let Some(w) = &mut self.wizard
                    && !w.submitting
                {
                    w.project_name = name;
                    w.error = None;
                    if !w.dir_manually_edited {
                        let slug = non_empty_slug(&w.project_name);
                        w.directory = if w.remote {
                            default_remote_stack_dir(&ctx.default_remote_root, slug)
                        } else {
                            default_local_stack_dir(slug)
                        };
                    }
                }
                Outcome::None
            }
            Message::WizardSelectComposeFilename(name) => {
                if let Some(w) = &mut self.wizard
                    && !w.submitting
                {
                    w.compose_filename = name;
                    w.error = None;
                }
                Outcome::None
            }
            Message::WizardEditDirectory(dir) => {
                if let Some(w) = &mut self.wizard
                    && !w.submitting
                {
                    w.directory = dir;
                    w.dir_manually_edited = true;
                    w.error = None;
                }
                Outcome::None
            }
            Message::WizardBrowseFolder => {
                if self
                    .wizard
                    .as_ref()
                    .is_some_and(|w| !w.submitting && !w.remote)
                {
                    Outcome::PickWizardFolder
                } else {
                    Outcome::None
                }
            }
            Message::WizardSelectTemplate(idx) => {
                if let Some(w) = &mut self.wizard
                    && !w.submitting
                    && let Some(tpl) = stack_templates().get(idx)
                {
                    w.template_index = idx;
                    w.compose_content = text_editor::Content::with_text(tpl.compose_yaml);
                    w.rehighlight_compose();
                    if let Some(env) = tpl.env_template {
                        w.include_env = true;
                        w.env_content = text_editor::Content::with_text(env);
                    } else {
                        w.include_env = false;
                        w.env_content = text_editor::Content::with_text("");
                        w.active_tab = WizardTab::Compose;
                    }
                    w.error = None;
                }
                Outcome::None
            }
            Message::WizardImportYaml => {
                if self.wizard.as_ref().is_some_and(|w| !w.submitting) {
                    Outcome::PickWizardImportYaml
                } else {
                    Outcome::None
                }
            }
            Message::WizardSwitchTab(tab) => {
                if let Some(w) = &mut self.wizard {
                    if tab == WizardTab::Env && !w.include_env {
                        return Outcome::None;
                    }
                    w.active_tab = tab;
                }
                Outcome::None
            }
            Message::WizardEditCompose(action) => {
                if let Some(w) = &mut self.wizard
                    && !w.submitting
                {
                    let is_edit = action.is_edit();
                    w.compose_content.perform(action);
                    if is_edit {
                        w.rehighlight_compose();
                    }
                    w.error = None;
                }
                Outcome::None
            }
            Message::WizardToggleEnv(checked) => {
                if let Some(w) = &mut self.wizard
                    && !w.submitting
                {
                    w.include_env = checked;
                    if checked {
                        if w.env_content.text().trim().is_empty() {
                            w.env_content = text_editor::Content::with_text(
                                SiblingKind::Env.default_content().as_str(),
                            );
                        }
                    } else if w.active_tab == WizardTab::Env {
                        w.active_tab = WizardTab::Compose;
                    }
                }
                Outcome::None
            }
            Message::WizardEditEnv(action) => {
                if let Some(w) = &mut self.wizard
                    && !w.submitting
                {
                    w.env_content.perform(action);
                    w.error = None;
                }
                Outcome::None
            }
            Message::WizardToggleStart(checked) => {
                if let Some(w) = &mut self.wizard
                    && !w.submitting
                {
                    w.start_after_create = checked;
                }
                Outcome::None
            }
            Message::WizardSubmit => self.submit_wizard(ctx),
            Message::OpenRemoveModal => {
                self.open_remove_modal(ctx);
                Outcome::None
            }
            Message::CloseRemoveModal => {
                if self.remove_modal.as_ref().is_some_and(|r| !r.submitting) {
                    self.remove_modal = None;
                }
                Outcome::None
            }
            Message::RemoveToggleRunDown(checked) => {
                if let Some(r) = &mut self.remove_modal
                    && !r.submitting
                    && matches!(r.kind, StackKindInfo::Local { .. })
                {
                    r.run_down = checked;
                }
                Outcome::None
            }
            Message::RemoveTypeConfirm(val) => {
                if let Some(r) = &mut self.remove_modal
                    && !r.submitting
                {
                    r.typed_confirm = val;
                    r.error = None;
                }
                Outcome::None
            }
            Message::RemoveSubmit => self.submit_remove(ctx),
        }
    }

    fn submit_wizard(&mut self, ctx: &StackContext) -> Outcome {
        let Some(w) = &mut self.wizard else {
            return Outcome::None;
        };
        if w.submitting {
            return Outcome::None;
        }
        let project = w.project_name.trim().to_owned();
        if let Err(err) = validate_stack_project_name(&project) {
            w.error = Some(err);
            return Outcome::None;
        }
        let compose_yaml = w.compose_content.text();
        if compose_yaml.trim().is_empty() {
            w.error = Some("Compose YAML cannot be empty".into());
            return Outcome::None;
        }
        let dir_str = w.directory.trim().to_owned();
        if dir_str.is_empty() {
            w.error = Some("Target directory cannot be empty".into());
            return Outcome::None;
        }
        let env_content = w.include_env.then(|| w.env_content.text());
        let start = w.start_after_create && ctx.connected && !ctx.read_only;

        if w.remote {
            if !ctx.remote_ssh_available {
                w.error =
                    Some("Connect to a writable SSH Docker host to create remote stacks".into());
                return Outcome::None;
            }
            w.submitting = true;
            w.error = None;
            return Outcome::CreateRemote(RemoteStackSpec {
                project,
                workdir: dir_str,
                compose_file: w.compose_filename.clone(),
                compose_content: compose_yaml,
                env_content,
                start_after_create: start,
            });
        }

        let req = CreateLocalStackRequest {
            project_name: project,
            directory: PathBuf::from(dir_str),
            compose_filename: w.compose_filename.clone(),
            compose_content: compose_yaml,
            env_content,
        };
        match self.host.create_local_stack(req) {
            Ok(opened) => {
                self.refresh_recent();
                self.wizard = None;
                Outcome::OpenedLocal {
                    opened,
                    start_after_create: start,
                }
            }
            Err(err) => {
                if let Some(w) = &mut self.wizard {
                    w.error = Some(err);
                }
                Outcome::None
            }
        }
    }

    fn submit_remove(&mut self, ctx: &StackContext) -> Outcome {
        let Some(r) = &mut self.remove_modal else {
            return Outcome::None;
        };
        if r.submitting || r.typed_confirm != r.project_name {
            return Outcome::None;
        }
        if ctx.dirty {
            r.error = Some("Save or discard edits before removing this stack".into());
            return Outcome::None;
        }
        if ctx.read_only {
            r.error = Some("Connection is read-only".into());
            return Outcome::None;
        }
        r.submitting = true;
        r.error = None;
        match &r.kind {
            StackKindInfo::Local { workdir, files } => Outcome::RemoveLocal {
                run_down: r.run_down && ctx.connected,
                workdir: workdir.clone(),
                files: files.clone(),
            },
            StackKindInfo::Remote { id } => Outcome::RemoveRemote(id.clone()),
        }
    }

    pub(crate) fn toolbar_button(&self) -> Element<'_, Message> {
        let open = self.dropdown == Some(DropdownMode::StacksLeft);
        tooltip(
            click_anchor(
                button(container(icons::plus(T.text.secondary)).center(26.0))
                    .padding(0)
                    .style(ghost_button_style(open))
                    .on_press(Message::ToggleDropdown),
                Message::SetLeftAnchor,
            ),
            tooltip_box("New or Open Compose Stack or Dockerfile…"),
            tooltip::Position::Bottom,
        )
        .into()
    }

    pub(crate) fn dropdown_view(&self, viewport: Size, ctx: &StackContext) -> Element<'_, Message> {
        let mode = self.dropdown.unwrap_or(DropdownMode::StacksLeft);
        let mod_key = if cfg!(target_os = "macos") {
            "⌘"
        } else {
            "Ctrl+"
        };
        let mut items = column![].spacing(U * 0.5).padding([U, U]);

        match mode {
            DropdownMode::StacksLeft => {
                items = items
                    .push(menu_action_row(
                        Some(icons::plus(T.text.secondary)),
                        "New Compose Stack…",
                        Some(format!("{mod_key}N")),
                        true,
                        false,
                        Message::OpenNewWizard,
                    ))
                    .push(menu_action_row(
                        Some(icons::file_import(T.text.secondary)),
                        "Open Compose File…",
                        Some(format!("{mod_key}O")),
                        true,
                        false,
                        Message::PickComposeFile,
                    ))
                    .push(menu_action_row(
                        Some(icons::folder_open(T.text.secondary)),
                        "Open Stack Folder…",
                        None,
                        true,
                        false,
                        Message::PickStackFolder,
                    ));

                items = items.push(menu_action_row(
                    Some(icons::file_import(T.text.secondary)),
                    "Open Dockerfile…",
                    None,
                    true,
                    false,
                    Message::PickDockerfile,
                ));
                if ctx.dockerfile.is_some() {
                    items = items.push(menu_action_row(
                        None,
                        "Close Dockerfile",
                        None,
                        true,
                        false,
                        Message::CloseDockerfile,
                    ));
                }

                if !self.recent.is_empty() {
                    items = items
                        .push(container(h_divider()).padding([U * 0.5, 0.0]))
                        .push(section_header("RECENT STACKS"));
                    for entry in self.recent.iter().take(8) {
                        let path = entry.compose_file.clone();
                        let forget = entry.compose_file.clone();
                        let dir_text = shorten_path(&entry.workdir.display().to_string(), 34);
                        let open_btn = button(
                            column![
                                text(&entry.name)
                                    .size(T.fonts.log_size)
                                    .font(font_ui_medium())
                                    .color(color(T.text.primary)),
                                text(dir_text).size(11.0).color(color(T.text.muted)),
                            ]
                            .spacing(U * 0.25),
                        )
                        .width(Fill)
                        .padding([U, U * 1.5])
                        .style(|_, status| button::Style {
                            background: Some(
                                color(if status == button::Status::Hovered {
                                    T.bg.hover
                                } else {
                                    T.bg.panel
                                })
                                .into(),
                            ),
                            border: iced::border::rounded(U),
                            ..Default::default()
                        })
                        .on_press(Message::OpenRecent(path));

                        let del_btn = button(text("×").size(T.fonts.log_size))
                            .padding([U * 0.5, U * 1.25])
                            .style(ghost_button_style(false))
                            .on_press(Message::ForgetRecent(forget));

                        items = items.push(
                            row![open_btn, del_btn]
                                .spacing(U * 0.5)
                                .align_y(Alignment::Center),
                        );
                    }
                }
            }
            DropdownMode::RunActionsRight => {
                if let Some(active) = &ctx.active {
                    let can_act = ctx.actions_enabled && !ctx.compose_busy;
                    items = items.push(section_header(&format!("STACK · {}", active.project_name)));
                    if let Some(svc) = &ctx.selected_service {
                        items = items.push(menu_action_row(
                            None,
                            &format!("Recreate {svc}"),
                            None,
                            can_act,
                            false,
                            Message::ComposeAction(compose::Message::Recreate(svc.clone())),
                        ));
                    }
                    items = items
                        .push(menu_action_row(
                            None,
                            "Pull Images",
                            None,
                            can_act,
                            false,
                            Message::ComposeAction(compose::Message::Pull),
                        ))
                        .push(menu_action_row(
                            None,
                            "Start Containers",
                            None,
                            can_act,
                            false,
                            Message::ComposeAction(compose::Message::Start),
                        ))
                        .push(menu_action_row(
                            None,
                            "Stop Containers",
                            None,
                            can_act,
                            false,
                            Message::ComposeAction(compose::Message::Stop),
                        ));
                    if matches!(active.kind, StackKindInfo::Remote { .. }) {
                        items = items.push(menu_action_row(
                            None,
                            "Reload Remote YAML",
                            None,
                            ctx.can_reload_remote,
                            false,
                            Message::ReloadRemote,
                        ));
                    }
                    items = items
                        .push(container(h_divider()).padding([U * 0.5, 0.0]))
                        .push(menu_action_row(
                            None,
                            if active.has_env {
                                "Open .env File"
                            } else {
                                "Create .env File"
                            },
                            None,
                            !ctx.read_only && (active.has_env || !ctx.compose_busy),
                            false,
                            Message::OpenOrCreateSibling(SiblingKind::Env),
                        ))
                        .push(menu_action_row(
                            None,
                            if active.has_override {
                                "Open compose.override.yaml"
                            } else {
                                "Create compose.override.yaml"
                            },
                            None,
                            !ctx.read_only && (active.has_override || !ctx.compose_busy),
                            false,
                            Message::OpenOrCreateSibling(SiblingKind::OverrideYaml),
                        ));
                    if matches!(active.kind, StackKindInfo::Local { .. }) {
                        items = items.push(menu_action_row(
                            None,
                            "Close Local Stack",
                            None,
                            !ctx.compose_busy,
                            false,
                            Message::CloseLocalStack,
                        ));
                    }
                    let can_remove = !ctx.dirty
                        && !ctx.read_only
                        && !ctx.compose_busy
                        && (matches!(active.kind, StackKindInfo::Local { .. }) || ctx.connected);
                    items = items
                        .push(container(h_divider()).padding([U * 0.5, 0.0]))
                        .push(menu_action_row(
                            None,
                            "Remove Stack…",
                            None,
                            can_remove,
                            true,
                            Message::OpenRemoveModal,
                        ));
                } else {
                    items = items.push(section_header("No active Compose stack"));
                }
            }
        }

        let pending_box = self.pending_action.as_ref().map(|pending| {
            container(
                column![
                    text(pending.label())
                        .size(T.fonts.log_size)
                        .font(font_ui_semibold())
                        .color(color(T.text.warn_card_title)),
                    text("Unsaved edits will be discarded.")
                        .size(11.0)
                        .color(color(T.text.warn_card_text)),
                    row![
                        button(text("Discard & Continue").size(T.fonts.log_size))
                            .padding([U, U * 2.0])
                            .style(danger_button_style)
                            .on_press(Message::ConfirmDiscardAction),
                        button(text("Cancel").size(T.fonts.log_size))
                            .padding([U, U * 2.0])
                            .style(secondary_button_style)
                            .on_press(Message::CancelPendingAction),
                    ]
                    .spacing(U * 1.5),
                ]
                .spacing(U * 1.5),
            )
            .padding(U * 2.0)
            .width(Fill)
            .style(|_| container::Style {
                background: Some(color(T.bg.warn).into()),
                ..Default::default()
            })
        });

        let error_box = self.dropdown_error.as_ref().map(|err| {
            container(text(err).size(T.fonts.log_size).color(color(T.text.error)))
                .padding([U * 1.5, U * 2.0])
                .width(Fill)
                .style(|_| container::Style {
                    background: Some(color(T.bg.error).into()),
                    ..Default::default()
                })
        });

        let card_w = match mode {
            DropdownMode::StacksLeft if self.recent.is_empty() => 248.0,
            DropdownMode::StacksLeft => 296.0,
            DropdownMode::RunActionsRight => 268.0,
        };
        let card = mouse_area(
            container(column![
                scrollable(items).height(Length::Shrink).width(Fill),
                pending_box,
                error_box,
            ])
            .width(card_w)
            .max_height(460.0)
            .clip(true)
            .style(|_| container::Style {
                background: Some(color(T.bg.panel).into()),
                border: iced::Border {
                    color: color(T.border.button),
                    width: 1.0,
                    radius: (U * 1.5).into(),
                },
                shadow: iced::Shadow {
                    color: iced::Color::from_rgba(0., 0., 0., 0.5),
                    offset: iced::Vector::new(0., 8.),
                    blur_radius: 24.,
                },
                ..Default::default()
            }),
        )
        .on_press(Message::Noop)
        .on_right_press(Message::Noop)
        .on_middle_press(Message::Noop)
        .on_scroll(|_| Message::Noop);

        let anchored = match mode {
            DropdownMode::StacksLeft => {
                let top = self
                    .left_anchor
                    .map(|r| r.y + r.height + U)
                    .unwrap_or(T.sizes.toolbar + U * 0.5);
                let left = self
                    .left_anchor
                    .map(|r| r.x)
                    .unwrap_or(U * 34.0)
                    .clamp(8.0, (viewport.width - card_w - 8.0).max(8.0));
                container(card)
                    .padding(Padding::new(0.).top(top).left(left))
                    .width(Fill)
                    .height(Fill)
            }
            DropdownMode::RunActionsRight => {
                if let Some(r) = self.run_anchor {
                    let top = r.y + r.height + U;
                    let left = (r.x + r.width - card_w)
                        .clamp(8.0, (viewport.width - card_w - 8.0).max(8.0));
                    container(card)
                        .padding(Padding::new(0.).top(top).left(left))
                        .width(Fill)
                        .height(Fill)
                } else {
                    container(card)
                        .align_right(Fill)
                        .padding(
                            Padding::new(0.)
                                .top(T.sizes.toolbar + U * 0.5)
                                .right(U * 10.0),
                        )
                        .height(Fill)
                }
            }
        };

        let backdrop = mouse_area(anchored)
            .on_press(Message::CloseDropdown)
            .on_right_press(Message::CloseDropdown)
            .on_middle_press(Message::Noop)
            .on_scroll(|_| Message::Noop)
            .interaction(mouse::Interaction::Idle);

        pointer_shield(backdrop)
    }

    pub(crate) fn modal_view(
        &self,
        viewport: Size,
        ctx: &StackContext,
    ) -> Option<Element<'_, Message>> {
        if let Some(w) = &self.wizard {
            return Some(self.wizard_modal_view(viewport, ctx, w));
        }
        if let Some(r) = &self.remove_modal {
            return Some(self.remove_modal_view(viewport, ctx, r));
        }
        None
    }

    fn wizard_modal_view<'a>(
        &'a self,
        viewport: Size,
        ctx: &StackContext,
        w: &'a WizardState,
    ) -> Element<'a, Message> {
        let card_w = (viewport.width - 48.0).clamp(660.0, 880.0);
        let card_h = (viewport.height - 64.0).clamp(500.0, 620.0);

        let header = container(
            row![
                text("New Compose Stack")
                    .size(T.fonts.ui_size + 1.0)
                    .font(font_ui_semibold())
                    .color(color(T.text.primary)),
                Space::new().width(Fill),
                button(text("×").size(T.fonts.ui_size + 1.0))
                    .padding([U * 0.5, U * 1.5])
                    .style(ghost_button_style(false))
                    .on_press_maybe((!w.submitting).then_some(Message::CloseNewWizard)),
            ]
            .align_y(Alignment::Center),
        )
        .padding([U * 2.0, U * 3.0])
        .width(Fill);

        // Left template sidebar (216 px) matching JetBrains New Project dialog.
        let mut tpl_list = column![
            container(
                text("TEMPLATES")
                    .size(10.5)
                    .font(font_ui_semibold())
                    .color(color(T.text.muted)),
            )
            .padding([U * 1.5, U * 2.0]),
        ]
        .spacing(U * 0.5)
        .padding([U, U * 1.5]);

        for (idx, tpl) in stack_templates().iter().enumerate() {
            let active = w.template_index == idx;
            let row_btn = button(
                row![
                    container(Space::new())
                        .width(2.0)
                        .height(26.0)
                        .style(move |_| container::Style {
                            background: active.then(|| color(T.border.accent).into()),
                            ..Default::default()
                        }),
                    container(icons::template_icon(
                        tpl.id,
                        if active {
                            T.text.on_accent
                        } else {
                            T.text.secondary
                        },
                    ))
                    .padding([U * 0.5, 0.0]),
                    column![
                        text(tpl.name)
                            .size(T.fonts.log_size)
                            .font(if active {
                                font_ui_semibold()
                            } else {
                                font_ui_medium()
                            })
                            .color(color(if active {
                                T.text.on_accent
                            } else {
                                T.text.primary
                            })),
                        text(tpl.description)
                            .size(10.5)
                            .color(color(if active {
                                T.text.secondary
                            } else {
                                T.text.muted
                            }))
                            .wrapping(text::Wrapping::Word),
                    ]
                    .spacing(1.0)
                    .width(Fill),
                ]
                .spacing(U * 1.5)
                .align_y(Alignment::Center),
            )
            .width(Fill)
            .padding([U * 1.25, U * 1.5])
            .style(move |_, status| button::Style {
                background: Some(
                    color(if active {
                        T.bg.selection
                    } else if status == button::Status::Hovered {
                        T.bg.hover
                    } else {
                        T.bg.editor
                    })
                    .into(),
                ),
                border: iced::border::rounded(U),
                ..Default::default()
            })
            .on_press_maybe((!w.submitting).then_some(Message::WizardSelectTemplate(idx)));
            tpl_list = tpl_list.push(row_btn);
        }

        let import_btn = container(
            button(
                row![
                    icons::file_import(T.text.secondary),
                    text("Import YAML…")
                        .size(T.fonts.log_size)
                        .font(font_ui_medium())
                        .color(color(T.text.primary)),
                ]
                .spacing(U * 1.5)
                .align_y(Alignment::Center),
            )
            .width(Fill)
            .padding([U * 1.5, U * 2.0])
            .style(secondary_button_style)
            .on_press_maybe((!w.submitting).then_some(Message::WizardImportYaml)),
        )
        .padding([U * 1.5, U * 2.0])
        .width(Fill);

        let left_sidebar = container(
            column![
                scrollable(tpl_list).height(Fill).width(Fill),
                h_divider(),
                import_btn,
            ]
            .height(Fill),
        )
        .width(236.0)
        .height(Fill)
        .style(|_| container::Style {
            background: Some(color(T.bg.editor).into()),
            ..Default::default()
        });

        let sidebar_rule = container(Space::new())
            .width(1.0)
            .height(Fill)
            .style(|_| container::Style::default().background(color(T.border.divider)));

        // Right pane: aligned settings rows + tabbed syntax-highlighted editor filling remaining height.
        let remote_seg_label = if let Some(label) = &ctx.remote_host_label {
            format!("Remote ({label})")
        } else {
            "Remote SSH".to_owned()
        };
        let segmented = container(
            row![
                segmented_choice(
                    "Local",
                    !w.remote,
                    !w.submitting,
                    Message::WizardSetTarget(false),
                ),
                segmented_choice(
                    &remote_seg_label,
                    w.remote,
                    !w.submitting && ctx.remote_ssh_available,
                    Message::WizardSetTarget(true),
                ),
            ]
            .spacing(2.0)
            .align_y(Alignment::Center),
        )
        .padding(2.0)
        .style(|_| container::Style {
            background: Some(color(T.bg.editor).into()),
            border: iced::Border {
                color: color(T.border.button),
                width: 1.0,
                radius: (U * 1.5).into(),
            },
            ..Default::default()
        });

        let transport_tag = w.remote.then(|| {
            let label = if ctx.has_dockhand && w.directory.starts_with("/app/data/stacks") {
                "via Dockhand"
            } else {
                "via SSH"
            };
            container(
                text(label)
                    .size(10.5)
                    .font(font_ui_medium())
                    .color(color(T.text.link_on_panel)),
            )
            .padding([U * 0.5, U * 1.5])
            .style(|_| container::Style {
                background: Some(color(T.bg.editor).into()),
                border: iced::Border {
                    color: color(T.border.divider),
                    width: 1.0,
                    radius: U.into(),
                },
                ..Default::default()
            })
        });

        let dest_row = form_row(
            "Destination",
            row![segmented, transport_tag]
                .spacing(U * 1.5)
                .align_y(Alignment::Center)
                .into(),
        );

        let combo = pick_list(
            COMPOSE_FILENAMES,
            Some(w.compose_filename.as_str()),
            |selected: &str| Message::WizardSelectComposeFilename(selected.to_owned()),
        )
        .width(176.0)
        .padding([U * 1.25, U * 2.0])
        .font(font_code())
        .text_size(T.fonts.log_size)
        .handle(pick_list::Handle::Arrow {
            size: Some(11.0.into()),
        })
        .style(crate::pick_list_style)
        .menu_style(crate::pick_list_menu_style);

        let name_row = form_row(
            "Name",
            row![
                text_input("my-stack", &w.project_name)
                    .on_input(Message::WizardEditProject)
                    .style(crate::filter_style)
                    .size(T.fonts.log_size)
                    .padding([U * 1.25, U * 2.0])
                    .width(Fill),
                text("File")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
                combo,
            ]
            .spacing(U * 1.5)
            .align_y(Alignment::Center)
            .into(),
        );

        let dir_input_row = row![
            text_input("/path/to/stack", &w.directory)
                .on_input(Message::WizardEditDirectory)
                .style(crate::filter_style)
                .size(T.fonts.log_size)
                .padding([U * 1.25, U * 2.0])
                .width(Fill),
            (!w.remote).then(|| {
                button(text("Browse…").size(T.fonts.log_size))
                    .padding([U * 1.25, U * 2.5])
                    .style(secondary_button_style)
                    .on_press_maybe((!w.submitting).then_some(Message::WizardBrowseFolder))
            }),
        ]
        .spacing(U * 1.5)
        .align_y(Alignment::Center);

        let name_err = validate_stack_project_name(w.project_name.trim()).err();
        let preview_line: Element<'_, Message> = if let Some(err) = name_err {
            text(err).size(11.0).color(color(T.text.error)).into()
        } else {
            let dir_clean = w.directory.trim().trim_end_matches('/');
            let env_suffix = if w.include_env { " + .env" } else { "" };
            text(format!(
                "Will create {dir_clean}/{}{env_suffix}",
                w.compose_filename
            ))
            .size(11.0)
            .color(color(T.text.muted))
            .wrapping(text::Wrapping::None)
            .into()
        };

        let location_row = form_row(
            "Location",
            column![dir_input_row, preview_line]
                .spacing(U * 0.75)
                .into(),
        );

        // Tabbed live YAML + .env preview/editor box that expands cleanly (`height: Fill`).
        let compose_active = w.active_tab == WizardTab::Compose || !w.include_env;
        let mut editor_tabs = row![mini_tab(
            &w.compose_filename,
            T.syntax.key,
            compose_active,
            Message::WizardSwitchTab(WizardTab::Compose),
        )]
        .align_y(Alignment::Center);
        if w.include_env {
            editor_tabs = editor_tabs.push(mini_tab(
                ".env",
                T.syntax.number,
                !compose_active,
                Message::WizardSwitchTab(WizardTab::Env),
            ));
        }
        let editor_tab_bar =
            container(editor_tabs)
                .width(Fill)
                .height(28.0)
                .style(|_| container::Style {
                    background: Some(color(T.bg.panel).into()),
                    ..Default::default()
                });

        let code_body: Element<'_, Message> = if compose_active {
            let line_count = w.compose_content.line_count().max(1);
            let gutter = line_gutter(line_count);
            let input = text_editor(&w.compose_content)
                .height(Length::Shrink)
                .wrapping(text::Wrapping::None)
                .padding([U * 1.5, U * 2.0])
                .font(font_code())
                .size(T.fonts.code_size)
                .line_height(iced::widget::text::LineHeight::Absolute(
                    T.sizes.log_row.into(),
                ))
                .highlight_with::<editor::Lines>(w.compose_spans.clone(), editor::format_token)
                .style(|_, _| text_editor::Style {
                    background: color(T.bg.editor).into(),
                    border: Default::default(),
                    placeholder: color(T.text.muted),
                    value: color(T.text.editor),
                    selection: color(T.bg.selection),
                })
                .on_action(Message::WizardEditCompose);
            scrollable(row![gutter, input].align_y(Alignment::Start))
                .height(Fill)
                .width(Fill)
                .into()
        } else {
            let line_count = w.env_content.line_count().max(1);
            let gutter = line_gutter(line_count);
            let input = text_editor(&w.env_content)
                .height(Length::Shrink)
                .wrapping(text::Wrapping::None)
                .padding([U * 1.5, U * 2.0])
                .font(font_code())
                .size(T.fonts.code_size)
                .line_height(iced::widget::text::LineHeight::Absolute(
                    T.sizes.log_row.into(),
                ))
                .style(|_, _| text_editor::Style {
                    background: color(T.bg.editor).into(),
                    border: Default::default(),
                    placeholder: color(T.text.muted),
                    value: color(T.text.editor),
                    selection: color(T.bg.selection),
                })
                .on_action(Message::WizardEditEnv);
            scrollable(row![gutter, input].align_y(Alignment::Start))
                .height(Fill)
                .width(Fill)
                .into()
        };

        let editor_box = container(
            column![editor_tab_bar, h_divider(), code_body]
                .height(Fill)
                .width(Fill),
        )
        .height(Fill)
        .width(Fill)
        .clip(true)
        .style(|_| container::Style {
            background: Some(color(T.bg.editor).into()),
            border: iced::Border {
                color: color(T.border.button),
                width: 1.0,
                radius: (U * 1.25).into(),
            },
            ..Default::default()
        });

        let can_start = ctx.connected && !ctx.read_only && (!w.remote || ctx.remote_ssh_available);
        let options_row = row![
            checkbox(w.include_env)
                .label("Include .env file")
                .on_toggle(Message::WizardToggleEnv)
                .style(checkbox_style)
                .size(14.0)
                .text_size(T.fonts.log_size),
            Space::new().width(U * 3.0),
            checkbox(w.start_after_create && can_start)
                .label("Start after creation")
                .on_toggle_maybe(can_start.then_some(Message::WizardToggleStart))
                .style(checkbox_style)
                .size(14.0)
                .text_size(T.fonts.log_size),
            Space::new().width(U * 1.5),
            container(
                text("docker compose up -d")
                    .size(10.5)
                    .font(font_code())
                    .color(color(T.text.muted)),
            )
            .padding([U * 0.5, U * 1.5])
            .style(|_| container::Style {
                background: Some(color(T.bg.editor).into()),
                border: iced::Border {
                    color: color(T.border.divider),
                    width: 1.0,
                    radius: U.into(),
                },
                ..Default::default()
            }),
        ]
        .align_y(Alignment::Center);

        let prod_warn = (w.remote && w.start_after_create && ctx.production).then(|| {
            container(
                text("Production host: creating & starting will immediately deploy containers.")
                    .size(T.fonts.log_size)
                    .color(color(T.text.error)),
            )
            .padding([U * 1.25, U * 2.0])
            .width(Fill)
            .style(|_| container::Style {
                background: Some(color(T.bg.error).into()),
                border: iced::Border {
                    color: color(T.border.error_hint),
                    width: 1.0,
                    radius: U.into(),
                },
                ..Default::default()
            })
        });

        let err_banner = w.error.as_ref().map(|err| {
            container(
                text(err)
                    .size(T.fonts.log_size)
                    .color(color(T.text.error))
                    .wrapping(text::Wrapping::WordOrGlyph),
            )
            .padding([U * 1.25, U * 2.0])
            .width(Fill)
            .style(|_| container::Style {
                background: Some(color(T.bg.error).into()),
                border: iced::Border {
                    color: color(T.border.error_hint),
                    width: 1.0,
                    radius: U.into(),
                },
                ..Default::default()
            })
        });

        let right_pane = container(
            column![
                dest_row,
                name_row,
                location_row,
                editor_box,
                options_row,
                prod_warn,
                err_banner,
            ]
            .spacing(U * 2.0)
            .height(Fill)
            .width(Fill),
        )
        .padding([U * 2.5, U * 3.0])
        .height(Fill)
        .width(Fill);

        let body: Element<'_, Message> = row![left_sidebar, sidebar_rule, right_pane]
            .height(Fill)
            .width(Fill)
            .into();

        let can_submit = !w.submitting
            && validate_stack_project_name(w.project_name.trim()).is_ok()
            && !w.directory.trim().is_empty()
            && !w.compose_content.text().trim().is_empty();
        let submit_label = if w.submitting {
            "Creating…"
        } else if w.start_after_create && can_start {
            "Create & Start"
        } else {
            "Create Stack"
        };

        let footer_note = if w.remote {
            let host = ctx.remote_host_label.as_deref().unwrap_or("SSH");
            if ctx.has_dockhand && w.directory.starts_with("/app/data/stacks") {
                format!("{host} · Dockhand stack storage · refuses overwrite")
            } else {
                format!("{host} · SSH atomic create · refuses overwrite")
            }
        } else {
            "Local filesystem · create-if-not-exists".to_owned()
        };

        let footer = container(
            row![
                text(footer_note).size(11.0).color(color(T.text.muted)),
                Space::new().width(Fill),
                button(text("Cancel").size(T.fonts.log_size))
                    .padding([U * 1.5, U * 3.0])
                    .style(secondary_button_style)
                    .on_press_maybe((!w.submitting).then_some(Message::CloseNewWizard)),
                button(
                    text(submit_label)
                        .size(T.fonts.log_size)
                        .font(font_ui_medium()),
                )
                .padding([U * 1.5, U * 3.0])
                .style(primary_button_style)
                .on_press_maybe(can_submit.then_some(Message::WizardSubmit)),
            ]
            .spacing(U * 1.5)
            .align_y(Alignment::Center),
        )
        .padding([U * 2.0, U * 3.0])
        .width(Fill);

        modal_shell(
            card_w,
            Some(card_h),
            header,
            body,
            footer.into(),
            Message::CloseNewWizard,
        )
    }

    fn remove_modal_view<'a>(
        &'a self,
        viewport: Size,
        ctx: &StackContext,
        r: &'a RemoveModalState,
    ) -> Element<'a, Message> {
        let card_w = (viewport.width - 48.0).clamp(460.0, 580.0);

        let header = container(
            row![
                text(format!("Remove Stack · {}", r.project_name))
                    .size(T.fonts.ui_size + 1.0)
                    .font(font_ui_semibold())
                    .color(color(T.text.error)),
                Space::new().width(Fill),
                button(text("×").size(T.fonts.ui_size + 1.0))
                    .padding([U * 0.5, U * 1.5])
                    .style(ghost_button_style(false))
                    .on_press_maybe((!r.submitting).then_some(Message::CloseRemoveModal)),
            ]
            .align_y(Alignment::Center),
        )
        .padding([U * 2.0, U * 3.0])
        .width(Fill);

        let prod_box = ctx.production.then(|| {
            container(
                text("Production host: removing this stack will take down running services and delete its Compose files.")
                    .size(T.fonts.log_size)
                    .color(color(T.text.error)),
            )
            .padding([U * 1.5, U * 2.0])
            .width(Fill)
            .style(|_| container::Style {
                background: Some(color(T.bg.error).into()),
                border: iced::Border {
                    color: color(T.border.error_hint),
                    width: 1.0,
                    radius: U.into(),
                },
                ..Default::default()
            })
        });

        let files_desc: Element<'_, Message> = if r.files.is_empty() {
            text("Runs docker compose down and deletes this stack's Compose and env files. Empty directory is removed only if no unrelated files remain.")
                .size(T.fonts.log_size)
                .color(color(T.text.secondary))
                .wrapping(text::Wrapping::WordOrGlyph)
                .into()
        } else {
            let mut list = column![].spacing(U * 0.5);
            for path in &r.files {
                list = list.push(
                    text(path)
                        .size(11.0)
                        .font(font_code())
                        .color(color(T.text.primary)),
                );
            }
            column![
                text("Files to remove (unrelated files kept; folder removed only if empty):")
                    .size(T.fonts.log_size)
                    .color(color(T.text.secondary)),
                container(scrollable(list).height(Length::Shrink))
                    .max_height(120.0)
                    .padding([U * 1.5, U * 2.0])
                    .width(Fill)
                    .style(|_| container::Style {
                        background: Some(color(T.bg.editor).into()),
                        border: iced::Border {
                            color: color(T.border.divider),
                            width: 1.0,
                            radius: U.into(),
                        },
                        ..Default::default()
                    }),
            ]
            .spacing(U)
            .into()
        };

        let down_toggle = matches!(r.kind, StackKindInfo::Local { .. }).then(|| {
            checkbox(r.run_down && ctx.connected)
                .label("Run docker compose down first")
                .on_toggle_maybe(ctx.connected.then_some(Message::RemoveToggleRunDown))
                .style(checkbox_style)
                .size(14.0)
                .text_size(T.fonts.log_size)
        });

        let err_box = r.error.as_ref().map(|err| {
            container(
                text(err)
                    .size(T.fonts.log_size)
                    .color(color(T.text.error))
                    .wrapping(text::Wrapping::WordOrGlyph),
            )
            .padding([U * 1.5, U * 2.0])
            .width(Fill)
            .style(|_| container::Style {
                background: Some(color(T.bg.error).into()),
                border: iced::Border {
                    color: color(T.border.error_hint),
                    width: 1.0,
                    radius: U.into(),
                },
                ..Default::default()
            })
        });

        let body = container(
            column![
                prod_box,
                form_row(
                    "Location",
                    text(&r.location)
                        .size(T.fonts.log_size)
                        .font(font_code())
                        .color(color(T.text.primary))
                        .into(),
                ),
                files_desc,
                down_toggle,
                column![
                    text(format!("Type \"{}\" to confirm removal", r.project_name))
                        .size(11.0)
                        .font(font_ui_semibold())
                        .color(color(T.text.secondary)),
                    text_input(&r.project_name, &r.typed_confirm)
                        .on_input(Message::RemoveTypeConfirm)
                        .style(crate::filter_style)
                        .size(T.fonts.log_size)
                        .padding([U * 1.25, U * 2.0])
                        .width(Fill),
                ]
                .spacing(U * 0.75),
                err_box,
            ]
            .spacing(U * 2.0),
        )
        .padding([U * 2.5, U * 3.0])
        .width(Fill);

        let can_confirm = !r.submitting && r.typed_confirm == r.project_name && !ctx.read_only;
        let footer = container(
            row![
                Space::new().width(Fill),
                button(text("Cancel").size(T.fonts.log_size))
                    .padding([U * 1.5, U * 3.0])
                    .style(secondary_button_style)
                    .on_press_maybe((!r.submitting).then_some(Message::CloseRemoveModal)),
                button(
                    text(if r.submitting {
                        "Removing…"
                    } else {
                        "Remove Stack"
                    })
                    .size(T.fonts.log_size)
                    .font(font_ui_medium()),
                )
                .padding([U * 1.5, U * 3.0])
                .style(danger_button_style)
                .on_press_maybe(can_confirm.then_some(Message::RemoveSubmit)),
            ]
            .spacing(U * 1.5)
            .align_y(Alignment::Center),
        )
        .padding([U * 2.0, U * 3.0])
        .width(Fill);

        modal_shell(
            card_w,
            None,
            header,
            body.into(),
            footer.into(),
            Message::CloseRemoveModal,
        )
    }
}

fn modal_shell<'a>(
    width: f32,
    height: Option<f32>,
    header: impl Into<Element<'a, Message>>,
    body: Element<'a, Message>,
    footer: Element<'a, Message>,
    on_backdrop: Message,
) -> Element<'a, Message> {
    let mut box_container = container(column![
        header.into(),
        h_divider(),
        body,
        h_divider(),
        footer
    ])
    .width(width)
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
    if let Some(h) = height {
        box_container = box_container.height(h);
    }

    let card = mouse_area(box_container)
        .on_press(Message::Noop)
        .on_right_press(Message::Noop)
        .on_middle_press(Message::Noop)
        .on_scroll(|_| Message::Noop);

    let backdrop = mouse_area(
        container(card)
            .center(Fill)
            .width(Fill)
            .height(Fill)
            .style(|_| container::Style {
                background: Some(iced::Color::from_rgba(0., 0., 0., 0.55).into()),
                ..Default::default()
            }),
    )
    .on_press(on_backdrop.clone())
    .on_right_press(on_backdrop)
    .on_middle_press(Message::Noop)
    .on_scroll(|_| Message::Noop)
    .interaction(mouse::Interaction::Idle);

    pointer_shield(backdrop)
}

fn form_row<'a>(label: &str, control: Element<'a, Message>) -> Element<'a, Message> {
    row![
        container(
            text(label.to_owned())
                .size(T.fonts.log_size)
                .color(color(T.text.secondary)),
        )
        .width(80.0)
        .padding([U * 1.25, 0.0]),
        container(control).width(Fill),
    ]
    .spacing(U * 1.5)
    .align_y(Alignment::Start)
    .into()
}

fn segmented_choice<'a>(
    label: &str,
    active: bool,
    enabled: bool,
    msg: Message,
) -> Element<'a, Message> {
    button(
        container(
            text(label.to_owned())
                .size(T.fonts.log_size)
                .font(if active {
                    font_ui_medium()
                } else {
                    Default::default()
                }),
        )
        .center_y(Fill),
    )
    .height(26.0)
    .padding([0.0, U * 2.5])
    .style(move |_, status| button::Style {
        background: Some(
            color(if active {
                T.bg.selection
            } else if enabled && status == button::Status::Hovered {
                T.bg.hover
            } else {
                T.bg.editor
            })
            .into(),
        ),
        text_color: color(if !enabled {
            T.text.muted
        } else if active {
            T.text.on_accent
        } else {
            T.text.secondary
        }),
        border: iced::border::rounded(U),
        ..Default::default()
    })
    .on_press_maybe(enabled.then_some(msg))
    .into()
}

fn mini_tab<'a>(
    label: &str,
    dot_color: crate::theme::Rgba,
    active: bool,
    msg: Message,
) -> Element<'a, Message> {
    let underline = container(Space::new())
        .width(Fill)
        .height(2.0)
        .style(move |_| container::Style {
            background: active.then(|| color(T.border.accent).into()),
            ..Default::default()
        });
    button(
        column![
            container(
                row![
                    container(Space::new())
                        .width(6.0)
                        .height(6.0)
                        .style(move |_| container::Style {
                            background: Some(color(dot_color).into()),
                            border: iced::border::rounded(3.0),
                            ..Default::default()
                        }),
                    text(label.to_owned())
                        .size(11.5)
                        .font(if active {
                            font_ui_medium()
                        } else {
                            Default::default()
                        })
                        .color(color(if active {
                            T.text.primary
                        } else {
                            T.text.secondary
                        })),
                ]
                .spacing(U * 1.25)
                .align_y(Alignment::Center),
            )
            .padding([0.0, U * 2.5])
            .center_y(26.0),
            underline,
        ]
        .width(Length::Shrink),
    )
    .padding(0)
    .style(editor::tab_style(active))
    .on_press(msg)
    .into()
}

fn line_gutter<'a>(lines: usize) -> Element<'a, Message> {
    let mut nums = String::with_capacity(lines * 4);
    for i in 1..=lines {
        if i > 1 {
            nums.push('\n');
        }
        nums.push_str(&i.to_string());
    }
    container(
        text(nums)
            .font(font_code())
            .size(T.fonts.code_size)
            .line_height(iced::widget::text::LineHeight::Absolute(
                T.sizes.log_row.into(),
            ))
            .color(color(T.text.line_number)),
    )
    .padding([U * 1.5, U * 2.0])
    .align_right(38.0)
    .into()
}

fn section_header<'a>(label: &str) -> Element<'a, Message> {
    container(
        text(label.to_owned())
            .size(10.5)
            .font(font_ui_semibold())
            .color(color(T.text.muted)),
    )
    .padding([U * 0.75, U * 1.5])
    .into()
}

fn menu_action_row<'a>(
    icon: Option<Element<'a, Message>>,
    label: &str,
    hint: Option<String>,
    enabled: bool,
    danger: bool,
    msg: Message,
) -> Element<'a, Message> {
    let text_color = if !enabled {
        T.text.muted
    } else if danger {
        T.text.error
    } else {
        T.text.primary
    };
    let mut r = row![].spacing(U * 1.5).align_y(Alignment::Center);
    if let Some(icon) = icon {
        r = r.push(container(icon).center(16.0));
    }
    r = r
        .push(
            text(label.to_owned())
                .size(T.fonts.log_size)
                .color(color(text_color)),
        )
        .push(Space::new().width(Fill));
    if let Some(hint) = hint {
        r = r.push(text(hint).size(11.0).color(color(T.text.muted)));
    }
    button(r)
        .width(Fill)
        .padding([U, U * 1.5])
        .style(move |_, status| button::Style {
            background: Some(
                color(if enabled && status == button::Status::Hovered {
                    T.bg.hover
                } else {
                    T.bg.panel
                })
                .into(),
            ),
            border: iced::border::rounded(U),
            text_color: color(text_color),
            ..Default::default()
        })
        .on_press_maybe(enabled.then_some(msg))
        .into()
}

fn non_empty_slug(name: &str) -> &str {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        "my-stack"
    } else {
        trimmed
    }
}

fn default_local_stack_dir(project: &str) -> String {
    let base = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("stacks").join(project).display().to_string()
}

fn default_remote_stack_dir(root: &str, project: &str) -> String {
    format!("{}/{}", root.trim_end_matches('/'), project)
}

fn shorten_path(path: &str, max: usize) -> String {
    let count = path.chars().count();
    if count <= max {
        path.to_owned()
    } else {
        let tail: String = path.chars().skip(count - (max - 1)).collect();
        format!("…{tail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{BackendId, ResourceKind};
    use std::sync::Mutex;

    #[derive(Default)]
    struct MockHost {
        recent: Mutex<Vec<RecentStack>>,
        created: Mutex<Vec<CreateLocalStackRequest>>,
        removed: Mutex<Vec<(PathBuf, Vec<PathBuf>)>>,
        fail_create: Mutex<Option<String>>,
    }

    impl StackHost for MockHost {
        fn recent_stacks(&self) -> Vec<RecentStack> {
            self.recent.lock().unwrap().clone()
        }

        fn open_local_stack(&self, path: PathBuf) -> Result<OpenedLocalStack, String> {
            Ok(OpenedLocalStack {
                project_name: "mock-stack".into(),
                compose_path: path.join("compose.yaml"),
                workdir: path.clone(),
                compose: LocalCompose {
                    name: "compose.yaml".into(),
                    source: "services:\n  app:\n    image: alpine:3.20\n".into(),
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
            req: CreateLocalStackRequest,
        ) -> Result<OpenedLocalStack, String> {
            if let Some(err) = self.fail_create.lock().unwrap().clone() {
                return Err(err);
            }
            let compose_path = req.directory.join(&req.compose_filename);
            self.created.lock().unwrap().push(req.clone());
            self.recent.lock().unwrap().insert(
                0,
                RecentStack {
                    name: req.project_name.clone(),
                    compose_file: compose_path.clone(),
                    workdir: req.directory.clone(),
                    last_opened_epoch_secs: 1,
                },
            );
            Ok(OpenedLocalStack {
                project_name: req.project_name,
                compose_path: compose_path.clone(),
                workdir: req.directory,
                compose: LocalCompose {
                    name: req.compose_filename,
                    source: req.compose_content,
                    save: None,
                    extra_files: Vec::new(),
                },
                providers: Vec::new(),
                actions: None,
                tracked_files: vec![compose_path],
            })
        }

        fn create_local_sibling(
            &self,
            workdir: PathBuf,
            filename: String,
            content: String,
        ) -> Result<SiblingFileCreated, String> {
            Ok(SiblingFileCreated {
                file: LocalFile {
                    name: filename.clone(),
                    source: content,
                    save: None,
                },
                path: workdir.join(filename),
                actions: None,
            })
        }

        fn close_local_stack(&self) {}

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

    fn base_ctx() -> StackContext {
        StackContext {
            active: None,
            selected_service: None,
            can_reload_remote: false,
            remote_host_label: Some("rocky".into()),
            default_remote_root: "/app/data/stacks".into(),
            has_dockhand: true,
            remote_ssh_available: true,
            connected: true,
            read_only: false,
            production: false,
            actions_enabled: true,
            compose_busy: false,
            dirty: false,
            dockerfile: None,
        }
    }

    #[test]
    fn closing_a_dirty_dockerfile_requires_confirmation_for_that_file() {
        let mut mgr = Manager::new(Arc::new(MockHost::default()));
        let mut ctx = base_ctx();
        ctx.dockerfile = Some(("/api/Dockerfile".into(), true));
        assert!(matches!(
            mgr.update(Message::CloseDockerfile, &ctx),
            Outcome::None
        ));
        assert!(mgr.is_dropdown_open());
        ctx.dockerfile = Some(("/web/Dockerfile".into(), true));
        assert!(matches!(mgr.update(Message::ConfirmDiscardAction, &ctx),
            Outcome::CloseDockerfile(path) if path == "/api/Dockerfile"));
    }

    #[test]
    fn dirty_guard_prompts_before_opening_wizard_or_closing_local_stack() {
        let host = Arc::new(MockHost::default());
        let mut mgr = Manager::new(host);
        let mut ctx = base_ctx();
        ctx.dirty = true;

        assert!(matches!(
            mgr.update(Message::OpenNewWizard, &ctx),
            Outcome::None
        ));
        assert!(mgr.is_dropdown_open());
        assert!(mgr.pending_action.is_some());
        assert!(!mgr.is_modal_open());

        assert!(matches!(
            mgr.update(Message::ConfirmDiscardAction, &ctx),
            Outcome::None
        ));
        assert!(mgr.wizard.is_some());
    }

    #[test]
    fn wizard_defaults_to_remote_when_ssh_active_and_highlights_templates() {
        let host = Arc::new(MockHost::default());
        let mut mgr = Manager::new(host.clone());
        let ssh_ctx = base_ctx();
        mgr.open_wizard(&ssh_ctx);

        // Smart default picks active remote SSH host.
        assert!(mgr.wizard.as_ref().unwrap().remote);
        assert!(
            mgr.wizard
                .as_ref()
                .unwrap()
                .directory
                .starts_with("/app/data/stacks/")
        );
        assert!(!mgr.wizard.as_ref().unwrap().compose_spans.0.is_empty());

        // Switching to Local updates target directory automatically.
        mgr.update(Message::WizardSetTarget(false), &ssh_ctx);
        assert!(!mgr.wizard.as_ref().unwrap().remote);
        assert!(
            !mgr.wizard
                .as_ref()
                .unwrap()
                .directory
                .starts_with("/app/data/stacks/")
        );

        // Invalid project name shows validation error instead of creating.
        mgr.update(Message::WizardEditProject("Invalid".into()), &ssh_ctx);
        assert!(matches!(
            mgr.update(Message::WizardSubmit, &ssh_ctx),
            Outcome::None
        ));
        assert!(mgr.wizard.as_ref().unwrap().error.is_some());

        // Select Postgres template (enables .env tab), set valid project, submit locally.
        mgr.update(Message::WizardSelectTemplate(2), &ssh_ctx);
        assert!(mgr.wizard.as_ref().unwrap().include_env);
        mgr.update(Message::WizardSwitchTab(WizardTab::Env), &ssh_ctx);
        assert_eq!(mgr.wizard.as_ref().unwrap().active_tab, WizardTab::Env);
        mgr.update(Message::WizardEditProject("pg-app".into()), &ssh_ctx);
        mgr.update(Message::WizardToggleStart(true), &ssh_ctx);
        match mgr.update(Message::WizardSubmit, &ssh_ctx) {
            Outcome::OpenedLocal {
                opened,
                start_after_create,
            } => {
                assert_eq!(opened.project_name, "pg-app");
                assert!(start_after_create);
            }
            _ => panic!("expected OpenedLocal"),
        }
        assert_eq!(host.created.lock().unwrap().len(), 1);
        assert_eq!(mgr.recent_stacks().len(), 1);

        // Remote target submits RemoteStackSpec and preserves edits if CommandDone fails.
        mgr.open_wizard(&ssh_ctx);
        mgr.update(Message::WizardEditProject("edge-cache".into()), &ssh_ctx);
        match mgr.update(Message::WizardSubmit, &ssh_ctx) {
            Outcome::CreateRemote(spec) => {
                assert_eq!(spec.project, "edge-cache");
                assert_eq!(spec.workdir, "/app/data/stacks/edge-cache");
            }
            _ => panic!("expected CreateRemote"),
        }
        assert!(mgr.wizard.as_ref().unwrap().submitting);
        mgr.remote_create_done(Err("already exists".into()));
        assert!(!mgr.wizard.as_ref().unwrap().submitting);
        assert_eq!(
            mgr.wizard.as_ref().unwrap().error.as_deref(),
            Some("already exists")
        );
        mgr.remote_create_done(Ok(()));
        assert!(mgr.wizard.is_none());
    }

    #[test]
    fn remove_modal_and_split_dropdowns_work() {
        let host = Arc::new(MockHost::default());
        let mut mgr = Manager::new(host);
        let mut ctx = base_ctx();
        let proj = ResourceId::new(
            &BackendId("docker:ssh://rocky".into()),
            ResourceKind::ComposeProject,
            "immich",
        );
        ctx.active = Some(ActiveStackInfo {
            project_name: "immich".into(),
            kind: StackKindInfo::Remote { id: proj.clone() },
            has_env: true,
            has_override: false,
        });
        ctx.selected_service = Some("redis".into());
        ctx.can_reload_remote = true;

        mgr.update(Message::ToggleDropdown, &ctx);
        assert_eq!(mgr.dropdown, Some(DropdownMode::StacksLeft));
        mgr.update(Message::ToggleRunMenu, &ctx);
        assert_eq!(mgr.dropdown, Some(DropdownMode::RunActionsRight));
        assert!(matches!(
            mgr.update(Message::ReloadRemote, &ctx),
            Outcome::ReloadRemote
        ));
        assert!(!mgr.is_dropdown_open());

        mgr.open_remove_modal(&ctx);
        assert!(matches!(
            mgr.update(Message::RemoveSubmit, &ctx),
            Outcome::None
        ));
        mgr.update(Message::RemoveTypeConfirm("immich".into()), &ctx);
        match mgr.update(Message::RemoveSubmit, &ctx) {
            Outcome::RemoveRemote(id) => assert_eq!(id, proj),
            _ => panic!("expected RemoveRemote"),
        }
        mgr.remote_remove_done(Ok(()));
        assert!(mgr.remove_modal.is_none());
    }
}
