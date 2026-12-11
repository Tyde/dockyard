//! Screen 2: virtualized log stream with filter, service chips and tail-follow.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Instant;

use dockyard_core::{LogLevel, Store};
use gpui::{
    AnyElement, App, Context, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, Render, StatefulInteractiveElement, Styled,
    UniformListScrollHandle, Window, div, point, prelude::FluentBuilder, px, uniform_list,
};
use spike_data::{LOG_SERVICES, LogModel, fmt_time, level_label, logs::service_index};
use tokio::runtime::Handle;
use tokio::task::JoinHandle;

use crate::theme::{c, theme};

pub const ROW_H: f32 = 20.0;

pub struct LogsView {
    store: Store,
    model: LogModel,
    hits: Vec<u32>,
    query: String,
    filter_ms: f64,
    scroll: UniformListScrollHandle,
    follow: bool,
    feed: Option<JoinHandle<()>>,
    changed: Arc<AtomicU8>,
    rt: Handle,
    focus: FocusHandle,
}

impl LogsView {
    pub fn new(store: Store, model: LogModel, rt: Handle, cx: &mut Context<Self>) -> Self {
        let hits = model.filter("");
        let changed = Arc::new(AtomicU8::new(0));
        // Store notifications -> per-service dirty bits, consumed once per frame.
        let mut rx = store.subscribe();
        let bits = changed.clone();
        rt.spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                match rx.recv().await {
                    Ok(dockyard_core::store::StoreChange::Logs(id)) => {
                        if let Some(s) = service_index(&id) {
                            bits.fetch_or(1 << s, Ordering::Relaxed);
                        }
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(_)) => {
                        bits.fetch_or(0x3F, Ordering::Relaxed);
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        });
        Self {
            store,
            model,
            hits,
            query: String::new(),
            filter_ms: 0.0,
            scroll: UniformListScrollHandle::new(),
            follow: false,
            feed: None,
            changed,
            rt,
            focus: cx.focus_handle(),
        }
    }

    pub fn total_rows(&self) -> usize {
        self.hits.len()
    }

    pub fn viewport_rows(&self) -> usize {
        let h = self
            .scroll
            .0
            .borrow()
            .last_item_size
            .map_or(0.0, |s| f32::from(s.item.height));
        (h / ROW_H).floor() as usize
    }

    pub fn set_scroll_rows(&mut self, rows: f64, cx: &mut Context<Self>) {
        self.scroll
            .0
            .borrow()
            .base_handle
            .set_offset(point(px(0.), px(-(rows as f32) * ROW_H)));
        cx.notify();
    }

    /// Runs the filter for `q`, returns the time `LogModel::filter` took (ms).
    pub fn run_filter(&mut self, q: &str, cx: &mut Context<Self>) -> f64 {
        self.query = q.to_string();
        let t = Instant::now();
        self.hits = self.model.filter(q);
        self.filter_ms = t.elapsed().as_secs_f64() * 1000.0;
        cx.notify();
        self.filter_ms
    }

    pub fn set_follow(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if on == self.follow {
            return;
        }
        self.follow = on;
        if on {
            let _g = self.rt.enter();
            self.feed = Some(spike_data::spawn_live_feed(self.store.clone(), 1000));
            self.follow_tick(window, cx);
        } else if let Some(h) = self.feed.take() {
            h.abort();
        }
        cx.notify();
    }

    /// Once per frame while follow is on: pull new lines, extend the filter result, stick to bottom.
    fn follow_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.follow {
            return;
        }
        let mask = self.changed.swap(0, Ordering::Relaxed);
        if mask != 0 {
            let services: Vec<usize> = (0..6).filter(|s| mask & (1 << s) != 0).collect();
            let old_len = self.model.len();
            let first = self.model.sync_changed(&self.store, &services);
            if first < old_len {
                self.hits = self.model.filter(&self.query);
            } else if self.model.len() > old_len {
                let more = self.model.filter_from(&self.query, old_len);
                self.hits.extend(more);
            }
            self.scroll.scroll_to_bottom();
            cx.notify();
        }
        let me = cx.entity();
        window.on_next_frame(move |window, cx| {
            me.update(cx, |this, cx| this.follow_tick(window, cx));
        });
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let q = self.query.clone();
        self.run_filter(&q, cx);
    }

    fn key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        if k.modifiers.platform || k.modifiers.control || k.modifiers.alt {
            return;
        }
        if k.key == "backspace" {
            if self.query.pop().is_some() {
                self.refilter(cx);
            }
        } else if let Some(ch) = &k.key_char {
            if !ch.chars().any(char::is_control) {
                self.query.push_str(ch);
                self.refilter(cx);
            }
        }
    }

    fn row(&self, ix: usize) -> AnyElement {
        let t = theme();
        let row = &self.model.rows()[self.hits[ix] as usize];
        let (bg, time_color) = match row.line.level {
            LogLevel::Warn => (Some(t.bg.warn), t.text.muted),
            LogLevel::Error => (Some(t.bg.error), t.text.muted),
            _ => (None, t.text.line_number),
        };
        let level_color = match row.line.level {
            LogLevel::Warn => t.status.warn,
            LogLevel::Error => t.text.error,
            _ => t.text.muted,
        };
        div()
            .w_full()
            .h(px(ROW_H))
            .flex()
            .flex_none()
            .items_center()
            .px(px(12.))
            .gap(px(12.))
            .whitespace_nowrap()
            .overflow_hidden()
            .when_some(bg, |d, b| d.bg(c(b)))
            .child(
                div()
                    .w(px(92.))
                    .flex_none()
                    .text_color(c(time_color))
                    .child(fmt_time(&row.line)),
            )
            .child(
                div()
                    .w(px(76.))
                    .flex_none()
                    .text_color(c(t.log_color(row.service_idx as usize)))
                    .child(LOG_SERVICES[row.service_idx as usize]),
            )
            .child(
                div()
                    .w(px(46.))
                    .flex_none()
                    .text_color(c(level_color))
                    .child(level_label(&row.line).to_string()),
            )
            .child(
                div()
                    .text_color(c(t.text.editor))
                    .child(row.line.text.clone()),
            )
            .into_any_element()
    }
}

impl Focusable for LogsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for LogsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme();
        let n = self.hits.len();
        let focused = self.focus.is_focused(_window);
        let chips = (0..6).map(|i| {
            let on = self.model.service_enabled(i);
            div()
                .id(("chip", i))
                .h(px(22.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(5.))
                .rounded(px(4.))
                .border_1()
                .border_color(c(t.border.button))
                .text_size(px(12.))
                .cursor_pointer()
                .when(on, |d| {
                    d.bg(c(t.bg.selection)).text_color(c(t.text.primary))
                })
                .when(!on, |d| d.text_color(c(t.text.muted)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let on = this.model.service_enabled(i);
                    this.model.set_service_enabled(i, !on);
                    this.refilter(cx);
                }))
                .child(
                    div()
                        .w(px(7.))
                        .h(px(7.))
                        .rounded_full()
                        .bg(c(t.log_color(i))),
                )
                .child(LOG_SERVICES[i])
        });
        let follow = self.follow;
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(c(t.bg.editor))
            .child(
                div()
                    .h(px(t.sizes.panel_header))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .bg(c(t.bg.panel))
                    .border_b_1()
                    .border_color(c(t.border.divider))
                    .text_size(px(12.))
                    .text_color(c(t.text.secondary))
                    .child(
                        div()
                            .id("filter")
                            .track_focus(&self.focus)
                            .on_key_down(cx.listener(|this, ev, _, cx| this.key_down(ev, cx)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    window.focus(&this.focus, cx);
                                }),
                            )
                            .w(px(240.))
                            .h(px(24.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .rounded(px(4.))
                            .border_1()
                            .border_color(c(if focused {
                                t.border.accent
                            } else {
                                t.border.button
                            }))
                            .bg(c(t.bg.editor))
                            .text_color(c(t.text.primary))
                            .child(if self.query.is_empty() && !focused {
                                div()
                                    .text_color(c(t.text.muted))
                                    .child("Filter log lines")
                                    .into_any_element()
                            } else {
                                div()
                                    .child(format!(
                                        "{}{}",
                                        self.query,
                                        if focused { "|" } else { "" }
                                    ))
                                    .into_any_element()
                            }),
                    )
                    .child(format!(
                        "{} hits · {:.1} ms",
                        self.hits.len(),
                        self.filter_ms
                    ))
                    .child(div().flex_1())
                    .children(chips)
                    .child(
                        div()
                            .id("follow")
                            .h(px(22.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .rounded(px(4.))
                            .cursor_pointer()
                            .when(follow, |d| {
                                d.bg(c(t.bg.accent_button)).text_color(c(t.text.on_accent))
                            })
                            .when(!follow, |d| {
                                d.border_1()
                                    .border_color(c(t.border.button))
                                    .text_color(c(t.text.secondary))
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                let on = !this.follow;
                                this.set_follow(on, window, cx);
                            }))
                            .child("Follow"),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .font_family(t.fonts.code_family)
                    .text_size(px(t.fonts.log_size))
                    .child(
                        uniform_list(
                            "log-rows",
                            n,
                            cx.processor(|this, range: Range<usize>, _w, _cx| {
                                range.map(|ix| this.row(ix)).collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.scroll)
                        .size_full(),
                    ),
            )
    }
}
