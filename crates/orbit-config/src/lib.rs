//! Application configuration: typed model, validation, and persistence.

mod model;
mod store;

pub use model::{
    AppConfig, AudioConfig, ConnectConfig, Corners, DiagnosticsConfig, InviteLifetime, LastRoom, LatencyMode,
    NetworkConfig, PlaybackConfig, ProfileConfig, Shortcuts, StartupConfig, ThemeChoice, UiConfig, UiFont,
    ValidationError, VideoConfig, WindowState,
};
pub use store::{ConfigError, ConfigStore, LoadOutcome};
