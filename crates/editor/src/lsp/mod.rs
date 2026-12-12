//! Optional YAML language server. The UI owns the request handle and drives the
//! worker on its asynchronous executor. No tool discovery or I/O on the UI thread.
mod completion;
mod positions;
#[cfg(test)]
mod tests;
mod wire;

use crate::Diagnostic;
use serde_json::{Value, json};
use std::{io, ops::Range, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncWrite, BufReader},
    process::Command,
    sync::{mpsc, watch},
};
use url::Url;

#[derive(Clone, Debug)]
pub struct Completion {
    pub label: String,
    pub range: Range<usize>,
    pub replacement: String,
}

#[derive(Clone, Debug)]
pub enum Event {
    Ready,
    Unavailable,
    Stopped,
    Diagnostics {
        version: u64,
        diagnostics: Vec<Diagnostic>,
    },
    Completions {
        id: u64,
        items: Vec<Completion>,
    },
}

#[derive(Clone)]
struct Request {
    version: u64,
    source: String,
    completion: Option<(u64, usize)>,
}

/// A slow server only needs the latest full document and pending request.
pub struct Client(watch::Sender<Request>);

impl Client {
    pub fn start(
        source: String,
    ) -> (
        Self,
        mpsc::Receiver<Event>,
        impl Future<Output = Event> + Send + 'static,
    ) {
        let (tx, requests) = watch::channel(Request {
            version: 1,
            source,
            completion: None,
        });
        let (events, rx) = mpsc::channel(16);
        let worker = async move {
            let program = std::env::var_os("DOCKYARD_YAML_LANGUAGE_SERVER")
                .unwrap_or_else(|| "yaml-language-server".into());
            let mut command = if std::path::Path::new(&program)
                .extension()
                .is_some_and(|ext| ext == "js")
            {
                let mut cmd = Command::new("node");
                cmd.arg(program);
                cmd
            } else {
                Command::new(program)
            };
            let Ok(mut child) = command
                .arg("--stdio")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
            else {
                return Event::Unavailable;
            };
            let input = BufReader::new(child.stdout.take().expect("piped stdout"));
            let output = child.stdin.take().expect("piped stdin");
            tokio::select! {
                _ = session(input,output,requests,events.clone()) => {},
                _ = events.closed() => {},
            }
            let _ = child.kill().await;
            Event::Stopped
        };
        (Self(tx), rx, worker)
    }

    pub fn change(&self, version: u64, source: String) {
        self.0.send_replace(Request {
            version,
            source,
            completion: None,
        });
    }

    pub fn complete(&self, id: u64, byte: usize) {
        self.0.send_modify(|req| req.completion = Some((id, byte)));
    }
}

fn settings() -> Value {
    // Explicit associations avoid loading the entire SchemaStore catalogue.
    json!({"yaml":{
        "validate":true, "completion":true, "schemaStore":{"enable":false},
        "schemas":{
            "https://raw.githubusercontent.com/compose-spec/compose-spec/master/schema/compose-spec.json":
                ["docker-compose.yml","docker-compose.yaml","compose.yml","compose.yaml"],
            "kubernetes":["**/k8s/*.yml","**/k8s/*.yaml"]
        }
    }})
}

async fn notify(
    out: &mut (impl AsyncWrite + Unpin),
    method: &str,
    params: Value,
) -> io::Result<()> {
    wire::write(
        out,
        &json!({"jsonrpc":"2.0","method":method,"params":params}),
    )
    .await
}

async fn reply(out: &mut (impl AsyncWrite + Unpin), message: &Value) -> io::Result<()> {
    let id = &message["id"];
    let result = match message["method"].as_str() {
        Some("workspace/configuration") => {
            let config = settings();
            let items = message["params"]["items"].as_array().into_iter().flatten();
            Value::Array(items.map(|item| match item["section"].as_str() {
                Some(section) => section.split('.').fold(&config,|v,key| &v[key]).clone(),
                None => config.clone(),
            }).collect())
        }
        Some("client/registerCapability" | "window/workDoneProgress/create") => Value::Null,
        _ => return wire::write(out,&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported client method"}})).await,
    };
    wire::write(out, &json!({"jsonrpc":"2.0","id":id,"result":result})).await
}

async fn session(
    mut input: impl AsyncBufRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
    mut requests: watch::Receiver<Request>,
    events: mpsc::Sender<Event>,
) -> io::Result<()> {
    let path = std::env::temp_dir().join(format!(
        "dockyard-{}/docker-compose.yml",
        std::process::id()
    ));
    let uri = Url::from_file_path(path)
        .map_err(|_| io::Error::other("invalid document path"))?
        .to_string();
    let l10n = std::env::var_os("DOCKYARD_YAML_LANGUAGE_SERVER")
        .map(std::path::PathBuf::from)
        .and_then(|path| path.parent().map(|dir| dir.join("l10n")))
        .filter(|dir| dir.join("bundle.l10n.json").is_file());
    wire::write(&mut output, &json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
        "processId":std::process::id(), "rootUri":null,"initializationOptions":{"l10nPath":l10n},
        "capabilities":{"textDocument":{"completion":{"completionItem":{"snippetSupport":false}},
            "publishDiagnostics":{"versionSupport":true}}}
    }})).await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let msg = wire::read(&mut input).await?;
            if msg.get("method").is_some() && msg.get("id").is_some() {
                reply(&mut output, &msg).await?;
            } else if msg["id"] == 0 {
                return if msg["result"].is_object() {
                    Ok(())
                } else {
                    Err(io::Error::other("initialize failed"))
                };
            }
        }
    })
    .await??;
    notify(&mut output, "initialized", json!({})).await?;
    notify(
        &mut output,
        "workspace/didChangeConfiguration",
        json!({"settings":settings()}),
    )
    .await?;
    let mut doc = requests.borrow_and_update().clone();
    notify(
        &mut output,
        "textDocument/didOpen",
        json!({"textDocument":{
            "uri":uri,"languageId":"yaml","version":doc.version,"text":doc.source
        }}),
    )
    .await?;
    if events.send(Event::Ready).await.is_err() {
        return Ok(());
    }
    // Keep an incomplete frame alive when an edit arrives between header and body.
    loop {
        let message = {
            let read = wire::read(&mut input);
            tokio::pin!(read);
            loop {
                tokio::select! {
                    frame=&mut read => break frame?,
                    changed=requests.changed() => {
                        if changed.is_err() {
                            notify(&mut output,"textDocument/didClose",json!({"textDocument":{"uri":uri}})).await?;
                            return Ok(());
                        }
                        let next=requests.borrow_and_update().clone();
                        if next.version != doc.version {
                            notify(&mut output,"textDocument/didChange",json!({
                                "textDocument":{"uri":uri,"version":next.version},
                                "contentChanges":[{"text":next.source}]
                            })).await?;
                        }
                        if let Some((id,cursor))=next.completion
                            && let Some(position)=positions::position(&next.source,cursor) {
                            wire::write(&mut output,&json!({"jsonrpc":"2.0","id":id,"method":"textDocument/completion",
                                "params":{"textDocument":{"uri":uri},"position":position}})).await?;
                        }
                        doc=next;
                    }
                }
            }
        };
        let event = if message["method"] == "textDocument/publishDiagnostics" {
            let params = &message["params"];
            if params["uri"] != uri || params["version"].as_u64().is_some_and(|v| v != doc.version)
            {
                continue;
            }
            let diagnostics = params["diagnostics"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|d| {
                    Some(Diagnostic {
                        range: positions::range(&doc.source, &d["range"])?,
                        message: format!("YAML · {}", d["message"].as_str()?),
                        fix: None,
                    })
                })
                .collect();
            Event::Diagnostics {
                version: doc.version,
                diagnostics,
            }
        } else if message.get("method").is_some() && message.get("id").is_some() {
            reply(&mut output, &message).await?;
            continue;
        } else if let Some((id, cursor)) = doc.completion
            && message["id"] == id
        {
            doc.completion = None;
            Event::Completions {
                id,
                items: completion::items(&doc.source, cursor, &message["result"]),
            }
        } else {
            continue;
        };
        if events.send(event).await.is_err() {
            return Ok(());
        }
    }
}
