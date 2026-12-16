#![cfg(feature = "integration")]

//! Opt-in, read-only checks for container file listings and reads across running and stopped
//! containers on a live Docker Engine.

use std::{collections::HashSet, time::Duration};

use dockyard_core::{
    Backend, BackendEvent, Command, CommandEnvelope, CommandId, ConnState, ContainerEntryKind,
    ContainerFilesResponse, EventSink, ResourceId, ResourceKind,
};
use dockyard_docker::DockerBackend;
use tokio::{sync::mpsc, task::JoinHandle, time::timeout};

const LIMIT: Duration = Duration::from_secs(60);

#[tokio::test]
async fn container_files_list_and_read_running_and_stopped() {
    let explicit: HashSet<String> = std::env::var("DOCKYARD_TEST_FILE_CONTAINERS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    let enabled = std::env::var("DOCKYARD_TEST_CONTAINER_FILES")
        .ok()
        .is_some_and(|value| !value.trim().is_empty() && value.trim() != "0");
    if !enabled && explicit.is_empty() {
        return;
    }

    timeout(LIMIT, async move {
        let backend = DockerBackend::default();
        let backend_id = backend.id();
        let (sink, mut events) = EventSink::channel(4096);
        let (commands_tx, commands_rx) = mpsc::channel(64);
        let task: JoinHandle<()> =
            tokio::spawn(async move { backend.run(sink, commands_rx).await });

        let mut containers = Vec::new();
        loop {
            match timeout(LIMIT, events.recv())
                .await
                .expect("initial backend events")
                .expect("event channel")
            {
                BackendEvent::Upsert(snapshot) if snapshot.id.kind == ResourceKind::Container => {
                    let running = snapshot
                        .detail
                        .get("running")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    containers.push((snapshot.id, snapshot.name, running));
                }
                BackendEvent::Connection(id, ConnState::Connected { .. }) if id == backend_id => {
                    break;
                }
                BackendEvent::Connection(_, ConnState::Disconnected { reason }) => {
                    panic!("Docker disconnected: {reason}");
                }
                _ => {}
            }
        }

        let targets: Vec<(ResourceId, String, bool)> = if explicit.is_empty() {
            let mut selected = Vec::new();
            if let Some(running) = containers.iter().find(|(_, _, running)| *running) {
                selected.push(running.clone());
            }
            if let Some(stopped) = containers.iter().find(|(_, _, running)| !*running) {
                selected.push(stopped.clone());
            }
            selected
        } else {
            containers
                .into_iter()
                .filter(|(_, name, _)| explicit.contains(name))
                .collect()
        };

        assert!(
            !targets.is_empty(),
            "no matching containers found for container_files integration test"
        );

        let mut next_id = 1u64;
        for (id, name, running) in &targets {
            let cmd_id = CommandId(next_id);
            next_id += 1;
            let response = send_container_files(
                &commands_tx,
                &mut events,
                cmd_id,
                Command::ListContainerDir(id.clone(), "/".into()),
            )
            .await
            .unwrap_or_else(|error| panic!("ListContainerDir / failed for {name}: {error}"));
            let ContainerFilesResponse::Listing(root_listing) = response else {
                panic!("expected root listing for {name}");
            };
            assert!(
                !root_listing.entries.is_empty(),
                "root listing for {name} (running={running}) was empty"
            );

            let has_etc = root_listing
                .entries
                .iter()
                .any(|entry| entry.name == "etc" && entry.kind == ContainerEntryKind::Directory);
            let mut etc_entries = 0usize;
            if has_etc {
                let cmd_id = CommandId(next_id);
                next_id += 1;
                let response = send_container_files(
                    &commands_tx,
                    &mut events,
                    cmd_id,
                    Command::ListContainerDir(id.clone(), "/etc".into()),
                )
                .await
                .unwrap_or_else(|error| panic!("ListContainerDir /etc failed for {name}: {error}"));
                let ContainerFilesResponse::Listing(etc_listing) = response else {
                    panic!("expected /etc listing for {name}");
                };
                etc_entries = etc_listing.entries.len();
                let has_hostname = etc_listing.entries.iter().any(|entry| {
                    entry.name == "hostname" && entry.kind == ContainerEntryKind::File
                });
                if has_hostname {
                    let cmd_id = CommandId(next_id);
                    next_id += 1;
                    let response = send_container_files(
                        &commands_tx,
                        &mut events,
                        cmd_id,
                        Command::ReadContainerFile(id.clone(), "/etc/hostname".into()),
                    )
                    .await
                    .unwrap_or_else(|error| {
                        panic!("ReadContainerFile /etc/hostname failed for {name}: {error}")
                    });
                    let ContainerFilesResponse::File(file) = response else {
                        panic!("expected file response for /etc/hostname on {name}");
                    };
                    assert!(
                        !file.bytes.is_empty(),
                        "expected non-empty /etc/hostname for {name}"
                    );
                }
            }

            // Report counts and truncated flag only; never print file contents or paths from remote hosts.
            eprintln!(
                "container_files: checked container (running={running}) root_entries={} truncated={} etc_entries={etc_entries}",
                root_listing.entries.len(),
                root_listing.truncated,
            );
        }

        drop(commands_tx);
        timeout(LIMIT, task)
            .await
            .expect("backend shutdown timeout")
            .expect("backend task panicked");
    })
    .await
    .expect("container_files integration timeout");
}

async fn send_container_files(
    commands_tx: &mpsc::Sender<CommandEnvelope>,
    events: &mut mpsc::Receiver<BackendEvent>,
    id: CommandId,
    cmd: Command,
) -> Result<ContainerFilesResponse, dockyard_core::BackendError> {
    commands_tx
        .send(CommandEnvelope { id, cmd })
        .await
        .expect("send container files command");
    let mut payload = None;
    loop {
        match timeout(LIMIT, events.recv())
            .await
            .expect("container files response timeout")
            .expect("event channel")
        {
            BackendEvent::ContainerFiles(event_id, response) if event_id == id => {
                payload = Some(response);
            }
            BackendEvent::CommandDone(event_id, result) if event_id == id => {
                result?;
                return Ok(payload.expect("ContainerFiles precedes CommandDone"));
            }
            _ => {}
        }
    }
}
