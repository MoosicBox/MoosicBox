#![cfg(all(feature = "api", feature = "track-range", feature = "encoder-flac"))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! A track split across several HTTP resources (`MediaStreamSource::Segmented`, as DASH and HLS
//! deliver audio) is served through the pipeline: asked for as it is, it comes back in its
//! own format, from the start or from a seek, never passed through as if it were one file.

use std::{
    collections::BTreeMap,
    io::{BufRead as _, BufReader, Cursor, Write as _},
    net::TcpListener,
    sync::Arc,
    time::Duration,
};

use actix_web::http::StatusCode;
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{
    Chain, SeekTarget,
    models::{Epoch, PortKind},
    nodes::CaptureSink,
};
use moosicbox_files::api::track_response;
use moosicbox_music_api::models::{MediaRef, MediaStreamSource, SegmentedStream, StreamFormat};
use moosicbox_music_models::{ApiSource, AudioFormat, TrackApiSource};
use moosicbox_stream_utils_models::{Container, Segment};
use symphonia::core::formats::probe::Hint;

const FLAC: &str = "sine_s16_44100_stereo.flac";

fn fixture() -> Vec<u8> {
    std::fs::read(format!(
        "{}/../audio_pipeline/test_fixtures/{FLAC}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

/// Serves `resources` by path, answering `HEAD` with their lengths and `GET`s with the
/// range asked for. Returns the server's address.
fn serve(resources: BTreeMap<String, Vec<u8>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let resources = Arc::new(resources);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let resources = Arc::clone(&resources);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                let mut range = None;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        let (start, end) = value.trim().split_once('-').unwrap();
                        range = Some((start.parse::<usize>().unwrap(), end.parse::<usize>().ok()));
                    }
                }
                let mut parts = request.split(' ');
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let mut stream = stream;
                let Some(data) = resources.get(&path) else {
                    write!(
                        stream,
                        "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n"
                    )
                    .unwrap();
                    return;
                };
                let (status, body) = match range {
                    Some((start, end)) => {
                        let end = end.map_or(data.len(), |x| (x + 1).min(data.len()));
                        ("206 Partial Content", &data[start..end])
                    }
                    None => ("200 OK", &data[..]),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                if method != "HEAD" {
                    let _ = stream.write_all(body);
                }
            });
        }
    });
    address
}

/// The fixture split into segments of about `size` bytes, served over HTTP.
fn segmented(size: usize) -> MediaStreamSource {
    let data = fixture();
    let mut resources = BTreeMap::new();
    let mut paths = vec![];
    for (index, chunk) in data.chunks(size).enumerate() {
        let path = format!("/track/{index}");
        resources.insert(path.clone(), chunk.to_vec());
        paths.push(path);
    }
    let address = serve(resources);
    let mut segments: Vec<Segment> = paths
        .iter()
        .map(|path| Segment::new(format!("{address}{path}")))
        .collect();
    let init = segments.remove(0);

    MediaStreamSource::Segmented {
        stream: SegmentedStream {
            container: Container::Mp4,
            init: Some(init),
            segments,
        },
        format: StreamFormat::from_audio_format(AudioFormat::Flac)
            .unwrap_or_else(StreamFormat::unknown_audio),
        media: MediaRef::track(0, TrackApiSource::Api(ApiSource::library())),
        headers: None,
    }
}

struct Response {
    status: StatusCode,
    headers: actix_web::http::header::HeaderMap,
    length: Option<u64>,
    body: Vec<u8>,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }
}

async fn get(source: &MediaStreamSource, format: AudioFormat, seek: Option<Duration>) -> Response {
    let response = track_response(source, format, seek, None, None)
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

/// Decodes `bytes` to interleaved samples, from `from` when given.
fn decode(bytes: Vec<u8>, from: Option<Duration>) -> Vec<f32> {
    let mut hint = Hint::new();
    hint.with_extension("flac");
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
async fn asked_for_as_it_is_a_segmented_track_comes_back_in_its_own_format() {
    let response = get(&segmented(8_000), AudioFormat::Source, None).await;

    assert_eq!(response.status, StatusCode::OK);
    // Produced by the track's shared run, not passed through: no faked length
    assert_eq!(
        response.header("x-moosicbox-transcode-tier"),
        Some("shared-run")
    );
    assert_eq!(response.length, None);
    assert_eq!(response.header("content-type"), Some("audio/flac"));
    let served = decode(response.body, None);
    let source = decode(fixture(), None);
    assert_eq!(served.len(), source.len());
    assert!(served == source, "the served audio differs from the source");
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_time_seek_starts_the_segmented_audio_at_the_requested_position() {
    let response = get(
        &segmented(8_000),
        AudioFormat::Source,
        Some(Duration::from_secs(1)),
    )
    .await;

    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        response.header("x-moosicbox-transcode-tier"),
        Some("time-seek")
    );
    let served = decode(response.body, None);
    let source = decode(fixture(), Some(Duration::from_secs(1)));
    assert_eq!(served.len(), 44_100 * 2);
    assert!(
        served == source,
        "the served audio differs from the source after 1 s"
    );
}
