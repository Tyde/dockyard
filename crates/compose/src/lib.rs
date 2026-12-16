//! Link Compose source positions to label-derived Docker resources.
mod hover;
mod model;
pub mod registry;
mod runner;
pub use runner::valid_project_name;
mod spec;
mod worker;
pub use worker::{Session, TrackedFile, run};

use dockyard_core::{Health, HealthClass, ResourceId, ResourceKind, Store};
use dockyard_editor::{
    Decorations, Diagnostic, DiffEntry, Document, Gutter, HoverInfo, ImageLookupFn, Inlay,
    Provider, QuickFix, YamlLocation,
};
use model::Project;

/// Embedded examples only bind to the project named in the document.
pub struct DemoServices;

impl Provider for DemoServices {
    fn provide(&self, doc: &Document<'_>, output: &mut Decorations) {
        Services::default().provide(doc, output);
    }

    fn hover(&self, doc: &Document<'_>, location: &YamlLocation) -> Option<HoverInfo> {
        hover::provide_hover(doc, location, None, None)
    }

    fn image_lookup(&self) -> Option<ImageLookupFn> {
        Some(registry::fake_lookup())
    }
}

#[derive(Default)]
pub struct Services {
    project_override: Option<String>,
    directory: Option<String>,
    fake_registry: bool,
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
            fake_registry: false,
        }
    }

    pub fn with_fake_registry(mut self, fake: bool) -> Self {
        self.fake_registry = fake;
        self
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
            let name = &entry.name;
            let Some((service_id, health)) = services.get(name) else {
                if !entry.optional
                    && let Some(range) = model::key_range(doc.source, entry.line)
                {
                    output.diagnostics.push(Diagnostic {
                        range,
                        message: format!(
                            "{name} drift · not deployed; Compose Up creates this service."
                        ),
                        fix: None,
                    });
                    output.diffs.push(DiffEntry {
                        service: name.clone(),
                        target: None,
                        field: "service".into(),
                        line: entry.line,
                        file: "defined in Compose".into(),
                        live: None,
                        revert: None,
                    });
                }
                continue;
            };
            output.gutters.push(Gutter {
                line: entry.line,
                target: service_id.clone(),
            });
            let drift_count = drift(doc, name, service_id, &entry, output);
            let mut label = service_label(doc.store, service_id, health);
            if drift_count > 0 {
                let suffix = if drift_count == 1 {
                    "1 diff".to_owned()
                } else {
                    format!("{drift_count} diffs")
                };
                label = format!("{label} · {suffix}");
            }
            let inlay_health = if drift_count > 0 && health.class() == HealthClass::Ok {
                HealthClass::Warn
            } else {
                health.class()
            };
            output.inlays.push(Inlay {
                line: entry.line,
                text: label,
                health: inlay_health,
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

    fn hover(&self, doc: &Document<'_>, location: &YamlLocation) -> Option<HoverInfo> {
        hover::provide_hover(
            doc,
            location,
            self.project_override.as_deref(),
            self.directory.as_deref(),
        )
    }

    fn image_lookup(&self) -> Option<ImageLookupFn> {
        Some(if self.fake_registry {
            registry::fake_lookup()
        } else {
            registry::live_lookup()
        })
    }
}

fn drift(
    doc: &Document<'_>,
    name: &str,
    service: &ResourceId,
    entry: &model::Service,
    output: &mut Decorations,
) -> usize {
    use dockyard_diagnostics::drift::{DriftField, ServiceSpec, service_drift};
    let text = |range: &Option<std::ops::Range<usize>>| {
        range
            .clone()
            .and_then(|r| doc.source.get(r))
            .map(str::to_owned)
    };
    let spec = ServiceSpec {
        image: text(&entry.image),
        mem_limit: text(&entry.memory_limit),
        restart: text(&entry.restart),
        ports: entry.ports.as_ref().and_then(|p| p.entries.clone()),
    };
    let containers: Vec<_> = doc
        .store
        .children(service)
        .into_iter()
        .filter(|id| id.kind == ResourceKind::Container)
        .filter_map(|id| doc.store.get(&id))
        .collect();
    let mut count = 0;
    for found in service_drift(&spec, &containers) {
        let range = match found.field {
            DriftField::Image => entry.image.clone(),
            DriftField::MemLimit => entry.memory_limit.clone(),
            DriftField::Restart => entry.restart.clone(),
            DriftField::Ports => entry
                .ports
                .as_ref()
                .and_then(|p| model::key_range(doc.source, p.line)),
        };
        let Some(range) = range else { continue };
        let line = match found.field {
            DriftField::Ports => entry.ports.as_ref().map_or(entry.line, |p| p.line),
            _ => doc.source[..range.start]
                .bytes()
                .filter(|b| *b == b'\n')
                .count(),
        };
        let quote = doc
            .source
            .get(range.clone())
            .and_then(|v| v.chars().next())
            .filter(|c| *c == '\'' || *c == '"');
        let fix = found
            .revert
            .as_ref()
            .filter(|_| found.field != DriftField::Ports)
            .map(|value| QuickFix {
                title: format!("Use deployed value {value}"),
                replacement: match quote {
                    Some(q) => format!("{q}{value}{q}"),
                    None => value.clone(),
                },
            });
        output.diffs.push(DiffEntry {
            service: name.to_owned(),
            target: Some(service.clone()),
            field: found.field.key().to_owned(),
            line,
            file: found.file.clone(),
            live: Some(found.live.clone()),
            revert: fix.as_ref().map(|f| (range.clone(), f.replacement.clone())),
        });
        output.diagnostics.push(Diagnostic {
            range,
            message: format!(
                "{name} drift · {} Recreate {name} to apply it.",
                found.message()
            ),
            fix,
        });
        count += 1;
    }
    count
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

    #[test]
    fn live_vs_file_diff_tracks_changes_reverts_and_undeployed_services() {
        let backend = FakeBackend::mockup(FakeOptions::default())
            .into_iter()
            .find(|b| b.id().0 == "docker:local")
            .unwrap();
        let store = Store::new(Default::default());
        for resource in &backend.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }

        // Unmodified demo fixture has zero drift.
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
        let clean = Decorations::collect(&doc, [&DemoServices as &dyn Provider]);
        assert!(clean.diffs.is_empty());

        // Bumping redis mem_limit clears OOM and reports mem_limit drift with revert.
        let bumped = source.replacen("mem_limit: 64m", "mem_limit: 256m", 1);
        syntax.highlight(&bumped);
        let bumped_mappings = syntax.mappings(&bumped);
        let bumped_doc = Document {
            source: &bumped,
            mappings: &bumped_mappings,
            ..doc
        };
        let redis_drift = Decorations::collect(&bumped_doc, [&DemoServices as &dyn Provider]);
        assert_eq!(redis_drift.diffs.len(), 1);
        let diff = &redis_drift.diffs[0];
        assert_eq!(diff.service, "redis");
        assert_eq!(diff.field, "mem_limit");
        assert_eq!(diff.file, "256m");
        assert_eq!(diff.live.as_deref(), Some("64 MiB"));
        assert_eq!(diff.revert.as_ref().unwrap().1, "64m");
        assert_eq!(redis_drift.diagnostics.len(), 1);
        assert!(redis_drift.diagnostics[0].message.contains("redis drift"));
        assert!(
            redis_drift
                .inlays
                .iter()
                .any(|i| i.text.contains("1 diff") && i.health == HealthClass::Error)
        );

        // Multiple drifts + undeployed non-optional service + optional profile service.
        let edited = bumped
            .replacen("image: shop/api:1.14.2", "image: shop/api:2.0.0", 1)
            .replacen("ports: [\"8080:8080\"]", "ports: [\"9090:8080\"]", 1)
            .replacen(
                "\nvolumes:",
                "\n  cache:\n    image: memcached:1.6\n  debug:\n    image: busybox\n    profiles: [debug]\n\nvolumes:",
                1,
            );
        syntax.highlight(&edited);
        let edited_mappings = syntax.mappings(&edited);
        let edited_doc = Document {
            source: &edited,
            mappings: &edited_mappings,
            ..doc
        };
        let multi = Decorations::collect(&edited_doc, [&DemoServices as &dyn Provider]);
        let summary: Vec<_> = multi
            .diffs
            .iter()
            .map(|d| (d.service.as_str(), d.field.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                ("api", "image"),
                ("api", "ports"),
                ("redis", "mem_limit"),
                ("cache", "service"),
            ]
        );
        assert!(
            multi
                .inlays
                .iter()
                .any(|i| i.text.contains("2 diffs") && i.health == HealthClass::Warn)
        );
        assert!(!multi.diffs.iter().any(|d| d.service == "debug"));
    }
}
