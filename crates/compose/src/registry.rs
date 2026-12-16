//! Container image reference parsing, version matching, and cached OCI/Docker Hub tag lookup.

use dockyard_editor::{
    ClosestVersion, ImageLookupFn, ImageTagEntry, ImageUpdateInfo, ImageUpdateStatus, TagCategory,
    VersionMatchKind,
};
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::body::Bytes;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::{Client, connect::HttpConnector};
use hyper_util::rt::TokioExecutor;
use parking_lot::RwLock;
use rustls_platform_verifier::BuilderVerifierExt;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const CACHE_TTL: Duration = Duration::from_secs(600);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const DOCKER_HUB_REGISTRY: &str = "registry-1.docker.io";
const MANIFEST_ACCEPT: &str = "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedImage {
    pub registry: String,
    pub repository: String,
    pub display_repo: String,
    pub tag: String,
    pub implicit_latest: bool,
    pub digest: Option<String>,
}

pub(crate) fn parse_image_ref(raw: &str) -> Option<ParsedImage> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) || trimmed.contains("${") {
        return None;
    }
    let (without_digest, digest) = match trimmed.split_once('@') {
        Some((before, d)) => (before, Some(d.to_owned())),
        None => (trimmed, None),
    };
    let last_slash = without_digest.rfind('/');
    let last_colon = without_digest.rfind(':');
    let (repo_part, explicit_tag) = match (last_slash, last_colon) {
        (Some(s), Some(c)) if c > s => (&without_digest[..c], Some(&without_digest[c + 1..])),
        (None, Some(c)) => (&without_digest[..c], Some(&without_digest[c + 1..])),
        _ => (without_digest, None),
    };
    if repo_part.is_empty() {
        return None;
    }
    let (registry, repository, display_repo) = match repo_part.split_once('/') {
        Some((first, rest))
            if (first.contains('.') || first.contains(':') || first == "localhost")
                && !rest.is_empty() =>
        {
            if matches!(
                first,
                "docker.io" | "index.docker.io" | "registry-1.docker.io"
            ) {
                let full_repo = if rest.contains('/') {
                    rest.to_owned()
                } else {
                    format!("library/{rest}")
                };
                let display = rest.strip_prefix("library/").unwrap_or(rest).to_owned();
                (DOCKER_HUB_REGISTRY.to_owned(), full_repo, display)
            } else {
                (first.to_owned(), rest.to_owned(), format!("{first}/{rest}"))
            }
        }
        _ => {
            let full_repo = if repo_part.contains('/') {
                repo_part.to_owned()
            } else {
                format!("library/{repo_part}")
            };
            (
                DOCKER_HUB_REGISTRY.to_owned(),
                full_repo,
                repo_part.to_owned(),
            )
        }
    };

    let (tag, implicit_latest) = match explicit_tag {
        Some(t) if !t.is_empty() => (t.to_owned(), false),
        _ if digest.is_some() => (String::new(), false),
        _ => ("latest".to_owned(), true),
    };

    Some(ParsedImage {
        registry,
        repository,
        display_repo,
        tag,
        implicit_latest,
        digest,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TagVersion {
    pub major: u64,
    pub minor: Option<u64>,
    pub patch: Option<u64>,
    pub suffix: String,
    pub is_prerelease: bool,
}

impl TagVersion {
    fn tuple(&self) -> (u64, u64, u64) {
        (self.major, self.minor.unwrap_or(0), self.patch.unwrap_or(0))
    }

    fn track(&self) -> (u64, u64) {
        (self.major, self.minor.unwrap_or(0))
    }
}

fn has_prerelease_marker(suffix: &str) -> bool {
    let lower = suffix.to_ascii_lowercase();
    const MARKERS: [&str; 9] = [
        "-rc",
        "-alpha",
        "-beta",
        "-dev",
        "-nightly",
        "-snapshot",
        "-canary",
        ".sig",
        ".att",
    ];
    MARKERS.iter().any(|m| lower.contains(m))
        || lower.ends_with("-debug")
        || lower.contains("-debug-")
}

pub(crate) fn parse_tag_version(tag: &str) -> Option<TagVersion> {
    let stripped = tag.strip_prefix('v').unwrap_or(tag);
    let first_non_ver = stripped
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(stripped.len());
    let num_part = &stripped[..first_non_ver];
    if num_part.is_empty() {
        return None;
    }
    let suffix = &stripped[first_non_ver..];
    // Reject tags like `20261215` (pure date stamps > 9999 without dots) unless minor is present,
    // or invalid trailing dots.
    if num_part.ends_with('.') || num_part.starts_with('.') || num_part.contains("..") {
        return None;
    }
    let parts: Vec<&str> = num_part.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let major: u64 = parts[0].parse().ok()?;
    if parts.len() == 1 && major > 9999 {
        return None;
    }
    let minor = parts.get(1).map(|p| p.parse::<u64>()).transpose().ok()?;
    let patch = parts.get(2).map(|p| p.parse::<u64>()).transpose().ok()?;
    Some(TagVersion {
        major,
        minor,
        patch,
        suffix: suffix.to_owned(),
        is_prerelease: has_prerelease_marker(suffix),
    })
}

#[derive(Clone, Debug, Default)]
struct RawTag {
    name: String,
    updated: Option<String>,
    size_bytes: Option<u64>,
    digest: Option<String>,
    child_digests: Vec<String>,
}

fn display_registry(parsed: &ParsedImage) -> String {
    if parsed.registry == DOCKER_HUB_REGISTRY {
        "docker.io".to_owned()
    } else {
        parsed.registry.clone()
    }
}

fn is_artifact_tag(tag: &str) -> bool {
    let lower = tag.to_ascii_lowercase();
    lower.ends_with(".sig") || lower.ends_with(".att") || lower.ends_with(".sbom")
}

#[cfg(test)]
pub(crate) fn evaluate_tags(
    parsed: &ParsedImage,
    tags: &[String],
    source_note: Option<String>,
) -> ImageUpdateInfo {
    let raw: Vec<RawTag> = tags
        .iter()
        .map(|t| RawTag {
            name: t.clone(),
            ..Default::default()
        })
        .collect();
    evaluate_tags_with_meta(parsed, &raw, source_note)
}

#[cfg(test)]
fn evaluate_tags_with_meta(
    parsed: &ParsedImage,
    raw_tags: &[RawTag],
    source_note: Option<String>,
) -> ImageUpdateInfo {
    evaluate_tags_with_closest(parsed, raw_tags, source_note, None)
}

fn evaluate_tags_with_closest(
    parsed: &ParsedImage,
    raw_tags: &[RawTag],
    source_note: Option<String>,
    closest: Option<ClosestVersion>,
) -> ImageUpdateInfo {
    let registry = display_registry(parsed);
    let tags: Vec<String> = raw_tags
        .iter()
        .filter(|t| !is_artifact_tag(&t.name))
        .map(|t| t.name.clone())
        .collect();

    if let Some(cv) = closest {
        let rec = cv.tag.clone();
        let rec_ver = parse_tag_version(&rec);
        let mut newer_versions = vec![rec.clone()];
        for candidate in [cv.previous.as_ref(), cv.next.as_ref()]
            .into_iter()
            .flatten()
        {
            if !newer_versions.contains(candidate) && newer_versions.len() < 5 {
                newer_versions.push(candidate.clone());
            }
        }
        let newest_stable = canonical_stable_tags(raw_tags)
            .into_iter()
            .next_back()
            .map(|(_, t)| t);
        if let Some(newest) = newest_stable
            && !newer_versions.contains(&newest)
            && newer_versions.len() < 5
        {
            newer_versions.push(newest);
        }

        let current_label = if !parsed.tag.is_empty() {
            parsed.tag.clone()
        } else {
            parsed
                .digest
                .as_deref()
                .map(|d| d.chars().take(19).collect())
                .unwrap_or_else(|| "@digest".into())
        };
        let all_tags = build_all_tags(
            raw_tags,
            &current_label,
            Some(rec.as_str()),
            rec_ver.as_ref(),
        );
        let has_newer = all_tags.iter().any(|t| t.category == TagCategory::Newer);
        let status = if cv.kind == VersionMatchKind::ExactDigest && !has_newer {
            ImageUpdateStatus::UpToDate
        } else {
            ImageUpdateStatus::UpdateAvailable
        };
        let note = Some(match source_note {
            Some(extra) => format!("{} ({extra}).", cv.reason),
            None => format!("{}.", cv.reason),
        });
        return ImageUpdateInfo {
            status,
            registry,
            repository: parsed.display_repo.clone(),
            current_tag: current_label,
            recommended: Some(rec),
            newer_versions,
            all_tags,
            closest_version: Some(cv),
            note,
        };
    }

    if parsed.tag.is_empty() && parsed.digest.is_some() {
        return ImageUpdateInfo {
            status: ImageUpdateStatus::UpToDate,
            registry,
            repository: parsed.display_repo.clone(),
            current_tag: "@digest".into(),
            recommended: None,
            newer_versions: Vec::new(),
            all_tags: build_all_tags(raw_tags, &parsed.tag, None, None),
            closest_version: None,
            note: Some("Pinned by immutable digest.".into()),
        };
    }

    if parsed.tag == "latest" {
        let mut by_track: BTreeMap<(u64, u64), (TagVersion, String)> = BTreeMap::new();
        for tag in &tags {
            let Some(ver) = parse_tag_version(tag) else {
                continue;
            };
            if ver.is_prerelease || !ver.suffix.is_empty() {
                continue;
            }
            let key = ver.track();
            match by_track.get(&key) {
                Some((existing, _)) if existing.tuple() >= ver.tuple() => {}
                _ => {
                    by_track.insert(key, (ver, tag.clone()));
                }
            }
        }
        let newer_versions: Vec<String> = by_track
            .into_values()
            .rev()
            .take(4)
            .map(|(_, tag)| tag)
            .collect();
        let note = if parsed.implicit_latest {
            "No tag specified (defaults to mutable :latest). Pin an explicit version for reproducible deploys."
        } else {
            "Using mutable :latest tag. Pin an explicit version tag for reproducible deploys."
        };
        return ImageUpdateInfo {
            status: ImageUpdateStatus::MutableTag,
            registry,
            repository: parsed.display_repo.clone(),
            current_tag: parsed.tag.clone(),
            recommended: None,
            newer_versions,
            all_tags: build_all_tags(raw_tags, &parsed.tag, None, None),
            closest_version: None,
            note: Some(match source_note {
                Some(extra) => format!("{note} ({extra})"),
                None => note.to_owned(),
            }),
        };
    }

    let Some(current_ver) = parse_tag_version(&parsed.tag) else {
        return ImageUpdateInfo {
            status: ImageUpdateStatus::UpToDate,
            registry,
            repository: parsed.display_repo.clone(),
            current_tag: parsed.tag.clone(),
            recommended: None,
            newer_versions: Vec::new(),
            all_tags: build_all_tags(raw_tags, &parsed.tag, None, None),
            closest_version: None,
            note: Some(format!(
                "Non-semver tag '{}'; automatic version comparison skipped.",
                parsed.tag
            )),
        };
    };

    let allow_prerelease = current_ver.is_prerelease;
    let mut candidates: Vec<(TagVersion, String)> = Vec::new();
    for tag in &tags {
        if tag == &parsed.tag {
            continue;
        }
        let Some(ver) = parse_tag_version(tag) else {
            continue;
        };
        if ver.suffix != current_ver.suffix {
            continue;
        }
        if ver.is_prerelease && !allow_prerelease {
            continue;
        }
        if ver.tuple() > current_ver.tuple() {
            candidates.push((ver, tag.clone()));
        }
    }

    if candidates.is_empty() {
        return ImageUpdateInfo {
            status: ImageUpdateStatus::UpToDate,
            registry,
            repository: parsed.display_repo.clone(),
            current_tag: parsed.tag.clone(),
            recommended: None,
            newer_versions: Vec::new(),
            all_tags: build_all_tags(raw_tags, &parsed.tag, None, Some(&current_ver)),
            closest_version: None,
            note: Some(match source_note {
                Some(extra) => format!("Newest matching tag in registry ({extra})."),
                None => "Matches newest matching tag seen in registry.".into(),
            }),
        };
    }

    candidates.sort_by(|(a, at), (b, bt)| b.tuple().cmp(&a.tuple()).then_with(|| bt.cmp(at)));

    let same_major = candidates
        .iter()
        .find(|(ver, _)| ver.major == current_ver.major)
        .map(|(_, tag)| tag.clone());
    let recommended = same_major.or_else(|| candidates.first().map(|(_, tag)| tag.clone()));

    let mut track_best: BTreeMap<(u64, u64), String> = BTreeMap::new();
    for (ver, tag) in &candidates {
        track_best.entry(ver.track()).or_insert_with(|| tag.clone());
    }

    let mut newer_versions = Vec::new();
    if let Some(rec) = &recommended {
        newer_versions.push(rec.clone());
    }
    for (_, tag) in track_best.into_iter().rev() {
        if newer_versions.len() >= 5 {
            break;
        }
        if !newer_versions.contains(&tag) {
            newer_versions.push(tag);
        }
    }

    let note = match source_note {
        Some(extra) => format!("Newer version tags available ({extra})."),
        None => "Newer version tags available in registry.".into(),
    };

    let all_tags = build_all_tags(
        raw_tags,
        &parsed.tag,
        recommended.as_deref(),
        Some(&current_ver),
    );

    ImageUpdateInfo {
        status: ImageUpdateStatus::UpdateAvailable,
        registry,
        repository: parsed.display_repo.clone(),
        current_tag: parsed.tag.clone(),
        recommended,
        newer_versions,
        all_tags,
        closest_version: None,
        note: Some(note),
    }
}

fn build_all_tags(
    raw_tags: &[RawTag],
    current_tag: &str,
    recommended: Option<&str>,
    current_ver: Option<&TagVersion>,
) -> Vec<ImageTagEntry> {
    let mut seen = HashSet::new();
    let mut semver_entries: Vec<(TagVersion, ImageTagEntry)> = Vec::new();
    let mut channel_entries: Vec<ImageTagEntry> = Vec::new();

    for raw in raw_tags {
        if raw.name.is_empty() || is_artifact_tag(&raw.name) || !seen.insert(raw.name.clone()) {
            continue;
        }
        let parsed = parse_tag_version(&raw.name);
        let category = if raw.name == current_tag {
            TagCategory::Current
        } else if recommended == Some(raw.name.as_str()) {
            TagCategory::Recommended
        } else if let Some(ver) = &parsed {
            if ver.is_prerelease {
                TagCategory::Prerelease
            } else if current_ver.is_some_and(|cv| ver.tuple() > cv.tuple()) {
                TagCategory::Newer
            } else {
                TagCategory::Stable
            }
        } else {
            TagCategory::Channel
        };

        if let Some(ver) = parsed {
            let trimmed = ver.suffix.trim_start_matches('-');
            let variant = (!trimmed.is_empty()).then(|| trimmed.to_owned());
            let major = Some(ver.major);
            semver_entries.push((
                ver,
                ImageTagEntry {
                    tag: raw.name.clone(),
                    category,
                    variant,
                    major,
                    updated: raw.updated.clone(),
                    size_bytes: raw.size_bytes,
                },
            ));
        } else {
            channel_entries.push(ImageTagEntry {
                tag: raw.name.clone(),
                category,
                variant: None,
                major: None,
                updated: raw.updated.clone(),
                size_bytes: raw.size_bytes,
            });
        }
    }

    semver_entries.sort_by(|(va, ea), (vb, eb)| {
        vb.tuple()
            .cmp(&va.tuple())
            .then_with(|| va.is_prerelease.cmp(&vb.is_prerelease))
            .then_with(|| ea.variant.is_some().cmp(&eb.variant.is_some()))
            .then_with(|| eb.tag.cmp(&ea.tag))
    });
    channel_entries.sort_by(|a, b| {
        (a.tag != "latest")
            .cmp(&(b.tag != "latest"))
            .then_with(|| a.tag.cmp(&b.tag))
    });

    let mut out: Vec<ImageTagEntry> = semver_entries.into_iter().map(|(_, e)| e).collect();
    out.extend(channel_entries);
    out
}

/// Offline deterministic tag catalog used in `--fake` / demo mode.
pub fn fake_lookup() -> ImageLookupFn {
    Arc::new(|image_ref| {
        Box::pin(async move {
            let Some(parsed) = parse_image_ref(&image_ref) else {
                return ImageUpdateInfo {
                    status: ImageUpdateStatus::Unavailable,
                    registry: String::new(),
                    repository: image_ref,
                    current_tag: String::new(),
                    recommended: None,
                    newer_versions: Vec::new(),
                    all_tags: Vec::new(),
                    closest_version: None,
                    note: Some("Could not parse image reference.".into()),
                };
            };
            let tags: Vec<RawTag> = match parsed.repository.as_str() {
                "shop/api" => vec![
                    "1.14.0",
                    "1.14.2",
                    "1.14.5",
                    "1.15.0",
                    "2.0.0",
                    "2.1.0",
                    "2.2.0-rc1",
                    "latest",
                ],
                "shop/web" => vec![
                    "2.2.0",
                    "2.3.0",
                    "2.3.4",
                    "2.4.0",
                    "3.0.0",
                    "3.1.0-rc1",
                    "latest",
                ],
                "shop/worker" => vec!["1.14.2", "1.14.5", "1.15.0", "latest"],
                "bookorbit/bookorbit" => vec!["v1.2.0", "v1.3.0", "v1.3.1", "v1.4.0", "latest"],
                "library/postgres" => vec![
                    "15.10-alpine",
                    "16",
                    "16-alpine",
                    "16.4-alpine",
                    "16.8-alpine",
                    "16.8-bookworm",
                    "17.2-alpine",
                    "17.4-alpine",
                    "17.4-bookworm",
                    "latest",
                ],
                "library/redis" => vec![
                    "7.2.6",
                    "7.4",
                    "7-alpine",
                    "7.4.1",
                    "7.4.3",
                    "7.4.3-alpine",
                    "7.4.3-bookworm",
                    "8.0.0-rc1",
                    "8.0.0",
                    "latest",
                ],
                "library/alpine" => vec!["3.19", "3.20", "3.20.6", "3.21.3", "latest"],
                "library/nginx" => vec!["1.26.3", "1.27.3", "1.27.4", "1.27.4-alpine", "latest"],
                _ => Vec::new(),
            }
            .into_iter()
            .map(|name| RawTag {
                name: name.to_owned(),
                ..Default::default()
            })
            .collect();

            if tags.is_empty() {
                return ImageUpdateInfo {
                    status: ImageUpdateStatus::Unavailable,
                    registry: display_registry(&parsed),
                    repository: parsed.display_repo,
                    current_tag: parsed.tag,
                    recommended: None,
                    newer_versions: Vec::new(),
                    all_tags: Vec::new(),
                    closest_version: None,
                    note: Some("Simulated registry has no catalog entry for this image.".into()),
                };
            }
            let closest = if needs_closest_version(&parsed) {
                let canonical = canonical_stable_tags(&tags);
                canonical.get(canonical.len() / 2).map(|(_, tag)| {
                    let idx = canonical.len() / 2;
                    ClosestVersion {
                        tag: tag.clone(),
                        kind: VersionMatchKind::BuildDate,
                        reason: "Built 2h before this commit".into(),
                        previous: idx.checked_sub(1).map(|i| canonical[i].1.clone()),
                        next: canonical.get(idx + 1).map(|(_, t)| t.clone()),
                        image_created: Some("2026-12-10T12:00:00Z".into()),
                        revision: parsed
                            .digest
                            .as_deref()
                            .and_then(|d| d.strip_prefix("sha256:"))
                            .map(|h| h.chars().take(12).collect()),
                    }
                })
            } else {
                None
            };
            evaluate_tags_with_closest(
                &parsed,
                &tags,
                Some("simulated registry".into()),
                closest,
            )
        })
    })
}

pub fn live_lookup() -> ImageLookupFn {
    static INSTANCE: OnceLock<Arc<LiveRegistry>> = OnceLock::new();
    let registry = INSTANCE
        .get_or_init(|| Arc::new(LiveRegistry::new()))
        .clone();
    Arc::new(move |image_ref| {
        let registry = registry.clone();
        Box::pin(async move { registry.lookup(&image_ref).await })
    })
}

struct LiveRegistry {
    client: Client<HttpsConnector<HttpConnector>, Empty<Bytes>>,
    cache: RwLock<HashMap<String, (Instant, Vec<RawTag>)>>,
    resolved_cache: RwLock<HashMap<String, (Instant, ImageUpdateInfo)>>,
}

impl LiveRegistry {
    fn new() -> Self {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls_config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring supports default TLS versions")
            .with_platform_verifier()
            .expect("platform TLS verifier initializes")
            .with_no_client_auth();
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls_config)
            .https_or_http()
            .enable_http1()
            .build();
        let client = Client::builder(TokioExecutor::new()).build(https);
        Self {
            client,
            cache: RwLock::new(HashMap::new()),
            resolved_cache: RwLock::new(HashMap::new()),
        }
    }

    async fn lookup(&self, image_ref: &str) -> ImageUpdateInfo {
        let Some(parsed) = parse_image_ref(image_ref) else {
            return ImageUpdateInfo {
                status: ImageUpdateStatus::Unavailable,
                registry: String::new(),
                repository: image_ref.to_owned(),
                current_tag: String::new(),
                recommended: None,
                newer_versions: Vec::new(),
                all_tags: Vec::new(),
                closest_version: None,
                note: Some("Interpolated or invalid image reference.".into()),
            };
        };

        let want_closest = needs_closest_version(&parsed);
        if want_closest && let Some(cached) = self.cached_resolved(image_ref) {
            return cached;
        }

        let cache_key = format!(
            "{}/{}#{}",
            parsed.registry,
            parsed.repository,
            parse_tag_version(&parsed.tag)
                .map(|v| v.major.to_string())
                .unwrap_or_default()
        );
        let mut oci_token: Option<String> = None;
        let tags = if let Some(cached) = self.cached_tags(&cache_key) {
            Ok(cached)
        } else {
            let major_prefix = parse_tag_version(&parsed.tag).map(|v| v.major);
            let fetched = if parsed.registry == DOCKER_HUB_REGISTRY {
                self.fetch_docker_hub(&parsed.repository, major_prefix)
                    .await
            } else {
                fetch_oci_tags_with(
                    "https",
                    &parsed.registry,
                    &parsed.repository,
                    &mut oci_token,
                    |method, url, accept, bearer| async move {
                        send_request(
                            &self.client,
                            method,
                            &url,
                            accept.as_deref(),
                            bearer.as_deref(),
                        )
                        .await
                    },
                )
                .await
                .map(|names| {
                    names
                        .into_iter()
                        .map(|name| RawTag {
                            name,
                            ..Default::default()
                        })
                        .collect()
                })
            };
            if let Ok(tags) = &fetched {
                self.store_tags(cache_key, tags.clone());
            }
            fetched
        };

        match tags {
            Ok(tags) => {
                let closest = if want_closest {
                    resolve_closest_version_with(
                        "https",
                        &parsed,
                        &tags,
                        &mut oci_token,
                        |method, url, accept, bearer| async move {
                            send_request(
                                &self.client,
                                method,
                                &url,
                                accept.as_deref(),
                                bearer.as_deref(),
                            )
                            .await
                        },
                    )
                    .await
                } else {
                    None
                };
                let info = evaluate_tags_with_closest(&parsed, &tags, None, closest);
                if want_closest {
                    self.store_resolved(image_ref.to_owned(), info.clone());
                }
                info
            }
            Err(err) => ImageUpdateInfo {
                status: ImageUpdateStatus::Unavailable,
                registry: display_registry(&parsed),
                repository: parsed.display_repo,
                current_tag: parsed.tag,
                recommended: None,
                newer_versions: Vec::new(),
                all_tags: Vec::new(),
                closest_version: None,
                note: Some(err),
            },
        }
    }

    fn cached_tags(&self, key: &str) -> Option<Vec<RawTag>> {
        let cache = self.cache.read();
        cache
            .get(key)
            .filter(|(at, _)| at.elapsed() < CACHE_TTL)
            .map(|(_, tags)| tags.clone())
    }

    fn store_tags(&self, key: String, tags: Vec<RawTag>) {
        let mut cache = self.cache.write();
        if cache.len() >= 256 {
            let cutoff = Instant::now() - CACHE_TTL;
            cache.retain(|_, (at, _)| *at > cutoff);
        }
        cache.insert(key, (Instant::now(), tags));
    }

    fn cached_resolved(&self, key: &str) -> Option<ImageUpdateInfo> {
        let cache = self.resolved_cache.read();
        cache
            .get(key)
            .filter(|(at, _)| at.elapsed() < CACHE_TTL)
            .map(|(_, info)| info.clone())
    }

    fn store_resolved(&self, key: String, info: ImageUpdateInfo) {
        let mut cache = self.resolved_cache.write();
        if cache.len() >= 256 {
            let cutoff = Instant::now() - CACHE_TTL;
            cache.retain(|_, (at, _)| *at > cutoff);
        }
        cache.insert(key, (Instant::now(), info));
    }

    async fn fetch_docker_hub(
        &self,
        repo: &str,
        major: Option<u64>,
    ) -> Result<Vec<RawTag>, String> {
        #[derive(Deserialize)]
        struct HubPage {
            #[serde(default)]
            results: Vec<HubTag>,
        }
        #[derive(Deserialize)]
        struct HubImage {
            #[serde(default)]
            digest: Option<String>,
        }
        #[derive(Deserialize)]
        struct HubTag {
            name: String,
            #[serde(default)]
            last_updated: Option<String>,
            #[serde(default)]
            full_size: Option<u64>,
            #[serde(default)]
            digest: Option<String>,
            #[serde(default)]
            images: Vec<HubImage>,
        }

        let mut seen = HashSet::new();
        let mut tags = Vec::new();
        let mut urls = vec![format!(
            "https://hub.docker.com/v2/repositories/{repo}/tags?page_size=100&ordering=last_updated"
        )];
        if let Some(m) = major {
            urls.push(format!(
                "https://hub.docker.com/v2/repositories/{repo}/tags?page_size=100&name={m}"
            ));
        }
        let mut last_err = None;
        for url in urls {
            match get_json::<HubPage>(&self.client, &url, None).await {
                Ok(page) => {
                    for entry in page.results {
                        if seen.insert(entry.name.clone()) {
                            tags.push(RawTag {
                                name: entry.name,
                                updated: entry.last_updated,
                                size_bytes: entry.full_size,
                                digest: entry.digest,
                                child_digests: entry
                                    .images
                                    .into_iter()
                                    .filter_map(|i| i.digest)
                                    .collect(),
                            });
                        }
                    }
                }
                Err(err) => last_err = Some(err),
            }
        }
        if tags.is_empty()
            && let Some(err) = last_err
        {
            return Err(err);
        }
        Ok(tags)
    }
}

fn needs_closest_version(parsed: &ParsedImage) -> bool {
    (parsed.tag.is_empty() && parsed.digest.is_some())
        || (!parsed.tag.is_empty()
            && parsed.tag != "latest"
            && parse_tag_version(&parsed.tag).is_none())
}

fn canonical_stable_tags(raw_tags: &[RawTag]) -> Vec<(TagVersion, String)> {
    let mut best_by_tuple: BTreeMap<(u64, u64, u64), (TagVersion, String)> = BTreeMap::new();
    for raw in raw_tags {
        if is_artifact_tag(&raw.name) {
            continue;
        }
        let Some(ver) = parse_tag_version(&raw.name) else {
            continue;
        };
        if ver.is_prerelease {
            continue;
        }
        let key = ver.tuple();
        let replace = match best_by_tuple.get(&key) {
            None => true,
            Some((existing_ver, existing_tag)) => {
                (existing_ver.suffix.is_empty(), existing_tag.len())
                    < (ver.suffix.is_empty(), raw.name.len())
                    || (existing_ver.suffix.is_empty() == ver.suffix.is_empty()
                        && raw.name.len() < existing_tag.len())
            }
        };
        if replace {
            best_by_tuple.insert(key, (ver, raw.name.clone()));
        }
    }
    best_by_tuple.into_values().collect()
}

#[derive(Clone, Debug, Default)]
struct OciManifestMeta {
    digest: Option<String>,
    child_digests: Vec<String>,
    created: Option<String>,
    version_label: Option<String>,
    revision: Option<String>,
}

async fn resolve_closest_version_with<F, Fut>(
    scheme: &str,
    parsed: &ParsedImage,
    raw_tags: &[RawTag],
    token: &mut Option<String>,
    send: F,
) -> Option<ClosestVersion>
where
    F: Fn(http::Method, String, Option<String>, Option<String>) -> Fut + Copy,
    Fut: std::future::Future<Output = Result<(StatusCode, http::HeaderMap, Bytes), String>>,
{
    let stable = canonical_stable_tags(raw_tags);
    if stable.is_empty() {
        return None;
    }

    let target_ref = parsed.digest.as_deref().unwrap_or(parsed.tag.as_str());
    let target_digest = parsed.digest.clone();

    // Signal 1a: Instant in-memory digest match (Docker Hub tags carry manifest + arch digests).
    if let Some(ref td) = target_digest {
        let mut matched_idx = None;
        for (idx, (_, tag_name)) in stable.iter().enumerate() {
            if raw_tags.iter().any(|r| {
                r.name == *tag_name
                    && (r.digest.as_deref() == Some(td.as_str())
                        || r.child_digests.iter().any(|cd| cd == td))
            }) {
                matched_idx = Some(idx);
            }
        }
        if let Some(idx) = matched_idx {
            return Some(build_closest_result(
                &stable,
                idx,
                VersionMatchKind::ExactDigest,
                "Exact digest match".into(),
                None,
                None,
                raw_tags
                    .iter()
                    .find(|r| r.name == stable[idx].1)
                    .and_then(|r| r.updated.clone()),
                None,
            ));
        }
    }

    // Fetch OCI manifest + config metadata for the target commit/digest.
    let target_meta = fetch_oci_manifest_meta_with(
        scheme,
        &parsed.registry,
        &parsed.repository,
        target_ref,
        token,
        send,
    )
    .await
    .ok();

    let effective_digest = target_digest
        .clone()
        .or_else(|| target_meta.as_ref().and_then(|m| m.digest.clone()));
    let image_created = target_meta.as_ref().and_then(|m| m.created.clone());
    let revision = target_meta.as_ref().and_then(|m| m.revision.clone());

    // Signal 2 candidate: OCI version label matching a known semver tag.
    let label_match = target_meta
        .as_ref()
        .and_then(|m| m.version_label.as_deref())
        .and_then(|lbl| find_label_in_stable(&stable, lbl).map(|idx| (idx, lbl.to_owned())));

    // If we have a version label match and a digest, probe that tag first for an exact digest match.
    if let (Some((lbl_idx, _)), Some(eff_digest)) = (&label_match, &effective_digest)
        && let Ok(probe) = fetch_oci_manifest_meta_with(
            scheme,
            &parsed.registry,
            &parsed.repository,
            &stable[*lbl_idx].1,
            token,
            send,
        )
        .await
        && meta_matches_digest(&probe, eff_digest)
    {
        return Some(build_closest_result(
            &stable,
            *lbl_idx,
            VersionMatchKind::ExactDigest,
            "Exact digest match".into(),
            None,
            None,
            image_created.or(probe.created),
            revision.or(probe.revision),
        ));
    }

    // Signal 1b: Probe up to 12 most recent stable tags via HEAD for exact digest match.
    if let Some(eff_digest) = &effective_digest {
        let probe_indices: Vec<usize> = (0..stable.len()).rev().take(12).collect();
        // Ensure auth token is populated once before concurrent HEAD batching.
        if token.is_none()
            && let Some(&first_idx) = probe_indices.first()
            && let Ok(head_dig) = head_oci_digest_with(
                scheme,
                &parsed.registry,
                &parsed.repository,
                &stable[first_idx].1,
                token,
                send,
            )
            .await
            && head_dig.as_deref() == Some(eff_digest.as_str())
        {
            return Some(build_closest_result(
                &stable,
                first_idx,
                VersionMatchKind::ExactDigest,
                "Exact digest match".into(),
                None,
                None,
                image_created,
                revision,
            ));
        }

        let start = if token.is_some() { 0 } else { 1 };
        let remaining = &probe_indices[start.min(probe_indices.len())..];
        let tok_snapshot = token.clone();
        for chunk in remaining.chunks(4) {
            let dig_0 = head_oci_digest_ro(
                scheme,
                &parsed.registry,
                &parsed.repository,
                &stable[chunk[0]].1,
                tok_snapshot.as_deref(),
                send,
            );
            let dig_1 = async {
                if chunk.len() > 1 {
                    head_oci_digest_ro(
                        scheme,
                        &parsed.registry,
                        &parsed.repository,
                        &stable[chunk[1]].1,
                        tok_snapshot.as_deref(),
                        send,
                    )
                    .await
                } else {
                    None
                }
            };
            let dig_2 = async {
                if chunk.len() > 2 {
                    head_oci_digest_ro(
                        scheme,
                        &parsed.registry,
                        &parsed.repository,
                        &stable[chunk[2]].1,
                        tok_snapshot.as_deref(),
                        send,
                    )
                    .await
                } else {
                    None
                }
            };
            let dig_3 = async {
                if chunk.len() > 3 {
                    head_oci_digest_ro(
                        scheme,
                        &parsed.registry,
                        &parsed.repository,
                        &stable[chunk[3]].1,
                        tok_snapshot.as_deref(),
                        send,
                    )
                    .await
                } else {
                    None
                }
            };
            let (r0, r1, r2, r3) = tokio::join!(dig_0, dig_1, dig_2, dig_3);
            for (pos, res) in [r0, r1, r2, r3].into_iter().enumerate() {
                if pos < chunk.len() && res.as_deref() == Some(eff_digest.as_str()) {
                    return Some(build_closest_result(
                        &stable,
                        chunk[pos],
                        VersionMatchKind::ExactDigest,
                        "Exact digest match".into(),
                        None,
                        None,
                        image_created,
                        revision,
                    ));
                }
            }
        }
    }

    // Signal 3: Build-date proximity using Docker Hub `updated` timestamps or O(log2 N) OCI binary search.
    let target_ts = image_created
        .as_deref()
        .and_then(|s| s.parse::<jiff::Timestamp>().ok());

    let mut best_before: Option<(usize, jiff::Timestamp)> = None;
    let mut best_after: Option<(usize, jiff::Timestamp)> = None;

    if let Some(target_ts) = target_ts {
        let mut hub_timestamps: Vec<(usize, jiff::Timestamp)> = Vec::new();
        for (idx, (_, tag_name)) in stable.iter().enumerate() {
            if let Some(ts) = raw_tags
                .iter()
                .find(|r| r.name == *tag_name)
                .and_then(|r| r.updated.as_deref())
                .and_then(|u| u.parse::<jiff::Timestamp>().ok())
            {
                hub_timestamps.push((idx, ts));
            }
        }

        if !hub_timestamps.is_empty() {
            for (idx, ts) in hub_timestamps {
                if ts <= target_ts {
                    if best_before.is_none_or(|(_, prev)| ts >= prev) {
                        best_before = Some((idx, ts));
                    }
                } else if best_after.is_none_or(|(_, prev)| ts <= prev) {
                    best_after = Some((idx, ts));
                }
            }
        } else {
            let mut lo = 0usize;
            let mut hi = stable.len();
            let mut probes = 0usize;
            while lo < hi && probes < 8 {
                let mid = lo + (hi - lo) / 2;
                probes += 1;
                let Ok(meta) = fetch_oci_manifest_meta_with(
                    scheme,
                    &parsed.registry,
                    &parsed.repository,
                    &stable[mid].1,
                    token,
                    send,
                )
                .await
                else {
                    break;
                };
                if let Some(eff_digest) = &effective_digest
                    && meta_matches_digest(&meta, eff_digest)
                {
                    return Some(build_closest_result(
                        &stable,
                        mid,
                        VersionMatchKind::ExactDigest,
                        "Exact digest match".into(),
                        None,
                        None,
                        image_created.or(meta.created),
                        revision.or(meta.revision),
                    ));
                }
                let Some(mid_ts) = meta
                    .created
                    .as_deref()
                    .and_then(|s| s.parse::<jiff::Timestamp>().ok())
                else {
                    break;
                };
                if mid_ts <= target_ts {
                    best_before = Some((mid, mid_ts));
                    lo = mid + 1;
                } else {
                    best_after = Some((mid, mid_ts));
                    hi = mid;
                }
            }
        }
    }

    if let Some((idx, label)) = label_match {
        let prev_override = best_before
            .map(|(i, _)| i)
            .filter(|&i| i != idx)
            .map(|i| stable[i].1.clone());
        let next_override = best_after
            .map(|(i, _)| i)
            .filter(|&i| i != idx)
            .map(|i| stable[i].1.clone());
        return Some(build_closest_result(
            &stable,
            idx,
            VersionMatchKind::ImageLabel,
            format!("Matches image version label ({label})"),
            prev_override,
            next_override,
            image_created,
            revision,
        ));
    }

    if let Some(target_ts) = target_ts {
        let chosen = match (best_before, best_after) {
            (Some((bi, bts)), Some((ai, ats))) => {
                let d_before = target_ts.as_second().saturating_sub(bts.as_second()).abs();
                let d_after = ats.as_second().saturating_sub(target_ts.as_second()).abs();
                if d_before <= d_after {
                    Some((bi, bts, false))
                } else {
                    Some((ai, ats, true))
                }
            }
            (Some((bi, bts)), None) => Some((bi, bts, false)),
            (None, Some((ai, ats))) => Some((ai, ats, true)),
            (None, None) => None,
        };
        if let Some((idx, tag_ts, _)) = chosen {
            let reason = format_date_proximity(
                tag_ts,
                target_ts,
                idx + 1 == stable.len() && best_after.is_none(),
                idx == 0 && best_before.is_none(),
            );
            let prev_override = best_before
                .map(|(i, _)| i)
                .filter(|&i| i != idx)
                .map(|i| stable[i].1.clone());
            let next_override = best_after
                .map(|(i, _)| i)
                .filter(|&i| i != idx)
                .map(|i| stable[i].1.clone());
            return Some(build_closest_result(
                &stable,
                idx,
                VersionMatchKind::BuildDate,
                reason,
                prev_override,
                next_override,
                image_created,
                revision,
            ));
        }
    }

    None
}

#[allow(clippy::too_many_arguments)]
fn build_closest_result(
    stable: &[(TagVersion, String)],
    idx: usize,
    kind: VersionMatchKind,
    reason: String,
    prev_override: Option<String>,
    next_override: Option<String>,
    image_created: Option<String>,
    revision: Option<String>,
) -> ClosestVersion {
    let previous = prev_override.or_else(|| idx.checked_sub(1).map(|i| stable[i].1.clone()));
    let next = next_override.or_else(|| stable.get(idx + 1).map(|(_, t)| t.clone()));
    ClosestVersion {
        tag: stable[idx].1.clone(),
        kind,
        reason,
        previous,
        next,
        image_created,
        revision,
    }
}

fn find_label_in_stable(stable: &[(TagVersion, String)], label: &str) -> Option<usize> {
    let cleaned = label.trim();
    if let Some(pos) = stable.iter().position(|(_, t)| {
        t == cleaned
            || t.strip_prefix('v') == Some(cleaned)
            || cleaned.strip_prefix('v') == Some(t.as_str())
    }) {
        return Some(pos);
    }
    let ver = parse_tag_version(cleaned)?;
    stable.iter().position(|(sv, _)| sv.tuple() == ver.tuple())
}

fn meta_matches_digest(meta: &OciManifestMeta, target_digest: &str) -> bool {
    meta.digest.as_deref() == Some(target_digest)
        || meta.child_digests.iter().any(|d| d == target_digest)
}

fn format_date_proximity(
    tag_ts: jiff::Timestamp,
    target_ts: jiff::Timestamp,
    is_newest_edge: bool,
    is_earliest_edge: bool,
) -> String {
    let diff = tag_ts.as_second() - target_ts.as_second();
    let abs = diff.abs();
    let delta = if abs < 3600 {
        let mins = (abs / 60).max(1);
        format!("{mins}m")
    } else if abs < 86_400 {
        format!("{}h", abs / 3600)
    } else {
        format!("{}d", abs / 86_400)
    };
    let dir = if abs < 3600 {
        return if is_newest_edge {
            "Newest release · built within 1h of this commit".into()
        } else if is_earliest_edge {
            "Earliest release · built within 1h of this commit".into()
        } else {
            "Built within 1h of this commit".into()
        };
    } else if diff < 0 {
        format!("{delta} before this commit")
    } else {
        format!("{delta} after this commit")
    };
    if is_newest_edge {
        format!("Newest release · built {dir}")
    } else if is_earliest_edge {
        format!("Earliest release · built {dir}")
    } else {
        format!("Built {dir}")
    }
}

async fn oci_authed_request<F, Fut>(
    method: http::Method,
    url: &str,
    accept: Option<&str>,
    token: &mut Option<String>,
    send: F,
) -> Result<(StatusCode, http::HeaderMap, Bytes), String>
where
    F: Fn(http::Method, String, Option<String>, Option<String>) -> Fut + Copy,
    Fut: std::future::Future<Output = Result<(StatusCode, http::HeaderMap, Bytes), String>>,
{
    #[derive(Deserialize)]
    struct TokenResponse {
        token: Option<String>,
        access_token: Option<String>,
    }

    let (status, headers, body) = send(
        method.clone(),
        url.to_owned(),
        accept.map(str::to_owned),
        token.clone(),
    )
    .await?;
    if status != StatusCode::UNAUTHORIZED {
        return Ok((status, headers, body));
    }
    let Some(challenge) = headers
        .get(http::header::WWW_AUTHENTICATE)
        .and_then(|v| v.to_str().ok())
    else {
        return Ok((status, headers, body));
    };
    let Some(token_url) = parse_bearer_challenge(challenge) else {
        return Ok((status, headers, body));
    };
    let (t_status, _, t_body) = send(http::Method::GET, token_url, None, None).await?;
    if !t_status.is_success() {
        return Err(format!("Registry returned HTTP {}", t_status.as_u16()));
    }
    let token_res: TokenResponse =
        serde_json::from_slice(&t_body).map_err(|e| format!("Invalid auth JSON: {e}"))?;
    let acquired = token_res
        .token
        .or(token_res.access_token)
        .ok_or_else(|| "Registry auth response omitted token".to_owned())?;
    *token = Some(acquired);
    send(
        method,
        url.to_owned(),
        accept.map(str::to_owned),
        token.clone(),
    )
    .await
}

async fn head_oci_digest_with<F, Fut>(
    scheme: &str,
    registry: &str,
    repo: &str,
    reference: &str,
    token: &mut Option<String>,
    send: F,
) -> Result<Option<String>, String>
where
    F: Fn(http::Method, String, Option<String>, Option<String>) -> Fut + Copy,
    Fut: std::future::Future<Output = Result<(StatusCode, http::HeaderMap, Bytes), String>>,
{
    let url = format!("{scheme}://{registry}/v2/{repo}/manifests/{reference}");
    let (status, headers, _) =
        oci_authed_request(http::Method::HEAD, &url, Some(MANIFEST_ACCEPT), token, send).await?;
    if !status.is_success() {
        return Err(format!("Registry returned HTTP {}", status.as_u16()));
    }
    Ok(headers
        .get("docker-content-digest")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned))
}

async fn head_oci_digest_ro<F, Fut>(
    scheme: &str,
    registry: &str,
    repo: &str,
    reference: &str,
    token: Option<&str>,
    send: F,
) -> Option<String>
where
    F: Fn(http::Method, String, Option<String>, Option<String>) -> Fut + Copy,
    Fut: std::future::Future<Output = Result<(StatusCode, http::HeaderMap, Bytes), String>>,
{
    let url = format!("{scheme}://{registry}/v2/{repo}/manifests/{reference}");
    let (status, headers, _) = send(
        http::Method::HEAD,
        url,
        Some(MANIFEST_ACCEPT.to_owned()),
        token.map(str::to_owned),
    )
    .await
    .ok()?;
    if !status.is_success() {
        return None;
    }
    headers
        .get("docker-content-digest")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

async fn fetch_oci_manifest_meta_with<F, Fut>(
    scheme: &str,
    registry: &str,
    repo: &str,
    reference: &str,
    token: &mut Option<String>,
    send: F,
) -> Result<OciManifestMeta, String>
where
    F: Fn(http::Method, String, Option<String>, Option<String>) -> Fut + Copy,
    Fut: std::future::Future<Output = Result<(StatusCode, http::HeaderMap, Bytes), String>>,
{
    let url = format!("{scheme}://{registry}/v2/{repo}/manifests/{reference}");
    let (status, headers, body) =
        oci_authed_request(http::Method::GET, &url, Some(MANIFEST_ACCEPT), token, send).await?;
    if !status.is_success() {
        return Err(format!("Registry returned HTTP {}", status.as_u16()));
    }
    let top_digest = headers
        .get("docker-content-digest")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .or_else(|| reference.starts_with("sha256:").then(|| reference.to_owned()));

    let val: serde_json::Value =
        serde_json::from_slice(&body).map_err(|e| format!("Invalid manifest JSON: {e}"))?;

    let mut meta = OciManifestMeta {
        digest: top_digest,
        ..Default::default()
    };
    extract_oci_annotations(&val["annotations"], &mut meta);

    let config_digest = if let Some(manifests) = val["manifests"].as_array() {
        for m in manifests {
            if let Some(d) = m["digest"].as_str() {
                meta.child_digests.push(d.to_owned());
            }
        }
        let chosen = select_platform_manifest(manifests)
            .and_then(|m| m["digest"].as_str())
            .map(str::to_owned);
        if let Some(child_ref) = chosen {
            let child_url = format!("{scheme}://{registry}/v2/{repo}/manifests/{child_ref}");
            let (c_status, _, c_body) = oci_authed_request(
                http::Method::GET,
                &child_url,
                Some(MANIFEST_ACCEPT),
                token,
                send,
            )
            .await?;
            if c_status.is_success()
                && let Ok(c_val) = serde_json::from_slice::<serde_json::Value>(&c_body)
            {
                extract_oci_annotations(&c_val["annotations"], &mut meta);
                c_val["config"]["digest"].as_str().map(str::to_owned)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        val["config"]["digest"].as_str().map(str::to_owned)
    };

    if let Some(cfg_digest) = config_digest {
        let blob_url = format!("{scheme}://{registry}/v2/{repo}/blobs/{cfg_digest}");
        let (b_status, _, b_body) =
            oci_authed_request(http::Method::GET, &blob_url, None, token, send).await?;
        if b_status.is_success()
            && let Ok(cfg) = serde_json::from_slice::<serde_json::Value>(&b_body)
        {
            if meta.created.is_none() {
                meta.created = cfg["created"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
            }
            extract_oci_annotations(&cfg["config"]["Labels"], &mut meta);
        }
    }

    Ok(meta)
}

fn select_platform_manifest(manifests: &[serde_json::Value]) -> Option<&serde_json::Value> {
    let runnable = |m: &&serde_json::Value| {
        let arch = m["platform"]["architecture"].as_str().unwrap_or("");
        !arch.is_empty() && arch != "unknown"
    };
    manifests
        .iter()
        .find(|m| {
            m["platform"]["os"].as_str() == Some("linux")
                && m["platform"]["architecture"].as_str() == Some("amd64")
        })
        .or_else(|| {
            manifests.iter().find(|m| {
                m["platform"]["os"].as_str() == Some("linux")
                    && m["platform"]["architecture"].as_str() == Some("arm64")
            })
        })
        .or_else(|| manifests.iter().find(runnable))
        .or_else(|| manifests.first())
}

fn extract_oci_annotations(obj: &serde_json::Value, meta: &mut OciManifestMeta) {
    if meta.created.is_none() {
        meta.created = obj["org.opencontainers.image.created"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    if meta.version_label.is_none() {
        meta.version_label = obj["org.opencontainers.image.version"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    if meta.revision.is_none() {
        meta.revision = obj["org.opencontainers.image.revision"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
}

async fn fetch_oci_tags_with<F, Fut>(
    scheme: &str,
    registry: &str,
    repo: &str,
    token: &mut Option<String>,
    send: F,
) -> Result<Vec<String>, String>
where
    F: Fn(http::Method, String, Option<String>, Option<String>) -> Fut + Copy,
    Fut: std::future::Future<Output = Result<(StatusCode, http::HeaderMap, Bytes), String>>,
{
    #[derive(Deserialize)]
    struct OciTags {
        #[serde(default)]
        tags: Vec<String>,
    }

    let mut url = format!("{scheme}://{registry}/v2/{repo}/tags/list?n=500");
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for _ in 0..4 {
        let (status, headers, body) =
            oci_authed_request(http::Method::GET, &url, None, token, send).await?;
        if !status.is_success() {
            return Err(format!("Registry returned HTTP {}", status.as_u16()));
        }
        let parsed: OciTags =
            serde_json::from_slice(&body).map_err(|e| format!("Invalid registry JSON: {e}"))?;
        for tag in parsed.tags {
            if seen.insert(tag.clone()) {
                out.push(tag);
            }
            if out.len() >= 2000 {
                return Ok(out);
            }
        }
        let Some(next_url) = headers
            .get(http::header::LINK)
            .and_then(|v| v.to_str().ok())
            .and_then(|link| parse_next_link(link, &url))
        else {
            break;
        };
        url = next_url;
    }
    Ok(out)
}

fn parse_next_link(header: &str, current_url: &str) -> Option<String> {
    for part in header.split(',') {
        let mut segments = part.split(';');
        let target = segments.next()?.trim();
        let is_next = segments.any(|s| {
            let trimmed = s.trim();
            trimmed.eq_ignore_ascii_case("rel=\"next\"") || trimmed.eq_ignore_ascii_case("rel=next")
        });
        if is_next
            && let Some(inner) = target.strip_prefix('<').and_then(|s| s.strip_suffix('>'))
        {
            let base = url::Url::parse(current_url).ok()?;
            return base.join(inner).ok().map(String::from);
        }
    }
    None
}

pub(crate) fn parse_bearer_challenge(header: &str) -> Option<String> {
    let rest = header
        .trim()
        .strip_prefix("Bearer ")
        .or_else(|| header.trim().strip_prefix("bearer "))?;
    let mut params = BTreeMap::new();
    let mut cur = rest.trim();
    while !cur.is_empty() {
        let eq = cur.find('=')?;
        let key = cur[..eq].trim().to_ascii_lowercase();
        cur = cur[eq + 1..].trim_start();
        let value = if let Some(after_quote) = cur.strip_prefix('"') {
            let end = after_quote.find('"')?;
            let val = &after_quote[..end];
            cur = after_quote[end + 1..].trim_start();
            cur = cur.strip_prefix(',').unwrap_or(cur).trim_start();
            val
        } else {
            let end = cur.find(',').unwrap_or(cur.len());
            let val = cur[..end].trim();
            cur = cur[end..].strip_prefix(',').unwrap_or("").trim_start();
            val
        };
        params.insert(key, value.to_owned());
    }
    let realm = params.remove("realm")?;
    let mut parsed_url = url::Url::parse(&realm).ok()?;
    {
        let mut query = parsed_url.query_pairs_mut();
        for (k, v) in params {
            query.append_pair(&k, &v);
        }
    }
    Some(parsed_url.to_string())
}

async fn get_json<T: serde::de::DeserializeOwned>(
    client: &Client<HttpsConnector<HttpConnector>, Empty<Bytes>>,
    url: &str,
    bearer: Option<&str>,
) -> Result<T, String> {
    let (status, _, body) = send_request(client, http::Method::GET, url, None, bearer).await?;
    if !status.is_success() {
        return Err(format!("Registry returned HTTP {}", status.as_u16()));
    }
    serde_json::from_slice(&body).map_err(|e| format!("Invalid registry JSON: {e}"))
}

async fn send_request(
    client: &Client<HttpsConnector<HttpConnector>, Empty<Bytes>>,
    mut method: http::Method,
    url: &str,
    accept: Option<&str>,
    bearer: Option<&str>,
) -> Result<(StatusCode, http::HeaderMap, Bytes), String> {
    let mut current_url = url.to_owned();
    let mut current_bearer = bearer.map(str::to_owned);
    for _ in 0..=3 {
        let mut builder = Request::builder()
            .method(method.clone())
            .uri(&current_url)
            .header(http::header::USER_AGENT, "dockyard/0.1")
            .header(
                http::header::ACCEPT,
                accept.unwrap_or("application/json"),
            );
        if let Some(token) = &current_bearer {
            builder = builder.header(http::header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let req = builder
            .body(Empty::new())
            .map_err(|e| format!("Invalid registry URL: {e}"))?;

        let resp = tokio::time::timeout(REQUEST_TIMEOUT, client.request(req))
            .await
            .map_err(|_| "Registry request timed out".to_owned())?
            .map_err(|e| format!("Registry unreachable: {e}"))?;
        let status = resp.status();
        let headers = resp.headers().clone();
        if matches!(
            status,
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        ) && let Some(location) = headers
            .get(http::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            && let Ok(base) = url::Url::parse(&current_url)
            && let Ok(next) = base.join(location)
        {
            if next.host_str() != base.host_str() {
                current_bearer = None;
            }
            if status == StatusCode::SEE_OTHER {
                method = http::Method::GET;
            }
            current_url = next.into();
            continue;
        }
        let collected = tokio::time::timeout(
            REQUEST_TIMEOUT,
            Limited::new(resp.into_body(), MAX_BODY_BYTES).collect(),
        )
        .await
        .map_err(|_| "Registry response timed out".to_owned())?
        .map_err(|e| format!("Failed reading registry response: {e}"))?;
        return Ok((status, headers, collected.to_bytes()));
    }
    Err("Too many registry redirects".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_docker_hub_and_custom_registry_refs() {
        let r = parse_image_ref("redis:7.4").unwrap();
        assert_eq!(r.registry, DOCKER_HUB_REGISTRY);
        assert_eq!(r.repository, "library/redis");
        assert_eq!(r.display_repo, "redis");
        assert_eq!(r.tag, "7.4");
        assert!(!r.implicit_latest);

        let untagged = parse_image_ref("nginx").unwrap();
        assert_eq!(untagged.repository, "library/nginx");
        assert_eq!(untagged.tag, "latest");
        assert!(untagged.implicit_latest);

        let ghcr = parse_image_ref("ghcr.io/immich-app/immich-server:v1.120.1").unwrap();
        assert_eq!(ghcr.registry, "ghcr.io");
        assert_eq!(ghcr.repository, "immich-app/immich-server");
        assert_eq!(ghcr.tag, "v1.120.1");

        let custom_port = parse_image_ref("localhost:5000/shop/api").unwrap();
        assert_eq!(custom_port.registry, "localhost:5000");
        assert_eq!(custom_port.repository, "shop/api");
        assert_eq!(custom_port.tag, "latest");
        assert!(custom_port.implicit_latest);

        assert!(parse_image_ref("redis:${TAG}").is_none());
    }

    #[test]
    fn evaluates_semver_variants_latest_and_prereleases() {
        let pg = parse_image_ref("postgres:16-alpine").unwrap();
        let tags: Vec<String> = vec![
            "15.9-alpine",
            "16.0-alpine",
            "16.8-alpine",
            "17.2-alpine",
            "17.3-rc1-alpine",
            "17.4-bookworm",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let info = evaluate_tags(&pg, &tags, None);
        assert_eq!(info.status, ImageUpdateStatus::UpdateAvailable);
        assert_eq!(info.recommended.as_deref(), Some("16.8-alpine"));
        assert!(info.newer_versions.contains(&"16.8-alpine".to_owned()));
        assert!(info.newer_versions.contains(&"17.2-alpine".to_owned()));
        assert!(!info.newer_versions.contains(&"17.4-bookworm".to_owned()));
        assert!(!info.newer_versions.contains(&"17.3-rc1-alpine".to_owned()));
        assert!(!info.newer_versions.contains(&"16.0-alpine".to_owned()));

        let latest = parse_image_ref("nginx").unwrap();
        let latest_info = evaluate_tags(
            &latest,
            &["1.26.3".into(), "1.27.4".into(), "1.27.4-alpine".into()],
            None,
        );
        assert_eq!(latest_info.status, ImageUpdateStatus::MutableTag);
        assert_eq!(latest_info.newer_versions, ["1.27.4", "1.26.3"]);

        let up_to_date = parse_image_ref("redis:7.4.3").unwrap();
        let ok = evaluate_tags(&up_to_date, &["7.4.1".into(), "7.4.3".into()], None);
        assert_eq!(ok.status, ImageUpdateStatus::UpToDate);
    }

    #[test]
    fn parses_www_authenticate_bearer_challenge() {
        let header = r#"Bearer realm="https://ghcr.io/token",service="ghcr.io",scope="repository:org/app:pull""#;
        let url = parse_bearer_challenge(header).unwrap();
        assert!(url.starts_with("https://ghcr.io/token?"));
        assert!(url.contains("service=ghcr.io"));
        assert!(url.contains("scope=repository%3Aorg%2Fapp%3Apull"));
    }

    #[tokio::test]
    async fn oci_tags_client_handles_bearer_auth_stand_in() {
        use hyper_util::rt::TokioIo;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut token = None;
        let tags = fetch_oci_tags_with(
            "http",
            "mock.registry",
            "org/app",
            &mut token,
            |method, url, _accept, bearer| async move {
                let (client_io, mut server_io) = tokio::io::duplex(4096);
                let parsed_url: http::Uri = url.parse().unwrap();
                let path = parsed_url
                    .path_and_query()
                    .map(|p| p.as_str())
                    .unwrap_or("/")
                    .to_owned();

                let path_for_server = path.clone();
                tokio::spawn(async move {
                    let mut buf = [0_u8; 2048];
                    let n = server_io.read(&mut buf).await.unwrap();
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    if first_line.starts_with("GET /v2/org/app/tags/list")
                        && !req
                            .to_ascii_lowercase()
                            .contains("authorization: bearer secret-tok")
                    {
                        let resp = "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer realm=\"http://mock.registry/token\",service=\"test\",scope=\"repository:org/app:pull\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        server_io.write_all(resp.as_bytes()).await.unwrap();
                    } else if first_line.starts_with("GET /token") {
                        let body = r#"{"token":"secret-tok"}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        server_io.write_all(resp.as_bytes()).await.unwrap();
                    } else if path_for_server.contains("page=2") {
                        let body = r#"{"name":"org/app","tags":["v2.0.0"]}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        server_io.write_all(resp.as_bytes()).await.unwrap();
                    } else {
                        let body = r#"{"name":"org/app","tags":["v1.0.0","v1.1.0"]}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nLink: </v2/org/app/tags/list?page=2>; rel=\"next\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        server_io.write_all(resp.as_bytes()).await.unwrap();
                    }
                });

                let (mut sender, conn) =
                    hyper::client::conn::http1::handshake(TokioIo::new(client_io))
                        .await
                        .unwrap();
                tokio::spawn(async move {
                    let _ = conn.await;
                });
                let mut builder = Request::builder()
                    .method(method)
                    .uri(path)
                    .header(http::header::HOST, "mock.registry");
                if let Some(tok) = bearer {
                    builder = builder.header(http::header::AUTHORIZATION, format!("Bearer {tok}"));
                }
                let req = builder.body(Empty::<Bytes>::new()).unwrap();
                let resp = sender.send_request(req).await.unwrap();
                let status = resp.status();
                let headers = resp.headers().clone();
                let body = resp.into_body().collect().await.unwrap().to_bytes();
                Ok((status, headers, body))
            },
        )
        .await
        .unwrap();
        assert_eq!(tags, ["v1.0.0", "v1.1.0", "v2.0.0"]);
        assert_eq!(token.as_deref(), Some("secret-tok"));
    }

    #[tokio::test]
    async fn all_tags_classifies_sorts_filters_artifacts_and_populates_fake_catalog() {
        let parsed = parse_image_ref("redis:7.4").unwrap();
        let raw = vec![
            RawTag {
                name: "7.2.6".into(),
                ..Default::default()
            },
            RawTag {
                name: "7.4".into(),
                updated: Some("2026-12-01T00:00:00Z".into()),
                size_bytes: Some(120_000_000),
                ..Default::default()
            },
            RawTag {
                name: "7.4.3".into(),
                updated: Some("2026-12-10T00:00:00Z".into()),
                size_bytes: Some(125_000_000),
                ..Default::default()
            },
            RawTag {
                name: "7.4.3-alpine".into(),
                ..Default::default()
            },
            RawTag {
                name: "8.0.0-rc1".into(),
                ..Default::default()
            },
            RawTag {
                name: "latest".into(),
                ..Default::default()
            },
            RawTag {
                name: "sha256-deadbeef.sig".into(),
                ..Default::default()
            },
            RawTag {
                name: "sha256-deadbeef.att".into(),
                ..Default::default()
            },
        ];
        let info = evaluate_tags_with_meta(&parsed, &raw, None);
        assert_eq!(info.registry, "docker.io");
        assert_eq!(info.recommended.as_deref(), Some("7.4.3"));
        assert!(!info.all_tags.iter().any(|t| t.tag.ends_with(".sig")));
        assert!(!info.all_tags.iter().any(|t| t.tag.ends_with(".att")));

        let rec = info.all_tags.iter().find(|t| t.tag == "7.4.3").unwrap();
        assert_eq!(rec.category, TagCategory::Recommended);
        assert_eq!(rec.variant, None);
        assert_eq!(rec.major, Some(7));

        let alpine = info
            .all_tags
            .iter()
            .find(|t| t.tag == "7.4.3-alpine")
            .unwrap();
        assert_eq!(alpine.variant.as_deref(), Some("alpine"));
        assert_eq!(alpine.category, TagCategory::Newer);

        let cur = info.all_tags.iter().find(|t| t.tag == "7.4").unwrap();
        assert_eq!(cur.category, TagCategory::Current);

        let old = info.all_tags.iter().find(|t| t.tag == "7.2.6").unwrap();
        assert_eq!(old.category, TagCategory::Stable);

        let pre = info.all_tags.iter().find(|t| t.tag == "8.0.0-rc1").unwrap();
        assert_eq!(pre.category, TagCategory::Prerelease);

        let ch = info.all_tags.iter().find(|t| t.tag == "latest").unwrap();
        assert_eq!(ch.category, TagCategory::Channel);
        assert_eq!(info.all_tags.last().unwrap().tag, "latest");

        let fake_info = fake_lookup()("redis:7.4".into()).await;
        assert_eq!(fake_info.registry, "docker.io");
        assert_eq!(fake_info.recommended.as_deref(), Some("7.4.3"));
        assert!(fake_info.all_tags.len() >= 8);
    }

    #[tokio::test]
    async fn resolves_closest_version_by_exact_digest_label_and_binary_date_search() {
        let tags: Vec<RawTag> = ["v1.0.0", "v1.1.0", "v1.2.0", "v1.3.0", "v1.4.0"]
            .into_iter()
            .map(|name| RawTag {
                name: name.into(),
                ..Default::default()
            })
            .collect();

        // 1. Exact digest match (multi-arch OCI index + child digest + attestation skipped).
        let parsed_digest =
            parse_image_ref("ghcr.io/bookorbit/bookorbit@sha256:1534bc").unwrap();
        let mut token = Some("tok".into());
        let exact = resolve_closest_version_with(
            "https",
            &parsed_digest,
            &tags,
            &mut token,
            |method, url, _, _| async move {
                let json = |val: serde_json::Value, digest: Option<&str>| {
                    let mut h = http::HeaderMap::new();
                    if let Some(d) = digest {
                        h.insert("docker-content-digest", d.parse().unwrap());
                    }
                    Ok((
                        StatusCode::OK,
                        h,
                        Bytes::from(serde_json::to_vec(&val).unwrap()),
                    ))
                };
                if url.ends_with("/manifests/sha256:1534bc") {
                    return json(
                        serde_json::json!({
                            "manifests": [
                                {"digest": "sha256:attest", "platform": {"architecture": "unknown", "os": "unknown"}},
                                {"digest": "sha256:amd64_1534", "platform": {"architecture": "amd64", "os": "linux"}}
                            ]
                        }),
                        Some("sha256:1534bc"),
                    );
                }
                if url.ends_with("/manifests/sha256:amd64_1534") {
                    return json(
                        serde_json::json!({"config": {"digest": "sha256:cfg_target"}}),
                        Some("sha256:amd64_1534"),
                    );
                }
                if url.ends_with("/blobs/sha256:cfg_target") {
                    return json(
                        serde_json::json!({
                            "created": "2026-12-05T12:00:00Z",
                            "config": {"Labels": {"org.opencontainers.image.revision": "abcdef123456"}}
                        }),
                        None,
                    );
                }
                if method == http::Method::HEAD && url.ends_with("/manifests/v1.3.0") {
                    return json(serde_json::json!({}), Some("sha256:1534bc"));
                }
                json(serde_json::json!({}), Some("sha256:other"))
            },
        )
        .await
        .unwrap();
        assert_eq!(exact.tag, "v1.3.0");
        assert_eq!(exact.kind, VersionMatchKind::ExactDigest);
        assert_eq!(exact.previous.as_deref(), Some("v1.2.0"));
        assert_eq!(exact.next.as_deref(), Some("v1.4.0"));
        assert_eq!(exact.revision.as_deref(), Some("abcdef123456"));

        // 2. Build-date binary search when commit digest has no matching tag.
        let mut token = Some("tok".into());
        let by_date = resolve_closest_version_with(
            "https",
            &parsed_digest,
            &tags,
            &mut token,
            |method, url, _, _| async move {
                let json = |val: serde_json::Value, digest: Option<&str>| {
                    let mut h = http::HeaderMap::new();
                    if let Some(d) = digest {
                        h.insert("docker-content-digest", d.parse().unwrap());
                    }
                    Ok((
                        StatusCode::OK,
                        h,
                        Bytes::from(serde_json::to_vec(&val).unwrap()),
                    ))
                };
                if method == http::Method::HEAD {
                    return json(serde_json::json!({}), Some("sha256:different"));
                }
                if url.ends_with("/manifests/sha256:1534bc") {
                    return json(
                        serde_json::json!({"config": {"digest": "sha256:cfg_commit"}}),
                        Some("sha256:1534bc"),
                    );
                }
                if url.ends_with("/blobs/sha256:cfg_commit") {
                    return json(
                        serde_json::json!({"created": "2026-12-05T10:00:00Z"}),
                        None,
                    );
                }
                for (tag, cfg, date) in [
                    ("v1.0.0", "sha256:c0", "2026-12-01T00:00:00Z"),
                    ("v1.1.0", "sha256:c1", "2026-12-02T00:00:00Z"),
                    ("v1.2.0", "sha256:c2", "2026-12-05T08:00:00Z"),
                    ("v1.3.0", "sha256:c3", "2026-12-08T00:00:00Z"),
                    ("v1.4.0", "sha256:c4", "2026-12-10T00:00:00Z"),
                ] {
                    if url.ends_with(&format!("/manifests/{tag}")) {
                        return json(
                            serde_json::json!({"config": {"digest": cfg}}),
                            Some("sha256:tag_dig"),
                        );
                    }
                    if url.ends_with(&format!("/blobs/{cfg}")) {
                        return json(serde_json::json!({"created": date}), None);
                    }
                }
                json(serde_json::json!({}), None)
            },
        )
        .await
        .unwrap();
        assert_eq!(by_date.tag, "v1.2.0");
        assert_eq!(by_date.kind, VersionMatchKind::BuildDate);
        assert_eq!(by_date.previous.as_deref(), Some("v1.1.0"));
        assert_eq!(by_date.next.as_deref(), Some("v1.3.0"));
        assert!(by_date.reason.contains("2h before this commit"));

        // 3. OCI version label match.
        let mut token = Some("tok".into());
        let by_label = resolve_closest_version_with(
            "https",
            &parsed_digest,
            &tags,
            &mut token,
            |method, url, _, _| async move {
                let json = |val: serde_json::Value, digest: Option<&str>| {
                    let mut h = http::HeaderMap::new();
                    if let Some(d) = digest {
                        h.insert("docker-content-digest", d.parse().unwrap());
                    }
                    Ok((
                        StatusCode::OK,
                        h,
                        Bytes::from(serde_json::to_vec(&val).unwrap()),
                    ))
                };
                if method == http::Method::HEAD {
                    return json(serde_json::json!({}), Some("sha256:other"));
                }
                if url.ends_with("/manifests/sha256:1534bc") {
                    return json(
                        serde_json::json!({"config": {"digest": "sha256:cfg_lbl"}}),
                        Some("sha256:1534bc"),
                    );
                }
                if url.ends_with("/blobs/sha256:cfg_lbl") {
                    return json(
                        serde_json::json!({
                            "config": {"Labels": {"org.opencontainers.image.version": "1.1.0"}}
                        }),
                        None,
                    );
                }
                json(
                    serde_json::json!({"config": {"digest": "sha256:other_cfg"}}),
                    Some("sha256:other"),
                )
            },
        )
        .await
        .unwrap();
        assert_eq!(by_label.tag, "v1.1.0");
        assert_eq!(by_label.kind, VersionMatchKind::ImageLabel);
        assert!(by_label.reason.contains("1.1.0"));

        // 4. Docker Hub in-memory digest & updated timestamps.
        let hub_parsed = parse_image_ref("bookorbit/app@sha256:hub_child").unwrap();
        let hub_tags = vec![
            RawTag {
                name: "1.0.0".into(),
                updated: Some("2026-12-01T00:00:00Z".into()),
                digest: Some("sha256:hub_100".into()),
                ..Default::default()
            },
            RawTag {
                name: "1.1.0".into(),
                updated: Some("2026-12-05T00:00:00Z".into()),
                digest: Some("sha256:hub_index".into()),
                child_digests: vec!["sha256:hub_child".into()],
                ..Default::default()
            },
        ];
        let mut none_tok = None;
        let hub_match = resolve_closest_version_with(
            "https",
            &hub_parsed,
            &hub_tags,
            &mut none_tok,
            |_, _, _, _| async { unreachable!("in-memory hub match avoids HTTP") },
        )
        .await
        .unwrap();
        assert_eq!(hub_match.tag, "1.1.0");
        assert_eq!(hub_match.kind, VersionMatchKind::ExactDigest);
    }
}
