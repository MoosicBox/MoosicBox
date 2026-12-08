#![cfg(all(feature = "api", feature = "image"))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Video artwork through the server's `/files/videos|channels|video-playlists/{id}/{w}x{h}`
//! routes: the image a fake `VideoApi`'s item names, fetched from a stand-in image host,
//! resized, cached, and served with cache headers, and every way it can fail.

use std::{
    collections::BTreeMap,
    io::{BufRead as _, BufReader, Write as _},
    net::TcpListener,
    sync::{Arc, LazyLock, Mutex},
};

use actix_web::{App, http::StatusCode, test, web};
use moosicbox_media_api::{MediaApis, test_utils::FakeVideoApi};
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_video_models::{Channel, Thumbnail, Video, VideoPlaylist, VideoSource};
use pretty_assertions::assert_eq;

const PROFILE: &str = "files_video_artwork_endpoint";

fn tube() -> ApiSource {
    ApiSource::register("ArtworkTube", "Artwork Tube")
}

/// A source signed in as an account with an avatar.
fn signed_in_tube() -> ApiSource {
    ApiSource::register("SignedInArtworkTube", "Signed In Artwork Tube")
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(width, height, image::Rgb([10, 200, 90]))
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

/// A stand-in image host: `/thumb.png` (640x360), `/avatar.png` (176x176), and
/// `/broken.png` (not an image), a 404 for anything else, recording each path asked for.
struct ImageHost {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

static HOST: LazyLock<ImageHost> = LazyLock::new(|| {
    let routes = BTreeMap::from([
        ("/thumb.png".to_string(), png(640, 360)),
        ("/avatar.png".to_string(), png(176, 176)),
        ("/broken.png".to_string(), b"not an image".to_vec()),
    ]);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(vec![]));
    let seen = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let path = line.split(' ').nth(1).unwrap_or_default().to_string();
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.trim().is_empty() {
                    break;
                }
            }
            seen.lock().unwrap().push(path.clone());
            let (status, body) = routes
                .get(&path)
                .map_or((404, b"not found".to_vec()), |body| (200, body.clone()));
            write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
        }
    });
    ImageHost { url, requests }
});

fn requests_for(path: &str) -> usize {
    HOST.requests
        .lock()
        .unwrap()
        .iter()
        .filter(|x| *x == path)
        .count()
}

fn setup() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let root = std::env::temp_dir().join(format!(
            "moosicbox-files-video-artwork-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        moosicbox_config::set_root_dir(root);

        let thumbnail = |path: &str, width, height| {
            Thumbnail::new(format!("{}{path}", HOST.url)).with_size(width, height)
        };
        let video = |id: &str, thumbnails| Video {
            id: Id::String(id.to_string()),
            thumbnails,
            source: VideoSource::Api(tube()),
            api_source: tube(),
            ..Video::default()
        };
        let api = FakeVideoApi::new(tube())
            .with_videos(vec![
                video("v1", vec![thumbnail("/thumb.png", 640, 360)]),
                video("bare", vec![]),
                video("gone", vec![thumbnail("/gone.png", 640, 360)]),
                video("broken", vec![thumbnail("/broken.png", 640, 360)]),
            ])
            .with_channels(vec![Channel {
                id: Id::String("UC1".into()),
                thumbnails: vec![thumbnail("/avatar.png", 176, 176)],
                api_source: tube(),
                ..Channel::default()
            }])
            .with_playlist(
                VideoPlaylist {
                    id: Id::String("PL1".into()),
                    thumbnails: vec![thumbnail("/thumb.png", 640, 360)],
                    api_source: tube(),
                    ..VideoPlaylist::default()
                },
                vec![],
            );
        moosicbox_profiles::PROFILES.add(PROFILE.to_string());
        let signed_in = FakeVideoApi::new(signed_in_tube()).with_account_artwork(vec![thumbnail(
            "/avatar.png",
            176,
            176,
        )]);
        moosicbox_media_api::profiles::PROFILES.upsert(
            PROFILE.to_string(),
            MediaApis::from_apis([], [api.boxed(), signed_in.boxed()]),
        );
    });
}

macro_rules! app {
    () => {
        test::init_service(
            App::new().service(moosicbox_files::api::bind_services(web::scope("/files"))),
        )
        .await
    };
}

/// Sends `$request` (a `TestRequest` builder) for `$uri` to `$app` for the profile.
macro_rules! send {
    ($app:expr, $request:expr, $uri:expr $(,)?) => {{
        let request = $request
            .uri(&$uri)
            .insert_header(("moosicbox-profile", PROFILE))
            .to_request();
        let response = test::call_service(&$app, request).await;
        let status = response.status();
        let headers = response.headers().clone();
        let body = test::read_body(response).await.to_vec();
        (status, headers, body)
    }};
}

fn header<'a>(headers: &'a actix_web::http::header::HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn size(bytes: &[u8]) -> (u32, u32) {
    let image = image::load_from_memory(bytes).unwrap();
    (image.width(), image.height())
}

#[actix_web::test]
async fn video_channel_and_playlist_artwork_is_served_resized_with_cache_headers() {
    setup();
    let app = app!();

    for (uri, expected) in [
        ("/files/videos/v1/160x160?source=ArtworkTube", (285, 160)),
        ("/files/channels/UC1/88x88?source=ArtworkTube", (88, 88)),
        (
            "/files/video-playlists/PL1/320x180?source=ArtworkTube",
            (320, 180),
        ),
    ] {
        let (status, headers, body) = send!(app, test::TestRequest::get(), uri);
        assert_eq!(
            status,
            StatusCode::OK,
            "{uri}: {}",
            String::from_utf8_lossy(&body)
        );
        assert_eq!(
            header(&headers, "content-type"),
            Some("image/webp"),
            "{uri}"
        );
        assert_eq!(
            header(&headers, "cache-control"),
            Some("public, max-age=1209600"),
            "{uri}"
        );
        assert_eq!(size(&body), expected, "{uri}");
    }

    // Asked again, from the server's cache: the image host isn't asked.
    let fetched = requests_for("/thumb.png");
    let (status, headers, body) = send!(
        app,
        test::TestRequest::get(),
        "/files/videos/v1/160x160?source=ArtworkTube"
    );
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header(&headers, "content-type"), Some("image/webp"));
    assert_eq!(size(&body), (285, 160));
    assert_eq!(requests_for("/thumb.png"), fetched);

    // HEAD answers the same headers.
    let (status, headers, _) = send!(
        app,
        test::TestRequest::default().method(actix_web::http::Method::HEAD),
        "/files/videos/v1/160x160?source=ArtworkTube"
    );
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header(&headers, "content-type"), Some("image/webp"));
}

#[actix_web::test]
async fn the_accounts_avatar_is_served_resized_and_kept_briefly() {
    setup();
    let app = app!();

    let (status, headers, body) = send!(
        app,
        test::TestRequest::get(),
        "/files/account/96x96?source=SignedInArtworkTube"
    );
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(header(&headers, "content-type"), Some("image/webp"));
    // Its URL stays the same when another account signs in.
    assert_eq!(
        header(&headers, "cache-control"),
        Some("private, max-age=300")
    );
    assert_eq!(size(&body), (96, 96));
}

#[actix_web::test]
async fn missing_artwork_and_bad_requests_say_why() {
    setup();
    let app = app!();

    for (uri, expected) in [
        // No such video, or one without a thumbnail
        (
            "/files/videos/nope/10x10?source=ArtworkTube",
            StatusCode::NOT_FOUND,
        ),
        (
            "/files/videos/bare/10x10?source=ArtworkTube",
            StatusCode::NOT_FOUND,
        ),
        (
            "/files/channels/UC9/10x10?source=ArtworkTube",
            StatusCode::NOT_FOUND,
        ),
        // A source without videos (the library has none in this profile)
        ("/files/videos/1/10x10", StatusCode::NOT_FOUND),
        // Every image the source offers answering 404: none exists
        (
            "/files/videos/gone/10x10?source=ArtworkTube",
            StatusCode::NOT_FOUND,
        ),
        // Every image failing to load
        (
            "/files/videos/broken/10x10?source=ArtworkTube",
            StatusCode::BAD_GATEWAY,
        ),
        // Sizes that aren't WIDTHxHEIGHT, or out of range
        (
            "/files/videos/v1/10?source=ArtworkTube",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/files/videos/v1/axb?source=ArtworkTube",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/files/videos/v1/0x10?source=ArtworkTube",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/files/videos/v1/10x99999?source=ArtworkTube",
            StatusCode::BAD_REQUEST,
        ),
        // A source that isn't signed in has no account avatar
        (
            "/files/account/96x96?source=ArtworkTube",
            StatusCode::NOT_FOUND,
        ),
        (
            "/files/account/0x96?source=ArtworkTube",
            StatusCode::BAD_REQUEST,
        ),
        // An id the library can't have
        (
            "/files/videos/abc/10x10?source=Library",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, headers, body) = send!(app, test::TestRequest::get(), uri);
        assert_eq!(
            status,
            expected,
            "{uri}: {}",
            String::from_utf8_lossy(&body)
        );
        assert_eq!(header(&headers, "cache-control"), None, "{uri}");
    }
}
