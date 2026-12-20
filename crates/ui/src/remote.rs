//! SSH stack editors are separate from the local `--compose` workspace.
//! They behave like preview tabs until pinned or edited: one replaceable tab, any number of pinned ones.
use crate::editor::splits;
use crate::{
    T, color, compose, editor, font_ui_medium, ghost_button_style, h_divider, link_button_style,
    shell::DockerActions, tooltip_box,
};
use dockyard_core::{
    Command, CommandEnvelope, CommandId, ComposeWrite, ConnState, ResourceId, ResourceKind, Store,
};
use dockyard_editor::Provider;
use iced::widget::pane_grid::Pane;
type FileKey = (CommandId, usize);
use iced::{
    Element, Fill, Task,
    widget::{button, column, container, row, scrollable, text, tooltip},
};
use std::sync::Arc;

pub(crate) type ProviderFor = fn(String) -> Arc<dyn Provider>;

const MAX_TABS: usize = 10;
const MAX_FILE: usize = 28;
const MAX_STACK: usize = 20;
const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(400);
const GONE: &str = "This stack is no longer running on the host. Showing the last loaded files.";
const OFFLINE: &str = "Disconnected. Showing the last loaded files.";
const CHANGED: &str = "The stack changed. Choose Reload YAML to refresh.";
const U: f32 = T.sizes.unit;

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Layout(splits::Event<FileKey>),
    InPane(Pane, Box<Message>),
    Editor(CommandId, editor::Message),
    /// Activates a stack that has no files yet.
    Activate(usize),
    /// Activates a stack and selects one of its files.
    Tab(usize, usize),
    Close(usize),
    Pin(usize),
    Reload,
}

pub(crate) struct Preview {
    docker: DockerActions,
    provider: ProviderFor,
    production: bool,
    tabs: Vec<Project>,
    splits: splits::Grid<FileKey>,
    active: Option<usize>,
    clock: u64,
    last_click: Option<(CommandId, std::time::Instant)>,
}
struct PendingSave {
    request: CommandId,
    file: usize,
    content: String,
}

struct Project {
    id: ResourceId,
    version: u64,
    request: CommandId,
    pending: bool,
    /// The request never left the process, so selecting the tab asks again.
    unsent: bool,
    pinned: bool,
    stale: Option<String>,
    /// Recency for evicting pinned tabs.
    activated: u64,
    errors: Vec<String>,
    editor: Option<editor::Editor>,
    baselines: Vec<String>,
    saving: Option<PendingSave>,
    controls: compose::Controls,
}

fn project(store: &Store, selected: &ResourceId) -> Option<ResourceId> {
    let mut id = selected.clone();
    for _ in 0..3 {
        match id.kind {
            ResourceKind::ComposeProject => return Some(id),
            ResourceKind::Container | ResourceKind::ComposeService => id = store.get(&id)?.parent?,
            _ => return None,
        }
    }
    None
}

fn connected(store: &Store, id: &ResourceId) -> bool {
    matches!(
        store.connection(&id.backend),
        Some(ConnState::Connected { .. })
    )
}

impl Preview {
    pub fn new(docker: DockerActions, provider: ProviderFor) -> Self {
        Self {
            docker,
            provider,
            production: false,
            tabs: vec![],
            splits: Default::default(),
            active: None,
            clock: 0,
            last_click: None,
        }
    }

    pub(crate) fn set_production(&mut self, production: bool) {
        self.production = production;
        for tab in &mut self.tabs {
            tab.controls.set_production(production);
        }
    }
    pub fn visible(&self) -> bool {
        self.active.is_some()
    }
    fn current(&self) -> Option<&Project> {
        self.tabs.get(self.active?)
    }
    pub fn can_reload(&self, store: &Store) -> bool {
        self.current().is_some_and(|p| {
            !p.pending
                && p.saving.is_none()
                && !p.controls.busy()
                && connected(store, &p.id)
                && store.first_seen_version(&p.id).is_some()
        })
    }

    pub fn active_controls(&self) -> Option<&compose::Controls> {
        let p = self.current()?;
        p.editor.as_ref().map(|_| &p.controls)
    }

    pub fn active_project(&self) -> Option<(ResourceId, String, Vec<String>)> {
        let p = self.current()?;
        let names = p
            .editor
            .as_ref()
            .map(editor::Editor::tab_names)
            .unwrap_or_default();
        Some((p.id.clone(), p.id.key.clone(), names))
    }

    pub fn select_tab_matching(&mut self, pred: impl Fn(&str) -> bool) -> bool {
        let Some(index) = self.active else {
            return false;
        };
        let Some(editor) = self.tabs.get_mut(index).and_then(|p| p.editor.as_mut()) else {
            return false;
        };
        editor.select_tab_matching(pred).is_some()
    }

    pub fn close_project(&mut self, store: &Store, id: &ResourceId) {
        if let Some(index) = self.tabs.iter().position(|p| &p.id == id) {
            self.close(store, index);
        }
    }

    pub fn active_dirty(&self) -> bool {
        self.current()
            .and_then(|p| p.editor.as_ref())
            .is_some_and(editor::Editor::active_dirty)
    }

    pub fn any_dirty(&self) -> bool {
        self.current()
            .and_then(|p| p.editor.as_ref())
            .is_some_and(editor::Editor::any_dirty)
    }

    pub(crate) fn has_pending_work(&self) -> bool {
        self.tabs.iter().any(|p| {
            p.saving.is_some()
                || p.controls.busy()
                || p.editor.as_ref().is_some_and(editor::Editor::any_dirty)
        })
    }

    pub fn busy(&self) -> bool {
        self.current()
            .is_some_and(|p| p.saving.is_some() || p.controls.busy())
    }

    pub fn can_save(&self, store: &Store) -> bool {
        self.current().is_some_and(|p| {
            !p.pending
                && p.saving.is_none()
                && !p.controls.busy()
                && connected(store, &p.id)
                && store.first_seen_version(&p.id).is_some()
                && p.editor.as_ref().is_some_and(editor::Editor::active_dirty)
        })
    }

    pub fn save_active(&mut self, store: &Store) {
        if !self.can_save(store) {
            return;
        }
        let Some(index) = self.active else {
            return;
        };
        let p = &mut self.tabs[index];
        let Some(editor) = &p.editor else {
            return;
        };
        let file = editor.active_tab();
        let Some(expected) = p.baselines.get(file).cloned() else {
            return;
        };
        let path = editor.active_name().to_owned();
        let content = editor.active_text().to_owned();
        let request = crate::next_command_id();
        let short = path.rsplit('/').next().unwrap_or(&path).to_owned();
        match self.docker.commands.try_send(CommandEnvelope {
            id: request,
            cmd: Command::WriteCompose(ComposeWrite {
                project: p.id.clone(),
                path,
                expected,
                content: content.clone(),
            }),
        }) {
            Ok(()) => {
                p.saving = Some(PendingSave {
                    request,
                    file,
                    content,
                });
                p.controls.saving(&short);
            }
            Err(err) => {
                p.controls
                    .save_failed(format!("Could not send request · {err}"));
            }
        }
    }

    pub(crate) fn update_controls(
        &mut self,
        msg: compose::Message,
        enabled: bool,
        store: &Store,
    ) -> Option<crate::compose_output::RunInfo> {
        let index = self.active?;
        let p = self.tabs.get_mut(index)?;
        p.controls.update(msg, enabled, store)
    }

    pub fn issues(&self) -> Option<(String, Vec<(usize, String)>)> {
        self.current()?.editor.as_ref()?.issues()
    }

    pub fn fix_index(&self, prefix: &str) -> Option<usize> {
        self.current()?.editor.as_ref()?.fix_index(prefix)
    }

    pub fn focus_diagnostic(&mut self, prefix: &str, store: &Store) -> Option<Task<Message>> {
        let index = self.active?;
        let p = self.tabs.get_mut(index)?;
        let request = p.request;
        let task = p
            .editor
            .as_mut()?
            .focus_diagnostic(prefix, store, &p.id.backend)?;
        Some(task.map(move |m| Message::Editor(request, m)))
    }

    pub fn focus_problem(&mut self, problem: usize, store: &Store) -> Option<Task<Message>> {
        let index = self.active?;
        let p = self.tabs.get_mut(index)?;
        let request = p.request;
        let task =
            p.editor
                .as_mut()?
                .update(editor::Message::Problem(problem), store, &p.id.backend);
        Some(task.map(move |m| Message::Editor(request, m)))
    }

    fn find_definition_tab(&self, target: &ResourceId) -> Option<usize> {
        let matches = |index: usize| {
            self.tabs[index]
                .editor
                .as_ref()
                .is_some_and(|e| e.has_definition(target))
        };
        if let Some(active) = self.active
            && matches(active)
        {
            return Some(active);
        }
        (0..self.tabs.len()).find(|&i| Some(i) != self.active && matches(i))
    }

    pub fn current_editor(&self) -> Option<(CommandId, &editor::Editor)> {
        let p = self.current()?;
        Some((p.request, p.editor.as_ref()?))
    }
    pub fn assistant_limit(&self, target: &ResourceId) -> Option<String> {
        let index = self.find_definition_tab(target)?;
        self.tabs[index].editor.as_ref()?.assistant_limit(target)
    }
    pub fn has_definition(&self, target: &ResourceId) -> bool {
        self.find_definition_tab(target).is_some()
    }

    pub fn focus_definition(&mut self, target: &ResourceId) -> Option<Task<Message>> {
        let index = self.find_definition_tab(target)?;
        self.activate(index);
        let p = &mut self.tabs[index];
        let request = p.request;
        let task = p.editor.as_mut()?.focus_definition(target)?;
        Some(task.map(move |m| Message::Editor(request, m)))
    }

    pub fn find_open(&self) -> bool {
        self.current_editor()
            .is_some_and(|(_, editor)| editor.find_open())
    }

    pub fn hover_open(&self) -> bool {
        self.current()
            .and_then(|p| p.editor.as_ref())
            .is_some_and(editor::Editor::hover_open)
    }

    pub fn tags_open(&self) -> bool {
        self.current()
            .and_then(|p| p.editor.as_ref())
            .is_some_and(editor::Editor::tags_open)
    }

    pub(crate) fn can_apply_service_image(&self, service: &str, project: Option<&str>) -> bool {
        self.tabs.iter().any(|p| {
            project.is_none_or(|proj| p.id.key == proj)
                && p.editor
                    .as_ref()
                    .is_some_and(|e| e.can_apply_service_image(service, project))
        })
    }

    pub(crate) fn apply_service_image_tag(
        &mut self,
        service: &str,
        project: Option<&str>,
        new_tag: &str,
        store: &Store,
    ) -> Option<(String, Task<Message>)> {
        let idx = self
            .active
            .filter(|&i| {
                let p = &self.tabs[i];
                project.is_none_or(|proj| p.id.key == proj)
                    && p.editor
                        .as_ref()
                        .is_some_and(|e| e.can_apply_service_image(service, project))
            })
            .or_else(|| {
                (0..self.tabs.len()).find(|&i| {
                    let p = &self.tabs[i];
                    project.is_none_or(|proj| p.id.key == proj)
                        && p.editor
                            .as_ref()
                            .is_some_and(|e| e.can_apply_service_image(service, project))
                })
            })?;
        self.activate(idx);
        let p = &mut self.tabs[idx];
        p.pinned = true;
        let request = p.request;
        let backend = p.id.backend.clone();
        let (msg, task) = p
            .editor
            .as_mut()?
            .apply_service_image_tag(service, project, new_tag, store, &backend)?;
        Some((msg, task.map(move |m| Message::Editor(request, m))))
    }

    pub(crate) fn image_lookup_with_context(
        &self,
    ) -> Option<dockyard_editor::ImageContextLookupFn> {
        self.current()
            .and_then(|p| p.editor.as_ref())
            .and_then(editor::Editor::image_lookup_with_context)
    }

    pub(crate) fn check_latest_images(&mut self) -> Task<Message> {
        let Some(index) = self.active else {
            return Task::none();
        };
        let Some(p) = self.tabs.get_mut(index) else {
            return Task::none();
        };
        let Some(editor) = p.editor.as_mut() else {
            return Task::none();
        };
        let request = p.request;
        editor
            .check_latest_images()
            .map(move |m| Message::Editor(request, m))
    }

    pub(crate) fn open_standalone_image_tags(
        &mut self,
        image_ref: String,
        local_context: Option<dockyard_editor::LocalImageContext>,
        store: &Store,
    ) -> Option<Task<Message>> {
        let index = self.active?;
        let p = self.tabs.get_mut(index)?;
        let request = p.request;
        let backend = p.id.backend.clone();
        let task = p.editor.as_mut()?.open_standalone_image_tags(
            image_ref,
            local_context,
            store,
            &backend,
        );
        Some(task.map(move |m| Message::Editor(request, m)))
    }

    pub fn dismiss_hover(&mut self) {
        if let Some(index) = self.active
            && let Some(editor) = self.tabs.get_mut(index).and_then(|p| p.editor.as_mut())
        {
            editor.dismiss_hover();
        }
    }

    pub fn close_tags(&mut self, store: &Store) -> Task<Message> {
        if let Some(index) = self.active
            && let Some(p) = self.tabs.get_mut(index)
            && let Some(editor) = p.editor.as_mut()
        {
            let request = p.request;
            return editor
                .update(editor::Message::CloseImageTags, store, &p.id.backend)
                .map(move |m| Message::Editor(request, m));
        }
        Task::none()
    }

    pub fn has_diff_context(&self) -> bool {
        self.current()
            .and_then(|p| p.editor.as_ref())
            .is_some_and(editor::Editor::has_diff_context)
    }

    pub fn diffs_for(&self, target: &ResourceId) -> Vec<dockyard_editor::DiffEntry> {
        if let Some(active) = self.active
            && let Some(editor) = self.tabs.get(active).and_then(|p| p.editor.as_ref())
        {
            let found = editor.diffs_for(target);
            if !found.is_empty() {
                return found;
            }
        }
        for (i, p) in self.tabs.iter().enumerate() {
            if Some(i) == self.active {
                continue;
            }
            if let Some(editor) = &p.editor {
                let found = editor.diffs_for(target);
                if !found.is_empty() {
                    return found;
                }
            }
        }
        Vec::new()
    }

    pub fn open_diff(&mut self, target: Option<&ResourceId>) -> bool {
        if let Some(active) = self.active
            && let Some(editor) = self.tabs.get_mut(active).and_then(|p| p.editor.as_mut())
            && editor.open_diff(target)
        {
            return true;
        }
        if let Some(target) = target {
            for index in 0..self.tabs.len() {
                if Some(index) == self.active {
                    continue;
                }
                if self.tabs[index]
                    .editor
                    .as_mut()
                    .is_some_and(|e| e.open_diff(Some(target)))
                {
                    self.activate(index);
                    return true;
                }
            }
        }
        false
    }

    pub fn toggle_diff(&mut self) -> bool {
        self.active
            .and_then(|i| self.tabs.get_mut(i))
            .and_then(|p| p.editor.as_mut())
            .is_some_and(editor::Editor::toggle_diff)
    }

    pub fn reload(&mut self, store: &Store) {
        if self.can_reload(store)
            && let Some(index) = self.active
        {
            self.fetch(store, index);
        }
    }

    /// Releases every inbox and closes all tabs. The shell no longer needs it.
    fn activate(&mut self, index: usize) {
        if let Some(prev) = self.active
            && prev != index
            && let Some(editor) = self.tabs.get_mut(prev).and_then(|p| p.editor.as_mut())
        {
            editor.dismiss_hover();
        }
        if let Some(p) = self.tabs.get_mut(index) {
            self.clock += 1;
            p.activated = self.clock;
            self.active = Some(index);
        }
    }

    /// Activates a stack; a second click on it in quick succession keeps it open.
    fn click(&mut self, index: usize) {
        self.activate(index);
        let Some(p) = self.tabs.get_mut(index) else {
            return;
        };
        let now = std::time::Instant::now();
        if self
            .last_click
            .is_some_and(|(id, at)| id == p.request && now.duration_since(at) < DOUBLE_CLICK)
        {
            p.pinned = true;
            self.last_click = None;
        } else {
            self.last_click = Some((p.request, now));
        }
    }

    fn close(&mut self, store: &Store, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        let removed = self.tabs.remove(index).request;
        self.splits.forget(|(id, _)| id == removed);
        store.forget_compose(removed);
        match self.active {
            Some(a) if a == index => {
                self.active = None;
                if index < self.tabs.len() {
                    self.activate(index);
                } else if index > 0 {
                    self.activate(index - 1);
                }
            }
            Some(a) if a > index => self.active = Some(a - 1),
            _ => {}
        }
    }

    /// Sends a fresh ReadCompose for one tab without disturbing other pending tabs.
    fn fetch(&mut self, store: &Store, index: usize) {
        let p = &mut self.tabs[index];
        store.forget_compose(p.request);
        let Some(version) = store.first_seen_version(&p.id) else {
            return;
        };
        p.version = version;
        p.stale = None;
        p.errors.clear();
        self.splits.forget(|(id, _)| id == p.request);
        p.request = crate::next_command_id();
        store.watch_compose(p.request);
        p.unsent = false;
        p.pending = true;
        if let Err(e) = self.docker.commands.try_send(CommandEnvelope {
            id: p.request,
            cmd: Command::ReadCompose(p.id.clone()),
        }) {
            store.forget_compose(p.request);
            p.pending = false;
            p.unsent = true;
            p.errors
                .push(format!("Could not request Compose files · {e}"));
        }
    }

    pub fn select(&mut self, store: &Store, selected: &ResourceId) -> Task<Message> {
        let Some(id) = project(store, selected) else {
            return Task::none();
        };
        if let Some(index) = self.tabs.iter().position(|p| p.id == id) {
            self.activate(index);
            let p = &self.tabs[index];
            if p.unsent && p.editor.is_none() && !p.pending && connected(store, &id) {
                self.fetch(store, index);
            }
            let p = &self.tabs[index];
            if let Some(editor) = &p.editor {
                let request = p.request;
                return editor
                    .scroll_to_active()
                    .map(move |m| Message::Editor(request, m));
            }
            return Task::none();
        }
        if store.first_seen_version(&id).is_none() || !connected(store, &id) {
            return Task::none();
        }
        let tab = Project {
            id: id.clone(),
            version: 0,
            request: crate::next_command_id(),
            pending: false,
            unsent: false,
            pinned: false,
            stale: None,
            activated: 0,
            errors: vec![],
            editor: None,
            baselines: Vec::new(),
            saving: None,
            controls: {
                let mut controls = compose::Controls::new_remote(
                    id.clone(),
                    id.key.clone(),
                    self.docker.commands.clone(),
                );
                controls.set_production(self.production);
                controls
            },
        };
        let index = if let Some(i) = self.tabs.iter().position(|p| !p.pinned) {
            self.splits.forget(|(id, _)| id == self.tabs[i].request);
            store.forget_compose(self.tabs[i].request);
            self.tabs[i] = tab;
            i
        } else {
            let i = self.active.map_or(self.tabs.len(), |a| a + 1);
            self.tabs.insert(i, tab);
            i
        };
        self.activate(index);
        self.fetch(store, index);
        while self.tabs.len() > MAX_TABS {
            let active = self.active;
            let Some(oldest) = (0..self.tabs.len())
                .filter(|i| Some(*i) != active)
                .min_by_key(|i| self.tabs[*i].activated)
            else {
                break;
            };
            self.close(store, oldest);
        }
        Task::none()
    }

    pub fn refresh(&mut self, store: &Store, resources: bool) -> Option<compose::Focus> {
        let mut focus = None;
        for (idx, p) in self.tabs.iter_mut().enumerate() {
            if let Some(save) = &p.saving
                && let Some(result) = store.command_result(save.request)
            {
                let save = p.saving.take().unwrap();
                match result {
                    Ok(()) => {
                        if let Some(slot) = p.baselines.get_mut(save.file) {
                            *slot = save.content;
                        }
                        if let Some(editor) = &mut p.editor {
                            editor.mark_tab_saved(save.file);
                            editor.refresh(store, &p.id.backend);
                        }
                        p.controls.saved();
                    }
                    Err(err) => {
                        p.controls.save_failed(err.to_string());
                    }
                }
            }
            let tab_focus = p.controls.refresh(store);
            if Some(idx) == self.active && tab_focus.is_some() {
                focus = tab_focus;
            }

            let present = store.first_seen_version(&p.id);
            let online = connected(store, &p.id);
            if present.is_none() || !online {
                p.stale = Some(if present.is_none() { GONE } else { OFFLINE }.into());
                if p.pending {
                    p.pending = false;
                    p.errors.push("The files could not be loaded.".into());
                    store.forget_compose(p.request);
                }
                continue;
            }
            if present != Some(p.version) || p.stale.as_deref().is_some_and(|s| s != CHANGED) {
                p.stale = Some(CHANGED.into());
            }
            if p.pending
                && let Some(result) = store.command_result(p.request)
            {
                p.pending = false;
                let files = store.take_compose(p.request);
                if let Err(error) = result {
                    p.errors.push(error.to_string());
                    continue;
                }
                let mut sources = vec![];
                for file in files {
                    match file.source {
                        Ok(source) => sources.push((file.path, source)),
                        Err(error) => p.errors.push(format!("{} · {error}", file.path)),
                    }
                }
                if !sources.is_empty() {
                    p.baselines = sources.iter().map(|(_, s)| s.clone()).collect();
                    let mut editor =
                        editor::Editor::remote(sources, vec![(self.provider)(p.id.key.clone())]);
                    editor.refresh(store, &p.id.backend);
                    p.editor = Some(editor);
                } else if p.errors.is_empty() {
                    p.errors.push("No Compose files returned".into());
                }
            } else if resources && let Some(editor) = &mut p.editor {
                editor.refresh(store, &p.id.backend);
            }
        }
        focus
    }

    fn current_file(&self) -> Option<FileKey> {
        let p = self.current()?;
        Some((
            p.request,
            p.editor.as_ref().map_or(0, editor::Editor::active_tab),
        ))
    }

    fn layout_event(&mut self, event: splits::Event<FileKey>, store: &Store) -> Task<Message> {
        let Some(current) = self.current_file() else {
            return Task::none();
        };
        let alternate = if let splits::Event::Split(_, key, _) = event {
            for project in &mut self.tabs {
                if project.request == current.0 || project.request == key.0 {
                    project.pinned = true;
                }
            }
            let files = self
                .tabs
                .iter()
                .flat_map(|p| (0..p.baselines.len()).map(move |i| (p.request, i)));
            self.splits.alternate(current, key, files)
        } else {
            None
        };
        let Some((request, file)) = self.splits.update(event, current, alternate) else {
            return Task::none();
        };
        let Some(i) = self.tabs.iter().position(|p| p.request == request) else {
            return Task::none();
        };
        if matches!(event, splits::Event::Click) {
            return self.update(Message::Tab(i, file), store).1;
        }
        self.activate(i);
        if let Some(editor) = &mut self.tabs[i].editor {
            editor.activate_file(file);
            return Task::batch([
                editor
                    .scroll_to_active()
                    .map(move |msg| Message::Editor(request, msg)),
                iced::widget::operation::focus(editor::INPUT_ID),
            ]);
        }
        Task::none()
    }

    pub fn update(&mut self, msg: Message, store: &Store) -> (Option<ResourceId>, Task<Message>) {
        match msg {
            Message::Layout(event) => return (None, self.layout_event(event, store)),
            Message::InPane(pane, inner) => {
                let _ = self.layout_event(splits::Event::Focus(pane), store);
                return self.update(*inner, store);
            }
            Message::Activate(i) => {
                self.click(i);
                if let Some(p) = self.tabs.get(i)
                    && let Some(editor) = &p.editor
                {
                    let request = p.request;
                    return (
                        None,
                        editor
                            .scroll_to_active()
                            .map(move |m| Message::Editor(request, m)),
                    );
                }
            }
            Message::Tab(i, file) => {
                self.click(i);
                if let Some(p) = self.tabs.get_mut(i)
                    && let Some(editor) = &mut p.editor
                {
                    let id = p.request;
                    return (
                        None,
                        editor
                            .update(editor::Message::Select(file), store, &p.id.backend)
                            .map(move |m| Message::Editor(id, m)),
                    );
                }
            }
            Message::Close(i) => self.close(store, i),
            Message::Pin(i) => {
                if let Some(p) = self.tabs.get_mut(i) {
                    p.pinned = true;
                }
            }
            Message::Reload => self.reload(store),
            Message::Editor(id, editor::Message::Save) => {
                if self.tabs.iter().any(|p| p.request == id) {
                    self.save_active(store);
                }
            }
            Message::Editor(id, msg) => {
                if let Some(p) = self.tabs.iter_mut().find(|p| p.request == id)
                    && let Some(editor) = &mut p.editor
                {
                    if let editor::Message::Inspect(target) = msg {
                        editor.dismiss_hover();
                        return (Some(target), Task::none());
                    }
                    let task = editor
                        .update(msg, store, &p.id.backend)
                        .map(move |m| Message::Editor(id, m));
                    if editor.any_dirty() {
                        p.pinned = true;
                    }
                    return (None, task);
                }
            }
        }
        (None, Task::none())
    }

    /// One tab per file of every stack, in stack order. A stack without files yet gets a
    /// single placeholder tab so it can still be activated and closed.
    fn strip(
        &self,
        store: &Store,
        pane: Pane,
        selected: FileKey,
        focused: bool,
    ) -> Element<'_, Message> {
        let mut tabs = row![].align_y(iced::Alignment::Center);
        let focused_file = self.current_file().unwrap_or(selected);
        for (index, p) in self.tabs.iter().enumerate() {
            let stack_active = selected.0 == p.request;
            let names = p.editor.as_ref().map(editor::Editor::tab_names);
            let names = names.unwrap_or_default();
            let current = selected.1;
            let files = names.len().max(1);
            for file in 0..files {
                if !self
                    .splits
                    .show_tab((p.request, file), selected, focused_file)
                {
                    continue;
                }
                let active = stack_active && file == current;
                let name = names.get(file).map(|n| {
                    let base = n.rsplit('/').next().unwrap_or(n);
                    let duplicate = names
                        .iter()
                        .enumerate()
                        .any(|(i, o)| i != file && o.rsplit('/').next() == Some(base));
                    shorten(if duplicate { n } else { base }, MAX_FILE)
                });
                let mut label = row![].align_y(iced::Alignment::Center);
                let first = match &name {
                    Some(name) => name.clone(),
                    None => shorten(&p.id.key, MAX_FILE),
                };
                let mut file_text = text(first).size(T.fonts.ui_size);
                if !p.pinned {
                    file_text = file_text.color(color(T.text.secondary));
                }
                label = label.push(file_text);
                if name.is_some() {
                    let dirty_mark = if p.editor.as_ref().is_some_and(|e| e.tab_dirty(file)) {
                        "  •"
                    } else {
                        ""
                    };
                    label = label.push(
                        text(format!(" · {}{dirty_mark}", shorten(&p.id.key, MAX_STACK)))
                            .size(T.fonts.ui_size)
                            .color(color(if active {
                                T.text.secondary
                            } else {
                                T.text.muted
                            })),
                    );
                }
                let select = button(
                    container(label)
                        .padding([0., U * 3.])
                        .center_y(T.sizes.panel_header - U / 2.),
                )
                .padding(0)
                .style(editor::tab_style(active));
                let select = if name.is_some() {
                    splits::tab(select, pane, (p.request, file), Message::Layout)
                } else {
                    select.on_press(Message::Activate(index)).into()
                };
                let select: Element<'_, Message> = if p.pinned {
                    select
                } else {
                    tooltip(
                        select,
                        tooltip_box(
                            "Preview · replaced by the next stack you select. Double-click to keep open.",
                        ),
                        tooltip::Position::Bottom,
                    )
                    .into()
                };
                let close: Element<'_, Message> = button(text("×").size(T.fonts.ui_size))
                    .padding([U / 2., U * 1.5])
                    .style(ghost_button_style(false))
                    .on_press(Message::Close(index))
                    .into();
                let close = if files > 1 {
                    tooltip(
                        close,
                        tooltip_box(format!("Closes {}", p.id.key)),
                        tooltip::Position::Bottom,
                    )
                    .into()
                } else {
                    close
                };
                tabs = tabs.push(
                    container(column![
                        row![select, close].align_y(iced::Alignment::Center),
                        editor::tab_underline(active && focused)
                    ])
                    .style(move |_| {
                        container::Style::default().background(color(if active {
                            T.bg.editor
                        } else {
                            T.bg.panel
                        }))
                    }),
                );
            }
        }
        let mut controls = row![].spacing(U * 1.5).align_y(iced::Alignment::Center);
        if focused && let (Some(index), Some(p)) = (self.active, self.current()) {
            if let Some(editor) = &p.editor {
                if editor.has_interpolations() || editor.showing_resolved() {
                    let showing_resolved = editor.showing_resolved();
                    controls = controls.push(tooltip(
                        button(
                            text("Resolved")
                                .size(T.fonts.log_size)
                                .font(font_ui_medium())
                                .color(color(if showing_resolved {
                                    T.text.on_accent
                                } else {
                                    T.text.link_on_panel
                                })),
                        )
                        .padding([U, U * 2.])
                        .style(ghost_button_style(showing_resolved))
                        .on_press(Message::Editor(p.request, editor::Message::ToggleResolved)),
                        tooltip_box("Preview Compose file with env values virtually inserted"),
                        tooltip::Position::Bottom,
                    ));
                }
                let diff_count = editor.diff_count();
                let showing_diff = editor.showing_diff();
                if diff_count > 0 || showing_diff {
                    let diff_label = if diff_count > 0 {
                        format!("Live diff · {diff_count}")
                    } else {
                        "Live diff".to_owned()
                    };
                    let diff_color = if showing_diff {
                        T.text.on_accent
                    } else if diff_count > 0 {
                        T.status.warn
                    } else {
                        T.text.secondary
                    };
                    controls = controls.push(tooltip(
                        button(
                            text(diff_label)
                                .size(T.fonts.log_size)
                                .font(font_ui_medium())
                                .color(color(diff_color)),
                        )
                        .padding([U, U * 2.])
                        .style(ghost_button_style(showing_diff))
                        .on_press(Message::Editor(p.request, editor::Message::ToggleDiff)),
                        tooltip_box("Compare Compose file against deployed containers"),
                        tooltip::Position::Bottom,
                    ));
                }
                let diag_count = editor.diagnostics_count();
                if diag_count > 0 {
                    controls = controls.push(tooltip(
                        button(
                            text(format!("▲ {diag_count}"))
                                .size(T.fonts.log_size)
                                .font(font_ui_medium())
                                .color(color(T.status.warn)),
                        )
                        .padding([U, U * 2.])
                        .style(ghost_button_style(false))
                        .on_press(Message::Editor(
                            p.request,
                            editor::Message::Problem(editor.problem_index()),
                        )),
                        tooltip_box("Jump to next issue"),
                        tooltip::Position::Bottom,
                    ));
                }
            }
            if !p.pinned {
                controls = controls.push(
                    button(text("Keep open").size(T.fonts.log_size))
                        .padding([U, U * 2.])
                        .style(link_button_style(T.text.link_on_panel))
                        .on_press(Message::Pin(index)),
                );
            }
            controls = controls.push(tooltip(
                button(
                    container(crate::icons::reload(if self.can_reload(store) {
                        T.text.secondary
                    } else {
                        T.text.muted
                    }))
                    .center(24.0),
                )
                .padding(0)
                .style(ghost_button_style(false))
                .on_press_maybe(self.can_reload(store).then_some(Message::Reload)),
                tooltip_box("Reload remote Compose YAML"),
                tooltip::Position::Bottom,
            ));
        }
        let controls = container(controls).padding([0., U * 2.]);
        let strip: Element<'_, Message> = if self.splits.multiple() {
            scrollable(tabs.push(controls).height(T.sizes.panel_header))
                .direction(scrollable::Direction::Horizontal(Default::default()))
                .width(Fill)
                .height(T.sizes.panel_header)
                .into()
        } else {
            row![
                scrollable(tabs)
                    .direction(scrollable::Direction::Horizontal(Default::default()))
                    .width(Fill),
                controls
            ]
            .height(T.sizes.panel_header)
            .align_y(iced::Alignment::Center)
            .into()
        };
        column![strip, h_divider()].into()
    }

    pub fn view(&self, store: &Store) -> Option<Element<'_, Message>> {
        let current = self.current_file()?;
        Some(
            self.splits
                .view(current, Message::Layout, |pane, key, focused| {
                    let p = self
                        .tabs
                        .iter()
                        .find(|p| p.request == key.0)
                        .expect("split references an open stack");
                    self.pane_view(store, p, pane, key, focused)
                        .map(move |msg| match msg {
                            Message::Layout(_)
                            | Message::Editor(
                                _,
                                editor::Message::BackgroundScroll(..) | editor::Message::HoverNoop,
                            ) => msg,
                            _ if focused => msg,
                            _ => Message::InPane(pane, Box::new(msg)),
                        })
                }),
        )
    }

    fn pane_view<'a>(
        &'a self,
        store: &Store,
        p: &'a Project,
        pane: Pane,
        key: FileKey,
        focused: bool,
    ) -> Element<'a, Message> {
        let mut panel = column![self.strip(store, pane, key, focused)]
            .width(Fill)
            .height(Fill);
        if let Some(stale) = &p.stale {
            panel = panel
                .push(
                    container(
                        text(stale)
                            .size(T.fonts.log_size)
                            .color(color(T.text.warn_card_title))
                            .wrapping(text::Wrapping::WordOrGlyph),
                    )
                    .padding([U * 1.5, U * 3.])
                    .width(Fill)
                    .style(|_| container::Style::default().background(color(T.bg.warn))),
                )
                .push(h_divider());
        }
        if p.pending {
            panel = panel
                .push(
                    container(
                        text("Loading Compose files…")
                            .size(T.fonts.log_size)
                            .color(color(T.text.secondary)),
                    )
                    .padding([U * 1.5, U * 3.])
                    .width(Fill)
                    .style(|_| container::Style::default().background(color(T.bg.panel))),
                )
                .push(h_divider());
        }
        if !p.errors.is_empty() {
            let mut err_col = column![
                text(p.errors.join("\n"))
                    .size(T.fonts.log_size)
                    .color(color(T.text.error))
                    .wrapping(text::Wrapping::WordOrGlyph),
            ]
            .spacing(U);
            if self.can_reload(store) {
                err_col = err_col.push(
                    text("Choose Reload YAML to retry.")
                        .size(T.fonts.log_size)
                        .color(color(T.text.secondary)),
                );
            }
            panel = panel
                .push(
                    container(scrollable(err_col))
                        .max_height(T.sizes.logs_height / 2.)
                        .padding([U * 1.5, U * 3.])
                        .width(Fill)
                        .style(|_| container::Style::default().background(color(T.bg.error))),
                )
                .push(h_divider());
        }
        if let Some(editor) = &p.editor {
            let request = p.request;
            panel = panel.push(
                editor
                    .pane_view(pane, key.1, focused)
                    .map(move |m| Message::Editor(request, m)),
            );
        }
        panel.into()
    }
}

fn shorten(name: &str, max: usize) -> String {
    let mut chars = name.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{
        Backend, BackendEvent, ComposeFile, FakeBackend, Health, ResourceSnapshot,
    };
    use tokio::sync::mpsc;

    struct Fixture {
        store: Store,
        backend: dockyard_core::BackendId,
        connection: ConnState,
        preview: Preview,
        rx: mpsc::Receiver<CommandEnvelope>,
        project: ResourceId,
        service: ResourceId,
        container: ResourceId,
    }

    fn fixture() -> Fixture {
        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        let connection = fake.data().connection.clone();
        store.apply(BackendEvent::Connection(
            backend.clone(),
            connection.clone(),
        ));
        for s in &fake.data().resources {
            store.apply(BackendEvent::Upsert(s.clone()));
        }
        let project = store
            .by_kind(&backend, ResourceKind::ComposeProject)
            .remove(0);
        let service = store.children(&project).remove(0);
        let container = store.children(&service).remove(0);
        let (commands, rx) = mpsc::channel(32);
        let preview = Preview::new(
            DockerActions {
                commands,
                endpoint: "ssh://fixture".into(),
                fake: true,
            },
            |name| Arc::new(dockyard_compose::Services::new(Some(name), None)),
        );
        Fixture {
            store,
            backend,
            connection,
            preview,
            rx,
            project,
            service,
            container,
        }
    }

    impl Fixture {
        fn send(&mut self, msg: Message) {
            let _ = self.preview.update(msg, &self.store);
        }
        fn add_project(&self, key: &str) -> ResourceId {
            let id = ResourceId {
                backend: self.backend.clone(),
                kind: ResourceKind::ComposeProject,
                key: key.into(),
            };
            self.store.apply(BackendEvent::Upsert(ResourceSnapshot {
                id: id.clone(),
                parent: None,
                name: key.into(),
                health: Health::Running,
                labels: Default::default(),
                detail: Default::default(),
            }));
            id
        }
        fn answer(&mut self, request: CommandId) {
            self.store.apply(BackendEvent::ComposeFiles(
                request,
                vec![ComposeFile {
                    path: "/app/compose.yml".into(),
                    source: Ok("services:\n  api: {}\n".into()),
                }],
            ));
            self.store.apply(BackendEvent::CommandDone(request, Ok(())));
            self.preview.refresh(&self.store, false);
        }
    }

    #[test]
    fn child_selection_keeps_tabs_and_late_files_cannot_replace_the_latest_request() {
        let mut f = fixture();
        let _ = f.preview.select(&f.store, &f.container.clone());
        let first = f.rx.try_recv().unwrap();
        assert_eq!(first.cmd, Command::ReadCompose(f.project.clone()));
        // The pending request cannot be reloaded while it is in flight.
        assert!(!f.preview.can_reload(&f.store));
        f.preview.reload(&f.store);
        assert!(f.rx.try_recv().is_err());
        let second = first.clone();
        f.store.apply(BackendEvent::ComposeFiles(
            second.id,
            vec![
                ComposeFile {
                    path: "/app/compose.yml".into(),
                    source: Ok("services:\n  api: {}\n".into()),
                },
                ComposeFile {
                    path: "/app/other.yml".into(),
                    source: Err("Missing".into()),
                },
            ],
        ));
        // A stale answer for an unknown request is ignored.
        f.store
            .apply(BackendEvent::ComposeFiles(CommandId(u64::MAX), vec![]));
        f.store.apply(BackendEvent::CommandDone(second.id, Ok(())));
        f.preview.refresh(&f.store, false);
        let _ = f.preview.select(&f.store, &f.service.clone());
        assert!(f.rx.try_recv().is_err());
        let current = f.preview.current().unwrap();
        assert!(current.editor.is_some());
        assert_eq!(current.errors, ["/app/other.yml · Missing"]);
        assert!(f.preview.view(&f.store).is_some());
        assert!(f.preview.can_reload(&f.store));
    }

    #[test]
    fn unrelated_selection_keeps_the_tabs() {
        let mut f = fixture();
        let _ = f.preview.select(&f.store, &f.project.clone());
        f.rx.try_recv().unwrap();
        for kind in [ResourceKind::Image, ResourceKind::Container] {
            for id in f.store.by_kind(&f.backend, kind) {
                if project(&f.store, &id).is_none() {
                    let _ = f.preview.select(&f.store, &id);
                }
            }
        }
        assert_eq!(f.preview.tabs.len(), 1);
        assert_eq!(f.preview.active, Some(0));
        assert!(f.rx.try_recv().is_err());
    }

    #[test]
    fn preview_is_replaced_until_pinned_and_reselecting_does_not_fetch() {
        let mut f = fixture();
        let other = f.add_project("other");
        let third = f.add_project("third");
        let _ = f.preview.select(&f.store, &f.project.clone());
        let _ = f.preview.select(&f.store, &other);
        assert_eq!(f.preview.tabs.len(), 1);
        assert_eq!(f.preview.tabs[0].id, other);
        f.send(Message::Pin(0));
        let _ = f.preview.select(&f.store, &third);
        assert_eq!(f.preview.tabs.len(), 2);
        assert_eq!(f.preview.active, Some(1));
        while f.rx.try_recv().is_ok() {}
        // Activating an open tab by project row or by child sends nothing.
        let _ = f.preview.select(&f.store, &other);
        assert_eq!(f.preview.active, Some(0));
        let _ = f.preview.select(&f.store, &third);
        assert_eq!(f.preview.active, Some(1));
        assert!(f.rx.try_recv().is_err());
        // A resource of a closed project opens a new preview next to the active tab.
        let _ = f.preview.select(&f.store, &f.container.clone());
        assert_eq!(f.preview.tabs.len(), 2);
        assert_eq!(f.preview.tabs[1].id, f.project);
        let _ = f.preview.select(&f.store, &f.service.clone());
        assert!(f.rx.try_recv().is_ok());
        assert!(f.rx.try_recv().is_err());
    }

    #[test]
    fn closing_activates_a_neighbour_and_releases_the_inbox() {
        let mut f = fixture();
        let a = f.add_project("a");
        let b = f.add_project("b");
        let _ = f.preview.select(&f.store, &a);
        f.send(Message::Pin(0));
        let _ = f.preview.select(&f.store, &b);
        f.send(Message::Pin(1));
        let _ = f.preview.select(&f.store, &f.project.clone());
        assert_eq!(f.preview.tabs.len(), 3);
        let request = f.preview.tabs[2].request;
        f.send(Message::Activate(1));
        f.send(Message::Close(1));
        assert_eq!(f.preview.active, Some(1));
        assert_eq!(f.preview.current().unwrap().id, f.project);
        // The last tab is pending; closing it falls back to the left neighbour.
        f.send(Message::Close(1));
        assert_eq!(f.preview.active, Some(0));
        f.store.apply(BackendEvent::ComposeFiles(
            request,
            vec![ComposeFile {
                path: "late".into(),
                source: Ok(String::new()),
            }],
        ));
        assert!(f.store.take_compose(request).is_empty());
        f.send(Message::Close(0));
        assert!(!f.preview.visible());
    }

    #[test]
    fn removal_and_disconnect_mark_the_tab_stale_and_reload_clears_it() {
        let mut f = fixture();
        let _ = f.preview.select(&f.store, &f.project.clone());
        let request = f.rx.try_recv().unwrap().id;
        f.answer(request);
        assert!(f.preview.current().unwrap().editor.is_some());
        f.store.apply(BackendEvent::Connection(
            f.backend.clone(),
            ConnState::Disconnected {
                reason: "gone".into(),
            },
        ));
        f.preview.refresh(&f.store, true);
        assert_eq!(f.preview.current().unwrap().stale.as_deref(), Some(OFFLINE));
        assert!(!f.preview.can_reload(&f.store));
        f.store.apply(BackendEvent::Connection(
            f.backend.clone(),
            f.connection.clone(),
        ));
        f.preview.refresh(&f.store, true);
        assert_eq!(f.preview.current().unwrap().stale.as_deref(), Some(CHANGED));
        f.preview.reload(&f.store);
        let again = f.rx.try_recv().unwrap();
        assert_eq!(again.cmd, Command::ReadCompose(f.project.clone()));
        assert!(f.preview.current().unwrap().stale.is_none());
        assert!(f.preview.current().unwrap().editor.is_some());
        f.store.apply(BackendEvent::Removed(f.project.clone()));
        f.preview.refresh(&f.store, true);
        let tab = f.preview.current().unwrap();
        assert_eq!(tab.stale.as_deref(), Some(GONE));
        assert!(!tab.pending);
        assert!(tab.editor.is_some());
        assert!(f.preview.visible());
        assert!(!f.preview.can_reload(&f.store));
    }

    #[test]
    fn at_most_ten_tabs_evicting_the_least_recently_used_pinned_one() {
        let mut f = fixture();
        let ids: Vec<_> = (0..11).map(|i| f.add_project(&format!("p{i}"))).collect();
        for id in &ids {
            let _ = f.preview.select(&f.store, id);
            let last = f.preview.active.unwrap();
            f.send(Message::Pin(last));
        }
        assert_eq!(f.preview.tabs.len(), MAX_TABS);
        assert!(f.preview.tabs.iter().all(|p| p.id != ids[0]));
        assert_eq!(f.preview.current().unwrap().id, ids[10]);
    }

    #[test]
    fn splits_keep_remote_stacks_pinned_and_route_edits_to_their_own_request() {
        use iced::widget::{
            pane_grid::Edge,
            text_editor::{Action, Edit},
        };
        let mut f = fixture();
        let other = f.add_project("other");
        let _ = f.preview.select(&f.store, &f.project);
        let first = f.rx.try_recv().unwrap().id;
        f.answer(first);
        f.send(Message::Pin(0));
        let _ = f.preview.select(&f.store, &other);
        let second = f.rx.try_recv().unwrap().id;
        f.answer(second);
        let left = f.preview.splits.focus;
        f.send(Message::Layout(splits::Event::Split(
            left,
            (first, 0),
            Edge::Right,
        )));
        assert_eq!(f.preview.current_file(), Some((first, 0)));
        assert!(f.preview.tabs.iter().all(|p| p.pinned));
        f.send(Message::InPane(
            left,
            Box::new(Message::Editor(
                second,
                editor::Message::Action(Action::Edit(Edit::Insert('x'))),
            )),
        ));
        assert_eq!(f.preview.current_file(), Some((second, 0)));
        assert!(f.preview.tabs[1].editor.as_ref().unwrap().active_dirty());
        assert!(!f.preview.tabs[0].editor.as_ref().unwrap().active_dirty());
        f.send(Message::Tab(0, 0));
        assert!(!f.preview.active_dirty());
        assert!(f.preview.has_pending_work());
        f.send(Message::Tab(1, 0));
        f.send(Message::Editor(second, editor::Message::Save));
        let Command::WriteCompose(write) = f.rx.try_recv().unwrap().cmd else {
            panic!("expected a save for the focused pane");
        };
        assert_eq!(write.project, other);
        assert!(write.content.starts_with('x'));
        f.send(Message::Close(0));
        assert!(f.preview.view(&f.store).is_some());
        assert_eq!(f.preview.current_file(), Some((second, 0)));
    }

    #[test]
    fn one_tab_per_file_selects_files_pins_by_double_click_and_closes_whole_stack() {
        let mut f = fixture();
        let other = f.add_project("other");
        let _ = f.preview.select(&f.store, &f.project.clone());
        let request = f.rx.try_recv().unwrap().id;
        // A stack without files shows a single placeholder tab.
        assert!(f.preview.current().unwrap().editor.is_none());
        f.store.apply(BackendEvent::ComposeFiles(
            request,
            vec![
                ComposeFile {
                    path: "/app/compose.yml".into(),
                    source: Ok("services:\n  api: {}\n".into()),
                },
                ComposeFile {
                    path: "/app/override.yml".into(),
                    source: Ok("services:\n  db: {}\n".into()),
                },
            ],
        ));
        f.store.apply(BackendEvent::CommandDone(request, Ok(())));
        f.preview.refresh(&f.store, false);
        let names = |f: &Fixture, i: usize| f.preview.tabs[i].editor.as_ref().unwrap().tab_names();
        assert_eq!(names(&f, 0), ["/app/compose.yml", "/app/override.yml"]);
        assert_eq!(
            shorten("/app/compose.yml".rsplit('/').next().unwrap(), 28),
            "compose.yml"
        );
        assert_eq!(shorten(&"x".repeat(30), 28).chars().count(), 29);
        f.send(Message::Pin(0));
        let _ = f.preview.select(&f.store, &other);
        f.rx.try_recv().unwrap();
        assert_eq!(f.preview.active, Some(1));
        assert!(f.preview.view(&f.store).is_some());
        // Clicking the second file's tab activates its stack and selects the file.
        f.send(Message::Tab(0, 1));
        assert_eq!(f.preview.active, Some(0));
        assert_eq!(f.preview.tabs[0].editor.as_ref().unwrap().active_tab(), 1);
        f.send(Message::Tab(0, 0));
        assert_eq!(f.preview.tabs[0].editor.as_ref().unwrap().active_tab(), 0);
        // Double-clicking any tab of a preview stack pins it.
        assert!(!f.preview.tabs[1].pinned);
        f.send(Message::Activate(1));
        f.send(Message::Activate(1));
        assert!(f.preview.tabs[1].pinned);
        // Closing through any tab removes the whole stack.
        f.send(Message::Close(0));
        assert_eq!(f.preview.tabs.len(), 1);
        assert_eq!(f.preview.tabs[0].id, other);
    }

    #[test]
    fn two_concurrent_fetches_both_complete_without_interrupting_each_other() {
        let mut f = fixture();
        let a = f.add_project("a");
        let b = f.add_project("b");

        let _ = f.preview.select(&f.store, &a);
        let req_a = f.rx.try_recv().unwrap().id;
        f.send(Message::Pin(0));

        let _ = f.preview.select(&f.store, &b);
        let req_b = f.rx.try_recv().unwrap().id;
        assert_ne!(req_a, req_b);
        assert_eq!(f.preview.tabs.len(), 2);
        assert!(f.preview.tabs[0].pending);
        assert!(f.preview.tabs[0].errors.is_empty());
        assert!(f.preview.tabs[1].pending);
        assert!(f.preview.tabs[1].errors.is_empty());

        // B completes first; A stays pending without errors.
        f.store.apply(BackendEvent::ComposeFiles(
            req_b,
            vec![ComposeFile {
                path: "/b/compose.yml".into(),
                source: Ok("services:\n  web: {}\n".into()),
            }],
        ));
        f.store.apply(BackendEvent::CommandDone(req_b, Ok(())));
        f.preview.refresh(&f.store, false);

        assert!(!f.preview.tabs[1].pending);
        assert!(f.preview.tabs[1].errors.is_empty());
        assert_eq!(
            f.preview.tabs[1].editor.as_ref().unwrap().tab_names(),
            ["/b/compose.yml"]
        );
        assert!(f.preview.tabs[0].pending);
        assert!(f.preview.tabs[0].errors.is_empty());

        // A completes second; both tabs have their own files.
        f.store.apply(BackendEvent::ComposeFiles(
            req_a,
            vec![ComposeFile {
                path: "/a/compose.yml".into(),
                source: Ok("services:\n  api: {}\n".into()),
            }],
        ));
        f.store.apply(BackendEvent::CommandDone(req_a, Ok(())));
        f.preview.refresh(&f.store, false);

        assert!(!f.preview.tabs[0].pending);
        assert!(f.preview.tabs[0].errors.is_empty());
        assert_eq!(
            f.preview.tabs[0].editor.as_ref().unwrap().tab_names(),
            ["/a/compose.yml"]
        );
        assert_eq!(
            f.preview.tabs[1].editor.as_ref().unwrap().tab_names(),
            ["/b/compose.yml"]
        );
    }

    #[test]
    fn replacing_or_closing_one_pending_tab_keeps_other_pending_fetch_alive() {
        let mut f = fixture();
        let a = f.add_project("a");
        let b = f.add_project("b");
        let c = f.add_project("c");

        let _ = f.preview.select(&f.store, &a);
        let req_a = f.rx.try_recv().unwrap().id;
        f.send(Message::Pin(0));

        let _ = f.preview.select(&f.store, &b);
        let req_b = f.rx.try_recv().unwrap().id;

        // Selecting C replaces the unpinned preview tab B while A stays pending.
        let _ = f.preview.select(&f.store, &c);
        let req_c = f.rx.try_recv().unwrap().id;
        assert_eq!(f.preview.tabs.len(), 2);
        assert!(f.preview.tabs[0].pending);
        assert!(f.preview.tabs[0].errors.is_empty());
        assert!(f.preview.tabs[1].pending);
        assert!(f.preview.tabs[1].errors.is_empty());

        // Late files for replaced tab B are ignored by its discarded inbox.
        f.store.apply(BackendEvent::ComposeFiles(
            req_b,
            vec![ComposeFile {
                path: "/b/compose.yml".into(),
                source: Ok("services:\n  b: {}\n".into()),
            }],
        ));
        assert!(f.store.take_compose(req_b).is_empty());

        f.answer(req_a);
        f.answer(req_c);
        assert!(!f.preview.tabs[0].pending);
        assert!(f.preview.tabs[0].errors.is_empty());
        assert!(f.preview.tabs[0].editor.is_some());
        assert!(!f.preview.tabs[1].pending);
        assert!(f.preview.tabs[1].errors.is_empty());
        assert!(f.preview.tabs[1].editor.is_some());
    }

    #[test]
    fn focus_definition_activates_stack_file_and_jumps_to_service() {
        let mut f = fixture();
        let other = f.add_project("other");
        let _ = f.preview.select(&f.store, &f.project.clone());
        let req_main = f.rx.try_recv().unwrap().id;
        f.store.apply(BackendEvent::ComposeFiles(
            req_main,
            vec![
                ComposeFile {
                    path: "/app/compose.yml".into(),
                    source: Ok("services:\n  api: {}\n".into()),
                },
                ComposeFile {
                    path: "/app/override.yml".into(),
                    source: Ok("services:\n  postgres:\n    image: postgres\n".into()),
                },
            ],
        ));
        f.store.apply(BackendEvent::CommandDone(req_main, Ok(())));
        f.preview.refresh(&f.store, false);
        f.send(Message::Pin(0));

        let _ = f.preview.select(&f.store, &other);
        let req_other = f.rx.try_recv().unwrap().id;
        f.answer(req_other);
        assert_eq!(f.preview.active, Some(1));

        let postgres = ResourceId::new(
            &f.backend,
            ResourceKind::ComposeService,
            "dev-stack/postgres",
        );
        assert!(f.preview.has_definition(&postgres));
        assert!(f.preview.focus_definition(&postgres).is_some());
        assert_eq!(f.preview.active, Some(0));
        assert_eq!(f.preview.tabs[0].editor.as_ref().unwrap().active_tab(), 1);
    }

    #[test]
    fn editing_remote_tab_auto_pins_saves_with_baseline_and_runs_compose() {
        use iced::widget::text_editor::{Action, Edit};
        let mut f = fixture();
        let _ = f.preview.select(&f.store, &f.project.clone());
        let req = f.rx.try_recv().unwrap().id;
        let initial = "services:\n  api:\n    image: shop/api:1.14.2\n".to_owned();
        f.store.apply(BackendEvent::ComposeFiles(
            req,
            vec![ComposeFile {
                path: "/app/compose.yml".into(),
                source: Ok(initial.clone()),
            }],
        ));
        f.store.apply(BackendEvent::CommandDone(req, Ok(())));
        f.preview.refresh(&f.store, false);
        assert!(!f.preview.tabs[0].pinned);
        assert!(!f.preview.active_dirty());

        // Editing auto-pins the tab and marks it dirty.
        f.send(Message::Editor(
            req,
            editor::Message::Action(Action::Edit(Edit::Paste(Arc::new("# edited\n".into())))),
        ));
        assert!(f.preview.tabs[0].pinned);
        assert!(f.preview.active_dirty());
        assert!(f.preview.can_save(&f.store));

        // Saving dispatches WriteCompose with exact baseline and clears dirty on Ok(()).
        f.preview.save_active(&f.store);
        let save_cmd = f.rx.try_recv().unwrap();
        let edited = format!("# edited\n{initial}");
        assert_eq!(
            save_cmd.cmd,
            Command::WriteCompose(ComposeWrite {
                project: f.project.clone(),
                path: "/app/compose.yml".into(),
                expected: initial,
                content: edited.clone(),
            })
        );
        assert!(f.preview.busy());
        f.store
            .apply(BackendEvent::CommandDone(save_cmd.id, Ok(())));
        f.preview.refresh(&f.store, false);
        assert!(!f.preview.busy());
        assert!(!f.preview.active_dirty());
        assert_eq!(f.preview.tabs[0].baselines[0], edited);

        // Failed save preserves dirty state so edits are never lost.
        f.send(Message::Editor(
            req,
            editor::Message::Action(Action::Edit(Edit::Paste(Arc::new("# v2\n".into())))),
        ));
        f.preview.save_active(&f.store);
        let fail_cmd = f.rx.try_recv().unwrap();
        f.store.apply(BackendEvent::CommandDone(
            fail_cmd.id,
            Err(dockyard_core::BackendError::Failed("conflict".into())),
        ));
        f.preview.refresh(&f.store, false);
        assert!(f.preview.active_dirty());
        f.send(Message::Editor(req, editor::Message::Undo));
        assert!(!f.preview.active_dirty());

        // Remote Compose Recreate confirms and dispatches Command::RemoteCompose.
        f.preview
            .update_controls(compose::Message::Recreate("api".into()), true, &f.store);
        f.preview
            .update_controls(compose::Message::Confirm, true, &f.store);
        let compose_cmd = f.rx.try_recv().unwrap();
        assert_eq!(
            compose_cmd.cmd,
            Command::RemoteCompose(
                f.project.clone(),
                dockyard_core::RemoteComposeAction::Recreate("api".into()),
            )
        );
        f.store
            .apply(BackendEvent::CommandDone(compose_cmd.id, Ok(())));
        assert_eq!(
            f.preview.refresh(&f.store, false),
            Some(compose::Focus::Service("dev-stack".into(), "api".into()))
        );
    }

    #[test]
    fn hover_works_across_multiple_remote_stacks_and_dismisses_on_switch() {
        use dockyard_editor::{ImageUpdateInfo, ImageUpdateStatus};

        let mut f = fixture();
        let other = f.add_project("other");
        let third = f.add_project("third");

        let answer_yaml = |f: &mut Fixture, req: CommandId, yaml: &str| {
            f.store.apply(BackendEvent::ComposeFiles(
                req,
                vec![ComposeFile {
                    path: "/app/compose.yml".into(),
                    source: Ok(yaml.to_owned()),
                }],
            ));
            f.store.apply(BackendEvent::CommandDone(req, Ok(())));
            f.preview.refresh(&f.store, false);
        };

        // Stack 1 (dev-stack, no top-level `name:` key)
        let _ = f.preview.select(&f.store, &f.project.clone());
        let req1 = f.rx.try_recv().unwrap().id;
        let yaml1 = "services:\n  redis:\n    image: redis:7.4\n";
        answer_yaml(&mut f, req1, yaml1);
        f.send(Message::Pin(0));

        let col1 = "    image: ".len();
        f.send(Message::Editor(
            req1,
            editor::Message::HoverAt { line: 2, col: col1 },
        ));
        f.send(Message::Editor(req1, editor::Message::HoverShow(1)));
        assert!(f.preview.hover_open());
        f.send(Message::Editor(
            req1,
            editor::Message::ImageVersions(
                "redis:7.4".into(),
                Box::new(ImageUpdateInfo {
                    status: ImageUpdateStatus::UpdateAvailable,
                    registry: "docker.io".into(),
                    repository: "redis".into(),
                    current_tag: "7.4".into(),
                    recommended: Some("7.4.3".into()),
                    newer_versions: vec!["7.4.3".into()],
                    all_tags: Vec::new(),
                    closest_version: None,
                    remote_tag: None,
                    note: None,
                }),
            ),
        ));

        // Stack 2 (`other`): switching dismisses stack 1's hover, and hover works on stack 2.
        let _ = f.preview.select(&f.store, &other);
        assert!(!f.preview.hover_open());
        let req2 = f.rx.try_recv().unwrap().id;
        let yaml2 = "services:\n  web:\n    image: nginx:1.27\n";
        answer_yaml(&mut f, req2, yaml2);
        f.send(Message::Pin(1));
        assert!(!f.preview.tabs[0].editor.as_ref().unwrap().hover_open());

        f.send(Message::Editor(
            req2,
            editor::Message::HoverAt { line: 2, col: col1 },
        ));
        f.send(Message::Editor(req2, editor::Message::HoverShow(1)));
        assert!(f.preview.hover_open());

        // Stack 3 (`third`): preview tab also supports hover & dismisses stack 2's hover.
        let _ = f.preview.select(&f.store, &third);
        assert!(!f.preview.hover_open());
        assert!(!f.preview.tabs[1].editor.as_ref().unwrap().hover_open());
        let req3 = f.rx.try_recv().unwrap().id;
        let yaml3 = "services:\n  db:\n    image: postgres:16-alpine\n";
        answer_yaml(&mut f, req3, yaml3);

        f.send(Message::Editor(
            req3,
            editor::Message::HoverAt { line: 2, col: col1 },
        ));
        f.send(Message::Editor(req3, editor::Message::HoverShow(1)));
        assert!(f.preview.hover_open());

        // Switching back to stack 2 dismisses stack 3's hover and lets stack 2 hover again.
        let _ = f.preview.select(&f.store, &other);
        assert!(!f.preview.hover_open());
        assert!(!f.preview.tabs[2].editor.as_ref().unwrap().hover_open());
        f.send(Message::Editor(
            req2,
            editor::Message::HoverAt { line: 2, col: col1 },
        ));
        // `dismiss_hover()` when switching to stack 3 bumped generation from 1 -> 2,
        // and the subsequent `HoverAt` bumped it to 3.
        f.send(Message::Editor(req2, editor::Message::HoverShow(3)));
        assert!(f.preview.hover_open());
    }

    #[test]
    fn remote_env_file_loads_populates_inlays_and_saves_via_write_compose() {
        use iced::widget::text_editor::{Action, Edit};
        let mut f = fixture();
        let _ = f.preview.select(&f.store, &f.project);
        let req = f.rx.try_recv().unwrap().id;
        f.store.apply(BackendEvent::ComposeFiles(
            req,
            vec![
                ComposeFile {
                    path: "/stack/compose.yaml".into(),
                    source: Ok(
                        "services:\n  api:\n    image: app:${TAG}\n    env_file: [stack.env]\n"
                            .into(),
                    ),
                },
                ComposeFile {
                    path: "/stack/stack.env".into(),
                    source: Ok("TAG=1.0.0\n".into()),
                },
            ],
        ));
        f.store.apply(BackendEvent::CommandDone(req, Ok(())));
        f.preview.refresh(&f.store, false);

        let editor = f.preview.tabs[0].editor.as_ref().unwrap();
        assert_eq!(
            editor.tab_names(),
            ["/stack/compose.yaml", "/stack/stack.env"]
        );
        assert!(editor.has_interpolations());

        // Switch to stack.env tab, edit TAG, and save via WriteCompose.
        f.send(Message::Tab(0, 1));
        f.send(Message::Editor(
            req,
            editor::Message::Action(Action::SelectAll),
        ));
        f.send(Message::Editor(
            req,
            editor::Message::Action(Action::Edit(Edit::Paste(Arc::new("TAG=2.0.0\n".into())))),
        ));
        assert!(f.preview.active_dirty());
        assert!(f.preview.can_save(&f.store));

        f.preview.save_active(&f.store);
        let write_env = f.rx.try_recv().unwrap();
        assert_eq!(
            write_env.cmd,
            Command::WriteCompose(ComposeWrite {
                project: f.project.clone(),
                path: "/stack/stack.env".into(),
                expected: "TAG=1.0.0\n".into(),
                content: "TAG=2.0.0\n".into(),
            })
        );
    }
}
