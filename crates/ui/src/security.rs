//! Security bottom panel tab: active container vulnerability scanning and image update advice.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use dockyard_core::{
    BackendId, ContainerScanReport, Health, ResourceId, ResourceKind, ScannerStatus, Store,
    VulnSeverity, Vulnerability,
};
use iced::widget::{Space, button, column, container, row, scrollable, text};
use iced::{Center, Element, Fill, Length, Task};

use crate::{
    T, color, font_code, font_ui_medium, font_ui_semibold, ghost_button_style, link_button_style,
    primary_button_style, secondary_button_style,
};

const U: f32 = T.sizes.unit;
const MAX_CONCURRENT_SCANS: usize = 3;
const COPY_FLASH: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanTarget {
    pub container_id: ResourceId,
    pub container_name: String,
    pub service_name: Option<String>,
    pub project_name: Option<String>,
    pub image_ref: String,
    pub image_digest: Option<String>,
}

pub trait SecurityHost: Send + Sync {
    fn status(&self) -> ScannerStatus;
    fn scan_container(
        &self,
        target: ScanTarget,
        force: bool,
    ) -> Pin<Box<dyn Future<Output = ContainerScanReport> + Send>>;
    fn clear_cache(&self);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Filter {
    #[default]
    All,
    CriticalHigh,
    Fixable,
    Updates,
}

#[derive(Debug, Clone)]
pub(crate) enum Message {
    ScanAllActive,
    ScanOne(ResourceId, bool),
    ScanResource(ResourceId, bool),
    ReportReady(u64, Box<ContainerScanReport>),
    Select(ResourceId),
    Filter(Filter),
    ApplyUpdate(ResourceId, String),
    OpenInCompose(ResourceId),
    BrowseTags(String),
    InspectContainer(ResourceId),
    CopyText(String),
}

pub(crate) enum Action {
    None,
    Task(Task<Message>),
    ApplyUpdate {
        container_id: ResourceId,
        suggested_tag: String,
    },
    OpenInCompose(ResourceId),
    BrowseTags(String),
    InspectContainer(ResourceId),
    CopyText(String),
}

pub(crate) struct Panel {
    host: Option<std::sync::Arc<dyn SecurityHost>>,
    reports: HashMap<ResourceId, ContainerScanReport>,
    scanning: HashSet<ResourceId>,
    queued: VecDeque<(ScanTarget, bool)>,
    total_in_batch: usize,
    completed_in_batch: usize,
    selected: Option<ResourceId>,
    filter: Filter,
    scan_epoch: u64,
    copied: Option<(String, Instant)>,
    notice: Option<(String, bool)>,
}

impl Panel {
    pub(crate) fn new(host: Option<std::sync::Arc<dyn SecurityHost>>) -> Self {
        Self {
            host,
            reports: HashMap::new(),
            scanning: HashSet::new(),
            queued: VecDeque::new(),
            total_in_batch: 0,
            completed_in_batch: 0,
            selected: None,
            filter: Filter::All,
            scan_epoch: 0,
            copied: None,
            notice: None,
        }
    }

    pub(crate) fn set_notice(&mut self, msg: impl Into<String>, is_error: bool) {
        self.notice = Some((msg.into(), is_error));
    }

    pub(crate) fn reset(&mut self) {
        self.scan_epoch = self.scan_epoch.wrapping_add(1);
        self.reports.clear();
        self.scanning.clear();
        self.queued.clear();
        self.total_in_batch = 0;
        self.completed_in_batch = 0;
        self.selected = None;
        self.notice = None;
        if let Some(host) = &self.host {
            host.clear_cache();
        }
    }

    pub(crate) fn prune(&mut self, store: &Store, backend: &BackendId) {
        let mut present: HashSet<ResourceId> = store
            .by_kind(backend, ResourceKind::Container)
            .into_iter()
            .collect();
        present.extend(store.by_kind(backend, ResourceKind::Image));
        self.reports.retain(|id, _| present.contains(id));
        self.scanning.retain(|id| present.contains(id));
        self.queued
            .retain(|(target, _)| present.contains(&target.container_id));
        if let Some(sel) = &self.selected
            && !present.contains(sel)
        {
            self.selected = None;
        }
    }

    pub(crate) fn report_for(&self, id: &ResourceId) -> Option<&ContainerScanReport> {
        self.reports.get(id)
    }

    pub(crate) fn is_scanning_id(&self, id: &ResourceId) -> bool {
        self.scanning.contains(id) || self.queued.iter().any(|(t, _)| &t.container_id == id)
    }

    pub(crate) fn is_scanning(&self) -> bool {
        !self.scanning.is_empty() || !self.queued.is_empty()
    }

    pub(crate) fn is_available(&self) -> bool {
        self.host.is_some()
    }

    pub(crate) fn scanner_label(&self) -> String {
        self.host
            .as_ref()
            .map(|h| h.status().summary_label())
            .unwrap_or_else(|| "Unavailable".to_owned())
    }

    pub(crate) fn tab_label<'a, M: 'a>(&self) -> Element<'a, M> {
        let (crit_high, med, total) = self.aggregate_counts();
        let mut items = row![text("Security").size(T.fonts.ui_size)]
            .spacing(U * 1.5)
            .align_y(Center);
        if self.is_scanning() {
            items = items.push(
                text(format!(
                    "{}/{}",
                    self.completed_in_batch,
                    self.total_in_batch.max(1)
                ))
                .size(T.fonts.log_size)
                .color(color(T.status.warn)),
            );
        } else if !self.reports.is_empty() {
            let (badge, tint) = if crit_high > 0 {
                (crit_high.to_string(), T.text.error)
            } else if med > 0 {
                (med.to_string(), T.status.warn)
            } else if total > 0 {
                (total.to_string(), T.text.secondary)
            } else {
                ("\u{2713}".to_owned(), T.status.ok)
            };
            items = items.push(
                text(badge)
                    .size(T.fonts.log_size)
                    .font(font_ui_medium())
                    .color(color(tint)),
            );
        }
        items.into()
    }

    fn aggregate_counts(&self) -> (usize, usize, usize) {
        let mut crit_high = 0usize;
        let mut med = 0usize;
        let mut total = 0usize;
        for report in self.reports.values() {
            let c = report.counts();
            crit_high += c.critical + c.high;
            med += c.medium;
            total += c.total();
        }
        (crit_high, med, total)
    }

    pub(crate) fn update(
        &mut self,
        msg: Message,
        store: &Store,
        backend: &BackendId,
    ) -> (Action, Option<ContainerScanReport>) {
        match msg {
            Message::ScanAllActive => {
                let targets = collect_active_targets(store, backend);
                self.notice = None;
                if targets.is_empty() {
                    self.set_notice("No active containers on this host.", false);
                    return (Action::None, None);
                }
                let force = !self.reports.is_empty();
                let task = self.enqueue_batch(targets, force);
                (Action::Task(task), None)
            }
            Message::ScanOne(id, force) => {
                self.notice = None;
                let Some(target) = target_for_single_resource(store, &id) else {
                    return (Action::None, None);
                };
                if self.selected.is_none() {
                    self.selected = Some(id);
                }
                let task = self.enqueue_batch(vec![target], force);
                (Action::Task(task), None)
            }
            Message::ScanResource(id, force) => {
                self.notice = None;
                let targets = collect_targets_for_resource(store, &id);
                if targets.is_empty() {
                    self.set_notice(
                        "No scannable containers or image tags for this resource.",
                        false,
                    );
                    return (Action::None, None);
                }
                if let Some(first) = targets.first() {
                    self.selected = Some(first.container_id.clone());
                }
                let task = self.enqueue_batch(targets, force);
                (Action::Task(task), None)
            }
            Message::ReportReady(epoch, report) => {
                if epoch != self.scan_epoch {
                    return (Action::None, None);
                }
                let report = *report;
                let id = report.container_id.clone();
                self.scanning.remove(&id);
                self.completed_in_batch = self.completed_in_batch.saturating_add(1);
                if self.selected.is_none() {
                    self.selected = Some(id.clone());
                }
                self.reports.insert(id, report.clone());
                let next_task = self.drain_queue();
                if !self.is_scanning() {
                    self.total_in_batch = 0;
                    self.completed_in_batch = 0;
                }
                (Action::Task(next_task), Some(report))
            }
            Message::Select(id) => {
                self.selected = Some(id);
                (Action::None, None)
            }
            Message::Filter(filter) => {
                self.filter = filter;
                (Action::None, None)
            }
            Message::ApplyUpdate(container_id, suggested_tag) => (
                Action::ApplyUpdate {
                    container_id,
                    suggested_tag,
                },
                None,
            ),
            Message::OpenInCompose(id) => (Action::OpenInCompose(id), None),
            Message::BrowseTags(image_ref) => (Action::BrowseTags(image_ref), None),
            Message::InspectContainer(id) => (Action::InspectContainer(id), None),
            Message::CopyText(value) => {
                self.copied = Some((value.clone(), Instant::now()));
                (Action::CopyText(value), None)
            }
        }
    }

    fn enqueue_batch(&mut self, targets: Vec<ScanTarget>, force: bool) -> Task<Message> {
        if self.host.is_none() {
            self.set_notice("Vulnerability scanner is unavailable.", true);
            return Task::none();
        }
        let mut added = 0usize;
        for target in targets {
            let id = &target.container_id;
            if self.scanning.contains(id) || self.queued.iter().any(|(t, _)| &t.container_id == id)
            {
                continue;
            }
            self.queued.push_back((target, force));
            added += 1;
        }
        if added > 0 {
            self.total_in_batch = self.scanning.len() + self.queued.len() + self.completed_in_batch;
        }
        self.drain_queue()
    }

    fn drain_queue(&mut self) -> Task<Message> {
        let Some(host) = self.host.clone() else {
            self.queued.clear();
            return Task::none();
        };
        let mut tasks = Vec::new();
        while self.scanning.len() < MAX_CONCURRENT_SCANS
            && let Some((target, force)) = self.queued.pop_front()
        {
            let id = target.container_id.clone();
            self.scanning.insert(id);
            let epoch = self.scan_epoch;
            let host = host.clone();
            tasks.push(Task::perform(
                host.scan_container(target, force),
                move |report| Message::ReportReady(epoch, Box::new(report)),
            ));
        }
        Task::batch(tasks)
    }

    pub(crate) fn toolbar_controls<'a>(
        &'a self,
        active_count: usize,
        selected_target: Option<(ResourceId, String)>,
    ) -> Element<'a, Message> {
        let chip = |label: &'static str, f: Filter| {
            let active = self.filter == f;
            button(text(label).size(T.fonts.log_size).color(color(if active {
                T.text.primary
            } else {
                T.text.secondary
            })))
            .padding([U * 0.75, U * 2.])
            .style(ghost_button_style(active))
            .on_press(Message::Filter(f))
        };

        let scan_label = if self.is_scanning() {
            format!(
                "Scanning ({}/{})…",
                self.completed_in_batch,
                self.total_in_batch.max(1)
            )
        } else if self.reports.is_empty() {
            format!("Scan active ({active_count})")
        } else {
            "Re-scan".to_owned()
        };

        let can_scan = self.host.is_some() && !self.is_scanning() && active_count > 0;
        let scan_btn = button(
            text(scan_label)
                .size(T.fonts.log_size)
                .font(font_ui_medium()),
        )
        .padding([U, U * 2.5])
        .style(primary_button_style)
        .on_press_maybe(can_scan.then_some(Message::ScanAllActive));

        let selected_btn = selected_target.and_then(|(id, label)| {
            (self.host.is_some() && !self.is_scanning()).then(|| {
                button(text(format!("Scan {label}")).size(T.fonts.log_size))
                    .padding([U, U * 2.])
                    .style(secondary_button_style)
                    .on_press(Message::ScanResource(id, true))
            })
        });

        let mut bar = row![
            chip("All", Filter::All),
            chip("Crit/High", Filter::CriticalHigh),
            chip("Fixable", Filter::Fixable),
            chip("Updates", Filter::Updates),
            Space::new().width(Fill),
            container(
                text(self.scanner_label())
                    .size(T.fonts.log_size)
                    .color(color(T.text.secondary)),
            )
            .padding([U * 0.5, U * 1.75])
            .style(|_| container::Style {
                background: Some(color(T.bg.hover).into()),
                border: iced::border::rounded(U),
                ..Default::default()
            }),
        ]
        .spacing(U * 1.5)
        .align_y(Center)
        .width(Fill);
        if let Some(btn) = selected_btn {
            bar = bar.push(btn);
        }
        bar.push(scan_btn).into()
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn body_view<'a>(
        &'a self,
        store: &Store,
        backend: &BackendId,
        selected_target: Option<(ResourceId, String)>,
        can_apply_compose: &impl Fn(&ContainerScanReport) -> bool,
        has_compose_service: &impl Fn(&ResourceId) -> bool,
        can_browse_tags: bool,
        narrow: bool,
    ) -> Element<'a, Message> {
        let active_targets = collect_active_targets(store, backend);
        if self.reports.is_empty() && !self.is_scanning() {
            let subtitle = if active_targets.is_empty() {
                if selected_target.is_some() {
                    format!(
                        "No active containers · Selected target ready · Scanner: {}",
                        self.scanner_label()
                    )
                } else {
                    "No active containers on the current Docker host.".to_owned()
                }
            } else {
                format!(
                    "{} active container{} ready · Scanner: {}",
                    active_targets.len(),
                    if active_targets.len() == 1 { "" } else { "s" },
                    self.scanner_label()
                )
            };
            let mut empty = column![
                text("Scan containers, stacks, or images for known vulnerabilities and available updates")
                    .size(T.fonts.ui_size)
                    .font(font_ui_medium())
                    .color(color(T.text.primary)),
                text(subtitle)
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            ]
            .spacing(U * 1.5)
            .align_x(Center);
            if let Some((notice, is_err)) = &self.notice {
                empty = empty.push(text(notice.clone()).size(T.fonts.log_size).color(color(
                    if *is_err {
                        T.text.error
                    } else {
                        T.text.secondary
                    },
                )));
            }
            if self.host.is_some() {
                let mut actions = row![].spacing(U * 1.5).align_y(Center);
                let mut has_action = false;
                if !active_targets.is_empty() {
                    has_action = true;
                    actions = actions.push(
                        button(
                            text("Scan active containers")
                                .size(T.fonts.log_size)
                                .font(font_ui_medium()),
                        )
                        .padding([U * 1.25, U * 3.])
                        .style(primary_button_style)
                        .on_press(Message::ScanAllActive),
                    );
                }
                if let Some((sel_id, sel_label)) = selected_target {
                    has_action = true;
                    let btn = button(
                        text(format!("Scan {sel_label}"))
                            .size(T.fonts.log_size)
                            .font(font_ui_medium()),
                    )
                    .padding([U * 1.25, U * 3.])
                    .style(if active_targets.is_empty() {
                        primary_button_style
                    } else {
                        secondary_button_style
                    })
                    .on_press(Message::ScanResource(sel_id, true));
                    actions = actions.push(btn);
                }
                if has_action {
                    empty = empty.push(actions);
                }
            }
            return container(empty)
                .center(Fill)
                .style(|_| container::Style::default().background(color(T.bg.editor)))
                .into();
        }

        let sorted_rows = self.sorted_filtered_rows(store);
        let selected_id = self
            .selected
            .as_ref()
            .filter(|id| sorted_rows.iter().any(|r| r.id() == *id))
            .cloned()
            .or_else(|| sorted_rows.first().map(|r| r.id().clone()));

        let left_list: Element<'a, Message> = if sorted_rows.is_empty() {
            container(
                text("No containers match this filter")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            )
            .center(Fill)
            .into()
        } else {
            scrollable(
                column(
                    sorted_rows
                        .iter()
                        .map(|entry| self.container_row_view(entry, selected_id.as_ref())),
                )
                .width(Fill),
            )
            .width(Fill)
            .height(Fill)
            .into()
        };

        let right_detail = self.detail_view(
            selected_id.as_ref(),
            can_apply_compose,
            has_compose_service,
            can_browse_tags,
        );

        let pane: Element<'a, Message> =
            if narrow {
                column![
                    container(left_list).height(Length::Fixed(110.)),
                    container(Space::new()).height(1.0).width(Fill).style(|_| {
                        container::Style::default().background(color(T.border.divider))
                    }),
                    container(right_detail).height(Fill),
                ]
                .width(Fill)
                .height(Fill)
                .into()
            } else {
                row![
                    container(left_list)
                        .width(Length::FillPortion(42))
                        .height(Fill),
                    container(Space::new()).width(1.0).height(Fill).style(|_| {
                        container::Style::default().background(color(T.border.divider))
                    }),
                    container(right_detail)
                        .width(Length::FillPortion(58))
                        .height(Fill),
                ]
                .width(Fill)
                .height(Fill)
                .into()
            };
        container(pane)
            .width(Fill)
            .height(Fill)
            .style(|_| container::Style::default().background(color(T.bg.editor)))
            .into()
    }

    fn sorted_filtered_rows<'a>(&'a self, store: &Store) -> Vec<RowEntry<'a>> {
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        for report in self.reports.values() {
            seen.insert(report.container_id.clone());
            if matches_filter(report, self.filter) {
                rows.push(RowEntry::Scanned(report));
            }
        }
        if self.filter == Filter::All {
            for id in &self.scanning {
                if !seen.contains(id)
                    && let Some(target) = target_for_single_resource(store, id)
                {
                    rows.push(RowEntry::Scanning(target));
                }
            }
        }
        rows.sort_by_key(|a| a.sort_key());
        rows
    }

    fn container_row_view<'a>(
        &self,
        entry: &RowEntry<'a>,
        selected: Option<&ResourceId>,
    ) -> Element<'a, Message> {
        let id = entry.id().clone();
        let is_selected = selected == Some(&id);
        let (title, image, badge, badge_color, update_tag) = match entry {
            RowEntry::Scanned(r) => {
                let (title, image) = if r.container_id.kind == ResourceKind::Image {
                    let sub = if r.image_ref == r.container_name {
                        "Image".to_owned()
                    } else {
                        r.image_ref.clone()
                    };
                    (r.container_name.clone(), sub)
                } else {
                    let title = match (&r.service_name, &r.project_name) {
                        (Some(s), Some(p)) => format!("{s} · {p}"),
                        _ => r.container_name.clone(),
                    };
                    (title, r.image_ref.clone())
                };
                let c = r.counts();
                let (badge, badge_color) = if c.total() == 0 {
                    ("✓ Clean".to_owned(), T.status.ok)
                } else {
                    let mut parts = Vec::new();
                    if c.critical > 0 {
                        parts.push(format!("{}C", c.critical));
                    }
                    if c.high > 0 {
                        parts.push(format!("{}H", c.high));
                    }
                    if c.medium > 0 {
                        parts.push(format!("{}M", c.medium));
                    }
                    if c.low > 0 {
                        parts.push(format!("{}L", c.low));
                    }
                    if c.unknown > 0 {
                        parts.push(format!("{}?", c.unknown));
                    }
                    let color = if c.critical > 0 || c.high > 0 {
                        if is_selected {
                            T.text.error_on_selection
                        } else {
                            T.text.error
                        }
                    } else if c.medium > 0 {
                        if is_selected {
                            T.text.warn_card_title
                        } else {
                            T.status.warn
                        }
                    } else if is_selected {
                        T.text.secondary
                    } else {
                        T.text.muted
                    };
                    (parts.join(" "), color)
                };
                (
                    title,
                    image,
                    badge,
                    badge_color,
                    r.update.as_ref().map(|u| u.suggested_tag.clone()),
                )
            }
            RowEntry::Scanning(t) => {
                let (title, image) = if t.container_id.kind == ResourceKind::Image {
                    (t.container_name.clone(), "Image".to_owned())
                } else {
                    let title = match (&t.service_name, &t.project_name) {
                        (Some(s), Some(p)) => format!("{s} · {p}"),
                        _ => t.container_name.clone(),
                    };
                    (title, t.image_ref.clone())
                };
                (
                    title,
                    image,
                    "Scanning…".to_owned(),
                    if is_selected {
                        T.text.secondary
                    } else {
                        T.text.muted
                    },
                    None,
                )
            }
        };

        let mut line = row![
            column![
                text(title)
                    .size(T.fonts.log_size)
                    .font(font_ui_medium())
                    .color(color(T.text.primary)),
                text(image)
                    .size(T.fonts.log_size - 1.0)
                    .font(font_code())
                    .color(color(if is_selected {
                        T.text.secondary
                    } else {
                        T.text.muted
                    })),
            ]
            .spacing(U * 0.25)
            .width(Fill),
        ]
        .spacing(U * 1.5)
        .align_y(Center);

        if let Some(tag) = update_tag {
            line = line.push(
                text(format!("→ {tag}"))
                    .size(T.fonts.log_size - 0.5)
                    .font(font_code())
                    .color(color(if is_selected {
                        T.text.secondary
                    } else {
                        T.text.link_on_panel
                    })),
            );
        }
        line = line.push(
            text(badge)
                .size(T.fonts.log_size)
                .font(font_ui_medium())
                .color(color(badge_color)),
        );

        button(line)
            .width(Fill)
            .padding([U * 1.25, U * 2.5])
            .style(move |_, status| button::Style {
                background: Some(
                    color(if is_selected {
                        T.bg.selection
                    } else if status == button::Status::Hovered {
                        T.bg.hover
                    } else {
                        T.bg.editor
                    })
                    .into(),
                ),
                text_color: color(T.text.primary),
                ..Default::default()
            })
            .on_press(Message::Select(id))
            .into()
    }

    fn detail_view<'a>(
        &'a self,
        selected: Option<&ResourceId>,
        can_apply_compose: &impl Fn(&ContainerScanReport) -> bool,
        has_compose_service: &impl Fn(&ResourceId) -> bool,
        can_browse_tags: bool,
    ) -> Element<'a, Message> {
        let Some(id) = selected else {
            return container(
                text("Select a scanned container to view vulnerabilities and update options")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            )
            .center(Fill)
            .into();
        };

        if self.is_scanning_id(id) && !self.reports.contains_key(id) {
            return container(
                text("Scanning container packages and registry tags…")
                    .size(T.fonts.log_size)
                    .color(color(T.text.secondary)),
            )
            .center(Fill)
            .into();
        }

        let Some(report) = self.reports.get(id) else {
            return container(
                text("Select a scanned container")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            )
            .center(Fill)
            .into();
        };

        let mut content = column![].spacing(U * 2.).padding(U * 2.5).width(Fill);

        // Header row with target title, inspect link, and re-scan button.
        let header_title = if report.container_id.kind == ResourceKind::Image {
            format!("{} · Image", report.container_name)
        } else {
            match (&report.service_name, &report.project_name) {
                (Some(s), Some(p)) => format!("{s} · {p} ({})", report.container_name),
                _ => report.container_name.clone(),
            }
        };
        let header = row![
            text(header_title)
                .size(T.fonts.ui_size)
                .font(font_ui_semibold())
                .color(color(T.text.primary))
                .width(Fill),
            button(
                text("Inspect")
                    .size(T.fonts.log_size)
                    .color(color(T.text.link)),
            )
            .padding([U * 0.5, U * 1.5])
            .style(link_button_style(T.text.link))
            .on_press(Message::InspectContainer(report.container_id.clone())),
            button(text("Re-scan").size(T.fonts.log_size))
                .padding([U * 0.75, U * 1.75])
                .style(secondary_button_style)
                .on_press_maybe(
                    (!self.is_scanning_id(&report.container_id))
                        .then(|| Message::ScanOne(report.container_id.clone(), true)),
                ),
        ]
        .spacing(U * 1.5)
        .align_y(Center);
        content = content.push(header);

        if let Some((notice, is_err)) = &self.notice {
            content = content.push(
                text(notice.clone())
                    .size(T.fonts.log_size)
                    .color(color(if *is_err { T.text.error } else { T.status.ok })),
            );
        }

        // Update suggestion card.
        if let Some(update) = &report.update {
            let pull_cmd = format!("docker pull {}", update.suggested_ref);
            let pull_copied = self.is_copied(&pull_cmd);
            let mut actions = row![].spacing(U * 1.5).align_y(Center);
            if report.container_id.kind == ResourceKind::Container && can_apply_compose(report) {
                actions = actions.push(
                    button(
                        text("Apply in Compose")
                            .size(T.fonts.log_size)
                            .font(font_ui_medium()),
                    )
                    .padding([U, U * 2.25])
                    .style(primary_button_style)
                    .on_press(Message::ApplyUpdate(
                        report.container_id.clone(),
                        update.suggested_tag.clone(),
                    )),
                );
            } else if report.container_id.kind == ResourceKind::Container
                && has_compose_service(&report.container_id)
            {
                actions = actions.push(
                    button(text("Open in Compose").size(T.fonts.log_size))
                        .padding([U, U * 2.])
                        .style(secondary_button_style)
                        .on_press(Message::OpenInCompose(report.container_id.clone())),
                );
            }
            if can_browse_tags {
                actions = actions.push(
                    button(text("Browse tags…").size(T.fonts.log_size))
                        .padding([U, U * 2.])
                        .style(secondary_button_style)
                        .on_press(Message::BrowseTags(report.image_ref.clone())),
                );
            }
            actions = actions.push(
                button(
                    text(if pull_copied {
                        "Copied pull"
                    } else {
                        "Copy pull"
                    })
                    .size(T.fonts.log_size),
                )
                .padding([U, U * 2.])
                .style(secondary_button_style)
                .on_press(Message::CopyText(pull_cmd)),
            );

            let mut card_col = column![
                row![
                    text(format!(
                        "{}  →  {}",
                        update.current_ref, update.suggested_ref
                    ))
                    .size(T.fonts.log_size)
                    .font(font_code())
                    .color(color(T.text.primary))
                    .width(Fill),
                    update.major_tag.as_ref().map(|maj| {
                        text(format!("Major: {maj}"))
                            .size(T.fonts.log_size - 0.5)
                            .color(color(T.text.secondary))
                    }),
                ]
                .spacing(U * 1.5)
                .align_y(Center),
                text(update.reason.clone())
                    .size(T.fonts.log_size)
                    .color(color(T.text.secondary)),
                actions,
            ]
            .spacing(U * 1.25);
            let _ = &mut card_col;

            content = content.push(container(card_col).padding(U * 2.).width(Fill).style(|_| {
                container::Style {
                    background: Some(color(T.bg.panel).into()),
                    border: iced::Border {
                        color: color(T.border.divider),
                        width: 1.0,
                        radius: (U * 1.5).into(),
                    },
                    ..Default::default()
                }
            }));
        }

        // CVE rows.
        let filtered_vulns = filtered_vulns(report, self.filter);
        if report.vulnerabilities.is_empty() {
            content = content.push(
                container(
                    text("✓ No known vulnerabilities reported for this image.")
                        .size(T.fonts.log_size)
                        .color(color(T.status.ok)),
                )
                .padding([U * 1.5, 0.]),
            );
        } else if filtered_vulns.is_empty() {
            content = content.push(
                text("No vulnerabilities in this container match the active filter.")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            );
        } else {
            for vuln in filtered_vulns {
                content = content.push(self.vuln_row_view(vuln));
            }
        }

        // Footer metadata.
        let mut meta = format!("Source: {}", report.source.label());
        if let Some(note) = &report.note {
            meta.push_str(" · ");
            meta.push_str(note);
        }
        content = content.push(
            text(meta)
                .size(T.fonts.log_size - 0.5)
                .color(color(T.text.muted)),
        );

        scrollable(content).width(Fill).height(Fill).into()
    }

    fn vuln_row_view<'a>(&self, vuln: &'a Vulnerability) -> Element<'a, Message> {
        let (pill_bg, pill_fg) = match vuln.severity {
            VulnSeverity::Critical | VulnSeverity::High => (T.bg.error, T.text.error),
            VulnSeverity::Medium => (T.bg.warn, T.text.warn_card_title),
            VulnSeverity::Low | VulnSeverity::Unknown => (T.bg.panel, T.text.secondary),
        };
        let is_copied = self.is_copied(&vuln.id);
        let id_label = if is_copied {
            format!("{} ✓", vuln.id)
        } else {
            vuln.id.clone()
        };
        let sev_pill = container(
            text(vuln.severity.label())
                .size(T.fonts.log_size - 1.0)
                .font(font_ui_semibold())
                .color(color(pill_fg)),
        )
        .padding([U * 0.25, U * 1.25])
        .style(move |_| container::Style {
            background: Some(color(pill_bg).into()),
            border: iced::border::rounded(U),
            ..Default::default()
        });

        let fix_text = match &vuln.fixed_version {
            Some(fixed) => (format!("→ {fixed}"), T.status.ok),
            None => ("no fix yet".to_owned(), T.text.muted),
        };

        let top_row = row![
            sev_pill,
            button(
                text(id_label)
                    .size(T.fonts.log_size)
                    .font(font_code())
                    .color(color(T.text.link_on_panel)),
            )
            .padding([0., U])
            .style(link_button_style(T.text.link_on_panel))
            .on_press(Message::CopyText(vuln.id.clone())),
            text(format!("{} {}", vuln.package, vuln.installed_version))
                .size(T.fonts.log_size)
                .font(font_code())
                .color(color(T.text.primary))
                .width(Fill),
            text(fix_text.0)
                .size(T.fonts.log_size)
                .font(font_code())
                .color(color(fix_text.1)),
        ]
        .spacing(U * 1.5)
        .align_y(Center);

        let mut col = column![top_row].spacing(U * 0.5);
        if !vuln.summary.is_empty() {
            col = col.push(
                text(vuln.summary.clone())
                    .size(T.fonts.log_size - 0.5)
                    .color(color(T.text.secondary))
                    .wrapping(text::Wrapping::WordOrGlyph),
            );
        }

        container(col)
            .padding([U * 1.25, U * 1.75])
            .width(Fill)
            .style(|_| container::Style {
                background: Some(color(T.bg.panel).into()),
                border: iced::border::rounded(U),
                ..Default::default()
            })
            .into()
    }

    fn is_copied(&self, val: &str) -> bool {
        self.copied
            .as_ref()
            .is_some_and(|(v, at)| v == val && at.elapsed() < COPY_FLASH)
    }
}

enum RowEntry<'a> {
    Scanned(&'a ContainerScanReport),
    Scanning(ScanTarget),
}

impl<'a> RowEntry<'a> {
    fn id(&self) -> &ResourceId {
        match self {
            RowEntry::Scanned(r) => &r.container_id,
            RowEntry::Scanning(t) => &t.container_id,
        }
    }

    fn sort_key(&self) -> (u8, std::cmp::Reverse<usize>, String) {
        match self {
            RowEntry::Scanned(r) => {
                let c = r.counts();
                let tier = match r.worst_severity() {
                    Some(VulnSeverity::Critical) => 0,
                    Some(VulnSeverity::High) => 1,
                    Some(VulnSeverity::Medium) => 2,
                    Some(VulnSeverity::Low) => 3,
                    Some(VulnSeverity::Unknown) => 4,
                    None => 5,
                };
                (tier, std::cmp::Reverse(c.total()), r.container_name.clone())
            }
            RowEntry::Scanning(t) => (6, std::cmp::Reverse(0), t.container_name.clone()),
        }
    }
}

fn matches_filter(report: &ContainerScanReport, filter: Filter) -> bool {
    match filter {
        Filter::All => true,
        Filter::CriticalHigh => {
            let c = report.counts();
            c.critical + c.high > 0
        }
        Filter::Fixable => report.fixable_count() > 0,
        Filter::Updates => report.update.is_some(),
    }
}

fn filtered_vulns(report: &ContainerScanReport, filter: Filter) -> Vec<&Vulnerability> {
    report
        .vulnerabilities
        .iter()
        .filter(|v| match filter {
            Filter::All | Filter::Updates => true,
            Filter::CriticalHigh => {
                matches!(v.severity, VulnSeverity::Critical | VulnSeverity::High)
            }
            Filter::Fixable => v.fixed_version.is_some(),
        })
        .collect()
}

pub(crate) fn is_active_container(snapshot: &dockyard_core::ResourceSnapshot) -> bool {
    snapshot.id.kind == ResourceKind::Container
        && match snapshot.health {
            Health::Running | Health::Healthy | Health::Starting | Health::Restarting => true,
            Health::Degraded { .. } => {
                snapshot.detail.get("running") == Some(&serde_json::Value::Bool(true))
            }
            _ => false,
        }
}

pub(crate) fn collect_active_targets(store: &Store, backend: &BackendId) -> Vec<ScanTarget> {
    store
        .by_kind(backend, ResourceKind::Container)
        .into_iter()
        .filter_map(|id| target_for_active_container(store, &id))
        .collect()
}

pub(crate) fn scannable_label(store: &Store, id: &ResourceId) -> Option<String> {
    let snap = store.get(id)?;
    let valid = match id.kind {
        ResourceKind::Container | ResourceKind::Image => {
            target_for_single_resource(store, id).is_some()
        }
        ResourceKind::ComposeService | ResourceKind::ComposeProject => {
            !collect_targets_for_resource(store, id).is_empty()
        }
        _ => false,
    };
    valid.then(|| truncate_label(&snap.name, 22))
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i + 1 == max_chars && s.chars().count() > max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

pub(crate) fn collect_targets_for_resource(store: &Store, id: &ResourceId) -> Vec<ScanTarget> {
    let mut out = Vec::new();
    match id.kind {
        ResourceKind::Container | ResourceKind::Image => {
            if let Some(target) = target_for_single_resource(store, id) {
                out.push(target);
            }
        }
        ResourceKind::ComposeService => {
            for child in store.children(id) {
                if child.kind == ResourceKind::Container
                    && let Some(target) = target_for_container(store, &child)
                {
                    out.push(target);
                }
            }
        }
        ResourceKind::ComposeProject => {
            for svc in store.children(id) {
                if svc.kind == ResourceKind::ComposeService {
                    for child in store.children(&svc) {
                        if child.kind == ResourceKind::Container
                            && let Some(target) = target_for_container(store, &child)
                        {
                            out.push(target);
                        }
                    }
                }
            }
        }
        _ => {}
    }
    out
}

fn target_for_active_container(store: &Store, id: &ResourceId) -> Option<ScanTarget> {
    let snap = store.get(id)?;
    if !is_active_container(&snap) {
        return None;
    }
    target_from_snapshot(snap)
}

fn target_for_container(store: &Store, id: &ResourceId) -> Option<ScanTarget> {
    let snap = store.get(id)?;
    (snap.id.kind == ResourceKind::Container)
        .then(|| target_from_snapshot(snap))
        .flatten()
}

fn target_for_single_resource(store: &Store, id: &ResourceId) -> Option<ScanTarget> {
    let snap = store.get(id)?;
    match snap.id.kind {
        ResourceKind::Container => target_from_snapshot(snap),
        ResourceKind::Image => target_for_image(snap),
        _ => None,
    }
}

fn target_for_image(snap: dockyard_core::ResourceSnapshot) -> Option<ScanTarget> {
    if snap.id.kind != ResourceKind::Image {
        return None;
    }
    let repo_tag = snap
        .detail
        .get("repo_tags")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim))
                .find(|s| !s.is_empty() && *s != "<none>:<none>" && *s != "<none>")
        });
    let detail_tag = snap
        .detail
        .get("tag")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "<none>:<none>" && *s != "<none>");
    let name_tag =
        Some(snap.name.trim()).filter(|s| !s.is_empty() && *s != "<none>:<none>" && *s != "<none>");
    let image_ref = repo_tag.or(detail_tag).or(name_tag)?.to_owned();
    let image_digest = snap
        .id
        .key
        .starts_with("sha256:")
        .then(|| snap.id.key.clone());
    Some(ScanTarget {
        container_id: snap.id,
        container_name: image_ref.clone(),
        service_name: None,
        project_name: None,
        image_ref,
        image_digest,
    })
}

fn target_from_snapshot(snap: dockyard_core::ResourceSnapshot) -> Option<ScanTarget> {
    let image_ref = snap
        .detail
        .get("image")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let image_digest = snap
        .detail
        .get("image_digest")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let service_name = snap
        .labels
        .get("com.docker.compose.service")
        .filter(|s| !s.is_empty())
        .cloned();
    let project_name = snap
        .labels
        .get("com.docker.compose.project")
        .filter(|s| !s.is_empty())
        .cloned();
    Some(ScanTarget {
        container_id: snap.id,
        container_name: snap.name,
        service_name,
        project_name,
        image_ref,
        image_digest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendEvent, FakeBackend, ImageUpdateSuggestion, ScanSource};
    use std::sync::Arc;

    struct DummyHost;
    impl SecurityHost for DummyHost {
        fn status(&self) -> ScannerStatus {
            ScannerStatus {
                available_clis: Vec::new(),
                builtin_osv: false,
                simulated: true,
            }
        }
        fn scan_container(
            &self,
            target: ScanTarget,
            _force: bool,
        ) -> Pin<Box<dyn Future<Output = ContainerScanReport> + Send>> {
            Box::pin(async move {
                ContainerScanReport {
                    container_id: target.container_id,
                    container_name: target.container_name,
                    service_name: target.service_name,
                    project_name: target.project_name,
                    image_ref: target.image_ref,
                    image_digest: target.image_digest,
                    scanned_at: jiff::Timestamp::UNIX_EPOCH,
                    source: ScanSource::Simulated,
                    vulnerabilities: Vec::new(),
                    update: None,
                    note: None,
                }
            })
        }
        fn clear_cache(&self) {}
    }

    fn fixture() -> (Store, BackendId) {
        let store = Store::new(Default::default());
        let fake = FakeBackend::mockup(Default::default()).remove(0);
        for r in &fake.data().resources {
            store.apply(BackendEvent::Upsert(r.clone()));
        }
        (store, fake.id())
    }

    fn report(
        id: ResourceId,
        name: &str,
        sevs: &[VulnSeverity],
        with_update: bool,
    ) -> ContainerScanReport {
        ContainerScanReport {
            container_id: id,
            container_name: name.into(),
            service_name: None,
            project_name: None,
            image_ref: "img:1".into(),
            image_digest: None,
            scanned_at: jiff::Timestamp::UNIX_EPOCH,
            source: ScanSource::Simulated,
            vulnerabilities: sevs
                .iter()
                .enumerate()
                .map(|(i, s)| Vulnerability {
                    id: format!("CVE-2025-{i}"),
                    aliases: Vec::new(),
                    severity: *s,
                    cvss: None,
                    package: "pkg".into(),
                    installed_version: "1.0".into(),
                    fixed_version: (*s >= VulnSeverity::High).then(|| "1.1".into()),
                    summary: "desc".into(),
                    url: None,
                })
                .collect(),
            update: with_update.then(|| ImageUpdateSuggestion {
                current_ref: "img:1".into(),
                current_tag: "1".into(),
                suggested_tag: "1.1".into(),
                suggested_ref: "img:1.1".into(),
                major_tag: None,
                reason: "fix".into(),
            }),
            note: None,
        }
    }

    #[test]
    fn collects_only_active_containers_and_excludes_exited_redis() {
        let (store, backend) = fixture();
        let targets = collect_active_targets(&store, &backend);
        assert_eq!(targets.len(), 4);
        assert!(!targets.iter().any(|t| t.container_name.contains("redis")));
    }

    #[test]
    fn batch_queue_limits_concurrency_to_three_and_ignores_stale_epochs() {
        let (store, backend) = fixture();
        let mut panel = Panel::new(Some(Arc::new(DummyHost)));
        let (_, _) = panel.update(Message::ScanAllActive, &store, &backend);
        assert_eq!(panel.scanning.len(), MAX_CONCURRENT_SCANS);
        assert_eq!(panel.queued.len(), 1);
        assert_eq!(panel.total_in_batch, 4);

        let first_id = panel.scanning.iter().next().unwrap().clone();
        let stale = Box::new(report(
            first_id.clone(),
            "stale",
            &[VulnSeverity::Critical],
            false,
        ));
        let (_, accepted) = panel.update(Message::ReportReady(999, stale), &store, &backend);
        assert!(accepted.is_none());
        assert!(panel.reports.is_empty());

        let fresh = Box::new(report(first_id, "fresh", &[VulnSeverity::Critical], true));
        let (_, accepted) = panel.update(Message::ReportReady(0, fresh), &store, &backend);
        assert!(accepted.is_some());
        assert_eq!(panel.reports.len(), 1);
        assert_eq!(panel.scanning.len(), MAX_CONCURRENT_SCANS);
        assert!(panel.queued.is_empty());

        panel.reset();
        assert!(panel.reports.is_empty());
        assert!(!panel.is_scanning());
    }

    #[test]
    fn sorts_worst_first_and_filters_accurately() {
        let (store, backend) = fixture();
        let mut panel = Panel::new(Some(Arc::new(DummyHost)));
        let c1 = ResourceId::new(&backend, ResourceKind::Container, "c1");
        let c2 = ResourceId::new(&backend, ResourceKind::Container, "c2");
        let c3 = ResourceId::new(&backend, ResourceKind::Container, "c3");

        let r_med = report(c1.clone(), "med", &[VulnSeverity::Medium], false);
        let r_crit = report(c2.clone(), "crit", &[VulnSeverity::Critical], true);
        let r_clean = report(c3.clone(), "clean", &[], false);
        panel.reports.insert(c1, r_med);
        panel.reports.insert(c2, r_crit);
        panel.reports.insert(c3, r_clean);

        let rows = panel.sorted_filtered_rows(&store);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].id().key, "c2");
        assert_eq!(rows[1].id().key, "c1");
        assert_eq!(rows[2].id().key, "c3");

        panel.filter = Filter::CriticalHigh;
        assert_eq!(panel.sorted_filtered_rows(&store).len(), 1);
        panel.filter = Filter::Fixable;
        assert_eq!(panel.sorted_filtered_rows(&store).len(), 1);
        panel.filter = Filter::Updates;
        assert_eq!(panel.sorted_filtered_rows(&store).len(), 1);
    }

    #[test]
    fn selective_targets_cover_stopped_containers_stacks_services_and_images() {
        let (store, backend) = fixture();
        let mut panel = Panel::new(Some(Arc::new(DummyHost)));

        // Stopped/exited container in FakeBackend (e.g. dev-stack-redis-1).
        let redis_id = store
            .by_kind(&backend, ResourceKind::Container)
            .into_iter()
            .find(|id| store.get(id).is_some_and(|s| s.name == "dev-stack-redis-1"))
            .expect("dev-stack-redis-1 container");
        let redis_targets = collect_targets_for_resource(&store, &redis_id);
        assert_eq!(redis_targets.len(), 1);
        assert_eq!(redis_targets[0].container_id, redis_id);

        // Compose stack collects all member containers (active + stopped).
        let stack_id = store
            .by_kind(&backend, ResourceKind::ComposeProject)
            .into_iter()
            .next()
            .expect("compose stack");
        let stack_targets = collect_targets_for_resource(&store, &stack_id);
        assert!(stack_targets.len() >= 2);
        assert!(scannable_label(&store, &stack_id).is_some());

        // Compose service collects its container(s).
        let svc_id = store
            .by_kind(&backend, ResourceKind::ComposeService)
            .into_iter()
            .next()
            .expect("compose service");
        assert!(!collect_targets_for_resource(&store, &svc_id).is_empty());

        // Standalone image creates an image ScanTarget and survives prune().
        let image_id = store
            .by_kind(&backend, ResourceKind::Image)
            .into_iter()
            .next()
            .expect("image");
        let img_targets = collect_targets_for_resource(&store, &image_id);
        assert_eq!(img_targets.len(), 1);
        assert_eq!(img_targets[0].container_id, image_id);

        let _ = panel.update(
            Message::ScanResource(image_id.clone(), true),
            &store,
            &backend,
        );
        assert!(panel.is_scanning_id(&image_id));
        let img_report = report(
            image_id.clone(),
            "postgres:16-alpine",
            &[VulnSeverity::High],
            false,
        );
        let (_, accepted) = panel.update(
            Message::ReportReady(0, Box::new(img_report)),
            &store,
            &backend,
        );
        assert!(accepted.is_some());
        panel.prune(&store, &backend);
        assert!(panel.report_for(&image_id).is_some());

        // Volumes / networks are not scannable.
        if let Some(vol_id) = store
            .by_kind(&backend, ResourceKind::Volume)
            .into_iter()
            .next()
        {
            assert!(collect_targets_for_resource(&store, &vol_id).is_empty());
            assert!(scannable_label(&store, &vol_id).is_none());
        }
    }
}
