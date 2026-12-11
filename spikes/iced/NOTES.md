# iced 0.14 spike notes

Rendering: custom `advanced::Widget` per screen (tree, logs, editor), drawing with `fill_quad` / `fill_text`;
only visible rows/lines are painted. No canvas. Standard widgets only for tab bar, filter input, chips.

## Frame-time hook
- iced has no public "frame submitted" hook. `frame_*_ms` = CPU time of update + view (timed by the app) +
  root widget `layout` + `update(RedrawRequested)` + `draw` (`timing::Timed`), summed per frame.
- NOT included: widget-tree diff in `UserInterface::build`, and wgpu `Compositor::present` (text prepare,
  render encode, submit). iced does the heavy text work there, so these numbers are far too optimistic.
  Rough full-frame cost: run with `ICED_PRESENT_MODE=immediate`; frame interval then was p50 ~3.1-3.5 ms, p95 ~6.3-7.2 ms
  (tree/logs/editor, one run each, scratch dir, not in spikes/results). Present mode is recorded in the JSON.
- Frame loop: `window::frames()` subscription -> `Msg::Frame`, one script step per message. The message reaches
  `update` after present returned, so edit->frame latency (`keystroke_*`) is measured to that point and includes vsync wait.
- Startup = main start -> first `Frame` message (second frame; the very first frame predates the subscription).
  `first_draw_end_ms` (end of the first draw, before present) is also in the JSON.
- refresh period (for dropped frames) is estimated as the median interval during the 500 ms warm-up (120 Hz here, 8.3 ms).
- Results are noisy: the GPUI build ran concurrently (load average > 90) during some runs; startup varied 300-950 ms.
  Re-run on an idle machine before drawing conclusions.

## Missing / simplified
- No cursor blink, no clipboard, no undo, no mouse shift-click (drag selects, shift+arrows work), no horizontal scroll.
- Editor line width uses fixed monospace advance (0.6 em); non-ASCII/wide chars and tabs are not handled.
- Wavy underline = zig-zag of 1.5 px quads (not a path). Underline column does not follow same-line edits.
- Run icon and tree chevrons are text glyphs (U+25B6, U+25B8/25BE) with advanced shaping (system fallback).
- Tree/logs/editor key input only handled by the active screen's widget; no focus model.
- Not verified interactively: click/keyboard handlers were only checked by unit tests (editor) and the scripted bench.

## Hand-judged
- Text quality: good, grayscale AA, crisp at 1x; HiDPI not checked on a second display.
- IME: iced 0.14 has input-method support in winit layer (`request_input_method`), not wired in the custom editor.
- Accessibility: none (no accesskit integration in iced 0.14).
- Wavy underline / inline pills: easy with quads and `Paragraph::with_text` for pill width (~1 h each).
- API: 0.14 renamed `on_event` to `update` + `shell.capture_event()`; text anchors at the alignment point (right edge/centre y), not the box origin.
