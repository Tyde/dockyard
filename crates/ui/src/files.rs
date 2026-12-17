//! Read-only modal browser for files inside a container.
//!
//! The browser only ever dispatches [`Command::ListContainerDir`] and
//! [`Command::ReadContainerFile`] through [`DockerActions`]. Responses arrive through
//! the store's container-files inbox after the matching `CommandDone` wakes the shell.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{
    T, color, font_code, font_code_medium, font_ui_medium, font_ui_semibold, ghost_button_style,
    h_divider, link_button_style, secondary_button_style, shell::DockerActions, tooltip_box,
};
use dockyard_core::{
    Command, CommandEnvelope, CommandId, ContainerEntry, ContainerEntryKind, ContainerFile,
    ContainerFilesResponse, ContainerListing, ResourceId, Store,
};
use iced::advanced::widget::{Operation, Tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, overlay, renderer};
use iced::widget::{Space, button, column, container, mouse_area, row, scrollable, text, tooltip};
use iced::{
    Alignment, Element, Event, Fill, Length, Rectangle, Size, Task, Vector, clipboard, mouse,
};

const U: f32 = T.sizes.unit;
const PREVIEW_LIMIT: usize = 64 * 1024;
const TRUNCATED_LISTING_LABEL: &str = "Listing truncated";
const HEADER_H: f32 = U * 11.0;
const BREADCRUMB_H: f32 = U * 9.0;
const FOOTER_H: f32 = U * 9.0;
const PREVIEW_HEADER_H: f32 = U * 9.5;
const BODY_DIVIDERS: f32 = 3.0;
const CHROME_H: f32 = HEADER_H + BREADCRUMB_H + FOOTER_H + BODY_DIVIDERS;

static NEXT_BROWSER_TOKEN: AtomicU64 = AtomicU64::new(1);
static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Up,
    Refresh,
    Navigate(String),
    OpenEntry(ContainerEntry),
    MoveSelection(isize),
    Activate,
    Copy,
    Attach,
    Download,
    DownloadDone {
        token: u64,
        outcome: Result<Option<String>, String>,
    },
    Close,
    Noop,
}

#[derive(Clone, Debug)]
struct Notice {
    text: String,
    error: bool,
}

pub(crate) struct Browser {
    docker: DockerActions,
    token: u64,
    container: ResourceId,
    name: String,
    path: String,
    entries: Vec<ContainerEntry>,
    active: Option<usize>,
    listing_loading: bool,
    listing_error: Option<String>,
    listing_truncated: bool,
    listing_note: Option<String>,
    selected_path: Option<String>,
    selected_name: Option<String>,
    file_loading: bool,
    file_error: Option<String>,
    file: Option<ContainerFile>,
    notice: Option<Notice>,
    listing_request: Option<CommandId>,
    file_request: Option<CommandId>,
    download_pending: bool,
}

impl Browser {
    pub(crate) fn open(
        store: &Store,
        docker: DockerActions,
        container: ResourceId,
        name: String,
    ) -> Self {
        let mut browser = Self {
            docker,
            token: NEXT_BROWSER_TOKEN.fetch_add(1, Ordering::Relaxed),
            container,
            name,
            path: "/".to_owned(),
            entries: Vec::new(),
            active: None,
            listing_loading: false,
            listing_error: None,
            listing_truncated: false,
            listing_note: None,
            selected_path: None,
            selected_name: None,
            file_loading: false,
            file_error: None,
            file: None,
            notice: None,
            listing_request: None,
            file_request: None,
            download_pending: false,
        };
        browser.request_listing(store, "/".to_owned(), false);
        browser
    }

    pub(crate) fn container_id(&self) -> &ResourceId {
        &self.container
    }

    #[cfg(test)]
    pub(crate) fn token(&self) -> u64 {
        self.token
    }

    #[cfg(test)]
    pub(crate) fn active_index(&self) -> Option<usize> {
        self.active
    }

    #[cfg(test)]
    pub(crate) fn notice_text(&self) -> Option<&str> {
        self.notice.as_ref().map(|notice| notice.text.as_str())
    }

    #[cfg(test)]
    pub(crate) fn notice_is_error(&self) -> bool {
        self.notice.as_ref().is_some_and(|notice| notice.error)
    }

    #[cfg(test)]
    pub(crate) fn download_pending(&self) -> bool {
        self.download_pending
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    #[cfg(test)]
    pub(crate) fn entries(&self) -> &[ContainerEntry] {
        &self.entries
    }

    #[cfg(test)]
    pub(crate) fn listing_loading(&self) -> bool {
        self.listing_loading
    }

    #[cfg(test)]
    pub(crate) fn listing_error(&self) -> Option<&str> {
        self.listing_error.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn listing_request(&self) -> Option<CommandId> {
        self.listing_request
    }

    #[cfg(test)]
    pub(crate) fn listing_truncated(&self) -> bool {
        self.listing_truncated
    }

    #[cfg(test)]
    pub(crate) fn listing_note(&self) -> Option<&str> {
        self.listing_note.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn file_request(&self) -> Option<CommandId> {
        self.file_request
    }

    #[cfg(test)]
    pub(crate) fn selected_path(&self) -> Option<&str> {
        self.selected_path.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn selected_name(&self) -> Option<&str> {
        self.selected_name.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn file(&self) -> Option<&ContainerFile> {
        self.file.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn file_error(&self) -> Option<&str> {
        self.file_error.as_deref()
    }

    pub(crate) fn cancel(&self, store: &Store) {
        if let Some(id) = self.listing_request {
            store.forget_container_files(id);
        }
        if let Some(id) = self.file_request {
            store.forget_container_files(id);
        }
    }

    pub(crate) fn refresh(&mut self, store: &Store) {
        if let Some(id) = self.listing_request
            && let Some(result) = store.command_result(id)
        {
            self.listing_request = None;
            match result {
                Ok(()) => match store.take_container_files(id) {
                    Some(ContainerFilesResponse::Listing(listing)) => {
                        self.apply_listing(store, listing)
                    }
                    Some(ContainerFilesResponse::File(_)) => {
                        self.listing_loading = false;
                        self.listing_error =
                            Some("Unexpected file response for a directory listing".into());
                    }
                    None => {
                        self.listing_loading = false;
                        self.listing_error = Some("No directory listing was returned".into());
                    }
                },
                Err(error) => {
                    store.forget_container_files(id);
                    self.listing_loading = false;
                    self.listing_error = Some(error.to_string());
                }
            }
        }
        if let Some(id) = self.file_request
            && let Some(result) = store.command_result(id)
        {
            self.file_request = None;
            match result {
                Ok(()) => match store.take_container_files(id) {
                    Some(ContainerFilesResponse::File(file)) => {
                        self.file_loading = false;
                        self.file_error = None;
                        self.file = Some(file);
                    }
                    Some(ContainerFilesResponse::Listing(_)) => {
                        self.file_loading = false;
                        self.file_error =
                            Some("Unexpected listing response for a file read".into());
                    }
                    None => {
                        self.file_loading = false;
                        self.file_error = Some("No file contents were returned".into());
                    }
                },
                Err(error) => {
                    store.forget_container_files(id);
                    self.file_loading = false;
                    self.file_error = Some(error.to_string());
                }
            }
        }
    }

    pub(crate) fn update(&mut self, message: Message, store: &Store) -> Task<Message> {
        match message {
            Message::Up => {
                if self.path != "/" {
                    let parent = parent_path(&self.path);
                    self.request_listing(store, parent, true);
                }
                Task::none()
            }
            Message::Refresh => {
                let path = self.path.clone();
                self.request_listing(store, path, false);
                Task::none()
            }
            Message::Navigate(path) => {
                self.request_listing(store, path, true);
                Task::none()
            }
            Message::OpenEntry(entry) => {
                if let Some(index) = self.entries.iter().position(|candidate| {
                    candidate.kind == entry.kind
                        && candidate.name == entry.name
                        && self.entry_path(candidate) == self.entry_path(&entry)
                }) {
                    self.active = Some(index);
                }
                self.activate_entry(store, &entry);
                Task::none()
            }
            Message::MoveSelection(delta) => {
                self.move_selection(delta);
                Task::none()
            }
            Message::Activate => {
                self.activate_selected(store);
                Task::none()
            }
            Message::Attach => Task::none(),
            Message::Copy => {
                if !self.copy_enabled() {
                    return Task::none();
                }
                if let Some(text) = self.selected_text().map(str::to_owned) {
                    self.notice = Some(Notice {
                        text: "Copied file contents".into(),
                        error: false,
                    });
                    return clipboard::write(text);
                }
                Task::none()
            }
            Message::Download => {
                if !self.can_download() {
                    return Task::none();
                }
                let Some(file) = &self.file else {
                    return Task::none();
                };
                let raw_name = self
                    .selected_name
                    .clone()
                    .filter(|name| !name.is_empty())
                    .or_else(|| {
                        self.selected_path.as_deref().and_then(|path| {
                            path.rsplit('/')
                                .find(|part| !part.is_empty())
                                .map(str::to_owned)
                        })
                    })
                    .unwrap_or_else(|| "container-file".into());
                let file_name = sanitize_download_name(&raw_name);
                let bytes = file.bytes.clone();
                let token = self.token;
                self.download_pending = true;
                self.notice = None;
                Task::perform(save_to_chosen_path(file_name, bytes), move |outcome| {
                    Message::DownloadDone { token, outcome }
                })
            }
            Message::DownloadDone { token, outcome } => {
                if token != self.token {
                    return Task::none();
                }
                self.download_pending = false;
                match outcome {
                    Ok(Some(path)) => {
                        self.notice = Some(Notice {
                            text: format!("Saved to {path}"),
                            error: false,
                        });
                    }
                    Ok(None) => {}
                    Err(error) => {
                        self.notice = Some(Notice {
                            text: error,
                            error: true,
                        });
                    }
                }
                Task::none()
            }
            Message::Close => {
                self.cancel(store);
                Task::none()
            }
            Message::Noop => Task::none(),
        }
    }

    fn apply_listing(&mut self, store: &Store, listing: ContainerListing) {
        self.listing_loading = false;
        self.listing_error = None;
        self.listing_truncated = listing.truncated;
        self.listing_note = listing.note;
        if !listing.path.is_empty() {
            self.path = normalize_path(&listing.path);
        }
        self.entries = listing.entries;
        self.reconcile_preview(store);
        if let Some(selected) = &self.selected_path {
            self.active = self.entries.iter().position(|entry| {
                entry.kind == ContainerEntryKind::File && self.entry_path(entry) == *selected
            });
        } else if self.entries.is_empty() {
            self.active = None;
        } else {
            self.active = Some(self.active.unwrap_or(0).min(self.entries.len() - 1));
        }
    }

    fn reconcile_preview(&mut self, store: &Store) {
        let Some(selected) = &self.selected_path else {
            return;
        };
        let still_listed = self.entries.iter().any(|entry| {
            entry.kind == ContainerEntryKind::File && self.entry_path(entry) == *selected
        });
        if !still_listed {
            if let Some(previous) = self.file_request.take() {
                store.forget_container_files(previous);
            }
            self.selected_path = None;
            self.selected_name = None;
            self.file_loading = false;
            self.file_error = None;
            self.file = None;
            self.notice = None;
        }
    }

    fn activate_entry(&mut self, store: &Store, entry: &ContainerEntry) {
        match entry.kind {
            ContainerEntryKind::Directory => {
                let path = self.entry_path(entry);
                self.request_listing(store, path, true);
            }
            ContainerEntryKind::File => self.request_file(store, entry),
            ContainerEntryKind::Symlink | ContainerEntryKind::Other => {}
        }
    }

    fn activate_selected(&mut self, store: &Store) {
        if let Some(entry) = self
            .active
            .and_then(|index| self.entries.get(index))
            .cloned()
        {
            self.activate_entry(store, &entry);
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if self.entries.is_empty() {
            self.active = None;
            return;
        }
        let len = self.entries.len();
        let current = self.active.unwrap_or(0).min(len - 1) as isize;
        self.active = Some((current + delta).rem_euclid(len as isize) as usize);
    }

    fn request_listing(&mut self, store: &Store, path: String, clear_file: bool) {
        let path = normalize_path(&path);
        if let Some(previous) = self.listing_request.take() {
            store.forget_container_files(previous);
        }
        if clear_file {
            if let Some(previous) = self.file_request.take() {
                store.forget_container_files(previous);
            }
            self.active = None;
            self.selected_path = None;
            self.selected_name = None;
            self.file_loading = false;
            self.file_error = None;
            self.file = None;
        }
        self.path = path.clone();
        self.entries.clear();
        self.listing_truncated = false;
        self.listing_note = None;
        self.listing_error = None;
        self.notice = None;
        self.listing_loading = true;
        let id = crate::next_command_id();
        store.watch_container_files(id);
        match self.docker.commands.try_send(CommandEnvelope {
            id,
            cmd: Command::ListContainerDir(self.container.clone(), path),
        }) {
            Ok(()) => self.listing_request = Some(id),
            Err(error) => {
                store.forget_container_files(id);
                self.listing_loading = false;
                self.listing_error = Some(format!("Could not send request · {error}"));
            }
        }
    }

    fn request_file(&mut self, store: &Store, entry: &ContainerEntry) {
        let path = self.entry_path(entry);
        if let Some(previous) = self.file_request.take() {
            store.forget_container_files(previous);
        }
        let name = if entry.name.is_empty() {
            path.rsplit('/')
                .find(|part| !part.is_empty())
                .unwrap_or("file")
                .to_owned()
        } else {
            entry.name.clone()
        };
        self.selected_path = Some(path.clone());
        self.selected_name = Some(name);
        self.file_loading = true;
        self.file_error = None;
        self.file = None;
        self.notice = None;
        let id = crate::next_command_id();
        store.watch_container_files(id);
        match self.docker.commands.try_send(CommandEnvelope {
            id,
            cmd: Command::ReadContainerFile(self.container.clone(), path),
        }) {
            Ok(()) => self.file_request = Some(id),
            Err(error) => {
                store.forget_container_files(id);
                self.file_loading = false;
                self.file_error = Some(format!("Could not send request · {error}"));
            }
        }
    }

    fn entry_path(&self, entry: &ContainerEntry) -> String {
        if entry.path.starts_with('/') {
            normalize_path(&entry.path)
        } else if entry.path.is_empty() {
            normalize_path(&format!("{}/{}", self.path, entry.name))
        } else {
            normalize_path(&format!("{}/{}", self.path, entry.path))
        }
    }

    pub(crate) fn attachment(&self) -> Option<(ResourceId, String, String)> {
        let (label, raw) = if let Some(path) = &self.selected_path {
            let value = self.selected_text()?;
            (format!("{} · container file", path), value.to_owned())
        } else {
            if self.listing_loading || self.listing_error.is_some() {
                return None;
            }
            (
                format!("{} · container directory", self.path),
                self.entries
                    .iter()
                    .take(200)
                    .map(|e| e.name.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        };
        let clean: String = raw
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
            .take(8192)
            .collect();
        Some((self.container.clone(), label, clean))
    }

    fn selected_text(&self) -> Option<&str> {
        if self.file_loading {
            return None;
        }
        self.file
            .as_ref()
            .and_then(|file| decoded_text(&file.bytes, file.truncated))
    }

    fn copy_enabled(&self) -> bool {
        !self.file_loading
            && self.file.as_ref().is_some_and(|file| !file.truncated)
            && self.selected_text().is_some()
    }

    fn can_download(&self) -> bool {
        !self.file_loading
            && !self.download_pending
            && self.file.as_ref().is_some_and(|file| !file.truncated)
    }

    fn shows_empty_directory(&self) -> bool {
        !self.listing_loading
            && self.listing_error.is_none()
            && self.entries.is_empty()
            && !self.listing_truncated
            && self.listing_note.is_none()
    }

    pub(crate) fn view(&self, viewport: Size) -> Element<'_, Message> {
        let metrics = modal_layout(viewport);

        let title = text(format!("Files · {}", self.name))
            .size(T.fonts.ui_size + 1.0)
            .font(font_ui_semibold())
            .color(color(T.text.primary))
            .wrapping(text::Wrapping::None)
            .width(Fill);
        let badge = container(
            text("Read-only")
                .size(10.5)
                .font(font_ui_medium())
                .color(color(T.text.secondary)),
        )
        .padding([U * 0.25, U * 1.25])
        .style(|_| container::Style {
            background: Some(color(T.bg.hover).into()),
            border: iced::border::rounded(U),
            ..Default::default()
        });
        let up_enabled = self.path != "/";
        let up = tooltip(
            button(text("↑").size(T.fonts.ui_size + 1.0))
                .padding([U * 0.5, U * 1.25])
                .style(ghost_button_style(false))
                .on_press_maybe(up_enabled.then_some(Message::Up)),
            tooltip_box("Up one directory"),
            tooltip::Position::Bottom,
        );
        let refresh = tooltip(
            button(text("Refresh").size(T.fonts.log_size))
                .padding([U * 0.5, U * 1.5])
                .style(ghost_button_style(false))
                .on_press(Message::Refresh),
            tooltip_box("Reload this directory"),
            tooltip::Position::Bottom,
        );
        let close = tooltip(
            button(text("×").size(T.fonts.ui_size + 1.0))
                .padding([U * 0.5, U * 1.25])
                .style(ghost_button_style(false))
                .on_press(Message::Close),
            tooltip_box("Close (Esc)"),
            tooltip::Position::Bottom,
        );
        let header = container(
            row![
                title,
                badge,
                up,
                refresh,
                button(text("Attach to Assistant").size(T.fonts.log_size))
                    .on_press_maybe(self.attachment().is_some().then_some(Message::Attach))
                    .style(secondary_button_style),
                close
            ]
            .spacing(U * 1.0)
            .align_y(Alignment::Center)
            .width(Fill),
        )
        .padding([0.0, U * 2.5])
        .height(HEADER_H)
        .align_y(Alignment::Center)
        .width(Fill)
        .clip(true)
        .style(panel_style);

        let breadcrumb = self.breadcrumb();
        let list = self.list_view();
        let preview = self.preview_view();
        let body: Element<'_, Message> = if metrics.wide {
            let divider = container(Space::new())
                .width(1.0)
                .height(Fill)
                .style(|_| container::Style::default().background(color(T.border.divider)));
            container(
                row![
                    container(list).width(Length::FillPortion(5)).height(Fill),
                    divider,
                    container(preview)
                        .width(Length::FillPortion(6))
                        .height(Fill),
                ]
                .height(Fill)
                .width(Fill),
            )
            .height(metrics.body_h)
            .width(Fill)
            .into()
        } else {
            container(
                column![
                    container(list).height(metrics.list_h).width(Fill),
                    h_divider(),
                    container(preview).height(metrics.preview_h).width(Fill),
                ]
                .width(Fill),
            )
            .height(metrics.body_h)
            .width(Fill)
            .into()
        };

        let footer = self.footer();
        let card = mouse_area(
            container(
                column![
                    header,
                    h_divider(),
                    breadcrumb,
                    h_divider(),
                    body,
                    h_divider(),
                    footer,
                ]
                .width(Fill),
            )
            .width(metrics.card_w)
            .height(metrics.card_h)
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
                    offset: iced::Vector::new(0., 8.),
                    blur_radius: 24.,
                },
                ..Default::default()
            }),
        )
        .on_press(Message::Noop)
        .on_right_press(Message::Noop)
        .on_middle_press(Message::Noop)
        .on_release(Message::Noop)
        .on_right_release(Message::Noop)
        .on_middle_release(Message::Noop)
        .on_scroll(|_| Message::Noop)
        .interaction(mouse::Interaction::Idle);

        let backdrop = mouse_area(container(card).center(Fill).style(|_| container::Style {
            background: Some(iced::Color::from_rgba(0., 0., 0., 0.55).into()),
            ..Default::default()
        }))
        .on_press(Message::Close)
        .on_right_press(Message::Noop)
        .on_middle_press(Message::Noop)
        .on_release(Message::Noop)
        .on_right_release(Message::Noop)
        .on_middle_release(Message::Noop)
        .on_scroll(|_| Message::Noop)
        .interaction(mouse::Interaction::Idle);
        pointer_shield(backdrop)
    }

    fn breadcrumb(&self) -> Element<'_, Message> {
        let normalized = normalize_path(&self.path);
        let mut crumbs = row![].spacing(U * 0.25).align_y(Alignment::Center);
        crumbs = crumbs.push(
            button(text("/").size(T.fonts.log_size).font(font_code()))
                .padding([U * 0.25, U * 0.75])
                .style(link_button_style(T.text.link_on_panel))
                .on_press(Message::Navigate("/".into())),
        );
        let mut current = String::new();
        for part in normalized.split('/').filter(|part| !part.is_empty()) {
            current.push('/');
            current.push_str(part);
            crumbs = crumbs.push(text("›").size(T.fonts.log_size).color(color(T.text.muted)));
            crumbs = crumbs.push(
                button(
                    text(part.to_owned())
                        .size(T.fonts.log_size)
                        .font(font_code()),
                )
                .padding([U * 0.25, U * 0.75])
                .style(link_button_style(T.text.link_on_panel))
                .on_press(Message::Navigate(current.clone())),
            );
        }
        container(
            scrollable(crumbs)
                .direction(scrollable::Direction::Horizontal(Default::default()))
                .width(Fill)
                .height(Fill),
        )
        .padding([0.0, U * 2.0])
        .height(BREADCRUMB_H)
        .align_y(Alignment::Center)
        .width(Fill)
        .clip(true)
        .style(panel_style)
        .into()
    }

    fn list_view(&self) -> Element<'_, Message> {
        let content: Element<'_, Message> = if self.listing_loading {
            container(
                text("Loading directory…")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            )
            .padding(U * 4.0)
            .width(Fill)
            .into()
        } else if let Some(error) = &self.listing_error {
            let body = column![
                text("Could not list directory")
                    .size(T.fonts.log_size)
                    .font(font_ui_medium())
                    .color(color(T.text.error)),
                text(error.clone())
                    .size(T.fonts.log_size)
                    .font(font_code())
                    .color(color(T.text.error))
                    .wrapping(text::Wrapping::WordOrGlyph)
                    .width(Fill),
            ]
            .spacing(U * 1.0)
            .width(Fill);
            scrollable(container(body).padding(U * 2.5).width(Fill))
                .width(Fill)
                .height(Fill)
                .into()
        } else if self.shows_empty_directory() {
            container(
                text("Empty directory")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            )
            .padding(U * 4.0)
            .width(Fill)
            .into()
        } else {
            let mut list = column![]
                .spacing(U * 0.25)
                .width(Fill)
                .padding([U * 0.75, U * 0.75]);
            if self.listing_truncated || self.listing_note.is_some() {
                let banner = self
                    .listing_note
                    .as_deref()
                    .unwrap_or(TRUNCATED_LISTING_LABEL);
                list = list.push(
                    container(
                        text(banner)
                            .size(11.0)
                            .color(color(T.text.warn_card_title))
                            .wrapping(text::Wrapping::WordOrGlyph)
                            .width(Fill),
                    )
                    .padding([U * 0.5, U * 1.0])
                    .width(Fill)
                    .style(|_| container::Style {
                        background: Some(color(T.bg.warn).into()),
                        border: iced::border::rounded(U),
                        ..Default::default()
                    }),
                );
            }
            if self.entries.is_empty() {
                list = list.push(
                    container(
                        text("No entries returned")
                            .size(T.fonts.log_size)
                            .color(color(T.text.muted)),
                    )
                    .padding(U * 2.0)
                    .width(Fill),
                );
            }
            for (index, entry) in self.entries.iter().enumerate() {
                list = list.push(self.entry_row(index, entry));
            }
            scrollable(list).width(Fill).height(Fill).into()
        };
        container(content)
            .width(Fill)
            .height(Fill)
            .style(|_| container::Style {
                background: Some(color(T.bg.editor).into()),
                ..Default::default()
            })
            .into()
    }

    fn entry_row<'a>(&'a self, index: usize, entry: &'a ContainerEntry) -> Element<'a, Message> {
        let selected = self.active == Some(index);
        match entry.kind {
            ContainerEntryKind::Directory => {
                let content: Element<'_, Message> = row![
                    container(
                        text("▸")
                            .size(T.fonts.log_size)
                            .font(font_code())
                            .color(color(T.text.link_on_panel)),
                    )
                    .width(U * 3.5),
                    text(format!("{}/", entry.name))
                        .size(T.fonts.log_size)
                        .font(font_ui_medium())
                        .color(color(T.text.primary))
                        .wrapping(text::Wrapping::WordOrGlyph)
                        .width(Fill),
                ]
                .spacing(U * 0.5)
                .align_y(Alignment::Center)
                .width(Fill)
                .into();
                wrap_row(content, Some(Message::OpenEntry(entry.clone())), selected)
            }
            ContainerEntryKind::File => {
                let content: Element<'_, Message> = row![
                    container(
                        text("·")
                            .size(T.fonts.log_size)
                            .font(font_code())
                            .color(color(T.text.secondary)),
                    )
                    .width(U * 3.5),
                    text(entry.name.clone())
                        .size(T.fonts.log_size)
                        .color(color(T.text.primary))
                        .wrapping(text::Wrapping::WordOrGlyph)
                        .width(Fill),
                    text(format_size(entry.size))
                        .size(11.0)
                        .font(font_code())
                        .color(color(T.text.secondary)),
                ]
                .spacing(U * 0.5)
                .align_y(Alignment::Center)
                .width(Fill)
                .into();
                wrap_row(content, Some(Message::OpenEntry(entry.clone())), selected)
            }
            ContainerEntryKind::Symlink => {
                let label = match &entry.link_target {
                    Some(target) if !target.is_empty() => {
                        format!("{} → {target}", entry.name)
                    }
                    _ => format!("{} → (unknown target)", entry.name),
                };
                let content: Element<'_, Message> = row![
                    container(
                        text("↪")
                            .size(T.fonts.log_size)
                            .font(font_code())
                            .color(color(T.text.muted)),
                    )
                    .width(U * 3.5),
                    text(label)
                        .size(T.fonts.log_size)
                        .color(color(T.text.secondary))
                        .wrapping(text::Wrapping::WordOrGlyph)
                        .width(Fill),
                ]
                .spacing(U * 0.5)
                .align_y(Alignment::Center)
                .width(Fill)
                .into();
                tooltip(
                    wrap_row(content, None, false),
                    tooltip_box("Symbolic link · target shown, not followed or navigable"),
                    tooltip::Position::Top,
                )
                .into()
            }
            ContainerEntryKind::Other => {
                let content: Element<'_, Message> = row![
                    container(
                        text("•")
                            .size(T.fonts.log_size)
                            .font(font_code())
                            .color(color(T.text.muted)),
                    )
                    .width(U * 3.5),
                    text(format!("{} · other", entry.name))
                        .size(T.fonts.log_size)
                        .color(color(T.text.secondary))
                        .wrapping(text::Wrapping::WordOrGlyph)
                        .width(Fill),
                ]
                .spacing(U * 0.5)
                .align_y(Alignment::Center)
                .width(Fill)
                .into();
                tooltip(
                    wrap_row(content, None, false),
                    tooltip_box("Special file · not navigable"),
                    tooltip::Position::Top,
                )
                .into()
            }
        }
    }

    fn preview_view(&self) -> Element<'_, Message> {
        let has_file = self.selected_path.is_some();
        let title_font = if has_file {
            font_code_medium()
        } else {
            font_ui_medium()
        };
        let title_color = if has_file {
            T.text.primary
        } else {
            T.text.secondary
        };
        let title = text(
            self.selected_path
                .clone()
                .unwrap_or_else(|| "Preview".into()),
        )
        .size(T.fonts.log_size)
        .font(title_font)
        .color(color(title_color))
        .wrapping(text::Wrapping::None)
        .width(Fill);
        let size = self.file.as_ref().map(|file| {
            text(format_size(file.size))
                .size(11.0)
                .font(font_code())
                .color(color(T.text.muted))
        });
        let copy_enabled = self.copy_enabled();
        let copy = button(text("Copy").size(11.0).font(font_ui_medium()))
            .padding([U * 0.5, U * 1.25])
            .style(secondary_button_style)
            .on_press_maybe(copy_enabled.then_some(Message::Copy));
        let download = button(text("Download…").size(11.0).font(font_ui_medium()))
            .padding([U * 0.5, U * 1.25])
            .style(secondary_button_style)
            .on_press_maybe(self.can_download().then_some(Message::Download));
        let header = container(
            row![title, size, copy, download]
                .spacing(U * 1.25)
                .align_y(Alignment::Center)
                .width(Fill),
        )
        .padding([0.0, U * 2.0])
        .height(PREVIEW_HEADER_H)
        .align_y(Alignment::Center)
        .width(Fill)
        .clip(true)
        .style(panel_style);

        let content: Element<'_, Message> = if self.selected_path.is_none() {
            container(
                text("Select a file to preview")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            )
            .padding(U * 3.0)
            .width(Fill)
            .height(Fill)
            .into()
        } else if self.file_loading {
            container(
                text("Reading file…")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            )
            .padding(U * 3.0)
            .width(Fill)
            .height(Fill)
            .into()
        } else if let Some(error) = &self.file_error {
            let body = column![
                text("Could not read file")
                    .size(T.fonts.log_size)
                    .font(font_ui_medium())
                    .color(color(T.text.error)),
                text(error.clone())
                    .size(T.fonts.log_size)
                    .font(font_code())
                    .color(color(T.text.error))
                    .wrapping(text::Wrapping::WordOrGlyph)
                    .width(Fill),
            ]
            .spacing(U * 1.0)
            .width(Fill);
            scrollable(container(body).padding(U * 2.5).width(Fill))
                .width(Fill)
                .height(Fill)
                .into()
        } else if let Some(file) = &self.file {
            let mut body = column![].spacing(U * 1.0).width(Fill).height(Fill);
            if file.truncated {
                body = body.push(note(
                    "Response truncated at 4 MiB · copy and download unavailable",
                ));
            }
            if let Some(text_value) = self.selected_text() {
                let (preview, display_truncated) = preview_slice(text_value);
                if display_truncated {
                    body = body.push(note("Preview truncated at 64 KiB"));
                }
                if preview.is_empty() {
                    let label = if file.truncated {
                        "No complete UTF-8 text in the truncated prefix"
                    } else {
                        "Empty file"
                    };
                    body = body.push(
                        text(label)
                            .size(T.fonts.log_size)
                            .color(color(T.text.muted)),
                    );
                } else {
                    let text_box = container(
                        text(preview.to_owned())
                            .size(T.fonts.log_size)
                            .font(font_code())
                            .color(color(T.text.editor))
                            .wrapping(text::Wrapping::WordOrGlyph),
                    )
                    .padding(U * 1.5)
                    .width(Fill);
                    body = body.push(scrollable(text_box).width(Fill).height(Fill));
                }
            } else {
                body = body.push(
                    container(
                        text("Binary or non-UTF-8 file · preview unavailable")
                            .size(T.fonts.log_size)
                            .color(color(T.text.secondary))
                            .wrapping(text::Wrapping::WordOrGlyph)
                            .width(Fill),
                    )
                    .padding(U * 2.5)
                    .width(Fill),
                );
            }
            container(body)
                .padding(U * 1.5)
                .width(Fill)
                .height(Fill)
                .into()
        } else {
            container(Space::new()).width(Fill).height(Fill).into()
        };

        container(
            column![
                header,
                h_divider(),
                container(content)
                    .width(Fill)
                    .height(Fill)
                    .style(|_| container::Style {
                        background: Some(color(T.bg.editor).into()),
                        ..Default::default()
                    }),
            ]
            .width(Fill)
            .height(Fill),
        )
        .width(Fill)
        .height(Fill)
        .into()
    }

    fn footer(&self) -> Element<'_, Message> {
        let feedback: Element<'_, Message> = match &self.notice {
            Some(notice) => container(
                text(notice.text.clone())
                    .size(11.0)
                    .font(font_ui_medium())
                    .color(color(if notice.error {
                        T.text.error
                    } else {
                        T.status.ok
                    }))
                    .wrapping(text::Wrapping::None)
                    .width(Fill),
            )
            .width(Fill)
            .clip(true)
            .into(),
            None => Space::new().width(Fill).into(),
        };
        let row = row![
            text("Read-only · 4 MiB file limit")
                .size(11.0)
                .color(color(T.text.muted)),
            feedback,
            text("Esc to close").size(11.0).color(color(T.text.muted)),
        ]
        .spacing(U * 1.5)
        .align_y(Alignment::Center)
        .width(Fill);
        container(row)
            .padding([0.0, U * 2.5])
            .height(FOOTER_H)
            .align_y(Alignment::Center)
            .width(Fill)
            .clip(true)
            .style(panel_style)
            .into()
    }
}

pub(crate) async fn save_to_chosen_path(
    file_name: String,
    bytes: Vec<u8>,
) -> Result<Option<String>, String> {
    let Some(handle) = rfd::AsyncFileDialog::new()
        .set_file_name(file_name)
        .save_file()
        .await
    else {
        return Ok(None);
    };
    let path = handle.path().to_path_buf();
    write_download(&path, &bytes).await?;
    Ok(Some(path.display().to_string()))
}

async fn write_download(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("download");
    let id = NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_file_name(format!(".{file_name}.dockyard-{id}.tmp"));
    tokio::fs::write(&temp, bytes)
        .await
        .map_err(|error| format!("Could not save file · {error}"))?;
    if let Err(error) = tokio::fs::rename(&temp, path).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(format!("Could not save file · {error}"));
    }
    Ok(())
}

fn sanitize_download_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let valid = !base.is_empty()
        && base != "."
        && base != ".."
        && !base.chars().any(|character| {
            character == '/' || character == '\\' || character == '\0' || character.is_control()
        });
    if valid {
        base.to_owned()
    } else {
        "container-file".to_owned()
    }
}

fn decoded_text(bytes: &[u8], truncated: bool) -> Option<&str> {
    if bytes.contains(&0) {
        return None;
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            if !truncated || error.error_len().is_some() {
                return None;
            }
            std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()?
        }
    };
    if looks_binary(text) { None } else { Some(text) }
}

fn looks_binary(text: &str) -> bool {
    let mut controls = 0usize;
    let mut chars = 0usize;
    for character in text.chars() {
        chars += 1;
        if character == '\0' {
            return true;
        }
        if character.is_control() && !matches!(character, '\n' | '\r' | '\t') {
            controls += 1;
        }
    }
    controls > 0 && controls * 20 >= chars.max(1)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ModalLayout {
    card_w: f32,
    card_h: f32,
    body_h: f32,
    wide: bool,
    list_h: f32,
    preview_h: f32,
}

fn modal_layout(viewport: Size) -> ModalLayout {
    let max_w = (viewport.width - 32.0).max(0.0);
    let max_h = (viewport.height - 32.0).max(0.0);
    let card_w = max_w
        .clamp(360.0, 820.0)
        .min((viewport.width - 8.0).max(0.0));
    let card_h = max_h
        .clamp(300.0, 620.0)
        .min((viewport.height - 8.0).max(0.0));
    let body_h = (card_h - CHROME_H).max(0.0);
    let wide = card_w >= 560.0;
    let (list_h, preview_h) = if wide {
        (body_h, body_h)
    } else {
        let available = (body_h - 1.0).max(0.0);
        let list_h = (available * 0.38).clamp(0.0, 180.0).min(available * 0.5);
        let preview_h = (available - list_h).max(0.0);
        (list_h, preview_h)
    };
    ModalLayout {
        card_w,
        card_h,
        body_h,
        wide,
        list_h,
        preview_h,
    }
}

fn is_pointer_event(event: &Event) -> bool {
    matches!(event, Event::Mouse(_) | Event::Touch(_))
}

pub(crate) fn pointer_shield<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> Element<'a, M> {
    PointerShield::new(content).into()
}

struct PointerShield<'a, M> {
    content: Element<'a, M>,
}

impl<'a, M> PointerShield<'a, M> {
    fn new(content: impl Into<Element<'a, M>>) -> Self {
        Self {
            content: content.into(),
        }
    }
}

impl<M> Widget<M, iced::Theme, iced::Renderer> for PointerShield<'_, M> {
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if shell.is_event_captured() {
            return;
        }
        if is_pointer_event(event) {
            shell.capture_event();
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let interaction = self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        );
        if interaction != mouse::Interaction::None {
            interaction
        } else if cursor.is_over(layout.bounds()) {
            mouse::Interaction::Idle
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, iced::Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, M: 'a> From<PointerShield<'a, M>> for Element<'a, M> {
    fn from(shield: PointerShield<'a, M>) -> Self {
        Element::new(shield)
    }
}

fn panel_style(_: &iced::Theme) -> container::Style {
    container::Style::default().background(color(T.bg.panel))
}

fn row_button_style(
    selected: bool,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + Copy {
    move |_, status| {
        let background = if selected {
            Some(color(T.bg.selection).into())
        } else {
            match status {
                button::Status::Hovered => Some(color(T.bg.hover).into()),
                button::Status::Pressed => Some(color(T.bg.active).into()),
                button::Status::Active | button::Status::Disabled => None,
            }
        };
        button::Style {
            background,
            text_color: color(T.text.primary),
            border: iced::border::rounded(U),
            ..Default::default()
        }
    }
}

fn wrap_row<'a>(
    content: Element<'a, Message>,
    on_press: Option<Message>,
    selected: bool,
) -> Element<'a, Message> {
    let padded = container(content).padding([U * 1.0, U * 1.5]).width(Fill);
    match on_press {
        Some(message) => button(padded)
            .padding(0)
            .width(Fill)
            .style(row_button_style(selected))
            .on_press(message)
            .into(),
        None => container(padded)
            .padding(0)
            .width(Fill)
            .style(|_| container::Style {
                border: iced::border::rounded(U),
                ..Default::default()
            })
            .into(),
    }
}

fn note<'a>(label: impl Into<String>) -> Element<'a, Message> {
    container(
        text(label.into())
            .size(11.0)
            .color(color(T.text.warn_card_title))
            .wrapping(text::Wrapping::WordOrGlyph),
    )
    .padding([U * 0.5, U * 1.0])
    .width(Fill)
    .style(|_| container::Style {
        background: Some(color(T.bg.warn).into()),
        border: iced::border::rounded(U),
        ..Default::default()
    })
    .into()
}

pub(crate) fn format_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < MIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else if bytes < GIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    }
}

pub(crate) fn normalize_path(raw: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in raw.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    if parts.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", parts.join("/"))
    }
}

fn parent_path(path: &str) -> String {
    let normalized = normalize_path(path);
    if normalized == "/" {
        return "/".into();
    }
    match normalized.rfind('/') {
        Some(0) | None => "/".into(),
        Some(index) => normalized[..index].to_owned(),
    }
}

fn preview_slice(text: &str) -> (&str, bool) {
    if text.len() <= PREVIEW_LIMIT {
        return (text, false);
    }
    let mut end = PREVIEW_LIMIT;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{BackendError, BackendEvent, BackendId, ResourceKind};
    use tokio::sync::mpsc;

    fn container() -> ResourceId {
        ResourceId::new(
            &BackendId("docker:local".into()),
            ResourceKind::Container,
            "c1",
        )
    }

    fn docker() -> (DockerActions, mpsc::Receiver<CommandEnvelope>) {
        let (commands, rx) = mpsc::channel(16);
        (
            DockerActions {
                commands,
                endpoint: "Fixture".into(),
                fake: true,
            },
            rx,
        )
    }

    fn entry(name: &str, path: &str, kind: ContainerEntryKind, size: u64) -> ContainerEntry {
        ContainerEntry {
            name: name.into(),
            path: path.into(),
            kind,
            size,
            link_target: None,
        }
    }

    fn listing(path: &str, entries: Vec<ContainerEntry>) -> ContainerFilesResponse {
        ContainerFilesResponse::Listing(ContainerListing {
            path: path.into(),
            entries,
            truncated: false,
            note: None,
        })
    }

    fn file_response(path: &str, bytes: &[u8], truncated: bool) -> ContainerFilesResponse {
        ContainerFilesResponse::File(ContainerFile {
            path: path.into(),
            size: bytes.len() as u64,
            bytes: bytes.to_vec(),
            truncated,
        })
    }

    fn finish_listing(
        browser: &mut Browser,
        store: &Store,
        rx: &mut mpsc::Receiver<CommandEnvelope>,
        path: &str,
        entries: Vec<ContainerEntry>,
    ) {
        let command = rx.try_recv().unwrap();
        assert_eq!(
            command.cmd,
            Command::ListContainerDir(container(), path.into())
        );
        assert_eq!(browser.listing_request(), Some(command.id));
        store.apply(BackendEvent::ContainerFiles(
            command.id,
            listing(path, entries),
        ));
        store.apply(BackendEvent::CommandDone(command.id, Ok(())));
        browser.refresh(store);
        assert!(!browser.listing_loading());
        assert_eq!(browser.path(), path);
    }

    #[test]
    fn open_sends_list_root_and_registers_inbox() {
        let store = Store::new(Default::default());
        let (docker, mut rx) = docker();
        let browser = Browser::open(&store, docker, container(), "web".into());
        let command = rx.try_recv().unwrap();
        assert_eq!(
            command.cmd,
            Command::ListContainerDir(container(), "/".into())
        );
        assert_eq!(browser.path(), "/");
        assert_eq!(browser.listing_request(), Some(command.id));
        assert!(browser.listing_loading());
        assert_eq!(browser.container_id(), &container());
        // The inbox was registered before dispatch, so an early response is retained.
        store.apply(BackendEvent::ContainerFiles(
            command.id,
            listing("/", vec![]),
        ));
        assert!(store.take_container_files(command.id).is_some());
    }

    #[test]
    fn listing_loads_from_inbox_on_refresh() {
        let store = Store::new(Default::default());
        let (docker, mut rx) = docker();
        let mut browser = Browser::open(&store, docker, container(), "web".into());
        let command = rx.try_recv().unwrap();
        let response = ContainerFilesResponse::Listing(ContainerListing {
            path: "/".into(),
            entries: vec![
                entry("app", "/app", ContainerEntryKind::Directory, 0),
                entry("README.md", "/README.md", ContainerEntryKind::File, 2048),
            ],
            truncated: true,
            note: None,
        });
        store.apply(BackendEvent::ContainerFiles(command.id, response));
        store.apply(BackendEvent::CommandDone(command.id, Ok(())));
        browser.refresh(&store);
        assert!(!browser.listing_loading());
        assert_eq!(browser.listing_error(), None);
        assert_eq!(browser.entries().len(), 2);
        assert!(browser.listing_truncated);
        assert_eq!(browser.listing_request(), None);
        // The response inbox was consumed on completion.
        assert_eq!(store.take_container_files(command.id), None);
    }

    #[test]
    fn navigating_directory_and_up_sends_commands() {
        let store = Store::new(Default::default());
        let (docker, mut rx) = docker();
        let mut browser = Browser::open(&store, docker, container(), "web".into());
        finish_listing(
            &mut browser,
            &store,
            &mut rx,
            "/",
            vec![
                entry("app", "/app", ContainerEntryKind::Directory, 320),
                entry("current", "/current", ContainerEntryKind::Symlink, 0),
            ],
        );
        // Symlink rows are not navigable.
        let _ = browser.update(
            Message::OpenEntry(entry("current", "/current", ContainerEntryKind::Symlink, 0)),
            &store,
        );
        assert!(rx.try_recv().is_err());

        let _ = browser.update(
            Message::OpenEntry(entry("app", "/app", ContainerEntryKind::Directory, 320)),
            &store,
        );
        assert_eq!(browser.path(), "/app");
        let command = rx.try_recv().unwrap();
        assert_eq!(
            command.cmd,
            Command::ListContainerDir(container(), "/app".into())
        );
        assert_eq!(browser.listing_request(), Some(command.id));
        store.apply(BackendEvent::ContainerFiles(
            command.id,
            listing("/app", vec![]),
        ));
        store.apply(BackendEvent::CommandDone(command.id, Ok(())));
        browser.refresh(&store);
        assert_eq!(browser.path(), "/app");

        let _ = browser.update(Message::Up, &store);
        let up = rx.try_recv().unwrap();
        assert_eq!(up.cmd, Command::ListContainerDir(container(), "/".into()));
        assert_eq!(browser.path(), "/");
        store.apply(BackendEvent::ContainerFiles(up.id, listing("/", vec![])));
        store.apply(BackendEvent::CommandDone(up.id, Ok(())));
        browser.refresh(&store);
        assert_eq!(browser.path(), "/");

        // Up is disabled at the root.
        let _ = browser.update(Message::Up, &store);
        assert!(rx.try_recv().is_err());

        // Breadcrumb / directory paths are normalized.
        let _ = browser.update(Message::Navigate("/app/./src/../lib".into()), &store);
        let normalized = rx.try_recv().unwrap();
        assert_eq!(
            normalized.cmd,
            Command::ListContainerDir(container(), "/app/lib".into())
        );
        assert_eq!(browser.path(), "/app/lib");
    }

    #[test]
    fn selecting_file_sends_read_command() {
        let store = Store::new(Default::default());
        let (docker, mut rx) = docker();
        let mut browser = Browser::open(&store, docker, container(), "web".into());
        finish_listing(
            &mut browser,
            &store,
            &mut rx,
            "/",
            vec![entry(
                "README.md",
                "/README.md",
                ContainerEntryKind::File,
                11,
            )],
        );
        let _ = browser.update(
            Message::OpenEntry(entry(
                "README.md",
                "/README.md",
                ContainerEntryKind::File,
                11,
            )),
            &store,
        );
        let command = rx.try_recv().unwrap();
        assert_eq!(
            command.cmd,
            Command::ReadContainerFile(container(), "/README.md".into())
        );
        assert_eq!(browser.selected_path(), Some("/README.md"));
        assert_eq!(browser.selected_name(), Some("README.md"));
        assert!(browser.file_loading);
        assert_eq!(browser.file_request, Some(command.id));

        store.apply(BackendEvent::ContainerFiles(
            command.id,
            file_response("/README.md", b"hello world", false),
        ));
        store.apply(BackendEvent::CommandDone(command.id, Ok(())));
        browser.refresh(&store);
        assert!(!browser.file_loading);
        assert_eq!(browser.file().unwrap().bytes, b"hello world");
        assert_eq!(browser.file_error(), None);
        assert_eq!(browser.file_request, None);
    }

    #[test]
    fn text_and_binary_previews_and_truncated_download_rules() {
        let store = Store::new(Default::default());
        let (docker, mut rx) = docker();
        let mut browser = Browser::open(&store, docker, container(), "web".into());
        finish_listing(
            &mut browser,
            &store,
            &mut rx,
            "/",
            vec![
                entry("notes.txt", "/notes.txt", ContainerEntryKind::File, 6),
                entry("blob.bin", "/blob.bin", ContainerEntryKind::File, 4),
            ],
        );

        let _ = browser.update(
            Message::OpenEntry(entry(
                "notes.txt",
                "/notes.txt",
                ContainerEntryKind::File,
                6,
            )),
            &store,
        );
        let text_cmd = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            text_cmd.id,
            file_response("/notes.txt", b"hello\n", false),
        ));
        store.apply(BackendEvent::CommandDone(text_cmd.id, Ok(())));
        browser.refresh(&store);
        assert_eq!(browser.selected_text(), Some("hello\n"));
        assert!(browser.copy_enabled());
        assert!(browser.can_download());

        let _ = browser.update(
            Message::OpenEntry(entry("blob.bin", "/blob.bin", ContainerEntryKind::File, 4)),
            &store,
        );
        let binary_cmd = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            binary_cmd.id,
            file_response("/blob.bin", &[0xff, 0xfe, 0x00, 0x80], false),
        ));
        store.apply(BackendEvent::CommandDone(binary_cmd.id, Ok(())));
        browser.refresh(&store);
        assert_eq!(browser.selected_text(), None);
        assert!(!browser.copy_enabled());
        assert!(browser.can_download());

        let _ = browser.update(
            Message::OpenEntry(entry(
                "notes.txt",
                "/notes.txt",
                ContainerEntryKind::File,
                6,
            )),
            &store,
        );
        let truncated_cmd = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            truncated_cmd.id,
            file_response("/notes.txt", b"hello\n", true),
        ));
        store.apply(BackendEvent::CommandDone(truncated_cmd.id, Ok(())));
        browser.refresh(&store);
        assert_eq!(browser.selected_text(), Some("hello\n"));
        assert!(!browser.copy_enabled());
        assert!(!browser.can_download());
    }

    #[test]
    fn stale_response_from_superseded_request_is_ignored_and_forgotten() {
        let store = Store::new(Default::default());
        let (docker, mut rx) = docker();
        let mut browser = Browser::open(&store, docker, container(), "web".into());
        let first = rx.try_recv().unwrap();
        // The old response arrives before the stale CommandDone is processed.
        store.apply(BackendEvent::ContainerFiles(
            first.id,
            listing(
                "/",
                vec![entry("stale", "/stale", ContainerEntryKind::File, 1)],
            ),
        ));
        store.apply(BackendEvent::CommandDone(first.id, Ok(())));

        let _ = browser.update(Message::Refresh, &store);
        let second = rx.try_recv().unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(browser.listing_request(), Some(second.id));
        let _ = browser.update(Message::Refresh, &store);
        // Superseded again so we can verify the first stale request has no inbox left.
        let _ = rx.try_recv().unwrap();
        assert_eq!(store.take_container_files(first.id), None);

        let _ = browser.update(Message::Refresh, &store);
        let latest = rx.try_recv().unwrap();
        assert_eq!(browser.listing_request(), Some(latest.id));
        browser.refresh(&store);
        assert!(browser.listing_loading());
        assert!(browser.entries().is_empty());
        store.apply(BackendEvent::ContainerFiles(
            latest.id,
            listing(
                "/",
                vec![entry("fresh", "/fresh", ContainerEntryKind::File, 2)],
            ),
        ));
        store.apply(BackendEvent::CommandDone(latest.id, Ok(())));
        browser.refresh(&store);
        assert_eq!(browser.entries().len(), 1);
        assert_eq!(browser.entries()[0].name, "fresh");
        assert!(!browser.listing_loading());
    }

    #[test]
    fn backend_errors_are_shown_for_listing_and_file_preview() {
        let store = Store::new(Default::default());
        let (docker, mut rx) = docker();
        let mut browser = Browser::open(&store, docker, container(), "web".into());
        let first = rx.try_recv().unwrap();
        store.apply(BackendEvent::CommandDone(
            first.id,
            Err(BackendError::Failed("directory disappeared".into())),
        ));
        browser.refresh(&store);
        assert!(!browser.listing_loading());
        assert_eq!(browser.listing_request(), None);
        assert!(
            browser
                .listing_error()
                .is_some_and(|error| error.contains("directory disappeared"))
        );

        let _ = browser.update(Message::Refresh, &store);
        finish_listing(
            &mut browser,
            &store,
            &mut rx,
            "/",
            vec![entry("secret", "/secret", ContainerEntryKind::File, 4)],
        );
        let _ = browser.update(
            Message::OpenEntry(entry("secret", "/secret", ContainerEntryKind::File, 4)),
            &store,
        );
        let file_cmd = rx.try_recv().unwrap();
        store.apply(BackendEvent::CommandDone(
            file_cmd.id,
            Err(BackendError::Failed("permission denied".into())),
        ));
        browser.refresh(&store);
        assert!(!browser.file_loading);
        assert!(browser.file().is_none());
        assert!(
            browser
                .file_error()
                .is_some_and(|error| error.contains("permission denied"))
        );
        // Error completion also forgets the inbox.
        store.apply(BackendEvent::ContainerFiles(
            file_cmd.id,
            file_response("/secret", b"late", false),
        ));
        assert_eq!(store.take_container_files(file_cmd.id), None);
    }

    #[test]
    fn paths_sizes_and_preview_slice_helpers() {
        assert_eq!(normalize_path(""), "/");
        assert_eq!(normalize_path("/"), "/");
        assert_eq!(normalize_path("/a//b/./c/../d/"), "/a/b/d");
        assert_eq!(normalize_path("../../a"), "/a");
        assert_eq!(parent_path("/"), "/");
        assert_eq!(parent_path("/app"), "/");
        assert_eq!(parent_path("/app/src"), "/app");
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1024), "1.0 KiB");
        assert_eq!(format_size(1536), "1.5 KiB");
        assert_eq!(format_size(2 * 1024 * 1024), "2.0 MiB");
        let long = "a".repeat(PREVIEW_LIMIT + 1024);
        let (slice, truncated) = preview_slice(&long);
        assert!(truncated);
        assert_eq!(slice.len(), PREVIEW_LIMIT);
        let (short, truncated) = preview_slice("hi");
        assert!(!truncated);
        assert_eq!(short, "hi");
    }
    #[test]
    fn truncated_listing_label_and_empty_state() {
        let store = Store::new(Default::default());
        let (docker, mut rx) = docker();
        let mut browser = Browser::open(&store, docker, container(), "web".into());
        let command = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            command.id,
            ContainerFilesResponse::Listing(ContainerListing {
                path: "/".into(),
                entries: vec![],
                truncated: true,
                note: None,
            }),
        ));
        store.apply(BackendEvent::CommandDone(command.id, Ok(())));
        browser.refresh(&store);
        assert!(browser.listing_truncated());
        assert_eq!(browser.listing_note(), None);
        assert!(!browser.shows_empty_directory());
        assert_eq!(TRUNCATED_LISTING_LABEL, "Listing truncated");

        let _ = browser.update(Message::Refresh, &store);
        let next = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            next.id,
            ContainerFilesResponse::Listing(ContainerListing {
                path: "/".into(),
                entries: vec![],
                truncated: false,
                note: Some("Partial metadata-only listing".into()),
            }),
        ));
        store.apply(BackendEvent::CommandDone(next.id, Ok(())));
        browser.refresh(&store);
        assert!(!browser.listing_truncated());
        assert_eq!(
            browser.listing_note(),
            Some("Partial metadata-only listing")
        );
        assert!(!browser.shows_empty_directory());

        let _ = browser.update(Message::Refresh, &store);
        assert_eq!(browser.listing_note(), None);
        let third = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            third.id,
            ContainerFilesResponse::Listing(ContainerListing {
                path: "/".into(),
                entries: vec![],
                truncated: false,
                note: None,
            }),
        ));
        store.apply(BackendEvent::CommandDone(third.id, Ok(())));
        browser.refresh(&store);
        assert!(!browser.listing_truncated());
        assert_eq!(browser.listing_note(), None);
        assert!(browser.shows_empty_directory());
    }

    #[test]
    fn download_gating_tokens_cancel_error_and_sanitization() {
        let store = Store::new(Default::default());
        let (docker, mut rx) = docker();
        let mut browser = Browser::open(&store, docker, container(), "web".into());
        finish_listing(
            &mut browser,
            &store,
            &mut rx,
            "/",
            vec![
                entry("notes.txt", "/notes.txt", ContainerEntryKind::File, 5),
                entry("big.txt", "/big.txt", ContainerEntryKind::File, 5),
            ],
        );

        // Download is gated until a file is loaded.
        let _ = browser.update(Message::Download, &store);
        assert!(!browser.download_pending());

        let _ = browser.update(
            Message::OpenEntry(entry(
                "notes.txt",
                "/notes.txt",
                ContainerEntryKind::File,
                5,
            )),
            &store,
        );
        let read = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            read.id,
            file_response("/notes.txt", b"hello", false),
        ));
        store.apply(BackendEvent::CommandDone(read.id, Ok(())));
        browser.refresh(&store);
        let token = browser.token();

        let _task = browser.update(Message::Download, &store);
        assert!(browser.download_pending());
        let _ = browser.update(Message::Download, &store);
        assert!(browser.download_pending());

        // A completion from another browser token is ignored.
        let _ = browser.update(
            Message::DownloadDone {
                token: token.wrapping_add(1),
                outcome: Ok(Some("/wrong".into())),
            },
            &store,
        );
        assert!(browser.download_pending());
        assert_eq!(browser.notice_text(), None);

        // Dialog cancellation is not an error.
        let _ = browser.update(
            Message::DownloadDone {
                token,
                outcome: Ok(None),
            },
            &store,
        );
        assert!(!browser.download_pending());
        assert_eq!(browser.notice_text(), None);
        assert!(!browser.notice_is_error());

        let _task = browser.update(Message::Download, &store);
        let _ = browser.update(
            Message::DownloadDone {
                token,
                outcome: Err("Could not save file · disk full".into()),
            },
            &store,
        );
        assert!(!browser.download_pending());
        assert!(browser.notice_is_error());
        assert!(browser.notice_text().unwrap().contains("disk full"));

        let _task = browser.update(Message::Download, &store);
        let _ = browser.update(
            Message::DownloadDone {
                token,
                outcome: Ok(Some("/tmp/notes.txt".into())),
            },
            &store,
        );
        assert!(!browser.notice_is_error());
        assert!(browser.notice_text().unwrap().contains("Saved to"));

        // Truncated files disable both download and copy.
        let _ = browser.update(
            Message::OpenEntry(entry("big.txt", "/big.txt", ContainerEntryKind::File, 5)),
            &store,
        );
        let read = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            read.id,
            file_response("/big.txt", b"hello", true),
        ));
        store.apply(BackendEvent::CommandDone(read.id, Ok(())));
        browser.refresh(&store);
        assert!(browser.selected_text().is_some());
        assert!(!browser.copy_enabled());
        assert!(!browser.can_download());
        let _ = browser.update(Message::Download, &store);
        assert!(!browser.download_pending());

        assert_eq!(sanitize_download_name("readme.md"), "readme.md");
        assert_eq!(sanitize_download_name("../../secret.txt"), "secret.txt");
        assert_eq!(sanitize_download_name("a/b"), "b");
        assert_eq!(sanitize_download_name("a\\b.txt"), "b.txt");
        assert_eq!(sanitize_download_name("."), "container-file");
        assert_eq!(sanitize_download_name(".."), "container-file");
        assert_eq!(sanitize_download_name(""), "container-file");
        assert_eq!(sanitize_download_name("bad\0name"), "container-file");
        assert_eq!(sanitize_download_name("bad\tname"), "container-file");
        assert_eq!(sanitize_download_name("trailing/"), "container-file");
    }

    #[test]
    fn stale_download_done_from_previous_browser_is_ignored() {
        let store = Store::new(Default::default());
        let (old_docker, _old_rx) = docker();
        let old = Browser::open(&store, old_docker, container(), "old".into());
        let (docker, mut rx) = docker();
        let mut current = Browser::open(&store, docker, container(), "current".into());
        finish_listing(
            &mut current,
            &store,
            &mut rx,
            "/",
            vec![entry("a.txt", "/a.txt", ContainerEntryKind::File, 1)],
        );
        let _ = current.update(
            Message::OpenEntry(entry("a.txt", "/a.txt", ContainerEntryKind::File, 1)),
            &store,
        );
        let read = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            read.id,
            file_response("/a.txt", b"a", false),
        ));
        store.apply(BackendEvent::CommandDone(read.id, Ok(())));
        current.refresh(&store);

        let current_token = current.token();
        assert_ne!(old.token(), current_token);
        let _task = current.update(Message::Download, &store);
        assert!(current.download_pending());
        let _ = current.update(
            Message::DownloadDone {
                token: old.token(),
                outcome: Ok(Some("/old/path".into())),
            },
            &store,
        );
        assert!(current.download_pending());
        assert_eq!(current.notice_text(), None);
        let _ = current.update(
            Message::DownloadDone {
                token: current_token,
                outcome: Ok(None),
            },
            &store,
        );
        assert!(!current.download_pending());
        assert_eq!(current.notice_text(), None);
    }

    #[test]
    fn superseding_file_read_and_refresh_reconciliation() {
        let store = Store::new(Default::default());
        let (docker, mut rx) = docker();
        let mut browser = Browser::open(&store, docker, container(), "web".into());
        finish_listing(
            &mut browser,
            &store,
            &mut rx,
            "/",
            vec![
                entry("a.txt", "/a.txt", ContainerEntryKind::File, 1),
                entry("b.txt", "/b.txt", ContainerEntryKind::File, 1),
            ],
        );
        let a = entry("a.txt", "/a.txt", ContainerEntryKind::File, 1);
        let b = entry("b.txt", "/b.txt", ContainerEntryKind::File, 1);
        let _ = browser.update(Message::OpenEntry(a.clone()), &store);
        let first_read = rx.try_recv().unwrap();
        let _ = browser.update(Message::OpenEntry(b.clone()), &store);
        let second_read = rx.try_recv().unwrap();
        assert_ne!(first_read.id, second_read.id);
        assert_eq!(browser.selected_path(), Some("/b.txt"));
        store.apply(BackendEvent::ContainerFiles(
            second_read.id,
            file_response("/b.txt", b"beta", false),
        ));
        store.apply(BackendEvent::CommandDone(second_read.id, Ok(())));
        browser.refresh(&store);
        assert_eq!(browser.file().unwrap().bytes, b"beta");

        // A stale early response from the superseded read is ignored/forgotten.
        store.apply(BackendEvent::ContainerFiles(
            first_read.id,
            file_response("/a.txt", b"alpha", false),
        ));
        assert_eq!(store.take_container_files(first_read.id), None);

        // Refresh keeps a selected preview whose file is still listed.
        let _ = browser.update(Message::Refresh, &store);
        let list_cmd = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            list_cmd.id,
            listing("/", vec![a.clone(), b.clone()]),
        ));
        store.apply(BackendEvent::CommandDone(list_cmd.id, Ok(())));
        browser.refresh(&store);
        assert_eq!(browser.selected_path(), Some("/b.txt"));
        assert_eq!(browser.file().unwrap().bytes, b"beta");

        // Select a file, leave its read pending, then refresh without it listed.
        let _ = browser.update(Message::OpenEntry(a), &store);
        let pending = rx.try_recv().unwrap();
        assert_eq!(browser.file_request(), Some(pending.id));
        assert!(browser.file_loading);
        let _ = browser.update(Message::Refresh, &store);
        let list_cmd = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            list_cmd.id,
            listing("/", vec![b]),
        ));
        store.apply(BackendEvent::CommandDone(list_cmd.id, Ok(())));
        browser.refresh(&store);
        assert_eq!(browser.selected_path(), None);
        assert_eq!(browser.selected_name(), None);
        assert_eq!(browser.file_request(), None);
        assert!(!browser.file_loading);
        assert!(browser.file().is_none());
        assert_eq!(browser.file_error(), None);
        store.apply(BackendEvent::ContainerFiles(
            pending.id,
            file_response("/a.txt", b"late", false),
        ));
        assert_eq!(store.take_container_files(pending.id), None);
    }

    #[test]
    fn send_failures_for_list_and_read_are_visible_and_clean_up() {
        let store = Store::new(Default::default());

        // Closed command channel: initial listing fails visibly.
        let (commands, rx) = mpsc::channel(1);
        drop(rx);
        let browser = Browser::open(
            &store,
            DockerActions {
                commands,
                endpoint: "Fixture".into(),
                fake: true,
            },
            container(),
            "web".into(),
        );
        assert!(!browser.listing_loading());
        assert_eq!(browser.listing_request(), None);
        assert!(
            browser
                .listing_error()
                .is_some_and(|error| error.contains("Could not send request"))
        );

        // Full command channel on refresh: old inbox is forgotten and error is visible.
        let (commands, _rx) = mpsc::channel(1);
        let mut browser = Browser::open(
            &store,
            DockerActions {
                commands,
                endpoint: "Fixture".into(),
                fake: true,
            },
            container(),
            "web".into(),
        );
        let first_id = browser.listing_request().unwrap();
        assert!(browser.listing_loading());
        let _ = browser.update(Message::Refresh, &store);
        assert!(!browser.listing_loading());
        assert_eq!(browser.listing_request(), None);
        assert!(
            browser
                .listing_error()
                .is_some_and(|error| error.contains("Could not send request"))
        );
        store.apply(BackendEvent::ContainerFiles(first_id, listing("/", vec![])));
        assert_eq!(store.take_container_files(first_id), None);

        // Closed command channel on file read fails in the preview area.
        let (docker, mut rx) = docker();
        let mut browser = Browser::open(&store, docker, container(), "web".into());
        finish_listing(
            &mut browser,
            &store,
            &mut rx,
            "/",
            vec![entry("x", "/x", ContainerEntryKind::File, 1)],
        );
        drop(rx);
        let _ = browser.update(
            Message::OpenEntry(entry("x", "/x", ContainerEntryKind::File, 1)),
            &store,
        );
        assert_eq!(browser.selected_path(), Some("/x"));
        assert!(!browser.file_loading);
        assert_eq!(browser.file_request(), None);
        assert!(browser.file().is_none());
        assert!(
            browser
                .file_error()
                .is_some_and(|error| error.contains("Could not send request"))
        );
    }

    #[test]
    fn truncated_utf8_boundary_and_binary_detection() {
        assert_eq!(decoded_text(b"caf\xc3", true), Some("caf"));
        assert_eq!(decoded_text(b"caf\xc3", false), None);
        assert_eq!(decoded_text(b"\xc3", true), Some(""));
        assert_eq!(
            decoded_text("caf\u{e9}".as_bytes(), false),
            Some("caf\u{e9}")
        );
        assert_eq!(decoded_text(&[0xff, 0xfe, b'h', 0, b'i', 0], true), None);
        assert_eq!(decoded_text(b"hello\0world", false), None);
        assert_eq!(decoded_text(b"\x01\x02\x03\x04abc", false), None);
        assert_eq!(
            decoded_text(b"line1\n\tline2\r\n", false),
            Some("line1\n\tline2\r\n")
        );

        let store = Store::new(Default::default());
        let (docker, mut rx) = docker();
        let mut browser = Browser::open(&store, docker, container(), "web".into());
        finish_listing(
            &mut browser,
            &store,
            &mut rx,
            "/",
            vec![entry("cut.txt", "/cut.txt", ContainerEntryKind::File, 4)],
        );
        let _ = browser.update(
            Message::OpenEntry(entry("cut.txt", "/cut.txt", ContainerEntryKind::File, 4)),
            &store,
        );
        let read = rx.try_recv().unwrap();
        store.apply(BackendEvent::ContainerFiles(
            read.id,
            file_response("/cut.txt", b"caf\xc3", true),
        ));
        store.apply(BackendEvent::CommandDone(read.id, Ok(())));
        browser.refresh(&store);
        assert_eq!(browser.selected_text(), Some("caf"));
        assert!(!browser.copy_enabled());
        assert!(!browser.can_download());
    }

    #[test]
    fn keyboard_selection_moves_and_activates_rows() {
        let store = Store::new(Default::default());
        let (docker1, mut rx1) = docker();
        let mut browser = Browser::open(&store, docker1, container(), "web".into());
        let file = entry("README.md", "/README.md", ContainerEntryKind::File, 5);
        let link = ContainerEntry {
            link_target: Some("/app".into()),
            ..entry("current", "/current", ContainerEntryKind::Symlink, 0)
        };
        let dir = entry("app", "/app", ContainerEntryKind::Directory, 0);
        finish_listing(
            &mut browser,
            &store,
            &mut rx1,
            "/",
            vec![file.clone(), link, dir],
        );
        assert_eq!(browser.active_index(), Some(0));
        let _ = browser.update(Message::MoveSelection(1), &store);
        assert_eq!(browser.active_index(), Some(1));
        let _ = browser.update(Message::MoveSelection(-1), &store);
        assert_eq!(browser.active_index(), Some(0));
        let _ = browser.update(Message::MoveSelection(-1), &store);
        assert_eq!(browser.active_index(), Some(2));

        // Enter on the selected directory sends ListContainerDir.
        let _ = browser.update(Message::Activate, &store);
        let command = rx1.try_recv().unwrap();
        assert_eq!(
            command.cmd,
            Command::ListContainerDir(container(), "/app".into())
        );
        assert_eq!(browser.path(), "/app");
        let _ = browser.update(Message::MoveSelection(1), &store);

        // Fresh view: Enter on a file sends ReadContainerFile.
        let (docker2, mut rx2) = docker();
        let mut browser = Browser::open(&store, docker2, container(), "web".into());
        finish_listing(
            &mut browser,
            &store,
            &mut rx2,
            "/",
            vec![
                file,
                entry("current", "/current", ContainerEntryKind::Symlink, 0),
            ],
        );
        let _ = browser.update(Message::MoveSelection(1), &store);
        let _ = browser.update(Message::Activate, &store);
        assert!(rx2.try_recv().is_err());
        let _ = browser.update(Message::MoveSelection(-1), &store);
        let _ = browser.update(Message::Activate, &store);
        let command = rx2.try_recv().unwrap();
        assert_eq!(
            command.cmd,
            Command::ReadContainerFile(container(), "/README.md".into())
        );
    }

    #[test]
    fn layout_clamps_and_pointer_events() {
        let normal = modal_layout(Size::new(1440.0, 900.0));
        assert_eq!(normal.card_w, 820.0);
        assert_eq!(normal.card_h, 620.0);
        assert!(normal.wide);
        assert_eq!(normal.body_h, 620.0 - CHROME_H);

        let narrow = modal_layout(Size::new(320.0, 240.0));
        assert!(narrow.card_w <= 320.0);
        assert!(narrow.card_h <= 240.0);
        assert!(!narrow.wide);
        assert!(narrow.list_h >= 0.0);
        assert!(narrow.preview_h >= 0.0);
        assert!((narrow.list_h + narrow.preview_h + 1.0 - narrow.body_h).abs() < 0.01);

        let tiny = modal_layout(Size::new(80.0, 60.0));
        assert!(tiny.card_w <= 80.0);
        assert!(tiny.card_h <= 60.0);
        assert_eq!(tiny.body_h, 0.0);
        assert_eq!(tiny.list_h, 0.0);
        assert_eq!(tiny.preview_h, 0.0);

        assert!(is_pointer_event(&Event::Mouse(mouse::Event::CursorMoved {
            position: iced::Point::new(1.0, 2.0),
        })));
        assert!(is_pointer_event(&Event::Mouse(
            mouse::Event::ButtonPressed(mouse::Button::Left)
        )));
        assert!(is_pointer_event(&Event::Mouse(
            mouse::Event::ButtonPressed(mouse::Button::Right)
        )));
        assert!(is_pointer_event(&Event::Mouse(
            mouse::Event::ButtonPressed(mouse::Button::Middle)
        )));
        assert!(is_pointer_event(&Event::Mouse(
            mouse::Event::WheelScrolled {
                delta: mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 }
            }
        )));
    }
}
