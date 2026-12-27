//! The app's playback actions, against a server with a fake library: playing
//! an artist plays what its page shows, a slow action doesn't hold up the
//! player's buttons or lose what they do, what changes the queue keeps its
//! order while something new to play takes the place of what still loads, and
//! the player follows its session being deleted.
use std::{
    future::Future,
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use actix_web::{HttpResponse, web};
use hyperchad::{
    actions::logic::Value,
    renderer::{
        Color, Content, ElementDefaults, Handle, RenderRunner, Renderer, ToRenderRunner, View,
        canvas::CanvasUpdate, transformer::ResponsiveTrigger,
    },
    router::{RouteRequest, Router},
};
use moosicbox_app_models::Connection;
use moosicbox_app_native::{
    RENDERER, STATE,
    actions::{handle_action, set_playing},
    artists::{TimeLimits, fetch_tracks},
    channel_queue::{self, ChannelList},
    dispatch::Dispatcher,
};
use moosicbox_app_native_ui::{Action, play_queue::queue_item_id};
use moosicbox_app_state::{AppState, ConnectionConfig, REMOTE_MEDIA_APIS};
use moosicbox_audio_zone_models::ApiPlayer;
use moosicbox_media_api::MediaApis;
use moosicbox_media_models::{ApiMediaItem, MediaRef, Playable as _};
use moosicbox_music_models::{
    AlbumType, ApiSource, ApiSources,
    api::{ApiAlbum, ApiArtist, ApiTrack},
    id::Id,
};
use moosicbox_paging::Page;
use moosicbox_remote_library::RemoteLibraryMusicApi;
use moosicbox_session_models::{
    ApiConnection, ApiSession, ApiSessionPlaylist, PlaybackTarget, RepeatMode,
};
use moosicbox_video_models::{
    ChannelTab,
    api::{ApiChannelItem, ApiVideo},
};
use moosicbox_ws::models::{OutboundPayload, SessionsPayload};
use serde::Deserialize;

const PROFILE: &str = "master";

/// An artist with more albums than a page has, on two sources.
const BIG: u64 = 1;
/// An artist with nothing but a compilation.
const COMPILED: u64 = 2;
/// An artist whose albums load once [`SLOW_LOADS`] allows it.
const SLOW: u64 = 3;
/// An artist whose other source fails.
const HALF: u64 = 4;

/// An artist on another source that never answers.
const HUNG: u64 = 5;
/// An artist whose own source never answers.
const SILENT: u64 = 6;
/// An artist on another source the server no longer has.
const MOVED: u64 = 7;

/// How many albums the slow artist has.
const SLOW_ALBUMS: u64 = 10;

static SLOW_LOADS: AtomicBool = AtomicBool::new(false);
static LOADING: AtomicUsize = AtomicUsize::new(0);
static MOST_LOADING: AtomicUsize = AtomicUsize::new(0);

fn stream() -> ApiSource {
    ApiSource::register("ActionsStream", "Actions Stream")
}

fn broken() -> ApiSource {
    ApiSource::register("ActionsBroken", "Actions Broken")
}

fn hanging() -> ApiSource {
    ApiSource::register("ActionsHanging", "Actions Hanging")
}

fn removed() -> ApiSource {
    ApiSource::register("ActionsRemoved", "Actions Removed")
}

/// The ids of an artist's albums, which are their tracks' as well.
fn album_ids(artist: u64, source: &ApiSource, album_type: AlbumType) -> Vec<u64> {
    let count = match (artist, source.is_library(), album_type) {
        (BIG, true, AlbumType::Lp) => 120,
        (BIG, true, AlbumType::Compilations) => 2,
        (BIG, false, AlbumType::EpsAndSingles)
        | (COMPILED, true, AlbumType::Compilations)
        | (HALF | HUNG | MOVED, true, AlbumType::Lp) => 1,
        (SLOW, true, AlbumType::Lp) => SLOW_ALBUMS,
        _ => 0,
    };
    let section = match album_type {
        AlbumType::Lp => 0,
        AlbumType::EpsAndSingles => 1,
        _ => 2,
    } + if source.is_library() { 0 } else { 3 };
    (0..count)
        .map(|n| artist * 10_000 + section * 1000 + n)
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtistQuery {
    artist_id: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AlbumsQuery {
    artist_id: u64,
    source: ApiSource,
    album_type: AlbumType,
    offset: Option<u32>,
    limit: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VersionsQuery {
    album_id: u64,
    source: ApiSource,
}

async fn artist(query: web::Query<ArtistQuery>) -> HttpResponse {
    let artist_id = Id::Number(query.artist_id);
    let api_sources = ApiSources::default().with_source(ApiSource::library(), artist_id.clone());
    let api_sources = match query.artist_id {
        BIG => api_sources.with_source(stream(), artist_id.clone()),
        HALF => api_sources.with_source(broken(), artist_id.clone()),
        HUNG => api_sources.with_source(hanging(), artist_id.clone()),
        MOVED => api_sources.with_source(removed(), artist_id.clone()),
        _ => api_sources,
    };
    HttpResponse::Ok().json(ApiArtist {
        artist_id,
        title: "The Artist".into(),
        api_source: ApiSource::library(),
        api_sources,
        ..ApiArtist::default()
    })
}

async fn albums(query: web::Query<AlbumsQuery>) -> HttpResponse {
    if query.source == broken() {
        return HttpResponse::InternalServerError().finish();
    }
    if query.source == removed() {
        return HttpResponse::BadRequest().body("Invalid source");
    }
    if query.source == hanging() || query.artist_id == SILENT {
        std::future::pending::<()>().await;
    }
    let ids = album_ids(query.artist_id, &query.source, query.album_type);
    // Like a source that never answers with more than a page
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(100).min(100);
    let items = ids
        .iter()
        .skip(offset as usize)
        .take(limit as usize)
        .map(|id| ApiAlbum {
            album_id: Id::Number(*id),
            title: format!("Album {id}"),
            album_type: query.album_type,
            api_source: query.source.clone(),
            ..ApiAlbum::default()
        })
        .collect::<Vec<_>>();
    HttpResponse::Ok().json(Page::WithTotal {
        items,
        offset,
        limit,
        total: u32::try_from(ids.len()).unwrap(),
    })
}

fn channel_video(id: &str) -> ApiVideo {
    ApiVideo {
        video_id: Id::String(id.into()),
        title: id.into(),
        api_source: ApiSource::library(),
        ..ApiVideo::default()
    }
}

/// The rest of a channel's videos, which takes a while.
async fn channel_tab() -> HttpResponse {
    actix_web::rt::time::sleep(Duration::from_millis(600)).await;
    HttpResponse::Ok().json(Page::WithTotal {
        items: vec![ApiChannelItem::Video(channel_video("second"))],
        offset: 1,
        limit: 50,
        total: 2,
    })
}

/// The sources the server has.
async fn sources() -> HttpResponse {
    let items = [ApiSource::library(), stream(), broken(), hanging()]
        .iter()
        .map(|source| {
            serde_json::json!({
                "id": source.to_string(),
                "name": source.to_string_display(),
                "loggedIn": true,
                "authState": { "type": "AUTHENTICATED" },
                "supportsScan": false,
                "scanEnabled": false,
            })
        })
        .collect::<Vec<_>>();
    HttpResponse::Ok().json(Page::WithTotal {
        total: u32::try_from(items.len()).unwrap(),
        limit: 100,
        offset: 0,
        items,
    })
}

async fn versions(query: web::Query<VersionsQuery>) -> HttpResponse {
    let loading = LOADING.fetch_add(1, Ordering::SeqCst) + 1;
    MOST_LOADING.fetch_max(loading, Ordering::SeqCst);
    while query.album_id / 10_000 == SLOW && !SLOW_LOADS.load(Ordering::SeqCst) {
        actix_web::rt::time::sleep(Duration::from_millis(5)).await;
    }
    LOADING.fetch_sub(1, Ordering::SeqCst);

    let track = ApiTrack {
        api_source: query.source.clone(),
        ..track(query.album_id)
    };
    HttpResponse::Ok().json(serde_json::json!([{
        "tracks": [track],
        "format": null,
        "bitDepth": null,
        "sampleRate": null,
        "channels": null,
        "source": "LOCAL",
    }]))
}

static SERVER: LazyLock<String> = LazyLock::new(|| {
    let (address_tx, address_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        actix_web::rt::System::new().block_on(async move {
            let server = actix_web::HttpServer::new(|| {
                actix_web::App::new()
                    .route("/video-api/channel/tab", web::get().to(channel_tab))
                    .route("/media-api", web::get().to(sources))
                    .route("/menu/artist", web::get().to(artist))
                    .route("/menu/albums", web::get().to(albums))
                    .route("/menu/album/versions", web::get().to(versions))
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

/// What the app showed outside of its routes' answers.
static SHOWN: Mutex<Vec<String>> = Mutex::new(vec![]);

fn shown() -> Vec<String> {
    SHOWN.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// A renderer that keeps what it's given.
struct Screen;

type ScreenResult<T> = Result<T, Box<dyn std::error::Error + Send + 'static>>;

impl ToRenderRunner for Screen {
    fn to_runner(
        self,
        _: Handle,
    ) -> Result<Box<dyn RenderRunner>, Box<dyn std::error::Error + Send>> {
        unimplemented!("the tests run without a window")
    }
}

#[async_trait::async_trait]
impl Renderer for Screen {
    async fn init(
        &mut self,
        _: f32,
        _: f32,
        _: Option<i32>,
        _: Option<i32>,
        _: Option<Color>,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<&str>,
    ) -> ScreenResult<()> {
        Ok(())
    }

    fn add_responsive_trigger(&mut self, _: String, _: ResponsiveTrigger) {}

    fn set_element_defaults(&mut self, _: ElementDefaults) {}

    async fn emit_event(&self, _: String, _: Option<String>) -> ScreenResult<()> {
        Ok(())
    }

    async fn render(&self, view: View) -> ScreenResult<()> {
        SHOWN
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(view.fragments.iter().map(|x| format!("{x:?}")));
        Ok(())
    }

    async fn render_canvas(&self, _: CanvasUpdate) -> ScreenResult<()> {
        Ok(())
    }
}

/// Has `state` be as when it's connected to the server at `endpoint`.
async fn connected(state: &AppState, endpoint: &str) {
    *state.api_url.write().await = Some(endpoint.into());
    *state.connection_status.write().await = moosicbox_app_models::ConnectionStatus::Ready;
    *state.profile.write().await = Some(PROFILE.into());
    *state.connection_id.write().await = Some("this-app".into());
    *state.current_connections.write().await = vec![ApiConnection {
        connection_id: "this-app".into(),
        name: "This app".into(),
        alive: true,
        players: vec![ApiPlayer {
            player_id: 1,
            audio_output_id: "speakers".into(),
            name: "Speakers".into(),
            playing: false,
            available: true,
        }],
    }];

    let api = |source| {
        let api = RemoteLibraryMusicApi::new(endpoint.into(), source, PROFILE.into());
        std::sync::Arc::new(Box::new(api) as Box<dyn moosicbox_music_api::MusicApi>)
    };
    let mut apis = MediaApis::default();
    apis.add_music(api(ApiSource::library()));
    apis.add_music(api(stream()));
    REMOTE_MEDIA_APIS.upsert(PROFILE.into(), apis);
}

/// The app, connected to the server. Set up once for every test.
static ROUTER: LazyLock<Router> = LazyLock::new(|| {
    let endpoint = SERVER.clone();
    let config = std::env::temp_dir().join(format!("playback-actions-{}", std::process::id()));
    moosicbox_config::set_root_dir(config);

    let runtime = switchy::unsync::runtime::Builder::new().build().unwrap();
    runtime.block_on(async {
        let state = moosicbox_app_native::init_app_state(AppState::new())
            .await
            .unwrap();
        state
            .set_current_connection(&Connection {
                name: "Playback actions".into(),
                api_url: endpoint.clone(),
                profile: None,
                token: None,
            })
            .await
            .unwrap();
        connected(&state, &endpoint).await;
        assert!(moosicbox_app_native::STATE_LOCK.set(state).is_ok());
    });
    assert!(RENDERER.set(Box::new(Screen)).is_ok());
    moosicbox_app_native::init()
});

/// The runtime every test runs on, one at a time: they share the app's state,
/// and its HTTP client's connections live as long as their runtime.
static RUNTIME: LazyLock<Mutex<switchy::unsync::runtime::Runtime>> =
    LazyLock::new(|| Mutex::new(switchy::unsync::runtime::Builder::new().build().unwrap()));

/// Runs `test` with the app's `sessions` being these, the first the current
/// one.
fn run<F: Future<Output = ()>>(sessions: Vec<ApiSession>, test: impl FnOnce() -> F) {
    LazyLock::force(&ROUTER);
    let runtime = RUNTIME.lock().unwrap_or_else(PoisonError::into_inner);
    runtime.block_on(async {
        SLOW_LOADS.store(false, Ordering::SeqCst);
        MOST_LOADING.store(0, Ordering::SeqCst);
        *STATE.current_session_id.write().await = sessions.first().map(|x| x.session_id);
        *STATE.current_sessions.write().await = sessions;
        SHOWN.lock().unwrap_or_else(PoisonError::into_inner).clear();
        test().await;
        SLOW_LOADS.store(true, Ordering::SeqCst);
    });
}

fn track(id: u64) -> ApiTrack {
    ApiTrack {
        track_id: Id::Number(id),
        title: format!("Track {id}"),
        duration: 100.0,
        album_id: Id::Number(id),
        api_source: ApiSource::library(),
        ..ApiTrack::default()
    }
}

/// A session playing the first of the tracks `ids`.
fn session(session_id: u64, ids: &[u64]) -> ApiSession {
    ApiSession {
        session_id,
        name: format!("Session {session_id}"),
        playing: true,
        position: Some(0),
        seek: Some(0.0),
        volume: Some(1.0),
        playback_target: Some(PlaybackTarget::ConnectionOutput {
            connection_id: "this-app".into(),
            output_id: "speakers".into(),
        }),
        playlist: ApiSessionPlaylist {
            session_playlist_id: session_id,
            items: ids.iter().map(|id| track(*id).into()).collect(),
        },
        ..ApiSession::default()
    }
}

async fn current() -> ApiSession {
    STATE.get_current_session().await.expect("no session")
}

fn ids(session: &ApiSession) -> Vec<u64> {
    let id = |item: &ApiMediaItem| item.id().to_string().parse().unwrap();
    session.playlist.items.iter().map(id).collect()
}

/// Waits until the current session is as `expected`.
async fn until(what: &str, expected: impl Fn(&ApiSession) -> bool) {
    let session_id = STATE.current_session_id.read().await.expect("no session");
    until_in(session_id, what, expected).await;
}

/// Waits until the session `session_id` is as `expected`.
async fn until_in(session_id: u64, what: &str, expected: impl Fn(&ApiSession) -> bool) {
    for _ in 0..500 {
        let sessions = STATE.current_sessions.read().await.clone();
        if sessions
            .iter()
            .any(|x| x.session_id == session_id && expected(x))
        {
            return;
        }
        switchy::unsync::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never {what}: {:?}", STATE.current_sessions.read().await);
}

/// Waits until the slow artist's albums are loading.
async fn slow_loading() {
    for _ in 0..500 {
        if LOADING.load(Ordering::SeqCst) > 0 {
            return;
        }
        switchy::unsync::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the slow artist never loads");
}

fn play_artist(artist: u64) -> Action {
    Action::PlayArtist {
        artist_id: Id::Number(artist),
        api_source: ApiSource::library(),
        shuffle: false,
    }
}

fn queue_artist(artist: u64, next: bool) -> Action {
    Action::QueueArtist {
        artist_id: Id::Number(artist),
        api_source: ApiSource::library(),
        next,
    }
}

fn item(track: u64) -> MediaRef {
    MediaRef::track(track, ApiSource::library())
}

fn play_position(position: u16, track: u64) -> Action {
    Action::PlayQueuePosition {
        position,
        item: item(track),
    }
}

fn remove(position: u16, track: u64) -> Action {
    Action::RemoveFromQueue {
        position,
        item: item(track),
    }
}

fn play_album(album: u64) -> Action {
    Action::PlayAlbum {
        album_id: Id::Number(album),
        api_source: ApiSource::library(),
        version_source: None,
        sample_rate: None,
        bit_depth: None,
    }
}

fn add_album(album: u64) -> Action {
    Action::AddAlbumToQueue {
        album_id: Id::Number(album),
        api_source: ApiSource::library(),
        version_source: None,
        sample_rate: None,
        bit_depth: None,
    }
}

fn slow_ids() -> Vec<u64> {
    album_ids(SLOW, &ApiSource::library(), AlbumType::Lp)
}

async fn get(path: &str) -> String {
    let request = RouteRequest::from_path(path, hyperchad::router::RequestInfo::default());
    match ROUTER.navigate(request).await.unwrap().unwrap() {
        Content::View(view) => format!("{view:?}"),
        other => panic!("expected a view for {path}, got {other:?}"),
    }
}

async fn post(path: &str) {
    let mut request = RouteRequest::from_path(path, hyperchad::router::RequestInfo::default());
    request.method = switchy::http::models::Method::Post;
    ROUTER.navigate(request).await.unwrap();
}

/// What follows each `prefix` in `text`, up to the next character that isn't
/// part of a URL.
fn after<'a>(text: &'a str, prefix: &str) -> Vec<&'a str> {
    text.split(prefix)
        .skip(1)
        .map(|x| {
            let end = x.find(|c: char| !(c.is_alphanumeric() || "=&?-_;".contains(c)));
            &x[..end.unwrap_or(x.len())]
        })
        .collect()
}

#[test]
fn playing_an_artist_plays_everything_its_page_shows_in_its_order() {
    run(vec![session(1, &[1])], || async {
        let page = get(&format!("/artists?artistId={BIG}&source=Library")).await;
        let mut on_page = vec![];
        for section in after(&page, "/artists/albums-list") {
            let section = section.replace("&amp;", "&");
            let section = get(&format!("/artists/albums-list{section}")).await;
            let mut albums = after(&section, "/albums?albumId=")
                .into_iter()
                .map(|x| x.split('&').next().unwrap().parse::<u64>().unwrap())
                .collect::<Vec<_>>();
            albums.dedup();
            on_page.extend(albums);
        }
        let expected = [
            album_ids(BIG, &ApiSource::library(), AlbumType::Lp),
            album_ids(BIG, &ApiSource::library(), AlbumType::Compilations),
            album_ids(BIG, &stream(), AlbumType::EpsAndSingles),
        ]
        .concat();
        assert_eq!(expected.len(), 123);
        assert_eq!(on_page, expected);

        handle_action(play_artist(BIG), None).await.unwrap();
        assert_eq!(ids(&current().await), expected);
    });
}

#[test]
fn an_artist_with_only_compilations_plays_them() {
    run(vec![session(1, &[1])], || async {
        handle_action(play_artist(COMPILED), None).await.unwrap();
        assert_eq!(ids(&current().await), [22_000]);
    });
}

#[test]
fn another_source_that_fails_is_left_out_and_the_user_told() {
    run(vec![session(1, &[1])], || async {
        handle_action(play_artist(HALF), None).await.unwrap();
        assert_eq!(ids(&current().await), [40_000]);
        let shown = shown();
        assert!(
            shown.iter().any(|x| x.contains("couldn't be loaded")),
            "{shown:?}"
        );
    });
}

#[test]
fn a_source_that_never_answers_only_holds_up_the_artist_for_so_long() {
    let limits = |own_source, other_source| TimeLimits {
        own_source: Duration::from_millis(own_source),
        other_source: Duration::from_millis(other_source),
    };
    let load = |artist: u64, limits| async move {
        let (artist, source) = (Id::Number(artist), ApiSource::library());
        let loading = fetch_tracks(&artist, &source, limits);
        switchy::unsync::time::timeout(Duration::from_secs(5), loading)
            .await
            .expect("the artist waits for the source")
    };
    run(vec![session(1, &[1])], || async move {
        let loaded = load(HUNG, limits(30_000, 300)).await.unwrap();
        let id = |item: &ApiMediaItem| item.id().to_string();
        let loaded_ids = loaded.tracks.iter().map(id).collect::<Vec<_>>();
        assert_eq!(loaded_ids, ["50000"]);
        assert!(loaded.incomplete);

        // Without its own source there's nothing to play
        assert!(load(SILENT, limits(300, 30_000)).await.is_err());
    });
}

#[test]
fn a_source_the_server_no_longer_has_isnt_missed() {
    run(vec![session(1, &[1])], || async {
        handle_action(play_artist(MOVED), None).await.unwrap();
        assert_eq!(ids(&current().await), [70_000]);
        let shown = shown();
        assert!(
            !shown.iter().any(|x| x.contains("couldn't be loaded")),
            "{shown:?}"
        );
    });
}

#[test]
fn an_artist_without_music_leaves_the_queue_as_it_is() {
    run(vec![session(1, &[1, 2])], || async {
        assert!(handle_action(play_artist(99), None).await.is_err());
        assert_eq!(ids(&current().await), [1, 2]);
    });
}

#[test]
fn the_players_buttons_act_while_an_artist_loads() {
    run(vec![session(1, &[1, 2, 3])], || async {
        let mut dispatcher = Dispatcher::default();
        dispatcher.dispatch(play_artist(SLOW), None).await;
        slow_loading().await;

        dispatcher.dispatch(Action::NextTrack, None).await;
        dispatcher.dispatch(Action::NextTrack, None).await;
        until("two tracks on", |x| x.position == Some(2)).await;
        let volume = Some(Value::Real(0.25));
        dispatcher.dispatch(Action::SetVolume, volume).await;
        until("quieter", |x| x.volume == Some(0.25)).await;
        let half = Some(Value::Real(0.5));
        dispatcher
            .dispatch(Action::SeekCurrentTrackPercent, half)
            .await;
        until("in the middle", |x| x.seek == Some(50.0)).await;
        assert_eq!(ids(&current().await), [1, 2, 3], "it still loads");

        // The user sees that it does
        for _ in 0..200 {
            if shown().iter().any(|x| x.contains("Loading music")) {
                break;
            }
            switchy::unsync::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(shown().iter().any(|x| x.contains("Loading music")));

        SLOW_LOADS.store(true, Ordering::SeqCst);
        until("the artist", |x| ids(x) == slow_ids()).await;
        assert_eq!(current().await.volume, Some(0.25));
        assert!(current().await.playing);
        let most = MOST_LOADING.load(Ordering::SeqCst);
        assert!((2..=4).contains(&most), "{most} albums at once");

        switchy::unsync::time::sleep(Duration::from_millis(100)).await;
        let notices = shown()
            .into_iter()
            .filter(|x| x.contains("\"working\""))
            .collect::<Vec<_>>();
        assert!(
            notices.last().is_some_and(|x| !x.contains("Loading music")),
            "{notices:?}"
        );
    });
}

#[test]
fn something_new_to_play_takes_the_place_of_what_still_loads() {
    run(vec![session(1, &[1])], || async {
        let mut dispatcher = Dispatcher::default();
        dispatcher.dispatch(play_artist(SLOW), None).await;
        slow_loading().await;
        dispatcher.dispatch(queue_artist(SLOW, false), None).await;
        dispatcher.dispatch(play_album(77), None).await;

        until("the album", |x| ids(x) == [77]).await;
        SLOW_LOADS.store(true, Ordering::SeqCst);
        switchy::unsync::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(ids(&current().await), [77], "the artist came after all");
    });
}

#[test]
fn a_queued_track_picked_while_an_artist_loads_plays_instead() {
    run(vec![session(1, &[1, 2, 3])], || async {
        let mut dispatcher = Dispatcher::default();
        dispatcher.dispatch(play_artist(SLOW), None).await;
        slow_loading().await;
        dispatcher.dispatch(play_position(1, 2), None).await;

        until("the second", |x| x.position == Some(1)).await;
        SLOW_LOADS.store(true, Ordering::SeqCst);
        switchy::unsync::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(ids(&current().await), [1, 2, 3]);
    });
}

#[test]
fn what_is_added_keeps_its_order_and_what_happened_meanwhile() {
    run(vec![session(1, &[1, 2])], || async {
        let mut dispatcher = Dispatcher::default();
        dispatcher.dispatch(queue_artist(SLOW, true), None).await;
        dispatcher.dispatch(add_album(77), None).await;
        dispatcher.dispatch(add_album(78), None).await;
        slow_loading().await;
        dispatcher.dispatch(Action::NextTrack, None).await;
        until("the second", |x| x.position == Some(1)).await;
        dispatcher.dispatch(remove(0, 1), None).await;
        until("without the first", |x| ids(x) == [2]).await;

        SLOW_LOADS.store(true, Ordering::SeqCst);
        // The artist comes after the track that's current by now
        let expected = [vec![2], slow_ids(), vec![77, 78]].concat();
        until("all of it", |x| ids(x) == expected).await;
        assert_eq!(current().await.position, Some(0));
    });
}

#[test]
fn the_queue_is_edited_and_played_from_at_once_while_something_loads() {
    run(vec![session(1, &[1, 2, 3, 4])], || async {
        let mut dispatcher = Dispatcher::default();
        dispatcher.dispatch(queue_artist(SLOW, false), None).await;
        slow_loading().await;

        dispatcher.dispatch(remove(1, 2), None).await;
        until("without the second", |x| ids(x) == [1, 3, 4]).await;
        let up = Action::MoveInQueue {
            from: 2,
            to: 1,
            item: item(4),
        };
        dispatcher.dispatch(up, None).await;
        until("the fourth moved up", |x| ids(x) == [1, 4, 3]).await;
        let dragged = Value::String(queue_item_id(2, &item(3)));
        dispatcher
            .dispatch(Action::DropInQueue { to: 1 }, Some(dragged))
            .await;
        until("the third dropped", |x| ids(x) == [1, 3, 4]).await;
        dispatcher.dispatch(play_position(2, 4), None).await;
        until("the last", |x| x.position == Some(2)).await;

        SLOW_LOADS.store(true, Ordering::SeqCst);
        let expected = [vec![1, 3, 4], slow_ids()].concat();
        until("the artist added", |x| ids(x) == expected).await;
        assert_eq!(current().await.position, Some(2));
    });
}

#[test]
fn an_action_on_a_queued_item_only_goes_for_that_item() {
    run(vec![session(1, &[1, 2, 3])], || async {
        // The user saw 2 at the end, where 3 is by now
        let stale = [
            (play_position(2, 2), None),
            (remove(2, 2), None),
            (
                Action::MoveInQueue {
                    from: 2,
                    to: 1,
                    item: item(2),
                },
                None,
            ),
            (
                Action::DropInQueue { to: 1 },
                Some(Value::String(queue_item_id(2, &item(2)))),
            ),
            (remove(9, 2), None),
        ];
        for (action, value) in stale {
            assert!(handle_action(action, value).await.is_err());
            let session = current().await;
            assert_eq!((ids(&session), session.position), (vec![1, 2, 3], Some(0)));
        }
        assert!(shown().iter().any(|x| x.contains("the queue changed")));
    });
}

#[test]
fn clearing_the_queue_clears_what_was_to_be_added() {
    run(vec![session(1, &[1, 2])], || async {
        let mut dispatcher = Dispatcher::default();
        dispatcher.dispatch(queue_artist(SLOW, false), None).await;
        slow_loading().await;
        dispatcher.dispatch(Action::ClearQueue, None).await;
        until("only the current one", |x| ids(x) == [1]).await;

        SLOW_LOADS.store(true, Ordering::SeqCst);
        switchy::unsync::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(ids(&current().await), [1]);
    });
}

/// Plays the slow artist, has `meanwhile` happen while it loads, and answers
/// whether it plays once it's there.
async fn plays_after<F: Future<Output = ()>>(meanwhile: impl FnOnce(Dispatcher) -> F) -> bool {
    let mut dispatcher = Dispatcher::default();
    dispatcher.dispatch(play_artist(SLOW), None).await;
    slow_loading().await;
    meanwhile(dispatcher).await;
    SLOW_LOADS.store(true, Ordering::SeqCst);
    until("the artist", |x| ids(x) == slow_ids()).await;
    current().await.playing
}

#[test]
fn a_pause_while_an_artist_loads_has_it_wait_paused() {
    run(vec![session(1, &[1])], || async {
        let plays = plays_after(|mut dispatcher| async move {
            dispatcher.dispatch(Action::TogglePlayback, None).await;
            until("paused", |x| !x.playing).await;
        });
        assert!(!plays.await, "the button");
    });
    run(vec![session(1, &[1])], || async {
        let plays = plays_after(|mut dispatcher| async move {
            dispatcher.dispatch(Action::TogglePlayback, None).await;
            until("paused", |x| !x.playing).await;
            dispatcher.dispatch(Action::TogglePlayback, None).await;
            until("playing", |x| x.playing).await;
        });
        assert!(plays.await, "played again");
    });

    // The system's controls, where nothing plays yet
    let paused = || {
        vec![ApiSession {
            playing: false,
            ..session(1, &[1])
        }]
    };
    run(paused(), || async {
        let plays = plays_after(|_| async { set_playing(false).await.unwrap() });
        assert!(!plays.await, "a media key");
    });
    run(paused(), || async {
        // A pause before it was asked for doesn't count
        set_playing(false).await.unwrap();
        assert!(plays_after(|_| async {}).await, "asked for since");
    });
}

#[test]
fn music_that_loaded_plays_in_the_session_it_was_asked_for_in() {
    run(vec![session(1, &[1]), session(2, &[2])], || async {
        let mut dispatcher = Dispatcher::default();
        dispatcher.dispatch(play_artist(SLOW), None).await;
        slow_loading().await;
        post("/playback-sessions/select?id=2").await;
        assert_eq!(current().await.session_id, 2);

        SLOW_LOADS.store(true, Ordering::SeqCst);
        until_in(1, "the artist", |x| ids(x) == slow_ids()).await;
        assert_eq!(ids(&current().await), [2], "the other session");
    });
}

/// Whether the user was told that an action failed because of `reason`.
async fn told(reason: &str) {
    for _ in 0..500 {
        if shown().iter().any(|x| x.contains(reason)) {
            return;
        }
        switchy::unsync::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never told {reason:?}: {:?}", shown());
}

#[test]
fn music_for_a_session_deleted_meanwhile_plays_nowhere() {
    run(vec![session(1, &[1]), session(2, &[2])], || async {
        let mut dispatcher = Dispatcher::default();
        dispatcher.dispatch(play_artist(SLOW), None).await;
        slow_loading().await;
        sessions_are(vec![session(2, &[2])]).await;
        current_is(Some(2)).await;

        SLOW_LOADS.store(true, Ordering::SeqCst);
        told("was deleted").await;
        assert_eq!(ids(&current().await), [2]);
    });
}

#[test]
fn music_of_a_server_left_meanwhile_plays_nowhere() {
    let switch_to = |url: String| async move {
        let config = ConnectionConfig::new(url.clone(), PROFILE, "this-app").unwrap();
        STATE.activate_connection(config).await.unwrap();
        connected(&STATE, &url).await;
    };
    run(vec![], || async {
        switch_to(SERVER.clone()).await;
        *STATE.current_sessions.write().await = vec![session(1, &[1])];
        *STATE.current_session_id.write().await = Some(1);
        let mut dispatcher = Dispatcher::default();
        dispatcher.dispatch(play_artist(SLOW), None).await;
        slow_loading().await;

        // It has a session of the same id
        switch_to(SERVER.replace("127.0.0.1", "localhost")).await;
        *STATE.current_sessions.write().await = vec![session(1, &[2])];
        *STATE.current_session_id.write().await = Some(1);

        SLOW_LOADS.store(true, Ordering::SeqCst);
        told("another server").await;
        assert_eq!(ids(&current().await), [2]);

        STATE.disconnect().await.unwrap();
        connected(&STATE, &SERVER).await;
    });
}

#[test]
fn the_notice_stays_until_the_last_action_is_done() {
    let notices = || {
        let shown = shown();
        let notices = shown.iter().filter(|x| x.contains("\"working\""));
        notices
            .map(|x| x.contains("Loading music"))
            .collect::<Vec<_>>()
    };
    let wait_for = |expected: Vec<bool>| async move {
        for _ in 0..300 {
            if notices() == expected {
                return;
            }
            switchy::unsync::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(notices(), expected);
    };
    run(vec![session(1, &[1])], || async move {
        let mut dispatcher = Dispatcher::default();
        let mut other = Dispatcher::default();
        dispatcher.dispatch(play_artist(SLOW), None).await;
        other.dispatch(queue_artist(SLOW, false), None).await;
        wait_for(vec![true]).await;
        switchy::unsync::time::sleep(Duration::from_millis(600)).await;

        // One gives up, the other goes on
        dispatcher.dispatch(play_position(0, 1), None).await;
        switchy::unsync::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(notices(), [true]);

        SLOW_LOADS.store(true, Ordering::SeqCst);
        wait_for(vec![true, false]).await;
    });
}

#[test]
fn a_channels_next_videos_go_to_its_session_without_a_notice() {
    let video = channel_video("first");
    let playing = ApiSession {
        playlist: ApiSessionPlaylist {
            session_playlist_id: 1,
            items: vec![video.clone().into()],
        },
        ..session(1, &[])
    };
    run(vec![playing.clone(), session(2, &[2])], || async move {
        let list = ChannelList {
            channel_id: Id::String("channel".into()),
            api_source: ApiSource::library(),
            tab: ChannelTab::Videos,
            sort: None,
            shuffle: false,
        };
        channel_queue::start(1, list, 1, video.media_ref(), true);
        let select = async {
            switchy::unsync::time::sleep(Duration::from_millis(100)).await;
            post("/playback-sessions/select?id=2").await;
        };
        switchy::unsync::join!(channel_queue::follow(&playing), select);

        until_in(1, "the next video", |x| x.playlist.items.len() == 2).await;
        assert_eq!(ids(&current().await), [2], "the other session");
        let shown = shown();
        assert!(!shown.iter().any(|x| x.contains("Loading music")));
    });
}

#[test]
fn next_and_previous_go_around_a_queue_that_repeats() {
    let repeating = ApiSession {
        repeat: RepeatMode::All,
        position: Some(2),
        ..session(1, &[1, 2, 3])
    };
    run(vec![repeating], || async {
        handle_action(Action::NextTrack, None).await.unwrap();
        assert_eq!(current().await.position, Some(0));
        handle_action(Action::PreviousTrack, None).await.unwrap();
        assert_eq!(current().await.position, Some(2));
    });
}

/// Has the server tell that these are its sessions now.
async fn sessions_are(payload: Vec<ApiSession>) {
    STATE
        .handle_ws_message(OutboundPayload::Sessions(SessionsPayload { payload }))
        .await
        .unwrap();
}

async fn current_is(session_id: Option<u64>) {
    for _ in 0..500 {
        if *STATE.current_session_id.read().await == session_id {
            return;
        }
        switchy::unsync::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("session {session_id:?} never became the current one");
}

#[test]
fn the_next_session_is_current_once_the_current_one_is_deleted() {
    let sessions = || vec![session(1, &[1]), session(2, &[2]), session(3, &[3])];
    run(sessions(), || async move {
        *STATE.current_session_id.write().await = Some(2);
        let mut left = sessions();
        left.remove(1);
        sessions_are(left).await;
        current_is(Some(3)).await;

        // After the last comes the first
        sessions_are(vec![session(1, &[1])]).await;
        current_is(Some(1)).await;

        handle_action(Action::TogglePlayback, None).await.unwrap();
        assert!(!current().await.playing);
    });
}

#[test]
fn the_player_is_empty_without_sessions_until_play_starts_one() {
    run(vec![session(1, &[1])], || async {
        sessions_are(vec![]).await;
        current_is(None).await;
        for _ in 0..200 {
            if shown().iter().any(|x| x.contains("player-current-playing")) {
                break;
            }
            switchy::unsync::time::sleep(Duration::from_millis(10)).await;
        }
        let last = |id: &str| {
            let shown = shown();
            let last = shown.iter().rfind(|x| x.contains(id));
            last.unwrap_or_else(|| panic!("{id} wasn't shown")).clone()
        };
        assert!(!last("player-current-playing").contains("Track 1"));
        last("player-current-progress");
        last("player-play-button");

        let play = async {
            handle_action(Action::TogglePlayback, None).await.unwrap();
        };
        let server = async {
            switchy::unsync::time::sleep(Duration::from_millis(200)).await;
            let new = ApiSession {
                playing: false,
                position: None,
                ..session(9, &[])
            };
            sessions_are(vec![new]).await;
        };
        switchy::unsync::join!(play, server);
        assert_eq!(current().await.session_id, 9);
        assert!(current().await.playing);
    });
}
