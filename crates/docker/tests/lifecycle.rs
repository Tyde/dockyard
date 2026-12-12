#![cfg(feature = "integration")]
//! Exercise lifecycle API requests against a local Engine API stand-in.
use dockyard_core::{
    Backend, BackendError, BackendEvent, Command, CommandEnvelope, CommandId, ConnState, EventSink,
    ResourceId, ResourceKind,
};
use dockyard_docker::DockerBackend;
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::timeout,
};

#[tokio::test]
async fn start_stop_restart_and_errors_use_engine_lifecycle_endpoints() {
    timeout(Duration::from_secs(8), lifecycle())
        .await
        .expect("Docker lifecycle replay stalled");
}

async fn lifecycle() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = DockerBackend::at(format!("tcp://{}", listener.local_addr().unwrap()));
    let backend_id = backend.id();
    let (observed_tx, mut observed_rx) = mpsc::channel::<String>(8);
    let server = tokio::spawn(async move {
        let mut requests = tokio::task::JoinSet::new();
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let observed = observed_tx.clone();
            requests.spawn(async move { respond(socket, &observed).await });
        }
    });

    let (sink, mut notifications) = EventSink::channel(64);
    let (commands, rx) = mpsc::channel(8);
    let task = tokio::spawn(async move { backend.run(sink, rx).await });
    let container = loop {
        match notifications.recv().await.unwrap() {
            BackendEvent::Connection(_, ConnState::Disconnected { reason }) => panic!("{reason}"),
            BackendEvent::Connection(_, ConnState::Connected { version, .. }) => {
                assert_eq!(version, "27.3.1");
                break ResourceId::new(&backend_id, ResourceKind::Container, "aaa");
            }
            _ => {}
        }
    };

    for (id, command, expected_path) in [
        (
            1,
            Command::Start(container.clone()),
            "/containers/aaa/start",
        ),
        (2, Command::Stop(container.clone()), "/containers/aaa/stop"),
        (
            3,
            Command::Restart(container.clone()),
            "/containers/aaa/restart",
        ),
    ] {
        commands
            .send(CommandEnvelope {
                id: CommandId(id),
                cmd: command,
            })
            .await
            .unwrap();
        let result = loop {
            match notifications.recv().await.unwrap() {
                BackendEvent::CommandDone(done_id, result) if done_id == CommandId(id) => {
                    break result;
                }
                _ => {}
            }
        };
        if id < 3 {
            result.unwrap();
        } else {
            assert!(
                matches!(result, Err(BackendError::Failed(message)) if message.contains("restart denied"))
            );
        }
        assert_eq!(
            observed_rx.recv().await.unwrap(),
            format!("POST {expected_path}")
        );
    }

    let wrong = ResourceId::new(&backend_id, ResourceKind::Container, "wrong-id");
    commands
        .send(CommandEnvelope {
            id: CommandId(4),
            cmd: Command::Start(wrong.clone()),
        })
        .await
        .unwrap();
    loop {
        if let BackendEvent::CommandDone(id, result) = notifications.recv().await.unwrap() {
            assert_eq!(id, CommandId(4));
            assert_eq!(result, Err(BackendError::NotFound(wrong)));
            break;
        }
    }
    assert!(
        observed_rx.try_recv().is_err(),
        "wrong ID reached the Engine API"
    );

    drop(commands);
    task.await.unwrap();
    server.abort();
}

async fn respond(mut socket: TcpStream, observed: &mpsc::Sender<String>) {
    let mut reader = BufReader::new(&mut socket);
    let mut request = String::new();
    reader.read_line(&mut request).await.unwrap();
    let mut headers = String::new();
    while reader.read_line(&mut headers).await.unwrap() > 0 && headers != "\r\n" {
        headers.clear();
    }
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap();
    let path = parts.next().unwrap().split('?').next().unwrap();
    let path = path.strip_prefix("/v1.47").unwrap_or(path);

    let (status, body) = if path.ends_with("/version") {
        ("200 OK", r#"{"Version":"27.3.1","ApiVersion":"1.47"}"#)
    } else if path.ends_with("/info") {
        ("200 OK", r#"{"SystemTime":"2026-01-01T00:00:00Z"}"#)
    } else if path.ends_with("/containers/json") {
        ("200 OK", r#"[{"Id":"aaa"}]"#)
    } else if path.ends_with("/aaa/json") {
        (
            "200 OK",
            r#"{"Id":"aaa","Name":"/test","Config":{"Image":"busybox","Labels":{}},"State":{"Status":"exited","Running":false},"HostConfig":{},"NetworkSettings":{"Ports":{},"Networks":{}}}"#,
        )
    } else if path.ends_with("/images/json") || path.ends_with("/networks") {
        ("200 OK", "[]")
    } else if path.ends_with("/volumes") {
        ("200 OK", "{}")
    } else if path.ends_with("/events") {
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n")
            .await
            .unwrap();
        let mut end = String::new();
        BufReader::new(socket).read_line(&mut end).await.unwrap();
        return;
    } else if path.ends_with("/containers/aaa/start") || path.ends_with("/containers/aaa/stop") {
        observed.send(format!("{method} {path}")).await.unwrap();
        ("204 No Content", "")
    } else if path.ends_with("/containers/aaa/restart") {
        observed.send(format!("{method} {path}")).await.unwrap();
        (
            "500 Internal Server Error",
            r#"{"message":"restart denied"}"#,
        )
    } else {
        panic!("unexpected Engine API request: {request}");
    };

    let response = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await.unwrap();
}
