# Architecture

## Overview

The assistant crate runs Rig on an asynchronous task. The UI collects an allowlisted snapshot from Store and the editor. Only the approved sources and question history enter the model request loop. The indexed read_evidence and category search tools have no Docker command sender. The initial prompt includes the service and runtime summary. Logs, events and metrics are indexed for retrieval. The proposal tool emits YAML to the UI for local review. A pre-output streaming failure can trigger one non-streamed request containing all approved evidence. Cancellation drops the task and a generation counter rejects late events.

Dockyard is a native Rust app. [The binary](../app/src/main.rs) owns the Tokio runtime,
chooses Docker or FakeBackend and wires optional Compose support. The iced UI owns local
view state and reads backend state from the shared store. Kubernetes is deferred.

```
Docker / FakeBackend / Compose worker → EventSink → pump → Store → StoreChange → UI
UI / log subscription task → CommandEnvelope → backend or Compose worker
```

## UI framework: iced 0.14 (decided 2026-12-12 by the Phase 0 spike)

Only `crates/ui` imports iced in the main workspace. The following comparison records the spike.

| Option | Why | Risk |
|---|---|---|
| **GPUI** (not chosen) | Built for a code editor (powers Zed). Now a standalone Apache-2.0 crate (`gpui`, v0.3.x in late 2026). | Pre-1.0, frequent breaking changes, several community forks: pick ONE package everywhere. |
| **iced** (chosen) | Elm architecture, stable, used by COSMIC desktop. v0.14.x. | More editor work done by hand. |

See [the spike](SPIKE.md) for the three test screens and the [decision log](#decision-log)
for the measurements. The excluded spike workspaces are reference code only.

## Workspace layout

```
dockyard/
├─ app/              # CLI options, runtime, log subscriptions and workspace wiring
├─ crates/
│  ├─ core/          # contracts: ids, kinds, health, events, commands, Backend trait, store, FakeBackend
│  ├─ ui/            # iced shell, theme, tree, inspector, editor, SSH previews, logs and terminal panes
│  ├─ docker/        # bollard: containers/images/volumes/networks, events, stats, logs, exec
│  ├─ compose/       # compose parsing with line positions, label matching, `docker compose` runner, gutter/inlay providers
│  ├─ k8s/           # placeholder for deferred Kubernetes work
│  ├─ editor/        # Ropey history, tree-sitter highlighting, LSP client, extension hooks
│  ├─ terminal/      # Alacritty emulator wrapper, with rendering in ui and exec transport in docker
│  ├─ diagnostics/   # container findings (OOM, restart loops, memory pressure, health, vulnerabilities), Compose memory limit rule and live-vs-file drift
│  └─ security/      # hybrid container vulnerability scanner (optional Trivy/Grype/Scout CLIs, OSV.dev over OS packages & OCI SBOMs) and update suggestions
├─ spikes/           # Phase 0 only: standalone workspaces (gpui, iced, spike-data), excluded from root
└─ assets/fonts/     # Inter + JetBrains Mono (SIL OFL)
```

## Core contracts

Use [the core crate](../crates/core/src/lib.rs) for signatures. Changes are additive.
See [contract changes](#contract-changes) for the history.

- [Resource IDs](../crates/core/src/ids.rs) combine backend, kind and key. Each
  [snapshot](../crates/core/src/event.rs) carries a parent, name, [health](../crates/core/src/health.rs),
  labels and kind-specific JSON details.
- [Backend::run](../crates/core/src/backend.rs) receives an `EventSink` and an
  `mpsc::Receiver<CommandEnvelope>`. Each [command](../crates/core/src/command.rs) has an ID
  and receives a matching `CommandDone`, including unsupported commands. A variant in core
  does not imply a corresponding live action.
- [Store](../crates/core/src/store.rs) indexes roots, children and resources by backend and kind.
  `first_seen_version` distinguishes a reinserted resource from a previous instance with the
  same ID. Removing a parent removes its subtree. Views subscribe to the `StoreChange`
  broadcast and reread the displayed state on lag.
- The store retains up to 20,000 log lines, 600 stats samples and 128 lifecycle events per
  resource by default. `logs_after` returns a cursor, the oldest retained sequence and new lines
  in arrival order. The UI evicts stale cached lines and merges the current sources for display.
  Terminal output and remote Compose responses have separate opt-in inboxes described below.

`FakeBackend` replays `crates/core/fixtures/mockup.json`, which reproduces the mockup: compose
project `dev-stack` (api, web, postgres running; worker restarting; redis exited 137 OOM),
cluster `prod-eu-1` / namespace `checkout` (checkout-api 3/3, payments 2/3 with one pod in
CrashLoopBackOff, cart-worker 2/2), plus the log lines shown in the mockup.

## Backends

### Docker

The Docker backend uses Bollard 0.22.0. Docker events keep inventory current and record
timestamped container `oom`/`die`/`restart` lifecycle events (with a 10-minute lookback on
connect). Running containers stream stats about once a second. The backend supports log following,
interactive TTY exec and container Start, Stop and Restart. Podman compatibility remains unverified.

Dockyard resolves explicit `--host`, `DOCKER_HOST`, saved last-used connection profile
(`connections.json` in the OS config dir, storing metadata only without passwords or secrets),
Docker context, SSH config aliases, and platform default. Inside the window, users can switch, add,
edit, delete, rediscover, and test Docker connections live without restarting: switching aborts old
backend/log/Compose tasks, clears the previous backend from `Store`, resets open modals/terminals/
selection, guards unsaved Compose edits, and starts the new endpoint cleanly (including toggling SSH
remote Compose previews and **Production** / **Read-only** safety rules). The Engine client and
Compose worker share the active endpoint. On Unix, `ssh://[user@]host[:port]` selects Bollard's
OpenSSH transport. The host can be an SSH config alias. The client uses strict host-key checking and
batch authentication. Verify access with `ssh rocky docker version` before connecting. The remote CLI
must support `docker system dial-stdio`. Passwords and remote socket paths in SSH URLs are rejected.
An invalid or offline endpoint leaves the window disconnected with inline Reconnect / Switch controls.
The active destination appears in the Services tree, toolbar, and status bar. Windows retains named
pipe and TCP support.

If a resolved endpoint fails or its event stream ends, the backend clears stale inventory,
closes exec sessions and retries with exponential backoff from 1 to 30 seconds. An unresolved
endpoint requires relaunching with corrected settings. The app follows each live container
with a 200-line tail and resubscribes on reinsertion. Log filtering happens in the UI.

Read-only container file browsing (`crates/docker/src/container_files.rs`) lists running-container
directories through a bounded read-only exec of a fixed `/bin/sh` script (requested path passed
only as a positional argument, NUL-framed entry metadata, 2001 emitted records and 16 MiB output
cap), avoiding Docker's recursive archive download for large directories. Stopped, paused/restarting,
and minimal images without a usable shell/exec fall back to streaming the Docker archive endpoint
through Bollard `download_from_container` into a bounded incremental tar parser (6 s soft timeout,
16 MiB byte budget, early stop when root hits the 2000-entry cap). When a large directory exceeds
that archive budget, it switches to a read-only metadata-only fallback (`HEAD /containers/{id}/archive`
to verify directory type and probe immediate child stats, `GET /containers/{id}/json` mounts/workdir/
volumes/entrypoint/cmd, `GET /containers/{id}/changes` excluding deleted paths, and standard FHS
candidates), surfacing a `ContainerListing.note` banner in the modal. File reads always use the
archive stream, so only metadata for the requested directory or the first 4 MiB of a regular file
is retained. Nothing is extracted or written to disk, and listing/file limits and path-safety
checks are shared with the core contract above. `FakeBackend` serves a deterministic in-memory
filesystem for the Files modal.

### Compose

Docker groups containers by `com.docker.compose.project` and `com.docker.compose.service`.
The Compose crate maps YAML source positions to that inventory. Its CLI worker runs Up and
Down for explicitly opened local files. The SSH workspace instead requests a read-only
preview on selection. See [the preview protocol](#contract-changes) for file discovery and limits.

### Kubernetes (deferred)

`crates/k8s` is a placeholder. The demo loads only the Docker backend from the shared fixture.
The proposed design uses `kube` and `k8s-openapi` for kubeconfig contexts, exec credential plugins,
watchers and reflectors, previous pod logs, WebSocket exec, apply, scaling and rollout actions.
A future live diff would omit managed fields and status.

## Editor

Ropey provides edit history and tree-sitter supplies YAML and Dockerfile highlighting.
The iced editor owns text input, selection and scrolling. YAML mappings support breadcrumbs
and Compose providers. The optional language server is scoped to the embedded Compose example.

The demo registers `dockyard_compose::DemoServices` through `dockyard_ui::run_simulation`.
Each `dockyard_editor::Provider` receives the current source, YAML mappings, store and backend.
Gutter and inlay lines are zero-based. Diagnostics and their optional replacements use absolute
UTF-8 byte ranges, and `Decorations::diffs` (`DiffEntry`) carries structured live-vs-file Compose
diffs with optional revert ranges validated by `Decorations::collect`. Providers run synchronously on
edits and store refreshes, so keep them local
and free of blocking I/O. The demo binds the example to the fixture project `dev-stack`.
Gutter arrows select resources, double-clicking a Compose resource in Services or clicking "Show in
Compose" in the inspector jumps back to its line across local, demo and multi-file remote tabs,
and fixes use the tab’s undo history. Neither gutter arrows nor fixes send commands.

### Local files

`dockyard_core::TrackedFile` holds the absolute path and saved baseline shared by clones.
Compose re-exports it as `dockyard_compose::TrackedFile`. The Dockerfile picker reads a local
file asynchronously and uses its canonical path as the tab identity. The shell associates
the save callback with that tab only. Opening a Dockerfile leaves Compose command inputs,
recent stacks and the list of files eligible for stack removal unchanged.

Local Compose editing supports both `cargo run -p app -- --compose path/to/compose.yaml`
and runtime opening via the `Stacks` menu (`Cmd/Ctrl+O` file or stack folder picker, **Recent Stacks**,
or the **New Stack** wizard). Sibling override files (`compose.override.{yaml,yml}`) and `.env` /
declared `env_file:` tabs load automatically and can be created safely (`create_new`, refusing
overwrite). In live mode `--fake` is off, and explicit Save (`Save` button or `Cmd/Ctrl+S`) writes
atomically via a sibling temp file after verifying the on-disk file still matches its baseline. In
`--fake` mode edits remain in memory only (except explicitly created local files inside user-selected
folders during wizard/sibling checks). Opening a file does not start Compose unless requested.

`dockyard_compose::Services` matches `--project-name` first, then a literal top-level
`name`, then the exact parent directory name when the key is absent. Use the override for
projects named through environment variables, interpolation or other Compose settings.
This is a source navigation feature. It does not evaluate includes, merge files or resolve
environment variables. Docker already groups resources by project and service labels.
The provider uses that hierarchy on each refresh, omits ambiguous service links and
removes links when the corresponding resources disappear.

### Compose lifecycle controls

With a local or remote Compose stack open, the Compose bar and `Stacks` / tree context menus offer
Save (when writable), `Up`, `Pull`, `Start`, `Stop`, `Restart`, `Recreate <service>` (when a
service or container is selected), and `Down` (with an unchecked-by-default `--volumes` option inside
the typed-project-name confirmation banner). On **Production** connections, all lifecycle commands
require typing the project name. Remote stack creation (`CreateRemoteStack`), sibling creation
(`CreateRemoteStackFile`), and confirmed removal (`DeleteRemoteStack`: `down` + removing only
tracked Compose/env files + `rmdir` when empty) support both ordinary SSH hosts and Dockhand
`/app/data/stacks/` containers, never overwriting existing stacks or removing unrelated files.

The editor disables commands while its Compose buffer has unsaved changes. Saving updates the shared
`TrackedFile` baseline on success. Before launching, the worker checks the connection, project
identity and main file contents against `TrackedFile::baseline()`. This check does not cover
included files or changes made after the check. The worker drains stderr, retains its last 8 KiB
for errors and returns one CommandDone per request. A timeout after five minutes for Up or two for
Down can leave changes on the daemon. Inspect the tree before retrying. Docker events update the
tree independently. Successful Up selects the project and its combined logs when it appears;
successful `Recreate <service>` selects that service (or its single container) and its logs.

In fake mode the same controls dispatch to FakeBackend. Down removes the fixture project
subtree. Up restores simulated running services (clearing stale exit/OOM state), recalculates
aggregate project health on single-service recreates and emits log entries. No CLI is launched.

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
- The bounded event channel uses awaited sends for state changes, lifecycle events and terminal
  output. `send_lossy` drops incoming log or stats events when the channel is full. Separately,
  the store evicts the oldest entries when its per-resource buffers reach capacity.
- Log views render only visible rows; filtering runs on the buffer, not in the view.
- Stats sampled about 1 Hz; keep ~10 minutes of history per container.

## Decision log
- 2026-12-12: The compact Services tree changes presentation only. A single-container
  service uses its service name, selects the container on click and matches either ID for
  navigation. Both names remain searchable. Multiple replicas keep their parent service.
  The tree renders a clean exit as neutral without changing the core health classification.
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

- 2026-12-20 — Added ReadContainerConfig, ContainerConfig and EditContainer. Configuration responses
  go to a watched, single-use Store inbox. Only the edit form holds the configuration while open.
  A write carries the expected configuration and desired RunSpec. The engine verifies identity,
  ownership, state and settings again before mutating anything. Debug output omits environment
  values and command arguments.

- Active container vulnerability scanning adds `crates/core/src/security.rs` (`VulnSeverity`,
  `InstalledPackage`, `ContainerPackageInventory`, `Vulnerability`, `ScanSource`,
  `ImageUpdateSuggestion`, `VulnCounts`, `ContainerScanReport`, `ScannerStatus`), additive
  `Command::InspectContainerPackages(ResourceId)`, additive `BackendEvent::ContainerPackages(CommandId, ContainerPackageInventory)`,
  and opt-in per-command Store inboxes `Store::{watch,take,forget}_container_packages` (cleared on
  `Store::clear_backend`, emitting no `StoreChange`). `crates/docker/src/container_packages.rs` reads
  `/etc/os-release` (fallback `/usr/lib/os-release`) and APK/DPKG (including Distroless `status.d`)
  via bounded archive streaming or bounded read-only `rpm -qa` exec on running RPM containers (15 s
  timeout, 4,000-package cap, 4 permits), while `FakeBackend` returns deterministic Alpine/Debian
  package inventories. `crates/security` coordinates optional CLI scanners (`trivy`, `grype`, `docker scout`),
  OSV.dev `querybatch` + `/v1/vulns/{id}` hydration, OCI SPDX SBOM fallback, per-digest 15-minute
  caching with in-flight deduplication, and `dockyard_compose::registry` update suggestions.
- Phase 3.5 (M4) workspace persistence, Settings and editor/observability upgrades adds additive
  `crates/core/src/settings.rs` (`Settings` with sub-structs `WindowState`, `LayoutState`, `LogPrefs`,
  `ExecPrefs`, `EditorPrefs`, `SafetyPrefs`; `Settings::clamp`, atomic `save_to` and `load_from`,
  and `default_settings_path`). `load_from` never fails: a missing or corrupt file yields defaults,
  and values are clamped (positive sizes, log tail within `MAX_LOG_TAIL`, non-empty default exec
  shell, indent 1 to 8). Recent stacks stay in `recent_stacks.json`. Additive `ExecOpts.user:
  Option<String>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`) selects the exec
  user, passed as `docker exec --user` by the Docker backend and ignored by `FakeBackend`. Additive
  `crates/editor/src/find.rs` holds pure find, replace and match navigation over byte ranges
  (`Query`, `find_all`, `replacement_for`, `replace_all`, `next_match`); `dockyard-editor` gains a
  `regex` dependency. The UI keeps a thread-local `crates/ui/src/prefs.rs` (indent, YAML LSP,
  registry gates, destructive and Production confirmations) that the shell refreshes with `apply`
  whenever settings change, so widgets without shell access read current values.
- Phase 3.5 (M3) full resource lifecycle adds `RemoveOpts` (`force`, `volumes`), `RunSpec` (manual
  `Debug` that redacts env values and command args; `validate`, `to_compose_service`), `VolumeSpec`
  and `NetworkSpec` (both with `validate`), and `PruneOpts`, in `crates/core/src/command.rs`. Additive
  `Command` variants are `RemoveResource(ResourceId, RemoveOpts)`, `Pause`, `Unpause`, `PullImage(String)`,
  `UntagImage(ResourceId, String)`, `RunContainer(RunSpec)`, `CreateVolume(VolumeSpec)`,
  `CreateNetwork(NetworkSpec)`, `ConnectNetwork`, `DisconnectNetwork`, `DiskUsage`, and `Prune(PruneOpts)`.
  Additive `BackendEvent::DiskUsage(CommandId, DiskUsageReport)` and `Pruned(CommandId, PruneReport)`
  use `DiskUsageCategory` for the `System df` breakdown (`crates/core/src/event.rs`). Store inboxes
  `Store::{watch,take,forget}_disk_usage` and `Store::{watch,take,forget}_prune` follow the per-command
  pattern. The legacy `Command::Remove(id)` is still accepted and the Docker backend handles it as
  `RemoveResource(id, RemoveOpts::default())`. Docker logic lives in `crates/docker/src/resources.rs`.
- Phase 3.5 (M2) stack creation & Compose management extends `RemoteComposeAction` with
  `DownVolumes`, `Pull`, `Start`, `Stop`, and `Restart`; adds `RemoteStackSpec` and
  `RemoteStackFile` (custom `Debug` redacting file/env contents); adds additive `Command`
  variants `ComposePull(ProjectRef)`, `ComposeStart(ProjectRef)`, `ComposeStop(ProjectRef)`,
  `ComposeRestart(ProjectRef)`, `ComposeDownVolumes(ProjectRef)`, `CreateRemoteStack(RemoteStackSpec)`,
  `CreateRemoteStackFile(RemoteStackFile)`, and `DeleteRemoteStack(ResourceId)`; and adds
  `crates/core/src/stack.rs` (`RecentStack`, `RecentStacks` atomic load/save/dedup/cap,
  `StackTemplate`, `stack_templates()`, `validate_stack_project_name`, `detect_compose_file_in_dir`,
  `detect_override_file_in_dir`, `is_allowed_compose_filename`, `is_allowed_sibling_filename`).
- Phase 3.5 (M1) in-app connection management adds additive connection registry and host-discovery
  contracts in `crates/core/src/connection.rs` (`ConnectionProfile`, `ConnectionSource`,
  `ConnectionTestResult`, `SavedConnections`, validation, atomic `save_to`/`load_from`,
  `discover_docker_contexts_in`, `discover_ssh_hosts_from`, `merge_connections`), plus additive
  `Store::clear_backend(&BackendId)` in `crates/core/src/store.rs` so live host switching clears a
  prior backend's resources, logs, stats, lifecycle events, tombstones, and command inboxes without
  touching any other backend.
- Phase 2 read-only Container Files browser adds `Command::ListContainerDir(ResourceId, String)` and
  `Command::ReadContainerFile(ResourceId, String)` (container ID and absolute path), plus
  `ContainerEntryKind { File, Directory, Symlink, Other }`, `ContainerEntry { name, path, kind,
  size, link_target }`, `ContainerListing { path, entries, truncated, note }`, `ContainerFile { path,
  size, bytes, truncated }` (custom `Debug` redacts `bytes`), `ContainerFilesResponse { Listing,
  File }` and lossless `BackendEvent::ContainerFiles(CommandId, ContainerFilesResponse)`. The
  store adds per-command opt-in inboxes `Store::{watch_container_files, take_container_files,
  forget_container_files}`; the response precedes `CommandDone`, no `StoreChange` is emitted, and
  unwatched or forgotten responses are ignored. Directory listings for running containers use a
  bounded read-only exec of a fixed `/bin/sh` script (path strictly positional, NUL-framed
  type/size/link/name records, 2001-record bound, 16 MiB output cap) so large directories such as
  `/` do not trigger Docker's recursive archive download; stopped, paused/restarting, shell-less
  images and exec failures fall back to a bounded Docker archive stream (6 s soft timeout, 16 MiB
  byte budget, early break on root entry cap) and, when a large directory exceeds that budget,
  fall back to a read-only metadata-only probe (`HEAD /archive`, `GET /json` mounts/workdir/volumes/
  entrypoint/cmd, `GET /changes` excluding deleted paths, and FHS probes up to 64 probes at
  concurrency 6) setting `truncated: true` and an explanatory `note`. File reads use the archive
  endpoint
  through Bollard `download_from_container` with an incremental streaming tar parser (USTAR, PAX
  and GNU long names, PAX size/path/linkpath, octal and base-256 sizes, checksum validation) that
  skips member payloads and padding without buffering file bodies. It accepts absolute paths only,
  rejects NUL, `.`, `..` and overlong paths/segments/links (path ≤ 4096 bytes, segment ≤ 255, link
  ≤ 4096), and never extracts, writes or creates temp files. Directory listings return immediate
  children only, deduplicated, sorted directories-first then by name, capped at 2000 unique entries
  and 1 MiB of listing strings plus metadata with `truncated`. File reads return regular files only
  (rejecting directories, symlinks and others) up to 4 MiB with `truncated` and the header `size`.
  Requests time out after 20 seconds, run concurrently under 4 permits, answer before
  `CommandDone`, and clean up on disconnect with `Disconnected`; errors never include file
  contents. `FakeBackend` serves a deterministic per-container virtual filesystem (`/`, `/app`,
  `/app/src`, `/etc`, `/var`, `/var/log`; text files `README`, `config`, `main.js`, `hostname`,
  `app.log`, binary `logo.bin`, symlink `current -> /app`) for running and stopped containers.
- Phase 2–3 live Compose CLI output adds `BackendEvent::CommandOutput(CommandId, Vec<u8>)` (ordered
  raw stdout/stderr bytes sent via lossless `EventSink::send`), `StoreChange::CommandOutput(CommandId)`
  (coalesced per `CommandId` per batch), and per-command opt-in output inboxes
  `Store::{watch_command_output, take_command_output, forget_command_output}` (capped at 4 MiB).
  Local `dockyard_compose::runner::execute_streaming`, SSH `compose_ssh::compose`, Dockhand
  `compose_dockhand`, and `FakeBackend` stream Compose `Up` / `Recreate` / `Down` output bytes
  before `CommandDone`.
- Phase 2 Docker lifecycle events add `LifecycleKind` (`Oom`, `Die`, `Restart`, `#[serde(other)] Unknown`),
  `LifecycleEvent { at, kind, exit_code, detail }`, `BackendEvent::Lifecycle(ResourceId, LifecycleEvent)`
  (sent via lossless `EventSink::send`), `StoreChange::Lifecycle(ResourceId)`, `StoreConfig::lifecycle_cap`
  (default `128`), and `Store::lifecycle(&ResourceId) -> Vec<LifecycleEvent>`. `Store` clears retained
  events on removal and ignores late events while tombstoned. `DockerBackend` queries `/events` with
  a 10-minute bounded lookback (`since = connected_since - 600s`, skipping inventory refreshes for
  historical events before `connected_since`) and emits container `oom`/`die`/`restart` events with
  timestamps and exit codes.
- Phase 2 Docker diagnostics: `StatsSample::mem_bytes` now excludes inactive file cache
  (`inactive_file` on cgroup v2, `total_inactive_file` on v1), matching `docker stats`. Peaks
  and the Compose `mem_limit` check use this working set. Container details add
  `restart_count`, `restart_max_retries`, `exit_code`, `oom_killed`, `finished_at`,
  `state_error`, `health_status`, `health_failing_streak` and `health_last_output` (at most
  512 bytes).
- Phase 2–3 editable SSH Compose stacks add `WriteCompose(ComposeWrite)` (carrying `project`,
  `path`, `expected`, and `content`, with custom `Debug` redacting both YAML strings) and
  `RemoteCompose(ResourceId, RemoteComposeAction)` (`Up`, `Recreate(service)`, `Down`).
  `DockerBackend` serializes writes and Compose runs under a single-permit semaphore and answers
  every command with `CommandDone` (or `Disconnected` on drop). `WriteRequest` verifies `path`
  is in `compose_paths::discover`, enforces the 1 MiB limit, and either conflict-checks with POSIX
  `cksum` and atomically replaces the file via a fixed SSH `WRITE_SCRIPT` over stdin, or
  downloads, byte-compares, and uploads a single regular GNU tar member via Docker’s archive API
  for Dockhand `/app/data/stacks/` paths. `ComposeRequest` validates project/service names and
  `working_dir` (`compose_paths::discover_project`), then runs `docker compose` via a fixed SSH
  `COMPOSE_SCRIPT` or non-TTY Docker exec in Dockhand.
- Phase 2 SSH Compose previews add `ReadCompose(ResourceId)` for a Compose project and
  `ComposeFiles(CommandId, Vec<ComposeFile>)` before `CommandDone`. Each file carries its
  path and either UTF-8 source or an error. The store keeps a per-command Compose inbox keyed
  by `CommandId` (with additive `forget_compose(CommandId)`) and releases each response when
  consumed. `DockerBackend` runs concurrent `ReadCompose` tasks (bounded to 4 simultaneous reads)
  instead of superseding previous requests, so loading one SSH YAML tab does not interrupt another.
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
  - Added `Health::Completed`; `ExecOpts` carries an `ExecSessionId`.
  - Previously undefined types are now defined in `dockyard-core`: `StatsSample`, `LogLine`
    (`level` drives colour, optional `tag` overrides the label, e.g. `LOG`, `EXIT`), `ConnState`,
    `ExecOpts`, `LogOpts`, `ProjectRef`, `ManifestRef`, `BackendError`.
