use super::{Event, Request, session, wire};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::{AsyncBufRead, AsyncWrite, BufReader},
    sync::{mpsc, watch},
    time::timeout,
};

async fn read_frame(input: &mut (impl AsyncBufRead + Unpin)) -> Value {
    timeout(Duration::from_secs(2), wire::read(input))
        .await
        .expect("LSP peer response timed out")
        .expect("valid LSP frame")
}

async fn write_frame(output: &mut (impl AsyncWrite + Unpin), message: &Value) {
    timeout(Duration::from_secs(2), wire::write(output, message))
        .await
        .expect("LSP peer write timed out")
        .expect("write LSP frame");
}

#[tokio::test]
async fn in_memory_peer_handles_lifecycle_versions_and_unicode_completion() {
    let (client, server) = tokio::io::duplex(16 * 1024);
    let (client_read, client_write) = tokio::io::split(client);
    let (server_read, server_write) = tokio::io::split(server);
    let (requests_tx, requests_rx) = watch::channel(Request {
        version: 1,
        source: "services:\n  web:\n".into(),
        completion: None,
    });
    let (events_tx, mut events_rx) = mpsc::channel(8);
    let task = tokio::spawn(session(
        BufReader::new(server_read),
        server_write,
        requests_rx,
        events_tx,
    ));
    let mut peer_input = BufReader::new(client_read);
    let mut peer_output = client_write;

    let initialize = read_frame(&mut peer_input).await;
    assert_eq!(initialize["method"], "initialize");
    let initialize_id = initialize["id"].clone();
    assert_eq!(
        initialize["params"]["capabilities"]["textDocument"]["publishDiagnostics"]["versionSupport"],
        true
    );
    write_frame(
        &mut peer_output,
        &json!({"jsonrpc":"2.0","id":initialize_id,"result":{"capabilities":{
            "textDocumentSync":2,"completionProvider":{}
        }}}),
    )
    .await;

    let initialized = read_frame(&mut peer_input).await;
    assert_eq!(initialized["method"], "initialized");
    let configuration = read_frame(&mut peer_input).await;
    assert_eq!(configuration["method"], "workspace/didChangeConfiguration");
    assert!(configuration["params"]["settings"]["yaml"].is_object());
    assert_eq!(
        configuration["params"]["settings"]["yaml"]["validate"],
        true
    );
    let opened = read_frame(&mut peer_input).await;
    assert_eq!(opened["method"], "textDocument/didOpen");
    let uri = opened["params"]["textDocument"]["uri"].clone();
    assert_eq!(opened["params"]["textDocument"]["version"], 1);
    assert!(matches!(events_rx.recv().await, Some(Event::Ready)));

    // The absolute byte cursor follows a non-ASCII scalar; LSP columns are UTF-16.
    let source = "name: 🦀\nservices:\n  web".to_owned();
    let cursor = source.len();
    requests_tx.send_replace(Request {
        version: 2,
        source: source.clone(),
        completion: Some((77, cursor)),
    });
    let changed = read_frame(&mut peer_input).await;
    assert_eq!(changed["method"], "textDocument/didChange");
    assert_eq!(changed["params"]["textDocument"]["uri"], uri);
    assert_eq!(changed["params"]["textDocument"]["version"], 2);
    assert_eq!(changed["params"]["contentChanges"][0]["text"], source);

    let completion = read_frame(&mut peer_input).await;
    assert_eq!(completion["method"], "textDocument/completion");
    assert_eq!(completion["id"], 77);
    assert_eq!(completion["params"]["textDocument"]["uri"], uri);
    assert_eq!(
        completion["params"]["position"],
        json!({"line":2,"character":5})
    );

    write_frame(
        &mut peer_output,
        &json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{
            "uri":uri,"version":1,"diagnostics":[{"message":"stale","range":{
                "start":{"line":0,"character":0},"end":{"line":0,"character":4}
            }}]
        }}),
    )
    .await;
    assert!(
        timeout(Duration::from_millis(50), events_rx.recv())
            .await
            .is_err()
    );

    write_frame(
        &mut peer_output,
        &json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{
            "uri":uri,"version":2,"diagnostics":[{"message":"current","range":{
                "start":{"line":0,"character":0},"end":{"line":0,"character":4}
            }}]
        }}),
    )
    .await;
    match timeout(Duration::from_secs(2), events_rx.recv())
        .await
        .expect("diagnostic event timed out")
        .expect("event channel remains open")
    {
        Event::Diagnostics {
            version,
            diagnostics,
        } => {
            assert_eq!(version, 2);
            assert_eq!(diagnostics.len(), 1);
            assert_eq!(diagnostics[0].range, 0..4);
            assert!(diagnostics[0].message.contains("current"));
        }
        other => panic!("expected current diagnostics, got {other:?}"),
    }

    write_frame(
        &mut peer_output,
        &json!({"jsonrpc":"2.0","id":77,"result":[{"label":"webapp","insertText":"webapp"}]}),
    )
    .await;
    match timeout(Duration::from_secs(2), events_rx.recv())
        .await
        .expect("completion event timed out")
        .expect("event channel remains open")
    {
        Event::Completions { id, items } => {
            assert_eq!(id, 77);
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].label, "webapp");
            assert_eq!(items[0].range, cursor - 3..cursor);
            assert_eq!(items[0].replacement, "webapp");
        }
        other => panic!("expected completion results, got {other:?}"),
    }

    task.abort();
}
