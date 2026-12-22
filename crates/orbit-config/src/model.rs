use std::collections::BTreeMap;
use std::net::IpAddr;

use orbit_core::{
    AudioBitrate, CodecPreference, DisplayName, EncoderPreference, FrameRate, GpuBudget, Resolution, StreamProfile,
    VideoBitrate,
};
use serde::{Deserialize, Serialize};

/// Root configuration. Missing sections/fields take defaults so older files
/// keep loading; out-of-range values are rejected by [`AppConfig::validate`]
/// or by the field types themselves during deserialization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub schema_version: u32,
    pub profile: ProfileConfig,
    pub video: VideoConfig,
    /// Explicit reusable quality settings, independent of visited rooms.
    pub video_presets: [VideoConfig; 3],
    pub audio: AudioConfig,
    pub network: NetworkConfig,
    pub playback: PlaybackConfig,
    pub diagnostics: DiagnosticsConfig,
    pub ui: UiConfig,
    pub startup: StartupConfig,
    pub connect: ConnectConfig,
    pub last_room: Option<LastRoom>,
}

/// Orbit Connect is opt-in and restricted to one explicitly selected LAN/VPN.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectConfig {
    pub enabled: bool,
    pub intro_seen: bool,
    pub adapter_name: String,
    pub bind_address: Option<std::net::Ipv4Addr>,
    pub invite_sound: bool,
    pub invite_hotkeys: bool,
    /// 0: disabled, 1-3: right (top/center/bottom), 4-6: left.
    pub invite_popup: u8,
    /// 0: compact, 1: normal, 2: large.
    pub invite_size: u8,
    pub invite_position: u8,
    pub do_not_disturb: bool,
    /// Avoid drawing over another fullscreen application.
    pub quiet_fullscreen: bool,
}

impl Default for ConnectConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            intro_seen: false,
            adapter_name: String::new(),
            bind_address: None,
            invite_sound: true,
            invite_hotkeys: true,
            invite_popup: 2,
            invite_size: 1,
            invite_position: 2,
            do_not_disturb: false,
            quiet_fullscreen: true,
        }
    }
}

/// What happens when Orbit starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StartupConfig {
    /// Program opened together with Orbit (usually the private-network
    /// client, e.g. Radmin VPN), unless it is already running.
    pub open_with: Option<std::path::PathBuf>,
    /// The "open your private network too?" question was answered.
    pub asked: bool,
    /// Start with Windows, in the tray.
    pub with_windows: bool,
    /// The "allow Orbit through the firewall?" question was answered.
    pub firewall_asked: bool,
    /// Ask GitHub for a newer version when Orbit opens (only then).
    pub check_updates: bool,
    /// Version that ran last, to say "updated to X" once after an update.
    pub last_version: String,
}

impl Default for StartupConfig {
    fn default() -> Self {
        Self {
            open_with: None,
            asked: false,
            with_windows: false,
            firewall_asked: false,
            check_updates: true,
            last_version: String::new(),
        }
    }
}

impl AppConfig {
    pub const SCHEMA_VERSION: u32 = 1;

    /// Repair individual cosmetic/remembered preferences without resetting
    /// unrelated network, video and profile settings in otherwise valid files.
    pub(crate) fn normalize_preferences(&mut self) {
        if !UiConfig::ZOOMS.contains(&self.ui.zoom) {
            self.ui.zoom = UiConfig::default().zoom;
        }
        if !UiConfig::LANGUAGES.contains(&self.ui.language.as_str()) {
            self.ui.language = UiConfig::default().language;
        }
        self.ui.sound_level = self.ui.sound_level.min(2);
        if parse_theme_hex(&self.ui.custom_accent).is_none() {
            self.ui.custom_accent = UiConfig::default().custom_accent;
        }
        self.ui.custom_colors.retain(|key, value| {
            key != "accent" && THEME_COLOR_KEYS.contains(&key.as_str()) && parse_theme_hex(value).is_some()
        });
        self.ui.logo_speed = self.ui.logo_speed.min(2);
        if self.connect.invite_popup > 6 {
            self.connect.invite_popup = ConnectConfig::default().invite_popup;
        }
        self.connect.invite_size = self.connect.invite_size.min(2);
        if !(1..=6).contains(&self.connect.invite_position) {
            self.connect.invite_position = 2;
        }
        if self.connect.invite_popup != 0 {
            self.connect.invite_position = self.connect.invite_popup;
        }
        self.playback.people_volume.retain(|name, volume| {
            DisplayName::parse(name).is_ok() && volume.is_finite() && (0.0..=1.0).contains(volume)
        });
        while self.playback.people_volume.len() > PlaybackConfig::MAX_PEOPLE_VOLUMES {
            let _ = self.playback.people_volume.pop_last();
        }
    }

    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.schema_version != Self::SCHEMA_VERSION {
            return Err(ValidationError::UnsupportedSchema(self.schema_version));
        }
        self.network.validate()?;
        self.playback.validate()?;
        self.audio.validate()?;
        Ok(())
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: Self::SCHEMA_VERSION,
            profile: ProfileConfig::default(),
            video: VideoConfig::default(),
            video_presets: default_video_presets(),
            audio: AudioConfig::default(),
            network: NetworkConfig::default(),
            playback: PlaybackConfig::default(),
            diagnostics: DiagnosticsConfig::default(),
            ui: UiConfig::default(),
            startup: StartupConfig::default(),
            connect: ConnectConfig::default(),
            last_room: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileConfig {
    /// Last display name used to join a room. Convenience only.
    pub display_name: Option<DisplayName>,
}

/// Default broadcast settings, pre-filled when creating a room.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoConfig {
    pub resolution: Resolution,
    pub frame_rate: FrameRate,
    pub bitrate_kbps: VideoBitrate,
    pub encoder: EncoderPreference,
    pub codec: CodecPreference,
    pub profile: StreamProfile,
    /// Text mode: sharp text first (full resolution, at most 30 fps, the
    /// picture refined once the screen stops changing).
    pub text_mode: bool,
    pub gpu_budget: GpuBudget,
    pub capture_cursor: bool,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            resolution: Resolution::default(),
            frame_rate: FrameRate::default(),
            bitrate_kbps: VideoBitrate::default(),
            encoder: EncoderPreference::default(),
            codec: CodecPreference::default(),
            profile: StreamProfile::default(),
            text_mode: false,
            gpu_budget: GpuBudget::Adaptive,
            capture_cursor: true,
        }
    }
}

fn default_video_presets() -> [VideoConfig; 3] {
    [
        VideoConfig { profile: StreamProfile::Quality, ..VideoConfig::default() },
        VideoConfig {
            resolution: Resolution::Source,
            frame_rate: FrameRate::Fps30,
            bitrate_kbps: VideoBitrate::PRESETS[2],
            profile: StreamProfile::Quality,
            ..VideoConfig::default()
        },
        VideoConfig {
            resolution: Resolution::FullHd1080,
            frame_rate: FrameRate::Fps30,
            bitrate_kbps: VideoBitrate::PRESETS[0],
            text_mode: true,
            profile: StreamProfile::Quality,
            ..VideoConfig::default()
        },
    ]
}

/// Shared-content audio. There is intentionally no microphone setting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// Whether content audio is transmitted at all.
    pub share_audio: bool,
    /// Discover render sessions automatically, excluding communication apps.
    pub automatic_apps: bool,
    pub bitrate_kbps: AudioBitrate,
    /// Executable names (e.g. "chrome") whose audio is shared. Remembered
    /// between rooms; communication apps are refused by the audio layer.
    pub apps: Vec<String>,
    /// User exclusions apply to automatic and manual capture.
    pub excluded_apps: Vec<String>,
    /// Per-application mix, 0..=100 percent.
    pub app_gains: std::collections::BTreeMap<String, u8>,
    /// Windows 10: endpoint id of the output device whose sound is sent;
    /// `None` follows Windows' default device.
    pub system_device: Option<String>,
}

impl AudioConfig {
    pub const MAX_APPS: usize = 16;
    pub const MAX_AUDIO_RULES: usize = 64;

    fn validate(&self) -> Result<(), ValidationError> {
        let ok = self.apps.len() <= Self::MAX_APPS
            && self.excluded_apps.len() <= Self::MAX_AUDIO_RULES
            && self.app_gains.len() <= Self::MAX_AUDIO_RULES
            && self.apps.iter().chain(&self.excluded_apps).chain(self.app_gains.keys()).all(|a| {
                !a.is_empty() && a.len() <= 64 && a.chars().all(|c| c.is_alphanumeric() || "._- ".contains(c))
            })
            && self.app_gains.values().all(|gain| *gain <= 100)
            && self.system_device.as_ref().is_none_or(|d| d.len() <= 512);
        if ok { Ok(()) } else { Err(ValidationError::AudioApps) }
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            share_audio: true,
            automatic_apps: true,
            bitrate_kbps: AudioBitrate::default(),
            apps: Vec::new(),
            excluded_apps: Vec::new(),
            app_gains: Default::default(),
            system_device: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InviteLifetime {
    Minutes15,
    #[default]
    Hour1,
    Hours4,
    Hours24,
}

impl InviteLifetime {
    pub const ALL: [InviteLifetime; 4] = [Self::Minutes15, Self::Hour1, Self::Hours4, Self::Hours24];

    pub fn as_secs(self) -> u64 {
        match self {
            Self::Minutes15 => 15 * 60,
            Self::Hour1 => 60 * 60,
            Self::Hours4 => 4 * 60 * 60,
            Self::Hours24 => 24 * 60 * 60,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkConfig {
    /// UDP port the host listens on while a room is open (and only then).
    pub port: u16,
    /// Local address to bind (e.g. the Radmin VPN or Tailscale adapter).
    /// `None` means the host must pick an adapter when creating a room;
    /// Orbit never binds all interfaces implicitly.
    pub bind_address: Option<IpAddr>,
    pub connect_timeout_secs: u16,
    pub max_viewers: u8,
    pub invite_lifetime: InviteLifetime,
    /// Host: participants may share their own screens.
    pub allow_guest_sharing: bool,
    /// Offer "also over the internet" when creating a room.
    pub internet_option: bool,
    /// Rooms keep the same invite ("sala fixa"), private network only.
    pub fixed_room: bool,
    /// Every new participant needs the host's yes, on the private network
    /// too (internet joins always do).
    pub approve_joins: bool,
    /// A router mapping without expiry that a crash may have left open;
    /// removed on the next start.
    pub upnp_leftover: Option<u16>,
}

impl NetworkConfig {
    pub const MIN_PORT: u16 = 1024;
    pub const TIMEOUT_RANGE: std::ops::RangeInclusive<u16> = 3..=60;
    pub const VIEWERS_RANGE: std::ops::RangeInclusive<u8> = 1..=8;

    fn validate(&self) -> Result<(), ValidationError> {
        if self.port < Self::MIN_PORT {
            return Err(ValidationError::Port);
        }
        if !Self::TIMEOUT_RANGE.contains(&self.connect_timeout_secs) {
            return Err(ValidationError::ConnectTimeout);
        }
        if !Self::VIEWERS_RANGE.contains(&self.max_viewers) {
            return Err(ValidationError::MaxViewers);
        }
        if let Some(addr) = self.bind_address
            && addr.is_unspecified()
        {
            return Err(ValidationError::UnspecifiedBindAddress);
        }
        Ok(())
    }
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            port: 47_800,
            bind_address: None,
            connect_timeout_secs: 10,
            max_viewers: 4,
            invite_lifetime: InviteLifetime::default(),
            allow_guest_sharing: true,
            internet_option: true,
            fixed_room: false,
            approve_joins: false,
            upnp_leftover: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackConfig {
    /// Viewer-side content volume, 0.0..=1.0.
    pub volume: f32,
    pub latency: LatencyMode,
    /// Evens out loudness between screens (a loud game next to a quiet video).
    pub balance: bool,
    /// Display stays on while watching (sharing always keeps it on).
    pub keep_awake: bool,
    /// Each friend's screen volume, by display name, kept between rooms.
    pub people_volume: std::collections::BTreeMap<String, f32>,
}

/// Viewer buffering: lower delay vs. resilience to network jitter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LatencyMode {
    Low,
    #[default]
    Balanced,
    Stable,
    UltraLow,
}

impl LatencyMode {
    pub const ALL: [LatencyMode; 4] = [Self::Low, Self::Balanced, Self::Stable, Self::UltraLow];

    /// Audio jitter-buffer target in milliseconds.
    pub fn audio_ms(self) -> u32 {
        match self {
            Self::Low => 40,
            Self::Balanced => 100,
            Self::Stable => 200,
            Self::UltraLow => 20,
        }
    }

    /// Video-only playout delay in milliseconds.
    pub fn video_ms(self) -> u32 {
        match self {
            Self::Low => 30,
            Self::Balanced => 80,
            Self::Stable => 180,
            Self::UltraLow => 12,
        }
    }
}

impl PlaybackConfig {
    pub const MAX_PEOPLE_VOLUMES: usize = 64;

    fn validate(&self) -> Result<(), ValidationError> {
        if self.volume.is_finite() && (0.0..=1.0).contains(&self.volume) {
            Ok(())
        } else {
            Err(ValidationError::Volume)
        }
    }
}

impl Default for PlaybackConfig {
    fn default() -> Self {
        Self {
            volume: 0.8,
            latency: LatencyMode::default(),
            balance: true,
            keep_awake: true,
            people_volume: std::collections::BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagnosticsConfig {
    pub show_overlay: bool,
    /// Records the app's health (memory, GPU, handles, CPU, room metrics)
    /// to `diagnostics\` every few seconds and makes the report complete.
    pub developer: bool,
}

/// Viewer and window preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// Show the participant panel next to the video.
    pub side_panel: bool,
    /// Place the local room panel on the left (default: right).
    pub side_panel_left: bool,
    /// Host: show a local preview of what is being shared.
    pub host_preview: bool,
    /// Host: start broadcasting as soon as the room is created.
    pub auto_start: bool,
    /// Last window size (physical px) and state, restored at launch.
    pub window: Option<WindowState>,
    pub theme: ThemeChoice,
    /// Custom theme: accent color `#rrggbb` and light or dark base.
    pub custom_accent: String,
    pub custom_light: bool,
    /// Optional per-element colors. Keys are stable; missing values remain automatic.
    pub custom_colors: BTreeMap<String, String>,
    /// Windows' high contrast mode switches Orbit to its high contrast
    /// theme while it is on (the chosen theme stays saved).
    pub follow_system_contrast: bool,
    /// Closing the window during a room keeps it running in the tray.
    pub close_to_tray: bool,
    /// Guests may opt out of the leave-room confirmation.
    pub skip_leave_confirmation: bool,
    pub shortcuts: Shortcuts,
    /// Interface size, percent of the system scale (90-125).
    pub zoom: u16,
    pub corners: Corners,
    /// Shape of action buttons, independent of the other UI corners.
    pub button_style: ButtonStyle,
    pub font: UiFont,
    /// Interface animations (the logo, hover fades).
    pub motion: bool,
    /// Optional continuous animation on the home screen. The intro remains animated.
    pub home_logo_motion: bool,
    pub logo_speed: u8,
    pub logo_reverse: bool,
    /// Name labels on the screens shown in a room.
    pub tile_names: bool,
    /// The welcome screen was completed (name chosen).
    pub onboarded: bool,
    /// Revision of the independent brand welcome acknowledged by this user.
    pub welcome_revision: u8,
    /// Sounds when someone joins, leaves or starts sharing.
    pub sounds: bool,
    pub sound_join: bool,
    pub sound_leave: bool,
    pub sound_share: bool,
    /// Sound volume step: 0 low, 1 medium, 2 high.
    pub sound_level: u8,
    /// Interface language: "auto" (follows Windows), "pt-BR" or "en".
    pub language: String,
    /// Marks others make on the screen you share also show on your monitor.
    pub show_pointer_overlay: bool,
    /// Others may point at the screen you share.
    pub allow_pointing: bool,
    /// Windows notifications while Orbit is in the background.
    pub notifications: bool,
    /// Orbit's own window stays out of a shared monitor.
    pub hide_from_share: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            side_panel: true,
            side_panel_left: false,
            host_preview: true,
            auto_start: true,
            window: None,
            theme: ThemeChoice::default(),
            custom_accent: "#3b78e0".into(),
            custom_light: false,
            custom_colors: BTreeMap::new(),
            follow_system_contrast: true,
            close_to_tray: true,
            skip_leave_confirmation: false,
            shortcuts: Shortcuts::default(),
            zoom: 100,
            corners: Corners::default(),
            button_style: ButtonStyle::default(),
            font: UiFont::default(),
            motion: true,
            home_logo_motion: true,
            logo_speed: 1,
            logo_reverse: false,
            tile_names: true,
            onboarded: false,
            welcome_revision: 0,
            sounds: true,
            sound_join: true,
            sound_leave: true,
            sound_share: true,
            sound_level: 1,
            language: "auto".into(),
            show_pointer_overlay: true,
            allow_pointing: true,
            notifications: true,
            hide_from_share: true,
        }
    }
}

/// Stable keys for theme-code portability and bounded configuration.
pub const THEME_COLOR_KEYS: [&str; 42] = [
    "accent",
    "background",
    "surface",
    "raised",
    "hover",
    "pressed",
    "video",
    "border",
    "border_strong",
    "text",
    "muted",
    "faint",
    "accent_hover",
    "accent_pressed",
    "on_accent",
    "accent_text",
    "focus",
    "selection",
    "accent_subtle",
    "knob",
    "danger",
    "danger_subtle",
    "success",
    "warning",
    "idle",
    "logo_core",
    "logo_ring",
    "logo_satellite",
    "secondary",
    "secondary_hover",
    "secondary_pressed",
    "secondary_text",
    "secondary_border",
    "icon_tint",
    "icon_hover",
    "field",
    "field_border",
    "title_bar",
    "room_panel",
    "room_toolbar",
    "field_text",
    "secondary_border_hover",
];

/// Strict opaque #RRGGBB; malformed preferences cannot affect other settings.
pub fn parse_theme_hex(s: &str) -> Option<u32> {
    let hex = s.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

impl UiConfig {
    pub const ZOOMS: [u16; 4] = [90, 100, 110, 125];
    pub const LANGUAGES: [&'static str; 3] = ["auto", "pt-BR", "en"];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Corners {
    Square,
    #[default]
    Soft,
    Round,
}

impl Corners {
    pub const ALL: [Corners; 3] = [Self::Square, Self::Soft, Self::Round];

    /// Multiplier of the base corner radii.
    pub fn factor(self) -> f32 {
        match self {
            Self::Square => 0.0,
            Self::Soft => 1.0,
            Self::Round => 2.0,
        }
    }
}

/// Local button geometry. The automatic mode preserves classic corners
/// except for Neon District, which uses asymmetric clipped corners.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonStyle {
    #[default]
    Auto,
    Square,
    Soft,
    Pill,
    Chamfered,
}

impl ButtonStyle {
    pub const ALL: [Self; 5] = [Self::Auto, Self::Square, Self::Soft, Self::Pill, Self::Chamfered];

    pub fn index(self) -> i32 {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0) as i32
    }

    pub fn effective(self, theme: ThemeChoice) -> Self {
        if self == Self::Auto && theme == ThemeChoice::NeonDistrict { Self::Chamfered } else { self }
    }
}

/// Interface typeface (all ship with Windows 10/11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiFont {
    #[default]
    SegoeUi,
    Bahnschrift,
    Trebuchet,
}

impl UiFont {
    pub const ALL: [UiFont; 3] = [Self::SegoeUi, Self::Bahnschrift, Self::Trebuchet];

    pub fn family(self) -> &'static str {
        match self {
            Self::SegoeUi => "Segoe UI",
            Self::Bahnschrift => "Bahnschrift",
            Self::Trebuchet => "Trebuchet MS",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    #[default]
    Dark,
    Rose,
    Blue,
    Red,
    Custom,
    /// Pure black and white with a yellow accent, for low vision.
    HighContrast,
    NeonDistrict,
    Forest,
    Graphite,
    Arctic,
}

impl ThemeChoice {
    pub const ALL: [ThemeChoice; 10] = [
        Self::Dark,
        Self::Rose,
        Self::Blue,
        Self::Red,
        Self::Custom,
        Self::HighContrast,
        Self::NeonDistrict,
        Self::Forest,
        Self::Graphite,
        Self::Arctic,
    ];
}

/// Keyboard shortcuts. Room keys are single key names ("F", "F11",
/// "Espaço"); the global one has modifiers ("Ctrl+Alt+O"). Unparseable
/// entries fall back to the defaults at load time instead of failing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shortcuts {
    pub fullscreen: String,
    pub compact: String,
    pub layout: String,
    pub share: String,
    pub mute: String,
    pub diagnostics: String,
    pub panel: String,
    pub copy_invite: String,
    /// Works anywhere in Windows: start/stop sharing.
    pub global_share: String,
    pub invite_accept: String,
    pub invite_decline: String,
}

impl Default for Shortcuts {
    fn default() -> Self {
        Self {
            fullscreen: "F".into(),
            compact: "I".into(),
            layout: "G".into(),
            share: "S".into(),
            mute: "M".into(),
            diagnostics: "D".into(),
            panel: "P".into(),
            copy_invite: "C".into(),
            global_share: "Ctrl+Alt+O".into(),
            invite_accept: "Ctrl+F9".into(),
            invite_decline: "Ctrl+F10".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowState {
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

/// What "Transmitir de novo" reuses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LastRoom {
    /// Stable source key (monitor device name or window executable).
    pub source_key: String,
    pub source_title: String,
    /// The room also accepted joins from the internet.
    #[serde(default)]
    pub internet: bool,
    /// Only this part of the screen was shared.
    #[serde(default)]
    pub crop: Option<orbit_core::Crop>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    #[error("unsupported configuration schema version {0}")]
    UnsupportedSchema(u32),
    #[error("port must be between 1024 and 65535")]
    Port,
    #[error("connection timeout must be between 3 and 60 seconds")]
    ConnectTimeout,
    #[error("maximum viewers must be between 1 and 8")]
    MaxViewers,
    #[error("bind address must be a specific adapter address, not 0.0.0.0 or ::")]
    UnspecifiedBindAddress,
    #[error("volume must be between 0.0 and 1.0")]
    Volume,
    #[error("invalid audio application list")]
    AudioApps,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_of_life_preferences_default_and_persist() {
        let mut config: AppConfig = toml::from_str("[audio]\nshare_audio = true\n[ui]\nclose_to_tray = true").unwrap();
        assert!(config.audio.automatic_apps);
        assert!(!config.ui.skip_leave_confirmation);
        config.audio.automatic_apps = false;
        config.ui.skip_leave_confirmation = true;
        let restored: AppConfig = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert!(!restored.audio.automatic_apps);
        assert!(restored.ui.skip_leave_confirmation);
    }

    #[test]
    fn normalize_repairs_only_invalid_preferences() {
        let mut config = AppConfig::default();
        config.network.port = 12345;
        config.ui.zoom = 0;
        config.ui.language = "unknown".into();
        config.ui.sound_level = 255;
        config.playback.people_volume.insert("Alice".into(), 0.5);
        config.playback.people_volume.insert("Bob".into(), f32::NAN);
        config.playback.people_volume.insert("Carol".into(), 2.0);
        config.normalize_preferences();
        assert_eq!(config.network.port, 12345);
        assert_eq!(config.ui.zoom, 100);
        assert_eq!(config.ui.language, "auto");
        assert_eq!(config.ui.sound_level, 2);
        assert_eq!(config.playback.people_volume.len(), 1);
        assert_eq!(config.playback.people_volume["Alice"], 0.5);
    }
    #[test]
    fn invite_preferences_upgrade_and_validate_without_resetting_network() {
        let mut config: AppConfig = toml::from_str("[connect]\nenabled = true").unwrap();
        assert!(config.connect.enabled);
        assert!(config.connect.invite_sound);
        assert!(config.connect.invite_hotkeys);
        assert!(config.connect.quiet_fullscreen);
        assert_eq!(config.connect.invite_popup, 2);
        config.connect.invite_popup = 6;
        config.connect.invite_sound = false;
        let copy: AppConfig = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(copy.connect, config.connect);
        config.connect.invite_popup = 255;
        config.normalize_preferences();
        assert_eq!(config.connect.invite_popup, 2);
        assert!(config.connect.enabled);
        assert!(!config.connect.invite_sound);
    }

    #[test]
    fn new_notification_settings_keep_the_saved_placement() {
        let mut config: AppConfig = toml::from_str("[connect]\ninvite_popup = 5").unwrap();
        assert_eq!(config.connect.invite_size, 1);
        assert!(!config.connect.do_not_disturb);
        config.normalize_preferences();
        assert_eq!(config.connect.invite_position, 5);
        config.connect.invite_popup = 0;
        config.connect.invite_size = 99;
        config.normalize_preferences();
        assert_eq!(config.connect.invite_position, 5);
        assert_eq!(config.connect.invite_size, 2);
    }

    #[test]
    fn connect_is_opt_in_and_does_not_select_a_network_by_default() {
        let config: AppConfig = toml::from_str("").unwrap();
        assert!(!config.connect.enabled);
        assert!(!config.connect.intro_seen);
        assert!(config.connect.bind_address.is_none());
        let roundtrip: AppConfig = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(roundtrip.connect, config.connect);
    }
}

#[cfg(test)]
mod appearance_tests {
    use super::*;

    #[test]
    fn corrupt_colors_do_not_reset_other_preferences() {
        let mut c = AppConfig::default();
        c.ui.side_panel_left = true;
        c.ui.custom_colors.insert("background".into(), "#112233".into());
        c.ui.custom_colors.insert("text".into(), "invalid".into());
        c.ui.custom_colors.insert("unknown".into(), "#abcdef".into());
        c.ui.custom_accent = "#+12345".into();
        c.normalize_preferences();
        assert_eq!(c.ui.custom_colors.len(), 1);
        assert_eq!(c.ui.custom_colors.get("background").map(String::as_str), Some("#112233"));
        assert_eq!(c.ui.custom_accent, UiConfig::default().custom_accent);
        assert!(c.ui.side_panel_left);
    }

    #[test]
    fn old_preferences_default_new_appearance_options() {
        let mut ui: UiConfig = toml::from_str("theme = \"neon_district\"\nside_panel_left = true\n").unwrap();
        assert_eq!(ui.theme, ThemeChoice::NeonDistrict);
        assert!(ui.side_panel_left);
        assert_eq!(ui.button_style, ButtonStyle::Auto);
        assert!(ui.home_logo_motion);
        assert_eq!(ui.button_style.effective(ui.theme), ButtonStyle::Chamfered);
        ui.button_style = ButtonStyle::Pill;
        ui.home_logo_motion = false;
        assert_eq!(ui.button_style.effective(ui.theme), ButtonStyle::Pill);
        let encoded = toml::to_string(&ui).unwrap();
        assert_eq!(toml::from_str::<UiConfig>(&encoded).unwrap(), ui);
    }
}
