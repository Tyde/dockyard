//! Dockyard brand mark, welcome lockup, and OS window icon from `design/logo`.

use crate::{T, color, font_ui_semibold};
use iced::{
    Alignment, Element, Point, Size,
    widget::{canvas, column, row, text},
};

const VIEWBOX: f32 = 64.0;
const TILE_RADIUS: f32 = 14.0;
const ARC_CX: f32 = 31.0;
const ARC_CY: f32 = 32.0;
const ARC_R: f32 = 18.0;
const SMALL_CUT_MAX_PX: f32 = 32.0;
const WINDOW_ICON_SIZE: u32 = 64;
#[cfg(any(target_os = "macos", test))]
const MACOS_ICON_SIZE: u32 = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cut {
    Standard,
    Small,
}

#[derive(Clone, Copy, Debug)]
struct Bar {
    x_left: f32,
    y_top: f32,
    y_bottom: f32,
    middle: bool,
}

impl Cut {
    pub(crate) fn for_size(size: f32) -> Self {
        if size <= SMALL_CUT_MAX_PX {
            Self::Small
        } else {
            Self::Standard
        }
    }

    const fn bars(self) -> [Bar; 3] {
        match self {
            Self::Standard => [
                Bar {
                    x_left: 15.0,
                    y_top: 14.0,
                    y_bottom: 24.5,
                    middle: false,
                },
                Bar {
                    x_left: 19.0,
                    y_top: 26.75,
                    y_bottom: 37.25,
                    middle: true,
                },
                Bar {
                    x_left: 15.0,
                    y_top: 39.5,
                    y_bottom: 50.0,
                    middle: false,
                },
            ],
            Self::Small => [
                Bar {
                    x_left: 15.0,
                    y_top: 14.0,
                    y_bottom: 22.666_666,
                    middle: false,
                },
                Bar {
                    x_left: 19.0,
                    y_top: 27.666_666,
                    y_bottom: 36.333_332,
                    middle: true,
                },
                Bar {
                    x_left: 15.0,
                    y_top: 41.333_332,
                    y_bottom: 50.0,
                    middle: false,
                },
            ],
        }
    }
}

struct Mark {
    cut: Cut,
}

impl<M> canvas::Program<M> for Mark {
    type State = ();

    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &iced::Theme,
        bounds: iced::Rectangle,
        _: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let side = bounds.width.min(bounds.height);
        if side <= 0.0 {
            return vec![frame.into_geometry()];
        }
        let scale = side / VIEWBOX;
        let ox = (bounds.width - side) * 0.5;
        let oy = (bounds.height - side) * 0.5;
        let p = |x: f32, y: f32| Point::new(ox + x * scale, oy + y * scale);

        let tile = canvas::Path::rounded_rectangle(
            Point::new(ox, oy),
            Size::new(side, side),
            (TILE_RADIUS * scale).into(),
        );
        frame.fill(&tile, color(T.brand.harbour));

        for bar in self.cut.bars() {
            let start_angle = ((bar.y_top - ARC_CY) / ARC_R).clamp(-1.0, 1.0).asin();
            let end_angle = ((bar.y_bottom - ARC_CY) / ARC_R).clamp(-1.0, 1.0).asin();
            // `Builder::arc` calls `move_to(arc.sample(0.0))` internally, so it must come first.
            let path = canvas::Path::new(|b| {
                b.arc(canvas::path::Arc {
                    center: p(ARC_CX, ARC_CY),
                    radius: ARC_R * scale,
                    start_angle: iced::Radians(start_angle),
                    end_angle: iced::Radians(end_angle),
                });
                b.line_to(p(bar.x_left, bar.y_bottom));
                b.line_to(p(bar.x_left, bar.y_top));
                b.close();
            });
            let fill = if bar.middle {
                T.brand.berth_teal
            } else {
                T.brand.signal_blue
            };
            frame.fill(&path, color(fill));
        }

        vec![frame.into_geometry()]
    }
}

/// Vector Dockyard logo tile at `size` logical pixels, automatically selecting the optical cut.
pub(crate) fn view<'a, M: 'a>(size: f32) -> Element<'a, M> {
    canvas(Mark {
        cut: Cut::for_size(size),
    })
    .width(size)
    .height(size)
    .into()
}

/// Horizontal Dockyard welcome lockup matching `design/logo` ("Welcome screen").
pub(crate) fn welcome_lockup<'a, M: 'a>(subtitle: impl Into<String>) -> Element<'a, M> {
    row![
        view(56.0),
        column![
            text("Dockyard")
                .size(28.0)
                .font(font_ui_semibold())
                .color(color(T.text.primary)),
            text(subtitle.into())
                .size(T.fonts.ui_size)
                .color(color(T.text.muted)),
        ]
        .spacing(6.0),
    ]
    .spacing(16.0)
    .align_y(Alignment::Center)
    .into()
}

fn rasterize_rgba(size: u32, cut: Cut) -> Vec<u8> {
    const SAMPLES: u32 = 4;
    let total_samples = SAMPLES * SAMPLES;
    let bars = cut.bars();
    let mut out = Vec::with_capacity((size as usize) * (size as usize) * 4);

    for py in 0..size {
        for px in 0..size {
            let mut r_sum: u32 = 0;
            let mut g_sum: u32 = 0;
            let mut b_sum: u32 = 0;
            let mut cov: u32 = 0;

            for sy in 0..SAMPLES {
                let vy = (py as f32 + (sy as f32 + 0.5) / SAMPLES as f32) * VIEWBOX / size as f32;
                for sx in 0..SAMPLES {
                    let vx =
                        (px as f32 + (sx as f32 + 0.5) / SAMPLES as f32) * VIEWBOX / size as f32;
                    let dx = (TILE_RADIUS - vx)
                        .max(0.0)
                        .max(vx - (VIEWBOX - TILE_RADIUS));
                    let dy = (TILE_RADIUS - vy)
                        .max(0.0)
                        .max(vy - (VIEWBOX - TILE_RADIUS));
                    let in_tile = (0.0..=VIEWBOX).contains(&vx)
                        && (0.0..=VIEWBOX).contains(&vy)
                        && dx * dx + dy * dy <= TILE_RADIUS * TILE_RADIUS;
                    if !in_tile {
                        continue;
                    }
                    let c = bars
                        .iter()
                        .find(|bar| {
                            vy >= bar.y_top
                                && vy <= bar.y_bottom
                                && vx >= bar.x_left
                                && (vx <= ARC_CX
                                    || (vx - ARC_CX).powi(2) + (vy - ARC_CY).powi(2)
                                        <= ARC_R * ARC_R)
                        })
                        .map(|bar| {
                            if bar.middle {
                                T.brand.berth_teal
                            } else {
                                T.brand.signal_blue
                            }
                        })
                        .unwrap_or(T.brand.harbour);
                    r_sum += u32::from(c.r);
                    g_sum += u32::from(c.g);
                    b_sum += u32::from(c.b);
                    cov += 1;
                }
            }

            let Some(r) = (r_sum + cov / 2).checked_div(cov) else {
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            };
            out.push(r as u8);
            out.push((g_sum + cov / 2).checked_div(cov).unwrap_or(0) as u8);
            out.push((b_sum + cov / 2).checked_div(cov).unwrap_or(0) as u8);
            out.push(((cov * 255 + total_samples / 2) / total_samples) as u8);
        }
    }

    out
}

/// 64×64 RGBA OS window icon.
pub(crate) fn window_icon() -> Option<iced::window::Icon> {
    iced::window::icon::from_rgba(
        rasterize_rgba(WINDOW_ICON_SIZE, Cut::Standard),
        WINDOW_ICON_SIZE,
        WINDOW_ICON_SIZE,
    )
    .ok()
}

#[cfg(any(target_os = "macos", test))]
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for part in parts {
        for &b in *part {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
    }
    !crc
}

#[cfg(any(target_os = "macos", test))]
fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
}

#[cfg(any(target_os = "macos", test))]
fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &b in data {
        s1 = (s1 + u32::from(b)) % MOD;
        s2 = (s2 + s1) % MOD;
    }
    (s2 << 16) | s1
}

#[cfg(any(target_os = "macos", test))]
fn encode_png_rgba(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let row_bytes = (width as usize) * 4;
    let mut raw = Vec::with_capacity((height as usize) * (row_bytes + 1));
    for row in rgba.chunks_exact(row_bytes).take(height as usize) {
        raw.push(0);
        raw.extend_from_slice(row);
    }

    let mut zlib = Vec::with_capacity(raw.len() + 32);
    zlib.extend_from_slice(&[0x78, 0x01]);
    if raw.is_empty() {
        zlib.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
    } else {
        let mut chunks = raw.chunks(65_535).peekable();
        while let Some(block) = chunks.next() {
            let bfinal = u8::from(chunks.peek().is_none());
            let len = block.len() as u16;
            zlib.push(bfinal);
            zlib.extend_from_slice(&len.to_le_bytes());
            zlib.extend_from_slice(&(!len).to_le_bytes());
            zlib.extend_from_slice(block);
        }
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);

    let mut png = Vec::with_capacity(8 + 25 + zlib.len() + 24);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &zlib);
    write_png_chunk(&mut png, b"IEND", &[]);
    png
}

/// Set the macOS Dock / Command+Tab application icon on `NSApplication`.
#[cfg(target_os = "macos")]
pub(crate) fn apply_macos_app_icon() {
    use objc2::AnyThread;
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Some(mtm) = objc2::MainThreadMarker::new() else {
            return;
        };
        let rgba = rasterize_rgba(MACOS_ICON_SIZE, Cut::Standard);
        let png = encode_png_rgba(&rgba, MACOS_ICON_SIZE, MACOS_ICON_SIZE);
        let data = NSData::with_bytes(&png);
        let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        #[allow(unsafe_code)]
        // SAFETY: `image` is a valid non-null `NSImage` on the main thread;
        // `objc2-app-kit` marks this setter `unsafe` only because `None` may not be accepted.
        unsafe {
            app.setApplicationIconImage(Some(&image));
        }
    });
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn apply_macos_app_icon() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel_at(rgba: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y * size + x) * 4) as usize;
        [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
    }

    fn right_edge_x(y: f32) -> f32 {
        ARC_CX + (ARC_R * ARC_R - (y - ARC_CY).powi(2)).sqrt()
    }

    #[test]
    fn cut_selects_small_at_32_and_below() {
        assert_eq!(Cut::for_size(16.0), Cut::Small);
        assert_eq!(Cut::for_size(24.0), Cut::Small);
        assert_eq!(Cut::for_size(32.0), Cut::Small);
        assert_eq!(Cut::for_size(33.0), Cut::Standard);
        assert_eq!(Cut::for_size(44.0), Cut::Standard);
        assert_eq!(Cut::for_size(56.0), Cut::Standard);
        assert_eq!(Cut::for_size(128.0), Cut::Standard);
    }

    #[test]
    fn bar_right_edge_matches_svg_paths() {
        let std = Cut::Standard.bars();
        assert!((right_edge_x(std[0].y_bottom) - 47.363).abs() < 0.002);
        assert!((right_edge_x(std[1].y_top) - 48.217).abs() < 0.002);
        assert!((right_edge_x(std[1].y_bottom) - 48.217).abs() < 0.002);
        assert!((right_edge_x(std[2].y_top) - 47.363).abs() < 0.002);

        let small = Cut::Small.bars();
        assert!((right_edge_x(small[0].y_bottom) - 46.39).abs() < 0.002);
        assert!((right_edge_x(small[1].y_top) - 48.47).abs() < 0.002);
        assert!((right_edge_x(small[1].y_bottom) - 48.47).abs() < 0.002);
        assert!((right_edge_x(small[2].y_top) - 46.39).abs() < 0.002);
    }

    #[test]
    fn rasterize_rgba_samples_tile_and_bars() {
        let size = 64;
        let rgba = rasterize_rgba(size, Cut::Standard);
        assert_eq!(rgba.len(), (size * size * 4) as usize);

        let rgb = |c: crate::theme::Rgba| [c.r, c.g, c.b, 255];
        assert_eq!(pixel_at(&rgba, size, 0, 0)[3], 0);
        assert_eq!(pixel_at(&rgba, size, 8, 32), rgb(T.brand.harbour));
        assert_eq!(pixel_at(&rgba, size, 25, 19), rgb(T.brand.signal_blue));
        assert_eq!(pixel_at(&rgba, size, 25, 25), rgb(T.brand.harbour));
        assert_eq!(pixel_at(&rgba, size, 16, 32), rgb(T.brand.harbour));
        assert_eq!(pixel_at(&rgba, size, 30, 32), rgb(T.brand.berth_teal));
        assert_eq!(pixel_at(&rgba, size, 25, 45), rgb(T.brand.signal_blue));
    }

    #[test]
    fn window_icon_builds() {
        assert!(window_icon().is_some());
    }

    #[test]
    fn encode_png_rgba_produces_valid_chunks() {
        let size = 16;
        let rgba = rasterize_rgba(size, Cut::Small);
        let png = encode_png_rgba(&rgba, size, size);
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(&png[8..16], &[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
        assert_eq!(&png[16..24], &[0, 0, 0, 16, 0, 0, 0, 16]);
        assert_eq!(&png[24..29], &[8, 6, 0, 0, 0]);
        assert_eq!(&png[37..41], b"IDAT");
        assert!(png.ends_with(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_nsimage_decodes_encoded_png() {
        use objc2::AnyThread;
        use objc2_app_kit::NSImage;
        use objc2_foundation::NSData;

        let rgba = rasterize_rgba(MACOS_ICON_SIZE, Cut::Standard);
        let png = encode_png_rgba(&rgba, MACOS_ICON_SIZE, MACOS_ICON_SIZE);
        let data = NSData::with_bytes(&png);
        let image = NSImage::initWithData(NSImage::alloc(), &data).expect("valid PNG NSImage");
        assert!(image.isValid());
        let size = image.size();
        assert_eq!(size.width, f64::from(MACOS_ICON_SIZE));
        assert_eq!(size.height, f64::from(MACOS_ICON_SIZE));
    }
}
