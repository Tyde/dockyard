//! Shared drawing helpers and theme conversion.

use std::cell::Cell;
use std::rc::Rc;

use dockyard_ui::theme::Rgba;
use iced::advanced::renderer::Quad;
use iced::advanced::text::Renderer as TextRenderer;
use iced::advanced::text::{self, Alignment, LineHeight, Shaping, Text, Wrapping};
use iced::font::{Family, Weight};
use iced::{Border, Color, Event, Font, Pixels, Point, Rectangle, Size, alignment, mouse};

pub fn color(c: Rgba) -> Color {
    let [r, g, b, a] = c.to_f32();
    Color { r, g, b, a }
}

pub const INTER: Font = Font {
    family: Family::Name("Inter"),
    weight: Weight::Normal,
    stretch: iced::font::Stretch::Normal,
    style: iced::font::Style::Normal,
};
pub const INTER_MEDIUM: Font = Font {
    weight: Weight::Medium,
    ..INTER
};
pub const MONO: Font = Font {
    family: Family::Name("JetBrains Mono"),
    weight: Weight::Normal,
    stretch: iced::font::Stretch::Normal,
    style: iced::font::Style::Normal,
};

/// Viewport size reported by a virtualized widget during layout (logical px).
pub type Viewport = Rc<Cell<Size>>;

pub fn new_viewport() -> Viewport {
    Rc::new(Cell::new(Size::new(1440.0, 800.0)))
}

/// Fills a rectangle.
pub fn rect<R: iced::advanced::Renderer>(r: &mut R, x: f32, y: f32, w: f32, h: f32, c: Color) {
    r.fill_quad(
        Quad {
            bounds: Rectangle::new(Point::new(x, y), Size::new(w, h)),
            ..Quad::default()
        },
        c,
    );
}

/// Rounded rectangle with optional border.
#[allow(clippy::too_many_arguments)]
pub fn rrect<R: iced::advanced::Renderer>(
    r: &mut R,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    fill: Color,
    border: Option<(Color, f32)>,
) {
    let (bc, bw) = border.unwrap_or((Color::TRANSPARENT, 0.0));
    r.fill_quad(
        Quad {
            bounds: Rectangle::new(Point::new(x, y), Size::new(w, h)),
            border: Border {
                color: bc,
                width: bw,
                radius: radius.into(),
            },
            snap: false,
            ..Quad::default()
        },
        fill,
    );
}

/// Draws one line of text inside a box of height `h`, vertically centred.
#[allow(clippy::too_many_arguments)]
pub fn text_at<R: TextRenderer<Font = Font>>(
    r: &mut R,
    content: String,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    size: f32,
    font: Font,
    c: Color,
    align: Alignment,
    shaping: Shaping,
    clip: Rectangle,
) {
    r.fill_text(
        Text {
            content,
            bounds: Size::new(w, h),
            size: Pixels(size),
            line_height: LineHeight::Absolute(Pixels(h)),
            font,
            align_x: align,
            align_y: alignment::Vertical::Center,
            shaping,
            wrapping: Wrapping::None,
        },
        // iced anchors text at the alignment point: right edge for Right, vertical centre.
        Point::new(if align == RIGHT { x + w } else { x }, y + h / 2.0),
        c,
        clip,
    );
}

pub const LEFT: Alignment = text::Alignment::Left;
pub const RIGHT: Alignment = text::Alignment::Right;

/// Wheel delta in px (positive = content moves up, i.e. offset grows).
pub fn wheel_px(event: &Event, line_px: f32) -> Option<f32> {
    if let Event::Mouse(mouse::Event::WheelScrolled { delta }) = event {
        Some(match *delta {
            mouse::ScrollDelta::Lines { y, .. } => -y * line_px * 3.0,
            mouse::ScrollDelta::Pixels { y, .. } => -y,
        })
    } else {
        None
    }
}
