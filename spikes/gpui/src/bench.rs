//! Scripted bench (`--bench <screen>`), identical in structure to the iced spike.
//!
//! Frame metrics come from GPUI's own profiler (`profiler` feature): `set_trace_enabled(true)`
//! makes every window frame emit a `FrameEvent::Draw` (`Window::draw`: view build + layout +
//! prepaint + paint, measured by GPUI) and a `FrameEvent::Present` (platform submission of the
//! scene: Metal encode + `nextDrawable` + commit). CPU frame time = draw + present duration.

use std::time::{Duration, Instant};

use gpui::Context;
use gpui::Window;
use gpui::profiler::{FrameEvent, FrameTimingCollector};
use serde_json::json;
use spike_data::bench::{BenchResult, FrameStats, ScrollStep, scroll_script};
use spike_data::yaml::{Edit, compose_doc, typing_script};

use crate::{Root, Screen};

enum Phase {
    WaitFirst,
    Delay(Instant),
    Scroll,
    Filter(usize),
    Follow(Instant),
    Typing,
    Settle(u32),
}

pub struct Bench {
    screen: Screen,
    t0: Instant,
    data_ms: f64,
    collector: FrameTimingCollector,
    events: Vec<FrameEvent>,
    phase: Phase,
    startup_ms: f64,
    script: Vec<ScrollStep>,
    step: usize,
    scroll_win: Option<(Instant, Instant)>,
    follow_start: Option<Instant>,
    follow_win: Option<(Instant, Instant)>,
    filter_ms: Vec<(&'static str, f64)>,
    edits: Vec<Edit>,
    edit_idx: usize,
    edit_times: Vec<Instant>,
    reparse: FrameStats,
}

const QUERIES: [&str; 3] = ["order", "error", "ch_"];

pub fn schedule(window: &mut Window, cx: &mut Context<Root>) {
    let me = cx.entity();
    window.on_next_frame(move |window, cx| {
        me.update(cx, |root, cx| root.bench_tick(window, cx));
    });
}

impl Bench {
    pub fn new(screen: Screen, t0: Instant, data_ms: f64) -> Self {
        let doc = compose_doc(250);
        Self {
            screen,
            t0,
            data_ms,
            collector: FrameTimingCollector::new(),
            events: Vec::new(),
            phase: Phase::WaitFirst,
            startup_ms: 0.0,
            script: Vec::new(),
            step: 0,
            scroll_win: None,
            follow_start: None,
            follow_win: None,
            filter_ms: Vec::new(),
            edits: if screen == Screen::Editor {
                typing_script(&doc)
            } else {
                Vec::new()
            },
            edit_idx: 0,
            edit_times: Vec::new(),
            reparse: FrameStats::new(),
        }
    }
}

impl Root {
    pub(crate) fn bench_tick(&mut self, window: &mut Window, cx: &mut Context<Root>) {
        let mut b = self.bench.take().expect("bench");
        let done = b.tick(self, window, cx);
        if done {
            b.finish();
            cx.quit();
            self.bench = Some(b);
        } else {
            self.bench = Some(b);
            schedule(window, cx);
        }
    }
}

impl Bench {
    /// Returns true when the script is finished.
    fn tick(&mut self, root: &Root, window: &mut Window, cx: &mut Context<Root>) -> bool {
        self.events.extend(self.collector.collect_unseen());
        let now = Instant::now();
        match self.phase {
            Phase::WaitFirst => {
                let first = self.events.iter().find_map(|e| match e {
                    FrameEvent::Present(p) => Some(p.present_end),
                    _ => None,
                });
                if let Some(end) = first {
                    self.startup_ms = end.duration_since(self.t0).as_secs_f64() * 1000.0;
                    self.phase = Phase::Delay(now + Duration::from_millis(500));
                }
            }
            Phase::Delay(until) => {
                if now >= until {
                    let (total, viewport) = self.dims(root, cx);
                    if viewport > 0 {
                        self.script = scroll_script(total, viewport);
                        self.scroll_win = Some((now, now));
                        self.phase = Phase::Scroll;
                    }
                }
            }
            Phase::Scroll => {
                if self.step < self.script.len() {
                    let off = self.script[self.step].offset_rows;
                    self.step += 1;
                    match self.screen {
                        Screen::Tree => {
                            root.tree
                                .as_ref()
                                .unwrap()
                                .update(cx, |v, cx| v.set_scroll_rows(off, cx));
                        }
                        Screen::Logs => {
                            root.logs
                                .as_ref()
                                .unwrap()
                                .update(cx, |v, cx| v.set_scroll_rows(off, cx));
                        }
                        Screen::Editor => {
                            root.editor
                                .as_ref()
                                .unwrap()
                                .update(cx, |v, cx| v.set_scroll_lines(off, cx));
                        }
                    }
                } else {
                    let start = self.scroll_win.map_or(now, |w| w.0);
                    self.scroll_win = Some((start, now));
                    match self.screen {
                        Screen::Tree => return true,
                        Screen::Logs => self.phase = Phase::Filter(0),
                        Screen::Editor => self.phase = Phase::Typing,
                    }
                }
            }
            Phase::Filter(i) => {
                if i < QUERIES.len() {
                    let ms = root
                        .logs
                        .as_ref()
                        .unwrap()
                        .update(cx, |v, cx| v.run_filter(QUERIES[i], cx));
                    self.filter_ms.push((QUERIES[i], ms));
                    self.phase = Phase::Filter(i + 1);
                } else {
                    root.logs.as_ref().unwrap().update(cx, |v, cx| {
                        v.run_filter("", cx);
                        v.set_follow(true, window, cx);
                    });
                    self.follow_start = Some(now);
                    self.phase = Phase::Follow(now + Duration::from_secs(3));
                }
            }
            Phase::Follow(until) => {
                if now >= until {
                    root.logs
                        .as_ref()
                        .unwrap()
                        .update(cx, |v, cx| v.set_follow(false, window, cx));
                    self.follow_win = self.follow_start.map(|s| (s, now));
                    return true;
                }
            }
            Phase::Typing => {
                if self.edit_idx < self.edits.len() {
                    let e = self.edits[self.edit_idx].clone();
                    self.edit_idx += 1;
                    let t = Instant::now();
                    let d = root
                        .editor
                        .as_ref()
                        .unwrap()
                        .update(cx, |v, cx| v.apply_script_edit(&e, cx));
                    self.edit_times.push(t);
                    self.reparse.push(d);
                } else {
                    self.phase = Phase::Settle(3);
                }
            }
            Phase::Settle(n) => {
                if n == 0 {
                    return true;
                }
                self.phase = Phase::Settle(n - 1);
            }
        }
        false
    }

    fn dims(&self, root: &Root, cx: &mut Context<Root>) -> (usize, usize) {
        match self.screen {
            Screen::Tree => {
                let v = root.tree.as_ref().unwrap().read(cx);
                (v.total_rows(), v.viewport_rows())
            }
            Screen::Logs => {
                let v = root.logs.as_ref().unwrap().read(cx);
                (v.total_rows(), v.viewport_rows())
            }
            Screen::Editor => {
                let v = root.editor.as_ref().unwrap().read(cx);
                (v.line_count(), v.viewport_lines())
            }
        }
    }

    fn finish(&mut self) {
        self.events.extend(self.collector.collect_unseen());
        // Pair every Present with the Draw that produced it.
        struct Frame {
            end: Instant,
            draw_ms: f64,
            present_ms: f64,
        }
        let mut frames: Vec<Frame> = Vec::new();
        let mut last_draw_ms = 0.0;
        let mut refresh: Option<Duration> = None;
        for e in &self.events {
            match e {
                FrameEvent::Draw(d) => {
                    last_draw_ms = d.draw_duration().as_secs_f64() * 1000.0;
                    refresh = refresh.or(d.refresh_interval);
                }
                FrameEvent::Present(p) => frames.push(Frame {
                    end: p.present_end,
                    draw_ms: last_draw_ms,
                    present_ms: p.present_duration().as_secs_f64() * 1000.0,
                }),
            }
        }
        let refresh = refresh.unwrap_or(Duration::from_micros(16_667));
        let refresh_ms = refresh.as_secs_f64() * 1000.0;
        let in_win = |w: Option<(Instant, Instant)>| -> Vec<&Frame> {
            w.map_or(Vec::new(), |(a, b)| {
                frames.iter().filter(|f| f.end >= a && f.end <= b).collect()
            })
        };
        let stats_of = |fs: &[&Frame], f: fn(&Frame) -> f64| {
            let mut s = FrameStats::new();
            fs.iter().for_each(|x| s.push_ms(f(x)));
            s
        };

        let scroll = in_win(self.scroll_win);
        let cpu = stats_of(&scroll, |f| f.draw_ms + f.present_ms);
        let draw_only = stats_of(&scroll, |f| f.draw_ms);
        let present_only = stats_of(&scroll, |f| f.present_ms);
        let mut interval = FrameStats::new();
        let mut dropped = 0usize;
        for w in scroll.windows(2) {
            let ms = w[1].end.duration_since(w[0].end).as_secs_f64() * 1000.0;
            interval.push_ms(ms);
            if std::env::var("SPIKE_DEBUG").is_ok() && ms > 20.0 {
                eprintln!(
                    "gap {ms:.1} ms at +{:.0}",
                    w[1].end
                        .duration_since(self.scroll_win.unwrap().0)
                        .as_secs_f64()
                        * 1000.0
                );
            }
            if ms > 1.5 * refresh_ms {
                dropped += 1;
            }
        }

        let mut r = BenchResult::new("gpui", self.screen.name()).with_stats(self.startup_ms, &cpu);
        r.extra.insert("data_ms".into(), json!(self.data_ms));
        r.extra
            .insert("interval_p50_ms".into(), json!(interval.p50()));
        r.extra
            .insert("interval_p95_ms".into(), json!(interval.p95()));
        r.extra.insert("dropped_frames".into(), json!(dropped));
        r.extra
            .insert("refresh_period_ms".into(), json!(refresh_ms));
        r.extra
            .insert("draw_only_p50_ms".into(), json!(draw_only.p50()));
        r.extra
            .insert("draw_only_p95_ms".into(), json!(draw_only.p95()));
        r.extra
            .insert("present_only_p50_ms".into(), json!(present_only.p50()));
        r.extra
            .insert("present_only_p95_ms".into(), json!(present_only.p95()));
        match self.screen {
            Screen::Tree => {}
            Screen::Logs => {
                let mut o = serde_json::Map::new();
                for (q, ms) in &self.filter_ms {
                    o.insert((*q).into(), json!(ms));
                }
                r.extra.insert("filter_ms".into(), o.into());
                let fol = in_win(self.follow_win);
                let s = stats_of(&fol, |f| f.draw_ms + f.present_ms);
                r.extra.insert("follow_frame_p95_ms".into(), json!(s.p95()));
                r.extra
                    .insert("follow_frame_count".into(), json!(s.count()));
            }
            Screen::Editor => {
                let mut lat = FrameStats::new();
                for t in &self.edit_times {
                    if let Some(f) = frames.iter().find(|f| f.end >= *t) {
                        lat.push_ms(f.end.duration_since(*t).as_secs_f64() * 1000.0);
                    }
                }
                r.extra.insert("keystroke_p50_ms".into(), json!(lat.p50()));
                r.extra.insert("keystroke_p95_ms".into(), json!(lat.p95()));
                r.extra
                    .insert("keystroke_max_ms".into(), json!(lat.max_ms()));
                r.extra.insert("keystroke_count".into(), json!(lat.count()));
                r.extra
                    .insert("reparse_p50_ms".into(), json!(self.reparse.p50()));
                r.extra
                    .insert("reparse_p95_ms".into(), json!(self.reparse.p95()));
            }
        }
        match r.write(None) {
            Ok(p) => eprintln!("wrote {}", p.display()),
            Err(e) => eprintln!("failed to write result: {e}"),
        }
    }
}
