//! Scripted bench (`--bench <screen>`), driven one step per presented frame.
//!
//! Frame loop: `window::frames()` fires from the `RedrawRequested` broadcast, which is delivered
//! to `update` only after the redraw handler (draw + `present`) has returned. So the `Frame`
//! message of frame k means "frame k-1's present has returned"; one script step is applied per
//! message, which makes the app rebuild its view and iced request the next redraw.

use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use spike_data::bench::{BenchResult, FrameStats, ScrollStep, scroll_script};
use spike_data::yaml::{ComposeDoc, Edit, typing_script};

use crate::{App, Screen, timing};

enum Phase {
    /// Waiting for the first presented frame.
    First,
    /// 500 ms settle time.
    Wait(Instant),
    Scroll(usize),
    Typing(usize),
    Follow(Instant),
}

pub struct Bench {
    screen: Screen,
    phase: Phase,
    data_ms: f64,
    startup_ms: f64,
    stats: FrameStats,
    intervals: FrameStats,
    follow_stats: FrameStats,
    typing_stats: FrameStats,
    keystroke: FrameStats,
    reparse: FrameStats,
    warm: Vec<f64>,
    refresh_ms: f64,
    dropped: usize,
    last_event: Option<Instant>,
    /// A step was applied by the previous update, so the frame that just finished counts.
    pending: bool,
    t_edit: Option<Instant>,
    script: Vec<ScrollStep>,
    typing: Vec<Edit>,
    filter_ms: Map<String, Value>,
}

impl Bench {
    pub fn new(screen: Screen, data_ms: f64, doc: &ComposeDoc) -> Self {
        Self {
            screen,
            phase: Phase::First,
            data_ms,
            startup_ms: 0.0,
            stats: FrameStats::new(),
            intervals: FrameStats::new(),
            follow_stats: FrameStats::new(),
            typing_stats: FrameStats::new(),
            keystroke: FrameStats::new(),
            reparse: FrameStats::new(),
            warm: Vec::new(),
            refresh_ms: 16.7,
            dropped: 0,
            last_event: None,
            pending: false,
            t_edit: None,
            script: Vec::new(),
            typing: typing_script(doc),
            filter_ms: Map::new(),
        }
    }

    pub fn on_frame(&mut self, app: &mut App, at: Instant) {
        let arrived = Instant::now();
        let cpu = timing::last_frame_ms();
        let interval = self.last_event.map(|l| at.duration_since(l));
        self.last_event = Some(at);

        // account for the frame that just completed
        if self.pending {
            let iv = interval.map(|d| d.as_secs_f64() * 1000.0);
            match self.phase {
                Phase::Scroll(_) => {
                    self.stats.push_ms(cpu);
                    if let Some(iv) = iv {
                        self.intervals.push_ms(iv);
                        if iv > 1.5 * self.refresh_ms {
                            self.dropped += 1;
                        }
                    }
                }
                Phase::Typing(_) => {
                    self.typing_stats.push_ms(cpu);
                    if let Some(t) = self.t_edit.take() {
                        self.keystroke.push(arrived.duration_since(t));
                    }
                }
                Phase::Follow(_) => self.follow_stats.push_ms(cpu),
                _ => {}
            }
            self.pending = false;
        }

        match self.phase {
            Phase::First => {
                self.startup_ms = crate::elapsed_since_start().as_secs_f64() * 1000.0;
                self.phase = Phase::Wait(arrived);
            }
            Phase::Wait(start) => {
                if let Some(d) = interval {
                    self.warm.push(d.as_secs_f64() * 1000.0);
                }
                if arrived.duration_since(start) >= Duration::from_millis(500) {
                    let mut w = self.warm.clone();
                    w.sort_by(f64::total_cmp);
                    if !w.is_empty() {
                        self.refresh_ms = w[w.len() / 2];
                    }
                    self.script = match self.screen {
                        Screen::Tree => scroll_script(app.tree_rows(), app.tree_viewport_rows()),
                        Screen::Logs => scroll_script(app.logs_rows(), app.logs_viewport_rows()),
                        Screen::Editor => {
                            let ed = app.editor_mut();
                            scroll_script(ed.line_count(), ed.viewport_lines())
                        }
                    };
                    self.phase = Phase::Scroll(0);
                    self.step_scroll(app, 0);
                }
            }
            Phase::Scroll(i) => {
                if i < self.script.len() {
                    self.step_scroll(app, i);
                } else {
                    self.after_scroll(app);
                }
            }
            Phase::Typing(i) => {
                if i < self.typing.len() {
                    let e = self.typing[i].clone();
                    self.t_edit = Some(Instant::now());
                    let ms = app.editor_mut().apply_script_edit(&e);
                    self.reparse.push_ms(ms);
                    self.pending = true;
                    self.phase = Phase::Typing(i + 1);
                } else {
                    self.finish(app);
                }
            }
            Phase::Follow(start) => {
                if arrived.duration_since(start) >= Duration::from_secs(3) {
                    self.finish(app);
                } else {
                    self.pending = true;
                }
            }
        }
    }

    fn step_scroll(&mut self, app: &mut App, i: usize) {
        let off = self.script[i].offset_rows;
        match self.screen {
            Screen::Tree => app.set_tree_offset_rows(off),
            Screen::Logs => app.set_logs_offset_rows(off),
            Screen::Editor => {
                let ed = app.editor_mut();
                ed.set_scroll(off as f32 * crate::editor::LINE_H);
            }
        }
        self.pending = true;
        self.phase = Phase::Scroll(i + 1);
    }

    fn after_scroll(&mut self, app: &mut App) {
        match self.screen {
            Screen::Tree => self.finish(app),
            Screen::Logs => {
                for q in ["order", "error", "ch_"] {
                    let ms = app.filter_timed(q);
                    self.filter_ms.insert(q.into(), json!(ms));
                }
                app.follow_on();
                self.phase = Phase::Follow(Instant::now());
                self.pending = true;
            }
            Screen::Editor => {
                self.phase = Phase::Typing(0);
                // first edit is applied on the next frame
            }
        }
    }

    fn finish(&mut self, _app: &mut App) -> ! {
        let mut r =
            BenchResult::new("iced", self.screen.name()).with_stats(self.startup_ms, &self.stats);
        r.extra.insert("data_ms".into(), json!(self.data_ms));
        r.extra.insert(
            "present_mode".into(),
            json!(std::env::var("ICED_PRESENT_MODE").unwrap_or_else(|_| "default (vsync)".into())),
        );
        if let Some(d) = timing::FIRST_DRAW.get() {
            r.extra
                .insert("first_draw_end_ms".into(), json!(d.as_secs_f64() * 1000.0));
        }
        r.extra
            .insert("interval_p50_ms".into(), json!(self.intervals.p50()));
        r.extra
            .insert("interval_p95_ms".into(), json!(self.intervals.p95()));
        r.extra.insert("dropped_frames".into(), json!(self.dropped));
        r.extra
            .insert("refresh_period_ms_estimated".into(), json!(self.refresh_ms));
        match self.screen {
            Screen::Logs => {
                r.extra
                    .insert("filter_ms".into(), Value::Object(self.filter_ms.clone()));
                r.extra
                    .insert("follow_frame_p95_ms".into(), json!(self.follow_stats.p95()));
                r.extra
                    .insert("follow_frame_p50_ms".into(), json!(self.follow_stats.p50()));
            }
            Screen::Editor => {
                let e = &mut r.extra;
                e.insert("keystroke_p50_ms".into(), json!(self.keystroke.p50()));
                e.insert("keystroke_p95_ms".into(), json!(self.keystroke.p95()));
                e.insert("keystroke_max_ms".into(), json!(self.keystroke.max_ms()));
                e.insert("reparse_p50_ms".into(), json!(self.reparse.p50()));
                e.insert("reparse_p95_ms".into(), json!(self.reparse.p95()));
                e.insert("typing_frame_p95_ms".into(), json!(self.typing_stats.p95()));
                e.insert("keystrokes".into(), json!(self.keystroke.count()));
            }
            Screen::Tree => {}
        }
        r.rss_mb = spike_data::bench::rss_mb();
        let dir = std::env::var_os("SPIKE_RESULTS_DIR").map(std::path::PathBuf::from);
        match r.write(dir.as_deref()) {
            Ok(p) => eprintln!("wrote {}", p.display()),
            Err(e) => eprintln!("write failed: {e}"),
        }
        std::process::exit(0);
    }
}
