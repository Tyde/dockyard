//! An SSH stack preview is separate from the editable local Compose workspace.
use crate::{T, color, editor, shell::DockerActions};
use dockyard_core::{
    Command, CommandEnvelope, CommandId, ConnState, ResourceId, ResourceKind, Store,
};
use dockyard_editor::Provider;
use iced::{
    Element, Fill, Length, Task,
    widget::{column, container, scrollable, text},
};
use std::sync::Arc;

pub(crate) type ProviderFor = fn(String) -> Arc<dyn Provider>;

pub(crate) struct Preview {
    docker: DockerActions,
    provider: ProviderFor,
    current: Option<Project>,
}
struct Project {
    id: ResourceId,
    version: u64,
    request: CommandId,
    pending: bool,
    errors: Vec<String>,
    editor: Option<editor::Editor>,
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

impl Preview {
    pub fn new(docker: DockerActions, provider: ProviderFor) -> Self {
        Self {
            docker,
            provider,
            current: None,
        }
    }
    pub fn visible(&self) -> bool {
        self.current.is_some()
    }
    pub fn can_reload(&self) -> bool {
        self.current.as_ref().is_some_and(|p| !p.pending)
    }

    pub fn reload(&mut self, store: &Store) {
        if self.can_reload()
            && let Some(id) = self.current.as_ref().map(|p| p.id.clone())
        {
            self.select(store, &id);
        }
    }

    pub fn clear(&mut self, store: &Store) {
        if let Some(old) = self.current.take() {
            store.take_compose(old.request);
        }
    }

    pub fn select(&mut self, store: &Store, selected: &ResourceId) {
        let Some(id) = project(store, selected) else {
            self.clear(store);
            return;
        };
        if selected != &id
            && self
                .current
                .as_ref()
                .is_some_and(|p| p.id == id && store.first_seen_version(&id) == Some(p.version))
        {
            return;
        }
        self.clear(store);
        let Some(version) = store.first_seen_version(&id) else {
            return;
        };
        if !matches!(
            store.connection(&id.backend),
            Some(ConnState::Connected { .. })
        ) {
            return;
        }
        let request = crate::next_command_id();
        store.watch_compose(request);
        let mut errors = vec![];
        if let Err(e) = self.docker.commands.try_send(CommandEnvelope {
            id: request,
            cmd: Command::ReadCompose(id.clone()),
        }) {
            store.take_compose(request);
            errors.push(format!("Could not request Compose files · {e}"));
        }
        self.current = Some(Project {
            id,
            version,
            request,
            pending: errors.is_empty(),
            errors,
            editor: None,
        });
    }

    pub fn refresh(&mut self, store: &Store, resources: bool) {
        let Some(p) = &mut self.current else { return };
        if store.first_seen_version(&p.id) != Some(p.version)
            || !matches!(
                store.connection(&p.id.backend),
                Some(ConnState::Connected { .. })
            )
        {
            self.clear(store);
            return;
        }
        if p.pending
            && let Some(result) = store.command_result(p.request)
        {
            p.pending = false;
            let files = store.take_compose(p.request);
            if let Err(error) = result {
                p.errors.push(error.to_string());
                return;
            }
            let mut sources = vec![];
            for file in files {
                match file.source {
                    Ok(source) => sources.push((file.path, source)),
                    Err(error) => p.errors.push(format!("{} · {error}", file.path)),
                }
            }
            if !sources.is_empty() {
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

    pub fn update(
        &mut self,
        id: CommandId,
        msg: editor::Message,
        store: &Store,
    ) -> (Option<ResourceId>, Task<editor::Message>) {
        if let Some(p) = &mut self.current
            && p.request == id
            && let Some(editor) = &mut p.editor
        {
            if let editor::Message::Inspect(target) = msg {
                return (Some(target), Task::none());
            }
            return (None, editor.update(msg, store, &p.id.backend));
        }
        (None, Task::none())
    }

    pub fn view(&self) -> Option<(CommandId, Element<'_, editor::Message>)> {
        let p = self.current.as_ref()?;
        let mut panel = column![].width(Length::FillPortion(2)).height(Fill);
        let mut header = column![
            text(format!("{}  ·  Remote Compose  ·  Read only", p.id.key))
                .size(T.fonts.ui_size)
                .color(color(T.text.primary))
        ]
        .spacing(T.sizes.unit);
        if p.pending {
            header = header.push(text("Loading Compose files…").size(T.fonts.log_size));
        }
        if !p.errors.is_empty() {
            header = header
                .push(
                    text(p.errors.join("\n"))
                        .size(T.fonts.log_size)
                        .color(color(T.text.error)),
                )
                .push(text("Choose Reload YAML to retry.").size(T.fonts.log_size));
        }
        panel = panel.push(
            container(scrollable(header))
                .max_height(T.sizes.logs_height / 2.)
                .padding(T.sizes.unit * 2.)
                .width(Fill)
                .style(|_| container::Style::default().background(color(T.bg.panel))),
        );
        if let Some(editor) = &p.editor {
            panel = panel.push(editor.view());
        }
        Some((p.request, panel.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendEvent, ComposeFile, FakeBackend};
    use tokio::sync::mpsc;

    #[test]
    fn child_selection_keeps_tabs_and_late_files_cannot_replace_the_latest_request() {
        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        store.apply(BackendEvent::Connection(
            backend.clone(),
            fake.data().connection.clone(),
        ));
        for s in &fake.data().resources {
            store.apply(BackendEvent::Upsert(s.clone()));
        }
        let project = store
            .by_kind(&backend, ResourceKind::ComposeProject)
            .remove(0);
        let service = store.children(&project).remove(0);
        let container = store.children(&service).remove(0);
        let (commands, mut rx) = mpsc::channel(4);
        let mut preview = Preview::new(
            DockerActions {
                commands,
                endpoint: "ssh://fixture".into(),
                fake: true,
            },
            |name| Arc::new(dockyard_compose::Services::new(Some(name), None)),
        );
        preview.select(&store, &container);
        let first = rx.try_recv().unwrap();
        assert_eq!(first.cmd, Command::ReadCompose(project.clone()));
        preview.select(&store, &project);
        let second = rx.try_recv().unwrap();
        store.apply(BackendEvent::ComposeFiles(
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
        store.apply(BackendEvent::ComposeFiles(first.id, vec![]));
        store.apply(BackendEvent::CommandDone(second.id, Ok(())));
        preview.refresh(&store, false);
        preview.select(&store, &service);
        assert!(rx.try_recv().is_err());
        let current = preview.current.as_ref().unwrap();
        assert!(current.editor.is_some());
        assert_eq!(current.errors, ["/app/other.yml · Missing"]);
        assert!(preview.view().is_some());
        assert!(preview.can_reload());
        preview.reload(&store);
        assert_eq!(
            rx.try_recv().unwrap().cmd,
            Command::ReadCompose(project.clone())
        );
        assert!(!preview.can_reload());
        preview.reload(&store);
        assert!(rx.try_recv().is_err());
        store.apply(BackendEvent::Removed(project));
        preview.refresh(&store, true);
        assert!(!preview.visible());
    }
}
