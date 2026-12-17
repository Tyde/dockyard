//! Disk usage and Prune dialog.
//!
//! Opening the dialog requests `Command::DiskUsage` and reads the report from the store's
//! inbox. Pruning is two steps: the table selection, then an inline confirmation. Volumes, or
//! any prune on a Production host, also require typing `prune`. The run goes to the output
//! console as a `Docker` tab, and its `PruneReport` comes back as a status-bar notice.
use crate::{
    T, color,
    compose_output::RunInfo,
    danger_button_style, filter_style, font_ui_medium, font_ui_semibold,
    inspector::bytes,
    resource_forms::{self, Notice},
    secondary_button_style,
    shell::DockerActions,
};
use dockyard_core::{
    Command, CommandEnvelope, CommandId, DiskUsageCategory, DiskUsageReport, PruneOpts,
    PruneReport, Store,
};
use iced::{
    Element, Fill,
    widget::{Space, button, checkbox, column, container, row, text, text_input},
};

const U: f32 = T.sizes.unit;
const NUM_W: f32 = 72.0;
const SIZE_W: f32 = 84.0;
const PRUNE_WORD: &str = "prune";
const VOLUME_PRUNE_COMMAND: &str = "docker volume prune --all -f";
const VOLUME_WARNING: &str =
    "Deletes unused named volumes and their data, not only anonymous volumes";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Category {
    Containers,
    Images,
    BuildCache,
    Volumes,
    Networks,
}

/// What a prune removes. Defaults match a routine clean-up: volumes hold data, so they start
/// unchecked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    pub containers: bool,
    pub images: bool,
    pub all_images: bool,
    pub build_cache: bool,
    pub volumes: bool,
    pub networks: bool,
}

impl Default for Selection {
    fn default() -> Self {
        Self {
            containers: true,
            images: true,
            all_images: false,
            build_cache: true,
            volumes: false,
            networks: true,
        }
    }
}

impl Selection {
    fn opts(&self) -> PruneOpts {
        PruneOpts {
            containers: self.containers,
            images: self.images,
            all_images: self.images && self.all_images,
            build_cache: self.build_cache,
            volumes: self.volumes,
            networks: self.networks,
        }
    }

    fn any(&self) -> bool {
        let o = self.opts();
        o.containers || o.images || o.build_cache || o.volumes || o.networks
    }

    fn toggle(&mut self, category: Category, on: bool) {
        match category {
            Category::Containers => self.containers = on,
            Category::Images => self.images = on,
            Category::BuildCache => self.build_cache = on,
            Category::Volumes => self.volumes = on,
            Category::Networks => self.networks = on,
        }
    }

    /// Human names of the selected categories, for the confirmation card.
    fn labels(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.containers {
            out.push("stopped containers");
        }
        if self.images {
            out.push(if self.all_images {
                "all unused images"
            } else {
                "dangling images"
            });
        }
        if self.build_cache {
            out.push("build cache");
        }
        if self.volumes {
            out.push("unused volumes");
        }
        if self.networks {
            out.push("unused networks");
        }
        out
    }

    /// `docker … prune -f` equivalents, shown as the console command line.
    fn command_line(&self) -> String {
        let mut parts = Vec::new();
        if self.containers {
            parts.push("docker container prune -f".to_owned());
        }
        if self.images {
            parts.push(if self.all_images {
                "docker image prune -a -f".to_owned()
            } else {
                "docker image prune -f".to_owned()
            });
        }
        if self.build_cache {
            parts.push("docker builder prune -f".to_owned());
        }
        if self.volumes {
            // `--all` matches the backend's `all=true` filter: unused named volumes too.
            parts.push(VOLUME_PRUNE_COMMAND.to_owned());
        }
        if self.networks {
            parts.push("docker network prune -f".to_owned());
        }
        parts.join(" && ")
    }
}

enum Phase {
    Idle,
    Loading(CommandId),
    Loaded(DiskUsageReport),
    Failed(String),
}

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Close,
    /// Swallows clicks on the card so they do not reach the backdrop.
    Absorb,
    Toggle(Category, bool),
    AllImages(bool),
    AskPrune,
    CancelPrune,
    Typed(String),
    Run,
}

pub(crate) enum Outcome {
    None,
    /// A prune started; the shell opens its output console.
    Started(RunInfo),
    Notice(Notice),
}

pub(crate) struct Controls {
    docker: DockerActions,
    open: bool,
    production: bool,
    phase: Phase,
    selection: Selection,
    confirming: bool,
    typed: String,
    /// Prune commands whose `PruneReport` has not arrived yet.
    pending: Vec<CommandId>,
}

fn reclaimable(category: &DiskUsageCategory) -> u64 {
    category.reclaimable_bytes
}

fn sum_reclaimable(report: &DiskUsageReport, selection: &Selection) -> u64 {
    let mut total = 0;
    if selection.containers {
        total += reclaimable(&report.containers);
    }
    if selection.images {
        total += reclaimable(&report.images);
    }
    if selection.build_cache {
        total += reclaimable(&report.build_cache);
    }
    if selection.volumes {
        total += reclaimable(&report.volumes);
    }
    total
}

/// Short summary of what a prune removed, for the status-bar notice.
pub(crate) fn summary(report: &PruneReport) -> String {
    let parts: Vec<String> = [
        (report.containers, "containers"),
        (report.images, "images"),
        (report.volumes, "volumes"),
        (report.networks, "networks"),
        (report.build_cache, "build cache entries"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, what)| format!("{n} {what}"))
    .collect();
    let detail = if parts.is_empty() {
        "nothing to remove".to_owned()
    } else {
        parts.join(", ")
    };
    format!("Reclaimed {} ({detail})", bytes(report.reclaimed_bytes))
}

impl Controls {
    pub fn new(docker: DockerActions) -> Self {
        Self {
            docker,
            open: false,
            production: false,
            phase: Phase::Idle,
            selection: Selection::default(),
            confirming: false,
            typed: String::new(),
            pending: Vec::new(),
        }
    }

    pub fn set_production(&mut self, production: bool) {
        self.production = production;
    }

    #[cfg(test)]
    pub(crate) fn loaded(&self) -> bool {
        matches!(self.phase, Phase::Loaded(_))
    }

    #[cfg(test)]
    pub(crate) fn selection(&self) -> Selection {
        self.selection
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Opens the dialog and requests a fresh disk usage report.
    pub fn open(&mut self, store: &Store) {
        self.open = true;
        self.selection = Selection::default();
        self.confirming = false;
        self.typed.clear();
        let id = crate::next_command_id();
        store.watch_disk_usage(id);
        self.phase = match self.docker.commands.try_send(CommandEnvelope {
            id,
            cmd: Command::DiskUsage,
        }) {
            Ok(()) => Phase::Loading(id),
            Err(err) => {
                store.forget_disk_usage(id);
                Phase::Failed(format!("Could not request disk usage · {err}"))
            }
        };
    }

    fn close(&mut self, store: &Store) {
        if let Phase::Loading(id) = self.phase {
            store.forget_disk_usage(id);
        }
        self.open = false;
        self.phase = Phase::Idle;
        self.confirming = false;
        self.typed.clear();
    }

    /// Whether the typed `prune` word is required before the final Prune button enables.
    fn needs_typed(&self) -> bool {
        self.selection.volumes || (self.production && crate::prefs::typed_confirm_on_production())
    }

    fn typed_ok(&self) -> bool {
        !self.needs_typed() || self.typed.trim() == PRUNE_WORD
    }

    /// Reads the disk usage report and prune reports from the store's inboxes.
    pub fn refresh(&mut self, store: &Store) -> Option<Notice> {
        if let Phase::Loading(id) = self.phase {
            if let Some(report) = store.take_disk_usage(id) {
                self.phase = Phase::Loaded(report);
            } else if let Some(Err(error)) = store.command_result(id) {
                store.forget_disk_usage(id);
                self.phase = Phase::Failed(error.to_string());
            }
        }
        let mut notice = None;
        let pending = std::mem::take(&mut self.pending);
        for id in pending {
            if let Some(report) = store.take_prune(id) {
                notice = Some(Notice::new(summary(&report), false));
            } else {
                match store.command_result(id) {
                    None => self.pending.push(id),
                    Some(Ok(())) => {
                        store.forget_prune(id);
                        notice = Some(Notice::new("Prune completed", false));
                    }
                    Some(Err(error)) => {
                        store.forget_prune(id);
                        notice = Some(Notice::new(format!("Prune failed · {error}"), true));
                    }
                }
            }
        }
        notice
    }

    /// Dispatches the selected prune. Watches its report inbox before the command can finish.
    fn run(&mut self, store: &Store) -> Outcome {
        let id = crate::next_command_id();
        store.watch_prune(id);
        store.watch_command_output(id);
        let cmd = Command::Prune(self.selection.opts());
        match self.docker.commands.try_send(CommandEnvelope { id, cmd }) {
            Ok(()) => {
                self.pending.push(id);
                let info = RunInfo {
                    id,
                    title: "Docker".into(),
                    project: "prune".into(),
                    action: "prune".into(),
                    command_line: self.selection.command_line(),
                };
                self.close(store);
                Outcome::Started(info)
            }
            Err(err) => {
                store.forget_prune(id);
                store.forget_command_output(id);
                Outcome::Notice(Notice::new(format!("Could not send request · {err}"), true))
            }
        }
    }

    pub fn update(&mut self, message: Message, store: &Store, enabled: bool) -> Outcome {
        match message {
            Message::Close => self.close(store),
            Message::Absorb => {}
            Message::Toggle(category, on) => {
                self.selection.toggle(category, on);
                self.confirming = false;
                self.typed.clear();
            }
            Message::AllImages(on) => {
                self.selection.all_images = on;
                self.confirming = false;
                self.typed.clear();
            }
            Message::AskPrune if enabled && self.selection.any() => self.confirming = true,
            Message::CancelPrune => {
                self.confirming = false;
                self.typed.clear();
            }
            Message::Typed(value) => self.typed = value,
            Message::Run if enabled && self.confirming && self.typed_ok() => {
                return self.run(store);
            }
            _ => {}
        }
        Outcome::None
    }

    /// The dialog over a dimmed backdrop, when it is open.
    pub fn view(&self, enabled: bool) -> Option<Element<'_, Message>> {
        if !self.open {
            return None;
        }
        let (body, footer, error) = match &self.phase {
            Phase::Idle | Phase::Loading(_) => (
                text("Reading disk usage…")
                    .size(T.fonts.log_size)
                    .color(color(T.text.secondary))
                    .into(),
                self.footer(enabled, None),
                None,
            ),
            Phase::Failed(error) => (
                text(error.clone())
                    .size(T.fonts.log_size)
                    .color(color(T.text.error))
                    .into(),
                self.footer(enabled, None),
                None,
            ),
            Phase::Loaded(report) => (self.table(report), self.footer(enabled, Some(report)), None),
        };
        let body = column![body].spacing(U * 2.0);
        Some(resource_forms::modal(
            "Disk usage & Prune".into(),
            body.into(),
            footer,
            error,
            Message::Close,
            Message::Absorb,
        ))
    }

    fn table<'a>(&self, report: &DiskUsageReport) -> Element<'a, Message> {
        let s = self.selection;
        let header = row![
            Space::new().width(U * 3.0),
            caption("Category").width(Fill),
            caption("Total").width(NUM_W),
            caption("Active").width(NUM_W),
            caption("Size").width(SIZE_W),
            caption("Reclaimable").width(SIZE_W),
        ]
        .spacing(U * 1.5);
        let stopped = report
            .containers
            .total
            .saturating_sub(report.containers.active);
        let figures = |c: &DiskUsageCategory, active: u32| {
            [
                c.total as u64,
                active as u64,
                c.size_bytes,
                c.reclaimable_bytes,
            ]
        };
        let mut table = column![
            header,
            category_row(
                Category::Containers,
                s.containers,
                "Stopped containers",
                [
                    report.containers.total as u64,
                    stopped as u64,
                    report.containers.size_bytes,
                    report.containers.reclaimable_bytes,
                ],
            ),
            category_row(
                Category::Images,
                s.images,
                "Unused images",
                figures(&report.images, report.images.active),
            ),
            checkbox(s.all_images)
                .label("Include unused tagged images (not just dangling)")
                .on_toggle(Message::AllImages)
                .style(crate::checkbox_style)
                .size(14.0)
                .text_size(T.fonts.log_size),
            category_row(
                Category::BuildCache,
                s.build_cache,
                "Build cache",
                figures(&report.build_cache, report.build_cache.active),
            ),
            category_row(
                Category::Volumes,
                s.volumes,
                "Unused volumes",
                figures(&report.volumes, report.volumes.active),
            ),
            text(VOLUME_WARNING)
                .size(T.fonts.log_size)
                .color(color(T.text.warn_card_text)),
            category_row_networks(s.networks, report.networks_total, report.networks_unused),
        ]
        .spacing(U * 1.5);
        if self.confirming {
            table = table.push(self.confirmation());
        }
        table.into()
    }

    fn confirmation<'a>(&self) -> Element<'a, Message> {
        let labels = self.selection.labels().join(", ");
        let mut card = column![
            text(format!("Prune removes: {labels}. This cannot be undone."))
                .size(T.fonts.log_size)
                .font(font_ui_semibold())
                .color(color(T.text.warn_card_title)),
        ]
        .spacing(U * 1.5);
        if self.needs_typed() {
            let prompt = if self.production {
                "Production host: type prune to confirm"
            } else {
                "Volumes are selected: type prune to confirm"
            };
            card = card.push(
                text(prompt)
                    .size(T.fonts.log_size)
                    .color(color(T.text.primary)),
            );
            card = card.push(
                text_input(PRUNE_WORD, &self.typed)
                    .on_input(Message::Typed)
                    .style(filter_style)
                    .size(T.fonts.log_size)
                    .padding([U * 1.25, U * 2.0]),
            );
        }
        container(card)
            .padding(U * 2.5)
            .width(Fill)
            .style(|_| container::Style {
                background: Some(color(T.bg.warn).into()),
                border: iced::border::rounded(U * 1.5),
                ..Default::default()
            })
            .into()
    }

    fn footer<'a>(&self, enabled: bool, report: Option<&DiskUsageReport>) -> Element<'a, Message> {
        let reclaim = report
            .map(|r| sum_reclaimable(r, &self.selection))
            .unwrap_or(0);
        let reclaim_text = if report.is_some() {
            format!("Reclaimable (estimate): {}", bytes(reclaim))
        } else {
            String::new()
        };
        let hint = (!enabled).then(|| "Read-only connection".to_owned());
        let prune = if self.confirming {
            let ready = enabled && self.typed_ok();
            button(text("Prune").size(T.fonts.log_size).font(font_ui_medium()))
                .padding([U * 1.5, U * 3.0])
                .style(danger_button_style)
                .on_press_maybe(ready.then_some(Message::Run))
        } else {
            let ready = enabled && self.selection.any() && report.is_some();
            button(text("Prune…").size(T.fonts.log_size).font(font_ui_medium()))
                .padding([U * 1.5, U * 3.0])
                .style(danger_button_style)
                .on_press_maybe(ready.then_some(Message::AskPrune))
        };
        let cancel = if self.confirming {
            Message::CancelPrune
        } else {
            Message::Close
        };
        row![
            text(reclaim_text)
                .size(T.fonts.log_size)
                .color(color(T.text.secondary)),
            Space::new().width(Fill),
            hint.map(|h| text(h).size(T.fonts.log_size).color(color(T.text.muted))),
            button(text("Cancel").size(T.fonts.log_size))
                .padding([U * 1.5, U * 3.0])
                .style(secondary_button_style)
                .on_press(cancel),
            prune,
        ]
        .spacing(U * 1.5)
        .into()
    }
}

fn caption<'a>(value: &'static str) -> iced::widget::Text<'a> {
    text(value)
        .size(T.fonts.log_size)
        .font(font_ui_semibold())
        .color(color(T.text.secondary))
}

fn number<'a>(value: impl ToString) -> iced::widget::Text<'a> {
    text(value.to_string())
        .size(T.fonts.log_size)
        .color(color(T.text.primary))
}

fn category_row<'a>(
    category: Category,
    checked: bool,
    label: &'static str,
    figures: [u64; 4],
) -> Element<'a, Message> {
    let [total, active, size, reclaimable] = figures;
    row![
        checkbox(checked)
            .on_toggle(move |v| Message::Toggle(category, v))
            .style(crate::checkbox_style)
            .size(14.0),
        text(label)
            .size(T.fonts.log_size)
            .color(color(T.text.primary))
            .width(Fill),
        number(total).width(NUM_W),
        number(active).width(NUM_W),
        number(bytes(size)).width(SIZE_W),
        number(bytes(reclaimable)).width(SIZE_W),
    ]
    .spacing(U * 1.5)
    .into()
}

fn category_row_networks<'a>(checked: bool, total: u32, unused: u32) -> Element<'a, Message> {
    row![
        checkbox(checked)
            .on_toggle(|v| Message::Toggle(Category::Networks, v))
            .style(crate::checkbox_style)
            .size(14.0),
        text("Unused networks")
            .size(T.fonts.log_size)
            .color(color(T.text.primary))
            .width(Fill),
        number(total).width(NUM_W),
        number(total.saturating_sub(unused)).width(NUM_W),
        number("—").width(SIZE_W),
        number(format!("{unused} unused")).width(SIZE_W),
    ]
    .spacing(U * 1.5)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes_start_unchecked_and_selection_builds_opts() {
        let mut selection = Selection::default();
        assert!(!selection.volumes);
        assert!(selection.containers && selection.images && selection.build_cache);
        selection.volumes = true;
        selection.all_images = true;
        let opts = selection.opts();
        assert!(opts.volumes && opts.all_images);
        selection.images = false;
        assert!(!selection.opts().all_images, "all_images needs images");
    }

    #[test]
    fn summary_lists_only_what_was_removed() {
        let report = PruneReport {
            containers: 3,
            images: 2,
            reclaimed_bytes: 1_300_000_000,
            ..Default::default()
        };
        assert_eq!(
            summary(&report),
            "Reclaimed 1.2 GB (3 containers, 2 images)"
        );
        assert!(summary(&PruneReport::default()).contains("nothing to remove"));
    }

    #[test]
    fn volume_prune_command_line_matches_backend_filter() {
        let selection = Selection {
            containers: false,
            images: false,
            all_images: false,
            build_cache: false,
            volumes: true,
            networks: false,
        };
        assert_eq!(selection.command_line(), "docker volume prune --all -f");
        assert!(VOLUME_WARNING.contains("named volumes"));
        assert!(VOLUME_WARNING.contains("data"));
    }

    #[test]
    fn changing_image_scope_cancels_pending_confirmation() {
        use tokio::sync::mpsc;
        let store = Store::new(Default::default());
        let (sender, _rx) = mpsc::channel(8);
        let mut controls = Controls::new(DockerActions {
            commands: sender,
            endpoint: "Fixture".into(),
            fake: true,
        });
        controls.open(&store);
        controls.selection.volumes = true;
        let _ = controls.update(Message::AskPrune, &store, true);
        assert!(controls.confirming);
        let _ = controls.update(Message::Typed("pru".into()), &store, true);
        let _ = controls.update(Message::AllImages(true), &store, true);
        assert!(!controls.confirming, "confirmation cancelled");
        assert!(controls.typed.is_empty(), "typed text cleared");
        assert!(controls.selection.all_images);
    }

    #[test]
    fn read_only_keeps_prune_disabled_and_never_dispatches() {
        use tokio::sync::mpsc;
        let store = Store::new(Default::default());
        let (sender, mut rx) = mpsc::channel(8);
        let mut controls = Controls::new(DockerActions {
            commands: sender,
            endpoint: "Fixture".into(),
            fake: true,
        });
        controls.open(&store);
        assert_eq!(rx.try_recv().unwrap().cmd, Command::DiskUsage);
        assert!(controls.view(false).is_some(), "viewing stays available");
        let _ = controls.update(Message::AskPrune, &store, false);
        assert!(!controls.confirming);
        let _ = controls.update(Message::Run, &store, false);
        assert!(rx.try_recv().is_err());
        assert!(controls.is_open());
    }
}
