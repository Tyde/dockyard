//! Resource lifecycle operations: removal, image pull and untag, run, volume and network
//! creation and connection, disk usage and prune.
//!
//! Short calls run inline in `Session::command`. Pull, run, disk usage and prune run as ops
//! on the session's op JoinSet (see `lib.rs`), so their progress streams while they run.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    time::Duration,
};

use bollard::{
    Docker,
    errors::Error,
    models::{
        ContainerCreateBody, HostConfig, NetworkConnectRequest, NetworkCreateRequest,
        NetworkDisconnectRequest, PortBinding, RestartPolicy, RestartPolicyNameEnum,
        SystemDataUsageResponse, VolumeCreateRequest,
    },
    query_parameters::{
        CreateContainerOptionsBuilder, CreateImageOptions, CreateImageOptionsBuilder,
        InspectImageOptions, PruneBuildOptionsBuilder, PruneContainersOptionsBuilder,
        PruneImagesOptionsBuilder, PruneNetworksOptionsBuilder, PruneVolumesOptionsBuilder,
        RemoveContainerOptionsBuilder, RemoveImageOptionsBuilder, RemoveVolumeOptionsBuilder,
        StartContainerOptions,
    },
};
use dockyard_core::{
    BackendError, BackendEvent, CommandId, DiskUsageCategory, DiskUsageReport, EventSink,
    NetworkSpec, PruneOpts, PruneReport, RemoveOpts, ResourceId, ResourceKind, ResourceSnapshot,
    RunSpec, SinkClosed, VolumeSpec,
};
use futures_util::StreamExt;

/// Predefined networks Docker refuses to remove.
const PREDEFINED_NETWORKS: [&str; 3] = ["bridge", "host", "none"];
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const DISK_USAGE_TIMEOUT: Duration = Duration::from_secs(60);
/// Prune walks every unused object of one class, so it gets a longer budget per call.
const PRUNE_TIMEOUT: Duration = Duration::from_secs(300);

type Inventory = HashMap<ResourceId, ResourceSnapshot>;

fn timed_out() -> BackendError {
    BackendError::Failed(
        "Docker request timed out. Check the resource state before retrying.".into(),
    )
}

fn closed(error: SinkClosed) -> BackendError {
    BackendError::Failed(error.to_string())
}

/// Maps a Docker error for a request about `id`: 404 is NotFound, 409 keeps the engine's message.
fn engine_error(error: Error, id: &ResourceId) -> BackendError {
    match error {
        Error::DockerResponseServerError {
            status_code: 404, ..
        } => BackendError::NotFound(id.clone()),
        other => engine_failure(other),
    }
}

/// Maps a Docker error for a request without a single resource.
fn engine_failure(error: Error) -> BackendError {
    match error {
        Error::DockerResponseServerError {
            status_code: 409,
            message,
        } if !message.trim().is_empty() => BackendError::Failed(message.trim().to_owned()),
        other => BackendError::Failed(other.to_string()),
    }
}

/// Runs one Engine request under `limit`, mapping its error for `id` when given.
async fn bounded<T>(
    limit: Duration,
    id: Option<&ResourceId>,
    request: impl Future<Output = Result<T, Error>>,
) -> Result<T, BackendError> {
    match tokio::time::timeout(limit, request).await {
        Err(_) => Err(timed_out()),
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(match id {
            Some(id) => engine_error(error, id),
            None => engine_failure(error),
        }),
    }
}

fn message(error: &BackendError) -> String {
    match error {
        BackendError::Failed(text) | BackendError::Unsupported(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `docker rm` (containers), `docker rmi` (images), `docker volume rm`, `docker network rm`.
pub(crate) async fn remove(
    docker: &Docker,
    inventory: &Inventory,
    id: &ResourceId,
    opts: RemoveOpts,
) -> Result<(), BackendError> {
    let snapshot = inventory
        .get(id)
        .ok_or_else(|| BackendError::NotFound(id.clone()))?;
    match id.kind {
        ResourceKind::Container => {
            let options = RemoveContainerOptionsBuilder::new()
                .force(opts.force)
                .v(opts.volumes)
                .build();
            bounded(
                REQUEST_TIMEOUT,
                Some(id),
                docker.remove_container(&id.key, Some(options)),
            )
            .await
        }
        ResourceKind::Image => {
            let options = RemoveImageOptionsBuilder::new().force(opts.force).build();
            bounded(
                REQUEST_TIMEOUT,
                Some(id),
                docker.remove_image(&id.key, Some(options), None),
            )
            .await
            .map(|_| ())
        }
        ResourceKind::Volume => {
            let options = RemoveVolumeOptionsBuilder::new().force(opts.force).build();
            bounded(
                REQUEST_TIMEOUT,
                Some(id),
                docker.remove_volume(&id.key, Some(options)),
            )
            .await
        }
        ResourceKind::Network => {
            if PREDEFINED_NETWORKS.contains(&snapshot.name.as_str()) {
                return Err(BackendError::Failed(format!(
                    "predefined network {} cannot be removed",
                    snapshot.name
                )));
            }
            bounded(REQUEST_TIMEOUT, Some(id), docker.remove_network(&id.key)).await
        }
        other => Err(BackendError::Unsupported(format!(
            "removing {other:?} resources is not supported"
        ))),
    }
}

/// `docker rmi <repo:tag>`. With `noprune`, Docker only drops the reference.
pub(crate) async fn untag(
    docker: &Docker,
    inventory: &Inventory,
    id: &ResourceId,
    tag: &str,
) -> Result<(), BackendError> {
    if id.kind != ResourceKind::Image {
        return Err(BackendError::Unsupported(
            "only images can be untagged".into(),
        ));
    }
    let snapshot = inventory
        .get(id)
        .ok_or_else(|| BackendError::NotFound(id.clone()))?;
    let has_tag = snapshot.detail["repo_tags"]
        .as_array()
        .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some(tag)));
    if !has_tag {
        return Err(BackendError::Failed(format!("No such image: {tag}")));
    }
    let options = RemoveImageOptionsBuilder::new()
        .noprune(true)
        .force(false)
        .build();
    bounded(
        REQUEST_TIMEOUT,
        Some(id),
        docker.remove_image(tag, Some(options), None),
    )
    .await
    .map(|_| ())
}

/// `docker network connect` / `docker network disconnect`.
pub(crate) async fn connect(
    docker: &Docker,
    inventory: &Inventory,
    network: &ResourceId,
    container: &ResourceId,
    connect: bool,
) -> Result<(), BackendError> {
    if network.kind != ResourceKind::Network || container.kind != ResourceKind::Container {
        return Err(BackendError::Unsupported(
            "connect and disconnect need a network and a container".into(),
        ));
    }
    if !inventory.contains_key(network) {
        return Err(BackendError::NotFound(network.clone()));
    }
    if !inventory.contains_key(container) {
        return Err(BackendError::NotFound(container.clone()));
    }
    if connect {
        let request = NetworkConnectRequest {
            container: container.key.clone(),
            endpoint_config: None,
        };
        bounded(
            REQUEST_TIMEOUT,
            Some(network),
            docker.connect_network(&network.key, request),
        )
        .await
    } else {
        let request = NetworkDisconnectRequest {
            container: container.key.clone(),
            force: Some(false),
        };
        bounded(
            REQUEST_TIMEOUT,
            Some(network),
            docker.disconnect_network(&network.key, request),
        )
        .await
    }
}

/// `docker volume create`. Duplicate names are refused like the fake backend does.
pub(crate) async fn create_volume(
    docker: &Docker,
    inventory: &Inventory,
    spec: VolumeSpec,
) -> Result<(), BackendError> {
    spec.validate().map_err(BackendError::Failed)?;
    if inventory
        .values()
        .any(|s| s.id.kind == ResourceKind::Volume && s.name == spec.name)
    {
        return Err(BackendError::Failed(format!(
            "volume {} already exists",
            spec.name
        )));
    }
    let request = VolumeCreateRequest {
        name: Some(spec.name.clone()),
        driver: spec.driver.clone(),
        labels: Some(spec.labels.into_iter().collect::<HashMap<String, String>>()),
        ..Default::default()
    };
    bounded(REQUEST_TIMEOUT, None, docker.create_volume(request))
        .await
        .map(|_| ())
}

/// `docker network create`. Duplicate names are refused before the engine is asked.
pub(crate) async fn create_network(
    docker: &Docker,
    inventory: &Inventory,
    spec: NetworkSpec,
) -> Result<(), BackendError> {
    spec.validate().map_err(BackendError::Failed)?;
    if inventory
        .values()
        .any(|s| s.id.kind == ResourceKind::Network && s.name == spec.name)
    {
        return Err(BackendError::Failed(format!(
            "network {} already exists",
            spec.name
        )));
    }
    let request = NetworkCreateRequest {
        name: spec.name.clone(),
        driver: spec.driver.clone(),
        internal: Some(spec.internal),
        ..Default::default()
    };
    bounded(REQUEST_TIMEOUT, None, docker.create_network(request))
        .await
        .map(|_| ())
}

fn validate_reference(reference: &str) -> Result<(), BackendError> {
    if reference.is_empty() || reference.chars().any(char::is_whitespace) {
        return Err(BackendError::Failed(
            "image reference must be non-empty and contain no whitespace".into(),
        ));
    }
    Ok(())
}

/// Splits `repo[:tag|@digest]` into the create-image query. A missing tag means `latest`.
pub(crate) fn pull_options(reference: &str) -> CreateImageOptions {
    if reference.contains('@') {
        return CreateImageOptionsBuilder::new()
            .from_image(reference)
            .build();
    }
    let (repo, tag) = match reference.rsplit_once(':') {
        Some((repo, tag)) if !repo.is_empty() && !tag.contains('/') => (repo, tag),
        _ => (reference, "latest"),
    };
    CreateImageOptionsBuilder::new()
        .from_image(repo)
        .tag(tag)
        .build()
}

/// Turns the engine's pull stream into CLI-style lines, printing a layer only when its status
/// changes. That drops the per-chunk "Downloading" updates without losing any state change.
#[derive(Default)]
pub(crate) struct PullProgress {
    layers: HashMap<String, String>,
}

impl PullProgress {
    /// Returns the line to print, or `None` when the layer repeats its last status.
    pub(crate) fn line(&mut self, id: Option<&str>, status: Option<&str>) -> Option<String> {
        let status = status?.trim();
        if status.is_empty() {
            return None;
        }
        match id.filter(|id| !id.is_empty()) {
            Some(id) => {
                if self.layers.get(id).is_some_and(|last| last == status) {
                    return None;
                }
                self.layers.insert(id.to_owned(), status.to_owned());
                Some(format!("{id}: {status}\n"))
            }
            None => Some(format!("{status}\n")),
        }
    }
}

/// `docker pull`, streaming progress lines as `CommandOutput`. Registry credentials are not
/// sent yet (M5).
pub(crate) async fn pull_image(
    docker: &Docker,
    sink: &EventSink,
    cmd_id: CommandId,
    reference: &str,
) -> Result<(), BackendError> {
    validate_reference(reference)?;
    let mut stream = Box::pin(docker.create_image(Some(pull_options(reference)), None, None));
    let mut progress = PullProgress::default();
    while let Some(item) = stream.next().await {
        let info = item.map_err(engine_failure)?;
        if let Some(detail) = info.error_detail {
            let text = detail
                .message
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| "image pull failed".into());
            return Err(BackendError::Failed(text));
        }
        if let Some(line) = progress.line(info.id.as_deref(), info.status.as_deref()) {
            sink.send(BackendEvent::CommandOutput(cmd_id, line.into_bytes()))
                .await
                .map_err(closed)?;
        }
    }
    Ok(())
}

/// A parsed `[ip:]host:container[/proto]` or `container[/proto]` mapping. Mirrors the rules in
/// `dockyard_core::RunSpec::validate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PublishedPort {
    pub ip: Option<String>,
    /// `None` for container-only ports that are exposed but not published.
    pub host: Option<u16>,
    pub container: u16,
    pub proto: &'static str,
}

pub(crate) fn parse_port(spec: &str) -> Result<PublishedPort, String> {
    let (body, proto) = match spec.split_once('/') {
        Some((body, "tcp")) => (body, "tcp"),
        Some((body, "udp")) => (body, "udp"),
        Some((body, "sctp")) => (body, "sctp"),
        Some(_) => return Err("protocol must be tcp, udp or sctp".into()),
        None => (spec, "tcp"),
    };
    let port = |s: &str| -> Result<u16, String> {
        match s.parse::<u16>() {
            Ok(n) if n >= 1 => Ok(n),
            _ => Err("ports must be 1-65535".into()),
        }
    };
    let parts: Vec<&str> = body.split(':').collect();
    let (ip, host, container) = match parts.as_slice() {
        [container] => (None, None, port(container)?),
        [host, container] => (None, Some(port(host)?), port(container)?),
        [ip, host, container] => {
            if ip.is_empty() {
                return Err("host IP must not be empty".into());
            }
            (Some((*ip).to_owned()), Some(port(host)?), port(container)?)
        }
        _ => return Err("expected [ip:]host:container[/proto] or container[/proto]".into()),
    };
    Ok(PublishedPort {
        ip,
        host,
        container,
        proto,
    })
}

pub(super) fn restart_policy(name: &str) -> Result<RestartPolicyNameEnum, BackendError> {
    Ok(match name {
        "no" => RestartPolicyNameEnum::NO,
        "always" => RestartPolicyNameEnum::ALWAYS,
        "unless-stopped" => RestartPolicyNameEnum::UNLESS_STOPPED,
        "on-failure" => RestartPolicyNameEnum::ON_FAILURE,
        other => {
            return Err(BackendError::Failed(format!(
                "unknown restart policy {other:?}"
            )));
        }
    })
}

/// The create-container body for `docker run -d`. Env values never reach an error message.
pub(crate) fn run_config(spec: &RunSpec) -> Result<ContainerCreateBody, BackendError> {
    let mut exposed: Vec<String> = Vec::new();
    let mut bindings: HashMap<String, Option<Vec<PortBinding>>> = HashMap::new();
    for entry in &spec.ports {
        let mapping = parse_port(entry)
            .map_err(|e| BackendError::Failed(format!("invalid port {entry:?}: {e}")))?;
        let key = format!("{}/{}", mapping.container, mapping.proto);
        if !exposed.contains(&key) {
            exposed.push(key.clone());
        }
        if let Some(host) = mapping.host {
            bindings
                .entry(key)
                .or_default()
                .get_or_insert_with(Vec::new)
                .push(PortBinding {
                    host_ip: mapping.ip,
                    host_port: Some(host.to_string()),
                });
        }
    }
    let restart = match spec.restart.as_deref() {
        None => None,
        Some(name) => Some(RestartPolicy {
            name: Some(restart_policy(name)?),
            maximum_retry_count: None,
        }),
    };
    let host_config = HostConfig {
        binds: (!spec.volumes.is_empty()).then(|| spec.volumes.clone()),
        port_bindings: (!bindings.is_empty()).then_some(bindings),
        restart_policy: restart,
        ..Default::default()
    };
    Ok(ContainerCreateBody {
        image: Some(spec.image.clone()),
        env: (!spec.env.is_empty()).then(|| spec.env.clone()),
        cmd: (!spec.command.is_empty()).then(|| spec.command.clone()),
        exposed_ports: (!exposed.is_empty()).then_some(exposed),
        host_config: Some(host_config),
        ..Default::default()
    })
}

/// `docker run -d`. Pulls the image first when it is missing. If the start fails, the created
/// container is kept and the error says so.
pub(crate) async fn run_container(
    docker: &Docker,
    sink: &EventSink,
    cmd_id: CommandId,
    spec: RunSpec,
) -> Result<(), BackendError> {
    spec.validate().map_err(BackendError::Failed)?;
    let config = run_config(&spec)?;
    match docker
        .inspect_image(&spec.image, None::<InspectImageOptions>)
        .await
    {
        Ok(_) => {}
        Err(Error::DockerResponseServerError {
            status_code: 404, ..
        }) => pull_image(docker, sink, cmd_id, &spec.image).await?,
        Err(error) => return Err(engine_failure(error)),
    }
    let options = spec
        .name
        .as_deref()
        .map(|name| CreateContainerOptionsBuilder::new().name(name).build());
    let created = bounded(
        REQUEST_TIMEOUT,
        None,
        docker.create_container(options, config),
    )
    .await?;
    let short: String = created.id.chars().take(12).collect();
    let label = spec.name.clone().unwrap_or_else(|| short.clone());
    sink.send(BackendEvent::CommandOutput(
        cmd_id,
        format!("Created container {label} ({short})\n").into_bytes(),
    ))
    .await
    .map_err(closed)?;
    let start: Option<StartContainerOptions> = None;
    if let Err(error) = bounded(
        REQUEST_TIMEOUT,
        None,
        docker.start_container(&created.id, start),
    )
    .await
    {
        return Err(BackendError::Failed(format!(
            "container {label} was created but did not start: {}",
            message(&error)
        )));
    }
    sink.send(BackendEvent::CommandOutput(
        cmd_id,
        format!("Started {label}\n").into_bytes(),
    ))
    .await
    .map_err(closed)?;
    Ok(())
}

/// Networks in the inventory and the names containers are attached to.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct NetworkUsage {
    names: Vec<String>,
    attached: HashSet<String>,
}

impl NetworkUsage {
    pub(crate) fn from_inventory(inventory: &Inventory) -> Self {
        let mut usage = Self::default();
        for snap in inventory.values() {
            match snap.id.kind {
                ResourceKind::Network => usage.names.push(snap.name.clone()),
                ResourceKind::Container => {
                    if let Some(list) = snap.detail["network"].as_str() {
                        usage.attached.extend(
                            list.split(',')
                                .map(str::trim)
                                .filter(|name| !name.is_empty())
                                .map(str::to_owned),
                        );
                    }
                }
                _ => {}
            }
        }
        usage
    }
}

fn count_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Builds one category from `items`. `measure` returns the size (if known) and whether the
/// item is in use. Unused items with a known size are reclaimable.
fn tally(
    items: &[serde_json::Value],
    measure: impl Fn(&serde_json::Value) -> (Option<u64>, bool),
) -> DiskUsageCategory {
    let mut category = DiskUsageCategory {
        total: count_u32(items.len()),
        ..Default::default()
    };
    for item in items {
        let (size, active) = measure(item);
        if active {
            category.active = category.active.saturating_add(1);
        }
        if let Some(size) = size {
            category.size_bytes = category.size_bytes.saturating_add(size);
            if !active {
                category.reclaimable_bytes = category.reclaimable_bytes.saturating_add(size);
            }
        }
    }
    category
}

fn non_negative(value: Option<i64>) -> Option<u64> {
    value.and_then(|v| u64::try_from(v).ok())
}

/// Builds the `docker system df` summary from the engine's response.
pub(crate) fn disk_usage_report(
    df: &SystemDataUsageResponse,
    networks: &NetworkUsage,
) -> DiskUsageReport {
    let items = |usage: Option<&[serde_json::Value]>| usage.unwrap_or_default().to_vec();
    let images = items(df.image_usage.as_ref().and_then(|u| u.items.as_deref()));
    let containers = items(df.container_usage.as_ref().and_then(|u| u.items.as_deref()));
    let volumes = items(df.volume_usage.as_ref().and_then(|u| u.items.as_deref()));
    let cache = items(
        df.build_cache_usage
            .as_ref()
            .and_then(|u| u.items.as_deref()),
    );

    let images = tally(&images, |v| {
        let size = non_negative(v["Size"].as_i64());
        let in_use = v["Containers"].as_i64().unwrap_or(0) > 0;
        (size, in_use)
    });
    let containers = tally(&containers, |v| {
        let size = non_negative(v["SizeRw"].as_i64());
        let running = v["State"].as_str() == Some("running");
        (size, running)
    });
    let volumes = tally(&volumes, |v| {
        // Size -1 means the engine did not measure the volume.
        let size = non_negative(v["UsageData"]["Size"].as_i64());
        let in_use = v["UsageData"]["RefCount"].as_i64().unwrap_or(0) > 0;
        (size, in_use)
    });
    let build_cache = tally(&cache, |v| {
        let size = non_negative(v["Size"].as_i64());
        let in_use = v["InUse"].as_bool().unwrap_or(false);
        (size, in_use)
    });

    let unused = networks
        .names
        .iter()
        .filter(|name| {
            !PREDEFINED_NETWORKS.contains(&name.as_str()) && !networks.attached.contains(*name)
        })
        .count();
    DiskUsageReport {
        images,
        containers,
        volumes,
        build_cache,
        networks_total: count_u32(networks.names.len()),
        networks_unused: count_u32(unused),
    }
}

/// `docker system df`, reported as one `DiskUsage` event.
pub(crate) async fn disk_usage(
    docker: &Docker,
    sink: &EventSink,
    cmd_id: CommandId,
    networks: NetworkUsage,
) -> Result<(), BackendError> {
    let df = bounded(DISK_USAGE_TIMEOUT, None, docker.df(None)).await?;
    let report = disk_usage_report(&df, &networks);
    sink.send(BackendEvent::DiskUsage(cmd_id, report))
        .await
        .map_err(closed)
}

/// `docker {container,image,volume,network,builder} prune`, in that order. Stops at the first
/// failing category. The summary and the `Pruned` event still go out with the partial counts.
pub(crate) async fn prune(
    docker: &Docker,
    sink: &EventSink,
    cmd_id: CommandId,
    opts: PruneOpts,
) -> Result<(), BackendError> {
    let mut report = PruneReport::default();
    let outcome = prune_categories(docker, sink, cmd_id, opts, &mut report).await;
    sink.send(BackendEvent::CommandOutput(
        cmd_id,
        total_reclaimed_line(report.reclaimed_bytes).into_bytes(),
    ))
    .await
    .map_err(closed)?;
    sink.send(BackendEvent::Pruned(cmd_id, report))
        .await
        .map_err(closed)?;
    outcome
}

async fn prune_categories(
    docker: &Docker,
    sink: &EventSink,
    cmd_id: CommandId,
    opts: PruneOpts,
    report: &mut PruneReport,
) -> Result<(), BackendError> {
    if opts.containers {
        let options = PruneContainersOptionsBuilder::new().build();
        let response = bounded(PRUNE_TIMEOUT, None, docker.prune_containers(Some(options))).await?;
        let count = response.containers_deleted.as_ref().map_or(0, Vec::len);
        report.containers = count_u32(count);
        report.reclaimed_bytes += non_negative(response.space_reclaimed).unwrap_or(0);
        output_line(sink, cmd_id, prune_summary_line("Containers", count)).await?;
    }
    if opts.images {
        // Dangling images only unless the user asked for every unused image.
        let dangling = if opts.all_images { "false" } else { "true" };
        let mut filters: HashMap<&str, Vec<&str>> = HashMap::new();
        filters.insert("dangling", vec![dangling]);
        let options = PruneImagesOptionsBuilder::new().filters(&filters).build();
        let response = bounded(PRUNE_TIMEOUT, None, docker.prune_images(Some(options))).await?;
        let count = response.images_deleted.as_ref().map_or(0, |items| {
            items.iter().filter(|item| item.deleted.is_some()).count()
        });
        report.images = count_u32(count);
        report.reclaimed_bytes += non_negative(response.space_reclaimed).unwrap_or(0);
        output_line(sink, cmd_id, prune_summary_line("Images", count)).await?;
    }
    if opts.volumes {
        // Without `all`, the engine only prunes anonymous volumes. Named unused volumes need it.
        let mut filters: HashMap<&str, Vec<&str>> = HashMap::new();
        filters.insert("all", vec!["true"]);
        let options = PruneVolumesOptionsBuilder::new().filters(&filters).build();
        let response = bounded(PRUNE_TIMEOUT, None, docker.prune_volumes(Some(options))).await?;
        let count = response.volumes_deleted.as_ref().map_or(0, Vec::len);
        report.volumes = count_u32(count);
        report.reclaimed_bytes += non_negative(response.space_reclaimed).unwrap_or(0);
        output_line(sink, cmd_id, prune_summary_line("Volumes", count)).await?;
    }
    if opts.networks {
        let options = PruneNetworksOptionsBuilder::new().build();
        let response = bounded(PRUNE_TIMEOUT, None, docker.prune_networks(Some(options))).await?;
        let count = response.networks_deleted.as_ref().map_or(0, Vec::len);
        report.networks = count_u32(count);
        output_line(sink, cmd_id, prune_summary_line("Networks", count)).await?;
    }
    if opts.build_cache {
        let options = PruneBuildOptionsBuilder::new().build();
        let response = bounded(PRUNE_TIMEOUT, None, docker.prune_build(Some(options))).await?;
        let count = response.caches_deleted.as_ref().map_or(0, Vec::len);
        report.build_cache = count_u32(count);
        report.reclaimed_bytes += non_negative(response.space_reclaimed).unwrap_or(0);
        output_line(sink, cmd_id, prune_summary_line("Build cache", count)).await?;
    }
    Ok(())
}

async fn output_line(
    sink: &EventSink,
    cmd_id: CommandId,
    line: String,
) -> Result<(), BackendError> {
    sink.send(BackendEvent::CommandOutput(cmd_id, line.into_bytes()))
        .await
        .map_err(closed)
}

pub(crate) fn prune_summary_line(label: &str, count: usize) -> String {
    format!("Deleted {label}: {count}\n")
}

pub(crate) fn total_reclaimed_line(bytes: u64) -> String {
    format!("Total reclaimed space: {}\n", human_bytes(bytes))
}

/// Decimal units, like the Docker CLI ("1.2GB").
pub(crate) fn human_bytes(n: u64) -> String {
    const UNITS: [(u64, &str); 3] = [(1_000_000_000, "GB"), (1_000_000, "MB"), (1_000, "kB")];
    for (scale, unit) in UNITS {
        if n >= scale {
            return format!("{:.1}{unit}", n as f64 / scale as f64);
        }
    }
    format!("{n}B")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pull_progress_prints_status_changes_only() {
        let mut progress = PullProgress::default();
        assert_eq!(
            progress.line(None, Some("Pulling from library/nginx")),
            Some("Pulling from library/nginx\n".into())
        );
        assert_eq!(
            progress.line(Some("a1b2"), Some("Pulling fs layer")),
            Some("a1b2: Pulling fs layer\n".into())
        );
        assert_eq!(
            progress.line(Some("a1b2"), Some("Downloading")),
            Some("a1b2: Downloading\n".into())
        );
        // Per-chunk progress repeats the same status and is suppressed.
        assert_eq!(progress.line(Some("a1b2"), Some("Downloading")), None);
        assert_eq!(
            progress.line(Some("a1b2"), Some("Pull complete")),
            Some("a1b2: Pull complete\n".into())
        );
        // A second layer has its own last status.
        assert_eq!(
            progress.line(Some("c3d4"), Some("Downloading")),
            Some("c3d4: Downloading\n".into())
        );
        assert_eq!(progress.line(Some("c3d4"), None), None);
        assert_eq!(progress.line(Some(""), Some("  ")), None);
        assert_eq!(
            progress.line(None, Some("Digest: sha256:ff")),
            Some("Digest: sha256:ff\n".into())
        );
    }

    #[test]
    fn pull_options_split_tag_digest_and_registry_port() {
        let plain = pull_options("nginx");
        assert_eq!(plain.from_image.as_deref(), Some("nginx"));
        assert_eq!(plain.tag.as_deref(), Some("latest"));

        let tagged = pull_options("nginx:1.27");
        assert_eq!(tagged.from_image.as_deref(), Some("nginx"));
        assert_eq!(tagged.tag.as_deref(), Some("1.27"));

        let registry = pull_options("localhost:5000/app");
        assert_eq!(registry.from_image.as_deref(), Some("localhost:5000/app"));
        assert_eq!(registry.tag.as_deref(), Some("latest"));

        let digest = pull_options("nginx@sha256:abc");
        assert_eq!(digest.from_image.as_deref(), Some("nginx@sha256:abc"));
        assert_eq!(digest.tag, None);
    }

    #[test]
    fn port_parsing_matches_core_rules() {
        assert_eq!(
            parse_port("127.0.0.1:8443:443/udp").unwrap(),
            PublishedPort {
                ip: Some("127.0.0.1".into()),
                host: Some(8443),
                container: 443,
                proto: "udp",
            }
        );
        assert_eq!(
            parse_port("8080:80").unwrap(),
            PublishedPort {
                ip: None,
                host: Some(8080),
                container: 80,
                proto: "tcp",
            }
        );
        assert_eq!(parse_port("9000").unwrap().host, None);
        assert!(parse_port(":80:80").is_err());
        assert!(parse_port("80/icmp").is_err());
        assert!(parse_port("0:80").is_err());
    }

    #[test]
    fn run_config_translates_ports_binds_and_restart() {
        let spec = RunSpec {
            image: "nginx:1.27".into(),
            name: Some("web".into()),
            ports: vec![
                "127.0.0.1:8443:443/udp".into(),
                "8080:80".into(),
                "9000".into(),
            ],
            env: vec!["MODE=dev".into()],
            volumes: vec!["data:/var/lib/data:ro".into()],
            restart: Some("on-failure".into()),
            command: vec!["nginx".into(), "-g".into()],
        };
        let body = run_config(&spec).unwrap();
        assert_eq!(body.image.as_deref(), Some("nginx:1.27"));
        assert_eq!(body.env, Some(vec!["MODE=dev".to_owned()]));
        assert_eq!(body.cmd, Some(vec!["nginx".to_owned(), "-g".to_owned()]));
        let exposed = body.exposed_ports.unwrap();
        assert_eq!(exposed.len(), 3);
        assert!(exposed.contains(&"443/udp".to_owned()));
        assert!(exposed.contains(&"80/tcp".to_owned()));
        assert!(exposed.contains(&"9000/tcp".to_owned()));
        let host = body.host_config.unwrap();
        assert_eq!(host.binds, Some(vec!["data:/var/lib/data:ro".to_owned()]));
        let bindings = host.port_bindings.unwrap();
        let udp = bindings["443/udp"].as_ref().unwrap();
        assert_eq!(udp[0].host_ip.as_deref(), Some("127.0.0.1"));
        assert_eq!(udp[0].host_port.as_deref(), Some("8443"));
        let tcp = bindings["80/tcp"].as_ref().unwrap();
        assert_eq!(tcp[0].host_ip, None);
        assert_eq!(tcp[0].host_port.as_deref(), Some("8080"));
        assert!(!bindings.contains_key("9000/tcp"));
        let policy = host.restart_policy.unwrap();
        assert_eq!(policy.name, Some(RestartPolicyNameEnum::ON_FAILURE));

        let bare = RunSpec {
            image: "alpine".into(),
            name: None,
            ports: vec![],
            env: vec![],
            volumes: vec![],
            restart: None,
            command: vec![],
        };
        let body = run_config(&bare).unwrap();
        assert_eq!(body.env, None);
        assert_eq!(body.cmd, None);
        assert_eq!(body.exposed_ports, None);
        let host = body.host_config.unwrap();
        assert_eq!(host.binds, None);
        assert_eq!(host.port_bindings, None);
        assert_eq!(host.restart_policy, None);
    }

    #[test]
    fn disk_usage_report_from_engine_response() {
        let df: SystemDataUsageResponse = serde_json::from_value(json!({
            "ImageUsage": {
                "ActiveCount": 1, "TotalCount": 2, "Reclaimable": 500, "TotalSize": 1500,
                "Items": [
                    {"Id": "sha256:a", "Size": 1000, "Containers": 1},
                    {"Id": "sha256:b", "Size": 500, "Containers": 0}
                ]
            },
            "ContainerUsage": {
                "ActiveCount": 1, "TotalCount": 2, "Reclaimable": 40, "TotalSize": 140,
                "Items": [
                    {"Id": "c1", "State": "running", "SizeRw": 100},
                    {"Id": "c2", "State": "exited", "SizeRw": 40}
                ]
            },
            "VolumeUsage": {
                "ActiveCount": 1, "TotalCount": 3, "Reclaimable": 7, "TotalSize": 27,
                "Items": [
                    {"Name": "data", "UsageData": {"Size": 20, "RefCount": 1}},
                    {"Name": "scratch", "UsageData": {"Size": 7, "RefCount": 0}},
                    {"Name": "unknown", "UsageData": {"Size": -1, "RefCount": 0}}
                ]
            },
            "BuildCacheUsage": {
                "ActiveCount": 0, "TotalCount": 2, "Reclaimable": 30, "TotalSize": 80,
                "Items": [
                    {"ID": "x", "Size": 50, "InUse": true},
                    {"ID": "y", "Size": 30, "InUse": false}
                ]
            }
        }))
        .unwrap();
        let networks = NetworkUsage {
            names: vec!["bridge".into(), "front".into(), "back".into()],
            attached: HashSet::from(["front".to_owned()]),
        };
        let report = disk_usage_report(&df, &networks);
        assert_eq!(report.images.total, 2);
        assert_eq!(report.images.active, 1);
        assert_eq!(report.images.size_bytes, 1500);
        assert_eq!(report.images.reclaimable_bytes, 500);
        assert_eq!(report.containers.total, 2);
        assert_eq!(report.containers.active, 1);
        assert_eq!(report.containers.size_bytes, 140);
        assert_eq!(report.containers.reclaimable_bytes, 40);
        assert_eq!(report.volumes.total, 3);
        assert_eq!(report.volumes.active, 1);
        assert_eq!(report.volumes.size_bytes, 27);
        assert_eq!(report.volumes.reclaimable_bytes, 7);
        assert_eq!(report.build_cache.active, 1);
        assert_eq!(report.build_cache.reclaimable_bytes, 30);
        assert_eq!(report.networks_total, 3);
        // `bridge` is predefined and never counts as unused; `back` has no containers.
        assert_eq!(report.networks_unused, 1);
    }

    #[test]
    fn disk_usage_report_handles_missing_sections() {
        let df = SystemDataUsageResponse::default();
        let report = disk_usage_report(&df, &NetworkUsage::default());
        assert_eq!(report, DiskUsageReport::default());
    }

    #[test]
    fn prune_summary_formatting() {
        assert_eq!(
            prune_summary_line("Containers", 3),
            "Deleted Containers: 3\n"
        );
        assert_eq!(human_bytes(999), "999B");
        assert_eq!(human_bytes(1_500), "1.5kB");
        assert_eq!(human_bytes(1_200_000_000), "1.2GB");
        assert_eq!(
            total_reclaimed_line(2_000_000),
            "Total reclaimed space: 2.0MB\n"
        );
    }

    #[test]
    fn reference_validation() {
        assert!(validate_reference("nginx:1.27").is_ok());
        assert!(validate_reference("").is_err());
        assert!(validate_reference("ng inx").is_err());
    }
}
