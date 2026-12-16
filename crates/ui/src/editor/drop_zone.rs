use iced::{Point, Rectangle, widget::pane_grid::Edge};

const BAND: f32 = 0.24;

pub(super) fn target(bounds: Rectangle, point: Point) -> Option<Edge> {
    let x = point.x - bounds.x;
    let y = point.y - bounds.y;

    if x < 0.0 || y < 0.0 || x >= bounds.width || y >= bounds.height {
        return None;
    }

    Some(if y < bounds.height * BAND {
        Edge::Top
    } else if y >= bounds.height * (1.0 - BAND) {
        Edge::Bottom
    } else if x < bounds.width / 2.0 {
        Edge::Left
    } else {
        Edge::Right
    })
}

pub(super) fn preview(bounds: Rectangle, edge: Edge) -> Rectangle {
    match edge {
        Edge::Left => Rectangle {
            width: bounds.width / 2.0,
            ..bounds
        },
        Edge::Right => Rectangle {
            x: bounds.x + bounds.width / 2.0,
            width: bounds.width / 2.0,
            ..bounds
        },
        Edge::Top => Rectangle {
            height: bounds.height / 2.0,
            ..bounds
        },
        Edge::Bottom => Rectangle {
            y: bounds.y + bounds.height / 2.0,
            height: bounds.height / 2.0,
            ..bounds
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_uses_offset_bounds_and_classifies_four_directions() {
        let bounds = Rectangle {
            x: 100.0,
            y: 200.0,
            width: 400.0,
            height: 300.0,
        };

        assert!(matches!(
            target(bounds, Point::new(110.0, 350.0)),
            Some(Edge::Left)
        ));
        assert!(matches!(
            target(bounds, Point::new(490.0, 350.0)),
            Some(Edge::Right)
        ));
        assert!(matches!(
            target(bounds, Point::new(300.0, 210.0)),
            Some(Edge::Top)
        ));
        assert!(matches!(
            target(bounds, Point::new(300.0, 490.0)),
            Some(Edge::Bottom)
        ));
        assert!(target(bounds, Point::new(50.0, 350.0)).is_none());
    }

    #[test]
    fn preview_returns_matching_half() {
        let bounds = Rectangle {
            x: 100.0,
            y: 200.0,
            width: 400.0,
            height: 300.0,
        };

        assert_eq!(
            preview(bounds, Edge::Left),
            Rectangle {
                x: 100.0,
                y: 200.0,
                width: 200.0,
                height: 300.0
            }
        );
        assert_eq!(
            preview(bounds, Edge::Right),
            Rectangle {
                x: 300.0,
                y: 200.0,
                width: 200.0,
                height: 300.0
            }
        );
        assert_eq!(
            preview(bounds, Edge::Top),
            Rectangle {
                x: 100.0,
                y: 200.0,
                width: 400.0,
                height: 150.0
            }
        );
        assert_eq!(
            preview(bounds, Edge::Bottom),
            Rectangle {
                x: 100.0,
                y: 350.0,
                width: 400.0,
                height: 150.0
            }
        );
    }
}
