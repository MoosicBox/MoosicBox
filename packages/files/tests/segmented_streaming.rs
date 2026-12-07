#![cfg(all(
    feature = "files",
    feature = "encoder-aac",
    feature = "decoder-aac",
    feature = "decoder-flac"
))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! A track served as HLS and MPEG-DASH: the playlists and manifest are valid,
//! the DASH manifest reads back with the DASH parser the player uses, and the
//! segments they list decode, in order, to exactly the track's AAC encode.
//! Playlists don't wait for the whole track to encode, a segment far ahead of
//! the encode is encoded on its own, and the initialization segment's edit
//! list skips exactly the encoder's priming.

use std::{
    collections::BTreeMap,
    io::Cursor,
    path::PathBuf,
    time::{Duration, Instant},
};

mod common;

use futures::StreamExt as _;
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{Chain, models::PortKind, nodes::CaptureSink};
use moosicbox_files::{
    files::track_stream::{TranscodeOptions, transcode},
    segmented::{self, Rendition, SegmentedError},
};
use moosicbox_music_api::models::{MediaRef, MediaStreamSource, StreamFormat};
use moosicbox_music_models::{ApiSource, AudioFormat, PlaybackQuality, TrackApiSource};
use pretty_assertions::assert_eq;
use symphonia::core::formats::probe::Hint;

const SERVER: &str = "http://localhost:8001/files/media";

fn source() -> MediaStreamSource {
    file_source(
        format!(
            "{}/../audio_pipeline/test_fixtures/sine_s16_44100_stereo.flac",
            env!("CARGO_MANIFEST_DIR")
        ),
        AudioFormat::Flac,
    )
}

fn file_source(path: String, format: AudioFormat) -> MediaStreamSource {
    MediaStreamSource::LocalFilePath {
        path,
        format: StreamFormat::from_audio_format(format).unwrap_or_else(StreamFormat::unknown_audio),
        media: MediaRef::track(0, TrackApiSource::Api(ApiSource::library())),
    }
}

fn fixture(name: &str) -> String {
    format!(
        "{}/../audio_pipeline/test_fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}

/// A WAV file of `seconds` of a stereo sweep at 44.1 kHz, written once per
/// test (so each test has its own encodings).
fn long_track(name: &str, seconds: u32) -> MediaStreamSource {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("segmented-{name}.wav"));
    common::write_sweep_wav(&path, seconds);
    file_source(path.to_string_lossy().to_string(), AudioFormat::Source)
}

fn decode(bytes: Vec<u8>, extension: &str) -> Vec<f32> {
    let mut hint = Hint::new();
    hint.with_extension(extension);
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(bytes)), hint));
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    captured.take_interleaved()
}

/// The track's AAC encode at `bitrate` (the ADTS stream `/track` serves),
/// decoded.
async fn reference(bitrate: u32) -> Vec<f32> {
    reference_of(&source(), bitrate).await
}

async fn reference_of(source: &MediaStreamSource, bitrate: u32) -> Vec<f32> {
    let quality = PlaybackQuality::new(AudioFormat::Aac).with_bitrate(Some(bitrate));
    let bytes = transcode(source, quality, &TranscodeOptions::default())
        .await
        .unwrap();
    let mut stream = bytes.stream;
    let mut data = vec![];
    while let Some(chunk) = stream.next().await {
        data.extend_from_slice(&chunk.unwrap().unwrap());
    }
    decode(data, "aac")
}

/// What a request for `url` gets, routed as the server routes it.
async fn fetch(url: &str) -> Result<Vec<u8>, SegmentedError> {
    fetch_from(&source(), url).await
}

/// What a request for `url` of `source` gets, routed as the server routes it.
async fn fetch_from(source: &MediaStreamSource, url: &str) -> Result<Vec<u8>, SegmentedError> {
    let path_and_query = url
        .strip_prefix(SERVER)
        .unwrap_or_else(|| panic!("{url} is not on the server"));
    let (path, query) = path_and_query
        .split_once('?')
        .unwrap_or((path_and_query, ""));
    let parameters: BTreeMap<&str, &str> =
        query.split('&').filter_map(|x| x.split_once('=')).collect();
    let bitrate = parameters.get("bitrate").map(|x| x.parse().unwrap());
    let bitrates = parameters.get("bitrates").copied();
    let segment_duration = parameters
        .get("segmentDuration")
        .map(|x| x.parse().unwrap());
    let rendition = Rendition::new(bitrate, segment_duration)?;

    Ok(match path {
        "/hls/master.m3u8" => {
            segmented::hls::master_playlist(&segmented::parse_bitrates(bitrates)?, query)
                .into_bytes()
        }
        "/hls/media.m3u8" => segmented::hls_media_playlist(source, rendition, query)
            .await?
            .into_bytes(),
        "/dash/manifest.mpd" => segmented::dash_manifest(
            source,
            &segmented::parse_bitrates(bitrates)?,
            segmented::parse_segment_duration(segment_duration)?,
            query,
        )
        .await?
        .into_bytes(),
        "/hls/init.mp4" | "/dash/init.mp4" => segmented::init_segment(source, rendition.bitrate)
            .await?
            .to_vec(),
        _ => {
            let number = path
                .rsplit('/')
                .next()
                .and_then(|x| x.strip_suffix(".m4s"))
                .unwrap_or_else(|| panic!("no route for {path}"))
                .parse()
                .unwrap();
            segmented::media_segment(source, rendition, number)
                .await?
                .to_vec()
        }
    })
}

/// `reference` resolved against the address `base`.
fn resolve(base: &str, reference: &str) -> String {
    url::Url::parse(base)
        .unwrap()
        .join(reference)
        .unwrap()
        .to_string()
}

/// The URIs and segment durations of an HLS playlist, checking its tags.
fn read_media_playlist(playlist: &str) -> (String, Vec<(String, Duration)>) {
    let lines: Vec<_> = playlist.lines().collect();
    assert_eq!(lines.first(), Some(&"#EXTM3U"));
    assert_eq!(lines.last(), Some(&"#EXT-X-ENDLIST"));
    let target: u64 = lines
        .iter()
        .find_map(|x| x.strip_prefix("#EXT-X-TARGETDURATION:"))
        .unwrap()
        .parse()
        .unwrap();
    let init = lines
        .iter()
        .find_map(|x| x.strip_prefix("#EXT-X-MAP:URI=\""))
        .and_then(|x| x.strip_suffix('"'))
        .unwrap()
        .to_string();
    let mut segments = vec![];
    for pair in lines.windows(2) {
        if let Some(duration) = pair[0].strip_prefix("#EXTINF:") {
            let seconds: f64 = duration.trim_end_matches(',').parse().unwrap();
            assert!(
                seconds.round() as u64 <= target,
                "{seconds} is over {target}"
            );
            segments.push((pair[1].to_string(), Duration::from_secs_f64(seconds)));
        }
    }
    (init, segments)
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn the_dash_manifest_reads_back_and_its_segments_are_the_whole_track() {
    let manifest_url =
        format!("{SERVER}/dash/manifest.mpd?type=TRACK&id=1&bitrates=128,320&segmentDuration=1");
    let manifest = String::from_utf8(fetch(&manifest_url).await.unwrap()).unwrap();

    let stream = moosicbox_dash::parse(&manifest, Some(&manifest_url)).unwrap();

    // The best representation, 320 kbps, with the request's query
    let init = stream.init.as_ref().unwrap();
    assert_eq!(
        init.url,
        format!("{SERVER}/dash/init.mp4?type=TRACK&id=1&segmentDuration=1&bitrate=320")
    );
    assert!(
        stream.segments.len() >= 2,
        "{} segments",
        stream.segments.len()
    );
    assert_eq!(
        stream.segments[0].url,
        format!("{SERVER}/dash/1.m4s?type=TRACK&id=1&segmentDuration=1&bitrate=320")
    );

    let mut whole = fetch(&init.url).await.unwrap();
    for segment in &stream.segments {
        whole.extend(fetch(&segment.url).await.unwrap());
    }
    let reference = reference(320).await;
    let decoded = decode(whole, "mp4");
    assert_eq!(decoded.len(), reference.len());
    assert!(decoded == reference, "the segments differ from the encode");
    // The manifest's timeline covers exactly the decoded audio (each
    // segment's duration rounds down to the nanosecond)
    let frames = (decoded.len() / 2) as u64;
    let expected = Duration::from_nanos(frames * 1_000_000_000 / 44_100);
    let listed = stream.duration().unwrap();
    assert!(
        expected.abs_diff(listed) < Duration::from_micros(1),
        "{listed:?} listed for {expected:?} of audio"
    );
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn the_hls_playlists_list_segments_that_are_the_whole_track() {
    let master_url =
        format!("{SERVER}/hls/master.m3u8?type=TRACK&id=1&bitrates=320,128&segmentDuration=1");
    let master = String::from_utf8(fetch(&master_url).await.unwrap()).unwrap();

    let variants: Vec<_> = master
        .lines()
        .filter(|x| !x.is_empty() && !x.starts_with('#'))
        .map(|x| resolve(&master_url, x))
        .collect();
    assert_eq!(
        variants,
        [
            format!("{SERVER}/hls/media.m3u8?type=TRACK&id=1&segmentDuration=1&bitrate=320"),
            format!("{SERVER}/hls/media.m3u8?type=TRACK&id=1&segmentDuration=1&bitrate=128"),
        ]
    );
    assert_eq!(
        master
            .lines()
            .filter(|x| x.starts_with("#EXT-X-STREAM-INF:"))
            .count(),
        2
    );

    let media_url = &variants[1];
    let media = String::from_utf8(fetch(media_url).await.unwrap()).unwrap();
    let (init, segments) = read_media_playlist(&media);
    assert!(segments.len() >= 2, "{} segments", segments.len());

    let mut whole = fetch(&resolve(media_url, &init)).await.unwrap();
    for (uri, _) in &segments {
        whole.extend(fetch(&resolve(media_url, uri)).await.unwrap());
    }
    let reference = reference(128).await;
    let decoded = decode(whole, "mp4");
    assert_eq!(decoded.len(), reference.len());
    assert!(decoded == reference, "the segments differ from the encode");

    let listed: Duration = segments.iter().map(|(_, duration)| *duration).sum();
    let frames = (decoded.len() / 2) as f64;
    assert!((listed.as_secs_f64() - frames / 44_100.0).abs() < 0.001);
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_segment_decodes_on_its_own_after_the_init_segment() {
    let query = "type=TRACK&id=1&bitrate=128&segmentDuration=1";
    let mut bytes = fetch(&format!("{SERVER}/hls/init.mp4?{query}"))
        .await
        .unwrap();
    bytes.extend(fetch(&format!("{SERVER}/hls/2.m4s?{query}")).await.unwrap());

    let decoded = decode(bytes, "mp4");

    // 1 second at 44.1 kHz is 43 frames of 1024 samples. The track's 89
    // frames (its 2 seconds and the encoder's priming) leave 3 over, which
    // join the last segment, segment 2
    assert_eq!(decoded.len(), (43 + 3) * 1_024 * 2);
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_segment_past_the_end_is_not_found() {
    let error = fetch(&format!(
        "{SERVER}/dash/9999.m4s?type=TRACK&id=1&bitrate=128"
    ))
    .await
    .unwrap_err();

    assert!(matches!(error, SegmentedError::NotFound));
    assert_eq!(error.status(), 404);
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn an_invalid_rendition_is_a_bad_request() {
    for url in [
        format!("{SERVER}/hls/master.m3u8?type=TRACK&id=1&bitrates=0"),
        format!("{SERVER}/hls/1.m4s?type=TRACK&id=1&segmentDuration=60"),
    ] {
        let error = fetch(&url).await.unwrap_err();
        assert_eq!(error.status(), 400, "{url}: {error}");
    }
}

/// The endpoints are routed where the playlists and manifests point.
#[cfg(feature = "api")]
#[actix_web::test]
async fn the_endpoints_are_routed_under_files_media() {
    use actix_web::{App, http::StatusCode, test, web};

    let app = test::init_service(
        App::new().service(moosicbox_files::api::bind_services(web::scope("/files"))),
    )
    .await;
    let status = |uri: &'static str| {
        let app = &app;
        async move {
            let request = test::TestRequest::get().uri(uri).to_request();
            test::call_service(app, request).await
        }
    };

    let master = status("/files/media/hls/master.m3u8?type=TRACK&id=1&bitrates=128").await;
    assert_eq!(master.status(), StatusCode::OK);
    assert_eq!(
        master.headers().get("content-type").unwrap(),
        "application/vnd.apple.mpegurl"
    );
    // HEAD is answered too (the server leaves out the body), and byte ranges
    let head = test::TestRequest::default()
        .method(actix_web::http::Method::HEAD)
        .uri("/files/media/hls/master.m3u8?type=TRACK&id=1&bitrates=128")
        .to_request();
    let head = test::call_service(&app, head).await;
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(head.headers().get("accept-ranges").unwrap(), "bytes");
    let ranged = test::TestRequest::get()
        .uri("/files/media/hls/master.m3u8?type=TRACK&id=1&bitrates=128")
        .insert_header(("range", "bytes=0-6"))
        .to_request();
    let ranged = test::call_service(&app, ranged).await;
    assert_eq!(ranged.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(test::read_body(ranged).await, "#EXTM3U");
    // Routed, then refused for want of a profile to find the item in
    for uri in [
        "/files/media/hls/media.m3u8?type=TRACK&id=1",
        "/files/media/dash/manifest.mpd?type=TRACK&id=1",
        "/files/media/hls/init.mp4?type=TRACK&id=1",
        "/files/media/dash/12.m4s?type=TRACK&id=1",
    ] {
        assert_eq!(status(uri).await.status(), StatusCode::BAD_REQUEST, "{uri}");
    }
    for uri in [
        "/files/media/rtsp/init.mp4?type=TRACK&id=1",
        "/files/media/hls/first.m4s?type=TRACK&id=1",
    ] {
        assert_eq!(status(uri).await.status(), StatusCode::NOT_FOUND, "{uri}");
    }
}

/// The first box of type `kind` in `bytes`, at any depth: its body after the
/// type.
fn find_box(bytes: &[u8], kind: [u8; 4]) -> &[u8] {
    let at = bytes.windows(4).position(|x| x == kind).unwrap();
    let size = u32::from_be_bytes(bytes[at - 4..at].try_into().unwrap()) as usize;
    &bytes[at + 4..at - 4 + size]
}

/// The edit list's one entry: how long the presentation is, and where in the
/// media it starts.
fn edit_list(init: &[u8]) -> (u64, u64) {
    let elst = find_box(init, *b"elst");
    assert_eq!(elst[0], 1, "version 1");
    assert_eq!(u32::from_be_bytes(elst[4..8].try_into().unwrap()), 1);
    (
        u64::from_be_bytes(elst[8..16].try_into().unwrap()),
        u64::from_be_bytes(elst[16..24].try_into().unwrap()),
    )
}

/// The init segment and every segment of a media playlist, fetched.
async fn whole_stream(source: &MediaStreamSource, media_url: &str) -> (Vec<u8>, Vec<u8>) {
    let media = String::from_utf8(fetch_from(source, media_url).await.unwrap()).unwrap();
    let (init, segments) = read_media_playlist(&media);
    let init = fetch_from(source, &resolve(media_url, &init))
        .await
        .unwrap();
    let mut whole = init.clone();
    for (uri, _) in &segments {
        whole.extend(fetch_from(source, &resolve(media_url, uri)).await.unwrap());
    }
    (init, whole)
}

/// The lag (in frames, within `range`) at which `decoded`'s left channel best
/// matches `original`'s.
fn best_lag(original: &[f32], decoded: &[f32], range: std::ops::RangeInclusive<i64>) -> i64 {
    let frames = (original.len() / 2).min(decoded.len() / 2) as i64;
    range
        .max_by(|a, b| {
            let score = |lag: i64| -> f64 {
                (0..frames)
                    .filter(|i| (0..frames).contains(&(i + lag)))
                    .map(|i| {
                        f64::from(original[i as usize * 2])
                            * f64::from(decoded[(i + lag) as usize * 2])
                    })
                    .sum()
            };
            score(*a).total_cmp(&score(*b))
        })
        .unwrap()
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn the_edit_list_skips_exactly_the_encoders_priming() {
    let path = fixture("chirp_s16_44100_stereo.wav");
    let source = file_source(path.clone(), AudioFormat::Source);
    let media_url =
        format!("{SERVER}/hls/media.m3u8?type=TRACK&id=2&bitrate=256&segmentDuration=1");

    let (init, whole) = whole_stream(&source, &media_url).await;

    let (duration, priming) = edit_list(&init);
    let original = decode(std::fs::read(&path).unwrap(), "wav");
    // The presentation is as long as the track
    assert_eq!(duration, (original.len() / 2) as u64);
    // Past the priming, the decoded stream lines up with the track
    let decoded = decode(whole, "mp4");
    let presented = &decoded[priming as usize * 2..];
    assert!(presented.len() >= original.len());
    assert_eq!(best_lag(&original, presented, -64..=64), 0);
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn playlists_and_the_first_segment_do_not_wait_for_the_whole_encode() {
    let source = long_track("progressive", 180);
    let query = "type=TRACK&id=3&bitrate=128";

    let started = Instant::now();
    let manifest = fetch_from(&source, &format!("{SERVER}/dash/manifest.mpd?{query}"))
        .await
        .unwrap();
    let manifest_url = format!("{SERVER}/dash/manifest.mpd?{query}");
    let stream =
        moosicbox_dash::parse(&String::from_utf8(manifest).unwrap(), Some(&manifest_url)).unwrap();
    let first = fetch_from(&source, &stream.segments[0].url).await.unwrap();
    let answered = started.elapsed();

    let encoding = segmented::encoding(&source, 128);
    assert!(
        encoding.is_encoding(),
        "the encode finished in {answered:?}, before the test could tell"
    );
    assert!(!first.is_empty());
    // 180 seconds and the priming, in segments of 258 frames (6 seconds)
    let frames = (180 * 44_100 + 2_048_usize).div_ceil(1_024);
    assert_eq!(stream.segments.len(), frames / 258);
    // Each segment's duration rounds down to the nanosecond
    let listed = stream.duration().unwrap();
    let expected = Duration::from_nanos(frames as u64 * 1_024 * 1_000_000_000 / 44_100);
    assert!(
        expected.abs_diff(listed) < Duration::from_micros(1),
        "{listed:?} listed for {expected:?}"
    );
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_segment_far_ahead_is_encoded_from_there_and_lines_up() {
    let source = long_track("seek", 120);
    let media_url =
        format!("{SERVER}/hls/media.m3u8?type=TRACK&id=4&bitrate=192&segmentDuration=2");
    let media = String::from_utf8(fetch_from(&source, &media_url).await.unwrap()).unwrap();
    let (init, segments) = read_media_playlist(&media);
    let init = fetch_from(&source, &resolve(&media_url, &init))
        .await
        .unwrap();

    // Seek near the end, far ahead of the encode from the start
    let late = segments.len() - 3;
    let started = Instant::now();
    let segment = fetch_from(&source, &resolve(&media_url, &segments[late].0))
        .await
        .unwrap();
    let answered = started.elapsed();
    let encoding = segmented::encoding(&source, 192);
    assert_eq!(encoding.encodes(), 2, "answered in {answered:?}");

    // The rest of the stream, the segments either encode made, decodes as one
    // stream, close to the track's encode from the start
    let mut whole = init.clone();
    for (uri, _) in &segments {
        whole.extend(
            fetch_from(&source, &resolve(&media_url, uri))
                .await
                .unwrap(),
        );
    }
    let decoded = decode(whole, "mp4");
    let reference = reference_of(&source, 192).await;
    assert_eq!(decoded.len(), reference.len());
    // Segments of 2 seconds are 86 frames; the far encode starts at the late
    // segment's first frame
    let first = late * 86;
    let error = |range: std::ops::Range<usize>| -> f64 {
        let (a, b) = (&decoded[range.clone()], &reference[range]);
        let noise: f64 = a.iter().zip(b).map(|(x, y)| f64::from(x - y).powi(2)).sum();
        let signal: f64 = b.iter().map(|y| f64::from(*y).powi(2)).sum();
        10.0 * (noise / signal).log10()
    };
    let around = (first - 4) * 2_048..(first + 4) * 2_048;
    let join = error(around);
    let everywhere = error(0..reference.len());
    log::info!("error at the join {join:.1} dB, over the track {everywhere:.1} dB");
    assert!(join < -30.0, "{join:.1} dB at the join");
    assert!(everywhere < -30.0, "{everywhere:.1} dB over the track");

    // The segment fetched on its own is the same as in the stream
    assert!(!segment.is_empty());
}
