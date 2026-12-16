//! Application-level security scanner hosts bridging `dockyard-security` with `Store` & `Backend`.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dockyard_core::{
    Command, CommandEnvelope, CommandId, ContainerPackageInventory, ContainerScanReport,
    ResourceId, ScannerStatus, Store, StoreChange,
};
use dockyard_security::{PackageInspectorFn, ScanInput, Scanner, fake::FakeScanner};
use dockyard_ui::{ScanTarget, SecurityHost};
use tokio::sync::mpsc;

const PACKAGE_INSPECT_TIMEOUT: Duration = Duration::from_secs(20);

// Use the middle of the CommandId space so package-inspection requests never collide with
// log subscriptions (counting up from 1) or UI commands (counting down from u64::MAX).
static NEXT_PKG_CMD_ID: AtomicU64 = AtomicU64::new(u64::MAX / 2);

fn next_package_cmd_id() -> CommandId {
    CommandId(NEXT_PKG_CMD_ID.fetch_sub(1, Ordering::Relaxed))
}

#[derive(Clone)]
struct ActiveBackend {
    commands: mpsc::Sender<CommandEnvelope>,
    is_remote: bool,
}

pub(crate) struct LiveSecurityHost {
    rt: tokio::runtime::Handle,
    store: Store,
    active: Arc<Mutex<Option<ActiveBackend>>>,
    scanner: Arc<Scanner>,
}

impl LiveSecurityHost {
    pub(crate) fn new(rt: tokio::runtime::Handle, store: Store) -> Arc<Self> {
        let scanner = Arc::new(Scanner::new_with_context(
            dockyard_compose::registry::live_lookup_with_context(),
        ));
        let probe = scanner.clone();
        rt.spawn(async move {
            let _ = probe.detect_scanners().await;
        });
        Arc::new(Self {
            rt,
            store,
            active: Arc::new(Mutex::new(None)),
            scanner,
        })
    }

    pub(crate) fn set_active(&self, commands: mpsc::Sender<CommandEnvelope>, is_remote: bool) {
        *self.active.lock().unwrap() = Some(ActiveBackend {
            commands,
            is_remote,
        });
        self.scanner.clear_cache();
    }
}

impl SecurityHost for LiveSecurityHost {
    fn status(&self) -> ScannerStatus {
        self.scanner.status()
    }

    fn scan_container(
        &self,
        target: ScanTarget,
        force: bool,
    ) -> Pin<Box<dyn Future<Output = ContainerScanReport> + Send>> {
        let rt = self.rt.clone();
        let store = self.store.clone();
        let active = self.active.lock().unwrap().clone();
        let scanner = self.scanner.clone();
        Box::pin(async move {
            let local_context = (target.container_id.kind
                == dockyard_core::ResourceKind::Container)
                .then(|| store.get(&target.container_id))
                .flatten()
                .map(|c| dockyard_ui::local_image_context_for_container(&store, &c))
                .filter(|c| !c.is_empty());
            let is_remote_host = active.as_ref().is_some_and(|a| a.is_remote);
            let commands = active.map(|a| a.commands);
            let inspector: PackageInspectorFn = Arc::new(move |target_id: ResourceId| {
                let store = store.clone();
                let commands = commands.clone();
                Box::pin(async move {
                    let Some(commands) = commands else {
                        return Err("No active backend connection".into());
                    };
                    let inspect_id = if target_id.kind == dockyard_core::ResourceKind::Image {
                        match resolve_container_for_image(&store, &target_id) {
                            Some(cid) => cid,
                            None => {
                                return Ok(ContainerPackageInventory {
                                    os_name: None,
                                    os_version: None,
                                    packages: Vec::new(),
                                    note: Some(
                                        "No container uses this image on the current host; \
                                         only registry SBOM and tag checks are available."
                                            .into(),
                                    ),
                                });
                            }
                        }
                    } else {
                        target_id
                    };
                    inspect_container_packages(&store, &commands, inspect_id).await
                })
            });

            let input = ScanInput {
                container_id: target.container_id.clone(),
                container_name: target.container_name.clone(),
                service_name: target.service_name.clone(),
                project_name: target.project_name.clone(),
                image_ref: target.image_ref.clone(),
                image_digest: target.image_digest.clone(),
                local_context,
                is_remote_host,
            };

            let handle = rt.spawn(async move { scanner.scan(input, &inspector, force).await });
            match handle.await {
                Ok(report) => report,
                Err(_) => ContainerScanReport {
                    container_id: target.container_id,
                    container_name: target.container_name,
                    service_name: target.service_name,
                    project_name: target.project_name,
                    image_ref: target.image_ref,
                    image_digest: target.image_digest,
                    scanned_at: jiff::Timestamp::now(),
                    source: dockyard_core::ScanSource::OsvContainerPackages,
                    vulnerabilities: Vec::new(),
                    update: None,
                    note: Some("Security scan task terminated unexpectedly.".into()),
                },
            }
        })
    }

    fn clear_cache(&self) {
        self.scanner.clear_cache();
    }
}

fn resolve_container_for_image(store: &Store, image_id: &ResourceId) -> Option<ResourceId> {
    if image_id.kind != dockyard_core::ResourceKind::Image {
        return None;
    }
    let mut tags: Vec<String> = Vec::new();
    if let Some(img) = store.get(image_id) {
        if let Some(arr) = img.detail.get("repo_tags").and_then(|v| v.as_array()) {
            for t in arr.iter().filter_map(|v| v.as_str().map(str::trim)) {
                if !t.is_empty() && t != "<none>:<none>" && t != "<none>" {
                    tags.push(t.to_owned());
                }
            }
        }
        if let Some(t) = img
            .detail
            .get("tag")
            .and_then(|v| v.as_str())
            .map(str::trim)
            && !t.is_empty()
            && t != "<none>:<none>"
            && t != "<none>"
        {
            tags.push(t.to_owned());
        }
        let name = img.name.trim();
        if !name.is_empty() && name != "<none>:<none>" && name != "<none>" {
            tags.push(name.to_owned());
        }
    }

    let img_key = image_id.key.as_str();
    let mut fallback_stopped = None;
    for cid in store.by_kind(&image_id.backend, dockyard_core::ResourceKind::Container) {
        let Some(cs) = store.get(&cid) else {
            continue;
        };
        let digest_matches = cs
            .detail
            .get("image_digest")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .is_some_and(|d| {
                !d.is_empty() && (d == img_key || d.starts_with(img_key) || img_key.starts_with(d))
            });
        let tag_matches = cs
            .detail
            .get("image")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .is_some_and(|t| tags.iter().any(|cand| cand == t));
        if !digest_matches && !tag_matches {
            continue;
        }
        let running = cs
            .detail
            .get("running")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if running {
            return Some(cid);
        }
        if fallback_stopped.is_none() {
            fallback_stopped = Some(cid);
        }
    }
    fallback_stopped
}

pub(crate) async fn inspect_container_packages(
    store: &Store,
    commands: &mpsc::Sender<CommandEnvelope>,
    container_id: ResourceId,
) -> Result<ContainerPackageInventory, String> {
    let cmd_id = next_package_cmd_id();
    let mut rx = store.subscribe();
    store.watch_container_packages(cmd_id);

    if commands
        .send(CommandEnvelope {
            id: cmd_id,
            cmd: Command::InspectContainerPackages(container_id),
        })
        .await
        .is_err()
    {
        store.forget_container_packages(cmd_id);
        return Err("Backend command channel closed".into());
    }

    let wait = async {
        loop {
            if let Some(done) = store.command_result(cmd_id) {
                return done.map_err(|e| e.to_string());
            }
            match rx.recv().await {
                Ok(StoreChange::CommandDone(id)) if id == cmd_id => {
                    return match store.command_result(cmd_id) {
                        Some(res) => res.map_err(|e| e.to_string()),
                        None => Ok(()),
                    };
                }
                Ok(_) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    if let Some(done) = store.command_result(cmd_id) {
                        return done.map_err(|e| e.to_string());
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    return Err("Store event channel closed".into());
                }
            }
        }
    };

    let outcome = tokio::time::timeout(PACKAGE_INSPECT_TIMEOUT, wait).await;
    match outcome {
        Ok(Ok(())) => {
            let inv = store.take_container_packages(cmd_id);
            store.forget_container_packages(cmd_id);
            inv.ok_or_else(|| "Backend returned no package inventory".into())
        }
        Ok(Err(err)) => {
            store.forget_container_packages(cmd_id);
            Err(err)
        }
        Err(_) => {
            store.forget_container_packages(cmd_id);
            Err("Package inspection timed out".into())
        }
    }
}

pub(crate) struct FakeSecurityHost {
    rt: tokio::runtime::Handle,
    scanner: FakeScanner,
}

impl FakeSecurityHost {
    pub(crate) fn new(rt: tokio::runtime::Handle) -> Arc<Self> {
        Arc::new(Self {
            rt,
            scanner: FakeScanner::new_with_context(
                dockyard_compose::registry::fake_lookup_with_context(),
            ),
        })
    }
}

impl SecurityHost for FakeSecurityHost {
    fn status(&self) -> ScannerStatus {
        self.scanner.status()
    }

    fn scan_container(
        &self,
        target: ScanTarget,
        _force: bool,
    ) -> Pin<Box<dyn Future<Output = ContainerScanReport> + Send>> {
        let rt = self.rt.clone();
        let scanner = self.scanner.clone();
        let input = ScanInput {
            container_id: target.container_id,
            container_name: target.container_name,
            service_name: target.service_name,
            project_name: target.project_name,
            image_ref: target.image_ref,
            image_digest: target.image_digest,
            local_context: None,
            is_remote_host: false,
        };
        Box::pin(async move {
            rt.spawn(async move { scanner.scan(input).await })
                .await
                .unwrap()
        })
    }

    fn clear_cache(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{
        Backend, BackendId, EventSink, FakeBackend, FakeOptions, ResourceKind, StoreConfig, pump,
    };

    #[tokio::test]
    async fn fake_security_host_returns_cves_and_update_suggestion() {
        let host = FakeSecurityHost::new(tokio::runtime::Handle::current());
        assert!(host.status().simulated);
        let id = ResourceId::new(
            &BackendId("docker:local".into()),
            ResourceKind::Container,
            "2536aed3907d",
        );
        let report = host
            .scan_container(
                ScanTarget {
                    container_id: id,
                    container_name: "dev-stack-postgres-1".into(),
                    service_name: Some("postgres".into()),
                    project_name: Some("dev-stack".into()),
                    image_ref: "postgres:16-alpine".into(),
                    image_digest: None,
                },
                false,
            )
            .await;
        assert!(!report.vulnerabilities.is_empty());
        assert_eq!(
            report.update.as_ref().map(|u| u.suggested_tag.as_str()),
            Some("16.8-alpine")
        );
    }

    #[tokio::test]
    async fn live_security_package_bridge_reads_inventory_from_backend() {
        let store = Store::new(StoreConfig::default());
        let (sink, rx) = EventSink::channel(256);
        tokio::spawn(pump(store.clone(), rx));
        let fake = Arc::new(FakeBackend::mockup(FakeOptions::default()).remove(0));
        let backend_id = fake.id();
        let (tx, crx) = mpsc::channel(16);
        tokio::spawn({
            let fake = fake.clone();
            async move { fake.run(sink, crx).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;

        let postgres = ResourceId::new(&backend_id, ResourceKind::Container, "2536aed3907d");
        let inv = inspect_container_packages(&store, &tx, postgres)
            .await
            .unwrap();
        assert_eq!(inv.os_name.as_deref(), Some("alpine"));
        assert!(!inv.packages.is_empty());
    }

    #[tokio::test]
    async fn image_scan_resolves_matching_container_and_handles_fake_image() {
        let store = Store::new(StoreConfig::default());
        let (sink, rx) = EventSink::channel(256);
        tokio::spawn(pump(store.clone(), rx));
        let fake = Arc::new(FakeBackend::mockup(FakeOptions::default()).remove(0));
        let backend_id = fake.id();
        let (_tx, crx) = mpsc::channel(16);
        tokio::spawn({
            let fake = fake.clone();
            async move { fake.run(sink, crx).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;

        let postgres_img = store
            .by_kind(&backend_id, ResourceKind::Image)
            .into_iter()
            .find(|id| store.get(id).is_some_and(|s| s.name.contains("postgres")))
            .expect("postgres image in FakeBackend");
        let resolved = resolve_container_for_image(&store, &postgres_img)
            .expect("postgres image resolves to postgres container");
        assert_eq!(resolved.kind, ResourceKind::Container);

        let orphan_img = ResourceId::new(&backend_id, ResourceKind::Image, "sha256:nonexistent");
        assert!(resolve_container_for_image(&store, &orphan_img).is_none());

        let host = FakeSecurityHost::new(tokio::runtime::Handle::current());
        let report = host
            .scan_container(
                ScanTarget {
                    container_id: postgres_img.clone(),
                    container_name: "postgres:16-alpine".into(),
                    service_name: None,
                    project_name: None,
                    image_ref: "postgres:16-alpine".into(),
                    image_digest: None,
                },
                false,
            )
            .await;
        assert_eq!(report.container_id, postgres_img);
        assert!(!report.vulnerabilities.is_empty());
    }
}
