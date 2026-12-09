//! `MoosicBox` desktop and mobile application built with Tauri.
//!
//! This crate provides the core Tauri application for the `MoosicBox` music player,
//! supporting desktop (Windows, macOS, Linux) and mobile (Android, iOS) platforms.
//! It manages playback, WebSocket connections to `MoosicBox` servers, mDNS service
//! discovery, and platform-specific integrations.
//!
//! # Features
//!
//! * **Multi-platform support**: Desktop and mobile platforms via Tauri
//! * **Music playback**: Local playback with multiple audio output backends (CPAL, ASIO, JACK)
//! * **Remote control**: WebSocket-based communication with `MoosicBox` servers
//! * **Service discovery**: Automatic discovery of `MoosicBox` servers via mDNS/Zeroconf
//! * **Multiple sources**: Support for local library, Tidal, and Qobuz
//! * **Native UI**: Optional native UI rendering with Hyperchad framework
//! * **Bundled mode**: Optional embedded server for standalone operation
//!
//! # Main Entry Points
//!
//! * [`run`] - Main entry point to start the Tauri application
//! * [`on_playback_event`] - Callback for playback state changes
//! * [`TauriUpdateAppState`] - Structure for updating application state via Tauri commands
//! * [`TauriPlayerError`] - Error type for Tauri player operations
//!
//! # Example
//!
//! ```rust,no_run
//! # #[cfg(all(not(target_os = "android"), not(target_os = "ios")))]
//! moosicbox_lib::run();
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    env,
    fmt::{Debug, Write},
    path::PathBuf,
    sync::{LazyLock, OnceLock},
};

use moosicbox_app_state::{AppStateError, UPNP_LISTENER_HANDLE};
use moosicbox_mdns::scanner::service::Commander;
use moosicbox_media_models::{ArtworkRef, Playable as _};
use moosicbox_player::{Playback, PlayerError};
use moosicbox_session::models::{ApiSession, ApiUpdateSession, UpdateSession};
use moosicbox_ws::models::{
    InboundPayload, OutboundPayload, SessionUpdatedPayload, UpdateSessionPayload,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager as _};
use tauri_plugin_fs::FsExt as _;
use thiserror::Error;

mod host;
mod mdns;
#[cfg(desktop)]
mod tray;

/// Error type for Tauri player operations.
///
/// This error type is serializable for transmission across the Tauri IPC boundary.
#[derive(Debug, Error, Serialize, Deserialize)]
pub enum TauriPlayerError {
    /// An unknown error occurred.
    #[error("Unknown({0})")]
    Unknown(String),
}

impl From<AppStateError> for TauriPlayerError {
    fn from(err: AppStateError) -> Self {
        Self::Unknown(err.to_string())
    }
}

impl From<PlayerError> for TauriPlayerError {
    fn from(err: PlayerError) -> Self {
        Self::Unknown(err.to_string())
    }
}

/// Error type for application-level operations.
#[derive(Debug, Error)]
pub enum AppError {
    /// A Tauri framework error occurred.
    #[error(transparent)]
    Tauri(#[from] tauri::Error),
    /// An application state error occurred.
    #[error(transparent)]
    AppState(#[from] AppStateError),
    /// An unknown error occurred.
    #[error("Unknown({0})")]
    Unknown(String),
}

static APP: OnceLock<AppHandle> = OnceLock::new();
#[cfg(not(feature = "tauri-logger"))]
static LOG_LAYER: OnceLock<free_log_client::FreeLogLayer> = OnceLock::new();
#[cfg(not(feature = "tauri-logger"))]
static LOG_RUNTIME: OnceLock<moosicbox_log_runtime::init::LoggingHandle> = OnceLock::new();

static STATE_LOCK: OnceLock<moosicbox_app_state::AppState> = OnceLock::new();
static STATE: LazyLock<moosicbox_app_state::AppState> =
    LazyLock::new(|| STATE_LOCK.get().unwrap().clone());

static HTTP_APP: OnceLock<hyperchad::renderer_html_http::HttpApp<native_app::Renderer>> =
    OnceLock::new();

#[cfg(feature = "bundled")]
static THREADS: LazyLock<u16> = LazyLock::new(|| switchy_env::var_parse_or("MAX_THREADS", 64u16));

#[cfg(feature = "bundled")]
static RT: LazyLock<switchy::unsync::runtime::Runtime> = LazyLock::new(|| {
    switchy::unsync::runtime::Builder::new()
        .max_blocking_threads(*THREADS)
        .build()
        .unwrap()
});

async fn get_url_and_query() -> Option<(String, String)> {
    let url = { STATE.api_url.read().await.clone() }?;

    let client_id = STATE.client_id.read().await.clone();
    let signature_token = STATE.signature_token.read().await.clone();

    let mut query = String::new();
    if let Some(client_id) = client_id {
        write!(query, "&clientId={client_id}").unwrap();
    }
    if let Some(signature_token) = signature_token {
        write!(query, "&signature={signature_token}").unwrap();
    }

    Some((url, query))
}

async fn update_player_plugin_playlist(session: ApiSession) {
    use app_tauri_plugin_player::PlayerExt;

    let Some((url, query)) = get_url_and_query().await else {
        return;
    };

    match APP
        .get()
        .unwrap()
        .player()
        .update_state(app_tauri_plugin_player::UpdateState {
            playing: Some(session.playing),
            position: session.position,
            seek: session.seek,
            volume: session.volume,
            playlist: Some(app_tauri_plugin_player::Playlist {
                tracks: session
                    .playlist
                    .items
                    .iter()
                    .map(|x| convert_item(x, &url, &query))
                    .collect::<Vec<_>>(),
            }),
        }) {
        Ok(_resp) => {
            log::debug!("Successfully set state");
        }
        Err(e) => {
            log::error!("Failed to set state: {e:?}");
        }
    }
}

async fn propagate_playback_event(update: UpdateSession, to_plugin: bool) -> Result<(), AppError> {
    if to_plugin {
        propagate_state_to_plugin(update.clone().into()).await;
    }

    let handle = STATE.ws_handle.read().await.clone();

    if let Some(handle) = handle {
        log::debug!("on_playback_event: Sending update session: update={update:?}");

        APP.get().unwrap().emit(
            "ws-message",
            OutboundPayload::SessionUpdated(SessionUpdatedPayload {
                payload: update.clone().into(),
            }),
        )?;

        if let Err(e) = STATE
            .send_ws_message(
                &handle,
                InboundPayload::UpdateSession(UpdateSessionPayload { payload: update }),
                false,
            )
            .await
        {
            log::error!("Failed to propagate UpdateSession ws message: {e:?}");
        }
    } else {
        log::debug!("on_playback_event: No WS_HANDLE to send update to");
    }

    Ok(())
}

/// Callback invoked when a playback event occurs in the player.
///
/// This function propagates playback state changes to both the Tauri plugin
/// and connected WebSocket clients. It spawns an asynchronous task to handle
/// the propagation without blocking the caller.
pub fn on_playback_event(update: &UpdateSession, _current: &Playback) {
    log::debug!("on_playback_event: received update, spawning task to handle update={update:?}");

    switchy::unsync::runtime::Handle::current().spawn_with_name(
        "moosicbox_app: on_playback_event",
        propagate_playback_event(update.to_owned(), true),
    );
}

async fn propagate_state_to_plugin(update: ApiUpdateSession) {
    let current_session_id = { *STATE.current_session_id.read().await };

    if current_session_id.is_some_and(|id| update.session_id == id)
        && let Some((url, query)) = get_url_and_query().await
    {
        use app_tauri_plugin_player::PlayerExt;

        let player = APP.get().unwrap().player();

        log::debug!("propagate_state_to_plugin: update={update:?}");
        if let Err(e) = player.update_state(app_tauri_plugin_player::UpdateState {
            playing: update.playing,
            position: update.position,
            seek: update.seek,
            volume: update.volume,
            playlist: update
                .playlist
                .as_ref()
                .map(|x| app_tauri_plugin_player::Playlist {
                    tracks: x
                        .items
                        .iter()
                        .map(|x| convert_item(x, &url, &query))
                        .collect::<Vec<_>>(),
                }),
        }) {
            log::error!("Failed to update_state: {e:?}");
        }
    }
}

/// The size the OS media session shows an item's artwork at.
const ARTWORK_SIZE: u16 = 300;

/// The player plugin's (the OS media session's) entry for a queued item, read
/// through [`Playable`]: its title, its subtitle as the artist (a track's
/// artist, a video's channel) and its artwork as the cover (a track's album
/// cover, a video's thumbnail, both from the server). A track also has its album
/// and number.
///
/// The entry's id is the item's [`MediaRef`](moosicbox_media_models::MediaRef)
/// key (`TRACK:LOCAL:17`, `VIDEO:API:YouTube:abc`), so items of different
/// kinds and sources never share one.
#[must_use]
fn convert_item(
    item: &moosicbox_media_models::ApiMediaItem,
    url: &str,
    query: &str,
) -> app_tauri_plugin_player::Track {
    let (number, album) = item.as_track().map_or((0, String::new()), |track| {
        (track.number, track.album.clone())
    });

    app_tauri_plugin_player::Track {
        id: item.media_ref().to_string(),
        number,
        title: item.title().to_string(),
        album,
        album_cover: item
            .artwork()
            .map(|artwork| artwork_url(&artwork, url, query)),
        artist: item.subtitle().unwrap_or_default().to_string(),
        artist_cover: None,
        duration: item.duration(),
    }
}

/// The URL of `artwork` from the server at `url` (`query` adds the
/// profile): an album cover, or a video's thumbnail. The server serves every
/// kind of artwork, so the OS media session never fetches an image from where
/// a source keeps it.
#[must_use]
fn artwork_url(artwork: &ArtworkRef, url: &str, query: &str) -> String {
    format!(
        "{url}{}{query}",
        artwork.server_path(ARTWORK_SIZE, ARTWORK_SIZE)
    )
}

/// Handles a command from the media keys, the desktop's now playing controls
/// or Android's media notification with the app's own playback actions, which
/// act on the session wherever it plays.
async fn handle_media_event(
    event: app_tauri_plugin_player::MediaEvent,
) -> Result<(), TauriPlayerError> {
    use hyperchad::actions::logic::Value;
    use moosicbox_app_native::actions::handle_action;
    use moosicbox_app_native_ui::Action;

    log::debug!("handle_media_event: event={event:?}");
    let session = STATE.get_current_session().await;

    if let Some(play) = event.play
        && session
            .as_ref()
            .is_some_and(|session| session.playing != play)
    {
        handle_action(Action::TogglePlayback, None).await?;
    }
    if event.next_track == Some(true) {
        handle_action(Action::NextTrack, None).await?;
    }
    if event.prev_track == Some(true) {
        handle_action(Action::PreviousTrack, None).await?;
    }
    if let Some(seek) = event.seek {
        let duration = session.as_ref().and_then(|session| {
            session
                .playlist
                .items
                .get(usize::from(session.position.unwrap_or(0)))
                .map(moosicbox_media_models::Playable::duration)
        });
        if let Some(duration) = duration.filter(|duration| *duration > 0.0) {
            #[allow(clippy::cast_possible_truncation)]
            let percent = (seek / duration) as f32;
            handle_action(Action::SeekCurrentTrackPercent, Some(Value::Real(percent))).await?;
        }
    }

    Ok(())
}

#[allow(unused)]
fn get_data_dir() -> Result<PathBuf, TauriPlayerError> {
    log::debug!("get_data_dir");

    let path = APP
        .get()
        .unwrap()
        .path()
        .app_data_dir()
        .map_err(|e| TauriPlayerError::Unknown(e.to_string()))?;

    log::debug!("get_data_dir path={}", path.display());

    let scope = APP.get().unwrap().fs_scope();
    scope.allow_directory(&path, true).unwrap();
    assert!(scope.is_allowed(&path));

    Ok(path)
}

/// Hands `rustls-platform-verifier` the JVM and the app's context, so TLS
/// verifies servers with Android's trust store (its Kotlin half is in the
/// APK, `gen/android/app/build.gradle.kts`). Without it, the first HTTPS
/// request panics.
///
/// # Errors
///
/// * If the JVM can't be attached to, or the app's class loader can't be
///   looked up
#[cfg(target_os = "android")]
fn init_android_tls() -> Result<(), jni::errors::Error> {
    let android = ndk_context::android_context();
    // SAFETY: the activity that started the app set the context up with its
    // JVM and its (global) context, which live as long as the process
    let vm = unsafe { jni::JavaVM::from_raw(android.vm().cast()) };
    vm.attach_current_thread(|env| {
        // SAFETY: a valid global reference, borrowed for this call only
        let context = unsafe { jni::objects::JObject::from_raw(env, android.context().cast()) };
        rustls_platform_verifier::android::init_with_env(env, context)
    })
}

#[cfg(not(feature = "tauri-logger"))]
fn init_log() {
    use moosicbox_log_runtime::DynLayer;

    let mut layers = vec![];
    let free_log_layer = free_log_client::FreeLogLayer::new(
        free_log_client::LogsConfig::builder()
            .build()
            .expect("Failed to create FreeLog config"),
    );
    layers.push(Box::new(free_log_layer.clone()) as DynLayer);

    #[cfg(feature = "console-subscriber")]
    if let Some(layer) = moosicbox_logging::console_subscriber_layer() {
        layers.push(Box::new(layer) as DynLayer);
    }

    #[cfg(target_os = "android")]
    let filename = None;
    #[cfg(not(target_os = "android"))]
    let filename = Some("moosicbox_app.log");

    let paths =
        moosicbox_log_runtime::resolve_paths(&moosicbox_log_runtime::LogRuntimePathsConfig {
            app_name: "moosicbox",
            state_dir_env: "MOOSICBOX_STATE_DIR",
            log_dir_env: "MOOSICBOX_LOG_DIR",
        });
    // A broken config file doesn't stop the app; it's reported once logging is up
    let (file_config, file_config_error) =
        match moosicbox_config::file::load_global_config(moosicbox_config::AppType::App) {
            Ok(config) => (config, None),
            Err(e) => (moosicbox_config::file::GlobalConfig::default(), Some(e)),
        };

    let mut log_config = moosicbox_log_runtime::init::InitConfig::new(&paths);
    log_config.source_mode = moosicbox_log_runtime::init::SourceMode::Both;
    log_config.default_env_filter = file_config
        .logging
        .as_ref()
        .and_then(moosicbox_config::file::LoggingConfig::filter_directives);
    if let Some(filename) = filename {
        log_config.sinks.file = Some(moosicbox_log_runtime::init::FileSinkConfig {
            mode: moosicbox_log_runtime::init::FileMode::Exact(filename),
        });
    }
    log_config.extra_layers = layers;

    let handle =
        moosicbox_log_runtime::init::init(log_config).expect("Failed to initialize logging");
    LOG_LAYER
        .set(free_log_layer)
        .expect("Failed to set LOG_LAYER");
    LOG_RUNTIME.set(handle).expect("Failed to set LOG_RUNTIME");

    if let Some(e) = file_config_error {
        log::error!("Ignoring the config file: {e}");
    } else if let Some(path) =
        moosicbox_config::file::find_global_config_file(moosicbox_config::AppType::App)
    {
        log::info!("Using config file {}", path.display());
    }
}

/// The body of a request Android's `WebView` delivered without one, from the
/// header the page's script copied it into.
fn carried_body(headers: &std::collections::BTreeMap<String, String>) -> Option<Vec<u8>> {
    use base64::Engine as _;

    let encoded = headers.get(hyperchad::renderer_vanilla_js::TAURI_BODY_HEADER)?;
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .inspect_err(|e| log::warn!("Ignoring a request body that isn't base64: {e}"))
        .ok()
}

/// HTTP request structure for the native app's custom URI scheme handler.
///
/// This type represents an HTTP request received via Tauri's custom protocol
/// handler, which is used to serve the native application UI.
#[derive(Debug, Serialize, Deserialize)]
pub struct HttpRequest {
    /// The HTTP method (GET, POST, etc.).
    pub method: String,
    /// The request path.
    pub path: String,
    /// Query parameters as key-value pairs.
    pub query: std::collections::BTreeMap<String, String>,
    /// HTTP headers as key-value pairs.
    pub headers: std::collections::BTreeMap<String, String>,
    /// Cookies as key-value pairs.
    pub cookies: std::collections::BTreeMap<String, String>,
    /// Optional request body.
    pub body: Option<Vec<u8>>,
}

async fn handle_http_request(
    request: HttpRequest,
) -> Result<http::Response<Vec<u8>>, TauriPlayerError> {
    use std::{str::FromStr as _, sync::Arc};

    use hyperchad::router::{DEFAULT_CLIENT_INFO, RequestInfo, RouteRequest};

    log::debug!("handle_http_request: request={request:?}");

    let app = HTTP_APP
        .get()
        .ok_or_else(|| TauriPlayerError::Unknown("HttpApp not initialized".to_string()))?;

    if request.path.as_str() == "/$sse" {
        return http::Response::builder()
            .status(204)
            .body(vec![])
            .map_err(|e| TauriPlayerError::Unknown(e.to_string()));
    }

    let req = RouteRequest {
        path: request.path,
        method: switchy::http::models::Method::from_str(request.method.as_str()).unwrap(),
        query: request.query,
        headers: request.headers,
        cookies: request.cookies,
        info: RequestInfo {
            client: DEFAULT_CLIENT_INFO.clone(),
        },
        body: request.body.map(|x| Arc::new(x.into())),
    };

    app.process(&req)
        .await
        .map_err(|e| TauriPlayerError::Unknown(e.to_string()))
}

/// Runs the `MoosicBox` Tauri application.
///
/// This is the main entry point for the application. It initializes all services,
/// configures plugins, sets up the application state, and starts the Tauri runtime.
///
/// # Panics
///
/// * If the data directory cannot be obtained
/// * If the application state fails to initialize
/// * If the `STATE_LOCK` has already been set
/// * If the `HTTP_APP` has already been set
/// * If sending the `WaitForStartup` command fails (with `bundled` feature)
/// * If the bundled app server fails to start (with `bundled` feature)
/// * If the `UPNP_LISTENER_HANDLE` has already been set
/// * If the Tauri application builder fails to build
///
/// # Examples
///
/// ```rust,no_run
/// moosicbox_lib::run();
/// ```
#[cfg_attr(mobile, tauri::mobile_entry_point)]
#[allow(clippy::too_many_lines)]
pub fn run() {
    #[cfg(feature = "bundled")]
    #[allow(clippy::type_complexity)]
    static APP_SERVER_HANDLE: LazyLock<
        std::sync::Mutex<Option<moosicbox_app_tauri_bundled::service::Handle>>,
    > = LazyLock::new(|| std::sync::Mutex::new(None));

    #[cfg(feature = "bundled")]
    #[allow(clippy::type_complexity)]
    static JOIN_APP_SERVER: LazyLock<
        std::sync::Mutex<
            Option<
                switchy::unsync::task::JoinHandle<
                    Result<(), moosicbox_app_tauri_bundled::service::Error>,
                >,
            >,
        >,
    > = LazyLock::new(|| std::sync::Mutex::new(None));

    #[allow(clippy::type_complexity)]
    static JOIN_MDNS_SERVICE: LazyLock<
        std::sync::Mutex<
            Option<
                switchy::unsync::task::JoinHandle<
                    Result<(), moosicbox_mdns::scanner::service::Error>,
                >,
            >,
        >,
    > = LazyLock::new(|| std::sync::Mutex::new(None));

    #[allow(clippy::type_complexity)]
    static JOIN_UPNP_SERVICE: LazyLock<
        std::sync::Mutex<
            Option<switchy::unsync::task::JoinHandle<Result<(), moosicbox_upnp::listener::Error>>>,
        >,
    > = LazyLock::new(|| std::sync::Mutex::new(None));

    #[allow(clippy::type_complexity)]
    static MDNS_HANDLE: LazyLock<
        std::sync::Mutex<Option<moosicbox_mdns::scanner::service::Handle>>,
    > = LazyLock::new(|| std::sync::Mutex::new(None));

    #[cfg(not(feature = "tauri-logger"))]
    init_log();

    // Before anything connects anywhere: every HTTPS request (YouTube, Tidal,
    // Qobuz, a remote server) verifies its server through Android
    #[cfg(target_os = "android")]
    if let Err(e) = init_android_tls() {
        log::error!("TLS can't verify servers through Android: {e:?}");
    }

    #[allow(unused_mut)]
    let mut app_builder = tauri::Builder::default().plugin(tauri_plugin_fs::init());

    #[cfg(feature = "tauri-logger")]
    {
        app_builder = app_builder.plugin(
            tauri_plugin_log::Builder::new()
                .level(log::LevelFilter::Debug)
                .build(),
        );
    }

    {
        app_builder = app_builder.register_asynchronous_uri_scheme_protocol(
            "tauri",
            move |_app, request, responder| {
                fn parse_cookies(header: &str) -> Vec<(String, String)> {
                    header
                        .split(';')
                        .filter_map(|part| {
                            let mut parts = part.trim().splitn(2, '=');
                            let key = parts.next()?.trim();
                            let value = parts.next()?.trim();
                            Some((key.to_string(), value.to_string()))
                        })
                        .collect()
                }

                log::debug!("handle_tauri_request: request={request:?}");

                let path = request.uri().path().to_string();
                let method = request.method().to_string();
                let headers = request
                    .headers()
                    .iter()
                    .map(|(name, value)| {
                        (
                            name.to_string(),
                            value.to_str().unwrap_or_default().to_string(),
                        )
                    })
                    .collect();

                let cookies = request
                    .headers()
                    .get("Cookie")
                    .map(|x| parse_cookies(x.to_str().unwrap_or_default()))
                    .unwrap_or_default()
                    .into_iter()
                    .collect();

                let query = request
                    .uri()
                    .query()
                    .map(qstring::QString::from)
                    .unwrap_or_default();

                let query = std::collections::BTreeMap::from_iter(query.into_pairs());

                let body = request.into_body();
                let body = if body.is_empty() {
                    carried_body(&headers)
                } else {
                    Some(body)
                };
                let http_request = HttpRequest {
                    method,
                    path,
                    query,
                    headers,
                    cookies,
                    body,
                };

                tauri::async_runtime::spawn(async move {
                    let response = match handle_http_request(http_request).await {
                        Ok(response) => response,
                        Err(e) => http::response::Response::builder()
                            .status(500)
                            .body(format!("Error: {e}").into_bytes())
                            .unwrap(),
                    };

                    responder.respond(response);
                });
            },
        );
    }

    #[cfg(desktop)]
    {
        app_builder = app_builder.on_window_event(tray::on_window_event);
    }

    // The window opens where it was last left, at the size it was
    #[cfg(desktop)]
    {
        app_builder = app_builder.plugin(tauri_plugin_window_state::Builder::default().build());
    }

    app_builder = app_builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(app_tauri_plugin_player::init())
        .setup(move |app| {
            APP.get_or_init(|| app.handle().clone());

            let runtime_handle = tauri::async_runtime::block_on(async move {
                switchy::unsync::runtime::Handle::current()
            });

            moosicbox_config::set_root_dir(get_data_dir().unwrap());

            let state = moosicbox_app_state::AppState::new()
                .with_on_before_handle_playback_update_listener(propagate_state_to_plugin)
                .with_on_after_update_playlist_listener(update_player_plugin_playlist);

            let state = runtime_handle.block_on(async move { moosicbox_app_native::init_app_state(state).await }).unwrap();
            STATE_LOCK.set(state).unwrap();
            if let Err(e) = runtime_handle.block_on(moosicbox_app_native::note_connection_starting(
                &STATE,
                cfg!(feature = "bundled"),
            )) {
                log::warn!("Failed to read the selected server: {e:?}");
            }

            {
                use hyperchad::{
                    color::Color, renderer_html_http::HttpApp,
                    renderer_vanilla_js::VanillaJsTagRenderer,
                };
                use moosicbox_app_native::RENDERER;
                use moosicbox_app_native_ui::Action;

                moosicbox_app_native::STATE_LOCK.set(STATE.clone()).unwrap();
                moosicbox_app_native::host::set_host(host::TauriHost::new(app.handle().clone()));
                // Some Linux desktops have no tray; the app runs without one
                #[cfg(desktop)]
                if let Err(e) = tray::init(app.handle()) {
                    log::warn!("No system tray: {e:?}");
                }

                let router = moosicbox_app_native::init();

                let (action_tx, action_rx) = flume::unbounded();

                let tag_renderer = VanillaJsTagRenderer::default();
                let mut renderer = native_app::Renderer::new(tag_renderer, app.handle().clone());
                hyperchad::renderer::Renderer::set_element_defaults(
                    &mut renderer,
                    moosicbox_app_native::element_defaults(),
                );
                for (name, trigger) in moosicbox_app_native::responsive_triggers() {
                    hyperchad::renderer::Renderer::add_responsive_trigger(
                        &mut renderer,
                        name.to_owned(),
                        trigger,
                    );
                }
                match runtime_handle.block_on(moosicbox_app_native::initial_ui_states(&STATE)) {
                    Ok(states) => {
                        for (key, value) in states {
                            hyperchad::renderer::Renderer::set_initial_ui_state(
                                &mut renderer,
                                key.to_owned(),
                                value.to_owned(),
                            );
                        }
                    }
                    Err(e) => log::warn!("Failed to read the navigation settings: {e:?}"),
                }

                moosicbox_assert::assert_or_panic!(
                    RENDERER.set(Box::new(renderer.clone())).is_ok(),
                    "Already set RENDERER"
                );

                let app = HttpApp::new(renderer, router)
                    .with_title("MoosicBox")
                    .with_description("A music app for cows")
                    .with_background(Color::from_hex("#181a1b"))
                    .with_action_tx(action_tx)
                    .with_static_asset_route_handler(|req| {
                        static SCRIPT_PATH: LazyLock<String> = LazyLock::new(|| format!(
                            "/js/{}",
                            hyperchad::renderer_vanilla_js::SCRIPT_NAME_HASHED.as_str()
                        ));
                        log::debug!("static_asset_route_handler: path={}", req.path);
                        let script_path = SCRIPT_PATH.as_str();
                        match req.path.as_str() {
                            "/favicon.ico" => {
                                let favicon_path = "/public/favicon.ico";
                                moosicbox_app_native_image::Asset::get(favicon_path).map(|x| {
                                    log::debug!("static_asset_route_handler (favicon): found image at favicon_path={favicon_path}");
                                    hyperchad::renderer::assets::AssetPathTarget::FileContents(
                                        x.data.to_vec().into(),
                                    )
                                })
                            }
                            _ if req.path == script_path => {
                                log::debug!("static_asset_route_handler (script): found for script_path={script_path}");
                                Some(hyperchad::renderer::assets::AssetPathTarget::FileContents(
                                    hyperchad::renderer_vanilla_js::SCRIPT.as_bytes().into(),
                                ))
                            }
                            path =>  {
                                moosicbox_app_native_image::Asset::get(path).map(|x| {
                                    log::debug!("static_asset_route_handler: found image at path={path}");
                                    hyperchad::renderer::assets::AssetPathTarget::FileContents(
                                        x.data.to_vec().into(),
                                    )
                                })
                            }
                        }
                    });

                runtime_handle.spawn(async move {
                    while let Ok((action, value)) = action_rx.recv_async().await {
                        log::debug!("Received action: action={action} value={value:?}");
                        // One failed action mustn't stop the ones after it
                        let result = match Action::try_from(action) {
                            Ok(action) => {
                                moosicbox_app_native::actions::handle_action(action, value)
                                    .await
                                    .map_err(|e| format!("{e:?}"))
                            }
                            Err(e) => Err(format!("{e:?}")),
                        };
                        if let Err(e) = result {
                            log::error!("Failed to handle action: {e}");
                        }
                    }
                });

                HTTP_APP.set(app).unwrap();

            }

            #[cfg(feature = "client")]
            {
                moosicbox_app_client::init();
            }

            #[cfg(feature = "bundled")]
            let bundled_endpoint = {
                use moosicbox_app_tauri_bundled::service::Commander as _;

                log::debug!("Starting app server");

                let context = moosicbox_app_tauri_bundled::Context::new(&RT.handle())
                    .map_err(|error| AppError::Unknown(error.to_string()))?;
                let server_task = context.server_task();
                let server = moosicbox_app_tauri_bundled::service::Service::new(context);

                let app_server_handle = server.handle();
                let (tx, rx) = switchy::unsync::sync::oneshot::channel();

                let join_app_server = server.start_on(&RT.handle());

                app_server_handle
                    .send_command(moosicbox_app_tauri_bundled::Command::WaitForStartup {
                        sender: tx,
                    })
                    .map_err(|error| AppError::Unknown(error.to_string()))?;

                log::debug!("Waiting for app server to start");

                let ready = RT
                    .block_on(rx)
                    .map_err(|error| AppError::Unknown(error.to_string()))?
                    .map_err(|error| AppError::Unknown(error.to_string()))?;

                log::debug!("App server started at {}", ready.endpoint);

                *JOIN_APP_SERVER.lock().unwrap() = Some(join_app_server);
                *APP_SERVER_HANDLE.lock().unwrap() = Some(app_server_handle);
                (ready.endpoint, server_task)
            };

            // The built-in server is one the app can connect to, and the one
            // it uses until another is selected
            #[cfg(feature = "bundled")]
            {
                let (bundled_endpoint, server_task) = bundled_endpoint;
                STATE.set_built_in_endpoint(bundled_endpoint);
                RT.spawn(async move {
                    let result = server_task.wait().await;
                    if !server_task.abort_requested() {
                        let message = result.map_or_else(
                            |error| format!("Bundled server terminated: {error}"),
                            |()| "Bundled server terminated unexpectedly".to_string(),
                        );
                        log::error!("{message}");
                        STATE.fail_built_in_connection(message).await;
                    }
                });
                RT.block_on(STATE.activate_persisted_connection(
                    moosicbox_app_native::DEFAULT_PROFILE,
                ))?;
            }
            #[cfg(not(feature = "bundled"))]
            tauri::async_runtime::block_on(STATE.activate_persisted_connection(
                moosicbox_app_native::DEFAULT_PROFILE,
            ))?;

            moosicbox_player::on_playback_event(crate::on_playback_event);

            let upnp_service =
                moosicbox_upnp::listener::Service::new(moosicbox_upnp::listener::UpnpContext::new());

            let upnp_service_handle = upnp_service.handle();
            *JOIN_UPNP_SERVICE.lock().unwrap() = Some(upnp_service.start_on(&runtime_handle));

            UPNP_LISTENER_HANDLE
                .set(upnp_service_handle)
                .unwrap_or_else(|_| panic!("Failed to set UPNP_LISTENER_HANDLE"));

            let (mdns_handle, join_mdns_service) = mdns::spawn_mdns_scanner(&runtime_handle);
            *MDNS_HANDLE.lock().unwrap() = Some(mdns_handle);
            *JOIN_MDNS_SERVICE.lock().unwrap() = Some(join_mdns_service);

            // The player plugin reports the system's media controls: the
            // notification and lock screen on Android, media keys and the
            // OS's now playing controls on desktop
            {
                use app_tauri_plugin_player::PlayerExt as _;

                let player = app.player();

                let channel = tauri::ipc::Channel::new(|event| {
                    tauri::async_runtime::spawn(async move {
                        log::trace!("Received event from channel: {event:?}");
                        let event: app_tauri_plugin_player::MediaEvent =
                            event.deserialize().map_err(|x| x.to_string())?;
                        log::debug!("Received media event from channel: {event:?}");

                        handle_media_event(event).await.map_err(|x| x.to_string())?;

                        Ok::<_, String>(())
                    });
                    Ok(())
                });

                log::debug!("moosicbox_app: init_channel");
                if let Err(e) =
                    player.init_channel(app_tauri_plugin_player::InitChannel { channel })
                {
                    log::error!("Failed to init_channel: {e:?}");
                }
            }

            Ok(())
        })
;

    app_builder
        .build(
            #[allow(clippy::large_stack_frames)]
            {
                tauri::generate_context!()
            },
        )
        .expect("error while running tauri application")
        .run(move |_handle, event| {
            log::trace!("event: {event:?}");

            #[cfg(feature = "bundled")]
            {
                use moosicbox_app_tauri_bundled::service::Commander as _;

                static BUFFER: LazyLock<std::sync::RwLock<Vec<tauri::RunEvent>>> =
                    LazyLock::new(|| std::sync::RwLock::new(vec![]));

                let value = APP_SERVER_HANDLE.lock().unwrap().clone();

                if let Some(value) = value {
                    let mut buffer = BUFFER.write().unwrap();

                    for event in buffer.drain(..) {
                        let event = std::sync::Arc::new(event);
                        if let Err(e) = value
                            .send_command(moosicbox_app_tauri_bundled::Command::RunEvent { event })
                        {
                            log::error!("AppServer failed to handle event: {e:?}");
                        }
                    }

                    drop(buffer);

                    let event = std::sync::Arc::new(event);
                    if let Err(e) =
                        value.send_command(moosicbox_app_tauri_bundled::Command::RunEvent { event })
                    {
                        log::error!("AppServer failed to handle event: {e:?}");
                    }
                } else {
                    BUFFER.write().unwrap().push(event);
                }
            }
        });

    #[cfg(feature = "bundled")]
    {
        use moosicbox_app_tauri_bundled::service::Commander as _;

        log::debug!("Shutting down app server..");
        let handle = APP_SERVER_HANDLE.lock().unwrap().take();
        if let Err(e) = handle.unwrap().shutdown() {
            log::error!("AppServer failed to shutdown: {e:?}");
        }
    }

    log::debug!("Shutting down mdns service..");
    {
        let handle = MDNS_HANDLE.lock().unwrap().take();
        if let Err(e) = handle.unwrap().shutdown() {
            log::error!("Failed to shutdown mdns service: {e:?}");
        }
    }

    #[cfg(feature = "bundled")]
    {
        log::debug!("Joining app server...");
        let server = JOIN_APP_SERVER.lock().unwrap().take();
        match tauri::async_runtime::block_on(server.unwrap()) {
            Err(e) => {
                log::error!("Failed to join app server: {e:?}");
            }
            Ok(Err(e)) => {
                log::error!("Failed to join app server: {e:?}");
            }
            _ => {}
        }
    }

    log::debug!("Joining UPnP service..");
    {
        let handle = JOIN_UPNP_SERVICE.lock().unwrap().take();
        if let Err(e) = tauri::async_runtime::block_on(handle.unwrap()) {
            log::error!("Failed to join UPnP service: {e:?}");
        }
    }

    log::debug!("Joining mdns service...");
    {
        let handle = JOIN_MDNS_SERVICE.lock().unwrap().take();
        if let Err(e) = tauri::async_runtime::block_on(handle.unwrap()) {
            log::error!("Failed to join mdns service: {e:?}");
        }
    }
}

mod native_app {
    //! Native app renderer integration: the `HyperChad` app this shell hosts.

    use std::{
        collections::BTreeMap,
        sync::{Arc, LazyLock, Mutex},
    };

    use async_trait::async_trait;
    use hyperchad::{
        renderer::{Color, Handle, HtmlTagRenderer, ToRenderRunner, View},
        renderer_html::html::{container_element_to_html, container_to_html},
        renderer_vanilla_js::VanillaJsTagRenderer,
        transformer::{Container, ResponsiveTrigger, models::Selector},
    };
    use tauri::Emitter as _;

    static HEADERS: LazyLock<BTreeMap<String, String>> = LazyLock::new(BTreeMap::new);

    /// A fragment's markup, the element itself included: the client replaces
    /// the element with the fragment's id with it, so later fragments for the
    /// same id still find it.
    pub fn fragment_html(
        container: &Container,
        tag_renderer: &dyn HtmlTagRenderer,
    ) -> Result<String, std::io::Error> {
        let content = container_to_html(container, tag_renderer)?;
        Ok(tag_renderer.partial_html(&HEADERS, container, content, None, None))
    }

    #[derive(Debug, Clone)]
    pub struct Renderer {
        tag_renderer: Arc<Mutex<VanillaJsTagRenderer>>,
        app_handle: tauri::AppHandle,
    }

    impl Renderer {
        /// Creates a new native app renderer.
        ///
        /// This constructor wraps the `VanillaJsTagRenderer` and Tauri app handle
        /// to create a renderer that emits updates to the Tauri frontend.
        #[must_use]
        pub fn new(tag_renderer: VanillaJsTagRenderer, app_handle: tauri::AppHandle) -> Self {
            Self {
                tag_renderer: Arc::new(Mutex::new(tag_renderer)),
                app_handle,
            }
        }
    }

    impl HtmlTagRenderer for Renderer {
        fn add_responsive_trigger(&mut self, name: String, trigger: ResponsiveTrigger) {
            self.tag_renderer
                .lock()
                .unwrap()
                .add_responsive_trigger(name, trigger);
        }

        fn set_element_defaults(&mut self, defaults: hyperchad::renderer::ElementDefaults) {
            self.tag_renderer
                .lock()
                .unwrap()
                .set_element_defaults(defaults);
        }

        fn set_initial_ui_state(&mut self, key: String, value: String) {
            self.tag_renderer
                .lock()
                .unwrap()
                .set_initial_ui_state(key, value);
        }

        fn element_attrs_to_html(
            &self,
            f: &mut dyn std::io::Write,
            container: &Container,
            is_flex_child: bool,
        ) -> Result<(), std::io::Error> {
            self.tag_renderer
                .lock()
                .unwrap()
                .element_attrs_to_html(f, container, is_flex_child)
        }

        fn reactive_conditions_to_css(
            &self,
            f: &mut dyn std::io::Write,
            container: &Container,
        ) -> Result<(), std::io::Error> {
            self.tag_renderer
                .lock()
                .unwrap()
                .reactive_conditions_to_css(f, container)
        }

        fn partial_html(
            &self,
            headers: &std::collections::BTreeMap<String, String>,
            container: &Container,
            content: String,
            viewport: Option<&str>,
            background: Option<Color>,
        ) -> String {
            self.tag_renderer
                .lock()
                .unwrap()
                .partial_html(headers, container, content, viewport, background)
        }

        fn root_html(
            &self,
            headers: &std::collections::BTreeMap<String, String>,
            container: &Container,
            content: String,
            viewport: Option<&str>,
            background: Option<Color>,
            title: Option<&str>,
            description: Option<&str>,
            css_urls: &[String],
            css_paths: &[String],
            inline_css: &[String],
        ) -> String {
            self.tag_renderer.lock().unwrap().root_html(
                headers,
                container,
                content,
                viewport,
                background,
                title,
                description,
                css_urls,
                css_paths,
                inline_css,
            )
        }
    }

    struct RenderRunnner;

    impl hyperchad::renderer::RenderRunner for RenderRunnner {
        fn run(&mut self) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
            Ok(())
        }
    }

    impl ToRenderRunner for Renderer {
        /// # Errors
        ///
        /// * If failed to convert the value to a `RenderRunner`
        fn to_runner(
            self,
            _handle: Handle,
        ) -> Result<Box<dyn hyperchad::renderer::RenderRunner>, Box<dyn std::error::Error + Send>>
        {
            Ok(Box::new(RenderRunnner))
        }
    }

    #[derive(Debug, Clone, serde::Serialize)]
    struct EventData {
        id: Option<String>,
        event: String,
        data: String,
    }

    #[async_trait]
    impl hyperchad::renderer::Renderer for Renderer {
        async fn init(
            &mut self,
            _width: f32,
            _height: f32,
            _x: Option<i32>,
            _y: Option<i32>,
            _background: Option<Color>,
            _title: Option<&str>,
            _description: Option<&str>,
            _viewport: Option<&str>,
        ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
            Ok(())
        }

        fn add_responsive_trigger(&mut self, name: String, trigger: ResponsiveTrigger) {
            self.tag_renderer
                .lock()
                .unwrap()
                .add_responsive_trigger(name, trigger);
        }

        fn set_element_defaults(&mut self, defaults: hyperchad::renderer::ElementDefaults) {
            self.tag_renderer
                .lock()
                .unwrap()
                .set_element_defaults(defaults);
        }

        fn set_initial_ui_state(&mut self, key: String, value: String) {
            self.tag_renderer
                .lock()
                .unwrap()
                .set_initial_ui_state(key, value);
        }

        /// # Errors
        ///
        /// Will error if `Renderer` implementation fails to emit the event.
        async fn emit_event(
            &self,
            event_name: String,
            event_value: Option<String>,
        ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
            log::trace!("emit_event");
            let event_value = EventData {
                id: None,
                event: "event".to_string(),
                data: format!("{event_name}:{}", event_value.unwrap_or_default()),
            };
            self.app_handle
                .emit("sse-event", event_value)
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)?;

            Ok(())
        }

        /// # Errors
        ///
        /// Will error if `Renderer` implementation fails to render the view.
        async fn render(
            &self,
            view: View,
        ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
            log::trace!("render");

            // Handle primary content
            if let Some(container) = view.primary {
                let tag_renderer = self.tag_renderer.lock().unwrap();
                let content = container_element_to_html(&container, &*tag_renderer)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)?;
                let content = tag_renderer.partial_html(&HEADERS, &container, content, None, None);
                drop(tag_renderer);

                let event_value = EventData {
                    id: None,
                    event: "view".to_string(),
                    data: content,
                };
                self.app_handle
                    .emit("sse-event", event_value)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)?;
            }

            // Handle fragments
            for container in view.fragments {
                // The client swaps a fragment into the element with its id,
                // the same way it handles the SSE renderer's partial views
                let Some(target_id) =
                    container
                        .container
                        .str_id
                        .clone()
                        .or_else(|| match &container.selector {
                            Selector::Id(id) => Some(id.clone()),
                            _ => None,
                        })
                else {
                    log::warn!(
                        "render: skipping fragment without a stable id selector={:?}",
                        container.selector
                    );
                    continue;
                };

                let content =
                    fragment_html(&container.container, &*self.tag_renderer.lock().unwrap())
                        .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)?;

                let event_value = EventData {
                    id: Some(target_id),
                    event: "partial_view".to_string(),
                    data: content,
                };
                self.app_handle
                    .emit("sse-event", event_value)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)?;
            }

            Ok(())
        }

        /// # Errors
        ///
        /// Will error if `Renderer` implementation fails to render the canvas update.
        async fn render_canvas(
            &self,
            update: hyperchad::renderer::canvas::CanvasUpdate,
        ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
            log::trace!("render_canvas");
            let event_value = EventData {
                id: Some(update.target.clone()),
                event: "canvas_update".to_string(),
                data: serde_json::to_string(&update)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)?,
            };
            self.app_handle
                .emit("sse-event", event_value)
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)?;

            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperchad::template::container;
    use moosicbox_music_models::ApiSource;
    use moosicbox_music_models::api::ApiTrack;
    use moosicbox_video_models::{ChannelRef, Thumbnail, api::ApiVideo};

    #[test_log::test]
    fn fragments_keep_the_element_they_replace() {
        let fragment: hyperchad::transformer::Container = container! {
            div #player-current-progress { "0:45 / 2:00" }
        }
        .into();
        let fragment = fragment.children.into_iter().next().unwrap();

        let html = native_app::fragment_html(
            &fragment,
            &hyperchad::renderer_vanilla_js::VanillaJsTagRenderer::default(),
        )
        .unwrap();

        assert!(html.contains(r#"id="player-current-progress""#), "{html}");
        assert!(html.contains("0:45 / 2:00"), "{html}");
    }

    #[test_log::test]
    fn a_body_android_dropped_is_read_from_its_header() {
        let headers = |value: &str| {
            std::collections::BTreeMap::from([(
                hyperchad::renderer_vanilla_js::TAURI_BODY_HEADER.to_string(),
                value.to_string(),
            )])
        };

        assert_eq!(
            carried_body(&headers("eyJhY3Rpb24iOiJ4In0=")),
            Some(br#"{"action":"x"}"#.to_vec())
        );
        assert_eq!(carried_body(&headers("not base64!")), None);
        assert_eq!(carried_body(&std::collections::BTreeMap::new()), None);
    }

    #[test_log::test]
    fn test_album_cover_url_generates_correct_format() {
        let cover = ArtworkRef::AlbumCover {
            album_id: 123.into(),
            api_source: ApiSource::default(),
        };
        let result = artwork_url(&cover, "http://localhost:8080", "");
        assert_eq!(
            result,
            "http://localhost:8080/files/albums/123/300x300?source=Library"
        );
    }

    #[test_log::test]
    fn test_album_cover_url_with_query_string() {
        let cover = ArtworkRef::AlbumCover {
            album_id: 456.into(),
            api_source: ApiSource::default(),
        };
        let result = artwork_url(
            &cover,
            "https://api.example.com",
            "&clientId=abc&signature=xyz",
        );
        assert_eq!(
            result,
            "https://api.example.com/files/albums/456/300x300?source=Library&clientId=abc&signature=xyz"
        );
    }

    #[test_log::test]
    fn test_convert_item_gives_a_track_its_album_cover() {
        let track = ApiTrack {
            track_id: 1.into(),
            number: 1,
            title: "Test Track".to_string(),
            duration: 180.0,
            album: "Test Album".to_string(),
            album_id: 100.into(),
            artist: "Test Artist".to_string(),
            contains_cover: true,
            ..Default::default()
        };

        let result = convert_item(&track.into(), "http://localhost:8080", "");

        assert_eq!(
            result.album_cover.as_deref(),
            Some("http://localhost:8080/files/albums/100/300x300?source=Library")
        );
    }

    #[test_log::test]
    fn test_convert_item_gives_a_track_without_a_cover_none() {
        let track = ApiTrack {
            track_id: 2.into(),
            album_id: 200.into(),
            contains_cover: false,
            ..Default::default()
        };

        let result = convert_item(&track.into(), "http://localhost:8080", "");

        assert!(result.album_cover.is_none());
    }

    #[test_log::test]
    fn test_convert_item_keeps_a_tracks_metadata() {
        let track = ApiTrack {
            track_id: 42.into(),
            number: 5,
            title: "My Song".to_string(),
            duration: 300.0,
            album: "Great Album".to_string(),
            album_id: 10.into(),
            artist: "Famous Artist".to_string(),
            contains_cover: false,
            ..Default::default()
        };

        let result = convert_item(&track.into(), "http://localhost", "");

        assert_eq!(result.id, "TRACK:LOCAL:42");
        assert_eq!(result.number, 5);
        assert_eq!(result.title, "My Song");
        assert!((result.duration - 300.0).abs() < f64::EPSILON);
        assert_eq!(result.album, "Great Album");
        assert_eq!(result.artist, "Famous Artist");
        assert!(result.artist_cover.is_none());
    }

    #[test_log::test]
    fn test_convert_item_ids_name_the_kind_and_source() {
        let source = ApiSource::register("TauriTube", "Tauri Tube");
        let track = ApiTrack {
            track_id: 7.into(),
            api_source: source.clone(),
            ..Default::default()
        };
        let video = ApiVideo {
            video_id: 7.into(),
            api_source: source,
            ..ApiVideo::default()
        };

        let track = convert_item(&track.into(), "http://localhost", "");
        let video = convert_item(&video.into(), "http://localhost", "");

        assert_eq!(track.id, "TRACK:API:TauriTube:7");
        assert_eq!(video.id, "VIDEO:API:TauriTube:7");
    }

    #[test_log::test]
    fn test_convert_item_lists_a_video_with_its_channel_and_thumbnail() {
        let video = ApiVideo {
            video_id: moosicbox_music_models::id::Id::String("dQw4w9WgXcQ".into()),
            title: "A Video".to_string(),
            duration: 212.5,
            channel: Some(ChannelRef::new(
                moosicbox_music_models::id::Id::String("UC1".into()),
                "The Channel",
            )),
            thumbnails: vec![Thumbnail {
                url: "https://img.example/v.jpg".into(),
                width: Some(480),
                height: Some(360),
            }],
            ..ApiVideo::default()
        };

        let result = convert_item(&video.into(), "http://localhost", "");

        assert_eq!(result.id, "VIDEO:LOCAL:dQw4w9WgXcQ");
        assert_eq!(result.number, 0);
        assert_eq!(result.title, "A Video");
        assert_eq!(result.artist, "The Channel");
        assert_eq!(result.album, "");
        // From the server, never from where the source keeps it.
        assert_eq!(
            result.album_cover.as_deref(),
            Some("http://localhost/files/videos/dQw4w9WgXcQ/300x300?source=Library")
        );
        assert!(result.artist_cover.is_none());
        assert!((result.duration - 212.5).abs() < f64::EPSILON);
    }

    #[test_log::test]
    fn test_convert_item_lists_a_video_without_a_channel_or_thumbnail() {
        let video = ApiVideo {
            video_id: moosicbox_music_models::id::Id::String("v2".into()),
            title: "Bare".to_string(),
            ..Default::default()
        };

        let result = convert_item(&video.into(), "http://localhost", "");

        assert_eq!(result.artist, "");
        assert!(result.album_cover.is_none());
    }
}
