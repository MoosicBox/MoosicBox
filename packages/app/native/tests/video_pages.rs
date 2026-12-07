//! The app's video pages and video likes, against a server whose profile has
//! a fake video source: the channel page (laid out like an artist's) and its
//! sections, the video playlist page (laid out like an album's), the fetches
//! the play and queue actions use, and liking and unliking a video.

use std::sync::{LazyLock, Mutex};

use actix_web::{HttpResponse, web};
use hyperchad::{renderer::Content, router::RouteRequest};
use moosicbox_app_models::Connection;
use moosicbox_media_api::{MediaApis, test_utils::FakeVideoApi};
use moosicbox_media_models::{
    ApiMediaItem, AudioCodec, AudioStreamInfo, ContainerFormat, MediaKind, MediaRef, StreamFormat,
};
use moosicbox_music_api_models::MediaStreamSource;
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_video_models::{Channel, ChannelRef, Thumbnail, Video, VideoPlaylist, VideoSource};
use serde::Deserialize;

const PROFILE: &str = "master";

fn tube() -> ApiSource {
    ApiSource::register("VideoPagesTube", "Video Pages Tube")
}

fn id(id: &str) -> Id {
    Id::String(id.to_string())
}

fn channel_ref() -> ChannelRef {
    ChannelRef {
        id: id("chan"),
        name: "The Channel".to_string(),
    }
}

fn video(number: usize) -> Video {
    Video {
        id: id(&format!("v{number}")),
        title: format!("Video number {number}"),
        duration: 60.0,
        channel: Some(channel_ref()),
        thumbnails: vec![Thumbnail::new(format!("https://i.example/v{number}.jpg"))],
        source: VideoSource::Api(tube()),
        api_source: tube(),
        ..Video::default()
    }
}

/// More videos than one page holds, so a long playlist is fetched page by
/// page.
const VIDEOS: usize = 130;

/// The items the fake server's liked list holds.
static LIKED: LazyLock<Mutex<Vec<ApiMediaItem>>> = LazyLock::new(Mutex::default);

#[derive(Deserialize)]
struct UnlikeQuery {
    r#type: MediaKind,
    id: String,
}

/// A route the server answers with [`PROBE_BODY`], so the tests can tell
/// that the app's HTTP client really reaches it.
const PROBE_PATH: &str = "/video-pages-probe";
const PROBE_BODY: &str = "video pages server";

/// Fails with an explanation when the app's HTTP client doesn't reach
/// `endpoint`.
///
/// `switchy_http`'s `simulator` feature (on by default) swaps the client for
/// one that answers every request with an empty 200. A `cargo test` that
/// also builds a package enabling it (`-p moosicbox_app_native -p
/// switchy_http`, say) unifies the feature into this test's build, and every
/// page would then fail on an empty body far from the cause.
async fn assert_server_is_reachable(endpoint: &str) {
    let body = switchy::http::Client::new()
        .get(&format!("{endpoint}{PROBE_PATH}"))
        .send()
        .await
        .expect("the probe request failed")
        .text()
        .await
        .expect("the probe response has no text");
    assert_eq!(
        body, PROBE_BODY,
        "the app's HTTP client didn't reach the test server at {endpoint}: \
         `switchy_http` is probably built with its `simulator` feature, which \
         happens when one `cargo test` also builds a package that enables it. \
         Run this package's tests on their own: \
         `cargo test -p moosicbox_app_native --test video_pages`"
    );
}

/// The server: the video API routes for the profile, and a liked list.
/// Started once for every test.
static SERVER: LazyLock<String> = LazyLock::new(|| {
    let videos = (0..VIDEOS).map(video).collect::<Vec<_>>();
    let playlist = VideoPlaylist {
        id: id("pl"),
        title: "The Playlist".to_string(),
        owner: Some(channel_ref()),
        item_count: Some(u32::try_from(VIDEOS).unwrap()),
        source: VideoSource::Api(tube()),
        api_source: tube(),
        ..VideoPlaylist::default()
    };
    // The playlist holds every video, last first
    let items = videos.iter().rev().map(|video| video.id.clone()).collect();
    let api = FakeVideoApi::new(tube())
        .with_videos(videos)
        .with_channels(vec![Channel {
            id: id("chan"),
            title: "The Channel".to_string(),
            handle: Some("@thechannel".to_string()),
            subscriber_count: Some(2_500),
            source: VideoSource::Api(tube()),
            api_source: tube(),
            ..Channel::default()
        }])
        .with_playlist(playlist, items)
        // The first video plays from Opus at 160 kbps
        .with_streams(
            "v1",
            vec![MediaStreamSource::RemoteUrl {
                url: "https://example.com/v1".to_string(),
                format: StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus).with_audio(
                    AudioStreamInfo {
                        codec: AudioCodec::Opus,
                        sample_rate: Some(48_000),
                        channels: Some(2),
                        bit_depth: None,
                        bitrate: Some(160_000),
                    },
                ),
                media: MediaRef::video(id("v1"), tube()),
                headers: None,
                expires_at: None,
            }],
        );
    moosicbox_profiles::PROFILES.add(PROFILE.to_string());
    moosicbox_media_api::profiles::PROFILES
        .upsert(PROFILE.to_string(), MediaApis::from_apis([], [api.boxed()]));

    let (address_tx, address_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        actix_web::rt::System::new().block_on(async move {
            let server = actix_web::HttpServer::new(|| {
                actix_web::App::new()
                    .route(
                        PROBE_PATH,
                        web::get().to(|| async { HttpResponse::Ok().body(PROBE_BODY) }),
                    )
                    .service(moosicbox_video_api_api::bind_services(web::scope(
                        "/video-api",
                    )))
                    .route(
                        "/playlist/liked-items",
                        web::get().to(|| async {
                            HttpResponse::Ok().json(LIKED.lock().unwrap().clone())
                        }),
                    )
                    .route(
                        "/playlist/liked-items",
                        web::post().to(|item: web::Json<ApiMediaItem>| async move {
                            LIKED.lock().unwrap().insert(0, item.into_inner());
                            HttpResponse::NoContent().finish()
                        }),
                    )
                    .route(
                        "/playlist/liked-items",
                        web::delete().to(|query: web::Query<UnlikeQuery>| async move {
                            LIKED.lock().unwrap().retain(|item| {
                                item.kind() != query.r#type || item.id().to_string() != query.id
                            });
                            HttpResponse::NoContent().finish()
                        }),
                    )
            })
            .workers(2)
            .bind(("127.0.0.1", 0))
            .unwrap();
            address_tx.send(server.addrs()[0]).unwrap();
            server.run().await.unwrap();
        });
    });
    format!("http://{}", address_rx.recv().unwrap())
});

/// The app, connected to the server. Set up once for every test.
static ROUTER: LazyLock<hyperchad::router::Router> = LazyLock::new(|| {
    let endpoint = SERVER.clone();
    moosicbox_app_native::register_api_sources();
    let _ = tube();
    let runtime = switchy::unsync::runtime::Builder::new().build().unwrap();
    runtime.block_on(async {
        assert_server_is_reachable(&endpoint).await;
        let state = moosicbox_app_state::AppState::new()
            .with_persistence_in_memory()
            .await
            .unwrap();
        state
            .set_current_connection(&Connection {
                name: "Video pages".into(),
                api_url: endpoint.clone(),
                profile: None,
                token: None,
            })
            .await
            .unwrap();
        *state.api_url.write().await = Some(endpoint.clone());
        *state.connection_status.write().await = moosicbox_app_models::ConnectionStatus::Ready;
        *state.profile.write().await = Some(PROFILE.into());
        moosicbox_app_native::STATE_LOCK.set(state).unwrap();
    });
    moosicbox_app_native::init()
});

/// The runtime every test runs on, one at a time: the app's HTTP client
/// keeps its connections, which only live as long as the runtime that opened
/// them.
static RUNTIME: LazyLock<Mutex<switchy::unsync::runtime::Runtime>> =
    LazyLock::new(|| Mutex::new(switchy::unsync::runtime::Builder::new().build().unwrap()));

/// Runs `test` with the app's router on the tests' runtime.
fn run<F: Future<Output = ()>>(test: impl FnOnce(&'static hyperchad::router::Router) -> F) {
    let router = &*ROUTER;
    let runtime = RUNTIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    runtime.block_on(test(router));
}

/// Navigates to `path` with `method`, and answers with what the app renders.
async fn navigate(
    router: &hyperchad::router::Router,
    method: switchy::http::models::Method,
    path: &str,
) -> String {
    let mut request = RouteRequest::from_path(path, Default::default());
    request.method = method;
    let content = router.navigate(request).await.unwrap().unwrap();
    match content {
        Content::View(view) => format!("{view:?}"),
        other => panic!("expected a view for {path}, got {other:?}"),
    }
}

async fn get(router: &hyperchad::router::Router, path: &str) -> String {
    navigate(router, switchy::http::models::Method::Get, path).await
}

fn source_query() -> String {
    format!("source={}", tube())
}

#[test]
fn a_channel_page_is_laid_out_like_an_artists_and_loads_its_sections() {
    run(|router| async move {
        let page = get(
            router,
            &format!("/channels?channelId=chan&{}", source_query()),
        )
        .await;

        assert!(page.contains("The Channel"), "{page}");
        assert!(page.contains("@thechannel · 2,500 subscribers"), "{page}");
        assert!(page.contains("PlayChannel") && page.contains("QueueChannel"));
        assert!(page.contains("/channels/videos?channelId=chan"), "{page}");
        assert!(
            page.contains("/channels/playlists?channelId=chan"),
            "{page}"
        );

        let videos = get(
            router,
            &format!("/channels/videos?channelId=chan&{}", source_query()),
        )
        .await;
        assert!(videos.contains("Videos"), "{videos}");
        assert!(videos.contains("Video number 0"), "{videos}");
        assert!(videos.contains("https://i.example/v0.jpg"), "{videos}");
        assert!(videos.contains("PlayVideos"), "{videos}");

        let playlists = get(
            router,
            &format!("/channels/playlists?channelId=chan&{}", source_query()),
        )
        .await;
        assert!(playlists.contains("The Playlist"), "{playlists}");
        assert!(
            playlists.contains("/video-playlists?playlistId=pl"),
            "{playlists}"
        );
    });
}

#[test]
fn a_channel_without_playlists_shows_no_playlists_section() {
    run(|router| async move {
        // A channel the source doesn't know has no videos and no playlists
        let playlists = get(
            router,
            &format!("/channels/playlists?channelId=nobody&{}", source_query()),
        )
        .await;
        assert!(!playlists.contains("Playlists"), "{playlists}");
    });
}

#[test]
fn a_video_playlist_page_is_laid_out_like_an_albums_with_every_video() {
    run(|router| async move {
        let page = get(
            router,
            &format!("/video-playlists?playlistId=pl&{}", source_query()),
        )
        .await;

        assert!(page.contains("The Playlist"), "{page}");
        assert!(
            page.contains("/channels?channelId=chan"),
            "the owner: {page}"
        );
        assert!(page.contains("130 tracks"), "every page of videos: {page}");
        let last = page.find(&format!("Video number {}", VIDEOS - 1)).unwrap();
        let first = page.find("Video number 0").unwrap();
        assert!(last < first, "in the playlist's order");
        assert!(page.contains("PlayVideoPlaylist"), "{page}");
    });
}

#[test]
fn the_actions_fetch_videos_in_order_and_whole_playlists() {
    run(|_| async move {
        let source = tube();
        let videos = moosicbox_app_native::videos::fetch_videos(&source, &[id("v7"), id("v2")])
            .await
            .unwrap();
        assert_eq!(
            videos
                .iter()
                .map(|x| x.video_id.clone())
                .collect::<Vec<_>>(),
            vec![id("v7"), id("v2")]
        );

        let playlist =
            moosicbox_app_native::videos::fetch_video_playlist_videos(&source, &id("pl"))
                .await
                .unwrap();
        assert_eq!(playlist.len(), VIDEOS);
        assert_eq!(playlist[0].video_id, id(&format!("v{}", VIDEOS - 1)));

        let channel = moosicbox_app_native::videos::fetch_channel_videos(&source, &id("chan"))
            .await
            .unwrap();
        assert_eq!(channel.len(), 100, "the channel's latest page");

        assert!(
            moosicbox_app_native::videos::fetch_videos(&source, &[id("missing")])
                .await
                .is_err(),
            "a video the source doesn't have"
        );
    });
}

#[test]
fn a_video_is_liked_and_unliked() {
    run(|router| async move {
        let like = format!("/liked-items?type=VIDEO&{}&id=v3", source_query());

        let heart = navigate(router, switchy::http::models::Method::Post, &like).await;
        assert!(heart.contains("heart-filled-white.svg"), "{heart}");
        assert!(
            LIKED
                .lock()
                .unwrap()
                .iter()
                .any(|item| item.kind() == MediaKind::Video && item.id() == &id("v3")),
            "the server keeps the video"
        );

        let liked = get(router, "/liked-items").await;
        assert!(liked.contains("Video number 3"), "{liked}");
        assert!(liked.contains("The Channel"), "{liked}");

        let heart = navigate(router, switchy::http::models::Method::Delete, &like).await;
        assert!(heart.contains("heart-white.svg"), "{heart}");
        assert!(
            !LIKED
                .lock()
                .unwrap()
                .iter()
                .any(|item| item.id() == &id("v3"))
        );
    });
}

#[test]
fn a_page_for_an_unknown_source_or_without_its_ids_fails() {
    run(|router| async move {
        for path in [
            "/channels?channelId=chan&source=Nowhere".to_string(),
            "/channels?source=Library".to_string(),
            format!("/video-playlists?{}", source_query()),
            "/liked-items?type=SONG&source=Library&id=1".to_string(),
        ] {
            let method = if path.starts_with("/liked-items") {
                switchy::http::models::Method::Post
            } else {
                switchy::http::models::Method::Get
            };
            let mut request = RouteRequest::from_path(&path, Default::default());
            request.method = method;
            assert!(
                router.navigate(request).await.is_err(),
                "{path} should fail"
            );
        }
    });
}

#[test]
fn a_video_plays_as_the_quality_of_its_stream() {
    run(|router| async move {
        let quality = get(
            router,
            &format!(
                "/video-quality?videoId=v1&{}&origin={}",
                source_query(),
                tube()
            ),
        )
        .await;
        assert!(quality.contains("Video Pages Tube Opus 160k"), "{quality}");

        // A stream whose format isn't known names only its source
        let quality = get(
            router,
            &format!(
                "/video-quality?videoId=v2&{}&origin={}",
                source_query(),
                tube()
            ),
        )
        .await;
        assert!(quality.contains("\"Video Pages Tube\""), "{quality}");

        // A video with no stream is just a video
        let quality = get(
            router,
            &format!("/video-quality?videoId=missing&{}", source_query()),
        )
        .await;
        assert!(quality.contains("\"Video\""), "{quality}");
    });
}
