//! Finding the browsers on a machine that are signed in to `YouTube`
//! (feature `detect`).
//!
//! [`BrowserDetector::detect`] lists the browser profiles yt-dlp can read
//! ([`profiles`]: Firefox, the Chromium browsers, Safari), has yt-dlp
//! export each one's cookies, and classifies it ([`classify`]): signed in
//! when it has an unexpired youtube.com session (`SAPISID` and a
//! `__Secure-*PSID` cookie), signed out, or unreadable with the reason
//! (Chrome's app-bound encryption on Windows, a keyring without the key, a
//! locked database, no yt-dlp). A signed-in profile's cookies are then shown
//! to `YouTube`'s account menu, which names the account (or answers signed
//! out: the session was revoked).
//!
//! The server detects the browsers on its own machine
//! (`GET /youtube/auth/detected-browsers`, local requests only) and signs
//! in with one by reading it with yt-dlp each time
//! (`POST /youtube/auth/use-browser`). The desktop apps detect on the
//! user's machine instead and upload a profile's youtube.com cookies
//! ([`BrowserDetector::youtube_cookies`]) to the server's cookies
//! endpoint, so a remote server works too.
//!
//! Nothing here logs or returns a cookie value other than the jar
//! [`BrowserDetector::youtube_cookies`] is asked for.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use moosicbox_youtube_models::{
    auth::BrowserCookies,
    detect::{BrowserLogin, DetectedBrowser, SignedOutReason},
    innertube::YoutubeAccount,
    ytdlp::{ReleaseChannel, YtDlpProvisioning},
};
use thiserror::Error;

use crate::{
    extract::ytdlp::{
        YtDlpRunner,
        cookies::{
            BrowserCookiesError, BrowserExport, DEFAULT_EXPORT_TIMEOUT,
            export_browser_cookies_report,
        },
        provision::{ProvisionError, YtDlpProvisioner},
    },
    innertube::{InnerTubeClient, InnerTubeError, auth::CookieJar, transport::Transport},
};

pub mod classify;
pub mod profiles;

pub use classify::{Classified, classify, has_signed_in_session, youtube_cookies};
pub use profiles::{BrowserDirs, BrowserProfile, Platform, find_profiles};

/// How long asking `YouTube` whose account a browser is signed in to may
/// take.
pub const ACCOUNT_LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);

/// Exports a browser profile's cookies (yt-dlp's `--cookies-from-browser`,
/// [`YtDlpProfileExporter`]).
#[async_trait]
pub trait ProfileExporter: Send + Sync {
    /// The cookies of `browser`, read with the yt-dlp `provisioning` gives,
    /// and what yt-dlp noticed on the way.
    ///
    /// # Errors
    ///
    /// * If yt-dlp can't run or can't read the browser; never carries a
    ///   cookie
    async fn export(
        &self,
        browser: &BrowserCookies,
        provisioning: &YtDlpProvisioning,
    ) -> Result<BrowserExport, BrowserCookiesError>;
}

/// Exports browser cookies with the yt-dlp a [`YtDlpProvisioner`] provides.
#[derive(Debug, Clone)]
pub struct YtDlpProfileExporter {
    provisioner: Arc<YtDlpProvisioner>,
    timeout: Duration,
}

impl YtDlpProfileExporter {
    /// An exporter running the yt-dlp `provisioner` provides, for at most
    /// [`DEFAULT_EXPORT_TIMEOUT`] a profile.
    #[must_use]
    pub const fn new(provisioner: Arc<YtDlpProvisioner>) -> Self {
        Self {
            provisioner,
            timeout: DEFAULT_EXPORT_TIMEOUT,
        }
    }

    /// This exporter with another timeout.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[async_trait]
impl ProfileExporter for YtDlpProfileExporter {
    async fn export(
        &self,
        browser: &BrowserCookies,
        provisioning: &YtDlpProvisioning,
    ) -> Result<BrowserExport, BrowserCookiesError> {
        let runner = self.provisioner.runner(provisioning);
        export_browser_cookies_report(&*runner, browser, self.timeout).await
    }
}

/// Asks `YouTube` whose account a cookie jar is signed in to
/// ([`InnerTubeAccountLookup`]).
#[async_trait]
pub trait AccountLookup: Send + Sync {
    /// The account `jar` is signed in to, or `None` when `YouTube` answers
    /// it signed out.
    ///
    /// # Errors
    ///
    /// * If `YouTube` can't be asked
    async fn account(&self, jar: CookieJar) -> Result<Option<YoutubeAccount>, InnerTubeError>;
}

/// Asks the `InnerTube` account menu (`account/account_menu`).
#[derive(Clone)]
pub struct InnerTubeAccountLookup {
    transport: Option<Arc<dyn Transport>>,
    base_url: Option<String>,
}

impl std::fmt::Debug for InnerTubeAccountLookup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InnerTubeAccountLookup")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl Default for InnerTubeAccountLookup {
    fn default() -> Self {
        Self::new()
    }
}

impl InnerTubeAccountLookup {
    /// A lookup over `switchy_http` against `YouTube`, each taking at most
    /// [`ACCOUNT_LOOKUP_TIMEOUT`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            transport: None,
            base_url: None,
        }
    }

    /// This lookup sending its requests through `transport`.
    #[must_use]
    pub fn with_transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transport = Some(transport);
        self
    }

    /// This lookup asking `InnerTube` at `base_url` (like
    /// `https://www.youtube.com/youtubei/v1`).
    #[must_use]
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }
}

#[async_trait]
impl AccountLookup for InnerTubeAccountLookup {
    async fn account(&self, jar: CookieJar) -> Result<Option<YoutubeAccount>, InnerTubeError> {
        let mut builder = InnerTubeClient::builder()
            .cookies(Some(jar))
            .timeout(ACCOUNT_LOOKUP_TIMEOUT);
        if let Some(transport) = &self.transport {
            builder = builder.transport(transport.clone());
        }
        if let Some(base_url) = &self.base_url {
            builder = builder.base_url(base_url.clone());
        }
        builder.build()?.account().await
    }
}

/// Why a browser's `YouTube` cookies couldn't be had for signing in.
#[derive(Debug, Error)]
pub enum DetectError {
    /// The browser's cookies couldn't be read
    #[error("{}: {message}", reason.message())]
    Unreadable {
        /// Why
        reason: moosicbox_youtube_models::detect::UnreadableReason,
        /// What went wrong
        message: String,
    },
    /// The browser isn't signed in to `YouTube`
    #[error("{} isn't signed in to YouTube: {}", browser, reason.message())]
    SignedOut {
        /// The browser profile
        browser: String,
        /// How that showed
        reason: SignedOutReason,
    },
}

/// Finds the browsers on this machine that are signed in to `YouTube`.
#[derive(Clone)]
pub struct BrowserDetector {
    dirs: Option<BrowserDirs>,
    exporter: Arc<dyn ProfileExporter>,
    accounts: Option<Arc<dyn AccountLookup>>,
}

impl std::fmt::Debug for BrowserDetector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserDetector")
            .field("dirs", &self.dirs)
            .field("asks_accounts", &self.accounts.is_some())
            .finish_non_exhaustive()
    }
}

/// The current Unix time in seconds (`switchy_time`).
fn unix_now() -> u64 {
    switchy_time::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

impl BrowserDetector {
    /// A detector over the current user's browsers ([`BrowserDirs::from_env`])
    /// exporting with `exporter` and asking `YouTube` whose accounts they
    /// are ([`InnerTubeAccountLookup`]).
    #[must_use]
    pub fn new(exporter: Arc<dyn ProfileExporter>) -> Self {
        Self {
            dirs: BrowserDirs::from_env(),
            exporter,
            accounts: Some(Arc::new(InnerTubeAccountLookup::new())),
        }
    }

    /// A detector over the current user's browsers that reads them with
    /// the yt-dlp `provisioner` provides.
    #[must_use]
    pub fn with_provisioner(provisioner: Arc<YtDlpProvisioner>) -> Self {
        Self::new(Arc::new(YtDlpProfileExporter::new(provisioner)))
    }

    /// This detector looking for browsers in `dirs` (`None`: nowhere).
    #[must_use]
    pub fn with_dirs(mut self, dirs: Option<BrowserDirs>) -> Self {
        self.dirs = dirs;
        self
    }

    /// This detector asking `accounts` whose accounts signed-in browsers
    /// are (`None`: it doesn't ask, and their accounts are unknown).
    #[must_use]
    pub fn with_account_lookup(mut self, accounts: Option<Arc<dyn AccountLookup>>) -> Self {
        self.accounts = accounts;
        self
    }

    /// The browser profiles yt-dlp can read here.
    #[must_use]
    pub fn profiles(&self) -> Vec<BrowserProfile> {
        self.dirs.as_ref().map(find_profiles).unwrap_or_default()
    }

    /// Every browser profile here and whether it is signed in to `YouTube`,
    /// read with the yt-dlp `provisioning` gives. The profiles are read at
    /// once.
    pub async fn detect(&self, provisioning: &YtDlpProvisioning) -> Vec<DetectedBrowser> {
        let profiles = self.profiles();
        log::debug!("detect: reading {} browser profile(s)", profiles.len());
        switchy_async::futures::future::join_all(
            profiles
                .iter()
                .map(|profile| self.detect_profile(profile, provisioning)),
        )
        .await
    }

    /// Whether `profile` is signed in to `YouTube`.
    async fn detect_profile(
        &self,
        profile: &BrowserProfile,
        provisioning: &YtDlpProvisioning,
    ) -> DetectedBrowser {
        let export = self.exporter.export(&profile.browser, provisioning).await;
        let login = match classify(profile, export, unix_now()).into_login() {
            Ok(login) => login,
            Err(jar) => self.signed_in(profile, jar).await,
        };
        log::debug!(
            "detect: {} is {}",
            profile.browser,
            match &login {
                BrowserLogin::SignedIn { .. } => "signed in",
                BrowserLogin::SignedOut { .. } => "signed out",
                BrowserLogin::Unreadable { .. } => "unreadable",
            }
        );
        DetectedBrowser {
            browser: profile.browser.clone(),
            browser_name: profile.browser_name.to_string(),
            profile_name: profile.profile_name.clone(),
            login,
        }
    }

    /// A signed-in profile's login: the account `YouTube` names, signed out
    /// when it answers so, or an unknown account when it can't be asked.
    async fn signed_in(&self, profile: &BrowserProfile, jar: CookieJar) -> BrowserLogin {
        let Some(accounts) = &self.accounts else {
            return BrowserLogin::SignedIn { account: None };
        };
        match accounts.account(jar).await {
            Ok(Some(account)) => BrowserLogin::SignedIn {
                account: (account != YoutubeAccount::default()).then_some(account),
            },
            Ok(None) => BrowserLogin::SignedOut {
                reason: SignedOutReason::Rejected,
            },
            Err(error) => {
                log::debug!(
                    "detect: couldn't ask YouTube whose account {} is: {error}",
                    profile.browser
                );
                BrowserLogin::SignedIn { account: None }
            }
        }
    }

    /// The youtube.com cookies of `browser` as a Netscape `cookies.txt`,
    /// read with the yt-dlp `provisioning` gives: what a desktop app uploads
    /// to sign a server in with the browser. Only youtube.com cookies are
    /// kept, and only a signed-in session is answered.
    ///
    /// # Errors
    ///
    /// * [`DetectError::Unreadable`] if the cookies can't be read
    /// * [`DetectError::SignedOut`] if they have no signed-in youtube.com
    ///   session
    pub async fn youtube_cookies(
        &self,
        browser: &BrowserCookies,
        provisioning: &YtDlpProvisioning,
    ) -> Result<String, DetectError> {
        let profile = self
            .profiles()
            .into_iter()
            .find(|profile| profile.browser == *browser)
            .unwrap_or_else(|| BrowserProfile {
                browser: browser.clone(),
                browser_name: "",
                profile_name: None,
                path: std::path::PathBuf::new(),
                app_bound_encryption: false,
            });
        let export = self.exporter.export(browser, provisioning).await;
        match classify(&profile, export, unix_now()) {
            Classified::SignedIn(jar) => Ok(jar.to_netscape()),
            Classified::SignedOut(reason) => Err(DetectError::SignedOut {
                browser: browser.to_string(),
                reason,
            }),
            Classified::Unreadable { reason, message } => {
                Err(DetectError::Unreadable { reason, message })
            }
        }
    }
}

/// The yt-dlp a desktop app reads browsers with.
///
/// That's `preferred` (usually [`YtDlpProvisioning::System`], `yt-dlp` on
/// the `PATH`) when it runs, else the managed stable release `provisioner`
/// installs (downloading it the first time; it isn't kept updated in the
/// background).
///
/// # Errors
///
/// * Whatever installing the managed release fails with
pub async fn local_provisioning(
    provisioner: &YtDlpProvisioner,
    preferred: YtDlpProvisioning,
) -> Result<YtDlpProvisioning, ProvisionError> {
    if runs(&*provisioner.runner(&preferred)).await {
        return Ok(preferred);
    }
    let managed = YtDlpProvisioning::Managed {
        channel: ReleaseChannel::Stable,
        auto_update: false,
        update_interval: moosicbox_youtube_models::ytdlp::DEFAULT_UPDATE_INTERVAL,
    };
    log::info!(
        "local_provisioning: {} doesn't run; using a managed yt-dlp",
        preferred.kind()
    );
    provisioner.apply(&managed).await?;
    Ok(managed)
}

/// Whether `runner`'s yt-dlp answers `--version`.
async fn runs(runner: &dyn YtDlpRunner) -> bool {
    runner
        .run(&["--version".into()], Duration::from_secs(30))
        .await
        .is_ok_and(|output| output.success())
}
