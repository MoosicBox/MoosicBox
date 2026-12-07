//! Signing in to `YouTube`: the configured [`AuthMode`] as the shared
//! [`ApiAuth`], and the credentials `InnerTube` requests and yt-dlp use.
//!
//! [`YoutubeAuth`] keeps one [`ApiAuth`] per sign-in method and exposes the one
//! the profile's auth mode calls for ([`YoutubeAuth::api_auth`],
//! [`AuthMode::sign_in_method`]):
//!
//! * Anonymous and OAuth: `Poll`, `YouTube`'s TV device flow ([`oauth`]),
//!   the primary sign-in. Starting it answers the verification URL with the
//!   user code filled in (`https://www.google.com/device?user_code=…`, for
//!   a QR code); the user approves on their phone, and the tokens are stored
//!   and refreshed when they expire. Account requests carry the token
//!   through the `WEB` client, else the `TVHTML5` one
//!   ([`crate::innertube`]); the one that works is remembered per profile.
//! * Cookies mode: a `Secret` form with one multiline field, `cookies`, for
//!   a pasted `cookies.txt` jar ([`YoutubeAuth::submit_cookies`] takes an
//!   uploaded one the same way, in any mode). A jar that signs in switches
//!   the profile to cookies mode.
//! * Browser cookies: none. yt-dlp reads a local browser profile
//!   ([`YoutubeAuth::set_browser_cookies`]: only for a server on the
//!   browser's machine, checked against yt-dlp's supported browsers, and
//!   tried before it is saved).
//!
//! Signing out (any `ApiAuth`'s logout, or [`YoutubeAuth::logout`]) clears the
//! profile's auth mode, cookies, and OAuth tokens, and forgets what account
//! syncs brought into the library (which stays there). Cookies and tokens are
//! encrypted at rest with the server's [`SecretKey`] when it has one
//! ([`crate::secrets`]). The PO-token setting ([`YoutubeAuth::set_po_token`])
//! is checked against what yt-dlp's `--extractor-args` can carry.
//!
//! [`YoutubeAuth`] is also the `InnerTube` client's
//! [`CredentialSource`]: each request is signed in as the mode says at the
//! time, and what the responses say comes back to it. [`session`] keeps the
//! session alive (the cookies `YouTube` and yt-dlp rotate are merged and
//! saved) and notices when it dies ([`YoutubeAuth::health`]).

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, Weak, atomic::AtomicU64},
    time::{Duration, UNIX_EPOCH},
};

use async_trait::async_trait;
use moosicbox_api_auth::{
    ApiAuth, AuthState,
    poll::{DeviceAuthorization, PollAuth},
    secret::{SecretAuth, SecretField},
};
use moosicbox_youtube_models::{
    auth::{
        AccountClient, AuthMode, BrowserCookies, CookieSource, InvalidPoTokenError, PoTokenConfig,
        SignInMethod, UnsupportedBrowserError,
    },
    config::{YoutubeConfig, YoutubeConfigError, YoutubeConfigLayer},
    health::{AuthHealth, ReconnectReason},
    oauth::TokenErrorKind,
    status::AuthStatus,
    ytdlp::YtDlpProvisioning,
};
use switchy_database::{DatabaseError, profiles::LibraryDatabase};
use thiserror::Error;

use self::{
    oauth::{OAuthClient, OAuthError},
    session::{HealthListener, HealthListeners, JarOrigin, LiveJar},
};
use crate::{
    config::{env_layer, resolve_config},
    db::{
        GetYoutubeConfigError, SaveYoutubeConfigError, YoutubeConfigRow, clear_youtube_credentials,
        clear_youtube_synced_ids, get_youtube_config, save_youtube_account_client,
        save_youtube_auth_mode, save_youtube_cookies, save_youtube_oauth_tokens,
        save_youtube_po_token, save_youtube_settings, seal_youtube_credentials,
    },
    innertube::{
        auth::{
            CookieJar, CookieJarError, CredentialSource, Credentials, CredentialsError,
            ResponseReport,
        },
        cookies::LOGIN_INFO,
    },
    secrets::SecretKey,
};

pub mod account;
#[cfg(feature = "ytdlp")]
pub mod browser;
pub mod oauth;
pub mod session;

pub use session::{COOKIE_SAVE_DELAY, ExtractionCookies};

/// The secret form's only field: a Netscape `cookies.txt` jar.
pub const COOKIES_FIELD: &str = "cookies";

/// How long a jar exported from a browser is used before it is exported
/// again.
pub const BROWSER_JAR_LIFETIME: Duration = Duration::from_mins(30);

/// How long before it expires an OAuth access token is refreshed.
pub const TOKEN_REFRESH_MARGIN_SECS: u64 = 60;

/// How long the user has to approve an OAuth sign-in (Google's device codes
/// last 30 minutes).
pub const OAUTH_SIGN_IN_TIMEOUT: Duration = Duration::from_mins(15);

/// How often an OAuth sign-in is checked (Google asks for 5 seconds).
pub const OAUTH_POLL_INTERVAL: Duration = Duration::from_secs(5);

const COOKIES_INSTRUCTIONS: &str = "Sign in to YouTube in a browser, export the cookies of a \
     youtube.com tab as a Netscape cookies.txt file (with a cookies.txt browser extension, or \
     `yt-dlp --cookies-from-browser BROWSER --cookies cookies.txt`), and paste the file here. \
     Use a private window you then close, so the browser doesn't rotate the cookies. Requests \
     made with an account's cookies count against that account: YouTube may rate limit or ban \
     accounts that make too many.";

/// Exports a local browser's cookies as a Netscape `cookies.txt` jar
/// (yt-dlp's `--cookies-from-browser`, [`browser::YtDlpCookieExporter`]).
#[async_trait]
pub trait BrowserCookieExporter: Send + Sync {
    /// The cookies of `browser`, read with the yt-dlp `provisioning` gives.
    ///
    /// # Errors
    ///
    /// * If they can't be read; the message never carries a cookie
    async fn export(
        &self,
        browser: &BrowserCookies,
        provisioning: &YtDlpProvisioning,
    ) -> Result<String, String>;
}

/// Why signing in, out, or changing an auth setting failed. Messages never
/// carry a cookie or token.
#[derive(Debug, Error)]
pub enum YoutubeAuthError {
    /// The stored settings couldn't be read (or a sealed credential opened)
    #[error(transparent)]
    Read(#[from] GetYoutubeConfigError),
    /// A setting couldn't be saved
    #[error(transparent)]
    Save(#[from] SaveYoutubeConfigError),
    /// The database failed
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// The settings would be invalid
    #[error(transparent)]
    InvalidConfig(#[from] YoutubeConfigError),
    /// The cookie jar doesn't parse
    #[error("The cookies aren't a Netscape cookies.txt file: {0}")]
    InvalidCookies(#[from] CookieJarError),
    /// The cookie jar has no unexpired `YouTube` sign-in cookies
    #[error(
        "The cookies don't sign in to YouTube: there is no unexpired SAPISID cookie for \
         youtube.com. Export the cookies of a youtube.com tab you are signed in on"
    )]
    NotSignedIn,
    /// A cookie file couldn't be read
    #[error("Couldn't read the cookie file {path}: {source}")]
    CookieFile {
        /// The file
        path: String,
        /// The error
        source: std::io::Error,
    },
    /// A cookie file couldn't be written with the rotated cookies
    #[error("Couldn't write the rotated cookies to the cookie file {path}: {source}")]
    CookieFileWrite {
        /// The file
        path: String,
        /// The error
        source: std::io::Error,
    },
    /// yt-dlp can't read cookies from the browser or keyring
    #[error(transparent)]
    UnsupportedBrowser(#[from] UnsupportedBrowserError),
    /// Browser cookies were asked of a server that can't read them
    #[error("Cookies from a browser can only be read by a server on the browser's machine")]
    BrowserCookiesUnavailable,
    /// The browser's cookies couldn't be read
    #[error("{0}")]
    BrowserCookies(String),
    /// yt-dlp can't take the PO-token setting
    #[error(transparent)]
    InvalidPoToken(#[from] InvalidPoTokenError),
    /// The OAuth device flow failed
    #[error(transparent)]
    OAuth(#[from] OAuthError),
    /// A phone sign-in couldn't be started
    #[error("Couldn't start the phone sign-in: {0}")]
    DeviceSignIn(String),
    /// The sign-in forms couldn't be built
    #[error(transparent)]
    Setup(#[from] moosicbox_api_auth::Error),
    /// The provider was dropped while a sign-in hook ran
    #[error("The YouTube provider is gone")]
    Gone,
}

impl YoutubeAuthError {
    /// Whether the error is the caller's (invalid input, a refused setting)
    /// rather than the server's.
    #[must_use]
    pub const fn is_invalid_request(&self) -> bool {
        matches!(
            self,
            Self::InvalidConfig(_)
                | Self::InvalidCookies(_)
                | Self::NotSignedIn
                | Self::UnsupportedBrowser(_)
                | Self::BrowserCookiesUnavailable
                | Self::BrowserCookies(_)
                | Self::InvalidPoToken(_)
        )
    }
}

type BoxError = Box<dyn std::error::Error + Send>;

fn boxed(error: impl std::error::Error + Send + 'static) -> BoxError {
    Box::new(error)
}

/// The current Unix time in seconds (`switchy_time`).
fn unix_now() -> u64 {
    switchy_time::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Parses `contents` as a jar that signs in to `YouTube` at `now`.
fn signed_in_jar(contents: &str, now: u64) -> Result<CookieJar, YoutubeAuthError> {
    let jar = CookieJar::parse(contents)?;
    if !jar.is_signed_in(now) {
        return Err(YoutubeAuthError::NotSignedIn);
    }
    Ok(jar)
}

/// What every profile's [`YoutubeAuth`] shares: the server's secret key, the
/// config file's settings, the OAuth client, and the browser cookie exporter.
#[derive(Clone)]
pub struct AuthOptions {
    key: Option<SecretKey>,
    file_layer: Option<YoutubeConfigLayer>,
    oauth: OAuthClient,
    exporter: Option<Arc<dyn BrowserCookieExporter>>,
    profile: Option<String>,
    listeners: HealthListeners,
    cookie_save_delay: Duration,
}

impl std::fmt::Debug for AuthOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthOptions")
            .field("key", &self.key)
            .field("file_layer", &self.file_layer)
            .field("oauth", &self.oauth)
            .field("exporter", &self.exporter.is_some())
            .field("profile", &self.profile)
            .field("listeners", &self.listeners)
            .field("cookie_save_delay", &self.cookie_save_delay)
            .finish()
    }
}

impl AuthOptions {
    /// Options with `oauth` as the device flow's client, no secret key, no
    /// config-file settings, no way to read browser cookies, no profile name,
    /// and rotated cookies saved [`COOKIE_SAVE_DELAY`] after they change.
    #[must_use]
    pub fn new(oauth: OAuthClient) -> Self {
        Self {
            key: None,
            file_layer: None,
            oauth,
            exporter: None,
            profile: None,
            listeners: HealthListeners::default(),
            cookie_save_delay: COOKIE_SAVE_DELAY,
        }
    }

    /// The sign-in is `profile`'s (health events name it).
    #[must_use]
    pub fn with_profile(mut self, profile: impl Into<String>) -> Self {
        self.profile = Some(profile.into());
        self
    }

    /// Saves rotated cookies `delay` after they change (changes meanwhile
    /// are saved with them).
    #[must_use]
    pub const fn with_cookie_save_delay(mut self, delay: Duration) -> Self {
        self.cookie_save_delay = delay;
        self
    }

    /// Tells `listener` each change of a sign-in's health. Every sign-in made
    /// with these options (or clones of them) tells it, including ones made
    /// already.
    pub fn add_health_listener(&self, listener: HealthListener) {
        self.listeners.add(listener);
    }

    /// The profile the sign-in is for, when named.
    #[must_use]
    pub fn profile(&self) -> Option<&str> {
        self.profile.as_deref()
    }

    /// Encrypts stored credentials with `key`.
    #[must_use]
    pub const fn with_secret_key(mut self, key: Option<SecretKey>) -> Self {
        self.key = key;
        self
    }

    /// The config file's `services.youtube` settings, the lowest layer.
    #[must_use]
    pub fn with_file_layer(mut self, layer: Option<YoutubeConfigLayer>) -> Self {
        self.file_layer = layer;
        self
    }

    /// Reads browser cookies with `exporter`.
    #[must_use]
    pub fn with_browser_exporter(mut self, exporter: Arc<dyn BrowserCookieExporter>) -> Self {
        self.exporter = Some(exporter);
        self
    }

    /// The device flow's client (the phone sign-in).
    #[must_use]
    pub const fn oauth(&self) -> &OAuthClient {
        &self.oauth
    }

    /// The secret key, if the server has one.
    #[must_use]
    pub const fn secret_key(&self) -> Option<&SecretKey> {
        self.key.as_ref()
    }

    /// The config file's settings.
    #[must_use]
    pub const fn file_layer(&self) -> Option<&YoutubeConfigLayer> {
        self.file_layer.as_ref()
    }
}

/// A browser jar and when it was exported.
struct ExportedJar {
    browser: BrowserCookies,
    jar: CookieJar,
    had_login_info: bool,
    exported_at: u64,
}

struct Inner {
    db: LibraryDatabase,
    options: AuthOptions,
    mode: RwLock<AuthMode>,
    secret: ApiAuth,
    poll: ApiAuth,
    none: ApiAuth,
    refresh_lock: switchy_async::sync::Mutex<()>,
    sync_lock: switchy_async::sync::Mutex<()>,
    browser_jar: Mutex<Option<ExportedJar>>,
    live_jar: Mutex<Option<LiveJar>>,
    save_lock: switchy_async::sync::Mutex<()>,
    health: Mutex<AuthHealth>,
    health_lock: switchy_async::sync::Mutex<()>,
    session_epoch: AtomicU64,
    account_client: Mutex<Option<AccountClient>>,
    account: Mutex<Option<account::KnownAccount>>,
    device_failure: Mutex<Option<String>>,
}

/// One profile's `YouTube` sign-in. Cheap to clone: clones share the state.
#[derive(Clone)]
pub struct YoutubeAuth {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for YoutubeAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YoutubeAuth")
            .field("mode", &self.mode())
            .field("api_auth", self.api_auth())
            .finish_non_exhaustive()
    }
}

/// The provider the sign-in hooks act on, once it exists.
type InnerCell = Arc<OnceLock<Weak<Inner>>>;

fn upgrade(cell: &InnerCell) -> Result<YoutubeAuth, BoxError> {
    cell.get()
        .and_then(Weak::upgrade)
        .map(|inner| YoutubeAuth { inner })
        .ok_or_else(|| boxed(YoutubeAuthError::Gone))
}

/// The hooks every sign-in method shares: signing out.
fn with_logout(
    builder: moosicbox_api_auth::ApiAuthBuilder,
    cell: &InnerCell,
) -> moosicbox_api_auth::ApiAuthBuilder {
    let cell = cell.clone();
    builder.with_logout(move || {
        let cell = cell.clone();
        async move { upgrade(&cell)?.forget().await.map_err(boxed) }
    })
}

fn secret_api_auth(cell: &InnerCell) -> Result<ApiAuth, YoutubeAuthError> {
    let secret = SecretAuth::builder()
        .with_instructions(COOKIES_INSTRUCTIONS)
        .with_field(
            SecretField::new(COOKIES_FIELD, "cookies.txt")
                .multiline()
                .with_description(
                    "The Netscape cookies.txt file of a youtube.com tab you are signed in on",
                )
                .with_placeholder("# Netscape HTTP Cookie File"),
        )
        .with_handler({
            let cell = cell.clone();
            move |values: BTreeMap<String, String>| {
                let cell = cell.clone();
                async move {
                    let auth = upgrade(&cell)?;
                    let contents = values.get(COOKIES_FIELD).cloned().unwrap_or_default();
                    auth.save_cookies(&contents).await.map_err(boxed)?;
                    Ok(true)
                }
            }
        })
        .build()?;

    let builder = ApiAuth::builder()
        .with_auth(secret)
        .with_validate_credentials({
            let cell = cell.clone();
            move || {
                let cell = cell.clone();
                async move { upgrade(&cell)?.cookies_signed_in().await.map_err(boxed) }
            }
        });
    Ok(with_logout(builder, cell).build())
}

fn poll_api_auth(cell: &InnerCell) -> ApiAuth {
    let poll = PollAuth::new()
        .with_timeout(OAUTH_SIGN_IN_TIMEOUT)
        .with_interval(OAUTH_POLL_INTERVAL)
        .with_start({
            let cell = cell.clone();
            move |_| {
                let cell = cell.clone();
                async move {
                    let auth = upgrade(&cell)?;
                    let code = auth
                        .inner
                        .options
                        .oauth
                        .device_code()
                        .await
                        .map_err(boxed)?;
                    log::info!(
                        "YouTube sign-in: enter {} at {}",
                        code.user_code,
                        code.verification_url
                    );
                    // The URL carries the code (`?user_code=`): a QR code of
                    // it opens the approval with the code filled in
                    Ok(DeviceAuthorization {
                        url: code.verification_url_complete(),
                        device_code: code.device_code,
                        needs_pasted_url: false,
                    })
                }
            }
        })
        .with_check({
            let cell = cell.clone();
            move |device_code| {
                let cell = cell.clone();
                async move {
                    upgrade(&cell)?
                        .check_device_code(&device_code)
                        .await
                        .map_err(boxed)
                }
            }
        });

    let builder = ApiAuth::builder()
        .with_auth(poll)
        .with_validate_credentials({
            let cell = cell.clone();
            move || {
                let cell = cell.clone();
                async move {
                    let auth = upgrade(&cell)?;
                    if auth.mode() != AuthMode::OAuth {
                        return Ok(false);
                    }
                    Ok(auth.access_token().await.map_err(boxed)?.is_some())
                }
            }
        });
    with_logout(builder, cell).build()
}

fn none_api_auth(cell: &InnerCell) -> ApiAuth {
    let builder = ApiAuth::builder()
        .without_auth()
        .with_validate_credentials({
            let cell = cell.clone();
            move || {
                let cell = cell.clone();
                async move {
                    let auth = upgrade(&cell)?;
                    let config = auth.config().await.map_err(boxed)?;
                    match config.active_cookies() {
                        Some(CookieSource::Browser { browser }) => Ok(auth
                            .browser_jar(browser, &config.ytdlp)
                            .await
                            .map_err(boxed)?
                            .is_signed_in(unix_now())),
                        _ => Ok(false),
                    }
                }
            }
        });
    with_logout(builder, cell).build()
}

impl YoutubeAuth {
    /// The sign-in of the profile in `db`, with the shared `options`. Stored
    /// plain credentials are encrypted if there is a key now. A stored
    /// setting that can't be read leaves the sign-in failed with the reason,
    /// rather than failing here.
    ///
    /// # Errors
    ///
    /// * [`YoutubeAuthError::Setup`] if the sign-in form can't be built
    pub async fn new(db: LibraryDatabase, options: AuthOptions) -> Result<Self, YoutubeAuthError> {
        let cell = InnerCell::default();
        let inner = Arc::new(Inner {
            db,
            options,
            mode: RwLock::new(AuthMode::Anonymous),
            secret: secret_api_auth(&cell)?,
            poll: poll_api_auth(&cell),
            none: none_api_auth(&cell),
            refresh_lock: switchy_async::sync::Mutex::new(()),
            sync_lock: switchy_async::sync::Mutex::new(()),
            browser_jar: Mutex::new(None),
            live_jar: Mutex::new(None),
            save_lock: switchy_async::sync::Mutex::new(()),
            health: Mutex::new(AuthHealth::Ok),
            health_lock: switchy_async::sync::Mutex::new(()),
            session_epoch: AtomicU64::new(0),
            account_client: Mutex::new(None),
            account: Mutex::new(None),
            device_failure: Mutex::new(None),
        });
        let _ = cell.set(Arc::downgrade(&inner));
        let auth = Self { inner };

        if let Some(key) = auth.key()
            && let Err(e) = seal_youtube_credentials(&auth.inner.db, key).await
        {
            log::warn!("Couldn't encrypt the stored YouTube credentials: {e}");
        }
        // A sign-in that needed reconnecting still does after a restart, and
        // the client that took its token still does.
        if let Ok(row) = auth.row().await {
            *auth
                .inner
                .health
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = row.auth_health;
            *auth
                .inner
                .account_client
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = row.account_client;
        }
        if let Err(e) = auth.refresh().await {
            log::warn!("Couldn't read the YouTube sign-in: {e}");
        }

        Ok(auth)
    }

    fn key(&self) -> Option<&SecretKey> {
        self.inner.options.key.as_ref()
    }

    /// The profile's database.
    #[must_use]
    pub fn db(&self) -> &LibraryDatabase {
        &self.inner.db
    }

    /// The shared options.
    #[must_use]
    pub fn options(&self) -> &AuthOptions {
        &self.inner.options
    }

    /// Held while the profile's account library syncs, so the routes' and
    /// the provider's syncs run one at a time.
    #[must_use]
    pub fn sync_lock(&self) -> &switchy_async::sync::Mutex<()> {
        &self.inner.sync_lock
    }

    /// The profile's stored settings, OAuth tokens, `visitorData`, and last
    /// sync time (empty when nothing is stored).
    ///
    /// # Errors
    ///
    /// * If the stored settings can't be read (or a sealed credential
    ///   opened)
    pub async fn stored(&self) -> Result<YoutubeConfigRow, YoutubeAuthError> {
        self.row().await
    }

    /// Replaces the profile's stored settings with `settings` once the
    /// merged settings are valid, keeping the sign-in (the cookies are
    /// sealed with the key). Answers the effective settings.
    ///
    /// # Errors
    ///
    /// * [`YoutubeAuthError::InvalidConfig`] if the merged settings would be
    ///   invalid, in which case nothing is saved
    /// * If the settings can't be saved
    pub async fn save_settings(
        &self,
        settings: YoutubeConfigLayer,
    ) -> Result<YoutubeConfig, YoutubeAuthError> {
        let before = self.config().await.ok();
        let after = self.resolve(settings.clone())?;
        save_youtube_settings(&self.inner.db, self.key(), &settings).await?;
        let signs_in_anew = before.is_none_or(|before| {
            before.auth_mode != after.auth_mode || before.cookies != after.cookies
        });
        if signs_in_anew {
            self.signed_in_anew().await;
        }
        self.refresh().await?;
        self.config().await
    }

    /// The auth mode in effect.
    #[must_use]
    pub fn mode(&self) -> AuthMode {
        *self
            .inner
            .mode
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn set_mode_cache(&self, mode: AuthMode) {
        *self
            .inner
            .mode
            .write()
            .unwrap_or_else(PoisonError::into_inner) = mode;
    }

    /// The [`ApiAuth`] for the auth mode in effect: the cookies form while
    /// anonymous or in cookies mode, the device flow for OAuth, and none for
    /// browser cookies.
    #[must_use]
    pub fn api_auth(&self) -> &ApiAuth {
        self.api_auth_for(self.mode().sign_in_method())
    }

    /// The [`ApiAuth`] of a sign-in method.
    #[must_use]
    pub fn api_auth_for(&self, method: SignInMethod) -> &ApiAuth {
        match method {
            SignInMethod::Secret => &self.inner.secret,
            SignInMethod::Poll => &self.inner.poll,
            SignInMethod::None => &self.inner.none,
        }
    }

    async fn row(&self) -> Result<YoutubeConfigRow, YoutubeAuthError> {
        Ok(get_youtube_config(&self.inner.db, self.key())
            .await?
            .unwrap_or_default())
    }

    fn resolve(&self, stored: YoutubeConfigLayer) -> Result<YoutubeConfig, YoutubeAuthError> {
        Ok(resolve_config(
            self.inner.options.file_layer.clone(),
            env_layer()?,
            Some(stored),
        )?)
    }

    /// The profile's effective settings.
    ///
    /// # Errors
    ///
    /// * If the stored settings can't be read
    /// * If the merged settings are invalid
    pub async fn config(&self) -> Result<YoutubeConfig, YoutubeAuthError> {
        let row = self.row().await?;
        self.resolve(row.settings)
    }

    /// How requests are authenticated now, whether the sign-in still works
    /// ([`Self::health`]), and the phone sign-in in progress
    /// ([`Self::device_sign_in`]), without secrets. The account isn't
    /// looked up here ([`Self::account`]).
    ///
    /// # Errors
    ///
    /// * If the stored settings can't be read
    /// * If the merged settings are invalid
    pub async fn status(&self) -> Result<AuthStatus, YoutubeAuthError> {
        let row = self.row().await?;
        let oauth = row.oauth.clone();
        let config = self.resolve(row.settings)?;
        let account_client = (config.auth_mode == AuthMode::OAuth)
            .then(|| self.known_account_client())
            .flatten();
        Ok(
            AuthStatus::new(&config, oauth.as_ref(), unix_now(), self.key().is_some())
                .with_health(self.health())
                .with_account_client(account_client)
                .with_device_sign_in(self.device_sign_in()),
        )
    }

    /// Re-reads the profile's settings: the auth mode in effect and each
    /// sign-in method's state. Answers the mode.
    ///
    /// A failure leaves the cookies form's and the device flow's sign-ins
    /// failed with the reason (cookies that can't be decrypted, a cookie
    /// file that can't be read).
    ///
    /// # Errors
    ///
    /// * If the stored settings can't be read
    /// * If the merged settings are invalid
    pub async fn refresh(&self) -> Result<AuthMode, YoutubeAuthError> {
        let result = self.refresh_states().await;
        if let Err(e) = &result {
            self.set_mode_cache(AuthMode::Anonymous);
            // Whichever form the profile shows says why
            for api_auth in [&self.inner.secret, &self.inner.poll] {
                api_auth.set_state(AuthState::Failed {
                    message: e.to_string(),
                });
            }
        }
        result
    }

    async fn refresh_states(&self) -> Result<AuthMode, YoutubeAuthError> {
        let row = self.row().await?;
        let oauth = row.oauth.clone();
        let stored_cookies = row.settings.cookies.clone();
        let config = self.resolve(row.settings)?;
        let mode = config.auth_mode;
        self.set_mode_cache(mode);
        let now = unix_now();
        if mode == AuthMode::Anonymous {
            // Nothing to reconnect
            self.healthy().await;
        }

        let secret_state = match (mode, config.active_cookies()) {
            (AuthMode::Cookies, Some(source)) => {
                match self.jar_of(source, &config, stored_cookies.as_ref()).await {
                    Ok(jar) if jar.is_signed_in(now) => AuthState::Authenticated,
                    Ok(_) => AuthState::Failed {
                        message: YoutubeAuthError::NotSignedIn.to_string(),
                    },
                    Err(e) => AuthState::Failed {
                        message: e.to_string(),
                    },
                }
            }
            _ => AuthState::NotConfigured,
        };
        self.inner.secret.set_state(secret_state);

        // The device flow is also how any profile signs in by phone: only
        // OAuth mode's tokens sign it in (stale ones from before don't). A
        // phone sign-in waiting for approval keeps waiting.
        if !matches!(
            self.inner.poll.state(),
            AuthState::AwaitingAuthorization { .. }
        ) {
            self.inner.poll.set_state(match &oauth {
                _ if mode != AuthMode::OAuth => AuthState::NotConfigured,
                Some(tokens) if !tokens.is_expired(now, 0) || tokens.refresh_token.is_some() => {
                    AuthState::Authenticated
                }
                Some(_) => AuthState::Expired,
                None => AuthState::NotConfigured,
            });
        }

        self.inner
            .none
            .set_state(if mode == AuthMode::BrowserCookies {
                AuthState::Authenticated
            } else {
                AuthState::NotConfigured
            });

        Ok(mode)
    }

    /// Whether the active cookies sign in (the cookies form's credential
    /// check).
    async fn cookies_signed_in(&self) -> Result<bool, YoutubeAuthError> {
        let row = self.row().await?;
        let stored_cookies = row.settings.cookies.clone();
        let config = self.resolve(row.settings)?;
        if config.auth_mode != AuthMode::Cookies {
            return Ok(false);
        }
        match config.active_cookies() {
            Some(source) => Ok(self
                .jar_of(source, &config, stored_cookies.as_ref())
                .await?
                .is_signed_in(unix_now())),
            None => Ok(false),
        }
    }

    /// Checks and stores a pasted jar as the profile's cookies, in cookies
    /// mode (what the form's handler does).
    async fn save_cookies(&self, contents: &str) -> Result<(), YoutubeAuthError> {
        signed_in_jar(contents, unix_now())?;
        let row = self.row().await.unwrap_or_default();
        let source = CookieSource::Netscape {
            contents: contents.to_string(),
        };
        self.resolve(YoutubeConfigLayer {
            auth_mode: Some(AuthMode::Cookies),
            cookies: Some(source.clone()),
            ..row.settings
        })?;
        save_youtube_cookies(
            &self.inner.db,
            self.key(),
            Some(AuthMode::Cookies),
            Some(&source),
        )
        .await?;
        self.forget_browser_jar();
        self.set_mode_cache(AuthMode::Cookies);
        self.signed_in_anew().await;
        log::info!("Signed in to YouTube with a cookie jar");
        Ok(())
    }

    /// Signs in with an uploaded (or pasted) Netscape `cookies.txt` jar: it
    /// must have `YouTube` sign-in cookies. It is stored (encrypted when there
    /// is a key) and the profile switches to cookies mode.
    ///
    /// # Errors
    ///
    /// * [`YoutubeAuthError::InvalidCookies`] if the jar doesn't parse
    /// * [`YoutubeAuthError::NotSignedIn`] if it has no `SAPISID` cookie
    /// * [`YoutubeAuthError::InvalidConfig`] if the settings would be invalid
    /// * If it can't be saved
    pub async fn submit_cookies(&self, contents: &str) -> Result<AuthStatus, YoutubeAuthError> {
        self.save_cookies(contents).await?;
        self.refresh().await?;
        self.status().await
    }

    /// Reads cookies from a local browser profile with yt-dlp: checks the
    /// browser and keyring against yt-dlp's, reads the cookies once (they
    /// must sign in to `YouTube`), then stores the profile and switches to
    /// browser cookies mode. Only a server on the browser's machine should
    /// offer this (the `/youtube` endpoint checks the request is local).
    ///
    /// # Errors
    ///
    /// * [`YoutubeAuthError::UnsupportedBrowser`] if yt-dlp doesn't support the
    ///   browser or keyring
    /// * [`YoutubeAuthError::BrowserCookiesUnavailable`] if this server has no
    ///   way to read browser cookies
    /// * [`YoutubeAuthError::BrowserCookies`] if the cookies can't be read
    /// * [`YoutubeAuthError::NotSignedIn`] if they don't sign in to `YouTube`
    /// * If the settings would be invalid, or can't be saved
    pub async fn set_browser_cookies(
        &self,
        browser: BrowserCookies,
    ) -> Result<AuthStatus, YoutubeAuthError> {
        browser.check_supported()?;
        let row = self.row().await?;
        let source = CookieSource::Browser {
            browser: browser.clone(),
        };
        let config = self.resolve(YoutubeConfigLayer {
            auth_mode: Some(AuthMode::BrowserCookies),
            cookies: Some(source.clone()),
            ..row.settings
        })?;

        self.forget_browser_jar();
        let jar = self.browser_jar(&browser, &config.ytdlp).await?;
        if !jar.is_signed_in(unix_now()) {
            return Err(YoutubeAuthError::NotSignedIn);
        }

        save_youtube_cookies(
            &self.inner.db,
            self.key(),
            Some(AuthMode::BrowserCookies),
            Some(&source),
        )
        .await?;
        // The jar just exported stays: it signs in
        self.signed_in_anew().await;
        log::info!("Signed in to YouTube with cookies from {browser}");
        self.refresh().await?;
        self.status().await
    }

    /// Sets (or, with `None`, clears) the profile's auth mode. Cookies modes
    /// need their cookies to be configured already; OAuth needs signing in
    /// afterwards (its `ApiAuth` becomes the device flow). The sign-in's
    /// health starts over.
    ///
    /// # Errors
    ///
    /// * [`YoutubeAuthError::InvalidConfig`] if the mode's cookies aren't
    ///   configured
    /// * If the stored settings can't be read or saved
    pub async fn set_mode(&self, mode: Option<AuthMode>) -> Result<AuthStatus, YoutubeAuthError> {
        let row = self.row().await?;
        self.resolve(YoutubeConfigLayer {
            auth_mode: mode,
            ..row.settings
        })?;
        save_youtube_auth_mode(&self.inner.db, mode).await?;
        self.signed_in_anew().await;
        let mode = self.refresh().await?;
        log::debug!("YouTube auth mode is now {mode}");
        self.status().await
    }

    /// Sets (or, with `None`, clears) the profile's PO-token setting, after
    /// checking yt-dlp can take it.
    ///
    /// # Errors
    ///
    /// * [`YoutubeAuthError::InvalidPoToken`] if yt-dlp can't take it
    /// * If the stored settings can't be read or saved
    pub async fn set_po_token(
        &self,
        po_token: Option<PoTokenConfig>,
    ) -> Result<AuthStatus, YoutubeAuthError> {
        if let Some(po_token) = &po_token {
            po_token.check()?;
        }
        let row = self.row().await?;
        self.resolve(YoutubeConfigLayer {
            po_token: po_token.clone(),
            ..row.settings
        })?;
        save_youtube_po_token(&self.inner.db, po_token.as_ref()).await?;
        self.status().await
    }

    /// Clears the stored auth mode, cookies, and OAuth tokens, and re-reads
    /// the settings (what every sign-in method's logout does).
    async fn forget(&self) -> Result<(), YoutubeAuthError> {
        clear_youtube_credentials(&self.inner.db).await?;
        // What the account synced stays in the library; another account's
        // sync must not take it out.
        clear_youtube_synced_ids(&self.inner.db).await?;
        self.forget_browser_jar();
        self.signed_in_anew().await;
        log::info!("Signed out of YouTube");
        self.refresh().await?;
        Ok(())
    }

    /// Signs out: clears the profile's auth mode, cookies, and OAuth tokens
    /// (other settings stay), and forgets what account syncs brought into
    /// the library, which stays there. Cookies the config file or the
    /// environment set still apply.
    ///
    /// # Errors
    ///
    /// * If the credentials can't be cleared
    pub async fn logout(&self) -> Result<AuthStatus, YoutubeAuthError> {
        self.forget().await?;
        self.status().await
    }

    /// Checks once whether the user approved the OAuth sign-in with
    /// `device_code`; when they have, stores the tokens and switches to OAuth
    /// mode.
    async fn check_device_code(&self, device_code: &str) -> Result<bool, YoutubeAuthError> {
        match self.inner.options.oauth.poll_token(device_code).await {
            Ok(response) => {
                let tokens = response.into_tokens(unix_now(), None);
                save_youtube_oauth_tokens(&self.inner.db, self.key(), Some(&tokens)).await?;
                save_youtube_auth_mode(&self.inner.db, Some(AuthMode::OAuth)).await?;
                self.set_mode_cache(AuthMode::OAuth);
                self.signed_in_anew().await;
                log::info!("Signed in to YouTube with OAuth");
                Ok(true)
            }
            Err(OAuthError::Token(error))
                if matches!(
                    error.kind(),
                    TokenErrorKind::Pending | TokenErrorKind::SlowDown
                ) =>
            {
                log::trace!("YouTube OAuth sign-in pending: {error}");
                Ok(false)
            }
            Err(error) => {
                // Denied, expired, or refused: the phone sign-in says why
                self.set_device_failure(Some(error.to_string()));
                Err(error.into())
            }
        }
    }

    /// The OAuth access token, refreshed when it is about to expire. `None`
    /// without tokens, or when they expired without a refresh token or the
    /// refresh token was revoked (the device flow's sign-in is then
    /// [`AuthState::Expired`] and needs reconnecting; revoked tokens are
    /// forgotten).
    ///
    /// # Errors
    ///
    /// * If the stored tokens can't be read or the new ones saved
    /// * If refreshing fails for another reason than a revoked token
    pub async fn access_token(&self) -> Result<Option<String>, YoutubeAuthError> {
        let Some(tokens) = self.row().await?.oauth else {
            return Ok(None);
        };
        if !tokens.is_expired(unix_now(), TOKEN_REFRESH_MARGIN_SECS) {
            return Ok(Some(tokens.access_token));
        }

        // One refresh at a time; the others use its token
        let _refreshing = self.inner.refresh_lock.lock().await;
        let Some(tokens) = self.row().await?.oauth else {
            return Ok(None);
        };
        let now = unix_now();
        if !tokens.is_expired(now, TOKEN_REFRESH_MARGIN_SECS) {
            return Ok(Some(tokens.access_token));
        }
        let Some(refresh_token) = tokens.refresh_token else {
            self.inner.poll.set_state(AuthState::Expired);
            self.oauth_broken(ReconnectReason::TokenExpired).await;
            return Ok(None);
        };

        match self.inner.options.oauth.refresh(&refresh_token).await {
            Ok(response) => {
                let tokens = response.into_tokens(now, Some(refresh_token));
                save_youtube_oauth_tokens(&self.inner.db, self.key(), Some(&tokens)).await?;
                log::debug!("Refreshed the YouTube OAuth access token");
                // Renewed after a refusal: signed in again
                if self.mode() == AuthMode::OAuth {
                    self.inner.poll.set_state(AuthState::Authenticated);
                }
                Ok(Some(tokens.access_token))
            }
            Err(OAuthError::Token(error)) if error.kind() == TokenErrorKind::InvalidGrant => {
                // Useless now: forget them rather than retrying each request
                log::warn!("YouTube revoked the OAuth sign-in: {error}");
                save_youtube_oauth_tokens(&self.inner.db, self.key(), None).await?;
                self.inner.poll.set_state(AuthState::Expired);
                self.oauth_broken(ReconnectReason::TokenRevoked).await;
                Ok(None)
            }
            // Google refused (another OAuth error, or a client error status,
            // such as a blocked client): the tokens stay, in case it was
            // passing, but requests go out without them until it renews. A
            // timeout or rate limit (`408`, `429`) refuses nothing.
            Err(
                error @ (OAuthError::Token(_)
                | OAuthError::Status {
                    status: 400..=407 | 409..=428 | 430..=499,
                }),
            ) => {
                log::warn!("YouTube refused to renew the OAuth sign-in: {error}");
                self.inner.poll.set_state(AuthState::Expired);
                self.oauth_broken(ReconnectReason::TokenRefreshRejected)
                    .await;
                Ok(None)
            }
            // Couldn't ask (no connection, a server error): nothing is known
            Err(error) => Err(error.into()),
        }
    }

    /// The client the OAuth token's account requests worked through, once
    /// one has.
    fn known_account_client(&self) -> Option<AccountClient> {
        *self
            .inner
            .account_client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Remembers (and stores) the client the OAuth token's account requests
    /// work through, or forgets it with `None`.
    pub(super) async fn remember_account_client(&self, client: Option<AccountClient>) {
        let changed = {
            let mut known = self
                .inner
                .account_client
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let changed = *known != client;
            *known = client;
            changed
        };
        if !changed {
            return;
        }
        if let Some(client) = client {
            log::info!("YouTube account requests go through the {client} client");
        }
        if let Err(e) = save_youtube_account_client(&self.inner.db, client).await {
            log::warn!("Couldn't store the YouTube account client: {e}");
        }
    }

    /// Notes that the OAuth sign-in stopped working, when it is the one in
    /// effect (stale tokens don't break a cookie sign-in).
    async fn oauth_broken(&self, reason: ReconnectReason) {
        if self.mode() == AuthMode::OAuth {
            self.broken(reason).await;
        }
    }

    /// The jar a cookie source gives: a browser's (exported by yt-dlp,
    /// reused for [`BROWSER_JAR_LIFETIME`]), or a pasted jar's or a cookie
    /// file's live jar ([`Self::source_jar`]). Its cookies rotated since are
    /// merged in.
    async fn jar_of(
        &self,
        source: &CookieSource,
        config: &YoutubeConfig,
        stored: Option<&CookieSource>,
    ) -> Result<CookieJar, YoutubeAuthError> {
        match source {
            CookieSource::Browser { browser } => {
                let jar = self.browser_jar(browser, &config.ytdlp).await?;
                self.check_jar(&jar, jar.has_cookie(LOGIN_INFO, CookieJar::YOUTUBE_HOST))
                    .await;
                Ok(jar)
            }
            CookieSource::Netscape { .. } | CookieSource::File { .. } => {
                self.source_jar(source, stored).await
            }
        }
    }

    /// The live jar of a pasted jar or a cookie file (a file is read now).
    /// `stored` is the profile database's cookie source: a pasted jar that
    /// is it is saved back there when its cookies rotate; one from the config
    /// file or the environment is kept current in memory. A browser source
    /// gives an empty jar here ([`Self::jar_of`] exports it).
    async fn source_jar(
        &self,
        source: &CookieSource,
        stored: Option<&CookieSource>,
    ) -> Result<CookieJar, YoutubeAuthError> {
        match source {
            CookieSource::Netscape { contents } => {
                let origin = if stored == Some(source) {
                    JarOrigin::Stored
                } else {
                    JarOrigin::Config
                };
                self.live_jar(origin, contents.clone()).await
            }
            CookieSource::File { path } => {
                let contents = std::fs::read_to_string(path).map_err(|source| {
                    YoutubeAuthError::CookieFile {
                        path: path.display().to_string(),
                        source,
                    }
                })?;
                self.live_jar(JarOrigin::File(path.clone()), contents).await
            }
            CookieSource::Browser { .. } => Ok(CookieJar::from_cookies(vec![])),
        }
    }

    fn forget_browser_jar(&self) {
        self.inner
            .browser_jar
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
    }

    async fn browser_jar(
        &self,
        browser: &BrowserCookies,
        provisioning: &YtDlpProvisioning,
    ) -> Result<CookieJar, YoutubeAuthError> {
        let now = unix_now();
        if let Some(exported) = &*self
            .inner
            .browser_jar
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            && exported.browser == *browser
            && now.saturating_sub(exported.exported_at) < BROWSER_JAR_LIFETIME.as_secs()
        {
            return Ok(exported.jar.clone());
        }

        let exporter = self
            .inner
            .options
            .exporter
            .as_ref()
            .ok_or(YoutubeAuthError::BrowserCookiesUnavailable)?;
        let contents = exporter
            .export(browser, provisioning)
            .await
            .map_err(YoutubeAuthError::BrowserCookies)?;
        let jar = CookieJar::parse(&contents)?;
        *self
            .inner
            .browser_jar
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(ExportedJar {
            browser: browser.clone(),
            had_login_info: jar.has_cookie(LOGIN_INFO, CookieJar::YOUTUBE_HOST),
            jar: jar.clone(),
            exported_at: now,
        });
        Ok(jar)
    }

    /// The credentials `InnerTube` requests carry in the auth mode in effect:
    /// none while anonymous, the cookie jar in the cookies modes (with the
    /// cookies rotated since it was read), and the (refreshed) access token
    /// for OAuth (none without a working token, which needs reconnecting).
    ///
    /// # Errors
    ///
    /// * If the stored settings can't be read
    /// * If the cookie jar can't be read or parsed
    /// * If the OAuth token can't be refreshed
    pub async fn innertube_credentials(&self) -> Result<Credentials, YoutubeAuthError> {
        let row = self.row().await?;
        let stored_cookies = row.settings.cookies.clone();
        let config = self.resolve(row.settings)?;
        Ok(match config.auth_mode {
            AuthMode::Anonymous => Credentials::Anonymous,
            AuthMode::Cookies | AuthMode::BrowserCookies => match config.active_cookies() {
                Some(source) => Credentials::Cookies(
                    self.jar_of(source, &config, stored_cookies.as_ref())
                        .await?,
                ),
                None => Credentials::Anonymous,
            },
            AuthMode::OAuth => self
                .access_token()
                .await?
                .map_or(Credentials::Anonymous, Credentials::Bearer),
        })
    }
}

#[async_trait]
impl CredentialSource for YoutubeAuth {
    async fn credentials(&self) -> Result<Credentials, CredentialsError> {
        self.innertube_credentials()
            .await
            .map_err(|e| CredentialsError(e.to_string()))
    }

    async fn report(&self, report: ResponseReport) {
        self.hear(report).await;
    }

    async fn account_client(&self) -> Option<AccountClient> {
        self.known_account_client()
    }

    async fn account_client_works(&self, client: AccountClient) {
        if self.mode() == AuthMode::OAuth {
            self.remember_account_client(Some(client)).await;
        }
    }
}

/// Each profile's [`YoutubeAuth`], made on first use with shared
/// [`AuthOptions`]. The `/youtube` endpoints and the provider share it, so a
/// sign-in through either is seen by both.
#[derive(Debug, Clone)]
pub struct YoutubeAuths {
    options: AuthOptions,
    profiles: Arc<switchy_async::sync::Mutex<BTreeMap<String, YoutubeAuth>>>,
}

impl YoutubeAuths {
    /// A registry whose sign-ins use `options`.
    #[must_use]
    pub fn new(options: AuthOptions) -> Self {
        Self {
            options,
            profiles: Arc::default(),
        }
    }

    /// The shared options.
    #[must_use]
    pub const fn options(&self) -> &AuthOptions {
        &self.options
    }

    /// The sign-in of `profile`, whose database is `db`, made if it is new.
    ///
    /// # Errors
    ///
    /// * If a new sign-in can't be made (see [`YoutubeAuth::new`])
    pub async fn get(
        &self,
        profile: &str,
        db: &LibraryDatabase,
    ) -> Result<YoutubeAuth, YoutubeAuthError> {
        let mut profiles = self.profiles.lock().await;
        if let Some(auth) = profiles.get(profile) {
            return Ok(auth.clone());
        }
        let auth = YoutubeAuth::new(db.clone(), self.options.clone().with_profile(profile)).await?;
        profiles.insert(profile.to_string(), auth.clone());
        drop(profiles);
        Ok(auth)
    }

    /// Tells `listener` each change of any profile's sign-in health.
    pub fn add_health_listener(&self, listener: HealthListener) {
        self.options.add_health_listener(listener);
    }

    /// Makes `profile`'s sign-in, whose database is `db`, replacing one made
    /// earlier. `file_layer` is the profile's own config-file settings: they
    /// go over the shared options' config-file settings, field by field
    /// (the environment and the profile database still win over both).
    ///
    /// # Errors
    ///
    /// * If the sign-in can't be made (see [`YoutubeAuth::new`])
    pub async fn open(
        &self,
        profile: &str,
        db: &LibraryDatabase,
        file_layer: Option<YoutubeConfigLayer>,
    ) -> Result<YoutubeAuth, YoutubeAuthError> {
        let options = file_layer
            .map_or_else(
                || self.options.clone(),
                |layer| {
                    let shared = self.options.file_layer.clone().unwrap_or_default();
                    self.options
                        .clone()
                        .with_file_layer(Some(shared.merge(layer)))
                },
            )
            .with_profile(profile);
        let mut profiles = self.profiles.lock().await;
        let auth = YoutubeAuth::new(db.clone(), options).await?;
        profiles.insert(profile.to_string(), auth.clone());
        drop(profiles);
        Ok(auth)
    }

    /// Forgets `profile`'s sign-in (the profile was removed), saving the
    /// cookies it rotated first.
    pub async fn remove(&self, profile: &str) {
        let auth = self.profiles.lock().await.remove(profile);
        if let Some(auth) = auth
            && let Err(e) = auth.save_rotated_cookies().await
        {
            log::warn!("Couldn't save the rotated YouTube cookies of '{profile}': {e}");
        }
    }

    /// Saves every profile's rotated cookies now (the server is stopping).
    pub async fn save_rotated_cookies(&self) {
        let auths = self
            .profiles
            .lock()
            .await
            .iter()
            .map(|(profile, auth)| (profile.clone(), auth.clone()))
            .collect::<Vec<_>>();
        for (profile, auth) in auths {
            if let Err(e) = auth.save_rotated_cookies().await {
                log::warn!("Couldn't save the rotated YouTube cookies of '{profile}': {e}");
            }
        }
    }
}
