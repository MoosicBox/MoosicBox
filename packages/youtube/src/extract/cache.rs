//! The resolved-stream cache.
//!
//! Extractions are kept until shortly before their URLs expire, so playing, seeking, and prefetching a video spawn one
//! extraction (a yt-dlp run took 2.3 to 4 s in spec/youtube Phase 0, and its
//! URLs live 6 hours).
//!
//! * Entries are keyed by video id. A cache serves one configuration (one
//!   profile's cookies and PO token): [`StreamCache::clear`] it when that
//!   changes. Selection is a pure function of the cached formats
//!   ([`super::select_format`]), so every quality shares one entry.
//! * Concurrent requests for one video share one extraction.
//! * An entry is fresh until its `expires_at` minus a margin (or a default
//!   lifetime when the URLs carry no expiry), by `switchy_time`'s clock.
//! * Failures aren't cached.
//! * A `403` from googlevideo invalidates the entry
//!   ([`StreamCache::report_forbidden`]) and re-extracts once. A `403` that
//!   survives that re-extraction is [`ExtractError::Outdated`]: an outdated
//!   extractor (Phase 0's yt-dlp 2026.06.09) extracts URLs that googlevideo
//!   cuts off, so retrying forever would never help.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

use moosicbox_youtube_models::extract::{ExtractedVideo, ExtractorStatus};
use switchy_async::sync::Mutex as AsyncMutex;

use super::{ExtractContext, ExtractError, StreamExtractor};

/// How long before its URLs expire an extraction stops being served: long
/// enough to play a long video from a fresh URL.
pub const DEFAULT_EXPIRY_MARGIN: Duration = Duration::from_mins(30);

/// How long an extraction whose URLs carry no expiry is served.
pub const DEFAULT_TTL: Duration = Duration::from_mins(30);

/// One cached extraction.
#[derive(Debug)]
struct Entry {
    video: Arc<ExtractedVideo>,
    /// When it stops being served.
    stale_at: SystemTime,
    /// Whether it was extracted because the previous one's URLs got `403`.
    after_forbidden: bool,
}

/// One video's slot: locked while it is being extracted.
type Slot = Arc<AsyncMutex<Option<Entry>>>;

/// Caches a [`StreamExtractor`]'s extractions until their URLs expire.
pub struct StreamCache {
    extractor: Arc<dyn StreamExtractor>,
    slots: Mutex<BTreeMap<String, Slot>>,
    expiry_margin: Duration,
    default_ttl: Duration,
    outdated: AtomicBool,
}

impl std::fmt::Debug for StreamCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamCache")
            .field("extractor", &self.extractor.name())
            .field("expiry_margin", &self.expiry_margin)
            .field("default_ttl", &self.default_ttl)
            .field("outdated", &self.outdated.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl StreamCache {
    /// A cache over `extractor` with the default margin and lifetime.
    #[must_use]
    pub fn new(extractor: Arc<dyn StreamExtractor>) -> Self {
        Self {
            extractor,
            slots: Mutex::new(BTreeMap::new()),
            expiry_margin: DEFAULT_EXPIRY_MARGIN,
            default_ttl: DEFAULT_TTL,
            outdated: AtomicBool::new(false),
        }
    }

    /// This cache, serving extractions until `margin` before they expire.
    #[must_use]
    pub const fn with_expiry_margin(mut self, margin: Duration) -> Self {
        self.expiry_margin = margin;
        self
    }

    /// This cache, serving extractions without an expiry for `ttl`.
    #[must_use]
    pub const fn with_default_ttl(mut self, ttl: Duration) -> Self {
        self.default_ttl = ttl;
        self
    }

    /// The extractor behind the cache.
    #[must_use]
    pub fn extractor(&self) -> &Arc<dyn StreamExtractor> {
        &self.extractor
    }

    /// `video_id`'s formats: the cached extraction while it is fresh, a new
    /// one otherwise.
    ///
    /// # Errors
    ///
    /// * Whatever [`StreamExtractor::extract`] fails with (failures aren't
    ///   cached)
    pub async fn resolve(
        &self,
        video_id: &str,
        context: &ExtractContext,
    ) -> Result<Arc<ExtractedVideo>, ExtractError> {
        let slot = self.slot(video_id);
        let mut entry = slot.lock().await;
        let now = switchy_time::now();
        if let Some(cached) = entry.as_ref().filter(|cached| now < cached.stale_at) {
            log::trace!("resolve: {video_id} served from the cache");
            return Ok(cached.video.clone());
        }
        let video = self.extract(video_id, context, false, &mut entry).await;
        drop(entry);
        self.prune();
        video
    }

    /// `video_id`'s cached extraction while it is fresh, without extracting
    /// (`None` while one is being extracted).
    #[must_use]
    pub fn peek(&self, video_id: &str) -> Option<Arc<ExtractedVideo>> {
        let slot = self
            .slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(video_id)
            .cloned()?;
        let now = switchy_time::now();
        slot.try_lock()
            .ok()?
            .as_ref()
            .filter(|cached| now < cached.stale_at)
            .map(|cached| cached.video.clone())
    }

    /// Reports that googlevideo answered `403` for a URL of `failed` (an
    /// extraction this cache returned for `video_id`), and returns the
    /// formats to retry with.
    ///
    /// * If the cache already holds a newer extraction (another stream
    ///   reported first), that one
    /// * If `failed` was itself extracted after a `403`, nothing:
    ///   [`ExtractError::Outdated`], and [`Self::status`] reports the
    ///   extractor outdated
    /// * Otherwise a fresh extraction, which replaces `failed`
    ///
    /// # Errors
    ///
    /// * [`ExtractError::Outdated`] if `failed`'s URLs were already a retry
    /// * Whatever [`StreamExtractor::extract`] fails with
    pub async fn report_forbidden(
        &self,
        video_id: &str,
        failed: &Arc<ExtractedVideo>,
        context: &ExtractContext,
    ) -> Result<Arc<ExtractedVideo>, ExtractError> {
        self.forbidden(video_id, context, |video| Arc::ptr_eq(video, failed))
            .await
    }

    /// Reports that googlevideo answered `403` for `url`, a format URL of
    /// `video_id`'s extraction (file serving knows the URL, not the
    /// extraction), and returns the formats to retry with: as
    /// [`Self::report_forbidden`], with the cached extraction that has `url`
    /// as the one that failed.
    ///
    /// When no cached extraction has `url` (it was replaced, or dropped
    /// because it expired), a newer one still served is returned; otherwise
    /// the video is extracted again, as a retry.
    ///
    /// # Errors
    ///
    /// * [`ExtractError::Outdated`] if `url` was already a retry's
    /// * Whatever [`StreamExtractor::extract`] fails with
    pub async fn report_forbidden_url(
        &self,
        video_id: &str,
        url: &str,
        context: &ExtractContext,
    ) -> Result<Arc<ExtractedVideo>, ExtractError> {
        self.forbidden(video_id, context, |video| {
            video.formats.iter().any(|format| format.url == url)
        })
        .await
    }

    async fn forbidden(
        &self,
        video_id: &str,
        context: &ExtractContext,
        is_failed: impl Fn(&Arc<ExtractedVideo>) -> bool,
    ) -> Result<Arc<ExtractedVideo>, ExtractError> {
        let slot = self.slot(video_id);
        let mut entry = slot.lock().await;
        let now = switchy_time::now();
        if let Some(cached) = entry.as_ref() {
            if is_failed(&cached.video) {
                if cached.after_forbidden {
                    *entry = None;
                    self.outdated.store(true, Ordering::Relaxed);
                    log::warn!(
                        "report_forbidden: {video_id} was refused again after a fresh extraction; \
                         the extractor is possibly outdated"
                    );
                    return Err(ExtractError::Outdated {
                        message: format!(
                            "googlevideo refused video {video_id}'s stream (HTTP 403) even after \
                             a fresh extraction"
                        ),
                    });
                }
            } else if now < cached.stale_at {
                return Ok(cached.video.clone());
            }
        }
        log::debug!("report_forbidden: re-extracting {video_id} after HTTP 403");
        let video = self.extract(video_id, context, true, &mut entry).await;
        drop(entry);
        video
    }

    /// Drops `video_id`'s cached extraction.
    pub async fn invalidate(&self, video_id: &str) {
        let slot = self
            .slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(video_id)
            .cloned();
        if let Some(slot) = slot {
            *slot.lock().await = None;
        }
        self.prune();
    }

    /// Drops every cached extraction (when the cookies, PO token, or
    /// extractor change), and forgets that the extractor looked outdated.
    pub fn clear(&self) {
        self.slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.reset_outdated();
    }

    /// Forgets that the extractor looked outdated (after it was updated).
    pub fn reset_outdated(&self) {
        self.outdated.store(false, Ordering::Relaxed);
    }

    /// Whether the extractor looks outdated: a `403` survived a fresh
    /// extraction, or an extraction failed with [`ExtractError::Outdated`].
    #[must_use]
    pub fn is_outdated(&self) -> bool {
        self.outdated.load(Ordering::Relaxed)
    }

    /// How many videos have a cached extraction that is still served (or is
    /// being extracted).
    #[must_use]
    pub fn len(&self) -> usize {
        let now = switchy_time::now();
        self.slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|slot| {
                slot.try_lock().map_or(true, |entry| {
                    entry.as_ref().is_some_and(|entry| now < entry.stale_at)
                })
            })
            .count()
    }

    /// Whether no video has a cached extraction.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The extractor's status, outdated if this cache saw it fall behind.
    pub async fn status(&self) -> ExtractorStatus {
        let mut status = self.extractor.status().await;
        if self.is_outdated() && !status.outdated {
            status.outdated = true;
            status.error.get_or_insert_with(|| {
                "YouTube refused extracted streams even after a fresh extraction; update the \
                 extractor"
                    .to_string()
            });
        }
        status
    }

    fn slot(&self, video_id: &str) -> Slot {
        self.slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(video_id.to_string())
            .or_default()
            .clone()
    }

    async fn extract(
        &self,
        video_id: &str,
        context: &ExtractContext,
        after_forbidden: bool,
        entry: &mut Option<Entry>,
    ) -> Result<Arc<ExtractedVideo>, ExtractError> {
        *entry = None;
        let video = match self.extractor.extract(video_id, context).await {
            Ok(video) => Arc::new(video),
            Err(error) => {
                if matches!(error, ExtractError::Outdated { .. }) {
                    self.outdated.store(true, Ordering::Relaxed);
                }
                return Err(error);
            }
        };
        let now = switchy_time::now();
        let stale_at = video.expires_at.map_or_else(
            || now + self.default_ttl,
            |expires_at| {
                expires_at
                    .checked_sub(self.expiry_margin)
                    .unwrap_or(expires_at)
            },
        );
        if stale_at <= now {
            log::debug!(
                "extract: {video_id}'s URLs expire within the margin; not serving them again"
            );
        }
        if stale_at > now || after_forbidden {
            // A retry is kept even when it can't be served again, so a `403`
            // on it is still recognized as surviving a fresh extraction.
            *entry = Some(Entry {
                video: video.clone(),
                stale_at,
                after_forbidden,
            });
        }
        Ok(video)
    }

    /// Drops the slots of videos with nothing fresh cached that nobody is
    /// resolving. A retry whose URLs still work is kept until they expire.
    fn prune(&self) {
        let now = switchy_time::now();
        self.slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|_, slot| {
                Arc::strong_count(slot) > 1
                    || slot.try_lock().map_or(true, |entry| {
                        entry.as_ref().is_some_and(|entry| {
                            now < entry.stale_at
                                || (entry.after_forbidden
                                    && entry.video.expires_at.is_some_and(|expires| now < expires))
                        })
                    })
            });
    }
}
