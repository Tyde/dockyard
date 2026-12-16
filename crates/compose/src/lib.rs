//! Link Compose source positions to label-derived Docker resources.
mod hover;
mod model;
pub mod registry;
mod runner;
pub use runner::valid_project_name;
mod spec;
mod worker;
pub use model::extract_env_files;
pub use worker::{Session, TrackedFile, run};

use dockyard_core::{Health, HealthClass, ResourceId, ResourceKind, Store};
use dockyard_editor::{
    Decorations, Diagnostic, DiffEntry, Document, Gutter, HoverInfo, ImageContextLookupFn,
    ImageLookupFn, ImageTagWatch, Inlay, InlayKind, Provider, QuickFix, YamlLocation,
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

    fn image_lookup_with_context(&self) -> Option<ImageContextLookupFn> {
        Some(registry::fake_lookup_with_context())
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
        let project = project_name.and_then(|name| {
            doc.store
                .by_kind(doc.backend, ResourceKind::ComposeProject)
                .into_iter()
                .find(|id| {
                    doc.store
                        .get(id)
                        .is_some_and(|snapshot| snapshot.name == name)
                })
        });

        let mut service_ids: std::collections::HashMap<String, ResourceId> =
            std::collections::HashMap::new();
        if let Some(project) = &project {
            if let Some(line) = model.services_line {
                output.gutters.push(Gutter {
                    line,
                    target: project.clone(),
                });
            }
            let services: std::collections::HashMap<_, _> = doc
                .store
                .children(project)
                .into_iter()
                .filter(|id| id.kind == ResourceKind::ComposeService)
                .filter_map(|id| {
                    doc.store
                        .get(&id)
                        .map(|service| (service.name.clone(), (id, service.health.clone())))
                })
                .collect();
            for (svc_name, (id, _)) in &services {
                service_ids.insert(svc_name.clone(), id.clone());
            }
            let images: Vec<_> = doc
                .store
                .by_kind(doc.backend, ResourceKind::Image)
                .into_iter()
                .filter_map(|id| doc.store.get(&id))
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
            for entry in &model.services {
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
                let drift_count = drift(doc, name, service_id, entry, output);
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
                    kind: InlayKind::Status(inlay_health),
                });
                let containers = doc.store.children(service_id);
                let has_image_drift = output
                    .diffs
                    .iter()
                    .any(|d| d.service == *name && d.field == "image");
                if !has_image_drift
                    && let Some(image_range) = entry.image.clone()
                    && let Some(raw_image) = doc.source.get(image_range.clone())
                {
                    let stale = containers.iter().any(|child| {
                        doc.store.get(child).is_some_and(|c| {
                            dockyard_diagnostics::stale_image_finding(&c, &images).is_some()
                        })
                    });
                    if stale {
                        let img = resolve_scalar(raw_image, doc.env)
                            .unwrap_or_else(|| model::unquote(raw_image).to_owned());
                        output.diagnostics.push(Diagnostic {
                            range: image_range,
                            message: format!(
                                "{name} · Deployed container runs an older image than local `{img}`; recreate {name} to apply it."
                            ),
                            fix: None,
                        });
                    }
                }
                let Some(value_range) = entry.memory_limit.clone() else {
                    continue;
                };
                let Some(raw_value) = doc.source.get(value_range.clone()) else {
                    continue;
                };
                let Some(resolved_value) = resolve_scalar(raw_value, doc.env) else {
                    continue;
                };
                let peak = containers
                    .iter()
                    .filter_map(|child| doc.store.stats_peak_mem(child))
                    .max();
                // An OOM kill stays on the container until it is recreated. Once the
                // file's limit differs from the limit the container died with, the
                // fix has been applied (or edited) and the kill no longer applies.
                let file_limit = dockyard_diagnostics::memory_limit_bytes(&resolved_value);
                let oom = containers.iter().any(|child| {
                    doc.store.get(child).is_some_and(|c| {
                        dockyard_diagnostics::has_recent_oom(&c, &doc.store.lifecycle(child))
                            && c.detail["mem_limit_bytes"]
                                .as_u64()
                                .is_none_or(|limit| Some(limit) == file_limit)
                    })
                });
                let found = if oom {
                    dockyard_diagnostics::memory_limit_after_oom(&resolved_value, peak)
                } else {
                    peak.and_then(|peak| dockyard_diagnostics::memory_limit(&resolved_value, peak))
                };
                let Some((message, replacement)) = found else {
                    continue;
                };
                let fix = (!raw_value.contains('$')).then(|| QuickFix {
                    title: format!("Set to {replacement}"),
                    replacement,
                });
                output.diagnostics.push(Diagnostic {
                    range: value_range,
                    message: format!("{name} · {message}"),
                    fix,
                });
            }
        }

        provide_image_tag_diagnostics(doc, &model, output);
        provide_image_watches(doc, &model, &service_ids, output);
        provide_port_collision_diagnostics(doc, &model, project_name, &service_ids, output);
        provide_healthcheck_diagnostics(doc, &model, &service_ids, output);
        provide_virtual_env_inlays(doc, &model, output);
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

    fn image_lookup_with_context(&self) -> Option<ImageContextLookupFn> {
        Some(if self.fake_registry {
            registry::fake_lookup_with_context()
        } else {
            registry::live_lookup_with_context()
        })
    }
}

fn resolve_scalar(raw: &str, env: &dockyard_editor::EnvMap) -> Option<String> {
    let unquoted = model::unquote(raw);
    if !unquoted.contains('$') {
        return Some(unquoted.to_owned());
    }
    let interp = dockyard_editor::interpolate(unquoted, env);
    (!interp.has_unresolved).then_some(interp.value)
}

fn provide_virtual_env_inlays(doc: &Document<'_>, model: &Project, output: &mut Decorations) {
    let mut used_lines: std::collections::HashSet<usize> =
        output.inlays.iter().map(|i| i.line).collect();

    for svc in &model.services {
        for (line, path) in &svc.env_files {
            if !used_lines.contains(line)
                && let Some((_, entries)) = doc.env.file_entries(path)
            {
                used_lines.insert(*line);
                output.inlays.push(Inlay {
                    line: *line,
                    text: format!(
                        "{} var{}",
                        entries.len(),
                        if entries.len() == 1 { "" } else { "s" }
                    ),
                    kind: InlayKind::VirtualValue { unresolved: false },
                });
            }
        }
    }

    for (line_idx, raw_line) in doc.source.lines().enumerate() {
        if used_lines.contains(&line_idx) {
            continue;
        }
        let (code, _) = dockyard_editor::split_yaml_comment(raw_line);
        if !code.contains('$') {
            continue;
        }
        let trimmed = code.trim();
        let expr_raw = if let Some(after_dash) = trimmed.strip_prefix('-') {
            let item = after_dash.trim();
            if let Some((key, val)) = item.split_once(": ")
                && !key.contains(['$', '/', '=', '\'', '"'])
            {
                val.trim()
            } else {
                let unquoted = model::unquote(item);
                if let Some((env_key, env_val)) = unquoted.split_once('=')
                    && env_key
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                    && !env_key.is_empty()
                {
                    env_val
                } else {
                    item
                }
            }
        } else if let Some((_, val)) = trimmed.split_once(": ") {
            val.trim()
        } else {
            trimmed
        };
        if expr_raw.is_empty() {
            continue;
        }
        let expr = model::unquote(expr_raw);
        let interp = dockyard_editor::interpolate(expr, doc.env);
        if interp.refs.is_empty() {
            continue;
        }
        let text = if interp.has_unresolved {
            let mut missing: Vec<&str> = Vec::new();
            for var in &interp.refs {
                if var.resolved.is_none() && !missing.contains(&var.name.as_str()) {
                    missing.push(var.name.as_str());
                }
            }
            if interp.refs.iter().any(|r| r.resolved.is_some()) {
                format!(
                    "→ {} (unset: {})",
                    truncate_inlay(&interp.display, 36),
                    missing.join(", ")
                )
            } else {
                format!("→ unset: {}", missing.join(", "))
            }
        } else {
            format!("→ {}", truncate_inlay(&interp.display, 64))
        };
        used_lines.insert(line_idx);
        output.inlays.push(Inlay {
            line: line_idx,
            text,
            kind: InlayKind::VirtualValue {
                unresolved: interp.has_unresolved,
            },
        });
    }
}

fn truncate_inlay(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn provide_image_tag_diagnostics(doc: &Document<'_>, model: &Project, output: &mut Decorations) {
    use dockyard_diagnostics::compose::{UnpinnedTag, unpinned_image_tag};
    for entry in &model.services {
        let Some(range) = entry.image.clone() else {
            continue;
        };
        let Some(raw) = doc.source.get(range.clone()) else {
            continue;
        };
        let Some(resolved) = resolve_scalar(raw, doc.env) else {
            continue;
        };
        let Some((kind, cleaned)) = unpinned_image_tag(&resolved) else {
            continue;
        };
        let message = match kind {
            UnpinnedTag::ImplicitLatest => format!(
                "{} · Image `{cleaned}` omits a tag and implicitly uses `:latest`; pin a specific version or digest.",
                entry.name
            ),
            UnpinnedTag::ExplicitLatest => format!(
                "{} · Image `{cleaned}` uses the mutable `:latest` tag; pin a specific version or digest.",
                entry.name
            ),
        };
        output.diagnostics.push(Diagnostic {
            range,
            message,
            fix: None,
        });
    }
}

fn provide_image_watches(
    doc: &Document<'_>,
    model: &Project,
    service_ids: &std::collections::HashMap<String, ResourceId>,
    output: &mut Decorations,
) {
    for entry in &model.services {
        let Some(range) = entry.image.clone() else {
            continue;
        };
        let Some(raw) = doc.source.get(range.clone()) else {
            continue;
        };
        let Some(resolved) = resolve_scalar(raw, doc.env) else {
            continue;
        };
        if dockyard_diagnostics::compose::unpinned_image_tag(&resolved).is_none() {
            continue;
        }
        let line = doc.source[..range.start]
            .bytes()
            .filter(|b| *b == b'\n')
            .count();
        let local_context = service_ids
            .get(&entry.name)
            .and_then(|sid| {
                doc.store
                    .children(sid)
                    .into_iter()
                    .filter(|id| id.kind == ResourceKind::Container)
                    .filter_map(|id| doc.store.get(&id))
                    .next()
            })
            .map(|c| dockyard_editor::local_image_context_for_container(doc.store, &c))
            .filter(|ctx| !ctx.is_empty());
        output.image_watches.push(ImageTagWatch {
            line,
            service: entry.name.clone(),
            image_ref: resolved,
            local_context,
        });
    }
}

fn provide_port_collision_diagnostics(
    doc: &Document<'_>,
    model: &Project,
    project_name: Option<&str>,
    service_ids: &std::collections::HashMap<String, ResourceId>,
    output: &mut Decorations,
) {
    use dockyard_diagnostics::compose::{live_container_bindings, parse_host_port_binding};

    struct ParsedEntry<'a> {
        svc_idx: usize,
        svc_name: &'a str,
        svc_line: usize,
        range: Option<std::ops::Range<usize>>,
        binding: dockyard_diagnostics::compose::HostPortBinding,
    }

    let mut parsed = Vec::new();
    for (svc_idx, entry) in model.services.iter().enumerate() {
        if entry.optional {
            continue;
        }
        let Some(ports) = &entry.ports else {
            continue;
        };
        let Some(entries) = &ports.entries else {
            continue;
        };
        for (idx, raw) in entries.iter().enumerate() {
            let Some(resolved) = resolve_scalar(raw, doc.env) else {
                continue;
            };
            let Some(binding) = parse_host_port_binding(&resolved) else {
                continue;
            };
            let range = ports
                .entry_ranges
                .get(idx)
                .cloned()
                .or_else(|| model::key_range(doc.source, ports.line));
            parsed.push(ParsedEntry {
                svc_idx,
                svc_name: &entry.name,
                svc_line: entry.line,
                range,
                binding,
            });
        }
    }
    if parsed.is_empty() {
        return;
    }

    let live_containers: Vec<_> = doc
        .store
        .by_kind(doc.backend, ResourceKind::Container)
        .into_iter()
        .filter_map(|id| doc.store.get(&id))
        .map(|c| {
            let bindings = live_container_bindings(&c);
            (c, bindings)
        })
        .filter(|(_, b)| !b.is_empty())
        .collect();

    for (i, item) in parsed.iter().enumerate() {
        let Some(range) = item.range.clone() else {
            continue;
        };
        let mut conflicts = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut push_conflict = |label: String| {
            if seen.insert(label.clone()) {
                conflicts.push(label);
            }
        };

        for (j, other) in parsed.iter().enumerate() {
            if i == j || !item.binding.conflicts_with(&other.binding) {
                continue;
            }
            if item.svc_idx == other.svc_idx {
                push_conflict("duplicate entry in this service".to_owned());
            } else {
                push_conflict(format!(
                    "service {} (line {})",
                    other.svc_name,
                    other.svc_line + 1
                ));
            }
        }

        for (container, live_bindings) in &live_containers {
            if service_ids
                .get(item.svc_name)
                .is_some_and(|sid| container.parent.as_ref() == Some(sid))
            {
                continue;
            }
            if project_name.is_some_and(|pn| {
                container
                    .labels
                    .get("com.docker.compose.project")
                    .map(String::as_str)
                    == Some(pn)
                    && container
                        .labels
                        .get("com.docker.compose.service")
                        .map(String::as_str)
                        == Some(item.svc_name)
            }) {
                continue;
            }
            if live_bindings
                .iter()
                .any(|lb| item.binding.conflicts_with(lb))
            {
                push_conflict(format!("running container {}", container.name));
            }
        }

        if !conflicts.is_empty() {
            output.diagnostics.push(Diagnostic {
                range,
                message: format!(
                    "{} · Host port {} collides with {}.",
                    item.svc_name,
                    item.binding.display_port(),
                    conflicts.join(", ")
                ),
                fix: None,
            });
        }
    }
}

fn provide_healthcheck_diagnostics(
    doc: &Document<'_>,
    model: &Project,
    service_ids: &std::collections::HashMap<String, ResourceId>,
    output: &mut Decorations,
) {
    let service_by_name: std::collections::HashMap<&str, &model::Service> = model
        .services
        .iter()
        .map(|s| (s.name.as_str(), s))
        .collect();

    for entry in &model.services {
        for dep in &entry.depends_on {
            let Some((cond, cond_range)) = &dep.condition else {
                continue;
            };
            if cond != "service_healthy" {
                continue;
            }
            let replacement = quote_like(doc.source.get(cond_range.clone()), "service_started");
            match service_by_name.get(dep.target.as_str()) {
                None => {
                    let range = model::key_range(doc.source, dep.line)
                        .unwrap_or_else(|| cond_range.clone());
                    output.diagnostics.push(Diagnostic {
                        range,
                        message: format!(
                            "{} · depends_on references unknown service `{}`.",
                            entry.name, dep.target
                        ),
                        fix: None,
                    });
                }
                Some(target) if target.healthcheck_disabled => {
                    output.diagnostics.push(Diagnostic {
                        range: cond_range.clone(),
                        message: format!(
                            "{} · depends_on `{}` waits for `service_healthy`, but `{}` disables its healthcheck.",
                            entry.name, dep.target, target.name
                        ),
                        fix: Some(QuickFix {
                            title: "Change condition to service_started".into(),
                            replacement,
                        }),
                    });
                }
                Some(target)
                    if !target.has_healthcheck
                        && !service_has_live_healthcheck(
                            doc.store,
                            service_ids.get(&target.name),
                        ) =>
                {
                    output.diagnostics.push(Diagnostic {
                        range: cond_range.clone(),
                        message: format!(
                            "{} · depends_on `{}` waits for `service_healthy`, but `{}` has no `healthcheck:` configured.",
                            entry.name, dep.target, target.name
                        ),
                        fix: Some(QuickFix {
                            title: "Change condition to service_started".into(),
                            replacement,
                        }),
                    });
                }
                _ => {}
            }
        }

        if entry.optional || entry.has_healthcheck || entry.healthcheck_disabled {
            continue;
        }
        let Some(restart_range) = entry.restart.clone() else {
            continue;
        };
        let Some(restart_raw) = doc.source.get(restart_range) else {
            continue;
        };
        if !dockyard_diagnostics::compose::is_always_on_restart(restart_raw) {
            continue;
        }
        let has_published_ports = entry
            .ports
            .as_ref()
            .is_some_and(|p| p.entries.as_ref().is_none_or(|e| !e.is_empty()));
        if !has_published_ports
            || service_has_live_healthcheck(doc.store, service_ids.get(&entry.name))
        {
            continue;
        }
        if let Some(range) = model::key_range(doc.source, entry.line) {
            let policy = model::unquote(restart_raw).trim();
            output.diagnostics.push(Diagnostic {
                range,
                message: format!(
                    "{} · Published service with `restart: {policy}` has no `healthcheck:` configured.",
                    entry.name
                ),
                fix: None,
            });
        }
    }
}

fn service_has_live_healthcheck(store: &Store, service_id: Option<&ResourceId>) -> bool {
    let Some(service_id) = service_id else {
        return false;
    };
    store
        .children(service_id)
        .into_iter()
        .filter(|id| id.kind == ResourceKind::Container)
        .filter_map(|id| store.get(&id))
        .any(|c| {
            c.detail["health_status"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
                || matches!(
                    c.health,
                    Health::Healthy | Health::Starting | Health::Degraded { .. }
                )
        })
}

fn quote_like(existing: Option<&str>, value: &str) -> String {
    let trimmed = existing.map(str::trim).unwrap_or_default();
    if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        format!("'{value}'")
    } else if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        format!("\"{value}\"")
    } else {
        value.to_owned()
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
        range.clone().and_then(|r| doc.source.get(r)).map(|raw| {
            resolve_scalar(raw, doc.env).unwrap_or_else(|| model::unquote(raw).to_owned())
        })
    };
    let resolved_ports = entry.ports.as_ref().and_then(|p| {
        p.entries.as_ref().map(|items| {
            items
                .iter()
                .map(|raw| {
                    resolve_scalar(raw, doc.env).unwrap_or_else(|| model::unquote(raw).to_owned())
                })
                .collect()
        })
    });
    let spec = ServiceSpec {
        image: text(&entry.image),
        mem_limit: text(&entry.memory_limit),
        restart: text(&entry.restart),
        ports: resolved_ports,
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
        let has_interpolation = doc
            .source
            .get(range.clone())
            .is_some_and(|raw| raw.contains('$'));
        let fix = found
            .revert
            .as_ref()
            .filter(|_| !has_interpolation && found.field != DriftField::Ports)
            .map(|value| QuickFix {
                title: drift_fix_title(value),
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

fn drift_fix_title(value: &str) -> String {
    if value.chars().count() <= 24 {
        format!("Use deployed value {value}")
    } else {
        "Use deployed value".to_owned()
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
            env: &dockyard_editor::EnvMap::default(),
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
        assert!(output.gutters.is_empty() && output.inlays.is_empty());
        assert!(
            !output
                .diagnostics
                .iter()
                .any(|d| d.message.contains("OOM kill"))
        );
        assert_eq!(output.diagnostics.len(), 2);
        assert!(
            output
                .diagnostics
                .iter()
                .any(|d| d.message.contains("8080/tcp") && d.message.contains("dev-stack-api-1"))
        );
        assert!(
            output
                .diagnostics
                .iter()
                .any(|d| d.message.contains("3000/tcp") && d.message.contains("dev-stack-web-1"))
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
            env: &dockyard_editor::EnvMap::default(),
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
            env: &dockyard_editor::EnvMap::default(),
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
                .any(|i| i.text.contains("1 diff")
                    && i.kind == InlayKind::Status(HealthClass::Error))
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
                .any(|i| i.text.contains("2 diffs")
                    && i.kind == InlayKind::Status(HealthClass::Warn))
        );
        assert!(!multi.diffs.iter().any(|d| d.service == "debug"));
    }

    #[test]
    fn warns_on_unpinned_latest_and_implicit_latest_images() {
        let store = Store::new(Default::default());
        let backend = dockyard_core::BackendId("docker:test".into());
        let source = concat!(
            "name: demo\n",
            "services:\n",
            "  proxy:\n",
            "    image: nginx\n",
            "  app:\n",
            "    image: \"ghcr.io/org/app:latest\"\n",
            "  pinned:\n",
            "    image: redis:7.4\n",
            "  digest:\n",
            "    image: busybox@sha256:1234\n",
            "  templated:\n",
            "    image: myorg/app:${TAG}\n",
        );
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        let mappings = syntax.mappings(source);
        let doc = Document {
            source,
            mappings: &mappings,
            env: &dockyard_editor::EnvMap::default(),
            store: &store,
            backend: &backend,
        };
        let out = Decorations::collect(&doc, [&Services::default() as &dyn Provider]);
        assert_eq!(out.diagnostics.len(), 2);
        assert!(out.diagnostics[0].message.contains("proxy"));
        assert!(
            out.diagnostics[0]
                .message
                .contains("implicitly uses `:latest`")
        );
        assert!(out.diagnostics[1].message.contains("app"));
        assert!(out.diagnostics[1].message.contains("mutable `:latest`"));
    }

    #[test]
    fn detects_intra_file_and_live_host_port_collisions() {
        let backend_impl = FakeBackend::mockup(FakeOptions::default())
            .into_iter()
            .find(|b| b.id().0 == "docker:local")
            .unwrap();
        let store = Store::new(Default::default());
        for resource in &backend_impl.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }

        let source = concat!(
            "name: other-stack\n",
            "services:\n",
            "  edge:\n",
            "    image: nginx:1.27\n",
            "    ports: [\"8080:80\", \"9000:9000\", \"9000:9001\"]\n",
            "  admin:\n",
            "    image: caddy:2.8\n",
            "    ports:\n",
            "      - \"9000:80\"\n",
            "      - \"127.0.0.1:9090:80\"\n",
            "  metrics:\n",
            "    image: prom/prometheus:v2.53.0\n",
            "    ports: [\"127.0.0.2:9090:9090\"]\n",
            "  disabled:\n",
            "    image: busybox:1.36\n",
            "    ports: [\"8080:80\"]\n",
            "    profiles: [debug]\n",
        );
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        let mappings = syntax.mappings(source);
        let doc = Document {
            source,
            mappings: &mappings,
            env: &dockyard_editor::EnvMap::default(),
            store: &store,
            backend: &backend_impl.id(),
        };
        let out = Decorations::collect(&doc, [&Services::default() as &dyn Provider]);
        let port_diags: Vec<_> = out
            .diagnostics
            .iter()
            .filter(|d| d.message.contains("Host port"))
            .collect();
        // edge: 8080 collides with dev-stack-api-1; edge 9000 (x2) collides with each other and admin;
        // admin 9000 collides with edge. admin 127.0.0.1:9090 vs metrics 127.0.0.2:9090 do not collide,
        // and optional profile service `disabled` is ignored.
        assert_eq!(port_diags.len(), 4, "{port_diags:?}");
        assert!(port_diags.iter().any(|d| d.message.contains(
            "edge · Host port 8080/tcp collides with running container dev-stack-api-1"
        )));
        assert!(
            port_diags
                .iter()
                .any(|d| d.message.contains("duplicate entry in this service")
                    && d.message.contains("service admin"))
        );
        assert!(port_diags.iter().any(|d| {
            d.message
                .contains("admin · Host port 9000/tcp collides with service edge")
        }));
    }

    #[test]
    fn detects_missing_healthcheck_for_service_healthy_with_quick_fix_and_always_on_services() {
        let store = Store::new(Default::default());
        let backend = dockyard_core::BackendId("docker:test".into());
        let source = concat!(
            "name: demo\n",
            "services:\n",
            "  api:\n",
            "    image: shop/api:1.0\n",
            "    restart: unless-stopped\n",
            "    ports: [\"8080:8080\"]\n",
            "    depends_on:\n",
            "      db:\n",
            "        condition: 'service_healthy'\n",
            "      cache:\n",
            "        condition: service_healthy\n",
            "  db:\n",
            "    image: postgres:16\n",
            "  cache:\n",
            "    image: redis:7.4\n",
            "    healthcheck:\n",
            "      disable: true\n",
            "  healthy_svc:\n",
            "    image: shop/web:1.0\n",
            "    restart: always\n",
            "    ports: [\"3000:3000\"]\n",
            "    healthcheck:\n",
            "      test: [\"CMD\", \"true\"]\n",
        );
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        let mappings = syntax.mappings(source);
        let doc = Document {
            source,
            mappings: &mappings,
            env: &dockyard_editor::EnvMap::default(),
            store: &store,
            backend: &backend,
        };
        let out = Decorations::collect(&doc, [&Services::default() as &dyn Provider]);
        // Expected:
        // 1. api published + restart: unless-stopped without healthcheck
        // 2. api depends_on db condition: 'service_healthy' (quick fix `'service_started'`)
        // 3. api depends_on cache condition: service_healthy (disabled; quick fix `service_started`)
        assert_eq!(out.diagnostics.len(), 3, "{:?}", out.diagnostics);
        assert!(out.diagnostics.iter().any(|d| {
            d.message
                .contains("Published service with `restart: unless-stopped`")
        }));
        let db_dep = out
            .diagnostics
            .iter()
            .find(|d| d.message.contains("depends_on `db`"))
            .unwrap();
        assert_eq!(
            db_dep.fix.as_ref().unwrap().replacement,
            "'service_started'"
        );
        let cache_dep = out
            .diagnostics
            .iter()
            .find(|d| d.message.contains("depends_on `cache`"))
            .unwrap();
        assert!(cache_dep.message.contains("disables its healthcheck"));
        assert_eq!(
            cache_dep.fix.as_ref().unwrap().replacement,
            "service_started"
        );
    }

    #[test]
    fn detects_stale_local_image_tag_without_duplicating_image_drift() {
        let backend_impl = FakeBackend::mockup(FakeOptions::default())
            .into_iter()
            .find(|b| b.id().0 == "docker:local")
            .unwrap();
        let store = Store::new(Default::default());
        for resource in &backend_impl.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }
        // Replace shop/api:1.14.2 image with a different digest while container runs old digest.
        let old_img = ResourceId::new(
            &backend_impl.id(),
            ResourceKind::Image,
            "sha256:ff0d6ee13a4b",
        );
        store.apply(BackendEvent::Removed(old_img));
        store.apply(BackendEvent::Upsert(dockyard_core::ResourceSnapshot {
            id: ResourceId::new(
                &backend_impl.id(),
                ResourceKind::Image,
                "sha256:999999999999",
            ),
            parent: None,
            name: "shop/api:1.14.2".into(),
            health: Health::Unknown,
            labels: Default::default(),
            detail: serde_json::json!({"tag": "shop/api:1.14.2"}),
        }));

        let source = dockyard_editor::EXAMPLES[0].2;
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        let mappings = syntax.mappings(source);
        let doc = Document {
            source,
            mappings: &mappings,
            env: &dockyard_editor::EnvMap::default(),
            store: &store,
            backend: &backend_impl.id(),
        };
        let out = Decorations::collect(&doc, [&DemoServices as &dyn Provider]);
        assert!(out.diagnostics.iter().any(|d| d.message.contains(
            "api · Deployed container runs an older image than local `shop/api:1.14.2`"
        )));

        // If the Compose file itself already drifted to a new tag, don't emit StaleImage too.
        let drifted = source.replacen("shop/api:1.14.2", "shop/api:2.0.0", 1);
        syntax.highlight(&drifted);
        let drifted_mappings = syntax.mappings(&drifted);
        let drifted_doc = Document {
            source: &drifted,
            mappings: &drifted_mappings,
            ..doc
        };
        let drifted_out = Decorations::collect(&drifted_doc, [&DemoServices as &dyn Provider]);
        assert!(
            !drifted_out
                .diagnostics
                .iter()
                .any(|d| d.message.contains("older image than local"))
        );
    }

    #[test]
    fn drift_fix_title_truncates_long_values_while_keeping_full_replacement() {
        assert_eq!(drift_fix_title("64m"), "Use deployed value 64m");
        assert_eq!(
            drift_fix_title("shop/api:1.14.2"),
            "Use deployed value shop/api:1.14.2"
        );
        let digest_ref = "ghcr.io/toeverything/affine@sha256:b649f5ce2384ffdf13c23bccf81d759e15973d59d0b0058af65d895a84373099";
        assert_eq!(drift_fix_title(digest_ref), "Use deployed value");

        let backend = FakeBackend::mockup(FakeOptions::default())
            .into_iter()
            .find(|b| b.id().0 == "docker:local")
            .unwrap();
        let store = Store::new(Default::default());
        for resource in &backend.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }
        let api_container_id = store
            .by_kind(&backend.id(), ResourceKind::Container)
            .into_iter()
            .find(|id| store.get(id).is_some_and(|snap| snap.name.contains("api")))
            .unwrap();
        let mut api_container = store.get(&api_container_id).unwrap();
        api_container.detail["image"] = serde_json::json!(digest_ref);
        store.apply(BackendEvent::Upsert(api_container));

        let source = dockyard_editor::EXAMPLES[0].2;
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        let mappings = syntax.mappings(source);
        let doc = Document {
            source,
            mappings: &mappings,
            env: &dockyard_editor::EnvMap::default(),
            store: &store,
            backend: &backend.id(),
        };
        let out = Decorations::collect(&doc, [&DemoServices as &dyn Provider]);
        let img_diag = out
            .diagnostics
            .iter()
            .find(|d| d.message.contains("api drift") && d.message.contains(digest_ref))
            .expect("expected image drift diagnostic");
        let fix = img_diag.fix.as_ref().expect("expected quick fix");
        assert_eq!(fix.title, "Use deployed value");
        assert_eq!(fix.replacement, digest_ref);
    }

    #[test]
    fn virtual_env_inlays_mask_secrets_and_drive_drift_and_diagnostics() {
        let backend = FakeBackend::mockup(FakeOptions::default())
            .into_iter()
            .find(|b| b.id().0 == "docker:local")
            .unwrap();
        let store = Store::new(Default::default());
        for resource in &backend.data().resources {
            store.apply(BackendEvent::Upsert(resource.clone()));
        }

        let env = dockyard_editor::EnvMap::from_files(&[(
            "/stack/.env".into(),
            "API_TAG=2.0.0\nAPI_PORT=8080\nUPLOAD_LOCATION=/data/uploads\nDB_USERNAME=affine\nDB_PASSWORD=supersecret\n".into(),
        )]);
        let source = concat!(
            "name: dev-stack\n",
            "services:\n",
            "  api:\n",
            "    image: shop/api:${API_TAG}\n",
            "    ports: [\"${API_PORT}:8080\"]\n",
            "    volumes:\n",
            "      - ${UPLOAD_LOCATION}:/root/.affine/storage\n",
            "    env_file:\n",
            "      - .env\n",
            "    environment:\n",
            "      - DATABASE_URL=postgresql://${DB_USERNAME}:${DB_PASSWORD}@postgres:5432/${DB_DATABASE:-affine}\n",
            "      - DB_PASSWORD=${DB_PASSWORD}\n",
            "      - OTHER=${MISSING_VAR}\n",
        );
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        let mappings = syntax.mappings(source);
        let doc = Document {
            source,
            mappings: &mappings,
            env: &env,
            store: &store,
            backend: &backend.id(),
        };
        let out = Decorations::collect(&doc, [&DemoServices as &dyn Provider]);

        // Image drift is detected through ${API_TAG}=2.0.0 vs live 1.14.2, without destructive quick fix.
        let drift_diag = out
            .diagnostics
            .iter()
            .find(|d| d.message.contains("api drift") && d.message.contains("shop/api:2.0.0"))
            .expect("expected resolved image drift");
        assert!(drift_diag.fix.is_none());

        // Virtual inlays show resolved values, env_file count, masked secrets, and unset warnings.
        assert!(out.inlays.iter().any(|i| i.text == "→ shop/api:2.0.0"
            && i.kind == InlayKind::VirtualValue { unresolved: false }));
        assert!(
            out.inlays
                .iter()
                .any(|i| i.text == "→ /data/uploads:/root/.affine/storage"
                    && i.kind == InlayKind::VirtualValue { unresolved: false })
        );
        assert!(
            out.inlays
                .iter()
                .any(|i| i.text == "5 vars"
                    && i.kind == InlayKind::VirtualValue { unresolved: false })
        );
        assert!(out.inlays.iter().any(|i| i.text
            == "→ postgresql://affine:••••@postgres:5432/affine"
            && i.kind == InlayKind::VirtualValue { unresolved: false }));
        assert!(
            out.inlays
                .iter()
                .any(|i| i.text == "→ ••••"
                    && i.kind == InlayKind::VirtualValue { unresolved: false })
        );
        assert!(out.inlays.iter().any(|i| i.text == "→ unset: MISSING_VAR"
            && i.kind == InlayKind::VirtualValue { unresolved: true }));
        assert!(!out.inlays.iter().any(|i| i.text.contains("supersecret")));
    }

    #[test]
    fn populates_image_watches_for_explicit_and_implicit_latest_services() {
        let store = Store::new(Default::default());
        let backend = dockyard_core::BackendId("docker:local".into());
        let proj_id = ResourceId::new(&backend, ResourceKind::ComposeProject, "mystack");
        let svc_id = ResourceId::new(&backend, ResourceKind::ComposeService, "mystack/web");
        let cont_id = ResourceId::new(&backend, ResourceKind::Container, "c1");
        store.apply(dockyard_core::BackendEvent::Upsert(
            dockyard_core::ResourceSnapshot {
                id: proj_id.clone(),
                parent: None,
                name: "mystack".into(),
                health: Health::Running,
                labels: Default::default(),
                detail: serde_json::json!({}),
            },
        ));
        store.apply(dockyard_core::BackendEvent::Upsert(
            dockyard_core::ResourceSnapshot {
                id: svc_id.clone(),
                parent: Some(proj_id),
                name: "web".into(),
                health: Health::Running,
                labels: Default::default(),
                detail: serde_json::json!({"image": "nginx:latest"}),
            },
        ));
        store.apply(dockyard_core::BackendEvent::Upsert(
            dockyard_core::ResourceSnapshot {
                id: cont_id,
                parent: Some(svc_id),
                name: "mystack-web-1".into(),
                health: Health::Running,
                labels: Default::default(),
                detail: serde_json::json!({
                    "image": "nginx:latest",
                    "image_digest": "sha256:abc123456789000",
                }),
            },
        ));

        let source = concat!(
            "name: mystack\n",
            "services:\n",
            "  web:\n",
            "    image: nginx:latest\n",
            "  proxy:\n",
            "    image: caddy\n",
            "  db:\n",
            "    image: postgres:16-alpine\n",
        );
        let env = dockyard_editor::EnvMap::default();
        let mut syntax = dockyard_editor::Syntax::new(dockyard_editor::Language::Yaml);
        syntax.highlight(source);
        let mappings = syntax.mappings(source);
        let doc = Document {
            source,
            mappings: &mappings,
            env: &env,
            store: &store,
            backend: &backend,
        };
        let out = Decorations::collect(&doc, [&Services::default() as &dyn Provider]);
        assert_eq!(out.image_watches.len(), 2);
        assert_eq!(out.image_watches[0].service, "web");
        assert_eq!(out.image_watches[0].image_ref, "nginx:latest");
        assert_eq!(out.image_watches[0].line, 3);
        assert_eq!(
            out.image_watches[0]
                .local_context
                .as_ref()
                .and_then(|c| c.image_id.as_deref()),
            Some("sha256:abc123456789000")
        );
        assert_eq!(out.image_watches[1].service, "proxy");
        assert_eq!(out.image_watches[1].image_ref, "caddy");
        assert_eq!(out.image_watches[1].line, 5);
    }
}
