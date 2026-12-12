# Architecture

## Overview

A native Rust app on one GPU-rendered UI framework. Docker, Compose and Kubernetes live in separate
crates running on a background tokio runtime. A shared store in `core` is the single place the UI
reads state from. Data flows one way:

```
backends (docker, k8s, compose) --BackendEvent--> store (core) --change notifications--> views (ui/app)
views --Command--> backends
```

## UI framework: iced 0.14 (decided 2026-12-12 by the Phase 0 spike)

iced is the framework; the table below is kept as the original comparison. Only `ui` and `app` import it.


| Option | Why | Risk |
|---|---|---|
| **GPUI** (not chosen) | Built for a code editor (powers Zed). Now a standalone Apache-2.0 crate (`gpui`, v0.3.x in late 2026). | Pre-1.0, frequent breaking changes, several community forks: pick ONE package everywhere. |
| **iced** (chosen) | Elm architecture, stable, used by COSMIC desktop. v0.14.x. | More editor work done by hand. |

Spike: build the same three screens in both and measure:
1. Services tree with 2,000 nodes
2. Log view scrolling 200k lines
3. Editor with a 5k-line YAML file, highlighting and inline hints

Full plan, metrics and targets: `docs/SPIKE.md` (gpui 0.3.0 plain, without gpui-component; iced 0.14.0).
Record the decision and numbers here under **Decision log**.

## Workspace layout

```
dockyard/
├─ app/              # binary: window, menus, keymap, wiring, --fake flag
├─ crates/
│  ├─ core/          # contracts: ids, kinds, health, events, commands, Backend trait, store, FakeBackend
│  ├─ ui/            # theme tokens + components: tool window, tree, tabs, inspector, status bar, inlay, gutter icon
│  ├─ docker/        # bollard: containers/images/volumes/networks, events, stats, logs, exec
│  ├─ compose/       # compose parsing with line positions, label matching, `docker compose` runner, gutter/inlay providers
│  ├─ k8s/           # kube + k8s-openapi: contexts, watchers, logs, exec, apply/scale/rollout, live-vs-file diff
│  ├─ editor/        # rope buffer, tree-sitter highlighting, LSP client, extension hooks
│  ├─ terminal/      # terminal emulator widget (alacritty_terminal) + PTY / exec stream adapter
│  └─ diagnostics/   # rules combining file model + live state, quick fixes
├─ spikes/           # Phase 0 only: standalone workspaces (gpui, iced, spike-data), excluded from root
└─ assets/fonts/     # Inter + JetBrains Mono (SIL OFL)
```

## core contracts (starting point)

```rust
pub enum ResourceKind { Container, ComposeProject, ComposeService, Image, Volume, Network,
                        Context, Namespace, Deployment, StatefulSet, Pod, Service, Ingress,
                        ConfigMap, Secret, Event }

pub struct BackendId(pub String);            // e.g. "docker:local", "k8s:prod-eu-1"
pub struct ResourceId { pub backend: BackendId, pub kind: ResourceKind, pub key: String }

pub enum Health { Running, Healthy, Starting, Restarting,
                  Degraded { ready: u32, want: u32 },
                  Exited { code: i64, oom: bool },
                  CrashLoop { restarts: u32 }, Unknown }

pub struct ResourceSnapshot {
    pub id: ResourceId, pub parent: Option<ResourceId>, pub name: String,
    pub health: Health, pub labels: BTreeMap<String, String>,
    pub detail: serde_json::Value,           // kind-specific details for the inspector
}

pub enum BackendEvent {                      // backends -> store
    Upsert(ResourceSnapshot), Removed(ResourceId),
    Stats(ResourceId, StatsSample), Log(ResourceId, LogLine),
    Connection(BackendId, ConnState),
}

pub enum Command {                           // UI -> backends
    Start(ResourceId), Stop(ResourceId), Restart(ResourceId), Remove(ResourceId),
    Exec(ResourceId, ExecOpts), FollowLogs(ResourceId, LogOpts), UnfollowLogs(ResourceId),
    ComposeUp(ProjectRef, Vec<String>), ComposeDown(ProjectRef),
    Apply(ManifestRef), Scale(ResourceId, u32), RolloutRestart(ResourceId), RolloutUndo(ResourceId),
}

#[async_trait]
pub trait Backend: Send + Sync {
    fn id(&self) -> BackendId;
    async fn run(&self, events: Sender<BackendEvent>, commands: Receiver<Command>);
}
```

The block above is the original sketch; the source of truth is `crates/core/src`. See
§ Contract changes for where it differs.

Store API: lookup by `ResourceId`, a parent -> children index (feeds the tree), change notifications
that views subscribe to, a capped log buffer per resource, a short stats history per resource
(diagnostics use the peak). Defaults: 20k log lines and 600 stats samples per resource
(`StoreConfig`). Change notifications are a `tokio::sync::broadcast` of `StoreChange`; a view that
gets `Lagged` re-reads everything it shows. `pump(store, rx)` applies backend events to the store.

`FakeBackend` replays `crates/core/fixtures/mockup.json`, which reproduces the mockup: compose
project `dev-stack` (api, web, postgres running; worker restarting; redis exited 137 OOM),
cluster `prod-eu-1` / namespace `checkout` (checkout-api 3/3, payments 2/3 with one pod in
CrashLoopBackOff, cart-worker 2/2), plus the log lines shown in the mockup.

## Backends

**Docker (`bollard`)**: async client for the Docker and Podman APIs. Connect via local socket,
Windows named pipe, `DOCKER_HOST`, or SSH. Use the events stream (no polling) to keep the store
current; per-container stats about once a second; `logs(follow)`; exec with TTY for shells.

Dockyard resolves the explicit `--host` first, then Bollard's `DOCKER_HOST`, Docker context
and platform default. The Engine client and Compose worker share the resolved endpoint.
On Unix, `ssh://[user@]host[:port]` selects Bollard's OpenSSH transport. The host can be
an SSH config alias. The client uses strict host-key checking and batch authentication.
Verify access with `ssh rocky docker version` before connecting. The remote CLI must support
`docker system dial-stdio`. Passwords and remote socket paths in SSH URLs are rejected.
An invalid endpoint leaves the window disconnected. The SSH destination appears in the
Services tree, toolbar and status bar. Windows retains named pipe and TCP support.

**Compose**: do NOT reimplement. Run `docker compose` (up/down/restart/ps with `--format json`).
Match containers to services by labels `com.docker.compose.project` and
`com.docker.compose.service`. Parse the YAML with a parser that keeps source positions
(tree-sitter-yaml) so service names map to editor lines for gutter icons and inline status.

**Kubernetes (`kube` + `k8s-openapi`)**: kubeconfig contexts including exec credential plugins
(e.g. `aws eks get-token`). Use `kube::runtime` watchers/reflectors for Deployments, Pods, Events.
Pod logs including `previous: true`. Exec via websocket. Apply/scale/rollout restart/undo.
Live-vs-file diff: fetch live object, strip managed fields/status, diff against the file.

## Editor

Rope buffer (`ropey`), tree-sitter highlighting (YAML, Dockerfile first), LSP client to
`yaml-language-server` with the Compose and Kubernetes JSON schemas (validation, completion).
Extension hooks other crates register with:
- gutter icon providers (run arrows next to `services:` and each service)
- inlay providers (`● running · up 2m · 0.0.0.0:8080`)
- diagnostics + quick fixes (from `diagnostics`)
- breadcrumb provider (YAML path)

The demo registers `dockyard_compose::DemoServices` through `dockyard_ui::run_simulation`.
Each `dockyard_editor::Provider` receives the current source, YAML mappings, store and backend.
Gutter and inlay lines are zero-based. Diagnostics and their optional replacements use absolute
UTF-8 byte ranges. Providers run synchronously on edits and store refreshes, so keep them local
and free of blocking I/O. The demo binds the example to the fixture project `dev-stack`.
Gutter arrows select resources, and fixes use the tab’s undo history. Neither sends commands.

### Local Compose files

`cargo run -p app -- --compose path/to/compose.yaml` reads one UTF-8 file at startup.
Add `--fake` to use the fixture inventory. Only the embedded demo starts a language server.
Editing a local file affects the in-memory tab until the window closes. Dockyard never writes the file. Opening a file does not run Compose.

`dockyard_compose::Services` matches `--project-name` first, then a literal top-level
`name`, then the exact parent directory name when the key is absent. Use the override for
projects named through environment variables, interpolation or other Compose settings.
This is a source navigation feature. It does not evaluate includes, merge files or resolve
environment variables. Docker already groups resources by project and service labels.
The provider uses that hierarchy on each refresh, omits ambiguous service links and
removes links when the corresponding resources disappear.

### Compose lifecycle controls

For a valid project name, the toolbar offers Up and Down. Confirm Up to run
`docker compose up --detach` for the whole project. Down requires typing the displayed
project name and runs `docker compose down` without volume deletion flags. Both use the
displayed name, absolute file path and parent directory. Only run trusted configurations.
The CLI interprets the file and any referenced files, build instructions and environment.

The editor disables commands while its Compose buffer has unsaved changes. Before launching,
the worker checks the connection, project identity and main file contents against the original.
This check does not cover included files or changes made after the check. The worker drains
stderr, retains its last 8 KiB for errors and returns one CommandDone per request. A timeout
after five minutes for Up or two for Down can leave changes on the daemon. Inspect the tree
before retrying. Docker events update the tree independently. Successful Up selects the
project and its combined logs when it appears.

In fake mode the same controls dispatch to FakeBackend. Down removes the fixture project
subtree. Up restores simulated running services and emits log entries. No CLI is launched.

### Optional YAML language server

The demo opens the Compose buffer over stdio with `yaml-language-server --stdio`. The client
uses a virtual file URI and sends full document changes over a Tokio watch channel. The server
fetches the public Compose schema from the Compose Specification repository. Schema validation
and suggestions may be unavailable offline. The configuration also associates Kubernetes schemas
with YAML in `k8s/` for future manifest tabs. Only the Compose tab is connected today.

The client converts UTF-16 positions to UTF-8 byte ranges and drops mismatched document versions.
Servers that omit diagnostic versions are treated as reporting on the latest sent text.
The UI merges server issues with local diagnostics. Moving the caret, editing or switching tabs
dismisses pending suggestions. Completions use the same undo history as quick fixes.
If the server is absent or exits, the editor keeps local highlighting and diagnostics.

## Threading and performance

- tokio multi-thread runtime for backends; UI thread owns view state.
- Channels between them (bounded, with drop-oldest for logs and stats).
- Log views render only visible rows; filtering runs on the buffer, not in the view.
- Stats sampled about 1 Hz; keep ~10 minutes of history per container.

## Decision log
- 2026-12-12: **Decision: iced 0.14.0** (user confirmed after the Phase 0 spike). Details:
  `docs/SPIKE.md`, `spikes/{gpui,iced}/NOTES.md`, raw numbers in `spikes/results/`. macOS, 120 Hz,
  one run each, release builds.

  | | GPUI 0.3.0 | iced 0.14.0 |
  |---|---|---|
  | Builds on stable Rust | no: needs `RUSTC_BOOTSTRAP=1` + `feature(drop_guard)` | yes |
  | All three screens working | no: no text glyphs render (cause not found) | yes |
  | Startup tree / logs / editor | 266 / 326 / 289 ms | 674 / 456 / 336 ms |
  | Frame interval p95, dropped frames (tree / logs / editor) | 11.5, 18 / 11.1, 5 / 10.9, 18 | 11.7, 21 / 11.1, 19 / 12.4, 29 |
  | Keystroke p95 (max) | 9.4 (16.6) ms | 11.5 (16.9) ms |
  | Filter 200k lines | 2–9 ms | 2–12 ms |
  | RSS | 102–189 MB | 132–196 MB |
  | Wavy underline / inline hints | native / ~60 lines | quads / easy |
  | IME / accessibility | input handler present, untested / none | not wired / none (no accesskit in 0.14) |

  CPU frame times are not comparable (the two frameworks expose different hooks), so the comparison
  uses presented-frame intervals. Performance is close; GPUI is a bit smoother but the crates.io
  release does not build on stable and did not render text in the spike. iced is complete and meets
  the keystroke and filter targets; startup misses 500 ms on the tree screen. Open risks: iced has no
  screen-reader support yet; GPUI could be revisited when a release builds on stable (the UI stays
  behind `crates/ui`).
- 2026-12-11: Crate packages are named `dockyard-<dir>` (`dockyard-core`, `dockyard-ui`, …); the
  directories stay `crates/<dir>`. A package named `core` shadows Rust's built-in `core` crate and
  breaks the `::core::…` paths emitted by serde/thiserror/tracing derives. Binary package: `app`.
- 2026-12-11: Time type in contracts is `jiff::Timestamp` (k8s-openapi also uses jiff).
- 2026-12-11: Tree structure. Resources with `parent: None` are roots of their backend; the backend
  root row (e.g. "Docker local · 27.3") is drawn from `ConnState`. Type folders (Images, Deployments,
  Pods, …) are UI grouping by `ResourceKind`, not store nodes. Container → ComposeService →
  ComposeProject. Namespaced k8s objects → Namespace → Context. Pod → Deployment ownership lives in
  `detail.owner` and labels, not in `parent`.
- 2026-12-12: Compose is an overlay on the Docker inventory. The app resolves the Docker
  endpoint once and pins both clients to it. A separate Tokio worker accepts project commands
  over its own channel and shares the Docker event sink. This keeps the Engine event stream
  responsive during CLI operations and requires no new backend identity or core types.
  Compose and container actions share a command ID counter that counts down from u64::MAX
  while log subscriptions count up from 1.
- 2026-12-12: The inspector confirms container actions against the selected ID, name, state
  and store insertion version. Reconnecting invalidates old confirmations. Engine events
  drive inventory changes after Start, Stop and Restart. CommandDone reports the API result.

## Contract changes

- Phase 2 SSH Compose previews add `ReadCompose(ResourceId)` for a Compose project and
  `ComposeFiles(CommandId, Vec<ComposeFile>)` before `CommandDone`. Each file carries its
  path and either UTF-8 source or an error. The store accepts only the current request
  and releases its response when consumed. New selections supersede pending requests.
  Remote content stays in memory and is excluded from debug output and the language server.
  The backend resolves ordered YAML paths from Compose config file and working directory
  labels. It accepts up to 12 files of 1 MiB each. Ordinary paths go to a fixed SSH script
  via stdin. With one running Dockhand container mounting `/app/data`, paths under
  `/app/data/stacks/` are read through Docker’s archive API in that container. Dockyard
  reads a single regular archive member in memory without extraction or container exec.

- Phase 2 Docker terminals extend `Exec` with `ExecInput`, `ExecResize` (columns, rows) and
  `ExecClose`, addressed by `ExecSessionId`. Each command gets a `CommandDone`. Successful
  Docker attachment acknowledges the initial command. `ExecOutput` carries raw bytes via
  lossless sends, and `ExecClosed` reports stream completion or failure. Closing a tab drops
  the transport. Docker does not guarantee that this terminates every remote process.
  The UI registers a store inbox before dispatch, drains bytes into an Alacritty emulator
  on refresh and discards the inbox on close. Broadcast lag does not lose partial escape
  sequences. More than 4 MiB of unread output ends the session with a visible error.
  Reconnect never starts a replacement shell.
- 2026-12-11 (before first implementation, so nothing to migrate):
  - `Backend::run` takes `EventSink` (lossless `send` for state, lossy `send_lossy` for Log/Stats)
    and `Receiver<CommandEnvelope>` instead of raw `Sender<BackendEvent>` / `Receiver<Command>`.
  - Commands are wrapped in `CommandEnvelope { id: CommandId, cmd }`; backends answer every command
    with `BackendEvent::CommandDone(CommandId, Result<(), BackendError>)`.
  - Added `Health::Completed`; `ExecOpts` carries an `ExecSessionId` (exec I/O events come in Phase 2).
  - Previously undefined types are now defined in `dockyard-core`: `StatsSample`, `LogLine`
    (`level` drives colour, optional `tag` overrides the label, e.g. `LOG`, `EXIT`), `ConnState`,
    `ExecOpts`, `LogOpts`, `ProjectRef`, `ManifestRef`, `BackendError`.
