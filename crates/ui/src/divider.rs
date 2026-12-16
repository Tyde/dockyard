//! Draggable split-pane separators.

use iced::widget::canvas::{self, Action, Event, Frame, Geometry};
use iced::{Element, Length, Point, Rectangle, Size, Theme, mouse};

pub(super) const HIT: f32 = 5.0;

pub(super) fn vertical<'a, M: 'a>(on_drag: impl Fn(f32) -> M + 'a) -> Element<'a, M> {
    make(Axis::Vertical, on_drag)
}

pub(super) fn horizontal<'a, M: 'a>(on_drag: impl Fn(f32) -> M + 'a) -> Element<'a, M> {
    make(Axis::Horizontal, on_drag)
}

#[derive(Clone, Copy)]
enum Axis {
    Vertical,
    Horizontal,
}

fn make<'a, M: 'a>(axis: Axis, on_drag: impl Fn(f32) -> M + 'a) -> Element<'a, M> {
    canvas::Canvas::new(Divider { axis, on_drag })
        .width(if matches!(axis, Axis::Vertical) {
            Length::Fixed(HIT)
        } else {
            Length::Fill
        })
        .height(if matches!(axis, Axis::Horizontal) {
            Length::Fixed(HIT)
        } else {
            Length::Fill
        })
        .into()
}

struct Divider<F> {
    axis: Axis,
    on_drag: F,
}
impl<M, F: Fn(f32) -> M> canvas::Program<M> for Divider<F> {
    type State = Option<Point>;

    fn update(
        &self,
        last: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<Action<M>> {
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
                if cursor.is_over(bounds) =>
            {
                *last = cursor.position();
                Some(Action::request_redraw().and_capture())
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                let previous = last.as_mut()?;
                let delta = match self.axis {
                    Axis::Vertical => position.x - previous.x,
                    Axis::Horizontal => position.y - previous.y,
                };
                *previous = *position;
                Some(Action::publish((self.on_drag)(delta)).and_capture())
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                if last.take().is_some() =>
            {
                Some(Action::request_redraw().and_capture())
            }
            Event::Window(iced::window::Event::Unfocused) if last.take().is_some() => {
                Some(Action::request_redraw())
            }
            _ => None,
        }
    }

    fn mouse_interaction(
        &self,
        last: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if last.is_none() && !cursor.is_over(bounds) {
            return mouse::Interaction::default();
        }
        match self.axis {
            Axis::Vertical => mouse::Interaction::ResizingHorizontally,
            Axis::Horizontal => mouse::Interaction::ResizingVertically,
        }
    }

    fn draw(
        &self,
        last: &Self::State,
        renderer: &iced::Renderer,
        _: &Theme,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        use crate::{T, color};
        let mut frame = Frame::new(renderer, bounds.size());
        let active = last.is_some() || cursor.is_over(bounds);
        let width = if active { 3. } else { 1. };
        let inset = (HIT - width) / 2.;
        let (origin, size) = match self.axis {
            Axis::Vertical => (Point::new(inset, 0.), Size::new(width, bounds.height)),
            Axis::Horizontal => (Point::new(0., inset), Size::new(bounds.width, width)),
        };
        frame.fill_rectangle(
            origin,
            size,
            color(if active {
                T.border.accent
            } else {
                T.border.divider
            }),
        );
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canvas::Program;

    #[test]
    fn drag_tracks_window_coordinates_until_release_or_focus_loss() {
        let bounds = Rectangle::new(Point::ORIGIN, Size::new(HIT, 100.));
        let divider = Divider {
            axis: Axis::Vertical,
            on_drag: |delta| delta,
        };
        let mut last = None;
        let inside = mouse::Cursor::Available(Point::new(2., 10.));
        let outside = mouse::Cursor::Available(Point::new(32., 30.));
        let press = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        let moved = Event::Mouse(mouse::Event::CursorMoved {
            position: outside.position().unwrap(),
        });
        for stop in [
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            Event::Window(iced::window::Event::Unfocused),
        ] {
            assert!(divider.update(&mut last, &press, bounds, outside).is_none());
            divider.update(&mut last, &press, bounds, inside).unwrap();
            assert_eq!(
                divider.mouse_interaction(&last, bounds, outside),
                mouse::Interaction::ResizingHorizontally
            );
            let action = divider.update(&mut last, &moved, bounds, outside).unwrap();
            assert_eq!(action.into_inner().0, Some(30.));
            divider.update(&mut last, &stop, bounds, outside).unwrap();
            assert!(divider.update(&mut last, &moved, bounds, outside).is_none());
        }
    }
}
