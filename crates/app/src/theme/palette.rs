//! Color sets and the custom accent. A set has a light and a dark variant; a picked accent is
//! moved away from the background (OKLCH, same hue) until it reads as text on every surface of
//! the set, so no pick can make links, buttons or the focus ring unreadable.

use carapace_core::config::Palette;
use gpui_kit::component::{Theme, ThemeColor};
use gpui_kit::{App, Hsla};

pub const PALETTES: [Palette; 4] = [
    Palette::Default,
    Palette::HighContrast,
    Palette::Pine,
    Palette::Plum,
];

struct Variant {
    /// base, base-alt, elevation 1-3.
    surfaces: [u32; 5],
    accent: u32,
    on_accent: u32,
}

struct Tokens {
    light: Variant,
    dark: Variant,
}

fn tokens(palette: Palette) -> Tokens {
    match palette {
        Palette::Default => Tokens {
            light: Variant {
                surfaces: [0xffffff, 0xf6f6f6, 0xffffff, 0xffffff, 0xffffff],
                accent: 0x526ed3,
                on_accent: 0xffffff,
            },
            dark: Variant {
                surfaces: [0x222222, 0x333333, 0x292929, 0x2f2f2f, 0x373737],
                accent: 0x8aa2ff,
                on_accent: 0x0f1633,
            },
        },
        Palette::HighContrast => Tokens {
            light: Variant {
                surfaces: [0xffffff, 0xf0f0f0, 0xffffff, 0xffffff, 0xffffff],
                accent: 0x1d3fb8,
                on_accent: 0xffffff,
            },
            dark: Variant {
                surfaces: [0x000000, 0x141414, 0x141414, 0x1a1a1a, 0x1f1f1f],
                accent: 0x9fb4ff,
                on_accent: 0x000000,
            },
        },
        Palette::Pine => Tokens {
            light: Variant {
                surfaces: [0xf9fcfb, 0xedf3f1, 0xffffff, 0xffffff, 0xffffff],
                accent: 0x0d6e8c,
                on_accent: 0xffffff,
            },
            dark: Variant {
                surfaces: [0x1c2523, 0x263230, 0x212b29, 0x26312f, 0x2c3836],
                accent: 0x5cc8e6,
                on_accent: 0x0b1f24,
            },
        },
        Palette::Plum => Tokens {
            light: Variant {
                surfaces: [0xfcfbfe, 0xf2eff7, 0xffffff, 0xffffff, 0xffffff],
                accent: 0x6b3fc0,
                on_accent: 0xffffff,
            },
            dark: Variant {
                surfaces: [0x221d29, 0x2e2836, 0x27212f, 0x2c2634, 0x332c3c],
                accent: 0xc49bff,
                on_accent: 0x1d1028,
            },
        },
    }
}

fn variant(palette: Palette, dark: bool) -> Variant {
    let t = tokens(palette);
    if dark { t.dark } else { t.light }
}

/// WCAG text target of a set: High contrast asks for 7:1.
fn text_target(palette: Palette) -> f64 {
    if palette == Palette::HighContrast {
        7.0
    } else {
        4.5
    }
}

pub fn parse_hex(raw: &str) -> Option<u32> {
    let hex = raw.strip_prefix('#')?;
    (hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(hex, 16).ok())
        .flatten()
}

pub fn hex(color: u32) -> String {
    format!("#{color:06x}")
}

/// The set's own accent for a variant.
pub fn set_accent(palette: Palette, dark: bool) -> u32 {
    variant(palette, dark).accent
}

fn channels(c: u32) -> [f64; 3] {
    [
        f64::from((c >> 16) & 255),
        f64::from((c >> 8) & 255),
        f64::from(c & 255),
    ]
}

fn to_linear(v: f64) -> f64 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn to_gamma(v: f64) -> f64 {
    if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

fn luminance(c: u32) -> f64 {
    let [r, g, b] = channels(c).map(|v| to_linear(v / 255.0));
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// WCAG 2 contrast ratio.
pub fn contrast(a: u32, b: u32) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn to_oklch(c: u32) -> (f64, f64, f64) {
    let [r, g, b] = channels(c).map(|v| to_linear(v / 255.0));
    let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
    let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
    let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
    let big_l = 0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s;
    let a = 1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s;
    let bb = 0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s;
    (big_l, a.hypot(bb), bb.atan2(a))
}

fn oklch_to_linear(l: f64, c: f64, h: f64) -> [f64; 3] {
    let (a, b) = (c * h.cos(), c * h.sin());
    let l_ = (l + 0.396_337_777_4 * a + 0.215_803_757_3 * b).powi(3);
    let m_ = (l - 0.105_561_345_8 * a - 0.063_854_172_8 * b).powi(3);
    let s_ = (l - 0.089_484_177_5 * a - 1.291_485_548 * b).powi(3);
    [
        4.076_741_662_1 * l_ - 3.307_711_591_3 * m_ + 0.230_969_929_2 * s_,
        -1.268_438_004_6 * l_ + 2.609_757_401_1 * m_ - 0.341_319_396_5 * s_,
        -0.004_196_086_3 * l_ - 0.703_418_614_7 * m_ + 1.707_614_701 * s_,
    ]
}

fn in_gamut(rgb: &[f64; 3]) -> bool {
    rgb.iter().all(|v| (-1e-4..=1.0 + 1e-4).contains(v))
}

/// The closest sRGB color: same lightness and hue, chroma reduced until it fits.
fn from_oklch(l: f64, c: f64, h: f64) -> u32 {
    let mut rgb = oklch_to_linear(l, c, h);
    if !in_gamut(&rgb) {
        let (mut low, mut high) = (0.0, c);
        for _ in 0..24 {
            let mid = (low + high) / 2.0;
            if in_gamut(&oklch_to_linear(l, mid, h)) {
                low = mid;
            } else {
                high = mid;
            }
        }
        rgb = oklch_to_linear(l, low, h);
    }
    rgb.iter().fold(0, |acc, v| {
        let byte = (to_gamma(v.clamp(0.0, 1.0)).clamp(0.0, 1.0) * 255.0).round() as u32;
        (acc << 8) | byte
    })
}

const STEP: f64 = 0.005;
const HOVER_STEP: f64 = 0.06;
const PRESSED_STEP: f64 = 0.12;
const ADJUSTED: f64 = 0.02;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Accent {
    pub accent: u32,
    pub hover: u32,
    pub pressed: u32,
    pub on: u32,
    /// Visibly lighter or darker than the pick.
    pub adjusted: bool,
}

fn accent_of(palette: Palette, dark: bool, accent: u32) -> Accent {
    let direction = if dark { 1.0 } else { -1.0 };
    let (l, c, h) = to_oklch(accent);
    Accent {
        accent,
        hover: from_oklch((l + direction * HOVER_STEP).clamp(0.0, 1.0), c, h),
        pressed: from_oklch((l + direction * PRESSED_STEP).clamp(0.0, 1.0), c, h),
        on: variant(palette, dark).on_accent,
        adjusted: false,
    }
}

/// The colors applied for `pick` in one variant of `palette`.
pub fn derive(pick: u32, palette: Palette, dark: bool) -> Accent {
    let target = text_target(palette);
    let surfaces = variant(palette, dark).surfaces;
    let min_contrast = |c: u32| {
        surfaces
            .iter()
            .map(|s| contrast(c, *s))
            .fold(f64::INFINITY, f64::min)
    };
    let direction = if dark { 1.0 } else { -1.0 };
    let end = if dark { 1.0 } else { 0.0 };
    let (l0, c, h) = to_oklch(pick);
    let mut l = l0;
    let mut accent = from_oklch(l, c, h);
    while min_contrast(accent) < target && l != end {
        l = (l + direction * STEP).clamp(0.0, 1.0);
        accent = from_oklch(l, c, h);
    }
    let applied = to_oklch(accent).0;
    Accent {
        adjusted: (applied - l0).abs() > ADJUSTED,
        ..accent_of(palette, dark, accent)
    }
}

fn hsla(c: u32) -> Hsla {
    gpui_kit::rgb(c).into()
}

/// WCAG 2 contrast a control boundary needs against what is around it.
const CONTROL_CONTRAST: f64 = 3.0;

/// The track of a switch that is off: the background's hue, lighter in dark mode and darker
/// in light mode until it stands out from `background` as a control must. Kit's dark track
/// (#404040 on #0a0a0a) and a set's accent (which made off look like on) both fail that.
fn off_track(background: u32, dark: bool) -> u32 {
    let direction = if dark { 1.0 } else { -1.0 };
    let end = if dark { 1.0 } else { 0.0 };
    let (mut l, c, h) = to_oklch(background);
    let mut track = background;
    while contrast(track, background) < CONTROL_CONTRAST && l != end {
        l = (l + direction * STEP).clamp(0.0, 1.0);
        track = from_oklch(l, c, h);
    }
    track
}

fn to_hex(c: Hsla) -> u32 {
    let rgba = gpui_kit::Rgba::from(c);
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    (byte(rgba.r) << 16) | (byte(rgba.g) << 8) | byte(rgba.b)
}

/// A status color as text on the page: darker (or lighter on a dark theme) until it reads at the
/// set's text contrast. The amber and green of the light theme only suit dots and fills.
pub fn status_text(color: Hsla, cx: &App) -> Hsla {
    let theme = Theme::global(cx);
    let palette = crate::settings::try_get(cx)
        .and_then(|s| s.palette)
        .unwrap_or_default();
    readable_on(
        color,
        to_hex(theme.background),
        theme.is_dark(),
        text_target(palette),
    )
}

fn readable_on(color: Hsla, background: u32, dark: bool, target: f64) -> Hsla {
    let mut text = to_hex(color);
    if contrast(text, background) >= target {
        return color;
    }
    let (mut l, c, h) = to_oklch(text);
    let (step, end) = if dark { (STEP, 1.) } else { (-STEP, 0.) };
    while contrast(text, background) < target && l != end {
        l = (l + step).clamp(0., 1.);
        text = from_oklch(l, c, h);
    }
    hsla(text)
}

/// The text on a filled status color (a "3 done" tag, a danger button): white, unless the
/// color is light enough that near-black reads better, as the dark themes' greens are.
fn on_status(fill: Hsla) -> Hsla {
    let fill = to_hex(fill);
    let (white, black) = (0xffffff, 0x111111);
    hsla(if contrast(white, fill) >= contrast(black, fill) {
        white
    } else {
        black
    })
}

fn readable_status_text(colors: &mut ThemeColor) {
    colors.success_foreground = on_status(colors.success);
    colors.danger_foreground = on_status(colors.danger);
    colors.warning_foreground = on_status(colors.warning);
    colors.info_foreground = on_status(colors.info);
}

/// Paints the chosen set and accent over the theme the mode loaded. The Default set without
/// an accent keeps the theme as it is.
pub fn apply(palette: Palette, accent: Option<&str>, cx: &mut App) {
    Theme::update(cx, |theme| {
        let dark = theme.is_dark();
        let background = if palette == Palette::Default {
            to_hex(theme.colors.background)
        } else {
            variant(palette, dark).surfaces[0]
        };
        // Kit writes an info alert's text in this color, over a light tint of it.
        let target = text_target(palette) + 0.5;
        theme.colors.info = readable_on(theme.colors.info, background, dark, target);
        // Kit's dark theme writes table headings in a grey that is nearly the background.
        theme.colors.table_head_foreground =
            readable_on(theme.colors.table_head_foreground, background, dark, target);
        readable_status_text(&mut theme.colors);
        theme.colors.switch = hsla(off_track(background, dark));
    });
    let pick = accent.and_then(parse_hex);
    if palette == Palette::Default && pick.is_none() {
        return;
    }
    Theme::update(cx, |theme| {
        let dark = theme.is_dark();
        let v = variant(palette, dark);
        let a = match pick {
            Some(pick) => derive(pick, palette, dark),
            None => accent_of(palette, dark, v.accent),
        };
        let colors = &mut theme.colors;
        if palette != Palette::Default {
            colors.background = hsla(v.surfaces[0]);
            colors.sidebar = hsla(v.surfaces[1]);
            colors.title_bar = hsla(v.surfaces[1]);
            colors.tab_bar = hsla(v.surfaces[1]);
            colors.popover = hsla(v.surfaces[2]);
            colors.table = hsla(v.surfaces[0]);
            colors.list = hsla(v.surfaces[0]);
        }
        let (accent, hover, pressed, on) =
            (hsla(a.accent), hsla(a.hover), hsla(a.pressed), hsla(a.on));
        colors.primary = accent;
        colors.primary_hover = hover;
        colors.primary_active = pressed;
        colors.primary_foreground = on;
        colors.button_primary = accent;
        colors.button_primary_hover = hover;
        colors.button_primary_active = pressed;
        colors.button_primary_foreground = on;
        colors.ring = accent;
        colors.link = accent;
        colors.link_hover = hover;
        colors.link_active = pressed;
        colors.progress_bar = accent;
        colors.slider_bar = accent;
        colors.selection = accent.opacity(if dark { 0.32 } else { 0.18 });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_text_is_dark_on_a_light_fill_and_white_on_a_dark_one() {
        assert_eq!(to_hex(on_status(hsla(0x4ade80))), 0x111111);
        assert_eq!(to_hex(on_status(hsla(0x15803d))), 0xffffff);
    }

    #[test]
    fn status_text_reads_on_the_page() {
        let (amber, white) = (hsla(0xeab308), 0xffffff);
        assert!(contrast(to_hex(amber), white) < 4.5);
        let text = to_hex(readable_on(amber, white, false, 4.5));
        assert!(contrast(text, white) >= 4.5);
        // Already readable on a dark page: kept.
        assert_eq!(readable_on(amber, 0x0a0a0a, true, 4.5), amber);
        // A dim grey is lightened there.
        let grey = to_hex(readable_on(hsla(0x525252), 0x0a0a0a, true, 4.5));
        assert!(contrast(grey, 0x0a0a0a) >= 4.5);
    }

    #[test]
    fn an_off_switch_stands_out_from_every_background() {
        for palette in PALETTES {
            for dark in [false, true] {
                let background = variant(palette, dark).surfaces[0];
                let track = off_track(background, dark);
                assert!(
                    contrast(track, background) >= CONTROL_CONTRAST,
                    "{palette:?} dark={dark}: {}",
                    hex(track)
                );
                assert_ne!(track, variant(palette, dark).accent);
            }
        }
        // Kit's own dark background.
        assert!(contrast(off_track(0x0a0a0a, true), 0x0a0a0a) >= CONTROL_CONTRAST);
    }

    #[test]
    fn hex_round_trips() {
        assert_eq!(parse_hex("#1a2b3c"), Some(0x1a2b3c));
        assert_eq!(parse_hex("1a2b3c"), None);
        assert_eq!(parse_hex("#abc"), None);
        assert_eq!(hex(0x0000ff), "#0000ff");
    }

    #[test]
    fn a_readable_pick_is_kept() {
        let a = derive(0x2a4bb0, Palette::Default, false);
        assert!(!a.adjusted);
        let close = channels(a.accent)
            .iter()
            .zip(channels(0x2a4bb0))
            .all(|(x, y)| (x - y).abs() <= 2.0);
        assert!(close, "{}", hex(a.accent));
    }

    #[test]
    fn a_pale_pick_is_darkened_in_light_mode_until_it_reads() {
        for palette in PALETTES {
            let a = derive(0xffff66, palette, false);
            assert!(a.adjusted);
            for s in variant(palette, false).surfaces {
                assert!(
                    contrast(a.accent, s) >= text_target(palette) - 0.05,
                    "{palette:?}"
                );
            }
            let a = derive(0x101010, palette, true);
            assert!(a.adjusted);
        }
    }
}
