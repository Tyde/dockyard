//! Framework-neutral hover tooltip data model and async image version lookup contract.
use dockyard_core::{ResourceKind, ResourceSnapshot, Store};
use std::collections::BTreeSet;
use std::future::Future;
use std::ops::Range;
use std::pin::Pin;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoverSeverity {
    Info,
    Ok,
    Warn,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverField {
    pub label: String,
    pub value: String,
    pub monospace: bool,
    pub tone: Option<HoverSeverity>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverListItem {
    pub label: String,
    pub detail: Option<String>,
    pub tone: Option<HoverSeverity>,
    pub jump_line: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoverSection {
    Description(String),
    Fields {
        title: Option<String>,
        items: Vec<HoverField>,
    },
    List {
        title: String,
        items: Vec<HoverListItem>,
    },
    Notice {
        severity: HoverSeverity,
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoverAction {
    Inspect {
        label: String,
        target: dockyard_core::ResourceId,
    },
    JumpLine {
        label: String,
        line: usize,
    },
    Copy {
        label: String,
        value: String,
    },
    Replace {
        label: String,
        range: Range<usize>,
        replacement: String,
    },
    OpenFile {
        label: String,
        path: String,
        line: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionMatchKind {
    ExactDigest,
    ImageLabel,
    BuildDate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosestVersion {
    pub tag: String,
    pub kind: VersionMatchKind,
    pub reason: String,
    pub previous: Option<String>,
    pub next: Option<String>,
    pub image_created: Option<String>,
    pub revision: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalImageContext {
    pub repo_digests: Vec<String>,
    pub image_id: Option<String>,
    pub local_tags: Vec<String>,
    pub created: Option<String>,
    pub version_label: Option<String>,
    pub revision: Option<String>,
}

impl LocalImageContext {
    pub fn is_empty(&self) -> bool {
        self.repo_digests.is_empty()
            && self.image_id.is_none()
            && self.local_tags.is_empty()
            && self.created.is_none()
            && self.version_label.is_none()
            && self.revision.is_none()
    }

    pub fn cache_fingerprint(&self) -> String {
        let mut digests = self.repo_digests.clone();
        digests.sort();
        digests.dedup();
        let mut tags = self.local_tags.clone();
        tags.sort();
        tags.dedup();
        format!(
            "id={};digests={};created={};ver={};tags={}",
            self.image_id.as_deref().unwrap_or(""),
            digests.join(","),
            self.created.as_deref().unwrap_or(""),
            self.version_label.as_deref().unwrap_or(""),
            tags.join(","),
        )
    }
}

pub fn image_cache_key(image_ref: &str, local_context: Option<&LocalImageContext>) -> String {
    match local_context {
        Some(ctx) if !ctx.is_empty() => format!("{image_ref}|{}", ctx.cache_fingerprint()),
        _ => image_ref.to_owned(),
    }
}

pub fn local_image_context_for_container(
    store: &Store,
    container: &ResourceSnapshot,
) -> LocalImageContext {
    let image_id = container.detail["image_digest"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let local_img = image_id.as_deref().and_then(|cid| {
        store
            .by_kind(&container.id.backend, ResourceKind::Image)
            .into_iter()
            .filter_map(|id| store.get(&id))
            .find(|img| digests_match(&img.id.key, cid))
    });

    let mut repo_digests_set = BTreeSet::new();
    if let Some(img) = &local_img {
        for raw in img.detail["repo_digests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
        {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let digest = trimmed.split_once('@').map_or(trimmed, |(_, d)| d).trim();
            if !digest.is_empty() {
                repo_digests_set.insert(digest.to_ascii_lowercase());
            }
        }
    }

    let target_repo = container.detail["image"]
        .as_str()
        .and_then(normalize_repo_for_match);
    let mut local_tags_set = BTreeSet::new();
    if let (Some(img), Some(want_repo)) = (&local_img, &target_repo) {
        let mut refs: Vec<&str> = img.detail["repo_tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .collect();
        if refs.is_empty() {
            if let Some(t) = img.detail["tag"].as_str() {
                refs.push(t);
            } else if !img.name.is_empty() {
                refs.push(&img.name);
            }
        }
        for r in refs {
            let trimmed = r.trim();
            if trimmed.is_empty() || trimmed == "<none>:<none>" || trimmed == "<none>" {
                continue;
            }
            if let Some((repo, tag)) = split_repo_tag_for_match(trimmed)
                && repo == *want_repo
            {
                let tag = tag.unwrap_or("latest");
                if !tag.eq_ignore_ascii_case("latest") && tag != "<none>" {
                    local_tags_set.insert(tag.to_owned());
                }
            }
        }
    }

    let label_lookup = |keys: &[&str]| -> Option<String> {
        for key in keys {
            if let Some(v) = container
                .labels
                .get(*key)
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(v.to_owned());
            }
        }
        if let Some(img) = &local_img {
            for key in keys {
                if let Some(v) = img
                    .labels
                    .get(*key)
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(v.to_owned());
                }
            }
        }
        None
    };

    let version_label = label_lookup(&[
        "org.opencontainers.image.version",
        "org.label-schema.version",
    ]);
    let revision = label_lookup(&[
        "org.opencontainers.image.revision",
        "org.label-schema.vcs-ref",
    ]);
    let created = label_lookup(&[
        "org.opencontainers.image.created",
        "org.label-schema.build-date",
    ])
    .or_else(|| {
        local_img.as_ref().and_then(|img| {
            let raw = &img.detail["created"];
            if let Some(secs) = raw.as_i64().filter(|&s| s > 0) {
                jiff::Timestamp::from_second(secs)
                    .ok()
                    .map(|ts| ts.to_string())
            } else {
                raw.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .and_then(|s| s.parse::<jiff::Timestamp>().ok())
                    .map(|ts| ts.to_string())
            }
        })
    });

    LocalImageContext {
        repo_digests: repo_digests_set.into_iter().collect(),
        image_id,
        local_tags: local_tags_set.into_iter().collect(),
        created,
        version_label,
        revision,
    }
}

fn digests_match(a: &str, b: &str) -> bool {
    let Some(a) = a
        .trim()
        .strip_prefix("sha256:")
        .map(str::to_ascii_lowercase)
    else {
        return false;
    };
    let Some(b) = b
        .trim()
        .strip_prefix("sha256:")
        .map(str::to_ascii_lowercase)
    else {
        return false;
    };
    if a == b {
        return true;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    short.len() >= 12 && long.starts_with(&short)
}

fn split_repo_tag_for_match(raw: &str) -> Option<(String, Option<&str>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("sha256:") {
        return None;
    }
    let without_digest = trimmed.split_once('@').map_or(trimmed, |(a, _)| a);
    let last_slash = without_digest.rfind('/');
    let last_colon = without_digest.rfind(':');
    let (repo_part, tag) = match (last_slash, last_colon) {
        (Some(s), Some(c)) if c > s => (&without_digest[..c], Some(&without_digest[c + 1..])),
        (None, Some(c)) => (&without_digest[..c], Some(&without_digest[c + 1..])),
        _ => (without_digest, None),
    };
    let normalized = normalize_repo_for_match(repo_part)?;
    Some((normalized, tag.filter(|t| !t.is_empty())))
}

fn normalize_repo_for_match(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains("${") {
        return None;
    }
    let without_digest = trimmed.split_once('@').map_or(trimmed, |(a, _)| a);
    let last_slash = without_digest.rfind('/');
    let last_colon = without_digest.rfind(':');
    let repo_part = match (last_slash, last_colon) {
        (Some(s), Some(c)) if c > s => &without_digest[..c],
        (None, Some(c)) => &without_digest[..c],
        _ => without_digest,
    };
    let mut r = repo_part;
    for prefix in [
        "docker.io/library/",
        "index.docker.io/library/",
        "registry-1.docker.io/library/",
        "docker.io/",
        "index.docker.io/",
        "registry-1.docker.io/",
        "library/",
    ] {
        if let Some(rest) = r.strip_prefix(prefix) {
            r = rest;
            break;
        }
    }
    (!r.is_empty()).then(|| r.to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvVarTarget {
    pub var_name: String,
    pub file: String,
    pub line: usize,
    /// True when the YAML scalar is `${VAR}` (whole image ref), false when `repo:${VAR}` (tag only).
    pub whole_image: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageQuery {
    /// Original reference in the Compose file (unquoted), e.g. `redis:7.4`,
    /// or the deployed container's image reference when the YAML value uses `${VAR}`.
    pub image_ref: String,
    /// Byte range of the scalar value in the source document.
    pub value_range: Range<usize>,
    /// Original quote character (`'` or `"`), if the YAML scalar was quoted.
    pub quote: Option<char>,
    /// False when the YAML value uses interpolation (`${VAR}`) so UI offers browsing/copying
    /// without overwriting the variable expression.
    pub editable: bool,
    /// Backing env-file variable when `image:` interpolates a single env var.
    pub env_target: Option<EnvVarTarget>,
    /// Local image metadata for the deployed container (used for `:latest` checks).
    pub local_context: Option<LocalImageContext>,
}

impl ImageQuery {
    pub fn cache_key(&self) -> String {
        image_cache_key(&self.image_ref, self.local_context.as_ref())
    }
    /// Build an unquoted `repo:new_tag` reference preserving registry and port.
    pub fn unquoted_ref_for_tag(&self, new_tag: &str) -> String {
        let base = self
            .image_ref
            .split_once('@')
            .map_or(self.image_ref.as_str(), |(before, _)| before);
        let slash = base.rfind('/');
        let colon = base.rfind(':');
        let repo = match (slash, colon) {
            (Some(s), Some(c)) if c > s => &base[..c],
            (None, Some(c)) => &base[..c],
            _ => base,
        };
        format!("{repo}:{new_tag}")
    }

    /// Build a YAML replacement scalar for `new_tag`, preserving registry, repository, and quotes.
    pub fn replacement_for_tag(&self, new_tag: &str) -> String {
        let updated = self.unquoted_ref_for_tag(new_tag);
        match self.quote {
            Some(q) => format!("{q}{updated}{q}"),
            None => updated,
        }
    }

    /// Value to write into the backing env var when `env_target` is present.
    pub fn env_value_for_tag(&self, new_tag: &str) -> String {
        if self.env_target.as_ref().is_some_and(|t| t.whole_image) {
            self.unquoted_ref_for_tag(new_tag)
        } else {
            new_tag.to_owned()
        }
    }

    pub fn can_apply(&self) -> bool {
        self.editable || self.env_target.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageUpdateStatus {
    Loading,
    UpToDate,
    UpdateAvailable,
    MutableTag,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagCategory {
    Current,
    Recommended,
    Newer,
    Stable,
    Prerelease,
    Channel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageTagEntry {
    pub tag: String,
    pub category: TagCategory,
    pub variant: Option<String>,
    pub major: Option<u64>,
    pub updated: Option<String>,
    pub size_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteTagStatus {
    pub tag: String,
    pub remote_digest: Option<String>,
    pub remote_updated: Option<String>,
    pub remote_version: Option<String>,
    pub update_available: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageUpdateInfo {
    pub status: ImageUpdateStatus,
    pub registry: String,
    pub repository: String,
    pub current_tag: String,
    /// Recommended newer tag on the same major/variant track, if any.
    pub recommended: Option<String>,
    /// Up to 5 strictly newer tags (recommended first, plus latest per newer minor/major).
    pub newer_versions: Vec<String>,
    pub all_tags: Vec<ImageTagEntry>,
    pub closest_version: Option<ClosestVersion>,
    pub remote_tag: Option<RemoteTagStatus>,
    pub note: Option<String>,
}

impl ImageUpdateInfo {
    pub fn loading(repository: impl Into<String>, current_tag: impl Into<String>) -> Self {
        Self {
            status: ImageUpdateStatus::Loading,
            registry: String::new(),
            repository: repository.into(),
            current_tag: current_tag.into(),
            recommended: None,
            newer_versions: Vec::new(),
            all_tags: Vec::new(),
            closest_version: None,
            remote_tag: None,
            note: Some("Checking registry for newer tags…".into()),
        }
    }
}

pub type ImageLookupFuture = Pin<Box<dyn Future<Output = ImageUpdateInfo> + Send>>;
pub type ImageLookupFn = Arc<dyn Fn(String) -> ImageLookupFuture + Send + Sync>;
pub type ImageContextLookupFn =
    Arc<dyn Fn(String, Option<LocalImageContext>) -> ImageLookupFuture + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverInfo {
    /// Byte range of the hovered YAML token (used for highlight & sticky identity).
    pub range: Range<usize>,
    /// Header title, usually monospace (`services.api`, `redis:7.4`, `networks.backend`).
    pub title: String,
    /// Right-aligned category badge (`Service`, `Image`, `Network`, `Volume`, `Spec`, ...).
    pub badge: String,
    /// Optional status pill alongside the title (e.g. `Healthy`, `Exited (137)`).
    pub status: Option<(String, HoverSeverity)>,
    pub sections: Vec<HoverSection>,
    pub actions: Vec<HoverAction>,
    pub image_query: Option<ImageQuery>,
    pub image_update: Option<ImageUpdateInfo>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_query_replacement_preserves_registry_port_and_quotes() {
        let plain = ImageQuery {
            image_ref: "redis:7.4".into(),
            value_range: 0..9,
            quote: None,
            editable: true,
            env_target: None,
            local_context: None,
        };
        assert_eq!(plain.replacement_for_tag("7.4.3"), "redis:7.4.3");

        let untagged = ImageQuery {
            image_ref: "nginx".into(),
            value_range: 0..5,
            quote: None,
            editable: true,
            env_target: None,
            local_context: None,
        };
        assert_eq!(untagged.replacement_for_tag("1.27.3"), "nginx:1.27.3");

        let custom_port_untagged = ImageQuery {
            image_ref: "localhost:5000/shop/api".into(),
            value_range: 0..23,
            quote: Some('"'),
            editable: true,
            env_target: None,
            local_context: None,
        };
        assert_eq!(
            custom_port_untagged.replacement_for_tag("1.15.0"),
            "\"localhost:5000/shop/api:1.15.0\""
        );

        let custom_port_tagged = ImageQuery {
            image_ref: "ghcr.io/org/app:v1.2.0".into(),
            value_range: 0..22,
            quote: Some('\''),
            editable: true,
            env_target: None,
            local_context: None,
        };
        assert_eq!(
            custom_port_tagged.replacement_for_tag("v1.3.1"),
            "'ghcr.io/org/app:v1.3.1'"
        );

        let with_digest = ImageQuery {
            image_ref: "postgres:16-alpine@sha256:abcdef".into(),
            value_range: 0..31,
            quote: None,
            editable: true,
            env_target: None,
            local_context: None,
        };
        assert_eq!(
            with_digest.replacement_for_tag("16.8-alpine"),
            "postgres:16.8-alpine"
        );

        let env_whole = ImageQuery {
            image_ref: "ghcr.io/bookorbit/bookorbit@sha256:1534bc".into(),
            value_range: 0..12,
            quote: None,
            editable: false,
            env_target: Some(EnvVarTarget {
                var_name: "APP_IMAGE".into(),
                file: "/stack/.env".into(),
                line: 2,
                whole_image: true,
            }),
            local_context: None,
        };
        assert!(env_whole.can_apply());
        assert_eq!(
            env_whole.env_value_for_tag("v1.4.0"),
            "ghcr.io/bookorbit/bookorbit:v1.4.0"
        );

        let env_tag_only = ImageQuery {
            image_ref: "ghcr.io/bookorbit/bookorbit:sha-1534bc".into(),
            value_range: 0..10,
            quote: None,
            editable: false,
            env_target: Some(EnvVarTarget {
                var_name: "APP_TAG".into(),
                file: "/stack/.env".into(),
                line: 3,
                whole_image: false,
            }),
            local_context: None,
        };
        assert_eq!(env_tag_only.env_value_for_tag("v1.4.0"), "v1.4.0");
    }

    #[test]
    fn builds_local_image_context_by_digest_and_computes_cache_key() {
        use dockyard_core::{BackendEvent, BackendId, Health, ResourceId};
        use std::collections::BTreeMap;

        let backend = BackendId("docker:local".into());
        let store = Store::new(Default::default());

        // Newer pulled :latest image on disk (should NOT be matched for container running old image).
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: ResourceId::new(&backend, ResourceKind::Image, "sha256:newlatest00001"),
            parent: None,
            name: "nginx:latest".into(),
            health: Health::Unknown,
            labels: BTreeMap::from([("org.opencontainers.image.version".into(), "1.27.4".into())]),
            detail: serde_json::json!({
                "repo_tags": ["nginx:latest", "nginx:1.27.4"],
                "repo_digests": ["nginx@sha256:newdigest"],
                "created": 1765500000i64,
            }),
        }));

        // Older image still running in container (matched by image_digest).
        let mut old_labels = BTreeMap::new();
        old_labels.insert("org.opencontainers.image.version".into(), "1.26.3".into());
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: ResourceId::new(&backend, ResourceKind::Image, "sha256:oldimage000011223344"),
            parent: None,
            name: "<none>:<none>".into(),
            health: Health::Unknown,
            labels: old_labels,
            detail: serde_json::json!({
                "repo_tags": ["docker.io/library/nginx:1.26.3", "nginx:latest", "<none>:<none>"],
                "repo_digests": ["nginx@sha256:OldDigest1234", "nginx@sha256:olddigest1234"],
                "created": 1764000000i64,
            }),
        }));

        let container = ResourceSnapshot {
            id: ResourceId::new(&backend, ResourceKind::Container, "c1"),
            parent: None,
            name: "web-1".into(),
            health: Health::Running,
            labels: BTreeMap::from([(
                "org.opencontainers.image.revision".into(),
                "deadbeef123".into(),
            )]),
            detail: serde_json::json!({
                "image": "nginx:latest",
                "image_digest": "sha256:oldimage00001",
            }),
        };

        let ctx = local_image_context_for_container(&store, &container);
        assert!(!ctx.is_empty());
        assert_eq!(ctx.image_id.as_deref(), Some("sha256:oldimage00001"));
        assert_eq!(ctx.repo_digests, vec!["sha256:olddigest1234"]);
        assert_eq!(ctx.local_tags, vec!["1.26.3"]);
        assert_eq!(ctx.version_label.as_deref(), Some("1.26.3"));
        assert_eq!(ctx.revision.as_deref(), Some("deadbeef123"));
        assert!(
            ctx.created
                .as_deref()
                .is_some_and(|c| c.starts_with("2025-") || c.contains('T'))
        );

        assert_eq!(image_cache_key("nginx:latest", None), "nginx:latest");
        assert_eq!(
            image_cache_key("nginx:latest", Some(&LocalImageContext::default())),
            "nginx:latest"
        );
        let k1 = image_cache_key("nginx:latest", Some(&ctx));
        assert!(k1.starts_with("nginx:latest|id=sha256:oldimage00001;"));

        let mut ctx2 = ctx.clone();
        ctx2.repo_digests = vec!["sha256:different".into()];
        assert_ne!(k1, image_cache_key("nginx:latest", Some(&ctx2)));
    }
}
