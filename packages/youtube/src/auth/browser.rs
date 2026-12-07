//! Signing in with a local browser profile's cookies, read with yt-dlp
//! (`--cookies-from-browser`, [`crate::extract::ytdlp::cookies`]).
//!
//! Only for a server on the machine the browser is on.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use moosicbox_youtube_models::{auth::BrowserCookies, ytdlp::YtDlpProvisioning};

use super::BrowserCookieExporter;
pub use crate::extract::ytdlp::cookies::{
    BrowserCookiesError, DEFAULT_EXPORT_TIMEOUT, export_browser_cookies,
};
use crate::extract::ytdlp::provision::YtDlpProvisioner;

/// Exports browser cookies with the yt-dlp a [`YtDlpProvisioner`] provides.
#[derive(Debug, Clone)]
pub struct YtDlpCookieExporter {
    provisioner: Arc<YtDlpProvisioner>,
    timeout: Duration,
}

impl YtDlpCookieExporter {
    /// An exporter running the yt-dlp `provisioner` provides, for at most
    /// [`DEFAULT_EXPORT_TIMEOUT`].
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
impl BrowserCookieExporter for YtDlpCookieExporter {
    async fn export(
        &self,
        browser: &BrowserCookies,
        provisioning: &YtDlpProvisioning,
    ) -> Result<String, String> {
        let runner = self.provisioner.runner(provisioning);
        export_browser_cookies(&*runner, browser, self.timeout)
            .await
            .map_err(|error| error.to_string())
    }
}
