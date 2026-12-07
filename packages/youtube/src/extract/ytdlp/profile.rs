//! [`ProfileYtDlpExtractor`]: the yt-dlp extractor a profile's settings
//! describe, kept in step with them, running with the profile's live cookie
//! jar and handing back what yt-dlp rotated.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use moosicbox_youtube_models::{
    config::{ExtractionConfig, YoutubeConfig},
    extract::{ExtractedVideo, ExtractorStatus},
    ytdlp::YtDlpProvisioning,
};

use super::{NAME, YtDlpExtractor, provision::YtDlpProvisioner};
use crate::{
    auth::YoutubeAuth,
    extract::{ExtractContext, ExtractError, StreamExtractor},
};

/// The extractor built for one provisioning and extraction config.
struct Built {
    ytdlp: YtDlpProvisioning,
    extraction: ExtractionConfig,
    extractor: Arc<YtDlpExtractor>,
}

/// The yt-dlp extractor of a profile: it runs the binary the profile's
/// provisioning names with its extraction timeout and concurrency, reading
/// the settings on each use.
///
/// One [`YtDlpExtractor`] is kept while the settings stay the same, so its
/// bound on concurrent runs holds; a change (another binary, timeout, or
/// bound) builds a new one for later runs.
///
/// A pasted jar or a cookie file runs as the sign-in's live jar (with the
/// cookies rotated since it was saved), and the jar yt-dlp rewrites is
/// merged back ([`YoutubeAuth::extraction_finished`]), as is its warning
/// that the cookies no longer sign in.
pub struct ProfileYtDlpExtractor {
    auth: YoutubeAuth,
    provisioner: Arc<YtDlpProvisioner>,
    built: Mutex<Option<Built>>,
}

impl std::fmt::Debug for ProfileYtDlpExtractor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProfileYtDlpExtractor")
            .field("provisioner", &self.provisioner)
            .finish_non_exhaustive()
    }
}

impl ProfileYtDlpExtractor {
    /// The extractor of the profile `auth` signs in, running yt-dlp as
    /// `provisioner` provides it.
    #[must_use]
    pub const fn new(auth: YoutubeAuth, provisioner: Arc<YtDlpProvisioner>) -> Self {
        Self {
            auth,
            provisioner,
            built: Mutex::new(None),
        }
    }

    /// The extractor for `config`, built again when its provisioning or
    /// extraction settings changed.
    fn extractor(&self, config: &YoutubeConfig) -> Arc<YtDlpExtractor> {
        let mut built = self.built.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(built) = built
            .as_ref()
            .filter(|built| built.ytdlp == config.ytdlp && built.extraction == config.extraction)
        {
            return built.extractor.clone();
        }
        log::debug!(
            "Running yt-dlp from {} ({:?})",
            self.provisioner.program(&config.ytdlp).display(),
            config.extraction
        );
        let extractor = Arc::new(YtDlpExtractor::with_config(
            self.provisioner.runner(&config.ytdlp),
            &config.extraction,
        ));
        *built = Some(Built {
            ytdlp: config.ytdlp.clone(),
            extraction: config.extraction.clone(),
            extractor: extractor.clone(),
        });
        extractor
    }
}

#[async_trait]
impl StreamExtractor for ProfileYtDlpExtractor {
    fn name(&self) -> &'static str {
        NAME
    }

    async fn status(&self) -> ExtractorStatus {
        match self.auth.config().await {
            Ok(config) => self.extractor(&config).status().await,
            Err(e) => ExtractorStatus {
                name: NAME.to_string(),
                error: Some(format!("The YouTube settings can't be read: {e}")),
                ..ExtractorStatus::default()
            },
        }
    }

    async fn extract(
        &self,
        video_id: &str,
        context: &ExtractContext,
    ) -> Result<ExtractedVideo, ExtractError> {
        let config = self.auth.config().await.map_err(|e| {
            ExtractError::InvalidSetting(format!("The YouTube settings can't be read: {e}"))
        })?;
        let cookies = self
            .auth
            .extraction_cookies(context.cookies.as_ref())
            .await
            .map_err(|e| ExtractError::Cookies(e.to_string()))?;
        let context = ExtractContext {
            cookies: cookies.source.clone(),
            ..context.clone()
        };
        let (result, report) = self
            .extractor(&config)
            .extract_reporting(video_id, &context)
            .await;
        self.auth.extraction_finished(cookies, report).await;
        result
    }
}
