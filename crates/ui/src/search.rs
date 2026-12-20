//! Search Everywhere / Command Palette (`Cmd/Ctrl+K`) for resources, problems, files, and actions.

use crate::{
    T, color, diagnostics::Diagnostics, font_ui_medium, font_ui_semibold, h_divider, problems,
    theme::Rgba,
};
use dockyard_core::{BackendId, Health, HealthClass, ResourceId, ResourceKind, Store};
use dockyard_diagnostics::Severity;
use iced::widget::{
    Space, button, column, container, mouse_area, operation, row, scrollable, text, text_input,
};
use iced::{Alignment, Element, Fill, Length, Task};

const U: f32 = T.sizes.unit;
const MAX_ITEMS: usize = 64;
pub(crate) const INPUT_ID: &str = "search-everywhere-input";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Resource(ResourceId),
    ProblemContainer(ResourceId),
    ProblemFile(usize),
    EditorTab(usize),
    SwitchConnection(String),
    OpenRecentStack(std::path::PathBuf),
    Action(QuickAction),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuickAction {
    AllLogs,
    ToggleServices,
    ToggleInspector,
    Assistant,
    ToggleLogs,
    ToggleSecurity,
    ToggleProblems,
    ToggleHostTerminal,
    ScanVulnerabilities,
    ScanSelected,
    ShowComposeOutput,
    ComposeUp,
    ComposePull,
    ComposeStart,
    ComposeStop,
    ComposeRestart,
    ComposeDown,
    OpenDockerfile,
    OpenComposeFile,
    OpenStackFolder,
    NewStack,
    AddEnvFile,
    AddOverrideFile,
    CloseLocalStack,
    RemoveStack,
    SaveActiveFile,
    ReloadYaml,
    ShowDefinition,
    ToggleLiveDiff,
    ManageConnections,
    Settings,
    Reconnect,
    PullImage,
    RunImage,
    PauseContainer,
    UnpauseContainer,
    RemoveContainer,
    CreateVolume,
    CreateNetwork,
    Prune,
    FindInFile,
    ReplaceInFile,
    SwitchFile,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Context {
    pub editor_tabs: Vec<String>,
    pub connections: Vec<(String, String, String, bool)>,
    pub recent_stacks: Vec<(String, std::path::PathBuf)>,
    pub has_connections: bool,
    pub has_stacks: bool,
    pub can_add_stack_files: bool,
    pub can_close_local_stack: bool,
    pub can_remove_stack: bool,
    pub can_save: bool,
    pub can_compose: bool,
    pub can_reload: bool,
    pub can_show_definition: bool,
    pub can_diff: bool,
    pub has_compose_output: bool,
    pub can_scan_security: bool,
    pub selected_scan_label: Option<String>,
    pub can_pull_image: bool,
    pub can_run_image: bool,
    pub can_pause_container: bool,
    pub can_unpause_container: bool,
    pub can_remove_container: bool,
    pub can_create_resource: bool,
    pub can_prune: bool,
    pub can_find: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub kind_badge: &'static str,
    pub title: String,
    pub subtitle: String,
    pub tint: Rgba,
    pub target: Target,
}

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Query(String),
    Pick(usize),
    Accept,
    Close,
    Noop,
}

#[derive(Default)]
pub(crate) struct Palette {
    pub open: bool,
    pub query: String,
    pub selected: usize,
    pub items: Vec<Item>,
}

impl Palette {
    pub(crate) fn open(
        &mut self,
        store: &Store,
        backend: &BackendId,
        diagnostics: &Diagnostics,
        problem_rows: &[problems::Row],
        ctx: Context,
    ) -> Task<Message> {
        self.open = true;
        self.query.clear();
        self.selected = 0;
        self.rebuild(store, backend, diagnostics, problem_rows, ctx);
        operation::focus(INPUT_ID)
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.selected = 0;
    }

    pub(crate) fn move_by(&mut self, delta: isize) {
        if self.items.is_empty() {
            self.selected = 0;
            return;
        }
        self.selected =
            (self.selected as isize + delta).rem_euclid(self.items.len() as isize) as usize;
    }

    pub(crate) fn accept(&mut self) -> Option<Target> {
        let target = self
            .items
            .get(self.selected)
            .map(|item| item.target.clone());
        self.close();
        target
    }

    pub(crate) fn accept_at(&mut self, index: usize) -> Option<Target> {
        let target = self.items.get(index).map(|item| item.target.clone());
        self.close();
        target
    }

    pub(crate) fn rebuild(
        &mut self,
        store: &Store,
        backend: &BackendId,
        diagnostics: &Diagnostics,
        problem_rows: &[problems::Row],
        ctx: Context,
    ) {
        let mut all = Vec::new();

        // 1. Runtime & file problems first so incidents are immediately reachable.
        for row in problem_rows {
            let (target, tint) = match &row.target {
                problems::Target::Container(id) => (
                    Target::ProblemContainer(id.clone()),
                    if row.severity == Severity::Error {
                        T.status.error
                    } else {
                        T.status.warn
                    },
                ),
                problems::Target::File(index) => (Target::ProblemFile(*index), T.status.warn),
            };
            let subtitle = if row.short.is_empty() {
                row.label.clone()
            } else {
                format!("{} · {}", row.label, row.short)
            };
            all.push(Item {
                kind_badge: "Problem",
                title: row.title.clone(),
                subtitle,
                tint,
                target,
            });
        }

        // 2. Store resources in predictable priority order.
        for kind in [
            ResourceKind::Container,
            ResourceKind::ComposeService,
            ResourceKind::ComposeProject,
            ResourceKind::Image,
            ResourceKind::Volume,
            ResourceKind::Network,
        ] {
            for id in store.by_kind(backend, kind) {
                let Some(snap) = store.get(&id) else {
                    continue;
                };
                let (kind_badge, tint) = match kind {
                    ResourceKind::Container => {
                        let tint = match snap.health.class() {
                            HealthClass::Ok => T.status.ok,
                            HealthClass::Warn => T.status.warn,
                            HealthClass::Error => T.status.error,
                            HealthClass::Neutral => T.text.muted,
                        };
                        ("Container", tint)
                    }
                    ResourceKind::ComposeService => ("Service", T.text.secondary),
                    ResourceKind::ComposeProject => ("Compose", T.text.secondary),
                    ResourceKind::Image => ("Image", T.text.muted),
                    ResourceKind::Volume => ("Volume", T.text.muted),
                    ResourceKind::Network => ("Network", T.text.muted),
                    _ => ("Resource", T.text.muted),
                };
                let mut parts = Vec::new();
                let status = resource_status(&snap.health);
                if !status.is_empty() {
                    parts.push(status);
                }
                if kind == ResourceKind::Container
                    && let Some(finding) =
                        dockyard_diagnostics::worst(diagnostics.for_resource(&id))
                            .filter(|f| f.severity >= Severity::Warning)
                {
                    parts.push(finding.short.clone());
                }
                if let Some(image) = snap.detail["image"].as_str() {
                    parts.push(image.to_owned());
                }
                all.push(Item {
                    kind_badge,
                    title: snap.name,
                    subtitle: parts.join(" · "),
                    tint,
                    target: Target::Resource(id),
                });
            }
        }

        // 3. Open editor tabs.
        for (index, name) in ctx.editor_tabs.into_iter().enumerate() {
            let short = name.rsplit('/').next().unwrap_or(&name).to_owned();
            let subtitle = if short == name {
                "Editor tab".to_owned()
            } else {
                name
            };
            all.push(Item {
                kind_badge: "File",
                title: short,
                subtitle,
                tint: T.syntax.key,
                target: Target::EditorTab(index),
            });
        }

        // 3b. Switchable connections.
        for (id, name, host, active) in ctx.connections {
            all.push(Item {
                kind_badge: "Host",
                title: name,
                subtitle: if active {
                    format!("{host} · active")
                } else {
                    host
                },
                tint: T.status.ok,
                target: Target::SwitchConnection(id),
            });
        }

        // 3c. Recent Compose stacks.
        for (name, compose_file) in ctx.recent_stacks {
            let subtitle = compose_file.display().to_string();
            all.push(Item {
                kind_badge: "Stack",
                title: name,
                subtitle,
                tint: T.syntax.key,
                target: Target::OpenRecentStack(compose_file),
            });
        }

        // 4. Quick actions.
        let mut actions = vec![
            (
                "Show all logs",
                "Clear log scope filter",
                QuickAction::AllLogs,
            ),
            (
                "Toggle Services",
                "Show or hide Services tree",
                QuickAction::ToggleServices,
            ),
            (
                "Open Assistant",
                "Investigate selected problem",
                QuickAction::Assistant,
            ),
            (
                "Toggle Inspector",
                "Show or hide resource inspector",
                QuickAction::ToggleInspector,
            ),
            (
                "Toggle Logs",
                "Show or hide bottom Logs panel",
                QuickAction::ToggleLogs,
            ),
            (
                "Toggle Security",
                "Show or hide Security vulnerability panel",
                QuickAction::ToggleSecurity,
            ),
            (
                "Toggle Problems",
                "Show or hide Problems panel",
                QuickAction::ToggleProblems,
            ),
            (
                "Toggle Host Terminal",
                "Show or hide Host Terminal panel",
                QuickAction::ToggleHostTerminal,
            ),
        ];
        if ctx.can_scan_security {
            actions.push((
                "Scan active containers for vulnerabilities",
                "Check active containers for CVEs and image updates",
                QuickAction::ScanVulnerabilities,
            ));
        }
        if ctx.can_show_definition {
            actions.push((
                "Show selected in Compose",
                "Jump to definition in Compose file",
                QuickAction::ShowDefinition,
            ));
        }
        if ctx.can_diff {
            actions.push((
                "Toggle Live Diff",
                "Compare Compose file with deployed containers",
                QuickAction::ToggleLiveDiff,
            ));
        }
        if ctx.can_save {
            actions.push((
                "Save active file",
                "Write pending edits to disk",
                QuickAction::SaveActiveFile,
            ));
        }
        if ctx.can_find {
            actions.push((
                "Find in file",
                "Search the open file (Cmd/Ctrl+F)",
                QuickAction::FindInFile,
            ));
            actions.push((
                "Replace in file",
                "Find and replace in the open file (Cmd/Ctrl+R)",
                QuickAction::ReplaceInFile,
            ));
            actions.push((
                "Switch file…",
                "Jump between open files and recent stacks (Ctrl+Tab)",
                QuickAction::SwitchFile,
            ));
        }
        if ctx.has_compose_output {
            actions.push((
                "Show Compose output",
                "Open the Compose output console panel",
                QuickAction::ShowComposeOutput,
            ));
        }
        if ctx.can_compose {
            actions.push((
                "Compose Up",
                "Start or update Compose project",
                QuickAction::ComposeUp,
            ));
            actions.push((
                "Compose Pull",
                "Pull images for active Compose stack",
                QuickAction::ComposePull,
            ));
            actions.push((
                "Compose Start",
                "Start stopped containers in active stack",
                QuickAction::ComposeStart,
            ));
            actions.push((
                "Compose Stop",
                "Stop running containers in active stack",
                QuickAction::ComposeStop,
            ));
            actions.push((
                "Compose Restart",
                "Restart containers in active stack",
                QuickAction::ComposeRestart,
            ));
            actions.push((
                "Compose Down",
                "Stop and remove Compose project",
                QuickAction::ComposeDown,
            ));
        }
        if ctx.has_stacks {
            actions.push((
                "Open Dockerfile…",
                "Edit a local Dockerfile",
                QuickAction::OpenDockerfile,
            ));
            actions.push((
                "Open Compose File…",
                "Open a local Compose YAML file",
                QuickAction::OpenComposeFile,
            ));
            actions.push((
                "Open Stack Folder…",
                "Open a directory containing a Compose file",
                QuickAction::OpenStackFolder,
            ));
            actions.push((
                "New Compose Stack…",
                "Create a new local or remote Compose stack",
                QuickAction::NewStack,
            ));
        }
        if ctx.can_add_stack_files {
            actions.push((
                "Open / Create .env file",
                "Open or create .env in the active stack",
                QuickAction::AddEnvFile,
            ));
            actions.push((
                "Open / Create compose.override.yaml",
                "Open or create override file in the active stack",
                QuickAction::AddOverrideFile,
            ));
        }
        if ctx.can_close_local_stack {
            actions.push((
                "Close Local Stack",
                "Detach the open local Compose stack",
                QuickAction::CloseLocalStack,
            ));
        }
        if ctx.can_remove_stack {
            actions.push((
                "Remove Active Stack…",
                "Confirm and delete active Compose stack files",
                QuickAction::RemoveStack,
            ));
        }
        if ctx.can_reload {
            actions.push((
                "Reload remote YAML",
                "Fetch Compose files from remote host",
                QuickAction::ReloadYaml,
            ));
        }
        if ctx.can_pull_image {
            actions.push((
                "Pull image…",
                "Download an image by reference",
                QuickAction::PullImage,
            ));
        }
        if ctx.can_run_image {
            actions.push((
                "Run container from image…",
                "Create a container from the selected image",
                QuickAction::RunImage,
            ));
        }
        if ctx.can_pause_container {
            actions.push((
                "Pause container",
                "Freeze processes in the selected container",
                QuickAction::PauseContainer,
            ));
        }
        if ctx.can_unpause_container {
            actions.push((
                "Unpause container",
                "Resume the paused container",
                QuickAction::UnpauseContainer,
            ));
        }
        if ctx.can_remove_container {
            actions.push((
                "Remove container…",
                "Confirm and remove the selected container",
                QuickAction::RemoveContainer,
            ));
        }
        if ctx.can_create_resource {
            actions.push((
                "Create volume…",
                "Add a named volume on the active engine",
                QuickAction::CreateVolume,
            ));
            actions.push((
                "Create network…",
                "Add a user-defined network on the active engine",
                QuickAction::CreateNetwork,
            ));
        }
        if ctx.can_prune {
            actions.push((
                "Disk usage & Prune…",
                "Review reclaimable space and remove unused resources",
                QuickAction::Prune,
            ));
        }
        if ctx.has_connections {
            actions.push((
                "Manage Connections…",
                "Add, edit, test or switch Docker hosts",
                QuickAction::ManageConnections,
            ));
            actions.push((
                "Reconnect Docker",
                "Restart the active Docker endpoint connection",
                QuickAction::Reconnect,
            ));
        }
        actions.push((
            "Settings…",
            "Preferences: logs, exec, editor and safety",
            QuickAction::Settings,
        ));
        for (title, subtitle, action) in actions {
            all.push(Item {
                kind_badge: "Action",
                title: title.to_owned(),
                subtitle: subtitle.to_owned(),
                tint: T.text.link_on_panel,
                target: Target::Action(action),
            });
        }
        if ctx.can_scan_security
            && let Some(label) = &ctx.selected_scan_label
        {
            all.push(Item {
                kind_badge: "Action",
                title: format!("Scan {label} for vulnerabilities"),
                subtitle: "Check selected container, stack, or image for CVEs and updates"
                    .to_owned(),
                tint: T.text.link_on_panel,
                target: Target::Action(QuickAction::ScanSelected),
            });
        }

        let tokens: Vec<String> = self
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        self.items = all
            .into_iter()
            .filter(|item| {
                if tokens.is_empty() {
                    return true;
                }
                let hay = format!(
                    "{} {} {}",
                    item.kind_badge.to_lowercase(),
                    item.title.to_lowercase(),
                    item.subtitle.to_lowercase()
                );
                tokens.iter().all(|t| hay.contains(t))
            })
            .take(MAX_ITEMS)
            .collect();
        self.selected = self.selected.min(self.items.len().saturating_sub(1));
    }

    pub(crate) fn view(&self) -> Element<'_, Message> {
        let input = text_input(
            "Search containers, services, problems, actions…",
            &self.query,
        )
        .id(INPUT_ID)
        .on_input(Message::Query)
        .on_submit(Message::Accept)
        .padding([U * 2., U * 2.5])
        .size(T.fonts.ui_size)
        .style(crate::filter_style)
        .width(Fill);

        let list: Element<'_, Message> = if self.items.is_empty() {
            container(
                text("No matching resources or actions")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            )
            .center_x(Fill)
            .padding(U * 6.)
            .into()
        } else {
            let mut rows = column![].spacing(U * 0.5).padding([U, U * 1.5]);
            for (index, item) in self.items.iter().enumerate() {
                let selected = index == self.selected;
                let badge = container(
                    text(item.kind_badge)
                        .size(11.0)
                        .font(font_ui_medium())
                        .color(color(if selected {
                            T.text.on_accent
                        } else {
                            item.tint
                        })),
                )
                .padding([U * 0.5, U * 1.5])
                .style(move |_| container::Style {
                    background: Some(color(if selected { T.bg.active } else { T.bg.hover }).into()),
                    border: iced::border::rounded(U),
                    ..Default::default()
                });
                let row_content = row![
                    badge,
                    text(&item.title)
                        .size(T.fonts.ui_size)
                        .font(font_ui_medium())
                        .color(color(T.text.primary))
                        .wrapping(text::Wrapping::None),
                    Space::new().width(Fill),
                    text(&item.subtitle)
                        .size(T.fonts.log_size)
                        .color(color(if selected {
                            T.text.secondary
                        } else {
                            T.text.muted
                        }))
                        .wrapping(text::Wrapping::None),
                ]
                .spacing(U * 2.)
                .align_y(Alignment::Center);

                rows = rows.push(
                    button(row_content)
                        .width(Fill)
                        .padding([U * 1.5, U * 2.])
                        .style(move |_, status| button::Style {
                            background: Some(
                                color(if selected {
                                    T.bg.selection
                                } else if status == button::Status::Hovered {
                                    T.bg.hover
                                } else {
                                    T.bg.panel
                                })
                                .into(),
                            ),
                            text_color: color(T.text.primary),
                            border: iced::border::rounded(U),
                            ..Default::default()
                        })
                        .on_press(Message::Pick(index)),
                );
            }
            scrollable(rows).height(Fill).width(Fill).into()
        };

        let footer = container(
            row![
                text("Search Everywhere")
                    .size(T.fonts.log_size)
                    .font(font_ui_semibold())
                    .color(color(T.text.secondary)),
                Space::new().width(Fill),
                text("↑↓ Navigate  ·  ↵ Open  ·  Esc Close")
                    .size(T.fonts.log_size)
                    .color(color(T.text.muted)),
            ]
            .align_y(Alignment::Center),
        )
        .padding([U * 1.5, U * 3.])
        .width(Fill);

        let card = mouse_area(
            container(
                column![
                    container(input).padding(U * 2.5),
                    h_divider(),
                    container(list).height(Length::Fill),
                    h_divider(),
                    footer,
                ]
                .height(Length::Fill),
            )
            .width(560.0)
            .max_height(440.0)
            .style(|_| container::Style {
                background: Some(color(T.bg.panel).into()),
                border: iced::Border {
                    color: color(T.border.button),
                    width: 1.0,
                    radius: (U * 2.).into(),
                },
                shadow: iced::Shadow {
                    color: iced::Color::from_rgba(0., 0., 0., 0.5),
                    offset: iced::Vector::new(0., 8.),
                    blur_radius: 24.,
                },
                ..Default::default()
            }),
        )
        .on_press(Message::Noop);

        mouse_area(
            container(card)
                .padding(iced::Padding::new(0.).top(U * 18.))
                .center_x(Fill)
                .height(Fill)
                .width(Fill)
                .style(|_| container::Style {
                    background: Some(iced::Color::from_rgba(0., 0., 0., 0.45).into()),
                    ..Default::default()
                }),
        )
        .on_press(Message::Close)
        .into()
    }
}

fn resource_status(h: &Health) -> String {
    match h {
        Health::Running => "running".into(),
        Health::Healthy => "healthy".into(),
        Health::Starting => "starting".into(),
        Health::Restarting => "restarting".into(),
        Health::Exited { code, oom: true } => format!("exited {code} OOM"),
        Health::Exited { code, .. } => format!("exited {code}"),
        Health::Degraded { ready, want } => format!("{ready}/{want} ready"),
        Health::CrashLoop { restarts } => format!("crash loop ×{restarts}"),
        Health::Completed => "completed".into(),
        Health::Unknown => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendEvent, FakeBackend};

    #[test]
    fn empty_query_surfaces_problems_first_and_filters_across_kinds() {
        let fake = FakeBackend::mockup(Default::default()).remove(0);
        let store = Store::new(Default::default());
        let backend = fake.id();
        for resource in &fake.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }
        let mut diagnostics = Diagnostics::default();
        diagnostics.refresh(&store, &backend, "2026-12-11T00:00:00Z".parse().unwrap());
        let problem_rows = problems::rows(&store, &backend, &diagnostics, None);

        let mut palette = Palette::default();
        let _ = palette.open(
            &store,
            &backend,
            &diagnostics,
            &problem_rows,
            Context {
                editor_tabs: vec!["docker-compose.yml".into(), "api/Dockerfile".into()],
                connections: vec![(
                    "saved:rocky".into(),
                    "Rocky".into(),
                    "ssh://rocky".into(),
                    false,
                )],
                recent_stacks: vec![(
                    "shop".into(),
                    std::path::PathBuf::from("/tmp/shop/compose.yaml"),
                )],
                has_connections: true,
                has_stacks: true,
                can_add_stack_files: true,
                can_close_local_stack: true,
                can_remove_stack: true,
                can_save: true,
                can_compose: true,
                can_reload: false,
                can_show_definition: true,
                can_diff: true,
                has_compose_output: false,
                can_scan_security: true,
                selected_scan_label: Some("redis".into()),
                ..Default::default()
            },
        );
        assert!(palette.open);
        assert!(
            palette
                .items
                .iter()
                .any(|i| matches!(i.target, Target::Action(QuickAction::ScanVulnerabilities)))
        );
        assert!(palette.items.iter().any(|i| {
            matches!(i.target, Target::Action(QuickAction::ScanSelected))
                && i.title.contains("Scan redis")
        }));
        assert!(
            palette
                .items
                .iter()
                .any(|i| matches!(i.target, Target::Action(QuickAction::ToggleSecurity)))
        );
        assert_eq!(palette.items[0].kind_badge, "Problem");
        assert!(palette.items.iter().any(|i| matches!(
            &i.target,
            Target::SwitchConnection(id) if id == "saved:rocky"
        )));
        assert!(
            palette
                .items
                .iter()
                .any(|i| matches!(i.target, Target::Action(QuickAction::ManageConnections)))
        );

        palette.query = "redis".into();
        palette.rebuild(
            &store,
            &backend,
            &diagnostics,
            &problem_rows,
            Context::default(),
        );
        assert!(palette.items.iter().all(|i| {
            format!("{} {} {}", i.kind_badge, i.title, i.subtitle)
                .to_lowercase()
                .contains("redis")
        }));
        assert!(
            palette
                .items
                .iter()
                .any(|i| matches!(i.target, Target::Resource(_)))
        );

        let count = palette.items.len();
        palette.selected = 0;
        palette.move_by(-1);
        assert_eq!(palette.selected, count - 1);
        palette.move_by(1);
        assert_eq!(palette.selected, 0);

        let picked = palette.accept();
        assert!(picked.is_some());
        assert!(!palette.open);
        assert!(palette.query.is_empty());
    }
}
