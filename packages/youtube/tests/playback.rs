//! `YouTube` playback through the server (spec/youtube Phase 9): the provider
//! resolves a video to a googlevideo URL (a scripted extractor standing in for
//! yt-dlp), and the server's `/files/media` serves it from a fake googlevideo
//! that answers ranges like the real one, refuses URLs with `403`, and records
//! every request.
//!
//! * Passthrough is the format's own bytes (`audio/webm`, `audio/mp4`), with
//!   the client's ranges, fetched upstream in bounded ranges of at most 10 MiB
//!   (googlevideo paces larger or open-ended requests at ~2x the bitrate).
//! * A `403` mid-stream re-extracts the video once and resumes at the byte
//!   offset from the new URL; a `403` after that fresh extraction ends the
//!   stream and reports a possibly outdated extractor.
//! * A transcode is the requested format (as a UPnP renderer asks for it), and
//!   a time seek starts on the exact frame, in Opus/WebM and AAC/MP4 alike. A
//!   start past the end is refused when the container states its length, and
//!   is the (empty) end of the stream when it doesn't.

mod common;

use std::{
    io::Cursor,
    sync::{Arc, LazyLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use actix_web::{App, http::StatusCode, test, web};
use common::{
    NoSleep,
    googlevideo::{GOOGLEVIDEO, PlayerOnly, ScriptedExtractor, extracted},
};
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{Chain, models::PortKind, nodes::CaptureSink};
use moosicbox_media_api::MediaApis;
use moosicbox_video_api::VideoApi;
use moosicbox_youtube::{
    YoutubeVideoApi,
    auth::{AuthOptions, YoutubeAuths, oauth::OAuthClient},
    extract::{ExtractError, StreamCache, UnavailableReason},
};
use pretty_assertions::assert_eq;
use symphonia::core::formats::probe::Hint;

/// The largest range googlevideo serves at full speed that the server asks for.
const CHUNK: usize = 10 * 1024 * 1024;

// Every test plays videos and a profile of its own: the server's source cache
// is shared, and each test runs on its own runtime.

/// A 25 MiB stream (three ranges), passed through as it is.
const LONG: &str = "longvideo01";
/// A long stream whose first URL googlevideo refuses after its first range.
const REFUSED: &str = "refused0001";
/// A long stream whose every URL googlevideo refuses after its first range.
const OUTDATED: &str = "outdated001";

/// Decoded frames of the fixtures (`audio_decoder/tests/youtube_formats.rs`).
const OPUS_FRAMES: usize = 369_600;
const AAC_FRAMES: usize = 340_992;

fn media(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/media/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

/// 25 MiB of bytes that differ at every offset a range could start at.
static LONG_BYTES: LazyLock<Vec<u8>> = LazyLock::new(|| {
    (0..25 * 1024 * 1024_u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect()
});

/// One profile's provider over the scripted extractor and its stream cache.
struct Profile {
    name: String,
    api: YoutubeVideoApi,
    extractor: Arc<ScriptedExtractor>,
}

/// A fresh profile `name` of the server, its `YouTube` provider resolving
/// through a scripted extractor.
async fn profile(name: &str) -> Profile {
    // The provider's clock is simulated: run it at the wall clock, which file
    // serving reads URL expiry against.
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    switchy_time::simulator::set_epoch_offset(u64::try_from(now.as_millis()).unwrap());
    switchy_time::simulator::set_step_multiplier(0);
    switchy_time::simulator::reset_step();

    let database = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library(&*database).await.unwrap();
    let db: switchy_database::profiles::LibraryDatabase = Arc::new(database).into();
    let auths = YoutubeAuths::new(AuthOptions::new(OAuthClient::http(Duration::from_secs(1))));
    let auth = auths.get(name, &db).await.unwrap();
    let extractor = Arc::new(ScriptedExtractor::default());
    let api = YoutubeVideoApi::builder(auth, Arc::new(StreamCache::new(extractor.clone())))
        .transport(Arc::new(PlayerOnly::default()))
        .sleeper(Arc::new(NoSleep::default()))
        .build()
        .await
        .unwrap();
    moosicbox_profiles::PROFILES.add(name.to_string());
    moosicbox_media_api::profiles::PROFILES.upsert(
        name.to_string(),
        MediaApis::from_apis(
            [],
            [Arc::new(Box::new(api.clone().cached()) as Box<dyn VideoApi>)],
        ),
    );
    Profile {
        name: name.to_string(),
        api,
        extractor,
    }
}

/// Where googlevideo serves `id`'s `n`th extraction's stream.
fn path(id: &str, n: usize) -> String {
    format!("/videoplayback/{id}?n={n}")
}

impl Profile {
    /// Scripts `id`'s extractions: one per stream, the captured format
    /// `format_id` at a googlevideo URL serving `bytes` (refusing `GET`s after
    /// `refuse_after`), sized by the extraction when `sized`.
    fn script(
        &self,
        id: &str,
        format_id: &str,
        streams: Vec<(Vec<u8>, Option<usize>)>,
        sized: bool,
    ) {
        let extractions = streams
            .into_iter()
            .enumerate()
            .map(|(i, (bytes, refuse_after))| {
                let size = sized.then_some(bytes.len() as u64);
                let url = GOOGLEVIDEO.serve(&path(id, i + 1), bytes, refuse_after);
                extracted(id, format_id, url, size)
            })
            .collect();
        self.extractor.script(id, extractions);
    }
}

struct Response {
    status: StatusCode,
    headers: actix_web::http::header::HeaderMap,
    /// The body, or why it broke off.
    body: Result<Vec<u8>, String>,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    fn bytes(&self) -> &[u8] {
        self.body.as_deref().expect("the body broke off")
    }
}

/// The `/files` routes.
macro_rules! app {
    () => {
        test::init_service(
            App::new().service(moosicbox_files::api::bind_services(web::scope("/files"))),
        )
        .await
    };
}

/// `GET`s `$uri` from `$app` for profile `$profile`, with request headers `$headers`.
macro_rules! get {
    ($app:expr, $profile:expr, $uri:expr, [$($header:expr),* $(,)?] $(,)?) => {{
        let uri: &str = &$uri;
        let request = test::TestRequest::get()
            .uri(uri)
            .insert_header(("moosicbox-profile", $profile.name.as_str()))
            $(.insert_header($header))*
            .to_request();
        let response = test::call_service(&$app, request).await;
        let status = response.status();
        let headers = response.headers().clone();
        let body = actix_web::body::to_bytes(response.into_body())
            .await
            .map(|bytes| bytes.to_vec())
            .map_err(|error| error.to_string());
        Response {
            status,
            headers,
            body,
        }
    }};
    ($app:expr, $profile:expr, $uri:expr $(,)?) => {
        get!($app, $profile, $uri, [])
    };
}

fn uri(id: &str, rest: &str) -> String {
    format!("/files/media?type=VIDEO&id={id}&source=Youtube&quality=HIGHEST{rest}")
}

/// Decodes a body in `extension`'s container to its frame count (stereo).
fn frames(bytes: &[u8], extension: &str) -> usize {
    let mut hint = Hint::new();
    hint.with_extension(extension);
    let mut chain = Chain::new(SymphoniaDemuxer::new(
        Box::new(Cursor::new(bytes.to_vec())),
        hint,
    ));
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let mut segment = chain.into_segment(sink).unwrap();
    segment.run_to_end().unwrap();
    captured.take_interleaved().len() / 2
}

/// Every `GET` asked for a bounded range of at most [`CHUNK`] bytes.
fn assert_bounded(ranges: &[String]) {
    for range in ranges.iter().filter(|range| *range != "HEAD") {
        let (first, last) = range
            .strip_prefix("bytes=")
            .and_then(|range| range.split_once('-'))
            .unwrap_or_else(|| panic!("not a range: {range}"));
        let (first, last) = (
            first.parse::<usize>().unwrap(),
            last.parse::<usize>()
                .unwrap_or_else(|_| panic!("open-ended: {range}")),
        );
        assert!(last - first < CHUNK, "{range} is more than 10 MiB");
    }
}

fn opus() -> Vec<u8> {
    media("sine_sweep_251.webm")
}

fn aac() -> Vec<u8> {
    media("sine_sweep_140.m4a")
}

#[test_log::test(actix_web::test)]
async fn passthrough_serves_the_format_as_it_is_with_the_clients_ranges() {
    let profile = profile("youtube_playback_passthrough").await;
    let app = app!();

    for (id, format_id, file, content_type) in [
        ("opus251pass", "251", opus(), "audio/webm"),
        ("aac140passt", "140", aac(), "audio/mp4"),
    ] {
        profile.script(id, format_id, vec![(file.clone(), None)], true);

        let played = get!(app, profile, uri(id, ""));
        assert_eq!(played.status, StatusCode::OK, "{id}");
        assert_eq!(played.header("content-type"), Some(content_type), "{id}");
        assert_eq!(played.header("accept-ranges"), Some("bytes"), "{id}");
        assert_eq!(
            played.header("x-moosicbox-transcode-tier"),
            Some("passthrough")
        );
        assert_eq!(played.header("x-moosicbox-source-origin"), Some("Youtube"));
        assert!(
            played.bytes() == file.as_slice(),
            "{id}: not the format's bytes"
        );

        // A client's range is the source's bytes there.
        let ranged = get!(app, profile, uri(id, ""), [("range", "bytes=1000-1999")]);
        assert_eq!(ranged.status, StatusCode::PARTIAL_CONTENT, "{id}");
        assert_eq!(
            ranged.header("content-range"),
            Some(format!("bytes 1000-1999/{}", file.len()).as_str())
        );
        assert!(ranged.bytes() == &file[1000..2000], "{id}");
        let tail = get!(app, profile, uri(id, ""), [("range", "bytes=-100")]);
        assert_eq!(tail.status, StatusCode::PARTIAL_CONTENT, "{id}");
        assert!(tail.bytes() == &file[file.len() - 100..], "{id}");
        let past = get!(
            app,
            profile,
            uri(id, ""),
            [("range", format!("bytes={}-", file.len()))]
        );
        assert_eq!(past.status, StatusCode::RANGE_NOT_SATISFIABLE, "{id}");

        // googlevideo was only asked for bounded ranges: the whole file, and
        // the client's ranges as they were.
        let ranges = GOOGLEVIDEO.ranges(&path(id, 1));
        assert_bounded(&ranges);
        assert_eq!(
            ranges,
            [
                format!("bytes=0-{}", file.len() - 1),
                "bytes=1000-1999".to_string(),
                format!("bytes={}-{}", file.len() - 100, file.len() - 1),
            ],
            "{id}"
        );
        // Resolved once: the extraction is cached.
        assert_eq!(profile.extractor.calls(id), 1, "{id}");
    }
}

#[test_log::test(actix_web::test)]
async fn a_long_stream_is_fetched_in_bounded_ranges() {
    let profile = profile("youtube_playback_long").await;
    // No size from the extractor: googlevideo is asked
    profile.script(LONG, "251", vec![(LONG_BYTES.clone(), None)], false);
    let app = app!();
    let len = LONG_BYTES.len();

    let played = get!(app, profile, uri(LONG, ""));

    // Sized: served with its length (byte ranges are offered).
    assert_eq!(played.status, StatusCode::OK);
    assert_eq!(played.header("accept-ranges"), Some("bytes"));
    assert!(played.bytes() == LONG_BYTES.as_slice());
    // Sized with a one-byte range (the extractor didn't know), then fetched
    // 10 MiB at a time.
    assert_eq!(
        GOOGLEVIDEO.ranges(&path(LONG, 1)),
        [
            "bytes=0-0".to_string(),
            format!("bytes=0-{}", CHUNK - 1),
            format!("bytes={CHUNK}-{}", 2 * CHUNK - 1),
            format!("bytes={}-{}", 2 * CHUNK, len - 1),
        ]
    );

    // A client range across a boundary is one request of its own bytes.
    let ranged = get!(
        app,
        profile,
        uri(LONG, ""),
        [("range", format!("bytes={}-{}", CHUNK - 10, CHUNK + 9))]
    );
    assert_eq!(ranged.status, StatusCode::PARTIAL_CONTENT);
    assert!(ranged.bytes() == &LONG_BYTES[CHUNK - 10..CHUNK + 10]);
    let ranges = GOOGLEVIDEO.ranges(&path(LONG, 1));
    assert_eq!(
        ranges.last().unwrap(),
        &format!("bytes={}-{}", CHUNK - 10, CHUNK + 9)
    );
    assert_bounded(&ranges);
    assert_eq!(profile.extractor.calls(LONG), 1);
}

#[test_log::test(actix_web::test)]
async fn a_403_mid_stream_extracts_again_and_resumes_at_the_byte_offset() {
    let profile = profile("youtube_playback_refused").await;
    // The first URL is refused after its first range.
    profile.script(
        REFUSED,
        "251",
        vec![(LONG_BYTES.clone(), Some(1)), (LONG_BYTES.clone(), None)],
        true,
    );
    let app = app!();

    let played = get!(app, profile, uri(REFUSED, ""));

    assert_eq!(played.status, StatusCode::OK);
    assert!(
        played.bytes() == LONG_BYTES.as_slice(),
        "the stream resumed at another offset"
    );
    // The first URL served its first range and was refused at the second;
    // the video was extracted again and the stream went on from the byte it
    // had reached, at the new URL.
    assert_eq!(
        GOOGLEVIDEO.ranges(&path(REFUSED, 1)),
        [
            format!("bytes=0-{}", CHUNK - 1),
            format!("bytes={CHUNK}-{}", 2 * CHUNK - 1),
        ]
    );
    assert_eq!(
        GOOGLEVIDEO.ranges(&path(REFUSED, 2)),
        [
            format!("bytes={CHUNK}-{}", 2 * CHUNK - 1),
            format!("bytes={}-{}", 2 * CHUNK, LONG_BYTES.len() - 1),
        ]
    );
    assert_eq!(profile.extractor.calls(REFUSED), 2);
    assert!(!profile.api.streams().is_outdated());

    // The new URL is what plays next time, without another extraction.
    let again = get!(app, profile, uri(REFUSED, ""), [("range", "bytes=0-99")]);
    assert_eq!(again.status, StatusCode::PARTIAL_CONTENT);
    assert!(again.bytes() == &LONG_BYTES[..100]);
    assert_eq!(
        GOOGLEVIDEO.ranges(&path(REFUSED, 2)).last().unwrap(),
        "bytes=0-99"
    );
    assert_eq!(profile.extractor.calls(REFUSED), 2);
}

/// A player skips what gets a 4xx, and waits for a server that answers 5xx.
#[test_log::test(actix_web::test)]
async fn an_unavailable_video_is_not_the_servers_failure() {
    let profile = profile("youtube_playback_unavailable").await;
    let message = "Private video".to_string();
    let reason = UnavailableReason::Private;
    for (id, error, status) in [
        (
            "private0001",
            ExtractError::Unavailable { reason, message },
            StatusCode::NOT_FOUND,
        ),
        (
            "ratelimit01",
            ExtractError::RateLimited {
                message: "Too many requests".into(),
            },
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ] {
        profile.extractor.fail(id, error);
        let app = app!();
        assert_eq!(get!(app, profile, uri(id, "")).status, status, "{id}");
    }
}

#[test_log::test(actix_web::test)]
async fn a_403_after_a_fresh_extraction_reports_an_outdated_extractor() {
    let profile = profile("youtube_playback_outdated").await;
    // Both URLs are refused: the second from the first range it's asked for.
    profile.script(
        OUTDATED,
        "251",
        vec![(LONG_BYTES.clone(), Some(1)), (LONG_BYTES.clone(), Some(0))],
        true,
    );
    let app = app!();

    let played = get!(app, profile, uri(OUTDATED, ""));

    // The response started, then broke off rather than looking complete.
    assert_eq!(played.status, StatusCode::OK);
    assert!(played.body.is_err(), "the body ended as if complete");
    // Extracted again once, never retried after that.
    assert_eq!(profile.extractor.calls(OUTDATED), 2);
    assert_eq!(
        GOOGLEVIDEO.ranges(&path(OUTDATED, 2)),
        [format!("bytes={CHUNK}-{}", 2 * CHUNK - 1)]
    );
    assert!(profile.api.streams().is_outdated());
    let status = profile.api.streams().status().await;
    assert!(status.outdated);
    assert!(status.error.unwrap().contains("update the extractor"));
}

#[test_log::test(actix_web::test)]
async fn a_transcode_is_the_format_asked_for() {
    let profile = profile("youtube_playback_transcode").await;
    let app = app!();

    for (id, format_id, file, frames_in_full) in [
        ("opus251tran", "251", opus(), OPUS_FRAMES),
        ("aac140trans", "140", aac(), AAC_FRAMES),
    ] {
        profile.script(id, format_id, vec![(file, None)], true);

        // As a UPnP renderer asks: the format it plays, with DLNA headers.
        let flac = get!(
            app,
            profile,
            uri(id, "&format=FLAC"),
            [
                ("getcontentFeatures.dlna.org", "1"),
                ("transferMode.dlna.org", "Streaming"),
            ]
        );
        assert_eq!(flac.status, StatusCode::OK, "{id}");
        assert_eq!(flac.header("content-type"), Some("audio/flac"), "{id}");
        assert_eq!(flac.header("x-moosicbox-served-format"), Some("FLAC"));
        assert!(
            flac.header("contentFeatures.dlna.org").is_some(),
            "{id}: no DLNA features"
        );
        assert_eq!(frames(flac.bytes(), "flac"), frames_in_full, "{id}");

        let mp3 = get!(app, profile, uri(id, "&format=MP3&bitrate=128"));
        assert_eq!(mp3.status, StatusCode::OK, "{id}");
        assert_eq!(mp3.header("content-type"), Some("audio/mpeg"), "{id}");
        assert!(frames(mp3.bytes(), "mp3") >= frames_in_full, "{id}");

        assert_bounded(&GOOGLEVIDEO.ranges(&path(id, 1)));
    }
}

#[test_log::test(actix_web::test)]
async fn a_time_seek_starts_on_the_exact_frame() {
    let profile = profile("youtube_playback_seek").await;
    let app = app!();

    // 4 s at 48 kHz (Opus) and 44.1 kHz (AAC).
    for (id, format_id, file, frames_in_full, seek_frames, past_the_end) in [
        // The WebM doesn't state its length: a start past it is the end.
        (
            "opus251seek",
            "251",
            opus(),
            OPUS_FRAMES,
            192_000,
            StatusCode::OK,
        ),
        // The MP4 does: a transcode can't start past it.
        (
            "aac140seeks",
            "140",
            aac(),
            AAC_FRAMES,
            176_400,
            StatusCode::RANGE_NOT_SATISFIABLE,
        ),
    ] {
        profile.script(id, format_id, vec![(file, None)], true);

        let seeked = get!(app, profile, uri(id, "&format=FLAC&seek=4"));
        assert_eq!(seeked.status, StatusCode::OK, "{id}");
        assert_eq!(
            seeked.header("x-moosicbox-transcode-tier"),
            Some("time-seek"),
            "{id}"
        );
        assert_eq!(
            frames(seeked.bytes(), "flac"),
            frames_in_full - seek_frames,
            "{id}"
        );

        // Past the end: never a broken stream.
        let past = get!(app, profile, uri(id, "&format=FLAC&seek=600"));
        assert_eq!(past.status, past_the_end, "{id}");
        assert!(past.body.is_ok(), "{id}: {:?}", past.body);

        assert_bounded(&GOOGLEVIDEO.ranges(&path(id, 1)));
    }
}
