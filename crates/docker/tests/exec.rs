#![cfg(feature = "integration")]
//! Exercise attached Docker exec sessions against a local Engine API stand-in.
use dockyard_core::{
    Backend, BackendError, BackendEvent, Command, CommandEnvelope, CommandId, ConnState, EventSink,
    ExecOpts, ExecSessionId, ResourceId, ResourceKind,
};
use dockyard_docker::DockerBackend;
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::timeout,
};

#[tokio::test]
async fn interactive_exec_streams_bytes_input_resize_close_and_errors() {
    timeout(Duration::from_secs(8), exercise_exec())
        .await
        .expect("Docker exec replay stalled");
}

async fn exercise_exec() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = DockerBackend::at(format!("tcp://{}", listener.local_addr().unwrap()));
    let backend_id = backend.id();
    let (observed_tx, mut observed_rx) = mpsc::channel::<String>(8);
    let server = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let observed = observed_tx.clone();
            tokio::spawn(async move { respond(socket, observed).await });
        }
    });

    let (sink, mut events) = EventSink::channel(64);
    let (commands, rx) = mpsc::channel(8);
    let backend_task = tokio::spawn(async move { backend.run(sink, rx).await });
    let container = loop {
        match events.recv().await.unwrap() {
            BackendEvent::Connection(_, ConnState::Disconnected { reason }) => panic!("{reason}"),
            BackendEvent::Connection(_, ConnState::Connected { version, .. }) => {
                assert_eq!(version, "27.3.1");
                break ResourceId::new(&backend_id, ResourceKind::Container, "aaa");
            }
            _ => {}
        }
    };

    let session = ExecSessionId(101);
    send(
        &commands,
        1,
        Command::Exec(
            container.clone(),
            ExecOpts {
                session,
                cmd: vec!["/bin/sh".into()],
                tty: true,
                user: None,
            },
        ),
    )
    .await;
    let mut acknowledged = false;
    let mut prompt = false;
    while !(acknowledged && prompt) {
        match events.recv().await.unwrap() {
            BackendEvent::ExecOutput(id, bytes) if id == session => {
                assert_eq!(bytes, b"prompt> "); // no newline; preserve terminal bytes verbatim
                prompt = true;
            }
            BackendEvent::CommandDone(CommandId(1), result) => {
                result.unwrap(); // ack only after Docker attached
                acknowledged = true;
            }
            _ => {}
        }
    }
    assert_eq!(
        observed_rx.recv().await.unwrap(),
        "POST /containers/aaa/exec"
    );
    assert_eq!(
        observed_rx.recv().await.unwrap(),
        "POST /exec/exec-id/start"
    );

    send(&commands, 2, Command::ExecInput(session, b"typed".to_vec())).await;
    let mut input_output = false;
    let mut input_done = false;
    while !(input_output && input_done) {
        match events.recv().await.unwrap() {
            BackendEvent::ExecOutput(id, bytes) if id == session => {
                assert_eq!(bytes, b"typed");
                input_output = true;
            }
            BackendEvent::CommandDone(CommandId(2), result) => {
                result.unwrap();
                input_done = true;
            }
            _ => {}
        }
    }
    assert_eq!(observed_rx.recv().await.unwrap(), "INPUT typed");

    send(&commands, 3, Command::ExecResize(session, 80, 24)).await;
    done(&mut events, 3).await.unwrap();
    assert_eq!(
        observed_rx.recv().await.unwrap(),
        "POST /exec/exec-id/resize?h=24&w=80"
    );

    send(&commands, 4, Command::ExecClose(session)).await;
    let mut closed = false;
    let mut close_done = false;
    while !(closed && close_done) {
        match events.recv().await.unwrap() {
            BackendEvent::ExecClosed(id, result) if id == session => {
                result.unwrap();
                closed = true;
            }
            BackendEvent::CommandDone(CommandId(4), result) => {
                result.unwrap();
                close_done = true;
            }
            _ => {}
        }
    }

    let missing = ResourceId::new(&backend_id, ResourceKind::Container, "missing");
    send(
        &commands,
        5,
        Command::Exec(
            missing.clone(),
            ExecOpts {
                session: ExecSessionId(102),
                cmd: vec!["sh".into()],
                tty: true,
                user: None,
            },
        ),
    )
    .await;
    assert_eq!(
        done(&mut events, 5).await,
        Err(BackendError::NotFound(missing))
    );
    assert!(
        observed_rx.try_recv().is_err(),
        "invalid container reached Docker"
    );

    send(
        &commands,
        6,
        Command::Exec(
            container,
            ExecOpts {
                session: ExecSessionId(103),
                cmd: vec!["fail".into()],
                tty: true,
                user: None,
            },
        ),
    )
    .await;
    assert!(
        matches!(done(&mut events, 6).await, Err(BackendError::Failed(message)) if message.contains("exec denied"))
    );
    assert_eq!(
        observed_rx.recv().await.unwrap(),
        "POST /containers/aaa/exec"
    );

    drop(commands);
    backend_task.await.unwrap();
    server.abort();
}

async fn send(commands: &mpsc::Sender<CommandEnvelope>, id: u64, cmd: Command) {
    commands
        .send(CommandEnvelope {
            id: CommandId(id),
            cmd,
        })
        .await
        .unwrap();
}

async fn done(events: &mut mpsc::Receiver<BackendEvent>, id: u64) -> Result<(), BackendError> {
    loop {
        if let BackendEvent::CommandDone(done_id, result) = events.recv().await.unwrap()
            && done_id == CommandId(id)
        {
            return result;
        }
    }
}

async fn respond(mut socket: TcpStream, observed: mpsc::Sender<String>) {
    let mut reader = BufReader::new(&mut socket);
    let mut request = String::new();
    reader.read_line(&mut request).await.unwrap();
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await.unwrap() == 0 {
            return;
        }
        if line == "\r\n" {
            break;
        }
        headers.push(line);
    }
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap();
    let raw_path = parts.next().unwrap();
    let path = raw_path.strip_prefix("/v1.47").unwrap_or(raw_path);
    let endpoint = path.split('?').next().unwrap();
    let length = headers
        .iter()
        .find_map(|h| {
            let (key, value) = h.split_once(':')?;
            key.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await.unwrap();
    drop(reader);

    if endpoint.ends_with("/events") {
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n")
            .await
            .unwrap();
        let mut end = [0; 1];
        let _ = socket.read(&mut end).await;
        return;
    }
    if endpoint.ends_with("/containers/aaa/stats") {
        write_response(&mut socket, "200 OK", "{}").await;
        return;
    }
    if endpoint.ends_with("/exec/exec-id/start") {
        observed.send(format!("{method} {path}")).await.unwrap();
        socket.write_all(b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\nContent-Type: application/vnd.docker.raw-stream\r\n\r\n").await.unwrap();
        socket.write_all(b"prompt> ").await.unwrap();
        let mut typed = [0; 5];
        socket.read_exact(&mut typed).await.unwrap();
        observed
            .send(format!("INPUT {}", String::from_utf8_lossy(&typed)))
            .await
            .unwrap();
        socket.write_all(&typed).await.unwrap();
        let mut eof = [0; 1];
        let _ = socket.read(&mut eof).await;
        return;
    }
    if endpoint.ends_with("/exec/exec-id/resize") {
        observed.send(format!("{method} {path}")).await.unwrap();
        write_response(&mut socket, "200 OK", "{}").await;
        return;
    }

    if method == "POST" {
        observed.send(format!("{method} {path}")).await.unwrap();
    }
    let (status, response) = if endpoint.ends_with("/version") {
        ("200 OK", r#"{"Version":"27.3.1","ApiVersion":"1.47"}"#)
    } else if endpoint.ends_with("/info") {
        ("200 OK", r#"{"SystemTime":"2026-01-01T00:00:00Z"}"#)
    } else if endpoint.ends_with("/containers/json") {
        ("200 OK", r#"[{"Id":"aaa"}]"#)
    } else if endpoint.ends_with("/aaa/json") {
        (
            "200 OK",
            r#"{"Id":"aaa","Name":"/test","Config":{"Image":"busybox","Labels":{}},"State":{"Status":"running","Running":true},"HostConfig":{},"NetworkSettings":{"Ports":{},"Networks":{}}}"#,
        )
    } else if endpoint.ends_with("/images/json") || endpoint.ends_with("/networks") {
        ("200 OK", "[]")
    } else if endpoint.ends_with("/volumes") {
        ("200 OK", "{}")
    } else if endpoint.ends_with("/containers/aaa/exec") {
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["Tty"], true);
        assert_eq!(json["AttachStdin"], true);
        if json["Cmd"][0] == "fail" {
            ("500 Internal Server Error", r#"{"message":"exec denied"}"#)
        } else {
            ("201 Created", r#"{"Id":"exec-id"}"#)
        }
    } else {
        panic!("unexpected Engine API request: {request}");
    };
    write_response(&mut socket, status, response).await;
}

async fn write_response(socket: &mut TcpStream, status: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await.unwrap();
}
