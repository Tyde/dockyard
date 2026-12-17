use std::{pin::Pin, time::Duration};

use bollard::{
    Docker,
    exec::{CreateExecOptions, StartExecOptions, StartExecResults},
};
use dockyard_core::{BackendError, BackendEvent, EventSink, ExecOpts, ExecSessionId, ResourceId};
use futures_util::StreamExt;
use tokio::task::JoinHandle;
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::Mutex,
};

pub(super) type Finished = (ExecSessionId, String, Result<(), BackendError>);

pub(super) struct ExecSession {
    pub id: ExecSessionId,
    pub container: ResourceId,
    pub engine_id: String,
    input: Mutex<Pin<Box<dyn AsyncWrite + Send>>>,
    output: JoinHandle<()>,
}

impl ExecSession {
    pub async fn write(&mut self, bytes: &[u8]) -> Result<(), BackendError> {
        tokio::time::timeout(Duration::from_secs(15), async {
            self.input.get_mut().write_all(bytes).await
        })
        .await
        .map_err(|_| BackendError::Failed("writing to the exec session timed out".into()))?
        .map_err(|e| BackendError::Failed(format!("writing to the exec session failed: {e}")))
    }
}

impl Drop for ExecSession {
    fn drop(&mut self) {
        self.output.abort();
    }
}

pub(super) async fn start(
    docker: &Docker,
    container: ResourceId,
    opts: ExecOpts,
    sink: EventSink,
    finished: tokio::sync::mpsc::Sender<Finished>,
) -> Result<ExecSession, BackendError> {
    if opts.cmd.is_empty() {
        return Err(BackendError::Failed(
            "exec command must not be empty".into(),
        ));
    }
    let created = docker
        .create_exec(
            &container.key,
            CreateExecOptions::<String> {
                attach_stdin: Some(true),
                attach_stdout: Some(true),
                attach_stderr: Some(true),
                tty: Some(opts.tty),
                cmd: Some(opts.cmd),
                user: opts.user,
                ..Default::default()
            },
        )
        .await
        .map_err(|e| BackendError::Failed(format!("creating Docker exec failed: {e}")))?;
    let (output, input) = match docker
        .start_exec(
            &created.id,
            Some(StartExecOptions {
                tty: opts.tty,
                ..Default::default()
            }),
        )
        .await
        .map_err(|e| BackendError::Failed(format!("starting Docker exec failed: {e}")))?
    {
        StartExecResults::Attached { output, input } => (output, input),
        StartExecResults::Detached => {
            return Err(BackendError::Failed(
                "Docker returned a detached exec session".into(),
            ));
        }
    };
    let id = opts.session;
    let engine_id = created.id.clone();
    let output = tokio::spawn(async move {
        let mut output = output;
        let result = loop {
            match output.next().await {
                Some(Ok(chunk)) => {
                    let bytes = chunk.into_bytes().to_vec();
                    if sink
                        .send(BackendEvent::ExecOutput(id, bytes))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Some(Err(error)) => {
                    break Err(BackendError::Failed(format!(
                        "reading Docker exec output failed: {error}"
                    )));
                }
                None => break Ok(()),
            }
        };
        let _ = finished.send((id, engine_id, result)).await;
    });
    Ok(ExecSession {
        id,
        container,
        engine_id: created.id,
        input: Mutex::new(input),
        output,
    })
}
