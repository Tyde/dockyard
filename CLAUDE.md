# Dockyard

Native desktop IDE for Docker, Docker Compose and Kubernetes, written in Rust, with the look and
workflow of a JetBrains IDE (New UI, dark theme). Working name: **Dockyard**.

## Read these before larger tasks
- `docs/UI-SPEC.md`: every screen region, what it is for, the main user workflows, theme tokens
- `docs/ARCHITECTURE.md`: crates, data flow, backend libraries, the `core` contracts
- `docs/WORKPLAN.md`: phases, workstreams, current phase, risks, testing strategy
- `docs/SPIKE.md`: the Phase 0 GPUI vs iced spike (done: iced chosen)
- `design/mockup.html`: the reference screen (open it in a browser). Match it.

## Current phase

The right panel includes an Assistant tab. Use --fake for offline investigation tests. See docs/UI-SPEC.md for model settings and evidence scope.
**Phase 2–3 is active. Focus on Docker and Compose usability. Kubernetes is deferred.**
The shell supports draggable tool window dividers and an integrated macOS title bar.
Tool tabs support direct drag to split, dock and float in independent windows.
Local and SSH file tabs support nested editor splits in both directions.
The latest implementation milestone adds **active container vulnerability scanning and image update suggestions**: a dedicated **Security** bottom panel (`Cmd/Ctrl+5`, `crates/ui/src/security.rs`), Container Inspector Security card, Search Everywhere actions, and `FindingKind::Vulnerabilities` diagnostics (`crates/diagnostics/src/container.rs`), backed by `crates/security` (hybrid optional `trivy`/`grype`/`docker scout` CLI + built-in OSV.dev over read-only container OS packages and OCI SPDX SBOMs, with 15-minute per-digest caching, in-flight deduplication, `dockyard_compose::registry` tag recommendations, one-click `Apply in Compose` with undo, and offline `--fake` simulation) and additive core contracts `Command::InspectContainerPackages`, `BackendEvent::ContainerPackages`, `Store::{watch,take,forget}_container_packages`, and `crates/docker/src/container_packages.rs`. This builds on the read-only Container `Files…` browser: the inspector's secondary `Files…` button opens a JetBrains-New-UI-style modal (`crates/ui/src/files.rs`) with Up/Refresh breadcrumbs, dense entry list, capped 64 KiB text/binary preview, Copy and native-dialog Download…, keyboard navigation, full background pointer/shortcut capture, and close on disconnect/removal. It is backed by additive core commands `ListContainerDir` / `ReadContainerFile`, `ContainerFilesResponse` events (`ContainerListing` with optional `note`) and a per-command Store inbox (`fd9d6e3`); `crates/docker/src/container_files.rs` lists running-container directories through a bounded read-only `/bin/sh` exec (NUL-framed records, path strictly positional) to avoid Docker’s recursive archive download, falls back for stopped, paused/restarting, and shell-less containers to a bounded archive stream (6 s soft timeout, 16 MiB byte budget, early break on root entry cap) plus a read-only metadata-only fallback (`HEAD /archive`, `GET /json` mounts/workdir/volumes/entrypoint/cmd, `GET /changes` excluding deleted paths, and FHS probes) when large directories exceed the archive budget, and reads files through an incremental tar parser with path-safety checks and caps (2000 entries / 1 MiB listing strings, 4 MiB regular-file reads, 20 s timeout, 4 permits) without extracting or writing, while `FakeBackend` serves a deterministic virtual filesystem. The native-window visual verification pass across `--fake` and `ssh://rocky` has passed. This builds on the live streaming Compose CLI output console tab (`Compose · <project>` in `crates/ui/src/compose_output.rs`, backed by `BackendEvent::CommandOutput` across local Compose CLI, SSH/Dockhand remote Compose, and `FakeBackend`), multi-stack Compose hover tooltips and the Image Versions & Tags Overview panel (`crates/ui/src/editor/tags.rs`, opened via `Browse all N tags ↗` in the image hover tooltip)—alongside Phase 3 diagnostics rules (`crates/diagnostics/src/{compose,container}.rs`, `crates/compose/src/{model,lib}.rs`, `crates/ui/src/diagnostics.rs`) covering host-port collisions, unpinned `:latest` tags, stale local image drift (`FindingKind::StaleImage`), and missing health checks, JetBrains-style Compose hover tooltips (`F1` / `Ctrl+Q`), the single-row SSH tab bar, conflict-checked remote Compose Save/Up/Recreate/Down, live-vs-file diff, Services context menus, and Search Everywhere (`Cmd/Ctrl+K`), with single-click Compose container jumps to the definition line in Services.
See [the handoff](docs/WORKPLAN.md#session-handoff) for the next suggested work and known limits.
[Current UI behavior](docs/UI-SPEC.md#current-docker-ui) takes precedence over future mockup features.
Update this section and the work plan when a development step finishes.

Work locally and commit each completed step after verification. Delegate isolated implementation
and review to Luna when available. Ask about actual scope or contract decisions. Keep changes
to live hosts out of routine verification. Use fixtures and local stand-ins for writes and exec.
Treat remote YAML as sensitive and keep it out of logs, screenshots and commits.

## Ground rules
- Cargo workspace. Binary in `app/`, everything else in `crates/<name>`.
- Every crate depends on `core` contracts, never on another backend crate's internals.
- Changes to `core` types are **additive** (new variants/fields). Renaming or removing needs an
  explicit note in `docs/ARCHITECTURE.md` § Contract changes.
- UI code must run against `FakeBackend` (mockup fixture data) so no Docker/cluster is needed.
- Backends run on the tokio runtime, never on the UI thread. UI talks to them only through
  `Command` / `BackendEvent` channels and the store.
- Use the Docker Compose CLI for lifecycle operations. Use YAML mappings for editor navigation.
- The UI framework is wrapped by `crates/ui`. Keep iced imports and the application
  entry point in `crates/ui`. The binary calls `dockyard_ui`. Exception: `spikes/` (throwaway,
  standalone workspaces excluded from the root workspace; see `docs/SPIKE.md`).
- Packages are named `dockyard-<dir>` (a package named `core` breaks derive macros).
- Library versions in the docs were written in Dec 2026 and may be stale: check current
  versions (`cargo search`, docs.rs) before adding a dependency.

## Local verification

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build -p app --locked
```

With a trusted Docker host available, run the [integration checks](docs/WORKPLAN.md#testing).
GitHub Actions CI and release workflows run on `origin/main`.

## Running Dockyard
- `cargo run -p app` starts with the Docker backend. `cargo run -p app -- --fake` opens the fixture
- `cargo run -p app -- --host ssh://rocky` connects over OpenSSH on macOS and Linux.
  Use an existing trusted host with non-interactive authentication and remote Docker CLI access.
  `--host` cannot be combined with `--fake`. It overrides `DOCKER_HOST` and the Docker context. Compose uses the same destination.
- On SSH connections, select a Compose project, service or container to open its remote YAML
  in a preview tab that the next stack replaces; concurrent YAML fetches do not interrupt each
  other. Double-click the tab, choose Keep open, or edit the YAML to keep it open. Other
  selections leave the tabs alone. Choose Reload YAML to reload. Save (`Cmd/Ctrl+S` or toolbar
  Save) conflict-checks against the loaded baseline and writes atomically over SSH (or via the
  Docker archive API for Dockhand `/app/data/stacks/` stacks), then enables confirmed Up,
  `Recreate <service>` and Down on the remote host. Dockyard keeps remote YAML on a single tab
  row, showing `Live diff · N` and `▲ N` inline only when issues or drift exist. Pass `--compose`
  to use an explicit local file instead.
- Single-container Compose services use one tree row. Select it for the container inspector, or
  double-click a Compose project, service or container (or click "Show in Compose" in the
  inspector) to jump to its line in the open Compose tab. Expand a replicated service to inspect
  individual containers. Collapse or expand all projects from the Services header.
- Filter Services by name or status. Click a status bar count to cycle through matching
  containers and show their logs. On narrow windows, switch between the editor and inspector
  with the toolbar button.
- Select a container in Services for Start, Stop and Restart. Confirm the container and host in the inspector.
  Use `--fake` to simulate these actions.
- Select a running container and choose Exec shell to open an attached `/bin/sh` on that host.
  Click the terminal to type. Type `exit` to end the shell. Closing a tab drops the attachment.
  In `--fake`, type `help` for the simulated commands. No local processes are started by the simulation.
- Dockyard retries the same resolved Docker endpoint after connection or event-stream failure.
  Delays double from 1 second to 30 seconds. A reconnect loads fresh inventory, stats and log tails.
- Add `--compose PATH` to open a local UTF-8 Compose file. Use `--project-name NAME`
  to override the file's literal top-level name or its parent directory name.
- With `--compose`, Save (Cmd/Ctrl+S or toolbar Save) atomically writes edits back to disk after
  checking that the file did not change externally. Confirmed Up, `Recreate <service>` (for a
  selected service/container) and Down use the Docker Compose plugin and the saved file on disk.
  Lifecycle controls require a connected engine and a saved tab; Down requires the project name.
  Use `--fake` to keep edits in memory and simulate Up, Recreate and Down against `dev-stack`.
- In the embedded `--fake` example, Dockyard looks for `yaml-language-server` on PATH. Set `DOCKYARD_YAML_LANGUAGE_SERVER`
  to an executable or a server JS file to override it. The JS option uses an existing `node` executable.
  Editing and fixture diagnostics work without either tool. Dockyard installs nothing.
- `cargo test -p dockyard-editor --test yaml_server --locked -- --ignored` runs the optional
  smoke test with the external server and access to the public Compose schema.

## Style
- Errors: `thiserror` in libraries, `anyhow` only in `app`.
- Logging: `tracing`. No `println!` outside tests and examples.
- Tests next to code; backend integration tests behind the `integration` feature
  (need Docker / a kind cluster).
