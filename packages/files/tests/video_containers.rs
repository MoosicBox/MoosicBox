#![cfg(all(
    feature = "api",
    feature = "decoder-aac",
    feature = "decoder-opus",
    feature = "encoder-flac"
))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Sources that hold video (spec/media Phase 2): Opus in `WebM` after a VP9 track and AAC
//! in MP4 after an H.264 track play their audio through the server's pipeline, from the
//! start and from a time seek, and pass through as the video container they are.
//!
//! The fixtures are the Phase 0 spike's (`audio_decoder/tests/fixtures/README.md`): 2 s
//! of a 48 kHz stereo sine with a 32x32 video track first.

use std::{io::Cursor, time::Duration};

use actix_web::http::StatusCode;
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{Chain, models::PortKind, nodes::CaptureSink};
use moosicbox_files::api::track_response;
use moosicbox_music_api::models::{
    AudioCodec, ContainerFormat, MediaOrigin, MediaRef, MediaStreamSource, StreamFormat,
    VideoCodec, VideoStreamInfo,
};
use moosicbox_music_models::AudioFormat;
use symphonia::core::formats::probe::Hint;

const RATE: usize = 48_000;

fn fixture(name: &str) -> String {
    format!(
        "{}/../audio_decoder/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}

/// The video fixtures, as a source describes them.
fn sources() -> [(&'static str, MediaStreamSource, &'static str); 2] {
    [
        (
            "vp9_opus.webm",
            MediaStreamSource::LocalFilePath {
                path: fixture("vp9_opus.webm"),
                format: StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus)
                    .with_video(VideoStreamInfo::new(VideoCodec::Vp9)),
                media: MediaRef::video("vp9_opus", MediaOrigin::Local),
            },
            "video/webm",
        ),
        (
            "h264_aac.mp4",
            MediaStreamSource::LocalFilePath {
                path: fixture("h264_aac.mp4"),
                format: StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac)
                    .with_video(VideoStreamInfo::new(VideoCodec::H264)),
                media: MediaRef::video("h264_aac", MediaOrigin::Local),
            },
            "video/mp4",
        ),
    ]
}

struct Response {
    status: StatusCode,
    content_type: Option<String>,
    tier: Option<String>,
    body: Vec<u8>,
}

async fn get(source: &MediaStreamSource, format: AudioFormat, seek: Option<Duration>) -> Response {
    let response = track_response(source, format, seek, None, None)
        .await
        .unwrap();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    let content_type = header("content-type");
    let tier = header("x-moosicbox-transcode-tier");
    let status = response.status();
    let body = actix_web::body::to_bytes(response.into_body())
        .await
        .map_err(|error| error.to_string())
        .unwrap()
        .to_vec();
    Response {
        status,
        content_type,
        tier,
        body,
    }
}

/// Decodes a FLAC body to interleaved stereo samples.
fn decode_flac(bytes: Vec<u8>) -> Vec<f32> {
    let mut hint = Hint::new();
    hint.with_extension("flac");
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    let mut segment = chain.into_segment(sink).unwrap();
    segment.run_to_end().unwrap();
    captured.take_interleaved()
}

fn peak(samples: &[f32]) -> f32 {
    samples
        .iter()
        .fold(0.0, |peak, sample| peak.max(sample.abs()))
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn the_audio_of_a_video_source_plays() {
    for (name, source, _) in sources() {
        let response = get(&source, AudioFormat::Flac, None).await;
        assert_eq!(response.status, StatusCode::OK, "{name}");
        assert_eq!(
            response.content_type.as_deref(),
            Some("audio/flac"),
            "{name}"
        );
        let frames = decode_flac(response.body).len() / 2;
        // 2 s of audio, plus the codec's priming/padding the decoder keeps.
        assert!(
            (2 * RATE..=2 * RATE + 2_048).contains(&frames),
            "{name}: {frames} frames"
        );
    }
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn the_audio_of_a_video_source_seeks() {
    for (name, source, _) in sources() {
        let response = get(&source, AudioFormat::Flac, Some(Duration::from_secs(1))).await;
        assert_eq!(response.status, StatusCode::OK, "{name}");
        assert_eq!(response.tier.as_deref(), Some("time-seek"), "{name}");
        let samples = decode_flac(response.body);
        let frames = samples.len() / 2;
        // The second second, plus the codec's padding.
        assert!(
            (RATE..=RATE + 2_048).contains(&frames),
            "{name}: {frames} frames"
        );
        assert!(peak(&samples) > 0.05, "{name}: silent after the seek");
    }
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_video_source_passes_through_as_its_container() {
    for (name, source, content_type) in sources() {
        let file = std::fs::read(fixture(name)).unwrap();
        let response = get(&source, AudioFormat::Source, None).await;
        assert_eq!(response.status, StatusCode::OK, "{name}");
        assert_eq!(response.tier.as_deref(), Some("passthrough"), "{name}");
        assert_eq!(
            response.content_type.as_deref(),
            Some(content_type),
            "{name}"
        );
        assert!(response.body == file, "{name}: not the file's bytes");
    }
}
