//! Local Dockerfiles are editor tabs, never Compose inputs or stack deletion targets.
use super::{Message, SaveFn, Shell};
use crate::{editor, remote, resource_forms::Notice};
use dockyard_core::TrackedFile;
use dockyard_editor::{Language, language_for_path};
use iced::Task;
use std::{path::PathBuf, sync::Arc};

#[derive(Clone)]
pub(super) struct Opened {
    name: String,
    file: TrackedFile,
}

// Messages may be logged. Never include the contents of a local file.
impl std::fmt::Debug for Opened {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.debug_struct("Opened")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

async fn load(path: PathBuf) -> Result<Opened, String> {
    let path = tokio::fs::canonicalize(path)
        .await
        .map_err(|e| e.to_string())?;
    let name = path
        .to_str()
        .ok_or("Dockerfile path must be UTF-8")?
        .replace(std::path::MAIN_SEPARATOR, "/");
    if language_for_path(&name) != Language::Dockerfile {
        return Err("Choose Dockerfile, Dockerfile.* or *.dockerfile".into());
    }
    if !tokio::fs::metadata(&path)
        .await
        .map_err(|e| e.to_string())?
        .is_file()
    {
        return Err("Choose a regular file".into());
    }
    let source = tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Opened {
        name,
        file: TrackedFile::new(path, source),
    })
}

pub(super) fn pick(directory: Option<PathBuf>) -> Task<Message> {
    Task::perform(
        async move {
            let mut dialog = rfd::AsyncFileDialog::new().set_title("Open Local Dockerfile");
            if let Some(dir) = directory {
                dialog = dialog.set_directory(dir);
            }
            let handle = dialog.pick_file().await?;
            Some(load(handle.path().to_owned()).await)
        },
        Message::PickedDockerfile,
    )
}

impl Shell {
    pub(super) fn opened_dockerfile(&mut self, result: Result<Opened, String>) -> Task<Message> {
        let Opened { name, file } = match result {
            Ok(opened) => opened,
            Err(error) => {
                self.notice = Some(Notice::new(
                    format!("Cannot open Dockerfile · {error}"),
                    true,
                ));
                return Task::none();
            }
        };
        // Recheck after the native picker returns, including inactive SSH projects.
        if self.pending_stack_op.is_some()
            || self
                .remote
                .as_ref()
                .is_some_and(remote::Preview::has_pending_work)
        {
            self.notice = Some(Notice::new(
                "Finish stack operations and save remote edits before opening a local Dockerfile",
                true,
            ));
            return Task::none();
        }
        self.prefer_inspector = false;
        if let Some(editor) = &mut self.editor
            && let Some(index) = editor.select_tab_matching(|n| n == name)
        {
            let select = editor.update(editor::Message::Select(index), &self.store, &self.backend);
            return Task::batch([select.map(Message::Editor), self.focus_editor_task()]);
        }
        let source = file.baseline();
        let save = (!self.fake).then(|| -> SaveFn { Arc::new(move |text| file.save(text)) });
        if let Some(editor) = &mut self.editor {
            let index = editor.add_tab(name, source, &self.store, &self.backend);
            // The embedded example tabs have no save callbacks.
            self.saves.resize(index, None);
        } else {
            self.remote = None;
            self.editor = Some(editor::Editor::local_files(vec![(name, source)], vec![]));
        }
        self.saves.push(save);
        self.focus_editor_task()
    }

    pub(super) fn close_dockerfile(&mut self, name: String) -> Task<Message> {
        let Some(editor) = &mut self.editor else {
            return Task::none();
        };
        if editor.local_dockerfile() != Some(name.as_str()) {
            return Task::none();
        }
        self.saves.remove(editor.active_tab());
        if !editor.remove_active_tab() {
            self.close_local_stack();
        }
        self.focus_editor_task()
    }
}

#[cfg(test)]
mod tests {
    use super::super::Workspace;
    use super::*;
    use dockyard_core::{BackendId, Store};
    use iced::widget::text_editor::{Action, Edit};
    use std::fs;

    fn fixture(filename: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("dockyard-editor-{}-{filename}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join(filename);
        fs::write(&path, "FROM alpine\n").unwrap();
        path
    }

    fn edit(shell: &mut Shell) {
        let _ = shell.update(Message::Editor(editor::Message::Action(Action::Edit(
            Edit::Insert('#'),
        ))));
    }

    fn boot(workspace: Option<Workspace>) -> Shell {
        Shell::boot(
            Store::new(Default::default()),
            BackendId("offline".into()),
            workspace,
            None,
        )
        .0
    }

    #[tokio::test]
    async fn save_updates_baseline_and_conflict_preserves_both_versions() {
        let path = fixture("Dockerfile");
        let mut shell = boot(None);
        let _ = shell.update(Message::PickedDockerfile(Some(load(path.clone()).await)));
        let name = shell
            .editor
            .as_ref()
            .unwrap()
            .local_dockerfile()
            .unwrap()
            .to_owned();
        assert!(shell.controls.is_none());
        for _ in 0..2 {
            edit(&mut shell);
            assert!(shell.search_context().can_save);
            let _ = shell.update(Message::Editor(editor::Message::Save));
            let editor = shell.editor.as_ref().unwrap();
            assert!(!editor.active_dirty());
            assert_eq!(fs::read_to_string(&path).unwrap(), editor.active_text());
        }
        edit(&mut shell);
        let edited = shell.editor.as_ref().unwrap().active_text().to_owned();
        fs::write(&path, "FROM scratch\n").unwrap();
        let _ = shell.opened_dockerfile(load(path.clone()).await);
        let _ = shell.update(Message::Save);
        let editor = shell.editor.as_ref().unwrap();
        assert_eq!(editor.tab_names().len(), 1);
        assert!(editor.active_dirty());
        assert_eq!(editor.active_text(), edited);
        assert_eq!(fs::read_to_string(&path).unwrap(), "FROM scratch\n");
        assert!(
            shell
                .notice
                .as_ref()
                .unwrap()
                .text
                .contains("changed on disk")
        );
        let _ = shell.close_dockerfile(name);
        assert!(shell.editor.is_none());
        assert!(shell.saves.is_empty());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[tokio::test]
    async fn compose_and_dockerfile_saves_stay_aligned_after_close() {
        let path = fixture("Dockerfile.dev");
        let other = fixture("web.dockerfile");
        let mut shell = boot(Some(Workspace::Compose {
            name: "compose.yaml".into(),
            source: "services: {}\n".into(),
            providers: vec![],
            actions: None,
            extra_files: vec![],
            fake: false,
            save: Some(Arc::new(|_| panic!("wrong save target"))),
        }));
        edit(&mut shell);
        let _ = shell.opened_dockerfile(load(path.clone()).await);
        let first = shell.editor.as_ref().unwrap().active_name().to_owned();
        let _ = shell.opened_dockerfile(load(other.clone()).await);
        let _ = shell.update(Message::Editor(editor::Message::Select(1)));
        let _ = shell.close_dockerfile(first);
        edit(&mut shell);
        let _ = shell.update(Message::Save);
        let editor = shell.editor.as_ref().unwrap();
        assert!(editor.tab_dirty(0));
        assert!(!editor.active_dirty());
        assert_eq!(fs::read_to_string(&path).unwrap(), "FROM alpine\n");
        assert!(fs::read_to_string(&other).unwrap().starts_with('#'));
        for p in [path, other] {
            fs::remove_dir_all(p.parent().unwrap()).unwrap();
        }
    }

    #[tokio::test]
    async fn fake_keeps_edits_in_memory_and_invalid_selection_leaves_tab_intact() {
        let path = fixture("Dockerfile.fake");
        let mut shell = boot(None);
        shell.fake = true;
        let _ = shell.opened_dockerfile(load(path.clone()).await);
        edit(&mut shell);
        let _ = shell.update(Message::Save);
        let wrong = path.with_file_name("compose.yaml");
        fs::write(&wrong, "services: {}").unwrap();
        let _ = shell.opened_dockerfile(load(wrong).await);
        assert!(shell.notice.as_ref().unwrap().failed);
        assert!(shell.editor.as_ref().unwrap().active_dirty());
        assert!(shell.active_local_save().is_none());
        assert_eq!(fs::read_to_string(&path).unwrap(), "FROM alpine\n");
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
