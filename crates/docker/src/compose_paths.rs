use std::collections::{HashMap, HashSet};

use dockyard_core::{BackendError, ResourceId, ResourceKind, ResourceSnapshot};

const CONFIG_FILES: &str = "com.docker.compose.project.config_files";
const ENVIRONMENT_FILES: &str = "com.docker.compose.project.environment_file";
const WORKING_DIR: &str = "com.docker.compose.project.working_dir";
const MAX_PATHS: usize = 12;
const MAX_PATH_BYTES: usize = 4096;

pub(super) struct Discovered {
    pub paths: Vec<String>,
    pub workdir: String,
    pub env_files: Vec<String>,
}

#[cfg(test)]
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
    let mut env_candidates = Vec::new();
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
        if let Some(raw) = snapshot
            .labels
            .get(ENVIRONMENT_FILES)
            .filter(|s| !s.trim().is_empty())
        {
            env_candidates.push((raw.as_str(), workdir));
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
        None => posix_parent(&paths[0])
            .filter(|p| is_posix_absolute(p))
            .map(str::to_owned)
            .ok_or_else(|| {
                BackendError::Failed(format!(
                    "Compose project {} has no {WORKING_DIR} label",
                    project.key
                ))
            })?,
    };
    let mut env_files = Vec::new();
    for (raw, label_dir) in env_candidates {
        let base_dir = label_dir.unwrap_or(workdir.as_str());
        for resolved in parse_env_label_list(raw, base_dir, &workdir) {
            if !env_files.contains(&resolved) && env_files.len() < MAX_PATHS {
                env_files.push(resolved);
            }
        }
    }
    Ok(Discovered {
        paths: paths.clone(),
        workdir,
        env_files,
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
    if dir.chars().any(char::is_control) || !is_posix_absolute(dir) || has_parent_traversal(dir) {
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
        if has_parent_traversal(item) {
            return Err(invalid("path contains traversal"));
        }
        if !matches!(
            posix_extension(item)
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("yml" | "yaml")
        ) {
            return Err(invalid("path must have a .yml or .yaml extension"));
        }
        let resolved = if is_posix_absolute(item) {
            item.to_owned()
        } else {
            let dir = working_dir.ok_or_else(|| {
                invalid(&format!(
                    "relative path {item:?} has no {WORKING_DIR} label"
                ))
            })?;
            validate_workdir(dir)?;
            posix_join(dir, item)
        };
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

pub(super) fn is_allowed_env_path(path: &str, workdir: &str) -> bool {
    if path.is_empty() || path.len() > MAX_PATH_BYTES || path.chars().any(char::is_control) {
        return false;
    }
    if !is_posix_absolute(path)
        || !is_posix_absolute(workdir)
        || has_parent_traversal(path)
        || has_parent_traversal(workdir)
    {
        return false;
    }
    let p = normalize_posix(path);
    let w = normalize_posix(workdir);
    if w == "/" {
        p != "/"
    } else {
        p.strip_prefix(&w)
            .is_some_and(|rest| rest.starts_with('/') && rest.len() > 1)
    }
}

fn resolve_env_ref(raw: &str, base_dir: &str, workdir: &str) -> Option<String> {
    let item = strip_wrapping_quotes(raw.trim()).trim();
    if item.is_empty()
        || item.len() > MAX_PATH_BYTES
        || item.chars().any(char::is_control)
        || item.contains("${")
    {
        return None;
    }
    if has_parent_traversal(item) {
        return None;
    }
    let resolved = if is_posix_absolute(item) {
        normalize_posix(item)
    } else {
        normalize_posix(&posix_join(base_dir, item))
    };
    is_allowed_env_path(&resolved, workdir).then_some(resolved)
}

fn parse_env_label_list(raw: &str, base_dir: &str, workdir: &str) -> Vec<String> {
    if raw.chars().any(char::is_control) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for item in raw.split(',') {
        if let Some(resolved) = resolve_env_ref(item, base_dir, workdir)
            && !out.contains(&resolved)
        {
            out.push(resolved);
            if out.len() >= MAX_PATHS {
                break;
            }
        }
    }
    out
}

/// Extract validated `env_file:` paths from Compose YAML relative to `yaml_path`'s directory.
pub(super) fn extract_env_file_refs(yaml: &str, yaml_path: &str, workdir: &str) -> Vec<String> {
    let base_dir = posix_parent(yaml_path)
        .filter(|p| !p.is_empty())
        .unwrap_or(workdir);
    let mut out = Vec::new();
    let mut push_ref = |raw: &str| {
        if out.len() < MAX_PATHS
            && let Some(resolved) = resolve_env_ref(raw, base_dir, workdir)
            && !out.contains(&resolved)
        {
            out.push(resolved);
        }
    };

    let mut env_indent: Option<usize> = None;
    for raw_line in yaml.lines() {
        let trimmed = raw_line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw_line.len() - trimmed.len();
        let code = strip_inline_comment(trimmed).trim_end();
        if code.is_empty() {
            continue;
        }

        if let Some(parent_indent) = env_indent {
            let is_seq_at_same_indent = indent == parent_indent && code.starts_with('-');
            if indent < parent_indent || (indent == parent_indent && !is_seq_at_same_indent) {
                env_indent = None;
            } else {
                if let Some(rest) = code.strip_prefix('-') {
                    let item = rest.trim();
                    if let Some(path_val) = item.strip_prefix("path:") {
                        push_ref(path_val);
                    } else if !item.is_empty() && !item.contains(':') {
                        push_ref(item);
                    }
                } else if let Some(path_val) = code.strip_prefix("path:") {
                    push_ref(path_val);
                }
                continue;
            }
        }

        if let Some(after) = code.strip_prefix("env_file:") {
            let val = after.trim();
            if val.is_empty() {
                env_indent = Some(indent);
            } else if let Some(flow) = val.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                for item in flow.split(',') {
                    push_ref(item);
                }
            } else {
                push_ref(val);
            }
        }
    }

    out
}

fn strip_inline_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    for (i, &b) in bytes.iter().enumerate() {
        if in_double {
            if b == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            continue;
        }
        match b {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b'#' if i > 0 && bytes[i - 1].is_ascii_whitespace() => return &line[..i],
            _ => {}
        }
    }
    line
}

fn is_posix_absolute(path: &str) -> bool {
    path.starts_with('/')
}

fn has_parent_traversal(path: &str) -> bool {
    path.split('/').any(|segment| segment == "..")
}

fn posix_parent(path: &str) -> Option<&str> {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let (parent, _) = trimmed.rsplit_once('/')?;
    if parent.is_empty() {
        Some("/")
    } else {
        Some(parent)
    }
}

fn posix_extension(path: &str) -> Option<&str> {
    let file_name = path.rsplit('/').next()?;
    let (stem, ext) = file_name.rsplit_once('.')?;
    (!stem.is_empty()).then_some(ext)
}

fn posix_join(base: &str, rel: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.is_empty() {
        format!("/{rel}")
    } else {
        format!("{base}/{rel}")
    }
}

fn normalize_posix(path: &str) -> String {
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .collect();
    format!("/{}", segments.join("/"))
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

    #[test]
    fn extracts_and_validates_env_files_from_labels_and_compose_yaml() {
        let (mut project, mut inventory) = fixture("compose.yaml", "/stacks/affine");
        let svc = id(ResourceKind::ComposeService, "demo/web");
        inventory
            .get_mut(&svc)
            .unwrap()
            .labels
            .insert(ENVIRONMENT_FILES.into(), ".env, ../outside.env".into());
        let d = discover_project(&project, &inventory).unwrap();
        assert_eq!(d.env_files, ["/stacks/affine/.env"]);

        let yaml = "\
services:
  app:
    env_file: stack.env
  worker:
    env_file:
      - .env
      - path: ./config/extra.env
        required: false
      - ../escape.env
      - ${DYNAMIC_ENV}
  cron:
    env_file: [\"one.env\", 'two.env']
";
        let refs = extract_env_file_refs(yaml, "/stacks/affine/compose.yaml", "/stacks/affine");
        assert_eq!(
            refs,
            [
                "/stacks/affine/stack.env",
                "/stacks/affine/.env",
                "/stacks/affine/config/extra.env",
                "/stacks/affine/one.env",
                "/stacks/affine/two.env",
            ]
        );
        assert!(is_allowed_env_path("/stacks/affine/.env", "/stacks/affine"));
        assert!(!is_allowed_env_path("/stacks/affine", "/stacks/affine"));
        assert!(!is_allowed_env_path(
            "/stacks/affine/../secret/.env",
            "/stacks/affine"
        ));
        assert!(!is_allowed_env_path("/etc/passwd", "/stacks/affine"));
        let _ = &mut project;
    }
}
