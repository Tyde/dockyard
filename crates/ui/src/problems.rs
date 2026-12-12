//! The Problems panel: runtime container findings first, then issues in the open Compose file.

use crate::{T, color, diagnostics::Diagnostics, logs, shell::tool_style};
use dockyard_core::{BackendId, ResourceId, ResourceKind, Store};
use dockyard_diagnostics::Severity;
use iced::widget::{Space, button, column, container, row, scrollable, text};
use iced::{Center, Element, Fill};

const U: f32 = T.sizes.unit;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Container(ResourceId),
    /// Index into the active editor tab's diagnostics.
    File(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) severity: Severity,
    /// Compose "service · project", the container name, or the file tab name.
    pub(crate) label: String,
    pub(crate) title: String,
    pub(crate) short: String,
    pub(crate) target: Target,
}

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Open(Target),
    Logs,
}

/// Rows for every container finding of at least Warning severity, then the file issues.
/// `file` is the active local tab's name and diagnostic messages.
pub(crate) fn rows(
    store: &Store,
    backend: &BackendId,
    diagnostics: &Diagnostics,
    file: Option<(&str, &[(usize, String)])>,
) -> Vec<Row> {
    let mut runtime = Vec::new();
    for id in store.by_kind(backend, ResourceKind::Container) {
        let Some(snapshot) = store.get(&id) else {
            continue;
        };
        let label = match (
            snapshot.labels.get("com.docker.compose.service"),
            snapshot.labels.get("com.docker.compose.project"),
        ) {
            (Some(service), Some(project)) => format!("{service} · {project}"),
            _ => snapshot.name.clone(),
        };
        for finding in diagnostics.for_resource(&id) {
            if finding.severity >= Severity::Warning {
                runtime.push((
                    snapshot.name.clone(),
                    Row {
                        severity: finding.severity,
                        label: label.clone(),
                        title: finding.title.clone(),
                        short: finding.short.clone(),
                        target: Target::Container(id.clone()),
                    },
                ));
            }
        }
    }
    runtime.sort_by(|a, b| b.1.severity.cmp(&a.1.severity).then_with(|| a.0.cmp(&b.0)));
    let mut rows: Vec<Row> = runtime.into_iter().map(|(_, row)| row).collect();
    if let Some((name, messages)) = file {
        rows.extend(
            messages
                .iter()
                .enumerate()
                .map(|(index, (line, message))| Row {
                    severity: Severity::Warning,
                    label: format!("{name}:{line}"),
                    title: message.clone(),
                    short: String::new(),
                    target: Target::File(index),
                }),
        );
    }
    rows
}

fn summary(rows: &[Row]) -> String {
    let errors = rows
        .iter()
        .filter(|r| r.severity == Severity::Error)
        .count();
    let warnings = rows.len() - errors;
    format!(
        "{errors} error{} · {warnings} warning{}",
        if errors == 1 { "" } else { "s" },
        if warnings == 1 { "" } else { "s" }
    )
}

/// Total and error counts, for the "Problems N" tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Count {
    pub(crate) total: usize,
    pub(crate) errors: usize,
}

pub(crate) fn count(rows: &[Row]) -> Count {
    Count {
        total: rows.len(),
        errors: rows
            .iter()
            .filter(|r| r.severity == Severity::Error)
            .count(),
    }
}

fn label<'a, M: 'a>(count: Count) -> Element<'a, M> {
    row![
        text("Problems").size(T.fonts.ui_size),
        (count.total > 0).then(
            || text(count.total.to_string())
                .size(T.fonts.ui_size)
                .color(color(if count.errors > 0 {
                    T.text.error
                } else {
                    T.status.warn
                }))
        )
    ]
    .spacing(U)
    .align_y(Center)
    .into()
}

/// The "Problems N" tab for the Logs and terminal headers. The count is hidden at zero.
pub(crate) fn header_button<'a>(count: Count) -> Element<'a, logs::Message> {
    button(label(count))
        .style(tool_style(false))
        .on_press(logs::Message::Problems)
        .into()
}

pub(crate) fn view(rows: &[Row]) -> Element<'static, Message> {
    let header = row![
        button(text("Logs").size(T.fonts.ui_size))
            .style(tool_style(false))
            .on_press(Message::Logs),
        column![
            container(label(count(rows)))
                .center_x(U * 14.)
                .center_y(T.sizes.panel_header - U * 0.5),
            container(Space::new())
                .width(U * 14.)
                .height(U * 0.5)
                .style(|_| container::Style::default().background(color(T.border.accent)))
        ],
        text(summary(rows))
            .size(T.fonts.log_size)
            .color(color(T.text.muted)),
    ]
    .spacing(U * 2.)
    .align_y(Center);
    let body: Element<'static, Message> = if rows.is_empty() {
        container(
            text("No problems detected")
                .size(T.fonts.log_size)
                .color(color(T.text.muted)),
        )
        .padding(U * 3.)
        .width(Fill)
        .height(Fill)
        .into()
    } else {
        scrollable(column(rows.iter().map(row_view)).width(Fill))
            .width(Fill)
            .height(Fill)
            .into()
    };
    container(
        column![
            container(header)
                .padding([0., U * 2.])
                .height(T.sizes.panel_header),
            body
        ]
        .height(T.sizes.logs_height),
    )
    .width(Fill)
    .style(|_| container::Style::default().background(color(T.bg.panel)))
    .into()
}

fn row_view(item: &Row) -> Element<'static, Message> {
    let mark = match item.severity {
        Severity::Error => T.status.error,
        _ => T.status.warn,
    };
    button(
        row![
            text("●").size(T.fonts.log_size).color(color(mark)),
            text(item.label.clone())
                .size(T.fonts.log_size)
                .color(color(T.text.secondary)),
            text(item.title.clone())
                .size(T.fonts.log_size)
                .color(color(T.text.primary)),
            text(item.short.clone())
                .size(T.fonts.log_size)
                .color(color(T.text.secondary)),
        ]
        .spacing(U * 2.)
        .align_y(Center),
    )
    .width(Fill)
    .height(T.sizes.tree_row)
    .padding([0., U * 2.])
    .style(|_, status| button::Style {
        background: Some(
            color(if status == button::Status::Hovered {
                T.bg.hover
            } else {
                T.bg.panel
            })
            .into(),
        ),
        text_color: color(T.text.primary),
        ..Default::default()
    })
    .on_press(Message::Open(item.target.clone()))
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendEvent, FakeBackend};

    #[test]
    fn rows_sort_by_severity_then_name_and_include_file_issues() {
        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        for resource in &fake.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }
        for stats in &fake.data().stats {
            for sample in &stats.samples {
                store.apply(BackendEvent::Stats(stats.resource.clone(), sample.clone()));
            }
        }
        let mut diagnostics = Diagnostics::default();
        diagnostics.refresh(&store, &backend, "2026-12-11T00:00:00Z".parse().unwrap());
        let mut editor = crate::editor::Editor::examples(vec![std::sync::Arc::new(
            dockyard_compose::DemoServices,
        )]);
        editor.refresh(&store, &backend);
        let (name, messages) = editor.issues().unwrap();
        assert!(
            messages
                .iter()
                .any(|(line, m)| *line == 36 && m.starts_with("redis · "))
        );
        let rows = rows(&store, &backend, &diagnostics, Some((&name, &messages)));
        let runtime: Vec<_> = rows
            .iter()
            .filter(|r| matches!(r.target, Target::Container(_)))
            .collect();
        assert!(runtime.len() >= 2);
        assert!(runtime.windows(2).all(|w| w[0].severity >= w[1].severity));
        assert!(runtime[0].label.starts_with("redis · "), "{runtime:?}");
        assert!(runtime[1].label.starts_with("worker · "), "{runtime:?}");
        assert!(runtime[..2].iter().all(|r| r.severity == Severity::Error));
        assert!(runtime[0].label.contains(" · dev-stack") || runtime[0].label.contains(" · "));
        let first_file = rows
            .iter()
            .position(|r| matches!(r.target, Target::File(_)))
            .unwrap();
        assert_eq!(first_file, runtime.len());
        assert!(
            rows.iter()
                .any(|r| matches!(r.target, Target::File(_)) && r.title.starts_with("redis · "))
        );
        assert!(
            rows[first_file..]
                .iter()
                .all(|r| r.label.starts_with(&format!("{name}:")))
        );
        assert!(rows.iter().any(|r| r.label == format!("{name}:36")));
        assert_eq!(count(&rows).errors, 2);
        assert!(summary(&rows).contains("errors"));
    }

    #[test]
    fn empty_rows_summarise_to_zero() {
        assert_eq!(summary(&[]), "0 errors · 0 warnings");
    }
}
