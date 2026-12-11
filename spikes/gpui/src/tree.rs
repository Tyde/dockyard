//! Screen 1: virtualized tree.

use std::ops::Range;

use dockyard_core::HealthClass;
use gpui::{
    AnyElement, App, Context, FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement,
    KeyBinding, MouseButton, ParentElement, Render, ScrollStrategy, Styled,
    UniformListScrollHandle, Window, actions, div, point, prelude::FluentBuilder, px, uniform_list,
};
use spike_data::TreeModel;

use crate::theme::{c, theme};

actions!(tree, [Up, Down, Left, Right]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", Up, Some("Tree")),
        KeyBinding::new("down", Down, Some("Tree")),
        KeyBinding::new("left", Left, Some("Tree")),
        KeyBinding::new("right", Right, Some("Tree")),
    ]);
}

pub struct TreeView {
    model: TreeModel,
    scroll: UniformListScrollHandle,
    pub focus: FocusHandle,
}

impl TreeView {
    pub fn new(mut model: TreeModel, cx: &mut Context<Self>) -> Self {
        model.expand_all();
        Self {
            model,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
        }
    }

    pub fn total_rows(&self) -> usize {
        self.model.visible_rows().len()
    }

    /// Rows that fit into the list viewport (known after the first layout).
    pub fn viewport_rows(&self) -> usize {
        let h = self
            .scroll
            .0
            .borrow()
            .last_item_size
            .map_or(0.0, |s| f32::from(s.item.height));
        (h / theme().sizes.tree_row).floor() as usize
    }

    /// Bench hook: sets the scroll offset to `rows * row_height`.
    pub fn set_scroll_rows(&mut self, rows: f64, cx: &mut Context<Self>) {
        let y = -(rows as f32) * theme().sizes.tree_row;
        self.scroll
            .0
            .borrow()
            .base_handle
            .set_offset(point(px(0.), px(y)));
        cx.notify();
    }

    fn scroll_to_selection(&self) {
        if let Some(i) = self.model.selected_index() {
            self.scroll.scroll_to_item(i, ScrollStrategy::Nearest);
        }
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = theme();
        let row = &self.model.visible_rows()[ix];
        let key = row.key;
        let selected = self.model.selected() == Some(key);
        let exited = row.status_text.starts_with("exited");
        let dot = match row.health_class {
            Some(HealthClass::Ok) => Some(t.status.ok),
            Some(HealthClass::Warn) => Some(t.status.warn),
            Some(HealthClass::Error) => Some(t.status.error),
            Some(HealthClass::Neutral) => Some(t.text.muted),
            None => None,
        };
        let status_color = match (row.health_class, selected) {
            (Some(HealthClass::Warn), true) => t.text.warn_card_title,
            (Some(HealthClass::Warn), false) => t.status.warn,
            (Some(HealthClass::Error), _) => t.text.error,
            (_, true) => t.text.secondary,
            _ => t.text.muted,
        };
        let has_children = row.has_children;
        let expanded = row.expanded;
        let indent = 8.0 + row.depth as f32 * 16.0;
        div()
            .id(("row", ix))
            .group("row")
            .w_full()
            .h(px(t.sizes.tree_row))
            .flex()
            .flex_none()
            .items_center()
            .pl(px(indent))
            .pr(px(10.))
            .gap(px(6.))
            .when(selected, |d| d.bg(c(t.bg.selection)))
            .when(!selected, |d| d.hover(|s| s.bg(c(t.bg.hover))))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.model.select(key);
                    window.focus(&this.focus, cx);
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(14.))
                    .h(px(14.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .text_size(px(9.))
                    .text_color(c(t.text.secondary))
                    .when(has_children, |d| {
                        d.child(if expanded { "▼" } else { "▶" }).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                this.model.toggle(key);
                                this.model.select(key);
                                window.focus(&this.focus, cx);
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                    }),
            )
            .child(
                div()
                    .w(px(8.))
                    .h(px(8.))
                    .flex_none()
                    .rounded_full()
                    .when_some(dot, |d, col| {
                        if exited {
                            d.border_2().border_color(c(t.status.error))
                        } else {
                            d.bg(c(col))
                        }
                    }),
            )
            .child(
                div()
                    .text_size(px(t.fonts.ui_size))
                    .text_color(c(t.text.primary))
                    .whitespace_nowrap()
                    .child(row.label.to_string()),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(c(status_color))
                    .when(!selected, |d| {
                        d.group_hover("row", |s| s.text_color(c(t.text.secondary)))
                    })
                    .whitespace_nowrap()
                    .child(row.status_text.to_string()),
            )
            .into_any_element()
    }
}

impl Focusable for TreeView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TreeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme();
        let n = self.model.visible_rows().len();
        div()
            .id("tree")
            .key_context("Tree")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Down, _, cx| {
                this.model.select_next();
                this.scroll_to_selection();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Up, _, cx| {
                this.model.select_prev();
                this.scroll_to_selection();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Left, _, cx| {
                this.model.select_parent();
                this.scroll_to_selection();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Right, _, cx| {
                this.model.expand_or_child();
                this.scroll_to_selection();
                cx.notify();
            }))
            .size_full()
            .bg(c(t.bg.editor))
            .child(
                uniform_list(
                    "tree-rows",
                    n,
                    cx.processor(|this, range: Range<usize>, _window, cx| {
                        range.map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.scroll)
                .size_full(),
            )
    }
}
