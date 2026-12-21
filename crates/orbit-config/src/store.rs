use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::model::{AppConfig, ValidationError};

const FILE_NAME: &str = "config.toml";
const APP_DIR: &str = "Orbit";
/// Folder used before the rename to "Orbit"; migrated when possible.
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
                tracing::warn!("configuration unusable, defaults applied");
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
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(ConfigError::TooLarge);
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| ConfigError::Parse("invalid UTF-8".into()))?;
        let mut config: AppConfig = toml::from_str(text).map_err(|e| ConfigError::Parse(e.message().to_owned()))?;
        config.validate()?;
        config.normalize_preferences();
        Ok(Some(config))
    }

    /// Validates, then writes atomically (temp file + rename).
    pub fn save(&self, config: &AppConfig) -> Result<(), ConfigError> {
        config.validate()?;
        let text = toml::to_string_pretty(config).map_err(|e| ConfigError::Serialize(e.to_string()))?;
        // Never write a file that the next start would reject for its size.
        if text.len() as u64 > MAX_FILE_BYTES {
            return Err(ConfigError::TooLarge);
        }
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

/// Moves the pre-rename folder to the new name, preserving settings and
/// logs. Leave it alone if the new folder already exists or the move fails:
/// deleting it in either case could destroy the only copy of older settings.
fn migrate_legacy(base: &Path) {
    let old = base.join(LEGACY_DIR);
    if !old.is_dir() {
        return;
    }
    let new = base.join(APP_DIR);
    if !new.exists()
        && let Err(e) = fs::rename(&old, &new)
    {
        tracing::warn!(error = %e, "could not migrate legacy configuration directory");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "orbit-config-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn missing_file_uses_defaults_and_round_trips() {
        let dir = TestDir::new();
        let store = ConfigStore::at(dir.0.join(FILE_NAME));
        assert_eq!(store.load().config, AppConfig::default());
        let mut config = AppConfig::default();
        config.playback.volume = 0.25;
        store.save(&config).unwrap();
        assert_eq!(store.load().config, config);
        assert!(!store.path().with_extension("toml.tmp").exists());
    }

    #[test]
    fn failed_save_does_not_replace_existing_file() {
        let dir = TestDir::new();
        let store = ConfigStore::at(dir.0.join(FILE_NAME));
        let mut config = AppConfig::default();
        store.save(&config).unwrap();
        let before = fs::read(store.path()).unwrap();
        config.startup.last_version = "x".repeat(MAX_FILE_BYTES as usize);
        assert!(matches!(store.save(&config), Err(ConfigError::TooLarge)));
        assert_eq!(fs::read(store.path()).unwrap(), before);
    }

    #[test]
    fn malformed_file_is_preserved() {
        let dir = TestDir::new();
        let store = ConfigStore::at(dir.0.join(FILE_NAME));
        fs::write(store.path(), b"not valid TOML!").unwrap();
        assert!(store.load().recovered_from.is_some());
        assert_eq!(fs::read(store.path().with_extension("toml.invalid")).unwrap().as_slice(), b"not valid TOML!");
    }

    #[test]
    fn legacy_config_is_not_deleted_if_new_folder_exists() {
        let dir = TestDir::new();
        let old = dir.0.join(LEGACY_DIR);
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join(FILE_NAME), b"old settings").unwrap();
        fs::create_dir_all(dir.0.join(APP_DIR)).unwrap();
        migrate_legacy(&dir.0);
        assert_eq!(fs::read(old.join(FILE_NAME)).unwrap().as_slice(), b"old settings");
    }
}
