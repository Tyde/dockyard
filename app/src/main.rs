//! Own the backend runtime for the lifetime of the native window.
mod connections;
mod options;
mod security;
use anyhow::{Context, Result};
use dockyard_core::{
    BackendId, Command, CommandEnvelope, CommandId, LogOpts, ProjectRef, ResourceKind, Settings,
    Store, StoreChange, default_connections_path, default_recent_stacks_path,
    default_settings_path,
};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .init();
    let options = options::parse(std::env::args_os().skip(1))?;
    run(options)
}

fn remote_provider(project: String) -> Arc<dyn dockyard_ui::Provider> {
    Arc::new(dockyard_compose::Services::new(Some(project), None))
}

fn fake_remote_provider(project: String) -> Arc<dyn dockyard_ui::Provider> {
    Arc::new(dockyard_compose::Services::new(Some(project), None).with_fake_registry(true))
}

fn run(options: options::Options) -> Result<()> {
    let settings_path = default_settings_path();
    let settings = settings_path
        .as_deref()
        .map(Settings::load_from)
        .unwrap_or_default();
    let loaded = options
        .compose
        .as_deref()
        .map(|path| {
            connections::load_local_compose(path, options.project_name.clone(), options.fake)
        })
        .transpose()
        .map_err(|err| anyhow::anyhow!(err))?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let store = Store::new(Default::default());

    let (local_compose_ui, compose_providers, local_compose_spec, fake_project, examples) =
        match loaded {
            Some((opened, spec)) => {
                let fake_proj = spec.as_ref().map(|s| s.project.clone()).or_else(|| {
                    Some(ProjectRef {
                        name: opened.project_name.clone(),
                        files: vec![opened.compose_path.clone()],
                        workdir: opened.workdir.clone(),
                    })
                });
                (
                    Some(opened.compose),
                    opened.providers,
                    spec,
                    fake_proj,
                    false,
                )
            }
            None if options.fake => (
                None,
                vec![Arc::new(dockyard_compose::DemoServices) as Arc<dyn dockyard_ui::Provider>],
                None,
                Some(ProjectRef {
                    name: "dev-stack".into(),
                    files: vec![],
                    workdir: Default::default(),
                }),
                true,
            ),
            None => (None, Vec::new(), None, None, false),
        };

    struct BootedHosts {
        connection_host: Arc<dyn dockyard_ui::ConnectionHost>,
        stack_host: Arc<dyn dockyard_ui::StackHost>,
        switched: dockyard_ui::SwitchedBackend,
        security_host: Arc<dyn dockyard_ui::SecurityHost>,
    }

    let booted = if options.fake {
        let (host, switched) = connections::FakeConnectionHost::boot(
            rt.handle().clone(),
            store.clone(),
            fake_project,
        )?;
        let sec = security::FakeSecurityHost::new(rt.handle().clone());
        BootedHosts {
            connection_host: host.clone(),
            stack_host: host,
            switched,
            security_host: sec,
        }
    } else {
        let env_host = std::env::var("DOCKER_HOST")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let (host, switched) = connections::LiveConnectionHost::boot(
            rt.handle().clone(),
            store.clone(),
            default_connections_path(),
            default_recent_stacks_path(),
            options.host,
            env_host,
            local_compose_spec,
        )?;
        let sec = security::LiveSecurityHost::new(rt.handle().clone(), store.clone());
        sec.set_active(switched.docker.commands.clone(), switched.remote_compose);
        host.bind_security(sec.clone());
        BootedHosts {
            connection_host: host.clone(),
            stack_host: host,
            switched,
            security_host: sec,
        }
    };

    let assistant = dockyard_assistant::Config {
        fake: options.fake,
        base_url: std::env::var("DOCKYARD_AI_BASE_URL").unwrap_or_default(),
        model: std::env::var("DOCKYARD_AI_MODEL").unwrap_or_default(),
        api_key: std::env::var("DOCKYARD_AI_API_KEY").unwrap_or_default(),
    };

    dockyard_ui::run_app(dockyard_ui::AppWorkspace {
        settings,
        settings_path,
        store,
        backend: booted.switched.backend,
        docker: booted.switched.docker,
        compose: local_compose_ui,
        compose_providers,
        compose_actions: booted.switched.compose_actions,
        remote_compose: booted.switched.remote_compose,
        remote_provider: Some(if options.fake {
            fake_remote_provider
        } else {
            remote_provider
        }),
        examples,
        profile: Some(booted.switched.profile),
        connections: booted.connection_host,
        stacks: Some(booted.stack_host),
        security: Some(booted.security_host),
        assistant,
        image_lookup: Some(if options.fake {
            dockyard_compose::registry::fake_lookup_with_context()
        } else {
            dockyard_compose::registry::live_lookup_with_context()
        }),
    })
    .context("opening Dockyard")
}

/// Keep a combined stream available while the user changes local filters.
/// Docker cancels its workers on removal or session shutdown.
pub(crate) async fn follow_containers(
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
                    // Read per container so Settings changes apply to the next follow.
                    tail: Some(dockyard_ui::log_tail()),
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
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                pending = store.by_kind(&backend, ResourceKind::Container);
                following.retain(|id, version| store.first_seen_version(id) == Some(*version));
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{Backend, BackendEvent, FakeBackend, ResourceId};
    #[tokio::test]
    async fn log_tail_setting_applies_to_the_next_follow() {
        let store = Store::new(Default::default());
        let backend = FakeBackend::mockup(Default::default()).remove(0);
        let first = backend
            .data()
            .resources
            .iter()
            .find(|s| s.id.kind == ResourceKind::Container)
            .unwrap()
            .clone();
        store.apply(BackendEvent::Upsert(first.clone()));
        let tail_of = |msg: CommandEnvelope| match msg.cmd {
            Command::FollowLogs(_, opts) => opts.tail,
            other => panic!("unexpected command {other:?}"),
        };
        dockyard_ui::set_log_tail(37);
        let (tx, mut rx) = mpsc::channel(10);
        let task = tokio::spawn(follow_containers(store.clone(), backend.id(), tx));
        let got = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tail_of(got), Some(37));
        task.abort();
        dockyard_ui::set_log_tail(dockyard_core::DEFAULT_LOG_TAIL);
    }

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
