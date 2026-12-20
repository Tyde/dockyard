//! Changes to standalone containers. Re-inspect by immutable ID before every write.
//! Engine errors can echo command arguments or environment values, so report stages only.
use bollard::{
    Docker,
    models::{
        ContainerCreateBody, ContainerInspectResponse, ContainerUpdateBody, EndpointSettings,
        NetworkingConfig, RestartPolicy, RestartPolicyNameEnum,
    },
    query_parameters::RenameContainerOptionsBuilder,
};
use dockyard_core::{
    BackendError, BackendEvent, CommandId, ContainerConfig, ContainerEdit, EventSink, RunSpec,
};

fn failed(message: &str) -> BackendError {
    BackendError::Failed(message.into())
}

fn config(c: &ContainerInspectResponse) -> Result<ContainerConfig, BackendError> {
    let invalid =
        || failed("Incomplete Docker configuration. Refresh the container and try again.");
    let cfg = c.config.as_ref().ok_or_else(invalid)?;
    let host = c.host_config.as_ref().ok_or_else(invalid)?;
    let state = c.state.as_ref().ok_or_else(invalid)?;
    if cfg
        .labels
        .iter()
        .flat_map(|m| m.keys())
        .any(|key| dockyard_core::ResourceSnapshot::managed_container_label(key))
    {
        return Err(failed(
            "Managed containers must be edited through their stack.",
        ));
    }
    if host.auto_remove == Some(true)
        || state.paused == Some(true)
        || state.restarting == Some(true)
        || !matches!(
            state.status.map(|s| s.to_string()).as_deref(),
            Some("running" | "created" | "exited" | "stopped")
        )
    {
        return Err(failed(
            "Editing requires a running or stopped container without automatic removal.",
        ));
    }
    let mut ports = vec![];
    for (port, bindings) in host.port_bindings.iter().flatten() {
        for binding in bindings.iter().flatten() {
            let ip = binding
                .host_ip
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| format!("{s}:"))
                .unwrap_or_default();
            let published = binding.host_port.as_deref().unwrap_or_default();
            ports.push(format!("{ip}{published}:{port}"));
        }
    }
    ports.sort();
    let mut volumes = host.binds.clone().unwrap_or_default();
    // Image-declared volumes have no HostConfig.Binds entry. Reuse the actual
    // volume name, otherwise Docker would silently create a fresh empty volume.
    let mut extra = vec![];
    for mount in c.mounts.iter().flatten() {
        let Some(name) = mount.name.as_deref().filter(|s| !s.is_empty()) else {
            continue;
        };
        let dest = mount.destination.as_deref().ok_or_else(invalid)?;
        if host
            .mounts
            .iter()
            .flatten()
            .any(|m| m.target.as_deref() == Some(dest))
        {
            continue;
        }
        let mode = if mount.rw == Some(false) { ":ro" } else { "" };
        let binding = format!("{name}:{dest}{mode}");
        if let Some(anonymous) = volumes.iter_mut().find(|v| v.as_str() == dest) {
            *anonymous = binding;
        } else if !volumes.iter().any(|v| v.split(':').nth(1) == Some(dest)) {
            extra.push(binding);
        }
    }
    extra.sort();
    volumes.extend(extra);
    let restart = host
        .restart_policy
        .as_ref()
        .and_then(|p| p.name)
        .map(|v| v.to_string())
        .filter(|v| !v.is_empty() && v != "no");
    let spec = RunSpec {
        image: cfg.image.clone().ok_or_else(invalid)?,
        name: Some(
            c.name
                .as_deref()
                .ok_or_else(invalid)?
                .trim_start_matches('/')
                .to_owned(),
        ),
        env: cfg.env.clone().unwrap_or_default(),
        ports,
        volumes,
        restart,
        command: cfg.cmd.clone().unwrap_or_default(),
    };
    if spec.validate().is_err()
        || spec
            .env
            .iter()
            .chain(&spec.volumes)
            .any(|s| s.contains(['\n', '\r']) || s.trim_start() != s)
        || spec.volumes.iter().any(|v| v.trim_end() != v)
    {
        return Err(failed(
            "This container uses port, mount or environment settings the editor cannot safely represent.",
        ));
    }
    Ok(ContainerConfig {
        spec,
        running: state.running.ok_or_else(invalid)?,
    })
}

fn policy(spec: &RunSpec) -> Result<RestartPolicy, BackendError> {
    Ok(RestartPolicy {
        name: Some(match spec.restart.as_deref() {
            Some(name) => super::resources::restart_policy(name)?,
            None => RestartPolicyNameEnum::NO,
        }),
        maximum_retry_count: Some(0),
    })
}

fn replacement(
    c: &ContainerInspectResponse,
    edit: &ContainerEdit,
) -> Result<ContainerCreateBody, BackendError> {
    let invalid = || failed("Cannot preserve the original Docker configuration.");
    let mut host = c.host_config.clone().ok_or_else(invalid)?;
    if host.volumes_from.as_ref().is_some_and(|v| !v.is_empty()) {
        return Err(failed(
            "Cannot safely recreate a container using volumes-from.",
        ));
    }
    for mount in host.mounts.iter_mut().flatten() {
        if mount.typ == Some(bollard::models::MountType::VOLUME)
            && mount.source.as_deref().is_none_or(str::is_empty)
        {
            let original = c
                .mounts
                .iter()
                .flatten()
                .find(|m| m.destination == mount.target)
                .ok_or_else(invalid)?;
            mount.source = Some(
                original
                    .name
                    .clone()
                    .filter(|n| !n.is_empty())
                    .ok_or_else(invalid)?,
            );
        }
    }
    // ContainerConfig and ContainerCreateBody have the same Docker JSON fields.
    let mut body: ContainerCreateBody = serde_json::from_value(
        serde_json::to_value(c.config.as_ref().ok_or_else(invalid)?).map_err(|_| invalid())?,
    )
    .map_err(|_| invalid())?;
    let spec = &edit.desired;
    let before = &edit.expected.spec;
    let changes = super::resources::run_config(spec)?;
    let settings = changes.host_config.ok_or_else(invalid)?;
    body.image = Some(
        c.image
            .clone()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?,
    );
    if before.env != spec.env {
        body.env = changes.env;
    }
    if before.command != spec.command {
        body.cmd = changes.cmd;
    }
    if before.restart != spec.restart {
        host.restart_policy = Some(policy(spec)?);
    }
    if before.ports != spec.ports {
        if host.publish_all_ports == Some(true) {
            return Err(failed(
                "Cannot edit individual ports while Docker publishes all exposed ports.",
            ));
        }
        host.port_bindings = settings.port_bindings;
        for key in changes.exposed_ports.into_iter().flatten() {
            let exposed = body.exposed_ports.get_or_insert_default();
            if !exposed.contains(&key) {
                exposed.push(key);
            }
        }
    }
    host.binds = settings.binds;
    body.host_config = Some(host);
    // Keep user network settings, dropping the old endpoint's generated addresses and IDs.
    if let Some(networks) = c
        .network_settings
        .as_ref()
        .and_then(|n| n.networks.as_ref())
        .filter(|n| !n.is_empty())
    {
        let endpoints = networks
            .iter()
            .map(|(name, e)| {
                (
                    name.clone(),
                    EndpointSettings {
                        ipam_config: e.ipam_config.clone(),
                        mac_address: e.mac_address.clone().filter(|s| !s.is_empty()),
                        aliases: e.aliases.clone(),
                        links: e.links.clone(),
                        driver_opts: e.driver_opts.clone(),
                        gw_priority: e.gw_priority,
                        ..Default::default()
                    },
                )
            })
            .collect();
        body.networking_config = Some(NetworkingConfig {
            endpoints_config: Some(endpoints),
        });
    }
    Ok(body)
}

async fn rename(client: &Docker, id: &str, name: &str) -> Result<(), bollard::errors::Error> {
    client
        .rename_container(id, RenameContainerOptionsBuilder::new().name(name).build())
        .await
}

/// Stage while the original is intact. Only retire it once the replacement has
/// its final name and (if needed) Docker has acknowledged starting it.
async fn recreate(
    client: &Docker,
    id: &str,
    old: &str,
    name: &str,
    running: bool,
    body: ContainerCreateBody,
) -> Result<(), BackendError> {
    // The usual request timeout may be shorter than the configured stop grace period.
    // Avoid starting an unbounded stop we cannot reliably recover from.
    let grace = body.stop_timeout.unwrap_or(30);
    if running && grace < 0 {
        return Err(failed(
            "Stop this container manually before editing. Its stop timeout is unlimited.",
        ));
    }
    let stop_timeout = client
        .timeout()
        .saturating_add(std::time::Duration::from_secs(grace.max(0) as u64));
    let staged = client.create_container(None, body).await.map_err(|_| {
        failed("Docker could not create the replacement. The original is unchanged.")
    })?;
    let new = &staged.id;
    let backup = format!("dockyard-backup-{id}");
    let mut renamed = false;
    let mut stopped = false;
    let swap = async {
        if running {
            let stop = client
                .clone()
                .with_timeout(stop_timeout)
                .stop_container(id, None)
                .await;
            match stop {
                Ok(bollard::container::StopContainerResult::Stopped) => stopped = true,
                Ok(bollard::container::StopContainerResult::AlreadyStopped) => {
                    return Err("stop the original because it had already stopped");
                }
                Err(_) => {
                    // A lost response can mean the stop actually completed. Only restart
                    // a verified stopped original, and report uncertain outcomes explicitly.
                    stopped = client.inspect_container(id, None).await.is_ok_and(|c| {
                        c.id.as_deref() == Some(id)
                            && c.state.is_some_and(|s| s.running == Some(false))
                    });
                    return Err("confirm the original stopped");
                }
            }
        }
        if name == old {
            rename(client, id, &backup)
                .await
                .map_err(|_| "reserve the original name")?;
            renamed = true;
        }
        rename(client, new, name)
            .await
            .map_err(|_| "name the replacement")?;
        if running {
            client
                .start_container(new, None)
                .await
                .map_err(|_| "start the replacement")?;
        }
        Ok::<_, &str>(())
    }
    .await;
    if let Err(stage) = swap {
        let removed = client.remove_container(new, None).await.is_ok();
        let restored = !renamed || rename(client, id, old).await.is_ok();
        let restarted = !stopped || (removed && client.start_container(id, None).await.is_ok());
        let recovery = if removed && restored && restarted && (!running || stopped) {
            if stopped {
                format!("Original {old} restarted.")
            } else {
                format!("Original {old} retained.")
            }
        } else {
            format!(
                "Recovery incomplete. Check original {id} and replacement {new} before retrying."
            )
        };
        return Err(failed(&format!("Could not {stage}. {recovery}")));
    }
    client.remove_container(id, None).await.map_err(|_| {
        failed(&format!(
            "Replacement {name} is ready, but Docker could not remove old container {id}."
        ))
    })
}

pub(super) async fn execute(
    client: &Docker,
    id: &str,
    edit: Option<Box<ContainerEdit>>,
    sink: &EventSink,
    cmd: CommandId,
) -> Result<(), BackendError> {
    let inspected = client
        .inspect_container(id, None)
        .await
        .map_err(|_| failed("Could not inspect the selected container."))?;
    if inspected.id.as_deref() != Some(id) {
        return Err(failed("Container identity changed."));
    }
    let current = config(&inspected)?;
    let Some(edit) = edit else {
        return sink
            .send(BackendEvent::ContainerConfig(cmd, current))
            .await
            .map_err(|_| BackendError::Disconnected);
    };
    edit.check(&current)?;
    let old = current.spec.name.as_deref().unwrap_or_default();
    let name = edit.desired.name.as_deref().unwrap_or_default();
    if edit.recreates() {
        let body = replacement(&inspected, &edit)?;
        recreate(client, id, old, name, current.running, body).await?;
    } else {
        if name != old {
            rename(client, id, name).await.map_err(|_| {
                failed("Could not rename the container. Check the name is available.")
            })?;
        }
        if current.spec.restart != edit.desired.restart {
            let update = ContainerUpdateBody {
                restart_policy: Some(policy(&edit.desired)?),
                ..Default::default()
            };
            if client.update_container(id, update).await.is_err() {
                if name != old && rename(client, id, old).await.is_err() {
                    return Err(failed(
                        "Restart policy update failed and the original name could not be restored.",
                    ));
                }
                return Err(failed("Docker could not update the restart policy."));
            }
        }
    }
    sink.send(BackendEvent::CommandOutput(
        cmd,
        format!("Updated {name}\n").into_bytes(),
    ))
    .await
    .map_err(|_| BackendError::Disconnected)
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> ContainerInspectResponse {
        serde_json::from_value(json!({
            "Id":"old", "Name":"/web","Image":"sha256:pinned",
            "Config":{"Image":"nginx","User":"42","Env":["A=a b "],"Cmd":["echo","a b"],
                "Labels":{"team":"infra"},"Entrypoint":["/start"],"ExposedPorts":{"80/tcp":{}}},
            "HostConfig":{"Memory":1048576,"RestartPolicy":{"Name":"on-failure","MaximumRetryCount":4},
                "Binds":["data:/srv:ro"],"PortBindings":{"80/tcp":[{"HostIp":"127.0.0.1","HostPort":"8080"}]}},
            "Mounts":[{"Type":"volume","Name":"anon","Destination":"/db","RW":true}],
            "NetworkSettings":{"Networks":{"front":{"Aliases":["app"],"IPAddress":"10.1.1.2"}}},
            "State":{"Running":true,"Status":"running"}
        })).unwrap()
    }

    #[test]
    fn edit_preserves_engine_settings_and_reuses_anonymous_volumes() {
        let c = fixture();
        let expected = config(&c).unwrap();
        assert_eq!(expected.spec.ports, ["127.0.0.1:8080:80/tcp"]);
        assert_eq!(expected.spec.volumes, ["data:/srv:ro", "anon:/db"]);
        let mut desired = expected.spec.clone();
        desired.ports = vec!["9090:90".into()];
        let body = replacement(&c, &ContainerEdit { expected, desired }).unwrap();
        assert_eq!(body.image.unwrap(), "sha256:pinned");
        assert_eq!(body.cmd.unwrap(), ["echo", "a b"]);
        assert_eq!(body.env.unwrap(), ["A=a b "]);
        assert_eq!(body.entrypoint.unwrap(), ["/start"]);
        assert_eq!(body.labels.unwrap()["team"], "infra");
        let host = body.host_config.unwrap();
        assert_eq!(host.memory, Some(1048576));
        assert_eq!(host.binds.unwrap(), ["data:/srv:ro", "anon:/db"]);
        assert_eq!(host.restart_policy.unwrap().maximum_retry_count, Some(4));
        assert!(host.port_bindings.unwrap().contains_key("90/tcp"));
        let networks = body.networking_config.unwrap().endpoints_config.unwrap();
        assert!(networks["front"].ip_address.is_none());
        assert_eq!(networks["front"].aliases.as_ref().unwrap(), &["app"]);
    }

    #[test]
    fn edit_preserves_network_mac_on_recreation() {
        let mut c = fixture();
        let mac = "02:42:ab:cd:ef:12";
        c.network_settings
            .as_mut()
            .unwrap()
            .networks
            .as_mut()
            .unwrap()
            .get_mut("front")
            .unwrap()
            .mac_address = Some(mac.into());
        let expected = config(&c).unwrap();
        let mut desired = expected.spec.clone();
        desired.env.push("MODE=production".into());
        let body = replacement(&c, &ContainerEdit { expected, desired }).unwrap();
        assert_eq!(
            body.networking_config.unwrap().endpoints_config.unwrap()["front"]
                .mac_address
                .as_deref(),
            Some(mac)
        );
    }

    #[test]
    fn edit_rejects_port_removal_when_docker_would_republish() {
        let mut c = fixture();
        c.host_config.as_mut().unwrap().publish_all_ports = Some(true);
        let expected = config(&c).unwrap();
        let mut desired = expected.spec.clone();
        desired.ports.clear();
        assert!(replacement(&c, &ContainerEdit { expected, desired }).is_err());
    }

    #[test]
    fn edit_accepts_explicit_stopped_state() {
        let mut c = fixture();
        c.state =
            Some(serde_json::from_value(json!({"Status":"stopped","Running":false})).unwrap());
        assert!(!config(&c).unwrap().running);
    }

    #[test]
    fn edit_blocks_managed_or_auto_removing_targets() {
        let mut c = fixture();
        c.config
            .as_mut()
            .unwrap()
            .labels
            .as_mut()
            .unwrap()
            .insert("com.docker.compose.service".into(), "api".into());
        assert!(config(&c).is_err());
        let mut c = fixture();
        c.host_config.as_mut().unwrap().auto_remove = Some(true);
        assert!(config(&c).is_err());
    }

    #[tokio::test]
    async fn edit_recovery_and_stopped_state_use_engine_ids() {
        use tokio::{
            io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
            net::TcpListener,
        };
        for (running, stop_case) in [
            (true, "ok"),
            (false, "ok"),
            (true, "ambiguous"),
            (true, "slow"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client = Docker::connect_with_http(
                &format!("http://{}", listener.local_addr().unwrap()),
                1,
                bollard::API_DEFAULT_VERSION,
            )
            .unwrap();
            let server = tokio::spawn(async move {
                let mut paths = Vec::new();
                loop {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut reader = BufReader::new(&mut socket);
                    let mut line = String::new();
                    reader.read_line(&mut line).await.unwrap();
                    let mut words = line.split_whitespace();
                    let method = words.next().unwrap();
                    let path = words
                        .next()
                        .unwrap()
                        .split("/containers/")
                        .nth(1)
                        .unwrap()
                        .to_owned();
                    paths.push(format!("{method} {path}"));
                    let mut len = 0;
                    loop {
                        let mut header = String::new();
                        reader.read_line(&mut header).await.unwrap();
                        if header.trim().is_empty() {
                            break;
                        }
                        if let Some(size) = header.to_lowercase().strip_prefix("content-length:") {
                            len = size.trim().parse().unwrap();
                        }
                    }
                    reader.read_exact(&mut vec![0; len]).await.unwrap();
                    if path == "old/stop" && stop_case == "slow" {
                        tokio::time::sleep(std::time::Duration::from_millis(1150)).await;
                    }
                    let (status, body) = if path == "old/stop" && stop_case == "ambiguous" {
                        ("500 Failed", r#"{"message":"lost acknowledgement"}"#)
                    } else if path == "old/json" {
                        (
                            "200 OK",
                            r#"{"Id":"old","Name":"/web","State":{"Status":"exited","Running":false}}"#,
                        )
                    } else if path.starts_with("create") {
                        ("201 Created", r#"{"Id":"new","Warnings":[]}"#)
                    } else if path == "new/start" {
                        ("500 Failed", r#"{"message":"secret"}"#)
                    } else {
                        ("204 No Content", "")
                    };
                    socket.write_all(format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                    if path == "old/start" || path == "old" {
                        return paths;
                    }
                }
            });
            let result = recreate(
                &client,
                "old",
                "web",
                "web",
                running,
                ContainerCreateBody {
                    stop_timeout: Some(2),
                    ..Default::default()
                },
            )
            .await;
            assert_eq!(result.is_err(), running);
            if stop_case == "ambiguous" {
                assert!(
                    result
                        .as_ref()
                        .unwrap_err()
                        .to_string()
                        .contains("restarted")
                );
            }
            assert!(!format!("{result:?}").contains("secret"));
            let paths = tokio::time::timeout(std::time::Duration::from_secs(3), server)
                .await
                .unwrap()
                .unwrap();
            assert!(paths[0].starts_with("POST create"));
            if running {
                assert_eq!(paths[1], "POST old/stop");
                assert!(paths.iter().any(|p| p.starts_with("DELETE new")));
                if stop_case == "ambiguous" {
                    assert!(paths.iter().any(|p| p == "GET old/json"));
                    assert_eq!(paths.last().unwrap(), "POST old/start");
                    continue;
                }
                assert!(
                    paths.ends_with(&["POST old/rename?name=web".into(), "POST old/start".into()])
                );
                assert!(!paths.iter().any(|p| p.starts_with("DELETE old")));
            } else {
                assert!(
                    !paths
                        .iter()
                        .any(|p| p.contains("/start") || p.contains("/stop"))
                );
                assert_eq!(paths.last().unwrap(), "DELETE old");
            }
        }
    }
}
