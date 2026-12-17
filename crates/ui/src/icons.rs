//! JetBrains New UI vector icons drawn cleanly via `iced::widget::canvas`.

use iced::widget::canvas::{self, LineCap, LineJoin, Path, Stroke};
use iced::{Element, Point, Rectangle, mouse};

use crate::{color, theme::Rgba};

#[derive(Clone, Copy)]
enum Glyph {
    ChevronDown,
    Play,
    Stop,
    Restart,
    MoreVertical,
    Plus,
    FolderOpen,
    Reload,
    FileImport,
    TemplateBlank,
    TemplateWeb,
    TemplateDb,
    TemplateCache,
    TemplateLayers,
    Gear,
}

struct VectorIcon {
    glyph: Glyph,
    tint: Rgba,
}

impl<M> canvas::Program<M> for VectorIcon {
    type State = ();

    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &iced::Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let w = bounds.width;
        let h = bounds.height;
        let p = |x: f32, y: f32| Point::new(x * w / 16.0, y * h / 16.0);
        let c = color(self.tint);
        let stroke = Stroke::default()
            .with_width(1.4)
            .with_line_cap(LineCap::Round)
            .with_line_join(LineJoin::Round)
            .with_color(c);

        match self.glyph {
            Glyph::ChevronDown => {
                let path = Path::new(|b| {
                    b.move_to(p(4.0, 6.2));
                    b.line_to(p(8.0, 10.2));
                    b.line_to(p(12.0, 6.2));
                });
                frame.stroke(&path, stroke);
            }
            Glyph::Play => {
                let path = Path::new(|b| {
                    b.move_to(p(4.5, 3.0));
                    b.line_to(p(13.0, 8.0));
                    b.line_to(p(4.5, 13.0));
                    b.close();
                });
                frame.fill(&path, c);
            }
            Glyph::Stop => {
                let path = Path::rounded_rectangle(
                    p(3.5, 3.5),
                    iced::Size::new(w * 9.0 / 16.0, h * 9.0 / 16.0),
                    (w * 1.5 / 16.0).into(),
                );
                frame.fill(&path, c);
            }
            Glyph::Restart => {
                let arc = Path::new(|b| {
                    b.move_to(p(12.2, 5.2));
                    b.line_to(p(12.8, 3.0));
                    b.move_to(p(12.2, 5.2));
                    b.line_to(p(10.0, 5.2));
                    b.move_to(p(12.2, 5.2));
                    b.quadratic_curve_to(p(8.2, 2.0), p(4.5, 4.8));
                    b.quadratic_curve_to(p(2.0, 8.2), p(4.8, 12.0));
                    b.quadratic_curve_to(p(8.5, 14.5), p(12.2, 11.4));
                });
                frame.stroke(&arc, stroke);
            }
            Glyph::MoreVertical => {
                for y in [4.0, 8.0, 12.0] {
                    frame.fill(&Path::circle(p(8.0, y), w * 1.1 / 16.0), c);
                }
            }
            Glyph::Plus => {
                let path = Path::new(|b| {
                    b.move_to(p(8.0, 3.2));
                    b.line_to(p(8.0, 12.8));
                    b.move_to(p(3.2, 8.0));
                    b.line_to(p(12.8, 8.0));
                });
                frame.stroke(&path, stroke);
            }
            Glyph::FolderOpen => {
                let path = Path::new(|b| {
                    b.move_to(p(2.2, 4.5));
                    b.line_to(p(2.2, 12.5));
                    b.line_to(p(13.8, 12.5));
                    b.line_to(p(13.8, 5.8));
                    b.line_to(p(8.2, 5.8));
                    b.line_to(p(6.8, 4.0));
                    b.line_to(p(2.7, 4.0));
                    b.close();
                });
                frame.stroke(&path, stroke);
            }
            Glyph::Reload => {
                let path = Path::new(|b| {
                    b.move_to(p(12.8, 3.6));
                    b.line_to(p(12.8, 6.5));
                    b.line_to(p(9.9, 6.5));
                    b.move_to(p(12.5, 6.2));
                    b.quadratic_curve_to(p(8.5, 2.5), p(4.2, 5.2));
                    b.move_to(p(3.2, 12.4));
                    b.line_to(p(3.2, 9.5));
                    b.line_to(p(6.1, 9.5));
                    b.move_to(p(3.5, 9.8));
                    b.quadratic_curve_to(p(7.5, 13.5), p(11.8, 10.8));
                });
                frame.stroke(&path, stroke);
            }
            Glyph::FileImport => {
                let path = Path::new(|b| {
                    b.move_to(p(4.0, 2.5));
                    b.line_to(p(10.0, 2.5));
                    b.line_to(p(12.8, 5.3));
                    b.line_to(p(12.8, 13.5));
                    b.line_to(p(4.0, 13.5));
                    b.close();
                    b.move_to(p(9.8, 2.5));
                    b.line_to(p(9.8, 5.5));
                    b.line_to(p(12.8, 5.5));
                    b.move_to(p(6.5, 9.5));
                    b.line_to(p(10.3, 9.5));
                    b.move_to(p(8.7, 7.8));
                    b.line_to(p(10.4, 9.5));
                    b.line_to(p(8.7, 11.2));
                });
                frame.stroke(&path, stroke);
            }
            Glyph::TemplateBlank => {
                let path = Path::new(|b| {
                    b.move_to(p(4.0, 2.5));
                    b.line_to(p(10.0, 2.5));
                    b.line_to(p(12.8, 5.3));
                    b.line_to(p(12.8, 13.5));
                    b.line_to(p(4.0, 13.5));
                    b.close();
                    b.move_to(p(9.8, 2.5));
                    b.line_to(p(9.8, 5.5));
                    b.line_to(p(12.8, 5.5));
                });
                frame.stroke(&path, stroke);
            }
            Glyph::TemplateWeb => {
                let path = Path::new(|b| {
                    b.circle(p(8.0, 8.0), w * 5.2 / 16.0);
                    b.move_to(p(2.8, 8.0));
                    b.line_to(p(13.2, 8.0));
                    b.move_to(p(8.0, 2.8));
                    b.quadratic_curve_to(p(5.2, 8.0), p(8.0, 13.2));
                    b.move_to(p(8.0, 2.8));
                    b.quadratic_curve_to(p(10.8, 8.0), p(8.0, 13.2));
                });
                frame.stroke(&path, stroke);
            }
            Glyph::TemplateDb => {
                let path = Path::new(|b| {
                    b.move_to(p(3.5, 4.5));
                    b.quadratic_curve_to(p(8.0, 2.5), p(12.5, 4.5));
                    b.quadratic_curve_to(p(8.0, 6.5), p(3.5, 4.5));
                    b.move_to(p(3.5, 4.5));
                    b.line_to(p(3.5, 11.5));
                    b.quadratic_curve_to(p(8.0, 13.5), p(12.5, 11.5));
                    b.line_to(p(12.5, 4.5));
                    b.move_to(p(3.5, 8.0));
                    b.quadratic_curve_to(p(8.0, 10.0), p(12.5, 8.0));
                });
                frame.stroke(&path, stroke);
            }
            Glyph::TemplateCache => {
                let path = Path::new(|b| {
                    b.move_to(p(9.2, 2.2));
                    b.line_to(p(4.2, 8.8));
                    b.line_to(p(8.0, 8.8));
                    b.line_to(p(6.8, 13.8));
                    b.line_to(p(11.8, 7.2));
                    b.line_to(p(8.0, 7.2));
                    b.close();
                });
                frame.stroke(&path, stroke);
            }
            Glyph::TemplateLayers => {
                let path = Path::new(|b| {
                    b.move_to(p(8.0, 2.8));
                    b.line_to(p(13.2, 5.6));
                    b.line_to(p(8.0, 8.4));
                    b.line_to(p(2.8, 5.6));
                    b.close();
                    b.move_to(p(2.8, 8.5));
                    b.line_to(p(8.0, 11.3));
                    b.line_to(p(13.2, 8.5));
                    b.move_to(p(2.8, 11.2));
                    b.line_to(p(8.0, 14.0));
                    b.line_to(p(13.2, 11.2));
                });
                frame.stroke(&path, stroke);
            }
            Glyph::Gear => {
                let ring = Path::circle(p(8.0, 8.0), w * 2.6 / 16.0);
                frame.stroke(&ring, stroke);
                let teeth = Path::new(|b| {
                    for step in 0..8 {
                        let angle = step as f32 * std::f32::consts::FRAC_PI_4;
                        let (sin, cos) = angle.sin_cos();
                        b.move_to(p(8.0 + 4.6 * cos, 8.0 + 4.6 * sin));
                        b.line_to(p(8.0 + 6.4 * cos, 8.0 + 6.4 * sin));
                    }
                });
                frame.stroke(&teeth, stroke);
            }
        }
        vec![frame.into_geometry()]
    }
}

fn render<'a, M: 'a>(glyph: Glyph, size: f32, tint: Rgba) -> Element<'a, M> {
    iced::widget::canvas(VectorIcon { glyph, tint })
        .width(size)
        .height(size)
        .into()
}

pub(crate) fn chevron_down<'a, M: 'a>(tint: Rgba) -> Element<'a, M> {
    render(Glyph::ChevronDown, 10.0, tint)
}

pub(crate) fn play<'a, M: 'a>(tint: Rgba) -> Element<'a, M> {
    render(Glyph::Play, 13.0, tint)
}

pub(crate) fn stop<'a, M: 'a>(tint: Rgba) -> Element<'a, M> {
    render(Glyph::Stop, 12.0, tint)
}

pub(crate) fn restart<'a, M: 'a>(tint: Rgba) -> Element<'a, M> {
    render(Glyph::Restart, 13.0, tint)
}

pub(crate) fn more_vertical<'a, M: 'a>(tint: Rgba) -> Element<'a, M> {
    render(Glyph::MoreVertical, 13.0, tint)
}

pub(crate) fn plus<'a, M: 'a>(tint: Rgba) -> Element<'a, M> {
    render(Glyph::Plus, 14.0, tint)
}

pub(crate) fn folder_open<'a, M: 'a>(tint: Rgba) -> Element<'a, M> {
    render(Glyph::FolderOpen, 14.0, tint)
}

pub(crate) fn reload<'a, M: 'a>(tint: Rgba) -> Element<'a, M> {
    render(Glyph::Reload, 13.0, tint)
}

pub(crate) fn file_import<'a, M: 'a>(tint: Rgba) -> Element<'a, M> {
    render(Glyph::FileImport, 14.0, tint)
}

pub(crate) fn gear<'a, M: 'a>(tint: Rgba) -> Element<'a, M> {
    render(Glyph::Gear, 15.0, tint)
}

pub(crate) fn template_icon<'a, M: 'a>(id: &str, tint: Rgba) -> Element<'a, M> {
    let glyph = match id {
        "nginx" => Glyph::TemplateWeb,
        "postgres" => Glyph::TemplateDb,
        "redis" => Glyph::TemplateCache,
        "webapp" => Glyph::TemplateLayers,
        _ => Glyph::TemplateBlank,
    };
    render(glyph, 16.0, tint)
}
