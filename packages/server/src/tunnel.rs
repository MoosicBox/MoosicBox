//! Tunnel connection setup for remote `MoosicBox` server access.
//!
//! This module handles establishing WebSocket tunnel connections to a remote tunnel server,
//! enabling clients to access this server instance without requiring port forwarding or direct
//! network access. It processes HTTP and WebSocket requests forwarded through the tunnel.
//!
//! The tunnel can be turned on and off, and pointed at another tunnel server,
//! while the server runs. Those choices are kept in the config database and
//! win over `TUNNEL_ENABLED` and `WS_HOST` from then on.

use std::{
    env,
    sync::{Arc, RwLock},
};

use actix_web::{
    HttpResponse, Scope, get, post,
    web::{self, Json},
};
use moosicbox_auth::{SignedInOrLocal, adopt_client_access_tokens, get_client_id_and_access_token};
use moosicbox_middleware::tunnel_info::TunnelInfo;
use moosicbox_tunnel::TunnelRequest;
use moosicbox_tunnel_sender::{
    TunnelMessage,
    priority::PriorityPolicy,
    sender::{TunnelSender, TunnelSenderHandle, TunnelTarget},
    settings::{TunnelSettings, get_tunnel_settings, set_tunnel_settings},
};
use serde::{Deserialize, Serialize};
use switchy_async::task::JoinHandle;
use switchy_database::config::ConfigDatabase;
use thiserror::Error;
use url::Url;

use crate::{CANCELLATION_TOKEN, WS_SERVER_HANDLE};

/// Whether the tunnel starts turned on when it was never turned on or off
/// through the API. Set `TUNNEL_ENABLED` to `false` or `0` to start with it
/// off and turn it on later through `POST /tunnel/enable`.
fn tunnel_enabled_at_startup() -> bool {
    env::var("TUNNEL_ENABLED").map_or(true, |value| parse_enabled(&value))
}

fn parse_enabled(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "false" | "0" | "no" | "off"
    )
}

/// The tunnel server from `WS_HOST`, for when none was set through the API.
fn tunnel_server_url_from_env() -> Option<String> {
    env::var("WS_HOST")
        .ok()
        .filter(|url| !url.trim().is_empty())
}

/// Which tunnel messages go first, from `TUNNEL_PRIORITY`. See
/// [`PriorityPolicy`].
fn priority_policy_from_env() -> PriorityPolicy {
    env::var("TUNNEL_PRIORITY").map_or_else(
        |_| PriorityPolicy::default(),
        |value| {
            value.parse().unwrap_or_else(|e| {
                log::warn!("Ignoring TUNNEL_PRIORITY: {e}");
                PriorityPolicy::default()
            })
        },
    )
}

/// How long to wait between tries at a tunnel server that couldn't be used
/// at startup.
const TARGET_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// A tunnel server URL that can't be used.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum TunnelUrlError {
    /// The URL couldn't be read.
    #[error("'{0}' isn't a URL: {1}")]
    Invalid(String, url::ParseError),
    /// The URL isn't a WebSocket URL.
    #[error("'{0}' must start with ws:// or wss://")]
    Scheme(String),
    /// The URL has no host name.
    #[error("'{0}' has no host name")]
    NoHost(String),
}

/// The tunnel server's HTTP address for its WebSocket `url`: `https` for
/// `wss` and `http` for `ws`, with the same host and port.
///
/// # Errors
///
/// * [`TunnelUrlError::Invalid`] if `url` isn't a URL
/// * [`TunnelUrlError::Scheme`] if `url` isn't a `ws` or `wss` URL
/// * [`TunnelUrlError::NoHost`] if `url` has no host name
fn tunnel_host(url: &str) -> Result<String, TunnelUrlError> {
    let parsed = Url::parse(url).map_err(|e| TunnelUrlError::Invalid(url.to_string(), e))?;
    let scheme = match parsed.scheme() {
        "wss" => "https",
        "ws" => "http",
        _ => return Err(TunnelUrlError::Scheme(url.to_string())),
    };
    let hostname = parsed
        .host_str()
        .ok_or_else(|| TunnelUrlError::NoHost(url.to_string()))?;
    let port = parsed
        .port()
        .map_or_else(String::new, |port| format!(":{port}"));

    Ok(format!("{scheme}://{hostname}{port}"))
}

/// Why the tunnel can't connect to a tunnel server.
#[derive(Debug, Error)]
pub enum TunnelTargetError {
    /// The tunnel server URL can't be used.
    #[error(transparent)]
    Url(#[from] TunnelUrlError),
    /// This server couldn't get credentials for the tunnel server.
    #[error("Couldn't register with the tunnel server: {0}")]
    Auth(#[from] moosicbox_auth::AuthError),
}

/// Where the tunnel connects for the tunnel server at `url`, registering
/// this server with it unless it already has credentials.
///
/// # Errors
///
/// * [`TunnelTargetError::Url`] if `url` can't be used
/// * [`TunnelTargetError::Auth`] if registering with the tunnel server fails
async fn tunnel_target(
    config_db: &ConfigDatabase,
    url: &str,
) -> Result<TunnelTarget, TunnelTargetError> {
    let host = tunnel_host(url)?;
    let (client_id, access_token) = get_client_id_and_access_token(config_db, &host).await?;

    Ok(TunnelTarget {
        host,
        url: url.to_string(),
        client_id,
        access_token,
    })
}

/// Sets up the tunnel to a remote tunnel server, for remote access to this
/// server without port forwarding.
///
/// The tunnel server is the one last set through `POST /tunnel/server-url`,
/// or else `WS_HOST`. Without either, the tunnel waits for one to be set.
/// The tunnel starts turned on unless it was last turned off through the
/// API, or, if it never was, `TUNNEL_ENABLED` is `false`. A tunnel server
/// that can't be used at startup, such as one this server can't register
/// with yet, is tried again every 30 seconds until it works or another one
/// is set.
///
/// Returns the [`TunnelControl`] the tunnel endpoints use, and the task that
/// handles the requests that come through the tunnel.
///
/// # Panics
///
/// * If an incoming tunnel text message cannot be parsed as JSON
/// * If an unsupported `Frame` tunnel message is received
#[cfg_attr(feature = "profiling", profiling::function)]
#[allow(clippy::too_many_lines, clippy::module_name_repetitions)]
pub async fn setup_tunnel(
    config_db: ConfigDatabase,
    service_port: u16,
) -> (TunnelControl, JoinHandle<()>) {
    let settings = get_tunnel_settings(&config_db)
        .await
        .inspect_err(|e| log::error!("Failed to read the tunnel settings: {e:?}"))
        .unwrap_or_default();
    let server_url = settings
        .server_url
        .clone()
        .or_else(tunnel_server_url_from_env);
    let enabled = settings.enabled.unwrap_or_else(tunnel_enabled_at_startup);

    let target = if let Some(url) = &server_url {
        log::debug!("Using tunnel server {url}");
        if let Ok(host) = tunnel_host(url) {
            adopt_client_access_tokens(&config_db, &host)
                .await
                .unwrap_or_else(|e| log::error!("Failed to update the credentials: {e:?}"));
        }
        tunnel_target(&config_db, url)
            .await
            .inspect_err(|e| log::error!("Can't use the tunnel server {url}: {e}"))
            .ok()
    } else {
        None
    };

    let tunnel_info = TunnelInfo::new(target.as_ref().map(|target| target.host.clone()));
    // A tunnel server that can't be used yet is tried again below
    let retry_url = server_url.clone().filter(|_| target.is_none());
    let (tunnel, handle) = TunnelSender::with_target(target, config_db.clone());
    let tunnel = tunnel
        .with_cancellation_token(CANCELLATION_TOKEN.clone())
        .with_enabled(enabled)
        .with_priority_policy(priority_policy_from_env());

    let control = TunnelControl {
        handle,
        config_db,
        tunnel_info,
        server_url: Arc::new(RwLock::new(server_url)),
        changing: Arc::new(switchy_async::sync::Mutex::new(())),
    };

    if let Some(url) = retry_url {
        let control = control.clone();
        switchy_async::runtime::Handle::current().spawn_with_name(
            "server: tunnel retry",
            async move {
                control.retry_server_url(&url).await;
            },
        );
    }

    let join_handle = switchy_async::runtime::Handle::current().spawn_with_name("server: tunnel", async move {
        let mut rx = tunnel.start();

        while let Some(m) = rx.recv().await {
            match m {
                TunnelMessage::Text(m) => {
                    log::debug!("Received text TunnelMessage {m}");
                    let tunnel = tunnel.clone();
                    switchy_async::runtime::Handle::current().spawn_with_name("server: tunnel message", async move {
                        match serde_json::from_str(&m).unwrap() {
                            TunnelRequest::Http(request) => {
                                if let Err(err) = tunnel
                                    .tunnel_request(
                                        service_port,
                                        request.request_id,
                                        request.method,
                                        request.path,
                                        request.query,
                                        request.payload,
                                        request.headers,
                                        request.profile,
                                        request.encoding,
                                    )
                                    .await
                                {
                                    log::error!("Tunnel request failed: {err:?}");
                                }
                            }
                            TunnelRequest::Ws(request) => {
                                let sender = WS_SERVER_HANDLE
                                    .read()
                                    .await
                                    .as_ref()
                                    .ok_or("Failed to get ws server handle")?
                                    .clone();
                                if let Err(err) = tunnel
                                    .ws_request(
                                        request.conn_id,
                                        request.request_id,
                                        request.body.clone(),
                                        request.profile,
                                        sender,
                                    )
                                    .await
                                {
                                    log::error!(
                                        "Failed to propagate ws request {} from conn_id {}: {err:?}",
                                        request.request_id,
                                        request.conn_id
                                    );
                                }
                            }
                            TunnelRequest::Abort(request) => {
                                log::debug!("Aborting request {}", request.request_id);
                                tunnel.abort_request(request.request_id);
                            }
                            TunnelRequest::ClientCount(_) => {
                                // The tunnel sender keeps track of these itself.
                            }
                        }
                        Ok::<_, String>(())
                    });
                }
                TunnelMessage::Binary(bytes) => {
                    log::warn!(
                        "Ignoring binary message from the tunnel server (size {})",
                        bytes.len()
                    );
                }
                TunnelMessage::Ping(_) | TunnelMessage::Pong(_) => {}
                TunnelMessage::Close => {
                    log::info!("Tunnel connection was closed");
                }
                TunnelMessage::Frame(_) => {
                    unimplemented!("Frame TunnelMessage is not implemented")
                }
            }
        }
        log::debug!("Exiting tunnel message loop");
    });

    (control, join_handle)
}

/// The tunnel and its settings, shared with the tunnel endpoints.
#[derive(Clone)]
pub struct TunnelControl {
    handle: TunnelSenderHandle,
    config_db: ConfigDatabase,
    tunnel_info: TunnelInfo,
    /// The tunnel server in use, even one that couldn't be reached.
    server_url: Arc<RwLock<Option<String>>>,
    /// Held while the settings change, so two changes at once can't undo
    /// each other.
    changing: Arc<switchy_async::sync::Mutex<()>>,
}

impl TunnelControl {
    /// The tunnel, for sending WebSocket events through it.
    #[must_use]
    pub const fn handle(&self) -> &TunnelSenderHandle {
        &self.handle
    }

    /// The tunnel server's HTTP address, which follows the tunnel server
    /// in use.
    #[must_use]
    pub const fn tunnel_info(&self) -> &TunnelInfo {
        &self.tunnel_info
    }

    /// What the tunnel is doing right now.
    ///
    /// # Panics
    ///
    /// * If the `server_url` `RwLock` is poisoned
    #[must_use]
    pub fn status(&self) -> TunnelStatus {
        TunnelStatus {
            configured: self.handle.target().is_some(),
            server_url: self.server_url.read().unwrap().clone(),
            enabled: self.handle.is_enabled(),
            connected: self.handle.is_connected(),
            remote_client_count: self.handle.remote_client_count(),
        }
    }

    /// Changes the saved settings with `change`.
    async fn save(
        &self,
        change: impl FnOnce(&mut TunnelSettings),
    ) -> Result<(), moosicbox_json_utils::database::DatabaseFetchError> {
        let mut settings = get_tunnel_settings(&self.config_db).await?;
        change(&mut settings);
        set_tunnel_settings(&self.config_db, &settings).await
    }

    /// Turns the tunnel on or off, and remembers it across restarts.
    ///
    /// # Errors
    ///
    /// * If the setting can't be saved
    pub async fn set_enabled(
        &self,
        enabled: bool,
    ) -> Result<(), moosicbox_json_utils::database::DatabaseFetchError> {
        let _changing = self.changing.lock().await;
        self.save(|settings| settings.enabled = Some(enabled))
            .await?;
        if enabled {
            log::info!("Turning the tunnel on");
            self.handle.enable();
        } else {
            log::info!("Turning the tunnel off");
            self.handle.disable();
        }
        Ok(())
    }

    /// Points the tunnel at the tunnel server at `url`, registering with it
    /// if this server has no credentials yet, and remembers it across
    /// restarts. A connected tunnel reconnects to the new server.
    ///
    /// # Errors
    ///
    /// * [`SetServerUrlError::Target`] if `url` can't be used or registering
    ///   with the tunnel server fails; nothing changes then
    /// * [`SetServerUrlError::Save`] if the setting can't be saved
    ///
    /// # Panics
    ///
    /// * If the `server_url` `RwLock` is poisoned
    pub async fn set_server_url(&self, url: &str) -> Result<(), SetServerUrlError> {
        let url = url.trim();
        let _changing = self.changing.lock().await;
        let target = tunnel_target(&self.config_db, url).await?;
        self.save(|settings| settings.server_url = Some(url.to_string()))
            .await?;

        self.use_target(url, target);
        Ok(())
    }

    /// Connects through `target`, the tunnel server at `url`.
    fn use_target(&self, url: &str, target: TunnelTarget) {
        log::info!("Using the tunnel server {url}");
        self.tunnel_info.set_host(Some(target.host.clone()));
        *self.server_url.write().unwrap() = Some(url.to_string());
        self.handle.set_target(Some(target));
    }

    /// Keeps trying to use the tunnel server at `url` that couldn't be used
    /// at startup, such as one that was down when this server first had to
    /// register with it. Stops once it works, once another tunnel server is
    /// set, or when the server shuts down.
    async fn retry_server_url(&self, url: &str) {
        loop {
            switchy_async::select! {
                () = switchy_async::time::sleep(TARGET_RETRY_INTERVAL) => {}
                () = CANCELLATION_TOKEN.cancelled() => return,
            }

            let _changing = self.changing.lock().await;
            if self.handle.target().is_some()
                || self.server_url.read().unwrap().as_deref() != Some(url)
            {
                return;
            }
            match tunnel_target(&self.config_db, url).await {
                Ok(target) => {
                    self.use_target(url, target);
                    return;
                }
                Err(e @ TunnelTargetError::Url(_)) => {
                    // Trying again won't help; setting another URL will
                    log::error!("Can't use the tunnel server {url}: {e}");
                    return;
                }
                Err(e) => log::warn!("Still can't use the tunnel server {url}: {e}"),
            }
        }
    }
}

/// Why the tunnel server couldn't be changed.
#[derive(Debug, Error)]
pub enum SetServerUrlError {
    /// The URL can't be used, or registering with the server failed.
    #[error(transparent)]
    Target(#[from] TunnelTargetError),
    /// The setting couldn't be saved.
    #[error(transparent)]
    Save(#[from] moosicbox_json_utils::database::DatabaseFetchError),
}

/// What the tunnel is doing.
#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TunnelStatus {
    /// Whether the tunnel has a tunnel server it can connect to.
    pub configured: bool,
    /// The tunnel server's WebSocket URL, if one is set, even one that
    /// couldn't be reached.
    pub server_url: Option<String>,
    /// Whether the tunnel is turned on.
    pub enabled: bool,
    /// Whether the tunnel is connected to the tunnel server.
    pub connected: bool,
    /// How many remote WebSocket clients are connected through the tunnel
    /// server, if it has said.
    pub remote_client_count: Option<u64>,
}

/// Adds the tunnel endpoints to `scope`:
///
/// * `GET status` - what the tunnel is doing
/// * `POST enable` - turn the tunnel on
/// * `POST disable` - turn the tunnel off
/// * `POST server-url?url=...` - use another tunnel server
///
/// The endpoints read the [`TunnelControl`] app data. All but `status` need a
/// signed-in request or one from the server's own machine
/// ([`SignedInOrLocal`]): whoever runs the tunnel server controls this server.
pub fn bind_services<
    T: actix_web::dev::ServiceFactory<
            actix_web::dev::ServiceRequest,
            Config = (),
            Error = actix_web::Error,
            InitError = (),
        >,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(status_endpoint)
        .service(enable_endpoint)
        .service(disable_endpoint)
        .service(server_url_endpoint)
}

/// Reports what the tunnel is doing.
#[get("/status")]
pub async fn status_endpoint(control: web::Data<TunnelControl>) -> Json<TunnelStatus> {
    Json(control.status())
}

/// Turns the tunnel on, so it connects to the tunnel server once one is
/// set, and keeps it on across restarts.
#[post("/enable")]
pub async fn enable_endpoint(
    control: web::Data<TunnelControl>,
    _: SignedInOrLocal,
) -> HttpResponse {
    set_enabled(&control, true).await
}

/// Turns the tunnel off, so it disconnects from the tunnel server, and
/// keeps it off across restarts.
#[post("/disable")]
pub async fn disable_endpoint(
    control: web::Data<TunnelControl>,
    _: SignedInOrLocal,
) -> HttpResponse {
    set_enabled(&control, false).await
}

async fn set_enabled(control: &TunnelControl, enabled: bool) -> HttpResponse {
    match control.set_enabled(enabled).await {
        Ok(()) => HttpResponse::Ok().json(control.status()),
        Err(e) => {
            log::error!("Failed to save the tunnel setting: {e:?}");
            error_response(
                HttpResponse::InternalServerError(),
                "Couldn't save the tunnel setting",
            )
        }
    }
}

/// The query for [`server_url_endpoint`].
#[derive(Debug, Deserialize)]
pub struct ServerUrlQuery {
    /// The tunnel server's WebSocket URL, such as
    /// `wss://tunnel.example.com/ws`.
    pub url: String,
}

/// Points the tunnel at the tunnel server at `url`, and keeps using it
/// across restarts.
///
/// Responds `400 Bad Request` when `url` isn't a `ws://` or `wss://` URL,
/// and `502 Bad Gateway` when this server can't register with the tunnel
/// server. Nothing changes then.
#[post("/server-url")]
pub async fn server_url_endpoint(
    control: web::Data<TunnelControl>,
    query: web::Query<ServerUrlQuery>,
    _: SignedInOrLocal,
) -> HttpResponse {
    match control.set_server_url(&query.url).await {
        Ok(()) => HttpResponse::Ok().json(control.status()),
        Err(SetServerUrlError::Target(TunnelTargetError::Url(e))) => {
            error_response(HttpResponse::BadRequest(), &e.to_string())
        }
        Err(SetServerUrlError::Target(e @ TunnelTargetError::Auth(_))) => {
            log::error!("Failed to use the tunnel server {}: {e}", query.url);
            error_response(HttpResponse::BadGateway(), &e.to_string())
        }
        Err(SetServerUrlError::Save(e)) => {
            log::error!("Failed to save the tunnel server: {e:?}");
            error_response(
                HttpResponse::InternalServerError(),
                "Couldn't save the tunnel server",
            )
        }
    }
}

fn error_response(mut response: actix_web::HttpResponseBuilder, error: &str) -> HttpResponse {
    response.json(serde_json::json!({ "error": error }))
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "sqlite-sqlx")]
    use actix_web::{App, http::StatusCode, test as actix_test};

    use super::*;

    #[test]
    fn enabled_values() {
        assert!(parse_enabled("true"));
        assert!(parse_enabled("1"));
        assert!(parse_enabled("anything"));
        assert!(!parse_enabled("false"));
        assert!(!parse_enabled(" FALSE "));
        assert!(!parse_enabled("0"));
        assert!(!parse_enabled("off"));
    }

    #[test]
    fn tunnel_hosts_follow_the_websocket_url() {
        assert_eq!(
            tunnel_host("wss://tunnel.example.com/ws").unwrap(),
            "https://tunnel.example.com"
        );
        assert_eq!(
            tunnel_host("ws://127.0.0.1:8004/ws").unwrap(),
            "http://127.0.0.1:8004"
        );
        assert!(matches!(
            tunnel_host("https://tunnel.example.com/ws"),
            Err(TunnelUrlError::Scheme(_))
        ));
        assert!(matches!(
            tunnel_host("not a url"),
            Err(TunnelUrlError::Invalid(..))
        ));
    }

    #[cfg(feature = "sqlite-sqlx")]
    async fn config_db() -> ConfigDatabase {
        let database = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        moosicbox_schema::migrate_config(&*database).await.unwrap();
        Arc::new(database as Box<dyn switchy_database::Database>).into()
    }

    /// A tunnel with no tunnel server that never starts, so it never
    /// connects.
    #[cfg(feature = "sqlite-sqlx")]
    fn control(config_db: ConfigDatabase) -> TunnelControl {
        let (_tunnel, handle) = TunnelSender::with_target(None, config_db.clone());
        TunnelControl {
            handle,
            config_db,
            tunnel_info: TunnelInfo::default(),
            server_url: Arc::new(RwLock::new(None)),
            changing: Arc::new(switchy_async::sync::Mutex::new(())),
        }
    }

    /// A `POST` from the machine the server runs on.
    #[cfg(feature = "sqlite-sqlx")]
    fn local_post() -> actix_test::TestRequest {
        actix_test::TestRequest::post().peer_addr("127.0.0.1:50000".parse().unwrap())
    }

    #[cfg(feature = "sqlite-sqlx")]
    #[actix_web::test]
    async fn only_this_machine_or_someone_signed_in_changes_the_tunnel() {
        use actix_web::HttpMessage as _;
        use moosicbox_auth::Principal;

        let app = actix_test::init_service(
            App::new()
                .app_data(web::Data::new(control(config_db().await)))
                .service(bind_services(web::scope("/tunnel"))),
        )
        .await;

        for path in [
            "/tunnel/enable",
            "/tunnel/disable",
            "/tunnel/server-url?url=not-a-url",
        ] {
            let lan =
                || actix_test::TestRequest::post().peer_addr("192.168.1.20:50000".parse().unwrap());
            let refused = [
                lan(),
                actix_test::TestRequest::post(),
                local_post().insert_header(("x-forwarded-for", "203.0.113.9")),
                local_post().insert_header(("user-agent", "MOOSICBOX_TUNNEL")),
                // A page in a browser on this machine
                local_post().insert_header(("origin", "https://example.com")),
            ];
            for (i, request) in refused.into_iter().enumerate() {
                let request = request.uri(path).to_request();
                request.extensions_mut().insert(Principal::Anonymous);
                let status = match actix_test::try_call_service(&app, request).await {
                    Ok(response) => response.status(),
                    Err(e) => e.as_response_error().status_code(),
                };
                assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} {i}");
            }

            let signed_in = lan().uri(path).to_request();
            signed_in
                .extensions_mut()
                .insert(Principal::Device("phone".to_string()));
            for request in [signed_in, local_post().uri(path).to_request()] {
                let status = actix_test::call_service(&app, request).await.status();
                assert_ne!(status, StatusCode::UNAUTHORIZED, "{path}");
            }
        }
    }

    #[cfg(feature = "sqlite-sqlx")]
    #[actix_web::test]
    async fn credentials_from_an_older_version_still_work_for_the_same_tunnel_server() {
        let config_db = config_db().await;
        config_db
            .insert("client_access_tokens")
            .value("client_id", "client")
            .value("token", "token")
            .execute(&*config_db)
            .await
            .unwrap();
        set_tunnel_settings(
            &config_db,
            &TunnelSettings {
                enabled: Some(false),
                server_url: Some("ws://127.0.0.1:1/ws".to_string()),
            },
        )
        .await
        .unwrap();

        let (control, task) = setup_tunnel(config_db, 8001).await;
        task.abort();

        assert_eq!(
            control.handle().target(),
            Some(TunnelTarget {
                host: "http://127.0.0.1:1".to_string(),
                url: "ws://127.0.0.1:1/ws".to_string(),
                client_id: "client".to_string(),
                access_token: "token".to_string(),
            })
        );
    }

    #[cfg(feature = "sqlite-sqlx")]
    #[actix_web::test]
    async fn another_tunnel_server_never_gets_the_stored_credentials() {
        let config_db = config_db().await;
        config_db
            .insert("client_access_tokens")
            .value("client_id", "client")
            .value("token", "token")
            .execute(&*config_db)
            .await
            .unwrap();
        let control = control(config_db);
        let app = actix_test::init_service(
            App::new()
                .app_data(web::Data::new(control.clone()))
                .service(bind_services(web::scope("/tunnel"))),
        )
        .await;

        // This server isn't registered there, and nothing listens there
        let req = local_post()
            .uri("/tunnel/server-url?url=ws%3A%2F%2F127.0.0.1%3A1%2Fws")
            .to_request();
        let resp = actix_test::call_service(&app, req).await;

        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(control.handle().target(), None);
    }

    #[cfg(feature = "sqlite-sqlx")]
    #[actix_web::test]
    async fn without_a_tunnel_server_the_status_says_so() {
        let control = control(config_db().await);
        let app = actix_test::init_service(
            App::new()
                .app_data(web::Data::new(control))
                .service(bind_services(web::scope("/tunnel"))),
        )
        .await;

        let req = actix_test::TestRequest::get()
            .uri("/tunnel/status")
            .to_request();
        let resp = actix_test::call_service(&app, req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = actix_test::read_body_json(resp).await;
        assert_eq!(
            body,
            serde_json::json!({
                "configured": false,
                "serverUrl": null,
                "enabled": true,
                "connected": false,
                "remoteClientCount": null,
            })
        );
    }

    #[cfg(feature = "sqlite-sqlx")]
    #[actix_web::test]
    async fn turning_the_tunnel_off_and_on_is_remembered() {
        let config_db = config_db().await;
        let control = control(config_db.clone());
        let app = actix_test::init_service(
            App::new()
                .app_data(web::Data::new(control.clone()))
                .service(bind_services(web::scope("/tunnel"))),
        )
        .await;

        let req = local_post().uri("/tunnel/disable").to_request();
        let resp = actix_test::call_service(&app, req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = actix_test::read_body_json(resp).await;
        assert_eq!(body["enabled"], false);
        assert!(!control.handle().is_enabled());
        assert_eq!(
            get_tunnel_settings(&config_db).await.unwrap().enabled,
            Some(false)
        );

        let req = local_post().uri("/tunnel/enable").to_request();
        let resp = actix_test::call_service(&app, req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(control.handle().is_enabled());
        assert_eq!(
            get_tunnel_settings(&config_db).await.unwrap().enabled,
            Some(true)
        );
    }

    #[cfg(feature = "sqlite-sqlx")]
    #[actix_web::test]
    async fn an_unusable_tunnel_server_url_is_refused() {
        let config_db = config_db().await;
        let app = actix_test::init_service(
            App::new()
                .app_data(web::Data::new(control(config_db.clone())))
                .service(bind_services(web::scope("/tunnel"))),
        )
        .await;

        let req = local_post()
            .uri("/tunnel/server-url?url=https%3A%2F%2Ftunnel.example.com")
            .to_request();
        let resp = actix_test::call_service(&app, req).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            get_tunnel_settings(&config_db).await.unwrap(),
            TunnelSettings::default()
        );
    }

    #[cfg(feature = "sqlite-sqlx")]
    #[actix_web::test]
    async fn a_tunnel_server_this_server_cant_register_with_is_refused() {
        // No stored credentials, so it must register, and nothing listens
        // there (and without TUNNEL_ACCESS_TOKEN it can't even try)
        let config_db = config_db().await;
        let control = control(config_db.clone());
        let app = actix_test::init_service(
            App::new()
                .app_data(web::Data::new(control.clone()))
                .service(bind_services(web::scope("/tunnel"))),
        )
        .await;

        let req = local_post()
            .uri("/tunnel/server-url?url=ws%3A%2F%2F127.0.0.1%3A1%2Fws")
            .to_request();
        let resp = actix_test::call_service(&app, req).await;
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        let body: serde_json::Value = actix_test::read_body_json(resp).await;
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|error| error.starts_with("Couldn't register with the tunnel server")),
            "{body}"
        );
        assert_eq!(control.handle().target(), None);
        assert_eq!(control.status().server_url, None);
        assert_eq!(
            get_tunnel_settings(&config_db).await.unwrap(),
            TunnelSettings::default()
        );
    }

    #[cfg(feature = "sqlite-sqlx")]
    #[actix_web::test]
    async fn the_tunnel_server_can_be_changed_and_is_remembered() {
        let config_db = config_db().await;
        // Credentials this server already has, so it needn't register
        config_db
            .insert("client_access_tokens")
            .value("client_id", "client")
            .value("token", "token")
            .value("host", "https://tunnel.example.com")
            .execute(&*config_db)
            .await
            .unwrap();
        let control = control(config_db.clone());
        let app = actix_test::init_service(
            App::new()
                .app_data(web::Data::new(control.clone()))
                .service(bind_services(web::scope("/tunnel"))),
        )
        .await;

        let req = local_post()
            .uri("/tunnel/server-url?url=wss%3A%2F%2Ftunnel.example.com%2Fws")
            .to_request();
        let resp = actix_test::call_service(&app, req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = actix_test::read_body_json(resp).await;
        assert_eq!(body["configured"], true);
        assert_eq!(body["serverUrl"], "wss://tunnel.example.com/ws");

        assert_eq!(
            control.handle().target(),
            Some(TunnelTarget {
                host: "https://tunnel.example.com".to_string(),
                url: "wss://tunnel.example.com/ws".to_string(),
                client_id: "client".to_string(),
                access_token: "token".to_string(),
            })
        );
        assert_eq!(
            control.tunnel_info().host().as_deref(),
            Some("https://tunnel.example.com")
        );
        assert_eq!(
            get_tunnel_settings(&config_db).await.unwrap().server_url,
            Some("wss://tunnel.example.com/ws".to_string())
        );
    }
}
