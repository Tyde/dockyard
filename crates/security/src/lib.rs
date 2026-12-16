//! Hybrid container vulnerability scanner and image update advisor.
//!
//! Combines optional external CLI scanners (`trivy`, `grype`, `docker scout`) with a
//! built-in zero-install OSV.dev scanner backed by container OS package extraction and
//! OCI SPDX SBOM attestations, plus registry tag update suggestions.

pub mod cli;
pub mod fake;
pub mod osv;
pub mod sbom;
pub mod suggest;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dockyard_core::{
    ContainerPackageInventory, ContainerScanReport, ImageUpdateSuggestion, ResourceId, ScanSource,
    ScannerStatus, Vulnerability,
};
use dockyard_editor::{ImageContextLookupFn, ImageLookupFn, LocalImageContext};
use parking_lot::RwLock;
use tokio::sync::Notify;

use crate::cli::DetectedScanners;
use crate::osv::OsvClient;
use crate::sbom::SbomClient;
use crate::suggest::suggest_update;

const DIGEST_CACHE_TTL: Duration = Duration::from_secs(900);
const MAX_CACHE_ENTRIES: usize = 512;

#[derive(Debug, Clone)]
pub struct ScanInput {
    pub container_id: ResourceId,
    pub container_name: String,
    pub service_name: Option<String>,
    pub project_name: Option<String>,
    pub image_ref: String,
    pub image_digest: Option<String>,
    pub local_context: Option<LocalImageContext>,
    pub is_remote_host: bool,
}

pub type PackageInspectorFn = Arc<
    dyn Fn(
            ResourceId,
        )
            -> Pin<Box<dyn Future<Output = Result<ContainerPackageInventory, String>> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone)]
struct CachedScan {
    at: Instant,
    source: ScanSource,
    vulnerabilities: Vec<Vulnerability>,
    update: Option<ImageUpdateSuggestion>,
    note: Option<String>,
}

pub struct Scanner {
    detected: tokio::sync::OnceCell<DetectedScanners>,
    osv: OsvClient,
    sbom: SbomClient,
    lookup: ImageContextLookupFn,
    cache: RwLock<HashMap<String, CachedScan>>,
    inflight: tokio::sync::Mutex<HashMap<String, Arc<Notify>>>,
}

impl Scanner {
    pub fn new(lookup: ImageLookupFn) -> Self {
        Self::new_with_context(Arc::new(move |image_ref, _local_ctx| lookup(image_ref)))
    }

    pub fn new_with_context(lookup: ImageContextLookupFn) -> Self {
        Self {
            detected: tokio::sync::OnceCell::new(),
            osv: OsvClient::new(),
            sbom: SbomClient::new(),
            lookup,
            cache: RwLock::new(HashMap::new()),
            inflight: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    pub fn status(&self) -> ScannerStatus {
        let available_clis = self
            .detected
            .get()
            .map(DetectedScanners::names)
            .unwrap_or_default();
        ScannerStatus {
            available_clis,
            builtin_osv: true,
            simulated: false,
        }
    }

    pub async fn detect_scanners(&self) -> ScannerStatus {
        let detected = self.detected_scanners().await;
        ScannerStatus {
            available_clis: detected.names(),
            builtin_osv: true,
            simulated: false,
        }
    }

    async fn detected_scanners(&self) -> &DetectedScanners {
        self.detected.get_or_init(cli::detect_scanners).await
    }

    pub fn clear_cache(&self) {
        self.cache.write().clear();
    }

    pub async fn scan(
        &self,
        input: ScanInput,
        inspector: &PackageInspectorFn,
        force: bool,
    ) -> ContainerScanReport {
        let cache_key = cache_key_for(&input);
        let lookup = self.lookup.clone();
        let osv = self.osv.clone();
        let sbom = self.sbom.clone();
        let detected = self.detected_scanners().await.clone();

        self.scan_with(input, force, cache_key, |inp| {
            let inspector = inspector.clone();
            let lookup = lookup.clone();
            let osv = osv.clone();
            let sbom = sbom.clone();
            let detected = detected.clone();
            async move { run_hybrid_scan(&detected, &osv, &sbom, &lookup, &inspector, &inp).await }
        })
        .await
    }

    async fn scan_with<F, Fut>(
        &self,
        input: ScanInput,
        force: bool,
        cache_key: String,
        runner: F,
    ) -> ContainerScanReport
    where
        F: FnOnce(ScanInput) -> Fut,
        Fut: Future<Output = CachedScan>,
    {
        if !force && let Some(cached) = self.cached(&cache_key) {
            return report_from_cached(input, cached);
        }

        loop {
            let waiter = {
                let mut map = self.inflight.lock().await;
                if !force && let Some(cached) = self.cached(&cache_key) {
                    return report_from_cached(input, cached);
                }
                if let Some(existing) = map.get(&cache_key) {
                    Some(existing.clone())
                } else {
                    map.insert(cache_key.clone(), Arc::new(Notify::new()));
                    None
                }
            };

            if let Some(notify) = waiter {
                notify.notified().await;
                if let Some(cached) = self.cached(&cache_key) {
                    return report_from_cached(input, cached);
                }
                // Previous attempt didn't populate cache (unexpected); retry as leader.
                continue;
            }

            let outcome = runner(input.clone()).await;
            self.store_cached(cache_key.clone(), outcome.clone());
            let notify = self.inflight.lock().await.remove(&cache_key);
            if let Some(n) = notify {
                n.notify_waiters();
            }
            return report_from_cached(input, outcome);
        }
    }

    fn cached(&self, key: &str) -> Option<CachedScan> {
        let g = self.cache.read();
        g.get(key)
            .filter(|entry| entry.at.elapsed() < DIGEST_CACHE_TTL)
            .cloned()
    }

    fn store_cached(&self, key: String, entry: CachedScan) {
        let mut g = self.cache.write();
        if g.len() >= MAX_CACHE_ENTRIES {
            let cutoff = Instant::now() - DIGEST_CACHE_TTL;
            g.retain(|_, v| v.at > cutoff);
            if g.len() >= MAX_CACHE_ENTRIES {
                g.clear();
            }
        }
        g.insert(key, entry);
    }
}

fn cache_key_for(input: &ScanInput) -> String {
    let digest = input.image_digest.as_deref().unwrap_or("");
    format!("{}|{}", input.image_ref.trim(), digest.trim())
}

fn report_from_cached(input: ScanInput, cached: CachedScan) -> ContainerScanReport {
    ContainerScanReport {
        container_id: input.container_id,
        container_name: input.container_name,
        service_name: input.service_name,
        project_name: input.project_name,
        image_ref: input.image_ref,
        image_digest: input.image_digest,
        scanned_at: jiff::Timestamp::now(),
        source: cached.source,
        vulnerabilities: cached.vulnerabilities,
        update: cached.update,
        note: cached.note,
    }
}

async fn run_hybrid_scan(
    detected: &DetectedScanners,
    osv: &OsvClient,
    sbom: &SbomClient,
    lookup: &ImageContextLookupFn,
    inspector: &PackageInspectorFn,
    input: &ScanInput,
) -> CachedScan {
    let update_fut = (lookup)(input.image_ref.clone(), input.local_context.clone());
    let scan_fut = async {
        if let Some((source, vulns)) =
            cli::scan_with_cli(detected, &input.image_ref, input.is_remote_host).await
        {
            return (source, vulns, None);
        }

        let mut notes: Vec<String> = Vec::new();
        match inspector(input.container_id.clone()).await {
            Ok(inv) => {
                if let Some(n) = inv.note {
                    notes.push(n);
                }
                if !inv.packages.is_empty() {
                    match osv.query_packages(&inv.packages).await {
                        Ok(vulns) => {
                            return (ScanSource::OsvContainerPackages, vulns, join_notes(notes));
                        }
                        Err(err) => notes.push(err),
                    }
                } else {
                    notes.push("No OS package database found inside container.".into());
                }
            }
            Err(err) => {
                notes.push(format!("Package inspection unavailable: {err}"));
            }
        }

        let sbom_pkgs = sbom
            .fetch_packages(&input.image_ref, input.image_digest.as_deref())
            .await;
        if !sbom_pkgs.is_empty() {
            match osv.query_packages(&sbom_pkgs).await {
                Ok(vulns) => {
                    return (ScanSource::OsvOciSbom, vulns, None);
                }
                Err(err) => notes.push(err),
            }
        }

        (
            ScanSource::OsvContainerPackages,
            Vec::new(),
            join_notes(notes),
        )
    };

    let (update_info, (source, vulnerabilities, scan_note)) = tokio::join!(update_fut, scan_fut);
    let (update, suggest_note) = suggest_update(&input.image_ref, &update_info, &vulnerabilities);
    let note = scan_note.or(suggest_note);

    CachedScan {
        at: Instant::now(),
        source,
        vulnerabilities,
        update,
        note,
    }
}

fn join_notes(notes: Vec<String>) -> Option<String> {
    if notes.is_empty() {
        None
    } else {
        Some(notes.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{BackendId, ResourceKind, VulnSeverity};
    use dockyard_editor::{ImageUpdateInfo, ImageUpdateStatus};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn test_lookup() -> ImageLookupFn {
        Arc::new(|image_ref| {
            Box::pin(async move {
                ImageUpdateInfo {
                    status: ImageUpdateStatus::UpToDate,
                    registry: "docker.io".into(),
                    repository: image_ref,
                    current_tag: "1.0.0".into(),
                    recommended: None,
                    newer_versions: Vec::new(),
                    all_tags: Vec::new(),
                    closest_version: None,
                    remote_tag: None,
                    note: None,
                }
            })
        })
    }

    fn test_input(container_key: &str) -> ScanInput {
        ScanInput {
            container_id: ResourceId::new(
                &BackendId("docker:local".into()),
                ResourceKind::Container,
                container_key,
            ),
            container_name: format!("c-{container_key}"),
            service_name: None,
            project_name: None,
            image_ref: "nginx:1.27.3".into(),
            image_digest: Some("sha256:shared-digest".into()),
            local_context: None,
            is_remote_host: false,
        }
    }

    #[tokio::test]
    async fn digest_cache_deduplicates_concurrent_and_repeated_scans_and_respects_force() {
        let scanner = Arc::new(Scanner::new(test_lookup()));
        let runs = Arc::new(AtomicUsize::new(0));

        let make_runner = |runs: Arc<AtomicUsize>| {
            move |_inp: ScanInput| {
                let runs = runs.clone();
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    CachedScan {
                        at: Instant::now(),
                        source: ScanSource::OsvContainerPackages,
                        vulnerabilities: vec![Vulnerability {
                            id: "CVE-2025-1".into(),
                            aliases: Vec::new(),
                            severity: VulnSeverity::High,
                            cvss: Some(7.5),
                            package: "openssl".into(),
                            installed_version: "3.0.0".into(),
                            fixed_version: Some("3.0.1".into()),
                            summary: "test".into(),
                            url: None,
                        }],
                        update: None,
                        note: None,
                    }
                }
            }
        };

        let s1 = scanner.clone();
        let s2 = scanner.clone();
        let r1 = runs.clone();
        let r2 = runs.clone();
        let inp1 = test_input("c1");
        let inp2 = test_input("c2");
        let k1 = cache_key_for(&inp1);
        let k2 = cache_key_for(&inp2);
        let (res1, res2) = tokio::join!(
            s1.scan_with(inp1, false, k1, make_runner(r1)),
            s2.scan_with(inp2, false, k2, make_runner(r2)),
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(res1.vulnerabilities.len(), 1);
        assert_eq!(res2.vulnerabilities.len(), 1);
        assert_eq!(res1.container_name, "c-c1");
        assert_eq!(res2.container_name, "c-c2");

        // Force bypasses cache.
        let inp3 = test_input("c1");
        let k3 = cache_key_for(&inp3);
        let _ = scanner
            .scan_with(inp3, true, k3, make_runner(runs.clone()))
            .await;
        assert_eq!(runs.load(Ordering::SeqCst), 2);

        scanner.clear_cache();
        let inp4 = test_input("c1");
        let k4 = cache_key_for(&inp4);
        let _ = scanner
            .scan_with(inp4, false, k4, make_runner(runs.clone()))
            .await;
        assert_eq!(runs.load(Ordering::SeqCst), 3);
    }
}
