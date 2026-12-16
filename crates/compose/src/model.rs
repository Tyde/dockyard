//! Index the editor's YAML mappings in source order. Ambiguous keys have no link.
use dockyard_editor::{Document, Mapping};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
};

pub(crate) struct Project {
    pub name: Option<String>,
    pub services_line: Option<usize>,
    pub services: Vec<Service>,
}

pub(crate) struct Service {
    pub name: String,
    pub line: usize,
    pub memory_limit: Option<Range<usize>>,
    pub image: Option<Range<usize>>,
    pub restart: Option<Range<usize>>,
    pub ports: Option<Ports>,
    pub has_healthcheck: bool,
    pub healthcheck_disabled: bool,
    pub depends_on: Vec<Dependency>,
    pub env_files: Vec<(usize, String)>,
    /// Behind a profile or scaled to zero, so Compose may not create it.
    pub optional: bool,
}

pub(crate) struct Dependency {
    pub target: String,
    pub line: usize,
    pub condition: Option<(String, Range<usize>)>,
}

pub(crate) struct Ports {
    pub line: usize,
    /// Short-syntax scalars, or `None` for long syntax and other forms.
    pub entries: Option<Vec<String>>,
    /// Source byte ranges parallel to `entries` when `entries` is `Some`.
    pub entry_ranges: Vec<Range<usize>>,
}

const FIELDS: [&str; 9] = [
    "mem_limit",
    "image",
    "restart",
    "ports",
    "profiles",
    "scale",
    "healthcheck",
    "depends_on",
    "env_file",
];

pub(crate) fn project_name(
    source: &str,
    mappings: &[Mapping],
    directory: Option<&str>,
) -> Option<String> {
    let mut names = mappings.iter().filter(|m| m.path.as_slice() == ["name"]);
    // Only fall back to the directory when the name key is absent.
    match (names.next(), names.next()) {
        (None, _) => directory.map(str::to_owned),
        (Some(mapping), None) => mapping
            .value
            .clone()
            .and_then(|range| source.get(range))
            .map(|s| s.trim_matches(['\'', '"']).to_owned()),
        _ => None,
    }
}

impl Project {
    pub fn parse(doc: &Document<'_>, directory: Option<&str>) -> Self {
        let name = project_name(doc.source, doc.mappings, directory);
        let mut roots = doc
            .mappings
            .iter()
            .filter(|m| m.path.as_slice() == ["services"]);
        let services_line = roots
            .next()
            .map(|m| m.line)
            .filter(|_| roots.next().is_none());
        let mut services = Vec::new();
        if services_line.is_some() {
            let mut lines = HashMap::new();
            // (service, field) -> mapping, or None when the key repeats.
            let mut fields: HashMap<(&str, &str), Option<&Mapping>> = HashMap::new();
            let mut nested_ports = std::collections::HashSet::new();
            let mut zero_replicas = std::collections::HashSet::new();
            let mut healthcheck_disabled = std::collections::HashSet::new();
            let mut dep_order: HashMap<&str, Vec<(&str, usize)>> = HashMap::new();
            let mut dep_seen: HashSet<(&str, &str)> = HashSet::new();
            let mut dep_conditions: HashMap<(&str, &str), (String, Range<usize>)> = HashMap::new();
            let mut env_file_long: HashMap<&str, Vec<(usize, String)>> = HashMap::new();
            for mapping in doc.mappings {
                match mapping.path.as_slice() {
                    [root, key] if root == "services" => {
                        lines
                            .entry(key)
                            .and_modify(|line| *line = None)
                            .or_insert(Some(mapping.line));
                    }
                    [root, key, field]
                        if root == "services" && FIELDS.contains(&field.as_str()) =>
                    {
                        fields
                            .entry((key.as_str(), field.as_str()))
                            .and_modify(|value| *value = None)
                            .or_insert(Some(mapping));
                    }
                    [root, key, field, sub]
                        if root == "services"
                            && field == "healthcheck"
                            && sub == "disable"
                            && scalar(doc.source, mapping) == Some("true") =>
                    {
                        healthcheck_disabled.insert(key.as_str());
                    }
                    [root, key, field, dep] if root == "services" && field == "depends_on" => {
                        if dep_seen.insert((key.as_str(), dep.as_str())) {
                            dep_order
                                .entry(key.as_str())
                                .or_default()
                                .push((dep.as_str(), mapping.line));
                        }
                    }
                    [root, key, field, dep, prop]
                        if root == "services" && field == "depends_on" && prop == "condition" =>
                    {
                        if let (Some(val), Some(range)) =
                            (scalar(doc.source, mapping), mapping.value.clone())
                        {
                            dep_conditions
                                .insert((key.as_str(), dep.as_str()), (val.to_owned(), range));
                        }
                    }
                    [root, key, field, _] if root == "services" && field == "ports" => {
                        nested_ports.insert(key.as_str());
                    }
                    [root, key, field, prop]
                        if root == "services" && field == "env_file" && prop == "path" =>
                    {
                        if let Some(val) = scalar(doc.source, mapping) {
                            env_file_long
                                .entry(key.as_str())
                                .or_default()
                                .push((mapping.line, val.to_owned()));
                        }
                    }
                    [root, key, deploy, replicas]
                        if root == "services"
                            && deploy == "deploy"
                            && replicas == "replicas"
                            && scalar(doc.source, mapping) == Some("0") =>
                    {
                        zero_replicas.insert(key.as_str());
                    }
                    _ => {}
                }
            }
            let field = |key: &str, name: &str| fields.get(&(key, name)).copied().flatten();
            let value = |key: &str, name: &str| field(key, name).and_then(|m| m.value.clone());
            for mapping in doc.mappings {
                if let [root, key] = mapping.path.as_slice()
                    && root == "services"
                    && let Some(Some(line)) = lines.remove(key)
                {
                    let ports = field(key, "ports").map(|m| {
                        let parsed = (!nested_ports.contains(key.as_str()))
                            .then(|| sequence_scalars_with_ranges(doc.source, m.line))
                            .flatten();
                        let (entries, entry_ranges) = match parsed {
                            Some(pairs) => {
                                let (entries, ranges): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
                                (Some(entries), ranges)
                            }
                            None => (None, Vec::new()),
                        };
                        Ports {
                            line: m.line,
                            entries,
                            entry_ranges,
                        }
                    });
                    let hc_disabled = healthcheck_disabled.contains(key.as_str());
                    let has_healthcheck =
                        fields.contains_key(&(key.as_str(), "healthcheck")) && !hc_disabled;
                    let depends_on = if let Some(deps) = dep_order.remove(key.as_str()) {
                        deps.into_iter()
                            .map(|(target, dep_line)| {
                                let condition = dep_conditions.remove(&(key.as_str(), target));
                                Dependency {
                                    target: target.to_owned(),
                                    line: dep_line,
                                    condition,
                                }
                            })
                            .collect()
                    } else if let Some(dep_field) = field(key, "depends_on")
                        && let Some(items) =
                            sequence_scalars_with_ranges(doc.source, dep_field.line)
                    {
                        items
                            .into_iter()
                            .map(|(item, range)| Dependency {
                                target: unquote(&item).to_owned(),
                                line: doc.source[..range.start]
                                    .bytes()
                                    .filter(|b| *b == b'\n')
                                    .count(),
                                condition: None,
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let env_files = if let Some(env_field) = field(key, "env_file") {
                        if let Some(val) = scalar(doc.source, env_field) {
                            vec![(env_field.line, val.to_owned())]
                        } else if let Some(items) =
                            sequence_scalars_with_ranges(doc.source, env_field.line)
                        {
                            items
                                .into_iter()
                                .map(|(item, range)| {
                                    let item_line = doc.source[..range.start]
                                        .bytes()
                                        .filter(|b| *b == b'\n')
                                        .count();
                                    (item_line, unquote(&item).to_owned())
                                })
                                .collect()
                        } else {
                            env_file_long.remove(key.as_str()).unwrap_or_default()
                        }
                    } else {
                        Vec::new()
                    };
                    services.push(Service {
                        name: key.clone(),
                        line,
                        memory_limit: value(key, "mem_limit"),
                        image: value(key, "image"),
                        restart: value(key, "restart"),
                        ports,
                        has_healthcheck,
                        healthcheck_disabled: hc_disabled,
                        depends_on,
                        env_files,
                        optional: fields.contains_key(&(key.as_str(), "profiles"))
                            || zero_replicas.contains(key.as_str())
                            || field(key, "scale")
                                .is_some_and(|m| scalar(doc.source, m) == Some("0")),
                    });
                }
            }
        }
        Self {
            name,
            services_line,
            services,
        }
    }
}

/// Extract uninterpolated `env_file:` paths declared in a Compose file.
pub fn extract_env_files(source: &str) -> Vec<String> {
    let mut syntax = dockyard_editor::Syntax::new(dockyard_editor::Language::Yaml);
    syntax.highlight(source);
    let mappings = syntax.mappings(source);
    let env = dockyard_editor::EnvMap::default();
    let store = dockyard_core::Store::new(Default::default());
    let backend = dockyard_core::BackendId("local".into());
    let doc = Document {
        source,
        mappings: &mappings,
        env: &env,
        store: &store,
        backend: &backend,
    };
    let project = Project::parse(&doc, None);
    let mut out = Vec::new();
    for svc in project.services {
        for (_, path) in svc.env_files {
            if !path.is_empty() && !path.contains("${") && !out.contains(&path) {
                out.push(path);
            }
        }
    }
    out
}

fn scalar<'a>(source: &'a str, mapping: &Mapping) -> Option<&'a str> {
    source
        .get(mapping.value.clone()?)
        .map(|s| s.trim_matches(['\'', '"']))
}

/// Byte offset of each zero-based line start.
fn line_start(source: &str, line: usize) -> Option<usize> {
    if line == 0 {
        return Some(0);
    }
    source
        .match_indices('\n')
        .nth(line - 1)
        .map(|(index, _)| index + 1)
}

/// The byte range of the mapping key that starts `line`.
pub(crate) fn key_range(source: &str, line: usize) -> Option<Range<usize>> {
    let start = line_start(source, line)?;
    let text = source[start..].lines().next()?;
    let indent = text.len() - text.trim_start().len();
    let colon = text[indent..].find(':')? + indent;
    (colon > indent).then(|| start + indent..start + colon)
}

pub(crate) fn unquote(s: &str) -> &str {
    let v = s.trim();
    if v.len() >= 2
        && let (Some(first), Some(last)) = (v.chars().next(), v.chars().last())
        && (first == '\'' || first == '"')
        && first == last
    {
        return &v[1..v.len() - 1];
    }
    v
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum VolumeMountKind {
    Named,
    Bind,
    Anonymous,
    Tmpfs,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VolumeMount {
    pub kind: VolumeMountKind,
    pub source: Option<String>,
    pub target: Option<String>,
    pub mode: Option<String>,
    pub raw: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ServiceEntry {
    pub name: String,
    pub line: usize,
    pub image: Option<Range<usize>>,
    pub mem_limit: Option<Range<usize>>,
    pub restart: Option<Range<usize>>,
    pub build: Option<String>,
    pub ports: Vec<String>,
    pub volumes: Vec<VolumeMount>,
    pub networks: Vec<String>,
    pub depends_on: Vec<(String, Option<String>)>,
    pub configs: Vec<String>,
    pub secrets: Vec<String>,
    pub has_healthcheck: bool,
    pub optional: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TopNetwork {
    pub line: usize,
    pub name: Option<String>,
    pub driver: Option<String>,
    pub external: bool,
    pub internal: bool,
    pub attachable: bool,
    pub subnet: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TopVolume {
    pub line: usize,
    pub name: Option<String>,
    pub driver: Option<String>,
    pub external: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TopAsset {
    pub line: usize,
    pub name: Option<String>,
    pub file: Option<String>,
    pub environment: Option<String>,
    pub external: bool,
}

pub(crate) struct ComposeIndex {
    pub project_name: Option<String>,
    pub services: Vec<ServiceEntry>,
    pub top_networks: BTreeMap<String, TopNetwork>,
    pub top_volumes: BTreeMap<String, TopVolume>,
    pub top_configs: BTreeMap<String, TopAsset>,
    pub top_secrets: BTreeMap<String, TopAsset>,
}

impl ComposeIndex {
    pub fn parse(doc: &Document<'_>, directory: Option<&str>) -> Self {
        let project_name = project_name(doc.source, doc.mappings, directory);

        let mut service_order: Vec<(String, usize)> = Vec::new();
        let mut seen_services: HashSet<String> = HashSet::new();
        let mut svc_fields: HashMap<(&str, &str), &Mapping> = HashMap::new();
        let mut svc_subkeys: HashMap<(&str, &str), Vec<&Mapping>> = HashMap::new();
        let mut svc_nested_subkeys: HashMap<(&str, &str, &str), Vec<&Mapping>> = HashMap::new();
        let mut svc_healthcheck_disabled: HashSet<&str> = HashSet::new();

        let mut top_networks: BTreeMap<String, TopNetwork> = BTreeMap::new();
        let mut top_volumes: BTreeMap<String, TopVolume> = BTreeMap::new();
        let mut top_configs: BTreeMap<String, TopAsset> = BTreeMap::new();
        let mut top_secrets: BTreeMap<String, TopAsset> = BTreeMap::new();

        for m in doc.mappings {
            match m.path.as_slice() {
                [root, svc] if root == "services" => {
                    if seen_services.insert(svc.clone()) {
                        service_order.push((svc.clone(), m.line));
                    }
                }
                [root, svc, field] if root == "services" => {
                    svc_fields
                        .entry((svc.as_str(), field.as_str()))
                        .or_insert(m);
                }
                [root, svc, field, sub] if root == "services" => {
                    svc_subkeys
                        .entry((svc.as_str(), field.as_str()))
                        .or_default()
                        .push(m);
                    if field == "healthcheck"
                        && sub == "disable"
                        && scalar(doc.source, m) == Some("true")
                    {
                        svc_healthcheck_disabled.insert(svc.as_str());
                    }
                }
                [root, svc, field, sub, leaf] if root == "services" => {
                    svc_nested_subkeys
                        .entry((svc.as_str(), field.as_str(), sub.as_str()))
                        .or_default()
                        .push(m);
                    let _ = leaf;
                }
                [root, net] if root == "networks" => {
                    top_networks
                        .entry(net.clone())
                        .or_insert_with(|| TopNetwork {
                            line: m.line,
                            ..Default::default()
                        });
                }
                [root, net, prop] if root == "networks" => {
                    let entry = top_networks
                        .entry(net.clone())
                        .or_insert_with(|| TopNetwork {
                            line: m.line,
                            ..Default::default()
                        });
                    if let Some(val) = scalar(doc.source, m) {
                        match prop.as_str() {
                            "name" => entry.name = Some(val.to_owned()),
                            "driver" => entry.driver = Some(val.to_owned()),
                            "external" => entry.external = val == "true",
                            "internal" => entry.internal = val == "true",
                            "attachable" => entry.attachable = val == "true",
                            _ => {}
                        }
                    }
                }
                [root, net, ipam, config, prop]
                    if root == "networks"
                        && ipam == "ipam"
                        && config == "config"
                        && prop == "subnet" =>
                {
                    if let Some(val) = scalar(doc.source, m) {
                        top_networks.entry(net.clone()).or_default().subnet = Some(val.to_owned());
                    }
                }
                [root, vol] if root == "volumes" => {
                    top_volumes.entry(vol.clone()).or_insert_with(|| TopVolume {
                        line: m.line,
                        ..Default::default()
                    });
                }
                [root, vol, prop] if root == "volumes" => {
                    let entry = top_volumes.entry(vol.clone()).or_insert_with(|| TopVolume {
                        line: m.line,
                        ..Default::default()
                    });
                    if let Some(val) = scalar(doc.source, m) {
                        match prop.as_str() {
                            "name" => entry.name = Some(val.to_owned()),
                            "driver" => entry.driver = Some(val.to_owned()),
                            "external" => entry.external = val == "true",
                            _ => {}
                        }
                    }
                }
                [root, name] if root == "configs" => {
                    top_configs.entry(name.clone()).or_insert_with(|| TopAsset {
                        line: m.line,
                        ..Default::default()
                    });
                }
                [root, name, prop] if root == "configs" => {
                    let entry = top_configs.entry(name.clone()).or_insert_with(|| TopAsset {
                        line: m.line,
                        ..Default::default()
                    });
                    if let Some(val) = scalar(doc.source, m) {
                        match prop.as_str() {
                            "name" => entry.name = Some(val.to_owned()),
                            "file" => entry.file = Some(val.to_owned()),
                            "environment" => entry.environment = Some(val.to_owned()),
                            "external" => entry.external = val == "true",
                            _ => {}
                        }
                    }
                }
                [root, name] if root == "secrets" => {
                    top_secrets.entry(name.clone()).or_insert_with(|| TopAsset {
                        line: m.line,
                        ..Default::default()
                    });
                }
                [root, name, prop] if root == "secrets" => {
                    let entry = top_secrets.entry(name.clone()).or_insert_with(|| TopAsset {
                        line: m.line,
                        ..Default::default()
                    });
                    if let Some(val) = scalar(doc.source, m) {
                        match prop.as_str() {
                            "name" => entry.name = Some(val.to_owned()),
                            "file" => entry.file = Some(val.to_owned()),
                            "environment" => entry.environment = Some(val.to_owned()),
                            "external" => entry.external = val == "true",
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }

        let mut services = Vec::with_capacity(service_order.len());
        for (name, line) in service_order {
            let s = name.as_str();
            let field = |key: &str| svc_fields.get(&(s, key)).copied();
            let value_range = |key: &str| field(key).and_then(|m| m.value.clone());

            let build = field("build").and_then(|m| {
                scalar(doc.source, m).map(str::to_owned).or_else(|| {
                    svc_subkeys
                        .get(&(s, "build"))
                        .and_then(|subs| {
                            subs.iter()
                                .find(|sub| sub.path.last().map(String::as_str) == Some("context"))
                                .and_then(|sub| scalar(doc.source, sub).map(str::to_owned))
                        })
                        .or_else(|| Some("build configuration".to_owned()))
                })
            });

            let replicas = svc_subkeys
                .get(&(s, "deploy"))
                .and_then(|subs| {
                    subs.iter()
                        .find(|sub| sub.path.last().map(String::as_str) == Some("replicas"))
                        .and_then(|sub| scalar(doc.source, sub).map(str::to_owned))
                })
                .or_else(|| field("scale").and_then(|m| scalar(doc.source, m).map(str::to_owned)));

            let ports = field("ports")
                .and_then(|m| sequence_scalars(doc.source, m.line))
                .unwrap_or_default()
                .into_iter()
                .map(|p| unquote(&p).to_owned())
                .collect();

            let mut volumes = Vec::new();
            if let Some(m) = field("volumes") {
                if let Some(items) = sequence_scalars(doc.source, m.line) {
                    for item in items {
                        volumes.push(parse_short_volume(unquote(&item)));
                    }
                } else if let Some(subs) = svc_subkeys.get(&(s, "volumes")) {
                    let mut source_val = None;
                    let mut target_val = None;
                    let mut kind_val = None;
                    let mut read_only = false;
                    for sub in subs {
                        let key = sub.path.last().map(String::as_str).unwrap_or("");
                        if let Some(val) = scalar(doc.source, sub) {
                            match key {
                                "source" => source_val = Some(val.to_owned()),
                                "target" => target_val = Some(val.to_owned()),
                                "type" => kind_val = Some(val.to_owned()),
                                "read_only" => read_only = val == "true",
                                _ => {}
                            }
                        }
                    }
                    if source_val.is_some() || target_val.is_some() {
                        let kind = match kind_val.as_deref() {
                            Some("bind") => VolumeMountKind::Bind,
                            Some("tmpfs") => VolumeMountKind::Tmpfs,
                            _ if source_val.as_deref().is_some_and(looks_like_host_path) => {
                                VolumeMountKind::Bind
                            }
                            _ if source_val.is_some() => VolumeMountKind::Named,
                            _ => VolumeMountKind::Anonymous,
                        };
                        let raw = match (&source_val, &target_val) {
                            (Some(src), Some(dst)) => format!("{src}:{dst}"),
                            (None, Some(dst)) => dst.clone(),
                            (Some(src), None) => src.clone(),
                            (None, None) => String::new(),
                        };
                        volumes.push(VolumeMount {
                            kind,
                            source: source_val,
                            target: target_val,
                            mode: read_only.then(|| "ro".to_owned()),
                            raw,
                        });
                    }
                }
            }

            let networks = if let Some(m) = field("networks") {
                if let Some(items) = sequence_scalars(doc.source, m.line) {
                    items.into_iter().map(|i| unquote(&i).to_owned()).collect()
                } else {
                    svc_subkeys
                        .get(&(s, "networks"))
                        .map(|subs| {
                            subs.iter()
                                .filter_map(|sub| sub.path.last().cloned())
                                .collect()
                        })
                        .unwrap_or_default()
                }
            } else {
                Vec::new()
            };

            let depends_on = if let Some(m) = field("depends_on") {
                if let Some(items) = sequence_scalars(doc.source, m.line) {
                    items
                        .into_iter()
                        .map(|i| (unquote(&i).to_owned(), None))
                        .collect()
                } else {
                    svc_subkeys
                        .get(&(s, "depends_on"))
                        .map(|subs| {
                            subs.iter()
                                .filter_map(|sub| {
                                    let dep = sub.path.last()?;
                                    let cond = svc_nested_subkeys
                                        .get(&(s, "depends_on", dep.as_str()))
                                        .and_then(|leaves| {
                                            leaves.iter().find(|l| {
                                                l.path.last().map(String::as_str)
                                                    == Some("condition")
                                            })
                                        })
                                        .and_then(|l| scalar(doc.source, l).map(str::to_owned));
                                    Some((dep.clone(), cond))
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                }
            } else {
                Vec::new()
            };

            let configs = if let Some(m) = field("configs") {
                if let Some(items) = sequence_scalars(doc.source, m.line) {
                    items.into_iter().map(|i| unquote(&i).to_owned()).collect()
                } else {
                    svc_subkeys
                        .get(&(s, "configs"))
                        .map(|subs| {
                            subs.iter()
                                .filter(|sub| sub.path.last().map(String::as_str) == Some("source"))
                                .filter_map(|sub| scalar(doc.source, sub).map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default()
                }
            } else {
                Vec::new()
            };

            let secrets = if let Some(m) = field("secrets") {
                if let Some(items) = sequence_scalars(doc.source, m.line) {
                    items.into_iter().map(|i| unquote(&i).to_owned()).collect()
                } else {
                    svc_subkeys
                        .get(&(s, "secrets"))
                        .map(|subs| {
                            subs.iter()
                                .filter(|sub| sub.path.last().map(String::as_str) == Some("source"))
                                .filter_map(|sub| scalar(doc.source, sub).map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default()
                }
            } else {
                Vec::new()
            };

            let has_healthcheck =
                field("healthcheck").is_some() && !svc_healthcheck_disabled.contains(s);
            let optional = field("profiles").is_some() || replicas.as_deref() == Some("0");
            let image = value_range("image");
            let mem_limit = value_range("mem_limit");
            let restart = value_range("restart");

            services.push(ServiceEntry {
                name,
                line,
                image,
                mem_limit,
                restart,
                build,
                ports,
                volumes,
                networks,
                depends_on,
                configs,
                secrets,
                has_healthcheck,
                optional,
            });
        }

        Self {
            project_name,
            services,
            top_networks,
            top_volumes,
            top_configs,
            top_secrets,
        }
    }

    pub fn service(&self, name: &str) -> Option<&ServiceEntry> {
        self.services.iter().find(|s| s.name == name)
    }

    pub fn effective_network_name(&self, key: &str) -> String {
        if let Some(top) = self.top_networks.get(key) {
            if let Some(explicit) = &top.name {
                return explicit.clone();
            }
            if top.external {
                return key.to_owned();
            }
        }
        match &self.project_name {
            Some(proj) if !proj.is_empty() => format!("{proj}_{key}"),
            _ => key.to_owned(),
        }
    }

    pub fn effective_volume_name(&self, key: &str) -> String {
        if let Some(top) = self.top_volumes.get(key) {
            if let Some(explicit) = &top.name {
                return explicit.clone();
            }
            if top.external {
                return key.to_owned();
            }
        }
        match &self.project_name {
            Some(proj) if !proj.is_empty() => format!("{proj}_{key}"),
            _ => key.to_owned(),
        }
    }
}

pub(crate) fn looks_like_host_path(src: &str) -> bool {
    src.starts_with('/')
        || src.starts_with("./")
        || src.starts_with("../")
        || src.starts_with("~/")
        || src == "."
        || src == ".."
        || (src.len() >= 2 && src.as_bytes()[1] == b':' && src.as_bytes()[0].is_ascii_alphabetic())
}

pub(crate) fn parse_short_volume(raw: &str) -> VolumeMount {
    let text = unquote(raw);
    let parts: Vec<&str> = text.split(':').collect();
    match parts.as_slice() {
        [target] => VolumeMount {
            kind: VolumeMountKind::Anonymous,
            source: None,
            target: Some((*target).to_owned()),
            mode: None,
            raw: text.to_owned(),
        },
        [src, dst] => {
            let kind = if looks_like_host_path(src) {
                VolumeMountKind::Bind
            } else {
                VolumeMountKind::Named
            };
            VolumeMount {
                kind,
                source: Some((*src).to_owned()),
                target: Some((*dst).to_owned()),
                mode: None,
                raw: text.to_owned(),
            }
        }
        [src, dst, mode, ..] => {
            // Handle Windows drive prefix like C:\path:/container[:ro]
            if src.len() == 1 && src.as_bytes()[0].is_ascii_alphabetic() {
                let win_src = format!("{src}:{dst}");
                let win_dst = parts.get(2).map(|s| (*s).to_owned());
                let win_mode = parts.get(3).map(|s| (*s).to_owned());
                VolumeMount {
                    kind: VolumeMountKind::Bind,
                    source: Some(win_src),
                    target: win_dst,
                    mode: win_mode,
                    raw: text.to_owned(),
                }
            } else {
                let kind = if looks_like_host_path(src) {
                    VolumeMountKind::Bind
                } else {
                    VolumeMountKind::Named
                };
                VolumeMount {
                    kind,
                    source: Some((*src).to_owned()),
                    target: Some((*dst).to_owned()),
                    mode: Some((*mode).to_owned()),
                    raw: text.to_owned(),
                }
            }
        }
        [] => VolumeMount {
            kind: VolumeMountKind::Anonymous,
            source: None,
            target: None,
            mode: None,
            raw: text.to_owned(),
        },
    }
}

fn line_slice(source: &str, start: usize) -> (&str, Option<usize>) {
    match source[start..].find('\n') {
        Some(rel) => {
            let end = start + rel;
            let text = source[start..end]
                .strip_suffix('\r')
                .unwrap_or(&source[start..end]);
            (text, Some(end + 1))
        }
        None => {
            let text = source[start..]
                .strip_suffix('\r')
                .unwrap_or(&source[start..]);
            (text, None)
        }
    }
}

fn strip_comment_with_offset(text: &str) -> (&str, usize) {
    let base = match text.find(" #") {
        Some(index) => &text[..index],
        None if text.trim_start().starts_with('#') => "",
        None => text,
    };
    let leading = base.len() - base.trim_start().len();
    (base.trim(), leading)
}

/// Scalars of a flow (`[a, b]`) or block (`- a`) sequence under the key on
/// `line`. Returns `None` for nested mappings, multi-line flows or other forms.
fn sequence_scalars(source: &str, line: usize) -> Option<Vec<String>> {
    Some(
        sequence_scalars_with_ranges(source, line)?
            .into_iter()
            .map(|(item, _)| item)
            .collect(),
    )
}

/// Same as [`sequence_scalars`], also returning each item's exact UTF-8 byte range in `source`.
fn sequence_scalars_with_ranges(source: &str, line: usize) -> Option<Vec<(String, Range<usize>)>> {
    let first_start = line_start(source, line)?;
    let (first, next_start) = line_slice(source, first_start);
    let indent = first.len() - first.trim_start().len();
    let colon_rel = first.find(':')?;
    let after_colon_offset = first_start + colon_rel + 1;
    let (rest, rest_rel) = strip_comment_with_offset(&first[colon_rel + 1..]);
    let rest_abs = after_colon_offset + rest_rel;
    if let Some(inner_full) = rest.strip_prefix('[') {
        let inner_no_end = inner_full.strip_suffix(']')?;
        let inner_trim_lead = inner_no_end.len() - inner_no_end.trim_start().len();
        let inner = inner_no_end.trim();
        if inner.is_empty() {
            return Some(Vec::new());
        }
        let inner_abs = rest_abs + 1 + inner_trim_lead;
        let mut out = Vec::new();
        let mut pos = 0usize;
        for raw_part in inner.split(',') {
            let part_abs = inner_abs + pos;
            let lead = raw_part.len() - raw_part.trim_start().len();
            let item = raw_part.trim();
            if item.is_empty() || item.contains(": ") {
                return None;
            }
            let start = part_abs + lead;
            let end = start + item.len();
            out.push((item.to_owned(), start..end));
            pos += raw_part.len() + 1;
        }
        return Some(out);
    }
    if !rest.is_empty() {
        return None;
    }
    let mut items = Vec::new();
    let mut cursor = next_start;
    while let Some(cur_start) = cursor {
        let (text, next) = line_slice(source, cur_start);
        cursor = next;
        let (body, _) = strip_comment_with_offset(text);
        if body.is_empty() {
            continue;
        }
        let item_indent = text.len() - text.trim_start().len();
        if item_indent < indent || (item_indent == indent && !body.starts_with('-')) {
            break;
        }
        if !body.starts_with('-') {
            return None;
        }
        let dash_rel = text.find('-')?;
        let (item, item_rel) = strip_comment_with_offset(&text[dash_rel + 1..]);
        if item.is_empty() || item.contains(": ") || item.ends_with(':') || item.starts_with('{') {
            return None;
        }
        let start = cur_start + dash_rel + 1 + item_rel;
        let end = start + item.len();
        items.push((item.to_owned(), start..end));
    }
    Some(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{BackendId, Store};
    use dockyard_editor::{Language, Syntax};

    fn parse(source: &str) -> Project {
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        Project::parse(
            &Document {
                source,
                mappings: &syntax.mappings(source),
                env: &dockyard_editor::EnvMap::default(),
                store: &Store::new(Default::default()),
                backend: &BackendId("test".into()),
            },
            Some("folder"),
        )
    }

    #[test]
    fn quoted_keys_keep_positions_and_nested_fields_are_ignored() {
        let source = "name: 'shop'\nservices:\n  \"web-ui\":\n    environment: { mem_limit: 99m }\n    mem_limit: 64m\n";
        let project = parse(source);
        assert_eq!(project.name.as_deref(), Some("shop"));
        assert_eq!(project.services_line, Some(1));
        assert_eq!(project.services.len(), 1);
        let service = &project.services[0];
        assert_eq!(service.name, "web-ui");
        assert_eq!(service.line, 2);
        assert_eq!(&source[service.memory_limit.clone().unwrap()], "64m");
    }

    #[test]
    fn absent_name_uses_directory_and_duplicate_keys_are_ambiguous() {
        let empty = parse("services: {}\n");
        assert_eq!(empty.name.as_deref(), Some("folder"));
        assert!(empty.services.is_empty());
        let project = parse(
            "name: a\nname: b\nservices:\n  api: {}\n  api: {}\n  db:\n    mem_limit: 1m\n    mem_limit: 2m\n",
        );
        assert!(project.name.is_none());
        assert_eq!(project.services.len(), 1);
        assert_eq!(project.services[0].name, "db");
        assert!(project.services[0].memory_limit.is_none());
        assert!(
            parse("services: {api: {}}\nservices: {db: {}}\n")
                .services
                .is_empty()
        );
    }

    #[test]
    fn reads_drift_fields_ports_and_optional_services() {
        let source = "services:\n  api:\n    image: shop/api:1 # pinned\n    restart: always\n    ports:\n      - \"8080:80\"\n      # metrics\n      - 9090\n    profiles: [debug]\n  web:\n    ports: [\"3000:3000\", 3001]\n    deploy:\n      replicas: 0\n  db:\n    ports:\n      - target: 5432\n        published: 5432\n";
        let project = parse(source);
        let api = &project.services[0];
        assert_eq!(&source[api.image.clone().unwrap()], "shop/api:1");
        assert_eq!(&source[api.restart.clone().unwrap()], "always");
        let ports = api.ports.as_ref().unwrap();
        assert_eq!(ports.line, 4);
        assert_eq!(
            ports.entries.as_deref(),
            Some(&["\"8080:80\"".to_owned(), "9090".to_owned()][..])
        );
        assert!(api.optional);
        let web = &project.services[1];
        assert_eq!(
            web.ports.as_ref().unwrap().entries.as_ref().unwrap().len(),
            2
        );
        assert!(web.optional);
        let db = &project.services[2];
        assert!(db.ports.as_ref().unwrap().entries.is_none());
        assert!(!db.optional);
        assert_eq!(&source[key_range(source, db.line).unwrap()], "db");
        assert_eq!(&source[key_range(source, 4).unwrap()], "ports");
    }

    #[test]
    fn compose_index_collects_networks_volumes_configs_secrets_and_deps() {
        let source = concat!(
            "name: stack\n",
            "services:\n",
            "  api:\n",
            "    image: shop/api:1.0\n",
            "    networks:\n",
            "      - frontend\n",
            "      - backend\n",
            "    volumes:\n",
            "      - ./config:/app/config:ro\n",
            "      - data:/var/lib/data\n",
            "    depends_on:\n",
            "      db:\n",
            "        condition: service_healthy\n",
            "    configs: [app_cfg]\n",
            "    secrets: [db_pass]\n",
            "  db:\n",
            "    image: postgres:16\n",
            "    healthcheck:\n",
            "      test: [\"CMD\", \"pg_isready\"]\n",
            "    networks:\n",
            "      backend:\n",
            "        aliases: [postgres]\n",
            "networks:\n",
            "  frontend:\n",
            "    driver: bridge\n",
            "  backend:\n",
            "    internal: true\n",
            "    ipam:\n",
            "      config:\n",
            "        - subnet: 172.28.0.0/16\n",
            "volumes:\n",
            "  data:\n",
            "    driver: local\n",
            "configs:\n",
            "  app_cfg:\n",
            "    file: ./app.json\n",
            "secrets:\n",
            "  db_pass:\n",
            "    file: ./secret.txt\n",
        );
        let mut syntax = Syntax::new(Language::Yaml);
        syntax.highlight(source);
        let doc = Document {
            source,
            mappings: &syntax.mappings(source),
            env: &dockyard_editor::EnvMap::default(),
            store: &Store::new(Default::default()),
            backend: &BackendId("test".into()),
        };
        let index = ComposeIndex::parse(&doc, None);
        assert_eq!(index.project_name.as_deref(), Some("stack"));
        assert_eq!(index.effective_network_name("backend"), "stack_backend");
        assert_eq!(index.effective_volume_name("data"), "stack_data");
        assert_eq!(
            index.top_networks["backend"].subnet.as_deref(),
            Some("172.28.0.0/16")
        );
        assert!(index.top_networks["backend"].internal);
        assert_eq!(index.top_volumes["data"].driver.as_deref(), Some("local"));
        assert_eq!(
            index.top_configs["app_cfg"].file.as_deref(),
            Some("./app.json")
        );
        assert_eq!(
            index.top_secrets["db_pass"].file.as_deref(),
            Some("./secret.txt")
        );
        let api = index.service("api").unwrap();
        assert_eq!(api.networks, ["frontend", "backend"]);
        assert_eq!(
            api.depends_on,
            [("db".to_owned(), Some("service_healthy".to_owned()))]
        );
        assert_eq!(api.configs, ["app_cfg"]);
        assert_eq!(api.secrets, ["db_pass"]);
        assert_eq!(api.volumes[0].kind, VolumeMountKind::Bind);
        assert_eq!(api.volumes[0].mode.as_deref(), Some("ro"));
        assert_eq!(api.volumes[1].kind, VolumeMountKind::Named);
        assert_eq!(api.volumes[1].source.as_deref(), Some("data"));
        let db = index.service("db").unwrap();
        assert!(db.has_healthcheck);
        assert_eq!(db.networks, ["backend"]);
    }

    #[test]
    fn sequence_ranges_healthcheck_disable_and_depends_on_work_with_crlf() {
        let source = "services:\r\n  api:\r\n    ports: [\"8080:80\", 9090]\r\n    depends_on:\r\n      db:\r\n        condition: service_healthy\r\n  worker:\r\n    ports:\r\n      - \"8081:81\" # comment\r\n      - 9091\r\n    healthcheck:\r\n      disable: true\r\n  db:\r\n    healthcheck:\r\n      test: [\"CMD\", \"true\"]\r\n";
        let project = parse(source);
        let api = &project.services[0];
        let api_ports = api.ports.as_ref().unwrap();
        assert_eq!(api_ports.entry_ranges.len(), 2);
        assert_eq!(&source[api_ports.entry_ranges[0].clone()], "\"8080:80\"");
        assert_eq!(&source[api_ports.entry_ranges[1].clone()], "9090");
        assert_eq!(api.depends_on.len(), 1);
        assert_eq!(api.depends_on[0].target, "db");
        let (cond, cond_range) = api.depends_on[0].condition.as_ref().unwrap();
        assert_eq!(cond, "service_healthy");
        assert_eq!(&source[cond_range.clone()], "service_healthy");

        let worker = &project.services[1];
        let worker_ports = worker.ports.as_ref().unwrap();
        assert_eq!(&source[worker_ports.entry_ranges[0].clone()], "\"8081:81\"");
        assert_eq!(&source[worker_ports.entry_ranges[1].clone()], "9091");
        assert!(!worker.has_healthcheck);
        assert!(worker.healthcheck_disabled);

        let db = &project.services[2];
        assert!(db.has_healthcheck);
        assert!(!db.healthcheck_disabled);
    }
}
