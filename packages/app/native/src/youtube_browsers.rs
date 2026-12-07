//! The browsers on this computer that are signed in to `YouTube` (feature
//! `youtube-detect`, desktop only).
//!
//! When the server is on another computer it can't read the browsers here,
//! so the app finds them itself ([`detect`]) and signs the server in by
//! uploading a browser's youtube.com cookies to its cookies endpoint
//! ([`youtube_cookies`]). The browsers are read with `yt-dlp` on the `PATH`,
//! or a managed yt-dlp downloaded into the app's data directory the first
//! time one is needed.
//!
//! Desktop shells and tests can set where the browsers are and which yt-dlp
//! reads them with [`set_local_browsers`].

use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
};

use moosicbox_youtube::{
    detect::{BrowserDetector, local_provisioning},
    extract::ytdlp::provision::YtDlpProvisioner,
};
use moosicbox_youtube_models::{
    auth::BrowserCookies, detect::DetectedBrowser, ytdlp::YtDlpProvisioning,
};

/// Reads the browsers on this computer.
pub struct LocalBrowsers {
    detector: BrowserDetector,
    provisioner: Arc<YtDlpProvisioner>,
    preferred: YtDlpProvisioning,
    /// The yt-dlp that reads them, once one is found (or installed)
    chosen: switchy_async::sync::Mutex<Option<YtDlpProvisioning>>,
}

impl std::fmt::Debug for LocalBrowsers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalBrowsers")
            .field("detector", &self.detector)
            .field("preferred", &self.preferred)
            .finish_non_exhaustive()
    }
}

impl LocalBrowsers {
    /// Browsers found by `detector`, read with the `preferred` yt-dlp when it
    /// runs, else a managed one `provisioner` installs.
    #[must_use]
    // The async mutex's `new` is `const` with some `switchy_async` backends
    // only
    #[allow(clippy::missing_const_for_fn)]
    pub fn new(
        detector: BrowserDetector,
        provisioner: Arc<YtDlpProvisioner>,
        preferred: YtDlpProvisioning,
    ) -> Self {
        Self {
            detector,
            provisioner,
            preferred,
            chosen: switchy_async::sync::Mutex::new(None),
        }
    }

    /// The current user's browsers, read with `yt-dlp` on the `PATH`, else a
    /// managed yt-dlp under `data_dir`.
    ///
    /// # Errors
    ///
    /// * If the managed yt-dlp's HTTP client can't be built
    pub fn for_data_dir(
        data_dir: PathBuf,
    ) -> Result<Self, moosicbox_youtube::extract::ytdlp::provision::ProvisionError> {
        let provisioner = Arc::new(YtDlpProvisioner::new(data_dir)?);
        Ok(Self::new(
            BrowserDetector::with_provisioner(provisioner.clone()),
            provisioner,
            YtDlpProvisioning::System,
        ))
    }

    /// The yt-dlp that reads the browsers: the one found before, else the
    /// preferred one when it runs, else a managed one (installed now).
    async fn provisioning(&self) -> Result<YtDlpProvisioning, String> {
        let mut chosen = self.chosen.lock().await;
        if let Some(provisioning) = &*chosen {
            return Ok(provisioning.clone());
        }
        // Held while yt-dlp is found (or installed), so it's done once
        let provisioning = local_provisioning(&self.provisioner, self.preferred.clone())
            .await
            .map_err(|e| format!("Couldn't get yt-dlp to read this computer's browsers: {e}"))?;
        chosen.replace(provisioning.clone());
        drop(chosen);
        Ok(provisioning)
    }

    /// Every browser profile on this computer and whether it is signed in
    /// to `YouTube`.
    ///
    /// # Errors
    ///
    /// * If there's no yt-dlp to read them with, and one can't be installed
    pub async fn detect(&self) -> Result<Vec<DetectedBrowser>, String> {
        let provisioning = self.provisioning().await?;
        Ok(self.detector.detect(&provisioning).await)
    }

    /// The youtube.com cookies of `browser`, signed in, as a Netscape
    /// `cookies.txt` to upload.
    ///
    /// # Errors
    ///
    /// * If there's no yt-dlp to read it with, it can't be read, or it isn't
    ///   signed in to `YouTube` (the message says which)
    pub async fn youtube_cookies(&self, browser: &BrowserCookies) -> Result<String, String> {
        let provisioning = self.provisioning().await?;
        self.detector
            .youtube_cookies(browser, &provisioning)
            .await
            .map_err(|e| e.to_string())
    }
}

static LOCAL_BROWSERS: OnceLock<LocalBrowsers> = OnceLock::new();

/// Sets how the browsers on this computer are read. Only the first call
/// counts, and only before they are first read.
pub fn set_local_browsers(browsers: LocalBrowsers) {
    if LOCAL_BROWSERS.set(browsers).is_err() {
        log::warn!("set_local_browsers: the local browsers are already set");
    }
}

/// Whether this app can read the browsers on this computer: a desktop app.
#[must_use]
pub const fn available() -> bool {
    cfg!(not(any(target_os = "android", target_os = "ios")))
}

/// How the browsers on this computer are read: what [`set_local_browsers`]
/// set, else the current user's browsers with a managed yt-dlp under the
/// app's data directory.
fn local_browsers() -> Result<&'static LocalBrowsers, String> {
    if let Some(browsers) = LOCAL_BROWSERS.get() {
        return Ok(browsers);
    }
    if !available() {
        return Err("This device can't read browsers".to_string());
    }
    let data_dir = moosicbox_config::get_app_config_dir_path(moosicbox_config::AppType::App)
        .ok_or_else(|| "There's no app data directory to put yt-dlp in".to_string())?
        .join("youtube");
    let browsers = LocalBrowsers::for_data_dir(data_dir).map_err(|e| e.to_string())?;
    Ok(LOCAL_BROWSERS.get_or_init(|| browsers))
}

/// Every browser profile on this computer and whether it is signed in to
/// `YouTube`.
///
/// # Errors
///
/// * If this device can't read browsers, or there's no yt-dlp to read them
///   with
pub async fn detect() -> Result<Vec<DetectedBrowser>, String> {
    local_browsers()?.detect().await
}

/// The youtube.com cookies of the signed-in `browser` on this computer, to
/// upload.
///
/// # Errors
///
/// * If this device can't read browsers, the browser can't be read, or it
///   isn't signed in to `YouTube`
pub async fn youtube_cookies(browser: &BrowserCookies) -> Result<String, String> {
    local_browsers()?.youtube_cookies(browser).await
}
