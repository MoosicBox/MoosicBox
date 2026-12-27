//! Native desktop application for `MoosicBox` music player.
//!
//! This crate provides the core functionality for the `MoosicBox` native desktop application,
//! including routing, UI rendering, state management, and playback visualization. It serves
//! as the main entry point for the desktop GUI application.
//!
//! # Features
//!
//! * **Router Management** - Global router instance for handling application navigation
//! * **UI Rendering** - Support for multiple rendering backends (HTML, FLTK, egui)
//! * **State Management** - Centralized application state with persistence
//! * **Playback Visualization** - Real-time audio waveform visualization (with `_canvas` feature)
//! * **Action Handling** - UI action dispatching for playback control and navigation
//!
//! # Main Entry Points
//!
//! * [`init()`] - Initialize the application router with all route handlers
//! * [`init_app_state()`] - Initialize application state with persistence and event listeners
//! * [`ROUTER`] - Global router instance for handling application routes
//! * [`STATE`] - Global application state
//! * [`actions::handle_action()`] - Handle UI actions (playback, navigation, etc.)
//! * [`dispatch::Dispatcher`] - Handle UI actions as they come, without a slow one holding up the rest

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::sync::{LazyLock, OnceLock};

use hyperchad::{
    renderer::{Content, Renderer},
    router::Router,
};
use moosicbox_app_native_ui::state;
use moosicbox_config::AppType;
use moosicbox_music_models::ApiSource;

pub mod actions;
pub mod artists;
pub mod autoplay;
mod backups;
pub mod channel_queue;
mod devices;
pub mod dispatch;
mod downloads;
mod events;
mod hidden;
pub mod host;
mod lyrics;
pub mod navigation;
mod new_releases;
mod playlists;
mod queue;
mod removal;
#[cfg(feature = "bmux")]
pub mod renderer_bmux;
mod request;
mod rights;
mod routes;
mod scans;
mod schedules;
#[cfg(feature = "_canvas")]
pub mod spectrum;
pub mod videos;
#[cfg(feature = "_canvas")]
pub mod visualization;
#[cfg(feature = "youtube")]
pub mod youtube;
#[cfg(feature = "youtube-detect")]
pub mod youtube_browsers;

/// Global router instance for handling application routes.
pub static ROUTER: OnceLock<Router> = OnceLock::new();

/// Global renderer instance for rendering UI components.
pub static RENDERER: OnceLock<Box<dyn Renderer>> = OnceLock::new();

/// Global application state, initialized once.
pub static STATE_LOCK: OnceLock<moosicbox_app_state::AppState> = OnceLock::new();

/// Lazily initialized application state, cloned from [`STATE_LOCK`].
pub static STATE: LazyLock<moosicbox_app_state::AppState> =
    LazyLock::new(|| STATE_LOCK.get().unwrap().clone());

/// Application profile identifier.
pub static DEFAULT_PROFILE: &str = "master";

/// Which version of the app this is, such as `0.5.0 (commit 1a2b3c4)`, with
/// the commit it was built from where the build knew it.
#[must_use]
pub fn version() -> String {
    format_version(env!("CARGO_PKG_VERSION"), env!("GIT_HASH"))
}

/// Formats `version` with the short form of the commit `git_hash`, if any.
fn format_version(version: &str, git_hash: &str) -> String {
    git_hash.get(..7).map_or_else(
        || version.to_string(),
        |commit| format!("{version} (commit {commit})"),
    )
}

/// The server profile of the active connection, else [`DEFAULT_PROFILE`].
pub async fn profile() -> String {
    STATE
        .profile
        .read()
        .await
        .clone()
        .unwrap_or_else(|| DEFAULT_PROFILE.to_string())
}

#[cfg(feature = "assets")]
pub mod assets {
    //! Static asset configuration for the application.
    //!
    //! This module defines static asset routes for serving application resources
    //! such as JavaScript files, favicons, and public directory contents.
    use std::{path::PathBuf, sync::LazyLock};

    use hyperchad::renderer;

    static CARGO_MANIFEST_DIR: LazyLock<Option<std::path::PathBuf>> =
        LazyLock::new(|| std::option_env!("CARGO_MANIFEST_DIR").map(Into::into));

    static ASSETS_DIR: LazyLock<PathBuf> = LazyLock::new(|| {
        CARGO_MANIFEST_DIR.as_ref().map_or_else(
            || <PathBuf as std::str::FromStr>::from_str("public").unwrap(),
            |dir| dir.join("public"),
        )
    });

    /// Static asset routes for serving application resources.
    pub static ASSETS: LazyLock<Vec<renderer::assets::StaticAssetRoute>> = LazyLock::new(|| {
        vec![
            #[cfg(feature = "vanilla-js")]
            renderer::assets::StaticAssetRoute {
                route: format!(
                    "/js/{}",
                    hyperchad::renderer_vanilla_js::SCRIPT_NAME_HASHED.as_str()
                ),
                target: renderer::assets::AssetPathTarget::FileContents(
                    hyperchad::renderer_vanilla_js::SCRIPT.as_bytes().into(),
                ),
                not_found_behavior: None,
            },
            renderer::assets::StaticAssetRoute {
                route: "/favicon.ico".to_string(),
                target: ASSETS_DIR.join("favicon.ico").try_into().unwrap(),
                not_found_behavior: None,
            },
            renderer::assets::StaticAssetRoute {
                route: "/public".to_string(),
                target: ASSETS_DIR.clone().try_into().unwrap(),
                not_found_behavior: None,
            },
        ]
    });
}

/// Keeps server requests and the image URLs the pages render asking for the
/// active profile, with the current access token where the server needs one.
/// Access tokens from pairing are refreshed while the app runs, so this runs
/// before every route as well as with every state change.
pub(crate) async fn sync_server_context(app_state: &moosicbox_app_state::AppState) {
    moosicbox_app_native_ui::server::set_profile(&profile().await);
    moosicbox_app_native_ui::server::set_token(app_state.api_token.read().await.as_deref());
}

/// Converts the application state to the UI state representation.
///
/// # Panics
///
/// * If fails to get the current connection from the app state
pub async fn convert_state(app_state: &moosicbox_app_state::AppState) -> state::State {
    let mut state = state::State::default();

    sync_server_context(app_state).await;

    let buffering = app_state.buffering_sessions.read().await.clone();
    let session = app_state.get_current_session_ref().await;
    if let Some(session) = &session {
        state.player.playback = Some(state::PlaybackState {
            session_id: session.session_id,
            playing: session.playing,
            position: session.position.unwrap_or(0),
            seek: session.seek.unwrap_or(0.0),
            volume: session.volume.unwrap_or(1.0),
            items: videos::with_known_chapters(session.playlist.items.clone()),
            repeat: session.repeat,
            shuffle: session.shuffle.is_on(),
            buffering: buffering.contains(&session.session_id),
        });
    }
    drop(session);

    state.connection = STATE.get_active_connection().await.unwrap();
    state.connection_status = app_state.connection_status().await;
    #[cfg(feature = "youtube")]
    {
        state.youtube_reconnect = youtube::reconnect_reason();
    }

    state
}

/// The breakpoints the app's templates name, to register on every renderer.
#[must_use]
pub fn responsive_triggers() -> [(&'static str, hyperchad::transformer::ResponsiveTrigger); 1] {
    [(
        moosicbox_app_native_ui::NARROW,
        hyperchad::transformer::ResponsiveTrigger::MaxWidth(
            hyperchad::transformer::Number::Integer(i64::from(
                moosicbox_app_native_ui::NARROW_MAX_WIDTH,
            )),
        ),
    )]
}

/// Says the app is getting its connection ready, before its first page asks.
///
/// That's the built-in server starting (`built_in`), or the selected server
/// being connected to. Until it's ready, pages wait for it rather than ask
/// for a server to be configured.
///
/// # Errors
///
/// * If the selected server can't be read
pub async fn note_connection_starting(
    state: &moosicbox_app_state::AppState,
    built_in: bool,
) -> Result<(), moosicbox_app_state::AppStateError> {
    let status = if built_in {
        moosicbox_app_models::ConnectionStatus::StartingBackend
    } else if state.get_server_selection().await?.is_some() {
        moosicbox_app_models::ConnectionStatus::Connecting
    } else {
        return Ok(());
    };
    state.set_connection_status(status).await;
    Ok(())
}

/// The UI states the app starts with: the navigation as the user left it.
///
/// # Errors
///
/// * If the saved settings can't be read
pub async fn initial_ui_states(
    state: &moosicbox_app_state::AppState,
) -> Result<[(&'static str, &'static str); 2], moosicbox_app_state::AppStateError> {
    let sidebar = if state.sidebar_collapsed().await? {
        moosicbox_app_native_ui::SIDEBAR_COLLAPSED
    } else {
        moosicbox_app_native_ui::SIDEBAR_EXPANDED
    };
    Ok([
        (moosicbox_app_native_ui::SIDEBAR_STATE, sidebar),
        (
            moosicbox_app_native_ui::NAVIGATION_SIDE_STATE,
            state.navigation_side().await?.ui_state(),
        ),
    ])
}

/// How the app wants elements to look on every renderer: links and lists
/// look like the text around them (the templates style the ones that stand
/// out), and fields are dark with a thin border.
#[must_use]
pub fn element_defaults() -> hyperchad::renderer::ElementDefaults {
    use hyperchad::{
        renderer::{ElementDefaults, ElementKind},
        template::container,
    };

    ElementDefaults::new()
        .plain(ElementKind::Anchor)
        .plain(ElementKind::List)
        .plain(ElementKind::TextField)
        .style(
            ElementKind::TextField,
            container! {
                input type=text
                    background=#1f2224
                    border="1, #3a3d40"
                    border-radius=6
                    padding-x=10
                    padding-y=6;
            },
        )
}

/// Initializes the application router with all route handlers.
///
/// # Examples
///
/// ```ignore
/// let router = moosicbox_app_native::init();
/// // Use the router with an application runtime or renderer.
/// ```
///
/// # Panics
///
/// * If the [`ROUTER`] has already been initialized
#[must_use]
pub fn init() -> Router {
    moosicbox_player::on_playback_event(events::on_playback_event);
    moosicbox_player::on_playback_error(events::on_playback_error);

    let router = Router::new()
        .with_static_route(&["/", "/home"], |_| async {
            rights::page(
                "/",
                routes::titled(
                    moosicbox_app_native_ui::home(&convert_state(&STATE).await),
                    "Home",
                ),
            )
        })
        .with_route_result("/setup", |req| async {
            routes::answer(req, routes::setup_route).await
        })
        .with_route_result("/setup/server", |req| async {
            routes::answer(req, routes::setup_server_route).await
        })
        .with_route_result("/setup/servers", |req| async {
            routes::answer(req, routes::setup_servers_route).await
        })
        .with_route_result("/setup/music", |req| async move {
            routes::handle_route_result(routes::setup_music_route(&req))
        })
        .with_library_routes()
        .with_video_routes()
        .with_playback_routes()
        .with_settings_routes()
        .with_app_settings_routes()
        .with_sign_in_routes()
        .with_downloads_routes();

    moosicbox_assert::assert_or_panic!(ROUTER.set(router.clone()).is_ok(), "Already set ROUTER");

    router
}

/// The app's routes, grouped by area.
trait AppRoutes {
    /// Albums, artists, search and the library.
    fn with_library_routes(self) -> Self;
    /// Videos, channels, video playlists, and the library's videos.
    fn with_video_routes(self) -> Self;
    /// Playback targets, audio zones and playback sessions.
    fn with_playback_routes(self) -> Self;
    /// Settings, connections and music service accounts.
    fn with_settings_routes(self) -> Self;
    /// The app's own settings, such as how the navigation looks.
    fn with_app_settings_routes(self) -> Self;
    /// Pairing with servers and the devices signed in to them.
    fn with_sign_in_routes(self) -> Self;
    /// Downloads and the download queue.
    fn with_downloads_routes(self) -> Self;
    /// The `YouTube` settings section (with `youtube`; none without).
    fn with_youtube_settings_routes(self) -> Self;
}

impl AppRoutes for Router {
    fn with_library_routes(self) -> Self {
        self.with_static_route_result("/albums", |req| async move {
            let url = routes::request_url(&req);
            routes::albums_route(req)
                .await
                .map(|view| rights::page(&url, view))
        })
        .with_route_result("/albums/transfer", |req| async move {
            routes::answer(req, routes::album_transfer_route).await
        })
        .with_route_result("/home/status", |req| async move {
            routes::answer(req, routes::home_status_route).await
        })
        .with_route_result::<Content, _, _, _>("/playlists", |req| async move {
            routes::handle_optional_route_result(playlists::playlists_route(req).await)
        })
        .with_route_result("/playlists/tracks", |req| async move {
            routes::answer(req, playlists::playlist_tracks_route).await
        })
        .with_route_result("/liked-items", |req| async move {
            routes::answer(req, playlists::liked_items_route).await
        })
        .with_route_result("/hidden", |req| async move {
            routes::answer(req, hidden::hidden_route).await
        })
        .with_route_result(
            moosicbox_app_native_ui::removal::REMOVE_ROUTE,
            |req| async move { routes::answer(req, removal::library_items_route).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::removal::EXCLUDED_FILES_ROUTE,
            |req| async move { routes::answer(req, removal::excluded_files_route).await },
        )
        .with_route_result("/playlists/add", |req| async move {
            routes::answer(req, playlists::add_to_playlist_route).await
        })
        .with_route_result("/home/recently-played", |req| async move {
            routes::answer(req, routes::recently_played_route).await
        })
        .with_route_result("/home/recently-added", |req| async move {
            routes::answer(req, routes::recently_added_route).await
        })
        .with_route_result(
            moosicbox_app_native_ui::new_releases::NEW_RELEASES_URL,
            |req| async move { routes::answer(req, new_releases::new_releases_route).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::new_releases::NEW_RELEASES_ALBUMS_URL,
            |req| async move { routes::answer(req, new_releases::new_releases_albums_route).await },
        )
        .with_route_result("/albums-list-start", |req| async move {
            routes::answer(req, routes::albums_list_start_route).await
        })
        .with_route_result("/artists", |req| async move {
            routes::answer(req, routes::artist_route).await
        })
        .with_route_result("/artists-list", |req| async move {
            routes::answer(req, routes::artists_list_route).await
        })
        .with_route_result("/artists/albums-list", |req| async move {
            routes::answer(req, routes::artist_albums_list_route).await
        })
        .with_no_content_result(
            "/search",
            |req| async move { routes::search_route(req).await },
        )
        .with_route_result("/library", |req| async move {
            routes::answer(req, routes::library_route).await
        })
    }

    fn with_video_routes(self) -> Self {
        self.with_route_result("/videos", |req| async move {
            routes::answer(req, videos::video_route).await
        })
        .with_route_result("/channels", |req| async move {
            routes::answer(req, videos::channel_route).await
        })
        .with_route_result("/channels/tab", |req| async move {
            routes::answer(req, videos::channel_tab_route).await
        })
        .with_route_result("/channels/home", |req| async move {
            routes::answer(req, videos::channel_home_route).await
        })
        .with_route_result("/channels/about", |req| async move {
            routes::answer(req, videos::channel_about_route).await
        })
        .with_route_result("/channels/search", |req| async move {
            routes::answer(req, videos::channel_search_route).await
        })
        .with_route_result("/video-playlists", |req| async move {
            routes::answer(req, videos::video_playlist_route).await
        })
        .with_route_result("/video-playlists/videos", |req| async move {
            routes::answer(req, videos::video_playlist_videos_route).await
        })
        .with_route_result(
            moosicbox_app_native_ui::video_library::VIDEO_LIBRARY_URL,
            |req| async move { routes::answer(req, videos::video_library_route).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::video_library::LIBRARY_VIDEOS_URL,
            |req| async move { routes::answer(req, videos::library_videos_route).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::video_library::LIBRARY_VIDEOS_PAGE_URL,
            |req| async move { routes::answer(req, videos::library_videos_page_route).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::media::VIDEO_QUALITY_URL,
            |req| async move { routes::answer(req, videos::video_quality_route).await },
        )
    }

    fn with_playback_routes(self) -> Self {
        self.with_route_result("/audio-zones", |req| async {
            routes::answer(req, routes::audio_zones_route).await
        })
        .with_route_result("/playing-on", |req| async {
            routes::answer(req, routes::playing_on_route).await
        })
        .with_route_result(
            moosicbox_app_native_ui::video_page::AUTOPLAY_RELATED_URL,
            |req| async { routes::answer(req, routes::autoplay_related_route).await },
        )
        .with_route_result("/audio-zones/edit-players", |req| async {
            routes::answer(req, routes::edit_zone_players_route).await
        })
        .with_route_result("/audio-zones/devices", |req| async {
            routes::answer(req, routes::forget_device_route).await
        })
        .with_route_result("/audio-zones/players", |req| async {
            routes::answer(req, routes::audio_zone_players_route).await
        })
        .with_route_result("/playback-target", |req| async {
            routes::answer(req, routes::playback_target_route).await
        })
        .with_route_result::<Content, _, _, _>("/playback-sessions", |req| async {
            routes::handle_optional_route_result(routes::playback_sessions_route(req).await)
        })
        .with_no_content_result("/playback-sessions/select", |req| async {
            routes::select_playback_session_route(req).await
        })
        .with_no_content_result(
            moosicbox_app_native_ui::schedules::SCHEDULED_START_URL,
            |req| async { schedules::scheduled_start_route(req).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::schedules::SLEEP_TIMER_URL,
            |req| async { routes::answer(req, schedules::sleep_timer_route).await },
        )
        .with_route_result("/confirm-delete", |req| async move {
            routes::handle_route_result(routes::confirm_delete_route(&req))
        })
        .with_no_content_result("/connection/reconnect", |req| async move {
            routes::reconnect_route(req).await
        })
        .with_route_result::<Content, _, _, _>(
            moosicbox_app_native_ui::BUILT_IN_SERVER_ROUTE,
            |req| async move {
                routes::handle_optional_route_result(routes::built_in_server_route(req).await)
            },
        )
        .with_route_result("/connection/profile", |req| async move {
            routes::connection_profile_route(req).await
        })
        .with_route_result("/playback-quality", |req| async {
            routes::answer(req, routes::playback_quality_route).await
        })
        .with_route_result(
            moosicbox_app_native_ui::now_playing::NOW_PLAYING_URL,
            |req| async { routes::answer(req, routes::now_playing_route).await },
        )
        .with_route_result(moosicbox_app_native_ui::lyrics::LYRICS_URL, |req| async {
            routes::answer(req, lyrics::lyrics_route).await
        })
        .with_route_result("/signal-path-dot", |req| async {
            routes::answer(req, routes::signal_path_dot_route).await
        })
        .with_route_result("/signal-path", |req| async {
            routes::answer(req, routes::signal_path_route).await
        })
    }

    fn with_sign_in_routes(self) -> Self {
        self.with_route_result(
            moosicbox_app_native_ui::settings::CONNECTION_PAIR_ROUTE,
            |req| async { routes::answer(req, devices::connection_pair_route).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::setup::SETUP_PAIR_ROUTE,
            |req| async { routes::answer(req, devices::setup_pair_route).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::setup::SETUP_CODE_ROUTE,
            |req| async { routes::answer(req, devices::setup_code_route).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::devices::DEVICES_ROUTE,
            |req| async { routes::answer(req, devices::devices_route).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::devices::PENDING_DEVICES_ROUTE,
            |req| async { routes::answer(req, devices::pending_devices_route).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::devices::PENDING_DEVICE_ROUTE,
            |req| async { routes::answer(req, devices::pending_device_route).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::devices::DEVICE_ROUTE,
            |req| async { routes::answer(req, devices::device_route).await },
        )
    }

    fn with_app_settings_routes(self) -> Self {
        self.with_no_content_result(
            moosicbox_app_native_ui::NAVIGATION_SETTINGS_ROUTE,
            |req| async { routes::settings_navigation_route(req).await },
        )
        .with_route_result("/settings/app", |req| async {
            routes::answer(req, routes::settings_app_route).await
        })
    }

    fn with_settings_routes(self) -> Self {
        self.with_route_result("/settings", |req| async {
            routes::answer(req, routes::settings_route).await
        })
        .with_route_result(
            moosicbox_app_native_ui::settings::RESET_ROUTE,
            |req| async { routes::answer(req, routes::settings_reset_route).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::settings::SERVER_DATA_ROUTE,
            |req| async { routes::answer(req, routes::settings_server_data_route).await },
        )
        .with_route_result("/settings/connections", |req| async {
            routes::answer(req, routes::settings_connections_route).await
        })
        .with_route_result("/settings/connection-sign-in", |req| async {
            routes::answer(req, routes::settings_connection_sign_in_route).await
        })
        .with_route_result("/settings/connection-profiles", |req| async {
            routes::answer(req, routes::settings_connection_profiles_route).await
        })
        .with_route_result("/settings/new-connection", |req| async {
            routes::answer(req, routes::settings_new_connection_route).await
        })
        .with_route_result("/settings/select-connection", |req| async {
            routes::answer(req, routes::settings_select_connection_route).await
        })
        .with_no_content_result("/settings/connection-name", |req| async {
            routes::settings_connection_name_route(req).await
        })
        .with_route_result("/settings/music-api-settings", |req| async {
            routes::answer(req, routes::settings_music_api_settings_route).await
        })
        .with_route_result("/settings/download-settings", |req| async {
            routes::answer(req, routes::settings_download_settings_route).await
        })
        .with_route_result("/settings/downloads/download-location", |req| async move {
            routes::answer(req, routes::settings_downloads_download_location_route).await
        })
        .with_route_result(
            "/settings/downloads/default-download-location",
            |req| async move {
                routes::answer(
                    req,
                    routes::settings_downloads_default_download_location_route,
                )
                .await
            },
        )
        .with_route_result(
            moosicbox_app_native_ui::settings::DOWNLOAD_COVERS_ROUTE,
            |req| async move { routes::answer(req, routes::settings_downloads_covers_route).await },
        )
        .with_route_result("/settings/scan-settings", |req| async {
            routes::answer(req, routes::settings_scan_settings_route).await
        })
        .with_route_result("/settings/scan/scan-path", |req| async move {
            routes::answer(req, routes::settings_scan_scan_path_route).await
        })
        .with_route_result(
            moosicbox_app_native_ui::settings::AUTO_SCAN_ROUTE,
            |req| async move { routes::answer(req, routes::settings_scan_auto_scan_route).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::settings::TUNNEL_ROUTE,
            |req| async move { routes::answer(req, routes::settings_tunnel_route).await },
        )
        .with_route_result("/settings/scan/pick-folder", |req| async move {
            routes::answer(req, routes::settings_scan_pick_folder_route).await
        })
        .with_route_result("/settings/downloads/pick-location", |req| async move {
            routes::answer(req, routes::settings_downloads_pick_location_route).await
        })
        .with_route_result(
            moosicbox_app_native_ui::backups::BACKUPS_ROUTE,
            |req| async { routes::answer(req, backups::backups_route).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::backups::RESTORE_ROUTE,
            |req| async { routes::answer(req, backups::restore_route).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::backups::BACKUP_ROUTE,
            |req| async { routes::answer(req, backups::backup_route).await },
        )
        .with_route_result("/music-api/scan", |req| async move {
            routes::answer(req, routes::music_api_scan_route).await
        })
        .with_route_result("/music-api/enable-scan-origin", |req| async move {
            routes::answer(req, routes::music_api_enable_scan_origin_route).await
        })
        .with_route_result("/media-api/auth", |req| async move {
            routes::answer(req, routes::music_api_auth_route).await
        })
        .with_route_result("/media-api/settings", |req| async move {
            routes::answer(req, routes::music_api_settings_save_route).await
        })
        .with_youtube_settings_routes()
    }

    #[cfg(feature = "youtube")]
    fn with_youtube_settings_routes(self) -> Self {
        use moosicbox_app_native_ui::youtube as ui;

        self.with_route_result(ui::YOUTUBE_SETTINGS_URL, |req| async move {
            routes::answer(req, youtube::settings_route).await
        })
        .with_route_result(ui::YOUTUBE_AUTH_MODE_URL, |req| async move {
            routes::answer(req, youtube::auth_mode_route).await
        })
        .with_route_result(ui::YOUTUBE_COOKIES_URL, |req| async move {
            routes::answer(req, youtube::cookies_route).await
        })
        .with_route_result(ui::YOUTUBE_COOKIES_FILE_URL, |req| async move {
            routes::answer(req, youtube::cookies_file_route).await
        })
        .with_route_result(ui::YOUTUBE_BROWSER_COOKIES_URL, |req| async move {
            routes::answer(req, youtube::browser_cookies_route).await
        })
        .with_route_result(ui::YOUTUBE_DETECT_BROWSERS_URL, |req| async move {
            routes::answer(req, youtube::detect_browsers_route).await
        })
        .with_route_result(ui::YOUTUBE_USE_BROWSER_URL, |req| async move {
            routes::answer(req, youtube::use_browser_route).await
        })
        .with_route_result(ui::YOUTUBE_PO_TOKEN_URL, |req| async move {
            routes::answer(req, youtube::po_token_route).await
        })
        .with_route_result(ui::YOUTUBE_PROVISIONING_URL, |req| async move {
            routes::answer(req, youtube::provisioning_route).await
        })
        .with_route_result(ui::YOUTUBE_UPDATE_URL, |req| async move {
            routes::answer(req, youtube::update_route).await
        })
        .with_route_result(ui::YOUTUBE_SYNC_URL, |req| async move {
            routes::answer(req, youtube::sync_route).await
        })
        .with_route_result(ui::YOUTUBE_PHONE_SIGN_IN_URL, |req| async move {
            routes::answer(req, youtube::phone_sign_in_route).await
        })
        .with_route_result(ui::YOUTUBE_QR_CODE_URL, |req| async move {
            routes::handle_route_result(youtube::qr_code_route(&req))
        })
        .with_route_result(ui::YOUTUBE_SIGN_OUT_URL, |req| async move {
            routes::answer(req, youtube::sign_out_route).await
        })
        .with_route_result(ui::YOUTUBE_SIGN_IN_PAGE_URL, |req| async move {
            routes::answer(req, youtube::sign_in_page_route).await
        })
    }

    #[cfg(not(feature = "youtube"))]
    fn with_youtube_settings_routes(self) -> Self {
        self
    }

    fn with_downloads_routes(self) -> Self {
        self.with_route_result("/downloads", |req| async {
            routes::answer(req, routes::downloads_route).await
        })
        .with_route_result(
            moosicbox_app_native_ui::downloads::DOWNLOAD_URL,
            |req| async move { routes::answer(req, routes::download).await },
        )
        .with_route_result(
            moosicbox_app_native_ui::downloads::CONFIRM_DOWNLOAD_URL,
            |req| async move { routes::answer(req, routes::confirm_download_route).await },
        )
        .with_no_content_result("/downloads/retry", |req| async move {
            routes::retry_download_route(req).await
        })
        .with_no_content_result("/downloads/cancel", |req| async move {
            routes::cancel_download_route(req).await
        })
        .with_route_result("/downloads/clear-history", |req| async move {
            routes::answer(req, routes::clear_download_history_route).await
        })
    }
}

/// Registers source identities supported by local integrations or remote bmux libraries.
///
/// # Panics
///
/// * If the global API source registry is poisoned
pub fn register_api_sources() {
    let _ = ApiSource::register_library();

    // Remote libraries can contain provider metadata even when this terminal
    // client has no local provider integration. Register their domain identities
    // before decoding remote album versions and source mappings.
    #[cfg(any(feature = "tidal", feature = "bmux"))]
    ApiSource::register("Tidal", "Tidal");

    #[cfg(any(feature = "qobuz", feature = "bmux"))]
    ApiSource::register("Qobuz", "Qobuz");

    #[cfg(any(feature = "youtube", feature = "bmux"))]
    ApiSource::register("Youtube", "YouTube");
}

/// Initializes the application state with persistence and event listeners.
///
/// # Errors
///
/// * If fails to initialize the persistence database
///
/// # Panics
///
/// * If fails to get or create the persistence directory
pub async fn init_app_state(
    state: moosicbox_app_state::AppState,
) -> Result<moosicbox_app_state::AppState, moosicbox_app_state::AppStateError> {
    register_api_sources();
    let persistence_db = moosicbox_config::get_profile_dir_path(AppType::App, DEFAULT_PROFILE)
        .map(|x| x.join("persistence.db"))
        .unwrap();

    switchy::fs::unsync::create_dir_all(persistence_db.parent().unwrap())
        .await
        .unwrap();

    #[cfg(feature = "youtube")]
    let state = state.with_on_after_handle_ws_message_listener(youtube::handle_ws_message);

    state
        .with_on_current_sessions_updated_listener(events::current_sessions_updated)
        .with_on_audio_zone_with_sessions_updated_listener(events::audio_zone_with_sessions_updated)
        .with_on_connections_updated_listener(events::connections_updated)
        .with_on_connection_status_updated_listener(events::connection_status_updated)
        .with_on_commands_not_sent_listener(events::commands_not_sent)
        .with_on_rights_updated_listener(rights::updated)
        .with_on_after_handle_playback_update_listener(events::handle_playback_update)
        .with_on_before_handle_ws_message_listener(downloads::track_ws_message)
        .with_on_after_handle_ws_message_listener(downloads::handle_ws_message)
        .with_on_after_handle_ws_message_listener(scans::handle_ws_message)
        .with_on_after_handle_ws_message_listener(events::handle_ws_message)
        .with_persistence(persistence_db)
        .await
}

/// Sets up the app state for a test that reads [`STATE`], unless another test
/// already did: tests share the process, so whichever reads it first must find it.
#[cfg(test)]
pub(crate) fn init_test_state() {
    let _ = STATE_LOCK.set(moosicbox_app_state::AppState::new());
}

#[cfg(test)]
mod tests {
    use super::format_version;

    #[test]
    fn the_version_shows_the_short_commit_it_was_built_from() {
        assert_eq!(
            format_version("0.5.0", "1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b"),
            "0.5.0 (commit 1a2b3c4)"
        );
    }

    #[test]
    fn a_build_without_a_commit_shows_just_the_version() {
        assert_eq!(format_version("0.5.0", ""), "0.5.0");
    }
}
