//! Compose aware decorations for the embedded editor demo.

use dockyard_core::{Health, ResourceId, ResourceKind, Store};
use dockyard_editor::{Decorations, Diagnostic, Document, Gutter, Inlay, Provider, QuickFix};

/// Adds live resource state to the `dev-stack` example Compose document.
pub struct DemoServices;

impl Provider for DemoServices {
    fn provide(&self, doc: &Document<'_>, output: &mut Decorations) {
        // An edited project name must never keep pointing at the old stack.
        let Some(name) = doc
            .mappings
            .iter()
            .find(|m| m.path.as_slice() == ["name"])
            .and_then(|m| m.value.clone())
            .and_then(|range| doc.source.get(range))
        else {
            return;
        };
        let project_name = name.trim_matches(['\'', '"']);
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

        if let Some(mapping) = doc
            .mappings
            .iter()
            .find(|mapping| mapping.path.as_slice() == ["services"])
        {
            output.gutters.push(Gutter {
                line: mapping.line,
                target: project.clone(),
            });
        }

        for service_id in doc.store.children(&project) {
            if service_id.kind != ResourceKind::ComposeService {
                continue;
            }
            let Some(service) = doc.store.get(&service_id) else {
                continue;
            };
            let name = service.name.as_str();
            let path = ["services", name];
            let Some(mapping) = doc
                .mappings
                .iter()
                .find(|mapping| mapping.path.iter().map(String::as_str).eq(path))
            else {
                continue;
            };
            output.gutters.push(Gutter {
                line: mapping.line,
                target: service_id.clone(),
            });
            output.inlays.push(Inlay {
                line: mapping.line,
                text: service_label(doc.store, &service_id, &service.health),
                health: service.health.class(),
            });

            let limit_mapping = doc.mappings.iter().find(|candidate| {
                candidate.path.len() == 3
                    && candidate.path[0] == "services"
                    && candidate.path[1] == name
                    && candidate.path[2] == "mem_limit"
            });
            let Some(limit_mapping) = limit_mapping else {
                continue;
            };
            let Some(value_range) = limit_mapping.value.clone() else {
                continue;
            };
            let Some(value) = doc.source.get(value_range.clone()) else {
                continue;
            };
            let peak = doc
                .store
                .children(&service_id)
                .into_iter()
                .filter_map(|child| doc.store.stats_peak_mem(&child))
                .max();
            let Some(peak) = peak else { continue };
            let Some((message, replacement)) = dockyard_diagnostics::memory_limit(value, peak)
            else {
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
        assert!(diagnostic.message.contains("observed peak"));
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
}
