//! Compact CPU and memory sparklines for the Container inspector, drawn from the Store's
//! stats ring with an iced canvas.

use crate::{T, color, theme::Rgba};
use dockyard_core::StatsSample;
use iced::{
    Alignment, Element, Length, Point, Rectangle, Size, mouse,
    widget::{Space, canvas, column, row, text},
};

/// Points drawn per line: the newest window is downsampled to at most this many.
pub(crate) const MAX_POINTS: usize = 120;
/// Seconds of history before the newest sample that the sparkline covers.
pub(crate) const WINDOW_SECS: i64 = 120;
/// Width and height of the canvas in design units (scaled like the rest of the inspector).
const WIDTH_UNITS: f32 = 30.0;
const HEIGHT_UNITS: f32 = 6.0;

/// Reduces `values` to at most `max` points, keeping each bucket's maximum so peaks survive.
pub(crate) fn downsample_max(values: &[f32], max: usize) -> Vec<f32> {
    if max == 0 {
        return Vec::new();
    }
    if values.len() <= max {
        return values.to_vec();
    }
    (0..max)
        .map(|i| {
            let start = i * values.len() / max;
            let end = ((i + 1) * values.len() / max).max(start + 1);
            values[start..end]
                .iter()
                .copied()
                .fold(f32::NEG_INFINITY, f32::max)
        })
        .collect()
}

/// Plotted values for one container. `mem_scale` is the memory value at the top of the axis:
/// the memory limit when known, otherwise the peak in the window.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Series {
    pub cpu: Vec<f32>,
    pub mem: Vec<f32>,
    pub mem_scale: f32,
}

fn finite(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// Builds the plotted series from samples ordered oldest first, keeping only the window
/// that ends at the newest sample.
pub(crate) fn series(samples: &[StatsSample], mem_limit: Option<u64>) -> Series {
    let Some(newest) = samples.last().map(|s| s.at.as_second()) else {
        return Series::default();
    };
    let window: Vec<&StatsSample> = samples
        .iter()
        .filter(|s| newest - s.at.as_second() <= WINDOW_SECS)
        .collect();
    let cpu: Vec<f32> = window.iter().map(|s| finite(s.cpu_percent)).collect();
    let mem: Vec<f32> = window.iter().map(|s| s.mem_bytes as f32).collect();
    let cpu = downsample_max(&cpu, MAX_POINTS);
    let mem = downsample_max(&mem, MAX_POINTS);
    let peak = mem.iter().copied().fold(0.0, f32::max);
    let mem_scale = mem_limit
        .filter(|limit| *limit > 0)
        .map_or(peak, |limit| limit as f32)
        .max(1.0);
    Series {
        cpu,
        mem,
        mem_scale,
    }
}

struct Sparkline {
    series: Series,
}

/// Maps values onto the canvas: `top` is the value at the top edge, zero the bottom edge.
fn points(values: &[f32], top: f32, size: Size) -> Vec<Point> {
    let n = values.len();
    values
        .iter()
        .enumerate()
        .map(|(i, value)| {
            let x = if n <= 1 {
                size.width
            } else {
                size.width * i as f32 / (n - 1) as f32
            };
            let y = size.height - (value / top).clamp(0.0, 1.0) * size.height;
            Point::new(x, y)
        })
        .collect()
}

fn draw_line(frame: &mut canvas::Frame, values: &[f32], top: f32, tint: iced::Color, filled: bool) {
    let size = frame.size();
    let pts = points(values, top, size);
    let Some(first) = pts.first().copied() else {
        return;
    };
    let line = canvas::Path::new(|b| {
        b.move_to(first);
        for p in &pts[1..] {
            b.line_to(*p);
        }
    });
    if filled {
        let last = pts.last().copied().unwrap_or(first);
        let area = canvas::Path::new(|b| {
            b.move_to(Point::new(first.x, size.height));
            for p in &pts {
                b.line_to(*p);
            }
            b.line_to(Point::new(last.x, size.height));
            b.close();
        });
        frame.fill(&area, iced::Color { a: 0.18, ..tint });
    }
    frame.stroke(
        &line,
        canvas::Stroke::default().with_color(tint).with_width(1.25),
    );
}

impl<M> canvas::Program<M> for Sparkline {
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
        let baseline = canvas::Path::line(
            Point::new(0.0, bounds.height - 0.5),
            Point::new(bounds.width, bounds.height - 0.5),
        );
        frame.stroke(
            &baseline,
            canvas::Stroke::default()
                .with_color(color(T.border.divider))
                .with_width(1.0),
        );
        // CPU may exceed 100% on multi-core hosts, so its axis grows to fit the peak.
        let cpu_top = self.series.cpu.iter().copied().fold(100.0, f32::max);
        draw_line(
            &mut frame,
            &self.series.cpu,
            cpu_top,
            color(T.text.link),
            true,
        );
        draw_line(
            &mut frame,
            &self.series.mem,
            self.series.mem_scale,
            color(T.syntax.key),
            false,
        );
        vec![frame.into_geometry()]
    }
}

fn caption<'a, M: 'a>(label: String, tint: Rgba) -> Element<'a, M> {
    text(label).size(T.fonts.log_size).color(color(tint)).into()
}

/// The sparkline with its current CPU and memory values.
pub(crate) fn view<'a, M: 'a>(series: Series, cpu_now: String, mem_now: String) -> Element<'a, M> {
    let unit = T.sizes.unit;
    row![
        canvas(Sparkline { series })
            .width(Length::Fixed(unit * WIDTH_UNITS))
            .height(Length::Fixed(unit * HEIGHT_UNITS)),
        column![
            caption(format!("CPU {cpu_now}"), T.text.link),
            caption(format!("Mem {mem_now}"), T.syntax.key),
        ]
        .spacing(unit * 0.5),
    ]
    .spacing(unit * 2.0)
    .align_y(Alignment::Center)
    .into()
}

/// Placeholder for containers that are not running and so produce no samples.
pub(crate) fn unavailable<'a, M: 'a>() -> Element<'a, M> {
    row![
        text("—").size(T.fonts.log_size).color(color(T.text.muted)),
        Space::new().width(Length::Fill),
    ]
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;

    fn sample(secs: i64, cpu: f32, mem: u64) -> StatsSample {
        StatsSample {
            at: Timestamp::from_second(1_000 + secs).unwrap(),
            cpu_percent: cpu,
            mem_bytes: mem,
            mem_limit_bytes: None,
            net_rx_bytes: 0,
            net_tx_bytes: 0,
        }
    }

    #[test]
    fn downsample_keeps_bucket_maxima_and_length_cap() {
        assert_eq!(downsample_max(&[1.0, 2.0], 5), vec![1.0, 2.0]);
        assert_eq!(downsample_max(&[1.0, 9.0, 2.0, 3.0], 2), vec![9.0, 3.0]);
        let values: Vec<f32> = (0..600).map(|i| i as f32).collect();
        let reduced = downsample_max(&values, MAX_POINTS);
        assert_eq!(reduced.len(), MAX_POINTS);
        assert_eq!(*reduced.last().unwrap(), 599.0);
        assert!(downsample_max(&values, 0).is_empty());
    }

    #[test]
    fn series_limits_the_window_and_scales_memory_to_limit_or_peak() {
        let samples: Vec<StatsSample> = (0..=300)
            .map(|s| sample(s, s as f32 % 10.0, 100 + s as u64))
            .collect();
        let peak_scaled = series(&samples, None);
        assert_eq!(peak_scaled.cpu.len(), MAX_POINTS.min(121));
        assert_eq!(peak_scaled.mem_scale, 400.0);
        let limited = series(&samples, Some(1_000));
        assert_eq!(limited.mem_scale, 1_000.0);
        assert!(series(&[], None).cpu.is_empty());
    }

    #[test]
    fn non_finite_cpu_is_plotted_as_zero() {
        let samples = [sample(0, f32::NAN, 1), sample(1, 5.0, 1)];
        assert_eq!(series(&samples, None).cpu, vec![0.0, 5.0]);
    }
}
