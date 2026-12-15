//! Link Compose source positions to label-derived Docker resources.
mod model;
mod runner;
pub use runner::valid_project_name;
mod worker;
pub use worker::{Session, TrackedFile, run};

use dockyard_core::{Health, ResourceId, ResourceKind, Store};
use dockyard_editor::{Decorations, Diagnostic, Document, Gutter, Inlay, Provider, QuickFix};
use model::Project;

/// Embedded examples only bind to the project named in the document.
pub struct DemoServices;

impl Provider for DemoServices {
    fn provide(&self, doc: &Document<'_>, output: &mut Decorations) {
        Services::default().provide(doc, output);
    }
}

#[derive(Default)]
pub struct Services {
    project_override: Option<String>,
    directory: Option<String>,
}

impl Services {
    /// Resolve a literal name once for the file opened at startup. Compose
    /// itself remains responsible for interpreting the stack configuration.
    pub fn project_name(&self, source: &str) -> Option<String> {
        if let Some(name) = &self.project_override {
            return Some(name.clone());
        }
        let mut syntax = dockyard_editor::Syntax::new(dockyard_editor::Language::Yaml);
        syntax.highlight(source);
        model::project_name(source, &syntax.mappings(source), self.directory.as_deref())
    }

    pub fn new(project_override: Option<String>, directory: Option<String>) -> Self {
        Self {
            project_override,
            directory,
        }
    }
}

impl Provider for Services {
    fn provide(&self, doc: &Document<'_>, output: &mut Decorations) {
        let model = Project::parse(doc, self.directory.as_deref());
        let project_name = self.project_override.as_deref().or(model.name.as_deref());
        let Some(project_name) = project_name else {
            return;
        };
        let project = doc
            .store
            .by_kind(doc.backend, ResourceKind::ComposeProject)
            .into_iter()
            .find(|id| {
                doc.store
                    .get(id)
                    .is_some_and(|snapshot| snapshot.name == project_name)
            });
        let Some(project) = project else { return };

        if let Some(line) = model.services_line {
            output.gutters.push(Gutter {
                line,
                target: project.clone(),
            });
        }
        let services: std::collections::HashMap<_, _> = doc
            .store
            .children(&project)
            .into_iter()
            .filter(|id| id.kind == ResourceKind::ComposeService)
            .filter_map(|id| {
                doc.store
                    .get(&id)
                    .map(|service| (service.name.clone(), (id, service.health.clone())))
            })
            .collect();
        // The gutter supports one navigation target per line. Flow-style
        // mappings can put several services on a single line.
        let mut lines = std::collections::HashSet::new();
        let mut ambiguous = std::collections::HashSet::new();
        for entry in &model.services {
            if !lines.insert(entry.line) || Some(entry.line) == model.services_line {
                ambiguous.insert(entry.line);
            }
        }
        for entry in model.services {
            if ambiguous.contains(&entry.line) {
                continue;
            }
            let name = entry.name;
            let Some((service_id, health)) = services.get(&name) else {
                continue;
            };
            output.gutters.push(Gutter {
                line: entry.line,
                target: service_id.clone(),
            });
            output.inlays.push(Inlay {
                line: entry.line,
                text: service_label(doc.store, service_id, health),
                health: health.class(),
            });
            let Some(value_range) = entry.memory_limit else {
                continue;
            };
            let Some(value) = doc.source.get(value_range.clone()) else {
                continue;
            };
            let containers = doc.store.children(service_id);
            let peak = containers
                .iter()
                .filter_map(|child| doc.store.stats_peak_mem(child))
                .max();
            // An OOM kill stays on the container until it is recreated. Once the
            // file's limit differs from the limit the container died with, the
            // fix has been applied (or edited) and the kill no longer applies.
            let file_limit = dockyard_diagnostics::memory_limit_bytes(value);
            let oom = containers.iter().any(|child| {
                doc.store.get(child).is_some_and(|c| {
                    dockyard_diagnostics::has_recent_oom(&c, &doc.store.lifecycle(child))
                        && c.detail["mem_limit_bytes"]
                            .as_u64()
                            .is_none_or(|limit| Some(limit) == file_limit)
                })
            });
            let found = if oom {
                dockyard_diagnostics::memory_limit_after_oom(value, peak)
            } else {
                peak.and_then(|peak| dockyard_diagnostics::memory_limit(value, peak))
            };
            let Some((message, replacement)) = found else {
                continue;
            };
            output.diagnostics.push(Diagnostic {
                range: value_range,
                message: format!("{name} · {message}"),
                fix: Some(QuickFix {
                    title: format!("Set to {replacement}"),
                    replacement,
                }),
            });
        }
    }
}

fn service_label(store: &Store, service: &ResourceId, health: &Health) -> String {
    let port = store
        .children(service)
        .into_iter()
        .filter_map(|id| store.get(&id))
        .flat_map(|container| {
            container.detail["ports"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .find_map(|port| port["host_port"].as_u64());
    match port {
        Some(port) => format!("{} · :{port}", health_text(health)),
        None => health_text(health).to_owned(),
    }
}

fn health_text(health: &Health) -> &'static str {
    match health {
        Health::Running => "Running",
        Health::Healthy => "Healthy",
        Health::Starting => "Starting",
        Health::Restarting => "Restarting",
        Health::Degraded { .. } => "Degraded",
        Health::Exited { .. } => "Exited",
        Health::CrashLoop { .. } => "Crash loop",
        Health::Completed => "Completed",
        Health::Unknown => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendEvent, FakeBackend, FakeOptions, Store};
    use dockyard_editor::{Language, Syntax};

    #[test]
    fn decorates_demo_services_and_underprovisioned_redis() {
        let backend = FakeBackend::mockup(FakeOptions::default())
            .into_iter()
            .find(|backend| backend.id().0 == "docker:local")
            .unwrap();
        let store = Store::new(Default::default());
        for resource in &backend.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }
        for stats in &backend.data().stats {
            for sample in &stats.samples {
                store.apply(BackendEvent::Stats(stats.resource.clone(), sample.clone()));
            }
        }

        let source = dockyard_editor::EXAMPLES[0].2;
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        let mappings = syntax.mappings(source);
        let doc = Document {
            source,
            mappings: &mappings,
            store: &store,
            backend: &backend.id(),
        };
        let mut decorations = Decorations::default();
        DemoServices.provide(&doc, &mut decorations);

        assert_eq!(decorations.gutters.len(), 6);
        assert_eq!(decorations.inlays.len(), 5);
        assert!(decorations.inlays.iter().any(|i| i.text.contains(":8080")));
        let redis_limit = mappings
            .iter()
            .find(|mapping| {
                mapping.path.len() == 3
                    && mapping.path[0] == "services"
                    && mapping.path[1] == "redis"
                    && mapping.path[2] == "mem_limit"
            })
            .unwrap()
            .value
            .clone()
            .unwrap();
        let diagnostic = decorations
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.range == redis_limit)
            .unwrap();
        assert!(
            diagnostic
                .message
                .contains("redis · Docker reported an OOM kill"),
            "{}",
            diagnostic.message
        );
        assert!(diagnostic.message.contains("212"));
        assert_eq!(
            decorations
                .diagnostics
                .iter()
                .filter(|d| d.range == redis_limit)
                .count(),
            1
        );
        assert_eq!(diagnostic.fix.as_ref().unwrap().replacement, "256m");

        let renamed = source.replacen("dev-stack", "different", 1);
        syntax.highlight(&renamed);
        let mappings = syntax.mappings(&renamed);
        let renamed_doc = Document {
            source: &renamed,
            mappings: &mappings,
            ..doc
        };
        let mut output = Decorations::default();
        DemoServices.provide(&renamed_doc, &mut output);
        assert!(
            output.gutters.is_empty() && output.inlays.is_empty() && output.diagnostics.is_empty()
        );
    }

    #[test]
    fn running_container_lifecycle_oom_triggers_compose_fix_and_clears_on_restart() {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        let api = store
            .by_kind(&backend.id(), dockyard_core::ResourceKind::Container)
            .into_iter()
            .find(|id| store.get(id).is_some_and(|s| s.name == "dev-stack-api-1"))
            .unwrap();
        let mut api_snap = store.get(&api).unwrap();
        api_snap.detail["mem_limit_bytes"] = (64_u64 * 1024 * 1024).into();
        api_snap.detail["started_at"] = "2026-12-10T23:15:50Z".into();
        store.apply(BackendEvent::Upsert(api_snap.clone()));
        store.apply(BackendEvent::Lifecycle(
            api.clone(),
            dockyard_core::LifecycleEvent {
                at: "2026-12-10T23:16:00Z".parse().unwrap(),
                kind: dockyard_core::LifecycleKind::Oom,
                exit_code: None,
                detail: None,
            },
        ));

        let source = "name: dev-stack\nservices:\n  api:\n    mem_limit: 64m\n";
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        let mappings = syntax.mappings(source);
        let doc = Document {
            source,
            mappings: &mappings,
            store: &store,
            backend: &backend.id(),
        };
        let mut decorations = Decorations::default();
        DemoServices.provide(&doc, &mut decorations);
        assert_eq!(decorations.diagnostics.len(), 1);
        assert!(decorations.diagnostics[0].message.contains("OOM kill"));
        assert_eq!(
            decorations.diagnostics[0].fix.as_ref().unwrap().replacement,
            "128m"
        );

        // Newer started_at clears the older lifecycle OOM.
        api_snap.detail["started_at"] = "2026-12-10T23:17:00Z".into();
        store.apply(BackendEvent::Upsert(api_snap));
        let mut cleared = Decorations::default();
        DemoServices.provide(&doc, &mut cleared);
        assert!(cleared.diagnostics.is_empty());
    }
}
