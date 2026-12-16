//! Framework-neutral hover tooltip data model and async image version lookup contract.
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
}

impl ImageQuery {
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
            note: Some("Checking registry for newer tags…".into()),
        }
    }
}

pub type ImageLookupFuture = Pin<Box<dyn Future<Output = ImageUpdateInfo> + Send>>;
pub type ImageLookupFn = Arc<dyn Fn(String) -> ImageLookupFuture + Send + Sync>;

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
        };
        assert_eq!(plain.replacement_for_tag("7.4.3"), "redis:7.4.3");

        let untagged = ImageQuery {
            image_ref: "nginx".into(),
            value_range: 0..5,
            quote: None,
            editable: true,
            env_target: None,
        };
        assert_eq!(untagged.replacement_for_tag("1.27.3"), "nginx:1.27.3");

        let custom_port_untagged = ImageQuery {
            image_ref: "localhost:5000/shop/api".into(),
            value_range: 0..23,
            quote: Some('"'),
            editable: true,
            env_target: None,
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
        };
        assert_eq!(env_tag_only.env_value_for_tag("v1.4.0"), "v1.4.0");
    }
}
