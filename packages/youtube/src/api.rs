//! The `/youtube` HTTP endpoints for the stream extractor and its binary.
//!
//! * `GET /status`: whether yt-dlp runs (version, JavaScript runtimes, the
//!   outdated flag), where it comes from, how requests are authenticated,
//!   and whether the sign-in still works ([`YoutubeStatus`])
//! * `GET /provisioning`: where yt-dlp comes from ([`ProvisioningStatus`])
//! * `PUT /provisioning`: sets the profile's provisioning (installing a
//!   managed binary first, and saving only once it is in place)
//! * `DELETE /provisioning`: clears the profile's provisioning, so the
//!   config file, the environment, or the default decides
//! * `POST /provisioning/update`: checks a managed install's release now
//! * `GET /auth`: how requests are authenticated and whether the sign-in
//!   still works ([`AuthStatus`])
//! * `PUT /auth/mode`: sets (or clears) the profile's auth mode
//! * `POST /auth/cookies`: signs in with an uploaded `cookies.txt` (the body)
//! * `PUT /auth/browser-cookies`: reads cookies from a local browser profile
//!   (only from a request on the server's own machine)
//! * `GET /auth/detected-browsers`: the browser profiles on the server's
//!   machine and whether each is signed in to `YouTube`
//!   ([`DetectedBrowser`]; only from a request on that machine)
//! * `POST /auth/use-browser`: signs in with one of them (what
//!   `PUT /auth/browser-cookies` does; only from that machine)
//! * `POST /auth/device`: starts a phone sign-in (the OAuth device flow),
//!   whatever the auth mode; the auth state then carries the verification
//!   URL and the code until it is approved
//! * `PUT /auth/po-token`: sets (or clears) the PO-token setting
//! * `DELETE /auth`: signs out (clears the auth mode, cookies, and OAuth
//!   tokens)
//! * `GET /sync`: whether the account syncs, how often, and when it last did
//!   ([`SyncStatus`])
//! * `POST /sync`: syncs the signed-in account's liked videos,
//!   subscriptions, and playlists into the library now ([`SyncReport`])
//!
//! The auth state names the signed-in account when `YouTube` does: it is
//! asked of the account menu through the profile's provider, once per
//! sign-in ([`YoutubeAuth::account`]).
//!
//! Signing in through the source's generic `ApiAuth` (`/media-api/auth`: the
//! cookies form, or the OAuth device flow) goes through the same
//! [`YoutubeAuths`] these endpoints use.
//!
//! The handlers read the profile's settings (`youtube_config`) through the
//! `moosicbox-profile` request header and share a [`YoutubeApiState`], which
//! the server registers as `web::Data` and binds with [`bind_services`]
//! (spec/youtube Phase 8).

#![allow(clippy::needless_for_each)]
#![allow(clippy::module_name_repetitions)]

use std::sync::Arc;

use actix_web::{
    HttpRequest, HttpResponse, ResponseError, Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    http::StatusCode,
    route,
    web::{self, Json},
};
use moosicbox_profiles::api::ProfileName;
use moosicbox_youtube_models::{
    config::{YoutubeConfig, YoutubeConfigError, YoutubeConfigLayer},
    detect::DetectedBrowser,
    extract::ExtractorStatus,
    status::{
        AuthStatus, ProvisioningStatus, SetAuthModeRequest, SetBrowserCookiesRequest,
        SetPoTokenRequest, YoutubeStatus,
    },
    sync::{SyncReport, SyncStatus},
    ytdlp::{UpdateOutcome, YtDlpProvisioning},
};
use switchy_database::profiles::LibraryDatabase;
use thiserror::Error;

use crate::{
    auth::{YoutubeAuth, YoutubeAuthError, YoutubeAuths},
    config::{LoadYoutubeConfigError, env_layer, resolve_config},
    db::{
        GetYoutubeConfigError, SaveYoutubeConfigError, get_youtube_config, save_youtube_settings,
    },
    detect::BrowserDetector,
    extract::{
        StreamCache, StreamExtractor as _,
        ytdlp::{
            YtDlpExtractor,
            provision::{ProvisionError, YtDlpProvisioner},
        },
    },
    innertube::InnerTubeError,
    profiles::YoutubeProfiles,
    provider::{YoutubeVideoApi, YoutubeVideoApis, sync::SyncError},
    secrets::SecretKey,
};

/// The most an uploaded `cookies.txt` may be: actix's default payload limit
/// (a browser's whole jar is far smaller).
pub const MAX_COOKIES_SIZE: usize = 256 * 1024;

/// What the `/youtube` handlers share.
#[derive(Debug, Clone)]
pub struct YoutubeApiState {
    provisioner: Arc<YtDlpProvisioner>,
    auths: YoutubeAuths,
    stream_cache: Option<Arc<StreamCache>>,
    video_apis: YoutubeVideoApis,
    browser_detector: BrowserDetector,
    allow_remote_browser_cookies: bool,
}

impl YoutubeApiState {
    /// State using `provisioner` for yt-dlp (and for reading and detecting
    /// browser cookies), with no config-file settings, no secret key, and
    /// the TV client for OAuth.
    #[must_use]
    pub fn new(provisioner: Arc<YtDlpProvisioner>) -> Self {
        let options = YoutubeProfiles::default_options(&provisioner);
        Self {
            browser_detector: BrowserDetector::with_provisioner(provisioner.clone()),
            provisioner,
            auths: YoutubeAuths::new(options),
            stream_cache: None,
            video_apis: YoutubeVideoApis::new(),
            allow_remote_browser_cookies: false,
        }
    }

    /// This state finding the server's browsers with `detector` (by
    /// default the user's browsers, read with the profile's yt-dlp).
    #[must_use]
    pub fn with_browser_detector(mut self, detector: BrowserDetector) -> Self {
        self.browser_detector = detector;
        self
    }

    /// This state with the config file's `services.youtube` settings, the
    /// lowest settings layer. Set it before serving: profiles' sign-ins made
    /// earlier keep the old settings.
    ///
    /// This starts a new [`YoutubeAuths`] registry, so a registry shared with
    /// the provider through [`Self::with_auths`] is no longer used: to share
    /// one, put the settings in its [`AuthOptions`] instead, or call this
    /// before [`Self::with_auths`].
    #[must_use]
    pub fn with_file_layer(mut self, layer: Option<YoutubeConfigLayer>) -> Self {
        self.auths = YoutubeAuths::new(self.auths.options().clone().with_file_layer(layer));
        self
    }

    /// This state encrypting stored credentials with `key` (the server's
    /// secret key, when it has one). Set it before serving.
    ///
    /// This starts a new [`YoutubeAuths`] registry, so a registry shared with
    /// the provider through [`Self::with_auths`] is no longer used: to share
    /// one, put the key in its [`AuthOptions`] instead, or call this before
    /// [`Self::with_auths`].
    #[must_use]
    pub fn with_secret_key(mut self, key: Option<SecretKey>) -> Self {
        self.auths = YoutubeAuths::new(self.auths.options().clone().with_secret_key(key));
        self
    }

    /// This state signing profiles in through `auths` (shared with the
    /// provider, so both see the same sign-in). The secret key and the
    /// config file's settings are then `auths`' [`AuthOptions`].
    #[must_use]
    pub fn with_auths(mut self, auths: YoutubeAuths) -> Self {
        self.auths = auths;
        self
    }

    /// Whether `PUT /auth/browser-cookies`, `GET /auth/detected-browsers`,
    /// and `POST /auth/use-browser` are taken from other machines too. Off
    /// by default: the browsers are the server's, so only a request from
    /// the server's own machine (a loopback address) may list or pick them.
    #[must_use]
    pub const fn allow_remote_browser_cookies(mut self, allow: bool) -> Self {
        self.allow_remote_browser_cookies = allow;
        self
    }

    /// The profiles' sign-ins.
    #[must_use]
    pub const fn auths(&self) -> &YoutubeAuths {
        &self.auths
    }

    const fn secret_key(&self) -> Option<&SecretKey> {
        self.auths.options().secret_key()
    }

    /// This state reporting `cache`'s outdated flag in the status (besides
    /// the profile's provider's, from [`Self::with_video_apis`]).
    #[must_use]
    pub fn with_stream_cache(mut self, cache: Arc<StreamCache>) -> Self {
        self.stream_cache = Some(cache);
        self
    }

    /// The provisioner.
    #[must_use]
    pub const fn provisioner(&self) -> &Arc<YtDlpProvisioner> {
        &self.provisioner
    }

    /// This state finding each profile's provider in `apis` (the registry
    /// the server fills as it builds them), for account sync.
    #[must_use]
    pub fn with_video_apis(mut self, apis: YoutubeVideoApis) -> Self {
        self.video_apis = apis;
        self
    }

    /// The profiles' providers.
    #[must_use]
    pub const fn video_apis(&self) -> &YoutubeVideoApis {
        &self.video_apis
    }
}

/// Why a `/youtube` request failed.
#[derive(Debug, Error)]
pub enum YoutubeApiError {
    /// The merged settings are invalid
    #[error(transparent)]
    InvalidConfig(#[from] YoutubeConfigError),
    /// The stored settings couldn't be read
    #[error(transparent)]
    Read(#[from] GetYoutubeConfigError),
    /// The settings couldn't be saved
    #[error(transparent)]
    Save(#[from] SaveYoutubeConfigError),
    /// yt-dlp couldn't be installed or updated
    #[error(transparent)]
    Provision(#[from] ProvisionError),
    /// An update was asked of a provisioning that isn't managed
    #[error("yt-dlp isn't managed ({0}), so there is nothing to update")]
    NotManaged(&'static str),
    /// Signing in or out, or an auth setting, failed
    #[error(transparent)]
    Auth(#[from] YoutubeAuthError),
    /// The server's browsers were asked for from another machine than the
    /// server's
    #[error(
        "The server's browsers can only be listed or used from the server's own machine: \
         the browser must be on the machine the server runs on"
    )]
    NotLocal,
    /// The uploaded cookie file is too large or not text
    #[error("The cookie file must be UTF-8 text of at most {MAX_COOKIES_SIZE} bytes")]
    InvalidUpload,
    /// The profile has no `YouTube` provider registered
    #[error("YouTube isn't set up for the profile '{0}'")]
    NoProvider(String),
    /// Syncing the account failed
    #[error(transparent)]
    Sync(#[from] SyncError),
}

impl From<LoadYoutubeConfigError> for YoutubeApiError {
    fn from(error: LoadYoutubeConfigError) -> Self {
        match error {
            LoadYoutubeConfigError::Config(error) => Self::InvalidConfig(error),
            LoadYoutubeConfigError::Database(error) => Self::Read(error),
        }
    }
}

impl ResponseError for YoutubeApiError {
    fn status_code(&self) -> StatusCode {
        match self {
            Self::InvalidConfig(_)
            | Self::NotManaged(_)
            | Self::InvalidUpload
            | Self::Provision(ProvisionError::UnsupportedPlatform { .. }) => {
                StatusCode::BAD_REQUEST
            }
            Self::NotLocal => StatusCode::FORBIDDEN,
            Self::NoProvider(_) => StatusCode::NOT_FOUND,
            Self::Sync(
                SyncError::NotSignedIn | SyncError::InnerTube(InnerTubeError::NotSignedIn),
            ) => StatusCode::UNAUTHORIZED,
            Self::Sync(SyncError::Auth(error)) | Self::Auth(error)
                if error.is_invalid_request() =>
            {
                StatusCode::BAD_REQUEST
            }
            Self::Auth(YoutubeAuthError::OAuth(_))
            | Self::Sync(SyncError::InnerTube(_))
            | Self::Provision(
                ProvisionError::Fetch(_)
                | ProvisionError::InvalidChecksums(_)
                | ProvisionError::MissingChecksum { .. }
                | ProvisionError::ChecksumMismatch { .. }
                | ProvisionError::TooLarge { .. }
                | ProvisionError::BrokenBinary { .. },
            ) => StatusCode::BAD_GATEWAY,
            Self::Read(_)
            | Self::Save(_)
            | Self::Auth(_)
            | Self::Sync(
                SyncError::Auth(_)
                | SyncError::Read(_)
                | SyncError::Database(_)
                | SyncError::Library(_),
            )
            | Self::Provision(ProvisionError::Io { .. }) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    fn error_response(&self) -> HttpResponse {
        HttpResponse::build(self.status_code()).json(serde_json::json!({
            "error": self.to_string(),
        }))
    }
}

/// The config-file settings of `profile`: its sign-in's (the server's,
/// with the profile's own config file over them).
async fn profile_file_layer(
    state: &YoutubeApiState,
    profile: &str,
    db: &LibraryDatabase,
) -> Result<Option<YoutubeConfigLayer>, YoutubeApiError> {
    Ok(profile_auth(state, profile, db)
        .await?
        .options()
        .file_layer()
        .cloned())
}

/// The profile's settings: the stored row's settings layer, and the
/// effective settings with the file and environment layers under it.
async fn profile_config(
    state: &YoutubeApiState,
    profile: &str,
    db: &LibraryDatabase,
) -> Result<(YoutubeConfig, crate::db::YoutubeConfigRow), YoutubeApiError> {
    let file_layer = profile_file_layer(state, profile, db).await?;
    let row = get_youtube_config(db, state.secret_key())
        .await?
        .unwrap_or_default();
    let config = resolve_config(file_layer, env_layer()?, Some(row.settings.clone()))?;
    Ok((config, row))
}

/// The stream caches whose outdated flag `profile`'s status reports: the
/// state's own (if it has one) and the profile's provider's.
fn stream_caches(state: &YoutubeApiState, profile: &str) -> Vec<Arc<StreamCache>> {
    state
        .stream_cache
        .iter()
        .cloned()
        .chain(
            state
                .video_apis
                .get(profile)
                .map(|api| api.streams().clone()),
        )
        .collect()
}

fn provisioning_status(
    state: &YoutubeApiState,
    config: &YoutubeConfig,
    profile_setting: Option<YtDlpProvisioning>,
) -> ProvisioningStatus {
    let provisioner = &state.provisioner;
    ProvisioningStatus {
        program: provisioner.program(&config.ytdlp).display().to_string(),
        managed: provisioner.managed_install(&config.ytdlp),
        auto_updating: match &config.ytdlp {
            YtDlpProvisioning::Managed { channel, .. } => provisioner.is_auto_updating(*channel),
            YtDlpProvisioning::System | YtDlpProvisioning::Path { .. } => false,
        },
        provisioning: config.ytdlp.clone(),
        profile_setting,
    }
}

/// Whether yt-dlp runs, where it comes from, how requests are
/// authenticated, and whether the sign-in still works, for `profile`, whose
/// database is `db`.
///
/// The extractor is reported outdated when the state's or the profile
/// provider's stream cache saw it refused.
///
/// # Errors
///
/// * [`YoutubeApiError::Auth`] if the profile's sign-in can't be made
/// * [`YoutubeApiError::Read`] if the stored settings can't be read
/// * [`YoutubeApiError::InvalidConfig`] if the merged settings are invalid
pub async fn youtube_status(
    state: &YoutubeApiState,
    profile: &str,
    db: &LibraryDatabase,
) -> Result<YoutubeStatus, YoutubeApiError> {
    let (config, row) = profile_config(state, profile, db).await?;
    let extractor =
        YtDlpExtractor::with_config(state.provisioner.runner(&config.ytdlp), &config.extraction);
    let mut extractor: ExtractorStatus = extractor.status().await;
    if stream_caches(state, profile)
        .iter()
        .any(|cache| cache.is_outdated())
    {
        extractor.outdated = true;
        extractor.error.get_or_insert_with(|| {
            "YouTube refused streams it extracted even after a fresh extraction: \
             yt-dlp may be outdated"
                .to_string()
        });
    }

    let auth = profile_auth(state, profile, db).await?;
    Ok(YoutubeStatus {
        extractor,
        auth: auth_status(state, profile, &auth).await?,
        provisioning: provisioning_status(state, &config, row.settings.ytdlp),
    })
}

/// Where yt-dlp comes from for `profile`, whose database is `db`.
///
/// # Errors
///
/// * [`YoutubeApiError::Auth`] if the profile's sign-in can't be made
/// * [`YoutubeApiError::Read`] if the stored settings can't be read
/// * [`YoutubeApiError::InvalidConfig`] if the merged settings are invalid
pub async fn get_provisioning(
    state: &YoutubeApiState,
    profile: &str,
    db: &LibraryDatabase,
) -> Result<ProvisioningStatus, YoutubeApiError> {
    let (config, row) = profile_config(state, profile, db).await?;
    Ok(provisioning_status(state, &config, row.settings.ytdlp))
}

/// Sets (or, with `None`, clears) the provisioning of `profile`, whose
/// database is `db`.
///
/// The merged settings are validated and the result is put in place first
/// (installing a managed binary, starting or stopping its updater); the
/// setting is saved only once that worked.
///
/// # Errors
///
/// * [`YoutubeApiError::Auth`] if the profile's sign-in can't be made
/// * [`YoutubeApiError::Read`] if the stored settings can't be read
/// * [`YoutubeApiError::InvalidConfig`] if the merged settings are invalid
/// * [`YoutubeApiError::Provision`] if a managed binary can't be installed
/// * [`YoutubeApiError::Save`] if the setting can't be saved
pub async fn set_provisioning(
    state: &YoutubeApiState,
    profile: &str,
    db: &LibraryDatabase,
    provisioning: Option<YtDlpProvisioning>,
) -> Result<ProvisioningStatus, YoutubeApiError> {
    let file_layer = profile_file_layer(state, profile, db).await?;
    let row = get_youtube_config(db, state.secret_key())
        .await?
        .unwrap_or_default();
    let settings = YoutubeConfigLayer {
        ytdlp: provisioning.clone(),
        ..row.settings
    };
    let config = resolve_config(file_layer, env_layer()?, Some(settings.clone()))?;

    state.provisioner.apply(&config.ytdlp).await?;
    save_youtube_settings(db, state.secret_key(), &settings).await?;
    for cache in stream_caches(state, profile) {
        cache.reset_outdated();
    }
    log::debug!("set_provisioning: yt-dlp is now {}", config.ytdlp.kind());

    Ok(provisioning_status(state, &config, provisioning))
}

/// Checks the managed yt-dlp release of `profile` (whose database is `db`)
/// now, installing it if it is new.
///
/// # Errors
///
/// * [`YoutubeApiError::Auth`] if the profile's sign-in can't be made
/// * [`YoutubeApiError::Read`] if the stored settings can't be read
/// * [`YoutubeApiError::InvalidConfig`] if the merged settings are invalid
/// * [`YoutubeApiError::NotManaged`] if yt-dlp isn't a managed install
/// * [`YoutubeApiError::Provision`] if the check or install fails
pub async fn update_provisioning(
    state: &YoutubeApiState,
    profile: &str,
    db: &LibraryDatabase,
) -> Result<UpdateOutcome, YoutubeApiError> {
    let (config, _) = profile_config(state, profile, db).await?;
    let YtDlpProvisioning::Managed { channel, .. } = config.ytdlp else {
        return Err(YoutubeApiError::NotManaged(config.ytdlp.kind()));
    };
    let outcome = state.provisioner.update(channel).await?;
    if outcome.changed() {
        for cache in stream_caches(state, profile) {
            cache.reset_outdated();
        }
    }
    Ok(outcome)
}

/// How `auth` (`profile`'s sign-in) authenticates requests now, with the
/// account it is signed in as when `YouTube` names it: asked of the account
/// menu through the profile's provider, once per sign-in. The answer also
/// says whether the session still works, so the health is read after it.
async fn auth_status(
    state: &YoutubeApiState,
    profile: &str,
    auth: &YoutubeAuth,
) -> Result<AuthStatus, YoutubeApiError> {
    let status = auth.status().await?;
    if !status.is_signed_in() {
        return Ok(status);
    }
    let Some(api) = state.video_apis.get(profile) else {
        return Ok(status);
    };
    let account = auth.account(api.client().account()).await;
    Ok(auth.status().await?.with_account(account))
}

/// The sign-in of `profile`.
async fn profile_auth(
    state: &YoutubeApiState,
    profile: &str,
    db: &LibraryDatabase,
) -> Result<YoutubeAuth, YoutubeApiError> {
    Ok(state.auths.get(profile, db).await?)
}

/// How requests are authenticated for `profile`.
///
/// # Errors
///
/// * [`YoutubeApiError::Auth`] if the settings can't be read or are invalid
pub async fn get_auth(
    state: &YoutubeApiState,
    profile: &str,
    db: &LibraryDatabase,
) -> Result<AuthStatus, YoutubeApiError> {
    let auth = profile_auth(state, profile, db).await?;
    auth.refresh().await?;
    auth_status(state, profile, &auth).await
}

/// Sets (or, with `None`, clears) `profile`'s auth mode.
///
/// # Errors
///
/// * [`YoutubeApiError::Auth`] if the mode's cookies aren't configured, or
///   the setting can't be read or saved
pub async fn set_auth_mode(
    state: &YoutubeApiState,
    profile: &str,
    db: &LibraryDatabase,
    mode: Option<moosicbox_youtube_models::auth::AuthMode>,
) -> Result<AuthStatus, YoutubeApiError> {
    let auth = profile_auth(state, profile, db).await?;
    auth.set_mode(mode).await?;
    auth_status(state, profile, &auth).await
}

/// Signs `profile` in with an uploaded Netscape `cookies.txt`.
///
/// # Errors
///
/// * [`YoutubeApiError::InvalidUpload`] if the file is too large or not UTF-8
/// * [`YoutubeApiError::Auth`] if it isn't a jar that signs in to `YouTube`,
///   or can't be saved
pub async fn upload_cookies(
    state: &YoutubeApiState,
    profile: &str,
    db: &LibraryDatabase,
    file: &[u8],
) -> Result<AuthStatus, YoutubeApiError> {
    if file.len() > MAX_COOKIES_SIZE {
        return Err(YoutubeApiError::InvalidUpload);
    }
    let contents = std::str::from_utf8(file).map_err(|_| YoutubeApiError::InvalidUpload)?;
    let auth = profile_auth(state, profile, db).await?;
    auth.submit_cookies(contents).await?;
    auth_status(state, profile, &auth).await
}

/// Signs `profile` in with the cookies of a browser on the server's
/// machine. `local` says whether the request came from that machine.
///
/// # Errors
///
/// * [`YoutubeApiError::NotLocal`] if it didn't (and remote requests aren't
///   allowed)
/// * [`YoutubeApiError::Auth`] if yt-dlp doesn't support the browser, can't
///   read it, or its cookies don't sign in
pub async fn set_browser_cookies(
    state: &YoutubeApiState,
    profile: &str,
    db: &LibraryDatabase,
    browser: moosicbox_youtube_models::auth::BrowserCookies,
    local: bool,
) -> Result<AuthStatus, YoutubeApiError> {
    if !local && !state.allow_remote_browser_cookies {
        return Err(YoutubeApiError::NotLocal);
    }
    let auth = profile_auth(state, profile, db).await?;
    auth.set_browser_cookies(browser).await?;
    auth_status(state, profile, &auth).await
}

/// The browser profiles on the server's machine and whether each is signed
/// in to `YouTube`, read with `profile`'s yt-dlp. `local` says whether the
/// request came from that machine.
///
/// # Errors
///
/// * [`YoutubeApiError::NotLocal`] if it didn't (and remote requests aren't
///   allowed)
/// * [`YoutubeApiError::Auth`] if the profile's sign-in can't be made
/// * [`YoutubeApiError::Read`] if the stored settings can't be read
/// * [`YoutubeApiError::InvalidConfig`] if the merged settings are invalid
pub async fn detected_browsers(
    state: &YoutubeApiState,
    profile: &str,
    db: &LibraryDatabase,
    local: bool,
) -> Result<Vec<DetectedBrowser>, YoutubeApiError> {
    if !local && !state.allow_remote_browser_cookies {
        return Err(YoutubeApiError::NotLocal);
    }
    let (config, _) = profile_config(state, profile, db).await?;
    Ok(state.browser_detector.detect(&config.ytdlp).await)
}

/// Sets (or, with `None`, clears) `profile`'s PO-token setting.
///
/// # Errors
///
/// * [`YoutubeApiError::Auth`] if yt-dlp can't take it, or it can't be saved
pub async fn set_po_token(
    state: &YoutubeApiState,
    profile: &str,
    db: &LibraryDatabase,
    po_token: Option<moosicbox_youtube_models::auth::PoTokenConfig>,
) -> Result<AuthStatus, YoutubeApiError> {
    let auth = profile_auth(state, profile, db).await?;
    auth.set_po_token(po_token).await?;
    auth_status(state, profile, &auth).await
}

/// Starts a phone sign-in (the OAuth device flow) for `profile`, whatever
/// its auth mode.
///
/// The auth state answered carries the verification URL and the code until
/// the user approves it, and the approval switches the profile to OAuth.
///
/// # Errors
///
/// * [`YoutubeApiError::Auth`] if Google doesn't hand out a code, or the
///   settings can't be read
pub async fn start_device_sign_in(
    state: &YoutubeApiState,
    profile: &str,
    db: &LibraryDatabase,
) -> Result<AuthStatus, YoutubeApiError> {
    let auth = profile_auth(state, profile, db).await?;
    auth.start_device_sign_in().await?;
    auth_status(state, profile, &auth).await
}

/// Signs `profile` out: clears its auth mode, cookies, and OAuth tokens.
///
/// # Errors
///
/// * [`YoutubeApiError::Auth`] if they can't be cleared
pub async fn logout(
    state: &YoutubeApiState,
    profile: &str,
    db: &LibraryDatabase,
) -> Result<AuthStatus, YoutubeApiError> {
    Ok(profile_auth(state, profile, db).await?.logout().await?)
}

fn profile_video_api(
    state: &YoutubeApiState,
    profile: &str,
) -> Result<YoutubeVideoApi, YoutubeApiError> {
    state
        .video_apis
        .get(profile)
        .ok_or_else(|| YoutubeApiError::NoProvider(profile.to_string()))
}

/// Whether `profile`'s account is signed in, how often it syncs in the
/// background, and when it last synced.
///
/// # Errors
///
/// * [`YoutubeApiError::NoProvider`] if the profile has no provider
/// * [`YoutubeApiError::Sync`] if the settings can't be read
pub async fn sync_status(
    state: &YoutubeApiState,
    profile: &str,
) -> Result<SyncStatus, YoutubeApiError> {
    Ok(profile_video_api(state, profile)?.sync_status().await?)
}

/// Syncs `profile`'s signed-in account's library into the library now
/// (waiting for a sync already running).
///
/// # Errors
///
/// * [`YoutubeApiError::NoProvider`] if the profile has no provider
/// * [`YoutubeApiError::Sync`] if the profile isn't signed in, an account
///   list can't be read, the library can't be read, or what the sync saw
///   can't be stored
pub async fn sync_account(
    state: &YoutubeApiState,
    profile: &str,
) -> Result<SyncReport, YoutubeApiError> {
    Ok(profile_video_api(state, profile)?.sync_account().await?)
}

/// The `User-Agent` the `MoosicBox` tunnel sends the requests it relays
/// (from the server's own machine, so their peer is a loopback address).
pub const TUNNEL_USER_AGENT: &str = "MOOSICBOX_TUNNEL";

/// The header the `MoosicBox` tunnel and the server's own clients
/// authenticate relayed requests with (`moosicbox_auth::INTERNAL_AUTH_HEADER`).
pub const INTERNAL_AUTH_HEADER: &str = "moosicbox-internal-auth";

/// The headers a reverse proxy puts on the requests it relays.
const FORWARDED_HEADERS: [&str; 3] = ["forwarded", "x-forwarded-for", "x-real-ip"];

/// Whether a request came from the server's own machine.
///
/// It did when its peer is a loopback address and it wasn't relayed: the
/// `MoosicBox` tunnel (its `User-Agent`, or the internal auth header) and
/// reverse proxies (`Forwarded`, `X-Forwarded-For`, `X-Real-IP`) connect from
/// the server's machine on behalf of others. A reverse proxy that adds none
/// of those headers makes every request look local; such a server should
/// not expose browser cookies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalRequest(pub bool);

impl LocalRequest {
    /// Whether `req` came from the server's own machine.
    #[must_use]
    pub fn of(req: &HttpRequest) -> Self {
        let headers = req.headers();
        let relayed = headers.contains_key(INTERNAL_AUTH_HEADER)
            || FORWARDED_HEADERS
                .iter()
                .any(|name| headers.contains_key(*name))
            || headers
                .get_all(actix_web::http::header::USER_AGENT)
                .any(|agent| agent.as_bytes() == TUNNEL_USER_AGENT.as_bytes());
        Self(
            !relayed
                && req
                    .peer_addr()
                    .is_some_and(|address| address.ip().is_loopback()),
        )
    }
}

impl actix_web::FromRequest for LocalRequest {
    type Error = actix_web::Error;
    type Future = std::future::Ready<Result<Self, actix_web::Error>>;

    fn from_request(req: &HttpRequest, _: &mut actix_web::dev::Payload) -> Self::Future {
        std::future::ready(Ok(Self::of(req)))
    }
}

/// Binds the `/youtube` endpoints to `scope`. The server registers a
/// [`YoutubeApiState`] as `web::Data`.
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(status_endpoint)
        .service(get_provisioning_endpoint)
        .service(set_provisioning_endpoint)
        .service(clear_provisioning_endpoint)
        .service(update_provisioning_endpoint)
        .service(get_auth_endpoint)
        .service(set_auth_mode_endpoint)
        .service(upload_cookies_endpoint)
        .service(set_browser_cookies_endpoint)
        .service(detected_browsers_endpoint)
        .service(use_browser_endpoint)
        .service(device_sign_in_endpoint)
        .service(set_po_token_endpoint)
        .service(logout_endpoint)
        .service(sync_status_endpoint)
        .service(sync_endpoint)
}

/// `OpenAPI` documentation for the `/youtube` endpoints.
#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "YouTube")),
    paths(
        status_endpoint,
        get_provisioning_endpoint,
        set_provisioning_endpoint,
        clear_provisioning_endpoint,
        update_provisioning_endpoint,
        get_auth_endpoint,
        set_auth_mode_endpoint,
        upload_cookies_endpoint,
        set_browser_cookies_endpoint,
        detected_browsers_endpoint,
        use_browser_endpoint,
        device_sign_in_endpoint,
        set_po_token_endpoint,
        logout_endpoint,
        sync_status_endpoint,
        sync_endpoint,
    ),
    components(schemas(
        SetAuthModeRequest,
        SetBrowserCookiesRequest,
        SetPoTokenRequest,
        moosicbox_youtube_models::auth::SignInMethod,
        YoutubeStatus,
        ProvisioningStatus,
        AuthStatus,
        ExtractorStatus,
        YtDlpProvisioning,
        UpdateOutcome,
        moosicbox_youtube_models::status::CookieKind,
        moosicbox_youtube_models::status::PoTokenKind,
        moosicbox_youtube_models::status::OAuthStatus,
        moosicbox_youtube_models::status::DeviceSignIn,
        moosicbox_youtube_models::health::AuthHealth,
        moosicbox_youtube_models::health::ReconnectReason,
        moosicbox_youtube_models::health::AuthHealthEvent,
        DetectedBrowser,
        moosicbox_youtube_models::detect::BrowserLogin,
        moosicbox_youtube_models::detect::SignedOutReason,
        moosicbox_youtube_models::detect::UnreadableReason,
        moosicbox_youtube_models::innertube::YoutubeAccount,
        moosicbox_youtube_models::ytdlp::ManagedInstall,
        moosicbox_youtube_models::ytdlp::ReleaseChannel,
        SyncStatus,
        SyncReport,
        moosicbox_youtube_models::sync::SyncCounts,
    ))
)]
pub struct Api;

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        get,
        path = "/status",
        description = "Whether the stream extractor runs, where it comes from, and how requests are authenticated",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (status = 200, description = "The YouTube provider's state", body = YoutubeStatus),
        )
    )
)]
#[route("/status", method = "GET")]
/// `GET /status`: [`youtube_status`].
///
/// # Errors
///
/// * Whatever [`youtube_status`] fails with
pub async fn status_endpoint(
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
    db: LibraryDatabase,
) -> Result<Json<YoutubeStatus>> {
    Ok(Json(youtube_status(&state, &profile.0, &db).await?))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        get,
        path = "/provisioning",
        description = "Where yt-dlp comes from",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (status = 200, description = "The yt-dlp provisioning", body = ProvisioningStatus),
        )
    )
)]
#[route("/provisioning", method = "GET")]
/// `GET /provisioning`: [`get_provisioning`].
///
/// # Errors
///
/// * Whatever [`get_provisioning`] fails with
pub async fn get_provisioning_endpoint(
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
    db: LibraryDatabase,
) -> Result<Json<ProvisioningStatus>> {
    Ok(Json(get_provisioning(&state, &profile.0, &db).await?))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        put,
        path = "/provisioning",
        description = "Set the profile's yt-dlp provisioning, installing a managed binary first",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        request_body = YtDlpProvisioning,
        responses(
            (status = 200, description = "The new yt-dlp provisioning", body = ProvisioningStatus),
            (status = 400, description = "The settings are invalid"),
            (status = 502, description = "The managed binary couldn't be installed"),
        )
    )
)]
#[route("/provisioning", method = "PUT")]
/// `PUT /provisioning`: [`set_provisioning`] with the body.
///
/// # Errors
///
/// * Whatever [`set_provisioning`] fails with
pub async fn set_provisioning_endpoint(
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
    db: LibraryDatabase,
    provisioning: Json<YtDlpProvisioning>,
) -> Result<Json<ProvisioningStatus>> {
    Ok(Json(
        set_provisioning(&state, &profile.0, &db, Some(provisioning.into_inner())).await?,
    ))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        delete,
        path = "/provisioning",
        description = "Clear the profile's yt-dlp provisioning: the config file, the environment, or the default decides",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (status = 200, description = "The yt-dlp provisioning now", body = ProvisioningStatus),
        )
    )
)]
#[route("/provisioning", method = "DELETE")]
/// `DELETE /provisioning`: [`set_provisioning`] with `None`.
///
/// # Errors
///
/// * Whatever [`set_provisioning`] fails with
pub async fn clear_provisioning_endpoint(
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
    db: LibraryDatabase,
) -> Result<Json<ProvisioningStatus>> {
    Ok(Json(set_provisioning(&state, &profile.0, &db, None).await?))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        post,
        path = "/provisioning/update",
        description = "Check the managed yt-dlp release now and install it if it is new",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (status = 200, description = "What the check did", body = UpdateOutcome),
            (status = 400, description = "yt-dlp isn't managed"),
            (status = 502, description = "The release couldn't be fetched or verified"),
        )
    )
)]
#[route("/provisioning/update", method = "POST")]
/// `POST /provisioning/update`: [`update_provisioning`].
///
/// # Errors
///
/// * Whatever [`update_provisioning`] fails with
pub async fn update_provisioning_endpoint(
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
    db: LibraryDatabase,
) -> Result<Json<UpdateOutcome>> {
    Ok(Json(update_provisioning(&state, &profile.0, &db).await?))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        get,
        path = "/auth",
        description = "How requests to YouTube are authenticated",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (status = 200, description = "The auth state", body = AuthStatus),
        )
    )
)]
#[route("/auth", method = "GET")]
/// `GET /auth`: [`get_auth`].
///
/// # Errors
///
/// * Whatever [`get_auth`] fails with
pub async fn get_auth_endpoint(
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
    db: LibraryDatabase,
) -> Result<Json<AuthStatus>> {
    Ok(Json(get_auth(&state, &profile.0, &db).await?))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        put,
        path = "/auth/mode",
        description = "Set (or clear, with null) the profile's auth mode: ANONYMOUS, COOKIES, BROWSER_COOKIES, or OAUTH (the TV device flow)",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        request_body = SetAuthModeRequest,
        responses(
            (status = 200, description = "The auth state", body = AuthStatus),
            (status = 400, description = "The mode's cookies aren't configured"),
        )
    )
)]
#[route("/auth/mode", method = "PUT")]
/// `PUT /auth/mode`: [`set_auth_mode`] with the body.
///
/// # Errors
///
/// * Whatever [`set_auth_mode`] fails with
pub async fn set_auth_mode_endpoint(
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
    db: LibraryDatabase,
    request: Json<SetAuthModeRequest>,
) -> Result<Json<AuthStatus>> {
    Ok(Json(
        set_auth_mode(&state, &profile.0, &db, request.mode).await?,
    ))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        post,
        path = "/auth/cookies",
        description = "Sign in with an uploaded Netscape cookies.txt (the request body) of a signed-in youtube.com tab",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        request_body(content = String, content_type = "text/plain"),
        responses(
            (status = 200, description = "Signed in", body = AuthStatus),
            (status = 400, description = "The file isn't a cookies.txt that signs in to YouTube"),
        )
    )
)]
#[route("/auth/cookies", method = "POST")]
/// `POST /auth/cookies`: [`upload_cookies`] with the body.
///
/// # Errors
///
/// * Whatever [`upload_cookies`] fails with
pub async fn upload_cookies_endpoint(
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
    db: LibraryDatabase,
    body: web::Bytes,
) -> Result<Json<AuthStatus>> {
    Ok(Json(upload_cookies(&state, &profile.0, &db, &body).await?))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        put,
        path = "/auth/browser-cookies",
        description = "Sign in with the cookies yt-dlp reads from a browser profile on the server's machine (only from that machine)",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        request_body = SetBrowserCookiesRequest,
        responses(
            (status = 200, description = "Signed in", body = AuthStatus),
            (status = 400, description = "yt-dlp doesn't support the browser, can't read it, or its cookies don't sign in"),
            (status = 403, description = "The request isn't from the server's machine"),
        )
    )
)]
#[route("/auth/browser-cookies", method = "PUT")]
/// `PUT /auth/browser-cookies`: [`set_browser_cookies`] with the body.
///
/// # Errors
///
/// * Whatever [`set_browser_cookies`] fails with
pub async fn set_browser_cookies_endpoint(
    local: LocalRequest,
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
    db: LibraryDatabase,
    request: Json<SetBrowserCookiesRequest>,
) -> Result<Json<AuthStatus>> {
    Ok(Json(
        set_browser_cookies(
            &state,
            &profile.0,
            &db,
            request.into_inner().browser,
            local.0,
        )
        .await?,
    ))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        get,
        path = "/auth/detected-browsers",
        description = "The browser profiles on the server's machine and whether each is signed in to YouTube (only from that machine)",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (status = 200, description = "The browser profiles: signed in (with the account when YouTube names it), signed out, or unreadable with the reason", body = Vec<DetectedBrowser>),
            (status = 403, description = "The request isn't from the server's machine"),
        )
    )
)]
#[route("/auth/detected-browsers", method = "GET")]
/// `GET /auth/detected-browsers`: [`detected_browsers`].
///
/// # Errors
///
/// * Whatever [`detected_browsers`] fails with
pub async fn detected_browsers_endpoint(
    local: LocalRequest,
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
    db: LibraryDatabase,
) -> Result<Json<Vec<DetectedBrowser>>> {
    Ok(Json(
        detected_browsers(&state, &profile.0, &db, local.0).await?,
    ))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        post,
        path = "/auth/use-browser",
        description = "Sign in with a browser profile GET /auth/detected-browsers found on the server's machine: yt-dlp reads it each time its cookies are needed (only from that machine)",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        request_body = SetBrowserCookiesRequest,
        responses(
            (status = 200, description = "Signed in", body = AuthStatus),
            (status = 400, description = "yt-dlp doesn't support the browser, can't read it, or its cookies don't sign in"),
            (status = 403, description = "The request isn't from the server's machine"),
        )
    )
)]
#[route("/auth/use-browser", method = "POST")]
/// `POST /auth/use-browser`: [`set_browser_cookies`] with the body's
/// browser (one `GET /auth/detected-browsers` listed).
///
/// # Errors
///
/// * Whatever [`set_browser_cookies`] fails with
pub async fn use_browser_endpoint(
    local: LocalRequest,
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
    db: LibraryDatabase,
    request: Json<SetBrowserCookiesRequest>,
) -> Result<Json<AuthStatus>> {
    Ok(Json(
        set_browser_cookies(
            &state,
            &profile.0,
            &db,
            request.into_inner().browser,
            local.0,
        )
        .await?,
    ))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        post,
        path = "/auth/device",
        description = "Start a phone sign-in (the OAuth device flow) in any auth mode: the auth state's deviceSignIn carries the verification URL (with the code filled in, for a QR code) and the code until the user approves it, which switches the profile to OAUTH",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (status = 200, description = "Waiting for approval", body = AuthStatus),
            (status = 500, description = "Google didn't hand out a code"),
        )
    )
)]
#[route("/auth/device", method = "POST")]
/// `POST /auth/device`: [`start_device_sign_in`].
///
/// # Errors
///
/// * Whatever [`start_device_sign_in`] fails with
pub async fn device_sign_in_endpoint(
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
    db: LibraryDatabase,
) -> Result<Json<AuthStatus>> {
    Ok(Json(start_device_sign_in(&state, &profile.0, &db).await?))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        put,
        path = "/auth/po-token",
        description = "Set (or clear, with null) the PO-token setting: NONE, STATIC:<token>, or PROVIDER_URL:<url>",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        request_body = SetPoTokenRequest,
        responses(
            (status = 200, description = "The auth state", body = AuthStatus),
            (status = 400, description = "yt-dlp can't take the setting"),
        )
    )
)]
#[route("/auth/po-token", method = "PUT")]
/// `PUT /auth/po-token`: [`set_po_token`] with the body.
///
/// # Errors
///
/// * Whatever [`set_po_token`] fails with
pub async fn set_po_token_endpoint(
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
    db: LibraryDatabase,
    request: Json<SetPoTokenRequest>,
) -> Result<Json<AuthStatus>> {
    Ok(Json(
        set_po_token(&state, &profile.0, &db, request.into_inner().po_token).await?,
    ))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        delete,
        path = "/auth",
        description = "Sign out: clear the profile's auth mode, cookies, and OAuth tokens",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (status = 200, description = "Signed out", body = AuthStatus),
        )
    )
)]
#[route("/auth", method = "DELETE")]
/// `DELETE /auth`: [`logout`].
///
/// # Errors
///
/// * Whatever [`logout`] fails with
pub async fn logout_endpoint(
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
    db: LibraryDatabase,
) -> Result<Json<AuthStatus>> {
    Ok(Json(logout(&state, &profile.0, &db).await?))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        get,
        path = "/sync",
        description = "Whether the account is signed in, how often it syncs into the library, and when it last did",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (status = 200, description = "The account sync state", body = SyncStatus),
            (status = 404, description = "YouTube isn't set up for the profile"),
        )
    )
)]
#[route("/sync", method = "GET")]
/// `GET /sync`: [`sync_status`].
///
/// # Errors
///
/// * Whatever [`sync_status`] fails with
pub async fn sync_status_endpoint(
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
) -> Result<Json<SyncStatus>> {
    Ok(Json(sync_status(&state, &profile.0).await?))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["YouTube"],
        post,
        path = "/sync",
        description = "Sync the signed-in account's liked videos, subscriptions, and playlists into the library now",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (status = 200, description = "What the sync did", body = SyncReport),
            (status = 401, description = "The profile isn't signed in to an account"),
            (status = 404, description = "YouTube isn't set up for the profile"),
            (status = 502, description = "YouTube failed to list the account's library"),
        )
    )
)]
#[route("/sync", method = "POST")]
/// `POST /sync`: [`sync_account`].
///
/// # Errors
///
/// * Whatever [`sync_account`] fails with
pub async fn sync_endpoint(
    state: web::Data<YoutubeApiState>,
    profile: ProfileName,
) -> Result<Json<SyncReport>> {
    Ok(Json(sync_account(&state, &profile.0).await?))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::extract::ytdlp::provision::{FetchError, checksum::ChecksumsError};

    #[test]
    #[allow(clippy::too_many_lines)]
    fn errors_map_to_statuses() {
        let cases: Vec<(YoutubeApiError, StatusCode)> = vec![
            (
                YoutubeApiError::NotManaged("SYSTEM"),
                StatusCode::BAD_REQUEST,
            ),
            (
                YoutubeApiError::NoProvider("p".into()),
                StatusCode::NOT_FOUND,
            ),
            (SyncError::NotSignedIn.into(), StatusCode::UNAUTHORIZED),
            (
                SyncError::InnerTube(InnerTubeError::NotSignedIn).into(),
                StatusCode::UNAUTHORIZED,
            ),
            (
                SyncError::InnerTube(InnerTubeError::RateLimited { retries: 3 }).into(),
                StatusCode::BAD_GATEWAY,
            ),
            (
                SyncError::Auth(YoutubeAuthError::InvalidConfig(
                    YoutubeConfigError::InvalidValue {
                        name: "syncIntervalSecs",
                        reason: "too short".into(),
                    },
                ))
                .into(),
                StatusCode::BAD_REQUEST,
            ),
            (
                SyncError::Database(switchy_database::DatabaseError::NoRow).into(),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                SyncError::Library(
                    moosicbox_json_utils::database::DatabaseFetchError::InvalidRequest,
                )
                .into(),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                YoutubeApiError::InvalidConfig(YoutubeConfigError::InvalidValue {
                    name: "ytdlp.path",
                    reason: "is empty".into(),
                }),
                StatusCode::BAD_REQUEST,
            ),
            (
                ProvisionError::UnsupportedPlatform {
                    platform: "windows-arm".into(),
                }
                .into(),
                StatusCode::BAD_REQUEST,
            ),
            (
                ProvisionError::Fetch(FetchError::Status {
                    url: "u".into(),
                    status: 404,
                })
                .into(),
                StatusCode::BAD_GATEWAY,
            ),
            (
                ProvisionError::InvalidChecksums(ChecksumsError { line: 1 }).into(),
                StatusCode::BAD_GATEWAY,
            ),
            (
                ProvisionError::MissingChecksum {
                    asset: "yt-dlp_linux".into(),
                }
                .into(),
                StatusCode::BAD_GATEWAY,
            ),
            (
                ProvisionError::ChecksumMismatch {
                    asset: "a".into(),
                    expected: "b".into(),
                    actual: "c".into(),
                }
                .into(),
                StatusCode::BAD_GATEWAY,
            ),
            (
                ProvisionError::TooLarge { limit: 1 }.into(),
                StatusCode::BAD_GATEWAY,
            ),
            (
                ProvisionError::BrokenBinary {
                    path: "/x".into(),
                    message: "m".into(),
                }
                .into(),
                StatusCode::BAD_GATEWAY,
            ),
            (
                ProvisionError::Io {
                    action: "write",
                    path: "/x".into(),
                    source: std::io::Error::other("disk full"),
                }
                .into(),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                SaveYoutubeConfigError::OutOfRange {
                    column: "c",
                    value: u64::MAX,
                }
                .into(),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (YoutubeApiError::NotLocal, StatusCode::FORBIDDEN),
            (YoutubeApiError::InvalidUpload, StatusCode::BAD_REQUEST),
            (
                YoutubeAuthError::NotSignedIn.into(),
                StatusCode::BAD_REQUEST,
            ),
            (
                YoutubeAuthError::BrowserCookies("unreadable".into()).into(),
                StatusCode::BAD_REQUEST,
            ),
            (
                YoutubeAuthError::OAuth(crate::auth::oauth::OAuthError::Status { status: 503 })
                    .into(),
                StatusCode::BAD_GATEWAY,
            ),
            (
                YoutubeAuthError::Gone.into(),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                YoutubeAuthError::Read(GetYoutubeConfigError::Sealed(
                    crate::secrets::SealError::KeyMissing { column: "cookies" },
                ))
                .into(),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
        ];
        for (error, status) in cases {
            assert_eq!(error.status_code(), status, "{error}");
            let response = error.error_response();
            assert_eq!(response.status(), status);
        }
    }

    #[cfg(feature = "openapi")]
    #[test]
    fn every_endpoint_is_documented() {
        use utoipa::OpenApi as _;

        let api = serde_json::to_value(Api::openapi()).unwrap();
        for (path, method) in [
            ("/status", "get"),
            ("/provisioning", "get"),
            ("/provisioning", "put"),
            ("/provisioning", "delete"),
            ("/provisioning/update", "post"),
            ("/auth", "get"),
            ("/auth", "delete"),
            ("/auth/mode", "put"),
            ("/auth/cookies", "post"),
            ("/auth/browser-cookies", "put"),
            ("/auth/detected-browsers", "get"),
            ("/auth/use-browser", "post"),
            ("/auth/po-token", "put"),
        ] {
            assert!(
                api["paths"][path].get(method).is_some(),
                "{method} {path} missing"
            );
        }
        for schema in [
            "YoutubeStatus",
            "ProvisioningStatus",
            "UpdateOutcome",
            "AuthStatus",
            "SetAuthModeRequest",
            "SetBrowserCookiesRequest",
            "SetPoTokenRequest",
            "SignInMethod",
            "AuthHealth",
            "ReconnectReason",
            "AuthHealthEvent",
            "DetectedBrowser",
            "BrowserLogin",
            "SignedOutReason",
            "UnreadableReason",
            "YoutubeAccount",
        ] {
            assert!(
                api["components"]["schemas"].get(schema).is_some(),
                "{schema} missing"
            );
        }
    }
}
