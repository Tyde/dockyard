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

Standalone container settings are editable from Services and the Inspector. See
`crates/docker/src/container_edit.rs` for the replacement and recovery workflow.

The right panel includes an Assistant tab. Use --fake for offline investigation tests. See docs/UI-SPEC.md for model settings and evidence scope.
**Phase 2–3 is active. Focus on Docker and Compose usability. Kubernetes is deferred.**
The shell supports draggable tool window dividers and an integrated macOS title bar.
Tool tabs support direct drag to split, dock and float in independent windows.
Local and SSH file tabs support nested editor splits in both directions.
**M5 is in progress.** Local Dockerfiles now open from Stacks or Search Everywhere and support
conflict-checked Save (`Cmd/Ctrl+S`) in live mode. See `crates/ui/src/shell/dockerfile.rs` and
the shared `crates/core/src/tracked_file.rs`. Streaming image builds are next.
The latest completed milestone is **M4 workspace persistence, Settings & editor/observability upgrades**: `settings.json` persistence of window, panel, log and exec preferences (`crates/core/src/settings.rs`, `crates/ui/src/prefs.rs`), the Settings modal (`Cmd/Ctrl+,`, `crates/ui/src/settings_modal.rs`), Find & Replace (`crates/editor/src/find.rs`, `crates/ui/src/editor/find.rs`), the file switcher (`Ctrl+Tab` / `Cmd/Ctrl+E`, `crates/ui/src/switcher.rs`), inspector sparklines (`crates/ui/src/sparkline.rs`), and log search, time range and export plus the exec shell picker (`crates/ui/src/{logs,terminal}.rs`). This builds on **M3 full Docker resource lifecycle** (container pause/remove, image pull/run/untag, volume and network lifecycle with in-use guards, and the Disk usage & Prune modal in `crates/ui/src/{resources,image_actions,resource_forms,prune}.rs`), **active container vulnerability scanning** (the **Security** panel `Cmd/Ctrl+5`, `crates/security`, `FindingKind::Vulnerabilities`), the read-only Container `Files…` browser, the live Compose CLI output console, Phase 3 diagnostics, and Compose hover tooltips.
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
