//! Container image reference parsing, version matching, and cached OCI/Docker Hub tag lookup.

use dockyard_editor::{
    ImageLookupFn, ImageTagEntry, ImageUpdateInfo, ImageUpdateStatus, TagCategory,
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

#[derive(Clone, Debug)]
struct RawTag {
    name: String,
    updated: Option<String>,
    size_bytes: Option<u64>,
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
            updated: None,
            size_bytes: None,
        })
        .collect();
    evaluate_tags_with_meta(parsed, &raw, source_note)
}

fn evaluate_tags_with_meta(
    parsed: &ParsedImage,
    raw_tags: &[RawTag],
    source_note: Option<String>,
) -> ImageUpdateInfo {
    let registry = display_registry(parsed);
    let tags: Vec<String> = raw_tags
        .iter()
        .filter(|t| !is_artifact_tag(&t.name))
        .map(|t| t.name.clone())
        .collect();

    if parsed.tag.is_empty() && parsed.digest.is_some() {
        return ImageUpdateInfo {
            status: ImageUpdateStatus::UpToDate,
            registry,
            repository: parsed.display_repo.clone(),
            current_tag: "@digest".into(),
            recommended: None,
            newer_versions: Vec::new(),
            all_tags: build_all_tags(raw_tags, &parsed.tag, None, None),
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
                updated: None,
                size_bytes: None,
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
                    note: Some("Simulated registry has no catalog entry for this image.".into()),
                };
            }
            evaluate_tags_with_meta(&parsed, &tags, Some("simulated registry".into()))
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
                note: Some("Interpolated or invalid image reference.".into()),
            };
        };

        let cache_key = format!(
            "{}/{}#{}",
            parsed.registry,
            parsed.repository,
            parse_tag_version(&parsed.tag)
                .map(|v| v.major.to_string())
                .unwrap_or_default()
        );
        if let Some(tags) = self.cached_tags(&cache_key) {
            return evaluate_tags_with_meta(&parsed, &tags, None);
        }

        let major_prefix = parse_tag_version(&parsed.tag).map(|v| v.major);
        let result = if parsed.registry == DOCKER_HUB_REGISTRY {
            self.fetch_docker_hub(&parsed.repository, major_prefix)
                .await
        } else {
            fetch_oci_tags(&self.client, "https", &parsed.registry, &parsed.repository)
                .await
                .map(|names| {
                    names
                        .into_iter()
                        .map(|name| RawTag {
                            name,
                            updated: None,
                            size_bytes: None,
                        })
                        .collect()
                })
        };

        match result {
            Ok(tags) => {
                self.store_tags(cache_key, tags.clone());
                evaluate_tags_with_meta(&parsed, &tags, None)
            }
            Err(err) => ImageUpdateInfo {
                status: ImageUpdateStatus::Unavailable,
                registry: display_registry(&parsed),
                repository: parsed.display_repo,
                current_tag: parsed.tag,
                recommended: None,
                newer_versions: Vec::new(),
                all_tags: Vec::new(),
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
        struct HubTag {
            name: String,
            #[serde(default)]
            last_updated: Option<String>,
            #[serde(default)]
            full_size: Option<u64>,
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

async fn fetch_oci_tags(
    client: &Client<HttpsConnector<HttpConnector>, Empty<Bytes>>,
    scheme: &str,
    registry: &str,
    repo: &str,
) -> Result<Vec<String>, String> {
    fetch_oci_tags_with(scheme, registry, repo, |url, bearer| async move {
        send_get(client, &url, bearer.as_deref()).await
    })
    .await
}

async fn fetch_oci_tags_with<F, Fut>(
    scheme: &str,
    registry: &str,
    repo: &str,
    get: F,
) -> Result<Vec<String>, String>
where
    F: Fn(String, Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<(StatusCode, http::HeaderMap, Bytes), String>>,
{
    #[derive(Deserialize)]
    struct OciTags {
        #[serde(default)]
        tags: Vec<String>,
    }
    #[derive(Deserialize)]
    struct TokenResponse {
        token: Option<String>,
        access_token: Option<String>,
    }

    let url = format!("{scheme}://{registry}/v2/{repo}/tags/list?n=500");
    let (status, headers, body) = get(url.clone(), None).await?;
    if status == StatusCode::OK {
        let parsed: OciTags =
            serde_json::from_slice(&body).map_err(|e| format!("Invalid registry JSON: {e}"))?;
        return Ok(parsed.tags);
    }
    if status == StatusCode::UNAUTHORIZED
        && let Some(challenge) = headers
            .get(http::header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok())
        && let Some(token_url) = parse_bearer_challenge(challenge)
    {
        let (t_status, _, t_body) = get(token_url, None).await?;
        if !t_status.is_success() {
            return Err(format!("Registry returned HTTP {}", t_status.as_u16()));
        }
        let token_res: TokenResponse =
            serde_json::from_slice(&t_body).map_err(|e| format!("Invalid auth JSON: {e}"))?;
        let token = token_res
            .token
            .or(token_res.access_token)
            .ok_or_else(|| "Registry auth response omitted token".to_owned())?;
        let (l_status, _, l_body) = get(url, Some(token)).await?;
        if !l_status.is_success() {
            return Err(format!("Registry returned HTTP {}", l_status.as_u16()));
        }
        let parsed: OciTags =
            serde_json::from_slice(&l_body).map_err(|e| format!("Invalid registry JSON: {e}"))?;
        return Ok(parsed.tags);
    }
    Err(format!("Registry returned HTTP {}", status.as_u16()))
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
    let (status, _, body) = send_get(client, url, bearer).await?;
    if !status.is_success() {
        return Err(format!("Registry returned HTTP {}", status.as_u16()));
    }
    serde_json::from_slice(&body).map_err(|e| format!("Invalid registry JSON: {e}"))
}

async fn send_get(
    client: &Client<HttpsConnector<HttpConnector>, Empty<Bytes>>,
    url: &str,
    bearer: Option<&str>,
) -> Result<(StatusCode, http::HeaderMap, Bytes), String> {
    let mut builder = Request::builder()
        .method("GET")
        .uri(url)
        .header(http::header::USER_AGENT, "dockyard/0.1")
        .header(http::header::ACCEPT, "application/json");
    if let Some(token) = bearer {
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
    let collected = tokio::time::timeout(
        REQUEST_TIMEOUT,
        Limited::new(resp.into_body(), MAX_BODY_BYTES).collect(),
    )
    .await
    .map_err(|_| "Registry response timed out".to_owned())?
    .map_err(|e| format!("Failed reading registry response: {e}"))?;
    Ok((status, headers, collected.to_bytes()))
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

        let tags = fetch_oci_tags_with("http", "mock.registry", "org/app", |url, bearer| {
            async move {
                let (client_io, mut server_io) = tokio::io::duplex(4096);
                let parsed_url: http::Uri = url.parse().unwrap();
                let path = parsed_url
                    .path_and_query()
                    .map(|p| p.as_str())
                    .unwrap_or("/")
                    .to_owned();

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
                    } else {
                        let body = r#"{"name":"org/app","tags":["v1.0.0","v1.1.0","v2.0.0"]}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
                    .method("GET")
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
            }
        })
        .await
        .unwrap();
        assert_eq!(tags, ["v1.0.0", "v1.1.0", "v2.0.0"]);
    }

    #[tokio::test]
    async fn all_tags_classifies_sorts_filters_artifacts_and_populates_fake_catalog() {
        let parsed = parse_image_ref("redis:7.4").unwrap();
        let raw = vec![
            RawTag {
                name: "7.2.6".into(),
                updated: None,
                size_bytes: None,
            },
            RawTag {
                name: "7.4".into(),
                updated: Some("2026-12-01T00:00:00Z".into()),
                size_bytes: Some(120_000_000),
            },
            RawTag {
                name: "7.4.3".into(),
                updated: Some("2026-12-10T00:00:00Z".into()),
                size_bytes: Some(125_000_000),
            },
            RawTag {
                name: "7.4.3-alpine".into(),
                updated: None,
                size_bytes: None,
            },
            RawTag {
                name: "8.0.0-rc1".into(),
                updated: None,
                size_bytes: None,
            },
            RawTag {
                name: "latest".into(),
                updated: None,
                size_bytes: None,
            },
            RawTag {
                name: "sha256-deadbeef.sig".into(),
                updated: None,
                size_bytes: None,
            },
            RawTag {
                name: "sha256-deadbeef.att".into(),
                updated: None,
                size_bytes: None,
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
}
