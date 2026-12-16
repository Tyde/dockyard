//! Deterministic offline scanner used in `--fake` mode and UI tests.

use std::sync::Arc;

use dockyard_core::{ContainerScanReport, ScanSource, ScannerStatus, VulnSeverity, Vulnerability};
use dockyard_editor::{ImageContextLookupFn, ImageLookupFn};

use crate::{ScanInput, suggest::suggest_update};

#[derive(Clone)]
pub struct FakeScanner {
    lookup: ImageContextLookupFn,
}

impl FakeScanner {
    pub fn new(lookup: ImageLookupFn) -> Self {
        Self::new_with_context(Arc::new(move |image_ref, _local_ctx| lookup(image_ref)))
    }

    pub fn new_with_context(lookup: ImageContextLookupFn) -> Self {
        Self { lookup }
    }

    pub fn status(&self) -> ScannerStatus {
        ScannerStatus {
            available_clis: Vec::new(),
            builtin_osv: false,
            simulated: true,
        }
    }

    pub async fn scan(&self, input: ScanInput) -> ContainerScanReport {
        let vulnerabilities = simulated_vulns(&input.image_ref);
        let update_info = (self.lookup)(input.image_ref.clone(), input.local_context.clone()).await;
        let (update, suggest_note) =
            suggest_update(&input.image_ref, &update_info, &vulnerabilities);
        let note = suggest_note.or_else(|| {
            (vulnerabilities.is_empty() && update.is_none() && !is_known_fixture(&input.image_ref))
                .then(|| "Simulated scanner has no advisories for this image.".to_owned())
        });

        ContainerScanReport {
            container_id: input.container_id,
            container_name: input.container_name,
            service_name: input.service_name,
            project_name: input.project_name,
            image_ref: input.image_ref,
            image_digest: input.image_digest,
            scanned_at: jiff::Timestamp::now(),
            source: ScanSource::Simulated,
            vulnerabilities,
            update,
            note,
        }
    }
}

fn is_known_fixture(image_ref: &str) -> bool {
    image_ref.starts_with("postgres:")
        || image_ref.starts_with("shop/api:")
        || image_ref.starts_with("shop/web:")
        || image_ref.starts_with("shop/worker:")
        || image_ref.starts_with("redis:")
}

fn simulated_vulns(image_ref: &str) -> Vec<Vulnerability> {
    if image_ref.starts_with("postgres:16") {
        vec![
            Vulnerability {
                id: "CVE-2025-1094".into(),
                aliases: vec!["GHSA-pg-1094".into()],
                severity: VulnSeverity::Critical,
                cvss: Some(9.8),
                package: "postgresql".into(),
                installed_version: "16.4-r0".into(),
                fixed_version: Some("16.8-r0".into()),
                summary: "Improper neutralization of quoting syntax in PostgreSQL libpq/PL/pgSQL."
                    .into(),
                url: Some("https://osv.dev/vulnerability/CVE-2025-1094".into()),
            },
            Vulnerability {
                id: "CVE-2024-12797".into(),
                aliases: Vec::new(),
                severity: VulnSeverity::High,
                cvss: Some(7.5),
                package: "openssl".into(),
                installed_version: "3.3.0-r0".into(),
                fixed_version: Some("3.3.2-r1".into()),
                summary: "RFC7250 handshakes with unauthenticated servers fail to abort properly."
                    .into(),
                url: Some("https://osv.dev/vulnerability/CVE-2024-12797".into()),
            },
            Vulnerability {
                id: "CVE-2024-5535".into(),
                aliases: Vec::new(),
                severity: VulnSeverity::High,
                cvss: Some(7.4),
                package: "libssl3".into(),
                installed_version: "3.3.0-r0".into(),
                fixed_version: Some("3.3.2-r0".into()),
                summary: "SSL_select_next_proto buffer overread on empty client ALPN list.".into(),
                url: Some("https://osv.dev/vulnerability/CVE-2024-5535".into()),
            },
        ]
    } else if image_ref.starts_with("shop/api:1.14") {
        vec![
            Vulnerability {
                id: "CVE-2024-45337".into(),
                aliases: vec!["GO-2024-3333".into()],
                severity: VulnSeverity::High,
                cvss: Some(8.2),
                package: "golang.org/x/crypto".into(),
                installed_version: "0.28.0".into(),
                fixed_version: Some("0.31.0".into()),
                summary: "Misuse of ServerConfig.PublicKeyCallback may bypass authorization."
                    .into(),
                url: Some("https://osv.dev/vulnerability/GO-2024-3333".into()),
            },
            Vulnerability {
                id: "CVE-2024-45338".into(),
                aliases: vec!["GO-2024-3334".into()],
                severity: VulnSeverity::Medium,
                cvss: Some(5.3),
                package: "golang.org/x/net".into(),
                installed_version: "0.30.0".into(),
                fixed_version: Some("0.33.0".into()),
                summary: "Non-linear parsing of case-insensitive content in html parser.".into(),
                url: Some("https://osv.dev/vulnerability/GO-2024-3334".into()),
            },
        ]
    } else if image_ref.starts_with("shop/web:2.3.0") {
        vec![Vulnerability {
            id: "CVE-2024-52798".into(),
            aliases: vec!["GHSA-web-52798".into()],
            severity: VulnSeverity::Medium,
            cvss: Some(6.1),
            package: "path-to-regexp".into(),
            installed_version: "0.1.7".into(),
            fixed_version: Some("0.1.12".into()),
            summary: "Backtracking regular expression causes inefficient route matching.".into(),
            url: Some("https://osv.dev/vulnerability/CVE-2024-52798".into()),
        }]
    } else if image_ref.starts_with("shop/worker:1.14") {
        vec![Vulnerability {
            id: "CVE-2024-45337".into(),
            aliases: vec!["GO-2024-3333".into()],
            severity: VulnSeverity::High,
            cvss: Some(8.2),
            package: "golang.org/x/crypto".into(),
            installed_version: "0.28.0".into(),
            fixed_version: Some("0.31.0".into()),
            summary: "Misuse of ServerConfig.PublicKeyCallback may bypass authorization.".into(),
            url: Some("https://osv.dev/vulnerability/GO-2024-3333".into()),
        }]
    } else {
        Vec::new()
    }
}
