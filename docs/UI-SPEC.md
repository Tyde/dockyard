# UI spec

Reference: `design/mockup.html` (1440×900, dark theme). Style: JetBrains New UI conventions,
but with Dockyard's own name and icon. Do not use JetBrains logos or trademarks.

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
   Files… browses and downloads files from it.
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
| text.muted | `#9DA0A8` / `#B4B8BF` | secondary text |
| line numbers | `#868A91` | gutter |
| accent | `#3574F0` (links `#548AF7`) | primary buttons, active tab underline |
| ok | `#5FB865` | running, healthy, run icons |
| warn | `#E0A33B` (bg `#3D3223`) | restarting, degraded, warnings |
| error | `#E55765` / text `#F28B95` (bg `#3D2A2E`) | exited, errors |
| syntax | key `#CF8E6D`, string `#6AAB73`, number `#2AACB8`, comment `#8C8F96` | YAML |

Fonts: Inter 13px for UI, JetBrains Mono 12.5px for code, 12px for logs.
Sizes: toolbar 44px, panel headers 38px, tree rows 26px, status bar 26px, strip icons 40×36px.
