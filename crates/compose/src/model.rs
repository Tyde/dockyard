//! Index the editor's YAML mappings in source order. Ambiguous keys have no link.
use dockyard_editor::{Document, Mapping};
use std::{collections::HashMap, ops::Range};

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
    /// Behind a profile or scaled to zero, so Compose may not create it.
    pub optional: bool,
}

pub(crate) struct Ports {
    pub line: usize,
    /// Short-syntax scalars, or `None` for long syntax and other forms.
    pub entries: Option<Vec<String>>,
}

const FIELDS: [&str; 6] = [
    "mem_limit",
    "image",
    "restart",
    "ports",
    "profiles",
    "scale",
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
                    [root, key, field, _] if root == "services" && field == "ports" => {
                        nested_ports.insert(key.as_str());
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
                    let ports = field(key, "ports").map(|m| Ports {
                        line: m.line,
                        entries: (!nested_ports.contains(key.as_str()))
                            .then(|| sequence_scalars(doc.source, m.line))
                            .flatten(),
                    });
                    services.push(Service {
                        name: key.clone(),
                        line,
                        memory_limit: value(key, "mem_limit"),
                        image: value(key, "image"),
                        restart: value(key, "restart"),
                        ports,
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

fn scalar<'a>(source: &'a str, mapping: &Mapping) -> Option<&'a str> {
    source
        .get(mapping.value.clone()?)
        .map(|s| s.trim_matches(['\'', '"']))
}

fn strip_comment(text: &str) -> &str {
    match text.find(" #") {
        Some(index) => &text[..index],
        None if text.trim_start().starts_with('#') => "",
        None => text,
    }
    .trim()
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

/// Scalars of a flow (`[a, b]`) or block (`- a`) sequence under the key on
/// `line`. Returns `None` for nested mappings, multi-line flows or other forms.
fn sequence_scalars(source: &str, line: usize) -> Option<Vec<String>> {
    let mut lines = source[line_start(source, line)?..].lines();
    let first = lines.next()?;
    let indent = first.len() - first.trim_start().len();
    let rest = strip_comment(first.split_once(':')?.1);
    if let Some(inner) = rest.strip_prefix('[') {
        let inner = inner.strip_suffix(']')?.trim();
        if inner.is_empty() {
            return Some(Vec::new());
        }
        return inner
            .split(',')
            .map(|item| {
                let item = item.trim();
                (!item.is_empty() && !item.contains(": ")).then(|| item.to_owned())
            })
            .collect();
    }
    if !rest.is_empty() {
        return None;
    }
    let mut items = Vec::new();
    for text in lines {
        let body = strip_comment(text);
        if body.is_empty() {
            continue;
        }
        let item_indent = text.len() - text.trim_start().len();
        if item_indent < indent || (item_indent == indent && !body.starts_with('-')) {
            break;
        }
        let item = body.strip_prefix('-')?.trim();
        if item.is_empty() || item.contains(": ") || item.ends_with(':') || item.starts_with('{') {
            return None;
        }
        items.push(item.to_owned());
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
}
