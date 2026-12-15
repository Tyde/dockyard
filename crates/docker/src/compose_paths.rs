use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use dockyard_core::{BackendError, ResourceId, ResourceKind, ResourceSnapshot};

const CONFIG_FILES: &str = "com.docker.compose.project.config_files";
const WORKING_DIR: &str = "com.docker.compose.project.working_dir";
const MAX_PATHS: usize = 12;
const MAX_PATH_BYTES: usize = 4096;

pub(super) struct Discovered {
    pub paths: Vec<String>,
    pub workdir: String,
}

pub(super) fn discover(
    project: &ResourceId,
    inventory: &HashMap<ResourceId, ResourceSnapshot>,
) -> Result<Vec<String>, BackendError> {
    discover_project(project, inventory).map(|d| d.paths)
}

pub(super) fn discover_project(
    project: &ResourceId,
    inventory: &HashMap<ResourceId, ResourceSnapshot>,
) -> Result<Discovered, BackendError> {
    if project.kind != ResourceKind::ComposeProject {
        return Err(BackendError::Failed(format!(
            "expected a Compose project resource, got {:?}",
            project.kind
        )));
    }
    if !inventory.contains_key(project) {
        return Err(BackendError::NotFound(project.clone()));
    }

    let mut relevant = Vec::new();
    for snapshot in inventory.values() {
        if snapshot.id.backend != project.backend
            || !matches!(
                snapshot.id.kind,
                ResourceKind::ComposeService | ResourceKind::Container
            )
        {
            continue;
        }
        if belongs_to_project(snapshot, project, inventory) {
            relevant.push(snapshot);
        }
    }

    let mut candidates = Vec::new();
    let mut workdirs = Vec::new();
    for snapshot in relevant {
        let workdir = snapshot
            .labels
            .get(WORKING_DIR)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        if let Some(dir) = workdir {
            validate_workdir(dir)?;
            workdirs.push(dir.to_owned());
        }
        if let Some(raw) = snapshot
            .labels
            .get(CONFIG_FILES)
            .filter(|s| !s.trim().is_empty())
        {
            candidates.push(parse_list(raw, workdir)?);
        }
    }
    let Some(paths) = candidates.first() else {
        return Err(BackendError::Failed(format!(
            "Compose project {} has no {CONFIG_FILES} label on its services or containers",
            project.key
        )));
    };
    if candidates.iter().skip(1).any(|other| other != paths) {
        return Err(BackendError::Failed(format!(
            "Compose project {} has conflicting {CONFIG_FILES} labels",
            project.key
        )));
    }
    let workdir = match workdirs.first() {
        Some(dir) => {
            if workdirs.iter().skip(1).any(|other| other != dir) {
                return Err(BackendError::Failed(format!(
                    "Compose project {} has conflicting {WORKING_DIR} labels",
                    project.key
                )));
            }
            dir.clone()
        }
        None => Path::new(&paths[0])
            .parent()
            .filter(|p| p.is_absolute())
            .map(|p| p.to_string_lossy().into_owned())
            .ok_or_else(|| {
                BackendError::Failed(format!(
                    "Compose project {} has no {WORKING_DIR} label",
                    project.key
                ))
            })?,
    };
    Ok(Discovered {
        paths: paths.clone(),
        workdir,
    })
}

fn belongs_to_project(
    snapshot: &ResourceSnapshot,
    project: &ResourceId,
    inventory: &HashMap<ResourceId, ResourceSnapshot>,
) -> bool {
    let mut parent = snapshot.parent.as_ref();
    let mut visited = HashSet::new();
    while let Some(id) = parent {
        if !visited.insert(id) || id.backend != project.backend {
            return false;
        }
        if id == project {
            return true;
        }
        parent = inventory.get(id).and_then(|row| row.parent.as_ref());
    }
    false
}

fn validate_workdir(dir: &str) -> Result<(), BackendError> {
    if dir.len() > MAX_PATH_BYTES {
        return Err(invalid("working directory exceeds 4096 bytes"));
    }
    if dir.chars().any(char::is_control)
        || !Path::new(dir).is_absolute()
        || has_parent_traversal(Path::new(dir))
    {
        return Err(invalid(
            "working directory must be an absolute path without traversal",
        ));
    }
    Ok(())
}

fn parse_list(raw: &str, working_dir: Option<&str>) -> Result<Vec<String>, BackendError> {
    if raw.chars().any(char::is_control) {
        return Err(invalid("contains a control character"));
    }
    let mut paths = Vec::new();
    for item in raw.split(',') {
        let item = item.trim();
        let item = strip_wrapping_quotes(item);
        if item.is_empty() {
            return Err(invalid("contains an empty path"));
        }
        if item.len() > MAX_PATH_BYTES {
            return Err(invalid("path exceeds 4096 bytes"));
        }
        let path = Path::new(item);
        if has_parent_traversal(path) {
            return Err(invalid("path contains traversal"));
        }
        if !matches!(
            path.extension()
                .and_then(|ext| ext.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("yml" | "yaml")
        ) {
            return Err(invalid("path must have a .yml or .yaml extension"));
        }
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else {
            let dir = working_dir.ok_or_else(|| {
                invalid(&format!(
                    "relative path {item:?} has no {WORKING_DIR} label"
                ))
            })?;
            validate_workdir(dir)?;
            PathBuf::from(dir).join(path)
        };
        let resolved = resolved.to_string_lossy().into_owned();
        if resolved.len() > MAX_PATH_BYTES {
            return Err(invalid("resolved path exceeds 4096 bytes"));
        }
        if !paths.contains(&resolved) {
            paths.push(resolved);
            if paths.len() > MAX_PATHS {
                return Err(invalid("contains more than 12 paths"));
            }
        }
    }
    Ok(paths)
}

fn has_parent_traversal(path: &Path) -> bool {
    path.components()
        .any(|component| component == Component::ParentDir)
}

fn strip_wrapping_quotes(value: &str) -> &str {
    if value.len() >= 2 {
        let bytes = value.as_bytes();
        if (bytes[0] == b'\'' && bytes[value.len() - 1] == b'\'')
            || (bytes[0] == b'"' && bytes[value.len() - 1] == b'"')
        {
            return &value[1..value.len() - 1];
        }
    }
    value
}

fn invalid(reason: &str) -> BackendError {
    BackendError::Failed(format!("invalid Compose config file labels: {reason}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{BackendId, Health};
    use std::collections::BTreeMap;

    fn id(kind: ResourceKind, key: &str) -> ResourceId {
        ResourceId::new(&BackendId("docker:local".into()), kind, key)
    }

    fn row(
        id: ResourceId,
        parent: Option<ResourceId>,
        labels: &[(&str, &str)],
    ) -> ResourceSnapshot {
        ResourceSnapshot {
            id,
            parent,
            name: "row".into(),
            health: Health::Unknown,
            labels: labels
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect::<BTreeMap<_, _>>(),
            detail: serde_json::Value::Null,
        }
    }

    fn fixture(raw: &str, workdir: &str) -> (ResourceId, HashMap<ResourceId, ResourceSnapshot>) {
        let project = id(ResourceKind::ComposeProject, "demo");
        let service = id(ResourceKind::ComposeService, "demo/web");
        let container = id(ResourceKind::Container, "abc");
        let mut inventory = HashMap::new();
        inventory.insert(project.clone(), row(project.clone(), None, &[]));
        inventory.insert(
            service.clone(),
            row(
                service.clone(),
                Some(project.clone()),
                &[(CONFIG_FILES, raw), (WORKING_DIR, workdir)],
            ),
        );
        inventory.insert(container.clone(), row(container, Some(service), &[]));
        (project, inventory)
    }

    #[test]
    fn resolves_ordered_paths_with_spaces_and_quotes_and_deduplicates() {
        let (project, inventory) = fixture(
            "'compose file.yml',override.yaml,compose file.yml",
            "/work/app",
        );
        assert_eq!(
            discover(&project, &inventory).unwrap(),
            ["/work/app/compose file.yml", "/work/app/override.yaml"]
        );
    }

    #[test]
    fn ignores_other_backend_tree_and_requires_labels() {
        let (project, mut inventory) = fixture("", "/work");
        let foreign = ResourceId::new(
            &BackendId("docker:remote".into()),
            ResourceKind::ComposeService,
            "demo/web",
        );
        inventory.insert(
            foreign.clone(),
            row(
                foreign,
                Some(project.clone()),
                &[(CONFIG_FILES, "remote.yaml")],
            ),
        );
        assert!(
            discover(&project, &inventory)
                .unwrap_err()
                .to_string()
                .contains(CONFIG_FILES)
        );
    }

    #[test]
    fn rejects_conflicts_and_invalid_paths() {
        let (project, mut inventory) = fixture("compose.yaml", "/work");
        let service = id(ResourceKind::ComposeService, "demo/api");
        inventory.insert(
            service.clone(),
            row(
                service,
                Some(project.clone()),
                &[(CONFIG_FILES, "other.yaml"), (WORKING_DIR, "/work")],
            ),
        );
        assert!(
            discover(&project, &inventory)
                .unwrap_err()
                .to_string()
                .contains("conflicting")
        );
        for bad in ["../escape.yaml", "file.json", "bad\nname.yaml"] {
            let (project, inventory) = fixture(bad, "/work");
            assert!(discover(&project, &inventory).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn validates_project_and_path_count() {
        let (project, inventory) = fixture("compose.yaml", "/work");
        assert!(discover(&id(ResourceKind::Container, "abc"), &inventory).is_err());
        let (_, inventory) = fixture(
            "a.yaml,b.yaml,c.yaml,d.yaml,e.yaml,f.yaml,g.yaml,h.yaml,i.yaml,j.yaml,k.yaml,l.yaml,m.yaml",
            "/work",
        );
        assert!(discover(&project, &inventory).is_err());
        let missing = id(ResourceKind::ComposeProject, "missing");
        assert!(matches!(
            discover(&missing, &inventory),
            Err(BackendError::NotFound(_))
        ));
    }

    #[test]
    fn discover_project_resolves_workdir_and_rejects_conflicts() {
        let (project, inventory) = fixture("/stacks/demo/compose.yaml", "");
        let d = discover_project(&project, &inventory).unwrap();
        assert_eq!(d.paths, ["/stacks/demo/compose.yaml"]);
        assert_eq!(d.workdir, "/stacks/demo");

        let (project, mut inventory) = fixture("compose.yaml", "/work/a");
        let d = discover_project(&project, &inventory).unwrap();
        assert_eq!(d.workdir, "/work/a");

        let other = id(ResourceKind::ComposeService, "demo/db");
        inventory.insert(
            other.clone(),
            row(
                other,
                Some(project.clone()),
                &[(CONFIG_FILES, "compose.yaml"), (WORKING_DIR, "/work/b")],
            ),
        );
        assert!(discover_project(&project, &inventory).is_err());
    }
}
