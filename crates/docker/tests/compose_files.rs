#![cfg(feature = "integration")]

//! Opt-in, read-only checks for Compose files exposed by live projects.

use std::{collections::HashSet, time::Duration};

use dockyard_core::{
    Backend, BackendEvent, Command, CommandEnvelope, CommandId, ConnState, EventSink, ResourceId,
    ResourceKind,
};
use dockyard_docker::DockerBackend;
use tokio::{sync::mpsc, task::JoinHandle, time::timeout};

const LIMIT: Duration = Duration::from_secs(30);

#[tokio::test]
async fn configured_projects_expose_compose_files() {
    let projects: Vec<String> = std::env::var("DOCKYARD_TEST_COMPOSE_PROJECTS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    if projects.is_empty() {
        return;
    }

    timeout(LIMIT, async move {
        let backend = DockerBackend::default();
        let backend_id = backend.id();
        let (sink, mut events) = EventSink::channel(4096);
        let (commands_tx, commands_rx) = mpsc::channel(64);
        let task: JoinHandle<()> =
            tokio::spawn(async move { backend.run(sink, commands_rx).await });

        // Connected is published only after the backend's initial inventory.
        let mut inventory = HashSet::new();
        loop {
            match timeout(LIMIT, events.recv())
                .await
                .expect("initial backend events")
                .expect("event channel")
            {
                BackendEvent::Upsert(snapshot)
                    if snapshot.id.kind == ResourceKind::ComposeProject =>
                {
                    inventory.insert(snapshot.id.key);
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

        let mut total_files = 0;
        for (index, name) in projects.iter().enumerate() {
            assert!(
                inventory.contains(name),
                "configured Compose project is absent from connected inventory: {name}"
            );
            let id = CommandId(index as u64 + 1);
            let project = ResourceId::new(&backend_id, ResourceKind::ComposeProject, name);
            commands_tx
                .send(CommandEnvelope {
                    id,
                    cmd: Command::ReadCompose(project),
                })
                .await
                .expect("send read Compose command");

            let mut files = None;
            let mut done = None;
            while done.is_none() {
                match timeout(LIMIT, events.recv())
                    .await
                    .expect("Compose read response timeout")
                    .expect("event channel")
                {
                    BackendEvent::ComposeFiles(event_id, result) if event_id == id => {
                        files = Some(result);
                    }
                    BackendEvent::CommandDone(event_id, result) if event_id == id => {
                        done = Some(result);
                    }
                    _ => {}
                }
            }

            done.expect("successful completion event")
                .unwrap_or_else(|error| panic!("Compose read failed for {name}: {error}"));
            let files = files.expect("Compose files event");
            assert!(
                !files.is_empty(),
                "project {name} returned no Compose files"
            );
            for file in &files {
                let source = file
                    .source
                    .as_ref()
                    .unwrap_or_else(|_| panic!("project {name} has an unreadable Compose file"));
                assert!(
                    !source.trim().is_empty(),
                    "project {name} has an empty Compose file"
                );
                assert!(
                    source.contains("services:"),
                    "project {name} has a Compose file without services:"
                );
            }
            total_files += files.len();
        }

        // Report counts only. Never include a path, source, debug snapshot or YAML body.
        eprintln!(
            "Read {} Compose files across {} configured projects",
            total_files,
            projects.len()
        );

        drop(commands_tx);
        timeout(LIMIT, task)
            .await
            .expect("backend shutdown timeout")
            .expect("backend task panicked");
    })
    .await
    .expect("Compose integration timeout");
}
