# Phase 0 framework spike: GPUI vs iced

Status: **in progress** (2026-12-12): theme, fonts and spike-data done; both spikes being built
from the shared implementation spec `spikes/SPEC.md`. Result goes into ARCHITECTURE.md § Decision log;
the user makes the final call.

## Versions (checked 2026-12-11)
| Crate | Version | Notes |
|---|---|---|
| gpui | 0.3.0 (Apache-2.0, zed-industries/gpui) | Use plain `gpui` only. `gpui-component` 0.13.0 has a `gpui-pre` feature and may target another gpui: not used in the spike. |
| iced | 0.14.0 | `iced_aw` 0.14.1 exists if needed. |
| tree-sitter / tree-sitter-yaml | 0.27.2 / 0.7.2 | Shared by both spikes. |
| ropey | 1.6.1 | 2.0 is still beta. |

## Layout
```
spikes/
├─ spike-data/   # shared generator: tree, logs, YAML built on dockyard-core's Store
├─ gpui/         # standalone workspace, own Cargo.lock
├─ iced/         # standalone workspace, own Cargo.lock
└─ results/      # bench JSON + summary table
assets/fonts/    # Inter + JetBrains Mono (SIL OFL), with their licence files
```
- Each spike is its **own Cargo workspace** (path deps on `dockyard-core`, `dockyard-ui`,
  `spike-data`). The root workspace has `exclude = ["spikes"]`, so `cargo test --workspace` stays
  fast and the two frameworks' dependency trees never unify.
- Spikes are the agreed exception to "framework only in `ui` and `app`" (see CLAUDE.md). They are
  throwaway: archive or delete after the decision.

## Step 1: `dockyard-ui::theme` (framework-neutral, no deps)
- `Rgba` (hex constructor), `Theme::dark()` with every token in UI-SPEC.md § Theme tokens
  (including the additions there), sizes, fonts, and the per-service log palette.
- Each spike converts `Rgba` to its framework's colour type itself.
- Tests: hex parsing; a contrast test that checks every text-on-background pair the UI uses
  is ≥ 4.5:1 (UI-SPEC accessibility rule). Pairs that fail today get a variant token (below).

## Step 2: `spikes/spike-data`
- **Tree**: FakeBackend fixture + ~2,000 extra resources (20 namespaces × ~100 pods/deployments,
  mixed health).
- **Logs**: 200k lines over 6 services, ~5% warn/error. Optional live feed of 1,000 lines/s through
  `pump`, so tail-follow and store notifications are exercised. Uses its own `StoreConfig`
  (`log_cap` 200k); the app default stays 20k.
- **YAML**: a 5,000-line compose file (~250 services).

## Step 3: the same three screens in both frameworks, mockup style
1. **Tree**: virtualized 2,000-node tree, expand/collapse, selection, arrow keys, status dot +
   status text per row.
2. **Logs**: virtualized 200k lines, coloured columns, tinted warn/error rows, text filter run on
   the buffer (not the view), tail-follow while the live feed runs.
3. **Editor**: `ropey` buffer, tree-sitter-yaml highlighting with incremental reparse, gutter with
   line numbers and ▶ icons, inline hints after each service, one wavy underline, cursor, typing,
   selection, scrolling. Out of scope: LSP, completion, diagnostics.

## Step 4: measurements
Each spike has `--bench <tree|logs|editor>`, which runs a fixed script and writes
`spikes/results/<framework>-<screen>.json`.

Scripted:
- startup to first frame
- frame time p50 / p95 / p99 during a 10 s scripted scroll; RSS. "Frame time" is CPU time per
  frame on the main thread (build + layout + paint submission); the interval between presented
  frames and dropped frames are recorded separately (on a 120 Hz display the interval alone is
  already 8.3 ms, so it can't carry the < 8 ms target)
- editor: keystroke-to-frame latency and reparse time while typing
- filter time over 200k lines
- clean and incremental compile time, binary size, lines of code per screen

Judged by hand (written notes):
- text rendering quality, HiDPI
- IME / non-Latin input, accessibility (screen reader support)
- effort to draw the wavy underline and inline hints

## Targets (approved)
| What | Target |
|---|---|
| CPU frame time p95 while scrolling | < 8 ms |
| Keystroke to frame | < 16 ms |
| Startup to first frame | < 500 ms |
| Filtering 200k lines | < 50 ms |

## Known limits
- Measured on macOS only. GPUI on Linux and especially Windows is the larger risk and the spike
  does not prove it: record it as an open risk in the decision.
- GPUI's API changes often. If the agent-built GPUI spike stalls, the main session takes it over.

## Execution
1. Main session: step 1 (theme) and step 2 (spike-data), plus font vendoring.
2. Two Sonnet implementers in parallel: `spikes/gpui` and `spikes/iced` (separate folders).
3. Sonnet reviewer: checks the two spikes are comparable (same features, same bench script).
4. Main session runs the benches, writes the results table and recommendation into
   ARCHITECTURE.md § Decision log.
