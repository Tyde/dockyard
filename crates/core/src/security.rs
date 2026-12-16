//! Security vulnerability scanning and image update suggestion contracts.

use serde::{Deserialize, Serialize};

use crate::ids::ResourceId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VulnSeverity {
    Low,
    Medium,
    High,
    Critical,
    #[serde(other)]
    #[default]
    Unknown,
}

impl VulnSeverity {
    const fn rank(self) -> u8 {
        match self {
            VulnSeverity::Unknown => 0,
            VulnSeverity::Low => 1,
            VulnSeverity::Medium => 2,
            VulnSeverity::High => 3,
            VulnSeverity::Critical => 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            VulnSeverity::Critical => "CRIT",
            VulnSeverity::High => "HIGH",
            VulnSeverity::Medium => "MED",
            VulnSeverity::Low => "LOW",
            VulnSeverity::Unknown => "UNK",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            VulnSeverity::Critical => "Critical",
            VulnSeverity::High => "High",
            VulnSeverity::Medium => "Medium",
            VulnSeverity::Low => "Low",
            VulnSeverity::Unknown => "Unknown",
        }
    }
}

impl Ord for VulnSeverity {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.rank().cmp(&other.rank())
    }
}

impl PartialOrd for VulnSeverity {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct InstalledPackage {
    pub ecosystem: String,
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ContainerPackageInventory {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    #[serde(default)]
    pub packages: Vec<InstalledPackage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Vulnerability {
    pub id: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub severity: VulnSeverity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cvss: Option<f32>,
    pub package: String,
    pub installed_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_version: Option<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanSource {
    TrivyCli,
    GrypeCli,
    DockerScoutCli,
    OsvContainerPackages,
    OsvOciSbom,
    Simulated,
    #[serde(other)]
    Unknown,
}

impl ScanSource {
    pub fn label(self) -> &'static str {
        match self {
            ScanSource::TrivyCli => "Trivy CLI",
            ScanSource::GrypeCli => "Grype CLI",
            ScanSource::DockerScoutCli => "Docker Scout",
            ScanSource::OsvContainerPackages => "OSV.dev (packages)",
            ScanSource::OsvOciSbom => "OSV.dev (OCI SBOM)",
            ScanSource::Simulated => "Simulated",
            ScanSource::Unknown => "Unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageUpdateSuggestion {
    pub current_ref: String,
    pub current_tag: String,
    pub suggested_tag: String,
    pub suggested_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub major_tag: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VulnCounts {
    pub critical: usize,
    pub high: usize,
    pub medium: usize,
    pub low: usize,
    pub unknown: usize,
}

impl VulnCounts {
    pub fn total(self) -> usize {
        self.critical + self.high + self.medium + self.low + self.unknown
    }

    pub fn worst_severity(self) -> Option<VulnSeverity> {
        if self.critical > 0 {
            Some(VulnSeverity::Critical)
        } else if self.high > 0 {
            Some(VulnSeverity::High)
        } else if self.medium > 0 {
            Some(VulnSeverity::Medium)
        } else if self.low > 0 {
            Some(VulnSeverity::Low)
        } else if self.unknown > 0 {
            Some(VulnSeverity::Unknown)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContainerScanReport {
    pub container_id: ResourceId,
    pub container_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    pub image_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_digest: Option<String>,
    pub scanned_at: jiff::Timestamp,
    pub source: ScanSource,
    #[serde(default)]
    pub vulnerabilities: Vec<Vulnerability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<ImageUpdateSuggestion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl ContainerScanReport {
    pub fn counts(&self) -> VulnCounts {
        let mut counts = VulnCounts::default();
        for vuln in &self.vulnerabilities {
            match vuln.severity {
                VulnSeverity::Critical => counts.critical += 1,
                VulnSeverity::High => counts.high += 1,
                VulnSeverity::Medium => counts.medium += 1,
                VulnSeverity::Low => counts.low += 1,
                VulnSeverity::Unknown => counts.unknown += 1,
            }
        }
        counts
    }

    pub fn fixable_count(&self) -> usize {
        self.vulnerabilities
            .iter()
            .filter(|v| v.fixed_version.is_some())
            .count()
    }

    pub fn worst_severity(&self) -> Option<VulnSeverity> {
        self.counts().worst_severity()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScannerStatus {
    #[serde(default)]
    pub available_clis: Vec<String>,
    #[serde(default)]
    pub builtin_osv: bool,
    #[serde(default)]
    pub simulated: bool,
}

impl ScannerStatus {
    pub fn summary_label(&self) -> String {
        if self.simulated {
            return "Simulated".to_owned();
        }
        if let Some(first) = self.available_clis.first() {
            if self.builtin_osv {
                format!("{first} + OSV.dev")
            } else {
                first.clone()
            }
        } else if self.builtin_osv {
            "OSV.dev".to_owned()
        } else {
            "Unavailable".to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{BackendId, ResourceKind};

    #[test]
    fn severity_ordering_and_unknown_fallback() {
        assert!(VulnSeverity::Unknown < VulnSeverity::Low);
        assert!(VulnSeverity::Low < VulnSeverity::Medium);
        assert!(VulnSeverity::Medium < VulnSeverity::High);
        assert!(VulnSeverity::High < VulnSeverity::Critical);
        let parsed: VulnSeverity = serde_json::from_str("\"future_level\"").unwrap();
        assert_eq!(parsed, VulnSeverity::Unknown);
    }

    #[test]
    fn report_counts_and_serde_roundtrip() {
        let id = ResourceId::new(
            &BackendId("docker:local".into()),
            ResourceKind::Container,
            "c1",
        );
        let report = ContainerScanReport {
            container_id: id,
            container_name: "db-1".into(),
            service_name: Some("postgres".into()),
            project_name: Some("dev-stack".into()),
            image_ref: "postgres:16-alpine".into(),
            image_digest: Some("sha256:abc".into()),
            scanned_at: jiff::Timestamp::UNIX_EPOCH,
            source: ScanSource::OsvContainerPackages,
            vulnerabilities: vec![
                Vulnerability {
                    id: "CVE-2025-1094".into(),
                    aliases: vec!["GHSA-1".into()],
                    severity: VulnSeverity::Critical,
                    cvss: Some(9.8),
                    package: "openssl".into(),
                    installed_version: "3.3.0-r0".into(),
                    fixed_version: Some("3.3.2-r0".into()),
                    summary: "Buffer overflow".into(),
                    url: Some("https://osv.dev/vulnerability/CVE-2025-1094".into()),
                },
                Vulnerability {
                    id: "CVE-2025-2000".into(),
                    aliases: Vec::new(),
                    severity: VulnSeverity::Medium,
                    cvss: None,
                    package: "zlib".into(),
                    installed_version: "1.3.0".into(),
                    fixed_version: None,
                    summary: "Minor issue".into(),
                    url: None,
                },
            ],
            update: Some(ImageUpdateSuggestion {
                current_ref: "postgres:16-alpine".into(),
                current_tag: "16-alpine".into(),
                suggested_tag: "16.8-alpine".into(),
                suggested_ref: "postgres:16.8-alpine".into(),
                major_tag: Some("17.4-alpine".into()),
                reason: "1 of 2 vulnerabilities have upstream fixes".into(),
            }),
            note: None,
        };
        let counts = report.counts();
        assert_eq!(counts.total(), 2);
        assert_eq!(counts.critical, 1);
        assert_eq!(counts.medium, 1);
        assert_eq!(report.fixable_count(), 1);
        assert_eq!(report.worst_severity(), Some(VulnSeverity::Critical));

        let json = serde_json::to_string(&report).unwrap();
        let back: ContainerScanReport = serde_json::from_str(&json).unwrap();
        assert_eq!(report, back);

        let inv = ContainerPackageInventory {
            os_name: Some("alpine".into()),
            os_version: Some("3.20".into()),
            packages: vec![InstalledPackage {
                ecosystem: "Alpine:v3.20".into(),
                name: "openssl".into(),
                version: "3.3.0-r0".into(),
            }],
            note: None,
        };
        let inv_json = serde_json::to_string(&inv).unwrap();
        assert_eq!(
            serde_json::from_str::<ContainerPackageInventory>(&inv_json).unwrap(),
            inv
        );
    }
}
