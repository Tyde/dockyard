//! Rich JetBrains-style Compose hover provider combining live Docker Store state,
//! Compose Specification docs, cross-file references, and image update queries.

use crate::model::{ComposeIndex, VolumeMountKind, parse_short_volume, unquote};
use crate::registry::parse_image_ref;
use crate::spec;
use dockyard_core::{Health, HealthClass, ResourceId, ResourceKind, ResourceSnapshot, Store};
use dockyard_diagnostics::{
    Finding, RestartHistory, Severity, container_findings, memory_limit_bytes,
};
use dockyard_editor::{
    Document, EnvVarTarget, HoverAction, HoverField, HoverInfo, HoverListItem, HoverSection,
    HoverSeverity, ImageQuery, YamlLocation, YamlPart,
};

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;

struct Context<'a> {
    doc: &'a Document<'a>,
    index: ComposeIndex,
    project_id: Option<ResourceId>,
    project_snap: Option<ResourceSnapshot>,
    services: std::collections::HashMap<String, ResourceSnapshot>,
}

impl<'a> Context<'a> {
    fn build(
        doc: &'a Document<'a>,
        project_override: Option<&str>,
        directory: Option<&str>,
    ) -> Self {
        let mut index = ComposeIndex::parse(doc, directory);
        let project_name = project_override
            .map(str::to_owned)
            .or_else(|| index.project_name.clone());
        index.project_name = project_name.clone();
        let project_snap = project_name.as_deref().and_then(|name| {
            doc.store
                .by_kind(doc.backend, ResourceKind::ComposeProject)
                .into_iter()
                .filter_map(|id| doc.store.get(&id))
                .find(|s| s.name == name)
        });
        let project_id = project_snap.as_ref().map(|s| s.id.clone());
        let mut services = std::collections::HashMap::new();
        if let Some(pid) = &project_id {
            for cid in doc.store.children(pid) {
                if cid.kind == ResourceKind::ComposeService
                    && let Some(snap) = doc.store.get(&cid)
                {
                    services.insert(snap.name.clone(), snap);
                }
            }
        }
        Self {
            doc,
            index,
            project_id,
            project_snap,
            services,
        }
    }

    fn containers_of(&self, service_name: &str) -> Vec<ResourceSnapshot> {
        let Some(svc) = self.services.get(service_name) else {
            return Vec::new();
        };
        self.doc
            .store
            .children(&svc.id)
            .into_iter()
            .filter(|id| id.kind == ResourceKind::Container)
            .filter_map(|id| self.doc.store.get(&id))
            .collect()
    }

    fn all_containers(&self) -> Vec<ResourceSnapshot> {
        self.doc
            .store
            .by_kind(self.doc.backend, ResourceKind::Container)
            .into_iter()
            .filter_map(|id| self.doc.store.get(&id))
            .collect()
    }

    fn find_network(&self, docker_name: &str) -> Option<ResourceSnapshot> {
        self.doc
            .store
            .by_kind(self.doc.backend, ResourceKind::Network)
            .into_iter()
            .filter_map(|id| self.doc.store.get(&id))
            .find(|n| n.name == docker_name)
    }

    fn find_volume(&self, docker_name: &str) -> Option<ResourceSnapshot> {
        self.doc
            .store
            .by_kind(self.doc.backend, ResourceKind::Volume)
            .into_iter()
            .filter_map(|id| self.doc.store.get(&id))
            .find(|v| v.name == docker_name)
    }

    fn find_image_by_digest(&self, digest: &str) -> Option<ResourceSnapshot> {
        let want = digest
            .trim()
            .strip_prefix("sha256:")
            .map(str::to_ascii_lowercase)?;
        if want.is_empty() {
            return None;
        }
        self.doc
            .store
            .by_kind(self.doc.backend, ResourceKind::Image)
            .into_iter()
            .filter_map(|id| self.doc.store.get(&id))
            .find(|img| {
                let Some(have) = img
                    .id
                    .key
                    .trim()
                    .strip_prefix("sha256:")
                    .map(str::to_ascii_lowercase)
                else {
                    return false;
                };
                if have == want {
                    return true;
                }
                let (short, long) = if have.len() <= want.len() {
                    (have, want.clone())
                } else {
                    (want.clone(), have)
                };
                short.len() >= 12 && long.starts_with(&short)
            })
    }

    fn find_image(&self, image_ref: &str) -> Option<ResourceSnapshot> {
        let normalized = normalize_image_for_match(image_ref);
        self.doc
            .store
            .by_kind(self.doc.backend, ResourceKind::Image)
            .into_iter()
            .filter_map(|id| self.doc.store.get(&id))
            .find(|img| {
                let matches_name = normalize_image_for_match(&img.name) == normalized;
                let matches_tag = img.detail["repo_tags"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str())
                    .any(|t| normalize_image_for_match(t) == normalized);
                matches_name || matches_tag
            })
    }
}

pub(crate) fn provide_hover(
    doc: &Document<'_>,
    location: &YamlLocation,
    project_override: Option<&str>,
    directory: Option<&str>,
) -> Option<HoverInfo> {
    let ctx = Context::build(doc, project_override, directory);
    let path: Vec<&str> = location.path.iter().map(String::as_str).collect();

    let mut info = match path.as_slice() {
        ["name"] | ["services"] => Some(hover_project(&ctx, location)),
        ["version"] => Some(hover_version(&ctx, location)),
        ["networks"] => Some(hover_top_networks_overview(&ctx, location)),
        ["networks", net] => Some(hover_top_network(&ctx, location, net)),
        ["networks", net, ..] => Some(hover_top_network_prop(&ctx, location, net)),
        ["volumes"] => Some(hover_top_volumes_overview(&ctx, location)),
        ["volumes", vol] => Some(hover_top_volume(&ctx, location, vol)),
        ["volumes", vol, ..] => Some(hover_top_volume_prop(&ctx, location, vol)),
        ["configs"] => Some(hover_top_assets_overview(
            &ctx, location, "configs", "Config",
        )),
        ["secrets"] => Some(hover_top_assets_overview(
            &ctx, location, "secrets", "Secret",
        )),
        ["configs", name, ..] => Some(hover_top_asset(&ctx, location, "configs", name)),
        ["secrets", name, ..] => Some(hover_top_asset(&ctx, location, "secrets", name)),
        ["services", svc] => Some(hover_service(&ctx, location, svc)),
        ["services", svc, "image"] => Some(hover_image(&ctx, location, svc)),
        ["services", svc, "ports", ..] => Some(hover_ports(&ctx, location, svc)),
        ["services", svc, "networks"] => Some(hover_service_networks(&ctx, location, svc, None)),
        ["services", svc, "networks", net, ..] => {
            Some(hover_service_networks(&ctx, location, svc, Some(net)))
        }
        ["services", svc, "volumes", ..] => Some(hover_service_volumes(&ctx, location, svc)),
        ["services", svc, "depends_on"] => Some(hover_depends_on(&ctx, location, svc, None)),
        ["services", svc, "depends_on", dep, ..] => {
            Some(hover_depends_on(&ctx, location, svc, Some(dep)))
        }
        ["services", svc, "environment"] => Some(hover_environment(&ctx, location, svc, None)),
        ["services", svc, "environment", key] => {
            Some(hover_environment(&ctx, location, svc, Some(key)))
        }
        ["services", svc, "env_file", ..] => Some(hover_env_file(&ctx, location, svc)),
        [
            "services",
            svc,
            "mem_limit" | "mem_reservation" | "memswap_limit",
        ]
        | [
            "services",
            svc,
            "deploy",
            "resources",
            "limits" | "reservations",
            "memory",
        ] => Some(hover_memory(&ctx, location, svc)),
        ["services", svc, "restart"] => Some(hover_restart(&ctx, location, svc)),
        ["services", svc, "healthcheck", ..] => Some(hover_healthcheck(&ctx, location, svc)),
        ["services", svc, "configs", ..] => {
            Some(hover_service_asset(&ctx, location, svc, "configs"))
        }
        ["services", svc, "secrets", ..] => {
            Some(hover_service_asset(&ctx, location, svc, "secrets"))
        }
        ["services", svc, "labels", ..] => Some(hover_labels(&ctx, location, svc)),
        ["services", svc, "deploy", ..] => Some(hover_deploy(&ctx, location, svc)),
        _ => hover_spec_fallback(&ctx, location),
    }?;

    enrich_with_env_interpolation(&ctx, location, &mut info);
    Some(info)
}

fn hover_project(ctx: &Context<'_>, location: &YamlLocation) -> HoverInfo {
    let name = ctx
        .project_snap
        .as_ref()
        .map(|s| s.name.clone())
        .or_else(|| ctx.index.project_name.clone())
        .unwrap_or_else(|| "compose".to_owned());
    let status = ctx
        .project_snap
        .as_ref()
        .map(|s| (health_label(&s.health), severity_of(&s.health)));
    let mut fields = vec![HoverField {
        label: "Project".into(),
        value: name.clone(),
        monospace: true,
        tone: None,
    }];
    if let Some(snap) = &ctx.project_snap {
        let running = ctx
            .services
            .values()
            .filter(|s| matches!(s.health, Health::Running | Health::Healthy))
            .count();
        fields.push(HoverField {
            label: "Deployed".into(),
            value: format!("{running} of {} services running", ctx.services.len()),
            monospace: false,
            tone: None,
        });
        if let Some(dir) = snap.detail["working_dir"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            fields.push(HoverField {
                label: "Working dir".into(),
                value: dir.to_owned(),
                monospace: true,
                tone: None,
            });
        }
        if let Some(files) = snap.detail["config_files"].as_array() {
            let joined: Vec<&str> = files.iter().filter_map(|v| v.as_str()).collect();
            if !joined.is_empty() {
                fields.push(HoverField {
                    label: "Config files".into(),
                    value: joined.join(", "),
                    monospace: true,
                    tone: None,
                });
            }
        }
    } else {
        fields.push(HoverField {
            label: "Status".into(),
            value: "Not deployed on active Docker host".into(),
            monospace: false,
            tone: Some(HoverSeverity::Info),
        });
    }

    let mut sections = vec![HoverSection::Fields {
        title: None,
        items: fields,
    }];
    if !ctx.index.services.is_empty() {
        let items = ctx
            .index
            .services
            .iter()
            .map(|svc| {
                let (detail, tone) = match ctx.services.get(&svc.name) {
                    Some(snap) => (
                        Some(health_label(&snap.health)),
                        Some(severity_of(&snap.health)),
                    ),
                    None => (Some("not deployed".into()), None),
                };
                HoverListItem {
                    label: svc.name.clone(),
                    detail,
                    tone,
                    jump_line: Some(svc.line),
                }
            })
            .collect();
        sections.push(HoverSection::List {
            title: format!("Services ({})", ctx.index.services.len()),
            items,
        });
    }
    if let Some(doc) = spec::doc_for_path(&location.path) {
        sections.push(HoverSection::Description(doc.summary.to_owned()));
    }
    let mut actions = Vec::new();
    if let Some(pid) = &ctx.project_id {
        actions.push(HoverAction::Inspect {
            label: "Inspect project".into(),
            target: pid.clone(),
        });
    }
    HoverInfo {
        range: location.range.clone(),
        title: format!("project {name}"),
        badge: "Project".into(),
        status,
        sections,
        actions,
        image_query: None,
        image_update: None,
    }
}

fn hover_version(_ctx: &Context<'_>, location: &YamlLocation) -> HoverInfo {
    let mut sections = vec![HoverSection::Notice {
        severity: HoverSeverity::Warn,
        text: "The top-level `version` key is obsolete in the Compose Specification and ignored by modern Docker Compose.".into(),
    }];
    if let Some(doc) = spec::doc_for_path(&location.path) {
        sections.push(HoverSection::Description(doc.summary.to_owned()));
    }
    HoverInfo {
        range: location.range.clone(),
        title: "version".into(),
        badge: "Deprecated".into(),
        status: None,
        sections,
        actions: Vec::new(),
        image_query: None,
        image_update: None,
    }
}

fn hover_service(ctx: &Context<'_>, location: &YamlLocation, svc_name: &str) -> HoverInfo {
    let svc_snap = ctx.services.get(svc_name);
    let containers = ctx.containers_of(svc_name);
    let entry = ctx.index.service(svc_name);

    let status = svc_snap
        .map(|s| (health_label(&s.health), severity_of(&s.health)))
        .or_else(|| {
            entry
                .and_then(|e| (!e.optional).then_some(("Not deployed".into(), HoverSeverity::Warn)))
        });

    let mut sections = Vec::new();
    let mut fields = Vec::new();

    if let Some(image_val) = entry
        .and_then(|e| e.image.clone())
        .and_then(|r| ctx.doc.source.get(r))
        .map(unquote)
        .or_else(|| svc_snap.and_then(|s| s.detail["image"].as_str()))
    {
        fields.push(HoverField {
            label: "Image".into(),
            value: image_val.to_owned(),
            monospace: true,
            tone: None,
        });
    }
    if let Some(build) = entry.and_then(|e| e.build.as_ref()) {
        fields.push(HoverField {
            label: "Build".into(),
            value: build.clone(),
            monospace: true,
            tone: None,
        });
    }
    if !containers.is_empty() {
        fields.push(HoverField {
            label: "Replicas".into(),
            value: format!("{}", containers.len()),
            monospace: false,
            tone: None,
        });
        if let Some(first) = containers.first() {
            let short_id: String = first.id.key.chars().take(12).collect();
            fields.push(HoverField {
                label: "Container".into(),
                value: format!("{} ({short_id})", first.name),
                monospace: true,
                tone: None,
            });
            if let Some(stats) = ctx.doc.store.latest_stats(&first.id) {
                let mem = human_bytes(stats.mem_bytes);
                let mem_text = match stats
                    .mem_limit_bytes
                    .or_else(|| first.detail["mem_limit_bytes"].as_u64())
                {
                    Some(lim) if lim > 0 => format!(
                        "{mem} / {} ({:.0}%)",
                        human_bytes(lim),
                        (stats.mem_bytes as f64 / lim as f64) * 100.0
                    ),
                    _ => mem,
                };
                fields.push(HoverField {
                    label: "Live usage".into(),
                    value: format!("CPU {:.1}% · Mem {mem_text}", stats.cpu_percent),
                    monospace: true,
                    tone: None,
                });
            } else if let Some(peak) = ctx.doc.store.stats_peak_mem(&first.id) {
                fields.push(HoverField {
                    label: "Peak memory".into(),
                    value: human_bytes(peak),
                    monospace: true,
                    tone: None,
                });
            }
            if let Some(net) = first.detail["network"].as_str().filter(|s| !s.is_empty()) {
                let subnet = ctx
                    .find_network(net.split(',').next().unwrap_or("").trim())
                    .and_then(|n| n.detail["subnet"].as_str().map(str::to_owned));
                let val = match subnet {
                    Some(sub) => format!("{net} ({sub})"),
                    None => net.to_owned(),
                };
                fields.push(HoverField {
                    label: "Networks".into(),
                    value: val,
                    monospace: true,
                    tone: None,
                });
            }
            let ports = format_live_ports(first);
            if !ports.is_empty() {
                fields.push(HoverField {
                    label: "Published".into(),
                    value: ports.join(", "),
                    monospace: true,
                    tone: None,
                });
            }
            if let Some(restarts) = first.detail["restart_count"].as_u64().filter(|n| *n > 0) {
                fields.push(HoverField {
                    label: "Restarts".into(),
                    value: restarts.to_string(),
                    monospace: false,
                    tone: Some(HoverSeverity::Warn),
                });
            }
        }
    }
    if !fields.is_empty() {
        sections.push(HoverSection::Fields {
            title: None,
            items: fields,
        });
    }

    // Surface container findings if any.
    for container in &containers {
        for finding in container_findings_for(ctx.doc.store, container) {
            sections.push(HoverSection::Notice {
                severity: match finding.severity {
                    Severity::Error => HoverSeverity::Error,
                    Severity::Warning => HoverSeverity::Warn,
                    Severity::Info => HoverSeverity::Info,
                },
                text: format!("{}: {}", finding.short, finding.title),
            });
        }
    }

    // Cross-file dependencies and dependents.
    if let Some(e) = entry
        && !e.depends_on.is_empty()
    {
        let items = e
            .depends_on
            .iter()
            .map(|(dep, cond)| HoverListItem {
                label: dep.clone(),
                detail: cond
                    .clone()
                    .or_else(|| ctx.services.get(dep).map(|s| health_label(&s.health))),
                tone: ctx.services.get(dep).map(|s| severity_of(&s.health)),
                jump_line: ctx.index.service(dep).map(|s| s.line),
            })
            .collect();
        sections.push(HoverSection::List {
            title: "Depends on".into(),
            items,
        });
    }
    let dependents: Vec<HoverListItem> = ctx
        .index
        .services
        .iter()
        .filter(|other| other.depends_on.iter().any(|(d, _)| d == svc_name))
        .map(|other| HoverListItem {
            label: other.name.clone(),
            detail: ctx
                .services
                .get(&other.name)
                .map(|s| health_label(&s.health)),
            tone: ctx
                .services
                .get(&other.name)
                .map(|s| severity_of(&s.health)),
            jump_line: Some(other.line),
        })
        .collect();
    if !dependents.is_empty() {
        sections.push(HoverSection::List {
            title: "Required by".into(),
            items: dependents,
        });
    }

    let mut actions = Vec::new();
    if let Some(target) = containers
        .first()
        .map(|c| c.id.clone())
        .or_else(|| svc_snap.map(|s| s.id.clone()))
    {
        actions.push(HoverAction::Inspect {
            label: "Inspect".into(),
            target,
        });
    }
    if let Some(img) = entry
        .and_then(|e| e.image.clone())
        .and_then(|r| ctx.doc.source.get(r))
        .map(unquote)
    {
        actions.push(HoverAction::Copy {
            label: "Copy image".into(),
            value: img.to_owned(),
        });
    }

    HoverInfo {
        range: location.range.clone(),
        title: format!("services.{svc_name}"),
        badge: "Service".into(),
        status,
        sections,
        actions,
        image_query: None,
        image_update: None,
    }
}

fn hover_image(ctx: &Context<'_>, location: &YamlLocation, svc_name: &str) -> HoverInfo {
    let entry = ctx.index.service(svc_name);
    let value_range = entry.and_then(|e| e.image.clone());
    let raw_scalar = match &location.part {
        YamlPart::Value { raw, .. } => Some(raw.clone()),
        _ => value_range
            .clone()
            .and_then(|r| ctx.doc.source.get(r))
            .map(str::to_owned),
    };
    let quote = raw_scalar.as_deref().and_then(surrounding_quote);
    let image_ref = raw_scalar
        .as_deref()
        .map(unquote)
        .unwrap_or_default()
        .to_owned();

    let interp = dockyard_editor::interpolate(&image_ref, ctx.doc.env);
    let has_interp = !interp.refs.is_empty();
    let resolved_image = (has_interp && !interp.has_unresolved).then(|| interp.value.clone());
    let parsed_yaml = if has_interp {
        None
    } else {
        parse_image_ref(&image_ref)
    };
    let parsed_resolved = resolved_image.as_deref().and_then(parse_image_ref);
    let containers = ctx.containers_of(svc_name);
    let deployed_image = containers
        .first()
        .and_then(|c| c.detail["image"].as_str())
        .map(str::to_owned);
    let deployed_digest = containers
        .first()
        .and_then(|c| c.detail["image_digest"].as_str())
        .map(str::to_owned);
    let (parsed, query_ref, editable) = match parsed_yaml {
        Some(p) => (Some(p), image_ref.clone(), true),
        None => match parsed_resolved {
            Some(p) => (Some(p), resolved_image.clone().unwrap_or_default(), false),
            None => match deployed_image
                .as_deref()
                .and_then(|live| parse_image_ref(live).map(|p| (p, live.to_owned())))
            {
                Some((p, live)) => (Some(p), live, false),
                None => (None, image_ref.clone(), false),
            },
        },
    };
    let effective_image = resolved_image.as_deref().unwrap_or(&image_ref);
    let local_img = deployed_digest
        .as_deref()
        .and_then(|d| ctx.find_image_by_digest(d))
        .or_else(|| {
            (!query_ref.is_empty())
                .then(|| ctx.find_image(&query_ref))
                .flatten()
        });
    let local_context = containers
        .first()
        .map(|c| dockyard_editor::local_image_context_for_container(ctx.doc.store, c))
        .filter(|c| !c.is_empty());

    let mut sections = Vec::new();
    let mut fields = Vec::new();
    if !editable && !image_ref.is_empty() {
        fields.push(HoverField {
            label: "Expression".into(),
            value: image_ref.clone(),
            monospace: true,
            tone: None,
        });
    }
    if has_interp {
        fields.push(HoverField {
            label: "Resolved".into(),
            value: interp.display.clone(),
            monospace: true,
            tone: interp.has_unresolved.then_some(HoverSeverity::Warn),
        });
    }
    if let Some(p) = &parsed {
        fields.push(HoverField {
            label: "Registry".into(),
            value: p.registry.clone(),
            monospace: true,
            tone: None,
        });
        fields.push(HoverField {
            label: "Repository".into(),
            value: p.repository.clone(),
            monospace: true,
            tone: None,
        });
        let tag_label = if p.implicit_latest {
            "latest (implicit)"
        } else if p.tag.is_empty() {
            "digest-pinned"
        } else {
            p.tag.as_str()
        };
        fields.push(HoverField {
            label: "Tag".into(),
            value: tag_label.to_owned(),
            monospace: true,
            tone: p.implicit_latest.then_some(HoverSeverity::Warn),
        });
    } else if !image_ref.is_empty() && editable {
        fields.push(HoverField {
            label: "Reference".into(),
            value: image_ref.clone(),
            monospace: true,
            tone: None,
        });
    }

    if let Some(live) = &deployed_image {
        let matches = normalize_image_for_match(live) == normalize_image_for_match(effective_image);
        fields.push(HoverField {
            label: "Deployed".into(),
            value: live.clone(),
            monospace: true,
            tone: (!matches).then_some(HoverSeverity::Warn),
        });
    }
    if let Some(digest) = &deployed_digest {
        let short: String = digest.chars().take(24).collect();
        fields.push(HoverField {
            label: "Digest".into(),
            value: format!("{short}…"),
            monospace: true,
            tone: None,
        });
    }
    if let Some(img) = &local_img {
        if let Some(size) = img.detail["size_bytes"].as_u64() {
            fields.push(HoverField {
                label: "Local size".into(),
                value: human_bytes(size),
                monospace: false,
                tone: None,
            });
        }
        let extra_tags: Vec<&str> = img.detail["repo_tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .filter(|t| *t != image_ref)
            .take(4)
            .collect();
        if !extra_tags.is_empty() {
            fields.push(HoverField {
                label: "Local tags".into(),
                value: extra_tags.join(", "),
                monospace: true,
                tone: None,
            });
        }
    }
    if !fields.is_empty() {
        sections.push(HoverSection::Fields {
            title: None,
            items: fields,
        });
    }

    if let Some(live) = &deployed_image
        && !effective_image.is_empty()
        && !effective_image.contains('$')
        && normalize_image_for_match(live) != normalize_image_for_match(effective_image)
    {
        sections.push(HoverSection::Notice {
            severity: HoverSeverity::Warn,
            text: format!(
                "Deployed container currently runs {live}. Recreate {svc_name} to switch to {effective_image}."
            ),
        });
    }

    if let Some(doc) = spec::doc_for_path(&location.path) {
        sections.push(HoverSection::Description(doc.summary.to_owned()));
    }

    let env_target = if has_interp
        && !interp.has_unresolved
        && interp.refs.len() == 1
        && let Some((file, line)) = &interp.refs[0].source
    {
        let r = &interp.refs[0].range;
        if *r == (0..image_ref.len()) {
            Some(EnvVarTarget {
                var_name: interp.refs[0].name.clone(),
                file: file.clone(),
                line: *line,
                whole_image: true,
            })
        } else if r.end == image_ref.len() && image_ref[..r.start].ends_with(':') {
            Some(EnvVarTarget {
                var_name: interp.refs[0].name.clone(),
                file: file.clone(),
                line: *line,
                whole_image: false,
            })
        } else {
            None
        }
    } else {
        None
    };

    let image_query = if parsed.is_some()
        && let Some(vr) = value_range
        && !query_ref.is_empty()
    {
        Some(ImageQuery {
            image_ref: query_ref,
            value_range: vr,
            quote,
            editable,
            env_target,
            local_context,
        })
    } else {
        None
    };

    let mut actions = Vec::new();
    if let Some(img) = &local_img {
        actions.push(HoverAction::Inspect {
            label: "Inspect image".into(),
            target: img.id.clone(),
        });
    }
    if !image_ref.is_empty() {
        actions.push(HoverAction::Copy {
            label: "Copy image".into(),
            value: image_ref.clone(),
        });
    }

    HoverInfo {
        range: location.range.clone(),
        title: if image_ref.is_empty() {
            "image".into()
        } else {
            image_ref
        },
        badge: "Image".into(),
        status: None,
        sections,
        actions,
        image_query,
        image_update: None,
    }
}

fn hover_ports(ctx: &Context<'_>, location: &YamlLocation, svc_name: &str) -> HoverInfo {
    let containers = ctx.containers_of(svc_name);
    let mut sections = Vec::new();
    let mut actions = Vec::new();
    let mut title = format!("{svc_name}.ports");

    if let YamlPart::SequenceItem { value, .. } = &location.part {
        title = value.clone();
        let parsed = parse_port_display(value);
        let mut fields = vec![
            HoverField {
                label: "Host IP".into(),
                value: parsed.host_ip.clone().unwrap_or_else(|| "0.0.0.0".into()),
                monospace: true,
                tone: None,
            },
            HoverField {
                label: "Host port".into(),
                value: parsed
                    .host_port
                    .clone()
                    .unwrap_or_else(|| "ephemeral".into()),
                monospace: true,
                tone: None,
            },
            HoverField {
                label: "Container port".into(),
                value: parsed.container_port.clone(),
                monospace: true,
                tone: None,
            },
            HoverField {
                label: "Protocol".into(),
                value: parsed.proto.clone(),
                monospace: true,
                tone: None,
            },
        ];

        let live_bound = containers.iter().any(|c| {
            c.detail["ports"].as_array().into_iter().flatten().any(|p| {
                p["container_port"]
                    .as_u64()
                    .map(|n| n.to_string())
                    .as_deref()
                    == Some(parsed.container_port.as_str())
                    && parsed.host_port.as_deref().is_none_or(|hp| {
                        p["host_port"].as_u64().map(|n| n.to_string()).as_deref() == Some(hp)
                    })
            })
        });
        if !containers.is_empty() {
            fields.push(HoverField {
                label: "Live binding".into(),
                value: if live_bound {
                    "Bound on deployed container".into()
                } else {
                    "Not bound on deployed container".into()
                },
                monospace: false,
                tone: Some(if live_bound {
                    HoverSeverity::Ok
                } else {
                    HoverSeverity::Warn
                }),
            });
        }
        sections.push(HoverSection::Fields {
            title: None,
            items: fields,
        });

        // Host-port collision detection across Compose file and Store.
        if let Some(hp) = &parsed.host_port {
            let mut collisions = Vec::new();
            for other in &ctx.index.services {
                if other.name == svc_name {
                    continue;
                }
                for p in &other.ports {
                    let op = parse_port_display(p);
                    if op.host_port.as_deref() == Some(hp.as_str()) && op.proto == parsed.proto {
                        collisions.push(format!("service {} ({p})", other.name));
                    }
                }
            }
            for c in ctx.all_containers() {
                if c.labels
                    .get("com.docker.compose.project")
                    .map(String::as_str)
                    == ctx.index.project_name.as_deref()
                    && c.labels
                        .get("com.docker.compose.service")
                        .map(String::as_str)
                        == Some(svc_name)
                {
                    continue;
                }
                let running = c.detail["running"].as_bool().unwrap_or(false);
                if !running {
                    continue;
                }
                for lp in c.detail["ports"].as_array().into_iter().flatten() {
                    if lp["host_port"].as_u64().map(|n| n.to_string()).as_deref()
                        == Some(hp.as_str())
                        && lp["proto"]
                            .as_str()
                            .unwrap_or("tcp")
                            .eq_ignore_ascii_case(&parsed.proto)
                    {
                        collisions.push(format!("running container {}", c.name));
                    }
                }
            }
            if !collisions.is_empty() {
                sections.push(HoverSection::Notice {
                    severity: HoverSeverity::Warn,
                    text: format!(
                        "Host port {hp}/{} is also claimed by {}.",
                        parsed.proto,
                        collisions.join(", ")
                    ),
                });
            }
            actions.push(HoverAction::Copy {
                label: format!("Copy localhost:{hp}"),
                value: format!("http://localhost:{hp}"),
            });
        }
    } else if let Some(entry) = ctx.index.service(svc_name) {
        let mut items = Vec::new();
        for p in &entry.ports {
            items.push(HoverListItem {
                label: p.clone(),
                detail: Some("defined".into()),
                tone: None,
                jump_line: None,
            });
        }
        for c in &containers {
            for lp in format_live_ports(c) {
                if !entry.ports.iter().any(|p| p == &lp) {
                    items.push(HoverListItem {
                        label: lp,
                        detail: Some("live only".into()),
                        tone: Some(HoverSeverity::Warn),
                        jump_line: None,
                    });
                }
            }
        }
        if !items.is_empty() {
            sections.push(HoverSection::List {
                title: "Published ports".into(),
                items,
            });
        }
    }

    if let Some(doc) = spec::doc_for_path(&location.path) {
        sections.push(HoverSection::Description(doc.summary.to_owned()));
    }

    HoverInfo {
        range: location.range.clone(),
        title,
        badge: "Ports".into(),
        status: None,
        sections,
        actions,
        image_query: None,
        image_update: None,
    }
}

fn hover_service_networks(
    ctx: &Context<'_>,
    location: &YamlLocation,
    svc_name: &str,
    sub_net: Option<&str>,
) -> HoverInfo {
    let net_key = match (sub_net, &location.part) {
        (Some(n), _) => Some(n.to_owned()),
        (None, YamlPart::SequenceItem { value, .. }) => Some(value.clone()),
        _ => None,
    };

    if let Some(key) = net_key {
        return build_network_hover(ctx, location, &key, Some(svc_name));
    }

    let entry = ctx.index.service(svc_name);
    let nets: Vec<String> = match entry {
        Some(e) if !e.networks.is_empty() => e.networks.clone(),
        _ => vec!["default".into()],
    };
    let mut items = Vec::new();
    for key in nets {
        let docker_name = ctx.index.effective_network_name(&key);
        let live = ctx.find_network(&docker_name);
        let detail = live
            .as_ref()
            .and_then(|n| {
                let driver = n.detail["driver"].as_str()?;
                let sub = n.detail["subnet"].as_str();
                Some(match sub {
                    Some(s) => format!("{driver} · {s}"),
                    None => driver.to_owned(),
                })
            })
            .or(Some(docker_name));
        items.push(HoverListItem {
            label: key.clone(),
            detail,
            tone: live.as_ref().map(|_| HoverSeverity::Ok),
            jump_line: ctx.index.top_networks.get(&key).map(|t| t.line),
        });
    }
    let mut sections = vec![HoverSection::List {
        title: "Attached networks".into(),
        items,
    }];
    if let Some(doc) = spec::doc_for_path(&location.path) {
        sections.push(HoverSection::Description(doc.summary.to_owned()));
    }
    HoverInfo {
        range: location.range.clone(),
        title: format!("{svc_name}.networks"),
        badge: "Network".into(),
        status: None,
        sections,
        actions: Vec::new(),
        image_query: None,
        image_update: None,
    }
}

fn hover_top_networks_overview(ctx: &Context<'_>, location: &YamlLocation) -> HoverInfo {
    let mut sections = Vec::new();
    if !ctx.index.top_networks.is_empty() {
        let items = ctx
            .index
            .top_networks
            .iter()
            .map(|(key, top)| {
                let docker_name = ctx.index.effective_network_name(key);
                let live = ctx.find_network(&docker_name);
                let detail = live
                    .as_ref()
                    .and_then(|n| n.detail["subnet"].as_str().map(str::to_owned))
                    .or_else(|| top.subnet.clone())
                    .or_else(|| top.driver.clone());
                HoverListItem {
                    label: key.clone(),
                    detail,
                    tone: live.as_ref().map(|_| HoverSeverity::Ok),
                    jump_line: Some(top.line),
                }
            })
            .collect();
        sections.push(HoverSection::List {
            title: format!("Defined networks ({})", ctx.index.top_networks.len()),
            items,
        });
    }
    if let Some(doc) = spec::doc_for_path(&location.path) {
        sections.push(HoverSection::Description(doc.summary.to_owned()));
    }
    HoverInfo {
        range: location.range.clone(),
        title: "networks".into(),
        badge: "Network".into(),
        status: None,
        sections,
        actions: Vec::new(),
        image_query: None,
        image_update: None,
    }
}

fn hover_top_network(ctx: &Context<'_>, location: &YamlLocation, net_key: &str) -> HoverInfo {
    build_network_hover(ctx, location, net_key, None)
}

fn hover_top_network_prop(ctx: &Context<'_>, location: &YamlLocation, net_key: &str) -> HoverInfo {
    let mut info = build_network_hover(ctx, location, net_key, None);
    if let Some(doc) = spec::doc_for_path(&location.path) {
        info.title = doc.title.to_owned();
        info.sections
            .insert(0, HoverSection::Description(doc.summary.to_owned()));
    }
    info
}

fn build_network_hover(
    ctx: &Context<'_>,
    location: &YamlLocation,
    net_key: &str,
    from_service: Option<&str>,
) -> HoverInfo {
    let top = ctx.index.top_networks.get(net_key);
    let docker_name = ctx.index.effective_network_name(net_key);
    let live = ctx.find_network(&docker_name);
    let status = live
        .as_ref()
        .map(|_| ("Active".to_owned(), HoverSeverity::Ok));

    let mut sections = Vec::new();
    let mut fields = vec![HoverField {
        label: "Docker name".into(),
        value: docker_name.clone(),
        monospace: true,
        tone: None,
    }];
    let driver = live
        .as_ref()
        .and_then(|n| n.detail["driver"].as_str().map(str::to_owned))
        .or_else(|| top.and_then(|t| t.driver.clone()))
        .unwrap_or_else(|| "bridge".into());
    fields.push(HoverField {
        label: "Driver".into(),
        value: driver,
        monospace: true,
        tone: None,
    });

    if let Some(n) = &live {
        if let Some(scope) = n.detail["scope"].as_str() {
            fields.push(HoverField {
                label: "Scope".into(),
                value: scope.to_owned(),
                monospace: false,
                tone: None,
            });
        }
        if let Some(subnet) = n.detail["subnet"].as_str() {
            fields.push(HoverField {
                label: "Subnet".into(),
                value: subnet.to_owned(),
                monospace: true,
                tone: None,
            });
        }
        if let Some(gw) = n.detail["gateway"].as_str() {
            fields.push(HoverField {
                label: "Gateway".into(),
                value: gw.to_owned(),
                monospace: true,
                tone: None,
            });
        }
        let mut flags = Vec::new();
        if n.detail["internal"].as_bool() == Some(true) {
            flags.push("internal");
        }
        if n.detail["attachable"].as_bool() == Some(true) {
            flags.push("attachable");
        }
        if !flags.is_empty() {
            fields.push(HoverField {
                label: "Flags".into(),
                value: flags.join(", "),
                monospace: false,
                tone: None,
            });
        }
    } else if let Some(t) = top {
        if let Some(sub) = &t.subnet {
            fields.push(HoverField {
                label: "Subnet (file)".into(),
                value: sub.clone(),
                monospace: true,
                tone: None,
            });
        }
        let mut flags = Vec::new();
        if t.external {
            flags.push("external");
        }
        if t.internal {
            flags.push("internal");
        }
        if t.attachable {
            flags.push("attachable");
        }
        if !flags.is_empty() {
            fields.push(HoverField {
                label: "Flags".into(),
                value: flags.join(", "),
                monospace: false,
                tone: None,
            });
        }
    }

    sections.push(HoverSection::Fields {
        title: None,
        items: fields,
    });

    if from_service.is_some() && net_key != "default" && top.is_none() {
        sections.push(HoverSection::Notice {
            severity: HoverSeverity::Warn,
            text: format!(
                "Network '{net_key}' is not declared under top-level `networks:`. Compose Up will fail unless it is defined."
            ),
        });
    }

    // Connected containers from Docker Store.
    let connected: Vec<HoverListItem> = ctx
        .all_containers()
        .into_iter()
        .filter(|c| {
            c.detail["network"]
                .as_str()
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .any(|n| n == docker_name)
        })
        .map(|c| HoverListItem {
            label: c.name.clone(),
            detail: Some(health_label(&c.health)),
            tone: Some(severity_of(&c.health)),
            jump_line: c
                .labels
                .get("com.docker.compose.service")
                .and_then(|s| ctx.index.service(s))
                .map(|s| s.line),
        })
        .collect();
    if !connected.is_empty() {
        sections.push(HoverSection::List {
            title: format!("Connected containers ({})", connected.len()),
            items: connected,
        });
    }

    // Services referencing this network in Compose file.
    let file_services: Vec<HoverListItem> = ctx
        .index
        .services
        .iter()
        .filter(|s| {
            s.networks.iter().any(|n| n == net_key)
                || (net_key == "default" && s.networks.is_empty())
        })
        .map(|s| HoverListItem {
            label: s.name.clone(),
            detail: ctx.services.get(&s.name).map(|sn| health_label(&sn.health)),
            tone: ctx.services.get(&s.name).map(|sn| severity_of(&sn.health)),
            jump_line: Some(s.line),
        })
        .collect();
    if !file_services.is_empty() {
        sections.push(HoverSection::List {
            title: format!("Services in Compose ({})", file_services.len()),
            items: file_services,
        });
    }

    if let Some(doc) = spec::doc_for_path(&location.path) {
        sections.push(HoverSection::Description(doc.summary.to_owned()));
    }

    let mut actions = Vec::new();
    if let Some(n) = &live {
        actions.push(HoverAction::Inspect {
            label: "Inspect network".into(),
            target: n.id.clone(),
        });
        if let Some(subnet) = n.detail["subnet"].as_str() {
            actions.push(HoverAction::Copy {
                label: "Copy subnet".into(),
                value: subnet.to_owned(),
            });
        }
    }
    if from_service.is_some()
        && let Some(t) = top
    {
        actions.push(HoverAction::JumpLine {
            label: format!("Go to networks.{net_key}"),
            line: t.line,
        });
    }

    HoverInfo {
        range: location.range.clone(),
        title: net_key.to_owned(),
        badge: "Network".into(),
        status,
        sections,
        actions,
        image_query: None,
        image_update: None,
    }
}

fn hover_service_volumes(ctx: &Context<'_>, location: &YamlLocation, svc_name: &str) -> HoverInfo {
    if let YamlPart::SequenceItem { value, .. } = &location.part {
        let mount = parse_short_volume(value);
        match mount.kind {
            VolumeMountKind::Named => {
                let vol_key = mount.source.as_deref().unwrap_or("");
                return build_volume_hover(
                    ctx,
                    location,
                    vol_key,
                    Some((svc_name, mount.target.as_deref(), mount.mode.as_deref())),
                );
            }
            VolumeMountKind::Bind => {
                let src = mount.source.as_deref().unwrap_or("");
                let dst = mount.target.as_deref().unwrap_or("");
                let mode = mount.mode.as_deref().unwrap_or("rw");
                let mut fields = vec![
                    HoverField {
                        label: "Mount type".into(),
                        value: "Bind mount (host path)".into(),
                        monospace: false,
                        tone: None,
                    },
                    HoverField {
                        label: "Host path".into(),
                        value: src.to_owned(),
                        monospace: true,
                        tone: None,
                    },
                    HoverField {
                        label: "Container path".into(),
                        value: dst.to_owned(),
                        monospace: true,
                        tone: None,
                    },
                    HoverField {
                        label: "Access".into(),
                        value: if mode.contains("ro") {
                            "Read-only (ro)".into()
                        } else {
                            "Read-write (rw)".into()
                        },
                        monospace: false,
                        tone: None,
                    },
                ];
                let mut sections = vec![HoverSection::Fields {
                    title: None,
                    items: std::mem::take(&mut fields),
                }];
                if src == "/var/run/docker.sock" || src == "/" {
                    sections.push(HoverSection::Notice {
                        severity: HoverSeverity::Warn,
                        text: format!(
                            "Sensitive host path '{src}' mounted into {svc_name}. Ensure this container is trusted."
                        ),
                    });
                }
                return HoverInfo {
                    range: location.range.clone(),
                    title: value.clone(),
                    badge: "Bind Mount".into(),
                    status: None,
                    sections,
                    actions: vec![HoverAction::Copy {
                        label: "Copy host path".into(),
                        value: src.to_owned(),
                    }],
                    image_query: None,
                    image_update: None,
                };
            }
            VolumeMountKind::Anonymous | VolumeMountKind::Tmpfs => {
                let dst = mount.target.as_deref().unwrap_or(value);
                return HoverInfo {
                    range: location.range.clone(),
                    title: dst.to_owned(),
                    badge: "Volume".into(),
                    status: None,
                    sections: vec![HoverSection::Description(
                        "Anonymous container volume created at runtime without a named top-level volume.".into(),
                    )],
                    actions: Vec::new(),
                    image_query: None,
                    image_update: None,
                };
            }
        }
    }

    if spec::doc_for_path(&location.path).is_some() && location.path.len() > 3 {
        return spec_fallback_or_generic(ctx, location, "Volume");
    }

    let items: Vec<_> = ctx
        .index
        .service(svc_name)
        .map(|e| {
            e.volumes
                .iter()
                .map(|v| HoverListItem {
                    label: v.raw.clone(),
                    detail: Some(match v.kind {
                        VolumeMountKind::Named => "named".into(),
                        VolumeMountKind::Bind => "bind".into(),
                        VolumeMountKind::Tmpfs => "tmpfs".into(),
                        VolumeMountKind::Anonymous => "anonymous".into(),
                    }),
                    tone: None,
                    jump_line: v
                        .source
                        .as_ref()
                        .and_then(|s| ctx.index.top_volumes.get(s))
                        .map(|t| t.line),
                })
                .collect()
        })
        .unwrap_or_default();
    let mut sections = Vec::new();
    if !items.is_empty() {
        sections.push(HoverSection::List {
            title: "Volume mounts".into(),
            items,
        });
    }
    if let Some(doc) = spec::doc_for_path(&location.path) {
        sections.push(HoverSection::Description(doc.summary.to_owned()));
    }
    HoverInfo {
        range: location.range.clone(),
        title: format!("{svc_name}.volumes"),
        badge: "Volume".into(),
        status: None,
        sections,
        actions: Vec::new(),
        image_query: None,
        image_update: None,
    }
}

fn hover_top_volumes_overview(ctx: &Context<'_>, location: &YamlLocation) -> HoverInfo {
    let mut sections = Vec::new();
    if !ctx.index.top_volumes.is_empty() {
        let items = ctx
            .index
            .top_volumes
            .iter()
            .map(|(key, top)| {
                let docker_name = ctx.index.effective_volume_name(key);
                let live = ctx.find_volume(&docker_name);
                HoverListItem {
                    label: key.clone(),
                    detail: live
                        .as_ref()
                        .and_then(|v| v.detail["driver"].as_str().map(str::to_owned))
                        .or_else(|| top.driver.clone())
                        .or(Some(docker_name)),
                    tone: live.as_ref().map(|_| HoverSeverity::Ok),
                    jump_line: Some(top.line),
                }
            })
            .collect();
        sections.push(HoverSection::List {
            title: format!("Defined volumes ({})", ctx.index.top_volumes.len()),
            items,
        });
    }
    if let Some(doc) = spec::doc_for_path(&location.path) {
        sections.push(HoverSection::Description(doc.summary.to_owned()));
    }
    HoverInfo {
        range: location.range.clone(),
        title: "volumes".into(),
        badge: "Volume".into(),
        status: None,
        sections,
        actions: Vec::new(),
        image_query: None,
        image_update: None,
    }
}

fn hover_top_volume(ctx: &Context<'_>, location: &YamlLocation, vol_key: &str) -> HoverInfo {
    build_volume_hover(ctx, location, vol_key, None)
}

fn hover_top_volume_prop(ctx: &Context<'_>, location: &YamlLocation, vol_key: &str) -> HoverInfo {
    let mut info = build_volume_hover(ctx, location, vol_key, None);
    if let Some(doc) = spec::doc_for_path(&location.path) {
        info.title = doc.title.to_owned();
        info.sections
            .insert(0, HoverSection::Description(doc.summary.to_owned()));
    }
    info
}

fn build_volume_hover(
    ctx: &Context<'_>,
    location: &YamlLocation,
    vol_key: &str,
    mount_context: Option<(&str, Option<&str>, Option<&str>)>,
) -> HoverInfo {
    let top = ctx.index.top_volumes.get(vol_key);
    let docker_name = ctx.index.effective_volume_name(vol_key);
    let live = ctx.find_volume(&docker_name);
    let status = live
        .as_ref()
        .map(|_| ("Exists".to_owned(), HoverSeverity::Ok));

    let mut sections = Vec::new();
    let mut fields = vec![HoverField {
        label: "Docker volume".into(),
        value: docker_name,
        monospace: true,
        tone: None,
    }];
    if let Some((_, Some(target), mode)) = mount_context {
        fields.push(HoverField {
            label: "Container path".into(),
            value: target.to_owned(),
            monospace: true,
            tone: None,
        });
        if let Some(m) = mode {
            fields.push(HoverField {
                label: "Mode".into(),
                value: m.to_owned(),
                monospace: true,
                tone: None,
            });
        }
    }
    let driver = live
        .as_ref()
        .and_then(|v| v.detail["driver"].as_str().map(str::to_owned))
        .or_else(|| top.and_then(|t| t.driver.clone()))
        .unwrap_or_else(|| "local".into());
    fields.push(HoverField {
        label: "Driver".into(),
        value: driver,
        monospace: true,
        tone: None,
    });
    if let Some(v) = &live {
        if let Some(mp) = v.detail["mountpoint"].as_str().filter(|s| !s.is_empty()) {
            fields.push(HoverField {
                label: "Mount point".into(),
                value: mp.to_owned(),
                monospace: true,
                tone: None,
            });
        }
        if let Some(scope) = v.detail["scope"].as_str().filter(|s| !s.is_empty()) {
            fields.push(HoverField {
                label: "Scope".into(),
                value: scope.to_owned(),
                monospace: false,
                tone: None,
            });
        }
    }
    sections.push(HoverSection::Fields {
        title: None,
        items: fields,
    });

    if mount_context.is_some() && top.is_none() {
        sections.push(HoverSection::Notice {
            severity: HoverSeverity::Warn,
            text: format!(
                "Named volume '{vol_key}' is not declared under top-level `volumes:`. Compose Up requires top-level volume declaration."
            ),
        });
    }

    let mounted_by: Vec<HoverListItem> = ctx
        .index
        .services
        .iter()
        .filter_map(|s| {
            let m = s.volumes.iter().find(|v| {
                v.kind == VolumeMountKind::Named && v.source.as_deref() == Some(vol_key)
            })?;
            Some(HoverListItem {
                label: s.name.clone(),
                detail: m.target.clone(),
                tone: ctx.services.get(&s.name).map(|sn| severity_of(&sn.health)),
                jump_line: Some(s.line),
            })
        })
        .collect();
    if !mounted_by.is_empty() {
        sections.push(HoverSection::List {
            title: format!("Mounted by ({})", mounted_by.len()),
            items: mounted_by,
        });
    }

    let mut actions = Vec::new();
    if let Some(v) = &live {
        actions.push(HoverAction::Inspect {
            label: "Inspect volume".into(),
            target: v.id.clone(),
        });
        if let Some(mp) = v.detail["mountpoint"].as_str().filter(|s| !s.is_empty()) {
            actions.push(HoverAction::Copy {
                label: "Copy mountpoint".into(),
                value: mp.to_owned(),
            });
        }
    }
    if mount_context.is_some()
        && let Some(t) = top
    {
        actions.push(HoverAction::JumpLine {
            label: format!("Go to volumes.{vol_key}"),
            line: t.line,
        });
    }

    HoverInfo {
        range: location.range.clone(),
        title: vol_key.to_owned(),
        badge: "Volume".into(),
        status,
        sections,
        actions,
        image_query: None,
        image_update: None,
    }
}

fn hover_top_assets_overview(
    ctx: &Context<'_>,
    location: &YamlLocation,
    kind: &str,
    badge: &str,
) -> HoverInfo {
    let map = if kind == "configs" {
        &ctx.index.top_configs
    } else {
        &ctx.index.top_secrets
    };
    let mut sections = Vec::new();
    if !map.is_empty() {
        let items = map
            .iter()
            .map(|(k, a)| HoverListItem {
                label: k.clone(),
                detail: a
                    .file
                    .clone()
                    .or_else(|| a.environment.clone())
                    .or_else(|| a.external.then(|| "external".into())),
                tone: None,
                jump_line: Some(a.line),
            })
            .collect();
        sections.push(HoverSection::List {
            title: format!("Defined {kind} ({})", map.len()),
            items,
        });
    }
    if let Some(doc) = spec::doc_for_path(&location.path) {
        sections.push(HoverSection::Description(doc.summary.to_owned()));
    }
    HoverInfo {
        range: location.range.clone(),
        title: kind.to_owned(),
        badge: badge.to_owned(),
        status: None,
        sections,
        actions: Vec::new(),
        image_query: None,
        image_update: None,
    }
}

fn hover_top_asset(
    ctx: &Context<'_>,
    location: &YamlLocation,
    kind: &str,
    name: &str,
) -> HoverInfo {
    let (map, badge) = if kind == "configs" {
        (&ctx.index.top_configs, "Config")
    } else {
        (&ctx.index.top_secrets, "Secret")
    };
    let asset = map.get(name);
    let mut sections = Vec::new();
    let mut fields = Vec::new();
    if let Some(a) = asset {
        if let Some(file) = &a.file {
            fields.push(HoverField {
                label: "Source file".into(),
                value: file.clone(),
                monospace: true,
                tone: None,
            });
        }
        if let Some(env) = &a.environment {
            fields.push(HoverField {
                label: "Host env".into(),
                value: env.clone(),
                monospace: true,
                tone: None,
            });
        }
        if a.external {
            fields.push(HoverField {
                label: "External".into(),
                value: "true".into(),
                monospace: true,
                tone: None,
            });
        }
        if let Some(explicit) = &a.name {
            fields.push(HoverField {
                label: "Name".into(),
                value: explicit.clone(),
                monospace: true,
                tone: None,
            });
        }
    }
    if !fields.is_empty() {
        sections.push(HoverSection::Fields {
            title: None,
            items: fields,
        });
    }
    let users: Vec<HoverListItem> = ctx
        .index
        .services
        .iter()
        .filter(|s| {
            let list = if kind == "configs" {
                &s.configs
            } else {
                &s.secrets
            };
            list.iter().any(|item| item == name)
        })
        .map(|s| HoverListItem {
            label: s.name.clone(),
            detail: ctx.services.get(&s.name).map(|sn| health_label(&sn.health)),
            tone: ctx.services.get(&s.name).map(|sn| severity_of(&sn.health)),
            jump_line: Some(s.line),
        })
        .collect();
    if !users.is_empty() {
        sections.push(HoverSection::List {
            title: "Used by services".into(),
            items: users,
        });
    }
    if let Some(doc) = spec::doc_for_path(&location.path) {
        sections.push(HoverSection::Description(doc.summary.to_owned()));
    }
    HoverInfo {
        range: location.range.clone(),
        title: format!("{kind}.{name}"),
        badge: badge.to_owned(),
        status: None,
        sections,
        actions: Vec::new(),
        image_query: None,
        image_update: None,
    }
}

fn hover_service_asset(
    ctx: &Context<'_>,
    location: &YamlLocation,
    _svc_name: &str,
    kind: &str,
) -> HoverInfo {
    let name = match &location.part {
        YamlPart::SequenceItem { value, .. } => Some(value.clone()),
        YamlPart::Value { value, .. }
            if location.path.last().map(String::as_str) == Some("source") =>
        {
            Some(value.clone())
        }
        _ => None,
    };
    if let Some(asset_name) = name {
        let mut info = hover_top_asset(ctx, location, kind, &asset_name);
        let map = if kind == "configs" {
            &ctx.index.top_configs
        } else {
            &ctx.index.top_secrets
        };
        if let Some(a) = map.get(&asset_name) {
            info.actions.push(HoverAction::JumpLine {
                label: format!("Go to {kind}.{asset_name}"),
                line: a.line,
            });
        } else {
            info.sections.insert(
                0,
                HoverSection::Notice {
                    severity: HoverSeverity::Warn,
                    text: format!("'{asset_name}' is not declared under top-level `{kind}:`."),
                },
            );
        }
        return info;
    }
    spec_fallback_or_generic(ctx, location, "Compose")
}

fn hover_depends_on(
    ctx: &Context<'_>,
    location: &YamlLocation,
    svc_name: &str,
    dep_key: Option<&str>,
) -> HoverInfo {
    let target_name = match (dep_key, &location.part) {
        (Some(d), _) => Some(d.to_owned()),
        (None, YamlPart::SequenceItem { value, .. }) => Some(value.clone()),
        _ => None,
    };

    if let Some(dep) = target_name {
        let entry = ctx.index.service(&dep);
        let snap = ctx.services.get(&dep);
        let cond = ctx
            .index
            .service(svc_name)
            .and_then(|s| s.depends_on.iter().find(|(n, _)| n == &dep))
            .and_then(|(_, c)| c.clone())
            .unwrap_or_else(|| "service_started".into());

        let mut sections = Vec::new();
        let mut fields = vec![
            HoverField {
                label: "Dependency".into(),
                value: dep.clone(),
                monospace: true,
                tone: None,
            },
            HoverField {
                label: "Condition".into(),
                value: cond.clone(),
                monospace: true,
                tone: None,
            },
        ];
        if let Some(sn) = snap {
            fields.push(HoverField {
                label: "Live state".into(),
                value: health_label(&sn.health),
                monospace: false,
                tone: Some(severity_of(&sn.health)),
            });
        }
        sections.push(HoverSection::Fields {
            title: None,
            items: fields,
        });

        if entry.is_none() {
            sections.push(HoverSection::Notice {
                severity: HoverSeverity::Error,
                text: format!("Service '{dep}' is not defined in this Compose file."),
            });
        } else if cond == "service_healthy" && entry.is_some_and(|e| !e.has_healthcheck) {
            sections.push(HoverSection::Notice {
                severity: HoverSeverity::Warn,
                text: format!(
                    "Condition is `service_healthy`, but '{dep}' has no `healthcheck:` in this file (unless the image defines HEALTHCHECK)."
                ),
            });
        }

        if let YamlPart::Value { value, .. } = &location.part
            && let Some(explain) = spec::explain_value(&location.path, value)
        {
            sections.push(HoverSection::Description(explain.to_owned()));
        } else if let Some(doc) = spec::doc_for_path(&location.path) {
            sections.push(HoverSection::Description(doc.summary.to_owned()));
        }

        let mut actions = Vec::new();
        if let Some(e) = entry {
            actions.push(HoverAction::JumpLine {
                label: format!("Go to services.{dep}"),
                line: e.line,
            });
        }
        if let Some(sn) = snap {
            actions.push(HoverAction::Inspect {
                label: format!("Inspect {dep}"),
                target: sn.id.clone(),
            });
        }
        return HoverInfo {
            range: location.range.clone(),
            title: format!("depends_on.{dep}"),
            badge: "Dependency".into(),
            status: snap.map(|s| (health_label(&s.health), severity_of(&s.health))),
            sections,
            actions,
            image_query: None,
            image_update: None,
        };
    }

    let items: Vec<_> = ctx
        .index
        .service(svc_name)
        .map(|e| {
            e.depends_on
                .iter()
                .map(|(dep, cond)| HoverListItem {
                    label: dep.clone(),
                    detail: cond.clone().or(Some("service_started".into())),
                    tone: ctx.services.get(dep).map(|s| severity_of(&s.health)),
                    jump_line: ctx.index.service(dep).map(|s| s.line),
                })
                .collect()
        })
        .unwrap_or_default();
    let mut sections = Vec::new();
    if !items.is_empty() {
        sections.push(HoverSection::List {
            title: "Startup dependencies".into(),
            items,
        });
    }
    if let Some(doc) = spec::doc_for_path(&location.path) {
        sections.push(HoverSection::Description(doc.summary.to_owned()));
    }
    HoverInfo {
        range: location.range.clone(),
        title: format!("{svc_name}.depends_on"),
        badge: "Lifecycle".into(),
        status: None,
        sections,
        actions: Vec::new(),
        image_query: None,
        image_update: None,
    }
}

fn hover_environment(
    ctx: &Context<'_>,
    location: &YamlLocation,
    svc_name: &str,
    map_key: Option<&str>,
) -> HoverInfo {
    let pair: Option<(String, String)> = match (map_key, &location.part) {
        (Some(k), YamlPart::Value { value, .. }) => Some((k.to_owned(), value.clone())),
        (Some(k), YamlPart::Key) => {
            let val = ctx
                .doc
                .mappings
                .iter()
                .find(|m| {
                    m.path.len() == 4
                        && m.path[0] == "services"
                        && m.path[1] == svc_name
                        && m.path[2] == "environment"
                        && m.path[3] == k
                })
                .and_then(|m| m.value.clone())
                .and_then(|r| ctx.doc.source.get(r))
                .map(unquote)
                .unwrap_or_default()
                .to_owned();
            Some((k.to_owned(), val))
        }
        (None, YamlPart::SequenceItem { value, .. }) => match value.split_once('=') {
            Some((k, v)) => Some((k.trim().to_owned(), v.trim().to_owned())),
            None => Some((value.clone(), "<inherited from host>".into())),
        },
        _ => None,
    };

    if let Some((var_name, raw_val)) = pair {
        let is_interp = raw_val.contains("${");
        let sensitive =
            dockyard_editor::is_sensitive_env_name(&var_name) && !is_interp && !raw_val.is_empty();
        let display_val = if sensitive {
            "•••••••• (masked)".to_owned()
        } else if raw_val.is_empty() {
            "<empty>".to_owned()
        } else {
            raw_val.clone()
        };

        let mut fields = vec![
            HoverField {
                label: "Variable".into(),
                value: var_name.clone(),
                monospace: true,
                tone: None,
            },
            HoverField {
                label: "Value".into(),
                value: display_val,
                monospace: true,
                tone: None,
            },
        ];
        if is_interp {
            fields.push(HoverField {
                label: "Interpolation".into(),
                value: "Resolved from host env / .env at `compose up` time".into(),
                monospace: false,
                tone: Some(HoverSeverity::Info),
            });
        }
        let mut sections = vec![HoverSection::Fields {
            title: None,
            items: fields,
        }];
        let mut actions = Vec::new();

        // Detect references to other Compose services inside URLs (e.g. postgres://shop@postgres:5432/shop).
        if let Some(target_svc) = detect_service_hostname_in_value(&raw_val, &ctx.index)
            && target_svc != svc_name
        {
            let entry = ctx.index.service(&target_svc);
            let snap = ctx.services.get(&target_svc);
            sections.push(HoverSection::List {
                title: "Referenced service".into(),
                items: vec![HoverListItem {
                    label: target_svc.clone(),
                    detail: snap.map(|s| health_label(&s.health)),
                    tone: snap.map(|s| severity_of(&s.health)),
                    jump_line: entry.map(|e| e.line),
                }],
            });
            if let Some(e) = entry {
                actions.push(HoverAction::JumpLine {
                    label: format!("Go to services.{target_svc}"),
                    line: e.line,
                });
            }
            if let Some(sn) = snap {
                actions.push(HoverAction::Inspect {
                    label: format!("Inspect {target_svc}"),
                    target: sn.id.clone(),
                });
            }
        }

        if is_interp {
            sections.push(HoverSection::Description(
                "Compose supports ${VAR}, ${VAR:-default}, ${VAR-default}, and ${VAR:?error} host variable substitution.".into(),
            ));
        }

        return HoverInfo {
            range: location.range.clone(),
            title: var_name,
            badge: "Env".into(),
            status: None,
            sections,
            actions,
            image_query: None,
            image_update: None,
        };
    }

    spec_fallback_or_generic(ctx, location, "Env")
}

fn hover_env_file(ctx: &Context<'_>, location: &YamlLocation, _svc_name: &str) -> HoverInfo {
    let mut info = spec_fallback_or_generic(ctx, location, "Env");
    if let YamlPart::SequenceItem { value, .. } | YamlPart::Value { value, .. } = &location.part {
        info.title = value.clone();
        let mut fields = vec![HoverField {
            label: "Env file".into(),
            value: value.clone(),
            monospace: true,
            tone: None,
        }];
        if let Some((full_path, entries)) = ctx.doc.env.file_entries(value) {
            fields.push(HoverField {
                label: "Status".into(),
                value: format!(
                    "Loaded · {} variable{}",
                    entries.len(),
                    if entries.len() == 1 { "" } else { "s" }
                ),
                monospace: false,
                tone: Some(HoverSeverity::Ok),
            });
            info.sections.insert(
                0,
                HoverSection::Fields {
                    title: None,
                    items: fields,
                },
            );
            if !entries.is_empty() {
                let items = entries
                    .iter()
                    .take(10)
                    .map(|e| {
                        let detail = if dockyard_editor::is_sensitive_env_name(&e.key)
                            && !e.value.is_empty()
                        {
                            "••••".to_owned()
                        } else if e.value.is_empty() {
                            "<empty>".to_owned()
                        } else {
                            e.value.clone()
                        };
                        HoverListItem {
                            label: e.key.clone(),
                            detail: Some(detail),
                            tone: None,
                            jump_line: None,
                        }
                    })
                    .collect();
                info.sections.insert(
                    1,
                    HoverSection::List {
                        title: "Variables".into(),
                        items,
                    },
                );
            }
            info.actions.push(HoverAction::OpenFile {
                label: format!("Open {value}"),
                path: full_path.to_owned(),
                line: 0,
            });
        } else {
            info.sections.insert(
                0,
                HoverSection::Fields {
                    title: None,
                    items: fields,
                },
            );
        }
    }
    info
}

fn enrich_with_env_interpolation(ctx: &Context<'_>, location: &YamlLocation, info: &mut HoverInfo) {
    let scalar = match &location.part {
        YamlPart::Value { value, .. } | YamlPart::SequenceItem { value, .. } => Some(value.clone()),
        YamlPart::Key => {
            let path: Vec<&str> = location.path.iter().map(String::as_str).collect();
            if let ["services", svc, "environment", key] = path.as_slice() {
                ctx.doc
                    .mappings
                    .iter()
                    .find(|m| {
                        m.path.len() == 4
                            && m.path[0] == "services"
                            && m.path[1] == *svc
                            && m.path[2] == "environment"
                            && m.path[3] == *key
                    })
                    .and_then(|m| m.value.clone())
                    .and_then(|r| ctx.doc.source.get(r))
                    .map(unquote)
                    .map(str::to_owned)
            } else {
                None
            }
        }
    };
    let Some(scalar) = scalar else {
        return;
    };
    let interp = dockyard_editor::interpolate(&scalar, ctx.doc.env);
    if interp.refs.is_empty() {
        return;
    }

    let has_resolved_field = info.sections.iter().any(|s| {
        matches!(
            s,
            HoverSection::Fields { items, .. } if items.iter().any(|f| f.label == "Resolved")
        )
    });
    if !has_resolved_field {
        let resolved_field = HoverField {
            label: "Resolved".into(),
            value: interp.display.clone(),
            monospace: true,
            tone: interp.has_unresolved.then_some(HoverSeverity::Warn),
        };
        if let Some(HoverSection::Fields { items, .. }) = info
            .sections
            .iter_mut()
            .find(|s| matches!(s, HoverSection::Fields { .. }))
        {
            items.push(resolved_field);
        } else {
            info.sections.insert(
                0,
                HoverSection::Fields {
                    title: None,
                    items: vec![resolved_field],
                },
            );
        }
    }

    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::new();
    let mut first_source: Option<(String, String, usize)> = None;
    for var in &interp.refs {
        if !seen.insert(var.name.clone()) {
            continue;
        }
        let val_display = if var.masked {
            "•••• (masked)".to_owned()
        } else if let Some(val) = &var.resolved {
            if val.is_empty() {
                "<empty>".to_owned()
            } else {
                val.clone()
            }
        } else {
            "unset".to_owned()
        };
        let detail = match (&var.source, var.used_default) {
            (Some((file, line)), true) => {
                let base = file.rsplit('/').next().unwrap_or(file.as_str());
                format!("{val_display} ({base}:{}, default)", line + 1)
            }
            (Some((file, line)), false) => {
                let base = file.rsplit('/').next().unwrap_or(file.as_str());
                if first_source.is_none() {
                    first_source = Some((var.name.clone(), file.clone(), *line));
                }
                format!("{val_display} ({base}:{})", line + 1)
            }
            (None, true) => format!("{val_display} (default)"),
            (None, false) => "unset".to_owned(),
        };
        if let (Some((file, line)), true) = (&var.source, first_source.is_none()) {
            first_source = Some((var.name.clone(), file.clone(), *line));
        }
        items.push(HoverListItem {
            label: var.name.clone(),
            detail: Some(detail),
            tone: var.resolved.is_none().then_some(HoverSeverity::Warn),
            jump_line: None,
        });
    }
    if !items.is_empty() {
        let insert_at = info
            .sections
            .iter()
            .position(|s| matches!(s, HoverSection::Fields { .. }))
            .map_or(0, |i| i + 1);
        info.sections.insert(
            insert_at,
            HoverSection::List {
                title: "Variables".into(),
                items,
            },
        );
    }
    if let Some((var_name, path, line)) = first_source
        && !info
            .actions
            .iter()
            .any(|a| matches!(a, HoverAction::OpenFile { .. }))
    {
        let base = path.rsplit('/').next().unwrap_or(path.as_str());
        info.actions.push(HoverAction::OpenFile {
            label: format!("Edit {var_name} in {base}"),
            path,
            line,
        });
    }
}

fn hover_memory(ctx: &Context<'_>, location: &YamlLocation, svc_name: &str) -> HoverInfo {
    let containers = ctx.containers_of(svc_name);
    let entry = ctx.index.service(svc_name);
    let raw_val = match &location.part {
        YamlPart::Value { value, .. } => Some(value.clone()),
        _ => entry
            .and_then(|e| e.mem_limit.clone())
            .and_then(|r| ctx.doc.source.get(r))
            .map(unquote)
            .map(str::to_owned),
    };

    let mut sections = Vec::new();
    let mut fields = Vec::new();
    if let Some(val) = &raw_val {
        let parsed = memory_limit_bytes(val);
        fields.push(HoverField {
            label: "Configured".into(),
            value: match parsed {
                Some(b) => format!("{val} ({})", human_bytes(b)),
                None => val.clone(),
            },
            monospace: true,
            tone: None,
        });
    }
    if let Some(first) = containers.first() {
        if let Some(live_lim) = first.detail["mem_limit_bytes"].as_u64().filter(|l| *l > 0) {
            fields.push(HoverField {
                label: "Deployed limit".into(),
                value: human_bytes(live_lim),
                monospace: true,
                tone: None,
            });
        }
        if let Some(stats) = ctx.doc.store.latest_stats(&first.id) {
            fields.push(HoverField {
                label: "Current usage".into(),
                value: human_bytes(stats.mem_bytes),
                monospace: true,
                tone: None,
            });
        }
        if let Some(peak) = ctx.doc.store.stats_peak_mem(&first.id) {
            let over = raw_val
                .as_deref()
                .and_then(memory_limit_bytes)
                .is_some_and(|lim| peak > lim);
            fields.push(HoverField {
                label: "Observed peak".into(),
                value: human_bytes(peak),
                monospace: true,
                tone: over.then_some(HoverSeverity::Warn),
            });
        }
    }
    if !fields.is_empty() {
        sections.push(HoverSection::Fields {
            title: None,
            items: fields,
        });
    }
    if let Some(doc) = spec::doc_for_path(&location.path) {
        sections.push(HoverSection::Description(doc.summary.to_owned()));
    }
    HoverInfo {
        range: location.range.clone(),
        title: location
            .path
            .last()
            .cloned()
            .unwrap_or_else(|| "mem_limit".into()),
        badge: "Resources".into(),
        status: None,
        sections,
        actions: Vec::new(),
        image_query: None,
        image_update: None,
    }
}

fn hover_restart(ctx: &Context<'_>, location: &YamlLocation, svc_name: &str) -> HoverInfo {
    let entry = ctx.index.service(svc_name);
    let val = match &location.part {
        YamlPart::Value { value, .. } => value.clone(),
        _ => entry
            .and_then(|e| e.restart.clone())
            .and_then(|r| ctx.doc.source.get(r))
            .map(unquote)
            .unwrap_or("no")
            .to_owned(),
    };
    let containers = ctx.containers_of(svc_name);
    let mut fields = vec![HoverField {
        label: "File policy".into(),
        value: val.clone(),
        monospace: true,
        tone: None,
    }];
    if let Some(first) = containers.first() {
        let live = first.detail["restart"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("no");
        let mismatch = live != val.split(':').next().unwrap_or(&val);
        fields.push(HoverField {
            label: "Deployed".into(),
            value: live.to_owned(),
            monospace: true,
            tone: mismatch.then_some(HoverSeverity::Warn),
        });
        if let Some(count) = first.detail["restart_count"].as_u64() {
            fields.push(HoverField {
                label: "Restart count".into(),
                value: count.to_string(),
                monospace: false,
                tone: (count > 0).then_some(HoverSeverity::Warn),
            });
        }
    }
    let mut sections = vec![HoverSection::Fields {
        title: None,
        items: fields,
    }];
    let base = val.split(':').next().unwrap_or(&val);
    if let Some(explain) = spec::explain_value(&location.path, base) {
        sections.push(HoverSection::Description(explain.to_owned()));
    } else if let Some(doc) = spec::doc_for_path(&location.path) {
        sections.push(HoverSection::Description(doc.summary.to_owned()));
    }
    HoverInfo {
        range: location.range.clone(),
        title: format!("restart: {val}"),
        badge: "Lifecycle".into(),
        status: None,
        sections,
        actions: Vec::new(),
        image_query: None,
        image_update: None,
    }
}

fn hover_healthcheck(ctx: &Context<'_>, location: &YamlLocation, svc_name: &str) -> HoverInfo {
    let containers = ctx.containers_of(svc_name);
    let mut sections = Vec::new();
    let mut fields = Vec::new();
    let mut status = None;

    if let Some(first) = containers.first() {
        if let Some(hs) = first.detail["health_status"].as_str() {
            let sev = match hs {
                "healthy" => HoverSeverity::Ok,
                "unhealthy" => HoverSeverity::Error,
                _ => HoverSeverity::Warn,
            };
            status = Some((hs.to_owned(), sev));
            fields.push(HoverField {
                label: "Live status".into(),
                value: hs.to_owned(),
                monospace: true,
                tone: Some(sev),
            });
        }
        if let Some(streak) = first.detail["health_failing_streak"]
            .as_u64()
            .filter(|n| *n > 0)
        {
            fields.push(HoverField {
                label: "Failing streak".into(),
                value: streak.to_string(),
                monospace: false,
                tone: Some(HoverSeverity::Error),
            });
        }
        if let Some(out) = first.detail["health_last_output"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            fields.push(HoverField {
                label: "Last probe output".into(),
                value: out.to_owned(),
                monospace: true,
                tone: None,
            });
        }
    }
    if !fields.is_empty() {
        sections.push(HoverSection::Fields {
            title: None,
            items: fields,
        });
    }
    if let Some(doc) = spec::doc_for_path(&location.path) {
        if let Some(def) = doc.default {
            sections.push(HoverSection::Fields {
                title: Some("Spec defaults".into()),
                items: vec![HoverField {
                    label: "Default".into(),
                    value: def.to_owned(),
                    monospace: true,
                    tone: None,
                }],
            });
        }
        sections.push(HoverSection::Description(doc.summary.to_owned()));
        if let Some(details) = doc.details {
            sections.push(HoverSection::Description(details.to_owned()));
        }
    }
    HoverInfo {
        range: location.range.clone(),
        title: location.path.join("."),
        badge: "Health".into(),
        status,
        sections,
        actions: Vec::new(),
        image_query: None,
        image_update: None,
    }
}

fn hover_labels(ctx: &Context<'_>, location: &YamlLocation, svc_name: &str) -> HoverInfo {
    let mut info = spec_fallback_or_generic(ctx, location, "Label");
    if let Some(label_key) = location.path.get(3) {
        info.title = label_key.clone();
        info.badge = "Label".into();
        let note = if label_key.starts_with("traefik.") {
            Some("Traefik reverse-proxy routing/TLS configuration label.")
        } else if label_key.starts_with("com.docker.compose.") {
            Some("Internal label managed by Docker Compose.")
        } else if label_key.starts_with("org.opencontainers.image.") {
            Some("Standard OCI image metadata annotation.")
        } else {
            None
        };
        if let Some(text) = note {
            info.sections
                .insert(0, HoverSection::Description(text.into()));
        }
    }
    let _ = svc_name;
    info
}

fn hover_deploy(ctx: &Context<'_>, location: &YamlLocation, svc_name: &str) -> HoverInfo {
    let mut info = spec_fallback_or_generic(ctx, location, "Deploy");
    if location.path.get(3).map(String::as_str) == Some("replicas") {
        let running = ctx.containers_of(svc_name).len();
        info.sections.insert(
            0,
            HoverSection::Fields {
                title: None,
                items: vec![HoverField {
                    label: "Deployed containers".into(),
                    value: running.to_string(),
                    monospace: false,
                    tone: None,
                }],
            },
        );
    }
    info
}

fn spec_fallback_or_generic(
    ctx: &Context<'_>,
    location: &YamlLocation,
    default_badge: &str,
) -> HoverInfo {
    hover_spec_fallback(ctx, location).unwrap_or_else(|| HoverInfo {
        range: location.range.clone(),
        title: location.path.join("."),
        badge: default_badge.to_owned(),
        status: None,
        sections: Vec::new(),
        actions: Vec::new(),
        image_query: None,
        image_update: None,
    })
}

fn hover_spec_fallback(_ctx: &Context<'_>, location: &YamlLocation) -> Option<HoverInfo> {
    let doc = spec::doc_for_path(&location.path);
    let explain = match &location.part {
        YamlPart::Value { value, .. } | YamlPart::SequenceItem { value, .. } => {
            spec::explain_value(&location.path, value)
        }
        YamlPart::Key => None,
    };

    if doc.is_none() && explain.is_none() {
        return None;
    }

    let title = match &location.part {
        YamlPart::Value { value, .. } | YamlPart::SequenceItem { value, .. }
            if explain.is_some() =>
        {
            value.clone()
        }
        _ => doc
            .map(|d| d.title.to_owned())
            .unwrap_or_else(|| location.path.join(".")),
    };
    let badge = doc.map_or("Spec", |d| d.badge).to_owned();

    let mut sections = Vec::new();
    if let Some(d) = doc {
        let mut meta = vec![HoverField {
            label: "Type".into(),
            value: d.value_type.to_owned(),
            monospace: true,
            tone: None,
        }];
        if let Some(def) = d.default {
            meta.push(HoverField {
                label: "Default".into(),
                value: def.to_owned(),
                monospace: true,
                tone: None,
            });
        }
        sections.push(HoverSection::Fields {
            title: None,
            items: meta,
        });
    }
    if let Some(text) = explain {
        sections.push(HoverSection::Description(text.to_owned()));
    }
    if let Some(d) = doc {
        sections.push(HoverSection::Description(d.summary.to_owned()));
        if let Some(details) = d.details {
            sections.push(HoverSection::Description(details.to_owned()));
        }
    }

    Some(HoverInfo {
        range: location.range.clone(),
        title,
        badge,
        status: None,
        sections,
        actions: Vec::new(),
        image_query: None,
        image_update: None,
    })
}

fn container_findings_for(store: &Store, container: &ResourceSnapshot) -> Vec<Finding> {
    let stats = store.stats(&container.id);
    let lifecycle = store.lifecycle(&container.id);
    let mut history = RestartHistory::default();
    if let Some(count) = container.detail["restart_count"].as_u64() {
        history.observe(&container.id, count, jiff::Timestamp::now());
    }
    container_findings(
        container,
        &stats,
        &lifecycle,
        &history,
        jiff::Timestamp::now(),
    )
}

fn detect_service_hostname_in_value(value: &str, index: &ComposeIndex) -> Option<String> {
    for svc in &index.services {
        let needle_at = format!("@{}:", svc.name);
        let needle_slash_colon = format!("://{}:", svc.name);
        let needle_slash = format!("://{}/", svc.name);
        let needle_at_slash = format!("@{}/", svc.name);
        if value == svc.name
            || value.contains(&needle_at)
            || value.contains(&needle_slash_colon)
            || value.contains(&needle_slash)
            || value.contains(&needle_at_slash)
        {
            return Some(svc.name.clone());
        }
    }
    None
}

struct ParsedPortDisplay {
    host_ip: Option<String>,
    host_port: Option<String>,
    container_port: String,
    proto: String,
}

fn parse_port_display(raw: &str) -> ParsedPortDisplay {
    let trimmed = unquote(raw);
    let (spec, proto) = match trimmed.rsplit_once('/') {
        Some((s, p)) => (s, p.to_ascii_lowercase()),
        None => (trimmed, "tcp".to_owned()),
    };
    let (host_ip, rest) = if let Some(stripped) = spec.strip_prefix('[') {
        match stripped.split_once("]:") {
            Some((ip, r)) => (Some(format!("[{ip}]")), r),
            None => (None, spec),
        }
    } else {
        (None, spec)
    };
    let parts: Vec<&str> = rest.split(':').collect();
    match parts.as_slice() {
        [container] => ParsedPortDisplay {
            host_ip,
            host_port: None,
            container_port: (*container).to_owned(),
            proto,
        },
        [host, container] => ParsedPortDisplay {
            host_ip,
            host_port: (!host.is_empty()).then(|| (*host).to_owned()),
            container_port: (*container).to_owned(),
            proto,
        },
        [ip, host, container] => ParsedPortDisplay {
            host_ip: Some((*ip).to_owned()),
            host_port: (!host.is_empty()).then(|| (*host).to_owned()),
            container_port: (*container).to_owned(),
            proto,
        },
        _ => ParsedPortDisplay {
            host_ip,
            host_port: None,
            container_port: trimmed.to_owned(),
            proto,
        },
    }
}

fn format_live_ports(container: &ResourceSnapshot) -> Vec<String> {
    let mut out = Vec::new();
    for p in container.detail["ports"].as_array().into_iter().flatten() {
        if let (Some(hp), Some(cp)) = (p["host_port"].as_u64(), p["container_port"].as_u64()) {
            let proto = p["proto"].as_str().unwrap_or("tcp");
            let entry = if proto.eq_ignore_ascii_case("tcp") {
                format!("{hp}:{cp}")
            } else {
                format!("{hp}:{cp}/{proto}")
            };
            if !out.contains(&entry) {
                out.push(entry);
            }
        }
    }
    out
}

fn surrounding_quote(raw: &str) -> Option<char> {
    let v = raw.trim();
    if v.len() >= 2 {
        let first = v.chars().next()?;
        let last = v.chars().last()?;
        if (first == '\'' || first == '"') && first == last {
            return Some(first);
        }
    }
    None
}

fn normalize_image_for_match(image: &str) -> String {
    let mut image = image.trim();
    for prefix in [
        "docker.io/library/",
        "index.docker.io/library/",
        "docker.io/",
        "index.docker.io/",
    ] {
        if let Some(rest) = image.strip_prefix(prefix) {
            image = rest;
            break;
        }
    }
    let last = image.rsplit('/').next().unwrap_or(image);
    if image.contains('@') || last.contains(':') {
        image.to_owned()
    } else {
        format!("{image}:latest")
    }
}

fn health_label(health: &Health) -> String {
    match health {
        Health::Running => "Running".into(),
        Health::Healthy => "Healthy".into(),
        Health::Starting => "Starting".into(),
        Health::Restarting => "Restarting".into(),
        Health::Degraded { ready, want } => format!("Degraded {ready}/{want}"),
        Health::Exited {
            code: 0,
            oom: false,
        } => "Exited (0)".into(),
        Health::Exited { oom: true, .. } => "Exited 137 (OOM)".into(),
        Health::Exited { code, .. } => format!("Exited ({code})"),
        Health::CrashLoop { restarts } => format!("Crash loop (×{restarts})"),
        Health::Completed => "Completed".into(),
        Health::Unknown => "Unknown".into(),
    }
}

fn severity_of(health: &Health) -> HoverSeverity {
    match health.class() {
        HealthClass::Ok => HoverSeverity::Ok,
        HealthClass::Warn => HoverSeverity::Warn,
        HealthClass::Error => HoverSeverity::Error,
        HealthClass::Neutral => HoverSeverity::Info,
    }
}

fn human_bytes(bytes: u64) -> String {
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendEvent, FakeBackend, FakeOptions, Store};
    use dockyard_editor::{Language, Provider, Syntax};

    fn demo_store() -> (Store, dockyard_core::BackendId) {
        let backend = FakeBackend::mockup(FakeOptions::default())
            .into_iter()
            .find(|b| b.id().0 == "docker:local")
            .unwrap();
        let store = Store::new(Default::default());
        for r in &backend.data().resources {
            store.apply(BackendEvent::Upsert(r.clone()));
        }
        for s in &backend.data().stats {
            for sample in &s.samples {
                store.apply(BackendEvent::Stats(s.resource.clone(), sample.clone()));
            }
        }
        (store, backend.id())
    }

    fn hover_at(
        source: &str,
        needle: &str,
        store: &Store,
        backend: &dockyard_core::BackendId,
    ) -> HoverInfo {
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        let mappings = syntax.mappings(source);
        let byte = source.find(needle).expect("needle in source") + 1;
        let loc = syntax.yaml_at(source, byte).expect("yaml location");
        let doc = Document {
            source,
            mappings: &mappings,
            env: &dockyard_editor::EnvMap::default(),
            store,
            backend,
        };
        crate::DemoServices.hover(&doc, &loc).expect("hover info")
    }

    #[test]
    fn demo_compose_provides_rich_hover_for_every_section() {
        let (store, backend) = demo_store();
        let source = dockyard_editor::EXAMPLES[0].2;

        // Project name
        let proj = hover_at(source, "dev-stack", &store, &backend);
        assert_eq!(proj.badge, "Project");
        assert!(
            proj.actions
                .iter()
                .any(|a| matches!(a, HoverAction::Inspect { .. }))
        );

        // Service key
        let api = hover_at(source, "api:", &store, &backend);
        assert_eq!(api.badge, "Service");
        assert_eq!(api.title, "services.api");
        assert!(
            api.actions
                .iter()
                .any(|a| matches!(a, HoverAction::Inspect { .. }))
        );

        // Image with ImageQuery + local size
        let img = hover_at(source, "redis:7.4", &store, &backend);
        assert_eq!(img.badge, "Image");
        assert_eq!(img.image_query.as_ref().unwrap().image_ref, "redis:7.4");

        // Port
        let port = hover_at(source, "8080:8080", &store, &backend);
        assert_eq!(port.badge, "Ports");
        assert!(
            port.actions
                .iter()
                .any(|a| matches!(a, HoverAction::Copy { .. }))
        );

        // Environment URL pointing to postgres service
        let env = hover_at(source, "postgres://shop@postgres", &store, &backend);
        assert_eq!(env.badge, "Env");
        assert!(
            env.actions
                .iter()
                .any(|a| matches!(a, HoverAction::JumpLine { .. }))
        );

        // depends_on condition + target service jump
        let cond = hover_at(source, "service_healthy", &store, &backend);
        assert_eq!(cond.badge, "Dependency");
        assert!(
            cond.actions
                .iter()
                .any(|a| matches!(a, HoverAction::JumpLine { .. }))
        );

        // Volume mount + top-level volume
        let vol = hover_at(source, "pgdata:/var", &store, &backend);
        assert_eq!(vol.badge, "Volume");
        assert!(
            vol.actions
                .iter()
                .any(|a| matches!(a, HoverAction::Inspect { .. }))
        );
        assert!(
            vol.actions
                .iter()
                .any(|a| matches!(a, HoverAction::JumpLine { .. }))
        );

        // mem_limit on redis
        let mem = hover_at(source, "64m", &store, &backend);
        assert_eq!(mem.badge, "Resources");

        // healthcheck
        let hc = hover_at(source, "healthcheck:", &store, &backend);
        assert_eq!(hc.badge, "Health");
    }

    #[test]
    fn custom_networks_secrets_collisions_and_undeployed_stacks_work() {
        let (store, backend) = demo_store();
        let source = concat!(
            "name: dev-stack\n",
            "version: '3.9'\n",
            "services:\n",
            "  api:\n",
            "    image: shop/api:1.14.2\n",
            "    ports: [\"8080:8080\"]\n",
            "    networks:\n",
            "      - default\n",
            "      - missing_net\n",
            "    environment:\n",
            "      DB_PASSWORD: super-secret-value\n",
            "    depends_on:\n",
            "      no_hc:\n",
            "        condition: service_healthy\n",
            "    volumes:\n",
            "      - /var/run/docker.sock:/var/run/docker.sock:ro\n",
            "  web:\n",
            "    ports: [\"8080:3000\"]\n",
            "  no_hc:\n",
            "    image: alpine:3.20\n",
            "networks:\n",
            "  default:\n",
            "    driver: bridge\n",
        );

        // Deprecated version warning
        let ver = hover_at(source, "version:", &store, &backend);
        assert_eq!(ver.badge, "Deprecated");

        // Live network dev-stack_default lookup + connected containers
        let net = hover_at(source, "default:\n    driver", &store, &backend);
        assert_eq!(net.badge, "Network");
        assert_eq!(net.status.as_ref().unwrap().0, "Active");
        assert!(
            net.actions
                .iter()
                .any(|a| matches!(a, HoverAction::Inspect { .. }))
        );

        // Undeclared network warning
        let missing_net = hover_at(source, "missing_net", &store, &backend);
        assert!(missing_net.sections.iter().any(|s| matches!(
            s,
            HoverSection::Notice {
                severity: HoverSeverity::Warn,
                ..
            }
        )));

        // Port collision warning between api and web on 8080
        let port = hover_at(source, "8080:8080", &store, &backend);
        assert!(port.sections.iter().any(|s| matches!(
            s,
            HoverSection::Notice { text, .. } if text.contains("web")
        )));

        // Secret masking in environment
        let secret_env = hover_at(source, "super-secret-value", &store, &backend);
        let joined = format!("{:?}", secret_env.sections);
        assert!(!joined.contains("super-secret-value"));
        assert!(joined.contains("masked"));

        // Sensitive bind mount warning
        let sock = hover_at(source, "/var/run/docker.sock:", &store, &backend);
        assert_eq!(sock.badge, "Bind Mount");
        assert!(sock.sections.iter().any(|s| matches!(
            s,
            HoverSection::Notice {
                severity: HoverSeverity::Warn,
                ..
            }
        )));

        // service_healthy warning when target lacks healthcheck
        let dep_cond = hover_at(source, "service_healthy", &store, &backend);
        assert!(dep_cond.sections.iter().any(|s| matches!(
            s,
            HoverSection::Notice { text, .. } if text.contains("healthcheck")
        )));
    }

    #[test]
    fn stacks_without_name_nested_keys_and_interpolated_images_work() {
        let (store, backend) = demo_store();
        let source = concat!(
            "services:\n",
            "  api:\n",
            "    image: shop/api:${API_TAG:-1.14.2}\n",
            "    ports: [\"8080:8080\"]\n",
            "    networks:\n",
            "      - default\n",
            "    volumes:\n",
            "      - type: bind\n",
            "        source: ./cfg\n",
            "        target: /app/cfg\n",
            "        bind:\n",
            "          propagation: rprivate\n",
            "    labels:\n",
            "      custom.unknown.key: yes\n",
            "    deploy:\n",
            "      placement:\n",
            "        max_replicas_per_node: 1\n",
            "networks:\n",
            "  default:\n",
            "    driver: bridge\n",
        );

        let provider = crate::Services::new(Some("dev-stack".into()), None);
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
        let hover_with_override = |needle: &str| -> HoverInfo {
            let byte = source.find(needle).expect("needle") + 1;
            let loc = syntax.yaml_at(source, byte).expect("yaml_at");
            provider.hover(&doc, &loc).expect("hover info")
        };

        // Without top-level `name:`, project_override still resolves dev-stack_default network.
        let net = hover_with_override("default:\n    driver");
        assert_eq!(net.badge, "Network");
        assert_eq!(net.status.as_ref().unwrap().0, "Active");

        // Undocumented nested keys under volumes/labels/deploy do not panic.
        let vol_prop = hover_with_override("propagation:");
        assert_eq!(vol_prop.badge, "Volume");
        let lbl = hover_with_override("custom.unknown.key:");
        assert_eq!(lbl.badge, "Label");
        let dep = hover_with_override("max_replicas_per_node:");
        assert_eq!(dep.badge, "Deploy");

        // Interpolated image ref falls back to deployed container's image with editable=false.
        let img = hover_with_override("${API_TAG:-1.14.2}");
        let q = img.image_query.expect("image query from deployed image");
        assert_eq!(q.image_ref, "shop/api:1.14.2");
        assert!(!q.editable);
    }

    #[test]
    fn hover_surfaces_env_file_vars_interpolated_values_masked_secrets_and_open_action() {
        let (store, backend) = demo_store();
        let env = dockyard_editor::EnvMap::from_files(&[(
            "/stacks/dev/.env".into(),
            "API_TAG=1.14.2\nDB_PASSWORD=top-secret\n".into(),
        )]);
        let source = concat!(
            "name: dev-stack\n",
            "services:\n",
            "  api:\n",
            "    image: shop/api:${API_TAG}\n",
            "    env_file:\n",
            "      - .env\n",
            "    environment:\n",
            "      PASSWORD: ${DB_PASSWORD}\n",
        );
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        let mappings = syntax.mappings(source);
        let doc = Document {
            source,
            mappings: &mappings,
            env: &env,
            store: &store,
            backend: &backend,
        };
        let hover_at_env = |needle: &str| {
            let byte = source.find(needle).expect("needle") + 1;
            let loc = syntax.yaml_at(source, byte).expect("yaml_at");
            crate::DemoServices.hover(&doc, &loc).expect("hover info")
        };

        let img = hover_at_env("${API_TAG}");
        assert_eq!(
            img.image_query.as_ref().unwrap().image_ref,
            "shop/api:1.14.2"
        );
        assert!(img.actions.iter().any(|a| matches!(
            a,
            HoverAction::OpenFile { path, line: 0, .. } if path == "/stacks/dev/.env"
        )));

        let env_file = hover_at_env(".env");
        assert!(env_file.actions.iter().any(|a| matches!(
            a,
            HoverAction::OpenFile { path, line: 0, .. } if path == "/stacks/dev/.env"
        )));
        let env_file_str = format!("{:?}", env_file.sections);
        assert!(env_file_str.contains("Loaded · 2 variables"));
        assert!(!env_file_str.contains("top-secret"));

        let pw = hover_at_env("${DB_PASSWORD}");
        let pw_str = format!("{:?}", pw.sections);
        assert!(!pw_str.contains("top-secret"));
        assert!(pw_str.contains("••••"));
        assert!(pw.actions.iter().any(|a| matches!(
            a,
            HoverAction::OpenFile { path, line: 1, .. } if path == "/stacks/dev/.env"
        )));
    }

    #[test]
    fn hover_image_populates_env_target_for_whole_image_and_tag_only_vars() {
        let (store, backend) = demo_store();
        let env = dockyard_editor::EnvMap::from_files(&[(
            "/stacks/bookorbit/.env".into(),
            "APP_IMAGE=ghcr.io/bookorbit/bookorbit@sha256:1534bc7d696179141875b0298ea79\nAPP_TAG=sha-1534bc\n".into(),
        )]);
        let source = concat!(
            "services:\n",
            "  app:\n",
            "    image: ${APP_IMAGE}\n",
            "  worker:\n",
            "    image: ghcr.io/bookorbit/bookorbit:${APP_TAG}\n",
        );
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        let mappings = syntax.mappings(source);
        let doc = Document {
            source,
            mappings: &mappings,
            env: &env,
            store: &store,
            backend: &backend,
        };
        let hover_at_env = |needle: &str| {
            let byte = source.find(needle).expect("needle") + 1;
            let loc = syntax.yaml_at(source, byte).expect("yaml_at");
            crate::DemoServices.hover(&doc, &loc).expect("hover info")
        };

        let app_q = hover_at_env("${APP_IMAGE}").image_query.unwrap();
        assert!(!app_q.editable);
        assert!(app_q.can_apply());
        assert_eq!(
            app_q.env_target,
            Some(EnvVarTarget {
                var_name: "APP_IMAGE".into(),
                file: "/stacks/bookorbit/.env".into(),
                line: 0,
                whole_image: true,
            })
        );
        assert_eq!(
            app_q.env_value_for_tag("v1.3.1"),
            "ghcr.io/bookorbit/bookorbit:v1.3.1"
        );

        let worker_q = hover_at_env("${APP_TAG}").image_query.unwrap();
        assert_eq!(
            worker_q.env_target,
            Some(EnvVarTarget {
                var_name: "APP_TAG".into(),
                file: "/stacks/bookorbit/.env".into(),
                line: 1,
                whole_image: false,
            })
        );
        assert_eq!(worker_q.env_value_for_tag("v1.3.1"), "v1.3.1");
    }

    #[test]
    fn hover_image_populates_local_context_for_latest_service_container() {
        let store = Store::new(Default::default());
        let backend = dockyard_core::BackendId("docker:local".into());
        let proj_id = ResourceId::new(&backend, ResourceKind::ComposeProject, "webstack");
        let svc_id = ResourceId::new(&backend, ResourceKind::ComposeService, "webstack/web");
        let cont_id = ResourceId::new(&backend, ResourceKind::Container, "c1");
        let img_id = ResourceId::new(&backend, ResourceKind::Image, "sha256:old1234567890ab");

        store.apply(dockyard_core::BackendEvent::Upsert(ResourceSnapshot {
            id: proj_id.clone(),
            parent: None,
            name: "webstack".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: serde_json::json!({}),
        }));
        store.apply(dockyard_core::BackendEvent::Upsert(ResourceSnapshot {
            id: svc_id.clone(),
            parent: Some(proj_id),
            name: "web".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: serde_json::json!({"image": "nginx:latest"}),
        }));
        store.apply(dockyard_core::BackendEvent::Upsert(ResourceSnapshot {
            id: cont_id,
            parent: Some(svc_id),
            name: "webstack-web-1".into(),
            health: Health::Running,
            labels: Default::default(),
            detail: serde_json::json!({
                "image": "nginx:latest",
                "image_digest": "sha256:old1234567890ab",
            }),
        }));
        store.apply(dockyard_core::BackendEvent::Upsert(ResourceSnapshot {
            id: img_id,
            parent: None,
            name: "nginx:1.26.3".into(),
            health: Health::Unknown,
            labels: Default::default(),
            detail: serde_json::json!({
                "repo_tags": ["nginx:1.26.3", "nginx:latest"],
                "repo_digests": ["nginx@sha256:digest1263"],
                "size_bytes": 42_000_000,
            }),
        }));

        let source = "name: webstack\nservices:\n  web:\n    image: nginx:latest\n";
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
        let byte = source.find("nginx:latest").unwrap() + 1;
        let loc = syntax.yaml_at(source, byte).unwrap();
        let info = crate::Services::default().hover(&doc, &loc).unwrap();
        let q = info.image_query.unwrap();
        let ctx = q.local_context.unwrap();
        assert_eq!(ctx.repo_digests, vec!["sha256:digest1263"]);
        assert_eq!(ctx.local_tags, vec!["1.26.3"]);
    }
}
