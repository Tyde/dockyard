//! Compose Specification documentation reference for hover tooltips.

#[derive(Clone, Copy, Debug)]
pub(crate) struct SpecDoc {
    pub title: &'static str,
    pub badge: &'static str,
    pub value_type: &'static str,
    pub default: Option<&'static str>,
    pub summary: &'static str,
    pub details: Option<&'static str>,
}

impl SpecDoc {
    const fn new(
        title: &'static str,
        badge: &'static str,
        value_type: &'static str,
        default: Option<&'static str>,
        summary: &'static str,
        details: Option<&'static str>,
    ) -> Self {
        Self {
            title,
            badge,
            value_type,
            default,
            summary,
            details,
        }
    }
}

pub(crate) fn doc_for_path(path: &[String]) -> Option<SpecDoc> {
    let strs: Vec<&str> = path.iter().map(String::as_str).collect();
    match strs.as_slice() {
        [top] => top_level_doc(top),
        ["services", _, prop] => service_prop_doc(prop),
        ["services", _, "build", sub] => build_sub_doc(sub),
        ["services", _, "healthcheck", sub] => healthcheck_sub_doc(sub),
        ["services", _, "depends_on", _, sub] => depends_on_sub_doc(sub),
        ["services", _, "deploy", sub] => deploy_sub_doc(sub),
        ["services", _, "deploy", "resources", group] => Some(match *group {
            "limits" => SpecDoc::new(
                "deploy.resources.limits",
                "Spec",
                "mapping",
                None,
                "Hard resource caps enforced by the container runtime (cpus, memory, pids).",
                None,
            ),
            "reservations" => SpecDoc::new(
                "deploy.resources.reservations",
                "Spec",
                "mapping",
                None,
                "Minimum guaranteed resources requested when scheduling containers.",
                None,
            ),
            _ => return None,
        }),
        [
            "services",
            _,
            "deploy",
            "resources",
            "limits" | "reservations",
            sub,
        ] => deploy_resource_sub_doc(sub),
        ["services", _, "deploy", "restart_policy", sub] => deploy_restart_sub_doc(sub),
        [
            "services",
            _,
            "deploy",
            "update_config" | "rollback_config",
            sub,
        ] => deploy_update_sub_doc(sub),
        ["services", _, "deploy", "placement", sub] => deploy_placement_sub_doc(sub),
        ["services", _, "logging", sub] => logging_sub_doc(sub),
        ["services", _, "ports", sub] => ports_sub_doc(sub),
        ["services", _, "volumes", sub] => volumes_mount_sub_doc(sub),
        ["services", _, "networks", _, sub] => service_network_sub_doc(sub),
        ["services", _, "configs" | "secrets", sub] => asset_mount_sub_doc(sub),
        ["services", _, "develop", sub] => develop_sub_doc(sub),
        ["services", _, "develop", "watch", sub] => develop_watch_sub_doc(sub),
        ["networks", _, sub] => top_network_sub_doc(sub),
        ["networks", _, "ipam", sub] => ipam_sub_doc(sub),
        ["networks", _, "ipam", "config", sub] => ipam_config_sub_doc(sub),
        ["volumes", _, sub] => top_volume_sub_doc(sub),
        ["configs" | "secrets", _, sub] => top_asset_sub_doc(sub),
        _ => None,
    }
}

pub(crate) fn explain_value(path: &[String], value: &str) -> Option<&'static str> {
    let strs: Vec<&str> = path.iter().map(String::as_str).collect();
    match strs.as_slice() {
        ["services", _, "restart"] => match value {
            "no" => Some("Never automatically restart the container when it exits."),
            "always" => Some(
                "Always restart the container regardless of exit status, including on daemon startup.",
            ),
            "on-failure" => Some(
                "Restart only when the container exits with a non-zero status. Optionally limit retries via on-failure:<max>.",
            ),
            "unless-stopped" => Some(
                "Always restart the container unless it was explicitly stopped (or the daemon restarted while stopped).",
            ),
            _ => None,
        },
        ["services", _, "depends_on", _, "condition"] => match value {
            "service_started" => Some(
                "Wait until the dependency container has been started (default behavior of short syntax).",
            ),
            "service_healthy" => {
                Some("Wait until the dependency passes its healthcheck and reports healthy.")
            }
            "service_completed_successfully" => {
                Some("Wait until the dependency runs to completion and exits with code 0.")
            }
            _ => None,
        },
        ["services", _, "pull_policy"] => match value {
            "always" => {
                Some("Always pull the image from the registry before starting the service.")
            }
            "never" => Some("Never pull; fail if the image is not already present locally."),
            "missing" => Some(
                "Pull the image only if it is missing from the local image cache (Compose default).",
            ),
            "build" => Some("Always rebuild the image from source rather than pulling."),
            _ => None,
        },
        ["services", _, "network_mode"] => match value {
            "bridge" => Some("Use the default Docker bridge network."),
            "host" => Some("Share the host's network namespace directly (no port isolation)."),
            "none" => Some("Disable all networking for the container."),
            v if v.starts_with("service:") => {
                Some("Share the network stack of another Compose service in this file.")
            }
            v if v.starts_with("container:") => {
                Some("Share the network stack of an existing named container.")
            }
            _ => None,
        },
        ["services", _, "deploy", "mode"] => match value {
            "replicated" => Some("Run the specified number of replica containers (default)."),
            "global" => Some("Run exactly one container per Swarm node."),
            _ => None,
        },
        ["services", _, "volumes", "type"] => match value {
            "volume" => Some("Docker-managed persistent named or anonymous volume."),
            "bind" => Some("Bind mount a host file or directory directly into the container."),
            "tmpfs" => Some("In-memory temporary filesystem that is not persisted to disk."),
            "npipe" => Some("Windows named pipe mount."),
            "cluster" => Some("Swarm cluster storage volume."),
            _ => None,
        },
        _ => None,
    }
}

fn top_level_doc(key: &str) -> Option<SpecDoc> {
    if key.starts_with("x-") {
        return Some(SpecDoc::new(
            "x-* extension",
            "Extension",
            "any",
            None,
            "Custom Compose extension field ignored by Compose unless referenced via YAML anchors (& / *).",
            Some("Often used for shared templates like x-logging or x-common-env."),
        ));
    }
    Some(match key {
        "name" => SpecDoc::new(
            "name",
            "Spec",
            "string",
            Some("directory name"),
            "Explicit Compose project name used to prefix containers, networks, and volumes.",
            Some("Must consist of lowercase alphanumeric characters, hyphens, and underscores."),
        ),
        "version" => SpecDoc::new(
            "version",
            "Deprecated",
            "string",
            None,
            "Legacy Compose file format version. Obsolete in the Compose Specification.",
            Some(
                "Modern Docker Compose ignores this top-level field and emits a warning. Safe to remove.",
            ),
        ),
        "services" => SpecDoc::new(
            "services",
            "Compose",
            "mapping",
            None,
            "Top-level map of containerised application components managed by this Compose file.",
            None,
        ),
        "networks" => SpecDoc::new(
            "networks",
            "Network",
            "mapping",
            None,
            "Top-level named networks shared across services, with optional drivers, IPAM, and external references.",
            None,
        ),
        "volumes" => SpecDoc::new(
            "volumes",
            "Volume",
            "mapping",
            None,
            "Top-level persistent named volumes managed by Docker or declared as external.",
            None,
        ),
        "configs" => SpecDoc::new(
            "configs",
            "Config",
            "mapping",
            None,
            "Non-sensitive configuration files or environment data mounted into services.",
            None,
        ),
        "secrets" => SpecDoc::new(
            "secrets",
            "Secret",
            "mapping",
            None,
            "Sensitive credentials mounted as read-only files under /run/secrets/<name> inside services.",
            None,
        ),
        "include" => SpecDoc::new(
            "include",
            "Spec",
            "list",
            None,
            "Compose sub-files or remote OCI Compose artifacts merged into this stack.",
            None,
        ),
        _ => return None,
    })
}

fn service_prop_doc(key: &str) -> Option<SpecDoc> {
    if key.starts_with("x-") {
        return top_level_doc(key);
    }
    Some(match key {
        "image" => SpecDoc::new(
            "image",
            "Image",
            "string",
            None,
            "Container image repository and tag or digest used to start this service.",
            Some("Example: postgres:16-alpine or ghcr.io/org/app@sha256:..."),
        ),
        "build" => SpecDoc::new(
            "build",
            "Build",
            "string | mapping",
            None,
            "Build configuration (context path or Dockerfile/args mapping) used to build the service image locally.",
            None,
        ),
        "ports" => SpecDoc::new(
            "ports",
            "Ports",
            "list",
            None,
            "Exposes container ports to the host using short syntax (HOST:CONTAINER[/proto]) or long syntax.",
            None,
        ),
        "expose" => SpecDoc::new(
            "expose",
            "Ports",
            "list",
            None,
            "Exposes ports only to linked services on the same Docker network without publishing to the host.",
            None,
        ),
        "volumes" => SpecDoc::new(
            "volumes",
            "Volume",
            "list",
            None,
            "Mounts host paths, named volumes, or tmpfs filesystems into the container.",
            None,
        ),
        "networks" => SpecDoc::new(
            "networks",
            "Network",
            "list | mapping",
            Some("default"),
            "Networks this service joins. Services on a shared network can reach each other by service name.",
            None,
        ),
        "environment" => SpecDoc::new(
            "environment",
            "Env",
            "mapping | list",
            None,
            "Environment variables set inside the container. Supports ${VAR:-default} host interpolation.",
            None,
        ),
        "env_file" => SpecDoc::new(
            "env_file",
            "Env",
            "string | list",
            None,
            "Loads environment variables from one or more .env files on the host.",
            None,
        ),
        "depends_on" => SpecDoc::new(
            "depends_on",
            "Lifecycle",
            "list | mapping",
            None,
            "Expresses startup and shutdown dependencies between services.",
            Some("Use long syntax with condition: service_healthy to wait for readiness."),
        ),
        "healthcheck" => SpecDoc::new(
            "healthcheck",
            "Health",
            "mapping",
            None,
            "Command and timing parameters Docker runs periodically inside the container to verify readiness.",
            None,
        ),
        "restart" => SpecDoc::new(
            "restart",
            "Lifecycle",
            "string",
            Some("no"),
            "Container restart policy applied by the Docker daemon on exit or host reboot.",
            Some("Valid values: no, always, on-failure[:max-retries], unless-stopped."),
        ),
        "mem_limit" => SpecDoc::new(
            "mem_limit",
            "Resources",
            "size",
            None,
            "Maximum RAM the container is allowed to allocate before the kernel OOM killer triggers.",
            Some("Supports b, k, m, g suffixes (e.g. 256m, 2g)."),
        ),
        "mem_reservation" => SpecDoc::new(
            "mem_reservation",
            "Resources",
            "size",
            None,
            "Soft memory limit enforced when the host experiences memory contention.",
            None,
        ),
        "memswap_limit" => SpecDoc::new(
            "memswap_limit",
            "Resources",
            "size",
            None,
            "Combined memory + swap limit (-1 allows unlimited swap).",
            None,
        ),
        "cpus" => SpecDoc::new(
            "cpus",
            "Resources",
            "float",
            None,
            "Number of CPU cores allocated to the container (e.g. 0.5, 2.0).",
            None,
        ),
        "cpu_shares" => SpecDoc::new(
            "cpu_shares",
            "Resources",
            "integer",
            Some("1024"),
            "Relative CPU weight compared to other containers when CPU is contended.",
            None,
        ),
        "pids_limit" => SpecDoc::new(
            "pids_limit",
            "Resources",
            "integer",
            None,
            "Maximum number of processes/threads allowed inside the container.",
            None,
        ),
        "deploy" => SpecDoc::new(
            "deploy",
            "Deploy",
            "mapping",
            None,
            "Deployment, replication, resource limits, and update configuration.",
            None,
        ),
        "command" => SpecDoc::new(
            "command",
            "Runtime",
            "string | list",
            None,
            "Overrides the default CMD defined in the container image.",
            None,
        ),
        "entrypoint" => SpecDoc::new(
            "entrypoint",
            "Runtime",
            "string | list",
            None,
            "Overrides the default ENTRYPOINT defined in the container image.",
            None,
        ),
        "working_dir" => SpecDoc::new(
            "working_dir",
            "Runtime",
            "string",
            None,
            "Working directory inside the container for ENTRYPOINT/CMD and exec sessions.",
            None,
        ),
        "user" => SpecDoc::new(
            "user",
            "Runtime",
            "string",
            None,
            "UID[:GID] or username used to run the container's main process.",
            None,
        ),
        "container_name" => SpecDoc::new(
            "container_name",
            "Runtime",
            "string",
            None,
            "Custom fixed container name instead of Compose's generated <project>-<service>-<n>.",
            Some("Prevents scaling this service above 1 replica."),
        ),
        "hostname" => SpecDoc::new(
            "hostname",
            "Network",
            "string",
            None,
            "Custom hostname visible inside the container.",
            None,
        ),
        "domainname" => SpecDoc::new(
            "domainname",
            "Network",
            "string",
            None,
            "Custom NIS domain name for the container.",
            None,
        ),
        "profiles" => SpecDoc::new(
            "profiles",
            "Lifecycle",
            "list",
            None,
            "Named profiles that control when this service is started. Services with profiles only start when enabled.",
            None,
        ),
        "scale" => SpecDoc::new(
            "scale",
            "Deploy",
            "integer",
            Some("1"),
            "Initial number of container replicas to run for this service.",
            None,
        ),
        "labels" => SpecDoc::new(
            "labels",
            "Metadata",
            "mapping | list",
            None,
            "Key-value metadata attached to the container (used by Traefik, Prometheus, Dockhand, etc.).",
            None,
        ),
        "logging" => SpecDoc::new(
            "logging",
            "Logging",
            "mapping",
            Some("json-file"),
            "Logging driver and driver options (max-size, max-file, etc.) for container stdout/stderr.",
            None,
        ),
        "privileged" => SpecDoc::new(
            "privileged",
            "Security",
            "boolean",
            Some("false"),
            "Grants extended Linux capabilities and host device access to the container. Avoid in production.",
            None,
        ),
        "read_only" => SpecDoc::new(
            "read_only",
            "Security",
            "boolean",
            Some("false"),
            "Mounts the container's root filesystem as read-only (pair with tmpfs or volumes for writable paths).",
            None,
        ),
        "init" => SpecDoc::new(
            "init",
            "Runtime",
            "boolean",
            Some("false"),
            "Runs tini as PID 1 inside the container to forward signals and reap zombie processes.",
            None,
        ),
        "stdin_open" => SpecDoc::new(
            "stdin_open",
            "Runtime",
            "boolean",
            Some("false"),
            "Keeps STDIN open even if not attached (equivalent to docker run -i).",
            None,
        ),
        "tty" => SpecDoc::new(
            "tty",
            "Runtime",
            "boolean",
            Some("false"),
            "Allocates a pseudo-TTY (equivalent to docker run -t).",
            None,
        ),
        "stop_signal" => SpecDoc::new(
            "stop_signal",
            "Lifecycle",
            "string",
            Some("SIGTERM"),
            "OS signal sent to stop the container (e.g. SIGINT, SIGQUIT, SIGTERM).",
            None,
        ),
        "stop_grace_period" => SpecDoc::new(
            "stop_grace_period",
            "Lifecycle",
            "duration",
            Some("10s"),
            "Time to wait after sending stop_signal before sending SIGKILL.",
            None,
        ),
        "shm_size" => SpecDoc::new(
            "shm_size",
            "Resources",
            "size",
            Some("64m"),
            "Size of /dev/shm shared memory inside the container (often raised for Postgres or Chromium).",
            None,
        ),
        "tmpfs" => SpecDoc::new(
            "tmpfs",
            "Volume",
            "string | list",
            None,
            "Mounts temporary in-memory filesystems inside the container.",
            None,
        ),
        "devices" => SpecDoc::new(
            "devices",
            "Hardware",
            "list",
            None,
            "Maps host device nodes (e.g. /dev/dri:/dev/dri) into the container.",
            None,
        ),
        "cap_add" => SpecDoc::new(
            "cap_add",
            "Security",
            "list",
            None,
            "Adds specific Linux kernel capabilities (e.g. NET_ADMIN, SYS_PTRACE).",
            None,
        ),
        "cap_drop" => SpecDoc::new(
            "cap_drop",
            "Security",
            "list",
            None,
            "Drops Linux kernel capabilities (e.g. ALL) for least-privilege hardening.",
            None,
        ),
        "security_opt" => SpecDoc::new(
            "security_opt",
            "Security",
            "list",
            None,
            "Sets security labeling, seccomp, AppArmor, or no-new-privileges:true.",
            None,
        ),
        "ulimits" => SpecDoc::new(
            "ulimits",
            "Resources",
            "mapping",
            None,
            "Overrides container process resource limits such as nofile or nproc.",
            None,
        ),
        "sysctls" => SpecDoc::new(
            "sysctls",
            "Runtime",
            "mapping | list",
            None,
            "Namespaced kernel parameters configured inside the container.",
            None,
        ),
        "ipc" => SpecDoc::new(
            "ipc",
            "Runtime",
            "string",
            None,
            "IPC namespace sharing mode (shareable, none, host, service:<name>).",
            None,
        ),
        "pid" => SpecDoc::new(
            "pid",
            "Runtime",
            "string",
            None,
            "PID namespace sharing mode (host, service:<name>, container:<name>).",
            None,
        ),
        "uts" => SpecDoc::new(
            "uts",
            "Runtime",
            "string",
            None,
            "UTS namespace mode (e.g. host).",
            None,
        ),
        "network_mode" => SpecDoc::new(
            "network_mode",
            "Network",
            "string",
            None,
            "Network namespace mode: bridge, host, none, service:<name>, or container:<name>.",
            None,
        ),
        "platform" => SpecDoc::new(
            "platform",
            "Image",
            "string",
            None,
            "Target OS/architecture for image pulls and builds (e.g. linux/amd64, linux/arm64).",
            None,
        ),
        "pull_policy" => SpecDoc::new(
            "pull_policy",
            "Image",
            "string",
            Some("missing"),
            "When Compose should pull the service image: always, never, missing, or build.",
            None,
        ),
        "runtime" => SpecDoc::new(
            "runtime",
            "Runtime",
            "string",
            None,
            "OCI runtime to use (e.g. nvidia, runc).",
            None,
        ),
        "extra_hosts" => SpecDoc::new(
            "extra_hosts",
            "Network",
            "list | mapping",
            None,
            "Adds static host-to-IP entries to /etc/hosts (supports host-gateway).",
            None,
        ),
        "dns" => SpecDoc::new(
            "dns",
            "Network",
            "string | list",
            None,
            "Custom DNS server IP addresses for the container.",
            None,
        ),
        "dns_search" => SpecDoc::new(
            "dns_search",
            "Network",
            "string | list",
            None,
            "Custom DNS search domains for hostname resolution.",
            None,
        ),
        "links" => SpecDoc::new(
            "links",
            "Network",
            "list",
            None,
            "Legacy service links (prefer user-defined networks instead).",
            None,
        ),
        "external_links" => SpecDoc::new(
            "external_links",
            "Network",
            "list",
            None,
            "Links to containers managed outside this Compose file.",
            None,
        ),
        "configs" => SpecDoc::new(
            "configs",
            "Config",
            "list",
            None,
            "Grants this service access to top-level configs.",
            None,
        ),
        "secrets" => SpecDoc::new(
            "secrets",
            "Secret",
            "list",
            None,
            "Grants this service access to top-level secrets under /run/secrets/.",
            None,
        ),
        "extends" => SpecDoc::new(
            "extends",
            "Spec",
            "mapping",
            None,
            "Inherits configuration from another service in this file or an external Compose file.",
            None,
        ),
        "develop" => SpecDoc::new(
            "develop",
            "Develop",
            "mapping",
            None,
            "Development-time file watch rules (sync, rebuild, restart) for docker compose watch.",
            None,
        ),
        "attach" => SpecDoc::new(
            "attach",
            "Logging",
            "boolean",
            Some("true"),
            "Controls whether Compose attaches to stdout/stderr of this service during compose up.",
            None,
        ),
        "annotations" => SpecDoc::new(
            "annotations",
            "Metadata",
            "mapping | list",
            None,
            "OCI/runtime annotations attached to the container.",
            None,
        ),
        "oom_kill_disable" => SpecDoc::new(
            "oom_kill_disable",
            "Resources",
            "boolean",
            Some("false"),
            "Disables the kernel OOM killer for this container (only safe with a strict mem_limit).",
            None,
        ),
        "oom_score_adj" => SpecDoc::new(
            "oom_score_adj",
            "Resources",
            "integer",
            Some("0"),
            "Kernel OOM killer priority adjustment (-1000 to 1000).",
            None,
        ),
        "volumes_from" => SpecDoc::new(
            "volumes_from",
            "Volume",
            "list",
            None,
            "Mounts all volumes defined by another service or container.",
            None,
        ),
        "group_add" => SpecDoc::new(
            "group_add",
            "Security",
            "list",
            None,
            "Additional supplementary numeric GIDs or group names for the container user.",
            None,
        ),
        "mac_address" => SpecDoc::new(
            "mac_address",
            "Network",
            "string",
            None,
            "Static MAC address assigned to the container's primary interface.",
            None,
        ),
        "isolation" => SpecDoc::new(
            "isolation",
            "Runtime",
            "string",
            None,
            "Container isolation technology (primarily for Windows containers: default, process, hyperv).",
            None,
        ),
        "userns_mode" => SpecDoc::new(
            "userns_mode",
            "Security",
            "string",
            None,
            "User namespace mode (e.g. host).",
            None,
        ),
        "cgroup" => SpecDoc::new(
            "cgroup",
            "Runtime",
            "string",
            None,
            "Cgroup namespace mode (host or private).",
            None,
        ),
        "blkio_config" => SpecDoc::new(
            "blkio_config",
            "Resources",
            "mapping",
            None,
            "Block I/O throttling weights and read/write BPS/IOPS limits.",
            None,
        ),
        "credential_spec" => SpecDoc::new(
            "credential_spec",
            "Security",
            "mapping",
            None,
            "Windows gMSA credential specification.",
            None,
        ),
        "device_cgroup_rules" => SpecDoc::new(
            "device_cgroup_rules",
            "Security",
            "list",
            None,
            "Device cgroup access rules for dynamically created device nodes.",
            None,
        ),
        "storage_opt" => SpecDoc::new(
            "storage_opt",
            "Volume",
            "mapping",
            None,
            "Storage driver options such as overlay2 rootfs size.",
            None,
        ),
        _ => return None,
    })
}

fn build_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "context" => SpecDoc::new(
            "build.context",
            "Build",
            "string",
            Some("."),
            "Build context directory path or Git URL sent to the Docker builder.",
            None,
        ),
        "dockerfile" => SpecDoc::new(
            "build.dockerfile",
            "Build",
            "string",
            Some("Dockerfile"),
            "Alternate Dockerfile path relative to build context.",
            None,
        ),
        "dockerfile_inline" => SpecDoc::new(
            "build.dockerfile_inline",
            "Build",
            "string",
            None,
            "Inline Dockerfile instructions embedded directly in Compose YAML.",
            None,
        ),
        "args" => SpecDoc::new(
            "build.args",
            "Build",
            "mapping | list",
            None,
            "Build-time ARG variables passed to the Dockerfile.",
            None,
        ),
        "target" => SpecDoc::new(
            "build.target",
            "Build",
            "string",
            None,
            "Target stage name in a multi-stage Dockerfile.",
            None,
        ),
        "cache_from" => SpecDoc::new(
            "build.cache_from",
            "Build",
            "list",
            None,
            "Image/cache sources inspected during build for layer caching.",
            None,
        ),
        "cache_to" => SpecDoc::new(
            "build.cache_to",
            "Build",
            "list",
            None,
            "Destination where Buildx exports build cache layers.",
            None,
        ),
        "platforms" => SpecDoc::new(
            "build.platforms",
            "Build",
            "list",
            None,
            "Target architectures for multi-platform builds.",
            None,
        ),
        "secrets" => SpecDoc::new(
            "build.secrets",
            "Build",
            "list",
            None,
            "Build-time secrets exposed via RUN --mount=type=secret without baking into layers.",
            None,
        ),
        "ssh" => SpecDoc::new(
            "build.ssh",
            "Build",
            "list | mapping",
            None,
            "SSH agent sockets/keys forwarded to the builder.",
            None,
        ),
        "labels" => SpecDoc::new(
            "build.labels",
            "Build",
            "mapping | list",
            None,
            "Metadata labels baked into the built image.",
            None,
        ),
        "network" => SpecDoc::new(
            "build.network",
            "Build",
            "string",
            None,
            "Network mode for RUN instructions during build.",
            None,
        ),
        "no_cache" => SpecDoc::new(
            "build.no_cache",
            "Build",
            "boolean",
            Some("false"),
            "Disables build layer cache for this service.",
            None,
        ),
        "pull" => SpecDoc::new(
            "build.pull",
            "Build",
            "boolean",
            Some("false"),
            "Always attempt to pull a newer base image when building.",
            None,
        ),
        _ => return None,
    })
}

fn healthcheck_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "test" => SpecDoc::new(
            "healthcheck.test",
            "Health",
            "string | list",
            None,
            "Command executed inside the container to check health.",
            Some(
                "Use [\"CMD\", ...], [\"CMD-SHELL\", \"...\"], or [\"NONE\"] to disable inherited checks.",
            ),
        ),
        "interval" => SpecDoc::new(
            "healthcheck.interval",
            "Health",
            "duration",
            Some("30s"),
            "Time between consecutive healthcheck probes.",
            None,
        ),
        "timeout" => SpecDoc::new(
            "healthcheck.timeout",
            "Health",
            "duration",
            Some("30s"),
            "Maximum time a single healthcheck probe may take before counting as failed.",
            None,
        ),
        "retries" => SpecDoc::new(
            "healthcheck.retries",
            "Health",
            "integer",
            Some("3"),
            "Consecutive failures needed before marking the container unhealthy.",
            None,
        ),
        "start_period" => SpecDoc::new(
            "healthcheck.start_period",
            "Health",
            "duration",
            Some("0s"),
            "Initialization grace period during which failed probes do not count against retries.",
            None,
        ),
        "start_interval" => SpecDoc::new(
            "healthcheck.start_interval",
            "Health",
            "duration",
            Some("5s"),
            "Probe interval used while inside start_period.",
            None,
        ),
        "disable" => SpecDoc::new(
            "healthcheck.disable",
            "Health",
            "boolean",
            Some("false"),
            "Disables any healthcheck inherited from the base image.",
            None,
        ),
        _ => return None,
    })
}

fn depends_on_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "condition" => SpecDoc::new(
            "depends_on.condition",
            "Lifecycle",
            "string",
            Some("service_started"),
            "Condition required before starting the dependent service.",
            Some("service_started | service_healthy | service_completed_successfully"),
        ),
        "restart" => SpecDoc::new(
            "depends_on.restart",
            "Lifecycle",
            "boolean",
            Some("false"),
            "Automatically restart this service if the dependency is recreated or updated.",
            None,
        ),
        "required" => SpecDoc::new(
            "depends_on.required",
            "Lifecycle",
            "boolean",
            Some("true"),
            "Fail startup if the dependency is disabled (e.g. via profiles) when true.",
            None,
        ),
        _ => return None,
    })
}

fn deploy_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "mode" => SpecDoc::new(
            "deploy.mode",
            "Deploy",
            "string",
            Some("replicated"),
            "Scheduling mode: replicated (explicit count) or global (one per node).",
            None,
        ),
        "replicas" => SpecDoc::new(
            "deploy.replicas",
            "Deploy",
            "integer",
            Some("1"),
            "Number of running container replicas for this service.",
            None,
        ),
        "resources" => SpecDoc::new(
            "deploy.resources",
            "Resources",
            "mapping",
            None,
            "CPU, memory, PID, and GPU limits and reservations.",
            None,
        ),
        "restart_policy" => SpecDoc::new(
            "deploy.restart_policy",
            "Lifecycle",
            "mapping",
            None,
            "Swarm-style restart policy (condition, delay, max_attempts, window).",
            None,
        ),
        "update_config" => SpecDoc::new(
            "deploy.update_config",
            "Deploy",
            "mapping",
            None,
            "Rolling update parallelism, delay, and failure action.",
            None,
        ),
        "rollback_config" => SpecDoc::new(
            "deploy.rollback_config",
            "Deploy",
            "mapping",
            None,
            "Automatic rollback parameters if a deployment update fails.",
            None,
        ),
        "placement" => SpecDoc::new(
            "deploy.placement",
            "Deploy",
            "mapping",
            None,
            "Node placement constraints and spread preferences.",
            None,
        ),
        "endpoint_mode" => SpecDoc::new(
            "deploy.endpoint_mode",
            "Network",
            "string",
            Some("vip"),
            "Service discovery mode: vip or dnsrr.",
            None,
        ),
        "labels" => SpecDoc::new(
            "deploy.labels",
            "Metadata",
            "mapping | list",
            None,
            "Labels attached to the Swarm service.",
            None,
        ),
        _ => return None,
    })
}

fn deploy_resource_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "cpus" => SpecDoc::new(
            "resources.cpus",
            "Resources",
            "string | float",
            None,
            "CPU quota or reservation in logical cores (e.g. '0.50').",
            None,
        ),
        "memory" => SpecDoc::new(
            "resources.memory",
            "Resources",
            "size",
            None,
            "Memory limit or reservation (e.g. 512M, 2G).",
            None,
        ),
        "pids" => SpecDoc::new(
            "resources.pids",
            "Resources",
            "integer",
            None,
            "Maximum number of PIDs allowed in the container.",
            None,
        ),
        "devices" => SpecDoc::new(
            "resources.devices",
            "Hardware",
            "list",
            None,
            "Generic/GPU device reservations (driver, count, capabilities).",
            None,
        ),
        _ => return None,
    })
}

fn deploy_restart_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "condition" => SpecDoc::new(
            "restart_policy.condition",
            "Lifecycle",
            "string",
            Some("any"),
            "Restart condition: none, on-failure, or any.",
            None,
        ),
        "delay" => SpecDoc::new(
            "restart_policy.delay",
            "Lifecycle",
            "duration",
            Some("5s"),
            "Delay between restart attempts.",
            None,
        ),
        "max_attempts" => SpecDoc::new(
            "restart_policy.max_attempts",
            "Lifecycle",
            "integer",
            None,
            "Maximum restart attempts before giving up.",
            None,
        ),
        "window" => SpecDoc::new(
            "restart_policy.window",
            "Lifecycle",
            "duration",
            None,
            "Time window used to evaluate whether restarts are succeeding.",
            None,
        ),
        _ => return None,
    })
}

fn deploy_update_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "parallelism" => SpecDoc::new(
            "update_config.parallelism",
            "Deploy",
            "integer",
            Some("1"),
            "Number of containers updated simultaneously.",
            None,
        ),
        "delay" => SpecDoc::new(
            "update_config.delay",
            "Deploy",
            "duration",
            Some("0s"),
            "Wait time between updating container batches.",
            None,
        ),
        "failure_action" => SpecDoc::new(
            "update_config.failure_action",
            "Deploy",
            "string",
            Some("pause"),
            "Action on update failure: continue, pause, or rollback.",
            None,
        ),
        "monitor" => SpecDoc::new(
            "update_config.monitor",
            "Deploy",
            "duration",
            Some("5s"),
            "Duration to monitor each updated task for failure.",
            None,
        ),
        "max_failure_ratio" => SpecDoc::new(
            "update_config.max_failure_ratio",
            "Deploy",
            "float",
            Some("0"),
            "Failure rate tolerated during an update.",
            None,
        ),
        "order" => SpecDoc::new(
            "update_config.order",
            "Deploy",
            "string",
            Some("stop-first"),
            "Update order: stop-first or start-first.",
            None,
        ),
        _ => return None,
    })
}

fn deploy_placement_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "constraints" => SpecDoc::new(
            "placement.constraints",
            "Deploy",
            "list",
            None,
            "Node attribute expressions required for scheduling.",
            None,
        ),
        "preferences" => SpecDoc::new(
            "placement.preferences",
            "Deploy",
            "list",
            None,
            "Spread strategies across node labels.",
            None,
        ),
        "max_replicas_per_node" => SpecDoc::new(
            "placement.max_replicas_per_node",
            "Deploy",
            "integer",
            None,
            "Cap on replicas scheduled on a single node.",
            None,
        ),
        _ => return None,
    })
}

fn logging_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "driver" => SpecDoc::new(
            "logging.driver",
            "Logging",
            "string",
            Some("json-file"),
            "Docker log driver (json-file, local, syslog, journald, fluentd, none).",
            None,
        ),
        "options" => SpecDoc::new(
            "logging.options",
            "Logging",
            "mapping",
            None,
            "Driver options such as max-size (e.g. '10m') and max-file (e.g. '3').",
            None,
        ),
        _ => return None,
    })
}

fn ports_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "target" => SpecDoc::new(
            "ports.target",
            "Ports",
            "integer",
            None,
            "Port number inside the container.",
            None,
        ),
        "published" => SpecDoc::new(
            "ports.published",
            "Ports",
            "string | integer",
            None,
            "Published host port or range.",
            None,
        ),
        "host_ip" => SpecDoc::new(
            "ports.host_ip",
            "Ports",
            "string",
            Some("0.0.0.0"),
            "Host interface IP to bind (e.g. 127.0.0.1 to keep local only).",
            None,
        ),
        "protocol" => SpecDoc::new(
            "ports.protocol",
            "Ports",
            "string",
            Some("tcp"),
            "Transport protocol: tcp or udp.",
            None,
        ),
        "mode" => SpecDoc::new(
            "ports.mode",
            "Ports",
            "string",
            Some("ingress"),
            "Swarm publishing mode: host or ingress.",
            None,
        ),
        "name" => SpecDoc::new(
            "ports.name",
            "Ports",
            "string",
            None,
            "Optional human-readable port name.",
            None,
        ),
        "app_protocol" => SpecDoc::new(
            "ports.app_protocol",
            "Ports",
            "string",
            None,
            "Application protocol hint (e.g. http, https).",
            None,
        ),
        _ => return None,
    })
}

fn volumes_mount_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "type" => SpecDoc::new(
            "volumes.type",
            "Volume",
            "string",
            None,
            "Mount type: volume, bind, tmpfs, npipe, or cluster.",
            None,
        ),
        "source" => SpecDoc::new(
            "volumes.source",
            "Volume",
            "string",
            None,
            "Host path (for bind) or named volume key (for volume).",
            None,
        ),
        "target" => SpecDoc::new(
            "volumes.target",
            "Volume",
            "string",
            None,
            "Destination path inside the container.",
            None,
        ),
        "read_only" => SpecDoc::new(
            "volumes.read_only",
            "Volume",
            "boolean",
            Some("false"),
            "Mounts the volume read-only inside the container.",
            None,
        ),
        "bind" => SpecDoc::new(
            "volumes.bind",
            "Volume",
            "mapping",
            None,
            "Bind-specific options (propagation, create_host_path, selinux).",
            None,
        ),
        "volume" => SpecDoc::new(
            "volumes.volume",
            "Volume",
            "mapping",
            None,
            "Volume-specific options such as nocopy.",
            None,
        ),
        "tmpfs" => SpecDoc::new(
            "volumes.tmpfs",
            "Volume",
            "mapping",
            None,
            "tmpfs mount options (size, mode).",
            None,
        ),
        _ => return None,
    })
}

fn service_network_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "aliases" => SpecDoc::new(
            "networks.aliases",
            "Network",
            "list",
            None,
            "Additional DNS hostnames resolving to this container on the network.",
            None,
        ),
        "ipv4_address" => SpecDoc::new(
            "networks.ipv4_address",
            "Network",
            "string",
            None,
            "Static IPv4 address on a custom IPAM subnet.",
            None,
        ),
        "ipv6_address" => SpecDoc::new(
            "networks.ipv6_address",
            "Network",
            "string",
            None,
            "Static IPv6 address on a custom IPAM subnet.",
            None,
        ),
        "link_local_ips" => SpecDoc::new(
            "networks.link_local_ips",
            "Network",
            "list",
            None,
            "Link-local IP addresses assigned to the container.",
            None,
        ),
        "priority" => SpecDoc::new(
            "networks.priority",
            "Network",
            "integer",
            Some("0"),
            "Priority used to pick the default gateway when attached to multiple networks.",
            None,
        ),
        _ => return None,
    })
}

fn asset_mount_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "source" => SpecDoc::new(
            "source",
            "Spec",
            "string",
            None,
            "Key of the top-level config or secret definition.",
            None,
        ),
        "target" => SpecDoc::new(
            "target",
            "Spec",
            "string",
            None,
            "Mount path inside the container.",
            None,
        ),
        "uid" => SpecDoc::new(
            "uid",
            "Spec",
            "string",
            Some("0"),
            "Numeric UID owning the mounted file.",
            None,
        ),
        "gid" => SpecDoc::new(
            "gid",
            "Spec",
            "string",
            Some("0"),
            "Numeric GID owning the mounted file.",
            None,
        ),
        "mode" => SpecDoc::new(
            "mode",
            "Spec",
            "octal",
            Some("0444"),
            "POSIX file permissions for the mounted file (e.g. 0400).",
            None,
        ),
        _ => return None,
    })
}

fn develop_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "watch" => SpecDoc::new(
            "develop.watch",
            "Develop",
            "list",
            None,
            "Watch triggers executed by `docker compose watch` when host files change.",
            None,
        ),
        _ => return None,
    })
}

fn develop_watch_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "action" => SpecDoc::new(
            "watch.action",
            "Develop",
            "string",
            None,
            "Action on file change: sync, rebuild, sync+restart, or sync+exec.",
            None,
        ),
        "path" => SpecDoc::new(
            "watch.path",
            "Develop",
            "string",
            None,
            "Host path watched for modifications.",
            None,
        ),
        "target" => SpecDoc::new(
            "watch.target",
            "Develop",
            "string",
            None,
            "Container target directory for synced files.",
            None,
        ),
        "ignore" => SpecDoc::new(
            "watch.ignore",
            "Develop",
            "list",
            None,
            "Glob patterns excluded from file watching.",
            None,
        ),
        _ => return None,
    })
}

fn top_network_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "driver" => SpecDoc::new(
            "networks.driver",
            "Network",
            "string",
            Some("bridge"),
            "Docker network driver: bridge, overlay, macvlan, ipvlan, host, or none.",
            None,
        ),
        "driver_opts" => SpecDoc::new(
            "networks.driver_opts",
            "Network",
            "mapping",
            None,
            "Driver-specific key-value parameters.",
            None,
        ),
        "attachable" => SpecDoc::new(
            "networks.attachable",
            "Network",
            "boolean",
            Some("false"),
            "Allows standalone containers to attach to this network.",
            None,
        ),
        "enable_ipv6" => SpecDoc::new(
            "networks.enable_ipv6",
            "Network",
            "boolean",
            Some("false"),
            "Enables IPv6 addressing on this network.",
            None,
        ),
        "external" => SpecDoc::new(
            "networks.external",
            "Network",
            "boolean | mapping",
            Some("false"),
            "Uses a pre-existing network created outside this Compose stack.",
            None,
        ),
        "internal" => SpecDoc::new(
            "networks.internal",
            "Network",
            "boolean",
            Some("false"),
            "Restricts external/internet routing for containers on this network.",
            None,
        ),
        "ipam" => SpecDoc::new(
            "networks.ipam",
            "Network",
            "mapping",
            None,
            "Custom IP Address Management (driver and subnet/gateway configs).",
            None,
        ),
        "labels" => SpecDoc::new(
            "networks.labels",
            "Network",
            "mapping | list",
            None,
            "Metadata labels applied to the network.",
            None,
        ),
        "name" => SpecDoc::new(
            "networks.name",
            "Network",
            "string",
            None,
            "Explicit Docker network name bypassing the <project>_ prefix.",
            None,
        ),
        _ => return None,
    })
}

fn ipam_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "driver" => SpecDoc::new(
            "ipam.driver",
            "Network",
            "string",
            Some("default"),
            "IPAM driver name.",
            None,
        ),
        "config" => SpecDoc::new(
            "ipam.config",
            "Network",
            "list",
            None,
            "List of subnet, ip_range, and gateway blocks.",
            None,
        ),
        "options" => SpecDoc::new(
            "ipam.options",
            "Network",
            "mapping",
            None,
            "IPAM driver options.",
            None,
        ),
        _ => return None,
    })
}

fn ipam_config_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "subnet" => SpecDoc::new(
            "ipam.config.subnet",
            "Network",
            "CIDR",
            None,
            "CIDR subnet range (e.g. 172.28.0.0/16).",
            None,
        ),
        "ip_range" => SpecDoc::new(
            "ipam.config.ip_range",
            "Network",
            "CIDR",
            None,
            "Sub-range of IPs allocated to containers.",
            None,
        ),
        "gateway" => SpecDoc::new(
            "ipam.config.gateway",
            "Network",
            "IP",
            None,
            "IPv4/IPv6 gateway address for the subnet.",
            None,
        ),
        "aux_addresses" => SpecDoc::new(
            "ipam.config.aux_addresses",
            "Network",
            "mapping",
            None,
            "Reserved auxiliary IP addresses excluded from allocation.",
            None,
        ),
        _ => return None,
    })
}

fn top_volume_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "driver" => SpecDoc::new(
            "volumes.driver",
            "Volume",
            "string",
            Some("local"),
            "Volume driver (default: local).",
            None,
        ),
        "driver_opts" => SpecDoc::new(
            "volumes.driver_opts",
            "Volume",
            "mapping",
            None,
            "Driver options (e.g. NFS mount options or tmpfs type).",
            None,
        ),
        "external" => SpecDoc::new(
            "volumes.external",
            "Volume",
            "boolean | mapping",
            Some("false"),
            "Uses an existing Docker volume created outside this Compose stack.",
            None,
        ),
        "labels" => SpecDoc::new(
            "volumes.labels",
            "Volume",
            "mapping | list",
            None,
            "Metadata labels applied to the volume.",
            None,
        ),
        "name" => SpecDoc::new(
            "volumes.name",
            "Volume",
            "string",
            None,
            "Explicit Docker volume name bypassing the <project>_ prefix.",
            None,
        ),
        _ => return None,
    })
}

fn top_asset_sub_doc(sub: &str) -> Option<SpecDoc> {
    Some(match sub {
        "file" => SpecDoc::new(
            "file",
            "Spec",
            "path",
            None,
            "Host file path whose contents populate this config or secret.",
            None,
        ),
        "environment" => SpecDoc::new(
            "environment",
            "Spec",
            "string",
            None,
            "Host environment variable name whose value populates this config or secret.",
            None,
        ),
        "content" => SpecDoc::new(
            "content",
            "Spec",
            "string",
            None,
            "Inline string content for a config.",
            None,
        ),
        "external" => SpecDoc::new(
            "external",
            "Spec",
            "boolean | mapping",
            Some("false"),
            "References an externally created config or secret.",
            None,
        ),
        "name" => SpecDoc::new(
            "name",
            "Spec",
            "string",
            None,
            "Explicit Docker config or secret name.",
            None,
        ),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_top_level_service_nested_and_value_docs() {
        let p = |parts: &[&str]| parts.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(doc_for_path(&p(&["services"])).unwrap().title, "services");
        assert_eq!(doc_for_path(&p(&["x-common"])).unwrap().badge, "Extension");
        assert_eq!(
            doc_for_path(&p(&["services", "api", "healthcheck", "interval"]))
                .unwrap()
                .default,
            Some("30s")
        );
        assert_eq!(
            doc_for_path(&p(&[
                "services",
                "api",
                "deploy",
                "resources",
                "limits",
                "memory"
            ]))
            .unwrap()
            .title,
            "resources.memory"
        );
        assert_eq!(
            doc_for_path(&p(&["networks", "backend", "ipam", "config", "subnet"]))
                .unwrap()
                .value_type,
            "CIDR"
        );
        assert!(
            explain_value(&p(&["services", "api", "restart"]), "unless-stopped")
                .unwrap()
                .contains("explicitly stopped")
        );
        assert!(
            explain_value(
                &p(&["services", "api", "depends_on", "db", "condition"]),
                "service_healthy"
            )
            .unwrap()
            .contains("healthcheck")
        );
    }
}
