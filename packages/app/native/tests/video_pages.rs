//! The app's video pages and video likes, against a server whose profile has
//! fake video sources: a video's page (its chapters, description and
//! related videos), the channel page (its header, tabs, sorts, home page,
//! about, and search, a page at a time, and its back link) and the queue
//! that keeps loading a channel's tab, the video playlist page (laid out like an
//! album's) and its later pages, where each of them links a video, the
//! fetches the play and queue actions use, the chapters the player learns,
//! the autoplay switch and the related video it queues, liking and unliking a video, adding a source's items
//! to the library, downloading videos, whole playlists and channel tabs (the
//! toast, the count to confirm, and where each video's download is), the
//! library's videos and its downloaded ones, and what a video plays as.
use std::sync::{LazyLock, Mutex};

use actix_web::{HttpResponse, web};
use hyperchad::{renderer::Content, router::RouteRequest};
use moosicbox_app_models::Connection;
use moosicbox_app_native_ui::ActionVideos;
use moosicbox_downloader::{
    AudioQualityTier, DownloadApiSource,
    api::models::{ApiDownloadItem, ApiDownloadTask, ApiDownloadTaskState},
};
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

/// A second source, whose channels have pages like `YouTube`'s
/// ([`FakeVideoApi::with_channel_pages`]).
fn rich() -> ApiSource {
    ApiSource::register("VideoPagesRich", "Video Pages Rich")
}

/// How many videos the rich source's channel has: more than a played
/// channel's first page.
const RICH_VIDEOS: usize = 70;

/// The rich source's channel's video `number`: the higher, the newer and
/// the more viewed.
fn rich_video(number: usize) -> Video {
    Video {
        id: id(&format!("r{number}")),
        title: format!("Rich video {number}"),
        duration: 30.0,
        channel: Some(ChannelRef::new(id("rich"), "The Rich Channel")),
        thumbnails: vec![Thumbnail::new(format!("https://i.example/r{number}.jpg"))],
        view_count: Some(u64::try_from(number).unwrap() * 10),
        published_at: serde_json::from_value(serde_json::json!(format!(
            "2020-01-01T00:{:02}:{:02}",
            number / 60,
            number % 60
        )))
        .ok(),
        source: VideoSource::Api(rich()),
        api_source: rich(),
        ..Video::default()
    }
}

/// The rich source: a channel with videos, two Shorts, and a playlist.
fn rich_api() -> FakeVideoApi {
    let mut videos = (0..RICH_VIDEOS).map(rich_video).collect::<Vec<_>>();
    videos.extend((0..2).map(|number| Video {
        id: id(&format!("short{number}")),
        title: format!("Short number {number}"),
        is_short: true,
        ..rich_video(0)
    }));
    FakeVideoApi::new(rich())
        .with_videos(videos)
        .with_channels(vec![Channel {
            id: id("rich"),
            title: "The Rich Channel".to_string(),
            handle: Some("@rich".to_string()),
            description: Some("All about it, at https://rich.example".to_string()),
            subscriber_count: Some(9_000),
            video_count: Some(u64::try_from(RICH_VIDEOS).unwrap()),
            thumbnails: vec![Thumbnail::new("https://i.example/rich.jpg")],
            banner: Some(Thumbnail::new("https://i.example/rich-banner.jpg")),
            source: VideoSource::Api(rich()),
            api_source: rich(),
            ..Channel::default()
        }])
        .with_playlist(
            VideoPlaylist {
                id: id("rpl"),
                title: "The Rich Playlist".to_string(),
                owner: Some(ChannelRef::new(id("rich"), "The Rich Channel")),
                source: VideoSource::Api(rich()),
                api_source: rich(),
                ..VideoPlaylist::default()
            },
            vec![id("r1")],
        )
        .with_channel_pages()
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

/// The download tasks the server queued, newest last.
static TASKS: LazyLock<Mutex<Vec<ApiDownloadTask>>> = LazyLock::new(Mutex::default);

/// The download tasks queued for `query`'s videos (its `videoId` and
/// `videoIds`), as the server answers them.
fn queue_download_tasks(query: &str) -> Vec<ApiDownloadTask> {
    // The tests' ids and sources need no decoding but the commas between ids
    let query = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (name, value.replace("%2C", ",")))
        .collect::<Vec<_>>();
    let source = query
        .iter()
        .find(|(name, _)| *name == "source")
        .map(|(_, source)| source.parse::<ApiSource>().unwrap())
        .unwrap();
    let ids = query
        .iter()
        .filter(|(name, _)| *name == "videoId" || *name == "videoIds")
        .flat_map(|(_, ids)| ids.split(',').map(ToString::to_string).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let mut tasks = TASKS.lock().unwrap();
    let queued = ids
        .into_iter()
        .map(|video_id| ApiDownloadTask {
            id: u64::try_from(tasks.len()).unwrap() + 1,
            state: ApiDownloadTaskState::Pending,
            item: ApiDownloadItem::Video {
                source: DownloadApiSource::Api(source.clone()),
                title: format!("Downloaded {video_id}"),
                video_id: Id::String(video_id),
                quality: AudioQualityTier::Highest,
                channel_id: None,
                channel: None,
                contains_cover: true,
            },
            file_path: String::new(),
            progress: 0.0,
            bytes: 0,
            total_bytes: None,
            speed: None,
            error: None,
            outcome: None,
        })
        .collect::<Vec<_>>();
    tasks.extend(queued.iter().cloned());
    queued
}

/// The library's video `v120` of the tube, downloaded: a local file.
fn downloaded_library_video() -> Video {
    Video {
        id: Id::Number(1),
        title: "A downloaded video".to_string(),
        duration: 42.0,
        channel: Some(channel_ref()),
        source: VideoSource::Local,
        api_source: ApiSource::library(),
        sources: moosicbox_music_models::ApiSources::default().with_source(tube(), id("v120")),
        ..Video::default()
    }
}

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
    moosicbox_media_api::profiles::PROFILES.upsert(
        PROFILE.to_string(),
        MediaApis::from_apis(
            [],
            [
                api.boxed(),
                rich_api().boxed(),
                // The library keeps one video, downloaded
                FakeVideoApi::new(ApiSource::library())
                    .with_videos(vec![downloaded_library_video()])
                    .with_library()
                    .with_downloads()
                    .boxed(),
            ],
        ),
    );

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
                            let tasks = queue_download_tasks(req.query_string());
                            HttpResponse::Ok()
                                .json(serde_json::json!({ "success": true, "tasks": tasks }))
                        }),
                    )
                    .route(
                        "/downloader/download-tasks",
                        web::get().to(|| async {
                            let tasks = TASKS.lock().unwrap().clone();
                            let total = u32::try_from(tasks.len()).unwrap();
                            HttpResponse::Ok().json(moosicbox_paging::Page::WithTotal {
                                items: tasks,
                                offset: 0,
                                limit: total.max(1),
                                total,
                            })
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
    let _ = rich();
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

fn rich_query() -> String {
    format!("source={}", rich())
}

#[test]
fn a_plain_sources_channel_has_its_videos_and_playlists_tabs_a_page_at_a_time() {
    run(|router| async move {
        let page = get(
            router,
            &format!("/channels?channelId=chan&{}", source_query()),
        )
        .await;

        assert!(page.contains("The Channel"), "{page}");
        assert!(page.contains("@thechannel · 2,500 subscribers"), "{page}");
        assert!(page.contains("PlayChannel"), "{page}");
        // Its tabs: the source's default Videos and Playlists, open on the first
        assert!(
            page.contains("/channels?channelId=chan&source=VideoPagesTube&tab=PLAYLISTS"),
            "{page}"
        );
        // (Its back link goes wherever the last test went)
        assert!(
            !page.contains("channelId=chan&source=VideoPagesTube&tab=ABOUT"),
            "no about: {page}"
        );
        assert!(!page.contains("/channels/search"), "no search: {page}");
        assert!(
            page.contains(
                "/channels/tab?channelId=chan&source=VideoPagesTube&tab=VIDEOS&offset=0&limit=30"
            ),
            "{page}"
        );
        assert!(!page.contains("channel-banners"), "no banner: {page}");

        let videos = get(
            router,
            &format!(
                "/channels/tab?channelId=chan&{}&tab=VIDEOS&offset=0&limit=30",
                source_query()
            ),
        )
        .await;
        assert!(videos.contains("Video number 0"), "{videos}");
        assert!(
            !videos.contains("Video number 30"),
            "a page at a time: {videos}"
        );
        // It can't be sorted: no chips
        assert!(!videos.contains("channel-sorts"), "{videos}");
        // Each card's wide thumbnail comes from the server, never from the source
        assert!(
            videos.contains("/files/videos/v0/200x112?source=VideoPagesTube"),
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
                "/channels/tab?channelId=chan&source=VideoPagesTube&tab=VIDEOS&offset=30&limit=30"
            ),
            "the next page loads once revealed: {videos}"
        );

        // The last page
        let last = get(
            router,
            &format!(
                "/channels/tab?channelId=chan&{}&tab=VIDEOS&offset=120&limit=30",
                source_query()
            ),
        )
        .await;
        assert!(last.contains("Video number 129"), "{last}");
        assert!(!last.contains("Video number 119"), "{last}");
        assert!(!last.contains("offset=150"), "no more after it: {last}");

        let playlists = get(
            router,
            &format!(
                "/channels/tab?channelId=chan&{}&tab=PLAYLISTS",
                source_query()
            ),
        )
        .await;
        assert!(playlists.contains("The Playlist"), "{playlists}");
        assert!(
            playlists.contains("/video-playlists?playlistId=pl"),
            "{playlists}"
        );

        // A tab it doesn't have opens the first
        let live = get(
            router,
            &format!("/channels?channelId=chan&{}&tab=LIVE", source_query()),
        )
        .await;
        assert!(live.contains("tab=VIDEOS&offset=0"), "{live}");
    });
}

#[test]
fn a_channels_page_has_its_banner_tabs_about_and_search_and_opens_on_home() {
    run(|router| async move {
        let page = get(
            router,
            &format!("/channels?channelId=rich&{}", rich_query()),
        )
        .await;

        assert!(page.contains("The Rich Channel"), "{page}");
        assert!(
            page.contains("@rich · 9,000 subscribers · 70 videos"),
            "{page}"
        );
        assert!(
            page.contains("/files/channel-banners/rich/1600x264?source=VideoPagesRich"),
            "{page}"
        );
        for tab in ["HOME", "VIDEOS", "SHORTS", "LIVE", "PLAYLISTS", "ABOUT"] {
            assert!(
                page.contains(&format!(
                    "/channels?channelId=rich&source=VideoPagesRich&tab={tab}"
                )),
                "{tab}: {page}"
            );
        }
        assert!(
            page.contains("/channels/search?channelId=rich&source=VideoPagesRich"),
            "{page}"
        );
        // It opens on its first tab, home, and plays its videos
        assert!(
            page.contains("/channels/home?channelId=rich&source=VideoPagesRich"),
            "{page}"
        );

        let home = get(
            router,
            &format!("/channels/home?channelId=rich&{}", rich_query()),
        )
        .await;
        assert!(
            home.contains("Videos") && home.contains("Rich video 0"),
            "{home}"
        );
        assert!(home.contains("The Rich Playlist"), "{home}");

        let about = get(
            router,
            &format!("/channels/about?channelId=rich&{}", rich_query()),
        )
        .await;
        assert!(about.contains("All about it"), "{about}");
        assert!(about.contains("https://rich.example"), "{about}");
        assert!(about.contains("https://example.com/rich"), "{about}");
        assert!(about.contains("Joined January 01, 2020"), "{about}");
        let views = (0..RICH_VIDEOS).map(|n| n * 10).sum::<usize>();
        assert!(
            about.contains(&format!(
                "{} views",
                moosicbox_app_native_ui::formatting::format_count(u64::try_from(views).unwrap())
            )),
            "{about}"
        );
        let opened = get(
            router,
            &format!("/channels?channelId=rich&{}&tab=ABOUT", rich_query()),
        )
        .await;
        assert!(
            opened.contains("/channels/about?channelId=rich"),
            "{opened}"
        );
    });
}

#[test]
fn a_tab_and_its_sort_are_a_route_whose_pages_load_as_they_scroll() {
    run(|router| async move {
        let page = get(
            router,
            &format!(
                "/channels?channelId=rich&{}&tab=VIDEOS&sort=POPULAR",
                rich_query()
            ),
        )
        .await;
        // Play and Shuffle act on the tab as it's sorted
        assert!(
            page.contains(r#"\"tab\":\"VIDEOS\",\"sort\":\"POPULAR\""#),
            "{page}"
        );
        assert!(
            page.contains(
                "/channels/tab?channelId=rich&source=VideoPagesRich&tab=VIDEOS&sort=POPULAR&offset=0&limit=30"
            ),
            "{page}"
        );

        let popular = get(
            router,
            &format!(
                "/channels/tab?channelId=rich&{}&tab=VIDEOS&sort=POPULAR&offset=0&limit=30",
                rich_query()
            ),
        )
        .await;
        // The chips, the chosen one standing out
        for sort in ["LATEST", "POPULAR", "OLDEST"] {
            assert!(
                popular.contains(&format!(
                    "/channels?channelId=rich&source=VideoPagesRich&tab=VIDEOS&sort={sort}"
                )),
                "{sort}: {popular}"
            );
        }
        // The most viewed first, Shorts on their own tab
        let first = popular.find("Rich video 69").unwrap();
        let second = popular.find("Rich video 68").unwrap();
        assert!(first < second, "{popular}");
        assert!(!popular.contains("Rich video 39\""), "a page at a time");
        assert!(!popular.contains("Short number"), "{popular}");
        assert!(
            popular.contains(
                "/channels/tab?channelId=rich&source=VideoPagesRich&tab=VIDEOS&sort=POPULAR&offset=30&limit=30"
            ),
            "{popular}"
        );

        let next = get(
            router,
            &format!(
                "/channels/tab?channelId=rich&{}&tab=VIDEOS&sort=POPULAR&offset=30&limit=30",
                rich_query()
            ),
        )
        .await;
        assert!(next.contains("Rich video 39"), "{next}");
        assert!(!next.contains("channel-sorts"), "later pages join: {next}");

        let shorts = get(
            router,
            &format!(
                "/channels/tab?channelId=rich&{}&tab=SHORTS&sort=OLDEST",
                rich_query()
            ),
        )
        .await;
        assert!(shorts.contains("Short number 0"), "{shorts}");
        assert!(!shorts.contains("Rich video"), "{shorts}");

        // A tab of playlists can't be sorted: the server says why
        let mut request = RouteRequest::from_path(
            &format!(
                "/channels/tab?channelId=rich&{}&tab=PLAYLISTS&sort=POPULAR",
                rich_query()
            ),
            Default::default(),
        );
        request.method = switchy::http::models::Method::Get;
        assert!(router.navigate(request).await.is_err());
        for path in [
            format!("/channels?channelId=rich&{}&tab=POSTS", rich_query()),
            format!("/channels?channelId=rich&{}&sort=NEWEST", rich_query()),
            format!("/channels/tab?channelId=rich&{}", rich_query()),
        ] {
            let request = RouteRequest::from_path(&path, Default::default());
            assert!(router.navigate(request).await.is_err(), "{path}");
        }
    });
}

#[test]
fn a_channel_search_shows_what_it_found_and_marks_itself_in_the_tabs() {
    run(|router| async move {
        let request = RouteRequest::from_path(
            &format!(
                "/channels/search?channelId=rich&{}&q=video%206&offset=0&limit=5",
                rich_query()
            ),
            Default::default(),
        );
        let Content::View(view) = router.navigate(request).await.unwrap().unwrap() else {
            panic!("not a view");
        };
        let results = format!("{:?}", view.primary);
        assert!(results.contains("Results for"), "{results}");
        assert!(results.contains("Rich video 6\""), "{results}");
        assert!(
            results.contains(
                "/channels/search?channelId=rich&source=VideoPagesRich&q=video%206&offset=5&limit=5"
            ),
            "{results}"
        );
        // The tab bar, none of its tabs standing out
        let tabs = format!("{:?}", view.fragments);
        assert!(tabs.contains("channel-tabs"), "{tabs}");
        assert!(tabs.contains("tab=VIDEOS"), "{tabs}");
        assert!(!tabs.contains("#333"), "{tabs}");

        // A later page is only results
        let request = RouteRequest::from_path(
            &format!(
                "/channels/search?channelId=rich&{}&q=video%206&offset=5&limit=5",
                rich_query()
            ),
            Default::default(),
        );
        let Content::View(view) = router.navigate(request).await.unwrap().unwrap() else {
            panic!("not a view");
        };
        assert!(view.fragments.is_empty());

        // Opened as a page
        let page = get(
            router,
            &format!("/channels?channelId=rich&{}&q=video%206", rich_query()),
        )
        .await;
        assert!(
            page.contains(
                "/channels/search?channelId=rich&source=VideoPagesRich&q=video%206&offset=0&limit=30"
            ),
            "{page}"
        );

        // A blank search asks for something to search for
        let request = RouteRequest::from_path(
            &format!("/channels/search?channelId=rich&{}&q=%20", rich_query()),
            Default::default(),
        );
        let Content::View(view) = router.navigate(request).await.unwrap().unwrap() else {
            panic!("not a view");
        };
        let prompt = format!("{:?}", view.primary);
        assert!(
            prompt.contains("Type what to search this channel for."),
            "{prompt}"
        );
        assert!(view.fragments.is_empty());

        // A source that can't search, or no search at all, fails
        for path in [
            format!("/channels/search?channelId=chan&{}&q=video", source_query()),
            format!("/channels/search?channelId=rich&{}", rich_query()),
        ] {
            let request = RouteRequest::from_path(&path, Default::default());
            assert!(router.navigate(request).await.is_err(), "{path}");
        }
    });
}

#[test]
fn a_channels_back_link_returns_to_where_it_was_opened_from() {
    run(|router| async move {
        // Opened from a search, as the app records each page it shows
        moosicbox_app_native::navigation::record("/search?query=rich", "Search - MoosicBox");
        let page = get(
            router,
            &format!("/channels?channelId=rich&{}", rich_query()),
        )
        .await;
        assert!(page.contains("\"/search?query=rich\""), "{page}");
        moosicbox_app_native::navigation::record(
            &format!("/channels?channelId=rich&{}", rich_query()),
            "The Rich Channel - MoosicBox",
        );

        // Another tab still returns there
        let videos = get(
            router,
            &format!("/channels?channelId=rich&{}&tab=VIDEOS", rich_query()),
        )
        .await;
        assert!(videos.contains("\"/search?query=rich\""), "{videos}");
        assert!(videos.contains("Search"), "{videos}");

        // Opened from a video's page, it returns there
        moosicbox_app_native::navigation::record("/videos?videoId=r3", "Rich video 3 - MoosicBox");
        let again = get(
            router,
            &format!("/channels?channelId=rich&{}", rich_query()),
        )
        .await;
        assert!(again.contains("\"/videos?videoId=r3\""), "{again}");
        assert!(again.contains("Rich video 3"), "{again}");
    });
}

#[test]
fn a_played_channel_tab_keeps_loading_as_its_queue_nears_its_end() {
    use moosicbox_app_native::channel_queue::{self, ChannelList};
    use moosicbox_media_models::Playable as _;
    use moosicbox_session_models::{ApiSession, ApiSessionPlaylist};
    use moosicbox_video_models::{ChannelSort, ChannelTab};

    run(|_| async move {
        let list = ChannelList {
            channel_id: id("rich"),
            api_source: rich(),
            tab: ChannelTab::Videos,
            sort: Some(ChannelSort::Popular),
            shuffle: false,
        };
        // What a play of it queues: its first page, the most viewed first
        let (first, more) = moosicbox_app_native::videos::fetch_channel_tab_videos(
            &rich(),
            &id("rich"),
            ChannelTab::Videos,
            Some(ChannelSort::Popular),
            0,
            channel_queue::CHANNEL_QUEUE_PAGE,
        )
        .await
        .unwrap();
        assert_eq!(first.len(), 50);
        assert!(more);
        assert_eq!(first[0].video_id, id("r69"));
        let session = |items: &[moosicbox_video_models::api::ApiVideo], position: u16| ApiSession {
            session_id: 501,
            position: Some(position),
            playlist: ApiSessionPlaylist {
                session_playlist_id: 501,
                items: items.iter().cloned().map(ApiMediaItem::Video).collect(),
            },
            ..ApiSession::default()
        };
        channel_queue::start(501, list.clone(), 50, first[49].media_ref(), more);

        // Far from the end: nothing, and nothing asked for
        let requests = video_api_requests(async {
            assert_eq!(channel_queue::next_videos(&session(&first, 10)).await, None);
        })
        .await;
        assert_eq!(requests, Vec::<String>::new());

        // Near it: the rest of the tab, in order, once
        let rest = channel_queue::next_videos(&session(&first, 45))
            .await
            .unwrap();
        assert_eq!(rest.len(), RICH_VIDEOS - 50);
        assert_eq!(rest[0].video_id, id("r19"));
        assert_eq!(rest.last().unwrap().video_id, id("r0"));
        let all = [first.clone(), rest].concat();
        // The tab has no more: it's no longer followed
        assert_eq!(channel_queue::followed(501), None);
        assert_eq!(channel_queue::next_videos(&session(&all, 69)).await, None);

        // A queue the user changed isn't extended
        channel_queue::start(502, list, 50, first[49].media_ref(), true);
        let mut changed = first.clone();
        changed.push(moosicbox_video_models::api::ApiVideo::from(video(1)));
        let changed_session = ApiSession {
            session_id: 502,
            ..session(&changed, 49)
        };
        assert_eq!(channel_queue::next_videos(&changed_session).await, None);
        assert_eq!(channel_queue::followed(502), None);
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
            "\\\"type\\\":\\\"Download\\\",\\\"query\\\":\\\"source=VideoPagesTube&videoId=v5\\\"",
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
fn a_channel_the_source_doesnt_know_has_nothing_on_its_tabs() {
    run(|router| async move {
        let playlists = get(
            router,
            &format!(
                "/channels/tab?channelId=nobody&{}&tab=PLAYLISTS",
                source_query()
            ),
        )
        .await;
        assert!(playlists.contains("No playlists here."), "{playlists}");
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

async fn post(router: &hyperchad::router::Router, path: &str) -> String {
    navigate(router, switchy::http::models::Method::Post, path).await
}

#[test]
fn videos_and_whole_video_playlists_are_downloaded() {
    run(|router| async move {
        DOWNLOADS.lock().unwrap().clear();
        post(
            router,
            &format!("/download?{}&videoId=v-1_x", source_query()),
        )
        .await;
        post(
            router,
            &format!("/download?{}&videoPlaylistId=pl", source_query()),
        )
        .await;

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

/// Downloading a video says so in a toast that links to the downloads, and
/// its row and its page show it queued.
#[test]
fn a_download_says_so_and_shows_it_queued() {
    run(|router| async move {
        let answer = post(router, &format!("/download?{}&videoId=v4", source_query())).await;

        assert!(
            answer.contains("Downloading \u{201c}Downloaded v4\u{201d}"),
            "{answer}"
        );
        assert!(answer.contains("View downloads"), "{answer}");
        assert!(answer.contains("\"/downloads\""), "{answer}");
        // Its controls show it queued, wherever they are
        assert!(
            answer.contains("download-video-videopagestube-v4"),
            "{answer}"
        );
        assert!(
            answer.contains("download-button-video-videopagestube-v4"),
            "{answer}"
        );
        assert!(answer.contains("\"Queued\""), "{answer}");

        let page = get(router, &format!("/videos?videoId=v4&{}", source_query())).await;
        assert!(
            page.contains("download-button-video-videopagestube-v4"),
            "{page}"
        );
        assert!(page.contains("\"Queued\""), "{page}");
        assert!(
            !page.contains("/download?source=VideoPagesTube&videoId=v4"),
            "it's not offered again: {page}"
        );
    });
}

/// A row's or a page's Download button downloads by action, not by a
/// request of its own: the download can start (or fail) and redraw that
/// button before the answer arrives, which would drop a request's answer.
/// The action shows the same answer, and its controls say it's queued.
#[test]
fn a_download_buttons_action_downloads_and_shows_it_queued() {
    run(|router| async move {
        DOWNLOADS.lock().unwrap().clear();
        moosicbox_app_native::actions::handle_action(
            moosicbox_app_native_ui::Action::Download {
                query: format!("{}&videoId=v6", source_query()),
            },
            None,
        )
        .await
        .unwrap();

        assert_eq!(
            DOWNLOADS.lock().unwrap().clone(),
            ["source=VideoPagesTube&videoId=v6"]
        );
        let page = get(router, &format!("/videos?videoId=v6&{}", source_query())).await;
        assert!(
            page.contains("download-button-video-videopagestube-v6"),
            "{page}"
        );
        assert!(page.contains("\"Queued\""), "{page}");

        // What it can't download, it says it can't
        let unknown = moosicbox_app_native::actions::handle_action(
            moosicbox_app_native_ui::Action::Download {
                query: "source=NoSuchSource&videoId=v6".to_string(),
            },
            None,
        )
        .await;
        assert!(unknown.is_err(), "{unknown:?}");
    });
}

/// Downloading a whole playlist asks to confirm how many first, and the
/// confirmed download is of the videos it counted.
#[test]
fn downloading_a_whole_playlist_confirms_how_many() {
    run(|router| async move {
        let dialog = get(
            router,
            &format!("/download/confirm?{}&videoPlaylistId=pl", source_query()),
        )
        .await;
        assert!(
            dialog.contains("Download all 130 videos of \u{201c}The Playlist\u{201d}?"),
            "{dialog}"
        );
        assert!(dialog.contains("Download 130 videos"), "{dialog}");
        assert!(dialog.contains("\"Cancel\""), "{dialog}");
        assert!(
            dialog.contains("/download?source=VideoPagesTube&videoPlaylistId=pl"),
            "{dialog}"
        );

        DOWNLOADS.lock().unwrap().clear();
        let requests = video_api_requests(async {
            let answer = post(
                router,
                &format!("/download?{}&videoPlaylistId=pl", source_query()),
            )
            .await;
            assert!(answer.contains("Downloading 130 videos"), "{answer}");
            // The dialog closes
            assert!(
                answer.contains("id: Some(\"dialog\")") || answer.contains("\"dialog\""),
                "{answer}"
            );
        })
        .await;
        assert_eq!(DOWNLOADS.lock().unwrap().len(), 3);
        assert!(
            !requests
                .iter()
                .any(|path| path.starts_with("/video-api/playlist")),
            "the counted videos are downloaded, not fetched again: {requests:?}"
        );
    });
}

/// "Download all in this tab" asks to confirm how many of the tab (in its
/// sort) first, then downloads them in that order.
#[test]
fn downloading_a_channels_tab_confirms_how_many() {
    run(|router| async move {
        let query = format!("{}&channelId=rich&tab=VIDEOS&sort=POPULAR", rich_query());
        let tab = get(
            router,
            &format!(
                "/channels/tab?{}&channelId=rich&tab=VIDEOS&sort=POPULAR",
                rich_query()
            ),
        )
        .await;
        assert!(tab.contains("Download all in this tab"), "{tab}");
        assert!(tab.contains(&format!("/download/confirm?{query}")), "{tab}");

        let dialog = get(router, &format!("/download/confirm?{query}")).await;
        assert!(
            dialog.contains(&format!(
                "Download all {RICH_VIDEOS} videos of \u{201c}The Rich Channel\u{201d}\u{2019}s Videos tab (Popular)?"
            )),
            "{dialog}"
        );

        DOWNLOADS.lock().unwrap().clear();
        let answer = post(router, &format!("/download?{query}")).await;
        assert!(
            answer.contains(&format!("Downloading {RICH_VIDEOS} videos")),
            "{answer}"
        );
        let downloads = DOWNLOADS.lock().unwrap().clone();
        assert_eq!(downloads.len(), 2, "{downloads:?}");
        // Most viewed first
        assert!(
            downloads[0].starts_with(&format!(
                "source=VideoPagesRich&videoIds=r{}%2Cr{}",
                RICH_VIDEOS - 1,
                RICH_VIDEOS - 2
            )),
            "{downloads:?}"
        );

        // A tab of playlists has nothing to download
        let playlists = get(
            router,
            &format!(
                "/channels/tab?{}&channelId=rich&tab=PLAYLISTS",
                rich_query()
            ),
        )
        .await;
        assert!(
            !playlists.contains("Download all in this tab"),
            "{playlists}"
        );
    });
}

/// Library → Videos lists the library's videos, all or only the downloaded
/// ones, and a downloaded video shows downloaded wherever it's listed.
#[test]
fn the_librarys_videos_list_the_downloaded_ones() {
    run(|router| async move {
        let downloaded = get(router, "/library-videos?downloaded=true").await;
        assert!(downloaded.contains("A downloaded video"), "{downloaded}");
        assert!(downloaded.contains("checkmark-white.svg"), "{downloaded}");
        // Its tabs: all of them, and the downloaded ones
        assert!(downloaded.contains("\"/library-videos\""), "{downloaded}");
        assert!(
            downloaded.contains("\"/library-videos?downloaded=true\""),
            "{downloaded}"
        );

        // The fake library keeps no video it wasn't asked to, so all of
        // them is none yet
        let all = get(router, "/library-videos").await;
        assert!(all.contains("No videos yet"), "{all}");
        assert!(!all.contains("A downloaded video"), "{all}");

        // Its source's video is downloaded too
        let page = get(router, &format!("/videos?videoId=v120&{}", source_query())).await;
        assert!(
            page.contains("download-button-video-videopagestube-v120"),
            "{page}"
        );
        assert!(page.contains("\"Downloaded\""), "{page}");
        assert!(
            page.contains("/library-videos?downloaded=true"),
            "it opens the downloaded videos: {page}"
        );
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

        let (channel, more) = moosicbox_app_native::videos::fetch_channel_tab_videos(
            &source,
            &id("chan"),
            moosicbox_video_models::ChannelTab::Videos,
            None,
            0,
            100,
        )
        .await
        .unwrap();
        assert_eq!(channel.len(), 100, "the channel's latest page");
        assert!(more);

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
