//! Resource-aware details for the selected item in the services tree.

use crate::{T, color, diagnostics::Diagnostics};
use dockyard_core::{
    ids::{ResourceId, ResourceKind},
    store::Store,
};
use dockyard_diagnostics::{Finding, FindingKind, Severity};
use iced::{
    Alignment, Element, Length,
    widget::{button, column, container, progress_bar, row, scrollable, text},
};
use serde_json::Value;

pub(crate) struct Links<N, F, D> {
    pub navigate: N,
    pub show_fix: F,
    pub show_definition: D,
}

/// Render details for a selection. The inspector owns the snapshot and strings it displays,
/// so the returned element does not borrow from the store.
pub(crate) fn view<'a, M: Clone + 'a>(
    store: &Store,
    diagnostics: &Diagnostics,
    selected: Option<&ResourceId>,
    wide: bool,
    links: Links<
        impl Fn(ResourceId) -> M + 'a,
        impl Fn(&str) -> Option<M>,
        impl Fn(&ResourceId) -> Option<M>,
    >,
    actions: impl FnOnce(&dockyard_core::ResourceSnapshot) -> Option<Element<'a, M>>,
) -> Element<'a, M> {
    let Some(snapshot) = selected.and_then(|id| store.get(id)) else {
        return container(
            column![
                text("INSPECTOR").size(T.fonts.log_size),
                text("Select a resource to inspect").size(T.fonts.ui_size)
            ]
            .spacing(unit(3.0)),
        )
        .padding(unit(4.0))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| container::Style {
            background: Some(color(T.bg.panel).into()),
            ..Default::default()
        })
        .into();
    };

    let controls = (snapshot.id.kind == ResourceKind::Container)
        .then(|| actions(&snapshot))
        .flatten();
    let detail = snapshot.detail;
    let stats = store.latest_stats(&snapshot.id);
    let kind = kind_label(snapshot.id.kind);
    let state = health_label(&snapshot.health);
    let status_color = health_color(&snapshot.health);
    let mut body = column![
        text(format!("Inspector   /   {kind}"))
            .size(T.fonts.log_size)
            .color(color(T.text.muted)),
        text(snapshot.name.clone())
            .size(T.fonts.ui_size + unit(1.5))
            .color(color(T.text.primary))
            .wrapping(text::Wrapping::WordOrGlyph)
            .width(Length::Fill),
        {
            let mut status_row = row![
                text("●").size(T.fonts.ui_size).color(color(status_color)),
                text(state)
                    .size(T.fonts.ui_size)
                    .color(color(T.text.secondary)),
            ]
            .spacing(unit(2.0))
            .align_y(Alignment::Center);
            if let Some(msg) = (links.show_definition)(&snapshot.id) {
                status_row = status_row
                    .push(iced::widget::Space::new().width(Length::Fill))
                    .push(
                        button(
                            text("Show in Compose")
                                .size(T.fonts.log_size)
                                .color(color(T.text.link_on_panel)),
                        )
                        .padding(0)
                        .style(button::text)
                        .on_press(msg),
                    );
            }
            status_row
        },
        separator(),
    ]
    .spacing(unit(3.0));
    for card in finding_cards(
        store,
        diagnostics,
        &snapshot.id,
        &links.navigate,
        &links.show_fix,
    ) {
        body = body.push(card);
    }

    match snapshot.id.kind {
        ResourceKind::Container => {
            if let Some(controls) = controls {
                body = body.push(controls);
            }
            body = body.push(field("Image", string(&detail, "image")));
            body = body.push(field("Ports", ports(&detail)));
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
                let cpu = metric("CPU", format!("{cpu:.1}%"), cpu / 100.0, T.status.ok);
                let memory = metric(
                    "Memory",
                    format!(
                        "{} / {}",
                        bytes(memory),
                        limit.map(bytes).unwrap_or_else(|| "—".into())
                    ),
                    pct,
                    if pct > 0.85 {
                        T.status.warn
                    } else {
                        T.status.ok
                    },
                );
                let metrics: Element<'a, M> = if wide {
                    row![cpu, memory].spacing(unit(4.0)).into()
                } else {
                    column![cpu, memory].spacing(unit(2.0)).into()
                };
                body = body.push(metrics);
                body = body.push(field(
                    "Network I/O",
                    format!("↓ {}   ↑ {}", bytes(s.net_rx_bytes), bytes(s.net_tx_bytes)),
                ));
            } else {
                body = body.push(field("CPU", "No samples yet"));
                body = body.push(field("Memory", "No samples yet"));
            }
            body = body.push(separator()).push(section("CONTAINER DETAILS"));
            let settings = column![
                field("Network", string(&detail, "network")),
                field("Restart policy", string(&detail, "restart")),
            ]
            .spacing(unit(2.));
            let identifiers = column![
                field("Container ID", snapshot.id.key.clone()),
                field("Digest", string(&detail, "image_digest")),
            ]
            .spacing(unit(2.));
            body = if wide {
                body.push(row![settings, identifiers].spacing(unit(4.)))
            } else {
                body.push(settings).push(identifiers)
            };
        }
        ResourceKind::ComposeProject => {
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
            body = body.push(section("SERVICES"));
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
            body = body.push(section("SERVICE"));
            body = body.push(field("Project", string(&detail, "project")));
            body = body.push(field("Image", string(&detail, "image")));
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
        }
        ResourceKind::Image => {
            body = body.push(section("IMAGE"));
            body = body.push(field("Tag", string(&detail, "tag")));
            body = body.push(field("Image ID", snapshot.id.key.clone()));
            body = body.push(field(
                "Size",
                number(&detail, "size_bytes")
                    .map(bytes)
                    .unwrap_or_else(|| "—".into()),
            ));
            body = body.push(field("Created", string(&detail, "created")));
        }
        ResourceKind::Volume => {
            body = body.push(section("VOLUME"));
            body = body.push(field("Driver", string(&detail, "driver")));
            body = body.push(field("Mount point", string(&detail, "mountpoint")));
            body = body.push(field("Scope", string(&detail, "scope")));
            body = body.push(field("Attached to", string(&detail, "container")));
        }
        ResourceKind::Network => {
            body = body.push(section("NETWORK"));
            body = body.push(field("Driver", string(&detail, "driver")));
            body = body.push(field("Subnet", string(&detail, "subnet")));
            body = body.push(field("Gateway", string(&detail, "gateway")));
            body = body.push(field("Scope", string(&detail, "scope")));
            body = body.push(field(
                "Connected containers",
                number(&detail, "containers")
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "—".into()),
            ));
        }
        _ => {
            body = body.push(section("RESOURCE DETAILS"));
            for (key, value) in detail.as_object().into_iter().flatten() {
                body = body.push(field(key.replace('_', " "), display(value)));
            }
            if detail.as_object().is_none_or(|o| o.is_empty()) {
                body = body.push(field("Backend", snapshot.id.backend.0.clone()));
                body = body.push(field("Resource ID", snapshot.id.key.clone()));
            }
        }
    }
    if !snapshot.labels.is_empty() {
        body = body.push(section("LABELS"));
    }
    for (key, value) in &snapshot.labels {
        body = body.push(
            column![
                text(key.clone())
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted))
                    .wrapping(text::Wrapping::WordOrGlyph),
                text(value.clone())
                    .size(T.fonts.ui_size)
                    .color(color(T.text.secondary))
                    .wrapping(text::Wrapping::WordOrGlyph),
            ]
            .spacing(unit(1.)),
        );
    }
    // Key the scroll state by store insertion so a newly selected resource starts at the top.
    let key = store.first_seen_version(&snapshot.id);
    let scroll = scrollable(body)
        .spacing(unit(2.))
        .width(Length::Fill)
        .height(Length::Fill);
    container(iced::widget::keyed_column([(key, scroll.into())]).height(Length::Fill))
        .padding(unit(4.0))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| container::Style {
            background: Some(color(T.bg.panel).into()),
            ..Default::default()
        })
        .into()
}

fn descendants(store: &Store, id: &ResourceId, out: &mut Vec<ResourceId>) {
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
) -> Vec<Element<'a, M>> {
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
                card(f, None, link)
            })
            .collect();
        if !own.is_empty() {
            return own;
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
        return Vec::new();
    };
    let name = store.get(&other).map(|s| s.name).unwrap_or_default();
    vec![card(
        finding,
        Some(&name),
        Some((format!("Show {name}"), navigate(other))),
    )]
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
            .size(T.fonts.ui_size)
            .color(color(tint))
            .wrapping(text::Wrapping::WordOrGlyph)
            .width(Length::Fill)
    };
    let mut lines = column![wrapped(title_text, title).font(iced::Font {
        weight: iced::font::Weight::Semibold,
        ..iced::Font::with_name(T.fonts.ui_family)
    })]
    .spacing(unit(1.0));
    for line in &finding.evidence {
        lines = lines.push(wrapped(line.clone(), detail));
    }
    if let Some(suggestion) = &finding.suggestion {
        lines = lines.push(wrapped(suggestion.clone(), detail));
    }
    if let Some((label, message)) = link {
        lines = lines.push(
            button(text(label).size(T.fonts.ui_size))
                .padding([unit(1.0), 0.0])
                .style(|_, _| button::Style {
                    text_color: color(T.text.link_on_panel),
                    background: None,
                    border: iced::Border::default().rounded(unit(0.5)),
                    snap: false,
                    shadow: Default::default(),
                })
                .on_press(message),
        );
    }
    container(lines)
        .padding(unit(3.0))
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(color(background).into()),
            border: iced::Border::default().rounded(unit(1.0)),
            ..Default::default()
        })
        .into()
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
            .size(T.fonts.ui_size)
            .color(color(T.text.muted))
            .wrapping(text::Wrapping::WordOrGlyph)
            .width(Length::FillPortion(2)),
        text(value.into())
            .size(T.fonts.ui_size)
            .color(color(T.text.secondary))
            .wrapping(text::Wrapping::WordOrGlyph)
            .width(Length::FillPortion(3))
    ]
    .spacing(unit(2.0))
    .into()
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
                .color(color(T.text.secondary))
                .wrapping(text::Wrapping::WordOrGlyph)
                .width(Length::Fill),
            text(health_label(health))
                .size(T.fonts.log_size)
                .color(color(T.text.secondary))
                .wrapping(text::Wrapping::WordOrGlyph),
        ]
        .spacing(unit(1.5))
        .align_y(Alignment::Center),
    )
    .padding([unit(1.0), 0.0])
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
        text_color: color(T.text.secondary),
        border: iced::Border::default().rounded(unit(0.5)),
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
                .size(T.fonts.ui_size)
                .color(color(T.text.secondary)),
            text(value)
                .size(T.fonts.ui_size)
                .color(color(T.text.primary))
        ]
        .spacing(unit(2.0)),
        progress_bar(0.0..=1.0, ratio.clamp(0.0, 1.0))
            .length(Length::Fill)
            .girth(unit(1.5))
            .style(move |_| progress_bar::Style {
                background: color(T.bg.hover).into(),
                bar: color(tint).into(),
                border: iced::Border::default().rounded(unit(0.5))
            })
    ]
    .spacing(unit(1.0))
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
fn bytes(n: u64) -> String {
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
