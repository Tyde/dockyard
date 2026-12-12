# Work plan

Split along the boundaries where work can run in parallel: agree the `core` contracts first, then
each workstream owns its own crates. The UI is built against `FakeBackend` before any real
backend exists.

## Phase 0: contracts + framework spike (1–2 weeks)
- [x] Cargo workspace with empty crates (see ARCHITECTURE.md § Workspace layout)
- [x] `core`: ids, kinds, health, `BackendEvent`, `Command`, `Backend` trait, store API
- [x] `core`: `FakeBackend` + `fixtures/mockup.json` reproducing the mockup data
- [x] `ui`: theme tokens from UI-SPEC.md (framework-neutral, contrast test; see SPIKE.md step 1)
- [x] Framework spike: GPUI vs iced on tree (2k nodes), logs (200k lines), editor (5k-line YAML).
      Plan, layout, metrics and targets: `docs/SPIKE.md`
- [x] Record decision + numbers (iced) in ARCHITECTURE.md § Decision log
- [ ] CI: build, test, clippy, fmt on Linux/macOS/Windows (workflow written, not yet run on GitHub)

## Phase 1: one thin feature end to end (~4 weeks)
Docker, read-only, through every layer: `docker` → store → tree → inspector → logs.
Proves the threading model, the store and the framework under real load.
- [x] Native iced shell, Services tree, inspector, combined logs and status bar on FakeBackend
- [x] Store indexes and incremental log reads
- [x] Read-only Docker backend, event stream, stats, log commands and tests
- [x] Default Docker wiring and disconnected window (`--fake` selects the fixture)

Phase 1 implementation is complete. The local API replay passed. The live integration test also passed against Docker Engine 29.9.2 through a temporary SSH-forwarded Unix socket.

## Phase 2: Docker usability first

Focus on everyday Docker and Compose workflows. Defer Kubernetes until the Docker app is usable.
The other workstreams below remain longer-term goals.

Compose on top of Docker + editor hooks; Kubernetes plugs into existing tree/inspector with new
kinds only; exec terminals. Nobody edits another workstream's crate, only the contracts.

- [x] Editor foundation on FakeBackend with in-memory YAML and Dockerfile tabs, tree-sitter
      highlighting, Ropey history and YAML breadcrumbs
- [x] Editor extension hooks for gutter icons, inlays, diagnostics and quick fixes, exercised
      on the FakeBackend Compose example with read-only service selection and an in-memory fix
- [x] Optional external YAML language server for validation and completion in the Compose
      example. Verified against an installed server and with an in-memory protocol peer.
- [x] Open a local Compose file in memory on FakeBackend or live Docker. Match project and
      service keys to the label-derived tree for status, inspector navigation and log filtering.
- [x] Compose CLI worker for confirmed project Up and Down, with typed Down confirmation,
      endpoint and file checks, FakeBackend simulation and project log selection after Up.
      Tested with a stand-in CLI. Live lifecycle operations have not been exercised.
- [x] Direct SSH Docker connections on Unix with `--host`, `DOCKER_HOST` or Docker context,
      strict host-key checking and a local SSH transport replay
- [x] Verify direct SSH against Docker Engine 29.9.2 on rocky with the read-only integration suite.
- [x] Automatically reconnect to the same Docker endpoint after startup or event stream failure.
      Clear stale resources, reload inventory and resume stats and log tails. Exercise connection
      loss and recovery with a local Engine API replay.
- [x] Start, stop and restart individual Docker containers from the inspector with confirmation,
      pending state and error feedback. Exercise writes on FakeBackend and a local Engine API
      stand-in. The live Docker suite remains read-only.
- [x] Docker exec terminals with per-shell tabs, interactive TTY input, ANSI output, scrollback,
      resizing and session cleanup. Verified with the simulated shell and a local upgraded HTTP
      connection. No exec commands were run on the live host.
- [x] Discover Compose files on SSH hosts and show read-only YAML tabs, linked services and
      individual file errors. Verified all three running Rocky stacks through Dockhand’s
      Docker archive endpoint. Explicit local Compose files keep their own workspace.
- [x] Docker usability pass with Services filtering, clickable status counts and inspector
      navigation, compact editor and inspector switching, remote YAML reload and log controls.
- [x] Compact the Docker tree to one row per single-container service, retain replica navigation,
      distinguish hosts and projects, and show published ports and failure states.

## Phase 3: features that cross workstreams
Inline status, diagnostics with quick fixes, live-vs-file diff, jump to definition. Each is a
joint ticket with one named owner.

## Phase 4: hardening
Large clusters, slow connections, credential plugins, Windows pipes, Podman, accessibility,
performance budgets, packaging, signing, auto-update.

## Workstreams

| # | Workstream | Crates | Delivers | Needs |
|---|---|---|---|---|
| A | App shell + UI kit | `app`, `ui` | window, dockable panels with saved layout, action registry + keymap, search, notifications, status bar, tree, tabs, inspector layout | core, theme |
| B | Editor | `editor` | buffer, highlighting, scrolling, LSP client, hooks: gutter icons, inlays, diagnostics, quick fixes, breadcrumbs | A's kit |
| C | Docker backend | `docker` | connection (socket/pipe/SSH/Podman), list resources, events, stats, logs, exec | core |
| D | Compose | `compose` | parse with positions, project model, label matching, `docker compose` runner, gutter/inlay providers | core, C, B hooks |
| E | Kubernetes backend | `k8s` | kubeconfig/contexts, watchers, logs incl. previous run, exec, apply/scale/rollout, diff data | core |
| F | Terminal + log views | `terminal`, log view in `ui` | terminal widget, PTY/exec adapter, capped log buffer, virtualized view, filters + chips | A's kit, core |
| G | Diagnostics | `diagnostics` | rules over file + live state (mem limit vs peak, tag drift, missing probes), quick fixes | core, B hooks, C/E stats |
| H | Infra / QA / release | CI, fixtures | DinD + kind in CI, recorded fixtures, screenshot tests, builds per OS, signing, auto-update | — |

Order when working alone: A (shell) → C → F (logs) → B → D → F (Docker exec) → G (Docker diagnostics) → E (deferred), always against FakeBackend
first.

## Testing
- C, E: recorded event fixtures + integration tests on Docker-in-Docker and kind (`integration`
  feature).
- A, B, F: screenshot tests driven by FakeBackend.
- D, G: plain unit tests (YAML in, results out).

## Risks
- **Critical path is editor + UI framework.** Start B on day one; YAML and Dockerfile only at first.
- **Framework**: iced 0.14 is pre-1.0; pin the version, keep the `ui` wrapper thin. No
  screen-reader support yet (no accesskit integration): track upstream, needed by Phase 4.
- **Startup**: the iced spike missed the 500 ms startup target on the tree screen (674 ms).
- **Contract drift**: `core` changes are additive; anything else is logged in ARCHITECTURE.md.
- **Docker connectivity** differs per OS: test socket, pipe, Podman, SSH from Phase 1.
- **Kubernetes auth**: test kind plus at least one real cloud cluster with a credential plugin.
