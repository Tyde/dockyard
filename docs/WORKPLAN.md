# Work plan

## Session handoff

Standalone Docker containers support confirmed editing and expanded Inspector details.
For a demo, run an image in --fake, then choose Edit container… in Services.
Keep write verification on the local Engine API stand-in.

The Assistant shares the Inspector panel. The read-only Rig integration supports reviewed snapshots, streaming and cancellation. Recovery checks are manual snapshots. The Assistant renders Markdown and supports user-reviewed Compose field edits. Continuous recovery monitoring remains deferred.

The left panel, Inspector and bottom panel have draggable dividers with session-local sizing.
Individual tool tabs can float, dock at the sides or top, and split across the bottom.
The shell uses Iced's multi-window daemon and keeps tool data in a single workspace.
The macOS toolbar now includes the native window controls. The demo window was visually
checked on macOS and the UI tests cover drag events and sizing limits.
Local and SSH editor tabs support nested, resizable splits through the tab context menu
and drag-and-drop. A headless Iced test exercises both gestures and an SSH fixture tests
file selection and edit routing across stacks.

Phase 1 is complete. Phase 2 continues with Docker and Compose, and Phase 3 cross-workstream
features have started. Keep Kubernetes on hold.
Phase 3.5 M1 (in-app connection manager, atomic `connections.json`, auto-discovery, live hot-swap,
Production/Read-only flags) and M2 (runtime stack open/`RecentStacks`, local & SSH/Dockhand **New Stack**
wizard, sibling `.env`/override helpers, confirmed removal, `Pull`/`Start`/`Stop`/`Restart`/`Down --volumes`)
are implemented in the working tree (unit and HTTP stand-in tests passed; native-window visual verification pending).
GitHub Actions CI (`ci.yml`) and release (`release.yml`) workflows are active on `origin/main`.

- Start with [CLAUDE.md](../CLAUDE.md), the [current UI](UI-SPEC.md#current-docker-ui) and
  [architecture decisions](ARCHITECTURE.md#decision-log), including [contract changes](ARCHITECTURE.md#contract-changes).
- Run `cargo run -p app -- --fake` for development. The last visual pass used simulated projects
  at 1440×900 and 900×720. The additional crowded inventory was temporary.
- **Docker diagnostics and lifecycle events are complete.** Snapshot-based rules in `crates/diagnostics`
  cover OOM kills, SIGKILL without OOM, error exits, restart loops, exhausted retries, memory
  pressure against the configured limit and failing health checks. `BackendEvent::Lifecycle` adds
  timestamped Docker `oom`, `die` and `restart` events (with a 10-minute lookback on connect), so
  child-process OOM kills on running containers and rapid restart loops are detected immediately.
  The tree and inspector show them, and OOM or pressure cards link to the Compose `mem_limit` fix.
  The OOM editor warning clears once the file limit differs from the deployed one or once the
  container restarts after the event.
- **Problems tab is done.** The bottom panel switches between Logs, shell tabs and Problems.
  Problems lists container findings (errors first) and the open local Compose tab's issues
  with file and line. Rows select the container or jump to the issue. The Problems header does
  not list shell tabs; use Logs or the Terminal strip icon to return to a shell.
- **SSH YAML tabs & remote Compose workflow** follow the JetBrains preview-tab model on a
  single tab row: one preview tab, pinned tabs up to ten, staleness banners instead of closing.
  Editing any file auto-pins the tab; `Store` keeps a per-command Compose inbox (with concurrent
  backend reads) so loading one SSH YAML tab never interrupts another. Conflict-checked atomic
  Save (`Command::WriteCompose` via SSH `cksum` + temp-file rename or Dockhand archive upload)
  and confirmed remote `Up` / `Recreate <service>` / `Down` (`Command::RemoteCompose`) work
  against ordinary SSH hosts and Dockhand `/app/data/stacks/` containers. `Live diff · N` and
  `▲ N` appear inline on the single remote tab row only when drift or issues exist.
- **Local Compose workflow & bidirectional jump are complete.** Live `--compose` files support
  conflict-checked atomic Save (Cmd/Ctrl+S or toolbar Save, backed by `TrackedFile`) and confirmed
  single-service `Recreate <service>` (`docker compose up --detach <service>`). Clicking a Compose
  container or double-clicking a Compose project or service in Services (or clicking "Show in
  Compose" in the inspector) jumps straight to its line across local, demo and multi-file SSH
  Compose tabs.
- **Live-vs-file Compose diff and Services tree context menus are complete.** `crates/diagnostics::drift`
  compares `image`, `mem_limit`, `restart` and running short-syntax `ports` against deployed
  containers (skipping interpolation, non-comparable forms and ports on stopped containers),
  while `crates/compose` flags non-optional undeployed services and emits `DiffEntry` items,
  `Use deployed value` quick fixes and `N diff(s)` service inlays. The editor adds a `Live diff`
  tab view with grouped `- live` / `+ file` cards, line jumps and `Use deployed` revert;
  the inspector shows an "Unapplied Compose changes" card, and Search Everywhere adds
  `Toggle Live Diff`. Right-clicking resource rows in Services opens a clamped context menu
  whose destructive actions route through existing inspector/Compose confirmations.
- **Single-row SSH tab bar & Compose hover tooltips**:
  Remote YAML tabs keep a single row (`Live diff · N` and `▲ N` inline only when non-zero) with
  conflict-checked Save and confirmed `Up` / `Recreate` / `Down`. Hovering any Compose YAML key,
  value, or sequence item (or pressing `F1` / `Ctrl+Q` at the caret) opens a sticky JetBrains-style
  popup (`crates/editor/src/hover.rs`, `crates/compose/{spec,registry,hover}.rs`,
  `crates/ui/src/editor/hover.rs`) showing live Store state (networks, volumes, ports + collisions,
  memory/stats, healthchecks), Compose Spec documentation, cross-file jump links, overlapping
  diagnostics with quick fixes, and cached OCI/Docker Hub tag updates (offline simulated catalog in
  `--fake`).
- **Phase 3 diagnostics for port collisions, image tags and healthchecks are complete**:
  `crates/diagnostics/src/{compose,container}.rs`, `crates/compose/src/{model,lib}.rs`, and
  `crates/ui/src/diagnostics.rs` add intra-file and live-container host-port collision checks,
  unpinned `:latest` / implicit-latest image tag warnings, `FindingKind::StaleImage` warnings when
  a running container's digest differs from the local tag's current image, `depends_on`
  `service_healthy` validation with a one-click `Change condition to service_started` quick fix,
  and missing-healthcheck warnings for always-on (`always` / `unless-stopped`) published services.
- **Live Compose CLI output console is complete.** Running `Compose Up`, `Recreate <service>`, or
  `Down` (local `--compose`, SSH/Dockhand remote Compose, and `--fake`) streams stdout and stderr
  in real time via `BackendEvent::CommandOutput` into a `Compose · <project>` tab in the bottom
  panel (`crates/ui/src/compose_output.rs`), with ANSI/CR-aware formatting, status indicator,
  `Show logs` / `Copy` / `Clear` / `Following` controls, `Show output` banner action, Search
  Everywhere integration, and automatic reveal on failure.
- **Multi-stack Compose hover fixes & Image Versions & Tags Overview panel are complete**:
  Fixed multi-stack hover failures (`crates/ui/src/editor.rs`, `crates/ui/src/editor/overlay.rs`,
  `crates/ui/src/remote.rs`, `crates/ui/src/shell.rs`, `crates/compose/src/hover.rs`,
  `crates/editor/src/syntax.rs`) by keeping a stable 2-child `stack!` inside `Editor::view()`,
  keying `Overlay`'s cursor tracker by `(editor_id, version)`, dismissing/syncing scroll across stack
  switches, populating `project_name` on stacks without a top-level `name:`, replacing `.unwrap()`
  spec fallbacks, and falling back to deployed container images for interpolated `image:` refs.
  Added the modal Image Versions & Tags Overview panel (`crates/ui/src/editor/tags.rs`,
  `crates/compose/src/registry.rs`, `crates/editor/src/hover.rs`) opened via `Browse all N tags ↗`
  / `Browse tags…` in the image tooltip, with text/category/variant filters, major-track / Channels /
  Pre-release grouping, local Docker tag merging, `Refresh`, `Copy`, and one-click `Use` tag
  updates with undo.
- **Read-only Container `Files…` browser is complete.** The inspector's secondary `Files…` button
  opens a read-only modal browser (`crates/ui/src/files.rs`) for any connected container (including
  stopped ones), backed by additive core commands `ListContainerDir` / `ReadContainerFile`,
  `ContainerFilesResponse` events and a per-command Store inbox. `crates/docker/src/container_files.rs`
  lists running-container directories through a bounded read-only `/bin/sh` exec (path strictly
  positional, NUL-framed records) to avoid Docker’s recursive archive download on large trees such
  as `nginx-proxy-manager-app-1:/` (a ~1 GiB archive over SSH). Stopped, paused/restarting, and
  shell-less containers fall back to a bounded archive stream (6 s soft timeout, 16 MiB byte budget,
  early break on root entry cap) and, when a large directory exceeds that budget, switch to a
  read-only metadata-only fallback (`HEAD /containers/{id}/archive`, `GET /json` mounts/workdir/
  volumes/entrypoint/cmd, `GET /changes` excluding deleted paths, and standard FHS probes)
  returning a `ContainerListing.note` banner in the modal. File reads stream Docker’s archive
  endpoint through an incremental tar parser, with path-safety checks and caps (2000 entries /
  1 MiB listing strings, 4 MiB regular-file reads, 20 s timeout, 4 concurrent permits), never
  extracting or writing container files; `FakeBackend` provides a deterministic virtual filesystem.
  The JetBrains-New-UI-style overlay has Up/Refresh/×, breadcrumbs, a dense entry list with
  truncation/note/error/empty states, text/binary preview capped at 64 KiB, Copy and native-dialog
  Download… with sanitized filenames, keyboard navigation, full background pointer and shortcut
  capture, and closes on disconnect/container removal.
- **Native-window visual verification pass (1) passed** on `--fake` and `ssh://rocky` across Search
  Everywhere, Live diff, Services tree context menus, single-row remote YAML tab bar, concurrent
  fetches, zerolog/Pino/Postgres log colours, quieted old exits, jump-to-definition, Compose hover
  tooltips & Image Versions/Tags modal, Phase 3 diagnostics, Compose output console, and the Files
  modal/save dialog.
- **Container, stack, service & image vulnerability scanner & update suggestions are complete.** Added
  `crates/security` (`dockyard-security`), additive `core::security` + `InspectContainerPackages`
  contracts, read-only `crates/docker/src/container_packages.rs` (OS release + APK/DPKG/RPM),
  `FindingKind::Vulnerabilities` diagnostics, the **Security** bottom panel tab (`Cmd/Ctrl+5`),
  selective scan triggers (`Container` running/stopped, `ComposeService`, `ComposeProject`, `Image`)
  via tree context menu, Inspector Security cards, Search Everywhere quick actions, and Security
  toolbar/empty state, one-click `Apply in Compose` with undo, and offline `--fake` simulation
  (`FakeScanner`). Covered by unit tests, Docker archive HTTP stand-in test, and end-to-end
  `Shell` tests; native-window visual verification pending.
- **Full Docker resource lifecycle (M3) is implemented.** Containers can be paused, unpaused and
  removed (force and volumes options). Images can be pulled by ref with streamed progress, untagged,
  removed, or run through a "Run container from image…" modal, and copied as a Compose service.
  Volumes and networks can be created, removed, and connected or disconnected. A Disk usage & Prune
  modal shows `System df` categories and prunes selected classes. Entry points: the inspector
  actions, the right-click context menus, the panel-header `+` buttons, Search Everywhere, and the
  Disk usage & Prune modal. Safety rules: mutating actions are disabled on read-only connections,
  Production removals and any prune on Production need typed confirmations, volumes are unchecked
  by default in prune and a volume prune requires typing `prune`, predefined networks (`bridge`,
  `host`, `none`) cannot be removed, and volume and network removal is refused while containers use
  them. Removing an image that stopped containers use requires force. Pulls are
  anonymous. Output runs in `Docker · pull <ref>`, `Docker · run <image>` or `Docker · prune` tabs.
  Covered by unit, HTTP stand-in and Shell tests; native-window visual verification pending.
- **Workspace persistence, Settings, editor & observability upgrades (M4) are implemented.**
  `settings.json` persists window size and position, panel visibility and sizes, log wrap,
  timestamps and tail, the default exec shell and user, and editor and safety preferences. A
  Settings modal (`Cmd/Ctrl+,`, toolbar gear, Search Everywhere) edits them, and Find & Replace
  (`Cmd/Ctrl+F` / `Cmd/Ctrl+H`) and the `Ctrl+Tab` / `Cmd/Ctrl+E` switcher cover the editor. The
  Container inspector shows CPU/memory sparklines. The log toolbar adds search with regex and
  "Only matches", a time range and Export…, and the Exec picker offers `/bin/sh`, `/bin/bash`,
  `/bin/ash`, Custom… and a user. Covered by unit and Shell tests; native-window visual verification
  pending.
- **M5 has started with local Dockerfile editing.** Open a Dockerfile from Stacks or Search
  Everywhere, edit alongside local Compose files, and save with conflict detection. See
  `crates/ui/src/shell/dockerfile.rs` and `crates/core/src/tracked_file.rs`. The next implementation
  step is streaming image builds, then image tag/push and private registry integration.
  Native-window checks remain pending for M1–M4, Security and the Dockerfile picker, including
  live host switching. Phase 4 hardening and Kubernetes follow Docker and Compose work.
- **Polish after a real-host review (2026-12-12 & 2026-12-15)**: log levels are detected from text, old
  exits no longer fill the inspector, and remote YAML uses one tab row. On 2026-12-15 Rocky was
  reachable and verified read-only (`integration`, `compose_files`, sample log prefixes and old
  exited containers); zerolog 3-letter (`INF`/`WRN`/…) and Pino numeric (`"level":30`/…) log
  levels observed there were added to `crates/docker`. `--fake` shifts fixture start, finish and
  lifecycle times to launch time so demo exits stay recent.
- **Current limits** — no saving in `--fake`/demo mode, image build or push, registry auth (image
  pulls are anonymous), or Kubernetes backend. Settings soft wrap is stored but not yet applied
  to the editor, log search is not opened by `Cmd/Ctrl+F`, and `window.maximized` is not tracked.
  The container file browser is read-only and bounded (no writes, extraction or search;
  directories return immediate children only). Running containers list via a fixed `/bin/sh` exec;
  stopped, paused/restarting, and shell-less containers use bounded archive streaming (6 s / 16 MiB)
  with a partial metadata-only fallback (`HEAD /archive` + inspect/changes + FHS probes) for very
  large directories (which only discovers known/changed/FHS top-level entries rather than arbitrary
  unindexed paths). Both local `--compose` files and SSH Compose stacks support
  conflict-checked Save and confirmed Up / Recreate / Down (with local `--compose` able to target
  a remote Engine). Exec opens a real shell immediately on a live container.
- The native-window visual pass has been completed; lifecycle writes, remote Compose saves/applies,
  and interactive exec remain exercised in simulation and local stand-ins, while opt-in live tests
  cover read-only `integration`, `compose_files`, and `container_files` suites.

## Phase 0: contracts + framework spike (1–2 weeks)
- [x] Cargo workspace with empty crates (see ARCHITECTURE.md § Workspace layout)
- [x] `core`: ids, kinds, health, `BackendEvent`, `Command`, `Backend` trait, store API
- [x] `core`: `FakeBackend` + `fixtures/mockup.json` reproducing the mockup data
- [x] `ui`: theme tokens from UI-SPEC.md (framework-neutral, contrast test; see SPIKE.md step 1)
- [x] Framework spike: GPUI vs iced on tree (2k nodes), logs (200k lines), editor (5k-line YAML).
      Plan, layout, metrics and targets: `docs/SPIKE.md`
- [x] Record decision + numbers (iced) in ARCHITECTURE.md § Decision log
- [x] CI: build, test, clippy, fmt on Linux/macOS/Windows (GitHub Actions CI & release workflows active on `origin/main`)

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
- [x] Docker diagnostics for OOM kills, restart loops, memory pressure and failing health checks
      with tree labels, inspector cards and a link to the Compose `mem_limit` fix. Verified on
      FakeBackend at 1440×900 and 900×720. The read-only Rocky suite checks the new fields.
- [x] Problems tab in the bottom panel with a strip icon, counts, container findings and
      Compose issues. Verified on FakeBackend at 1440×900 and 900×720.
- [x] SSH Compose previews keep tabs open: a replaceable preview tab, Keep open or double-click
      to pin, close buttons and stale banners. Verified read-only against Rocky.
- [x] Timestamped Docker `oom`/`die`/`restart` lifecycle events (`BackendEvent::Lifecycle`) with
      10-minute lookback, child-process OOM findings and immediate restart-loop detection.
- [x] Conflict-checked atomic Save (Cmd/Ctrl+S) and confirmed single-service `Recreate` for
      local `--compose` files, completing the OOM → `mem_limit` fix → save → recreate flow.
- [x] Bidirectional Compose jump-to-definition from Services container click or project/service
      double-click and inspector "Show in Compose" across local, demo and multi-file SSH Compose
      preview tabs.
- [x] Search Everywhere palette (Cmd/Ctrl+K) over problems, resources, editor tabs and context
      actions; Cmd/Ctrl+1/4/6/7 panel shortcuts, tree status chips and keyboard navigation,
      log level filter and line copy, copyable inspector fields and shared button styles.
      Covered by unit tests and a native-window visual pass.
- [x] Read-only Container `Files…` browser: inspector modal with breadcrumbs/Up/Refresh, dense
      entry list, text/binary preview, Copy and native Download…, keyboard navigation and full
      background capture; additive core contract, bounded read-only exec directory listing for
      running containers, bounded archive streaming (6 s / 16 MiB) with read-only metadata-only
      fallback (`HEAD /archive`, inspect/changes, FHS probes) for large stopped/shell-less
      directories, incremental tar file reads, path-safety and size caps, and deterministic
      FakeBackend filesystem. Covered by unit tests, HTTP stand-in tests, opt-in `container_files`
      integration test, and native-window visual pass.

## Phase 3: features that cross workstreams
Inline status, diagnostics with quick fixes, live-vs-file diff, jump to definition. Each is a
joint ticket with one named owner.

- [x] Live-vs-file Compose diff (`dockyard-diagnostics::drift`, `dockyard-editor::DiffEntry`,
      `dockyard-compose` inlay/diagnostic providers, editor `Live diff` view with `Use deployed`
      `Use deployed value` revert, inspector unapplied-changes card, and Search Everywhere toggle).
      Covered by unit tests and a native-window visual pass.
- [x] Services tree right-click context menus (`crates/ui/src/menu.rs` + `tree.rs` + `shell.rs`)
      mirroring inspector and Compose actions with confirmation routing and keyboard navigation.
      Covered by unit tests and a native-window visual pass.
- [x] Single-row SSH tab bar fix (`Live diff · N` and `▲ N` inline only when non-zero) plus
      editable remote SSH Compose stacks (`Command::WriteCompose` and `Command::RemoteCompose`
      over SSH and Dockhand archive/exec) with auto-pin on edit, conflict-checked Save, and
      confirmed Up / Recreate / Down. Covered by unit/stand-in tests and a native-window visual pass.
- [x] JetBrains-style Compose hover tooltips & `F1` / `Ctrl+Q` Quick Documentation
      (`crates/editor/src/hover.rs`, `crates/compose/{spec,registry,hover}.rs`,
      `crates/ui/src/editor/hover.rs`) combining live Store state, Compose Spec docs, cross-file
      links, overlapping diagnostics with quick fixes, and cached OCI/Docker Hub tag lookup.
      Covered by unit tests and a native-window visual pass.
- [x] Phase 3 Compose & container diagnostics rules (`crates/diagnostics/src/{compose,container}.rs`,
      `crates/compose/src/{model,lib}.rs`, `crates/ui/src/diagnostics.rs`) covering intra-file and
      live host-port collisions, unpinned `:latest` / implicit-latest tags, `FindingKind::StaleImage`
      local tag drift, and missing health checks (broken `depends_on` `service_healthy` with
      `service_started` quick fix, plus always-on published services). Covered by unit tests and
      a native-window visual pass.
- [x] Multi-stack Compose hover fixes (`crates/ui/src/{editor,remote,shell}.rs`,
      `crates/ui/src/editor/overlay.rs`, `crates/compose/src/hover.rs`,
      `crates/editor/src/syntax.rs`) and modal Image Versions & Tags Overview panel
      (`crates/ui/src/editor/tags.rs`, `crates/compose/src/registry.rs`, `crates/editor/src/hover.rs`)
      with search/category/variant filters, major-track grouping, local Docker tag merge,
      `Refresh`, `Copy`, and one-click `Use` tag updates with undo. Covered by unit tests and a
      native-window visual pass.

## Phase 3.5: Docker & Compose feature completeness

Make Dockyard self-contained for everyday Docker and Compose workflows without relying on CLI flags
(`--host`, `--compose`) or dropping to a terminal for routine operations. Keep `core` changes
additive and exercise each milestone on `FakeBackend` and local stand-ins before live hosts.

### M1: In-app connection manager & live host switching
- [x] Saved connection registry persisted in the OS config dir (`connections.json`, atomic write, no
      stored passwords/secrets), supporting local socket/pipe, SSH (`ssh://[user@]host[:port]`) and
      auto-discovery of Docker CLI contexts and `~/.ssh/config` aliases.
- [x] Per-connection metadata: display name, optional **Production** flag (tinted toolbar + stricter
      confirmations), optional **Read-only** mode lock, and optional remote stacks root directory.
- [x] Clickable toolbar connection switcher dropdown, **Manage Connections…** modal (add/edit/delete/
      test connection with actionable SSH/socket diagnostics), and Search Everywhere switching.
- [x] Live backend hot-swap inside `app` (cleanly abort old backend + log follower, clear `Store`,
      close open modals/terminals, guard unsaved editor buffers, reconnect without restarting the app)
      plus remembering the last-used connection (CLI `--host` / `--fake` still overrides). Covered by
      unit and HTTP stand-in tests; native-window visual verification pending.

### M2: Stack creation & local/remote Compose management
- [x] Open local Compose file/folder at runtime via native file dialog (`Cmd/Ctrl+O`) plus a Recent
      Stacks list (`recent_stacks.json`), removing the `--compose` CLI requirement.
- [x] **New Stack** wizard modal for both local directories and remote SSH / Dockhand hosts
      (validated project name, target path, starter templates or paste/import, optional `.env`),
      backed by an additive create-if-not-exists remote command that never overwrites existing stacks.
- [x] Stack file helpers: create/edit sibling `.env` and override files, and confirmed stack removal
      (optional `docker compose down`, tracked/discovered file removal, `rmdir` when empty).
- [x] Additional Compose lifecycle actions routed through the live Compose output console:
      `Compose Pull`, `Start` / `Stop` / `Restart` stack, and opt-in `Down --volumes` (unchecked by
      default with typed confirmation). Covered by unit and HTTP stand-in tests; native-window visual
      verification pending.

### M3: Full Docker resource lifecycle (Containers, Images, Volumes, Networks & Prune)
- [x] Wire `Command::Remove` (plus force/volumes options where appropriate) and `Pause` / `Unpause`
      in `DockerBackend` and `FakeBackend` with inspector + right-click context menu parity and
      confirmation dialogs.
- [x] Images: Pull image by ref with streaming progress, Remove/Untag image, "Run container from
      image…" quick dialog (name, ports, env, volumes, restart policy), and "Copy as Compose service".
- [x] Volumes & Networks: Create and Remove volumes/networks, connect/disconnect containers on a
      network, and guard removals when a resource is in use.
- [x] Disk usage & granular **Prune** modal (`System df` breakdown for stopped containers, unused
      images, build cache, unused volumes, and unused networks, with checkboxes and confirmation).
      Covered by unit, HTTP stand-in and Shell tests; native-window visual verification pending.

### M4: Workspace persistence, Settings modal & editor/observability upgrades
- [x] Persist workspace layout and preferences (`settings.json`: window size/position, panel
      visibility/widths, recent stacks, log wrap/timestamps/tail, default exec shell).
      Implemented in `crates/core/src/settings.rs` with atomic load/save and clamping; the shell
      restores and saves window placement, panel visibility and sizes, log tail and the default exec
      shell, debounced and on close. Recent stacks stay in `recent_stacks.json`, and
      `window.maximized` is not tracked. Covered by unit tests; native-window visual verification pending.
- [x] **Settings** modal (`Cmd/Ctrl+,` + toolbar gear icon, and Search Everywhere) covering General,
      Connections, Editor (indent, YAML LSP, registry lookups), Safety/Production rules and Assistant.
      Log wrap and timestamp toggles, the YAML LSP and registry gates, indent width and Production
      typed-confirmation rules apply live. Soft wrap is stored only and is not yet applied to the
      editor. Covered by unit tests; native-window visual verification pending.
- [x] Editor Find & Replace (`Cmd/Ctrl+F`, `Cmd/Ctrl+H`, and `Cmd+R` on macOS only) with case,
      whole-word and regex modes, match highlighting, Replace and Replace All as a single undo step
      (capture groups expand). `crates/editor/src/find.rs` is pure and unit-tested. Multi-file
      project/stack switcher (`Ctrl+Tab` or `Cmd/Ctrl+E`, `crates/ui/src/switcher.rs`) cycles open
      tabs, then recent stacks; stack siblings appear only when they were opened as tabs. Covered by
      unit and Shell tests; native-window visual verification pending.
- [x] Observability polish: compact CPU/memory sparklines in the Container inspector
      (`crates/ui/src/sparkline.rs`) using the Store's existing stats ring. Log search with regex
      and an "Only matches" filter, a time-range picker (5 min to 24 h) and Export… to file are in
      the log toolbar; Cmd/Ctrl+F does not open log search yet. Exec picker offers `/bin/sh`,
      `/bin/bash`, `/bin/ash`, Custom… (command line and optional user, via the additive
      `ExecOpts.user`) and the configured default. The context-menu Exec uses the default shell.
      Covered by unit tests; native-window visual verification pending.

### M5: Dockerfile editing, image builds & registry auth
- [x] Open, edit and close local Dockerfiles, with atomic, conflict-checked Save. Tests cover
      repeated saves, conflicts, duplicate opens, close confirmation, save targets across tabs,
      and in-memory edits in `--fake`. Native-window verification pending.
- [ ] Streaming `docker build` runner wired into the bottom output console (▶ gutter / toolbar build,
      tag selection, build args), plus Image tag & push actions from the inspector.
- [ ] Private registry credential integration (`~/.docker/config.json` / credential helpers) for the
      Image hover & Tags Overview panel.

## Phase 4: hardening
Large clusters, slow connections, credential plugins, Windows pipes, Podman, accessibility,
performance budgets, packaging, signing, auto-update.

## Workstreams

These are long-term responsibilities. The checked milestones above record delivery.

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

Run the [workspace checks](../CLAUDE.md#local-verification) from the repository root.
For Docker tests without a live Engine, use local HTTP stand-ins and the Unix SSH replay.

```sh
cargo test -p dockyard-docker --features integration --locked --test replay --test lifecycle --test exec
sh crates/docker/tests/ssh-replay.sh
```

For a live Engine, run `cargo test -p dockyard-docker --features integration --locked` with
the intended Docker environment. The trusted SSH alias `rocky` has been used for read-only tests.

```sh
DOCKER_HOST=ssh://rocky cargo test -p dockyard-docker --features integration --locked
```

The Compose file test returns early unless `DOCKYARD_TEST_COMPOSE_PROJECTS` lists deployed
project names separated by commas. To repeat the earlier Rocky check, verify the names first.

```sh
DOCKER_HOST=ssh://rocky DOCKYARD_TEST_COMPOSE_PROJECTS=immich,infisical,nginx-proxy-manager \
  cargo test -p dockyard-docker --features integration --locked --test compose_files
```

The Container Files integration test returns early unless `DOCKYARD_TEST_CONTAINER_FILES=1` or
`DOCKYARD_TEST_FILE_CONTAINERS=<comma-separated names>` is set, and runs read-only directory
listings and `/etc/hostname` reads across running and stopped containers.

```sh
DOCKER_HOST=ssh://rocky DOCKYARD_TEST_CONTAINER_FILES=1 \
  cargo test -p dockyard-docker --features integration --locked --test container_files
```

UI verification currently uses Rust tests and manual native-window checks. In `--fake`, select
the exited count, check Redis and its logs, filter Services, collapse and expand projects,
and resize the window. Automated screenshot tests, Docker-in-Docker CI and kind remain future work.

## Risks
- **Editor scope** covers local Dockerfiles and Compose files, including SSH Compose saves.
  Kubernetes manifest editing and saving remain deferred.
- **Framework**: iced 0.14 is pre-1.0; pin the version, keep the `ui` wrapper thin. No
  screen-reader support yet (no accesskit integration): track upstream, needed by Phase 4.
- **Startup**: the iced spike missed the 500 ms startup target on the tree screen (674 ms).
- **Contract drift**: `core` changes are additive; anything else is logged in ARCHITECTURE.md.
- **Docker connectivity** varies by OS. Windows pipes and Podman still need verification.
- **Kubernetes auth**: test kind plus at least one real cloud cluster with a credential plugin.
