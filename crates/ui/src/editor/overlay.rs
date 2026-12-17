use super::{CELL, GUTTER, Message, PAD, ROW};
use crate::{T, color};
use dockyard_editor::Decorations;
use iced::advanced::text::{Alignment, LineHeight, Shaping};
use iced::mouse;
use iced::widget::canvas::{self, Event};
use iced::{Font, Pixels, Point, Rectangle, Size, alignment};
use std::ops::Range;

pub(super) struct Overlay<'a> {
    pub(super) doc_key: (u64, usize),
    pub(super) source: &'a str,
    pub(super) decorations: &'a Decorations,
    pub(super) current: usize,
    pub(super) hovered_range: Option<Range<usize>>,
    /// Find matches to paint, and the index of the current one.
    pub(super) matches: &'a [Range<usize>],
    pub(super) current_match: Option<usize>,
}

#[derive(Default)]
pub(super) struct CursorTrack {
    last_doc: Option<(u64, usize)>,
    last_cell: Option<(usize, usize)>,
    dragging: bool,
}

impl Overlay<'_> {
    fn line_at(&self, y: f32) -> Option<usize> {
        (y >= PAD)
            .then_some(((y - PAD) / ROW).floor() as usize)
            .filter(|line| *line < self.source.split('\n').count())
    }

    fn cell_at(&self, p: Point) -> Option<(usize, usize)> {
        if p.x < GUTTER || p.y < PAD {
            return None;
        }
        let line = self.line_at(p.y)?;
        let col = ((p.x - GUTTER) / CELL).floor() as usize;
        let line_len = self.source.split('\n').nth(line)?.chars().count();
        (col < line_len).then_some((line, col))
    }
}

impl canvas::Program<Message> for Overlay<'_> {
    type State = CursorTrack;

    fn update(
        &self,
        state: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        if state.last_doc != Some(self.doc_key) {
            state.last_doc = Some(self.doc_key);
            state.last_cell = None;
            state.dragging = false;
        }
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(position) = cursor.position_in(bounds) {
                    if position.x < GUTTER {
                        if let Some(line) = self.line_at(position.y)
                            && let Some(gutter) =
                                self.decorations.gutters.iter().find(|g| g.line == line)
                        {
                            return Some(
                                canvas::Action::publish(Message::Inspect(gutter.target.clone()))
                                    .and_capture(),
                            );
                        }
                        return None;
                    }
                    state.dragging = true;
                    return Some(canvas::Action::publish(Message::HoverDismiss));
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                state.dragging = false;
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                if state.dragging {
                    return None;
                }
                let next = cursor.position_in(bounds).and_then(|p| self.cell_at(p));
                if next != state.last_cell {
                    state.last_cell = next;
                    let msg = match next {
                        Some((line, col)) => Message::HoverAt { line, col },
                        None => Message::HoverLeaveCode,
                    };
                    return Some(canvas::Action::publish(msg));
                }
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                state.dragging = false;
                if state.last_cell.take().is_some() {
                    return Some(canvas::Action::publish(Message::HoverLeaveCode));
                }
            }
            _ => {}
        }
        None
    }

    fn draw(
        &self,
        _: &CursorTrack,
        renderer: &iced::Renderer,
        _: &iced::Theme,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let u = T.sizes.unit;
        let lines: Vec<&str> = self.source.split('\n').collect();
        let hovered = cursor
            .position_in(bounds)
            .and_then(|p| (p.x < GUTTER).then(|| self.line_at(p.y)).flatten());

        // Map diagnostic start bytes to 0-based line indices for gutter warning diamonds.
        let mut diag_lines = Vec::new();
        for diagnostic in &self.decorations.diagnostics {
            if diagnostic.range.start <= self.source.len()
                && self.source.is_char_boundary(diagnostic.range.start)
            {
                let line = self.source[..diagnostic.range.start]
                    .bytes()
                    .filter(|b| *b == b'\n')
                    .count();
                if !diag_lines.contains(&line) {
                    diag_lines.push(line);
                }
            }
        }

        // Subtle current-line highlight across the code area.
        if self.current < lines.len() {
            let y = PAD + self.current as f32 * ROW;
            frame.fill_rectangle(
                Point::new(GUTTER - u, y),
                Size::new((bounds.width - (GUTTER - u)).max(0.0), ROW),
                iced::Color::from_rgba(0.60, 0.67, 0.85, 0.065),
            );
        }

        // Find matches. Translucent, because this layer paints above the text.
        if !self.matches.is_empty() {
            let mut starts = Vec::with_capacity(lines.len());
            let mut offset = 0;
            for line in &lines {
                starts.push(offset);
                offset += line.len() + 1;
            }
            for (index, range) in self.matches.iter().enumerate() {
                let fill = if self.current_match == Some(index) {
                    T.bg.search_match_current
                } else {
                    T.bg.search_match
                };
                let mut line = starts
                    .partition_point(|start| *start <= range.start)
                    .saturating_sub(1);
                while line < lines.len() && starts[line] < range.end {
                    let line_start = starts[line];
                    let line_end = line_start + lines[line].len();
                    let from = range.start.max(line_start);
                    let to = range.end.min(line_end);
                    if from < to {
                        let x1 =
                            GUTTER + self.source[line_start..from].chars().count() as f32 * CELL;
                        let x2 = GUTTER + self.source[line_start..to].chars().count() as f32 * CELL;
                        frame.fill_rectangle(
                            Point::new(x1, PAD + line as f32 * ROW + 1.0),
                            Size::new((x2 - x1).max(0.0), ROW - 2.0),
                            color(fill),
                        );
                    }
                    line += 1;
                }
            }
        }

        // Subtle JetBrains-style hover highlight under the active hovered token.
        if let Some(range) = &self.hovered_range
            && range.start < range.end
            && self.source.get(range.clone()).is_some()
        {
            let mut line_start = 0;
            for (line, text) in lines.iter().enumerate() {
                let line_end = line_start + text.len();
                let from = range.start.max(line_start);
                let to = range.end.min(line_end);
                if from < to {
                    let start_col = self.source[line_start..from].chars().count() as f32;
                    let end_col = self.source[line_start..to].chars().count() as f32;
                    let x1 = GUTTER + start_col * CELL;
                    let x2 = GUTTER + end_col * CELL;
                    let y = PAD + line as f32 * ROW;
                    frame.fill_rectangle(
                        Point::new(x1, y + 1.0),
                        Size::new((x2 - x1).max(0.0), ROW - 2.0),
                        iced::Color::from_rgba(0.33, 0.54, 0.97, 0.14),
                    );
                    frame.fill_rectangle(
                        Point::new(x1, y + ROW - 1.5),
                        Size::new((x2 - x1).max(0.0), 1.0),
                        iced::Color::from_rgba(0.33, 0.54, 0.97, 0.45),
                    );
                }
                line_start = line_end + 1;
            }
        }

        // 1px vertical gutter divider separating line numbers/icons from code.
        frame.fill_rectangle(
            Point::new(GUTTER - u * 1.5, 0.0),
            Size::new(1.0, bounds.height),
            color(T.border.divider),
        );

        for (line, content) in lines.iter().enumerate() {
            let y = PAD + line as f32 * ROW;
            let baseline = y + ROW / 2.0;
            let number_color = color(if line == self.current {
                T.text.secondary
            } else {
                T.text.line_number
            });
            frame.fill_text(canvas::Text {
                content: (line + 1).to_string(),
                position: Point::new(u * 9.5, baseline),
                max_width: u * 8.5,
                color: number_color,
                size: Pixels(T.fonts.code_size),
                line_height: LineHeight::Absolute(Pixels(ROW)),
                font: Font::with_name(T.fonts.code_family),
                align_x: Alignment::Right,
                align_y: alignment::Vertical::Center,
                shaping: Shaping::Advanced,
            });

            let has_gutter = self.decorations.gutters.iter().any(|g| g.line == line);
            if has_gutter {
                let active = hovered == Some(line);
                let x = u * 12.5;
                if active {
                    let pill = canvas::Path::rounded_rectangle(
                        Point::new(x - u * 1.75, baseline - u * 1.75),
                        Size::new(u * 3.5, u * 3.5),
                        3.0.into(),
                    );
                    frame.fill(&pill, color(T.bg.hover));
                }
                let half = CELL * 0.5;
                let tri = canvas::Path::new(|path| {
                    path.move_to(Point::new(x - half * 0.7, baseline - half));
                    path.line_to(Point::new(x + half * 0.9, baseline));
                    path.line_to(Point::new(x - half * 0.7, baseline + half));
                    path.close();
                });
                frame.fill(
                    &tri,
                    color(if active {
                        T.text.on_accent
                    } else {
                        T.status.ok
                    }),
                );
            } else if diag_lines.contains(&line) {
                let x = u * 12.5;
                let r = CELL * 0.48;
                let diamond = canvas::Path::new(|path| {
                    path.move_to(Point::new(x, baseline - r));
                    path.line_to(Point::new(x + r, baseline));
                    path.line_to(Point::new(x, baseline + r));
                    path.line_to(Point::new(x - r, baseline));
                    path.close();
                });
                frame.fill(&diamond, color(T.status.warn));
            }

            if let Some(inlay) = self.decorations.inlays.iter().find(|d| d.line == line) {
                let char_count = content.chars().count() as f32;
                let pill_x = GUTTER + char_count * CELL + CELL * 2.0;
                let pill_h = ROW - 3.0;
                let pill_y = y + 1.5;
                let hint_size = 11.0;
                match inlay.kind {
                    dockyard_editor::InlayKind::Status(health) => {
                        let dot_r = 3.0;
                        let text_w = inlay.text.chars().count() as f32 * (hint_size * 0.56);
                        let pill_w = u * 1.5 + dot_r * 2.0 + u * 1.25 + text_w + u * 1.75;
                        let pill = canvas::Path::rounded_rectangle(
                            Point::new(pill_x, pill_y),
                            Size::new(pill_w, pill_h),
                            4.0.into(),
                        );
                        frame.fill(&pill, color(T.bg.panel));
                        let border_color = match health {
                            dockyard_core::HealthClass::Error => T.border.error_hint,
                            _ => T.border.divider,
                        };
                        frame.stroke(
                            &pill,
                            canvas::Stroke::default()
                                .with_width(1.0)
                                .with_color(color(border_color)),
                        );
                        let dot_cx = pill_x + u * 1.5 + dot_r;
                        let dot = canvas::Path::circle(Point::new(dot_cx, baseline), dot_r);
                        let dot_color = color(match health {
                            dockyard_core::HealthClass::Ok => T.status.ok,
                            dockyard_core::HealthClass::Warn => T.status.warn,
                            dockyard_core::HealthClass::Error => T.status.error,
                            dockyard_core::HealthClass::Neutral => T.text.muted,
                        });
                        if matches!(
                            health,
                            dockyard_core::HealthClass::Error | dockyard_core::HealthClass::Neutral
                        ) {
                            frame.stroke(
                                &dot,
                                canvas::Stroke::default()
                                    .with_width(1.5)
                                    .with_color(dot_color),
                            );
                        } else {
                            frame.fill(&dot, dot_color);
                        }
                        let text_color = color(match health {
                            dockyard_core::HealthClass::Warn => T.status.warn,
                            _ => T.text.secondary,
                        });
                        frame.fill_text(canvas::Text {
                            content: inlay.text.clone(),
                            position: Point::new(dot_cx + dot_r + u * 1.25, baseline),
                            max_width: (bounds.width - (dot_cx + dot_r + u * 1.25)).max(0.0),
                            color: text_color,
                            size: Pixels(hint_size),
                            line_height: LineHeight::Absolute(Pixels(ROW)),
                            font: Font::with_name(T.fonts.ui_family),
                            align_x: Alignment::Left,
                            align_y: alignment::Vertical::Center,
                            shaping: Shaping::Advanced,
                        });
                    }
                    dockyard_editor::InlayKind::VirtualValue { unresolved } => {
                        let cw = hint_size * 0.6;
                        let text_w = inlay.text.chars().count() as f32 * cw;
                        let pill_w = u * 1.5 + text_w + u * 1.5;
                        let pill = canvas::Path::rounded_rectangle(
                            Point::new(pill_x, pill_y),
                            Size::new(pill_w, pill_h),
                            4.0.into(),
                        );
                        frame.fill(
                            &pill,
                            color(if unresolved { T.bg.warn } else { T.bg.panel }),
                        );
                        frame.stroke(
                            &pill,
                            canvas::Stroke::default().with_width(1.0).with_color(color(
                                if unresolved {
                                    T.status.warn
                                } else {
                                    T.border.divider
                                },
                            )),
                        );
                        frame.fill_text(canvas::Text {
                            content: inlay.text.clone(),
                            position: Point::new(pill_x + u * 1.5, baseline),
                            max_width: (bounds.width - (pill_x + u * 1.5)).max(0.0),
                            color: color(if unresolved {
                                T.status.warn
                            } else {
                                T.text.link_on_panel
                            }),
                            size: Pixels(hint_size),
                            line_height: LineHeight::Absolute(Pixels(ROW)),
                            font: Font::with_name(T.fonts.code_family),
                            align_x: Alignment::Left,
                            align_y: alignment::Vertical::Center,
                            shaping: Shaping::Advanced,
                        });
                    }
                }
            }
        }

        for diagnostic in &self.decorations.diagnostics {
            if diagnostic.range.start > diagnostic.range.end
                || self.source.get(diagnostic.range.clone()).is_none()
            {
                continue;
            }
            let color = color(T.status.warn);
            let start = diagnostic.range.start;
            let end = diagnostic.range.end;
            let mut line_start = 0;
            for (line, text) in lines.iter().enumerate() {
                let line_end = line_start + text.len();
                let from = start.max(line_start);
                let to = end.min(line_end);
                if from < to {
                    let start_col = self.source[line_start..from].chars().count() as f32;
                    let end_col = self.source[line_start..to].chars().count() as f32;
                    let x1 = GUTTER + start_col * CELL;
                    let x2 = GUTTER + end_col * CELL;
                    let y = PAD + line as f32 * ROW + ROW - 2.0;
                    let path = canvas::Path::new(|path| {
                        let step = (CELL / 2.0).max(1.0);
                        let mut x = x1;
                        let mut up = true;
                        path.move_to(Point::new(x, y));
                        while x < x2 {
                            x = (x + step).min(x2);
                            path.line_to(Point::new(x, y + if up { -1.5 } else { 1.5 }));
                            up = !up;
                        }
                    });
                    frame.stroke(
                        &path,
                        canvas::Stroke::default().with_width(1.0).with_color(color),
                    );
                }
                line_start = line_end + 1;
            }
        }

        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        _: &CursorTrack,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if cursor.position_in(bounds).is_some_and(|p| {
            p.x < GUTTER
                && self
                    .line_at(p.y)
                    .is_some_and(|line| self.decorations.gutters.iter().any(|g| g.line == line))
        }) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dockyard_core::{BackendId, ResourceId, ResourceKind};
    use dockyard_editor::Gutter;
    use iced::widget::canvas::Program;

    #[test]
    fn only_decorated_gutter_clicks_select_a_resource_after_scrolling() {
        let target = ResourceId::new(
            &BackendId("demo".into()),
            ResourceKind::ComposeService,
            "demo/api",
        );
        let decorations = Decorations {
            gutters: vec![Gutter {
                line: 2,
                target: target.clone(),
            }],
            ..Default::default()
        };
        let overlay = Overlay {
            doc_key: (1, 0),
            source: "\nservices:\n  api:\n",
            decorations: &decorations,
            current: 0,
            hovered_range: None,
            matches: &[],
            current_match: None,
        };
        let bounds = Rectangle {
            x: 100.,
            y: -ROW,
            width: 600.,
            height: 5. * ROW,
        };
        let mut state = CursorTrack::default();
        let mut click = |x, y| {
            overlay.update(
                &mut state,
                &Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                bounds,
                mouse::Cursor::Available(Point::new(bounds.x + x, bounds.y + y)),
            )
        };
        let y = PAD + 2.5 * ROW;
        let non_gutter = click(GUTTER + CELL, y).unwrap().into_inner();
        assert_eq!(non_gutter.2, iced::event::Status::Ignored);
        assert!(matches!(non_gutter.0, Some(Message::HoverDismiss)));
        assert!(click(CELL, y - ROW).is_none());
        let (msg, _, status) = click(CELL, y).unwrap().into_inner();
        assert_eq!(status, iced::event::Status::Captured);
        assert!(matches!(msg,Some(Message::Inspect(id)) if id == target));
    }

    #[test]
    fn hover_tracking_is_cell_throttled_and_never_captures() {
        let decorations = Decorations::default();
        let overlay = Overlay {
            doc_key: (1, 0),
            source: "services:\n  api:\n",
            decorations: &decorations,
            current: 0,
            hovered_range: None,
            matches: &[],
            current_match: None,
        };
        let bounds = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 600.0,
            height: 200.0,
        };
        let mut state = CursorTrack::default();
        let move_to = |state: &mut CursorTrack, x, y| {
            overlay.update(
                state,
                &Event::Mouse(mouse::Event::CursorMoved {
                    position: Point::new(x, y),
                }),
                bounds,
                mouse::Cursor::Available(Point::new(x, y)),
            )
        };

        // First move onto cell (0, 2) emits HoverAt without capturing.
        let (msg, _, status) = move_to(&mut state, GUTTER + CELL * 2.2, PAD + 4.0)
            .unwrap()
            .into_inner();
        assert_eq!(status, iced::event::Status::Ignored);
        assert!(matches!(msg, Some(Message::HoverAt { line: 0, col: 2 })));

        // Small sub-cell move within (0, 2) emits nothing.
        assert!(move_to(&mut state, GUTTER + CELL * 2.8, PAD + 6.0).is_none());

        // Move past end of line emits HoverLeaveCode without capturing.
        let (msg, _, status) = move_to(&mut state, GUTTER + CELL * 40.0, PAD + 4.0)
            .unwrap()
            .into_inner();
        assert_eq!(status, iced::event::Status::Ignored);
        assert!(matches!(msg, Some(Message::HoverLeaveCode)));
    }

    #[test]
    fn switching_doc_key_resets_cursor_track_for_same_coordinates() {
        let decorations = Decorations::default();
        let bounds = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 600.0,
            height: 200.0,
        };
        let mut state = CursorTrack::default();
        let x = GUTTER + CELL * 2.2;
        let y = PAD + 4.0;
        let move_event = Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(x, y),
        });
        let cursor = mouse::Cursor::Available(Point::new(x, y));

        let first = Overlay {
            doc_key: (1, 0),
            source: "services:\n  api:\n",
            decorations: &decorations,
            current: 0,
            hovered_range: None,
            matches: &[],
            current_match: None,
        };
        let (msg, _, _) = first
            .update(&mut state, &move_event, bounds, cursor)
            .unwrap()
            .into_inner();
        assert!(matches!(msg, Some(Message::HoverAt { line: 0, col: 2 })));
        // Same cell on same doc emits nothing.
        assert!(
            first
                .update(&mut state, &move_event, bounds, cursor)
                .is_none()
        );

        // Switching to another stack (doc_key (2, 0)) at the same coordinates emits HoverAt.
        let second = Overlay {
            doc_key: (2, 0),
            source: "services:\n  web:\n",
            decorations: &decorations,
            current: 0,
            hovered_range: None,
            matches: &[],
            current_match: None,
        };
        let (msg, _, _) = second
            .update(&mut state, &move_event, bounds, cursor)
            .unwrap()
            .into_inner();
        assert!(matches!(msg, Some(Message::HoverAt { line: 0, col: 2 })));
    }
}
