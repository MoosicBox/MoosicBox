//! `YouTube` provider settings and how they layer.
//!
//! Settings come from up to three places, each a [`YoutubeConfigLayer`] in
//! which every field is optional:
//!
//! 1. the config file (`services.youtube` in a profile's `config.json5`)
//! 2. the environment ([`YoutubeConfigLayer::from_vars`], variables listed in
//!    [`mod@env`])
//! 3. the profile database (`youtube_config`), written by the settings UI
//!
//! Later layers win field by field ([`YoutubeConfigLayer::merge`]), the same
//! order the Tidal provider uses for its playback client: the environment sets
//! a server-wide default and a profile's own setting overrides it. Fields no
//! layer sets take the defaults below. [`YoutubeConfig::from_layers`] merges
//! and validates the result.

use std::{fmt, path::PathBuf, str::FromStr, time::Duration};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    auth::{AuthMode, BrowserCookies, CookieSource, PoTokenConfig},
    ytdlp::{DEFAULT_UPDATE_INTERVAL, YtDlpProvisioning},
};

/// How long a yt-dlp extraction may run unless configured. Phase 0 measured
/// resolves of 2.3-4 s.
pub const DEFAULT_EXTRACT_TIMEOUT: Duration = Duration::from_secs(60);

/// How many yt-dlp extractions may run at once unless configured.
pub const DEFAULT_MAX_CONCURRENT_EXTRACTIONS: u32 = 2;

/// The least time between two `InnerTube` requests unless configured.
pub const DEFAULT_MIN_REQUEST_INTERVAL: Duration = Duration::from_millis(100);

/// How many times a rate-limited (`429`) `InnerTube` request is retried unless
/// configured.
pub const DEFAULT_MAX_RETRIES: u32 = 3;

/// The shortest update interval a managed yt-dlp accepts.
pub const MIN_UPDATE_INTERVAL: Duration = Duration::from_secs(60);

/// The shortest interval between two periodic account syncs: a sync walks
/// every liked video, subscription, and playlist, so syncing more often would
/// only add requests that count against the account.
pub const MIN_SYNC_INTERVAL: Duration = Duration::from_mins(5);

/// Which audio-only format to prefer when a video offers both.
///
/// (De)serializes as `AUTO`, `OPUS`, or `AAC`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum PreferredAudioFormat {
    /// Whichever is better for the requested quality tier
    #[default]
    Auto,
    /// Opus in `WebM` (itag 251 and its lower-bitrate siblings)
    Opus,
    /// AAC in MP4 (itag 140 and its siblings)
    Aac,
}

impl PreferredAudioFormat {
    /// Every format, in the order a settings choice lists them.
    pub const ALL: [Self; 3] = [Self::Auto, Self::Opus, Self::Aac];

    /// The format's string form: `AUTO`, `OPUS`, or `AAC`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "AUTO",
            Self::Opus => "OPUS",
            Self::Aac => "AAC",
        }
    }
}

impl fmt::Display for PreferredAudioFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A string that names no [`PreferredAudioFormat`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("Invalid preferred audio format '{0}': expected AUTO, OPUS, or AAC")]
pub struct ParsePreferredAudioFormatError(pub String);

impl FromStr for PreferredAudioFormat {
    type Err = ParsePreferredAudioFormatError;

    /// Parses `AUTO`, `OPUS`, or `AAC`, ignoring case and surrounding
    /// whitespace.
    ///
    /// # Errors
    ///
    /// * If the string is none of those
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_uppercase().as_str() {
            "AUTO" => Ok(Self::Auto),
            "OPUS" => Ok(Self::Opus),
            "AAC" => Ok(Self::Aac),
            _ => Err(ParsePreferredAudioFormatError(value.to_string())),
        }
    }
}

/// Why a set of settings is invalid.
///
/// Messages name the setting but never repeat a cookie jar or token.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum YoutubeConfigError {
    /// A setting has a value it can't take
    #[error("Invalid {name}: {reason}")]
    InvalidValue {
        /// The setting: an environment variable or a config field
        name: &'static str,
        /// What is wrong with it
        reason: String,
    },
    /// More than one cookie source is set in the same layer
    #[error("Only one cookie source can be set, but {first} and {second} both are")]
    ConflictingCookieSources {
        /// One of the settings
        first: &'static str,
        /// Another
        second: &'static str,
    },
    /// The auth mode reads cookies, but no fitting cookie source is set
    #[error("Auth mode {mode} needs {needs}")]
    MissingCookies {
        /// The auth mode
        mode: AuthMode,
        /// What it needs
        needs: &'static str,
    },
}

impl YoutubeConfigError {
    fn invalid(name: &'static str, reason: impl fmt::Display) -> Self {
        Self::InvalidValue {
            name,
            reason: reason.to_string(),
        }
    }
}

/// The environment variables [`YoutubeConfigLayer::from_vars`] reads. An
/// empty or blank variable counts as unset.
pub mod env {
    /// [`AuthMode`](crate::auth::AuthMode): `ANONYMOUS`, `COOKIES`,
    /// `BROWSER_COOKIES`, or `OAUTH`
    pub const AUTH_MODE: &str = "YOUTUBE_AUTH_MODE";
    /// A Netscape `cookies.txt` jar's contents
    pub const COOKIES: &str = "YOUTUBE_COOKIES";
    /// The path of a Netscape `cookies.txt` file
    pub const COOKIES_FILE: &str = "YOUTUBE_COOKIES_FILE";
    /// yt-dlp's `--cookies-from-browser` value,
    /// `BROWSER[+KEYRING][:PROFILE][::CONTAINER]`
    pub const COOKIES_FROM_BROWSER: &str = "YOUTUBE_COOKIES_FROM_BROWSER";
    /// [`PoTokenConfig`](crate::auth::PoTokenConfig): `NONE`,
    /// `STATIC:<token>`, or `PROVIDER_URL:<url>`
    pub const PO_TOKEN: &str = "YOUTUBE_PO_TOKEN";
    /// [`PreferredAudioFormat`](super::PreferredAudioFormat): `AUTO`, `OPUS`,
    /// or `AAC`
    pub const PREFERRED_AUDIO_FORMAT: &str = "YOUTUBE_PREFERRED_AUDIO_FORMAT";
    /// How yt-dlp is provisioned: `SYSTEM`, `PATH`, or `MANAGED`. Unset with
    /// [`YTDLP_PATH`] set means `PATH`.
    pub const YTDLP: &str = "YOUTUBE_YTDLP";
    /// The yt-dlp binary, for `PATH` provisioning
    pub const YTDLP_PATH: &str = "YOUTUBE_YTDLP_PATH";
    /// The release channel, `STABLE` or `NIGHTLY`, for `MANAGED`
    /// provisioning
    pub const YTDLP_CHANNEL: &str = "YOUTUBE_YTDLP_CHANNEL";
    /// Whether a `MANAGED` yt-dlp auto-updates: `true`/`false`, `1`/`0`, or
    /// `yes`/`no`
    pub const YTDLP_AUTO_UPDATE: &str = "YOUTUBE_YTDLP_AUTO_UPDATE";
    /// Seconds between a `MANAGED` yt-dlp's update checks
    pub const YTDLP_UPDATE_INTERVAL_SECS: &str = "YOUTUBE_YTDLP_UPDATE_INTERVAL_SECS";
    /// Seconds a yt-dlp extraction may run
    pub const EXTRACT_TIMEOUT_SECS: &str = "YOUTUBE_EXTRACT_TIMEOUT_SECS";
    /// How many yt-dlp extractions may run at once
    pub const MAX_CONCURRENT_EXTRACTIONS: &str = "YOUTUBE_MAX_CONCURRENT_EXTRACTIONS";
    /// Comma-separated yt-dlp `player_client`s to try, in order
    pub const PLAYER_CLIENTS: &str = "YOUTUBE_PLAYER_CLIENTS";
    /// Milliseconds between two `InnerTube` requests, at least
    pub const MIN_REQUEST_INTERVAL_MS: &str = "YOUTUBE_MIN_REQUEST_INTERVAL_MS";
    /// How many times a rate-limited `InnerTube` request is retried
    pub const MAX_RETRIES: &str = "YOUTUBE_MAX_RETRIES";
    /// Seconds between two periodic syncs of a signed-in account's library
    /// (unset: no periodic sync)
    pub const SYNC_INTERVAL_SECS: &str = "YOUTUBE_SYNC_INTERVAL_SECS";

    /// Every variable, for listing them in docs and errors.
    pub const ALL: [&str; 17] = [
        AUTH_MODE,
        COOKIES,
        COOKIES_FILE,
        COOKIES_FROM_BROWSER,
        PO_TOKEN,
        PREFERRED_AUDIO_FORMAT,
        YTDLP,
        YTDLP_PATH,
        YTDLP_CHANNEL,
        YTDLP_AUTO_UPDATE,
        YTDLP_UPDATE_INTERVAL_SECS,
        EXTRACT_TIMEOUT_SECS,
        MAX_CONCURRENT_EXTRACTIONS,
        PLAYER_CLIENTS,
        MIN_REQUEST_INTERVAL_MS,
        MAX_RETRIES,
        SYNC_INTERVAL_SECS,
    ];
}

/// One source's `YouTube` settings, every field optional.
///
/// (De)serializes in camelCase with unset fields left out, the form of the
/// config file's `services.youtube` object, e.g.
/// `{"authMode": "COOKIES", "cookies": {"type": "FILE", "path": "..."},
/// "ytdlp": {"type": "MANAGED"}}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct YoutubeConfigLayer {
    /// How requests are authenticated. Unset, it follows the cookie source:
    /// cookies mean [`AuthMode::Cookies`] or [`AuthMode::BrowserCookies`],
    /// none means [`AuthMode::Anonymous`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_mode: Option<AuthMode>,
    /// Where cookies come from
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookies: Option<CookieSource>,
    /// Where yt-dlp gets a PO token from
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub po_token: Option<PoTokenConfig>,
    /// Which audio-only format to prefer
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_audio_format: Option<PreferredAudioFormat>,
    /// Where the yt-dlp binary comes from
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ytdlp: Option<YtDlpProvisioning>,
    /// Seconds a yt-dlp extraction may run
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract_timeout_secs: Option<u64>,
    /// How many yt-dlp extractions may run at once
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_extractions: Option<u32>,
    /// yt-dlp `player_client`s to try, in order (empty: yt-dlp's default)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_clients: Option<Vec<String>>,
    /// Milliseconds between two `InnerTube` requests, at least
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_request_interval_ms: Option<u64>,
    /// How many times a rate-limited `InnerTube` request is retried
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    /// Seconds between two periodic syncs of a signed-in account's liked
    /// videos, subscriptions, and playlists into the library (unset: no
    /// periodic sync)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_interval_secs: Option<u64>,
}

impl YoutubeConfigLayer {
    /// This layer with `over` on top: each field `over` sets replaces this
    /// layer's.
    #[must_use]
    pub fn merge(self, over: Self) -> Self {
        Self {
            auth_mode: over.auth_mode.or(self.auth_mode),
            cookies: over.cookies.or(self.cookies),
            po_token: over.po_token.or(self.po_token),
            preferred_audio_format: over.preferred_audio_format.or(self.preferred_audio_format),
            ytdlp: over.ytdlp.or(self.ytdlp),
            extract_timeout_secs: over.extract_timeout_secs.or(self.extract_timeout_secs),
            max_concurrent_extractions: over
                .max_concurrent_extractions
                .or(self.max_concurrent_extractions),
            player_clients: over.player_clients.or(self.player_clients),
            min_request_interval_ms: over
                .min_request_interval_ms
                .or(self.min_request_interval_ms),
            max_retries: over.max_retries.or(self.max_retries),
            sync_interval_secs: over.sync_interval_secs.or(self.sync_interval_secs),
        }
    }

    /// Whether no field is set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Reads a layer from environment variables (see [`mod@env`]), looking each
    /// one up with `var`. Empty or blank values count as unset.
    ///
    /// # Errors
    ///
    /// * If a variable doesn't parse as its setting
    /// * If more than one of [`env::COOKIES`], [`env::COOKIES_FILE`], and
    ///   [`env::COOKIES_FROM_BROWSER`] is set
    /// * If yt-dlp path, channel, or update variables are set for a
    ///   provisioning kind that doesn't use them, or `PATH` has no path
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, YoutubeConfigError> {
        let get = |name: &'static str| {
            var(name)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .map(|value| (name, value))
        };
        Ok(Self {
            auth_mode: parse_opt(get(env::AUTH_MODE))?,
            cookies: cookies_from_vars(&get)?,
            po_token: parse_opt(get(env::PO_TOKEN))?,
            preferred_audio_format: parse_opt(get(env::PREFERRED_AUDIO_FORMAT))?,
            ytdlp: ytdlp_from_vars(&get)?,
            extract_timeout_secs: parse_opt(get(env::EXTRACT_TIMEOUT_SECS))?,
            max_concurrent_extractions: parse_opt(get(env::MAX_CONCURRENT_EXTRACTIONS))?,
            player_clients: get(env::PLAYER_CLIENTS).map(|(_, value)| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|client| !client.is_empty())
                    .map(str::to_string)
                    .collect()
            }),
            min_request_interval_ms: parse_opt(get(env::MIN_REQUEST_INTERVAL_MS))?,
            max_retries: parse_opt(get(env::MAX_RETRIES))?,
            sync_interval_secs: parse_opt(get(env::SYNC_INTERVAL_SECS))?,
        })
    }
}

fn parse_opt<T: FromStr>(
    var: Option<(&'static str, String)>,
) -> Result<Option<T>, YoutubeConfigError>
where
    T::Err: fmt::Display,
{
    var.map(|(name, value)| parse_var(name, &value)).transpose()
}

fn parse_var<T: FromStr>(name: &'static str, value: &str) -> Result<T, YoutubeConfigError>
where
    T::Err: fmt::Display,
{
    value
        .parse()
        .map_err(|e| YoutubeConfigError::invalid(name, e))
}

fn parse_bool(name: &'static str, value: &str) -> Result<bool, YoutubeConfigError> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(YoutubeConfigError::invalid(
            name,
            format!("'{value}' is not true/false, 1/0, or yes/no"),
        )),
    }
}

fn cookies_from_vars(
    get: &impl Fn(&'static str) -> Option<(&'static str, String)>,
) -> Result<Option<CookieSource>, YoutubeConfigError> {
    let set = [env::COOKIES, env::COOKIES_FILE, env::COOKIES_FROM_BROWSER]
        .into_iter()
        .filter_map(get)
        .collect::<Vec<_>>();

    match set.as_slice() {
        [] => Ok(None),
        [(name, value)] => Ok(Some(match *name {
            env::COOKIES => CookieSource::Netscape {
                contents: value.clone(),
            },
            env::COOKIES_FILE => CookieSource::File {
                path: PathBuf::from(value),
            },
            _ => CookieSource::Browser {
                browser: parse_var::<BrowserCookies>(name, value)?,
            },
        })),
        [(first, _), (second, _), ..] => {
            Err(YoutubeConfigError::ConflictingCookieSources { first, second })
        }
    }
}

fn ytdlp_from_vars(
    get: &impl Fn(&'static str) -> Option<(&'static str, String)>,
) -> Result<Option<YtDlpProvisioning>, YoutubeConfigError> {
    let path = get(env::YTDLP_PATH);
    let channel = get(env::YTDLP_CHANNEL);
    let auto_update = get(env::YTDLP_AUTO_UPDATE);
    let interval = get(env::YTDLP_UPDATE_INTERVAL_SECS);

    let kind = match get(env::YTDLP) {
        Some((_, kind)) => kind.to_ascii_uppercase(),
        None if path.is_some() => "PATH".to_string(),
        None => {
            return match [&channel, &auto_update, &interval]
                .into_iter()
                .flatten()
                .next()
            {
                Some((name, _)) => Err(YoutubeConfigError::invalid(
                    name,
                    format!("is only used with {}=MANAGED", env::YTDLP),
                )),
                None => Ok(None),
            };
        }
    };
    let unused = |kind: &str, vars: &[&Option<(&'static str, String)>]| {
        vars.iter()
            .copied()
            .flatten()
            .next()
            .map_or(Ok(()), |(name, _)| {
                Err(YoutubeConfigError::invalid(
                    name,
                    format!("is not used with {}={kind}", env::YTDLP),
                ))
            })
    };

    match kind.as_str() {
        "SYSTEM" => {
            unused("SYSTEM", &[&path, &channel, &auto_update, &interval])?;
            Ok(Some(YtDlpProvisioning::System))
        }
        "PATH" => {
            unused("PATH", &[&channel, &auto_update, &interval])?;
            let (_, path) = path.ok_or_else(|| {
                YoutubeConfigError::invalid(
                    env::YTDLP_PATH,
                    format!("must be set when {}=PATH", env::YTDLP),
                )
            })?;
            Ok(Some(YtDlpProvisioning::Path {
                path: PathBuf::from(path),
            }))
        }
        "MANAGED" => {
            unused("MANAGED", &[&path])?;
            Ok(Some(YtDlpProvisioning::Managed {
                channel: channel
                    .map(|(name, value)| parse_var(name, &value))
                    .transpose()?
                    .unwrap_or_default(),
                auto_update: auto_update
                    .map(|(name, value)| parse_bool(name, &value))
                    .transpose()?
                    .unwrap_or(true),
                update_interval: interval
                    .map(|(name, value)| parse_var::<u64>(name, &value))
                    .transpose()?
                    .map_or(DEFAULT_UPDATE_INTERVAL, Duration::from_secs),
            }))
        }
        _ => Err(YoutubeConfigError::invalid(
            env::YTDLP,
            format!("'{kind}' is not SYSTEM, PATH, or MANAGED"),
        )),
    }
}

/// The account sync interval `secs` sets, at least [`MIN_SYNC_INTERVAL`].
fn sync_interval(secs: Option<u64>) -> Result<Option<Duration>, YoutubeConfigError> {
    let interval = secs.map(Duration::from_secs);
    if let Some(interval) = interval
        && interval < MIN_SYNC_INTERVAL
    {
        return Err(YoutubeConfigError::invalid(
            "syncIntervalSecs",
            format!(
                "{} s is shorter than the minimum, {} s",
                interval.as_secs(),
                MIN_SYNC_INTERVAL.as_secs()
            ),
        ));
    }
    Ok(interval)
}

/// How yt-dlp extractions run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractionConfig {
    /// How long one extraction may run
    pub timeout: Duration,
    /// How many extractions may run at once
    pub max_concurrent: u32,
    /// yt-dlp `player_client`s to try, in order (empty: yt-dlp's default)
    pub player_clients: Vec<String>,
}

/// How `InnerTube` requests are paced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacingConfig {
    /// The least time between two requests
    pub min_request_interval: Duration,
    /// How many times a rate-limited (`429`) request is retried
    pub max_retries: u32,
}

/// The `YouTube` provider's effective settings: every layer merged, defaults
/// filled in, and validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YoutubeConfig {
    /// How requests are authenticated
    pub auth_mode: AuthMode,
    /// The configured cookie source, kept even while the auth mode doesn't
    /// use it (see [`Self::active_cookies`])
    pub cookies: Option<CookieSource>,
    /// Where yt-dlp gets a PO token from
    pub po_token: PoTokenConfig,
    /// Which audio-only format to prefer
    pub preferred_audio_format: PreferredAudioFormat,
    /// Where the yt-dlp binary comes from
    pub ytdlp: YtDlpProvisioning,
    /// How yt-dlp extractions run
    pub extraction: ExtractionConfig,
    /// How `InnerTube` requests are paced
    pub pacing: PacingConfig,
    /// How often a signed-in account's library is synced in the background
    /// (`None`: only when asked)
    pub sync_interval: Option<Duration>,
}

impl Default for YoutubeConfig {
    /// Anonymous, no PO token, automatic format choice, yt-dlp from the
    /// `PATH`, and the `DEFAULT_*` limits.
    fn default() -> Self {
        Self {
            auth_mode: AuthMode::Anonymous,
            cookies: None,
            po_token: PoTokenConfig::None,
            preferred_audio_format: PreferredAudioFormat::Auto,
            ytdlp: YtDlpProvisioning::System,
            extraction: ExtractionConfig {
                timeout: DEFAULT_EXTRACT_TIMEOUT,
                max_concurrent: DEFAULT_MAX_CONCURRENT_EXTRACTIONS,
                player_clients: vec![],
            },
            pacing: PacingConfig {
                min_request_interval: DEFAULT_MIN_REQUEST_INTERVAL,
                max_retries: DEFAULT_MAX_RETRIES,
            },
            sync_interval: None,
        }
    }
}

impl YoutubeConfig {
    /// Merges `layers` in order (later layers win, see
    /// [`YoutubeConfigLayer::merge`]) and resolves the result with
    /// [`Self::from_layer`].
    ///
    /// # Errors
    ///
    /// * If the merged layer is invalid (see [`Self::from_layer`])
    pub fn from_layers(
        layers: impl IntoIterator<Item = YoutubeConfigLayer>,
    ) -> Result<Self, YoutubeConfigError> {
        Self::from_layer(
            layers
                .into_iter()
                .fold(YoutubeConfigLayer::default(), YoutubeConfigLayer::merge),
        )
    }

    /// Fills in defaults for the fields `layer` leaves unset and validates the
    /// result.
    ///
    /// # Errors
    ///
    /// * If the auth mode is [`AuthMode::Cookies`] without a cookie jar or
    ///   file, or [`AuthMode::BrowserCookies`] without a browser
    /// * If the extraction timeout or concurrency is 0
    /// * If a player client is empty or has characters other than ASCII
    ///   letters, digits, `_`, and `-`
    /// * If the yt-dlp path is empty, or a managed yt-dlp auto-updates more
    ///   often than [`MIN_UPDATE_INTERVAL`]
    /// * If the account syncs more often than [`MIN_SYNC_INTERVAL`]
    pub fn from_layer(layer: YoutubeConfigLayer) -> Result<Self, YoutubeConfigError> {
        let defaults = Self::default();
        let auth_mode = layer.auth_mode.unwrap_or_else(|| {
            layer
                .cookies
                .as_ref()
                .map_or(AuthMode::Anonymous, CookieSource::auth_mode)
        });

        match (auth_mode, &layer.cookies) {
            (AuthMode::Cookies, None | Some(CookieSource::Browser { .. })) => {
                return Err(YoutubeConfigError::MissingCookies {
                    mode: auth_mode,
                    needs: "a cookies.txt jar or file",
                });
            }
            (
                AuthMode::BrowserCookies,
                None | Some(CookieSource::Netscape { .. } | CookieSource::File { .. }),
            ) => {
                return Err(YoutubeConfigError::MissingCookies {
                    mode: auth_mode,
                    needs: "a browser to read cookies from",
                });
            }
            _ => {}
        }

        let ytdlp = layer.ytdlp.unwrap_or(defaults.ytdlp);
        match &ytdlp {
            YtDlpProvisioning::Path { path } if path.as_os_str().is_empty() => {
                return Err(YoutubeConfigError::invalid("ytdlp.path", "is empty"));
            }
            YtDlpProvisioning::Managed {
                auto_update: true,
                update_interval,
                ..
            } if *update_interval < MIN_UPDATE_INTERVAL => {
                return Err(YoutubeConfigError::invalid(
                    "ytdlp.updateIntervalSecs",
                    format!(
                        "{} s is shorter than the minimum, {} s",
                        update_interval.as_secs(),
                        MIN_UPDATE_INTERVAL.as_secs()
                    ),
                ));
            }
            _ => {}
        }

        let timeout = layer
            .extract_timeout_secs
            .map_or(defaults.extraction.timeout, Duration::from_secs);
        if timeout.is_zero() {
            return Err(YoutubeConfigError::invalid(
                "extractTimeoutSecs",
                "must be above 0",
            ));
        }
        let max_concurrent = layer
            .max_concurrent_extractions
            .unwrap_or(defaults.extraction.max_concurrent);
        if max_concurrent == 0 {
            return Err(YoutubeConfigError::invalid(
                "maxConcurrentExtractions",
                "must be above 0",
            ));
        }
        let player_clients = layer.player_clients.unwrap_or_default();
        if let Some(client) = player_clients.iter().find(|client| {
            client.is_empty()
                || !client
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        }) {
            return Err(YoutubeConfigError::invalid(
                "playerClients",
                format!("'{client}' is not a yt-dlp player client name"),
            ));
        }

        let sync_interval = sync_interval(layer.sync_interval_secs)?;

        Ok(Self {
            auth_mode,
            cookies: layer.cookies,
            po_token: layer.po_token.unwrap_or(defaults.po_token),
            preferred_audio_format: layer
                .preferred_audio_format
                .unwrap_or(defaults.preferred_audio_format),
            ytdlp,
            extraction: ExtractionConfig {
                timeout,
                max_concurrent,
                player_clients,
            },
            pacing: PacingConfig {
                min_request_interval: layer
                    .min_request_interval_ms
                    .map_or(defaults.pacing.min_request_interval, Duration::from_millis),
                max_retries: layer.max_retries.unwrap_or(defaults.pacing.max_retries),
            },
            sync_interval,
        })
    }

    /// The cookies requests should carry: the cookie source when the auth
    /// mode reads cookies, else `None`.
    #[must_use]
    pub fn active_cookies(&self) -> Option<&CookieSource> {
        self.cookies
            .as_ref()
            .filter(|_| self.auth_mode.uses_cookies())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::ytdlp::ReleaseChannel;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let vars = pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect::<BTreeMap<_, _>>();
        move |name| vars.get(name).cloned()
    }

    fn file(path: &str) -> CookieSource {
        CookieSource::File {
            path: PathBuf::from(path),
        }
    }

    #[test]
    fn preferred_audio_formats_parse_and_serialize() {
        for format in [
            PreferredAudioFormat::Auto,
            PreferredAudioFormat::Opus,
            PreferredAudioFormat::Aac,
        ] {
            assert_eq!(
                format.as_str().parse::<PreferredAudioFormat>().unwrap(),
                format
            );
            assert_eq!(
                serde_json::to_string(&format).unwrap(),
                format!("\"{format}\"")
            );
        }
        assert_eq!(
            "opus".parse::<PreferredAudioFormat>().unwrap(),
            PreferredAudioFormat::Opus
        );
        assert_eq!(
            "flac".parse::<PreferredAudioFormat>(),
            Err(ParsePreferredAudioFormatError("flac".to_string()))
        );
    }

    #[test]
    fn an_empty_layer_resolves_to_the_defaults() {
        let config = YoutubeConfig::from_layers([]).unwrap();
        assert_eq!(config, YoutubeConfig::default());
        assert_eq!(config.auth_mode, AuthMode::Anonymous);
        assert_eq!(config.ytdlp, YtDlpProvisioning::System);
        assert_eq!(config.extraction.timeout, Duration::from_secs(60));
        assert_eq!(config.extraction.max_concurrent, 2);
        assert_eq!(config.extraction.player_clients, Vec::<String>::new());
        assert_eq!(
            config.pacing,
            PacingConfig {
                min_request_interval: Duration::from_millis(100),
                max_retries: 3,
            }
        );
        assert_eq!(config.active_cookies(), None);
        assert!(YoutubeConfigLayer::default().is_empty());
    }

    #[test]
    fn later_layers_win_field_by_field() {
        let file_layer = YoutubeConfigLayer {
            cookies: Some(file("/srv/cookies.txt")),
            preferred_audio_format: Some(PreferredAudioFormat::Aac),
            extract_timeout_secs: Some(30),
            max_retries: Some(5),
            ..Default::default()
        };
        let env_layer = YoutubeConfigLayer {
            preferred_audio_format: Some(PreferredAudioFormat::Opus),
            ytdlp: Some(YtDlpProvisioning::managed(ReleaseChannel::Nightly)),
            ..Default::default()
        };
        let db_layer = YoutubeConfigLayer {
            ytdlp: Some(YtDlpProvisioning::System),
            min_request_interval_ms: Some(250),
            ..Default::default()
        };

        let config = YoutubeConfig::from_layers([file_layer, env_layer, db_layer]).unwrap();

        assert_eq!(
            config.auth_mode,
            AuthMode::Cookies,
            "inferred from the file"
        );
        assert_eq!(config.active_cookies(), Some(&file("/srv/cookies.txt")));
        assert_eq!(config.preferred_audio_format, PreferredAudioFormat::Opus);
        assert_eq!(config.ytdlp, YtDlpProvisioning::System);
        assert_eq!(config.extraction.timeout, Duration::from_secs(30));
        assert_eq!(
            config.pacing.min_request_interval,
            Duration::from_millis(250)
        );
        assert_eq!(config.pacing.max_retries, 5);
    }

    #[test]
    fn an_explicit_auth_mode_beats_the_inferred_one() {
        let browser = CookieSource::Browser {
            browser: BrowserCookies::new("firefox"),
        };
        let config = YoutubeConfig::from_layers([YoutubeConfigLayer {
            cookies: Some(browser.clone()),
            ..Default::default()
        }])
        .unwrap();
        assert_eq!(config.auth_mode, AuthMode::BrowserCookies);
        assert_eq!(config.active_cookies(), Some(&browser));

        // Anonymous keeps the stored cookies but sends none
        let config = YoutubeConfig::from_layers([
            YoutubeConfigLayer {
                cookies: Some(browser.clone()),
                ..Default::default()
            },
            YoutubeConfigLayer {
                auth_mode: Some(AuthMode::Anonymous),
                ..Default::default()
            },
        ])
        .unwrap();
        assert_eq!(config.auth_mode, AuthMode::Anonymous);
        assert_eq!(config.cookies, Some(browser));
        assert_eq!(config.active_cookies(), None);

        let config = YoutubeConfig::from_layer(YoutubeConfigLayer {
            auth_mode: Some(AuthMode::OAuth),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(config.auth_mode, AuthMode::OAuth);
        assert_eq!(config.active_cookies(), None);
    }

    #[test]
    fn cookie_modes_need_a_fitting_cookie_source() {
        let cases = [
            (AuthMode::Cookies, None, "a cookies.txt jar or file"),
            (
                AuthMode::Cookies,
                Some(CookieSource::Browser {
                    browser: BrowserCookies::new("chrome"),
                }),
                "a cookies.txt jar or file",
            ),
            (
                AuthMode::BrowserCookies,
                None,
                "a browser to read cookies from",
            ),
            (
                AuthMode::BrowserCookies,
                Some(CookieSource::Netscape {
                    contents: String::new(),
                }),
                "a browser to read cookies from",
            ),
            (
                AuthMode::BrowserCookies,
                Some(file("/c.txt")),
                "a browser to read cookies from",
            ),
        ];

        for (mode, cookies, needs) in cases {
            assert_eq!(
                YoutubeConfig::from_layer(YoutubeConfigLayer {
                    auth_mode: Some(mode),
                    cookies,
                    ..Default::default()
                }),
                Err(YoutubeConfigError::MissingCookies { mode, needs })
            );
        }
    }

    #[test]
    fn invalid_limits_are_rejected() {
        let cases = [
            (
                YoutubeConfigLayer {
                    extract_timeout_secs: Some(0),
                    ..Default::default()
                },
                "extractTimeoutSecs",
            ),
            (
                YoutubeConfigLayer {
                    max_concurrent_extractions: Some(0),
                    ..Default::default()
                },
                "maxConcurrentExtractions",
            ),
            (
                YoutubeConfigLayer {
                    player_clients: Some(vec!["web".to_string(), "tv;x".to_string()]),
                    ..Default::default()
                },
                "playerClients",
            ),
            (
                YoutubeConfigLayer {
                    player_clients: Some(vec![String::new()]),
                    ..Default::default()
                },
                "playerClients",
            ),
            (
                YoutubeConfigLayer {
                    ytdlp: Some(YtDlpProvisioning::Path {
                        path: PathBuf::new(),
                    }),
                    ..Default::default()
                },
                "ytdlp.path",
            ),
            (
                YoutubeConfigLayer {
                    ytdlp: Some(YtDlpProvisioning::Managed {
                        channel: ReleaseChannel::Stable,
                        auto_update: true,
                        update_interval: Duration::from_secs(59),
                    }),
                    ..Default::default()
                },
                "ytdlp.updateIntervalSecs",
            ),
            (
                YoutubeConfigLayer {
                    sync_interval_secs: Some(299),
                    ..Default::default()
                },
                "syncIntervalSecs",
            ),
        ];

        for (layer, field) in cases {
            match YoutubeConfig::from_layer(layer) {
                Err(YoutubeConfigError::InvalidValue { name, .. }) => assert_eq!(name, field),
                other => panic!("{field}: expected an invalid value, got {other:?}"),
            }
        }

        // A short interval is fine when it never auto-updates, and zero
        // pacing is allowed
        let config = YoutubeConfig::from_layer(YoutubeConfigLayer {
            ytdlp: Some(YtDlpProvisioning::Managed {
                channel: ReleaseChannel::Stable,
                auto_update: false,
                update_interval: Duration::ZERO,
            }),
            min_request_interval_ms: Some(0),
            max_retries: Some(0),
            player_clients: Some(vec!["tv_simply".to_string(), "web-safari".to_string()]),
            sync_interval_secs: Some(300),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(config.pacing.min_request_interval, Duration::ZERO);
        assert_eq!(config.sync_interval, Some(MIN_SYNC_INTERVAL));
        assert_eq!(
            config.extraction.player_clients,
            ["tv_simply", "web-safari"]
        );
    }

    #[test]
    fn layers_deserialize_from_config_file_json() {
        let layer: YoutubeConfigLayer = serde_json::from_str(
            r#"{
                "authMode": "COOKIES",
                "cookies": {"type": "FILE", "path": "/srv/cookies.txt"},
                "poToken": "PROVIDER_URL:http://localhost:4416",
                "preferredAudioFormat": "OPUS",
                "ytdlp": {"type": "MANAGED", "channel": "NIGHTLY"},
                "extractTimeoutSecs": 20,
                "maxConcurrentExtractions": 4,
                "playerClients": ["tv", "web"],
                "minRequestIntervalMs": 500,
                "maxRetries": 1,
                "syncIntervalSecs": 3600,
                "someFutureSetting": true
            }"#,
        )
        .unwrap();

        assert_eq!(
            layer,
            YoutubeConfigLayer {
                auth_mode: Some(AuthMode::Cookies),
                cookies: Some(file("/srv/cookies.txt")),
                po_token: Some("PROVIDER_URL:http://localhost:4416".parse().unwrap()),
                preferred_audio_format: Some(PreferredAudioFormat::Opus),
                ytdlp: Some(YtDlpProvisioning::managed(ReleaseChannel::Nightly)),
                extract_timeout_secs: Some(20),
                max_concurrent_extractions: Some(4),
                player_clients: Some(vec!["tv".to_string(), "web".to_string()]),
                min_request_interval_ms: Some(500),
                max_retries: Some(1),
                sync_interval_secs: Some(3600),
            }
        );

        // Unset fields are left out, and the JSON reads back the same
        let json = serde_json::to_string(&layer).unwrap();
        assert_eq!(
            serde_json::from_str::<YoutubeConfigLayer>(&json).unwrap(),
            layer
        );
        assert_eq!(
            serde_json::to_string(&YoutubeConfigLayer::default()).unwrap(),
            "{}"
        );

        assert!(serde_json::from_str::<YoutubeConfigLayer>(r#"{"authMode": "PASSWORD"}"#).is_err());
        assert!(serde_json::from_str::<YoutubeConfigLayer>(r#"{"maxRetries": -1}"#).is_err());
    }

    #[test]
    fn layers_read_from_environment_variables() {
        let layer = YoutubeConfigLayer::from_vars(vars(&[
            (env::AUTH_MODE, "browser_cookies"),
            (env::COOKIES_FROM_BROWSER, "firefox:default"),
            (env::PO_TOKEN, "STATIC:tok"),
            (env::PREFERRED_AUDIO_FORMAT, "aac"),
            (env::YTDLP, "managed"),
            (env::YTDLP_CHANNEL, "nightly"),
            (env::YTDLP_AUTO_UPDATE, "no"),
            (env::YTDLP_UPDATE_INTERVAL_SECS, "3600"),
            (env::EXTRACT_TIMEOUT_SECS, " 15 "),
            (env::MAX_CONCURRENT_EXTRACTIONS, "3"),
            (env::PLAYER_CLIENTS, "tv, web_safari,,"),
            (env::MIN_REQUEST_INTERVAL_MS, "50"),
            (env::MAX_RETRIES, "2"),
            (env::SYNC_INTERVAL_SECS, "86400"),
        ]))
        .unwrap();

        assert_eq!(
            layer,
            YoutubeConfigLayer {
                auth_mode: Some(AuthMode::BrowserCookies),
                cookies: Some(CookieSource::Browser {
                    browser: "firefox:default".parse().unwrap(),
                }),
                po_token: Some(PoTokenConfig::Static("tok".to_string())),
                preferred_audio_format: Some(PreferredAudioFormat::Aac),
                ytdlp: Some(YtDlpProvisioning::Managed {
                    channel: ReleaseChannel::Nightly,
                    auto_update: false,
                    update_interval: Duration::from_secs(3600),
                }),
                extract_timeout_secs: Some(15),
                max_concurrent_extractions: Some(3),
                player_clients: Some(vec!["tv".to_string(), "web_safari".to_string()]),
                min_request_interval_ms: Some(50),
                max_retries: Some(2),
                sync_interval_secs: Some(86_400),
            }
        );
    }

    #[test]
    fn unset_and_blank_variables_leave_the_layer_empty() {
        assert!(YoutubeConfigLayer::from_vars(vars(&[])).unwrap().is_empty());
        let blank = env::ALL.map(|name| (name, "  "));
        assert!(
            YoutubeConfigLayer::from_vars(vars(&blank))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn cookie_variables_map_to_cookie_sources() {
        assert_eq!(
            YoutubeConfigLayer::from_vars(vars(&[(env::COOKIES, "# Netscape HTTP Cookie File")]))
                .unwrap()
                .cookies,
            Some(CookieSource::Netscape {
                contents: "# Netscape HTTP Cookie File".to_string(),
            })
        );
        assert_eq!(
            YoutubeConfigLayer::from_vars(vars(&[(env::COOKIES_FILE, "/srv/c.txt")]))
                .unwrap()
                .cookies,
            Some(file("/srv/c.txt"))
        );
        assert_eq!(
            YoutubeConfigLayer::from_vars(vars(&[
                (env::COOKIES_FILE, "/srv/c.txt"),
                (env::COOKIES_FROM_BROWSER, "chrome"),
            ])),
            Err(YoutubeConfigError::ConflictingCookieSources {
                first: env::COOKIES_FILE,
                second: env::COOKIES_FROM_BROWSER,
            })
        );
        assert!(matches!(
            YoutubeConfigLayer::from_vars(vars(&[(env::COOKIES_FROM_BROWSER, "chrome+")])),
            Err(YoutubeConfigError::InvalidValue {
                name: env::COOKIES_FROM_BROWSER,
                ..
            })
        ));
    }

    #[test]
    fn ytdlp_variables_map_to_provisioning() {
        let ytdlp =
            |pairs: &[(&str, &str)]| YoutubeConfigLayer::from_vars(vars(pairs)).map(|l| l.ytdlp);

        assert_eq!(
            ytdlp(&[(env::YTDLP, "system")]),
            Ok(Some(YtDlpProvisioning::System))
        );
        assert_eq!(
            ytdlp(&[(env::YTDLP_PATH, "/opt/yt-dlp")]),
            Ok(Some(YtDlpProvisioning::Path {
                path: PathBuf::from("/opt/yt-dlp"),
            }))
        );
        assert_eq!(
            ytdlp(&[(env::YTDLP, "PATH"), (env::YTDLP_PATH, "/opt/yt-dlp")]),
            Ok(Some(YtDlpProvisioning::Path {
                path: PathBuf::from("/opt/yt-dlp"),
            }))
        );
        assert_eq!(
            ytdlp(&[(env::YTDLP, "MANAGED")]),
            Ok(Some(YtDlpProvisioning::managed(ReleaseChannel::Stable)))
        );
        assert_eq!(
            ytdlp(&[(env::YTDLP, "MANAGED"), (env::YTDLP_AUTO_UPDATE, "1")]),
            Ok(Some(YtDlpProvisioning::managed(ReleaseChannel::Stable)))
        );
    }

    #[test]
    fn invalid_ytdlp_variables_are_rejected() {
        let error = |pairs: &[(&str, &str)]| match YoutubeConfigLayer::from_vars(vars(pairs)) {
            Err(YoutubeConfigError::InvalidValue { name, reason }) => (name, reason),
            other => panic!("{pairs:?}: expected an invalid value, got {other:?}"),
        };

        assert_eq!(
            error(&[(env::YTDLP, "download")]),
            (
                env::YTDLP,
                "'DOWNLOAD' is not SYSTEM, PATH, or MANAGED".to_string()
            )
        );
        assert_eq!(
            error(&[(env::YTDLP, "PATH")]),
            (
                env::YTDLP_PATH,
                "must be set when YOUTUBE_YTDLP=PATH".to_string()
            )
        );
        assert_eq!(
            error(&[(env::YTDLP_CHANNEL, "NIGHTLY")]),
            (
                env::YTDLP_CHANNEL,
                "is only used with YOUTUBE_YTDLP=MANAGED".to_string()
            )
        );
        assert_eq!(
            error(&[(env::YTDLP, "SYSTEM"), (env::YTDLP_PATH, "/opt/yt-dlp")]),
            (
                env::YTDLP_PATH,
                "is not used with YOUTUBE_YTDLP=SYSTEM".to_string()
            )
        );
        assert_eq!(
            error(&[
                (env::YTDLP, "PATH"),
                (env::YTDLP_PATH, "/x"),
                (env::YTDLP_AUTO_UPDATE, "1")
            ]),
            (
                env::YTDLP_AUTO_UPDATE,
                "is not used with YOUTUBE_YTDLP=PATH".to_string()
            )
        );
        assert_eq!(
            error(&[(env::YTDLP, "MANAGED"), (env::YTDLP_PATH, "/x")]),
            (
                env::YTDLP_PATH,
                "is not used with YOUTUBE_YTDLP=MANAGED".to_string()
            )
        );
        assert_eq!(
            error(&[(env::YTDLP, "MANAGED"), (env::YTDLP_AUTO_UPDATE, "maybe")]).0,
            env::YTDLP_AUTO_UPDATE
        );
        assert_eq!(
            error(&[(env::YTDLP, "MANAGED"), (env::YTDLP_CHANNEL, "master")]).0,
            env::YTDLP_CHANNEL
        );
        assert_eq!(
            error(&[
                (env::YTDLP, "MANAGED"),
                (env::YTDLP_UPDATE_INTERVAL_SECS, "1h")
            ])
            .0,
            env::YTDLP_UPDATE_INTERVAL_SECS
        );
    }

    #[test]
    fn invalid_variables_name_the_variable_without_echoing_secrets() {
        for (name, value) in [
            (env::AUTH_MODE, "password"),
            (env::PO_TOKEN, "secret-token"),
            (env::PREFERRED_AUDIO_FORMAT, "flac"),
            (env::EXTRACT_TIMEOUT_SECS, "soon"),
            (env::MAX_CONCURRENT_EXTRACTIONS, "-1"),
            (env::MIN_REQUEST_INTERVAL_MS, "1.5"),
            (env::MAX_RETRIES, "lots"),
            (env::SYNC_INTERVAL_SECS, "daily"),
        ] {
            let error = YoutubeConfigLayer::from_vars(vars(&[(name, value)])).unwrap_err();
            assert!(
                matches!(&error, YoutubeConfigError::InvalidValue { name: n, .. } if *n == name),
                "{name}: {error:?}"
            );
            assert!(error.to_string().starts_with(&format!("Invalid {name}: ")));
            assert!(!error.to_string().contains("secret-token"));
        }
    }

    #[test]
    fn errors_have_readable_messages() {
        assert_eq!(
            YoutubeConfigError::MissingCookies {
                mode: AuthMode::Cookies,
                needs: "a cookies.txt jar or file",
            }
            .to_string(),
            "Auth mode COOKIES needs a cookies.txt jar or file"
        );
        assert_eq!(
            YoutubeConfigError::ConflictingCookieSources {
                first: env::COOKIES,
                second: env::COOKIES_FILE,
            }
            .to_string(),
            "Only one cookie source can be set, but YOUTUBE_COOKIES and YOUTUBE_COOKIES_FILE both are"
        );
    }
}
