//! File-based configuration loading for `MoosicBox`.
//!
//! This module provides functionality for loading configuration from JSON5 files,
//! supporting both global (application-wide) and profile-specific settings.
//!
//! # Where config files live
//!
//! Config files are read from the user's config directory
//! ([`get_config_home_dir_path`]):
//!
//! * `$XDG_CONFIG_HOME/moosicbox` when `XDG_CONFIG_HOME` is set to an absolute path
//! * otherwise `~/.config/moosicbox` on Linux, `~/Library/Application Support/moosicbox` on
//!   macOS and `%APPDATA%\moosicbox` on Windows
//!
//! Each application type has its own directory there:
//!
//! * **Global Config** (`{config home}/{app}/config.json5`) - Application-wide settings
//! * **Profile Config** (`{config home}/{app}/profiles/{name}/config.json5`) - Per-profile settings
//!
//! When the config home has no file, the same layout under the data directory
//! (`~/.local/moosicbox/{app}/...`) is checked, where config files were read from before.
//! `config.json` is read when there is no `config.json5`; both are parsed as JSON5.
//!
//! # Example
//!
//! ```rust,no_run
//! # #[cfg(feature = "file")]
//! # fn example() -> Result<(), Box<dyn std::error::Error>> {
//! use moosicbox_config::{AppType, file::{load_global_config, load_merged_config}};
//!
//! // Load global configuration
//! let global = load_global_config(AppType::Server)?;
//! println!("Default profile: {:?}", global.default_profile);
//!
//! // Load merged configuration (global + profile-specific)
//! let merged = load_merged_config(AppType::Server, "production")?;
//! println!("Library paths: {:?}", merged.profile.library_paths);
//! # Ok(())
//! # }
//! ```

use std::{
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use thiserror::Error;

use crate::AppType;

/// Errors that can occur when loading configuration files.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// Failed to read the configuration file from disk
    #[error("Failed to read config file {}: {source}", path.display())]
    ReadError {
        /// The file that couldn't be read
        path: PathBuf,
        /// Why it couldn't be read
        #[source]
        source: std::io::Error,
    },
    /// Failed to parse the configuration file as valid JSON5
    #[error("Failed to parse config file {}: {source}", path.display())]
    ParseError {
        /// The file that couldn't be parsed
        path: PathBuf,
        /// Why it couldn't be parsed
        #[source]
        source: json5::Error,
    },
}

/// Global configuration that applies to all profiles
#[skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GlobalConfig {
    /// Server settings (host, port, etc.)
    pub server: Option<ServerConfig>,

    /// Backup configuration
    pub backup: Option<BackupConfig>,

    /// Logging configuration
    pub logging: Option<LoggingConfig>,

    /// Feature flags
    pub features: Option<FeatureFlags>,

    /// Default profile selection
    pub default_profile: Option<String>,
}

/// Profile-specific configuration
#[skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProfileConfig {
    /// Music library paths
    pub library_paths: Option<Vec<String>>,

    /// Streaming service credentials
    pub services: Option<ServiceCredentials>,

    /// Playback preferences
    pub playback: Option<PlaybackConfig>,

    /// Audio quality settings
    pub audio_quality: Option<AudioQualityConfig>,

    /// Player-specific settings
    pub player: Option<PlayerConfig>,
}

impl ProfileConfig {
    /// The profile's `services.youtube` settings, if its config file has any.
    #[cfg(feature = "youtube")]
    #[must_use]
    pub fn youtube(&self) -> Option<&moosicbox_youtube_models::config::YoutubeConfigLayer> {
        self.services.as_ref()?.youtube.as_ref()
    }
}

/// Server network configuration.
#[skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ServerConfig {
    /// Server host address
    pub host: Option<String>,
    /// Server port number
    pub port: Option<u16>,
}

/// Backup and data retention configuration.
#[skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupConfig {
    /// Whether backups are enabled
    pub enabled: Option<bool>,
    /// Cron-style schedule string for automated backups
    pub schedule: Option<String>,
    /// Number of days to retain backup data
    pub retention_days: Option<u32>,
}

/// Logging configuration.
#[skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoggingConfig {
    /// Log level (e.g., "debug", "info", "warn", "error")
    pub level: Option<String>,
    /// Path to log file
    pub file: Option<String>,
}

/// Feature flag configuration for enabling or disabling functionality.
#[skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FeatureFlags {
    /// Enable experimental features (unstable or in-development functionality)
    pub experimental: Option<bool>,
}

/// Credentials and settings for external streaming services.
#[skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceCredentials {
    /// Tidal service credentials
    pub tidal: Option<TidalCredentials>,
    /// Qobuz service credentials
    pub qobuz: Option<QobuzCredentials>,
    /// `YouTube` settings and credentials (auth mode, a cookie file or
    /// pasted cookies, PO token, yt-dlp provisioning, ...), the lowest of
    /// the provider's settings layers: the environment and the profile's
    /// stored settings win over it, field by field
    #[cfg(feature = "youtube")]
    pub youtube: Option<moosicbox_youtube_models::config::YoutubeConfigLayer>,
}

/// Authentication credentials for Tidal streaming service.
#[skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TidalCredentials {
    /// OAuth access token for API authentication
    pub access_token: String,
    /// OAuth refresh token for renewing access tokens
    pub refresh_token: Option<String>,
}

/// Authentication credentials for Qobuz streaming service.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QobuzCredentials {
    /// Qobuz application ID
    pub app_id: String,
    /// User authentication token
    pub user_auth_token: String,
}

/// Audio playback behavior configuration.
#[skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackConfig {
    /// Enable gapless playback (seamless transitions between tracks)
    pub gapless: Option<bool>,
    /// Duration of crossfade between tracks in seconds
    pub crossfade_duration: Option<f32>,
}

/// The longest crossfade: the overlap is held in memory.
const MAX_CROSSFADE: Duration = Duration::from_secs(30);

impl PlaybackConfig {
    /// How long consecutive tracks overlap, if [`Self::crossfade_duration`] is set (zero
    /// plays them gaplessly). A duration that isn't from 0 to 30 seconds is ignored.
    #[must_use]
    pub fn crossfade(&self) -> Option<Duration> {
        let seconds = self.crossfade_duration?;
        let duration = Duration::try_from_secs_f32(seconds)
            .ok()
            .filter(|duration| *duration <= MAX_CROSSFADE);
        if duration.is_none() {
            log::warn!("Ignoring crossfadeDuration {seconds}: it isn't from 0 to 30 seconds");
        }
        duration
    }
}

/// Audio quality and format preferences.
#[skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioQualityConfig {
    /// Preferred audio format (e.g., "FLAC", "MP3", "AAC")
    pub preferred_format: Option<String>,
    /// Bit depth in bits (e.g., 16, 24)
    pub bit_depth: Option<u8>,
    /// Sample rate in Hz (e.g., 44100, 48000, 96000)
    pub sample_rate: Option<u32>,
}

/// Audio player configuration.
#[skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerConfig {
    /// Default volume level (0.0 to 1.0)
    pub volume: Option<f32>,
    /// Audio buffer size in bytes
    pub buffer_size: Option<u32>,
}

impl LoggingConfig {
    /// The log filter directives this config asks for, if any.
    ///
    /// A bare level such as `"debug"` applies to `MoosicBox`'s own logs
    /// (`moosicbox=debug`), the same scope as the built-in default. Anything with
    /// a `=` or `,` in it is taken as full filter directives, as `RUST_LOG` would be.
    /// A blank level gives `None`.
    #[must_use]
    pub fn filter_directives(&self) -> Option<String> {
        let level = self.level.as_deref()?.trim();

        if level.is_empty() {
            None
        } else if level.contains(['=', ',']) {
            Some(level.to_string())
        } else {
            Some(format!("moosicbox={level}"))
        }
    }
}

static CONFIG_HOME_DIR: LazyLock<Mutex<Option<PathBuf>>> = LazyLock::new(|| Mutex::new(None));

/// Sets the directory config files are read from, in place of the one
/// [`get_config_home_dir_path`] would resolve.
///
/// The directory is the `moosicbox` one itself, holding an `{app_type}` directory per
/// application type.
///
/// # Panics
///
/// * If the `CONFIG_HOME_DIR` mutex is poisoned (which can only occur if another thread panicked while holding the lock)
pub fn set_config_home_dir(path: PathBuf) {
    *CONFIG_HOME_DIR.lock().unwrap() = Some(path);
}

/// Returns the `moosicbox` directory under the user's config directory.
///
/// That is `$XDG_CONFIG_HOME/moosicbox` when `XDG_CONFIG_HOME` is set to an absolute
/// path, on any platform. Otherwise it is the platform's config directory:
///
/// * Linux and other Unix systems: `~/.config/moosicbox`
/// * macOS: `~/Library/Application Support/moosicbox`
/// * Windows: `%APPDATA%\moosicbox`
///
/// [`set_config_home_dir`] overrides all of this.
///
/// # Panics
///
/// * If the `CONFIG_HOME_DIR` mutex is poisoned (which can only occur if another thread panicked while holding the lock)
#[must_use]
pub fn get_config_home_dir_path() -> Option<PathBuf> {
    let overridden = CONFIG_HOME_DIR.lock().unwrap().clone();
    if overridden.is_some() {
        return overridden;
    }

    resolve_config_home(
        switchy_env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        home::home_dir(),
        switchy_env::var_os("APPDATA").map(PathBuf::from),
    )
    .map(|dir| dir.join("moosicbox"))
}

/// Resolves the user's config directory from the environment it is given.
///
/// `XDG_CONFIG_HOME` counts only when it is absolute, as the XDG Base Directory
/// specification says; a relative or empty one is ignored.
fn resolve_config_home(
    xdg_config_home: Option<PathBuf>,
    home: Option<PathBuf>,
    app_data: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(dir) = xdg_config_home.filter(|dir| dir.is_absolute()) {
        return Some(dir);
    }

    if cfg!(target_os = "windows") {
        app_data
            .filter(|dir| dir.is_absolute())
            .or_else(|| home.map(|home| home.join("AppData").join("Roaming")))
    } else if cfg!(target_os = "macos") {
        home.map(|home| home.join("Library").join("Application Support"))
    } else {
        home.map(|home| home.join(".config"))
    }
}

/// The directories a config for `app_type` is looked for in, most preferred first.
///
/// `subdir` is relative to the application's directory, e.g. `profiles/{name}` for a
/// profile's config, or empty for the global one.
///
/// The config home ([`get_config_home_dir_path`]) comes first. The data directory
/// ([`crate::get_app_config_dir_path`]) comes after it, since config files were read from
/// there before they had their own place.
fn config_dirs(app_type: AppType, subdir: &Path) -> Vec<PathBuf> {
    [
        get_config_home_dir_path().map(|dir| dir.join(app_type.to_string())),
        crate::get_app_config_dir_path(app_type),
    ]
    .into_iter()
    .flatten()
    .map(|dir| dir.join(subdir))
    .collect()
}

/// Get the path to a config file, preferring `.json5` but also checking `.json`.
///
/// This function checks for a config file with the given filename in the provided directory,
/// preferring `.json5` format over `.json` format if both exist.
///
/// Returns `None` if neither file exists.
#[must_use]
fn get_config_file_path(dir: &Path, filename: &str) -> Option<PathBuf> {
    let json5_path = dir.join(format!("{filename}.json5"));
    if switchy_fs::exists(&json5_path) {
        return Some(json5_path);
    }

    let json_path = dir.join(format!("{filename}.json"));
    if switchy_fs::exists(&json_path) {
        return Some(json_path);
    }

    None
}

/// The first config file found in `dirs`, checked in order.
fn find_config_file(dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .find_map(|dir| get_config_file_path(dir, "config"))
}

/// Returns the global config file that [`load_global_config`] reads for `app_type`, if
/// there is one.
///
/// `config.json5` is preferred over `config.json`, and the config home over the data
/// directory, so `$XDG_CONFIG_HOME/moosicbox/server/config.json5` wins over
/// `~/.local/moosicbox/server/config.json5`.
#[must_use]
pub fn find_global_config_file(app_type: AppType) -> Option<PathBuf> {
    find_config_file(&config_dirs(app_type, Path::new("")))
}

/// Returns the config file that [`load_profile_config`] reads for `profile`, if there is
/// one.
///
/// Looked for under `profiles/{profile}` in the same places as
/// [`find_global_config_file`].
#[must_use]
pub fn find_profile_config_file(app_type: AppType, profile: &str) -> Option<PathBuf> {
    find_config_file(&config_dirs(app_type, &Path::new("profiles").join(profile)))
}

/// Load a config file from disk, parsing it with `json5`.
///
/// This function reads the file at the given path and parses it as JSON5 format,
/// deserializing it into the specified type.
///
/// # Errors
///
/// * If the file cannot be read
/// * If the file content is not valid JSON5
/// * If the JSON5 content cannot be deserialized into type `T`
fn load_config_file<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, ConfigError> {
    let content =
        switchy_fs::sync::read_to_string(path).map_err(|source| ConfigError::ReadError {
            path: path.to_path_buf(),
            source,
        })?;
    let config = json5::from_str(&content).map_err(|source| ConfigError::ParseError {
        path: path.to_path_buf(),
        source,
    })?;
    log::debug!("Loaded config from {}", path.display());
    Ok(config)
}

/// Load global configuration for `app_type`
///
/// Reads the file [`find_global_config_file`] finds, or gives the default (empty) config
/// when there is none.
///
/// # Errors
///
/// * If the config file cannot be read
/// * If the config file is malformed
///
/// # Examples
///
/// ```rust,no_run
/// # #[cfg(feature = "file")]
/// # fn example() -> Result<(), moosicbox_config::file::ConfigError> {
/// use moosicbox_config::{AppType, file::load_global_config};
///
/// let config = load_global_config(AppType::Server)?;
/// if let Some(default_profile) = config.default_profile {
///     println!("Default profile: {default_profile}");
/// }
/// # Ok(())
/// # }
/// ```
pub fn load_global_config(app_type: AppType) -> Result<GlobalConfig, ConfigError> {
    find_global_config_file(app_type).map_or_else(
        || Ok(GlobalConfig::default()),
        |path| load_config_file(&path),
    )
}

/// Load profile-specific configuration
///
/// Reads the file [`find_profile_config_file`] finds, or gives the default (empty) config
/// when there is none.
///
/// # Errors
///
/// * If the config file cannot be read
/// * If the config file is malformed
///
/// # Examples
///
/// ```rust,no_run
/// # #[cfg(feature = "file")]
/// # fn example() -> Result<(), moosicbox_config::file::ConfigError> {
/// use moosicbox_config::{AppType, file::load_profile_config};
///
/// let profile = load_profile_config(AppType::Server, "production")?;
/// println!("Library paths: {:?}", profile.library_paths);
/// # Ok(())
/// # }
/// ```
pub fn load_profile_config(app_type: AppType, profile: &str) -> Result<ProfileConfig, ConfigError> {
    find_profile_config_file(app_type, profile).map_or_else(
        || Ok(ProfileConfig::default()),
        |path| load_config_file(&path),
    )
}

/// Merged configuration combining global and profile-specific settings
#[derive(Debug, Clone)]
pub struct MergedConfig {
    /// Global configuration that applies to all profiles
    pub global: GlobalConfig,
    /// Profile-specific configuration settings
    pub profile: ProfileConfig,
}

/// Load merged configuration for a specific profile
///
/// This loads both global and profile-specific configurations.
/// Profile-specific settings take precedence over global settings when merging.
///
/// # Errors
///
/// * If the config directories cannot be found
/// * If the config files cannot be read
/// * If the config files are malformed
///
/// # Examples
///
/// ```rust,no_run
/// # #[cfg(feature = "file")]
/// # fn example() -> Result<(), moosicbox_config::file::ConfigError> {
/// use moosicbox_config::{AppType, file::load_merged_config};
///
/// let merged = load_merged_config(AppType::Server, "production")?;
/// println!("Global default: {:?}", merged.global.default_profile);
/// println!("Profile playback: {:?}", merged.profile.playback);
/// # Ok(())
/// # }
/// ```
pub fn load_merged_config(app_type: AppType, profile: &str) -> Result<MergedConfig, ConfigError> {
    let global = load_global_config(app_type)?;
    let profile = load_profile_config(app_type, profile)?;

    Ok(MergedConfig { global, profile })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "youtube")]
    use moosicbox_youtube_models as yt;
    use serial_test::serial;
    use switchy_fs::sync;

    /// Points the data directory at `root` and the config home at `config_home`, or at
    /// a directory that doesn't exist when `None`, so the user's own files are never read.
    fn use_dirs(root: &Path, config_home: Option<&Path>) {
        crate::set_root_dir(root.to_path_buf());
        set_config_home_dir(
            config_home.map_or_else(|| root.join("missing-config-home"), Path::to_path_buf),
        );
    }

    fn reset_dirs() {
        crate::set_root_dir(home::home_dir().unwrap().join(".local").join("moosicbox"));
        CONFIG_HOME_DIR.lock().unwrap().take();
    }

    #[test_log::test]
    fn test_parse_global_config_json5() {
        let json5_content = r#"{
            // Global server configuration
            server: {
                host: "0.0.0.0",
                port: 8080,
            },
            backup: {
                enabled: true,
                schedule: "0 0 * * *", // Daily at midnight
                retentionDays: 30,
            },
            logging: {
                level: "info",
            },
            features: {
                experimental: false,
            },
            defaultProfile: "default",
        }"#;

        let config: GlobalConfig = json5::from_str(json5_content).unwrap();
        assert_eq!(config.default_profile, Some("default".to_string()));
        assert_eq!(config.server.as_ref().unwrap().port, Some(8080));
        assert_eq!(config.backup.as_ref().unwrap().enabled, Some(true));
    }

    #[test_log::test]
    fn test_parse_profile_config_json5() {
        let json5_content = r#"{
            // Profile-specific configuration
            libraryPaths: [
                "/music/library1",
                "/music/library2",
            ],
            services: {
                tidal: {
                    accessToken: "token123",
                    refreshToken: "refresh456",
                },
            },
            playback: {
                gapless: true,
                crossfadeDuration: 2.5,
            },
            audioQuality: {
                preferredFormat: "FLAC",
                bitDepth: 24,
                sampleRate: 96000,
            },
        }"#;

        let config: ProfileConfig = json5::from_str(json5_content).unwrap();
        assert_eq!(config.library_paths.as_ref().unwrap().len(), 2);
        assert_eq!(config.playback.as_ref().unwrap().gapless, Some(true));
        assert_eq!(config.audio_quality.as_ref().unwrap().bit_depth, Some(24));
    }

    #[test_log::test]
    fn a_crossfade_is_a_duration_from_0_to_30_seconds() {
        let crossfade = |crossfade_duration| {
            PlaybackConfig {
                gapless: None,
                crossfade_duration,
            }
            .crossfade()
        };
        assert_eq!(crossfade(None), None);
        assert_eq!(crossfade(Some(0.0)), Some(Duration::ZERO));
        assert_eq!(crossfade(Some(2.5)), Some(Duration::from_millis(2_500)));
        assert_eq!(crossfade(Some(30.0)), Some(Duration::from_secs(30)));
        for wrong in [-1.0, 30.5, f32::NAN, f32::INFINITY] {
            assert_eq!(crossfade(Some(wrong)), None);
        }
    }

    // Tests for get_config_file_path()
    #[test_log::test]
    fn test_get_config_file_path_prefers_json5() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();

        // Create both .json5 and .json files
        let json5_path = temp_path.join("config.json5");
        let json_path = temp_path.join("config.json");
        sync::write(&json5_path, "{}").unwrap();
        sync::write(&json_path, "{}").unwrap();

        let result = get_config_file_path(temp_path, "config");
        assert_eq!(result, Some(json5_path));
    }

    #[test_log::test]
    fn test_get_config_file_path_falls_back_to_json() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();

        // Create only .json file
        let json_path = temp_path.join("config.json");
        sync::write(&json_path, "{}").unwrap();

        let result = get_config_file_path(temp_path, "config");
        assert_eq!(result, Some(json_path));
    }

    #[test_log::test]
    fn test_get_config_file_path_returns_none_when_missing() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();

        let result = get_config_file_path(temp_path, "config");
        assert_eq!(result, None);
    }

    // Tests for load_config_file()
    #[test_log::test]
    fn test_load_config_file_success() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();

        let config_path = temp_path.join("config.json5");
        sync::write(
            &config_path,
            r#"{
            // Test global config
            defaultProfile: "test",
        }"#,
        )
        .unwrap();

        let result: Result<GlobalConfig, ConfigError> = load_config_file(&config_path);
        assert!(result.is_ok());
        assert_eq!(result.unwrap().default_profile, Some("test".to_string()));
    }

    #[test_log::test]
    fn test_load_config_file_read_error() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();

        let config_path = temp_path.join("nonexistent.json5");

        let result: Result<GlobalConfig, ConfigError> = load_config_file(&config_path);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), ConfigError::ReadError { .. }));
    }

    #[test_log::test]
    fn test_load_config_file_parse_error() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();

        let config_path = temp_path.join("malformed.json5");
        sync::write(&config_path, "{ invalid json5: ").unwrap();

        let result: Result<GlobalConfig, ConfigError> = load_config_file(&config_path);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ConfigError::ParseError { .. }
        ));
    }

    // Tests for load_global_config()
    // Tests that modify ROOT_DIR must run serially to avoid interference
    #[test_log::test]
    #[serial]
    fn test_load_global_config_with_json5_file() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();
        let app_dir = temp_path.join("server");
        sync::create_dir_all(&app_dir).unwrap();

        let config_path = app_dir.join("config.json5");
        sync::write(
            &config_path,
            r#"{
            server: {
                host: "127.0.0.1",
                port: 9090,
            },
            defaultProfile: "production",
        }"#,
        )
        .unwrap();

        use_dirs(temp_path, None);
        let result = load_global_config(AppType::Server);
        reset_dirs();

        assert!(result.is_ok());
        let config = result.unwrap();
        assert_eq!(config.default_profile, Some("production".to_string()));
        assert_eq!(config.server.as_ref().unwrap().port, Some(9090));
    }

    #[test_log::test]
    #[serial]
    fn test_load_global_config_with_json_file() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();
        let app_dir = temp_path.join("server");
        sync::create_dir_all(&app_dir).unwrap();

        let config_path = app_dir.join("config.json");
        sync::write(
            &config_path,
            r#"{
            "defaultProfile": "staging"
        }"#,
        )
        .unwrap();

        use_dirs(temp_path, None);
        let result = load_global_config(AppType::Server);
        reset_dirs();

        assert!(result.is_ok());
        assert_eq!(result.unwrap().default_profile, Some("staging".to_string()));
    }

    #[test_log::test]
    #[serial]
    fn test_load_global_config_returns_default_when_file_missing() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();
        let app_dir = temp_path.join("server");
        sync::create_dir_all(&app_dir).unwrap();

        use_dirs(temp_path, None);
        let result = load_global_config(AppType::Server);
        reset_dirs();

        assert!(result.is_ok());
        let config = result.unwrap();
        assert_eq!(config.default_profile, None);
        assert_eq!(config.server, None);
    }

    #[test_log::test]
    #[serial]
    fn test_load_global_config_parse_error() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();
        let app_dir = temp_path.join("server");
        sync::create_dir_all(&app_dir).unwrap();

        let config_path = app_dir.join("config.json5");
        sync::write(&config_path, "{ malformed: ").unwrap();

        use_dirs(temp_path, None);
        let result = load_global_config(AppType::Server);
        reset_dirs();

        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ConfigError::ParseError { .. }
        ));
    }

    // Tests for load_profile_config()
    #[test_log::test]
    #[serial]
    fn test_load_profile_config_with_json5_file() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();
        let profiles_dir = temp_path
            .join("server")
            .join("profiles")
            .join("test_profile");
        sync::create_dir_all(&profiles_dir).unwrap();

        let config_path = profiles_dir.join("config.json5");
        sync::write(
            &config_path,
            r#"{
            libraryPaths: ["/music"],
            playback: {
                gapless: true,
            },
        }"#,
        )
        .unwrap();

        use_dirs(temp_path, None);
        let result = load_profile_config(AppType::Server, "test_profile");
        reset_dirs();

        assert!(result.is_ok());
        let config = result.unwrap();
        assert_eq!(config.library_paths.as_ref().unwrap().len(), 1);
        assert_eq!(config.playback.as_ref().unwrap().gapless, Some(true));
    }

    #[cfg(feature = "youtube")]
    #[test_log::test]
    #[serial]
    fn test_load_profile_config_with_youtube_settings() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();
        let profiles_dir = temp_path
            .join("server")
            .join("profiles")
            .join("test_profile");
        sync::create_dir_all(&profiles_dir).unwrap();
        sync::write(
            profiles_dir.join("config.json5"),
            r#"{
            services: {
                youtube: {
                    authMode: "COOKIES",
                    cookies: { type: "FILE", path: "/secrets/youtube-cookies.txt" },
                    poToken: "STATIC:token",
                    ytdlp: { type: "MANAGED", channel: "NIGHTLY" },
                    syncIntervalSecs: 3600,
                },
            },
        }"#,
        )
        .unwrap();

        use_dirs(temp_path, None);
        let result = load_profile_config(AppType::Server, "test_profile");
        reset_dirs();

        let config = result.unwrap();
        assert_eq!(
            config.youtube(),
            Some(&yt::config::YoutubeConfigLayer {
                auth_mode: Some(yt::auth::AuthMode::Cookies),
                cookies: Some(yt::auth::CookieSource::File {
                    path: "/secrets/youtube-cookies.txt".into(),
                }),
                po_token: Some(yt::auth::PoTokenConfig::Static("token".into())),
                ytdlp: Some(yt::ytdlp::YtDlpProvisioning::managed(
                    yt::ytdlp::ReleaseChannel::Nightly
                )),
                sync_interval_secs: Some(3600),
                ..yt::config::YoutubeConfigLayer::default()
            })
        );
        assert!(config.services.as_ref().unwrap().tidal.is_none());
    }

    #[cfg(feature = "youtube")]
    #[test_log::test]
    fn test_profile_config_youtube_settings_are_optional() {
        let config: ProfileConfig = json5::from_str("{}").unwrap();
        assert_eq!(config.youtube(), None);

        let config: ProfileConfig =
            json5::from_str("{ services: { tidal: { accessToken: \"a\" } } }").unwrap();
        assert_eq!(config.youtube(), None);
    }

    #[cfg(feature = "youtube")]
    #[test_log::test]
    fn test_profile_config_invalid_youtube_settings_are_an_error() {
        let error = json5::from_str::<ProfileConfig>(
            "{ services: { youtube: { cookies: { type: \"NOPE\" } } } }",
        )
        .unwrap_err();
        assert!(error.to_string().contains("NOPE"), "{error}");
    }

    #[test_log::test]
    #[serial]
    fn test_load_profile_config_returns_default_when_file_missing() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();
        let profiles_dir = temp_path
            .join("server")
            .join("profiles")
            .join("empty_profile");
        sync::create_dir_all(&profiles_dir).unwrap();

        use_dirs(temp_path, None);
        let result = load_profile_config(AppType::Server, "empty_profile");
        reset_dirs();

        assert!(result.is_ok());
        let config = result.unwrap();
        assert_eq!(config.library_paths, None);
        assert_eq!(config.playback, None);
    }

    #[test_log::test]
    #[serial]
    fn test_load_profile_config_parse_error() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();
        let profiles_dir = temp_path
            .join("server")
            .join("profiles")
            .join("bad_profile");
        sync::create_dir_all(&profiles_dir).unwrap();

        let config_path = profiles_dir.join("config.json5");
        sync::write(&config_path, "{ invalid: ").unwrap();

        use_dirs(temp_path, None);
        let result = load_profile_config(AppType::Server, "bad_profile");
        reset_dirs();

        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ConfigError::ParseError { .. }
        ));
    }

    // Tests for load_merged_config()
    #[test_log::test]
    #[serial]
    fn test_load_merged_config_combines_global_and_profile() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();
        let app_dir = temp_path.join("server");
        let profiles_dir = app_dir.join("profiles").join("merged_profile");
        sync::create_dir_all(&profiles_dir).unwrap();

        // Write global config
        let global_config_path = app_dir.join("config.json5");
        sync::write(
            &global_config_path,
            r#"{
            server: {
                host: "0.0.0.0",
                port: 8080,
            },
            defaultProfile: "merged_profile",
        }"#,
        )
        .unwrap();

        // Write profile config
        let profile_config_path = profiles_dir.join("config.json5");
        sync::write(
            &profile_config_path,
            r#"{
            libraryPaths: ["/music/flac", "/music/mp3"],
            playback: {
                gapless: true,
                crossfadeDuration: 3.0,
            },
        }"#,
        )
        .unwrap();

        use_dirs(temp_path, None);
        let result = load_merged_config(AppType::Server, "merged_profile");
        reset_dirs();

        assert!(result.is_ok());
        let merged = result.unwrap();

        // Verify global config
        assert_eq!(
            merged.global.default_profile,
            Some("merged_profile".to_string())
        );
        assert_eq!(merged.global.server.as_ref().unwrap().port, Some(8080));

        // Verify profile config
        assert_eq!(merged.profile.library_paths.as_ref().unwrap().len(), 2);
        assert_eq!(
            merged.profile.playback.as_ref().unwrap().gapless,
            Some(true)
        );
        assert_eq!(
            merged.profile.playback.as_ref().unwrap().crossfade_duration,
            Some(3.0)
        );
    }

    #[test_log::test]
    #[serial]
    fn test_load_merged_config_with_missing_files() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();
        let app_dir = temp_path.join("server");
        let profiles_dir = app_dir.join("profiles").join("sparse_profile");
        sync::create_dir_all(&profiles_dir).unwrap();

        use_dirs(temp_path, None);
        let result = load_merged_config(AppType::Server, "sparse_profile");
        reset_dirs();

        assert!(result.is_ok());
        let merged = result.unwrap();

        // Both should be defaults
        assert_eq!(merged.global.default_profile, None);
        assert_eq!(merged.profile.library_paths, None);
    }

    #[test_log::test]
    #[serial]
    fn test_load_merged_config_global_parse_error_propagates() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();
        let app_dir = temp_path.join("server");
        let profiles_dir = app_dir.join("profiles").join("test_profile");
        sync::create_dir_all(&profiles_dir).unwrap();

        // Write malformed global config
        let global_config_path = app_dir.join("config.json5");
        sync::write(&global_config_path, "{ bad: ").unwrap();

        use_dirs(temp_path, None);
        let result = load_merged_config(AppType::Server, "test_profile");
        reset_dirs();

        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ConfigError::ParseError { .. }
        ));
    }

    #[test_log::test]
    #[serial]
    fn test_load_merged_config_profile_parse_error_propagates() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let temp_path = temp_dir.path();
        let app_dir = temp_path.join("server");
        let profiles_dir = app_dir.join("profiles").join("test_profile");
        sync::create_dir_all(&profiles_dir).unwrap();

        // Write valid global config
        let global_config_path = app_dir.join("config.json5");
        sync::write(&global_config_path, "{ defaultProfile: \"test\" }").unwrap();

        // Write malformed profile config
        let profile_config_path = profiles_dir.join("config.json5");
        sync::write(&profile_config_path, "{ bad: ").unwrap();

        use_dirs(temp_path, None);
        let result = load_merged_config(AppType::Server, "test_profile");
        reset_dirs();

        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ConfigError::ParseError { .. }
        ));
    }

    // Tests for config home resolution
    #[test_log::test]
    fn test_resolve_config_home_prefers_absolute_xdg_config_home() {
        let xdg = std::env::temp_dir().join("xdg-config");
        let resolved = resolve_config_home(
            Some(xdg.clone()),
            Some(PathBuf::from("/home/user")),
            Some(PathBuf::from("/appdata")),
        );
        assert_eq!(resolved, Some(xdg));
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    #[test_log::test]
    fn test_resolve_config_home_ignores_relative_xdg_config_home() {
        let resolved = resolve_config_home(
            Some(PathBuf::from("relative/config")),
            Some(PathBuf::from("/home/user")),
            None,
        );
        assert_eq!(resolved, Some(PathBuf::from("/home/user/.config")));
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    #[test_log::test]
    fn test_resolve_config_home_ignores_empty_xdg_config_home() {
        let resolved = resolve_config_home(
            Some(PathBuf::new()),
            Some(PathBuf::from("/home/user")),
            None,
        );
        assert_eq!(resolved, Some(PathBuf::from("/home/user/.config")));
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    #[test_log::test]
    fn test_resolve_config_home_falls_back_to_dot_config() {
        let resolved = resolve_config_home(None, Some(PathBuf::from("/home/user")), None);
        assert_eq!(resolved, Some(PathBuf::from("/home/user/.config")));
    }

    #[cfg(target_os = "macos")]
    #[test_log::test]
    fn test_resolve_config_home_falls_back_to_application_support() {
        let resolved = resolve_config_home(None, Some(PathBuf::from("/Users/user")), None);
        assert_eq!(
            resolved,
            Some(PathBuf::from("/Users/user/Library/Application Support"))
        );
    }

    #[cfg(target_os = "windows")]
    #[test_log::test]
    fn test_resolve_config_home_falls_back_to_appdata() {
        let resolved = resolve_config_home(
            None,
            Some(PathBuf::from(r"C:\Users\user")),
            Some(PathBuf::from(r"C:\Users\user\AppData\Roaming")),
        );
        assert_eq!(
            resolved,
            Some(PathBuf::from(r"C:\Users\user\AppData\Roaming"))
        );
    }

    #[test_log::test]
    fn test_resolve_config_home_without_home_or_xdg_is_none() {
        assert_eq!(resolve_config_home(None, None, None), None);
    }

    #[test_log::test]
    #[serial]
    fn test_get_config_home_dir_path_uses_override() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let config_home = temp_dir.path().join("moosicbox");

        use_dirs(temp_dir.path(), Some(&config_home));
        let result = get_config_home_dir_path();
        reset_dirs();

        assert_eq!(result, Some(config_home));
    }

    // Tests for where config files are found
    #[test_log::test]
    #[serial]
    fn test_global_config_in_config_home_wins_over_data_dir() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let root = temp_dir.path().join("data");
        let config_home = temp_dir.path().join("config");
        sync::create_dir_all(root.join("server")).unwrap();
        sync::create_dir_all(config_home.join("server")).unwrap();

        // A .json in the config home still wins over a .json5 in the data directory
        let config_home_file = config_home.join("server").join("config.json");
        sync::write(
            &config_home_file,
            r#"{ "defaultProfile": "from-config-home" }"#,
        )
        .unwrap();
        sync::write(
            root.join("server").join("config.json5"),
            r#"{ defaultProfile: "from-data-dir" }"#,
        )
        .unwrap();

        use_dirs(&root, Some(&config_home));
        let found = find_global_config_file(AppType::Server);
        let result = load_global_config(AppType::Server);
        reset_dirs();

        assert_eq!(found, Some(config_home_file));
        assert_eq!(
            result.unwrap().default_profile,
            Some("from-config-home".to_string())
        );
    }

    #[test_log::test]
    #[serial]
    fn test_global_config_falls_back_to_data_dir() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let root = temp_dir.path().join("data");
        let config_home = temp_dir.path().join("config");
        sync::create_dir_all(root.join("server")).unwrap();
        sync::create_dir_all(config_home.join("server")).unwrap();
        sync::write(
            root.join("server").join("config.json5"),
            r#"{ defaultProfile: "from-data-dir" }"#,
        )
        .unwrap();

        use_dirs(&root, Some(&config_home));
        let result = load_global_config(AppType::Server);
        reset_dirs();

        assert_eq!(
            result.unwrap().default_profile,
            Some("from-data-dir".to_string())
        );
    }

    #[test_log::test]
    #[serial]
    fn test_global_config_is_per_app_type() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let config_home = temp_dir.path().join("config");
        sync::create_dir_all(config_home.join("server")).unwrap();
        sync::write(
            config_home.join("server").join("config.json5"),
            r#"{ defaultProfile: "server" }"#,
        )
        .unwrap();

        use_dirs(temp_dir.path(), Some(&config_home));
        let server = find_global_config_file(AppType::Server);
        let app = find_global_config_file(AppType::App);
        reset_dirs();

        assert!(server.is_some());
        assert_eq!(app, None);
    }

    #[test_log::test]
    #[serial]
    fn test_malformed_config_home_file_is_an_error_not_skipped() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let root = temp_dir.path().join("data");
        let config_home = temp_dir.path().join("config");
        sync::create_dir_all(root.join("server")).unwrap();
        sync::create_dir_all(config_home.join("server")).unwrap();
        let bad_file = config_home.join("server").join("config.json5");
        sync::write(&bad_file, "{ broken: ").unwrap();
        sync::write(root.join("server").join("config.json5"), "{}").unwrap();

        use_dirs(&root, Some(&config_home));
        let result = load_global_config(AppType::Server);
        reset_dirs();

        match result {
            Err(ConfigError::ParseError { path, .. }) => assert_eq!(path, bad_file),
            other => panic!("expected a parse error, got {other:?}"),
        }
    }

    #[test_log::test]
    #[serial]
    fn test_profile_config_in_config_home() {
        let temp_dir = switchy_fs::tempdir().unwrap();
        let config_home = temp_dir.path().join("config");
        let profile_dir = config_home.join("server").join("profiles").join("bob");
        sync::create_dir_all(&profile_dir).unwrap();
        sync::write(
            profile_dir.join("config.json5"),
            r#"{ libraryPaths: ["/music/bob"] }"#,
        )
        .unwrap();

        use_dirs(temp_dir.path(), Some(&config_home));
        let result = load_profile_config(AppType::Server, "bob");
        reset_dirs();

        assert_eq!(
            result.unwrap().library_paths,
            Some(vec!["/music/bob".to_string()])
        );
    }

    // Tests for LoggingConfig::filter_directives()
    #[test_log::test]
    fn test_logging_filter_directives() {
        let directives = |level: Option<&str>| {
            LoggingConfig {
                level: level.map(ToString::to_string),
                file: None,
            }
            .filter_directives()
        };

        assert_eq!(directives(None), None);
        assert_eq!(directives(Some("  ")), None);
        assert_eq!(
            directives(Some("debug")),
            Some("moosicbox=debug".to_string())
        );
        assert_eq!(
            directives(Some(" warn ")),
            Some("moosicbox=warn".to_string())
        );
        assert_eq!(
            directives(Some("moosicbox=debug,hyperchad=info")),
            Some("moosicbox=debug,hyperchad=info".to_string())
        );
        assert_eq!(
            directives(Some("moosicbox_scan=trace")),
            Some("moosicbox_scan=trace".to_string())
        );
    }
}
