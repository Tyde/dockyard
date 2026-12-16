//! Optional external CLI vulnerability scanners (`trivy`, `grype`, `docker scout`).
//!
//! Dockyard never downloads or installs scanners automatically. If none are present on
//! `PATH` (or if a CLI fails on a remote/private daemon image), callers fall back cleanly
//! to the built-in OSV.dev scanner.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use dockyard_core::{ScanSource, VulnSeverity, Vulnerability};
use serde::Deserialize;
use tokio::io::AsyncReadExt;

use crate::osv::{severity_from_cvss, severity_from_label};

const CLI_TIMEOUT: Duration = Duration::from_secs(45);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_CLI_STDOUT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct DetectedScanners {
    pub trivy: Option<PathBuf>,
    pub grype: Option<PathBuf>,
    pub docker_scout: Option<PathBuf>,
}

impl DetectedScanners {
    pub fn names(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.trivy.is_some() {
            out.push("Trivy".into());
        }
        if self.grype.is_some() {
            out.push("Grype".into());
        }
        if self.docker_scout.is_some() {
            out.push("Docker Scout".into());
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.trivy.is_none() && self.grype.is_none() && self.docker_scout.is_none()
    }
}

pub async fn detect_scanners() -> DetectedScanners {
    let path_var = std::env::var_os("PATH");
    let dirs: Vec<PathBuf> = path_var
        .as_deref()
        .map(|p| std::env::split_paths(p).collect())
        .unwrap_or_default();
    let trivy = find_executable_in(&dirs, "trivy");
    let grype = find_executable_in(&dirs, "grype");
    let docker = find_executable_in(&dirs, "docker");
    let docker_scout = match docker {
        Some(path) if probe_docker_scout(&path).await => Some(path),
        _ => None,
    };
    DetectedScanners {
        trivy,
        grype,
        docker_scout,
    }
}

pub(crate) fn find_executable_in(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let candidates = [
        format!("{name}.exe"),
        format!("{name}.cmd"),
        name.to_owned(),
    ];
    #[cfg(not(windows))]
    let candidates = [name.to_owned()];

    for dir in dirs {
        for cand in &candidates {
            let full = dir.join(cand);
            if is_executable_file(&full) {
                return Some(full);
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

async fn probe_docker_scout(docker_bin: &Path) -> bool {
    let mut cmd = tokio::process::Command::new(docker_bin);
    cmd.args(["scout", "version"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    matches!(
        tokio::time::timeout(PROBE_TIMEOUT, cmd.status()).await,
        Ok(Ok(status)) if status.success()
    )
}

fn looks_like_remote_pullable_ref(image_ref: &str) -> bool {
    let trimmed = image_ref.trim();
    !trimmed.is_empty()
        && !trimmed.starts_with("sha256:")
        && !trimmed.contains(char::is_whitespace)
        && !trimmed.contains("${")
}

pub async fn scan_with_cli(
    detected: &DetectedScanners,
    image_ref: &str,
    is_remote_host: bool,
) -> Option<(ScanSource, Vec<Vulnerability>)> {
    if detected.is_empty() || !looks_like_remote_pullable_ref(image_ref) {
        return None;
    }

    if let Some(trivy) = &detected.trivy {
        let mut args = vec!["image", "--format", "json", "--quiet", "--scanners", "vuln"];
        if is_remote_host {
            args.extend(["--image-src", "remote"]);
        }
        args.push(image_ref);
        if let Ok(stdout) = run_cli_capture(trivy, &args).await
            && let Ok(vulns) = parse_trivy_json(&stdout)
        {
            return Some((ScanSource::TrivyCli, vulns));
        }
    }

    if let Some(grype) = &detected.grype {
        let target = if is_remote_host {
            format!("registry:{image_ref}")
        } else {
            image_ref.to_owned()
        };
        let args = [target.as_str(), "-o", "json", "-q"];
        if let Ok(stdout) = run_cli_capture(grype, &args).await
            && let Ok(vulns) = parse_grype_json(&stdout)
        {
            return Some((ScanSource::GrypeCli, vulns));
        }
    }

    if !is_remote_host && let Some(docker) = &detected.docker_scout {
        let args = ["scout", "cves", "--format", "sarif", image_ref];
        if let Ok(stdout) = run_cli_capture(docker, &args).await
            && let Ok(vulns) = parse_docker_scout_sarif(&stdout)
        {
            return Some((ScanSource::DockerScoutCli, vulns));
        }
    }

    None
}

async fn run_cli_capture(bin: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed spawning scanner: {e}"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Scanner stdout unavailable".to_owned())?;

    let read_fut = async {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 16 * 1024];
        loop {
            let n = stdout
                .read(&mut chunk)
                .await
                .map_err(|e| format!("Scanner stdout read failed: {e}"))?;
            if n == 0 {
                break;
            }
            if buf.len().saturating_add(n) > MAX_CLI_STDOUT_BYTES {
                return Err("Scanner output exceeded 16 MiB cap".to_owned());
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let status = child
            .wait()
            .await
            .map_err(|e| format!("Scanner wait failed: {e}"))?;
        if !status.success() {
            return Err(format!("Scanner exited with status {status}"));
        }
        Ok(buf)
    };

    tokio::time::timeout(CLI_TIMEOUT, read_fut)
        .await
        .map_err(|_| "Scanner timed out".to_owned())?
}

fn finalize_vulns(dedup: BTreeMap<(String, String, String), Vulnerability>) -> Vec<Vulnerability> {
    let mut out: Vec<Vulnerability> = dedup.into_values().collect();
    out.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.package.cmp(&b.package))
    });
    out
}

pub(crate) fn parse_trivy_json(bytes: &[u8]) -> Result<Vec<Vulnerability>, String> {
    #[derive(Deserialize)]
    struct TrivyReport {
        #[serde(rename = "Results", default)]
        results: Vec<TrivyResult>,
    }
    #[derive(Deserialize)]
    struct TrivyResult {
        #[serde(rename = "Vulnerabilities", default)]
        vulnerabilities: Option<Vec<TrivyVuln>>,
    }
    #[derive(Deserialize)]
    struct TrivyVuln {
        #[serde(rename = "VulnerabilityID")]
        id: String,
        #[serde(rename = "PkgName", default)]
        pkg_name: String,
        #[serde(rename = "InstalledVersion", default)]
        installed_version: String,
        #[serde(rename = "FixedVersion", default)]
        fixed_version: Option<String>,
        #[serde(rename = "Severity", default)]
        severity: String,
        #[serde(rename = "Title", default)]
        title: Option<String>,
        #[serde(rename = "Description", default)]
        description: Option<String>,
        #[serde(rename = "PrimaryURL", default)]
        primary_url: Option<String>,
        #[serde(rename = "CVSS", default)]
        cvss: BTreeMap<String, TrivyCvss>,
    }
    #[derive(Deserialize)]
    struct TrivyCvss {
        #[serde(rename = "V3Score", default)]
        v3_score: Option<f32>,
    }

    let report: TrivyReport =
        serde_json::from_slice(bytes).map_err(|e| format!("Invalid Trivy JSON: {e}"))?;
    let mut dedup = BTreeMap::new();
    for res in report.results {
        for v in res.vulnerabilities.unwrap_or_default() {
            let cvss = v.cvss.values().filter_map(|c| c.v3_score).reduce(f32::max);
            let sev = if v.severity.is_empty() {
                cvss.map_or(VulnSeverity::Unknown, severity_from_cvss)
            } else {
                severity_from_label(&v.severity)
            };
            let summary = v
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(v.description.as_deref().map(str::trim))
                .unwrap_or("")
                .chars()
                .take(240)
                .collect();
            let fixed_version = v
                .fixed_version
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let key = (
                v.id.clone(),
                v.pkg_name.clone(),
                v.installed_version.clone(),
            );
            dedup.entry(key).or_insert_with(|| Vulnerability {
                id: v.id,
                aliases: Vec::new(),
                severity: sev,
                cvss,
                package: v.pkg_name,
                installed_version: v.installed_version,
                fixed_version,
                summary,
                url: v.primary_url.filter(|u| !u.is_empty()),
            });
        }
    }
    Ok(finalize_vulns(dedup))
}

pub(crate) fn parse_grype_json(bytes: &[u8]) -> Result<Vec<Vulnerability>, String> {
    #[derive(Deserialize)]
    struct GrypeReport {
        #[serde(default)]
        matches: Vec<GrypeMatch>,
    }
    #[derive(Deserialize)]
    struct GrypeMatch {
        vulnerability: GrypeVuln,
        artifact: GrypeArtifact,
    }
    #[derive(Deserialize)]
    struct GrypeVuln {
        id: String,
        #[serde(default)]
        severity: String,
        #[serde(default)]
        description: Option<String>,
        #[serde(rename = "dataSource", default)]
        data_source: Option<String>,
        #[serde(default)]
        fix: Option<GrypeFix>,
        #[serde(default)]
        cvss: Vec<GrypeCvss>,
    }
    #[derive(Deserialize)]
    struct GrypeFix {
        #[serde(default)]
        versions: Vec<String>,
    }
    #[derive(Deserialize)]
    struct GrypeCvss {
        #[serde(default)]
        metrics: Option<GrypeCvssMetrics>,
    }
    #[derive(Deserialize)]
    struct GrypeCvssMetrics {
        #[serde(rename = "baseScore", default)]
        base_score: Option<f32>,
    }
    #[derive(Deserialize)]
    struct GrypeArtifact {
        #[serde(default)]
        name: String,
        #[serde(default)]
        version: String,
    }

    let report: GrypeReport =
        serde_json::from_slice(bytes).map_err(|e| format!("Invalid Grype JSON: {e}"))?;
    let mut dedup = BTreeMap::new();
    for m in report.matches {
        let cvss = m
            .vulnerability
            .cvss
            .iter()
            .filter_map(|c| c.metrics.as_ref()?.base_score)
            .reduce(f32::max);
        let sev = if m.vulnerability.severity.is_empty() {
            cvss.map_or(VulnSeverity::Unknown, severity_from_cvss)
        } else {
            severity_from_label(&m.vulnerability.severity)
        };
        let fixed_version = m
            .vulnerability
            .fix
            .and_then(|f| f.versions.into_iter().find(|v| !v.trim().is_empty()));
        let summary = m
            .vulnerability
            .description
            .as_deref()
            .unwrap_or("")
            .trim()
            .chars()
            .take(240)
            .collect();
        let key = (
            m.vulnerability.id.clone(),
            m.artifact.name.clone(),
            m.artifact.version.clone(),
        );
        dedup.entry(key).or_insert_with(|| Vulnerability {
            id: m.vulnerability.id,
            aliases: Vec::new(),
            severity: sev,
            cvss,
            package: m.artifact.name,
            installed_version: m.artifact.version,
            fixed_version,
            summary,
            url: m.vulnerability.data_source.filter(|u| !u.is_empty()),
        });
    }
    Ok(finalize_vulns(dedup))
}

pub(crate) fn parse_docker_scout_sarif(bytes: &[u8]) -> Result<Vec<Vulnerability>, String> {
    #[derive(Deserialize)]
    struct Sarif {
        #[serde(default)]
        runs: Vec<SarifRun>,
    }
    #[derive(Deserialize)]
    struct SarifRun {
        #[serde(default)]
        tool: SarifTool,
        #[serde(default)]
        results: Vec<SarifResult>,
    }
    #[derive(Deserialize, Default)]
    struct SarifTool {
        #[serde(default)]
        driver: SarifDriver,
    }
    #[derive(Deserialize, Default)]
    struct SarifDriver {
        #[serde(default)]
        rules: Vec<SarifRule>,
    }
    #[derive(Deserialize)]
    struct SarifRule {
        id: String,
        #[serde(rename = "helpUri", default)]
        help_uri: Option<String>,
        #[serde(rename = "shortDescription", default)]
        short_description: Option<SarifMessage>,
        #[serde(default)]
        properties: Option<serde_json::Value>,
    }
    #[derive(Deserialize)]
    struct SarifResult {
        #[serde(rename = "ruleId", default)]
        rule_id: String,
        #[serde(default)]
        message: Option<SarifMessage>,
        #[serde(default)]
        properties: Option<serde_json::Value>,
    }
    #[derive(Deserialize)]
    struct SarifMessage {
        #[serde(default)]
        text: String,
    }

    let sarif: Sarif =
        serde_json::from_slice(bytes).map_err(|e| format!("Invalid Docker Scout SARIF: {e}"))?;
    let mut dedup = BTreeMap::new();
    for run in sarif.runs {
        let mut rules: BTreeMap<String, SarifRule> = BTreeMap::new();
        for rule in run.tool.driver.rules {
            rules.insert(rule.id.clone(), rule);
        }
        for res in run.results {
            let rule = rules.get(&res.rule_id);
            let res_props = res.properties.as_ref();
            let rule_props = rule.and_then(|r| r.properties.as_ref());
            let get_prop = |keys: &[&str]| {
                for props in [res_props, rule_props].into_iter().flatten() {
                    for k in keys {
                        if let Some(v) = props.get(*k) {
                            return Some(v);
                        }
                    }
                }
                None
            };
            let sev_str = get_prop(&["cvssV3_severity", "severity"])
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let cvss = get_prop(&["cvssV3", "security-severity"]).and_then(|v| {
                v.as_f64()
                    .map(|n| n as f32)
                    .or_else(|| v.as_str()?.parse::<f32>().ok())
            });
            let severity = if !sev_str.is_empty() {
                severity_from_label(sev_str)
            } else {
                cvss.map_or(VulnSeverity::Unknown, severity_from_cvss)
            };
            let pkg = get_prop(&["purl", "package"])
                .and_then(|v| v.as_str())
                .unwrap_or("image-package")
                .to_owned();
            let installed = get_prop(&["installed_version"])
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            let fixed = get_prop(&["fixed_version"])
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "not fixed")
                .map(str::to_owned);
            let summary = rule
                .and_then(|r| r.short_description.as_ref().map(|d| d.text.as_str()))
                .or_else(|| res.message.as_ref().map(|m| m.text.as_str()))
                .unwrap_or("")
                .trim()
                .chars()
                .take(240)
                .collect();
            let url = rule.and_then(|r| r.help_uri.clone());
            let key = (res.rule_id.clone(), pkg.clone(), installed.clone());
            dedup.entry(key).or_insert_with(|| Vulnerability {
                id: res.rule_id,
                aliases: Vec::new(),
                severity,
                cvss,
                package: pkg,
                installed_version: installed,
                fixed_version: fixed,
                summary,
                url,
            });
        }
    }
    Ok(finalize_vulns(dedup))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_trivy_json_fixture() {
        let json = br#"{
            "Results": [{
                "Target": "postgres:16-alpine (alpine 3.20)",
                "Vulnerabilities": [
                    {
                        "VulnerabilityID": "CVE-2025-1094",
                        "PkgName": "openssl",
                        "InstalledVersion": "3.3.0-r0",
                        "FixedVersion": "3.3.2-r0",
                        "Severity": "CRITICAL",
                        "Title": "OpenSSL buffer overflow",
                        "PrimaryURL": "https://avd.aquasec.com/nvd/cve-2025-1094",
                        "CVSS": { "nvd": { "V3Score": 9.8 } }
                    },
                    {
                        "VulnerabilityID": "CVE-2025-2222",
                        "PkgName": "zlib",
                        "InstalledVersion": "1.3.1-r0",
                        "Severity": "LOW",
                        "Title": "Minor bug"
                    }
                ]
            }]
        }"#;
        let vulns = parse_trivy_json(json).unwrap();
        assert_eq!(vulns.len(), 2);
        assert_eq!(vulns[0].id, "CVE-2025-1094");
        assert_eq!(vulns[0].severity, VulnSeverity::Critical);
        assert_eq!(vulns[0].cvss, Some(9.8));
        assert_eq!(vulns[0].fixed_version.as_deref(), Some("3.3.2-r0"));
        assert_eq!(vulns[1].severity, VulnSeverity::Low);
        assert_eq!(vulns[1].fixed_version, None);
    }

    #[test]
    fn parses_grype_json_fixture() {
        let json = br#"{
            "matches": [{
                "vulnerability": {
                    "id": "CVE-2024-9999",
                    "severity": "High",
                    "description": "Remote issue",
                    "dataSource": "https://nvd.nist.gov/vuln/detail/CVE-2024-9999",
                    "fix": { "versions": ["1.2.4"] },
                    "cvss": [{ "metrics": { "baseScore": 8.1 } }]
                },
                "artifact": { "name": "curl", "version": "1.2.3" }
            }]
        }"#;
        let vulns = parse_grype_json(json).unwrap();
        assert_eq!(vulns.len(), 1);
        assert_eq!(vulns[0].id, "CVE-2024-9999");
        assert_eq!(vulns[0].severity, VulnSeverity::High);
        assert_eq!(vulns[0].fixed_version.as_deref(), Some("1.2.4"));
        assert_eq!(vulns[0].package, "curl");
    }

    #[test]
    fn parses_docker_scout_sarif_fixture() {
        let json = br#"{
            "runs": [{
                "tool": {
                    "driver": {
                        "rules": [{
                            "id": "CVE-2025-0001",
                            "helpUri": "https://scout.docker.com/v/CVE-2025-0001",
                            "shortDescription": { "text": "Scout finding" },
                            "properties": { "cvssV3_severity": "MEDIUM", "cvssV3": 5.3 }
                        }]
                    }
                },
                "results": [{
                    "ruleId": "CVE-2025-0001",
                    "properties": {
                        "package": "busybox",
                        "installed_version": "1.36.0",
                        "fixed_version": "1.36.1"
                    }
                }]
            }]
        }"#;
        let vulns = parse_docker_scout_sarif(json).unwrap();
        assert_eq!(vulns.len(), 1);
        assert_eq!(vulns[0].severity, VulnSeverity::Medium);
        assert_eq!(vulns[0].package, "busybox");
        assert_eq!(vulns[0].fixed_version.as_deref(), Some("1.36.1"));
    }
}
