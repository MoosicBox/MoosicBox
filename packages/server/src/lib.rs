//! `MoosicBox` server application.
//!
//! This crate provides the main server implementation for `MoosicBox`, a music streaming and
//! management platform. It orchestrates various components including:
//!
//! * Audio playback and streaming
//! * Music library management with support for multiple sources (local, Tidal, Qobuz)
//!   and videos from `YouTube`
//! * WebSocket communication for real-time updates
//! * Audio zone management for multi-room audio
//! * Player management (local and UPnP/DLNA devices)
//! * REST API endpoints for client applications
//! * Optional tunneling for remote access
//!
//! # Main Entry Points
//!
//! * [`run`] - Full-featured server startup with all configuration options
//! * [`run_basic`] - Simplified server startup with default settings
//!
//! # Examples
//!
//! ```rust,no_run
//! # use moosicbox_server::{run_basic};
//! # use moosicbox_config::AppType;
//! # async fn example() -> std::io::Result<()> {
//! // Start a basic server on localhost:8080
//! run_basic(
//!     AppType::App,
//!     "0.0.0.0",
//!     8080,
//!     None,
//!     |handle| {
//!         println!("Server started!");
//!         handle
//!     }
//! ).await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Features
//!
//! The server supports numerous optional features including:
//!
//! * `player` - Local audio playback support
//! * `upnp` - UPnP/DLNA player discovery and control
//! * `tunnel` - Remote access tunneling
//! * `telemetry` - Metrics and observability
//! * `sqlite` / `postgres` - Database backend options
//! * Media source integrations: `tidal`, `qobuz`, `youtube` (and their `*-api` routes)
//! * Audio format support: `format-flac`, `format-mp3`, `format-aac`, `format-opus`

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod api;
#[cfg(all(feature = "static-token-auth", not(feature = "auth-api")))]
mod auth;
mod backup;
mod cors;
#[cfg(feature = "sqlite")]
pub(crate) mod db;
#[cfg(any(feature = "direct-connections", feature = "simulator"))]
mod direct;
mod events;
mod http_server;
#[cfg(feature = "player")]
mod players;
#[cfg(feature = "auth-api")]
mod rights;
mod schedules;
#[cfg(feature = "auth-api")]
pub mod sign_in_link;
#[cfg(feature = "tunnel")]
mod tunnel;
mod ws;
#[cfg(feature = "youtube")]
mod youtube;

use actix_web::{App, middleware};
pub use http_server::ServerHandle;
use moosicbox_config::{AppType, get_or_init_server_identity};
use moosicbox_music_models::ApiSource;
use std::{
    io::{Read as _, Write as _},
    net::TcpListener,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use switchy_async::{try_join, util::CancellationToken};
use switchy_database::{Database, config::ConfigDatabase, profiles::PROFILES};

/// Error returned when a bundled server cannot reach readiness.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
#[error("Bundled server failed to start: {message}")]
pub struct BundledStartupError {
    message: String,
}

impl BundledStartupError {
    /// Creates a bundled startup error.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Authoritative result of successfully starting a bundled server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundledReadyServer {
    /// Loopback HTTP endpoint selected for this server instance.
    pub endpoint: String,
}

/// Owns the single authoritative bundled-server startup result.
pub struct BundledStartup {
    receiver: Option<
        switchy_async::sync::oneshot::Receiver<Result<BundledReadyServer, BundledStartupError>>,
    >,
    result: Option<Result<BundledReadyServer, BundledStartupError>>,
}

async fn ensure_bundled_app_profile(
    app_type: AppType,
    config_database: &ConfigDatabase,
) -> Result<(), moosicbox_config::CreateProfileError> {
    if matches!(app_type, AppType::App) {
        moosicbox_config::upsert_own_profile(config_database, "master").await?;
    }
    Ok(())
}

type BundledStartupResult = Result<BundledReadyServer, BundledStartupError>;
type BundledStartupChannel =
    Arc<std::sync::Mutex<Option<switchy_async::sync::oneshot::Sender<BundledStartupResult>>>>;

/// Publishes exactly one terminal bundled startup result.
#[derive(Clone)]
pub struct BundledStartupSender {
    sender: BundledStartupChannel,
}

impl BundledStartupSender {
    /// Publishes endpoint readiness if startup has not already terminated.
    pub fn ready(&self, ready: BundledReadyServer) {
        self.send(Ok(ready));
    }

    /// Publishes a startup failure if startup has not already terminated.
    pub fn failed(&self, error: impl Into<String>) {
        self.send(Err(BundledStartupError::new(error)));
    }

    fn send(&self, result: Result<BundledReadyServer, BundledStartupError>) {
        if let Some(sender) = self.sender.lock().unwrap().take()
            && let Err(error) = sender.send(result)
        {
            log::debug!("Bundled startup result receiver was dropped: {error:?}");
        }
    }
}

/// Binds an OS-assigned loopback endpoint for a bundled server.
///
/// # Errors
///
/// * If the loopback listener cannot be bound
/// * If the listener's selected local address cannot be read
pub fn bind_bundled_listener() -> Result<(TcpListener, BundledReadyServer), BundledStartupError> {
    bind_bundled_listener_with(|| TcpListener::bind(("127.0.0.1", 0)))
}

fn bind_bundled_listener_with(
    bind: impl FnOnce() -> std::io::Result<TcpListener>,
) -> Result<(TcpListener, BundledReadyServer), BundledStartupError> {
    let listener = bind().map_err(|error| BundledStartupError::new(error.to_string()))?;
    let port = listener
        .local_addr()
        .map_err(|error| BundledStartupError::new(error.to_string()))?
        .port();
    Ok((
        listener,
        BundledReadyServer {
            endpoint: format!("http://127.0.0.1:{port}"),
        },
    ))
}

/// Owns the task running a bundled server.
#[derive(Clone)]
pub struct BundledServerTask {
    handle: Arc<std::sync::Mutex<Option<switchy_async::task::JoinHandle<std::io::Result<()>>>>>,
    abort_requested: Arc<std::sync::atomic::AtomicBool>,
}

impl BundledServerTask {
    /// Creates lifecycle ownership for a bundled server task.
    #[must_use]
    pub fn new(handle: switchy_async::task::JoinHandle<std::io::Result<()>>) -> Self {
        Self {
            handle: Arc::new(std::sync::Mutex::new(Some(handle))),
            abort_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Requests immediate server shutdown.
    ///
    /// # Panics
    ///
    /// * If the server task lock is poisoned
    pub fn abort(&self) {
        self.abort_requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(handle) = self.handle.lock().unwrap().as_ref() {
            handle.abort();
        }
    }

    /// Returns whether shutdown explicitly requested task cancellation.
    #[must_use]
    pub fn abort_requested(&self) -> bool {
        self.abort_requested
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Waits for the server task to finish, at most once.
    ///
    /// # Errors
    ///
    /// * If joining the server task fails
    /// * If the server task returns an I/O error
    ///
    /// # Panics
    ///
    /// * If the server task lock is poisoned
    pub async fn wait(&self) -> std::io::Result<()> {
        let handle = self.handle.lock().unwrap().take();
        if let Some(handle) = handle {
            handle.await.map_err(std::io::Error::other)??;
        }
        Ok(())
    }
}

impl BundledStartup {
    /// Creates a pending startup result and the sender used by the server task.
    #[must_use]
    pub fn pending() -> (Self, BundledStartupSender) {
        let (sender, receiver) = switchy_async::sync::oneshot::channel();
        (
            Self {
                receiver: Some(receiver),
                result: None,
            },
            BundledStartupSender {
                sender: Arc::new(std::sync::Mutex::new(Some(sender))),
            },
        )
    }

    /// Waits for startup once and returns the retained authoritative result on subsequent calls.
    ///
    /// # Errors
    ///
    /// * If startup reports a failure
    /// * If the startup channel closes before a result is published
    pub async fn wait(&mut self) -> Result<BundledReadyServer, BundledStartupError> {
        if let Some(result) = &self.result {
            return result.clone();
        }

        let result = match self.receiver.take() {
            Some(receiver) => receiver.await.unwrap_or_else(|error| {
                Err(BundledStartupError::new(format!(
                    "startup channel closed before readiness: {error}"
                )))
            }),
            None => Err(BundledStartupError::new("startup has not completed")),
        };
        self.result = Some(result.clone());
        result
    }
}

/// Cancelled when the running server stops. Each server has its own: one started later in the same
/// process, such as a simulated one that restarts, must not start cancelled.
#[cfg(feature = "tunnel")]
static CANCELLATION_TOKEN: LazyLock<std::sync::RwLock<CancellationToken>> =
    LazyLock::new(|| std::sync::RwLock::new(CancellationToken::new()));

/// The running server's [`CANCELLATION_TOKEN`].
#[cfg(feature = "tunnel")]
fn cancellation_token() -> CancellationToken {
    CANCELLATION_TOKEN.read().unwrap().clone()
}

static WS_SERVER_HANDLE: LazyLock<switchy_async::sync::RwLock<Option<ws::server::WsServerHandle>>> =
    LazyLock::new(|| switchy_async::sync::RwLock::new(None));

const READINESS_TIMEOUT: Duration = Duration::from_secs(5);

fn await_http_response(
    addr: &str,
    request: &str,
    expected_status: &str,
    deadline: Instant,
) -> std::io::Result<()> {
    loop {
        match std::net::TcpStream::connect(addr) {
            Ok(mut stream) => {
                stream.set_read_timeout(Some(Duration::from_millis(250)))?;
                stream.write_all(request.as_bytes())?;
                let mut response = [0_u8; 1024];
                let length = stream.read(&mut response)?;
                let response = String::from_utf8_lossy(&response[..length]);
                if response.starts_with(expected_status) {
                    return Ok(());
                }
                return Err(std::io::Error::other(format!(
                    "unexpected readiness response: {response}"
                )));
            }
            Err(error) if Instant::now() < deadline => {
                log::trace!("Waiting for bundled endpoint readiness: {error}");
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error),
        }
    }
}

fn await_endpoint_readiness(addr: &str, profile: &str) -> std::io::Result<()> {
    let deadline = Instant::now() + READINESS_TIMEOUT;
    let host = addr;
    let health_request =
        format!("GET /health HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    await_http_response(addr, &health_request, "HTTP/1.1 200", deadline)?;

    let websocket_request = format!(
        "GET /ws?moosicboxProfile={profile} HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    await_http_response(addr, &websocket_request, "HTTP/1.1 101", deadline)
}

#[allow(clippy::type_complexity)]
static CONFIG_DB: LazyLock<std::sync::RwLock<Option<ConfigDatabase>>> =
    LazyLock::new(|| std::sync::RwLock::new(None));

/// Starts the `MoosicBox` server with basic configuration.
///
/// This is a simplified version of [`run`] that uses default settings for optional features.
/// It automatically configures telemetry metrics if the feature is enabled.
///
/// # Parameters
///
/// * `app_type` - The type of application being run
/// * `addr` - The network address to bind the server to
/// * `service_port` - The port number for the service
/// * `actix_workers` - Optional number of Actix worker threads
/// * `on_startup` - Callback function invoked when the server starts, receives the server handle
///
/// # Returns
///
/// Returns the value produced by the `on_startup` callback
///
/// # Errors
///
/// * If the server fails to bind to the specified address and port
/// * If the server fails during initialization or execution
/// * If database initialization or migration fails
/// * If required services fail to start
///
/// # Panics
///
/// * If the config database path cannot be created (with `sqlite` feature, non-simulator mode)
/// * If database initialization fails
/// * If database migration fails (with `sqlite` or `postgres` features)
/// * If the static `CONFIG_DB` lock is poisoned
/// * If server identity cannot be retrieved or initialized
/// * If profile initialization fails
/// * If tunnel setup fails (with `tunnel` feature)
/// * If config directory path cannot be determined (with `tls` feature)
/// * If `TLS` directory creation fails (with `tls` feature)
/// * If `TLS` certificate generation or loading fails (with `tls` feature)
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub async fn run_basic<T>(
    #[allow(unused)] app_type: AppType,
    addr: &str,
    service_port: u16,
    actix_workers: Option<usize>,
    on_startup: impl FnOnce(ServerHandle) -> T + Send,
) -> std::io::Result<T> {
    run_basic_with_listener(
        app_type,
        addr,
        service_port,
        actix_workers,
        None,
        on_startup,
    )
    .await
}

/// Starts the `MoosicBox` server with a pre-bound listener.
///
/// A pre-bound listener allows callers to reserve an OS-assigned port and know
/// the authoritative endpoint before asynchronous server startup begins.
///
/// # Errors
///
/// * If server initialization fails
/// * If the listener cannot be registered with the HTTP server
pub async fn run_basic_with_listener<T>(
    #[allow(unused)] app_type: AppType,
    addr: &str,
    service_port: u16,
    actix_workers: Option<usize>,
    listener: Option<TcpListener>,
    on_startup: impl FnOnce(ServerHandle) -> T + Send,
) -> std::io::Result<T> {
    #[cfg(feature = "telemetry")]
    let request_metrics = std::sync::Arc::new(switchy_telemetry::get_http_metrics_handler());

    let verify_endpoint_readiness = listener.is_some();

    run(
        app_type,
        addr,
        service_port,
        actix_workers,
        listener,
        #[cfg(feature = "player")]
        false,
        #[cfg(feature = "upnp")]
        false,
        #[cfg(feature = "telemetry")]
        request_metrics,
        verify_endpoint_readiness,
        on_startup,
    )
    .await
}

/// Starts the `MoosicBox` server with full configuration options.
///
/// This function initializes and runs the complete `MoosicBox` server, including database setup,
/// service initialization, `API` endpoint registration, and optional features like players,
/// `UPnP` discovery, tunneling, and telemetry.
///
/// # Parameters
///
/// * `app_type` - The type of application being run
/// * `addr` - The network address to bind the server to
/// * `service_port` - The port number for the service
/// * `actix_workers` - Optional number of Actix worker threads
/// * `listener` - Optional pre-configured TCP listener to use instead of binding to addr/port.
///   With the `simulator` feature, addr/port is an address of the simulated network, while a
///   listener is still one of the operating system
/// * `local_players` - Whether to enable local audio players (requires `player` feature)
/// * `upnp_players` - Whether to enable `UPnP` player discovery (requires `upnp` feature)
/// * `metrics_handler` - `HTTP` metrics handler for telemetry (requires `telemetry` feature)
/// * `on_startup` - Callback function invoked when the server starts, receives the server handle
///
/// # Returns
///
/// Returns the value produced by the `on_startup` callback
///
/// # Errors
///
/// * If the server fails to bind to the specified address and port
/// * If the server fails during initialization or execution
/// * If database initialization or migration fails
/// * If required services fail to start
/// * If `TLS` certificate operations fail (with `tls` feature)
///
/// # Panics
///
/// * If the config database path cannot be created (with `sqlite` feature, non-simulator mode)
/// * If database initialization fails
/// * If database migration fails (with `sqlite` or `postgres` features)
/// * If the static `CONFIG_DB` lock is poisoned
/// * If server identity cannot be retrieved or initialized
/// * If profile initialization fails
/// * If tunnel setup fails (with `tunnel` feature)
/// * If config directory path cannot be determined (with `tls` feature)
/// * If `TLS` directory creation fails (with `tls` feature)
/// * If `TLS` certificate generation or loading fails (with `tls` feature)
#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::cognitive_complexity
)]
pub async fn run<T>(
    #[allow(unused)] app_type: AppType,
    addr: &str,
    service_port: u16,
    actix_workers: Option<usize>,
    listener: Option<TcpListener>,
    #[cfg(feature = "player")] local_players: bool,
    #[cfg(feature = "upnp")] upnp_players: bool,
    #[cfg(feature = "telemetry")] metrics_handler: Arc<
        Box<dyn switchy_telemetry::HttpMetricsHandler>,
    >,
    verify_endpoint_readiness: bool,
    on_startup: impl FnOnce(ServerHandle) -> T + Send,
) -> std::io::Result<T> {
    #[cfg(feature = "profiling-tracing")]
    tracing_subscriber::fmt::init();
    #[cfg(feature = "profiling-puffin")]
    start_puffin_server();

    let cancellation_token = CancellationToken::new();
    #[cfg(feature = "tunnel")]
    {
        *CANCELLATION_TOKEN.write().unwrap() = cancellation_token.clone();
    }

    let _ = ApiSource::register_library();

    #[cfg(feature = "tidal")]
    ApiSource::register("Tidal", "Tidal");

    #[cfg(feature = "qobuz")]
    ApiSource::register("Qobuz", "Qobuz");

    // Registers its source, finds its secret key, and roots managed yt-dlp
    #[cfg(feature = "youtube")]
    let youtube = youtube::init(app_type).expect("Failed to set YouTube up");
    #[cfg(feature = "youtube")]
    events::youtube_event::init(&youtube);
    // Rotated cookies are saved when the server stops
    #[cfg(feature = "youtube")]
    let youtube_auths = youtube.auths().clone();

    #[cfg(feature = "sqlite")]
    let config_db_path = {
        if cfg!(feature = "simulator") {
            None
        } else {
            Some(crate::db::make_config_db_path(app_type).expect("Failed to get DB config path"))
        }
    };

    let config_db = switchy_database_connection::init(
        #[cfg(feature = "sqlite")]
        config_db_path.as_deref(),
        None,
    )
    .await
    .expect("Failed to initialize database");

    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    if let Err(e) = moosicbox_schema::migrate_config(&*config_db).await {
        moosicbox_assert::die_or_panic!("Failed to migrate database: {e:?}");
    }

    let config_database: Arc<Box<dyn Database>> = Arc::new(config_db);
    let config_database = ConfigDatabase {
        database: config_database,
    };

    CONFIG_DB.write().unwrap().replace(config_database.clone());

    let server_id = get_or_init_server_identity(&config_database)
        .await
        .expect("Failed to get or init server identity");

    switchy_database::config::init(config_database.clone().into());

    #[cfg(feature = "auth-api")]
    let device_auth = {
        #[cfg(feature = "static-token-auth")]
        let static_token = Some(std::env!("STATIC_TOKEN").to_string());
        #[cfg(not(feature = "static-token-auth"))]
        let static_token = None;

        let built_in = is_built_in(listener.as_ref());
        let device_auth =
            moosicbox_auth::DeviceAuth::init(config_database.clone(), static_token, built_in)
                .await
                .expect("Failed to initialize device sign-in");
        device_auth.log_setup_code();
        if !built_in && !device_auth.require_sign_in() {
            log::warn!(
                "Everyone on this server's network can use it. To only let signed-in devices in, \
                 turn on \"Require sign-in\" in the app's settings, under Devices"
            );
        }
        actix_web::web::Data::new(device_auth)
    };

    #[cfg(feature = "auth-api")]
    switchy_async::runtime::Handle::current().spawn_with_name(
        "server: end expired sign-ins",
        end_expired_sign_ins(device_auth.get_ref().clone(), cancellation_token.clone()),
    );

    #[cfg(any(feature = "direct-connections", feature = "simulator"))]
    let direct_devices = if direct::enabled() {
        direct::Devices::load(config_database.clone(), &device_auth)
            .await
            .inspect_err(|e| log::error!("Can't take direct connections: {e}"))
            .ok()
            .map(actix_web::web::Data::new)
    } else {
        None
    };

    ensure_bundled_app_profile(app_type, &config_database)
        .await
        .expect("Failed to ensure bundled app profile");

    #[cfg(all(feature = "youtube", feature = "youtube-api"))]
    let youtube_api = actix_web::web::Data::new(youtube.api_state());

    events::profiles_event::init(
        app_type,
        config_database.clone(),
        #[cfg(feature = "youtube")]
        youtube,
    )
    .await
    .expect("Failed to initialize profiles");

    let backups = Arc::new(backup::init(app_type));
    switchy_async::runtime::Handle::current().spawn_with_name("server: scheduled backups", {
        let backups = backups.clone();
        let cancellation_token = cancellation_token.clone();
        async move { backups.run_schedule(cancellation_token).await }
    });

    #[cfg(feature = "tunnel")]
    let (mut ws_server, server_tx) = ws::server::WsServer::new(config_database.clone());
    #[cfg(not(feature = "tunnel"))]
    let (ws_server, server_tx) = ws::server::WsServer::new(config_database.clone());
    #[cfg(feature = "player")]
    let handle = server_tx.clone();
    schedules::init().await;
    switchy_async::runtime::Handle::current().spawn_with_name(
        "server: session schedules",
        schedules::run(server_tx.clone(), cancellation_token.clone()),
    );
    WS_SERVER_HANDLE.write().await.replace(server_tx.clone());

    #[cfg(feature = "player")]
    {
        moosicbox_player::set_service_port(service_port);
        #[cfg(feature = "auth-api")]
        if let Some(headers) =
            moosicbox_auth::internal_headers(moosicbox_auth_models::DeviceRights::Player)
        {
            moosicbox_player::set_local_request_headers(
                headers
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .into(),
            );
        }
        moosicbox_player::on_playback_event(crate::events::playback_event::on_event);
        moosicbox_player::on_playback_error(crate::events::playback_event::on_error);
    }

    #[cfg(feature = "downloader")]
    events::download_event::init();

    #[cfg(feature = "scan")]
    events::scan_event::init().await;

    events::audio_zone_event::init(&config_database).await;
    events::session_event::init().await;

    #[cfg(feature = "tunnel")]
    let (tunnel_control, tunnel_join_handle) =
        crate::tunnel::setup_tunnel(config_database.clone(), service_port, {
            #[cfg(feature = "auth-api")]
            {
                let device_auth = device_auth.clone();
                move |token: &str| {
                    let own = device_auth.shared_token_rights(token);
                    moosicbox_tunnel_sender::sender::ClientRights {
                        own,
                        effective: device_auth.effective(own),
                    }
                }
            }
            #[cfg(not(feature = "auth-api"))]
            |_: &str| moosicbox_tunnel_sender::sender::ClientRights::default()
        })
        .await;
    #[cfg(feature = "tunnel")]
    let tunnel_handle = Some(tunnel_control.handle().clone());
    #[cfg(feature = "tunnel")]
    let tunnel_join_handle = Some(tunnel_join_handle);

    #[cfg(feature = "tunnel")]
    {
        ws_server.add_sender(Box::new(tunnel_control.handle().clone()));
        if moosicbox_middleware::tunnel_info::init(tunnel_control.tunnel_info().clone()).is_err() {
            log::warn!("Tunnel info was already initialized");
        }
    }

    #[cfg(all(feature = "auth-api", feature = "tunnel"))]
    device_auth.on_shared_token_revoked({
        let tunnel_control = tunnel_control.clone();
        move |token| {
            let tunnel_control = tunnel_control.clone();
            let token = token.to_string();
            switchy_async::runtime::Handle::current().spawn_with_name(
                "server: replace tunnel access token",
                async move {
                    tunnel_control.replace_access_token(&token).await;
                },
            );
        }
    });

    let ws_server_handle = switchy_async::runtime::Handle::current()
        .spawn_with_name("server: WsServer", ws_server.run());

    #[cfg(feature = "upnp")]
    if upnp_players {
        switchy_async::runtime::Handle::current().spawn_with_name(
            "server: register upnp players",
            players::upnp::init(
                handle.clone(),
                #[cfg(feature = "tunnel")]
                tunnel_handle.clone(),
            ),
        );
    }

    #[cfg(feature = "player")]
    let (playback_event_handle, playback_join_handle) = if local_players {
        let playback_event_service = events::playback_event::service::Service::new(
            events::playback_event::Context::new(handle.clone()),
        );
        let playback_event_handle = playback_event_service.handle();
        let playback_join_handle = playback_event_service
            .with_name("PlaybackEventService")
            .start();
        *events::playback_event::PLAYBACK_EVENT_HANDLE
            .write()
            .unwrap() = Some(playback_event_handle.clone());

        let config_database = config_database.clone();
        #[cfg(feature = "tunnel")]
        let tunnel_handle = tunnel_handle.clone();

        switchy_async::runtime::Handle::current().spawn_with_name(
            "server: scan outputs",
            async move {
                players::local::init(
                    &config_database,
                    #[cfg(feature = "tunnel")]
                    tunnel_handle,
                )
                .await
            },
        );

        (Some(playback_event_handle), Some(playback_join_handle))
    } else {
        (None, None)
    };

    #[cfg(feature = "openapi")]
    let openapi = api::openapi::init();

    #[cfg(feature = "tunnel")]
    let tunnel_control = actix_web::web::Data::new(tunnel_control);

    let allowed_origins = cors::AllowedOrigins::from_env();

    #[cfg(any(feature = "direct-connections", feature = "simulator"))]
    let direct_start = direct_devices.clone();

    let app = {
        move || {
            let app = App::new().wrap(cors::middleware(allowed_origins.clone()));

            #[cfg(feature = "telemetry")]
            let app = app
                .app_data(actix_web::web::Data::new(metrics_handler.clone()))
                .wrap(metrics_handler.request_middleware())
                .wrap(switchy_telemetry::RequestTracing::new());

            // Device sign-in also takes the static token, when there is one
            #[cfg(feature = "auth-api")]
            let app = app
                .app_data(device_auth.clone())
                .wrap(rights::middleware(device_auth.get_ref().clone()));

            #[cfg(all(feature = "static-token-auth", not(feature = "auth-api")))]
            let app = app.wrap(crate::auth::StaticTokenAuth::new(
                std::env!("STATIC_TOKEN").into(),
            ));

            #[cfg(feature = "tunnel")]
            let app = app.app_data(tunnel_control.clone());

            let app = app.app_data(moosicbox_middleware::service_info::init(
                moosicbox_middleware::service_info::ServiceInfo { port: service_port },
            ));

            let app = app
                .wrap(middleware::Compress::default())
                .wrap(moosicbox_middleware::api_logger::ApiLogger::default());

            #[cfg(feature = "backup-api")]
            let app = app.app_data(actix_web::web::Data::from(backups.clone()));

            #[cfg(all(feature = "youtube", feature = "youtube-api"))]
            let app = app.app_data(youtube_api.clone());

            #[cfg(any(feature = "direct-connections", feature = "simulator"))]
            let app = app.configure(|config| {
                if let Some(devices) = &direct_devices {
                    config.app_data(devices.clone());
                }
            });

            app.configure(|config| {
                routes(
                    config,
                    #[cfg(feature = "openapi")]
                    &openapi,
                );
            })
        }
    };

    #[cfg(any(feature = "direct-connections", feature = "simulator"))]
    let direct_app = app.clone();

    let (http_server_handle, http_server, ip) = match listener {
        // In a simulation the address is one of the simulated network
        #[cfg(feature = "simulator")]
        None => {
            let (handle, http_server, addr) =
                http_server::simulated::start(format!("{addr}:{service_port}"), app).await?;
            (
                ServerHandle::from(handle),
                http_server,
                addr.ip().to_string(),
            )
        }
        listener => {
            let mut http_server = actix_web::HttpServer::new(app);

            #[cfg(feature = "simulator")]
            {
                log::debug!("run: starting http_server listening on {addr}:{service_port}...");
                http_server = http_server.disable_signals();
                log::debug!("run: started http_server listening on {addr}:{service_port}");
            }

            if let Some(listener) = listener {
                http_server = http_server.listen(listener)?;
            } else {
                #[cfg(feature = "tls")]
                {
                    use openssl::ssl::{SslAcceptor, SslMethod};

                    let config_dir =
                        moosicbox_config::get_config_dir_path().expect("Failed to get config dir");

                    let tls_dir = config_dir.join("tls");
                    let cert_path = tls_dir.join("cert.pem");
                    let key_path = tls_dir.join("key.pem");

                    if !tls_dir.is_dir() {
                        std::fs::create_dir_all(&tls_dir).expect("Failed to create tls dir");
                    }

                    if !cert_path.is_file() || !key_path.is_file() {
                        use rcgen::{CertifiedKey, generate_simple_self_signed};

                        let subject_alt_names = vec!["localhost".to_string()];

                        let CertifiedKey { cert, signing_key } =
                            generate_simple_self_signed(subject_alt_names).unwrap();

                        let mut cert_file = switchy_fs::sync::OpenOptions::new()
                            .create(true) // To create a new file
                            .truncate(true)
                            .write(true)
                            .open(&cert_path)
                            .unwrap();
                        cert_file
                            .write_all(cert.pem().as_bytes())
                            .expect("Failed to create cert file");

                        let mut key_file = switchy_fs::sync::OpenOptions::new()
                            .create(true) // To create a new file
                            .truncate(true)
                            .write(true)
                            .open(&key_path)
                            .unwrap();
                        key_file
                            .write_all(signing_key.serialize_pem().as_bytes())
                            .expect("Failed to create key file");
                    }

                    let mut builder = SslAcceptor::mozilla_intermediate(SslMethod::tls()).unwrap();

                    builder
                        .set_private_key_file(&key_path, openssl::ssl::SslFiletype::PEM)
                        .unwrap();

                    builder.set_certificate_chain_file(&cert_path).unwrap();

                    http_server = http_server.bind_openssl((addr, service_port), builder)?;
                }
                #[cfg(not(feature = "tls"))]
                {
                    http_server = http_server.bind((addr, service_port))?;
                }
            }

            if let Some(workers) = actix_workers {
                log::debug!("Running with {workers} Actix workers");
                http_server = http_server.workers(workers);
            }

            switchy_async::runtime::Handle::current().spawn_with_name(
                "server: ctrl-c",
                async move {
                    #[cfg(feature = "simulator")]
                    {
                        Ok::<_, std::io::Error>(())
                    }
                    #[cfg(not(feature = "simulator"))]
                    {
                        tokio::signal::ctrl_c().await?;
                        log::debug!("Received ctrl-c");
                        Ok::<_, std::io::Error>(())
                    }
                },
            );

            let http_server = http_server.run();
            let handle = ServerHandle::from(http_server.handle());
            let http_server = switchy_async::runtime::Handle::current()
                .spawn_with_name("server: http", http_server);
            let ip = local_ip_address::local_ip().map_or_else(
                |e| {
                    moosicbox_assert::die_or_warn!("Failed to get local ip address: {e:?}");
                    "127.0.0.1".to_string()
                },
                |x| x.to_string(),
            );
            (handle, http_server, ip)
        }
    };

    if let Err(e) = switchy_mdns::register_service(&server_id, &ip, service_port).await {
        moosicbox_assert::die_or_error!("Failed to register mdns service: {e:?}");
    }

    if verify_endpoint_readiness {
        let server_addr = format!("{addr}:{service_port}");
        let Some(profile) = PROFILES.names().into_iter().next() else {
            http_server_handle.stop(true).await;
            return Err(std::io::Error::other(
                "server has no profile available for endpoint readiness checks",
            ));
        };
        let readiness = switchy_async::runtime::Handle::current()
            .spawn_blocking_with_name("server: verify endpoint readiness", move || {
                await_endpoint_readiness(&server_addr, &profile)
            });
        let readiness = readiness.await.map_err(std::io::Error::other)?;
        if let Err(error) = readiness {
            http_server_handle.stop(true).await;
            return Err(std::io::Error::other(format!(
                "server failed endpoint readiness checks: {error}"
            )));
        }
    }

    // Nothing after this ends the start early, which would leave them open
    #[cfg(any(feature = "direct-connections", feature = "simulator"))]
    let direct_closed = if let Some(devices) = direct_start {
        direct::start(
            devices.into_inner(),
            direct_app,
            addr,
            service_port,
            actix_workers,
            cancellation_token.clone(),
        )
        .await
        .inspect_err(|e| log::error!("Can't take direct connections: {e}"))
        .ok()
    } else {
        None
    };

    let resp = on_startup(http_server_handle);

    log::info!("MoosicBox Server started on {ip}:{service_port}");

    let config_db = config_database.clone();

    if let Err(err) = try_join!(
        async move {
            let resp = http_server
                .await
                .map_err(std::io::Error::other)
                .and_then(|result| result);

            #[cfg(feature = "player")]
            {
                fn drain_btreemap<K: Ord, V>(
                    map: &mut std::collections::BTreeMap<K, V>,
                ) -> Vec<(K, V)> {
                    let mut values = Vec::new();

                    while let Some((key, value)) = map.pop_first() {
                        values.push((key, value));
                    }

                    values
                }

                log::debug!("Shutting down server players...");
                let players = drain_btreemap(&mut *players::local::SERVER_PLAYERS.write().await);
                for (id, (_, mut player)) in players {
                    log::debug!("Shutting down player id={id}");
                    if let Err(err) = player
                        .update_playback(
                            true,
                            None,
                            Some(true),
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                            true,
                            None,
                        )
                        .await
                    {
                        log::error!("Failed to stop player id={id}: {err:?}");
                    } else {
                        log::debug!("Successfully shut down player id={id}");
                    }
                }
            }

            #[cfg(feature = "upnp")]
            {
                log::debug!("Shutting down UPnP players...");
                let players = {
                    let mut binding = players::upnp::UPNP_PLAYERS.write().await;
                    binding.drain(..).collect::<Vec<_>>()
                };

                // Only stop renderers still playing a stream this server started: one
                // that moved on to another app or server is left alone.
                for (_output, upnp_player, mut player) in players {
                    log::debug!("Shutting down player id={}", upnp_player.id);
                    match upnp_player.stop_if_own_stream(&mut player).await {
                        Ok(true) => {
                            log::debug!("Successfully shut down player id={}", upnp_player.id);
                        }
                        Ok(false) => {
                            log::debug!(
                                "Left player id={} alone, it isn't playing our stream",
                                upnp_player.id
                            );
                        }
                        Err(err) => {
                            log::error!("Failed to stop player id={}: {err:?}", upnp_player.id);
                        }
                    }
                }
            }

            #[cfg(feature = "youtube")]
            {
                log::debug!("Saving rotated YouTube cookies...");
                youtube_auths.save_rotated_cookies().await;
            }

            log::debug!("Shutting down ws server...");
            WS_SERVER_HANDLE.write().await.take();
            server_tx.shutdown();

            log::debug!("Cancelling scan...");
            #[cfg(feature = "scan")]
            {
                moosicbox_scan::watch::stop_all();
                moosicbox_scan::cancel();
            }
            #[cfg(feature = "downloader")]
            {
                log::debug!("Stopping downloads...");
                moosicbox_downloader::stop_all_downloads().await;
            }
            cancellation_token.cancel();

            #[cfg(any(feature = "direct-connections", feature = "simulator"))]
            if let Some(closed) = direct_closed {
                log::debug!("Closing direct connections...");
                if let Err(e) = closed.await {
                    log::error!("Failed to close direct connections: {e:?}");
                }
            }

            #[cfg(feature = "tunnel")]
            if let Some(handle) = tunnel_handle {
                log::debug!("Closing tunnel connection...");
                handle.close();
            }

            #[cfg(feature = "tunnel")]
            if let Some(handle) = tunnel_join_handle {
                log::debug!("Closing tunnel join handle connection...");
                handle.await.unwrap();
            } else {
                log::trace!("No tunnel handle connection to close");
            }

            {
                log::debug!("Closing config database connection...");
                if let Err(e) = config_db.close().await {
                    log::error!("Failed to shut down database connection: {e:?}");
                }
            }
            {
                for profile in PROFILES.names() {
                    if let Some(library_db) = PROFILES.get(&profile) {
                        log::debug!("Closing library database connection...");
                        if let Err(e) = library_db.close().await {
                            log::error!("Failed to shut down database connection: {e:?}");
                        }
                    }
                }
            }

            #[cfg(feature = "player")]
            if let Some(playback_event_handle) = playback_event_handle {
                use crate::events::playback_event::service::Commander as _;

                log::debug!("Shutting down PlaybackEventHandler...");
                if let Err(e) = playback_event_handle.shutdown() {
                    log::error!("Failed to shut down PlaybackEventHandler: {e:?}");
                }
            }

            log::trace!("Connections closed");
            resp
        },
        async move {
            let resp = ws_server_handle
                .await
                .expect("Failed to shut down ws server");
            log::debug!("Ws server connection closed");
            resp
        },
        async move {
            #[cfg(feature = "player")]
            if let Some(playback_join_handle) = playback_join_handle {
                let resp = playback_join_handle
                    .await
                    .expect("Failed to shut down playback event handler")
                    .map_err(std::io::Error::other);
                log::debug!("PlaybackEventHandler connection closed");
                resp
            } else {
                Ok(())
            }
            #[cfg(not(feature = "player"))]
            Ok(())
        },
    ) {
        log::error!("Error on shutdown: {err:?}");
        return Err(err);
    }

    log::debug!("Server shut down");

    Ok(resp)
}

#[cfg(feature = "profiling-puffin")]
fn start_puffin_server() {
    puffin::set_scopes_on(true);

    match puffin_http::Server::new("127.0.0.1:8586") {
        Ok(puffin_server) => {
            log::info!("Run: cargo install puffin_viewer && puffin_viewer --url 127.0.0.1:8586");

            std::process::Command::new("puffin_viewer")
                .arg("--url")
                .arg("127.0.0.1:8586")
                .spawn()
                .ok();

            #[allow(clippy::mem_forget)]
            std::mem::forget(puffin_server);
        }
        Err(err) => {
            log::error!("Failed to start puffin server: {err}");
        }
    }
}

/// Adds every route of the server to `config`. What a device needs to use one
/// is up to the `rights` module, whose test wants to know each of them.
#[allow(clippy::too_many_lines)]
fn routes(
    config: &mut actix_web::web::ServiceConfig,
    #[cfg(feature = "openapi")] openapi: &utoipa::openapi::OpenApi,
) {
    #[cfg(feature = "telemetry")]
    config.service(switchy_telemetry::metrics);

    config
        .service(api::health_endpoint)
        .service(api::favicon_endpoint)
        .service(api::websocket);

    #[cfg(feature = "tunnel")]
    config.service(crate::tunnel::bind_services(actix_web::web::scope(
        "/tunnel",
    )));

    #[cfg(feature = "openapi")]
    config.service(api::openapi::bind_services(
        actix_web::web::scope("/openapi"),
        openapi,
    ));

    #[cfg(feature = "audio-output-api")]
    config.service(moosicbox_audio_output::api::bind_services(
        actix_web::web::scope("/audio-output"),
    ));

    #[cfg(feature = "audio-pipeline-api")]
    config.service(moosicbox_audio_pipeline::api::bind_services(
        actix_web::web::scope("/audio-pipeline"),
    ));

    #[cfg(feature = "audio-zone-api")]
    config.service(moosicbox_audio_zone::api::bind_services(
        actix_web::web::scope("/audio-zone"),
    ));

    #[cfg(feature = "auth-api")]
    config.service(moosicbox_auth::api::bind_services(actix_web::web::scope(
        "/auth",
    )));

    #[cfg(any(feature = "direct-connections", feature = "simulator"))]
    config.service(direct::device_key_resource());

    #[cfg(feature = "backup-api")]
    config.service(moosicbox_backup::api::bind_services(actix_web::web::scope(
        "/backup",
    )));

    #[cfg(feature = "config-api")]
    config.service(moosicbox_config::api::bind_services(actix_web::web::scope(
        "/config",
    )));

    #[cfg(feature = "downloader-api")]
    config.service(moosicbox_downloader::api::bind_services(
        actix_web::web::scope("/downloader"),
    ));

    #[cfg(feature = "files-api")]
    config.service(moosicbox_files::api::bind_services(actix_web::web::scope(
        "/files",
    )));

    #[cfg(feature = "media-api-api")]
    config.service(moosicbox_media_api_api::api::bind_services(
        actix_web::web::scope("/media-api"),
    ));

    #[cfg(feature = "menu-api")]
    config.service(moosicbox_menu::api::bind_services(actix_web::web::scope(
        "/menu",
    )));

    #[cfg(feature = "video-api-api")]
    config.service(moosicbox_video_api_api::bind_services(
        actix_web::web::scope("/video-api"),
    ));

    #[cfg(feature = "music-api-api")]
    config.service(moosicbox_music_api_api::api::bind_services(
        actix_web::web::scope("/music-api"),
    ));

    #[cfg(feature = "player-api")]
    config.service(moosicbox_player::api::bind_services(actix_web::web::scope(
        "/player",
    )));

    #[cfg(feature = "search-api")]
    config.service(moosicbox_search::api::bind_services(actix_web::web::scope(
        "/search",
    )));

    #[cfg(feature = "library-api")]
    config.service(moosicbox_library::api::bind_services(
        actix_web::web::scope("/library"),
    ));

    #[cfg(all(feature = "tidal", feature = "tidal-api"))]
    config.service(moosicbox_tidal::api::bind_services(actix_web::web::scope(
        "/tidal",
    )));

    #[cfg(all(feature = "qobuz", feature = "qobuz-api"))]
    config.service(moosicbox_qobuz::api::bind_services(actix_web::web::scope(
        "/qobuz",
    )));

    #[cfg(all(feature = "youtube", feature = "youtube-api"))]
    config.service(moosicbox_youtube::api::bind_services(
        actix_web::web::scope("/youtube"),
    ));

    #[cfg(feature = "playlist-api")]
    config.service(moosicbox_playlist::api::bind_services(
        actix_web::web::scope("/playlist"),
    ));

    #[cfg(feature = "session-api")]
    config.service(moosicbox_session::api::bind_services(
        actix_web::web::scope("/session"),
    ));

    #[cfg(feature = "scan-api")]
    config.service(moosicbox_scan::api::bind_services(actix_web::web::scope(
        "/scan",
    )));

    #[cfg(feature = "upnp-api")]
    config.service(switchy_upnp::api::bind_services(actix_web::web::scope(
        "/upnp",
    )));
}

#[cfg(test)]
mod readiness_tests {
    use super::*;

    fn spawn_readiness_server(
        responses: [&'static str; 2],
    ) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let handle = std::thread::spawn(move || {
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0_u8; 1024];
                let length = stream.read(&mut request).unwrap();
                assert!(length > 0);
                stream.write_all(response.as_bytes()).unwrap();
            }
        });
        (addr, handle)
    }

    #[test]
    fn readiness_requires_http_health_and_websocket_handshake() {
        let (addr, handle) = spawn_readiness_server([
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}",
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n",
        ]);

        await_endpoint_readiness(&addr, "master").unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn readiness_rejects_failed_websocket_handshake() {
        let (addr, handle) = spawn_readiness_server([
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}",
            "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n",
        ]);

        let error = await_endpoint_readiness(&addr, "master").unwrap_err();
        assert!(error.to_string().contains("unexpected readiness response"));
        handle.join().unwrap();
    }
}

/// Looks every hour for devices whose sign-in expired, until `stop` is cancelled.
#[cfg(feature = "auth-api")]
async fn end_expired_sign_ins(auth: moosicbox_auth::DeviceAuth, stop: CancellationToken) {
    loop {
        switchy_async::select! {
            () = stop.cancelled() => return,
            () = switchy_async::time::sleep(std::time::Duration::from_hours(1)) => {}
        }
        if let Err(e) = auth.end_expired_sign_ins().await {
            log::error!("Failed to look for expired sign-ins: {e:?}");
        }
    }
}

/// Whether this server is built into an app, which hands it a `listener` that only programs
/// on this machine reach. The app uses it without signing in.
///
/// A server of its own on a loopback address isn't: a proxy there can pass on requests from
/// anywhere.
#[cfg(any(feature = "auth-api", test))]
fn is_built_in(listener: Option<&TcpListener>) -> bool {
    listener.is_some_and(|listener| {
        listener
            .local_addr()
            .is_ok_and(|address| address.ip().is_loopback())
    })
}

#[cfg(test)]
mod bundled_lifecycle_tests {
    use super::*;

    #[test]
    fn bundled_listener_selects_an_authoritative_dynamic_loopback_endpoint() {
        let (listener, ready) = bind_bundled_listener().unwrap();
        let address = listener.local_addr().unwrap();

        assert!(address.ip().is_loopback());
        assert_ne!(address.port(), 0);
        assert_eq!(ready.endpoint, format!("http://{address}"));
    }

    #[test]
    fn only_a_loopback_listener_from_an_app_is_built_in() {
        let (listener, _) = bind_bundled_listener().unwrap();
        assert!(is_built_in(Some(&listener)));

        let everywhere = TcpListener::bind("0.0.0.0:0").unwrap();
        assert!(!is_built_in(Some(&everywhere)));
        // The server program, whatever address it binds to
        assert!(!is_built_in(None));
    }

    #[test]
    fn each_bundled_listener_reserves_a_distinct_endpoint() {
        let (first_listener, first_ready) = bind_bundled_listener().unwrap();
        let (second_listener, second_ready) = bind_bundled_listener().unwrap();

        assert_ne!(first_ready.endpoint, second_ready.endpoint);
        assert_ne!(
            first_listener.local_addr().unwrap(),
            second_listener.local_addr().unwrap()
        );
    }

    #[cfg(feature = "sqlite-sqlx")]
    #[switchy_async::test]
    async fn bundled_app_profile_is_created_and_reused() {
        let database = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        moosicbox_schema::migrate_config(&*database).await.unwrap();
        let config_database: ConfigDatabase = Arc::new(database as Box<dyn Database>).into();

        ensure_bundled_app_profile(AppType::App, &config_database)
            .await
            .unwrap();
        ensure_bundled_app_profile(AppType::App, &config_database)
            .await
            .unwrap();

        let profiles = moosicbox_config::get_profiles(&config_database)
            .await
            .unwrap();
        assert_eq!(
            profiles
                .iter()
                .filter(|profile| profile.name == "master")
                .count(),
            1
        );
    }

    #[cfg(feature = "sqlite-sqlx")]
    #[switchy_async::test]
    async fn bundled_app_profile_is_created_beside_one_with_a_similar_name() {
        let database = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        moosicbox_schema::migrate_config(&*database).await.unwrap();
        let config_database: ConfigDatabase = Arc::new(database as Box<dyn Database>).into();
        moosicbox_config::create_profile(&config_database, "Master")
            .await
            .unwrap();

        // At every start
        for _ in 0..2 {
            ensure_bundled_app_profile(AppType::App, &config_database)
                .await
                .unwrap();
        }

        let mut names = moosicbox_config::get_profiles(&config_database)
            .await
            .unwrap()
            .into_iter()
            .map(|x| x.name)
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(names, ["Master", "master"]);
    }

    #[cfg(feature = "sqlite-sqlx")]
    #[switchy_async::test]
    async fn remote_server_startup_does_not_create_bundled_profile() {
        let database = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        moosicbox_schema::migrate_config(&*database).await.unwrap();
        let config_database: ConfigDatabase = Arc::new(database as Box<dyn Database>).into();

        ensure_bundled_app_profile(AppType::Server, &config_database)
            .await
            .unwrap();

        assert!(
            moosicbox_config::get_profiles(&config_database)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn bind_failure_is_typed_startup_failure() {
        let error = bind_bundled_listener_with(|| {
            Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                "injected bind failure",
            ))
        })
        .unwrap_err();

        assert!(error.to_string().contains("injected bind failure"));
    }

    // The simulator clock does not advance automatically, including for the
    // timeout guarding this wall-clock delay.
    #[switchy_async::test(real_time)]
    async fn startup_waits_for_delayed_terminal_result() {
        let (mut startup, sender) = BundledStartup::pending();
        switchy_async::runtime::Handle::current().spawn_with_name(
            "delayed bundled startup result",
            async move {
                switchy_async::time::sleep(std::time::Duration::from_millis(25)).await;
                sender.ready(BundledReadyServer {
                    endpoint: "http://127.0.0.1:1234".to_string(),
                });
            },
        );

        let ready = switchy_async::time::timeout(std::time::Duration::from_secs(1), startup.wait())
            .await
            .expect("startup wait timed out")
            .expect("startup failed");

        assert_eq!(ready.endpoint, "http://127.0.0.1:1234");
    }

    #[switchy_async::test]
    async fn injected_startup_failures_are_retained() {
        for failure in [
            "migration failed",
            "profile initialization failed",
            "server exited before readiness",
        ] {
            let (mut startup, sender) = BundledStartup::pending();
            sender.failed(failure);

            let first = startup.wait().await.unwrap_err();
            let second = startup.wait().await.unwrap_err();

            assert_eq!(first, second);
            assert!(first.to_string().contains(failure));
        }
    }

    #[switchy_async::test]
    async fn startup_result_is_retained() {
        let (mut startup, sender) = BundledStartup::pending();
        sender.ready(BundledReadyServer {
            endpoint: "http://127.0.0.1:1234".to_string(),
        });

        let first = startup.wait().await.unwrap();
        let second = startup.wait().await.unwrap();

        assert_eq!(first, second);
    }

    #[switchy_async::test]
    async fn startup_channel_closure_is_a_typed_error() {
        let (mut startup, sender) = BundledStartup::pending();
        drop(sender);

        let error = startup.wait().await.unwrap_err();

        assert!(error.to_string().contains("startup channel closed"));
    }

    #[switchy_async::test]
    async fn server_task_abort_and_wait_settles_once() {
        let handle = switchy_async::runtime::Handle::current().spawn_with_name(
            "bundled lifecycle test",
            async {
                std::future::pending::<()>().await;
                Ok(())
            },
        );
        let task = BundledServerTask::new(handle);

        task.abort();
        assert!(task.abort_requested());
        assert!(task.wait().await.is_err());
        task.wait().await.unwrap();
    }

    #[switchy_async::test]
    async fn unexpected_server_exit_is_distinct_from_requested_shutdown() {
        let handle = switchy_async::runtime::Handle::current()
            .spawn_with_name("bundled unexpected exit test", async { Ok(()) });
        let task = BundledServerTask::new(handle);

        task.wait().await.unwrap();

        assert!(!task.abort_requested());
    }
}
