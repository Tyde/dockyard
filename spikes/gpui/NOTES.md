# GPUI spike notes (gpui 0.3.0 + gpui_platform 0.3.0, macOS)

## Build workarounds
- rustc 1.99 stable: gpui uses unstable `std::mem::DropGuard`. `.cargo/config.toml` sets `RUSTC_BOOTSTRAP=1` and `-Zcrate-attr=feature(drop_guard)`.
- Metal toolchain not installed: `gpui_platform` feature `runtime_shaders` (shaders compiled at startup, adds to startup time).
- gpui feature `profiler` is on (needed for the frame hook). `gpui_platform::application()` is the entry point.

## Frame-time hook
- `gpui::profiler::set_trace_enabled(true)` + `FrameTimingCollector` give `FrameEvent::Draw` (Window::draw: view build, layout, prepaint, paint) and `FrameEvent::Present` (Metal encode + nextDrawable + commit).
- `frame_p*` = draw + present duration per frame. Present includes the nextDrawable wait, so it is inflated by vsync/GPU back-pressure (see `extra.present_only_*`; `draw_only_*` is the pure CPU view/layout/paint part). Run-to-run variance is large (p95 8-10 ms, dominated by present).
- startup = t0 to end of the first Present event. Cold first launch measured 977 ms, warm runs 270-370 ms.
- Interval = consecutive Present ends; refresh was 120 Hz (8.33 ms). Bench steps run in `Window::on_next_frame` callbacks (one per frame, before draw).
- Keystroke latency = Instant before edit (in the callback) to present_end of first frame after it.

## Not done / known gaps
- **BUG, unresolved: no text is rendered in the window** (verified by screenshot: dots, rows, backgrounds draw, all glyphs missing, also without custom font and with system font). Likely runtime_shaders / text sprite path or something in my setup; not investigated. Layout, input and bench still run, but text shaping/painting cost is probably not representative: numbers may be too low for text-heavy screens. Needs fixing before the numbers are trusted.
- Screens were never visually verified (screenshot of the window only seen for the tree). No clippy pass was done; `cargo fmt` was.
- Editor: no word movement, no undo, hints are painted at end of line (not reflowing); hint/run-icon lines shift on newline edits.
- Logs: filter input is a simple on_key_down box (no IME, no caret movement). `sync_changed` clones whole store buffers per frame (shared spike-data design).
- Wavy underline is native (`UnderlineStyle { wavy: true }`), cheap. Inline hints are manual quads + shaped text (about 60 lines).
- IME: editor implements `EntityInputHandler` (marked text), untested. Accessibility: gpui 0.3 ships accesskit hooks, not exercised.
