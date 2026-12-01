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

fn luminance(c: u32) -> f32 {
    let (r, g, b) = rgb(c);
    (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255.0
}

fn palette(cfg: &UiConfig) -> (Base, u32) {
    match cfg.theme {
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
    t.set_on_accent(color(if luminance(accent) > 0.62 { 0x111214 } else { 0xffffff }));
    t.set_accent_text(color(if b.light { mix(accent, 0x000000, 0.25) } else { mix(accent, 0xffffff, 0.45) }));
    // Status colors read well on both bases; slightly deeper on light ones.
    if b.light {
        t.set_danger(color(0xd23f38));
        t.set_danger_subtle(alpha(0xd23f38, 0x1f));
        t.set_success(color(0x24915e));
        t.set_warning(color(0xb07c12));
    } else {
        t.set_danger(color(0xe0574f));
        t.set_danger_subtle(alpha(0xe0574f, 0x1a));
        t.set_success(color(0x3aa876));
        t.set_warning(color(0xc99a2e));
    }
}
