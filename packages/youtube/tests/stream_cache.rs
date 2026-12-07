//! `StreamCache` over a fake extractor under simulated time (`switchy_time`):
//! entries live until their URLs' expiry minus the margin, concurrent
//! resolves share one extraction, failures aren't cached, and a `403` is
//! re-extracted once before it is reported as an outdated extractor.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use moosicbox_media_models::{AudioCodec, ContainerFormat, StreamFormat};
use moosicbox_youtube::extract::{
    ExtractContext, ExtractError, StreamCache, StreamExtractor,
    cache::{DEFAULT_EXPIRY_MARGIN, DEFAULT_TTL},
};
use moosicbox_youtube_models::extract::{
    ExtractedFormat, ExtractedVideo, ExtractorStatus, StreamProtocol, VideoMetadata,
};
use pretty_assertions::assert_eq;

const VIDEO: &str = "SkVqJ1SGeL0";
const OTHER: &str = "jNQXAC9IVRw";
/// googlevideo URLs live six hours (spec/youtube Phase 0).
const URL_LIFETIME: Duration = Duration::from_secs(6 * 60 * 60);

/// What the fake extractor answers next.
enum Answer {
    /// Formats expiring this long after the extraction (`None`: no expiry)
    Expiring(Option<Duration>),
    Fail(ExtractError),
}

#[derive(Default)]
struct FakeExtractor {
    answers: Mutex<VecDeque<Answer>>,
    calls: Mutex<Vec<String>>,
    /// Simulated time each extraction takes, yielding meanwhile
    yields: usize,
}

impl FakeExtractor {
    fn new(answers: impl IntoIterator<Item = Answer>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into_iter().collect()),
            ..Self::default()
        })
    }

    fn slow(answers: impl IntoIterator<Item = Answer>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into_iter().collect()),
            yields: 10,
            ..Self::default()
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

fn video(id: &str, expires_at: Option<SystemTime>, n: usize) -> ExtractedVideo {
    ExtractedVideo::new(
        VideoMetadata {
            id: id.to_string(),
            title: format!("extraction {n}"),
            ..VideoMetadata::default()
        },
        vec![ExtractedFormat {
            format_id: "251".into(),
            itag: 251,
            url: format!("https://googlevideo.example/{id}/{n}"),
            protocol: StreamProtocol::Https,
            manifest_url: None,
            headers: std::collections::BTreeMap::new(),
            format: StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus),
            filesize: None,
            http_chunk_size: None,
            language: None,
            language_preference: None,
            is_drc: false,
            has_drm: false,
            note: None,
            expires_at,
            available_at: None,
        }],
    )
}

#[async_trait]
impl StreamExtractor for FakeExtractor {
    fn name(&self) -> &'static str {
        "fake"
    }

    async fn status(&self) -> ExtractorStatus {
        ExtractorStatus {
            name: "fake".into(),
            available: true,
            version: Some("1.0".into()),
            ..ExtractorStatus::default()
        }
    }

    async fn extract(
        &self,
        video_id: &str,
        _context: &ExtractContext,
    ) -> Result<ExtractedVideo, ExtractError> {
        let n = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(video_id.to_string());
            calls.len()
        };
        for _ in 0..self.yields {
            switchy_async::task::yield_now().await;
        }
        let answer = self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Answer::Expiring(Some(URL_LIFETIME)));
        match answer {
            Answer::Expiring(lifetime) => Ok(video(
                video_id,
                lifetime.map(|lifetime| switchy_time::now() + lifetime),
                n,
            )),
            Answer::Fail(error) => Err(error),
        }
    }
}

/// One simulated millisecond per step, from the Phase 0 capture time.
fn simulated_clock() {
    switchy_time::simulator::set_step_multiplier(1);
    switchy_time::simulator::set_epoch_offset(1_796_601_754_000);
    switchy_time::simulator::reset_step();
}

fn advance(duration: Duration) {
    let _ = switchy_time::simulator::advance_to(switchy_time::simulator::instant_now() + duration);
}

fn cache(extractor: &Arc<FakeExtractor>) -> StreamCache {
    StreamCache::new(extractor.clone())
}

fn title(video: &ExtractedVideo) -> &str {
    &video.metadata.title
}

#[test_log::test(switchy_async::test)]
async fn extractions_are_served_until_shortly_before_they_expire() {
    simulated_clock();
    assert_eq!(
        switchy_time::now(),
        UNIX_EPOCH + Duration::from_secs(1_796_601_754)
    );
    let extractor = FakeExtractor::new([]);
    let cache = cache(&extractor);
    let context = ExtractContext::default();

    let first = cache.resolve(VIDEO, &context).await.unwrap();
    assert_eq!(title(&first), "extraction 1");
    assert_eq!(cache.len(), 1);

    // Fresh until the margin before expiry.
    advance(URL_LIFETIME - DEFAULT_EXPIRY_MARGIN - Duration::from_secs(1));
    let again = cache.resolve(VIDEO, &context).await.unwrap();
    assert!(Arc::ptr_eq(&first, &again));
    assert_eq!(extractor.calls(), [VIDEO]);

    // Then re-extracted.
    advance(Duration::from_secs(1));
    let fresh = cache.resolve(VIDEO, &context).await.unwrap();
    assert_eq!(title(&fresh), "extraction 2");
    assert_eq!(extractor.calls(), [VIDEO, VIDEO]);

    // Each video has its own entry.
    let other = cache.resolve(OTHER, &context).await.unwrap();
    assert_eq!(other.metadata.id, OTHER);
    assert_eq!(cache.len(), 2);
}

#[test_log::test(switchy_async::test)]
async fn the_margin_and_default_lifetime_are_configurable() {
    simulated_clock();
    let extractor = FakeExtractor::new([
        Answer::Expiring(None),
        Answer::Expiring(None),
        Answer::Expiring(Some(Duration::from_secs(60))),
    ]);
    let cache = cache(&extractor);
    let context = ExtractContext::default();

    // Without an expiry: the default lifetime.
    cache.resolve(VIDEO, &context).await.unwrap();
    advance(DEFAULT_TTL - Duration::from_secs(1));
    cache.resolve(VIDEO, &context).await.unwrap();
    assert_eq!(extractor.calls().len(), 1);
    advance(Duration::from_secs(1));
    cache.resolve(VIDEO, &context).await.unwrap();
    assert_eq!(extractor.calls().len(), 2);

    let short = StreamCache::new(extractor.clone())
        .with_expiry_margin(Duration::from_secs(10))
        .with_default_ttl(Duration::from_secs(5));
    let video = short.resolve(OTHER, &context).await.unwrap();
    advance(Duration::from_secs(49));
    let same = short.resolve(OTHER, &context).await.unwrap();
    assert!(Arc::ptr_eq(&video, &same));
    advance(Duration::from_secs(1));
    let next = short.resolve(OTHER, &context).await.unwrap();
    assert!(!Arc::ptr_eq(&video, &next));
}

#[test_log::test(switchy_async::test)]
async fn urls_expiring_within_the_margin_are_not_cached() {
    simulated_clock();
    let extractor = FakeExtractor::new([
        Answer::Expiring(Some(DEFAULT_EXPIRY_MARGIN)),
        Answer::Expiring(Some(DEFAULT_EXPIRY_MARGIN / 2)),
    ]);
    let cache = cache(&extractor);
    let context = ExtractContext::default();

    let first = cache.resolve(VIDEO, &context).await.unwrap();
    assert_eq!(title(&first), "extraction 1");
    assert!(cache.is_empty());
    let second = cache.resolve(VIDEO, &context).await.unwrap();
    assert_eq!(title(&second), "extraction 2");
}

#[test_log::test(switchy_async::test)]
async fn a_403_on_a_retry_too_short_lived_to_cache_is_still_outdated() {
    simulated_clock();
    let extractor = FakeExtractor::new([
        Answer::Expiring(Some(URL_LIFETIME)),
        Answer::Expiring(Some(DEFAULT_EXPIRY_MARGIN / 2)),
    ]);
    let cache = cache(&extractor);
    let context = ExtractContext::default();

    let first = cache.resolve(VIDEO, &context).await.unwrap();
    let retry = cache
        .report_forbidden(VIDEO, &first, &context)
        .await
        .unwrap();
    assert_eq!(title(&retry), "extraction 2");
    // Too close to expiring to be served again...
    assert!(cache.is_empty());
    // ...but a resolve of another video doesn't forget it was a retry.
    cache.resolve(OTHER, &context).await.unwrap();

    let error = cache
        .report_forbidden(VIDEO, &retry, &context)
        .await
        .unwrap_err();
    assert!(matches!(error, ExtractError::Outdated { .. }), "{error:?}");
    assert_eq!(extractor.calls(), [VIDEO, VIDEO, OTHER]);
    assert!(cache.is_outdated());

    // Never served from the cache: the next resolve extracts afresh.
    let next = cache.resolve(VIDEO, &context).await.unwrap();
    assert_eq!(title(&next), "extraction 4");
}

#[test_log::test(switchy_async::test)]
async fn concurrent_resolves_share_one_extraction() {
    simulated_clock();
    let extractor = FakeExtractor::slow([]);
    let cache = Arc::new(cache(&extractor));

    let resolves = (0..5).map(|_| {
        let cache = cache.clone();
        async move { cache.resolve(VIDEO, &ExtractContext::default()).await }
    });
    let videos = switchy_async::futures::future::join_all(resolves).await;
    let first = videos[0].as_ref().unwrap();
    for video in &videos {
        assert!(Arc::ptr_eq(first, video.as_ref().unwrap()));
    }
    assert_eq!(extractor.calls(), [VIDEO]);
}

#[test_log::test(switchy_async::test)]
async fn failures_are_not_cached() {
    simulated_clock();
    let extractor = FakeExtractor::new([
        Answer::Fail(ExtractError::Timeout {
            after: Duration::from_secs(60),
        }),
        Answer::Expiring(Some(URL_LIFETIME)),
    ]);
    let cache = cache(&extractor);
    let context = ExtractContext::default();

    assert_eq!(
        cache.resolve(VIDEO, &context).await.unwrap_err(),
        ExtractError::Timeout {
            after: Duration::from_secs(60)
        }
    );
    assert!(cache.is_empty());
    assert_eq!(
        title(&cache.resolve(VIDEO, &context).await.unwrap()),
        "extraction 2"
    );
    assert!(!cache.is_outdated());
}

#[test_log::test(switchy_async::test)]
async fn a_403_re_extracts_once_then_reports_an_outdated_extractor() {
    simulated_clock();
    let extractor = FakeExtractor::new([]);
    let cache = cache(&extractor);
    let context = ExtractContext::default();

    let first = cache.resolve(VIDEO, &context).await.unwrap();
    let retry = cache
        .report_forbidden(VIDEO, &first, &context)
        .await
        .unwrap();
    assert_eq!(title(&retry), "extraction 2");
    // The retry replaced the refused extraction.
    let cached = cache.resolve(VIDEO, &context).await.unwrap();
    assert!(Arc::ptr_eq(&retry, &cached));

    // Another stream that still held the first extraction gets the retry
    // without a new extraction.
    let shared = cache
        .report_forbidden(VIDEO, &first, &context)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&retry, &shared));
    assert_eq!(extractor.calls().len(), 2);
    assert!(!cache.is_outdated());

    // The retry refused too: outdated, not retried forever.
    let error = cache
        .report_forbidden(VIDEO, &retry, &context)
        .await
        .unwrap_err();
    assert!(matches!(&error, ExtractError::Outdated { message } if message.contains("403")));
    assert_eq!(extractor.calls().len(), 2);
    assert!(cache.is_outdated());
    let status = cache.status().await;
    assert!(status.outdated);
    assert!(status.available);
    assert!(status.error.unwrap().contains("update the extractor"));

    // The refused entry is gone: the next resolve extracts afresh, and its
    // own 403 is retried once again.
    let next = cache.resolve(VIDEO, &context).await.unwrap();
    assert_eq!(title(&next), "extraction 3");
    let retry = cache
        .report_forbidden(VIDEO, &next, &context)
        .await
        .unwrap();
    assert_eq!(title(&retry), "extraction 4");

    // Updating the extractor clears the flag.
    cache.reset_outdated();
    assert!(!cache.is_outdated());
    assert!(!cache.status().await.outdated);
}

fn url_of(video: &ExtractedVideo) -> &str {
    &video.formats[0].url
}

#[test_log::test(switchy_async::test)]
async fn a_403_reported_by_url_re_extracts_once_then_reports_an_outdated_extractor() {
    simulated_clock();
    let extractor = FakeExtractor::new([]);
    let cache = cache(&extractor);
    let context = ExtractContext::default();

    // File serving knows the refused URL, not the extraction.
    let first = cache.resolve(VIDEO, &context).await.unwrap();
    let retry = cache
        .report_forbidden_url(VIDEO, url_of(&first), &context)
        .await
        .unwrap();
    assert_eq!(title(&retry), "extraction 2");
    assert_ne!(url_of(&retry), url_of(&first));
    assert!(Arc::ptr_eq(
        &retry,
        &cache.resolve(VIDEO, &context).await.unwrap()
    ));

    // A stream still reading the first URL gets the retry without a new
    // extraction.
    let shared = cache
        .report_forbidden_url(VIDEO, url_of(&first), &context)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&retry, &shared));
    assert_eq!(extractor.calls().len(), 2);

    // The retry's URL refused too: outdated.
    let error = cache
        .report_forbidden_url(VIDEO, url_of(&retry), &context)
        .await
        .unwrap_err();
    assert!(matches!(error, ExtractError::Outdated { .. }));
    assert!(cache.is_outdated());
    assert_eq!(extractor.calls().len(), 2);

    // A URL no extraction has (it was dropped) is a plain retry, which a
    // refusal of its own then reports outdated.
    let unknown = cache
        .report_forbidden_url(OTHER, "https://googlevideo.example/gone", &context)
        .await
        .unwrap();
    assert_eq!(title(&unknown), "extraction 3");
    assert!(matches!(
        cache
            .report_forbidden_url(OTHER, url_of(&unknown), &context)
            .await,
        Err(ExtractError::Outdated { .. })
    ));
}

#[test_log::test(switchy_async::test)]
async fn a_403_reported_by_url_fails_when_extracting_again_fails() {
    simulated_clock();
    let extractor = FakeExtractor::new([
        Answer::Expiring(Some(URL_LIFETIME)),
        Answer::Fail(ExtractError::BotCheck {
            message: "Sign in to confirm you're not a bot".into(),
        }),
    ]);
    let cache = cache(&extractor);
    let context = ExtractContext::default();
    let first = cache.resolve(VIDEO, &context).await.unwrap();

    assert!(matches!(
        cache
            .report_forbidden_url(VIDEO, url_of(&first), &context)
            .await,
        Err(ExtractError::BotCheck { .. })
    ));
    // Failures aren't cached: the next resolve extracts again.
    let next = cache.resolve(VIDEO, &context).await.unwrap();
    assert_eq!(title(&next), "extraction 3");
}

#[test_log::test(switchy_async::test)]
async fn a_403_on_an_expired_entry_re_extracts() {
    simulated_clock();
    let extractor = FakeExtractor::new([]);
    let cache = cache(&extractor);
    let context = ExtractContext::default();

    let first = cache.resolve(VIDEO, &context).await.unwrap();
    let retry = cache
        .report_forbidden(VIDEO, &first, &context)
        .await
        .unwrap();
    advance(URL_LIFETIME);
    // The retry expired; a 403 on the first one re-extracts instead of
    // serving the stale retry.
    let fresh = cache
        .report_forbidden(VIDEO, &first, &context)
        .await
        .unwrap();
    assert!(!Arc::ptr_eq(&retry, &fresh));
    assert_eq!(title(&fresh), "extraction 3");

    // An unknown video's 403 is a plain re-extraction.
    let other = cache
        .report_forbidden(OTHER, &first, &context)
        .await
        .unwrap();
    assert_eq!(other.metadata.id, OTHER);
}

#[test_log::test(switchy_async::test)]
async fn an_outdated_extraction_marks_the_extractor() {
    simulated_clock();
    let extractor = FakeExtractor::new([Answer::Fail(ExtractError::Outdated {
        message: "nsig extraction failed".into(),
    })]);
    let cache = cache(&extractor);

    assert!(matches!(
        cache.resolve(VIDEO, &ExtractContext::default()).await,
        Err(ExtractError::Outdated { .. })
    ));
    assert!(cache.is_outdated());
    let status = cache.status().await;
    assert!(status.outdated);
    assert_eq!(status.version.as_deref(), Some("1.0"));
}

#[test_log::test(switchy_async::test)]
async fn invalidate_and_clear_drop_entries() {
    simulated_clock();
    let extractor = FakeExtractor::new([]);
    let cache = cache(&extractor);
    let context = ExtractContext::default();

    cache.resolve(VIDEO, &context).await.unwrap();
    cache.resolve(OTHER, &context).await.unwrap();
    assert_eq!(cache.len(), 2);

    cache.invalidate(VIDEO).await;
    assert_eq!(cache.len(), 1);
    cache.invalidate("unknownvid0").await;
    cache.resolve(VIDEO, &context).await.unwrap();
    assert_eq!(extractor.calls(), [VIDEO, OTHER, VIDEO]);

    cache.clear();
    assert!(cache.is_empty());
    cache.resolve(OTHER, &context).await.unwrap();
    assert_eq!(extractor.calls().len(), 4);
    assert_eq!(cache.extractor().name(), "fake");
    assert!(format!("{cache:?}").contains("fake"));
}

#[test_log::test(switchy_async::test)]
async fn peeking_serves_only_fresh_extractions_and_never_extracts() {
    simulated_clock();
    let extractor = FakeExtractor::new([]);
    let cache = cache(&extractor);
    let context = ExtractContext::default();

    assert!(cache.peek(VIDEO).is_none());
    assert!(extractor.calls().is_empty(), "peeking doesn't extract");

    let resolved = cache.resolve(VIDEO, &context).await.unwrap();
    assert!(Arc::ptr_eq(&cache.peek(VIDEO).unwrap(), &resolved));
    assert!(cache.peek(OTHER).is_none());

    // Past the margin before expiry it is stale, and peeking says so.
    advance(URL_LIFETIME - DEFAULT_EXPIRY_MARGIN);
    assert!(cache.peek(VIDEO).is_none());
    assert_eq!(extractor.calls(), [VIDEO]);

    cache.invalidate(VIDEO).await;
    assert!(cache.peek(VIDEO).is_none());
}
