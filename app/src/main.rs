//! Own the backend runtime for the lifetime of the native window.
mod options;
use anyhow::{Context, Result};
use dockyard_core::{
    Backend, BackendId, Command, CommandEnvelope, CommandId, EventSink, FakeBackend, FakeOptions,
    LogOpts, ResourceKind, Store, StoreChange, pump,
};
use std::collections::HashMap;
use tokio::sync::{broadcast, mpsc};
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .init();
    let options = options::parse(std::env::args_os().skip(1))?;
    if options.fake {
        let backend = FakeBackend::mockup(FakeOptions::default())
            .into_iter()
            .find(|b| b.id().0.starts_with("docker:"))
            .context("missing Docker fixture")?
            .with_recent_times(jiff::Timestamp::now());
        run(backend, options, None)
    } else {
        use dockyard_docker::DockerBackend;
        // Pin both clients to one resolved endpoint even if the CLI context
        // changes while the window is open. Keep normal disconnected handling.
        let backend = options
            .host
            .as_deref()
            .map(DockerBackend::at)
            .unwrap_or_default();
        let host = backend.host().map(str::to_owned);
        run(backend, options, host)
    }
}

fn run(
    backend: impl Backend + 'static,
    options: options::Options,
    host: Option<String>,
) -> Result<()> {
    let file = options
        .compose
        .map(|path| -> Result<_> {
            let source = std::fs::read_to_string(&path)
                .with_context(|| format!("opening Compose file {}", path.display()))?;
            let name = path
                .file_name()
                .context("missing file name")?
                .to_string_lossy()
                .into_owned();
            let absolute = path
                .canonicalize()
                .with_context(|| format!("resolving {}", path.display()))?;
            let workdir = absolute
                .parent()
                .context("missing Compose directory")?
                .to_owned();
            let fallback = workdir
                .file_name()
                .and_then(|s| s.to_str())
                .map(str::to_owned);
            let services = dockyard_compose::Services::new(options.project_name, fallback)
                .with_fake_registry(options.fake);
            let project = services
                .project_name(&source)
                .filter(|name| dockyard_compose::valid_project_name(name))
                .map(|name| dockyard_core::ProjectRef {
                    name,
                    files: vec![absolute.clone()],
                    workdir,
                });
            Ok((name, absolute, source, services, project))
        })
        .transpose()?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let store = Store::new(Default::default());
    let (sink, rx) = EventSink::channel(4096);
    let (commands, crx) = mpsc::channel(64);
    let id = backend.id();
    // Fixture logs are already supplied by FakeBackend.
    if !options.fake {
        rt.spawn(follow_containers(
            store.clone(),
            id.clone(),
            commands.clone(),
        ));
    }
    rt.spawn(pump(store.clone(), rx));
    let backend_sink = sink.clone();
    rt.spawn(async move { backend.run(backend_sink, crx).await });
    let docker = dockyard_ui::DockerActions {
        commands: commands.clone(),
        endpoint: host.clone().unwrap_or_else(|| {
            if options.fake {
                "Fixture".into()
            } else {
                id.0.clone()
            }
        }),
        fake: options.fake,
    };
    match file {
        Some((name, absolute, source, services, project)) => {
            let workdir = absolute
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_default();
            let extra_candidates = discover_local_env_files(&workdir, &source);
            let (actions, save, extra_files) = match project {
                Some(project) => {
                    if options.fake {
                        let extra_files = extra_candidates
                            .into_iter()
                            .map(|(rel_name, _, env_src)| dockyard_ui::LocalFile {
                                name: rel_name,
                                source: env_src,
                                save: None,
                            })
                            .collect();
                        (
                            Some(dockyard_ui::ComposeActions {
                                project,
                                commands,
                                endpoint: "Fixture".to_owned(),
                            }),
                            None,
                            extra_files,
                        )
                    } else if let Some(host) = host {
                        let (tx, rx) = mpsc::channel(1);
                        let tracked = dockyard_compose::TrackedFile::new(absolute, source.clone());
                        let session = dockyard_compose::Session {
                            backend: id.clone(),
                            host: host.clone(),
                            project: project.clone(),
                            file: tracked.clone(),
                        };
                        rt.spawn(dockyard_compose::run(session, store.clone(), sink, rx));
                        let save: dockyard_ui::SaveFn =
                            std::sync::Arc::new(move |text: &str| tracked.save(text));
                        let extra_files = extra_candidates
                            .into_iter()
                            .map(|(rel_name, env_path, env_src)| {
                                let tracked_env =
                                    dockyard_compose::TrackedFile::new(env_path, env_src.clone());
                                let save_env: dockyard_ui::SaveFn =
                                    std::sync::Arc::new(move |text: &str| tracked_env.save(text));
                                dockyard_ui::LocalFile {
                                    name: rel_name,
                                    source: env_src,
                                    save: Some(save_env),
                                }
                            })
                            .collect();
                        (
                            Some(dockyard_ui::ComposeActions {
                                project,
                                commands: tx,
                                endpoint: host,
                            }),
                            Some(save),
                            extra_files,
                        )
                    } else {
                        let extra_files = extra_candidates
                            .into_iter()
                            .map(|(rel_name, _, env_src)| dockyard_ui::LocalFile {
                                name: rel_name,
                                source: env_src,
                                save: None,
                            })
                            .collect();
                        (None, None, extra_files)
                    }
                }
                None => {
                    let extra_files = extra_candidates
                        .into_iter()
                        .map(|(rel_name, _, env_src)| dockyard_ui::LocalFile {
                            name: rel_name,
                            source: env_src,
                            save: None,
                        })
                        .collect();
                    (None, None, extra_files)
                }
            };
            dockyard_ui::run_compose(
                store,
                id,
                dockyard_ui::LocalCompose {
                    name,
                    source,
                    save,
                    extra_files,
                },
                vec![std::sync::Arc::new(services)],
                docker,
                actions,
            )
        }
        None if docker.endpoint.starts_with("ssh://") => {
            dockyard_ui::run_ssh(store, id, docker, |project| {
                std::sync::Arc::new(dockyard_compose::Services::new(Some(project), None))
            })
        }
        None if !options.fake => dockyard_ui::run_docker(store, id, docker),
        None => dockyard_ui::run_simulation(
            store,
            id,
            vec![std::sync::Arc::new(dockyard_compose::DemoServices)],
            commands,
        ),
    }
    .context("opening Dockyard")
}

/// Keep a combined stream available while the user changes local filters.
/// Docker cancels its workers on removal or session shutdown.
async fn follow_containers(
    store: Store,
    backend: BackendId,
    commands: mpsc::Sender<CommandEnvelope>,
) {
    let mut changes = store.subscribe();
    let mut following = HashMap::new();
    let mut next = 0;
    let mut pending = store.by_kind(&backend, ResourceKind::Container);
    loop {
        for id in pending.drain(..) {
            let Some(version) = store.first_seen_version(&id) else {
                continue;
            };
            if following.insert(id.clone(), version) != Some(version) {
                next += 1;
                let opts = LogOpts {
                    tail: Some(200),
                    since: None,
                    previous: false,
                    timestamps: true,
                };
                let envelope = CommandEnvelope {
                    id: CommandId(next),
                    cmd: Command::FollowLogs(id, opts),
                };
                if commands.send(envelope).await.is_err() {
                    return;
                }
            }
        }
        match changes.recv().await {
            Ok(StoreChange::Upserted(id))
                if id.backend == backend && id.kind == ResourceKind::Container =>
            {
                pending.push(id)
            }
            Ok(StoreChange::Removed(id)) => {
                if store.first_seen_version(&id).is_none() {
                    following.remove(&id);
                }
            }
            Ok(_) => {}
            Err(broadcast::error::RecvError::Lagged(_)) => {
                pending = store.by_kind(&backend, ResourceKind::Container);
                following.retain(|id, version| store.first_seen_version(id) == Some(*version));
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

/// Discover existing env files in `workdir` (`.env` plus declared `env_file:` paths) without escaping `workdir`.
fn discover_local_env_files(
    workdir: &std::path::Path,
    compose_source: &str,
) -> Vec<(String, std::path::PathBuf, String)> {
    const LIMIT: u64 = 1024 * 1024;
    let Ok(base) = workdir.canonicalize() else {
        return Vec::new();
    };
    let mut candidates = vec![".env".to_owned()];
    for path in dockyard_compose::extract_env_files(compose_source) {
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    }
    let mut found = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();
    for raw in candidates {
        let candidate = std::path::Path::new(&raw);
        if candidate
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            continue;
        }
        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            base.join(candidate)
        };
        let Ok(canonical) = joined.canonicalize() else {
            continue;
        };
        if !canonical.starts_with(&base)
            || canonical == base
            || !seen_paths.insert(canonical.clone())
        {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&canonical) else {
            continue;
        };
        if !meta.is_file() || meta.len() > LIMIT {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(&canonical) else {
            continue;
        };
        let display = canonical
            .strip_prefix(&base)
            .unwrap_or(&canonical)
            .to_string_lossy()
            .into_owned();
        found.push((display, canonical, contents));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{BackendEvent, ResourceId};
    #[tokio::test]
    async fn follows_existing_and_new_containers_once() {
        // Force lag recovery when removal and re-addition happen in one batch.
        let store = Store::new(dockyard_core::StoreConfig {
            change_buffer: 1,
            ..Default::default()
        });
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        let mut containers = backend
            .data()
            .resources
            .iter()
            .filter(|s| s.id.kind == ResourceKind::Container);
        let first = containers.next().unwrap();
        let second = containers.next().unwrap();
        let upsert =
            |s: &dockyard_core::ResourceSnapshot| store.apply(BackendEvent::Upsert(s.clone()));
        upsert(first);
        let (tx, mut rx) = mpsc::channel(10);
        let task = tokio::spawn(follow_containers(store.clone(), backend.id(), tx));
        let check = |msg: CommandEnvelope, id: &ResourceId| {
            assert!(matches!(msg.cmd, Command::FollowLogs(ref actual, _) if actual == id))
        };
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            check(rx.recv().await.unwrap(), &first.id);
            upsert(first);
            upsert(second);
            check(rx.recv().await.unwrap(), &second.id);
            store.apply_batch([
                BackendEvent::Removed(first.id.clone()),
                BackendEvent::Upsert(first.clone()),
            ]);
            check(rx.recv().await.unwrap(), &first.id);
        })
        .await
        .unwrap();
        task.abort();
    }
}
