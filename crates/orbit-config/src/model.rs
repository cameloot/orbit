use std::net::IpAddr;

use orbit_core::{
    AudioBitrate, CodecPreference, DisplayName, EncoderPreference, FrameRate, Resolution, StreamProfile, VideoBitrate,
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
    pub audio: AudioConfig,
    pub network: NetworkConfig,
    pub playback: PlaybackConfig,
    pub diagnostics: DiagnosticsConfig,
    pub ui: UiConfig,
    pub startup: StartupConfig,
    pub last_room: Option<LastRoom>,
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
            audio: AudioConfig::default(),
            network: NetworkConfig::default(),
            playback: PlaybackConfig::default(),
            diagnostics: DiagnosticsConfig::default(),
            ui: UiConfig::default(),
            startup: StartupConfig::default(),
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
            capture_cursor: true,
        }
    }
}

/// Shared-content audio. There is intentionally no microphone setting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// Whether content audio is transmitted at all.
    pub share_audio: bool,
    pub bitrate_kbps: AudioBitrate,
    /// Executable names (e.g. "chrome") whose audio is shared. Remembered
    /// between rooms; communication apps are refused by the audio layer.
    pub apps: Vec<String>,
    /// Windows 10: endpoint id of the output device whose sound is sent;
    /// `None` follows Windows' default device.
    pub system_device: Option<String>,
}

impl AudioConfig {
    pub const MAX_APPS: usize = 16;

    fn validate(&self) -> Result<(), ValidationError> {
        let ok = self.apps.len() <= Self::MAX_APPS
            && self.apps.iter().all(|a| {
                !a.is_empty() && a.len() <= 64 && a.chars().all(|c| c.is_alphanumeric() || "._- ".contains(c))
            })
            && self.system_device.as_ref().is_none_or(|d| d.len() <= 512);
        if ok { Ok(()) } else { Err(ValidationError::AudioApps) }
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self { share_audio: true, bitrate_kbps: AudioBitrate::default(), apps: Vec::new(), system_device: None }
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
}

impl LatencyMode {
    pub const ALL: [LatencyMode; 3] = [Self::Low, Self::Balanced, Self::Stable];

    /// Audio jitter-buffer target in milliseconds.
    pub fn audio_ms(self) -> u32 {
        match self {
            Self::Low => 40,
            Self::Balanced => 100,
            Self::Stable => 200,
        }
    }

    /// Video-only playout delay in milliseconds.
    pub fn video_ms(self) -> u32 {
        match self {
            Self::Low => 30,
            Self::Balanced => 80,
            Self::Stable => 180,
        }
    }
}

impl PlaybackConfig {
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
    /// Windows' high contrast mode switches Orbit to its high contrast
    /// theme while it is on (the chosen theme stays saved).
    pub follow_system_contrast: bool,
    /// Closing the window during a room keeps it running in the tray.
    pub close_to_tray: bool,
    pub shortcuts: Shortcuts,
    /// Interface size, percent of the system scale (90-125).
    pub zoom: u16,
    pub corners: Corners,
    pub font: UiFont,
    /// Interface animations (the logo, hover fades).
    pub motion: bool,
    /// Name labels on the screens shown in a room.
    pub tile_names: bool,
    /// The welcome screen was completed (name chosen).
    pub onboarded: bool,
    /// Sounds when someone joins, leaves or starts sharing.
    pub sounds: bool,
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
            host_preview: true,
            auto_start: true,
            window: None,
            theme: ThemeChoice::default(),
            custom_accent: "#3b78e0".into(),
            custom_light: false,
            follow_system_contrast: true,
            close_to_tray: true,
            shortcuts: Shortcuts::default(),
            zoom: 100,
            corners: Corners::default(),
            font: UiFont::default(),
            motion: true,
            tile_names: true,
            onboarded: false,
            sounds: true,
            sound_level: 1,
            language: "auto".into(),
            show_pointer_overlay: true,
            allow_pointing: true,
            notifications: true,
            hide_from_share: true,
        }
    }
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
}

impl ThemeChoice {
    pub const ALL: [ThemeChoice; 6] = [Self::Dark, Self::Rose, Self::Blue, Self::Red, Self::Custom, Self::HighContrast];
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
