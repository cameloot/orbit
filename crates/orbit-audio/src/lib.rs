//! Shared-content audio. There is deliberately no microphone, voice or call
//! code anywhere in Orbit.
//!
//! Capture uses WASAPI *process loopback* in include mode only: each selected
//! application's process tree is captured separately and mixed. Automatic
//! mode discovers render sessions; manual mode uses selected applications.
//! On systems without process loopback, the legacy device mode pauses for
//! recognized communication apps. Neither mode can distinguish calls from
//! other audio in a single browser or unknown communication application.

mod codec;
mod level;
#[cfg_attr(not(windows), allow(dead_code))]
mod mixer;
#[cfg(any(windows, test))]
mod routing;

#[cfg(windows)]
#[allow(unsafe_code)]
mod win;

pub use codec::{ContentDecoder, ContentEncoder};
pub use level::Leveler;
#[cfg(windows)]
pub use win::{
    AudioCapture, AudioPlayback, list_audio_apps, list_output_devices, process_loopback_supported, volume_bits,
    windows_build,
};

#[cfg(not(windows))]
pub fn list_audio_apps() -> Vec<AudioApp> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn list_output_devices() -> Vec<OutputDevice> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn windows_build() -> u32 {
    0
}

#[cfg(not(windows))]
pub fn process_loopback_supported() -> bool {
    false
}

/// An output device whose sound can be sent on Windows 10.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputDevice {
    /// Endpoint id, stable across restarts.
    pub id: String,
    pub name: String,
    /// Windows' default output right now.
    pub default: bool,
    /// Communication app playing there (its sound would hold this back).
    pub talk: Option<String>,
}

/// An application that currently has an audio session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioApp {
    /// Executable stem, e.g. "chrome". Used as the stable selection key.
    pub exe: String,
    /// Human-friendly name for the UI.
    pub display_name: String,
    /// Currently producing sound.
    pub active: bool,
    /// Communication applications can never be selected.
    pub blocked: bool,
}

/// Executable stems of communication applications that Orbit refuses to
/// capture, even if the host tries to select them.
const COMMUNICATION_APPS: &[&str] = &[
    "discord",
    "discordptb",
    "discordcanary",
    "discorddevelopment",
    "whatsapp",
    "whatsapp.root",
    "telegram",
    "teams",
    "ms-teams",
    "msteams",
    "skype",
    "lync",
    "zoom",
    "slack",
    "signal",
    "viber",
    "messenger",
    "element",
    "mumble",
    "teamspeak",
    "teamspeak3",
    "teamspeak5",
    "teamspeak6",
    "ts5client",
    "ts6client",
    "ts3client",
    "tschat",
    "vesktop",
    "armcord",
    "legcord",
    "webcord",
    "ts3client_win64",
    "ts3client_win32",
    "guilded",
    "webex",
    "ciscowebexstart",
    "googlemeet",
    "line",
    "wechat",
    "weixin",
    "kakaotalk",
    "phoneexperiencehost",
    "yourphone",
];

pub fn is_communication_app(exe: &str) -> bool {
    let e = exe.trim().to_ascii_lowercase();
    let e = e.strip_suffix(".exe").unwrap_or(&e);
    COMMUNICATION_APPS.contains(&e)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn display_name_for(exe: &str) -> String {
    match exe.to_ascii_lowercase().as_str() {
        "chrome" => "Google Chrome".into(),
        "msedge" => "Microsoft Edge".into(),
        "firefox" => "Firefox".into(),
        "opera" | "opera_gx" => "Opera".into(),
        "brave" => "Brave".into(),
        "vlc" => "VLC".into(),
        "mpc-hc64" | "mpc-hc" => "MPC-HC".into(),
        "mpc-be64" | "mpc-be" => "MPC-BE".into(),
        "mpv" => "mpv".into(),
        "potplayermini64" | "potplayermini" => "PotPlayer".into(),
        "spotify" => "Spotify".into(),
        "steam" => "Steam".into(),
        _ => {
            let mut c = exe.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    }
}

#[derive(Debug, Clone)]
pub struct AudioCaptureConfig {
    pub excluded_apps: Vec<String>,
    pub app_gains: std::collections::BTreeMap<String, u8>,
    /// Discover eligible audio sessions automatically.
    pub automatic_apps: bool,
    /// Executable stems chosen by the host (communication apps are filtered out).
    pub apps: Vec<String>,
    /// Windows 10 without per-app capture: everything one output device
    /// plays, held back whenever a communication app plays there.
    pub system: bool,
    /// That device's endpoint id; `None` follows Windows' default.
    pub device: Option<String>,
    pub bitrate_kbps: u32,
    pub epoch: u32,
    pub clock_base_100ns: i64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AudioStats {
    /// Sources currently delivering samples.
    pub active_sources: u32,
    pub bitrate_kbps: u32,
    /// Peak level of the last second, 0..1 (drives the activity meter).
    pub peak: f32,
    /// System audio is held back: a communication app plays on that device.
    pub blocked: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PlaybackAudioStats {
    pub buffered_ms: u32,
    pub underruns: u32,
    pub concealed_packets: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("application audio capture requires Windows 11 or Windows 10 build 20348+")]
    Unsupported,
    #[error("none of the selected applications is running")]
    NoSources,
    #[error("audio device unavailable")]
    Device,
    #[error("audio error: {0}")]
    Api(String),
    #[error("Opus error: {0}")]
    Opus(String),
}

#[cfg(windows)]
impl From<windows::core::Error> for AudioError {
    fn from(e: windows::core::Error) -> Self {
        AudioError::Api(format!("{:#010x} {}", e.code().0, e.message()))
    }
}

impl From<opus::Error> for AudioError {
    fn from(e: opus::Error) -> Self {
        AudioError::Opus(e.to_string())
    }
}
