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
}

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
            let mut limits = HashMap::new();
            for mapping in doc.mappings {
                match mapping.path.as_slice() {
                    [root, key] if root == "services" => {
                        lines
                            .entry(key)
                            .and_modify(|line| *line = None)
                            .or_insert(Some(mapping.line));
                    }
                    [root, key, field] if root == "services" && field == "mem_limit" => {
                        limits
                            .entry(key)
                            .and_modify(|value| *value = None)
                            .or_insert_with(|| mapping.value.clone());
                    }
                    _ => {}
                }
            }
            for mapping in doc.mappings {
                if let [root, key] = mapping.path.as_slice()
                    && root == "services"
                    && let Some(Some(line)) = lines.remove(key)
                {
                    services.push(Service {
                        name: key.clone(),
                        line,
                        memory_limit: limits.remove(key).flatten(),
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
}
