use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::model::{AppConfig, ValidationError};

const FILE_NAME: &str = "config.toml";
const APP_DIR: &str = "Orbit";
/// Folder used before the rename to "Orbit"; migrated once, then removed.
const LEGACY_DIR: &str = "ProjectOrbit";
/// Upper bound on the config file size; anything larger is rejected unread.
const MAX_FILE_BYTES: u64 = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("could not determine the configuration directory")]
    NoConfigDir,
    #[error("configuration I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("configuration file is larger than {MAX_FILE_BYTES} bytes")]
    TooLarge,
    #[error("configuration file is malformed: {0}")]
    Parse(String),
    #[error("configuration is invalid: {0}")]
    Invalid(#[from] ValidationError),
    #[error("configuration could not be serialized: {0}")]
    Serialize(String),
}

/// Result of loading: the config in effect plus an optional recoverable problem.
#[derive(Debug)]
pub struct LoadOutcome {
    pub config: AppConfig,
    /// Set when an existing file was unusable and defaults were applied.
    /// The unusable file is preserved next to the original with `.invalid`.
    pub recovered_from: Option<ConfigError>,
}

#[derive(Debug, Clone)]
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    /// Store at the platform default location
    /// (`%APPDATA%\Orbit\config.toml` on Windows).
    pub fn default_location() -> Result<Self, ConfigError> {
        Ok(Self { path: default_dir()?.join(FILE_NAME) })
    }

    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> LoadOutcome {
        match self.try_load() {
            Ok(Some(config)) => LoadOutcome { config, recovered_from: None },
            Ok(None) => LoadOutcome { config: AppConfig::default(), recovered_from: None },
            Err(err) => {
                // Contents are never logged: the file is user-editable and may
                // contain addresses the user considers private.
                tracing::warn!(error = %err, "configuration unusable, defaults applied");
                let backup = self.path.with_extension("toml.invalid");
                if let Err(e) = fs::rename(&self.path, &backup) {
                    tracing::warn!(error = %e, "could not preserve invalid configuration file");
                }
                LoadOutcome { config: AppConfig::default(), recovered_from: Some(err) }
            }
        }
    }

    fn try_load(&self) -> Result<Option<AppConfig>, ConfigError> {
        let file = match fs::File::open(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if file.metadata()?.len() > MAX_FILE_BYTES {
            return Err(ConfigError::TooLarge);
        }
        let mut text = String::new();
        file.take(MAX_FILE_BYTES + 1).read_to_string(&mut text)?;
        let config: AppConfig = toml::from_str(&text).map_err(|e| ConfigError::Parse(e.message().to_owned()))?;
        config.validate()?;
        Ok(Some(config))
    }

    /// Validates, then writes atomically (temp file + rename).
    pub fn save(&self, config: &AppConfig) -> Result<(), ConfigError> {
        config.validate()?;
        let text = toml::to_string_pretty(config).map_err(|e| ConfigError::Serialize(e.to_string()))?;
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("toml.tmp");
        {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
        }
        // On Windows std::fs::rename replaces the destination (MOVEFILE_REPLACE_EXISTING).
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// Removes leftovers in the app folder: an interrupted save's temp file
    /// and an old unusable-config backup. Everything Orbit writes lives in
    /// this one folder (config and logs); nothing else is cached.
    pub fn tidy(&self) {
        const KEEP_INVALID: std::time::Duration = std::time::Duration::from_secs(14 * 24 * 3600);
        let _ = fs::remove_file(self.path.with_extension("toml.tmp"));
        let invalid = self.path.with_extension("toml.invalid");
        let old = fs::metadata(&invalid)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > KEEP_INVALID));
        if old {
            let _ = fs::remove_file(invalid);
        }
    }
}

fn default_dir() -> Result<PathBuf, ConfigError> {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);

    // Non-Windows paths exist only for development builds of platform-neutral crates.
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));

    let base = base.filter(|p| p.is_absolute()).ok_or(ConfigError::NoConfigDir)?;
    migrate_legacy(&base);
    Ok(base.join(APP_DIR))
}

/// Moves the pre-rename folder to the new name (keeping the settings), or
/// removes it when the new one already exists. It only ever held Orbit's
/// own config and logs.
fn migrate_legacy(base: &Path) {
    let old = base.join(LEGACY_DIR);
    if !old.is_dir() {
        return;
    }
    let new = base.join(APP_DIR);
    if !new.exists() && fs::rename(&old, &new).is_ok() {
        return;
    }
    let _ = fs::remove_dir_all(old);
}
