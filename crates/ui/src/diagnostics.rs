//! Container findings for the tree and inspector, recomputed when resources or stats change.

use std::collections::{HashMap, HashSet};

use dockyard_core::{BackendId, ResourceId, ResourceKind, ResourceSnapshot, Store};
use dockyard_diagnostics::{
    Finding, RestartHistory, Severity, container_findings, stale_image_finding, worst,
};

#[derive(Default)]
pub(crate) struct Diagnostics {
    history: RestartHistory,
    findings: HashMap<ResourceId, Vec<Finding>>,
    observed: HashSet<ResourceId>,
}

impl Diagnostics {
    pub(crate) fn refresh(
        &mut self,
        store: &Store,
        backend: &BackendId,
        now: jiff::Timestamp,
    ) -> bool {
        let ids = store.by_kind(backend, ResourceKind::Container);
        let images: Vec<ResourceSnapshot> = store
            .by_kind(backend, ResourceKind::Image)
            .into_iter()
            .filter_map(|id| store.get(&id))
            .collect();
        let mut next = HashMap::new();
        let present: HashSet<ResourceId> = ids.iter().cloned().collect();
        for id in &ids {
            let Some(snapshot) = store.get(id) else {
                continue;
            };
            if let Some(count) = snapshot
                .detail
                .get("restart_count")
                .and_then(serde_json::Value::as_u64)
            {
                self.history.observe(id, count, now);
            }
            let mut found = container_findings(
                &snapshot,
                &store.stats(id),
                &store.lifecycle(id),
                &self.history,
                now,
            );
            if let Some(stale) = stale_image_finding(&snapshot, &images) {
                found.push(stale);
            }
            if !found.is_empty() {
                next.insert(id.clone(), found);
            }
        }
        for id in self.observed.difference(&present) {
            self.history.forget(id);
        }
        self.observed = present;
        let changed = self.findings != next;
        self.findings = next;
        changed
    }

    pub(crate) fn for_resource(&self, id: &ResourceId) -> &[Finding] {
        self.findings.get(id).map_or(&[], Vec::as_slice)
    }

    /// The most severe Warning or Error among `candidates`, ties broken by container name.
    pub(crate) fn worst_of<'a>(
        &'a self,
        store: &Store,
        candidates: impl IntoIterator<Item = &'a ResourceId>,
    ) -> Option<(ResourceId, &'a Finding)> {
        candidates
            .into_iter()
            .filter_map(|id| {
                let finding =
                    worst(self.for_resource(id)).filter(|f| f.severity >= Severity::Warning)?;
                let name = store.get(id).map(|s| s.name).unwrap_or_default();
                Some((name, id, finding))
            })
            .max_by(|a, b| {
                a.2.severity
                    .cmp(&b.2.severity)
                    .then_with(|| b.0.cmp(&a.0))
                    .then_with(|| b.1.key.cmp(&a.1.key))
            })
            .map(|(_, id, finding)| (id.clone(), finding))
    }

    pub(crate) fn worst_elsewhere(
        &self,
        store: &Store,
        except: Option<&ResourceId>,
    ) -> Option<(ResourceId, &Finding)> {
        let candidates = self
            .findings
            .iter()
            .filter(|(id, found)| {
                Some(*id) != except && found.iter().any(|f| f.severity >= Severity::Error)
            })
            .map(|(id, _)| id);
        self.worst_of(store, candidates)
            .filter(|(_, f)| f.severity >= Severity::Error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendEvent, FakeBackend};
    use dockyard_diagnostics::FindingKind;

    fn fixture() -> (Store, BackendId) {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        for snapshot in &backend.data().resources {
            store.apply(BackendEvent::Upsert(snapshot.clone()));
        }
        (store, backend.id())
    }

    fn container(store: &Store, backend: &BackendId, suffix: &str) -> ResourceId {
        store
            .by_kind(backend, ResourceKind::Container)
            .into_iter()
            .find(|id| store.get(id).is_some_and(|s| s.name.ends_with(suffix)))
            .unwrap()
    }

    #[test]
    fn worst_elsewhere_ignores_warning_only_containers() {
        let (store, backend) = fixture();
        let mut diagnostics = Diagnostics::default();
        diagnostics.refresh(&store, &backend, "2026-12-11T00:00:00Z".parse().unwrap());
        let redis = container(&store, &backend, "redis-1");
        let worker = container(&store, &backend, "worker-1");
        let warn = Finding {
            kind: FindingKind::ExitedWithError,
            severity: Severity::Warning,
            short: "exited 1".into(),
            title: "old".into(),
            evidence: Vec::new(),
            suggestion: None,
        };
        diagnostics
            .findings
            .insert(redis.clone(), vec![warn.clone()]);
        diagnostics.findings.insert(worker.clone(), vec![warn]);
        assert!(diagnostics.worst_elsewhere(&store, None).is_none());
        // descendants still see warnings
        assert!(diagnostics.worst_of(&store, [&redis]).is_some());
    }

    #[test]
    fn fixture_findings_and_removal() {
        let (store, backend) = fixture();
        let mut diagnostics = Diagnostics::default();
        diagnostics.refresh(&store, &backend, "2026-12-11T00:00:00Z".parse().unwrap());
        let redis = container(&store, &backend, "redis-1");
        let worker = container(&store, &backend, "worker-1");
        assert_eq!(
            worst(diagnostics.for_resource(&redis)).unwrap().kind,
            FindingKind::OomKilled
        );
        assert!(
            diagnostics
                .for_resource(&worker)
                .iter()
                .any(|f| f.kind == FindingKind::RestartLoop)
        );
        let (id, finding) = diagnostics.worst_elsewhere(&store, None).unwrap();
        assert_eq!(finding.severity, Severity::Error);
        assert!(id == redis || id == worker);
        let (other, _) = diagnostics.worst_elsewhere(&store, Some(&redis)).unwrap();
        assert_eq!(other, worker);
        store.apply(BackendEvent::Removed(redis.clone()));
        diagnostics.refresh(&store, &backend, "2026-12-11T00:00:00Z".parse().unwrap());
        assert!(diagnostics.for_resource(&redis).is_empty());
        assert!(!diagnostics.for_resource(&worker).is_empty());
    }

    #[test]
    fn lifecycle_oom_event_surfaces_finding_for_running_container() {
        let (store, backend) = fixture();
        let api = container(&store, &backend, "api-1");
        let now: jiff::Timestamp = "2026-12-11T00:00:00Z".parse().unwrap();
        store.apply(BackendEvent::Lifecycle(
            api.clone(),
            dockyard_core::LifecycleEvent {
                at: now,
                kind: dockyard_core::LifecycleKind::Oom,
                exit_code: None,
                detail: None,
            },
        ));
        let mut diagnostics = Diagnostics::default();
        diagnostics.refresh(&store, &backend, now);
        assert_eq!(
            worst(diagnostics.for_resource(&api)).unwrap().kind,
            FindingKind::OomKilled
        );
    }

    #[test]
    fn stale_image_finding_surfaces_in_diagnostics_and_problems_without_raising_elsewhere() {
        let (store, backend) = fixture();
        let mut diagnostics = Diagnostics::default();
        let now: jiff::Timestamp = "2026-12-11T00:00:00Z".parse().unwrap();
        diagnostics.refresh(&store, &backend, now);

        // Unmodified mockup.json has zero StaleImage findings.
        let api = container(&store, &backend, "api-1");
        assert!(
            !diagnostics
                .for_resource(&api)
                .iter()
                .any(|f| f.kind == FindingKind::StaleImage)
        );

        // Replace shop/api:1.14.2 with a new digest; api-1 now shows StaleImage (Warning).
        let old_img = ResourceId::new(&backend, ResourceKind::Image, "sha256:ff0d6ee13a4b");
        store.apply(BackendEvent::Removed(old_img));
        store.apply(BackendEvent::Upsert(ResourceSnapshot {
            id: ResourceId::new(&backend, ResourceKind::Image, "sha256:999999999999"),
            parent: None,
            name: "shop/api:1.14.2".into(),
            health: dockyard_core::Health::Unknown,
            labels: Default::default(),
            detail: serde_json::json!({"tag": "shop/api:1.14.2"}),
        }));
        assert!(diagnostics.refresh(&store, &backend, now));

        let api_findings = diagnostics.for_resource(&api);
        assert_eq!(api_findings.len(), 1);
        assert_eq!(api_findings[0].kind, FindingKind::StaleImage);
        assert_eq!(api_findings[0].severity, Severity::Warning);
        assert_eq!(api_findings[0].short, "stale image");

        // Warning-only StaleImage on api does not promote it into worst_elsewhere.
        let redis = container(&store, &backend, "redis-1");
        let worker = container(&store, &backend, "worker-1");
        let (elsewhere, _) = diagnostics.worst_elsewhere(&store, None).unwrap();
        assert!(elsewhere == redis || elsewhere == worker);

        let rows = crate::problems::rows(&store, &backend, &diagnostics, None);
        assert!(rows.iter().any(|r| {
            r.label.starts_with("api · ")
                && r.short == "stale image"
                && r.severity == Severity::Warning
        }));
    }
}
