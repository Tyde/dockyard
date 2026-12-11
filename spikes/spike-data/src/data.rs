//! Builds the shared `Store`: mockup fixture + ~2,000 generated k8s resources + 200k log lines.

use std::collections::BTreeMap;

use dockyard_core::{
    BackendEvent, BackendId, ConnState, FakeBackend, FakeOptions, Health, ResourceId, ResourceKind,
    ResourceSnapshot, Store, StoreConfig,
};
use serde_json::json;

use crate::logs::{LogGen, bulk_start_us};
use crate::rng::Rng;

pub const LOG_LINES: usize = 200_000;
pub const LOG_SERVICES: [&str; 6] = ["api", "web", "postgres", "worker", "redis", "payments"];

/// Backend that owns the six log-producing containers.
pub const LOG_BACKEND: &str = "docker:spike-logs";
/// Backend of the generated Kubernetes resources.
pub const GEN_BACKEND: &str = "k8s:spike-gen";

#[derive(Debug, Clone)]
pub struct DataConfig {
    /// Generated namespaces on `k8s:spike-gen`.
    pub namespaces: usize,
    /// Resources per namespace (deployments, pods, services, secrets, configmaps).
    pub per_namespace: usize,
    /// Log lines pre-loaded into the store (0 = no log backend at all).
    pub log_lines: usize,
    pub seed: u64,
}

impl Default for DataConfig {
    fn default() -> Self {
        Self {
            namespaces: 20,
            per_namespace: 100,
            log_lines: LOG_LINES,
            seed: 0x5EED_D0C4,
        }
    }
}

impl DataConfig {
    /// Tree screen only: no log backend.
    pub fn tree_only() -> Self {
        Self {
            log_lines: 0,
            ..Self::default()
        }
    }

    /// Logs screen only: mockup fixture plus logs, no generated k8s resources.
    pub fn logs_only() -> Self {
        Self {
            namespaces: 0,
            ..Self::default()
        }
    }
}

/// `StoreConfig` for the spikes: `log_cap` 200k (the app default stays 20k).
pub fn store_config() -> StoreConfig {
    StoreConfig {
        log_cap: 200_000,
        ..StoreConfig::default()
    }
}

pub fn log_backend() -> BackendId {
    BackendId(LOG_BACKEND.into())
}

/// Resource ids of the six log services, indexed like [`LOG_SERVICES`].
pub fn log_ids() -> [ResourceId; 6] {
    let b = log_backend();
    LOG_SERVICES.map(|n| ResourceId::new(&b, ResourceKind::Container, n))
}

/// Builds the store synchronously (no runtime needed).
pub fn build_store(cfg: &DataConfig) -> Store {
    let store = Store::new(store_config());
    load_mockup(&store);
    load_generated_k8s(&store, cfg);
    if cfg.log_lines > 0 {
        load_logs(&store, cfg);
    }
    store
}

fn load_mockup(store: &Store) {
    for b in FakeBackend::mockup(FakeOptions::default()) {
        let d = b.data();
        let mut evs = vec![BackendEvent::Connection(d.id.clone(), d.connection.clone())];
        evs.extend(d.resources.iter().cloned().map(BackendEvent::Upsert));
        evs.extend(
            d.logs
                .iter()
                .map(|l| BackendEvent::Log(l.resource.clone(), l.line.clone())),
        );
        for s in &d.stats {
            evs.extend(
                s.samples
                    .iter()
                    .map(|x| BackendEvent::Stats(s.resource.clone(), x.clone())),
            );
        }
        store.apply_batch(evs);
    }
}

fn snap(
    backend: &BackendId,
    kind: ResourceKind,
    key: &str,
    name: &str,
    parent: Option<&ResourceId>,
    health: Health,
    detail: serde_json::Value,
) -> BackendEvent {
    BackendEvent::Upsert(ResourceSnapshot {
        id: ResourceId::new(backend, kind, key),
        parent: parent.cloned(),
        name: name.to_string(),
        health,
        labels: BTreeMap::new(),
        detail,
    })
}

fn pod_health(rng: &mut Rng) -> Health {
    match rng.below(100) {
        0..=79 => Health::Running,
        80..=85 => Health::Starting,
        86..=90 => Health::CrashLoop {
            restarts: rng.range(3, 20) as u32,
        },
        91..=94 => Health::Exited {
            code: *rng.pick(&[1, 137, 143]),
            oom: false,
        },
        95..=96 => Health::Restarting,
        _ => Health::Completed,
    }
}

fn load_generated_k8s(store: &Store, cfg: &DataConfig) {
    if cfg.namespaces == 0 {
        return;
    }
    let b = BackendId(GEN_BACKEND.into());
    let mut rng = Rng::new(cfg.seed);
    let mut evs = vec![BackendEvent::Connection(
        b.clone(),
        ConnState::Connected {
            server: "Kubernetes".into(),
            version: "1.31".into(),
        },
    )];
    let ctx = ResourceId::new(&b, ResourceKind::Context, "spike-gen");
    evs.push(snap(
        &b,
        ResourceKind::Context,
        "spike-gen",
        "spike-gen",
        None,
        Health::Healthy,
        json!({}),
    ));
    let apps = [
        "checkout",
        "cart",
        "catalog",
        "search",
        "billing",
        "auth",
        "mailer",
        "gateway",
        "ledger",
        "inventory",
        "reports",
        "notify",
        "media",
        "profile",
        "shipping",
    ];
    for n in 0..cfg.namespaces {
        let ns = format!("ns-{n:02}");
        let ns_id = ResourceId::new(&b, ResourceKind::Namespace, &ns);
        evs.push(snap(
            &b,
            ResourceKind::Namespace,
            &ns,
            &ns,
            Some(&ctx),
            Health::Healthy,
            json!({}),
        ));
        let per = cfg.per_namespace;
        let n_dep = (per * 15 / 100).max(1);
        let n_pod = per * 60 / 100;
        let n_svc = per * 15 / 100;
        let n_sec = per * 3 / 100;
        let n_cm = per.saturating_sub(n_dep + n_pod + n_svc + n_sec);
        let mut deps = Vec::new();
        for d in 0..n_dep {
            let name = format!("{}-{}", apps[d % apps.len()], d / apps.len());
            let key = format!("{ns}/{name}");
            let health = match rng.below(100) {
                0..=79 => Health::Healthy,
                80..=94 => {
                    let want = rng.range(2, 5) as u32;
                    Health::Degraded {
                        ready: want - 1,
                        want,
                    }
                }
                _ => Health::Starting,
            };
            evs.push(snap(
                &b,
                ResourceKind::Deployment,
                &key,
                &name,
                Some(&ns_id),
                health,
                json!({"replicas": 3}),
            ));
            deps.push((name, key));
        }
        for p in 0..n_pod {
            let (dname, dkey) = &deps[p % deps.len()];
            let name = format!("{dname}-{:x}-{:05x}", 0x7d4b + p, rng.below(0xfffff));
            let key = format!("{ns}/{name}");
            let health = pod_health(&mut rng);
            evs.push(snap(
                &b,
                ResourceKind::Pod,
                &key,
                &name,
                Some(&ns_id),
                health,
                json!({"owner": dkey}),
            ));
        }
        for s in 0..n_svc {
            let name = format!("{}-svc-{}", apps[s % apps.len()], s / apps.len());
            let key = format!("{ns}/{name}");
            evs.push(snap(
                &b,
                ResourceKind::Service,
                &key,
                &name,
                Some(&ns_id),
                Health::Healthy,
                json!({}),
            ));
        }
        for s in 0..n_sec {
            let name = format!("credentials-{s}");
            let key = format!("{ns}/{name}");
            evs.push(snap(
                &b,
                ResourceKind::Secret,
                &key,
                &name,
                Some(&ns_id),
                Health::Unknown,
                json!({}),
            ));
        }
        for c in 0..n_cm {
            let name = format!("config-{c}");
            let key = format!("{ns}/{name}");
            evs.push(snap(
                &b,
                ResourceKind::ConfigMap,
                &key,
                &name,
                Some(&ns_id),
                Health::Unknown,
                json!({}),
            ));
        }
    }
    store.apply_batch(evs);
}

fn load_logs(store: &Store, cfg: &DataConfig) {
    let b = log_backend();
    let mut evs = vec![BackendEvent::Connection(
        b.clone(),
        ConnState::Connected {
            server: "Docker Engine".into(),
            version: "27.3".into(),
        },
    )];
    let healths = [
        Health::Healthy,
        Health::Running,
        Health::Healthy,
        Health::Restarting,
        Health::Healthy,
        Health::Degraded { ready: 1, want: 2 },
    ];
    for (name, h) in LOG_SERVICES.iter().zip(healths) {
        evs.push(snap(
            &b,
            ResourceKind::Container,
            name,
            name,
            None,
            h,
            json!({}),
        ));
    }
    store.apply_batch(evs);
    let ids = log_ids();
    let mut gen_ = LogGen::new(cfg.seed ^ 0x1065);
    let mut at_us = bulk_start_us();
    let mut done = 0;
    while done < cfg.log_lines {
        let n = (cfg.log_lines - done).min(10_000);
        let mut chunk = Vec::with_capacity(n);
        for _ in 0..n {
            at_us += gen_.step_us();
            let svc = gen_.pick_service();
            chunk.push(BackendEvent::Log(ids[svc].clone(), gen_.line(svc, at_us)));
        }
        store.apply_batch(chunk);
        done += n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_resource_count() {
        let store = build_store(&DataConfig::tree_only());
        let b = BackendId(GEN_BACKEND.into());
        let mut total = 0;
        for k in [
            ResourceKind::Deployment,
            ResourceKind::Pod,
            ResourceKind::Service,
            ResourceKind::Secret,
            ResourceKind::ConfigMap,
        ] {
            total += store.by_kind(&b, k).len();
        }
        assert_eq!(total, 2000);
        assert_eq!(store.by_kind(&b, ResourceKind::Namespace).len(), 20);
        // namespaced objects hang off the namespace
        let ns = ResourceId::new(&b, ResourceKind::Namespace, "ns-00");
        assert_eq!(store.children(&ns).len(), 100);
    }

    #[test]
    fn deterministic_store() {
        let a = build_store(&DataConfig::tree_only());
        let b = build_store(&DataConfig::tree_only());
        assert_eq!(a.version(), b.version());
    }
}
