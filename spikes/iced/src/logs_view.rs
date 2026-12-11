//! Screen 2: virtualized log widget (custom `advanced::Widget`).

use dockyard_core::LogLevel;
use dockyard_ui::theme::Theme;
use iced::advanced::widget::Tree;
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, renderer, text::Shaping};
use iced::{Element, Event, Length, Rectangle, Size};
use spike_data::{LogModel, fmt_time, level_label};

use crate::Msg;
use crate::ui::{self, LEFT, MONO, Viewport, color};

pub const ROW_H: f32 = 20.0;

pub struct LogsView<'a> {
    pub model: &'a LogModel,
    pub hits: &'a [u32],
    pub offset: f32,
    pub theme: Theme,
    pub viewport: Viewport,
}

impl<'a> Widget<Msg, iced::Theme, iced::Renderer> for LogsView<'a> {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let size = limits.max();
        self.viewport.set(size);
        layout::Node::new(size)
    }

    fn update(
        &mut self,
        _tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Msg>,
        _viewport: &Rectangle,
    ) {
        if let Some(d) = ui::wheel_px(event, ROW_H)
            && cursor.is_over(layout.bounds())
        {
            shell.publish(Msg::LogsScroll(d));
            shell.capture_event();
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        let t = &self.theme;
        let b = layout.bounds();
        let cw = t.fonts.log_size * 0.6;
        let first = (self.offset / ROW_H).floor() as usize;
        let last = (((self.offset + b.height) / ROW_H).ceil() as usize + 1).min(self.hits.len());
        let size = t.fonts.log_size;
        let (x_time, x_svc, x_lvl, x_msg) = (
            b.x + 12.0,
            b.x + 12.0 + 12.0 * cw + 12.0,
            b.x + 12.0 + 12.0 * cw + 12.0 + 8.0 * cw + 12.0,
            b.x + 12.0 + 12.0 * cw + 12.0 + 8.0 * cw + 12.0 + 5.0 * cw + 12.0,
        );
        renderer.with_layer(b, |r| {
            ui::rect(r, b.x, b.y, b.width, b.height, color(t.bg.editor));
            for i in first..last {
                let row = &self.model.rows()[self.hits[i] as usize];
                let y = b.y + i as f32 * ROW_H - self.offset;
                let (tint, lvl_c) = match row.line.level {
                    LogLevel::Warn => (Some(t.bg.warn), t.status.warn),
                    LogLevel::Error => (Some(t.bg.error), t.text.error),
                    _ => (None, t.text.muted),
                };
                if let Some(c) = tint {
                    ui::rect(r, b.x, y, b.width, ROW_H, color(c));
                }
                let time_c = if tint.is_some() {
                    t.text.muted
                } else {
                    t.text.line_number
                };
                let svc = row.service_idx as usize;
                let mut draw = |s: String, x: f32, w: f32, c| {
                    ui::text_at(
                        r,
                        s,
                        x,
                        y,
                        w,
                        ROW_H,
                        size,
                        MONO,
                        color(c),
                        LEFT,
                        Shaping::Basic,
                        b,
                    );
                };
                draw(fmt_time(&row.line), x_time, 12.0 * cw, time_c);
                draw(
                    spike_data::LOG_SERVICES[svc].to_string(),
                    x_svc,
                    8.0 * cw,
                    t.log_color(svc),
                );
                draw(level_label(&row.line).to_string(), x_lvl, 5.0 * cw, lvl_c);
                draw(
                    row.line.text.clone(),
                    x_msg,
                    (b.x + b.width - x_msg).max(0.0),
                    t.text.primary,
                );
            }
        });
    }
}

impl<'a> From<LogsView<'a>> for Element<'a, Msg> {
    fn from(w: LogsView<'a>) -> Self {
        Element::new(w)
    }
}
