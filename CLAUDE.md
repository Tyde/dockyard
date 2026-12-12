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
**Phase 2, Compact Docker Services tree, responsive panels and read-only remote Compose previews.** Keep Kubernetes on hold until the Docker workflow is usable. Local Compose files link to service status, the inspector and logs on either backend. The FakeBackend editor supports YAML and Dockerfile tabs, syntax highlighting, undo/redo and YAML breadcrumbs. The Compose example has service navigation, inline status and an undoable memory-limit fix. An optional external YAML language server provides validation and completion. Edits stay in memory. Live changes require confirmation for container Start, Stop and Restart or Compose Up and Down.
Update this line when the phase changes.

## Ground rules
- Cargo workspace. Binary in `app/`, everything else in `crates/<name>`.
- Every crate depends on `core` contracts, never on another backend crate's internals.
- Changes to `core` types are **additive** (new variants/fields). Renaming or removing needs an
  explicit note in `docs/ARCHITECTURE.md` § Contract changes.
- UI code must run against `FakeBackend` (mockup fixture data) so no Docker/cluster is needed.
- Backends run on the tokio runtime, never on the UI thread. UI talks to them only through
  `Command` / `BackendEvent` channels and the store.
- Do not reimplement Docker Compose: shell out to `docker compose` and read its JSON output.
- The UI framework is wrapped by `crates/ui`. App code should not import the framework directly
  outside `ui` and `app`, so a framework swap stays contained. Exception: `spikes/` (throwaway,
  standalone workspaces excluded from the root workspace; see `docs/SPIKE.md`).
- Packages are named `dockyard-<dir>` (a package named `core` breaks derive macros).
- Library versions in the docs were written in Dec 2026 and may be stale: check current
  versions (`cargo search`, docs.rs) before adding a dependency.

## Commands
- `cargo build` / `cargo test --workspace`
- `cargo clippy --workspace -- -D warnings` and `cargo fmt --all` before every commit
- `cargo run -p app` starts with the Docker backend. `cargo run -p app -- --fake` opens the fixture
- `cargo run -p app -- --host ssh://rocky` connects over OpenSSH on macOS and Linux.
  Use an existing trusted host with non-interactive authentication and remote Docker CLI access.
  `--host` overrides `DOCKER_HOST` and the Docker context. Compose uses the same destination.
- On SSH connections, select a Compose project, service or container to view its remote YAML.
  Choose Reload YAML or select the project again to reload. Dockyard can read host files via SSH and Dockhand stack
  files via the Docker archive API. Pass `--compose` to use an explicit local file instead.
- Single-container Compose services use one tree row. Select it for the container inspector.
  Expand a replicated service to inspect individual containers. Collapse or expand all projects
  from the Services header.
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
- `sh crates/docker/tests/ssh-replay.sh` tests the SSH transport with a local stand-in.
- `cargo test -p dockyard-docker --features integration` includes the live Docker suite. Add `--test replay` for the local API replay alone.
- Add `--compose PATH` to open a local UTF-8 Compose file in memory. Use `--project-name NAME`
  to override the file's literal top-level name or its parent directory name.
- With `--compose`, confirmed Up and Down use the Docker Compose plugin and the file on disk.
  The controls require a connected engine and an unmodified tab. Down requires the project name.
  Use `--fake` to simulate both actions against the embedded dev-stack project without Docker.
- In the embedded `--fake` example, Dockyard looks for `yaml-language-server` on PATH. Set `DOCKYARD_YAML_LANGUAGE_SERVER`
  to an executable or a server JS file to override it. The JS option uses an existing `node` executable.
  Editing and fixture diagnostics work without either tool. Dockyard installs nothing.
- `cargo test -p dockyard-editor --test yaml_server --locked -- --ignored` runs the optional
  smoke test with the external server and access to the public Compose schema.
- No git remote yet: work and verify locally, CI is not running.

## Style
- Errors: `thiserror` in libraries, `anyhow` only in `app`.
- Logging: `tracing`. No `println!` outside tests and examples.
- Tests next to code; backend integration tests behind the `integration` feature
  (need Docker / a kind cluster).
