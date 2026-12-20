# UI spec

Reference: `design/mockup.html` (1440×900, dark theme). Style: JetBrains New UI conventions,
but with Dockyard's own name and icon. Do not use JetBrains logos or trademarks.

## Current Docker UI

### Assistant

Stack and service Inspectors and Services context menus offer **Investigate in Assistant**. The scope includes up to 11 descendant containers, most severe first. Select a log line and click **Explain** to include that exact retained line with its container, even after newer lines arrive. Problems rows open their specific finding through **Investigate**. Compose diagnostic popups and the editor warning strip also offer **Explain**. When a diagnostic resolves to a service, Assistant shows its line and selected fields from the current editor buffer, including unsaved edits. Matching runtime evidence comes from the mapped service. Unmatched diagnostics use filtered text alone. In Files, **Attach to Assistant** starts a review of a bounded directory listing or text preview. Inspect attachments for sensitive data before sending.

Answers support headings, lists, emphasis, inline code, numbered source links and fenced code. **Review change** previews changes to healthcheck, restart and mem_limit for the diagnosed service. **Apply in editor** requires the original document to remain active, writable and unchanged. The edit is undoable and does not save or deploy.

Choose **Investigate** on a container finding or **Open Assistant** in Search Everywhere. The Assistant shares the Inspector divider and editor tab styling. Review the expandable source list and choose whether to include related containers or recent logs. Filtering may miss secrets. Approval covers this fixed snapshot and follow-ups. Recheck recovery collects a new snapshot for review. Choose New to change targets.

Use Settings to set an OpenAI-compatible base URL (including /v1 where required), model and optional API key. Model discovery queries /models. Test connection sends a small prompt. Save stores the endpoint and model in assistant.json. Keys use Keychain on macOS and remain in memory elsewhere. DOCKYARD_AI_BASE_URL, DOCKYARD_AI_MODEL and DOCKYARD_AI_API_KEY supply launch settings. Fake mode runs locally without a provider.

The sections below this summary describe the target design. Use the Phase 2 checklist in
[WORKPLAN.md](WORKPLAN.md#phase-2-docker-usability-first) for implementation status.

- Drag the divider beside the left panel, beside the Inspector or above the bottom panel
  to resize it. Hovering highlights the divider and changes the cursor. Panel sizes are
  remembered for the session and constrained by the available window space. In compact
  mode the Inspector shares the editor area and has no separate divider.
- Drag a Logs, Security, Problems, Host Terminal, Compose output or terminal tab by its name.
  Drop on the left, right or top edge to dock it. Drop on either half of the bottom
  panel to split it beside the other tools. To undo a split, drag its tab anywhere
  onto the pane containing the main tab group or onto the bottom tab strip.
  Drag outside the window to float the tab, or right-click the tab for placement actions.
  Escape cancels the drag. Closing a floating window restores its previous position
  when available. Moving a tool to an occupied edge returns the previous tool to the
  bottom tabs. Positions last for the session.
- On macOS, the native window controls share the toolbar row. Drag unused toolbar space
  to move the window or double-click it to toggle maximization.
- Right-click a local or SSH file tab and choose **Split Right** or **Split Down**.
  Alternatively, drag the tab over a pane and release when the desired half is highlighted.
  The top and bottom edges stack files vertically. The left and right sides put them side
  by side. Repeat in any pane to nest splits, and drag the dividers to resize them.
  Press Escape to cancel a drag. **Close Split** removes the pane and keeps the file,
  unsaved changes and undo history available. Saving targets the focused file.
- Choose an Engine at launch. The toolbar shows the endpoint. The left strip opens one left
  panel at a time: Services (Cmd/Ctrl+1), Images, Volumes and Networks each open their own
  titled panel with an active icon state. Clicking a different icon switches the single left
  panel slot; clicking the active icon closes it. Services lists Compose projects, services and
  standalone containers only (no Images/Volumes/Networks folders). Images, Volumes and Networks
  list only their own resources with size/driver status and name filtering; status chips and
  project collapse stay in Services. Navigating to a resource from Search Everywhere, status
  counts, Problems, log inspect or remote selection switches the left panel to its kind
  (containers/projects/services → Services). The bottom strip opens output panels.
- The Services header filters by name or status and expands or collapses Compose projects.
  A single replica appears once under its service name. Clicking it opens the container,
  and searching its full container name still works. Multiple replicas remain expandable.
  Project and service inspector rows navigate to their children.
- A running or healthy container can show its first published host port. Clean exits have
  a neutral ring, failures a red ring and warnings amber text. Status counts cycle through
  matching containers and open their logs. All logs returns to the combined stream.
- On SSH, select a stack or one of its descendants to open its YAML in a preview tab; loading
  another stack no longer interrupts an in-flight fetch for a kept tab. Selecting images,
  standalone containers or hosts leaves the tabs alone. The next stack replaces the preview tab
  unless it was kept open (double-click the tab, Keep open, or editing any file in the stack).
  At most 10 tabs stay open, the least recently used kept one is closed first. Selecting an open
  stack only activates its tab, and Reload YAML is the only way to fetch again. When a stack
  disappears, the host disconnects or the stack changes, the tab stays with a warning line.
  Remote files share one tab row in the editor tab style, one tab per file labelled
  `compose.yaml · stack` (with `•` when unsaved). `Live diff · N` (when drift exists), `▲ N`
  (when diagnostics exist), and Keep open sit at the right end of that single row; × closes the
  stack. Saving (`Cmd/Ctrl+S` or toolbar Save) verifies the remote file matches its loaded
  baseline before writing, and confirmed Up, `Recreate <service>` and Down apply changes on the
  remote host. An explicit local `--compose` file replaces the SSH workspace. Narrow windows
  have a toolbar switch between the editor and inspector.
- Choose **Open Dockerfile…** from Stacks or Search Everywhere to open a local UTF-8
  `Dockerfile`, `Dockerfile.*` or `*.dockerfile`. Local files remain editable while Docker is
  disconnected. Opening the same path again focuses its existing tab and keeps unsaved edits.
  **Save** (`Cmd/Ctrl+S`) checks for external changes before replacing the file. On conflict,
  copy any edits you want to keep, choose **Close Dockerfile** in Stacks, then reopen the file.
  Fake mode keeps edits in memory. Opening a local Dockerfile replaces the SSH preview workspace
  only when remote edits are saved and commands are idle. Closing the last local tab restores SSH
  preview mode.
- Gutter arrows navigate from Compose files to Services; clicking a container that belongs to a
  Compose stack, or double-clicking a Compose project or service, in Services (or choosing "Show
  in Compose" in the inspector) jumps back to its definition in the open local, demo or remote
  Compose tab. Standalone containers and single clicks on projects or services keep the editor
  where it is. Compose Save (for live
  `--compose` files, Cmd/Ctrl+S), Up, `Recreate <service>` (when a service or container in the
  project is selected) and Down are confirmed lifecycle controls. Running `Up`, `Recreate <service>`,
  or `Down` opens a live **Compose** output console tab in the bottom panel (`Compose · <project>`)
  streaming real-time stdout/stderr from the Compose CLI (or simulated CLI progress in `--fake`),
  with status indicators, `Show logs`, `Copy`, `Clear`, auto-scroll follow/pause, and automatic
  reveal on failure or via `Show output` in the status banner and `Show Compose output` in Search
  Everywhere. Demo and `--fake` edits stay in
  memory; live `--compose` files check for external disk edits before saving. Only the embedded
  demo Compose tab can use the optional YAML language server.
- Container Start, Stop and Restart require confirmation. Exec shell attaches an interactive
  `/bin/sh`. The inspector's secondary `Files…` button opens a read-only JetBrains-New-UI-style
  modal file browser (`Files · <container>`) for any connected container, including stopped ones.
  It has a dimmed backdrop that captures all pointer input (preventing hover, click, right-click
  or scroll leakage to the tree, editor, search/menu or hover popups beneath), a header with
  Up/Refresh/×, clickable path breadcrumbs, a dense scrollable entry list with loading/error/empty
  and `Listing truncated` states plus formatted sizes, and a preview pane showing the full selected
  path, a text preview capped at 64 KiB (with binary/NUL/control heuristics and a truncation note).
  Symlink and other rows are non-navigable and show a tooltip; `Copy` is disabled for truncated
  previews, and `Download…` uses a native save dialog with a sanitized filename and temp-file plus
  rename, guarding stale dialogs. The footer states the read-only/4 MiB hint and feedback. Escape,
  backdrop or × closes; ArrowUp/Down move rows, Enter opens a file or directory, and Backspace goes
  Up; other editor/search/menu shortcuts are blocked while open and editor focus is restored on
  close. Disconnecting or removing the container closes the modal and cleans up pending responses.
  Logs support a JetBrains-style container filter dropdown with a searchable checklist popup
  (All / None / Only toggles, project grouping, and per-container warning/error counts), text
  filtering, severity filtering (`All` / `Warn+` / `Errors`), and pause or resume of automatic following.
  Docker log levels come from the line text (Postgres, logfmt, JSON including Pino numeric levels,
  zerolog codes, bracketed words), not from the stream, so plain stderr is not an error. A leading
  timestamp that repeats the row time is hidden.
- Container diagnostics replace the tree status with a short label (`OOM killed`, `process OOM`,
  `restarting ×6`, `unhealthy`, `memory 94%`) and are searchable. The inspector shows up to
  three cards for the selected container. Otherwise it shows the worst problem among the
  selection's containers, or the worst current error elsewhere, with a link to that container.
  Exits older than 24 hours drop one severity step and show as "Exited 3 days ago". OOM and memory
  pressure cards link to the Compose `mem_limit` fix in the open editor tab.
- The Problems panel (strip icon or the "Problems N" button in the Logs and terminal headers)
  opens in the bottom tab strip by default. It lists container findings of Warning or worse, errors first, then
  issues in the open Compose file. A row selects its container or jumps to the editor diagnostic.
  Logs returns to the output.
- The **Host Terminal** bottom panel tab (left strip icon or `Cmd/Ctrl+8`, plus `Toggle Host Terminal`
  in Search Everywhere) lazily starts an interactive PTY shell for the active host: a local login
  shell for local engines (starting in the active local stack directory when present) or an `ssh -tt`
  session for `ssh://` endpoints with a toolbar `Host` / `Local` toggle, `Clear`, and `Restart`/`Reconnect`
  controls (or a simulated host shell in `--fake`).
- The **Security** bottom panel tab (shield strip icon or `Cmd/Ctrl+5`, plus `Toggle Security`,
  `Scan active containers for vulnerabilities`, and `Scan <selection> for vulnerabilities` in
  Search Everywhere) performs on-demand, per-digest cached vulnerability scans over active
  containers or selective targets (any individual running/stopped container, Compose service,
  Compose stack/project, or standalone image) using a hybrid scanner (optional `trivy` / `grype` /
  `docker scout` CLIs when installed on `PATH`, falling back to built-in read-only container OS
  package / OCI SBOM inspection + OSV.dev, or deterministic simulation in `--fake`). Selective
  scans can be triggered from tree context menus (`Scan vulnerabilities`), the Inspector **Security**
  card (`Container`, `ComposeService`, `ComposeProject`, and `Image`), Search Everywhere (`⌘K`), or
  the Security toolbar/empty state (`Scan <selection>`). Results populate a master-detail CVE view
  with severity filters (`All`, `Crit/High`, `Fixable`, `Updates`), update suggestions
  (`Apply in Compose` with undo when a matching writable Compose tab is open, `Open in Compose`,
  `Browse tags…`, and `Copy pull`), a **Security** card in the Inspector, and
  `FindingKind::Vulnerabilities` rows in Problems (container findings Medium/High/Critical;
  standalone image reports stay in the Security tab).
- Search Everywhere (Cmd/Ctrl+K or the toolbar magnifier) opens a centred palette over the
  window. It lists problems first, then containers, services, projects, images, volumes and
  networks, open editor tabs and the actions that currently apply (toggle panels, show all logs,
  Show in Compose, Save, Compose Up/Down, Reload YAML, Toggle Live Diff). Whitespace-separated words must all
  match. Arrow keys move, Enter opens, Esc or a click outside closes. Compose Up/Down still go
  through their confirmation.
- Live vs. file Compose diff compares comparable service fields (`image`, `mem_limit`, `restart`,
  running short-syntax `ports`) and non-optional undeployed services against deployed containers.
  Drifted fields get editor wavy warnings with "Use deployed value" quick fixes, service inlays
  show `N diff(s)` and upgrade healthy services to amber, and the inspector shows an
  "Unapplied Compose changes" card with a "View live diff" link. Click `Live diff · N` (shown on
  the tab row when drift exists, or use `Toggle Live Diff` in Search Everywhere) to open a grouped
  `- live` / `+ file` view with line jumps and `Use deployed` revert buttons.
- Right-clicking a container, Compose service, Compose project, image, volume or network in
  its left panel opens a clamped context menu with state-appropriate actions (`Exec shell`,
  `Start`/`Restart`/`Stop` routed through inspector confirmation, `Show logs`, `Scan vulnerabilities`,
  `Show in Compose`, `View live diff`, `Recreate <service>`, `Compose Up`/`Down` through
  confirmation, `Reload remote YAML`, `Expand`/`Collapse`, `Inspect` and `Copy …`). Arrow keys
  move, Enter activates, Esc or a click outside closes.
- Cmd/Ctrl+1, 4, 5, 6, 7 and 8 toggle Services, Logs, Security, Problems, the inspector and the Host Terminal. The Services
  header adds All / Running / Issues status chips; the tree supports arrow-key navigation
  (Left/Right collapse and expand, Enter opens). Logs add an All / Warn / Error level filter;
  click a line to select it for Copy, double-click it (or Inspect) to open its container. Inspector fields can be
  copied and timestamps show a relative age. Buttons and tooltips share one set of styles.
- Hovering over any Compose YAML key, value, or list item (or pressing `F1` / `Ctrl+Q` at the
  caret) opens an interactive JetBrains-style documentation popup after a short hover delay
  (450 ms initial, 150 ms switch, 220 ms sticky leave grace). Tooltips combine live Docker state
  (network driver/subnet/connected containers, volume mountpoints, service health/CPU/memory/ports,
  host-port collision checks, sensitive env masking & URL service detection), Compose Specification
  docs, cross-file jump links, overlapping diagnostics with quick fixes, and cached OCI/Docker Hub
  image tag lookup (simulated offline in `--fake`) with clickable tag update buttons. Clicking
  `Browse all N tags ↗` / `Browse tags…` in an image hover tooltip opens the modal Image Versions &
  Tags Overview panel (filterable by text, category, and variant; grouped by major track /
  Channels / Pre-release; merging local Docker tags; supporting `Refresh`, `Copy`, and one-click
  `Use` tag updates with undo). For `:latest` and implicit-latest images, Dockyard compares the
  running container's local image digest against the remote `:latest` manifest and resolves the
  running container's matching or closest release tag (via local co-tags, exact digest match, OCI
  version labels, or build-date proximity), surfacing update availability and running-tag context
  across Compose inline inlays, hover tooltips, the Tags modal (`Running` / `Remote :latest`
  badges), the Container/Service Inspector `:latest` card (with `Pin to <tag>`, `Browse tags…`,
  `Copy pull`, and `Refresh`), and Security update advice.
- Compose diagnostics also flag host-port collisions (intra-file and against running containers),
  unpinned `:latest` or implicit-latest image tags, stale local image tags (`stale image` warning in
  the tree, inspector, Problems panel, and Compose editor when a running container uses an older
  digest than the current local tag), `depends_on` `service_healthy` conditions targeting services
  without health checks (offering a `Change condition to service_started` quick fix), and published
  services with `restart: always` or `unless-stopped` that lack a `healthcheck:`.
- **Edit container…** in the Inspector and Services context menu opens a standalone container's
  live settings. Name and restart policy changes apply in place. Changing ports, bind or volume
  mappings, environment or command requires **Review changes…** and **Recreate**. The editor hides
  environment and command until requested. Enter command arguments as a JSON string array to preserve
  spaces. Docker can supply image defaults when an override is removed. Review shows the target host,
  name and changed fields. Production recreation requires typing the original name.
- Recreation uses the same image ID. It stages a replacement before stopping the original, keeps
  stopped containers stopped, and attempts recovery on failure. Successful recreation removes
  the original container including its writable layer. Back up files outside mounts before confirming.
  Structured Docker mounts are preserved separately from the editable volume bindings.
  Docker's publish-all mode prevents editing individual ports. Stop containers with unlimited
  stop timeouts manually before recreation. Stack members
  stay in Compose. Auto-removing containers and settings the form cannot represent are refused.
- The Inspector includes available runtime timestamps, host PID, user, working directory,
  network addresses, mounts and access modes, memory limit, restart retries, health and exit data.
- Resource lifecycle (M3): containers offer Pause / Unpause and Remove (with force and volumes options,
  typed name on Production) from the inspector and context menu. Images offer Pull (by ref, streamed
  progress), Untag, Remove, `Run container from image…` (name, ports, env, volumes, restart policy)
  and `Copy as Compose service`. Volumes and networks can be created and removed from the panel header
  `+` buttons, and networks can be connected to or disconnected from containers. Removal is refused
  while a volume or network is in use, and predefined networks are protected. The `Disk usage & Prune`
  modal (Services header `Prune…`, Search Everywhere) shows the `System df` breakdown and prunes selected classes
  with checkboxes; volumes start unchecked and need typing `prune`. Long-running pull, run and prune
  output opens in a console tab titled `Docker · pull <ref>`, `Docker · run <image>` or `Docker · prune`.
- Settings modal (`Cmd/Ctrl+,`, toolbar gear, Search Everywhere): categories General, Connections,
  Editor, Safety and Assistant. Log wrap and timestamps, YAML LSP and registry lookups, indent width
  and Production typed confirmation apply live. Soft wrap is stored in settings but not yet applied.
- Persisted layout: window size and position, panel visibility and sizes, and the last log tail,
  wrap and timestamp settings are saved to `settings.json` and restored on launch. Recent stacks stay
  in `recent_stacks.json`.
- Editor Find & Replace bar (`Cmd/Ctrl+F`, `Cmd/Ctrl+H`, and `Cmd+R` on macOS): case, whole-word and
  regex toggles, match highlighting, Replace and Replace All (one undo step).
- File switcher (`Ctrl+Tab` or `Cmd/Ctrl+E`): open tabs of the active stack, then recent stacks. Stack
  siblings appear only when they were opened as tabs.
- Container inspector shows compact CPU and memory sparklines from the recent stats samples.
- Logs toolbar: Wrap, Timestamps, search with Regex and Only matches, a time range (All time, last
  5 min, 15 min, 1 h, 24 h), and Export… to a file. Cmd/Ctrl+F does not open log search yet.
- Exec shell picker beside Exec: `/bin/sh`, `/bin/bash`, `/bin/ash`, the configured default, Custom…
  (command line and optional user). The context-menu Exec uses the default shell.
- Project and branch menus, host switching inside the window, image builds and Kubernetes controls remain design goals.

## Core rule

**Choose where you're working, select something, and every panel switches to it.**
The toolbar sets the target (Docker host, Kubernetes cluster + namespace). The selection in the
tree, editor or logs drives the inspector, the log filter and the available actions.

## Regions

### Main toolbar (top)
- Project and git branch menus.
- **Cluster picker** (`prod-eu-1 / checkout`): every Kubernetes action goes to this
  cluster/namespace. Production clusters tint the toolbar (configurable per context).
- **Run setup** (`dev-stack (compose)`): what ▶ run, debug and ■ stop act on. Can be a compose
  stack, a Dockerfile build, or a set of manifests to apply.
- Search everywhere (containers, pods, images, files, actions), settings.

### Left strip
- Top icons open navigation panels: Services, Project, Kubernetes, Images, Volumes, Networks.
- Bottom icons open output panels: Terminal, Logs, Problems.

### Services tree (left panel)
- Grouping: Docker host → compose project → service; cluster → namespace → resource type → resource.
- Status dot + short status per row (`:8080`, `healthy`, `restarting`, `exited 137`, `2/3`).
- Double-click: jump to the definition in the file. Right-click: same actions as the inspector.

### Editor (centre)
- Tabs for compose files, manifests, Dockerfiles.
- Live status on top of the text: ▶ run icons in the margin, inline status after each service,
  wavy-underline warnings with quick fixes (e.g. redis `mem_limit: 64m` below peak 212 MB).
- Path bar at the bottom (`services › api › environment › DATABASE_URL`).
- Optional "Live" tab: what is running on the cluster vs. the file.
- In the demo YAML tab, click Complete or press Ctrl+Space to request suggestions when the
  optional language server is ready. Use Up/Down to browse, Enter or Tab to insert and Escape
  to dismiss. Click the issue count to jump to the selected diagnostic.
- Top-right: problem count and schema badge (`✓ Compose spec`).

### Inspector (right panel)
- Changes with the selection (container, pod, deployment, image, volume each have a layout).
- Container: name, status line, image, digest, ports, network, restart policy, CPU and memory
  bars, net I/O, buttons Exec shell (primary), Restart, Stop, Files….
- Warning card for the worst problem elsewhere (e.g. `payments 2/3 ready`, pod in
  CrashLoopBackOff, link "Show pod events").

### Bottom panel
- Tabs: Logs (one combined stream, filtered to the selection, service chips + text filter),
  Terminal (one tab per container shell), K8s events, Problems.
- Log rows: timestamp, service (coloured per service), level, message. Warnings and errors get a
  tinted row background.

### Status bar
- Docker connection (`Docker Engine 27.3 · local`), current cluster, container counts
  (`4 running · 1 exited · 1 restarting`), cursor position, line endings, encoding, indent,
  schema, memory use. Every item is clickable (e.g. "1 exited" selects that container).

## Workflows

1. **Start a local stack**: open `docker-compose.yml` → ▶ beside `services:` (or toolbar ▶) →
   tree fills, inline status shows startup → Logs opens filtered to the stack.
2. **Fix a crashed container**: status bar "1 exited" → redis selected → inspector shows exit 137
   OOM, logs show the warning → editor flags `mem_limit: 64m`, quick fix suggests 256m → app asks
   "Recreate redis?" → status turns green.
3. **Get into a container**: select → Exec shell → terminal tab named after the container.
   Files… opens the read-only browser to inspect and download files from it.
4. **Kubernetes incident**: switch to prod (toolbar tints red) → `payments 2/3` → crashing pod →
   K8s events + logs of the previous run → compare live vs. repo file → roll back or restart,
   confirmed by typing the deployment name.
5. **Build and ship an image**: ▶ in the Dockerfile margin builds → image under Images → tag and
   push from the inspector → manifest `image:` line offers a quick fix to the new tag.

## Rules that apply everywhere
- Same actions for a resource in tree, inspector, editor margin and search.
- Jump both ways: running thing ↔ its definition.
- Production safety: tinted toolbar, typed-name confirmation for destructive actions, optional
  read-only mode per cluster.
- Keyboard first: every panel and action has a shortcut; search-everywhere on double Shift.
- Accessibility: real focusable controls, labels on icon-only buttons, text contrast ≥ 4.5:1.

## Theme tokens (dark)

| Token | Value | Use |
|---|---|---|
| bg.editor | `#1E1F22` | editor, log area, window background |
| bg.panel | `#2B2D30` | toolbar, side/bottom panels, status bar |
| bg.hover / active | `#393B40` / `#43454A` | hover, active strip icon |
| selection | `#2E436E` | selected tree row, chips |
| border | `#393B40` | dividers |
| text | `#DFE1E5` | primary text |
| text.muted | `#9DA0A8` | labels, counts, secondary info |
| text.secondary | `#B4B8BF` | icons, inactive tabs, less-muted text |
| line numbers | `#868A91` | gutter |
| accent | `#3574F0` (links `#548AF7`) | primary buttons, active tab underline |
| ok | `#5FB865` | running, healthy, run icons |
| warn | `#E0A33B` (bg `#3D3223`) | restarting, degraded, warnings |
| error | `#E55765` / text `#F28B95` (bg `#3D2A2E`) | exited, errors |
| syntax | key `#CF8E6D`, string `#6AAB73`, number `#2AACB8`, comment `#8C8F96` | YAML |

Additional tokens used by the mockup (added 2026-12-12):

| Token | Value | Use |
|---|---|---|
| bg.current_line | `#26282E` | editor current line |
| bg.ok | `#253A2A` | ok-tinted icon tiles (inspector header) |
| border.button | `#4E5157` | secondary button and chip outline |
| border.error_hint | `#6E3A40` | inline hint border on error |
| warn.card_title / warn.card_text | `#F2C46B` / `#E6D3B3` | warning card in the inspector |
| brand (Harbour) | `#0E1A2B` | Dockyard logo tile and dark monochrome mark (`assets/logo/`, `design/logo`) |
| brand.signal_blue | `#3574F0` | Dockyard logo top and bottom container bars |
| brand.berth_teal | `#2BC0A4` | Dockyard logo middle container bar |
| text.editor | `#BCBEC4` | plain code text |
| log palette | `#6AAB73`, `#D08BC5`, `#2AACB8`, `#CF8E6D`, `#E6C07B`, `#7AA4F9` | per-service colour in logs, assigned in order (2nd and 6th lightened from the mockup's `#C77DBB` / `#548AF7` to pass on tinted rows) |
| bg.accent_button | `#2F6BE8` | primary button background (white on `#3574F0` is 4.3) |
| text.on_accent | `#FFFFFF` | text on primary buttons and the logo tile |

Contrast (WCAG, checked 2026-12-12): the following pairs from the mockup are below 4.5:1 and must
use a variant instead of the base token:
- log timestamps `#868A91` on warn/error row tint (3.6 / 3.9) → use `text.muted` on tinted rows
- links `#548AF7` on `bg.panel` (4.2) → `link.on_panel` `#7AA4F9` (the mockup's hover colour)
- `text.muted` on `selection` (3.7) → selected rows use `text.secondary` for status text
- `warn` `#E0A33B` on `selection` (4.4) → selected rows use `warn.card_title` `#F2C46B`
- `text.muted` on `bg.hover` (4.3) → hovered rows use `text.secondary` for status text, like selected rows
- line numbers on `bg.current_line` (4.25) → the current line's number uses `text.secondary`
- white on `accent` (4.3) → primary buttons use `bg.accent_button` `#2F6BE8` (4.8)
- log colours `#C77DBB` / `#548AF7` on warn/error row tints (3.8–4.2) → palette entries lightened (table above)

`dockyard-ui::theme` has a unit test over every text-on-background pair the UI uses.

Fonts (bundled in `assets/fonts/`, SIL OFL): Inter 13px for UI, JetBrains Mono 12.5px for code, 12px for logs.
Sizes: toolbar 44px, panel headers 38px, tree rows 26px, status bar 26px, strip icons 40×36px.
