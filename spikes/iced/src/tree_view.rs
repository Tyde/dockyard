//! Screen 1: virtualized tree widget (custom `advanced::Widget`, only visible rows are painted).

use dockyard_core::HealthClass;
use dockyard_ui::theme::Theme;
use iced::advanced::widget::Tree;
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, renderer, text::Shaping};
use iced::keyboard::{self, Key, key::Named};
use iced::{Element, Event, Length, Rectangle, Size};
use spike_data::Row;

use crate::Msg;
use crate::ui::{self, INTER, LEFT, RIGHT, Viewport, color};

#[derive(Debug, Clone)]
pub enum TreeMsg {
    Click { index: usize, chevron: bool },
    Scroll(f32),
    Up,
    Down,
    Left,
    Right,
}

pub struct TreeView<'a> {
    pub rows: &'a [Row],
    pub selected: Option<usize>,
    pub offset: f32,
    pub theme: Theme,
    pub viewport: Viewport,
}

const INDENT: f32 = 14.0;
const PAD: f32 = 10.0;
const CHEVRON_W: f32 = 16.0;

impl<'a> Widget<Msg, iced::Theme, iced::Renderer> for TreeView<'a> {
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
        let rh = self.theme.sizes.tree_row;
        let bounds = layout.bounds();
        if let Some(d) = ui::wheel_px(event, rh)
            && cursor.is_over(bounds)
        {
            shell.publish(Msg::Tree(TreeMsg::Scroll(d)));
            shell.capture_event();
            return;
        }
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(p) = cursor.position_in(bounds) {
                    let index = ((p.y + self.offset) / rh) as usize;
                    if let Some(row) = self.rows.get(index) {
                        let chev_x = PAD + row.depth as f32 * INDENT;
                        let chevron = row.has_children && p.x >= chev_x && p.x < chev_x + CHEVRON_W;
                        shell.publish(Msg::Tree(TreeMsg::Click { index, chevron }));
                        shell.capture_event();
                    }
                }
            }
            Event::Keyboard(keyboard::Event::KeyPressed { key, .. }) => {
                let m = match key {
                    Key::Named(Named::ArrowUp) => Some(TreeMsg::Up),
                    Key::Named(Named::ArrowDown) => Some(TreeMsg::Down),
                    Key::Named(Named::ArrowLeft) => Some(TreeMsg::Left),
                    Key::Named(Named::ArrowRight) => Some(TreeMsg::Right),
                    _ => None,
                };
                if let Some(m) = m {
                    shell.publish(Msg::Tree(m));
                    shell.capture_event();
                }
            }
            _ => {}
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        let t = &self.theme;
        let b = layout.bounds();
        let rh = t.sizes.tree_row;
        let hover = cursor
            .position_in(b)
            .map(|p| ((p.y + self.offset) / rh) as usize);
        let first = (self.offset / rh).floor() as usize;
        let last = (((self.offset + b.height) / rh).ceil() as usize + 1).min(self.rows.len());
        renderer.with_layer(b, |r| {
            ui::rect(r, b.x, b.y, b.width, b.height, color(t.bg.panel));
            for i in first..last {
                let row = &self.rows[i];
                let y = b.y + i as f32 * rh - self.offset;
                let selected = self.selected == Some(i);
                let hovered = hover == Some(i);
                if selected {
                    ui::rect(r, b.x, y, b.width, rh, color(t.bg.selection));
                } else if hovered {
                    ui::rect(r, b.x, y, b.width, rh, color(t.bg.hover));
                }
                let x0 = b.x + PAD + row.depth as f32 * INDENT;
                if row.has_children {
                    let glyph = if row.expanded { "\u{25BE}" } else { "\u{25B8}" };
                    ui::text_at(
                        r,
                        glyph.into(),
                        x0,
                        y,
                        CHEVRON_W,
                        rh,
                        12.0,
                        INTER,
                        color(t.text.secondary),
                        LEFT,
                        Shaping::Advanced,
                        b,
                    );
                }
                // status dot
                let dx = x0 + CHEVRON_W + 2.0;
                let dy = y + (rh - 8.0) / 2.0;
                let class = row.health_class;
                if let Some(class) = class {
                    let exited = row.status_text.starts_with("exited");
                    let c = match class {
                        HealthClass::Ok => t.status.ok,
                        HealthClass::Warn => t.status.warn,
                        HealthClass::Error => t.status.error,
                        HealthClass::Neutral => t.text.muted,
                    };
                    if exited {
                        ui::rrect(
                            r,
                            dx,
                            dy,
                            8.0,
                            8.0,
                            4.0,
                            iced::Color::TRANSPARENT,
                            Some((color(c), 1.5)),
                        );
                    } else {
                        ui::rrect(r, dx, dy, 8.0, 8.0, 4.0, color(c), None);
                    }
                }
                let lx = dx + 16.0;
                let status_w = 140.0;
                ui::text_at(
                    r,
                    row.label.to_string(),
                    lx,
                    y,
                    (b.x + b.width - lx - status_w - PAD).max(0.0),
                    rh,
                    t.fonts.ui_size,
                    INTER,
                    color(t.text.primary),
                    LEFT,
                    Shaping::Basic,
                    b,
                );
                if !row.status_text.is_empty() {
                    let sc = match (class, selected || hovered) {
                        (Some(HealthClass::Warn), true) => t.text.warn_card_title,
                        (_, true) => t.text.secondary,
                        _ => t.text.muted,
                    };
                    ui::text_at(
                        r,
                        row.status_text.to_string(),
                        b.x + b.width - status_w - PAD,
                        y,
                        status_w,
                        rh,
                        12.0,
                        INTER,
                        color(sc),
                        RIGHT,
                        Shaping::Basic,
                        b,
                    );
                }
            }
        });
    }
}

impl<'a> From<TreeView<'a>> for Element<'a, Msg> {
    fn from(w: TreeView<'a>) -> Self {
        Element::new(w)
    }
}
