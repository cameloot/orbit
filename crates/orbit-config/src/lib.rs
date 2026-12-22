//! Application configuration: typed model, validation, and persistence.

mod model;
mod store;

pub use model::{
    AppConfig, AudioConfig, ButtonStyle, ConnectConfig, Corners, DiagnosticsConfig, InviteLifetime, LastRoom,
    LatencyMode, NetworkConfig, PlaybackConfig, ProfileConfig, Shortcuts, StartupConfig, THEME_COLOR_KEYS, ThemeChoice,
    UiConfig, UiFont, ValidationError, VideoConfig, WindowState, parse_theme_hex,
};
pub use store::{ConfigError, ConfigStore, LoadOutcome};
