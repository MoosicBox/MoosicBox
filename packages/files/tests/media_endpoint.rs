#![cfg(all(
    feature = "api",
    feature = "decoder-aac",
    feature = "decoder-opus",
    feature = "encoder-flac"
))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Media items through the server's `/files/media*` routes (spec/media Phase 6): a video
//! from a fake `VideoApi` plays, seeks, and transcodes like a track, a library video plays
//! from the source it was added from, the info routes describe tracks and videos alike,
//! and a remote URL that expired or is refused is resolved again.
//!
//! The videos are the Phase 0 spike's fixtures (`audio_decoder/tests/fixtures`): 2 s of a
//! 48 kHz stereo sine after a 32x32 VP9 or H.264 track.

use std::{
    io::{Cursor, Read as _, Write as _},
    net::TcpListener,
    sync::{Arc, LazyLock, Mutex, Once},
    time::{Duration, SystemTime},
};

use actix_web::{App, http::StatusCode, test, web};
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{Chain, models::PortKind, nodes::CaptureSink};
use moosicbox_media_api::{
    MediaApis,
    test_utils::{FakeMusicApi, FakeVideoApi},
};
use moosicbox_music_api::models::{
    AudioCodec, ContainerFormat, MediaRef, MediaStreamSource, StreamFormat, VideoCodec,
    VideoStreamInfo,
};
use moosicbox_music_models::{ApiSource, ApiSources, Track, TrackApiSource, id::Id};
use moosicbox_video_models::{ChannelRef, Thumbnail, Video, VideoSource};
use pretty_assertions::assert_eq;
use symphonia::core::formats::probe::Hint;

const RATE: usize = 48_000;
const PROFILE: &str = "files_media_endpoint";

fn fixture(name: &str) -> String {
    format!(
        "{}/../audio_decoder/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn tube() -> ApiSource {
    ApiSource::register("FilesTube", "Files Tube")
}

fn webm_format() -> StreamFormat {
    StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus)
        .with_video(VideoStreamInfo::new(VideoCodec::Vp9))
}

fn mp4_format() -> StreamFormat {
    StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac)
        .with_video(VideoStreamInfo::new(VideoCodec::H264))
}

fn video(id: &str) -> Video {
    Video {
        id: Id::String(id.to_string()),
        title: format!("Video {id}"),
        duration: 2.0,
        channel: Some(ChannelRef {
            id: Id::String("chan".to_string()),
            name: "The Channel".to_string(),
        }),
        thumbnails: vec![Thumbnail {
            url: format!("https://img.example/{id}.jpg"),
            width: Some(480),
            height: Some(360),
        }],
        source: VideoSource::Api(tube()),
        api_source: tube(),
        ..Video::default()
    }
}

fn local(id: &str, name: &str, format: StreamFormat) -> MediaStreamSource {
    MediaStreamSource::LocalFilePath {
        path: fixture(name),
        format,
        media: MediaRef::video(id, tube()),
    }
}

fn remote(id: &str, url: String, expires_at: Option<SystemTime>) -> MediaStreamSource {
    MediaStreamSource::RemoteUrl {
        url,
        format: webm_format(),
        media: MediaRef::video(id, tube()),
        headers: Some(vec![("x-signed".to_string(), "yes".to_string())]),
        expires_at,
    }
}

/// A minimal HTTP server for a signed video URL: `/fresh` serves the WebM fixture (with
/// byte ranges), `/expired` and `/stale` refuse with `403`. It records every request.
struct Upstream {
    address: String,
    requests: Arc<Mutex<Vec<String>>>,
}

/// One upstream for every test (they share the profile, and the server's source cache).
static UPSTREAM: LazyLock<Upstream> = LazyLock::new(Upstream::start);

/// The `FilesTube` API's streams: what it resolved, and which were reported refused.
static TUBE_STREAMS: std::sync::OnceLock<moosicbox_media_api::test_utils::FakeStreams> =
    std::sync::OnceLock::new();

impl Upstream {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(vec![]));
        let file = std::fs::read(fixture("vp9_opus.webm")).unwrap();
        {
            let requests = Arc::clone(&requests);
            std::thread::spawn(move || {
                loop {
                    let (socket, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                        Err(error) => panic!("{error}"),
                    };
                    let requests = Arc::clone(&requests);
                    let file = file.clone();
                    std::thread::spawn(move || answer(socket, &file, &requests));
                }
            });
        }
        Self { address, requests }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.address)
    }

    /// The requests made for `path`, as `"<METHOD> <range>"`.
    fn requests_for(&self, path: &str) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter_map(|request| {
                request
                    .strip_prefix(&format!("{path} "))
                    .map(str::to_string)
            })
            .collect()
    }
}

fn answer(mut socket: std::net::TcpStream, file: &[u8], requests: &Mutex<Vec<String>>) {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut request = Vec::new();
    let mut byte = [0];
    while !request.ends_with(b"\r\n\r\n") {
        if socket.read_exact(&mut byte).is_err() {
            return;
        }
        request.push(byte[0]);
    }
    let request = String::from_utf8(request).unwrap();
    let mut lines = request.lines();
    let mut first = lines.next().unwrap().split(' ');
    let method = first.next().unwrap().to_string();
    let path = first.next().unwrap().to_string();
    let range = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("range"))
        .map(|(_, value)| value.trim().to_string());
    requests.lock().unwrap().push(format!(
        "{path} {method} {}",
        range.clone().unwrap_or_default()
    ));
    if path != "/fresh" {
        let _ = socket
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    }
    let len = file.len();
    let (status, start, end) = range
        .as_deref()
        .and_then(|range| range.strip_prefix("bytes="))
        .and_then(|range| range.split_once('-'))
        .map_or((200, 0, len), |(first, last)| {
            let first = first.parse::<usize>().unwrap();
            let end = last
                .parse::<usize>()
                .map_or(len, |last| (last + 1).min(len));
            (206, first, end)
        });
    let mut head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nContent-Type: video/webm\r\nConnection: close\r\n",
        if status == 200 {
            "OK"
        } else {
            "Partial Content"
        },
        end - start
    );
    if status == 206 {
        head.push_str(&format!(
            "Content-Range: bytes {start}-{}/{len}\r\n",
            end - 1
        ));
    }
    head.push_str("\r\n");
    let _ = socket.write_all(head.as_bytes());
    if method == "GET" {
        let _ = socket.write_all(&file[start..end]);
    }
}

/// Registers the profile's sources once: `FilesTube` (videos), the library (a video added
/// from `FilesTube` and a track), and a music-only source.
fn register() -> &'static Upstream {
    static REGISTERED: Once = Once::new();
    let upstream = &*UPSTREAM;
    REGISTERED.call_once(|| register_with(upstream));
    upstream
}

fn register_with(upstream: &Upstream) {
    let tube_api = FakeVideoApi::new(tube())
        .with_videos(vec![
            video("webm"),
            video("mp4"),
            video("signed"),
            video("stale"),
            video("signed-flac"),
            video("prefetched"),
        ])
        .with_streams("webm", vec![local("webm", "vp9_opus.webm", webm_format())])
        .with_streams("mp4", vec![local("mp4", "h264_aac.mp4", mp4_format())])
        // A remote stream (a local file's path is never cached)
        .with_streams(
            "prefetched",
            vec![remote("prefetched", upstream.url("/fresh"), None)],
        )
        // Refused, then fresh
        .with_streams(
            "signed",
            vec![
                remote("signed", upstream.url("/expired"), None),
                remote("signed", upstream.url("/fresh"), None),
            ],
        )
        // Already past its expiry when it's handed out
        .with_streams(
            "stale",
            vec![
                remote(
                    "stale",
                    upstream.url("/stale"),
                    Some(SystemTime::now() - Duration::from_secs(1)),
                ),
                remote("stale", upstream.url("/fresh"), None),
            ],
        )
        .with_streams(
            "signed-flac",
            vec![
                remote("signed-flac", upstream.url("/expired"), None),
                remote("signed-flac", upstream.url("/fresh"), None),
            ],
        );
    TUBE_STREAMS.get_or_init(|| tube_api.streams.clone());
    let library_video = Video {
        id: Id::Number(1),
        title: "Kept video".to_string(),
        api_source: ApiSource::library(),
        sources: ApiSources::default().with_source(tube(), Id::String("mp4".to_string())),
        ..video("mp4")
    };
    let library_track = Track {
        id: Id::Number(5),
        title: "A track".to_string(),
        artist: "An Artist".to_string(),
        album_id: Id::Number(3),
        duration: 2.0,
        track_source: TrackApiSource::Local,
        api_source: ApiSource::library(),
        file: Some(fixture("vp9_opus.webm")),
        artwork: Some("cover.jpg".to_string()),
        ..Track::default()
    };
    let apis = MediaApis::from_apis(
        [
            FakeMusicApi::new(ApiSource::library())
                .with_tracks(vec![library_track])
                .with_streams(
                    5,
                    vec![MediaStreamSource::LocalFilePath {
                        path: fixture("vp9_opus.webm"),
                        format: webm_format(),
                        media: MediaRef::track(5, ApiSource::library()),
                    }],
                )
                .boxed(),
            FakeMusicApi::new(ApiSource::register("FilesMusic", "Files Music")).boxed(),
        ],
        [
            tube_api.boxed(),
            FakeVideoApi::new(ApiSource::library())
                .with_videos(vec![library_video])
                .boxed(),
        ],
    );
    moosicbox_profiles::PROFILES.add(PROFILE.to_string());
    moosicbox_media_api::profiles::PROFILES.upsert(PROFILE.to_string(), apis);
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

/// The `/files` routes, with the profile's sources.
macro_rules! app {
    () => {
        test::init_service(
            App::new().service(moosicbox_files::api::bind_services(web::scope("/files"))),
        )
        .await
    };
}

/// `GET`s `$uri` from `$app` for the profile.
macro_rules! get {
    ($app:expr, $uri:expr $(,)?) => {{
        let uri: &str = &$uri;
        let request = test::TestRequest::get()
            .uri(uri)
            .insert_header(("moosicbox-profile", PROFILE))
            .to_request();
        let response = test::call_service(&$app, request).await;
        let status = response.status();
        let headers = response.headers().clone();
        let body = test::read_body(response).await.to_vec();
        Response {
            status,
            headers,
            body,
        }
    }};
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

#[actix_web::test]
async fn a_video_plays_seeks_and_transcodes_through_the_server() {
    register();
    let app = app!();

    for (id, file, content_type) in [
        ("webm", "vp9_opus.webm", "video/webm"),
        ("mp4", "h264_aac.mp4", "video/mp4"),
    ] {
        // Played as it is: the source's own bytes, as the video container they are
        let played = get!(
            app,
            &format!("/files/media?type=VIDEO&id={id}&source=FilesTube")
        );
        assert_eq!(played.status, StatusCode::OK, "{id}");
        assert_eq!(played.header("content-type"), Some(content_type), "{id}");
        assert_eq!(
            played.header("x-moosicbox-transcode-tier"),
            Some("passthrough"),
            "{id}"
        );
        assert_eq!(
            played.header("x-moosicbox-source-origin"),
            Some("FilesTube"),
            "{id}"
        );
        assert!(played.body == std::fs::read(fixture(file)).unwrap(), "{id}");

        // Transcoded: its audio, all 2 s of it
        let flac = get!(
            app,
            &format!("/files/media?type=VIDEO&id={id}&source=FilesTube&format=FLAC"),
        );
        assert_eq!(flac.status, StatusCode::OK, "{id}");
        assert_eq!(flac.header("content-type"), Some("audio/flac"), "{id}");
        let frames = decode_flac(flac.body).len() / 2;
        assert!(
            (2 * RATE..=2 * RATE + 2_048).contains(&frames),
            "{id}: {frames} frames"
        );

        // Seeked: from 1 s on
        let seeked = get!(
            app,
            &format!("/files/media?type=VIDEO&id={id}&source=FilesTube&format=FLAC&seek=1"),
        );
        assert_eq!(seeked.status, StatusCode::OK, "{id}");
        assert_eq!(
            seeked.header("x-moosicbox-transcode-tier"),
            Some("time-seek"),
            "{id}"
        );
        let samples = decode_flac(seeked.body);
        let frames = samples.len() / 2;
        assert!(
            (RATE..=RATE + 2_048).contains(&frames),
            "{id}: {frames} frames"
        );
        assert!(peak(&samples) > 0.05, "{id}: silent after the seek");
    }
}

#[actix_web::test]
async fn a_library_video_plays_from_the_source_it_was_added_from() {
    register();
    let app = app!();

    let played = get!(app, "/files/media?type=VIDEO&id=1&format=FLAC");

    assert_eq!(played.status, StatusCode::OK);
    let frames = decode_flac(played.body.clone()).len() / 2;
    assert!((2 * RATE..=2 * RATE + 2_048).contains(&frames), "{frames}");
    // The bytes are the source's
    assert_eq!(played.header("x-moosicbox-source-origin"), Some("Library"));
    assert_eq!(
        played.header("x-moosicbox-source-format"),
        Some(mp4_format().label().as_str())
    );
}

#[actix_web::test]
async fn what_isnt_there_is_not_found_and_what_cant_be_asked_is_a_bad_request() {
    register();
    let app = app!();

    for (uri, status) in [
        // No such video
        (
            "/files/media?type=VIDEO&id=nope&source=FilesTube",
            StatusCode::NOT_FOUND,
        ),
        (
            "/files/media/info?type=VIDEO&id=nope&source=FilesTube",
            StatusCode::NOT_FOUND,
        ),
        // No such source
        (
            "/files/media?type=VIDEO&id=webm&source=Nowhere",
            StatusCode::BAD_REQUEST,
        ),
        // A source without videos
        (
            "/files/media?type=VIDEO&id=webm&source=FilesMusic",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/files/medias/info?type=VIDEO&ids=a&source=FilesMusic",
            StatusCode::BAD_REQUEST,
        ),
        // A library id is a number
        ("/files/media?type=VIDEO&id=abc", StatusCode::BAD_REQUEST),
        // No kind
        (
            "/files/media?id=webm&source=FilesTube",
            StatusCode::BAD_REQUEST,
        ),
        // A local file has no URL
        (
            "/files/medias/url?type=TRACK&id=5&quality=HIGHEST",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/files/medias/url?type=VIDEO&ids=webm&source=FilesTube&quality=LOW",
            StatusCode::BAD_REQUEST,
        ),
        // The old routes are gone
        ("/files/track?trackId=5", StatusCode::NOT_FOUND),
        ("/files/track/info?trackId=5", StatusCode::NOT_FOUND),
    ] {
        assert_eq!(get!(app, uri).status, status, "{uri}");
    }
}

#[actix_web::test]
async fn the_info_routes_describe_tracks_and_videos_alike() {
    register();
    let app = app!();

    let info = get!(app, "/files/media/info?type=VIDEO&id=webm&source=FilesTube");
    assert_eq!(info.status, StatusCode::OK);
    let info: serde_json::Value = serde_json::from_slice(&info.body).unwrap();
    assert_eq!(info["media"]["kind"], "VIDEO");
    assert_eq!(info["title"], "Video webm");
    assert_eq!(info["subtitle"], "The Channel");
    assert_eq!(info["duration"], 2.0);
    // The thumbnail, named by its video: the server serves it
    assert_eq!(
        info["artwork"],
        serde_json::json!({
            "type": "VIDEO",
            "kind": "VIDEO",
            "id": "webm",
            "apiSource": "FilesTube",
        })
    );
    assert_eq!(info["format"], serde_json::Value::Null);
    assert_eq!(info["item"]["type"], "VIDEO");

    let info = get!(app, "/files/media/info?type=TRACK&id=5");
    assert_eq!(info.status, StatusCode::OK);
    let info: serde_json::Value = serde_json::from_slice(&info.body).unwrap();
    assert_eq!(info["media"]["origin"], "LOCAL");
    assert_eq!(info["subtitle"], "An Artist");
    assert_eq!(info["artwork"]["type"], "ALBUM_COVER");

    // In the order asked for, without the ones the source doesn't have
    let infos = get!(
        app,
        "/files/medias/info?type=VIDEO&ids=mp4,nope,webm&source=FilesTube",
    );
    assert_eq!(infos.status, StatusCode::OK);
    let infos: Vec<serde_json::Value> = serde_json::from_slice(&infos.body).unwrap();
    let titles = infos
        .iter()
        .map(|info| info["title"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(titles, vec!["Video mp4", "Video webm"]);

    let infos = get!(app, "/files/medias/info?type=TRACK&ids=5,6");
    let infos: Vec<serde_json::Value> = serde_json::from_slice(&infos.body).unwrap();
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0]["title"], "A track");
}

#[actix_web::test]
async fn a_refused_url_is_resolved_again() {
    let upstream = register();
    let app = app!();

    // Passed through: the upstream refuses the first URL, so it's resolved again
    let played = get!(app, "/files/media?type=VIDEO&id=signed&source=FilesTube");
    assert_eq!(played.status, StatusCode::OK);
    assert!(played.body == std::fs::read(fixture("vp9_opus.webm")).unwrap());
    assert!(!upstream.requests_for("/expired").is_empty());
    assert!(!upstream.requests_for("/fresh").is_empty());
    // The API that resolved it heard which URL was refused (so a source caching its URLs
    // hands out a fresh one)
    assert!(
        TUBE_STREAMS
            .get()
            .unwrap()
            .refused_urls()
            .contains(&upstream.url("/expired")),
        "{:?}",
        TUBE_STREAMS.get().unwrap().refused_urls()
    );

    // Transcoded: the pipeline's ranged reads renew it too
    let flac = get!(
        app,
        "/files/media?type=VIDEO&id=signed-flac&source=FilesTube&format=FLAC",
    );
    assert_eq!(flac.status, StatusCode::OK);
    let frames = decode_flac(flac.body).len() / 2;
    assert!((2 * RATE..=2 * RATE + 2_048).contains(&frames), "{frames}");

    // And the fresh URL is what's cached now
    let again = get!(app, "/files/media?type=VIDEO&id=signed&source=FilesTube");
    assert_eq!(again.status, StatusCode::OK);
    assert!(again.body == std::fs::read(fixture("vp9_opus.webm")).unwrap());
}

#[actix_web::test]
async fn an_expired_url_is_resolved_again_before_it_is_fetched() {
    let upstream = register();
    let app = app!();

    let played = get!(app, "/files/media?type=VIDEO&id=stale&source=FilesTube");

    assert_eq!(played.status, StatusCode::OK);
    assert!(played.body == std::fs::read(fixture("vp9_opus.webm")).unwrap());
    // Never asked for: it had expired
    assert_eq!(upstream.requests_for("/stale"), Vec::<String>::new());
    // So it was resolved again, not reported refused
    assert!(
        !TUBE_STREAMS
            .get()
            .unwrap()
            .refused_urls()
            .contains(&upstream.url("/stale"))
    );
}

#[actix_web::test]
async fn a_prefetched_item_plays_from_the_source_it_resolved() {
    register();
    let app = app!();
    let streams = TUBE_STREAMS.get().unwrap();
    let id = Id::String("prefetched".to_string());
    let post = |uri: &str| {
        test::TestRequest::post()
            .uri(uri)
            .insert_header(("moosicbox-profile", PROFILE))
            .to_request()
    };

    // Resolved ahead of being played (the player's next item)...
    let response = test::call_service(
        &app,
        post("/files/media/prefetch?type=VIDEO&id=prefetched&source=FilesTube&quality=HIGHEST"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(streams.resolutions(&id), 1);

    // ...so playing it at that quality resolves nothing more.
    let played = get!(
        app,
        "/files/media?type=VIDEO&id=prefetched&source=FilesTube&quality=HIGHEST"
    );
    assert_eq!(played.status, StatusCode::OK);
    assert!(played.body == std::fs::read(fixture("vp9_opus.webm")).unwrap());
    assert_eq!(streams.resolutions(&id), 1);

    // What isn't there is not found; what can't be asked is a bad request.
    for (uri, status) in [
        (
            "/files/media/prefetch?type=VIDEO&id=missing&source=FilesTube",
            StatusCode::NOT_FOUND,
        ),
        (
            "/files/media/prefetch?type=VIDEO&id=prefetched&source=Nowhere",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/files/media/prefetch?type=TRACK&id=1&source=FilesTube",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let response = test::call_service(&app, post(uri)).await;
        assert_eq!(response.status(), status, "{uri}");
    }
}
