//! HTTP API endpoints for the `MoosicBox` server.
//!
//! This module provides core HTTP endpoints including health checks and WebSocket connections.
//! Additional API endpoints are registered from other crates based on enabled features.

use crate::{WS_SERVER_HANDLE, ws::handler};
use actix_web::{HttpResponse, route};
use actix_web::{
    Result, get,
    web::{self, Json},
};
use log::info;
use moosicbox_auth_models::DeviceRights;
use moosicbox_profiles::api::ProfileName;
use serde_json::{Value, json};

#[cfg(feature = "openapi")]
pub mod openapi;

/// Health check endpoint for monitoring server status.
///
/// This endpoint is typically used by load balancers and monitoring systems to verify that
/// the server is running and responsive.
///
/// # Returns
///
/// Returns a JSON object containing:
/// * `healthy` - Always `true` when the server is responding
/// * `hash` - The Git commit hash of the running server version
///
/// # Errors
///
/// This function does not currently return errors.
#[route("/health", method = "GET")]
pub async fn health_endpoint() -> Result<Json<Value>> {
    info!("Healthy");
    Ok(Json(json!({
        "healthy": true,
        "hash": std::env!("GIT_HASH"),
    })))
}

/// WebSocket connection endpoint for real-time client-server communication.
///
/// Upgrades an HTTP request to a WebSocket connection, allowing bidirectional communication
/// for features like playback control, library updates, and player status notifications.
///
/// # Errors
///
/// * If the WebSocket upgrade handshake fails
/// * If the `WS_SERVER_HANDLE` is not initialized
///
/// # Panics
///
/// * If the `WS_SERVER_HANDLE` lock is poisoned
/// * If `WS_SERVER_HANDLE` is not initialized when a connection is attempted
#[cfg_attr(feature = "profiling", profiling::function)]
#[allow(clippy::future_not_send)]
#[get("/ws")]
pub async fn websocket(
    req: actix_web::HttpRequest,
    stream: web::Payload,
    profile_name: ProfileName,
) -> Result<HttpResponse, actix_web::Error> {
    let profile = profile_name.into();
    let (rights, is_allowed) = opened_with(&req);
    let (response, session, msg_stream) = handler::upgrade(&req, stream)?;

    // spawn websocket handler (and don't await it) so that the response is returned immediately
    switchy_async::runtime::Handle::current().spawn_local_with_name(
        "server: WsClient",
        handler::handle_ws(
            WS_SERVER_HANDLE
                .read()
                .await
                .as_ref()
                .expect("No WsServerHandle available")
                .clone(),
            profile,
            rights,
            session,
            msg_stream,
            is_allowed,
        ),
    );

    Ok(response)
}

/// The rights of who sent `req`, and what tells whether they may still use the server with
/// these, for as long as what it opened lives.
#[cfg(feature = "auth-api")]
fn opened_with(req: &actix_web::HttpRequest) -> (DeviceRights, impl Fn() -> bool + 'static) {
    use actix_web::HttpMessage as _;
    use moosicbox_auth::{DeviceAuth, Grant};

    let auth = req.app_data::<web::Data<DeviceAuth>>().cloned();
    let grant = req.extensions().get::<Grant>().cloned();
    let rights = grant.as_ref().map_or_default(|x| x.rights);
    let is_allowed = move || match (&auth, &grant) {
        (Some(auth), Some(grant)) => auth.still_allows(grant),
        _ => true,
    };
    (rights, is_allowed)
}

#[cfg(not(feature = "auth-api"))]
fn opened_with(_: &actix_web::HttpRequest) -> (DeviceRights, impl Fn() -> bool + 'static) {
    (DeviceRights::Full, || true)
}

/// The `MoosicBox` icon, the same one the app and the marketing site use.
const FAVICON: &[u8] = include_bytes!("../../assets/favicon.ico");

/// Serves the `MoosicBox` icon so browsers show it in the tab, for example on
/// the `OpenAPI` pages.
#[route("/favicon.ico", method = "GET", method = "HEAD")]
pub async fn favicon_endpoint() -> HttpResponse {
    HttpResponse::Ok()
        .content_type("image/x-icon")
        .insert_header((
            actix_web::http::header::CACHE_CONTROL,
            "public, max-age=86400",
        ))
        .body(FAVICON)
}

#[cfg(test)]
mod tests {
    use actix_web::{App, http::StatusCode, test};

    use super::{FAVICON, favicon_endpoint};

    #[actix_web::test]
    async fn serves_the_favicon() {
        let app = test::init_service(App::new().service(favicon_endpoint)).await;

        let response = test::call_service(
            &app,
            test::TestRequest::get().uri("/favicon.ico").to_request(),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get("content-type").unwrap(),
            "image/x-icon"
        );
        let body = test::read_body(response).await;
        assert_eq!(body.as_ref(), FAVICON);
        // Every .ico file starts with a reserved zero and the icon type, 1
        assert_eq!(&body[..4], &[0, 0, 1, 0]);
    }

    #[actix_web::test]
    async fn answers_head_requests_for_the_favicon() {
        let app = test::init_service(App::new().service(favicon_endpoint)).await;

        let response = test::call_service(
            &app,
            test::TestRequest::default()
                .method(actix_web::http::Method::HEAD)
                .uri("/favicon.ico")
                .to_request(),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get("content-type").unwrap(),
            "image/x-icon"
        );
    }
}
