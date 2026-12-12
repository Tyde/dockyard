#![cfg(feature = "integration")]

//! Read-only checks against a locally available Docker Engine. No container lifecycle
//! operations are issued; follow/unfollow only opens and closes a log stream.

use std::{collections::HashSet, time::Duration};

use bollard::query_parameters::ListContainersOptionsBuilder;
use dockyard_core::{
    Backend, BackendEvent, Command, CommandEnvelope, CommandId, ConnState, EventSink, LogOpts,
    ResourceKind,
};
use dockyard_docker::DockerBackend;
use tokio::{sync::mpsc, task::JoinHandle, time::timeout};

const LIMIT: Duration = Duration::from_secs(30);

#[tokio::test]
async fn local_engine_inventory_commands_and_shutdown() {
    timeout(LIMIT, async {
        let backend = DockerBackend::default();
        let backend_id = backend.id();
        let docker = backend.integration_client().await.unwrap();
        let live = docker
            .list_containers(Some(
                ListContainersOptionsBuilder::default().all(true).build(),
            ))
            .await
            .expect("list live containers");
        let live_ids: HashSet<String> = live.iter().filter_map(|c| c.id.clone()).collect();

        let (sink, mut events) = EventSink::channel(4096);
        let (commands_tx, commands_rx) = mpsc::channel(64);
        let task: JoinHandle<()> =
            tokio::spawn(async move { backend.run(sink, commands_rx).await });

        // The backend deliberately publishes Connected after its initial inventory. Thus
        // seeing this event gives us a complete initial snapshot to compare.
        let mut inventory = HashSet::new();
        loop {
            match timeout(LIMIT, events.recv())
                .await
                .expect("initial backend events")
                .expect("event channel")
            {
                BackendEvent::Upsert(snapshot) if snapshot.id.kind == ResourceKind::Container => {
                    assert!(
                        snapshot.detail["restart_count"].is_number(),
                        "restart_count should be a number for {}",
                        snapshot.name
                    );
                    assert!(
                        snapshot.detail["oom_killed"].is_boolean(),
                        "oom_killed should be a bool for {}",
                        snapshot.name
                    );
                    inventory.insert(snapshot.id.key);
                }
                BackendEvent::Connection(id, ConnState::Connected { server, version })
                    if id == backend_id =>
                {
                    assert!(!server.trim().is_empty(), "server name should be reported");
                    assert!(
                        !version.trim().is_empty(),
                        "server version should be reported"
                    );
                    break;
                }
                BackendEvent::Connection(_, ConnState::Disconnected { reason }) => {
                    panic!("Docker disconnected: {reason}")
                }
                _ => {}
            }
        }
        assert_eq!(
            inventory, live_ids,
            "backend container inventory should match Bollard list"
        );

        // Unsupported operations must report a structured failure without touching Docker.
        commands_tx
            .send(CommandEnvelope {
                id: CommandId(1),
                cmd: Command::ComposeDown(dockyard_core::ProjectRef {
                    name: "integration-read-only-probe".into(),
                    files: vec![],
                    workdir: ".".into(),
                }),
            })
            .await
            .expect("send unsupported command");
        let unsupported = wait_done(&mut events, CommandId(1)).await;
        assert!(matches!(
            unsupported,
            Err(dockyard_core::BackendError::Unsupported(_))
        ));

        // Following logs is safe and reversible. Exercise both operations when a container
        // exists; an empty host still covers inventory and unsupported-command behavior.
        if let Some(id) = inventory.iter().next() {
            let resource = dockyard_core::ResourceId::new(&backend_id, ResourceKind::Container, id);
            commands_tx
                .send(CommandEnvelope {
                    id: CommandId(2),
                    cmd: Command::FollowLogs(
                        resource.clone(),
                        LogOpts {
                            tail: Some(1),
                            since: None,
                            previous: false,
                            timestamps: false,
                        },
                    ),
                })
                .await
                .expect("send follow logs");
            assert!(wait_done(&mut events, CommandId(2)).await.is_ok());
            commands_tx
                .send(CommandEnvelope {
                    id: CommandId(3),
                    cmd: Command::UnfollowLogs(resource),
                })
                .await
                .expect("send unfollow logs");
            assert!(wait_done(&mut events, CommandId(3)).await.is_ok());
        }

        drop(commands_tx);
        timeout(LIMIT, task)
            .await
            .expect("backend shutdown timeout")
            .expect("backend task panicked");
    })
    .await
    .expect("integration timeout");
}

async fn wait_done(
    events: &mut mpsc::Receiver<BackendEvent>,
    id: CommandId,
) -> Result<(), dockyard_core::BackendError> {
    loop {
        match timeout(LIMIT, events.recv())
            .await
            .expect("command response timeout")
            .expect("event channel")
        {
            BackendEvent::CommandDone(done_id, result) if done_id == id => return result,
            _ => {}
        }
    }
}
