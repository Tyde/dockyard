//! Mapping Docker Engine API models into shared resource snapshots.
use bollard::models::{
    ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, HealthStatusEnum,
    ImageSummary, Network, Volume,
};
use dockyard_core::{BackendId, Health, ResourceId, ResourceKind, ResourceSnapshot};
use serde_json::json;
use std::collections::BTreeMap;

type Labels = BTreeMap<String, String>;
fn id(backend: &BackendId, kind: ResourceKind, key: &str) -> ResourceId {
    ResourceId::new(backend, kind, key)
}
fn snap(
    id: ResourceId,
    parent: Option<ResourceId>,
    name: String,
    health: Health,
    labels: Labels,
    detail: serde_json::Value,
) -> ResourceSnapshot {
    ResourceSnapshot {
        id,
        parent,
        name,
        health,
        labels,
        detail,
    }
}
fn health(state: Option<&ContainerState>) -> Health {
    let Some(s) = state else {
        return Health::Unknown;
    };
    if s.restarting == Some(true) {
        return Health::Restarting;
    }
    match s.status {
        Some(ContainerStateStatusEnum::RUNNING) => match s.health.as_ref().and_then(|h| h.status) {
            Some(HealthStatusEnum::HEALTHY) => Health::Healthy,
            Some(HealthStatusEnum::STARTING) => Health::Starting,
            Some(HealthStatusEnum::UNHEALTHY) => Health::Degraded { ready: 0, want: 1 },
            _ => Health::Running,
        },
        Some(ContainerStateStatusEnum::RESTARTING) => Health::Restarting,
        Some(ContainerStateStatusEnum::EXITED | ContainerStateStatusEnum::DEAD) => Health::Exited {
            code: s.exit_code.unwrap_or(0),
            oom: s.oom_killed.unwrap_or(false),
        },
        Some(ContainerStateStatusEnum::CREATED) => Health::Starting,
        _ => Health::Unknown,
    }
}
fn aggregate<'a>(healths: impl Iterator<Item = &'a Health>) -> Health {
    let hs: Vec<_> = healths.collect();
    let ready = hs
        .iter()
        .filter(|h| matches!(h, Health::Healthy | Health::Running))
        .count() as u32;
    if hs.len() == 1 {
        return hs[0].clone();
    }
    if hs.is_empty() {
        Health::Unknown
    } else if ready == hs.len() as u32 {
        Health::Running
    } else {
        Health::Degraded {
            ready,
            want: hs.len() as u32,
        }
    }
}

pub(crate) fn snapshots(
    backend: &BackendId,
    containers: Vec<ContainerInspectResponse>,
    images: Vec<ImageSummary>,
    volumes: Vec<Volume>,
    networks: Vec<Network>,
) -> Vec<ResourceSnapshot> {
    let mut projects: BTreeMap<String, BTreeMap<String, Vec<ResourceSnapshot>>> = BTreeMap::new();
    let mut standalone = Vec::new();
    // Named volume -> names of the containers mounting it (stopped containers included), so the
    // Volume snapshot can show its users without a second Engine request.
    let mut volume_users: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // Network name -> number of attached containers, for the Network inspector.
    let mut network_users: BTreeMap<String, u64> = BTreeMap::new();
    for c in &containers {
        let Some(key) = c.id.as_ref().filter(|s| !s.is_empty()) else {
            continue;
        };
        let name = c.name.as_deref().unwrap_or(key).trim_start_matches('/');
        let attached = c
            .network_settings
            .as_ref()
            .and_then(|n| n.networks.as_ref())
            .into_iter()
            .flat_map(|n| n.keys());
        for network in attached {
            *network_users.entry(network.clone()).or_default() += 1;
        }
        for mount in c.mounts.as_deref().unwrap_or_default() {
            let Some(volume) = named_volume(mount) else {
                continue;
            };
            let users = volume_users.entry(volume.to_owned()).or_default();
            if !users.iter().any(|u| u == name) {
                users.push(name.to_owned());
            }
        }
    }
    for c in containers {
        let Some(key) = c.id.as_ref().filter(|s| !s.is_empty()) else {
            continue;
        };
        let config = c.config.as_ref();
        let state = c.state.as_ref();
        let host = c.host_config.as_ref();
        let networks = c.network_settings.as_ref();
        let labels: Labels = config
            .and_then(|c| c.labels.clone())
            .unwrap_or_default()
            .into_iter()
            .collect();
        let grouping = labels
            .get("com.docker.compose.project")
            .filter(|s| !s.is_empty())
            .zip(
                labels
                    .get("com.docker.compose.service")
                    .filter(|s| !s.is_empty()),
            )
            .map(|(p, s)| (p.clone(), s.clone()));
        let parent = grouping
            .as_ref()
            .map(|(p, s)| id(backend, ResourceKind::ComposeService, &format!("{p}/{s}")));
        let mut ports = Vec::new();
        if let Some(map) = networks.and_then(|n| n.ports.as_ref()) {
            for (port, bindings) in map {
                let (container_port, proto) = port.split_once('/').unwrap_or((port, "tcp"));
                let container_port = container_port.parse::<u16>().ok();
                let bindings = bindings.as_deref().unwrap_or_default();
                if bindings.is_empty() {
                    ports.push((container_port, proto.to_owned(), None, None));
                }
                for binding in bindings {
                    ports.push((
                        container_port,
                        proto.to_owned(),
                        binding.host_ip.clone(),
                        binding
                            .host_port
                            .as_ref()
                            .and_then(|s| s.parse::<u16>().ok()),
                    ));
                }
            }
        }
        ports.sort();
        let ports: Vec<_> = ports.into_iter().map(|(container_port, proto, host, host_port)| json!({
            "container_port": container_port, "proto": proto, "host": host, "host_port": host_port
        })).collect();
        let mut network_names: Vec<_> = networks
            .and_then(|n| n.networks.as_ref())
            .into_iter()
            .flat_map(|n| n.keys().cloned())
            .collect();
        network_names.sort();
        let addresses: BTreeMap<_, _> = networks
            .and_then(|n| n.networks.as_ref())
            .into_iter()
            .flatten()
            .filter_map(|(name, endpoint)| {
                let ips: Vec<_> = [
                    endpoint.ip_address.as_deref(),
                    endpoint.global_ipv6_address.as_deref(),
                ]
                .into_iter()
                .flatten()
                .filter(|ip| !ip.is_empty())
                .collect();
                (!ips.is_empty()).then_some((name, ips))
            })
            .collect();
        // Dockhand runs Compose inside its own filesystem namespace.
        let dockhand_data = config
            .and_then(|c| c.image.as_deref())
            .is_some_and(|image| {
                matches!(
                    image.split([':', '@']).next(),
                    Some("fnsys/dockhand" | "docker.io/fnsys/dockhand")
                )
            })
            && c.mounts
                .as_deref()
                .unwrap_or_default()
                .iter()
                .any(|m| m.destination.as_deref() == Some("/app/data"));
        let state_health = state.and_then(|s| s.health.as_ref());
        let mounts: Vec<_> = c
            .mounts
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|m| {
                json!({
                    "type": m.typ, "name": m.name, "source": m.source,
                    "destination": m.destination, "rw": m.rw
                })
            })
            .collect();
        // `src:dst` entries for named volumes, the shape the in-use guard reads.
        let volumes: Vec<String> = c
            .mounts
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter_map(|m| {
                named_volume(m)
                    .map(|v| format!("{v}:{}", m.destination.as_deref().unwrap_or_default()))
            })
            .collect();
        let detail = json!({
            "dockhand_data":dockhand_data,
            "created": c.created,
            "hostname": config.and_then(|c| c.hostname.as_ref()),
            "user": config.and_then(|c| c.user.as_ref()),
            "working_dir": config.and_then(|c| c.working_dir.as_ref()),
            "pid": state.and_then(|s| s.pid).filter(|pid| *pid > 0),
            "addresses": addresses,
            "network_mode": host.and_then(|h| h.network_mode.as_ref()),
            "mounts": mounts,
            "volumes": volumes,
            "image": config.and_then(|c| c.image.as_ref()),
            "image_digest": c.image,
            "exposed_ports": config.and_then(|c| c.exposed_ports.as_ref()),
            "healthcheck_configured": config.and_then(|c| c.healthcheck.as_ref()).and_then(|h| h.test.as_ref()).map(|test| !test.is_empty() && test.first().is_none_or(|v| v != "NONE")),
            "ports": ports,
            "network": network_names.join(", "),
            "restart": host.and_then(|h| h.restart_policy.as_ref()).and_then(|p| p.name).map(|v| v.to_string()),
            "mem_limit_bytes": host.and_then(|h| h.memory).filter(|v| *v > 0),
            "started_at": state.and_then(|s| s.started_at.as_ref()),
            "status": state.and_then(|s| s.status),
            "running": state.and_then(|s| s.running).unwrap_or(false),
            "restart_count": c.restart_count,
            "restart_max_retries": host
                .and_then(|h| h.restart_policy.as_ref())
                .and_then(|p| p.maximum_retry_count)
                .filter(|n| *n > 0),
            "exit_code": state.and_then(|s| s.exit_code),
            "oom_killed": state.and_then(|s| s.oom_killed).unwrap_or(false),
            "finished_at": state
                .and_then(|s| s.finished_at.as_deref())
                .filter(|t| !t.is_empty() && !t.starts_with("0001-01-01")),
            "state_error": state
                .and_then(|s| s.error.as_deref())
                .map(str::trim)
                .filter(|e| !e.is_empty()),
            "health_status": state_health
                .and_then(|h| h.status)
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty()),
            "health_failing_streak": state_health.and_then(|h| h.failing_streak),
            "health_last_output": state_health
                .and_then(|h| h.log.as_ref())
                .and_then(|l| l.last())
                .and_then(|r| r.output.as_deref())
                .map(|o| truncate_output(o.trim(), 512))
                .filter(|o| !o.is_empty())
        });
        let name = c.name.as_deref().unwrap_or(key).trim_start_matches('/');
        let snapshot = snap(
            id(backend, ResourceKind::Container, key),
            parent,
            name.into(),
            health(state),
            labels,
            detail,
        );
        if let Some((p, s)) = grouping {
            projects
                .entry(p)
                .or_default()
                .entry(s)
                .or_default()
                .push(snapshot);
        } else {
            standalone.push(snapshot);
        }
    }
    let mut out = Vec::new();
    for (project, services) in projects {
        let pid = id(backend, ResourceKind::ComposeProject, &project);
        let mut service_rows = Vec::new();
        for (service, mut containers) in services {
            containers.sort_by(|a, b| a.id.cmp(&b.id));
            let sid = id(
                backend,
                ResourceKind::ComposeService,
                &format!("{project}/{service}"),
            );
            let h = aggregate(containers.iter().map(|s| &s.health));
            let image = containers.first().map(|c| c.detail["image"].clone());
            let labels = containers
                .first()
                .map(|c| c.labels.clone())
                .unwrap_or_default();
            service_rows.push((
                snap(
                    sid,
                    Some(pid.clone()),
                    service.clone(),
                    h,
                    labels,
                    json!({"project":project,"service":service,"image":image}),
                ),
                containers,
            ));
        }
        let h = aggregate(service_rows.iter().map(|(s, _)| &s.health));
        out.push(snap(
            pid,
            None,
            project.clone(),
            h,
            Labels::new(),
            json!({"project":project}),
        ));
        for (service, containers) in service_rows {
            out.push(service);
            out.extend(containers);
        }
    }
    out.extend(standalone);
    for image in images {
        if image.id.is_empty() {
            continue;
        }
        let tag = image.repo_tags.first().unwrap_or(&image.id);
        out.push(snap(
            id(backend, ResourceKind::Image, &image.id),
            None,
            tag.clone(),
            Health::Unknown,
            image.labels.into_iter().collect(),
            json!({"tag":tag,"repo_tags":image.repo_tags,"repo_digests":image.repo_digests,"size_bytes":image.size,"created":image.created}),
        ));
    }
    for volume in volumes {
        if volume.name.is_empty() {
            continue;
        }
        out.push(snap(
            id(backend, ResourceKind::Volume, &volume.name), None, volume.name.clone(),
            Health::Unknown, volume.labels.into_iter().collect(),
            {
                let users = volume_users.get(&volume.name).cloned().unwrap_or_default();
                json!({"driver": volume.driver, "mountpoint": volume.mountpoint, "scope": volume.scope.map(|s| s.to_string()),
                    "containers": users, "container": users.join(", ")})
            },
        ));
    }
    for network in networks {
        let Some(key) = network.id.as_ref().filter(|s| !s.is_empty()) else {
            continue;
        };
        let config = network
            .ipam
            .as_ref()
            .and_then(|i| i.config.as_ref())
            .and_then(|v| v.first());
        let name = network.name.clone().unwrap_or_else(|| key.clone());
        let attached = network_users.get(&name).copied().unwrap_or(0);
        out.push(snap(
            id(backend, ResourceKind::Network, key),
            None,
            name,
            Health::Unknown,
            network.labels.unwrap_or_default().into_iter().collect(),
            json!({"driver": network.driver, "scope": network.scope,
                "internal": network.internal, "attachable": network.attachable,
                "subnet": config.and_then(|c| c.subnet.as_ref()),
                "gateway": config.and_then(|c| c.gateway.as_ref()),
                "containers": attached}),
        ));
    }
    out
}

/// Name of a mount backed by a named volume (`type=volume`), if any.
fn named_volume(mount: &bollard::models::MountPoint) -> Option<&str> {
    (mount.typ.as_deref() == Some("volume"))
        .then(|| mount.name.as_deref().filter(|n| !n.is_empty()))
        .flatten()
}

/// Truncates to at most `max` bytes on a char boundary, appending an ellipsis when cut.
fn truncate_output(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detail_of(container: serde_json::Value) -> serde_json::Value {
        let container: ContainerInspectResponse = serde_json::from_value(container).unwrap();
        let rows = snapshots(
            &BackendId("docker:test".into()),
            vec![container],
            vec![],
            vec![],
            vec![],
        );
        rows.into_iter()
            .find(|r| r.id.kind == ResourceKind::Container)
            .unwrap()
            .detail
    }

    #[test]
    fn restart_count_and_max_retries() {
        let d = detail_of(json!({
            "Id": "c", "RestartCount": 6,
            "HostConfig": {"RestartPolicy": {"Name": "on-failure", "MaximumRetryCount": 5}}
        }));
        assert_eq!(d["restart_count"], 6);
        assert_eq!(d["restart_max_retries"], 5);
        let d = detail_of(json!({
            "Id": "c", "HostConfig": {"RestartPolicy": {"Name": "always", "MaximumRetryCount": 0}}
        }));
        assert!(d["restart_count"].is_null());
        assert!(d["restart_max_retries"].is_null());
        assert_eq!(d["oom_killed"], false);
    }

    #[test]
    fn zero_finished_at_is_null() {
        let d = detail_of(json!({
            "Id": "c", "State": {"FinishedAt": "0001-01-01T00:00:00Z", "Error": "  "}
        }));
        assert!(d["finished_at"].is_null());
        assert!(d["state_error"].is_null());
        let d = detail_of(json!({
            "Id": "c", "State": {"FinishedAt": "2026-12-10T23:15:55Z", "Error": " boom\n"}
        }));
        assert_eq!(d["finished_at"], "2026-12-10T23:15:55Z");
        assert_eq!(d["state_error"], "boom");
    }

    #[test]
    fn oom_kill_with_exit_137() {
        let d = detail_of(json!({
            "Id": "c", "State": {"Status": "exited", "OOMKilled": true, "ExitCode": 137,
                "FinishedAt": "2026-12-10T23:15:55Z"}
        }));
        assert_eq!(d["oom_killed"], true);
        assert_eq!(d["exit_code"], 137);
    }

    #[test]
    fn unhealthy_log_is_truncated_on_char_boundary() {
        // 'é' is two bytes, so 512 falls in the middle of a char after one ASCII byte.
        let long = format!("x{}", "é".repeat(400));
        let d = detail_of(json!({
            "Id": "c", "State": {"Health": {"Status": "unhealthy", "FailingStreak": 3,
                "Log": [
                    {"Output": "old"},
                    {"Output": format!("  {long}\n")}
                ]}}
        }));
        assert_eq!(d["health_status"], "unhealthy");
        assert_eq!(d["health_failing_streak"], 3);
        let out = d["health_last_output"].as_str().unwrap();
        assert!(out.ends_with('…'));
        let body = out.strip_suffix('…').unwrap();
        assert_eq!(body.len(), 511);
        assert!(long.starts_with(body));
        let d =
            detail_of(json!({"Id": "c", "State": {"Health": {"Status": "healthy", "Log": []}}}));
        assert_eq!(d["health_status"], "healthy");
        assert!(d["health_last_output"].is_null());
    }

    #[test]
    fn image_volume_network_and_unbound_ports() {
        let container: ContainerInspectResponse = serde_json::from_value(json!({
            "Id": "container", "NetworkSettings": {
                "Ports": {"80/tcp": null, "53/udp": [{"HostIp": "127.0.0.1", "HostPort": "53"}]},
                "Networks": {"zeta": {}, "alpha": {}}
            }
        }))
        .unwrap();
        let image: ImageSummary = serde_json::from_value(json!({
            "Id": "sha256:image", "ParentId": "", "RepoTags": ["image:latest"],
            "RepoDigests": ["image@sha256:abcdef"], "Created": 42, "Size": 1024, "SharedSize": 0,
            "Labels": {"owner": "test"}, "Containers": 0
        }))
        .unwrap();
        let volume: Volume = serde_json::from_value(json!({
            "Name": "data", "Driver": "local", "Mountpoint": "/data",
            "Scope": "local", "Labels": {}, "Options": {}
        }))
        .unwrap();
        let network: Network = serde_json::from_value(json!({
            "Id": "net", "Name": "bridge", "Driver": "bridge", "Scope": "local",
            "Internal": false, "Attachable": true,
            "IPAM": {"Config": [{"Subnet": "172.17.0.0/16", "Gateway": "172.17.0.1"}]}
        }))
        .unwrap();
        let rows = snapshots(
            &BackendId("docker:test".into()),
            vec![container],
            vec![image],
            vec![volume],
            vec![network],
        );
        let c = rows
            .iter()
            .find(|r| r.id.kind == ResourceKind::Container)
            .unwrap();
        assert_eq!(c.detail["network"], "alpha, zeta");
        assert_eq!(c.detail["ports"][0]["container_port"], 53);
        assert_eq!(c.detail["ports"][1]["container_port"], 80);
        assert!(c.detail["ports"][1]["host_port"].is_null());
        let image = rows
            .iter()
            .find(|r| r.id.kind == ResourceKind::Image)
            .unwrap();
        assert_eq!(image.detail["size_bytes"], 1024);
        assert_eq!(image.detail["repo_tags"], json!(["image:latest"]));
        assert_eq!(image.detail["repo_digests"], json!(["image@sha256:abcdef"]));
        assert_eq!(image.labels["owner"], "test");
        let volume = rows
            .iter()
            .find(|r| r.id.kind == ResourceKind::Volume)
            .unwrap();
        assert_eq!(volume.detail["mountpoint"], "/data");
        let network = rows
            .iter()
            .find(|r| r.id.kind == ResourceKind::Network)
            .unwrap();
        assert_eq!(network.detail["gateway"], "172.17.0.1");
        assert_eq!(network.detail["internal"], false);
        assert_eq!(network.detail["attachable"], true);
        // The container is attached to `alpha` and `zeta`, not to `bridge`.
        assert_eq!(network.detail["containers"], 0);
    }

    #[test]
    fn container_mounts_and_volume_users() {
        let containers: Vec<ContainerInspectResponse> = serde_json::from_value(json!([
            {
                "Id": "aaa", "Name": "/web",
                "Mounts": [
                    {"Type": "volume", "Name": "data", "Source": "/var/lib/docker/volumes/data/_data",
                     "Destination": "/data", "RW": true},
                    {"Type": "bind", "Source": "/srv/site", "Destination": "/site", "RW": false}
                ]
            },
            {
                "Id": "bbb", "Name": "/worker", "State": {"Status": "exited", "Running": false},
                "Mounts": [{"Type": "volume", "Name": "data", "Destination": "/var/cache", "RW": true}]
            },
            {"Id": "ccc", "Name": "/idle"}
        ]))
        .unwrap();
        let volume: Volume = serde_json::from_value(json!({
            "Name": "data", "Driver": "local", "Mountpoint": "/data", "Scope": "local",
            "Labels": {}, "Options": {}
        }))
        .unwrap();
        let unused: Volume = serde_json::from_value(json!({
            "Name": "spare", "Driver": "local", "Mountpoint": "/spare", "Scope": "local",
            "Labels": {}, "Options": {}
        }))
        .unwrap();
        let rows = snapshots(
            &BackendId("docker:test".into()),
            containers,
            vec![],
            vec![volume, unused],
            vec![],
        );
        let web = rows.iter().find(|r| r.id.key == "aaa").unwrap();
        assert_eq!(web.detail["mounts"][0]["type"], "volume");
        assert_eq!(web.detail["mounts"][0]["name"], "data");
        assert_eq!(web.detail["mounts"][0]["destination"], "/data");
        assert_eq!(web.detail["mounts"][0]["rw"], true);
        assert_eq!(web.detail["mounts"][1]["source"], "/srv/site");
        assert_eq!(web.detail["mounts"][1]["rw"], false);
        // Only named volumes appear in the guard's `src:dst` list.
        assert_eq!(web.detail["volumes"], json!(["data:/data"]));
        let idle = rows.iter().find(|r| r.id.key == "ccc").unwrap();
        assert_eq!(idle.detail["volumes"], json!([]));
        assert_eq!(idle.detail["mounts"], json!([]));
        let data = rows
            .iter()
            .find(|r| r.id.kind == ResourceKind::Volume && r.name == "data")
            .unwrap();
        assert_eq!(data.detail["containers"], json!(["web", "worker"]));
        assert_eq!(data.detail["container"], "web, worker");
        let spare = rows
            .iter()
            .find(|r| r.id.kind == ResourceKind::Volume && r.name == "spare")
            .unwrap();
        assert_eq!(spare.detail["containers"], json!([]));
        assert_eq!(spare.detail["container"], "");
    }

    #[test]
    fn inspector_maps_runtime_and_addresses_without_secrets() {
        let c = serde_json::from_value(json!({
            "Id":"abc", "Name":"/web", "Config":{"Image":"nginx","Hostname":"web",
              "User":"101","WorkingDir":"/srv","Env":["TOKEN=private"],"Cmd":["private"]},
            "State":{"Running":true,"Pid":42},
            "NetworkSettings":{"Networks":{"front":{"IPAddress":"10.0.0.3","GlobalIPv6Address":"::2"}}}
        })).unwrap();
        let rows = snapshots(&BackendId("test".into()), vec![c], vec![], vec![], vec![]);
        let d = &rows[0].detail;
        assert_eq!(d["hostname"], "web");
        assert_eq!(d["pid"], 42);
        assert_eq!(d["working_dir"], "/srv");
        assert_eq!(d["user"], "101");
        assert_eq!(d["addresses"]["front"], json!(["10.0.0.3", "::2"]));
        assert!(!d.to_string().contains("private"));
    }

    #[test]
    fn compose_health_ports_and_standalone_from_api_fixture() {
        let containers: Vec<ContainerInspectResponse> =
            serde_json::from_str(include_str!("../fixtures/mapping/containers.json")).unwrap();
        let backend = BackendId("docker:test".into());
        let rows = snapshots(&backend, containers, vec![], vec![], vec![]);
        assert_eq!(rows[0].id.kind, ResourceKind::ComposeProject);
        assert_eq!(rows[0].health, Health::Degraded { ready: 1, want: 2 });
        let api = rows.iter().find(|r| r.id.key == "aaa").unwrap();
        assert_eq!(api.health, Health::Healthy);
        assert_eq!(api.detail["running"], true);
        assert_eq!(api.detail["ports"][0]["host_port"], 8080);
        assert_eq!(api.parent.as_ref().unwrap().key, "stack/api");
        let worker = rows.iter().find(|r| r.id.key == "bbb").unwrap();
        assert_eq!(
            worker.health,
            Health::Exited {
                code: 137,
                oom: true
            }
        );
        assert_eq!(
            rows.iter().find(|r| r.id.key == "ccc").unwrap().health,
            Health::Restarting
        );
        assert!(
            rows.iter()
                .find(|r| r.id.key == "ccc")
                .unwrap()
                .parent
                .is_none()
        );
        for (i, row) in rows.iter().enumerate() {
            if let Some(parent) = &row.parent {
                assert!(rows[..i].iter().any(|r| &r.id == parent));
            }
        }
    }
}
