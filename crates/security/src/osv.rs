//! Pure-Rust OSV.dev REST client (`querybatch` + `vulns/{id}` hydration with 60-minute caching).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dockyard_core::{InstalledPackage, VulnSeverity, Vulnerability};
use futures_util_compat::noop;
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::{Client, connect::HttpConnector};
use hyper_util::rt::TokioExecutor;
use parking_lot::RwLock;
use rustls_platform_verifier::BuilderVerifierExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

const OSV_QUERYBATCH_URL: &str = "https://api.osv.dev/v1/querybatch";
const OSV_VULN_URL_PREFIX: &str = "https://api.osv.dev/v1/vulns/";
const BATCH_CHUNK_SIZE: usize = 500;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const VULN_CACHE_TTL: Duration = Duration::from_secs(3600);
const HYDRATE_CONCURRENCY: usize = 6;

mod futures_util_compat {
    pub fn noop() {}
}

#[derive(Debug, Clone)]
pub struct OsvClient {
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
    vuln_cache: Arc<RwLock<HashMap<String, (Instant, OsvVuln)>>>,
}

impl Default for OsvClient {
    fn default() -> Self {
        Self::new()
    }
}

impl OsvClient {
    pub fn new() -> Self {
        noop();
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
            vuln_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub async fn query_packages(
        &self,
        packages: &[InstalledPackage],
    ) -> Result<Vec<Vulnerability>, String> {
        if packages.is_empty() {
            return Ok(Vec::new());
        }

        let mut pkg_vulns: Vec<(&InstalledPackage, Vec<String>)> = Vec::new();
        let mut unique_ids: HashSet<String> = HashSet::new();

        for chunk in packages.chunks(BATCH_CHUNK_SIZE) {
            let body = OsvBatchRequest {
                queries: chunk
                    .iter()
                    .map(|p| OsvQueryItem {
                        package: OsvPackageRef {
                            ecosystem: p.ecosystem.as_str(),
                            name: p.name.as_str(),
                        },
                        version: p.version.as_str(),
                    })
                    .collect(),
            };
            let json = serde_json::to_vec(&body)
                .map_err(|e| format!("Failed encoding OSV querybatch request: {e}"))?;
            let resp_bytes = self
                .post_json(OSV_QUERYBATCH_URL, Bytes::from(json))
                .await?;
            let parsed: OsvBatchResponse = serde_json::from_slice(&resp_bytes)
                .map_err(|e| format!("Invalid OSV querybatch response: {e}"))?;
            for (pkg, entry) in chunk.iter().zip(parsed.results) {
                let ids: Vec<String> = entry.vulns.into_iter().map(|v| v.id).collect();
                for id in &ids {
                    unique_ids.insert(id.clone());
                }
                if !ids.is_empty() {
                    pkg_vulns.push((pkg, ids));
                }
            }
        }

        if unique_ids.is_empty() {
            return Ok(Vec::new());
        }

        let hydrated = self.hydrate_vulns(unique_ids).await;
        Ok(build_vulnerabilities(&pkg_vulns, &hydrated))
    }

    async fn hydrate_vulns(&self, ids: HashSet<String>) -> HashMap<String, OsvVuln> {
        let mut result = HashMap::new();
        let mut missing = Vec::new();
        {
            let cache = self.vuln_cache.read();
            for id in ids {
                if let Some((at, vuln)) = cache.get(&id)
                    && at.elapsed() < VULN_CACHE_TTL
                {
                    result.insert(id, vuln.clone());
                } else {
                    missing.push(id);
                }
            }
        }

        if missing.is_empty() {
            return result;
        }

        let semaphore = Arc::new(Semaphore::new(HYDRATE_CONCURRENCY));
        let mut set = tokio::task::JoinSet::new();
        for id in missing {
            let permit = semaphore.clone();
            let client = self.clone();
            set.spawn(async move {
                let _guard = permit.acquire_owned().await.ok();
                let url = format!("{OSV_VULN_URL_PREFIX}{id}");
                let fetched = client.get_json(&url).await.and_then(|bytes| {
                    serde_json::from_slice::<OsvVuln>(&bytes)
                        .map_err(|e| format!("Invalid OSV vuln JSON: {e}"))
                });
                (id, fetched)
            });
        }

        let mut to_cache = Vec::new();
        while let Some(res) = set.join_next().await {
            if let Ok((id, Ok(vuln))) = res {
                to_cache.push((id.clone(), vuln.clone()));
                result.insert(id, vuln);
            }
        }
        if !to_cache.is_empty() {
            let mut cache = self.vuln_cache.write();
            if cache.len() >= 2048 {
                let cutoff = Instant::now() - VULN_CACHE_TTL;
                cache.retain(|_, (at, _)| *at > cutoff);
            }
            let now = Instant::now();
            for (id, vuln) in to_cache {
                cache.insert(id, (now, vuln));
            }
        }
        result
    }

    async fn post_json(&self, url: &str, body: Bytes) -> Result<Bytes, String> {
        let req = Request::builder()
            .method(http::Method::POST)
            .uri(url)
            .header(http::header::CONTENT_TYPE, "application/json")
            .header(http::header::USER_AGENT, "dockyard/0.1")
            .body(Full::new(body))
            .map_err(|e| format!("Invalid OSV request: {e}"))?;
        self.send_limited(req).await
    }

    async fn get_json(&self, url: &str) -> Result<Bytes, String> {
        let req = Request::builder()
            .method(http::Method::GET)
            .uri(url)
            .header(http::header::ACCEPT, "application/json")
            .header(http::header::USER_AGENT, "dockyard/0.1")
            .body(Full::new(Bytes::new()))
            .map_err(|e| format!("Invalid OSV request: {e}"))?;
        self.send_limited(req).await
    }

    async fn send_limited(&self, req: Request<Full<Bytes>>) -> Result<Bytes, String> {
        let resp = tokio::time::timeout(REQUEST_TIMEOUT, self.client.request(req))
            .await
            .map_err(|_| "OSV.dev request timed out".to_owned())?
            .map_err(|e| format!("OSV.dev request failed: {e}"))?;
        let status = resp.status();
        let body = tokio::time::timeout(
            REQUEST_TIMEOUT,
            Limited::new(resp.into_body(), MAX_RESPONSE_BYTES).collect(),
        )
        .await
        .map_err(|_| "OSV.dev response timed out".to_owned())?
        .map_err(|e| format!("OSV.dev response error: {e}"))?
        .to_bytes();
        if status != StatusCode::OK {
            return Err(format!("OSV.dev returned HTTP {}", status.as_u16()));
        }
        Ok(body)
    }
}

#[derive(Serialize)]
struct OsvBatchRequest<'a> {
    queries: Vec<OsvQueryItem<'a>>,
}

#[derive(Serialize)]
struct OsvQueryItem<'a> {
    package: OsvPackageRef<'a>,
    version: &'a str,
}

#[derive(Serialize)]
struct OsvPackageRef<'a> {
    ecosystem: &'a str,
    name: &'a str,
}

#[derive(Deserialize)]
struct OsvBatchResponse {
    #[serde(default)]
    results: Vec<OsvBatchResult>,
}

#[derive(Deserialize)]
struct OsvBatchResult {
    #[serde(default)]
    vulns: Vec<OsvBatchVulnRef>,
}

#[derive(Deserialize)]
struct OsvBatchVulnRef {
    id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OsvVuln {
    pub id: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub details: Option<String>,
    #[serde(default)]
    pub severity: Vec<OsvSeverity>,
    #[serde(default)]
    pub affected: Vec<OsvAffected>,
    #[serde(default)]
    pub references: Vec<OsvReference>,
    #[serde(default)]
    pub database_specific: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OsvSeverity {
    #[serde(default)]
    pub score: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OsvAffected {
    #[serde(default)]
    pub package: Option<OsvAffectedPkg>,
    #[serde(default)]
    pub ranges: Vec<OsvRange>,
    #[serde(default)]
    pub ecosystem_specific: Option<serde_json::Value>,
    #[serde(default)]
    pub database_specific: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OsvAffectedPkg {
    #[serde(default)]
    pub ecosystem: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OsvRange {
    #[serde(default)]
    pub events: Vec<OsvRangeEvent>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OsvRangeEvent {
    #[serde(default)]
    pub fixed: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OsvReference {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub url: String,
}

pub(crate) fn build_vulnerabilities(
    pkg_vulns: &[(&InstalledPackage, Vec<String>)],
    hydrated: &HashMap<String, OsvVuln>,
) -> Vec<Vulnerability> {
    let mut dedup: BTreeMap<(String, String, String), Vulnerability> = BTreeMap::new();
    for (pkg, ids) in pkg_vulns {
        for osv_id in ids {
            let Some(vuln) = hydrated.get(osv_id) else {
                dedup
                    .entry((osv_id.clone(), pkg.name.clone(), pkg.version.clone()))
                    .or_insert_with(|| Vulnerability {
                        id: osv_id.clone(),
                        aliases: Vec::new(),
                        severity: VulnSeverity::Unknown,
                        cvss: None,
                        package: pkg.name.clone(),
                        installed_version: pkg.version.clone(),
                        fixed_version: None,
                        summary: String::new(),
                        url: Some(format!("https://osv.dev/vulnerability/{osv_id}")),
                    });
                continue;
            };
            let display_id = vuln
                .aliases
                .iter()
                .find(|a| a.starts_with("CVE-"))
                .cloned()
                .unwrap_or_else(|| vuln.id.clone());
            let (severity, cvss) = extract_severity(vuln, pkg);
            let fixed_version = extract_fixed_version(vuln, pkg);
            let summary = vuln
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    vuln.details
                        .as_deref()
                        .and_then(|d| d.lines().map(str::trim).find(|l| !l.is_empty()))
                })
                .unwrap_or("")
                .chars()
                .take(240)
                .collect();
            let url = extract_url(vuln);

            let key = (display_id.clone(), pkg.name.clone(), pkg.version.clone());
            dedup.entry(key).or_insert_with(|| Vulnerability {
                id: display_id,
                aliases: vuln.aliases.clone(),
                severity,
                cvss,
                package: pkg.name.clone(),
                installed_version: pkg.version.clone(),
                fixed_version,
                summary,
                url,
            });
        }
    }

    let mut out: Vec<Vulnerability> = dedup.into_values().collect();
    out.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.package.cmp(&b.package))
    });
    out
}

fn extract_url(vuln: &OsvVuln) -> Option<String> {
    vuln.references
        .iter()
        .find(|r| r.kind == "ADVISORY" && !r.url.is_empty())
        .or_else(|| {
            vuln.references
                .iter()
                .find(|r| r.kind == "WEB" && !r.url.is_empty())
        })
        .or_else(|| vuln.references.iter().find(|r| !r.url.is_empty()))
        .map(|r| r.url.clone())
        .or_else(|| Some(format!("https://osv.dev/vulnerability/{}", vuln.id)))
}

fn extract_fixed_version(vuln: &OsvVuln, pkg: &InstalledPackage) -> Option<String> {
    let base_eco = pkg.ecosystem.split(':').next().unwrap_or(&pkg.ecosystem);
    for aff in &vuln.affected {
        if let Some(ap) = &aff.package {
            let ap_base = ap.ecosystem.split(':').next().unwrap_or(&ap.ecosystem);
            if !ap.name.eq_ignore_ascii_case(&pkg.name)
                || (!ap.ecosystem.eq_ignore_ascii_case(&pkg.ecosystem)
                    && !ap_base.eq_ignore_ascii_case(base_eco))
            {
                continue;
            }
        }
        for range in &aff.ranges {
            for ev in &range.events {
                if let Some(fixed) = ev.fixed.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    return Some(fixed.to_owned());
                }
            }
        }
    }
    None
}

fn extract_severity(vuln: &OsvVuln, pkg: &InstalledPackage) -> (VulnSeverity, Option<f32>) {
    let mut best_score: Option<f32> = None;
    for sev in &vuln.severity {
        if let Some(score) = parse_cvss_score(&sev.score) {
            best_score = Some(best_score.map_or(score, |prev| prev.max(score)));
        }
    }
    if let Some(score) = best_score {
        return (severity_from_cvss(score), Some(score));
    }
    if let Some(label) = vuln
        .database_specific
        .as_ref()
        .and_then(|v| v.get("severity"))
        .and_then(|v| v.as_str())
    {
        return (severity_from_label(label), None);
    }
    for aff in &vuln.affected {
        if let Some(ap) = &aff.package
            && !ap.name.eq_ignore_ascii_case(&pkg.name)
        {
            continue;
        }
        for spec in [
            aff.ecosystem_specific.as_ref(),
            aff.database_specific.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(label) = spec.get("severity").and_then(|v| v.as_str()) {
                return (severity_from_label(label), None);
            }
        }
    }
    (VulnSeverity::Unknown, None)
}

pub(crate) fn severity_from_cvss(score: f32) -> VulnSeverity {
    if score >= 9.0 {
        VulnSeverity::Critical
    } else if score >= 7.0 {
        VulnSeverity::High
    } else if score >= 4.0 {
        VulnSeverity::Medium
    } else if score > 0.0 {
        VulnSeverity::Low
    } else {
        VulnSeverity::Unknown
    }
}

pub(crate) fn severity_from_label(label: &str) -> VulnSeverity {
    match label.trim().to_ascii_uppercase().as_str() {
        "CRITICAL" | "CRIT" => VulnSeverity::Critical,
        "HIGH" => VulnSeverity::High,
        "MODERATE" | "MEDIUM" | "MED" => VulnSeverity::Medium,
        "LOW" => VulnSeverity::Low,
        _ => VulnSeverity::Unknown,
    }
}

/// Parses either a numeric score (`"9.8"`) or a CVSS v3.0 / v3.1 vector (`"CVSS:3.1/AV:N/..."`).
pub(crate) fn parse_cvss_score(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    if let Ok(num) = trimmed.parse::<f32>()
        && (0.0..=10.0).contains(&num)
    {
        return Some(num);
    }
    if !trimmed.starts_with("CVSS:3.") {
        return None;
    }
    let mut av = None;
    let mut ac = None;
    let mut pr = None;
    let mut ui = None;
    let mut s = None;
    let mut c = None;
    let mut i = None;
    let mut a = None;
    for part in trimmed.split('/').skip(1) {
        let Some((k, v)) = part.split_once(':') else {
            continue;
        };
        match k {
            "AV" => av = Some(v),
            "AC" => ac = Some(v),
            "PR" => pr = Some(v),
            "UI" => ui = Some(v),
            "S" => s = Some(v),
            "C" => c = Some(v),
            "I" => i = Some(v),
            "A" => a = Some(v),
            _ => {}
        }
    }
    let scope_changed = match s? {
        "C" => true,
        "U" => false,
        _ => return None,
    };
    let av_w = match av? {
        "N" => 0.85,
        "A" => 0.62,
        "L" => 0.55,
        "P" => 0.20,
        _ => return None,
    };
    let ac_w = match ac? {
        "L" => 0.77,
        "H" => 0.44,
        _ => return None,
    };
    let pr_w = match (pr?, scope_changed) {
        ("N", _) => 0.85,
        ("L", false) => 0.62,
        ("L", true) => 0.68,
        ("H", false) => 0.27,
        ("H", true) => 0.50,
        _ => return None,
    };
    let ui_w = match ui? {
        "N" => 0.85,
        "R" => 0.62,
        _ => return None,
    };
    let cia_w = |m: &str| match m {
        "H" => Some(0.56_f64),
        "L" => Some(0.22_f64),
        "N" => Some(0.0_f64),
        _ => None,
    };
    let iss = 1.0 - ((1.0 - cia_w(c?)?) * (1.0 - cia_w(i?)?) * (1.0 - cia_w(a?)?));
    if iss <= 0.0 {
        return Some(0.0);
    }
    let impact = if scope_changed {
        7.52 * (iss - 0.029) - 3.25 * (iss - 0.02).powi(15)
    } else {
        6.42 * iss
    };
    if impact <= 0.0 {
        return Some(0.0);
    }
    let exploitability = 8.22 * av_w * ac_w * pr_w * ui_w;
    let raw_score = if scope_changed {
        (1.08 * (impact + exploitability)).min(10.0)
    } else {
        (impact + exploitability).min(10.0)
    };
    let rounded = (raw_score * 10.0).ceil() / 10.0;
    Some(rounded as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cvss_v31_vectors_accurately() {
        // EternalBlue-style network critical: CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H => 9.8
        let score = parse_cvss_score("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H").unwrap();
        assert!((score - 9.8).abs() < 0.15, "got {score}");
        assert_eq!(severity_from_cvss(score), VulnSeverity::Critical);

        // Medium local/UI required
        let med = parse_cvss_score("CVSS:3.1/AV:L/AC:L/PR:L/UI:R/S:U/C:H/I:N/A:N").unwrap();
        assert_eq!(severity_from_cvss(med), VulnSeverity::Medium);
    }

    #[test]
    fn builds_deduped_sorted_vulnerabilities_with_fixed_versions() {
        let pkg = InstalledPackage {
            ecosystem: "Alpine:v3.20".into(),
            name: "openssl".into(),
            version: "3.3.0-r0".into(),
        };
        let vuln_json = r#"{
            "id": "ALPINE-CVE-2025-1094",
            "aliases": ["CVE-2025-1094"],
            "summary": "Buffer overflow in OpenSSL",
            "severity": [{"type": "CVSS_V3", "score": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"}],
            "affected": [{
                "package": {"ecosystem": "Alpine:v3.20", "name": "openssl"},
                "ranges": [{"events": [{"introduced": "0"}, {"fixed": "3.3.2-r0"}]}]
            }],
            "references": [{"type": "ADVISORY", "url": "https://security.alpinelinux.org/vuln/CVE-2025-1094"}]
        }"#;
        let vuln: OsvVuln = serde_json::from_str(vuln_json).unwrap();
        let mut hydrated = HashMap::new();
        hydrated.insert("ALPINE-CVE-2025-1094".into(), vuln);

        let pkg_vulns = vec![(&pkg, vec!["ALPINE-CVE-2025-1094".into()])];
        let out = build_vulnerabilities(&pkg_vulns, &hydrated);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "CVE-2025-1094");
        assert_eq!(out[0].severity, VulnSeverity::Critical);
        assert_eq!(out[0].fixed_version.as_deref(), Some("3.3.2-r0"));
        assert_eq!(
            out[0].url.as_deref(),
            Some("https://security.alpinelinux.org/vuln/CVE-2025-1094")
        );
    }
}
