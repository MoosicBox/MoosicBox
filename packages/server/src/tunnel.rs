//! Tunnel connection setup for remote `MoosicBox` server access.
//!
//! This module handles establishing WebSocket tunnel connections to a remote tunnel server,
//! enabling clients to access this server instance without requiring port forwarding or direct
//! network access. It processes HTTP and WebSocket requests forwarded through the tunnel.

use std::env;

use actix_web::{
    HttpResponse, Scope, get, post,
    web::{self, Json},
};
use moosicbox_auth::get_client_id_and_access_token;
use moosicbox_tunnel::TunnelRequest;
use moosicbox_tunnel_sender::{
    TunnelMessage,
    sender::{TunnelSender, TunnelSenderHandle},
};
use serde::Serialize;
use switchy_async::task::JoinHandle;
use switchy_database::config::ConfigDatabase;
use thiserror::Error;
use url::Url;

use crate::{CANCELLATION_TOKEN, WS_SERVER_HANDLE};

/// Errors that can occur during tunnel setup.
#[derive(Debug, Error)]
pub enum SetupTunnelError {
    /// I/O error during tunnel initialization.
    #[error(transparent)]
    IO(#[from] std::io::Error),
}

/// Whether the tunnel starts turned on. Set `TUNNEL_ENABLED` to `false` or `0`
/// to start with it off and turn it on later through `POST /tunnel/enable`.
fn tunnel_enabled_at_startup() -> bool {
    env::var("TUNNEL_ENABLED").map_or(true, |value| parse_enabled(&value))
}

fn parse_enabled(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "false" | "0" | "no" | "off"
    )
}

/// Sets up a tunnel connection to the remote `MoosicBox` server for remote access.
///
/// This function establishes a WebSocket connection to a remote tunnel server specified by
/// the `WS_HOST` environment variable. The tunnel enables remote clients to access this server
/// instance without requiring port forwarding or direct network access.
///
/// The tunnel starts turned on unless `TUNNEL_ENABLED` is `false`. It can be
/// turned on and off while the server runs through the endpoints in
/// [`bind_services`].
///
/// # Returns
///
/// A tuple containing:
/// * `Option<String>` - The tunnel host URL if a tunnel was configured
/// * `Option<JoinHandle<()>>` - The join handle for the tunnel message processing task
/// * `Option<TunnelSenderHandle>` - The handle for sending messages through the tunnel
///
/// All values are `None` if the `WS_HOST` environment variable is not set or empty.
///
/// # Errors
///
/// * [`SetupTunnelError::IO`] - If authentication with the tunnel server fails
///
/// # Panics
///
/// * If `WS_HOST` is set to an invalid URL
/// * If the parsed `WS_HOST` URL does not contain a hostname
/// * If an incoming tunnel text message cannot be parsed as JSON
/// * If an unsupported `Frame` tunnel message is received
#[cfg_attr(feature = "profiling", profiling::function)]
#[allow(clippy::too_many_lines, clippy::module_name_repetitions)]
pub async fn setup_tunnel(
    config_db: ConfigDatabase,
    service_port: u16,
) -> Result<
    (
        Option<String>,
        Option<JoinHandle<()>>,
        Option<TunnelSenderHandle>,
    ),
    SetupTunnelError,
> {
    if let Ok(url) = env::var("WS_HOST") {
        if url.is_empty() {
            Ok((None, None, None))
        } else {
            log::debug!("Using WS_HOST: {url}");
            let ws_url = url.clone();
            let url = Url::parse(&url).expect("Invalid WS_HOST");
            let hostname = url
                .host_str()
                .map(std::string::ToString::to_string)
                .expect("Invalid WS_HOST");
            let host = format!(
                "{}://{hostname}{}",
                if url.scheme() == "wss" {
                    "https"
                } else {
                    "http"
                },
                url.port()
                    .map_or_else(String::new, |port| format!(":{port}"))
            );
            // FIXME: Handle retry
            let (client_id, access_token) = {
                get_client_id_and_access_token(&config_db, &host)
                    .await
                    .map_err(|e| {
                        std::io::Error::other(format!("Could not get access token: {e:?}"))
                    })?
            };
            let (mut tunnel, handle) = TunnelSender::new(
                host.clone(),
                ws_url,
                client_id,
                access_token,
                config_db.clone(),
            );

            tunnel = tunnel
                .with_cancellation_token(CANCELLATION_TOKEN.clone())
                .with_enabled(tunnel_enabled_at_startup());

            Ok((
                Some(host),
                Some(switchy_async::runtime::Handle::current().spawn_with_name("server: tunnel", async move {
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
                })),
                Some(handle),
            ))
        }
    } else {
        Ok((None, None, None))
    }
}

/// The tunnel, if this server was started with one, shared with the tunnel
/// endpoints.
#[derive(Clone)]
pub struct TunnelControl(pub Option<TunnelSenderHandle>);

/// What the tunnel is doing right now.
#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TunnelStatus {
    /// Whether a tunnel server is configured (`WS_HOST` was set at startup).
    pub configured: bool,
    /// Whether the tunnel is turned on.
    pub enabled: bool,
    /// Whether the tunnel is connected to the tunnel server.
    pub connected: bool,
    /// How many remote WebSocket clients are connected through the tunnel
    /// server, if it has said.
    pub remote_client_count: Option<u64>,
}

impl From<&TunnelControl> for TunnelStatus {
    fn from(control: &TunnelControl) -> Self {
        control.0.as_ref().map_or(
            Self {
                configured: false,
                enabled: false,
                connected: false,
                remote_client_count: None,
            },
            |handle| Self {
                configured: true,
                enabled: handle.is_enabled(),
                connected: handle.is_connected(),
                remote_client_count: handle.remote_client_count(),
            },
        )
    }
}

/// Adds the tunnel endpoints to `scope`:
///
/// * `GET status` - what the tunnel is doing
/// * `POST enable` - turn the tunnel on
/// * `POST disable` - turn the tunnel off
///
/// The endpoints read the [`TunnelControl`] app data.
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
}

/// Reports what the tunnel is doing.
#[get("/status")]
pub async fn status_endpoint(control: web::Data<TunnelControl>) -> Json<TunnelStatus> {
    Json(control.get_ref().into())
}

/// Turns the tunnel on, so it connects to the tunnel server.
///
/// Responds `409 Conflict` when no tunnel server is configured.
#[post("/enable")]
pub async fn enable_endpoint(control: web::Data<TunnelControl>) -> HttpResponse {
    set_enabled(&control, true)
}

/// Turns the tunnel off, so it disconnects from the tunnel server.
///
/// Responds `409 Conflict` when no tunnel server is configured.
#[post("/disable")]
pub async fn disable_endpoint(control: web::Data<TunnelControl>) -> HttpResponse {
    set_enabled(&control, false)
}

fn set_enabled(control: &TunnelControl, enabled: bool) -> HttpResponse {
    let Some(handle) = &control.0 else {
        return HttpResponse::Conflict().json(serde_json::json!({
            "error": "No tunnel server is configured. Set WS_HOST and restart the server."
        }));
    };
    if enabled {
        log::info!("Turning the tunnel on");
        handle.enable();
    } else {
        log::info!("Turning the tunnel off");
        handle.disable();
    }
    HttpResponse::Ok().json(TunnelStatus::from(control))
}

#[cfg(test)]
mod tests {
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

    #[actix_web::test]
    async fn without_a_tunnel_server_status_says_so_and_toggling_is_a_conflict() {
        let app = actix_test::init_service(
            App::new()
                .app_data(web::Data::new(TunnelControl(None)))
                .service(bind_services(web::scope("/tunnel"))),
        )
        .await;

        for uri in ["/tunnel/enable", "/tunnel/disable"] {
            let req = actix_test::TestRequest::post().uri(uri).to_request();
            let resp = actix_test::call_service(&app, req).await;
            assert_eq!(resp.status(), StatusCode::CONFLICT, "{uri}");
        }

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
                "enabled": false,
                "connected": false,
                "remoteClientCount": null,
            })
        );
    }
}
