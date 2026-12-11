# Spike implementation spec (shared by `spikes/gpui` and `spikes/iced`)

Both spikes must be feature- and measurement-identical so the numbers compare the frameworks only.
Read first: `docs/SPIKE.md`, `docs/UI-SPEC.md` (Theme tokens), `design/mockup.html` (look),
`spikes/spike-data/README.md` (all data + logic), `crates/ui/src/theme.rs` (colours, sizes, fonts).

## Rules
- Standalone Cargo workspace in `spikes/<framework>/` (`[workspace]` in its Cargo.toml, own
  Cargo.lock), package `spike-<framework>`, binary `spike-<framework>`, edition 2024.
- Path deps: `dockyard-core` (`../../crates/core`), `dockyard-ui` (`../../crates/ui`),
  `spike-data` (`../spike-data`). Plus the framework, `ropey 1.6.1`, `tree-sitter 0.27.2`,
  `tree-sitter-yaml 0.7.2`, tokio, serde_json. Check versions resolve; don't add other UI crates
  (no gpui-component, no iced_aw unless unavoidable — say so in NOTES.md if used).
- All data, tree/log/filter logic, the YAML text, hints, underline, typing script, scroll script,
  `FrameStats` and `BenchResult` come from `spike-data`. Do not reimplement them. Only rendering,
  input handling and the editor buffer/highlighting live in the spike.
- Colours, sizes and fonts come from `dockyard_ui::theme::Theme::dark()`; convert `Rgba` yourself.
  Load fonts from `assets/fonts/` (`theme::FONT_FILES`) at startup, not system fonts.
- Window 1440×900 logical px, dark, title "Dockyard spike (<framework>)".
- Do not edit anything outside `spikes/<framework>/` (and `spikes/results/` via the bench).
  Do not commit.

## App
`cargo run --release -- [tree|logs|editor]` opens one screen (default: a tab bar or three buttons
to switch screens is fine). `--bench <tree|logs|editor>` runs the scripted bench, writes JSON and
exits with code 0.

### 1. Tree
Virtualized (only visible rows are built/painted) `TreeModel` with all nodes expanded
(`expand_all`) for the bench. Row 26 px: indent by depth, chevron for `has_children`, status dot
coloured by `HealthClass` (ok/warn/error/neutral → status.ok/warn/error/text.muted; Exited = hollow
ring like the mockup), label, right-aligned status text. Selection highlight `bg.selection`;
selected/hovered rows use `text.secondary` for status text, warn text on selection uses
`warn_card_title` (theme doc comments). Click selects, click on chevron toggles, keyboard
Up/Down/Left/Right per TreeModel methods, selection scrolls into view.

### 2. Logs
Virtualized combined stream from `LogModel` (200k rows). Row: time (`fmt_time`), service name in
`theme.log_color(service_idx)`, level label, message, JetBrains Mono 12 px. Warn/error rows get
the warn/error background tint; timestamps on tinted rows use `text.muted`. Top bar: a text
filter input (runs `LogModel::filter` on each change, shows hit count and the filter time in ms)
and six service chips toggling `set_service_enabled`. A "Follow" toggle: while on, the live feed
(`spawn_live_feed`, 1,000 lines/s) runs and the view sticks to the bottom; new lines are pulled
with `sync_changed` at most once per frame.

### 3. Editor
`ropey::Rope` buffer with `compose_doc(250)`. tree-sitter-yaml highlighting with incremental
reparse after each edit (`tree.edit` + `parser.parse(.., Some(&old))`), colours from
`theme.syntax` (keys, strings, numbers, comments; other text `text.editor`). JetBrains Mono 12.5 px.
Gutter: line numbers (`line_number`, current line `text.secondary`), a ▶ run icon (`status.ok`) on
the `services:` line and on each `ServiceHint.line`. After each service-name line: an inline hint
pill (Inter 11 px, `bg.panel` fill, `border` outline, 4 px radius) with a status dot +
`status_text`. One wavy underline (error colour) under `Underline` with its message as a hint.
Current line `bg.current_line`. Cursor, typing, Backspace, Enter, arrow keys, mouse click to place
cursor, shift-selection, scroll. Only visible lines are shaped/painted.

## Bench (`--bench <screen>`) — identical in both spikes
- `t0 = Instant::now()` as the first line of `main`. Data is built after t0 (build_store etc.);
  record that time as `extra.data_ms`. `startup_ms` = t0 → first frame presented (the earliest
  hook the framework gives after the first draw; document which).
- After the first frame, wait 500 ms, then drive the script, ONE step per frame (request the next
  frame / animation tick after each step; don't sleep):
  - tree / logs: `scroll_script(total_rows, viewport_rows)` → set the scroll offset to
    `offset_rows * row_height` each frame. Logs: follow OFF during the scroll; afterwards run the
    filter for the queries `"order"`, `"error"`, `"ch_"` and record each `filter` time in
    `extra.filter_ms` (object); then turn follow ON for 3 s and record `extra.follow_frame_p95_ms`.
  - editor: scroll the whole file with `scroll_script(line_count, viewport_lines)`, then apply
    `typing_script` one edit per frame at the cursor, recording per keystroke: edit→frame-presented
    latency (`extra.keystroke_p50_ms/p95_ms/max_ms`) and the tree-sitter reparse time
    (`extra.reparse_p50_ms/p95_ms`).
- Frame metrics, both recorded with `FrameStats`:
  - `frame_p50/95/99_ms` = **CPU frame time**: the work the framework does for one frame on the
    main thread (view build + layout + paint/scene submission). Use the best hook available and
    describe it in NOTES.md. This is the number the < 8 ms target applies to.
  - `extra.interval_p50/p95_ms` = wall time between consecutive presented frames, and
    `extra.dropped_frames` = intervals > 1.5 × display refresh period.
- `rss_mb` via `spike_data::bench::rss_mb()` at the end. Write with `BenchResult::write(None)`
  → `spikes/results/<framework>-<screen>.json`. Framework name: `"gpui"` / `"iced"`.

## Deliverables
- Working app + `--bench` for all three screens; run all three benches in release mode once and
  leave the JSON files.
- `spikes/<framework>/NOTES.md`: how each frame-time hook works, anything not implemented or
  faked (be explicit), API problems hit, workarounds, hand-judged notes (text quality, HiDPI,
  IME support status, accessibility support status, effort for wavy underline and inline hints).
- `cargo clippy --all-targets -- -D warnings` and `cargo fmt` clean.
- Report: what works, what doesn't, the bench numbers, lines of code per screen (`wc -l`).
