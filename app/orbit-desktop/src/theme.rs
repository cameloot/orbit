//! Color themes. The palette is pushed into the `Theme` global at startup
//! and whenever the user picks another theme (Configurações › Aparência).

use orbit_config::{ThemeChoice, UiConfig};
use slint::{Color, ComponentHandle};

use crate::{AppWindow, Theme};

#[derive(Clone, Copy)]
struct Base {
    bg: u32,
    surface: u32,
    raised: u32,
    hover: u32,
    pressed: u32,
    video: u32,
    border: u32,
    border_strong: u32,
    text: u32,
    muted: u32,
    faint: u32,
    idle: u32,
    knob: u32,
    light: bool,
}

const DARK: Base = Base {
    bg: 0x111214,
    surface: 0x17181b,
    raised: 0x1c1e22,
    hover: 0x22242a,
    pressed: 0x272a30,
    video: 0x0a0a0b,
    border: 0x26292e,
    border_strong: 0x33373d,
    text: 0xe8e9eb,
    muted: 0x9a9ea6,
    faint: 0x676c74,
    idle: 0x5a5f67,
    knob: 0xc9cbcf,
    light: false,
};

const LIGHT: Base = Base {
    bg: 0xf4f5f7,
    surface: 0xffffff,
    raised: 0xf0f1f4,
    hover: 0xe8eaee,
    pressed: 0xdfe2e7,
    video: 0x0b0b0c,
    border: 0xe2e4e8,
    border_strong: 0xcfd3d9,
    text: 0x1d1f23,
    muted: 0x5d636c,
    faint: 0x8c929b,
    idle: 0xa5abb3,
    knob: 0x5d636c,
    light: true,
};

const ROSE: Base = Base {
    bg: 0xfdf6f8,
    surface: 0xffffff,
    raised: 0xfbeef2,
    hover: 0xf8e3ea,
    pressed: 0xf2d5df,
    video: 0x0b0a0b,
    border: 0xf1dde4,
    border_strong: 0xe6c6d1,
    text: 0x2b2026,
    muted: 0x7a6670,
    faint: 0xa8949d,
    idle: 0xc4b3ba,
    knob: 0x7a6670,
    light: true,
};

const NAVY: Base = Base {
    bg: 0x0d1420,
    surface: 0x121b2a,
    raised: 0x172235,
    hover: 0x1d2a40,
    pressed: 0x223149,
    video: 0x070b12,
    border: 0x1f2b3e,
    border_strong: 0x2b3a52,
    text: 0xe6edf7,
    muted: 0x93a3ba,
    faint: 0x5f6f86,
    idle: 0x4e5d73,
    knob: 0xc3cfdf,
    light: false,
};

const WINE: Base = Base {
    bg: 0x141011,
    surface: 0x1b1517,
    raised: 0x211a1c,
    hover: 0x2a2023,
    pressed: 0x30252a,
    video: 0x0a0808,
    border: 0x2e2427,
    border_strong: 0x3b2e32,
    text: 0xefe7e8,
    muted: 0xa89a9d,
    faint: 0x74686b,
    idle: 0x655a5d,
    knob: 0xd3c8ca,
    light: false,
};

/// High contrast: black panels, white text and outlines, yellow accent.
const CONTRAST: Base = Base {
    bg: 0x000000,
    surface: 0x000000,
    raised: 0x111111,
    hover: 0x2a2a2a,
    pressed: 0x3a3a3a,
    video: 0x000000,
    border: 0xbdbdbd,
    border_strong: 0xffffff,
    text: 0xffffff,
    muted: 0xf0f0f0,
    faint: 0xd6d6d6,
    idle: 0xa8a8a8,
    knob: 0xffffff,
    light: false,
};

/// Windows' high contrast mode is on.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn system_high_contrast() -> bool {
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut hc = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    // SAFETY: the struct is sized and outlives the call.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some((&raw mut hc).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    ok && hc.dwFlags.contains(HCF_HIGHCONTRASTON)
}

#[cfg(not(windows))]
pub fn system_high_contrast() -> bool {
    false
}

/// Swatches offered for the custom accent (the field also takes any #rrggbb).
pub const SWATCHES: [&str; 8] =
    ["#3b78e0", "#e0679a", "#8b5cf6", "#14b8a6", "#22c55e", "#f59e0b", "#e04a4a", "#64748b"];

pub fn parse_hex(s: &str) -> Option<u32> {
    let h = s.trim().strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    u32::from_str_radix(h, 16).ok()
}

fn rgb(c: u32) -> (f32, f32, f32) {
    (((c >> 16) & 0xff) as f32, ((c >> 8) & 0xff) as f32, (c & 0xff) as f32)
}

fn color(c: u32) -> Color {
    Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

fn alpha(c: u32, a: u8) -> Color {
    Color::from_argb_u8(a, (c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// Linear mix of `c` toward `to` by `t` (0..1).
fn mix(c: u32, to: u32, t: f32) -> u32 {
    let (a, b) = (rgb(c), rgb(to));
    let m = |x: f32, y: f32| (x + (y - x) * t).round().clamp(0.0, 255.0) as u32;
    (m(a.0, b.0) << 16) | (m(a.1, b.1) << 8) | m(a.2, b.2)
}

/// WCAG relative luminance (sRGB decoded to linear light).
fn luminance(c: u32) -> f32 {
    let lin = |v: f32| {
        let v = v / 255.0;
        if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    let (r, g, b) = rgb(c);
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// WCAG contrast ratio between two colors (1 to 21).
fn contrast(a: u32, b: u32) -> f32 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// Normal text needs 4.5:1 to read comfortably (WCAG AA).
const TEXT_CONTRAST: f32 = 4.5;

/// `c` pushed toward black or white (whichever the background is not) just
/// enough to read on `bg`: any accent the user picks stays legible.
fn readable(c: u32, bg: u32) -> u32 {
    let to = if luminance(bg) > 0.18 { 0x000000 } else { 0xffffff };
    (0..=20).map(|i| mix(c, to, i as f32 * 0.05)).find(|&m| contrast(m, bg) >= TEXT_CONTRAST).unwrap_or(to)
}

fn palette(cfg: &UiConfig) -> (Base, u32) {
    if cfg.follow_system_contrast && system_high_contrast() {
        return (CONTRAST, 0xffd600);
    }
    match cfg.theme {
        ThemeChoice::HighContrast => (CONTRAST, 0xffd600),
        ThemeChoice::Dark => (DARK, 0x3b78e0),
        ThemeChoice::Rose => (ROSE, 0xe0679a),
        ThemeChoice::Blue => (NAVY, 0x3d8bfd),
        ThemeChoice::Red => (WINE, 0xe04a4a),
        ThemeChoice::Custom => {
            let accent = parse_hex(&cfg.custom_accent).unwrap_or(0x3b78e0);
            (if cfg.custom_light { LIGHT } else { DARK }, accent)
        }
    }
}

pub fn apply(ui: &AppWindow, cfg: &UiConfig) {
    let (b, accent) = palette(cfg);
    let t = ui.global::<Theme>();
    t.set_roundness(cfg.corners.factor());
    t.set_motion(cfg.motion);
    t.set_font_family(cfg.font.family().into());
    t.set_bg(color(b.bg));
    t.set_surface(color(b.surface));
    t.set_surface_raised(color(b.raised));
    t.set_surface_hover(color(b.hover));
    t.set_surface_pressed(color(b.pressed));
    t.set_video_bg(color(b.video));
    t.set_border(color(b.border));
    t.set_border_strong(color(b.border_strong));
    t.set_text(color(b.text));
    t.set_text_muted(color(b.muted));
    t.set_text_faint(color(b.faint));
    t.set_idle(color(b.idle));
    t.set_knob(color(b.knob));

    let (hover, pressed) = if b.light {
        (mix(accent, 0x000000, 0.08), mix(accent, 0x000000, 0.16))
    } else {
        (mix(accent, 0xffffff, 0.12), mix(accent, 0x000000, 0.12))
    };
    t.set_accent(color(accent));
    t.set_accent_hover(color(hover));
    t.set_accent_pressed(color(pressed));
    t.set_accent_subtle(alpha(accent, if b.light { 0x24 } else { 0x1f }));
    t.set_focus(color(if b.light { mix(accent, 0x000000, 0.05) } else { mix(accent, 0xffffff, 0.1) }));
    t.set_selection(alpha(accent, 0x66));
    // Text on the accent (semibold button labels): white unless it falls
    // below 3:1 there, as on light greens and yellows; then near-black.
    let on_accent = if contrast(0xffffff, accent) >= 3.0 || contrast(0xffffff, accent) >= contrast(0x111214, accent) {
        0xffffff
    } else {
        0x111214
    };
    t.set_on_accent(color(on_accent));
    // Accent-tinted text, deepened or lightened until it reads on the panels.
    let tint = if b.light { mix(accent, 0x000000, 0.25) } else { mix(accent, 0xffffff, 0.45) };
    t.set_accent_text(color(readable(tint, b.surface)));
    // Status colors: slightly deeper on light bases, and always readable as
    // text on the panels.
    let (danger, success, warning) =
        if b.light { (0xd23f38, 0x24915e, 0xb07c12) } else { (0xe0574f, 0x3aa876, 0xc99a2e) };
    t.set_danger(color(readable(danger, b.surface)));
    t.set_danger_subtle(alpha(danger, if b.light { 0x1f } else { 0x1a }));
    t.set_success(color(readable(success, b.surface)));
    t.set_warning(color(readable(warning, b.surface)));
}
