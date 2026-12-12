//! Optional end-to-end check with an installed language server and Compose schema.
use dockyard_editor::lsp::{Client, Event};
use std::time::Duration;

#[tokio::test]
#[ignore = "requires yaml-language-server and access to the Compose schema"]
async fn validates_and_completes_compose() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (client, mut events, worker) =
            Client::start("services:\n  web:\n    unknown_field: true\n".into());
        let task = tokio::spawn(worker);
        let mut requested = false;
        while let Some(event) = events.recv().await {
            match event {
                Event::Diagnostics {
                    version: 1,
                    diagnostics,
                } if !diagnostics.is_empty() && !requested => {
                    assert!(
                        diagnostics
                            .iter()
                            .any(|d| d.message.contains("unknown_field")),
                        "{diagnostics:?}"
                    );
                    let source = "services:\n  web:\n    ima";
                    client.change(2, source.into());
                    client.complete(1, source.len());
                    requested = true;
                }
                Event::Completions { id: 1, items } => {
                    assert!(
                        items
                            .iter()
                            .any(|i| i.label == "image" && i.replacement.contains("image")),
                        "{items:?}"
                    );
                    drop(client);
                    task.await.unwrap();
                    return;
                }
                _ => {}
            }
        }
        panic!("language server stopped: {:?}", task.await);
    })
    .await
    .expect("language server timed out");
}
