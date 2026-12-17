//! Framework-neutral dark theme tokens (see `docs/UI-SPEC.md` § Theme tokens).
//!
//! Every text-on-background pair the UI uses is listed in [`Theme::text_pairs`] and checked
//! against WCAG AA (4.5:1) by a unit test.

use std::fmt;

/// 8-bit sRGB colour with alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

/// Error returned by [`Rgba::from_hex`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HexError {
    /// Wrong number of hex digits (expected 6 or 8).
    InvalidLength(usize),
    /// A character that is not a hex digit.
    InvalidDigit(char),
}

impl fmt::Display for HexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HexError::InvalidLength(n) => {
                write!(f, "invalid hex colour length {n}, expected 6 or 8 digits")
            }
            HexError::InvalidDigit(c) => write!(f, "invalid hex digit {c:?}"),
        }
    }
}

impl std::error::Error for HexError {}

impl Rgba {
    /// Opaque colour from `0xRRGGBB`.
    pub const fn rgb(hex: u32) -> Rgba {
        Rgba {
            r: ((hex >> 16) & 0xFF) as u8,
            g: ((hex >> 8) & 0xFF) as u8,
            b: (hex & 0xFF) as u8,
            a: 255,
        }
    }

    /// Parses `#RRGGBB`, `RRGGBB` or `#RRGGBBAA`.
    pub fn from_hex(s: &str) -> Result<Rgba, HexError> {
        let digits = s.strip_prefix('#').unwrap_or(s);
        let mut vals = Vec::with_capacity(8);
        for c in digits.chars() {
            let v = c.to_digit(16).ok_or(HexError::InvalidDigit(c))?;
            vals.push(v as u8);
        }
        if vals.len() != 6 && vals.len() != 8 {
            return Err(HexError::InvalidLength(vals.len()));
        }
        let byte = |i: usize| vals[i] * 16 + vals[i + 1];
        Ok(Rgba {
            r: byte(0),
            g: byte(2),
            b: byte(4),
            a: if vals.len() == 8 { byte(6) } else { 255 },
        })
    }

    /// `#RRGGBB`, or `#RRGGBBAA` if alpha is not 255.
    pub fn to_hex(&self) -> String {
        if self.a == 255 {
            format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
        } else {
            format!("#{:02X}{:02X}{:02X}{:02X}", self.r, self.g, self.b, self.a)
        }
    }

    /// Channels as floats in 0..=1 (r, g, b, a).
    pub fn to_f32(&self) -> [f32; 4] {
        [
            f32::from(self.r) / 255.0,
            f32::from(self.g) / 255.0,
            f32::from(self.b) / 255.0,
            f32::from(self.a) / 255.0,
        ]
    }

    /// WCAG 2.x relative luminance (alpha ignored).
    pub fn relative_luminance(&self) -> f64 {
        fn lin(c: u8) -> f64 {
            let c = f64::from(c) / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }
}

/// WCAG contrast ratio between two colours (1.0 ..= 21.0).
pub fn contrast_ratio(a: Rgba, b: Rgba) -> f64 {
    let (la, lb) = (a.relative_luminance(), b.relative_luminance());
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Background colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backgrounds {
    /// Editor, log area, window background.
    pub editor: Rgba,
    /// Toolbar, side/bottom panels, status bar.
    pub panel: Rgba,
    /// Hover background.
    pub hover: Rgba,
    /// Active strip icon.
    pub active: Rgba,
    /// Editor current line.
    pub current_line: Rgba,
    /// Ok-tinted icon tiles.
    pub ok: Rgba,
    /// Warning-tinted background (rows, cards).
    pub warn: Rgba,
    /// Error-tinted background (rows, hints).
    pub error: Rgba,
    /// Selected tree row, chips.
    pub selection: Rgba,
    /// Dockyard logo tile.
    pub brand: Rgba,
    /// Primary button background (white text passes on it; `border.accent` does not).
    pub accent_button: Rgba,
    /// Primary button hover/pressed background.
    pub accent_button_hover: Rgba,
    /// Editor find matches. Translucent: the highlight layer paints above the text.
    pub search_match: Rgba,
    /// The current find match, brighter than the other matches.
    pub search_match_current: Rgba,
}

/// Text and foreground colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextColors {
    /// Primary text.
    pub primary: Rgba,
    /// Labels, counts. Do NOT use on hover/selected rows (use `secondary`).
    pub muted: Rgba,
    /// Icons, inactive tabs. On hover/selected rows, status text uses this instead of
    /// `muted`. Also used for the current line number in the editor.
    pub secondary: Rgba,
    /// Plain code text.
    pub editor: Rgba,
    /// Gutter line numbers. Not for the current line (use `secondary`) and not for
    /// timestamps on tinted log rows (use `muted`).
    pub line_number: Rgba,
    /// Text on filled accent surfaces (`accent_button`, `brand`).
    pub on_accent: Rgba,
    /// Links on the editor background. On `bg.panel` use `link_on_panel`.
    pub link: Rgba,
    /// Links on `bg.panel`.
    pub link_on_panel: Rgba,
    /// Error text (the `status.error` colour is for icons/dots).
    pub error: Rgba,
    /// Error text on selected rows (`bg.selection`).
    pub error_on_selection: Rgba,
    /// Warning card title. Also used for warn text on `bg.selection`.
    pub warn_card_title: Rgba,
    /// Warning card body text.
    pub warn_card_text: Rgba,
}

/// Borders, dividers and the accent line colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Borders {
    /// Dividers.
    pub divider: Rgba,
    /// Secondary button and chip outline.
    pub button: Rgba,
    /// Inline hint border on error.
    pub error_hint: Rgba,
    /// Active tab underline, focus ring. White text is NOT allowed on this (4.28:1).
    pub accent: Rgba,
}

/// Status colours (icons, dots, and text on the matching tinted background).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub ok: Rgba,
    pub warn: Rgba,
    pub error: Rgba,
}

/// YAML syntax colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Syntax {
    pub key: Rgba,
    pub string: Rgba,
    pub number: Rgba,
    pub comment: Rgba,
}

/// Per-service log colours, assigned in order and cycling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogPalette {
    pub colors: [Rgba; 6],
}

/// Layout sizes in logical px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sizes {
    pub log_row: f32,
    pub logs_height: f32,
    pub tree_width: f32,
    pub window_height: f32,
    pub window_width: f32,
    pub unit: f32,
    pub toolbar: f32,
    pub panel_header: f32,
    pub tree_row: f32,
    pub status_bar: f32,
    /// Strip icon width.
    pub strip_icon_width: f32,
    /// Strip icon height.
    pub strip_icon_height: f32,
}

/// Font families and sizes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fonts {
    pub ui_family: &'static str,
    pub ui_size: f32,
    pub code_family: &'static str,
    pub code_size: f32,
    pub log_size: f32,
}

/// Font files expected in `assets/fonts/`.
pub const FONT_FILES: [&str; 5] = [
    "Inter-Regular.ttf",
    "Inter-Medium.ttf",
    "Inter-SemiBold.ttf",
    "JetBrainsMono-Regular.ttf",
    "JetBrainsMono-Medium.ttf",
];

/// Dockyard brand palette from `design/logo`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Brand {
    /// Rounded tile background and dark one-colour mark (`#0E1A2B`).
    pub harbour: Rgba,
    /// Top and bottom container bars (`#3574F0`).
    pub signal_blue: Rgba,
    /// Middle container bar (`#2BC0A4`).
    pub berth_teal: Rgba,
}

/// All theme tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub bg: Backgrounds,
    pub text: TextColors,
    pub border: Borders,
    pub status: Status,
    pub syntax: Syntax,
    pub log: LogPalette,
    pub brand: Brand,
    pub sizes: Sizes,
    pub fonts: Fonts,
}

impl Theme {
    /// The dark theme from the mockup, with the contrast-fixing variants.
    pub const fn dark() -> Theme {
        Theme {
            bg: Backgrounds {
                editor: Rgba::rgb(0x1E1F22),
                panel: Rgba::rgb(0x2B2D30),
                hover: Rgba::rgb(0x393B40),
                active: Rgba::rgb(0x43454A),
                current_line: Rgba::rgb(0x26282E),
                ok: Rgba::rgb(0x253A2A),
                warn: Rgba::rgb(0x3D3223),
                error: Rgba::rgb(0x3D2A2E),
                selection: Rgba::rgb(0x2E436E),
                brand: Rgba::rgb(0x0E1A2B),
                accent_button: Rgba::rgb(0x2F6BE8),
                accent_button_hover: Rgba::rgb(0x255ED9),
                search_match: Rgba {
                    r: 0x32,
                    g: 0x59,
                    b: 0x3D,
                    a: 0xD9,
                },
                search_match_current: Rgba {
                    r: 0x61,
                    g: 0xA8,
                    b: 0x63,
                    a: 0x8C,
                },
            },
            text: TextColors {
                primary: Rgba::rgb(0xDFE1E5),
                muted: Rgba::rgb(0x9DA0A8),
                secondary: Rgba::rgb(0xB4B8BF),
                editor: Rgba::rgb(0xBCBEC4),
                line_number: Rgba::rgb(0x868A91),
                on_accent: Rgba::rgb(0xFFFFFF),
                link: Rgba::rgb(0x548AF7),
                link_on_panel: Rgba::rgb(0x7AA4F9),
                error: Rgba::rgb(0xF28B95),
                error_on_selection: Rgba::rgb(0xF8A5AE),
                warn_card_title: Rgba::rgb(0xF2C46B),
                warn_card_text: Rgba::rgb(0xE6D3B3),
            },
            border: Borders {
                divider: Rgba::rgb(0x393B40),
                button: Rgba::rgb(0x4E5157),
                error_hint: Rgba::rgb(0x6E3A40),
                accent: Rgba::rgb(0x3574F0),
            },
            status: Status {
                ok: Rgba::rgb(0x5FB865),
                warn: Rgba::rgb(0xE0A33B),
                error: Rgba::rgb(0xE55765),
            },
            syntax: Syntax {
                key: Rgba::rgb(0xCF8E6D),
                string: Rgba::rgb(0x6AAB73),
                number: Rgba::rgb(0x2AACB8),
                comment: Rgba::rgb(0x8C8F96),
            },
            log: LogPalette {
                colors: [
                    Rgba::rgb(0x6AAB73),
                    Rgba::rgb(0xD08BC5),
                    Rgba::rgb(0x2AACB8),
                    Rgba::rgb(0xCF8E6D),
                    Rgba::rgb(0xE6C07B),
                    Rgba::rgb(0x7AA4F9),
                ],
            },
            brand: Brand {
                harbour: Rgba::rgb(0x0E1A2B),
                signal_blue: Rgba::rgb(0x3574F0),
                berth_teal: Rgba::rgb(0x2BC0A4),
            },
            sizes: Sizes {
                log_row: 19.0,
                logs_height: 244.0,
                tree_width: 320.0,
                window_height: 900.0,
                window_width: 1440.0,
                unit: 4.0,
                toolbar: 44.0,
                panel_header: 38.0,
                tree_row: 26.0,
                status_bar: 26.0,
                strip_icon_width: 40.0,
                strip_icon_height: 36.0,
            },
            fonts: Fonts {
                ui_family: "Inter",
                ui_size: 13.0,
                code_family: "JetBrains Mono",
                code_size: 12.5,
                log_size: 12.0,
            },
        }
    }

    /// Log colour for the `index`-th service, cycling through the palette.
    pub fn log_color(&self, index: usize) -> Rgba {
        self.log.colors[index % self.log.colors.len()]
    }

    /// Every (name, foreground, background) pair the UI uses; each must be >= 4.5:1.
    pub fn text_pairs(&self) -> Vec<(&'static str, Rgba, Rgba)> {
        let (bg, t) = (&self.bg, &self.text);
        let mut p: Vec<(&'static str, Rgba, Rgba)> = vec![
            ("text on editor", t.primary, bg.editor),
            ("text on warn", t.primary, bg.warn),
            ("text on error", t.primary, bg.error),
            ("text on active", t.primary, bg.active),
            ("warn.card_title on hover", t.warn_card_title, bg.hover),
            ("on_accent on hover", t.on_accent, bg.hover),
            ("text on panel", t.primary, bg.panel),
            ("text on hover", t.primary, bg.hover),
            ("text on selection", t.primary, bg.selection),
            ("secondary on editor", t.secondary, bg.editor),
            ("secondary on panel", t.secondary, bg.panel),
            ("secondary on hover", t.secondary, bg.hover),
            ("secondary on selection", t.secondary, bg.selection),
            ("muted on editor", t.muted, bg.editor),
            ("muted on panel", t.muted, bg.panel),
            ("muted on warn bg", t.muted, bg.warn),
            ("muted on error bg", t.muted, bg.error),
            ("line_number on editor", t.line_number, bg.editor),
            ("secondary on current_line", t.secondary, bg.current_line),
            ("text.editor on editor", t.editor, bg.editor),
            ("text.editor on current_line", t.editor, bg.current_line),
            ("syntax.key on editor", self.syntax.key, bg.editor),
            (
                "syntax.key on current_line",
                self.syntax.key,
                bg.current_line,
            ),
            ("syntax.string on editor", self.syntax.string, bg.editor),
            (
                "syntax.string on current_line",
                self.syntax.string,
                bg.current_line,
            ),
            ("syntax.number on editor", self.syntax.number, bg.editor),
            (
                "syntax.number on current_line",
                self.syntax.number,
                bg.current_line,
            ),
            ("syntax.comment on editor", self.syntax.comment, bg.editor),
            (
                "syntax.comment on current_line",
                self.syntax.comment,
                bg.current_line,
            ),
            ("link on editor", t.link, bg.editor),
            ("link.on_panel on panel", t.link_on_panel, bg.panel),
            ("ok on editor", self.status.ok, bg.editor),
            ("ok on panel", self.status.ok, bg.panel),
            ("warn on editor", self.status.warn, bg.editor),
            ("warn on panel", self.status.warn, bg.panel),
            ("warn on hover", self.status.warn, bg.hover),
            ("error.text on editor", t.error, bg.editor),
            ("error.text on panel", t.error, bg.panel),
            ("error.text on hover", t.error, bg.hover),
            ("warn on warn bg", self.status.warn, bg.warn),
            ("error.text on error bg", t.error, bg.error),
            ("warn.card_title on warn bg", t.warn_card_title, bg.warn),
            (
                "warn.card_title on selection",
                t.warn_card_title,
                bg.selection,
            ),
            ("warn.card_text on warn bg", t.warn_card_text, bg.warn),
            ("primary on error bg (card)", t.primary, bg.error),
            ("secondary on error bg", t.secondary, bg.error),
            ("link.on_panel on warn bg", t.link_on_panel, bg.warn),
            ("link.on_panel on error bg", t.link_on_panel, bg.error),
            ("on_accent on accent.button", t.on_accent, bg.accent_button),
            (
                "on_accent on accent.button.hover",
                t.on_accent,
                bg.accent_button_hover,
            ),
            ("on_accent on active", t.on_accent, bg.active),
            ("on_accent on editor", t.on_accent, bg.editor),
            (
                "error.on_selection on selection",
                t.error_on_selection,
                bg.selection,
            ),
            ("on_accent on brand", t.on_accent, bg.brand),
        ];
        const ON_EDITOR: [&str; 6] = [
            "log[0] on editor",
            "log[1] on editor",
            "log[2] on editor",
            "log[3] on editor",
            "log[4] on editor",
            "log[5] on editor",
        ];
        const ON_WARN: [&str; 6] = [
            "log[0] on warn bg",
            "log[1] on warn bg",
            "log[2] on warn bg",
            "log[3] on warn bg",
            "log[4] on warn bg",
            "log[5] on warn bg",
        ];
        const ON_ERROR: [&str; 6] = [
            "log[0] on error bg",
            "log[1] on error bg",
            "log[2] on error bg",
            "log[3] on error bg",
            "log[4] on error bg",
            "log[5] on error bg",
        ];
        for (i, c) in self.log.colors.iter().enumerate() {
            p.push((ON_EDITOR[i], *c, bg.editor));
            p.push((ON_WARN[i], *c, bg.warn));
            p.push((ON_ERROR[i], *c, bg.error));
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips() {
        let c = Rgba::from_hex("#1E1F22").unwrap();
        assert_eq!(c, Rgba::rgb(0x1E1F22));
        assert_eq!(c.to_hex(), "#1E1F22");
        assert_eq!(Rgba::from_hex("1e1f22").unwrap(), c);
        let a = Rgba::from_hex("#11223380").unwrap();
        assert_eq!(a.a, 0x80);
        assert_eq!(a.to_hex(), "#11223380");
        assert_eq!(Rgba::from_hex("#112233FF").unwrap().to_hex(), "#112233");
    }

    #[test]
    fn hex_errors() {
        assert_eq!(Rgba::from_hex("#123"), Err(HexError::InvalidLength(3)));
        assert_eq!(Rgba::from_hex(""), Err(HexError::InvalidLength(0)));
        assert_eq!(Rgba::from_hex("#12345G"), Err(HexError::InvalidDigit('G')));
        assert!(HexError::InvalidLength(3).to_string().contains('3'));
    }

    #[test]
    fn to_f32_range() {
        assert_eq!(Rgba::rgb(0xFFFFFF).to_f32(), [1.0; 4]);
        assert_eq!(Rgba::rgb(0x000000).to_f32(), [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn contrast_known_values() {
        let (b, w) = (Rgba::rgb(0), Rgba::rgb(0xFFFFFF));
        assert!((contrast_ratio(b, w) - 21.0).abs() < 1e-9);
        assert!((contrast_ratio(w, b) - 21.0).abs() < 1e-9);
        assert!((contrast_ratio(w, w) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn all_text_pairs_meet_aa() {
        let pairs = Theme::dark().text_pairs();
        let failing: Vec<String> = pairs
            .iter()
            .filter_map(|(n, fg, bg)| {
                let r = contrast_ratio(*fg, *bg);
                (r < 4.5).then(|| format!("{n}: {} on {} = {r:.2}", fg.to_hex(), bg.to_hex()))
            })
            .collect();
        assert!(
            failing.is_empty(),
            "{} of {} pairs below 4.5:1:\n{}",
            failing.len(),
            pairs.len(),
            failing.join("\n")
        );
    }

    #[test]
    fn log_color_cycles() {
        let t = Theme::dark();
        assert_eq!(t.log_color(0), t.log.colors[0]);
        assert_eq!(t.log_color(5), t.log.colors[5]);
        assert_eq!(t.log_color(6), t.log.colors[0]);
        assert_eq!(t.log_color(13), t.log.colors[1]);
    }

    #[test]
    fn dark_is_const() {
        const T: Theme = Theme::dark();
        assert_eq!(T.sizes.toolbar, 44.0);
        assert_eq!(FONT_FILES.len(), 5);
    }

    #[test]
    fn brand_palette_matches_logo_sheet() {
        let t = Theme::dark();
        assert_eq!(t.brand.harbour.to_hex(), "#0E1A2B");
        assert_eq!(t.brand.signal_blue.to_hex(), "#3574F0");
        assert_eq!(t.brand.berth_teal.to_hex(), "#2BC0A4");
        assert_eq!(t.bg.brand, t.brand.harbour);
    }
}
