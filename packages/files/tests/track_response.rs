#![cfg(all(
    feature = "api",
    feature = "track-range",
    feature = "encoder-aac",
    feature = "encoder-flac",
    feature = "encoder-mp3"
))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! The `/track` response (spec/audio-pipeline Phase 7): exact byte ranges on passthrough
//! (K3), streamed transcodes that never fake a length (K2), time seeks that start the
//! decode at the requested position (Tier 1), and exact lengths and ranges for transcodes
//! with a fixed byte layout (Tier 2).

use std::{io::Cursor, time::Duration};

use actix_web::http::StatusCode;
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{
    Chain, SeekTarget,
    models::{Epoch, PortKind},
    nodes::CaptureSink,
};
use moosicbox_files::{api::track_response, range::parse_range_header};
use moosicbox_music_api::models::{MediaRef, MediaStreamSource, StreamFormat};
use moosicbox_music_models::{ApiSource, AudioFormat, PlaybackQuality, TrackApiSource};
use symphonia::core::formats::probe::Hint;

const FLAC: &str = "sine_s16_44100_stereo.flac";

fn fixture(name: &str) -> String {
    format!(
        "{}/../audio_pipeline/test_fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn local(name: &str) -> MediaStreamSource {
    local_flac(name)
}

fn local_flac(name: &str) -> MediaStreamSource {
    local_as(name, AudioFormat::Flac)
}

fn local_as(name: &str, format: AudioFormat) -> MediaStreamSource {
    MediaStreamSource::LocalFilePath {
        path: fixture(name),
        format: StreamFormat::from_audio_format(format).unwrap_or_else(StreamFormat::unknown_audio),
        media: MediaRef::track(0, TrackApiSource::Api(ApiSource::library())),
    }
}

struct Response {
    status: StatusCode,
    headers: actix_web::http::header::HeaderMap,
    /// The body's declared length (the `Content-Length` actix sends), `None` if chunked.
    length: Option<u64>,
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
    get_file(FLAC, format, seek, range, size).await
}

async fn get_file(
    name: &str,
    format: impl Into<PlaybackQuality>,
    seek: Option<Duration>,
    range: Option<&str>,
    size: Option<u64>,
) -> Response {
    get_source(&local(name), format, seek, range, size).await
}

async fn get_source(
    source: &MediaStreamSource,
    format: impl Into<PlaybackQuality>,
    seek: Option<Duration>,
    range: Option<&str>,
    size: Option<u64>,
) -> Response {
    let range = range.map(|value| parse_range_header(value).unwrap()[0]);
    let response = track_response(source, format, seek, range, size)
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let length = match actix_web::body::MessageBody::size(response.body()) {
        actix_web::body::BodySize::Sized(length) => Some(length),
        _ => None,
    };
    let body = actix_web::body::to_bytes(response.into_body())
        .await
        .map_err(|error| error.to_string())
        .unwrap()
        .to_vec();
    Response {
        status,
        headers,
        length,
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
    assert_eq!(whole.length, Some(len));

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
async fn a_time_seeked_transcode_streams_without_a_fake_length() {
    // A transcode from a start time has no known length: a Range header is ignored (a 200
    // with the whole body), with no Content-Range and byte ranges not advertised (K2).
    let response = get(
        AudioFormat::Aac,
        Some(Duration::from_millis(500)),
        Some("bytes=100-199"),
        None,
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.header("content-range"), None);
    assert_eq!(
        response.length, None,
        "a transcode of unknown length is chunked"
    );
    assert_eq!(response.header("accept-ranges"), Some("none"));
    assert_eq!(
        response.header("x-moosicbox-transcode-tier"),
        Some("time-seek")
    );
    assert_eq!(response.header("content-type"), Some("audio/aac"));
    let samples = decode(response.body, "aac", None);
    assert!(samples.len() / 2 >= 66_150, "{} frames", samples.len() / 2);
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

/// Byte offsets to request ranges at: frame boundaries, frame middles, the edges.
fn range_starts(len: u64) -> Vec<u64> {
    let mut starts = vec![
        0,
        1,
        959,
        960,
        961,
        len / 3,
        len / 2 + 17,
        len - 961,
        len - 1,
    ];
    starts.retain(|start| *start < len);
    starts
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn an_mp3_transcode_of_a_lossless_file_has_exact_ranges() {
    // A 48 kHz source needs no resampling, so every range is the matching slice of the
    // whole response, byte for byte.
    let name = "sine_s16_48000_mono.flac";
    let whole = get_file(name, AudioFormat::Mp3, None, None, None).await;
    assert_eq!(whole.status, StatusCode::OK);
    assert_eq!(
        whole.header("x-moosicbox-transcode-tier"),
        Some("range-addressable")
    );
    assert_eq!(whole.header("accept-ranges"), Some("bytes"));
    assert_eq!(whole.header("content-type"), Some("audio/mpeg"));
    let len = whole.body.len() as u64;
    assert_eq!(whole.length, Some(len));
    // 2 s at 48 kHz: 84 frames for 96000 samples, plus the delay frame, 960 bytes each.
    assert_eq!(len, 85 * 960);
    assert!(decode(whole.body.clone(), "mp3", None).len() >= 96_000);

    for start in range_starts(len) {
        for end in [start + 1, start + 1_000, len] {
            let end = end.min(len);
            let header = format!("bytes={start}-{}", end - 1);
            let part = get_file(name, AudioFormat::Mp3, None, Some(&header), None).await;
            assert_eq!(part.status, StatusCode::PARTIAL_CONTENT, "{header}");
            assert_eq!(
                part.header("content-range"),
                Some(format!("bytes {start}-{}/{len}", end - 1).as_str())
            );
            assert_eq!(part.length, Some(end - start), "{header}");
            let expected =
                &whole.body[usize::try_from(start).unwrap()..usize::try_from(end).unwrap()];
            assert!(
                part.body == expected,
                "{header}: the range differs from the whole"
            );
        }
    }

    let outside = get_file(
        name,
        AudioFormat::Mp3,
        None,
        Some(&format!("bytes={len}-")),
        None,
    )
    .await;
    assert_eq!(outside.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        outside.header("content-range"),
        Some(format!("bytes */{len}").as_str())
    );
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_requested_bitrate_reaches_the_encoder() {
    let name = "sine_s16_48000_mono.flac";
    for (kbps, frame_len) in [(128, 384), (192, 576), (320, 960)] {
        let quality = PlaybackQuality::new(AudioFormat::Mp3).with_bitrate(Some(kbps));
        let whole = get_file(name, quality, None, None, None).await;
        assert_eq!(whole.status, StatusCode::OK);
        assert_eq!(
            whole.header("x-moosicbox-transcode-tier"),
            Some("range-addressable")
        );
        // 85 constant-bitrate frames, as at the default 320 kbps.
        assert_eq!(whole.body.len(), 85 * frame_len, "{kbps} kbps");
        assert_eq!(whole.length, Some(85 * frame_len as u64));
    }
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_bitrate_re_encodes_a_source_already_in_the_format() {
    let source = local_as("sine_44100_stereo_cbr320.mp3", AudioFormat::Mp3);
    let file = std::fs::read(fixture("sine_44100_stereo_cbr320.mp3")).unwrap();

    let same = get_source(&source, AudioFormat::Mp3, None, None, None).await;
    assert_eq!(
        same.header("x-moosicbox-transcode-tier"),
        Some("passthrough")
    );
    assert!(same.body == file);

    let quality = PlaybackQuality::new(AudioFormat::Mp3).with_bitrate(Some(128));
    let lower = get_source(&source, quality, None, None, None).await;
    assert_eq!(lower.status, StatusCode::OK);
    assert_ne!(
        lower.header("x-moosicbox-transcode-tier"),
        Some("passthrough")
    );
    assert_eq!(lower.header("content-type"), Some("audio/mpeg"));
    assert!(
        lower.body.len() * 2 < file.len(),
        "128 kbps is {} bytes; the 320 kbps source is {}",
        lower.body.len(),
        file.len()
    );
    assert!(!decode(lower.body, "mp3", None).is_empty());
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_resampled_mp3_transcode_keeps_exact_lengths_and_frame_positions() {
    // 44.1 kHz is resampled to the profile's 48 kHz: lengths stay exact and every frame
    // header is where the whole response has it.
    let whole = get(AudioFormat::Mp3, None, None, None).await;
    assert_eq!(
        whole.header("x-moosicbox-transcode-tier"),
        Some("range-addressable")
    );
    let len = whole.body.len() as u64;
    assert_eq!(whole.length, Some(len));
    for start in range_starts(len) {
        let part = get(
            AudioFormat::Mp3,
            None,
            Some(&format!("bytes={start}-")),
            None,
        )
        .await;
        assert_eq!(part.body.len() as u64, len - start, "from {start}");
        let first_frame = start.div_ceil(960) * 960;
        for frame in (first_frame..len).step_by(960) {
            let at = usize::try_from(frame - start).unwrap();
            let full = usize::try_from(frame).unwrap();
            assert_eq!(
                part.body[at..at + 4],
                whole.body[full..full + 4],
                "frame at {frame}"
            );
        }
    }
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_transcode_without_a_fixed_layout_is_shared_and_exact_once_complete() {
    use moosicbox_files::files::shared_run::SharedRuns;

    let name = "gapless_same_a_44100.flac";
    let whole = get_file(name, AudioFormat::Aac, None, None, None).await;
    assert_eq!(whole.status, StatusCode::OK);
    assert_eq!(
        whole.header("x-moosicbox-transcode-tier"),
        Some("shared-run")
    );
    assert_eq!(whole.header("content-type"), Some("audio/aac"));
    assert!(!decode(whole.body.clone(), "aac", None).is_empty());
    let len = whole.body.len() as u64;

    // The whole body was read, so the run is complete: exact lengths and ranges.
    let run = SharedRuns::global().get_or_start(&local(name), AudioFormat::Aac);
    assert_eq!(run.progress().complete_len(), Some(len));
    // The size a transcode reports once its run is complete (K4: without encoding it).
    assert_eq!(
        SharedRuns::global().complete_len(&local(name), AudioFormat::Aac),
        Some(len)
    );
    for (header, start, end) in [
        ("bytes=100-199", 100, 200),
        ("bytes=-10", len - 10, len),
        ("bytes=1000-", 1_000, len),
    ] {
        let part = get_file(name, AudioFormat::Aac, None, Some(header), None).await;
        assert_eq!(part.status, StatusCode::PARTIAL_CONTENT, "{header}");
        assert_eq!(
            part.header("content-range"),
            Some(format!("bytes {start}-{}/{len}", end - 1).as_str())
        );
        assert_eq!(part.length, Some(end - start));
        assert!(
            part.body == whole.body[usize::try_from(start).unwrap()..usize::try_from(end).unwrap()],
            "{header}"
        );
    }
    let outside = get_file(
        name,
        AudioFormat::Aac,
        None,
        Some(&format!("bytes={len}-")),
        None,
    )
    .await;
    assert_eq!(outside.status, StatusCode::RANGE_NOT_SATISFIABLE);
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn concurrent_and_late_requests_share_one_decode() {
    use futures::StreamExt as _;
    use moosicbox_files::files::shared_run::{DEFAULT_BUDGET, SharedRuns};

    async fn collect(
        run: std::sync::Arc<moosicbox_files::files::shared_run::SharedRun>,
    ) -> Vec<u8> {
        let mut stream = std::pin::pin!(run.read(0, None));
        let mut out = vec![];
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk.unwrap());
        }
        out
    }

    let runs = std::sync::Arc::new(SharedRuns::new(DEFAULT_BUDGET));
    let source = local("gapless_same_b_44100.flac");
    let readers: Vec<_> = (0..3)
        .map(|_| {
            switchy_async::runtime::Handle::current()
                .spawn(collect(runs.get_or_start(&source, AudioFormat::Mp3)))
        })
        .collect();
    let mut bodies = vec![];
    for reader in readers {
        bodies.push(reader.await.unwrap());
    }
    let late = collect(runs.get_or_start(&source, AudioFormat::Mp3)).await;
    assert_eq!(runs.runs_started(), 1, "every request shares one run");
    assert!(!late.is_empty());
    assert!(bodies.iter().all(|body| *body == late));
}
