//! Resource-aware details for the selected item in the services tree.

use crate::{
    T, color, diagnostics::Diagnostics, font_code, font_code_medium, font_ui_medium,
    font_ui_semibold, ghost_button_style, link_button_style, tooltip_box,
};
use dockyard_core::{
    ContainerScanReport, Health,
    ids::{ResourceId, ResourceKind},
    store::Store,
};
use dockyard_diagnostics::{Finding, FindingKind, Severity};
use dockyard_editor::{ImageUpdateInfo, ImageUpdateStatus, VersionMatchKind};
use iced::{
    Alignment, Element, Length, Point, Size,
    widget::{
        Space, button, canvas, column, container, progress_bar, row, scrollable, text, tooltip,
    },
};
use serde_json::Value;

pub(crate) struct DriftNotice {
    pub field: String,
    pub live: String,
    pub file: String,
}

pub(crate) enum SecurityState<'a, M> {
    NotScanned {
        on_scan: Option<M>,
    },
    Scanning,
    Scanned {
        report: &'a ContainerScanReport,
        on_view: M,
        on_rescan: Option<M>,
        on_apply: Option<M>,
        on_copy_pull: Option<M>,
    },
    GroupScanned {
        scanned: usize,
        total: usize,
        counts: dockyard_core::VulnCounts,
        updates: usize,
        on_view: M,
        on_rescan: Option<M>,
    },
}

pub(crate) enum LatestImageState<'a, M> {
    Loading,
    Ready {
        info: &'a ImageUpdateInfo,
        on_pin: Option<(String, M)>,
        on_browse: Option<M>,
        on_copy_pull: Option<M>,
        on_refresh: M,
    },
}

pub(crate) struct Links<N, F, D, C, M> {
    pub navigate: N,
    pub show_fix: F,
    pub show_definition: D,
    pub copy: C,
    pub toggle_labels: M,
    pub investigate: fn(FindingKind) -> M,
    pub investigate_stack: M,
}

/// Render details for a selection. The inspector owns the snapshot and strings it displays,
/// so the returned element does not borrow from the store.
#[allow(clippy::too_many_arguments)]
pub(crate) fn view<'a, M: Clone + 'a>(
    store: &Store,
    diagnostics: &Diagnostics,
    selected: Option<&ResourceId>,
    wide: bool,
    panel_width: Length,
    labels_expanded: bool,
    copied_label: Option<&str>,
    drift: (&[DriftNotice], Option<M>),
    security: Option<SecurityState<'a, M>>,
    latest_image: Option<LatestImageState<'a, M>>,
    links: Links<
        impl Fn(ResourceId) -> M + 'a,
        impl Fn(&str) -> Option<M>,
        impl Fn(&ResourceId) -> Option<M>,
        impl Fn(String, String) -> M + Copy + 'a,
        M,
    >,
    actions: impl FnOnce(&dockyard_core::ResourceSnapshot) -> Option<Element<'a, M>>,
) -> Element<'a, M> {
    let Some(snapshot) = selected.and_then(|id| store.get(id)) else {
        let empty_content: Element<'_, M> = if panel_width == Length::Fill {
            crate::logo::welcome_lockup("Select a resource to inspect")
        } else {
            column![
                crate::logo::view(44.0),
                text("Select a resource to inspect")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            ]
            .spacing(unit(3.0))
            .align_x(Alignment::Center)
            .into()
        };
        let empty = container(empty_content).center(Length::Fill);
        return container(column![empty].height(Length::Fill))
            .width(panel_width)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(color(T.bg.panel).into()),
                ..Default::default()
            })
            .into();
    };

    let controls = matches!(
        snapshot.id.kind,
        ResourceKind::Container | ResourceKind::Image
    )
    .then(|| actions(&snapshot))
    .flatten();
    let detail = snapshot.detail;
    let stats = store.latest_stats(&snapshot.id);
    // Stopped containers keep their last samples, but their sparkline shows "—".
    let live = matches!(
        snapshot.health,
        Health::Running
            | Health::Healthy
            | Health::Starting
            | Health::Restarting
            | Health::Degraded { .. }
    );
    let kind = kind_label(snapshot.id.kind).to_lowercase();
    let now = jiff::Timestamp::now();
    let base_state = health_label(&snapshot.health);
    let state = if snapshot.id.kind == ResourceKind::Container {
        match snapshot.health {
            Health::Running | Health::Healthy | Health::Starting => detail["started_at"]
                .as_str()
                .and_then(|ts| relative_age(ts, now))
                .map(|age| format!("{base_state} · up {age}"))
                .unwrap_or(base_state),
            Health::Exited { .. } => detail["finished_at"]
                .as_str()
                .and_then(|ts| relative_age(ts, now))
                .map(|age| format!("{base_state} · {age} ago"))
                .unwrap_or(base_state),
            _ => base_state,
        }
    } else {
        base_state
    };
    let status_color = health_color(&snapshot.health);
    let (tile_bg, tile_fg) = tile_colors(&snapshot.health, snapshot.id.kind);
    let icon = canvas(ResourceIcon {
        kind: snapshot.id.kind,
        tint: tile_fg,
    })
    .width(18.0)
    .height(18.0);
    let tile = container(icon)
        .center(34.0)
        .style(move |_| container::Style {
            background: Some(color(tile_bg).into()),
            border: iced::border::rounded(unit(2.0)),
            ..Default::default()
        });
    let status_text_color = match snapshot.health {
        Health::Running | Health::Healthy => T.status.ok,
        Health::Starting | Health::Restarting | Health::Degraded { .. } => T.status.warn,
        Health::Exited {
            code: 0,
            oom: false,
        } => T.text.secondary,
        Health::Exited { .. } | Health::CrashLoop { .. } => T.text.error,
        _ => T.text.secondary,
    };
    let mut sub_row = row![
        text("●").size(T.fonts.log_size).color(color(status_color)),
        text(state)
            .size(T.fonts.log_size)
            .color(color(status_text_color)),
    ]
    .spacing(unit(1.5))
    .align_y(Alignment::Center);
    if let Some(msg) = (links.show_definition)(&snapshot.id) {
        sub_row = sub_row.push(Space::new().width(Length::Fill)).push(
            button(
                text("Show in Compose ↗")
                    .size(T.fonts.log_size)
                    .color(color(T.text.link_on_panel)),
            )
            .padding([unit(0.5), unit(1.0)])
            .style(link_button_style(T.text.link_on_panel))
            .on_press(msg),
        );
    }
    let resource_header = row![
        tile,
        column![
            text(snapshot.name.clone())
                .size(T.fonts.ui_size + 1.0)
                .font(font_ui_semibold())
                .color(color(T.text.primary))
                .wrapping(text::Wrapping::WordOrGlyph)
                .width(Length::Fill),
            sub_row,
        ]
        .spacing(unit(0.5))
        .width(Length::Fill),
    ]
    .spacing(unit(2.5))
    .align_y(Alignment::Center);

    let (own_cards, elsewhere_cards) = finding_cards(
        store,
        diagnostics,
        &snapshot.id,
        &links.navigate,
        &links.show_fix,
        links.investigate,
    );

    let mut body = column![resource_header].spacing(unit(3.0));
    if matches!(
        snapshot.id.kind,
        ResourceKind::ComposeProject | ResourceKind::ComposeService
    ) {
        body = body.push(
            button(text("Investigate in Assistant").size(T.fonts.log_size))
                .padding([unit(0.75), unit(1.0)])
                .style(link_button_style(T.text.link_on_panel))
                .on_press(links.investigate_stack),
        );
    }
    for card in own_cards {
        body = body.push(card);
    }
    if !drift.0.is_empty() {
        body = body.push(drift_card(drift.0, drift.1));
    }

    match snapshot.id.kind {
        ResourceKind::Container => {
            body = body.push(separator());
            body = body.push(field_mono("Image", string(&detail, "image"), &links.copy));
            if let Some(latest) = latest_image {
                body = body.push(latest_image_card(latest));
            }
            body = body.push(field_mono("Ports", ports(&detail), &links.copy));
            body = body.push(separator());
            body = body.push(section("RESOURCE USAGE"));
            if let Some(s) = stats {
                let limit = s
                    .mem_limit_bytes
                    .or_else(|| number(&detail, "mem_limit_bytes"));
                let pct = limit
                    .filter(|v| *v > 0)
                    .map(|v| s.mem_bytes as f32 / v as f32)
                    .unwrap_or(0.0);
                let cpu = s.cpu_percent;
                let memory = s.mem_bytes;
                let cpu_metric = metric(
                    "CPU",
                    format!("{cpu:.1}%"),
                    cpu / 100.0,
                    if cpu > 90.0 {
                        T.status.warn
                    } else {
                        T.text.link
                    },
                );
                let mem_color = if pct > 0.95 {
                    T.status.error
                } else if pct > 0.85 {
                    T.status.warn
                } else {
                    T.text.link
                };
                let mem_metric = metric(
                    "Memory",
                    format!(
                        "{} / {}",
                        bytes(memory),
                        limit.map(bytes).unwrap_or_else(|| "—".into())
                    ),
                    pct,
                    mem_color,
                );
                let metrics: Element<'a, M> = if wide {
                    row![cpu_metric, mem_metric].spacing(unit(4.0)).into()
                } else {
                    column![cpu_metric, mem_metric].spacing(unit(2.0)).into()
                };
                body = body.push(metrics);
                if live {
                    let series = crate::sparkline::series(&store.stats(&snapshot.id), limit);
                    body = body.push(crate::sparkline::view(
                        series,
                        format!("{cpu:.1}%"),
                        bytes(memory),
                    ));
                } else {
                    body = body.push(crate::sparkline::unavailable());
                }
                body = body.push(
                    row![
                        text("Net I/O")
                            .size(T.fonts.log_size)
                            .color(color(T.text.muted)),
                        Space::new().width(Length::Fill),
                        text(format!(
                            "↓ {}   ↑ {}",
                            bytes(s.net_rx_bytes),
                            bytes(s.net_tx_bytes)
                        ))
                        .size(T.fonts.log_size)
                        .color(color(T.text.primary)),
                    ]
                    .align_y(Alignment::Center),
                );
            } else {
                body = body.push(field("CPU", "No samples yet"));
                body = body.push(field("Memory", "No samples yet"));
            }
            if let Some(controls) = controls {
                body = body.push(separator()).push(controls);
            }
            if let Some(sec) = security {
                body = body.push(separator()).push(security_card(sec));
            }
            body = body.push(separator()).push(section("CONTAINER DETAILS"));
            let mut settings = column![
                field("Network", string(&detail, "network")),
                field("Restart policy", string(&detail, "restart")),
            ]
            .spacing(unit(1.75));
            if let Some(restarts) = number(&detail, "restart_count").filter(|n| *n > 0) {
                settings = settings.push(field("Restarts", restarts.to_string()));
            }
            let digest_full = string(&detail, "image_digest");
            let digest_row = abbreviated_field("Digest", &digest_full, &links.copy);
            let identifiers = column![
                field_mono("Container ID", snapshot.id.key.clone(), &links.copy),
                digest_row,
            ]
            .spacing(unit(1.75));
            body = if wide {
                body.push(row![settings, identifiers].spacing(unit(4.)))
            } else {
                body.push(settings).push(identifiers)
            };
            for (label, value) in container_details(&detail) {
                body = body.push(field_mono(label, value, &links.copy));
            }
        }
        ResourceKind::ComposeProject => {
            body = body.push(separator());
            let children = store.children(&snapshot.id);
            let services = children
                .iter()
                .filter(|id| id.kind == ResourceKind::ComposeService)
                .count();
            let running = children
                .iter()
                .filter_map(|id| store.get(id))
                .filter(|r| {
                    matches!(
                        r.health,
                        dockyard_core::health::Health::Running
                            | dockyard_core::health::Health::Healthy
                    )
                })
                .count();
            body = body.push(section("COMPOSE PROJECT"));
            body = body.push(field("Services", format!("{services}")));
            body = body.push(field("Running", format!("{running} of {services}")));
            body = body.push(field("Backend", snapshot.id.backend.0.clone()));
            if !snapshot.labels.is_empty() {
                body = body.push(field("Labels", snapshot.labels.len().to_string()));
            }
            if let Some(sec) = security {
                body = body.push(separator()).push(security_card(sec));
            }
            body = body.push(separator()).push(section("SERVICES"));
            for id in children
                .iter()
                .filter(|id| id.kind == ResourceKind::ComposeService)
            {
                if let Some(service) = store.get(id) {
                    body = body.push(navigate_row(
                        service.id.clone(),
                        service.name.clone(),
                        &service.health,
                        &links.navigate,
                    ));
                }
            }
        }
        ResourceKind::ComposeService => {
            body = body.push(separator()).push(section("SERVICE"));
            body = body.push(field("Project", string(&detail, "project")));
            body = body.push(field_mono("Image", string(&detail, "image"), &links.copy));
            if let Some(latest) = latest_image {
                body = body.push(latest_image_card(latest));
            }
            let children = store.children(&snapshot.id);
            body = body.push(field("Containers", children.len().to_string()));
            for id in children {
                if let Some(child) = store.get(&id) {
                    body = body.push(navigate_row(
                        child.id.clone(),
                        child.name.clone(),
                        &child.health,
                        &links.navigate,
                    ));
                }
            }
            if let Some(sec) = security {
                body = body.push(separator()).push(security_card(sec));
            }
        }
        ResourceKind::Image => {
            body = body.push(separator()).push(section("IMAGE"));
            body = body.push(field_mono("Tag", string(&detail, "tag"), &links.copy));
            body = body.push(field_mono("Image ID", snapshot.id.key.clone(), &links.copy));
            body = body.push(field(
                "Size",
                number(&detail, "size_bytes")
                    .map(bytes)
                    .unwrap_or_else(|| "—".into()),
            ));
            body = body.push(field("Created", string(&detail, "created")));
            if let Some(controls) = controls {
                body = body.push(separator()).push(controls);
            }
            if let Some(sec) = security {
                body = body.push(separator()).push(security_card(sec));
            }
        }
        ResourceKind::Volume => {
            body = body.push(separator()).push(section("VOLUME"));
            body = body.push(field("Driver", string(&detail, "driver")));
            body = body.push(field_mono(
                "Mount point",
                string(&detail, "mountpoint"),
                &links.copy,
            ));
            body = body.push(field("Scope", string(&detail, "scope")));
            body = body.push(field("Attached to", string(&detail, "container")));
        }
        ResourceKind::Network => {
            body = body.push(separator()).push(section("NETWORK"));
            body = body.push(field("Driver", string(&detail, "driver")));
            body = body.push(field_mono("Subnet", string(&detail, "subnet"), &links.copy));
            body = body.push(field_mono(
                "Gateway",
                string(&detail, "gateway"),
                &links.copy,
            ));
            body = body.push(field("Scope", string(&detail, "scope")));
            body = body.push(field(
                "Connected containers",
                number(&detail, "containers")
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "—".into()),
            ));
        }
        _ => {
            body = body.push(separator()).push(section("RESOURCE DETAILS"));
            for (key, value) in detail.as_object().into_iter().flatten() {
                body = body.push(field(key.replace('_', " "), display(value)));
            }
            if detail.as_object().is_none_or(|o| o.is_empty()) {
                body = body.push(field("Backend", snapshot.id.backend.0.clone()));
                body = body.push(field_mono(
                    "Resource ID",
                    snapshot.id.key.clone(),
                    &links.copy,
                ));
            }
        }
    }
    for card in elsewhere_cards {
        body = body.push(card);
    }
    if !snapshot.labels.is_empty() {
        body = body.push(separator());
        let label_count = snapshot.labels.len();
        if label_count <= 3 {
            body = body.push(section(format!("LABELS ({label_count})")));
        } else {
            let arrow = if labels_expanded { "▾" } else { "▸" };
            body = body.push(
                button(
                    text(format!("{arrow} LABELS ({label_count})"))
                        .size(T.fonts.log_size)
                        .color(color(T.text.muted)),
                )
                .padding([unit(0.5), unit(1.0)])
                .style(ghost_button_style(false))
                .on_press(links.toggle_labels),
            );
        }
        if label_count <= 3 || labels_expanded {
            for (key, value) in &snapshot.labels {
                body = body.push(
                    column![
                        text(key.clone())
                            .size(T.fonts.log_size)
                            .color(color(T.text.muted))
                            .wrapping(text::Wrapping::WordOrGlyph),
                        text(value.clone())
                            .size(T.fonts.log_size)
                            .font(font_code())
                            .color(color(T.text.secondary))
                            .wrapping(text::Wrapping::WordOrGlyph),
                    ]
                    .spacing(unit(0.75)),
                );
            }
        }
    }
    // Key the scroll state by store insertion so a newly selected resource starts at the top.
    let key = store.first_seen_version(&snapshot.id);
    let scroll = scrollable(container(body).padding([unit(3.0), unit(3.5)]))
        .spacing(unit(2.))
        .width(Length::Fill)
        .height(Length::Fill);
    container(
        column![
            copied_label.map(|_| panel_header(&kind, copied_label)),
            iced::widget::keyed_column([(key, scroll.into())]).height(Length::Fill),
        ]
        .height(Length::Fill),
    )
    .width(panel_width)
    .height(Length::Fill)
    .style(|_| container::Style {
        background: Some(color(T.bg.panel).into()),
        ..Default::default()
    })
    .into()
}

fn panel_header<'a, M: 'a>(kind: &str, copied_label: Option<&str>) -> Element<'a, M> {
    let mut row_items = row![
        text(kind.to_owned())
            .font(font_ui_semibold())
            .size(T.fonts.ui_size)
            .color(color(T.text.primary)),
        Space::new().width(Length::Fill),
    ]
    .spacing(unit(2.0))
    .align_y(Alignment::Center);
    if let Some(copied) = copied_label {
        row_items = row_items.push(
            container(
                text(format!("Copied {copied}"))
                    .size(11.0)
                    .font(font_ui_medium())
                    .color(color(T.status.ok)),
            )
            .padding([unit(0.5), unit(1.5)])
            .style(|_| container::Style {
                background: Some(color(T.bg.ok).into()),
                border: iced::border::rounded(unit(1.0)),
                ..Default::default()
            }),
        );
    }
    container(row_items)
        .padding([0.0, unit(3.0)])
        .height(T.sizes.panel_header)
        .center_y(T.sizes.panel_header)
        .width(Length::Fill)
        .style(|_| container::Style::default().background(color(T.bg.panel)))
        .into()
}

fn tile_colors(health: &Health, kind: ResourceKind) -> (crate::theme::Rgba, crate::theme::Rgba) {
    if kind != ResourceKind::Container {
        return (T.bg.hover, T.text.secondary);
    }
    match health {
        Health::Running | Health::Healthy => (T.bg.ok, T.status.ok),
        Health::Starting | Health::Restarting | Health::Degraded { .. } => {
            (T.bg.warn, T.status.warn)
        }
        Health::Exited {
            code: 0,
            oom: false,
        } => (T.bg.hover, T.text.secondary),
        Health::Exited { .. } | Health::CrashLoop { .. } => (T.bg.error, T.status.error),
        _ => (T.bg.hover, T.text.secondary),
    }
}

struct ResourceIcon {
    kind: ResourceKind,
    tint: crate::theme::Rgba,
}

impl<M> canvas::Program<M> for ResourceIcon {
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
            match self.kind {
                ResourceKind::ComposeProject | ResourceKind::ComposeService => {
                    b.rectangle(
                        p(2., 2.5),
                        Size::new(bounds.width * 12. / 16., bounds.height * 11. / 16.),
                    );
                    line(b, 2., 6.5, 14., 6.5);
                    line(b, 6., 6.5, 6., 13.5);
                }
                ResourceKind::Volume => {
                    for y in [3.5, 8., 12.5] {
                        b.move_to(p(2.5, y));
                        b.bezier_curve_to(p(2.5, y + 2.5), p(13.5, y + 2.5), p(13.5, y));
                    }
                    b.move_to(p(2.5, 3.5));
                    b.bezier_curve_to(p(2.5, 1.), p(13.5, 1.), p(13.5, 3.5));
                    line(b, 2.5, 3.5, 2.5, 12.5);
                    line(b, 13.5, 3.5, 13.5, 12.5);
                }
                ResourceKind::Network => {
                    for (x, y) in [(8., 3.), (3., 13.), (13., 13.)] {
                        b.move_to(p(x + 1.5, y));
                        b.circle(p(x, y), bounds.width * 1.5 / 16.);
                    }
                    line(b, 8., 5., 8., 8.);
                    line(b, 4., 11., 8., 8.);
                    b.line_to(p(12., 11.));
                }
                _ => {
                    b.move_to(p(8., 1.5));
                    for (x, y) in [(14., 4.5), (14., 11.5), (8., 14.5), (2., 11.5), (2., 4.5)] {
                        b.line_to(p(x, y));
                    }
                    b.close();
                    line(b, 2., 4.5, 8., 7.5);
                    b.line_to(p(14., 4.5));
                    line(b, 8., 7.5, 8., 14.5);
                }
            }
        });
        frame.stroke(
            &path,
            canvas::Stroke::default()
                .with_width(1.3)
                .with_line_cap(canvas::LineCap::Round)
                .with_line_join(canvas::LineJoin::Round)
                .with_color(color(self.tint)),
        );
        vec![frame.into_geometry()]
    }
}

pub(crate) fn descendants(store: &Store, id: &ResourceId, out: &mut Vec<ResourceId>) {
    for child in store.children(id) {
        if child.kind == ResourceKind::Container {
            out.push(child.clone());
        }
        descendants(store, &child, out);
    }
}

/// Diagnostic cards: own findings for a container, otherwise the worst finding in the
/// descendants or elsewhere on the host, with a link to that container.
fn finding_cards<'a, M: Clone + 'a>(
    store: &Store,
    diagnostics: &Diagnostics,
    id: &ResourceId,
    navigate: &impl Fn(ResourceId) -> M,
    show_fix: &impl Fn(&str) -> Option<M>,
    investigate: fn(FindingKind) -> M,
) -> (Vec<Element<'a, M>>, Vec<Element<'a, M>>) {
    if id.kind == ResourceKind::Container {
        let own: Vec<_> = diagnostics
            .for_resource(id)
            .iter()
            .filter(|f| f.severity >= Severity::Warning)
            .take(3)
            .map(|f| {
                let link = matches!(f.kind, FindingKind::OomKilled | FindingKind::MemoryPressure)
                    .then(|| compose_service(store, id))
                    .flatten()
                    .and_then(|service| show_fix(&service))
                    .map(|message| ("Show mem_limit fix".to_string(), message));
                card(f, None, link, Some(investigate(f.kind)))
            })
            .collect();
        if !own.is_empty() {
            return (own, Vec::new());
        }
    }
    let mut candidates = Vec::new();
    if id.kind != ResourceKind::Container {
        descendants(store, id, &mut candidates);
    }
    let found = diagnostics
        .worst_of(store, candidates.iter())
        .or_else(|| diagnostics.worst_elsewhere(store, Some(id)));
    let Some((other, finding)) = found else {
        return (Vec::new(), Vec::new());
    };
    let name = store.get(&other).map(|s| s.name).unwrap_or_default();
    let elsewhere = vec![card(
        finding,
        Some(&name),
        Some((format!("Show {name}"), navigate(other))),
        None,
    )];
    (Vec::new(), elsewhere)
}

/// Compose service name of a container, from its label or parent service.
fn compose_service(store: &Store, id: &ResourceId) -> Option<String> {
    let snapshot = store.get(id)?;
    if let Some(name) = snapshot.labels.get("com.docker.compose.service") {
        return Some(name.clone());
    }
    let parent = store.get(snapshot.parent.as_ref()?)?;
    (parent.id.kind == ResourceKind::ComposeService).then_some(parent.name)
}

fn card<'a, M: Clone + 'a>(
    finding: &Finding,
    name: Option<&str>,
    link: Option<(String, M)>,
    investigate: Option<M>,
) -> Element<'a, M> {
    let error = finding.severity == Severity::Error;
    let (background, title, detail) = if error {
        (T.bg.error, T.text.error, T.text.primary)
    } else {
        (T.bg.warn, T.text.warn_card_title, T.text.warn_card_text)
    };
    let title_text = match name {
        Some(name) => format!("{name}: {}", finding.title),
        None => finding.title.clone(),
    };
    let wrapped = |s: String, tint| {
        text(s)
            .size(T.fonts.log_size)
            .color(color(tint))
            .wrapping(text::Wrapping::WordOrGlyph)
            .width(Length::Fill)
    };
    let mut lines = column![wrapped(title_text, title).font(font_ui_semibold())].spacing(unit(1.0));
    for line in &finding.evidence {
        lines = lines.push(wrapped(line.clone(), detail));
    }
    if let Some(suggestion) = &finding.suggestion {
        lines = lines.push(wrapped(suggestion.clone(), detail));
    }
    if let Some((label, message)) = link {
        let link_tint = if error {
            T.text.link_on_panel
        } else {
            T.text.warn_card_title
        };
        lines = lines.push(
            button(text(label).size(T.fonts.log_size).color(color(link_tint)))
                .padding([unit(0.75), unit(1.0)])
                .style(link_button_style(link_tint))
                .on_press(message),
        );
    }
    if let Some(message) = investigate {
        lines = lines.push(
            button(text("Investigate"))
                .style(link_button_style(if error {
                    T.text.link_on_panel
                } else {
                    T.text.warn_card_title
                }))
                .on_press(message),
        );
    }
    container(lines)
        .padding(unit(2.5))
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(color(background).into()),
            border: iced::Border {
                color: color(if error {
                    T.border.error_hint
                } else {
                    T.bg.warn
                }),
                width: if error { 1.0 } else { 0.0 },
                radius: unit(1.5).into(),
            },
            ..Default::default()
        })
        .into()
}

fn drift_card<'a, M: Clone + 'a>(entries: &[DriftNotice], show_diff: Option<M>) -> Element<'a, M> {
    let mut lines = column![
        text("Unapplied Compose changes")
            .size(T.fonts.log_size)
            .font(font_ui_semibold())
            .color(color(T.text.warn_card_title)),
    ]
    .spacing(unit(1.0));
    for entry in entries.iter().take(4) {
        lines = lines.push(
            text(format!("{}: {} → {}", entry.field, entry.live, entry.file))
                .size(T.fonts.log_size)
                .font(font_code())
                .color(color(T.text.warn_card_text))
                .wrapping(text::Wrapping::WordOrGlyph)
                .width(Length::Fill),
        );
    }
    if entries.len() > 4 {
        lines = lines.push(
            text(format!("+ {} more", entries.len() - 4))
                .size(T.fonts.log_size)
                .color(color(T.text.warn_card_text)),
        );
    }
    if let Some(msg) = show_diff {
        lines = lines.push(
            button(
                text("View live diff")
                    .size(T.fonts.log_size)
                    .color(color(T.text.warn_card_title)),
            )
            .padding([unit(0.75), unit(1.0)])
            .style(link_button_style(T.text.warn_card_title))
            .on_press(msg),
        );
    }
    container(lines)
        .padding(unit(2.5))
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(color(T.bg.warn).into()),
            border: iced::border::rounded(unit(1.5)),
            ..Default::default()
        })
        .into()
}

fn security_card<'a, M: Clone + 'a>(state: SecurityState<'a, M>) -> Element<'a, M> {
    match state {
        SecurityState::NotScanned { on_scan } => {
            let mut row_el = row![
                text("SECURITY")
                    .size(T.fonts.log_size - 1.0)
                    .font(font_ui_semibold())
                    .color(color(T.text.muted)),
                text("· Not scanned")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
                Space::new().width(Length::Fill),
            ]
            .spacing(unit(1.0))
            .align_y(Alignment::Center);
            if let Some(msg) = on_scan {
                row_el = row_el.push(
                    button(
                        text("Scan")
                            .size(T.fonts.log_size)
                            .color(color(T.text.link_on_panel)),
                    )
                    .padding([unit(0.5), unit(1.5)])
                    .style(link_button_style(T.text.link_on_panel))
                    .on_press(msg),
                );
            }
            row_el.into()
        }
        SecurityState::Scanning => row![
            text("SECURITY")
                .size(T.fonts.log_size - 1.0)
                .font(font_ui_semibold())
                .color(color(T.text.muted)),
            text("· Scanning vulnerabilities…")
                .size(T.fonts.log_size)
                .color(color(T.status.warn)),
        ]
        .spacing(unit(1.0))
        .align_y(Alignment::Center)
        .into(),
        SecurityState::Scanned {
            report,
            on_view,
            on_rescan,
            on_apply,
            on_copy_pull,
        } => {
            let counts = report.counts();
            let (bg, title_color, body_color, link_tint, border_color, border_w) =
                if counts.critical > 0 || counts.high > 0 {
                    (
                        T.bg.error,
                        T.text.error,
                        T.text.primary,
                        T.text.link_on_panel,
                        T.border.error_hint,
                        1.0,
                    )
                } else if counts.medium > 0 {
                    (
                        T.bg.warn,
                        T.text.warn_card_title,
                        T.text.warn_card_text,
                        T.text.warn_card_title,
                        T.bg.warn,
                        0.0,
                    )
                } else {
                    (
                        T.bg.editor,
                        T.status.ok,
                        T.text.secondary,
                        T.text.link,
                        T.border.divider,
                        1.0,
                    )
                };

            let summary_line = if counts.total() == 0 {
                "✓ 0 known vulnerabilities".to_owned()
            } else {
                let mut parts = Vec::new();
                if counts.critical > 0 {
                    parts.push(format!("{} critical", counts.critical));
                }
                if counts.high > 0 {
                    parts.push(format!("{} high", counts.high));
                }
                if counts.medium > 0 {
                    parts.push(format!("{} medium", counts.medium));
                }
                if counts.low > 0 {
                    parts.push(format!("{} low", counts.low));
                }
                format!("Security · {}", parts.join(", "))
            };

            let mut lines = column![
                text(summary_line)
                    .size(T.fonts.log_size)
                    .font(font_ui_semibold())
                    .color(color(title_color)),
            ]
            .spacing(unit(1.0));

            if let Some(upd) = &report.update {
                lines = lines.push(
                    text(format!("Suggested: {}", upd.suggested_ref))
                        .size(T.fonts.log_size)
                        .font(font_code())
                        .color(color(body_color))
                        .wrapping(text::Wrapping::WordOrGlyph)
                        .width(Length::Fill),
                );
            } else {
                lines = lines.push(
                    text(format!("Source: {}", report.source.label()))
                        .size(T.fonts.log_size)
                        .color(color(body_color)),
                );
            }

            let mut action_row = row![
                button(
                    text("View in Security")
                        .size(T.fonts.log_size)
                        .color(color(link_tint)),
                )
                .padding([unit(0.5), unit(1.0)])
                .style(link_button_style(link_tint))
                .on_press(on_view),
            ]
            .spacing(unit(1.5))
            .align_y(Alignment::Center);

            if let Some(msg) = on_apply {
                action_row = action_row.push(
                    button(
                        text("Apply in Compose")
                            .size(T.fonts.log_size)
                            .color(color(link_tint)),
                    )
                    .padding([unit(0.5), unit(1.0)])
                    .style(link_button_style(link_tint))
                    .on_press(msg),
                );
            } else if let Some(msg) = on_copy_pull {
                action_row = action_row.push(
                    button(
                        text("Copy pull")
                            .size(T.fonts.log_size)
                            .color(color(link_tint)),
                    )
                    .padding([unit(0.5), unit(1.0)])
                    .style(link_button_style(link_tint))
                    .on_press(msg),
                );
            }
            if let Some(msg) = on_rescan {
                action_row = action_row.push(
                    button(
                        text("Re-scan")
                            .size(T.fonts.log_size)
                            .color(color(link_tint)),
                    )
                    .padding([unit(0.5), unit(1.0)])
                    .style(link_button_style(link_tint))
                    .on_press(msg),
                );
            }

            lines = lines.push(action_row);
            container(lines)
                .padding(unit(2.25))
                .width(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(color(bg).into()),
                    border: iced::Border {
                        color: color(border_color),
                        width: border_w,
                        radius: unit(1.5).into(),
                    },
                    ..Default::default()
                })
                .into()
        }
        SecurityState::GroupScanned {
            scanned,
            total,
            counts,
            updates,
            on_view,
            on_rescan,
        } => {
            let (bg, title_color, body_color, link_tint, border_color, border_w) =
                if counts.critical > 0 || counts.high > 0 {
                    (
                        T.bg.error,
                        T.text.error,
                        T.text.primary,
                        T.text.link_on_panel,
                        T.border.error_hint,
                        1.0,
                    )
                } else if counts.medium > 0 {
                    (
                        T.bg.warn,
                        T.text.warn_card_title,
                        T.text.warn_card_text,
                        T.text.warn_card_title,
                        T.bg.warn,
                        0.0,
                    )
                } else {
                    (
                        T.bg.editor,
                        T.status.ok,
                        T.text.secondary,
                        T.text.link,
                        T.border.divider,
                        1.0,
                    )
                };

            let summary_line = if counts.total() == 0 {
                format!("✓ 0 CVEs ({scanned}/{total} scanned)")
            } else {
                let mut parts = Vec::new();
                if counts.critical > 0 {
                    parts.push(format!("{} critical", counts.critical));
                }
                if counts.high > 0 {
                    parts.push(format!("{} high", counts.high));
                }
                if counts.medium > 0 {
                    parts.push(format!("{} medium", counts.medium));
                }
                if counts.low > 0 {
                    parts.push(format!("{} low", counts.low));
                }
                format!(
                    "Security · {} ({scanned}/{total} scanned)",
                    parts.join(", ")
                )
            };

            let detail_line = if updates > 0 {
                format!(
                    "{updates} image update{} available",
                    if updates == 1 { "" } else { "s" }
                )
            } else {
                format!(
                    "{total} container{} in scope",
                    if total == 1 { "" } else { "s" }
                )
            };

            let mut action_row = row![
                button(
                    text("View in Security")
                        .size(T.fonts.log_size)
                        .color(color(link_tint)),
                )
                .padding([unit(0.5), unit(1.0)])
                .style(link_button_style(link_tint))
                .on_press(on_view),
            ]
            .spacing(unit(1.5))
            .align_y(Alignment::Center);
            if let Some(msg) = on_rescan {
                action_row = action_row.push(
                    button(
                        text("Re-scan")
                            .size(T.fonts.log_size)
                            .color(color(link_tint)),
                    )
                    .padding([unit(0.5), unit(1.0)])
                    .style(link_button_style(link_tint))
                    .on_press(msg),
                );
            }

            let lines = column![
                text(summary_line)
                    .size(T.fonts.log_size)
                    .font(font_ui_semibold())
                    .color(color(title_color)),
                text(detail_line)
                    .size(T.fonts.log_size)
                    .color(color(body_color)),
                action_row,
            ]
            .spacing(unit(1.0));
            container(lines)
                .padding(unit(2.25))
                .width(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(color(bg).into()),
                    border: iced::Border {
                        color: color(border_color),
                        width: border_w,
                        radius: unit(1.5).into(),
                    },
                    ..Default::default()
                })
                .into()
        }
    }
}

fn latest_image_card<'a, M: Clone + 'a>(state: LatestImageState<'a, M>) -> Element<'a, M> {
    match state {
        LatestImageState::Loading => row![
            text("LATEST TAG")
                .size(T.fonts.log_size - 1.0)
                .font(font_ui_semibold())
                .color(color(T.text.muted)),
            text("· Checking registry…")
                .size(T.fonts.log_size)
                .color(color(T.text.secondary)),
        ]
        .spacing(unit(1.0))
        .align_y(Alignment::Center)
        .into(),
        LatestImageState::Ready {
            info,
            on_pin,
            on_browse,
            on_copy_pull,
            on_refresh,
        } => {
            let is_warn = info.status == ImageUpdateStatus::UpdateAvailable;
            let (bg, title_color, body_color, link_tint, border_color, border_w) = if is_warn {
                (
                    T.bg.warn,
                    T.text.warn_card_title,
                    T.text.warn_card_text,
                    T.text.warn_card_title,
                    T.bg.warn,
                    0.0,
                )
            } else {
                let title_tint = match info.status {
                    ImageUpdateStatus::UpToDate => T.status.ok,
                    ImageUpdateStatus::MutableTag => T.status.warn,
                    ImageUpdateStatus::Unavailable => T.text.muted,
                    _ => T.text.primary,
                };
                (
                    T.bg.editor,
                    title_tint,
                    T.text.secondary,
                    T.text.link_on_panel,
                    T.border.divider,
                    1.0,
                )
            };

            let heading = match info.status {
                ImageUpdateStatus::UpdateAvailable => "▲ Update available",
                ImageUpdateStatus::UpToDate => "✓ Up to date on :latest",
                ImageUpdateStatus::MutableTag => "Mutable :latest tag",
                ImageUpdateStatus::Unavailable => "Registry check unavailable",
                ImageUpdateStatus::Loading => "Checking registry…",
            };

            let mut lines = column![
                text(heading)
                    .size(T.fonts.log_size)
                    .font(font_ui_semibold())
                    .color(color(title_color)),
            ]
            .spacing(unit(1.0));

            if let Some(closest) = &info.closest_version {
                let (kind_label, kind_bg, kind_fg) = match closest.kind {
                    VersionMatchKind::ExactDigest => ("Exact", T.bg.ok, T.status.ok),
                    VersionMatchKind::ImageLabel => ("Label", T.bg.selection, T.text.primary),
                    VersionMatchKind::BuildDate => ("~Date", T.bg.warn, T.text.warn_card_title),
                };
                lines = lines.push(
                    row![
                        text("Running:").size(11.0).color(color(T.text.muted)),
                        container(text(kind_label).size(10.5).color(color(kind_fg)))
                            .padding([unit(0.25), unit(1.0)])
                            .style(move |_| container::Style {
                                background: Some(color(kind_bg).into()),
                                border: iced::border::rounded(unit(0.75)),
                                ..Default::default()
                            }),
                        text(closest.tag.clone())
                            .size(T.fonts.log_size)
                            .font(font_code_medium())
                            .color(color(T.text.primary)),
                    ]
                    .spacing(unit(1.0))
                    .align_y(Alignment::Center),
                );
                let mut detail = closest.reason.clone();
                let mut neighbors = Vec::new();
                if let Some(prev) = &closest.previous {
                    neighbors.push(format!("Prev: {prev}"));
                }
                if let Some(next) = &closest.next {
                    neighbors.push(format!("Next: {next}"));
                }
                if !neighbors.is_empty() {
                    detail.push_str(&format!(" ({})", neighbors.join(" / ")));
                }
                lines = lines.push(
                    text(detail)
                        .size(11.0)
                        .color(color(body_color))
                        .wrapping(text::Wrapping::WordOrGlyph)
                        .width(Length::Fill),
                );
            }

            if let Some(rt) = &info.remote_tag {
                let age = rt
                    .remote_updated
                    .as_deref()
                    .and_then(|ts| relative_age(ts, jiff::Timestamp::now()));
                let remote_line = match rt.update_available {
                    Some(true) => {
                        let mut s = match &rt.remote_version {
                            Some(rv) => format!("Remote :{} → {rv}", rt.tag),
                            None => format!("Remote :{} has a newer digest", rt.tag),
                        };
                        if let Some(a) = &age {
                            s.push_str(&format!(" · {a} ago"));
                        }
                        Some(s)
                    }
                    Some(false) => {
                        let mut s = match &rt.remote_version {
                            Some(rv) => format!("Matches remote :{} ({rv})", rt.tag),
                            None => format!("Matches remote :{}", rt.tag),
                        };
                        if let Some(a) = &age {
                            s.push_str(&format!(" · {a} ago"));
                        }
                        Some(s)
                    }
                    None => rt.remote_version.as_ref().map(|rv| {
                        let mut s = format!("Remote :{} → {rv}", rt.tag);
                        if let Some(a) = &age {
                            s.push_str(&format!(" · {a} ago"));
                        }
                        s
                    }),
                };
                if let Some(text_line) = remote_line {
                    lines = lines.push(
                        text(text_line)
                            .size(11.0)
                            .font(font_code())
                            .color(color(body_color))
                            .wrapping(text::Wrapping::WordOrGlyph)
                            .width(Length::Fill),
                    );
                }
            } else if info.status == ImageUpdateStatus::Unavailable
                && let Some(note) = &info.note
            {
                lines = lines.push(
                    text(note.clone())
                        .size(11.0)
                        .color(color(T.text.muted))
                        .wrapping(text::Wrapping::WordOrGlyph)
                        .width(Length::Fill),
                );
            }

            let mut action_row = row![].spacing(unit(1.5)).align_y(Alignment::Center);
            if let Some((tag, msg)) = on_pin {
                action_row = action_row.push(
                    button(
                        text(format!("Pin to {tag}"))
                            .size(T.fonts.log_size)
                            .color(color(link_tint)),
                    )
                    .padding([unit(0.5), unit(1.0)])
                    .style(link_button_style(link_tint))
                    .on_press(msg),
                );
            }
            if let Some(msg) = on_browse {
                action_row = action_row.push(
                    button(
                        text("Browse tags…")
                            .size(T.fonts.log_size)
                            .color(color(link_tint)),
                    )
                    .padding([unit(0.5), unit(1.0)])
                    .style(link_button_style(link_tint))
                    .on_press(msg),
                );
            }
            if let Some(msg) = on_copy_pull {
                action_row = action_row.push(
                    button(
                        text("Copy pull")
                            .size(T.fonts.log_size)
                            .color(color(link_tint)),
                    )
                    .padding([unit(0.5), unit(1.0)])
                    .style(link_button_style(link_tint))
                    .on_press(msg),
                );
            }
            action_row = action_row.push(
                button(
                    text("Refresh")
                        .size(T.fonts.log_size)
                        .color(color(link_tint)),
                )
                .padding([unit(0.5), unit(1.0)])
                .style(link_button_style(link_tint))
                .on_press(on_refresh),
            );
            lines = lines.push(action_row);

            container(lines)
                .padding(unit(2.25))
                .width(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(color(bg).into()),
                    border: iced::Border {
                        color: color(border_color),
                        width: border_w,
                        radius: unit(1.5).into(),
                    },
                    ..Default::default()
                })
                .into()
        }
    }
}

fn unit(n: f32) -> f32 {
    T.sizes.unit * n
}
fn separator<'a, M: 'a>() -> Element<'a, M> {
    container(text(" "))
        .width(Length::Fill)
        .height(unit(0.25))
        .style(|_| container::Style {
            background: Some(color(T.border.divider).into()),
            ..Default::default()
        })
        .into()
}
fn section<'a, M: 'a>(s: impl Into<String>) -> Element<'a, M> {
    text(s.into())
        .size(T.fonts.log_size)
        .color(color(T.text.muted))
        .into()
}
fn field<'a, M: 'a>(label: impl Into<String>, value: impl Into<String>) -> Element<'a, M> {
    row![
        text(label.into())
            .size(T.fonts.log_size)
            .color(color(T.text.muted))
            .wrapping(text::Wrapping::WordOrGlyph)
            .width(Length::FillPortion(2)),
        text(value.into())
            .size(T.fonts.log_size)
            .color(color(T.text.primary))
            .wrapping(text::Wrapping::WordOrGlyph)
            .width(Length::FillPortion(3)),
    ]
    .spacing(unit(2.0))
    .into()
}
fn field_mono<'a, M: Clone + 'a>(
    label: &'static str,
    value: String,
    copy: &impl Fn(String, String) -> M,
) -> Element<'a, M> {
    copyable_field(label, value.clone(), value, copy, "Click to copy".into())
}
fn copyable_field<'a, M: Clone + 'a>(
    label: &'static str,
    display_value: String,
    full_value: String,
    copy: &impl Fn(String, String) -> M,
    tip: String,
) -> Element<'a, M> {
    let val_el: Element<'a, M> = if full_value == "—" || full_value.is_empty() {
        text(display_value)
            .size(T.fonts.log_size)
            .font(font_code())
            .color(color(T.text.primary))
            .wrapping(text::Wrapping::WordOrGlyph)
            .width(Length::FillPortion(3))
            .into()
    } else {
        container(tooltip(
            button(
                text(display_value)
                    .size(T.fonts.log_size)
                    .font(font_code())
                    .color(color(T.text.primary))
                    .wrapping(text::Wrapping::WordOrGlyph),
            )
            .padding([unit(0.25), unit(1.0)])
            .style(ghost_button_style(false))
            .on_press(copy(label.to_owned(), full_value)),
            tooltip_box(tip),
            tooltip::Position::Top,
        ))
        .width(Length::FillPortion(3))
        .into()
    };
    row![
        text(label)
            .size(T.fonts.log_size)
            .color(color(T.text.muted))
            .wrapping(text::Wrapping::WordOrGlyph)
            .width(Length::FillPortion(2)),
        val_el,
    ]
    .spacing(unit(2.0))
    .into()
}
fn abbreviated_field<'a, M: Clone + 'a>(
    label: &'static str,
    full: &str,
    copy: &impl Fn(String, String) -> M,
) -> Element<'a, M> {
    if full.chars().count() <= 24 {
        return field_mono(label, full.to_owned(), copy);
    }
    let head: String = full.chars().take(12).collect();
    let tail: String = full
        .chars()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let short = format!("{head}…{tail}");
    copyable_field(
        label,
        short,
        full.to_owned(),
        copy,
        format!("Click to copy · {full}"),
    )
}
fn navigate_row<'a, M: Clone + 'a>(
    id: ResourceId,
    name: String,
    health: &dockyard_core::health::Health,
    navigate: &impl Fn(ResourceId) -> M,
) -> Element<'a, M> {
    let tint = health_color(health);
    button(
        row![
            text("●").size(T.fonts.log_size).color(color(tint)),
            text(name)
                .size(T.fonts.ui_size)
                .color(color(T.text.primary))
                .wrapping(text::Wrapping::WordOrGlyph)
                .width(Length::Fill),
            text(health_label(health))
                .size(T.fonts.log_size)
                .color(color(tint))
                .wrapping(text::Wrapping::WordOrGlyph),
        ]
        .spacing(unit(1.5))
        .align_y(Alignment::Center),
    )
    .padding([unit(1.5), unit(2.0)])
    .width(Length::Fill)
    .style(|_, status| iced::widget::button::Style {
        background: Some(
            color(if status == button::Status::Hovered {
                T.bg.hover
            } else {
                T.bg.panel
            })
            .into(),
        ),
        text_color: color(T.text.primary),
        border: iced::Border::default().rounded(unit(1.0)),
        ..button::Style::default()
    })
    .on_press(navigate(id))
    .into()
}
fn metric<'a, M: 'a>(
    label: &'static str,
    value: String,
    ratio: f32,
    tint: crate::theme::Rgba,
) -> Element<'a, M> {
    column![
        row![
            text(label)
                .size(T.fonts.log_size)
                .color(color(T.text.muted)),
            Space::new().width(Length::Fill),
            text(value)
                .size(T.fonts.log_size)
                .color(color(T.text.primary)),
        ]
        .align_y(Alignment::Center),
        progress_bar(0.0..=1.0, ratio.clamp(0.0, 1.0))
            .length(Length::Fill)
            .girth(unit(1.0))
            .style(move |_| progress_bar::Style {
                background: color(T.border.divider).into(),
                bar: color(tint).into(),
                border: iced::Border::default().rounded(unit(0.5))
            })
    ]
    .spacing(unit(1.25))
    .into()
}
fn string(v: &Value, k: &str) -> String {
    v.get(k)
        .filter(|v| !v.is_null())
        .map(display)
        .unwrap_or_else(|| "—".into())
}
fn number(v: &Value, k: &str) -> Option<u64> {
    v.get(k).and_then(Value::as_u64)
}
fn display(v: &Value) -> String {
    v.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string())
}
fn container_details(d: &Value) -> Vec<(&'static str, String)> {
    let mut rows = Vec::new();
    for (key, label) in [
        ("hostname", "Hostname"),
        ("user", "User"),
        ("working_dir", "Working dir"),
        ("created", "Created"),
        ("started_at", "Started"),
        ("finished_at", "Finished"),
    ] {
        if let Some(value) = d[key]
            .as_str()
            .filter(|v| !v.is_empty() && !v.starts_with("0001-01-01"))
        {
            rows.push((label, value.to_owned()));
        }
    }
    if let Some(pid) = number(d, "pid").filter(|p| *p > 0) {
        rows.push(("Host PID", pid.to_string()));
    }
    if d["running"] != true
        && d["status"] != "created"
        && let Some(code) = d["exit_code"].as_i64()
    {
        let reason = if d["oom_killed"] == true {
            " · OOM killed"
        } else {
            ""
        };
        rows.push(("Exit code", format!("{code}{reason}")));
    }
    if let Some(status) = d["health_status"].as_str().filter(|s| !s.is_empty()) {
        let health = match number(d, "health_failing_streak") {
            Some(1) => format!("{status} · 1 failure"),
            Some(n) if n > 1 => format!("{status} · {n} consecutive failures"),
            _ => status.to_owned(),
        };
        rows.push(("Health", health));
    }
    if let Some(limit) = number(d, "mem_limit_bytes").filter(|n| *n > 0) {
        rows.push(("Memory limit", bytes(limit)));
    }
    if let Some(n) = number(d, "restart_max_retries").filter(|n| *n > 0) {
        rows.push(("Max retries", n.to_string()));
    }
    if let Some(mode) = d["network_mode"]
        .as_str()
        .filter(|m| !m.is_empty() && d["network"].as_str() != Some(*m))
    {
        rows.push(("Network mode", mode.to_owned()));
    }
    for (name, ips) in d["addresses"].as_object().into_iter().flatten() {
        let ips = ips
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        if !ips.is_empty() {
            rows.push(("Addresses", format!("{name} · {}", ips.join(", "))));
        }
    }
    for mount in d["mounts"].as_array().into_iter().flatten() {
        let Some(dest) = mount["destination"].as_str() else {
            continue;
        };
        let label = match mount["type"].as_str() {
            Some("bind") => "Bind mount",
            Some("volume") => "Volume",
            Some("tmpfs") => "tmpfs",
            _ => "Mount",
        };
        let source = ["name", "source"]
            .iter()
            .find_map(|k| mount[k].as_str().filter(|s| !s.is_empty()))
            .map(|s| format!("{s} → "))
            .unwrap_or_default();
        let access = match mount["rw"].as_bool() {
            Some(true) => " · read/write",
            Some(false) => " · read-only",
            None => "",
        };
        rows.push((label, format!("{source}{dest}{access}")));
    }
    rows
}

fn ports(v: &Value) -> String {
    v.get("ports")
        .and_then(Value::as_array)
        .map(|xs| {
            xs.iter()
                .map(|p| {
                    let host = p
                        .get("host")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(|s| format!("{s}:"))
                        .unwrap_or_default();
                    let binding = p
                        .get("host_port")
                        .and_then(Value::as_u64)
                        .map(|port| format!("{host}{port} → "))
                        .unwrap_or_default();
                    format!(
                        "{binding}{}/{}",
                        string(p, "container_port"),
                        p.get("proto").and_then(Value::as_str).unwrap_or("tcp")
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "—".into())
}
pub(crate) fn bytes(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut x = n as f64;
    let mut i = 0;
    while x >= 1024.0 && i < U.len() - 1 {
        x /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{x:.1} {}", U[i])
    }
}
fn kind_label(k: ResourceKind) -> &'static str {
    match k {
        ResourceKind::Container => "Container",
        ResourceKind::ComposeProject => "Compose project",
        ResourceKind::ComposeService => "Compose service",
        ResourceKind::Image => "Image",
        ResourceKind::Volume => "Volume",
        ResourceKind::Network => "Network",
        _ => "Resource",
    }
}
fn health_label(h: &dockyard_core::health::Health) -> String {
    use dockyard_core::Health::*;
    match h {
        Exited { code, oom } => format!("Exited {code}{}", if *oom { " · OOM killed" } else { "" }),
        Degraded { ready, want } => format!("{ready}/{want} ready"),
        CrashLoop { restarts } => format!("Crash loop · {restarts} restarts"),
        Unknown => "Status unavailable".into(),
        _ => format!("{h:?}"),
    }
}
fn health_color(h: &dockyard_core::health::Health) -> crate::theme::Rgba {
    use dockyard_core::health::Health::*;
    match h {
        Running | Healthy => T.status.ok,
        Starting | Restarting | Degraded { .. } => T.status.warn,
        Exited { .. } | CrashLoop { .. } => T.status.error,
        _ => T.text.muted,
    }
}

fn relative_age(ts: &str, now: jiff::Timestamp) -> Option<String> {
    let at: jiff::Timestamp = ts.parse().ok()?;
    let secs = now.as_second() - at.as_second();
    if secs < 0 {
        return None;
    }
    if secs < 60 {
        Some(format!("{secs}s"))
    } else if secs < 3600 {
        Some(format!("{}m {}s", secs / 60, secs % 60))
    } else if secs < 86_400 {
        Some(format!("{}h {}m", secs / 3600, (secs % 3600) / 60))
    } else {
        Some(format!("{}d {}h", secs / 86_400, (secs % 86_400) / 3600))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspector_container_details_skip_missing_values_and_explain_exits() {
        let d = serde_json::json!({"addresses":{"app":["10.0.0.2"]},"running":false,
          "exit_code":137,"oom_killed":true,"health_status":"unhealthy","health_failing_streak":3,
          "mounts":[{"type":"volume","name":"data","destination":"/var/data","rw":false}]});
        let rows = container_details(&d);
        assert!(rows.contains(&("Addresses", "app · 10.0.0.2".into())));
        assert!(rows.contains(&("Volume", "data → /var/data · read-only".into())));
        assert!(rows.contains(&("Exit code", "137 · OOM killed".into())));
        assert!(rows.contains(&("Health", "unhealthy · 3 consecutive failures".into())));
        assert!(container_details(&serde_json::json!({"running":true,"exit_code":0})).is_empty());
    }

    #[test]
    fn relative_age_formats_seconds_minutes_hours_days_and_rejects_future_or_invalid() {
        let now: jiff::Timestamp = "2026-12-15T12:00:00Z".parse().unwrap();
        assert_eq!(
            relative_age("2026-12-15T11:59:48Z", now).as_deref(),
            Some("12s")
        );
        assert_eq!(
            relative_age("2026-12-15T11:55:42Z", now).as_deref(),
            Some("4m 18s")
        );
        assert_eq!(
            relative_age("2026-12-15T09:46:00Z", now).as_deref(),
            Some("2h 14m")
        );
        assert_eq!(
            relative_age("2026-12-12T08:00:00Z", now).as_deref(),
            Some("3d 4h")
        );
        assert_eq!(relative_age("2026-12-15T12:05:00Z", now), None);
        assert_eq!(relative_age("not-a-timestamp", now), None);
    }

    #[test]
    fn inspector_renders_latest_image_card_in_loading_update_and_uptodate_states() {
        use dockyard_core::{BackendId, ResourceSnapshot};
        use dockyard_editor::{ClosestVersion, RemoteTagStatus};

        let backend = BackendId("docker:local".into());
        let store = Store::new(Default::default());
        let cid = ResourceId::new(&backend, ResourceKind::Container, "c1");
        store.apply(dockyard_core::BackendEvent::Upsert(ResourceSnapshot {
            id: cid.clone(),
            parent: None,
            name: "web-1".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: serde_json::json!({
                "image": "nginx:latest",
                "image_digest": "sha256:abc",
            }),
        }));
        let diag = Diagnostics::default();
        let make_links = || Links {
            investigate: |_| (),
            investigate_stack: (),
            navigate: |_: ResourceId| (),
            show_fix: |_: &str| None,
            show_definition: |_: &ResourceId| None,
            copy: |_: String, _: String| (),
            toggle_labels: (),
        };

        let _loading = view(
            &store,
            &diag,
            Some(&cid),
            false,
            Length::Fixed(312.0),
            false,
            None,
            (&[], None),
            None,
            Some(LatestImageState::Loading),
            make_links(),
            |_| None,
        );

        let update_info = ImageUpdateInfo {
            status: ImageUpdateStatus::UpdateAvailable,
            registry: "docker.io".into(),
            repository: "nginx".into(),
            current_tag: "latest".into(),
            recommended: Some("1.27.4".into()),
            newer_versions: vec!["1.27.4".into()],
            all_tags: Vec::new(),
            closest_version: Some(ClosestVersion {
                tag: "1.26.3".into(),
                kind: VersionMatchKind::BuildDate,
                reason: "Built 3d before running image".into(),
                previous: None,
                next: Some("1.27.3".into()),
                image_created: None,
                revision: None,
            }),
            remote_tag: Some(RemoteTagStatus {
                tag: "latest".into(),
                remote_digest: Some("sha256:new".into()),
                remote_updated: Some("2026-12-15T10:00:00Z".into()),
                remote_version: Some("1.27.4".into()),
                update_available: Some(true),
            }),
            note: None,
        };
        let _update = view(
            &store,
            &diag,
            Some(&cid),
            false,
            Length::Fixed(312.0),
            false,
            None,
            (&[], None),
            None,
            Some(LatestImageState::Ready {
                info: &update_info,
                on_pin: Some(("1.27.4".into(), ())),
                on_browse: Some(()),
                on_copy_pull: Some(()),
                on_refresh: (),
            }),
            make_links(),
            |_| None,
        );

        let ok_info = ImageUpdateInfo {
            status: ImageUpdateStatus::UpToDate,
            registry: "docker.io".into(),
            repository: "nginx".into(),
            current_tag: "latest".into(),
            recommended: Some("1.27.4".into()),
            newer_versions: Vec::new(),
            all_tags: Vec::new(),
            closest_version: Some(ClosestVersion {
                tag: "1.27.4".into(),
                kind: VersionMatchKind::ExactDigest,
                reason: "Exact digest match for running container".into(),
                previous: Some("1.27.3".into()),
                next: None,
                image_created: None,
                revision: None,
            }),
            remote_tag: Some(RemoteTagStatus {
                tag: "latest".into(),
                remote_digest: Some("sha256:new".into()),
                remote_updated: None,
                remote_version: Some("1.27.4".into()),
                update_available: Some(false),
            }),
            note: None,
        };
        let _uptodate = view(
            &store,
            &diag,
            Some(&cid),
            false,
            Length::Fixed(312.0),
            false,
            None,
            (&[], None),
            None,
            Some(LatestImageState::Ready {
                info: &ok_info,
                on_pin: None,
                on_browse: None,
                on_copy_pull: None,
                on_refresh: (),
            }),
            make_links(),
            |_| None,
        );
    }
}
