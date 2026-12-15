#![cfg(feature = "integration")]
//! Exercise Bollard's real HTTP codecs with a controlled Engine event sequence.
use dockyard_core::{
    Backend, BackendEvent, Command, CommandEnvelope, CommandId, ConnState, EventSink,
    LifecycleKind, LogOpts, ResourceKind,
};
use dockyard_docker::DockerBackend;
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::mpsc,
    time::timeout,
};

#[tokio::test]
async fn engine_streams_and_removal() {
    timeout(Duration::from_secs(8), replay(false))
        .await
        .expect("Docker API replay stalled");
}

#[tokio::test]
async fn reconnects_after_event_stream_disconnect() {
    timeout(Duration::from_secs(5), replay(true))
        .await
        .expect("Docker API reconnect replay stalled");
}

#[tokio::test]
async fn lifecycle_events_arrive_with_timestamps_including_lookback() {
    timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backend = DockerBackend::at(format!("tcp://{}", listener.local_addr().unwrap()));
        let server = tokio::spawn(async move {
            let mut keep = Vec::new();
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                if let Some(mut stream) = respond(socket, false).await {
                    // One lookback event (older than info.system_time 2026-01-01T00:00:00Z = 1767225600)
                    // and one live event.
                    stream
                        .write_all(
                            concat!(
                                "{\"Type\":\"container\",\"Action\":\"oom\",\"Actor\":{\"ID\":\"aaa\",\"Attributes\":{}},\"time\":1767225300,\"timeNano\":1767225300500000000}\n",
                                "{\"Type\":\"container\",\"Action\":\"die\",\"Actor\":{\"ID\":\"aaa\",\"Attributes\":{\"exitCode\":\"137\",\"signal\":\"9\"}},\"time\":1767225605,\"timeNano\":1767225605000000000}\n"
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                    keep.push(stream);
                }
            }
        });
        let (sink, mut events) = EventSink::channel(64);
        let (_tx, rx) = mpsc::channel(4);
        let task = tokio::spawn(async move { backend.run(sink, rx).await });
        let mut seen = Vec::new();
        while seen.len() < 2 {
            if let BackendEvent::Lifecycle(id, ev) = events.recv().await.unwrap() {
                assert_eq!(id.key, "aaa");
                seen.push(ev);
            }
        }
        assert_eq!(seen[0].kind, LifecycleKind::Oom);
        assert_eq!(
            seen[0].at,
            jiff::Timestamp::from_nanosecond(1_767_225_300_500_000_000).unwrap()
        );
        assert_eq!(seen[1].kind, LifecycleKind::Die);
        assert_eq!(seen[1].exit_code, Some(137));
        assert_eq!(seen[1].detail.as_deref(), Some("signal 9"));
        assert_eq!(
            seen[1].at,
            jiff::Timestamp::from_nanosecond(1_767_225_605_000_000_000).unwrap()
        );
        drop(_tx);
        task.await.unwrap();
        server.abort();
    })
    .await
    .expect("lifecycle replay stalled");
}

async fn replay(reconnect: bool) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = DockerBackend::at(format!("tcp://{}", listener.local_addr().unwrap()));
    let (release, mut wait) = mpsc::channel::<()>(1);
    let server = tokio::spawn(async move {
        let mut removed = false;
        let mut event_stream = None;
        loop {
            tokio::select! {
                Some(()) = wait.recv(), if event_stream.is_some() => {
                    if reconnect {
                        drop(event_stream.take());
                        continue;
                    }
                    removed = true;
                    let stream:&mut tokio::net::TcpStream=event_stream.as_mut().unwrap();
                    stream.write_all(b"{\"Type\":\"container\",\"Action\":\"destroy\",\"Actor\":{\"ID\":\"aaa\"}}\n").await.unwrap();
                }
                next = listener.accept() => {
                    let (socket, _) = next.unwrap();
                    if let Some(stream) = respond(socket, removed).await {
                        event_stream = Some(stream);
                    }
                }
            }
        }
    });
    let (sink, mut events) = EventSink::channel(64);
    let (tx, rx) = mpsc::channel(4);
    let task = tokio::spawn(async move { backend.run(sink, rx).await });
    for pass in 0..=u64::from(reconnect) {
        let mut container = None;
        let mut roots = Vec::new();
        let (mut stats, mut log, mut done) = (false, false, false);
        while !(stats && log && done) {
            match events.recv().await.unwrap() {
                BackendEvent::Connection(_, ConnState::Disconnected { reason }) => {
                    panic!("{reason}")
                }
                BackendEvent::Upsert(s) => {
                    if s.parent.is_none() {
                        roots.push(s.id.clone());
                    }
                    if s.id.kind == ResourceKind::Container {
                        container = Some(s.id);
                    }
                }
                BackendEvent::Connection(_, ConnState::Connected { version, .. }) => {
                    assert_eq!(version, "27.3.1");
                    assert!(!roots.is_empty());
                    tx.send(CommandEnvelope {
                        id: CommandId(pass),
                        cmd: Command::FollowLogs(
                            container.clone().unwrap(),
                            LogOpts {
                                tail: Some(5),
                                since: None,
                                previous: false,
                                timestamps: true,
                            },
                        ),
                    })
                    .await
                    .unwrap();
                }
                BackendEvent::Stats(_, s) => stats = s.mem_bytes == 647168,
                BackendEvent::Log(_, line) => log = line.text == "ready",
                BackendEvent::CommandDone(id, result) => {
                    assert_eq!(id, CommandId(pass));
                    result.unwrap();
                    done = true;
                }
                _ => {}
            }
        }
        if pass == 1 {
            break;
        }
        release.send(()).await.unwrap();
        let container = container.unwrap();
        loop {
            match events.recv().await.unwrap() {
                BackendEvent::Connection(_, ConnState::Disconnected { .. }) if reconnect => {
                    tx.send(CommandEnvelope {
                        id: CommandId(3),
                        cmd: Command::UnfollowLogs(container.clone()),
                    })
                    .await
                    .unwrap();
                }
                BackendEvent::Removed(id) if !reconnect && id == container => break,
                BackendEvent::Removed(id) => roots.retain(|root| root != &id),
                BackendEvent::CommandDone(CommandId(3), result) => {
                    assert_eq!(result, Err(dockyard_core::BackendError::Disconnected));
                    assert!(roots.is_empty(), "old inventory roots were not removed");
                    break;
                }
                BackendEvent::Connection(_, state) => panic!("unexpected state {state:?}"),
                _ => {}
            }
        }
    }
    drop(tx);
    task.await.unwrap();
    server.abort();
}

async fn respond(
    mut socket: tokio::net::TcpStream,
    removed: bool,
) -> Option<tokio::net::TcpStream> {
    let mut reader = BufReader::new(&mut socket);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let path = line
        .split_whitespace()
        .nth(1)
        .unwrap()
        .split('?')
        .next()
        .unwrap();
    assert!(line.starts_with("GET "));
    let mut header = String::new();
    while reader.read_line(&mut header).await.unwrap() > 0 && header != "\r\n" {
        header.clear();
    }
    socket
        .write_all(
            b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n",
        )
        .await
        .unwrap();
    let body = if path.ends_with("/version") {
        r#"{"Version":"27.3.1","ApiVersion":"1.47"}"#.into()
    } else if path.ends_with("/info") {
        r#"{"SystemTime":"2026-01-01T00:00:00Z"}"#.into()
    } else if path.ends_with("/volumes") {
        "{}".into()
    } else if path.ends_with("/images/json") || path.ends_with("/networks") {
        "[]".into()
    } else if path.ends_with("/containers/json") {
        if removed { "[]" } else { r#"[{"Id":"aaa"}]"# }.into()
    } else if path.ends_with("/aaa/json") {
        serde_json::from_str::<serde_json::Value>(include_str!(
            "../fixtures/mapping/containers.json"
        ))
        .unwrap()[0]
            .to_string()
    } else if path.ends_with("/events") {
        assert!(line.contains("since="));
        return Some(socket);
    } else if path.ends_with("/aaa/stats") {
        serde_json::from_str::<serde_json::Value>(include_str!("../fixtures/stats.json"))
            .unwrap()
            .to_string()
            + "\n"
    } else if path.ends_with("/aaa/logs") {
        assert!(line.contains("follow=true"));
        let msg = "2026-01-01T00:00:00Z ready\n";
        socket
            .write_all(&[1, 0, 0, 0, 0, 0, 0, msg.len() as u8])
            .await
            .unwrap();
        msg.into()
    } else {
        panic!("unexpected request: {line}")
    };
    socket.write_all(body.as_bytes()).await.unwrap();
    None
}
