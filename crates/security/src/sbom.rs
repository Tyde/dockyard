//! Best-effort OCI SBOM attestation lookup for minimal/scratch images without OS package DBs.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use dockyard_core::InstalledPackage;
use http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::body::Bytes;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::{Client, connect::HttpConnector};
use hyper_util::rt::TokioExecutor;
use rustls_platform_verifier::BuilderVerifierExt;
use serde::Deserialize;

const SBOM_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_SBOM_BYTES: usize = 2 * 1024 * 1024;
const MAX_PACKAGES: usize = 4000;
const DOCKER_HUB_REGISTRY: &str = "registry-1.docker.io";
const MANIFEST_ACCEPT: &str = "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";

#[derive(Clone)]
pub struct SbomClient {
    client: Client<HttpsConnector<HttpConnector>, Empty<Bytes>>,
}

impl Default for SbomClient {
    fn default() -> Self {
        Self::new()
    }
}

impl SbomClient {
    pub fn new() -> Self {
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
        Self {
            client: Client::builder(TokioExecutor::new()).build(https),
        }
    }

    /// Attempts to fetch an OCI SPDX SBOM attestation for `image_ref` / `digest`.
    /// Returns an empty vector if the registry has no attestation or refuses access.
    pub async fn fetch_packages(
        &self,
        image_ref: &str,
        image_digest: Option<&str>,
    ) -> Vec<InstalledPackage> {
        let Ok(res) = tokio::time::timeout(
            SBOM_TIMEOUT,
            self.fetch_packages_inner(image_ref, image_digest),
        )
        .await
        else {
            return Vec::new();
        };
        res.unwrap_or_default()
    }

    async fn fetch_packages_inner(
        &self,
        image_ref: &str,
        image_digest: Option<&str>,
    ) -> Result<Vec<InstalledPackage>, String> {
        let (registry, repository, reference) = parse_oci_target(image_ref, image_digest)?;
        let mut token: Option<String> = None;

        // Check OCI referrers or Docker Buildx attestation manifest if we have a digest,
        // otherwise fetch the index manifest and look for attestation descriptors.
        let index_url = format!("https://{registry}/v2/{repository}/manifests/{reference}");
        let (status, _, body) = self
            .authed_get(&index_url, Some(MANIFEST_ACCEPT), &mut token)
            .await?;
        if !status.is_success() {
            return Ok(Vec::new());
        }

        #[derive(Deserialize)]
        struct ManifestIndex {
            #[serde(default)]
            manifests: Vec<IndexEntry>,
            #[serde(default)]
            layers: Vec<LayerEntry>,
        }
        #[derive(Deserialize)]
        struct IndexEntry {
            digest: String,
            #[serde(default)]
            annotations: std::collections::BTreeMap<String, String>,
        }
        #[derive(Deserialize)]
        struct LayerEntry {
            #[serde(rename = "mediaType", default)]
            media_type: String,
            digest: String,
        }

        let index: ManifestIndex = serde_json::from_slice(&body).map_err(|e| e.to_string())?;

        // Direct in-toto / SPDX layer on manifest, or attestation manifest entry in index.
        for layer in &index.layers {
            if layer.media_type.contains("spdx") || layer.media_type.contains("in-toto") {
                let blob_url = format!("https://{registry}/v2/{repository}/blobs/{}", layer.digest);
                if let Ok((StatusCode::OK, _, blob)) =
                    self.authed_get(&blob_url, None, &mut token).await
                {
                    let pkgs = parse_spdx_or_intoto(&blob);
                    if !pkgs.is_empty() {
                        return Ok(pkgs);
                    }
                }
            }
        }

        let att_digest = index
            .manifests
            .iter()
            .find(|m| {
                m.annotations
                    .get("vnd.docker.reference.type")
                    .is_some_and(|v| v == "attestation-manifest")
            })
            .map(|m| m.digest.clone());

        let Some(att_digest) = att_digest else {
            return Ok(Vec::new());
        };
        let att_url = format!("https://{registry}/v2/{repository}/manifests/{att_digest}");
        let (att_status, _, att_body) = self
            .authed_get(&att_url, Some(MANIFEST_ACCEPT), &mut token)
            .await?;
        if !att_status.is_success() {
            return Ok(Vec::new());
        }
        let att_manifest: ManifestIndex =
            serde_json::from_slice(&att_body).map_err(|e| e.to_string())?;
        for layer in att_manifest.layers {
            if layer.media_type.contains("in-toto") || layer.media_type.contains("spdx") {
                let blob_url = format!("https://{registry}/v2/{repository}/blobs/{}", layer.digest);
                if let Ok((StatusCode::OK, _, blob)) =
                    self.authed_get(&blob_url, None, &mut token).await
                {
                    let pkgs = parse_spdx_or_intoto(&blob);
                    if !pkgs.is_empty() {
                        return Ok(pkgs);
                    }
                }
            }
        }
        Ok(Vec::new())
    }

    async fn authed_get(
        &self,
        url: &str,
        accept: Option<&str>,
        token: &mut Option<String>,
    ) -> Result<(StatusCode, HeaderMap, Bytes), String> {
        let (status, headers, body) = self.send(url, accept, token.as_deref()).await?;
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
        let (t_status, _, t_body) = self.send(&token_url, None, None).await?;
        if !t_status.is_success() {
            return Ok((status, headers, body));
        }
        #[derive(Deserialize)]
        struct TokenResponse {
            token: Option<String>,
            access_token: Option<String>,
        }
        if let Ok(parsed) = serde_json::from_slice::<TokenResponse>(&t_body)
            && let Some(tok) = parsed.token.or(parsed.access_token)
        {
            *token = Some(tok);
            return self.send(url, accept, token.as_deref()).await;
        }
        Ok((status, headers, body))
    }

    async fn send(
        &self,
        url: &str,
        accept: Option<&str>,
        bearer: Option<&str>,
    ) -> Result<(StatusCode, HeaderMap, Bytes), String> {
        let mut builder = Request::builder()
            .method(Method::GET)
            .uri(url)
            .header(http::header::USER_AGENT, "dockyard/0.1");
        if let Some(a) = accept {
            builder = builder.header(http::header::ACCEPT, a);
        }
        if let Some(b) = bearer {
            builder = builder.header(http::header::AUTHORIZATION, format!("Bearer {b}"));
        }
        let req = builder.body(Empty::new()).map_err(|e| e.to_string())?;
        let resp = self.client.request(req).await.map_err(|e| e.to_string())?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = Limited::new(resp.into_body(), MAX_SBOM_BYTES)
            .collect()
            .await
            .map_err(|e| e.to_string())?
            .to_bytes();
        Ok((status, headers, body))
    }
}

fn parse_oci_target(
    image_ref: &str,
    image_digest: Option<&str>,
) -> Result<(String, String, String), String> {
    let trimmed = image_ref.trim();
    if trimmed.is_empty() || trimmed.starts_with("sha256:") || trimmed.contains("${") {
        return Err("non-registry image ref".into());
    }
    let (without_digest, ref_digest) = match trimmed.split_once('@') {
        Some((before, d)) => (before, Some(d)),
        None => (trimmed, None),
    };
    let last_slash = without_digest.rfind('/');
    let last_colon = without_digest.rfind(':');
    let (repo_part, explicit_tag) = match (last_slash, last_colon) {
        (Some(s), Some(c)) if c > s => (&without_digest[..c], Some(&without_digest[c + 1..])),
        (None, Some(c)) => (&without_digest[..c], Some(&without_digest[c + 1..])),
        _ => (without_digest, None),
    };
    let (registry, repository) = match repo_part.split_once('/') {
        Some((first, rest))
            if (first.contains('.') || first.contains(':') || first == "localhost")
                && !rest.is_empty() =>
        {
            if matches!(
                first,
                "docker.io" | "index.docker.io" | "registry-1.docker.io"
            ) {
                let full = if rest.contains('/') {
                    rest.to_owned()
                } else {
                    format!("library/{rest}")
                };
                (DOCKER_HUB_REGISTRY.to_owned(), full)
            } else {
                (first.to_owned(), rest.to_owned())
            }
        }
        _ => {
            let full = if repo_part.contains('/') {
                repo_part.to_owned()
            } else {
                format!("library/{repo_part}")
            };
            (DOCKER_HUB_REGISTRY.to_owned(), full)
        }
    };
    let reference = ref_digest
        .or(image_digest.filter(|d| d.starts_with("sha256:")))
        .or(explicit_tag)
        .unwrap_or("latest")
        .to_owned();
    Ok((registry, repository, reference))
}

fn parse_bearer_challenge(header: &str) -> Option<String> {
    let rest = header.strip_prefix("Bearer ")?;
    let mut realm = None;
    let mut service = None;
    let mut scope = None;
    for part in rest.split(',') {
        let Some((k, v)) = part.trim().split_once('=') else {
            continue;
        };
        let val = v.trim_matches('"');
        match k.trim() {
            "realm" => realm = Some(val),
            "service" => service = Some(val),
            "scope" => scope = Some(val),
            _ => {}
        }
    }
    let mut url = realm?.to_owned();
    let mut sep = if url.contains('?') { '&' } else { '?' };
    if let Some(s) = service {
        url.push(sep);
        url.push_str("service=");
        url.push_str(s);
        sep = '&';
    }
    if let Some(sc) = scope {
        url.push(sep);
        url.push_str("scope=");
        url.push_str(sc);
    }
    Some(url)
}

pub(crate) fn parse_spdx_or_intoto(bytes: &[u8]) -> Vec<InstalledPackage> {
    #[derive(Deserialize)]
    struct Envelope {
        #[serde(default)]
        predicate: Option<serde_json::Value>,
    }

    if let Ok(env) = serde_json::from_slice::<Envelope>(bytes)
        && let Some(pred) = env.predicate
        && let Ok(pred_bytes) = serde_json::to_vec(&pred)
    {
        let pkgs = parse_spdx_sbom(&pred_bytes);
        if !pkgs.is_empty() {
            return pkgs;
        }
    }
    parse_spdx_sbom(bytes)
}

pub(crate) fn parse_spdx_sbom(bytes: &[u8]) -> Vec<InstalledPackage> {
    #[derive(Deserialize)]
    struct SpdxDoc {
        #[serde(default)]
        packages: Vec<SpdxPkg>,
    }
    #[derive(Deserialize)]
    struct SpdxPkg {
        #[serde(rename = "externalRefs", default)]
        external_refs: Vec<SpdxExtRef>,
    }
    #[derive(Deserialize)]
    struct SpdxExtRef {
        #[serde(rename = "referenceType", default)]
        ref_type: String,
        #[serde(rename = "referenceLocator", default)]
        locator: String,
    }

    let Ok(doc) = serde_json::from_slice::<SpdxDoc>(bytes) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for pkg in doc.packages {
        for ext in pkg.external_refs {
            if ext.ref_type == "purl"
                && let Some(parsed) = parse_purl(&ext.locator)
            {
                let key = (
                    parsed.ecosystem.clone(),
                    parsed.name.clone(),
                    parsed.version.clone(),
                );
                if seen.insert(key) {
                    out.push(parsed);
                    if out.len() >= MAX_PACKAGES {
                        return out;
                    }
                }
            }
        }
    }
    out
}

pub(crate) fn parse_purl(raw: &str) -> Option<InstalledPackage> {
    let body = raw.strip_prefix("pkg:")?;
    let (without_qual, _) = body.split_once('#').unwrap_or((body, ""));
    let (coords, _) = without_qual.split_once('?').unwrap_or((without_qual, ""));
    let (pkg_path, version) = coords.rsplit_once('@')?;
    if version.is_empty() {
        return None;
    }
    let (kind, rest) = pkg_path.split_once('/')?;
    let (ecosystem, name) = match kind {
        "apk" => {
            let (ns, pkg) = rest.split_once('/').unwrap_or(("", rest));
            let eco = if ns.eq_ignore_ascii_case("wolfi") {
                "Wolfi"
            } else if ns.eq_ignore_ascii_case("chainguard") {
                "Chainguard"
            } else {
                "Alpine"
            };
            (eco.to_owned(), pkg.to_owned())
        }
        "deb" => {
            let (ns, pkg) = rest.split_once('/').unwrap_or(("", rest));
            let eco = if ns.eq_ignore_ascii_case("ubuntu") {
                "Ubuntu"
            } else {
                "Debian"
            };
            (eco.to_owned(), pkg.to_owned())
        }
        "rpm" => ("Red Hat".to_owned(), rest.rsplit('/').next()?.to_owned()),
        "golang" => ("Go".to_owned(), rest.to_owned()),
        "npm" => ("npm".to_owned(), rest.to_owned()),
        "pypi" => ("PyPI".to_owned(), rest.to_owned()),
        "cargo" => ("crates.io".to_owned(), rest.to_owned()),
        _ => return None,
    };
    if name.is_empty() {
        return None;
    }
    Some(InstalledPackage {
        ecosystem,
        name,
        version: version.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spdx_sbom_purls_into_osv_packages() {
        let spdx = br#"{
            "spdxVersion": "SPDX-2.3",
            "packages": [
                {
                    "name": "openssl",
                    "externalRefs": [
                        { "referenceType": "purl", "referenceLocator": "pkg:apk/alpine/openssl@3.3.0-r0?arch=x86_64" }
                    ]
                },
                {
                    "name": "golang.org/x/net",
                    "externalRefs": [
                        { "referenceType": "purl", "referenceLocator": "pkg:golang/golang.org/x/net@v0.23.0" }
                    ]
                },
                {
                    "name": "express",
                    "externalRefs": [
                        { "referenceType": "purl", "referenceLocator": "pkg:npm/express@4.19.2" }
                    ]
                }
            ]
        }"#;
        let pkgs = parse_spdx_sbom(spdx);
        assert_eq!(pkgs.len(), 3);
        assert_eq!(pkgs[0].ecosystem, "Alpine");
        assert_eq!(pkgs[0].name, "openssl");
        assert_eq!(pkgs[0].version, "3.3.0-r0");
        assert_eq!(pkgs[1].ecosystem, "Go");
        assert_eq!(pkgs[1].name, "golang.org/x/net");
        assert_eq!(pkgs[2].ecosystem, "npm");
    }
}
