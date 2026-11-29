#![cfg(all(
    feature = "api",
    feature = "track-range",
    feature = "encoder-flac",
    feature = "encoder-mp3"
))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! The `/track` response (spec/audio-pipeline Phase 7): exact byte ranges on passthrough
//! (K3), streamed transcodes that never fake a length (K2), and time seeks that start the
//! decode at the requested position (Tier 1).

use std::{io::Cursor, time::Duration};

use actix_web::http::StatusCode;
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{
    Chain, SeekTarget,
    models::{Epoch, PortKind},
    nodes::CaptureSink,
};
use moosicbox_files::{api::track_response, range::parse_range_header};
use moosicbox_music_api::models::TrackSource;
use moosicbox_music_models::{ApiSource, AudioFormat, TrackApiSource};
use symphonia::core::formats::probe::Hint;

const FLAC: &str = "sine_s16_44100_stereo.flac";

fn fixture(name: &str) -> String {
    format!(
        "{}/../audio_pipeline/test_fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn local(name: &str) -> TrackSource {
    TrackSource::LocalFilePath {
        path: fixture(name),
        format: AudioFormat::Flac,
        track_id: None,
        source: TrackApiSource::Api(ApiSource::library()),
    }
}

struct Response {
    status: StatusCode,
    headers: actix_web::http::header::HeaderMap,
    body: Vec<u8>,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }
}

async fn get(
    format: AudioFormat,
    seek: Option<Duration>,
    range: Option<&str>,
    size: Option<u64>,
) -> Response {
    let range = range.map(|value| parse_range_header(value).unwrap()[0]);
    let response = track_response(&local(FLAC), format, seek, range, size)
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = actix_web::body::to_bytes(response.into_body())
        .await
        .map_err(|error| error.to_string())
        .unwrap()
        .to_vec();
    Response {
        status,
        headers,
        body,
    }
}

/// Decodes `bytes` to interleaved samples.
fn decode(bytes: Vec<u8>, extension: &str, from: Option<Duration>) -> Vec<f32> {
    let mut hint = Hint::new();
    hint.with_extension(extension);
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let mut segment = chain.into_segment(sink).unwrap();
    if let Some(from) = from {
        segment.seek(SeekTarget::Time(from), Epoch(1)).unwrap();
    }
    segment.run_to_end().unwrap();
    captured.take_interleaved()
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn passthrough_ranges_are_exact() {
    let file = std::fs::read(fixture(FLAC)).unwrap();
    let len = file.len() as u64;
    let format = AudioFormat::Source;

    let whole = get(format, None, None, Some(len)).await;
    assert_eq!(whole.status, StatusCode::OK);
    assert_eq!(whole.header("accept-ranges"), Some("bytes"));
    assert_eq!(
        whole.header("x-moosicbox-transcode-tier"),
        Some("passthrough")
    );
    assert_eq!(whole.header("content-type"), Some("audio/flac"));
    assert!(whole.body == file);

    for (header, start, end) in [
        ("bytes=0-0", 0, 1),
        ("bytes=10-19", 10, 20),
        ("bytes=-5", len - 5, len),
        ("bytes=100-", 100, len),
        ("bytes=100-999999999", 100, len),
    ] {
        let response = get(format, None, Some(header), Some(len)).await;
        assert_eq!(response.status, StatusCode::PARTIAL_CONTENT, "{header}");
        assert_eq!(
            response.header("content-range"),
            Some(format!("bytes {start}-{}/{len}", end - 1).as_str()),
            "{header}"
        );
        assert!(
            response.body == file[usize::try_from(start).unwrap()..usize::try_from(end).unwrap()],
            "{header}: {} bytes",
            response.body.len()
        );
    }

    let outside = get(format, None, Some(&format!("bytes={len}-")), Some(len)).await;
    assert_eq!(outside.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        outside.header("content-range"),
        Some(format!("bytes */{len}").as_str())
    );
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_transcode_streams_without_a_fake_length() {
    // A Range header on a transcode of unknown length is ignored: a 200 with the whole
    // body, no Content-Range, and byte ranges not advertised (K2).
    let response = get(AudioFormat::Mp3, None, Some("bytes=100-199"), None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.header("content-range"), None);
    assert_eq!(response.header("content-length"), None);
    assert_eq!(response.header("accept-ranges"), Some("none"));
    assert_eq!(
        response.header("x-moosicbox-transcode-tier"),
        Some("time-seek")
    );
    assert_eq!(response.header("content-type"), Some("audio/mpeg"));
    let samples = decode(response.body, "mp3", None);
    assert!(samples.len() / 2 >= 88_200, "{} frames", samples.len() / 2);
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_time_seek_starts_the_audio_at_the_requested_position() {
    // FLAC to FLAC from 1 s: lossless, so the body is exactly the source's audio from 1 s.
    let response = get(AudioFormat::Flac, Some(Duration::from_secs(1)), None, None).await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        response.header("x-moosicbox-transcode-tier"),
        Some("time-seek")
    );
    let served = decode(response.body, "flac", None);
    let source = decode(
        std::fs::read(fixture(FLAC)).unwrap(),
        "flac",
        Some(Duration::from_secs(1)),
    );
    assert_eq!(served.len(), 44_100 * 2);
    assert!(
        served == source,
        "the served audio differs from the source after 1 s"
    );
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_time_seek_past_the_end_is_not_satisfiable() {
    let error = track_response(
        &local(FLAC),
        AudioFormat::Flac,
        Some(Duration::from_secs(60)),
        None,
        None,
    )
    .await
    .err()
    .unwrap();
    assert_eq!(
        error.as_response_error().status_code(),
        StatusCode::RANGE_NOT_SATISFIABLE,
        "{error}"
    );
}
