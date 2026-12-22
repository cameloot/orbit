//! Color themes. The palette is pushed into the `Theme` global at startup
//! and whenever the user picks another theme (Configurações › Aparência).

use orbit_config::{ButtonStyle, Corners, THEME_COLOR_KEYS, ThemeChoice, UiConfig};
use slint::{Color, ComponentHandle};
use std::collections::BTreeMap;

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

const NEON: Base = Base {
    bg: 0x101018,
    surface: 0x181923,
    raised: 0x20212d,
    hover: 0x292a38,
    pressed: 0x303143,
    video: 0x090911,
    border: 0x333447,
    border_strong: 0x47485d,
    text: 0xf5f2e8,
    muted: 0xb9bac9,
    faint: 0x9396a7,
    idle: 0x6c7188,
    knob: 0xd3d6e0,
    light: false,
};

const FOREST: Base = Base {
    bg: 0x101a17,
    surface: 0x15221d,
    raised: 0x1a2b24,
    hover: 0x20362e,
    pressed: 0x284138,
    video: 0x080f0c,
    border: 0x2a3c33,
    border_strong: 0x395346,
    text: 0xe5f0e9,
    muted: 0xa4b9ae,
    faint: 0x789489,
    idle: 0x597568,
    knob: 0xc4d9ca,
    light: false,
};

const GRAPHITE: Base = Base {
    bg: 0x121212,
    surface: 0x1a1a1a,
    raised: 0x222222,
    hover: 0x2a2a2a,
    pressed: 0x333333,
    video: 0x080808,
    border: 0x333333,
    border_strong: 0x4b4b4b,
    text: 0xf1f1f1,
    muted: 0xb6b6b6,
    faint: 0x929292,
    idle: 0x707070,
    knob: 0xd2d2d2,
    light: false,
};

const ARCTIC: Base = Base {
    bg: 0xeff4f7,
    surface: 0xffffff,
    raised: 0xe8f1f7,
    hover: 0xdeebf3,
    pressed: 0xd5e4ef,
    video: 0x080e13,
    border: 0xcfdee9,
    border_strong: 0xb8cedd,
    text: 0x142632,
    muted: 0x4c6575,
    faint: 0x647a8b,
    idle: 0x90a8b7,
    knob: 0x577183,
    light: true,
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
pub const SWATCHES: [&str; 12] = [
    "#3b78e0", "#e0679a", "#8b5cf6", "#14b8a6", "#22c55e", "#f59e0b", "#e04a4a", "#64748b", "#f5df39", "#70d6a3",
    "#b7b7bf", "#1e749b",
];

pub use orbit_config::parse_theme_hex as parse_hex;

fn rgb(c: u32) -> (f32, f32, f32) {
    (((c >> 16) & 0xff) as f32, ((c >> 8) & 0xff) as f32, (c & 0xff) as f32)
}

pub fn color(c: u32) -> Color {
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

fn accent_foreground(accent: u32) -> u32 {
    if contrast(0xffffff, accent) >= contrast(0x000000, accent) { 0xffffff } else { 0x000000 }
}

fn chosen_palette(cfg: &UiConfig) -> (Base, u32) {
    match cfg.theme {
        ThemeChoice::HighContrast => (CONTRAST, 0xffd600),
        ThemeChoice::Dark => (DARK, 0x3b78e0),
        ThemeChoice::Rose => (ROSE, 0xe0679a),
        ThemeChoice::Blue => (NAVY, 0x3d8bfd),
        ThemeChoice::Red => (WINE, 0xe04a4a),
        ThemeChoice::NeonDistrict => (NEON, 0xf5df39),
        ThemeChoice::Forest => (FOREST, 0x70d6a3),
        ThemeChoice::Graphite => (GRAPHITE, 0xb7b7bf),
        ThemeChoice::Arctic => (ARCTIC, 0x1e749b),
        ThemeChoice::Custom => {
            let accent = parse_hex(&cfg.custom_accent).unwrap_or(0x3b78e0);
            (if cfg.custom_light { LIGHT } else { DARK }, accent)
        }
    }
}

/// Palette slots are a stable mapping to THEME_COLOR_KEYS. Each override
/// lives independently; automatic colors adapt to surfaces and the accent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Role {
    Accent,
    Background,
    Surface,
    Raised,
    Hover,
    Pressed,
    Video,
    Border,
    BorderStrong,
    Text,
    Muted,
    Faint,
    AccentHover,
    AccentPressed,
    OnAccent,
    AccentText,
    Focus,
    Selection,
    AccentSubtle,
    Knob,
    Danger,
    DangerSubtle,
    Success,
    Warning,
    Idle,
    LogoCore,
    LogoRing,
    LogoSatellite,
    Secondary,
    SecondaryHover,
    SecondaryPressed,
    SecondaryText,
    SecondaryBorder,
    IconTint,
    IconHover,
    Field,
    FieldBorder,
    TitleBar,
    RoomPanel,
    RoomToolbar,
    FieldText,
    SecondaryBorderHover,
}

impl Role {
    pub const ALL: [Self; 42] = [
        Self::Accent,
        Self::Background,
        Self::Surface,
        Self::Raised,
        Self::Hover,
        Self::Pressed,
        Self::Video,
        Self::Border,
        Self::BorderStrong,
        Self::Text,
        Self::Muted,
        Self::Faint,
        Self::AccentHover,
        Self::AccentPressed,
        Self::OnAccent,
        Self::AccentText,
        Self::Focus,
        Self::Selection,
        Self::AccentSubtle,
        Self::Knob,
        Self::Danger,
        Self::DangerSubtle,
        Self::Success,
        Self::Warning,
        Self::Idle,
        Self::LogoCore,
        Self::LogoRing,
        Self::LogoSatellite,
        Self::Secondary,
        Self::SecondaryHover,
        Self::SecondaryPressed,
        Self::SecondaryText,
        Self::SecondaryBorder,
        Self::IconTint,
        Self::IconHover,
        Self::Field,
        Self::FieldBorder,
        Self::TitleBar,
        Self::RoomPanel,
        Self::RoomToolbar,
        Self::FieldText,
        Self::SecondaryBorderHover,
    ];

    pub fn from_index(index: i32) -> Option<Self> {
        Self::ALL.get(usize::try_from(index).ok()?).copied()
    }

    fn key(self) -> &'static str {
        THEME_COLOR_KEYS[self as usize]
    }

    fn metadata(self) -> (&'static str, i32) {
        match self {
            Self::Accent => (tr!("Cor de destaque"), 2),
            Self::Background => (tr!("Fundo do aplicativo"), 0),
            Self::Surface => (tr!("Painéis"), 0),
            Self::Raised => (tr!("Cartões e campos"), 0),
            Self::Hover => (tr!("Painel sob o cursor"), 0),
            Self::Pressed => (tr!("Painel selecionado"), 0),
            Self::Video => (tr!("Fundo da transmissão"), 0),
            Self::Border => (tr!("Bordas discretas"), 1),
            Self::BorderStrong => (tr!("Bordas destacadas"), 1),
            Self::Text => (tr!("Texto principal"), 1),
            Self::Muted => (tr!("Texto secundário"), 1),
            Self::Faint => (tr!("Texto auxiliar"), 1),
            Self::AccentHover => (tr!("Botão principal sob o cursor"), 2),
            Self::AccentPressed => (tr!("Botão principal pressionado"), 2),
            Self::OnAccent => (tr!("Texto do botão principal"), 2),
            Self::AccentText => (tr!("Texto de destaque"), 5),
            Self::Focus => (tr!("Foco do teclado"), 5),
            Self::Selection => (tr!("Seleção de texto"), 5),
            Self::AccentSubtle => (tr!("Fundo de destaque suave"), 5),
            Self::Knob => (tr!("Controle deslizante"), 5),
            Self::Danger => (tr!("Erros e alertas críticos"), 3),
            Self::DangerSubtle => (tr!("Fundo de alerta"), 3),
            Self::Success => (tr!("Sucesso"), 3),
            Self::Warning => (tr!("Atenção"), 3),
            Self::Idle => (tr!("Estado inativo"), 3),
            Self::LogoCore => (tr!("Planeta da logo"), 4),
            Self::LogoRing => (tr!("Órbita da logo"), 4),
            Self::LogoSatellite => (tr!("Satélite da logo"), 4),
            Self::Secondary => (tr!("Botão secundário"), 2),
            Self::SecondaryHover => (tr!("Botão secundário sob o cursor"), 2),
            Self::SecondaryPressed => (tr!("Botão secundário pressionado"), 2),
            Self::SecondaryText => (tr!("Texto do botão secundário"), 2),
            Self::SecondaryBorder => (tr!("Borda do botão secundário"), 2),
            Self::IconTint => (tr!("Ícones"), 1),
            Self::IconHover => (tr!("Ícones sob o cursor"), 1),
            Self::Field => (tr!("Fundo dos campos"), 5),
            Self::FieldBorder => (tr!("Borda dos campos"), 5),
            Self::TitleBar => (tr!("Barra de título"), 0),
            Self::RoomPanel => (tr!("Painel da sala"), 0),
            Self::RoomToolbar => (tr!("Barra de controles da sala"), 0),
            Self::FieldText => (tr!("Texto dos campos"), 5),
            Self::SecondaryBorderHover => (tr!("Borda do botão sob o cursor"), 2),
        }
    }

    pub fn is_overridden(self, cfg: &UiConfig) -> bool {
        self == Self::Accent || cfg.custom_colors.get(self.key()).and_then(|v| parse_hex(v)).is_some()
    }

    fn value(self, cfg: &UiConfig, default: u32) -> u32 {
        cfg.custom_colors.get(self.key()).and_then(|v| parse_hex(v)).unwrap_or(default)
    }
}

pub fn set_color(cfg: &mut UiConfig, role: Role, hex: &str) -> bool {
    let input = hex.trim();
    if input.len() > 7 {
        return false;
    }
    let value = if input.starts_with('#') { parse_hex(input) } else { parse_hex(&format!("#{input}")) };
    let Some(value) = value else { return false };
    let value = format!("#{value:06x}");
    if cfg.theme != ThemeChoice::Custom {
        customize_current(cfg);
    }
    if role == Role::Accent {
        cfg.custom_accent = value;
    } else {
        cfg.custom_colors.insert(role.key().into(), value);
    }
    true
}

pub fn reset_color(cfg: &mut UiConfig, role: Role) {
    if role == Role::Accent {
        cfg.custom_accent = UiConfig::default().custom_accent;
    } else {
        cfg.custom_colors.remove(role.key());
    }
}

#[derive(Clone, Copy)]
struct Palette {
    values: [u32; 42],
    light: bool,
    manual_logo: bool,
}

impl Palette {
    fn get(&self, role: Role) -> u32 {
        self.values[role as usize]
    }
}

/// For automatic foregrounds, maximize the worst contrast across all panel
/// backgrounds. A mixed black/white palette cannot always share one legible
/// text color; the editor flags that case instead of silently changing manual colors.
fn readable_on(c: u32, surfaces: &[u32]) -> u32 {
    let worst = |fg| surfaces.iter().map(|&bg| contrast(fg, bg)).fold(21.0_f32, f32::min);
    let target = if worst(0) >= worst(0xffffff) { 0 } else { 0xffffff };
    (0..=20).map(|i| mix(c, target, i as f32 * 0.05)).find(|&v| worst(v) >= TEXT_CONTRAST).unwrap_or(target)
}

fn resolved(base: Base, accent: u32, cfg: Option<&UiConfig>) -> Palette {
    use Role::*;
    let pick = |role: Role, default| cfg.map_or(default, |c| role.value(c, default));
    let mut values = [0; 42];
    let backgrounds = [
        pick(Background, base.bg),
        pick(Surface, base.surface),
        pick(Raised, base.raised),
        pick(Hover, base.hover),
        pick(Pressed, base.pressed),
    ];
    let [bg, surface, raised, hover, pressed] = backgrounds;
    let light = luminance(bg) > 0.18;
    let on = pick(OnAccent, accent_foreground(accent));
    let (accent_hover, accent_pressed) = if light {
        (mix(accent, 0, 0.08), mix(accent, 0, 0.16))
    } else {
        (mix(accent, 0xffffff, 0.12), mix(accent, 0, 0.12))
    };
    let (danger, success, warning) =
        if light { (0xd23f38, 0x24915e, 0xb07c12) } else { (0xe0574f, 0x3aa876, 0xc99a2e) };
    let title_bar = pick(TitleBar, bg);
    let room_panel = pick(RoomPanel, surface);
    let room_toolbar = pick(RoomToolbar, surface);
    let all_surfaces = [bg, surface, raised, hover, pressed, title_bar, room_panel, room_toolbar];
    let text = |role, default| pick(role, readable_on(default, &all_surfaces));
    let danger = text(Danger, danger);
    let secondary = pick(Secondary, raised);
    let secondary_hover = pick(SecondaryHover, hover);
    let secondary_pressed = pick(SecondaryPressed, pressed);
    let field = pick(Field, surface);
    let primary_text = text(Text, base.text);
    let secondary_text =
        pick(SecondaryText, readable_on(primary_text, &[secondary, secondary_hover, secondary_pressed]));
    for (role, value) in [
        (Accent, accent),
        (Background, bg),
        (Surface, surface),
        (Raised, raised),
        (Hover, hover),
        (Pressed, pressed),
        (Video, pick(Video, base.video)),
        (Border, pick(Border, base.border)),
        (BorderStrong, pick(BorderStrong, base.border_strong)),
        (Text, text(Text, base.text)),
        (Muted, text(Muted, base.muted)),
        (Faint, text(Faint, base.faint)),
        (AccentHover, pick(AccentHover, readable(accent_hover, on))),
        (AccentPressed, pick(AccentPressed, readable(accent_pressed, on))),
        (OnAccent, on),
        (AccentText, text(AccentText, if light { mix(accent, 0, 0.25) } else { mix(accent, 0xffffff, 0.45) })),
        (Focus, pick(Focus, if light { mix(accent, 0, 0.05) } else { mix(accent, 0xffffff, 0.1) })),
        (Selection, pick(Selection, accent)),
        (AccentSubtle, pick(AccentSubtle, accent)),
        (Knob, pick(Knob, base.knob)),
        (Danger, danger),
        (DangerSubtle, pick(DangerSubtle, danger)),
        (Success, text(Success, success)),
        (Warning, text(Warning, warning)),
        (Idle, pick(Idle, base.idle)),
        (LogoCore, pick(LogoCore, accent)),
        (LogoRing, pick(LogoRing, pick(BorderStrong, base.border_strong))),
        (LogoSatellite, pick(LogoSatellite, accent)),
        (Secondary, secondary),
        (SecondaryHover, secondary_hover),
        (SecondaryPressed, secondary_pressed),
        (SecondaryText, secondary_text),
        (SecondaryBorder, pick(SecondaryBorder, pick(Border, base.border))),
        (SecondaryBorderHover, pick(SecondaryBorderHover, pick(BorderStrong, base.border_strong))),
        (IconTint, pick(IconTint, text(Muted, base.muted))),
        (IconHover, pick(IconHover, primary_text)),
        (Field, field),
        (FieldBorder, pick(FieldBorder, pick(Border, base.border))),
        (FieldText, pick(FieldText, readable(primary_text, field))),
        (TitleBar, title_bar),
        (RoomPanel, room_panel),
        (RoomToolbar, room_toolbar),
    ] {
        values[role as usize] = value;
    }
    Palette { values, light, manual_logo: cfg.is_some_and(|c| LogoCore.is_overridden(c)) }
}

fn chosen(cfg: &UiConfig) -> Palette {
    let (base, accent) = chosen_palette(cfg);
    resolved(base, accent, (cfg.theme == ThemeChoice::Custom).then_some(cfg))
}

/// Copy a preset's base colors exactly; accent-dependent colors remain
/// automatic, so the new palette is useful as a starting point.
pub fn customize_current(cfg: &mut UiConfig) {
    if cfg.theme == ThemeChoice::Custom {
        return;
    }
    let (base, accent) = chosen_palette(cfg);
    let preset = chosen(cfg);
    cfg.custom_colors.clear();
    cfg.custom_light = base.light;
    cfg.custom_accent = format!("#{accent:06x}");
    cfg.theme = ThemeChoice::Custom;
    let defaults = chosen(cfg);
    for role in [
        Role::Background,
        Role::Surface,
        Role::Raised,
        Role::Hover,
        Role::Pressed,
        Role::Video,
        Role::Border,
        Role::BorderStrong,
        Role::Text,
        Role::Muted,
        Role::Faint,
        Role::Idle,
        Role::Knob,
    ] {
        if preset.get(role) != defaults.get(role) {
            cfg.custom_colors.insert(role.key().into(), format!("#{:06x}", preset.get(role)));
        }
    }
}

/// Rows are published only when opening/using the palette editor or
/// changing the language, not on frame or timer callbacks. They represent the saved custom palette even
/// while Windows temporarily overrides the visible theme.
pub fn editor_rows(cfg: &UiConfig) -> Vec<crate::ThemeColor> {
    let custom = UiConfig { theme: ThemeChoice::Custom, ..cfg.clone() };
    let p = chosen(&custom);
    Role::ALL
        .iter()
        .map(|&role| {
            let (label, group) = role.metadata();
            let value = p.get(role);
            crate::ThemeColor {
                index: role as i32,
                label: label.into(),
                group,
                hex: format!("#{value:06x}").into(),
                value: color(value),
                overridden: role.is_overridden(&custom),
            }
        })
        .collect()
}

pub fn custom_base(cfg: &UiConfig) -> Color {
    let base = if cfg.custom_light { LIGHT } else { DARK };
    color(Role::Background.value(cfg, base.bg))
}

pub fn low_contrast(cfg: &UiConfig) -> bool {
    use Role::*;
    let p = chosen(cfg);
    let background = [Background, Surface, Raised, Hover, Pressed, TitleBar, RoomPanel, RoomToolbar];
    [Text, Muted, Faint, AccentText]
        .iter()
        .any(|&fg| background.iter().any(|&bg| contrast(p.get(fg), p.get(bg)) < TEXT_CONTRAST))
        || [Accent, AccentHover, AccentPressed].iter().any(|&bg| contrast(p.get(OnAccent), p.get(bg)) < TEXT_CONTRAST)
        || [Secondary, SecondaryHover, SecondaryPressed]
            .iter()
            .any(|&bg| contrast(p.get(SecondaryText), p.get(bg)) < TEXT_CONTRAST)
        || contrast(p.get(FieldText), p.get(Field)) < TEXT_CONTRAST
}

pub fn apply(ui: &AppWindow, cfg: &UiConfig) {
    use Role::*;
    let high_contrast = cfg.follow_system_contrast && system_high_contrast();
    let p = if high_contrast { resolved(CONTRAST, 0xffd600, None) } else { chosen(cfg) };
    let t = ui.global::<Theme>();
    t.set_roundness(cfg.corners.factor());
    let effective = if high_contrast { ButtonStyle::Square } else { cfg.button_style.effective(cfg.theme) };
    t.set_button_style(effective.index());
    t.set_motion(cfg.motion);
    t.set_logo_speed(match cfg.logo_speed {
        0 => 0.55,
        2 => 1.7,
        _ => 1.0,
    });
    t.set_logo_reverse(cfg.logo_reverse);
    t.set_font_family(cfg.font.family().into());
    let c = |role| color(p.get(role));
    t.set_bg(c(Background));
    t.set_surface(c(Surface));
    t.set_surface_raised(c(Raised));
    t.set_surface_hover(c(Hover));
    t.set_surface_pressed(c(Pressed));
    t.set_video_bg(c(Video));
    t.set_border(c(Border));
    t.set_border_strong(c(BorderStrong));
    t.set_text(c(Text));
    t.set_text_muted(c(Muted));
    t.set_text_faint(c(Faint));
    t.set_idle(c(Idle));
    t.set_knob(c(Knob));
    t.set_accent(c(Accent));
    t.set_accent_hover(c(AccentHover));
    t.set_accent_pressed(c(AccentPressed));
    t.set_on_accent(c(OnAccent));
    t.set_accent_text(c(AccentText));
    t.set_focus(c(Focus));
    t.set_selection(alpha(p.get(Selection), 0x66));
    t.set_accent_subtle(alpha(p.get(AccentSubtle), if p.light { 0x24 } else { 0x1f }));
    t.set_danger(c(Danger));
    t.set_danger_subtle(alpha(p.get(DangerSubtle), if p.light { 0x1f } else { 0x1a }));
    t.set_success(c(Success));
    t.set_warning(c(Warning));
    t.set_logo_core_start(c(if p.manual_logo { LogoCore } else { AccentHover }));
    t.set_logo_core_end(c(if p.manual_logo { LogoCore } else { AccentPressed }));
    t.set_logo_ring(c(LogoRing));
    t.set_logo_satellite(c(LogoSatellite));
    t.set_secondary(c(Secondary));
    t.set_secondary_hover(c(SecondaryHover));
    t.set_secondary_pressed(c(SecondaryPressed));
    t.set_secondary_text(c(SecondaryText));
    t.set_secondary_border(c(SecondaryBorder));
    t.set_icon_tint(c(IconTint));
    t.set_icon_hover(c(IconHover));
    t.set_field_bg(c(Field));
    t.set_field_border(c(FieldBorder));
    t.set_title_bar(c(TitleBar));
    t.set_room_panel(c(RoomPanel));
    t.set_room_toolbar(c(RoomToolbar));
    t.set_field_text(c(FieldText));
    t.set_secondary_border_hover(c(SecondaryBorderHover));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secondary_text_contrast_on_all_palettes() {
        for b in [DARK, LIGHT, ROSE, NAVY, WINE, NEON, FOREST, GRAPHITE, ARCTIC, CONTRAST] {
            for fg in [b.muted, b.faint] {
                let fg = readable(fg, b.pressed);
                for bg in [b.bg, b.surface, b.raised, b.hover, b.pressed] {
                    assert!(contrast(fg, bg) >= TEXT_CONTRAST, "foreground {fg:06x} on {bg:06x}");
                }
            }
        }
    }

    #[test]
    fn accent_label_contrast_across_brightnesses() {
        for a in [
            0x000000, 0xffffff, 0x3b78e0, 0x777777, 0xe0679a, 0x3d8bfd, 0xe04a4a, 0xffd600, 0xf5df39, 0x70d6a3,
            0xb7b7bf, 0x1e749b,
        ] {
            let fg = accent_foreground(a);
            assert!(contrast(fg, a) >= TEXT_CONTRAST);
            assert!(contrast(fg, readable(mix(a, 0x000000, 0.16), fg)) >= TEXT_CONTRAST);
            assert!(contrast(fg, readable(mix(a, 0xffffff, 0.12), fg)) >= TEXT_CONTRAST);
        }
    }
}

// Portable, versioned, strictly parsed visual settings only. No nickname,
// contact, invite, endpoint, path, credential or executable content.
pub fn export_code(cfg: &UiConfig) -> String {
    let theme = ThemeChoice::ALL.iter().position(|t| *t == cfg.theme).unwrap_or(0);
    let accent = parse_hex(&cfg.custom_accent).unwrap_or(0x3b78e0);
    let corners = Corners::ALL.iter().position(|c| *c == cfg.corners).unwrap_or(1);
    let geometry =
        format!("{theme}/#{accent:06x}/{}/{}/{corners}", u8::from(cfg.custom_light), cfg.button_style.index());
    let overrides = Role::ALL
        .iter()
        .filter(|&&role| role != Role::Accent)
        .filter_map(|role| {
            cfg.custom_colors.get(role.key()).and_then(|v| parse_hex(v)).map(|v| format!("{}:{v:06x}", *role as usize))
        })
        .collect::<Vec<_>>();
    if overrides.is_empty() {
        format!("orbit-theme/2/{geometry}")
    } else {
        format!("orbit-theme/3/{geometry}/{}", overrides.join(","))
    }
}

pub fn import_code(cfg: &mut UiConfig, input: &str) -> bool {
    let input = input.trim();
    if input.len() > 512 {
        return false;
    }
    let mut parts = input.split('/');
    if parts.next() != Some("orbit-theme") {
        return false;
    }
    let version = parts.next();
    if !matches!(version, Some("1" | "2" | "3")) {
        return false;
    }
    let Some(theme) = parts.next().and_then(|v| v.parse::<usize>().ok()).and_then(|i| ThemeChoice::ALL.get(i)) else {
        return false;
    };
    let Some(accent) = parts.next().and_then(parse_hex) else {
        return false;
    };
    let light = match parts.next() {
        Some("0") => false,
        Some("1") => true,
        _ => return false,
    };
    let (style, corners) = if version != Some("1") {
        let Some(style) = parts.next().and_then(|v| v.parse::<usize>().ok()).and_then(|i| ButtonStyle::ALL.get(i))
        else {
            return false;
        };
        let Some(corners) = parts.next().and_then(|v| v.parse::<usize>().ok()).and_then(|i| Corners::ALL.get(i)) else {
            return false;
        };
        (*style, *corners)
    } else {
        (cfg.button_style, cfg.corners)
    };
    let mut colors = BTreeMap::new();
    if version == Some("3") {
        let Some(slots) = parts.next() else { return false };
        for slot in slots.split(',') {
            let Some((id, hex)) = slot.split_once(':') else { return false };
            let Some(role) = id.parse::<i32>().ok().and_then(Role::from_index).filter(|r| *r != Role::Accent) else {
                return false;
            };
            let Some(value) = parse_hex(&format!("#{hex}")) else { return false };
            if colors.insert(role.key().into(), format!("#{value:06x}")).is_some() {
                return false;
            }
        }
    }
    if parts.next().is_some() {
        return false;
    }
    cfg.theme = *theme;
    cfg.custom_accent = format!("#{accent:06x}");
    cfg.custom_light = light;
    cfg.button_style = style;
    cfg.corners = corners;
    cfg.custom_colors = colors;
    true
}

#[cfg(test)]
mod portable_theme_tests {
    use super::*;
    #[test]
    fn roundtrip_and_invalid_input_are_atomic() {
        let mut cfg = UiConfig {
            theme: ThemeChoice::Custom,
            custom_accent: "#abcdef".into(),
            custom_light: true,
            button_style: ButtonStyle::Chamfered,
            corners: Corners::Round,
            ..Default::default()
        };
        let code = export_code(&cfg);
        let original = cfg.clone();
        assert!(!import_code(&mut cfg, "orbit-theme/1/99/#123456/0"));
        assert_eq!(cfg, original);
        let mut other = UiConfig::default();
        assert!(import_code(&mut other, &code));
        assert_eq!(export_code(&other), code);
        assert_eq!(other.button_style, ButtonStyle::Chamfered);
        let before = other.clone();
        assert!(!import_code(&mut other, "orbit-theme/2/4/#abcdef/1/99/0"));
        assert_eq!(other, before);
    }

    #[test]
    fn old_codes_keep_button_geometry_and_theme_indices() {
        let mut cfg = UiConfig { button_style: ButtonStyle::Pill, ..Default::default() };
        assert!(import_code(&mut cfg, "orbit-theme/1/6/#abcdef/0"));
        assert_eq!(cfg.theme, ThemeChoice::NeonDistrict);
        assert_eq!(cfg.button_style, ButtonStyle::Pill);
        assert_eq!(ButtonStyle::Auto.effective(cfg.theme), ButtonStyle::Chamfered);
        customize_current(&mut cfg);
        assert_eq!(cfg.theme, ThemeChoice::Custom);
        assert_eq!(cfg.custom_accent, "#f5df39");
        assert!(!cfg.custom_light);
    }
}

#[cfg(test)]
mod advanced_palette_tests {
    use super::*;

    #[test]
    fn individual_colors_roundtrip_and_reset() {
        let mut cfg = UiConfig { theme: ThemeChoice::Custom, ..Default::default() };
        assert!(set_color(&mut cfg, Role::Background, "112233"));
        assert!(set_color(&mut cfg, Role::LogoSatellite, "#abcdef"));
        assert!(!set_color(&mut cfg, Role::Text, "#+12345"));
        assert_eq!(chosen(&cfg).get(Role::Background), 0x112233);
        assert_eq!(chosen(&cfg).get(Role::LogoSatellite), 0xabcdef);
        let code = export_code(&cfg);
        assert!(code.starts_with("orbit-theme/3/"));
        let mut other = UiConfig::default();
        assert!(import_code(&mut other, &code));
        assert_eq!(export_code(&other), code);
        let before = other.clone();
        assert!(!import_code(&mut other, &(code.clone() + ",1:ffffff")));
        assert_eq!(other, before);
        reset_color(&mut other, Role::Background);
        assert_eq!(chosen(&other).get(Role::Background), DARK.bg);
        assert_eq!(chosen(&other).get(Role::LogoSatellite), 0xabcdef);
    }

    #[test]
    fn complete_palette_fits_portable_code_limit() {
        let mut cfg = UiConfig { theme: ThemeChoice::Custom, ..Default::default() };
        for role in Role::ALL {
            assert!(set_color(&mut cfg, role, &format!("#{:06x}", role as u32 * 0x010101)));
        }
        let code = export_code(&cfg);
        assert!(code.len() <= 512);
        let mut other = UiConfig::default();
        assert!(import_code(&mut other, &code));
        assert_eq!(other.custom_colors, cfg.custom_colors);
        assert_eq!(other.custom_accent, cfg.custom_accent);
    }

    #[test]
    fn manual_text_is_exact_and_conflict_is_reported() {
        let mut cfg = UiConfig { theme: ThemeChoice::Custom, ..Default::default() };
        assert!(set_color(&mut cfg, Role::Text, "#111214"));
        assert_eq!(chosen(&cfg).get(Role::Text), 0x111214);
        assert!(low_contrast(&cfg));
    }

    #[test]
    fn registry_has_stable_keys() {
        for (i, role) in Role::ALL.iter().enumerate() {
            assert_eq!(*role as usize, i);
            assert_eq!(role.key(), THEME_COLOR_KEYS[i]);
        }
    }
}
