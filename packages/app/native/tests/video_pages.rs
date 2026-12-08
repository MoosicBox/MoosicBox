//! The app's video pages and video likes, against a server whose profile has
//! a fake video source: a video's page (its chapters, description and
//! related videos), the channel page (laid out like an artist's) and its
//! sections, page by page, the video playlist page (laid out like an
//! album's) and its later pages, where each of them links a video, the
//! fetches the play and queue actions use, the chapters the player learns,
//! the autoplay switch and the related video it queues, liking and unliking a video, adding a source's items
//! to the library, downloading videos and whole playlists, and what a video
//! plays as.
use std::sync::{LazyLock, Mutex};

use actix_web::{HttpResponse, web};
use hyperchad::{renderer::Content, router::RouteRequest};
use moosicbox_app_models::Connection;
use moosicbox_app_native_ui::ActionVideos;
use moosicbox_media_api::{
    MediaApis,
    test_utils::{FakeVideoApi, LibraryChanges},
};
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
    ChannelRef::new(id("chan"), "The Channel")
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

/// The description of the video `v5`, whose page the tests open.
const VIDEO_5_DESCRIPTION: &str = "Made with https://www.blender.org/download.
The best bit is at 2:05, in the chase.

0:00 Opening
1:30 The chase
7:00 Credits";

/// More videos than one page holds, so a long playlist is fetched page by
/// page.
const VIDEOS: usize = 130;

/// The items the fake server's liked list holds.
static LIKED: LazyLock<Mutex<Vec<ApiMediaItem>>> = LazyLock::new(Mutex::default);

/// What the fake source was asked to add to or remove from its library.
static CHANGES: std::sync::OnceLock<std::sync::Arc<Mutex<LibraryChanges>>> =
    std::sync::OnceLock::new();

/// The query strings of the downloads the server was asked for, in order.
static DOWNLOADS: LazyLock<Mutex<Vec<String>>> = LazyLock::new(Mutex::default);

/// The paths of the video API requests the server answered, in order.
static VIDEO_API_REQUESTS: LazyLock<Mutex<Vec<String>>> = LazyLock::new(Mutex::default);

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
    let mut videos = videos;
    // The video with a page: chapters from its description, a link and a
    // moment in it, and related videos
    videos[5].description = Some(VIDEO_5_DESCRIPTION.to_string());
    videos[5].duration = 600.0;
    videos[5].view_count = Some(4_321);
    // The playlist holds every video, last first
    let items = videos.iter().rev().map(|video| video.id.clone()).collect();
    let api = FakeVideoApi::new(tube())
        .with_videos(videos)
        .with_related("v5", vec![id("v6"), id("v7")])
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
    let api = api.with_library();
    CHANGES.set(api.changes.clone()).unwrap();
    moosicbox_profiles::PROFILES.add(PROFILE.to_string());
    moosicbox_media_api::profiles::PROFILES
        .upsert(PROFILE.to_string(), MediaApis::from_apis([], [api.boxed()]));

    let (address_tx, address_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        actix_web::rt::System::new().block_on(async move {
            let server = actix_web::HttpServer::new(|| {
                actix_web::App::new()
                    .wrap_fn(|request, service| {
                        if request.path().starts_with("/video-api/") {
                            VIDEO_API_REQUESTS
                                .lock()
                                .unwrap()
                                .push(request.path().to_string());
                        }
                        actix_web::dev::Service::call(service, request)
                    })
                    .route(
                        PROBE_PATH,
                        web::get().to(|| async { HttpResponse::Ok().body(PROBE_BODY) }),
                    )
                    .service(moosicbox_video_api_api::bind_services(web::scope(
                        "/video-api",
                    )))
                    .route(
                        "/downloader/download",
                        web::post().to(|req: actix_web::HttpRequest| async move {
                            DOWNLOADS
                                .lock()
                                .unwrap()
                                .push(req.query_string().to_string());
                            HttpResponse::Ok().json(serde_json::json!([]))
                        }),
                    )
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
        assert!(
            page.contains(
                "/channels/videos?channelId=chan&source=VideoPagesTube&offset=0&limit=30"
            ),
            "{page}"
        );
        assert!(
            page.contains("/channels/playlists?channelId=chan"),
            "{page}"
        );

        let videos = get(
            router,
            &format!(
                "/channels/videos?channelId=chan&{}&offset=0&limit=30",
                source_query()
            ),
        )
        .await;
        assert!(videos.contains("Videos"), "{videos}");
        assert!(videos.contains("Video number 0"), "{videos}");
        assert!(
            !videos.contains("Video number 30"),
            "a page at a time: {videos}"
        );
        // Each card's thumbnail comes from the server, never from the source
        assert!(
            videos.contains("/files/videos/v0/200x200?source=VideoPagesTube"),
            "{videos}"
        );
        assert!(!videos.contains("i.example"), "{videos}");
        assert!(videos.contains("PlayVideos"), "{videos}");
        // Each card's thumbnail and title open the video's page
        assert_eq!(
            videos
                .matches("\"/videos?videoId=v0&source=VideoPagesTube\"")
                .count(),
            2,
            "{videos}"
        );
        assert!(
            videos.contains(
                "/channels/videos?channelId=chan&source=VideoPagesTube&offset=30&limit=30"
            ),
            "the next page loads once revealed: {videos}"
        );

        // The last page
        let last = get(
            router,
            &format!(
                "/channels/videos?channelId=chan&{}&offset=120&limit=30",
                source_query()
            ),
        )
        .await;
        assert!(last.contains("Video number 129"), "{last}");
        assert!(!last.contains("Video number 119"), "{last}");
        assert!(!last.contains("offset=150"), "no more after it: {last}");
        assert!(
            !last.contains("\"Videos\""),
            "later pages join the section: {last}"
        );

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
fn a_video_page_shows_the_video_its_chapters_description_and_related_videos() {
    run(|router| async move {
        let page = get(router, &format!("/videos?videoId=v5&{}", source_query())).await;

        assert!(page.contains("Video number 5"), "{page}");
        assert!(page.contains("4,321 views · 10:00"), "{page}");
        // Its channel, with its subscribers, avatar and page
        assert!(page.contains("2,500 subscribers"), "{page}");
        assert!(page.contains("/channels?channelId=chan"), "{page}");
        // A wide thumbnail, from the server only
        assert!(
            page.contains("/files/videos/v5/360x202?source=VideoPagesTube"),
            "{page}"
        );
        assert!(!page.contains("i.example"), "{page}");
        // What can be done with it
        for action in [
            "PlayVideos",
            "QueueVideos",
            "/download?source=VideoPagesTube&videoId=v5",
            "/playlists/add?source=VideoPagesTube&videoId=v5",
            "/video-library?kind=VIDEO&source=VideoPagesTube&id=v5",
            "/liked-items?type=VIDEO&source=VideoPagesTube&id=v5",
        ] {
            assert!(page.contains(action), "{action}: {page}");
        }
        // Its description's link and moment
        assert!(
            page.contains("href: Some(\"https://www.blender.org/download\")")
                && page.contains("target: Some(Blank)"),
            "{page}"
        );
        assert!(page.contains("PlayVideoFrom"), "{page}");
        assert!(page.contains("\\\"start\\\":125.0"), "2:05: {page}");
        // Its chapters, from its description, each playing from its start
        for (title, start) in [
            ("Opening", "0.0"),
            ("The chase", "90.0"),
            ("Credits", "420.0"),
        ] {
            assert!(page.contains(title), "{title}: {page}");
            assert!(
                page.contains(&format!("\\\"start\\\":{start}")),
                "{start}: {page}"
            );
        }
        // Its related videos, opening their pages, with the autoplay switch
        for related in ["v6", "v7"] {
            assert!(
                page.contains(&format!("/videos?videoId={related}&source=VideoPagesTube")),
                "{related}: {page}"
            );
        }
        assert!(!page.contains("/videos?videoId=v8&"), "{page}");
        assert!(
            page.contains("/settings/autoplay-related?on=true"),
            "off by default: {page}"
        );
    });
}

#[test]
fn a_video_page_for_a_video_that_isnt_there_fails() {
    run(|router| async move {
        for path in [
            format!("/videos?videoId=missing&{}", source_query()),
            format!("/videos?{}", source_query()),
            "/videos?videoId=v5&source=Nowhere".to_string(),
        ] {
            let request = RouteRequest::from_path(&path, Default::default());
            assert!(
                router.navigate(request).await.is_err(),
                "{path} should fail"
            );
        }
    });
}

#[test]
fn the_player_learns_a_videos_chapters_from_its_page_once() {
    run(|router| async move {
        // A video queued from a list comes without its chapters
        let bare = |number| {
            let video = moosicbox_video_models::api::ApiVideo::from(video(number));
            ApiMediaItem::Video(moosicbox_video_models::api::ApiVideo {
                description: None,
                ..video
            })
        };
        let chapters = |items: Vec<ApiMediaItem>| {
            moosicbox_app_native::videos::with_known_chapters(items)
                .into_iter()
                .map(|item| {
                    item.as_video()
                        .unwrap()
                        .chapters
                        .iter()
                        .map(|chapter| chapter.title.clone())
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };

        // Opening its page teaches them
        let _ = get(router, &format!("/videos?videoId=v5&{}", source_query())).await;
        assert_eq!(
            chapters(vec![bare(5), bare(6)]),
            vec![
                vec!["Opening".to_string(), "The chase".into(), "Credits".into()],
                vec![]
            ]
        );

        // Playing a video without them fetches its page, once
        let ApiMediaItem::Video(v9) = bare(9) else {
            unreachable!()
        };
        let requests = video_api_requests(async {
            assert!(
                !moosicbox_app_native::videos::load_chapters(&v9).await,
                "it has none"
            );
            assert!(!moosicbox_app_native::videos::load_chapters(&v9).await);
        })
        .await;
        assert_eq!(requests, ["/video-api/video/page"]);
        let ApiMediaItem::Video(v5) = bare(5) else {
            unreachable!()
        };
        let requests = video_api_requests(async {
            assert!(
                !moosicbox_app_native::videos::load_chapters(&v5).await,
                "known"
            );
        })
        .await;
        assert_eq!(requests, Vec::<String>::new());
    });
}

#[test]
fn the_autoplay_switch_turns_playing_related_videos_on_and_off() {
    run(|router| async move {
        let switch = |on: bool| format!("/settings/autoplay-related?on={on}");
        let off = get(router, "/settings/autoplay-related").await;
        assert!(off.contains(&switch(true)), "off by default: {off}");

        let on = navigate(router, switchy::http::models::Method::Post, &switch(true)).await;
        assert!(on.contains(&switch(false)) && on.contains("\"On\""), "{on}");
        let page = get(router, &format!("/videos?videoId=v5&{}", source_query())).await;
        assert!(page.contains(&switch(false)), "the page knows: {page}");
        let settings = get(router, "/settings/app").await;
        assert!(settings.contains(&switch(false)), "{settings}");

        let off = navigate(router, switchy::http::models::Method::Post, &switch(false)).await;
        assert!(
            off.contains(&switch(true)) && off.contains("\"Off\""),
            "{off}"
        );

        let mut request =
            RouteRequest::from_path("/settings/autoplay-related?on=maybe", Default::default());
        request.method = switchy::http::models::Method::Post;
        assert!(
            router.navigate(request).await.is_err(),
            "neither on nor off"
        );
    });
}

#[test]
fn autoplay_queues_a_related_video_once_when_the_queue_is_ending_on_a_video() {
    use moosicbox_app_native::autoplay::related_to_queue;
    use moosicbox_session_models::{ApiSession, ApiSessionPlaylist};
    use switchy::http::models::Method;

    // Session `id` playing the videos `numbers` at `position`
    let session = |id: u64, numbers: &[usize], position: u16| ApiSession {
        session_id: id,
        position: Some(position),
        playlist: ApiSessionPlaylist {
            session_playlist_id: id,
            items: numbers
                .iter()
                .map(|number| ApiMediaItem::Video(video(*number).into()))
                .collect(),
        },
        ..ApiSession::default()
    };
    let queued = |video: Option<moosicbox_video_models::api::ApiVideo>| {
        video.map(|video| video.video_id.to_string())
    };

    run(|router| async move {
        // Off (the default): nothing is added, and nothing is fetched
        let _ = navigate(router, Method::Post, "/settings/autoplay-related?on=false").await;
        let requests = video_api_requests(async {
            assert_eq!(
                queued(related_to_queue(&session(77, &[4, 5], 1)).await),
                None
            );
        })
        .await;
        assert_eq!(requests, Vec::<String>::new());

        let _ = navigate(router, Method::Post, "/settings/autoplay-related?on=true").await;
        // Not ending yet, or repeating: nothing
        assert_eq!(
            queued(related_to_queue(&session(77, &[5, 4], 0)).await),
            None
        );
        let repeating = ApiSession {
            repeat: moosicbox_session_models::RepeatMode::All,
            ..session(77, &[4, 5], 1)
        };
        assert_eq!(queued(related_to_queue(&repeating).await), None);

        // Ending on v5, whose related videos are v6 then v7: v6 is queued
        // already, so v7 plays next, once
        assert_eq!(
            queued(related_to_queue(&session(77, &[6, 5], 1)).await).as_deref(),
            Some("v7")
        );
        assert_eq!(
            queued(related_to_queue(&session(77, &[6, 5], 1)).await),
            None,
            "once per video"
        );
        // Every related video queued, or a video without any: nothing
        assert_eq!(
            queued(related_to_queue(&session(78, &[6, 7, 5], 2)).await),
            None
        );
        assert_eq!(queued(related_to_queue(&session(79, &[12], 0)).await), None);

        let _ = navigate(router, Method::Post, "/settings/autoplay-related?on=false").await;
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
fn a_video_playlist_page_is_laid_out_like_an_albums_a_page_at_a_time() {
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
        assert!(page.contains("130 videos"), "{page}");
        // The first page of videos, in the playlist's order (last first)
        assert!(
            page.contains(&format!("Video number {}", VIDEOS - 1)),
            "{page}"
        );
        assert!(page.contains("Video number 30"), "{page}");
        assert!(!page.contains("Video number 29\""), "{page}");
        assert!(page.contains("PlayVideoPlaylist"), "{page}");
        // A row's thumbnail and title open the video's page, its channel the
        // channel's
        assert!(
            page.contains("\"/videos?videoId=v129&source=VideoPagesTube\""),
            "{page}"
        );
        assert!(
            page.contains(
                "/video-playlists/videos?playlistId=pl&source=VideoPagesTube&offset=100&limit=100"
            ),
            "the next page loads once revealed: {page}"
        );

        let rest = get(
            router,
            &format!(
                "/video-playlists/videos?playlistId=pl&{}&offset=100&limit=100",
                source_query()
            ),
        )
        .await;
        assert!(rest.contains("Video number 29\""), "{rest}");
        assert!(rest.contains("Video number 0\""), "{rest}");
        assert!(!rest.contains("Video number 30\""), "{rest}");
        assert!(!rest.contains("offset=130"), "the last page: {rest}");
        // Its rows play the playlist from where they are in it
        assert!(rest.contains("\\\"position\\\":129"), "{rest}");
    });
}

#[test]
fn source_items_are_added_to_and_removed_from_the_library() {
    run(|router| async move {
        for (kind, id) in [
            ("VIDEO", "v3"),
            ("CHANNEL", "chan"),
            ("VIDEO_PLAYLIST", "pl"),
        ] {
            let url = format!("/video-library?kind={kind}&{}&id={id}", source_query());
            let added = navigate(router, switchy::http::models::Method::Post, &url).await;
            assert!(added.contains("Remove from Library"), "{added}");
            let removed = navigate(router, switchy::http::models::Method::Delete, &url).await;
            assert!(removed.contains("Add to Library"), "{removed}");
        }

        let changes = CHANGES.get().unwrap().lock().unwrap().clone();
        assert_eq!(changes.videos, ["add:v3", "remove:v3"]);
        assert_eq!(changes.channels, ["add:chan", "remove:chan"]);
        assert_eq!(changes.playlists, ["add:pl", "remove:pl"]);

        let mut request = RouteRequest::from_path(
            &format!("/video-library?kind=SONG&{}&id=v3", source_query()),
            Default::default(),
        );
        request.method = switchy::http::models::Method::Post;
        assert!(router.navigate(request).await.is_err(), "an unknown kind");
    });
}

#[test]
fn videos_and_whole_video_playlists_are_downloaded() {
    run(|router| async move {
        DOWNLOADS.lock().unwrap().clear();
        let mut request = RouteRequest::from_path(
            &format!("/download?{}&videoId=v-1_x", source_query()),
            Default::default(),
        );
        request.method = switchy::http::models::Method::Post;
        router.navigate(request).await.unwrap();

        let mut request = RouteRequest::from_path(
            &format!("/download?{}&videoPlaylistId=pl", source_query()),
            Default::default(),
        );
        request.method = switchy::http::models::Method::Post;
        router.navigate(request).await.unwrap();

        let downloads = DOWNLOADS.lock().unwrap().clone();
        assert_eq!(downloads[0], "source=VideoPagesTube&videoId=v-1_x");
        // The playlist's 130 videos, in its order, in batches of 50
        let batches = downloads[1..]
            .iter()
            .map(|query| {
                let ids = query
                    .strip_prefix("source=VideoPagesTube&videoIds=")
                    .unwrap_or_else(|| panic!("{query}"));
                ids.split("%2C")
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            batches.iter().map(Vec::len).collect::<Vec<_>>(),
            [50, 50, 30]
        );
        assert_eq!(batches[0][0], format!("v{}", VIDEOS - 1));
        assert_eq!(batches[2][29], "v0");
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
        assert!(
            moosicbox_app_native::videos::fetch_videos(&source, &[id("v1"), id("missing")])
                .await
                .is_err(),
            "one of the videos the source doesn't have"
        );
    });
}

/// The markup of a button playing `videos`.
fn carried_markup(videos: &ActionVideos) -> String {
    moosicbox_app_native_ui::Action::PlayVideos {
        videos: videos.clone(),
    }
    .to_string()
}

/// The video API requests `test` makes.
async fn video_api_requests<F: Future<Output = ()>>(test: F) -> Vec<String> {
    VIDEO_API_REQUESTS.lock().unwrap().clear();
    test.await;
    std::mem::take(&mut *VIDEO_API_REQUESTS.lock().unwrap())
}

#[test]
fn play_actions_carry_their_videos_and_ask_the_server_nothing() {
    run(|_| async move {
        let videos = [video(3), video(8)].map(moosicbox_video_models::api::ApiVideo::from);
        let carried = ActionVideos::of(&videos);
        // Carried without what playing doesn't use: no description, tags, or
        // image URLs (the server serves images by id): the best thumbnail
        // is kept without its URL, saying there's artwork to show.
        let ActionVideos::Videos { videos: kept } = &carried else {
            panic!("not the videos themselves: {carried:?}");
        };
        assert!(kept.iter().all(|x| x.description.is_none()
            && x.keywords.is_empty()
            && x.thumbnails.len() == 1
            && x.thumbnails[0].url.is_empty()
            && x.channel.as_ref().unwrap().thumbnails.is_empty()));
        assert!(kept.iter().all(|x| {
            moosicbox_media_models::Playable::artwork(x)
                == Some(moosicbox_media_models::ArtworkRef::video(
                    x.video_id.clone(),
                    tube(),
                ))
        }));
        assert_eq!(kept[0].title, "Video number 3");
        assert!(!carried_markup(&carried).contains("i.example"));

        let requests = video_api_requests(async {
            let played = moosicbox_app_native::videos::action_videos(&carried)
                .await
                .unwrap();
            assert_eq!(
                played
                    .iter()
                    .map(|x| x.video_id.clone())
                    .collect::<Vec<_>>(),
                [id("v3"), id("v8")]
            );
        })
        .await;
        assert_eq!(requests, Vec::<String>::new(), "no request per video");

        // An action carrying only ids looks them all up in one request.
        let ids = (0..5)
            .map(|n| id(&format!("v{n}")))
            .rev()
            .collect::<Vec<_>>();
        let requests = video_api_requests(async {
            let played = moosicbox_app_native::videos::action_videos(&ActionVideos::ids(
                ids.clone(),
                tube(),
            ))
            .await
            .unwrap();
            assert_eq!(
                played
                    .iter()
                    .map(|x| x.video_id.clone())
                    .collect::<Vec<_>>(),
                ids
            );
        })
        .await;
        assert_eq!(requests, ["/video-api/videos"]);

        // ...one per hundred ids.
        let many = (0..VIDEOS)
            .map(|n| id(&format!("v{n}")))
            .collect::<Vec<_>>();
        let requests = video_api_requests(async {
            let played = moosicbox_app_native::videos::fetch_videos(&tube(), &many)
                .await
                .unwrap();
            assert_eq!(played.len(), VIDEOS);
        })
        .await;
        assert_eq!(requests, ["/video-api/videos", "/video-api/videos"]);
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
