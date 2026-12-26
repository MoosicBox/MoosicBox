//! HTTP API endpoints for tunnel server operations.
//!
//! This module provides the public HTTP API endpoints for the tunnel server, including:
//! authentication endpoints (client registration, token generation), file proxying endpoints
//! (tracks, album/artist covers), and the main tunnel endpoint that proxies arbitrary HTTP
//! requests through WebSocket connections.

#![allow(clippy::future_not_send)]

use actix_web::body::SizedStream;
use actix_web::error::{
    ErrorBadGateway, ErrorBadRequest, ErrorConflict, ErrorFailedDependency, ErrorGatewayTimeout,
    ErrorPayloadTooLarge, ErrorServiceUnavailable, ErrorUnauthorized,
};
use actix_web::http::header::{self, HeaderName};
use actix_web::http::{Method as HttpMethod, StatusCode};
use actix_web::web::{self, Json};
use actix_web::{HttpRequest, Result};
use actix_web::{HttpResponse, route};
use bytes::Bytes;
use futures_util::Stream;
use log::{debug, info};
use moosicbox_profiles::api::ProfileNameUnverified;
use moosicbox_tunnel::{
    MAX_BODY_SIZE, TunnelEncoding, TunnelHttpRequest, TunnelRequest, TunnelStream,
    TunnelStreamError,
};
use qstring::QString;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::pin::Pin;
use std::str::FromStr as _;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use switchy_async::sync::mpsc::unbounded;
use switchy_async::sync::oneshot;
use switchy_async::util::CancellationToken;
use switchy_http::models::Method;
use switchy_uuid::new_v4_string;
use tokio::time::{Sleep, sleep, timeout};

use crate::WS_SERVER_HANDLE;
use crate::auth::{
    ClientHeaderAuthorized, GeneralHeaderAuthorized, SignatureAuthorized, hash_token,
};
use crate::db::{
    client_is_registered, insert_client_access_token, insert_magic_token, insert_signature_token,
    select_magic_token,
};
use crate::limits::{HeldBytes, Limits};
use crate::ws::server::{Command, RequestHeaders, service::Commander as _};

/// Adds every endpoint of the tunnel server.
pub fn configure(config: &mut web::ServiceConfig) {
    config
        .service(health_endpoint)
        .service(crate::ws::api::websocket)
        .service(auth_register_client_endpoint)
        .service(auth_signature_token_endpoint)
        .service(auth_get_magic_token_endpoint)
        .service(auth_magic_token_endpoint)
        .service(auth_validate_signature_token_endpoint)
        .service(media_endpoint)
        .service(artist_cover_endpoint)
        .service(album_cover_endpoint)
        .service(tunnel_endpoint);
}

/// Health check endpoint for monitoring server status.
///
/// Returns a JSON response with the server's health status and current git hash.
#[route("/health", method = "GET")]
pub async fn health_endpoint() -> Result<Json<Value>> {
    info!("Healthy");
    Ok(Json(json!({
        "healthy": true,
        "hash": std::env!("GIT_HASH"),
    })))
}

/// Request body for magic token authentication endpoints.
///
/// Magic tokens provide a temporary authentication mechanism for clients.
#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AuthMagicTokenRequest {
    /// The magic token to authenticate with.
    magic_token: String,
}

/// Authenticate and proxy a request using a magic token.
///
/// This endpoint validates the magic token and proxies the request through the
/// tunnel connection associated with the token's client ID. This is typically
/// used for one-time authentication links.
///
/// # Errors
///
/// * Returns [`ErrorUnauthorized`] if the magic token is invalid or expired.
/// * Returns [`DatabaseError`] if database operations fail.
#[route("/auth/magic-token", method = "GET")]
pub async fn auth_get_magic_token_endpoint(
    query: web::Query<AuthMagicTokenRequest>,
    profile: Option<ProfileNameUnverified>,
    req: HttpRequest,
) -> Result<HttpResponse> {
    let token = &query.magic_token;
    let token_hash = &hash_token(token);

    if let Some(magic_token) = select_magic_token(token_hash).await? {
        let request = TunnelHttpRequest {
            request_id: new_request_id(),
            method: Method::Get,
            path: "auth/magic-token".to_string(),
            query: json!({"magicToken": token}),
            query_string: Some(req.query_string().to_string()),
            payload: None,
            body: None,
            headers: None,
            encoding: TunnelEncoding::Binary,
            profile: profile.map(|x| x.0),
        };
        handle_request(&magic_token.client_id, request, &req).await
    } else {
        log::warn!("Unauthorized get magic-token request");
        Err(ErrorUnauthorized("Unauthorized"))
    }
}

/// Register a new magic token for a client.
///
/// Creates a new magic token in the database for the authenticated client.
/// The client must be authenticated via client access token.
///
/// # Errors
///
/// * Returns [`DatabaseError`] if database operations fail.
#[route("/auth/magic-token", method = "POST")]
pub async fn auth_magic_token_endpoint(
    query: web::Query<AuthMagicTokenRequest>,
    client: ClientHeaderAuthorized,
) -> Result<Json<Value>> {
    let token_hash = &hash_token(&query.magic_token);

    insert_magic_token(&client.client_id, token_hash).await?;

    Ok(Json(json!({"success": true})))
}

/// Request parameters for registering a new client.
///
/// Used to create a new client access token for the specified client ID.
#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AuthRegisterClientRequest {
    /// The unique identifier for the client to register.
    client_id: String,
}

/// Register a new client and generate an access token.
///
/// Creates a new client access token for the specified client ID. Requires
/// general authorization via the tunnel access token.
///
/// # Errors
///
/// * Returns [`ErrorConflict`] if the client ID is already registered: every
///   server shares the tunnel access token, so it can't stand for one of them.
/// * Returns [`DatabaseError`] if database operations fail.
#[route("/auth/register-client", method = "POST", method = "HEAD")]
pub async fn auth_register_client_endpoint(
    query: web::Query<AuthRegisterClientRequest>,
    _: GeneralHeaderAuthorized,
) -> Result<Json<Value>> {
    if client_is_registered(&query.client_id).await? {
        log::warn!("Refused to register a client ID that is already registered");
        return Err(ErrorConflict("Client ID is already registered"));
    }

    let token = &new_v4_string();
    let token_hash = &hash_token(token);

    insert_client_access_token(&query.client_id, token_hash).await?;

    Ok(Json(json!({"token": token})))
}

/// Generate a new signature token for a client.
///
/// Creates a temporary signature token (valid for 14 days) for the authenticated
/// client. Signature tokens are used for request signing and short-term access.
///
/// # Errors
///
/// * Returns [`DatabaseError`] if database operations fail.
#[route("/auth/signature-token", method = "POST", method = "HEAD")]
pub async fn auth_signature_token_endpoint(client: ClientHeaderAuthorized) -> Result<Json<Value>> {
    let token = &new_v4_string();
    let token_hash = &hash_token(token);

    insert_signature_token(&client.client_id, token_hash).await?;

    Ok(Json(json!({"token": token})))
}

/// Validate a signature token.
///
/// Checks if the provided signature token is valid. Returns a success response
/// if the token is valid, or an unauthorized error if invalid.
///
/// # Errors
///
/// * Returns [`ErrorUnauthorized`] if the signature token is invalid.
#[route("/auth/validate-signature-token", method = "POST", method = "HEAD")]
pub async fn auth_validate_signature_token_endpoint(_: SignatureAuthorized) -> Result<Json<Value>> {
    Ok(Json(json!({"valid": true})))
}

/// Proxy a request for a media item's stream (`/files/media`) through the tunnel.
///
/// This endpoint validates the signature token and proxies the request to the
/// client's tunnel connection to retrieve the item's bytes.
///
/// # Errors
///
/// * Returns [`ErrorBadRequest`] if the request parameters are invalid.
/// * Returns [`ErrorFailedDependency`] if the client is not connected.
/// * Returns [`ErrorUnauthorized`] if the signature token is invalid.
#[route("/files/media", method = "GET", method = "HEAD", method = "OPTIONS")]
pub async fn media_endpoint(
    body: web::Payload,
    req: HttpRequest,
    profile: Option<ProfileNameUnverified>,
    client: SignatureAuthorized,
) -> Result<HttpResponse> {
    proxy_request(&client.client_id, body, req, profile.map(|x| x.0)).await
}

/// Proxy a request for an artist cover image through the tunnel.
///
/// This endpoint validates the signature token and proxies the request to the
/// client's tunnel connection to retrieve the artist cover image.
///
/// # Errors
///
/// * Returns [`ErrorBadRequest`] if the request parameters are invalid.
/// * Returns [`ErrorFailedDependency`] if the client is not connected.
/// * Returns [`ErrorUnauthorized`] if the signature token is invalid.
#[route("/files/artists/{artist_id}/{size}", method = "GET", method = "HEAD")]
pub async fn artist_cover_endpoint(
    body: web::Payload,
    req: HttpRequest,
    profile: Option<ProfileNameUnverified>,
    client: SignatureAuthorized,
) -> Result<HttpResponse> {
    proxy_request(&client.client_id, body, req, profile.map(|x| x.0)).await
}

/// Proxy a request for an album cover image through the tunnel.
///
/// This endpoint validates the signature token and proxies the request to the
/// client's tunnel connection to retrieve the album cover image.
///
/// # Errors
///
/// * Returns [`ErrorBadRequest`] if the request parameters are invalid.
/// * Returns [`ErrorFailedDependency`] if the client is not connected.
/// * Returns [`ErrorUnauthorized`] if the signature token is invalid.
#[route("/files/albums/{album_id}/{size}", method = "GET", method = "HEAD")]
pub async fn album_cover_endpoint(
    body: web::Payload,
    req: HttpRequest,
    profile: Option<ProfileNameUnverified>,
    client: SignatureAuthorized,
) -> Result<HttpResponse> {
    proxy_request(&client.client_id, body, req, profile.map(|x| x.0)).await
}

/// Proxy any HTTP request through the tunnel connection.
///
/// This is the main tunnel endpoint that accepts any HTTP method and path.
/// It validates the client access token and proxies the request to the
/// client's tunnel connection.
///
/// # Errors
///
/// * Returns [`ErrorBadRequest`] if the request parameters are invalid.
/// * Returns [`ErrorFailedDependency`] if the client is not connected.
/// * Returns [`ErrorUnauthorized`] if the client access token is invalid.
#[route(
    "/{path:.*}",
    method = "GET",
    method = "POST",
    method = "DELETE",
    method = "PUT",
    method = "PATCH",
    method = "HEAD"
)]
pub async fn tunnel_endpoint(
    body: web::Payload,
    req: HttpRequest,
    profile: Option<ProfileNameUnverified>,
    client: ClientHeaderAuthorized,
) -> Result<HttpResponse> {
    proxy_request(&client.client_id, body, req, profile.map(|x| x.0)).await
}

/// The request headers that are passed on. The rest are for the tunnel server,
/// like `Authorization`, or only hold for one connection.
const FORWARDED_REQUEST_HEADERS: [HeaderName; 14] = [
    header::ACCEPT,
    header::ACCEPT_LANGUAGE,
    header::CACHE_CONTROL,
    header::RANGE,
    header::IF_RANGE,
    header::IF_MATCH,
    header::IF_NONE_MATCH,
    header::IF_MODIFIED_SINCE,
    header::IF_UNMODIFIED_SINCE,
    header::CONTENT_TYPE,
    header::CONTENT_ENCODING,
    header::CONTENT_LANGUAGE,
    header::CONTENT_DISPOSITION,
    header::CONTENT_RANGE,
];

/// The response headers that only hold for one connection. `Content-Length`
/// is set from the size of the body instead.
const HOP_BY_HOP_HEADERS: [&str; 9] = [
    "connection",
    "content-length",
    "keep-alive",
    "proxy-authenticate",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// The headers of `req` to pass on. Repeated ones become a list.
///
/// # Errors
///
/// * Returns [`ErrorBadRequest`] if one of them isn't text
fn get_headers_for_request(req: &HttpRequest) -> Result<Option<Value>> {
    let mut headers = BTreeMap::<String, String>::new();

    for name in &FORWARDED_REQUEST_HEADERS {
        let values = req
            .headers()
            .get_all(name)
            .map(|value| value.to_str())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| ErrorBadRequest(format!("Header '{name}' isn't plain text")))?;
        if !values.is_empty() {
            headers.insert(name.to_string(), values.join(", "));
        }
    }

    Ok((!headers.is_empty()).then(|| json!(headers)))
}

/// A random ID for a request.
///
/// Request id 0 marks WebSocket messages in binary tunnel frames, so HTTP
/// requests never use it.
fn new_request_id() -> u64 {
    switchy_random::rng()
        .next_u64()
        .max(moosicbox_tunnel::WS_MESSAGE_REQUEST_ID + 1)
}

/// Passes `req` on to the server `client_id`, which must come from the guard
/// that checked the request's token.
async fn proxy_request(
    client_id: &str,
    body: web::Payload,
    req: HttpRequest,
    profile: Option<String>,
) -> Result<HttpResponse> {
    let method = Method::from_str(&req.method().to_string().to_uppercase()).map_err(|e| {
        ErrorBadRequest(format!(
            "Failed to parse method: '{:?}': {e:?}",
            req.method()
        ))
    })?;
    let query: Vec<_> = QString::from(req.query_string()).into();
    let query: BTreeMap<_, _> = query.into_iter().collect();

    let headers = get_headers_for_request(&req)?;
    let body = body
        .to_bytes_limited(MAX_BODY_SIZE)
        .await
        .map_err(|_| ErrorPayloadTooLarge(format!("The body is over {MAX_BODY_SIZE} bytes")))??;

    let request = TunnelHttpRequest {
        request_id: new_request_id(),
        method,
        path: req.path().strip_prefix('/').unwrap_or_default().to_string(),
        query: json!(query),
        query_string: Some(req.query_string().to_string()),
        payload: None,
        body: (!body.is_empty()).then_some(body),
        headers,
        encoding: TunnelEncoding::Binary,
        profile,
    };
    handle_request(client_id, request, &req).await
}

/// Changes `request` into one that senders of protocol version 1 can read:
/// they only take a JSON body, and set the headers that describe it.
///
/// # Errors
///
/// * Returns [`ErrorBadRequest`] if the body isn't JSON
fn downgrade_request(request: &mut TunnelHttpRequest) -> Result<()> {
    if let Some(body) = request.body.take() {
        request.payload = Some(serde_json::from_slice(&body).map_err(|_| {
            ErrorBadRequest("This server is too old for a body that isn't JSON; update it")
        })?);
    }
    if let Some(Value::Object(headers)) = &mut request.headers {
        headers.retain(|name, _| !name.starts_with("content-"));
    }
    Ok(())
}

/// Sends `request` to the server `client_id`, and passes its answer on.
///
/// However it ends, the server stops working on the request and nothing of it
/// is kept: that hangs on the [`TunnelStream`], which exists from the start.
///
/// # Errors
///
/// * Returns [`ErrorFailedDependency`] if the server isn't connected
/// * Returns [`ErrorBadGateway`] if the server's connection is lost before
///   it answers
/// * Returns [`ErrorGatewayTimeout`] if the server takes too long
/// * Returns [`ErrorServiceUnavailable`] if the tunnel server is shutting down
async fn handle_request(
    client_id: &str,
    mut request: TunnelHttpRequest,
    req: &HttpRequest,
) -> Result<HttpResponse> {
    let shutting_down = |()| ErrorServiceUnavailable("Shutting down");
    let limits = Limits::of(req);
    let request_id = request.request_id;
    debug!(
        "Starting request for request_id={request_id} client_id={client_id} method={} path={} profile={:?}",
        request.method, request.path, request.profile
    );

    let ws_server = WS_SERVER_HANDLE.read().await.clone();
    let ws_server = ws_server.ok_or_else(|| shutting_down(()))?;

    let (headers_tx, headers_rx) = oneshot::channel();
    let (started_tx, started_rx) = oneshot::channel();
    let (tx, rx) = unbounded();
    let held = Arc::new(HeldBytes::new(limits.max_held_bytes));

    let stream = TunnelStream::new(request_id, rx, CancellationToken::new(), {
        let ws_server = ws_server.clone();
        move |request_id, completed| {
            // An error means that the server has shut down.
            let _ = ws_server.send_command(Command::RequestEnd {
                request_id,
                completed,
            });
        }
    });

    ws_server
        .send_command(Command::RequestStart {
            request_id,
            client_id: client_id.to_string(),
            sender: tx,
            held: held.clone(),
            headers_sender: headers_tx,
            started: started_tx,
        })
        .map_err(|_| shutting_down(()))?;

    let Ok(connection) = started_rx.await else {
        return Err(ErrorFailedDependency("Client with ID is not connected"));
    };
    if connection.protocol < 2 {
        downgrade_request(&mut request)?;
    }
    ws_server
        .send_command(Command::Message {
            msg: serde_json::to_string(&TunnelRequest::Http(request))?.into(),
            conn: connection.conn_id,
        })
        .map_err(|_| shutting_down(()))?;

    let headers = match timeout(limits.response_timeout, headers_rx).await {
        Ok(Ok(headers)) => headers,
        Ok(Err(_)) => {
            log::error!("Lost the server for request_id={request_id} client_id={client_id}");
            return Err(ErrorBadGateway("Lost the connection to the server"));
        }
        Err(_) => {
            log::error!("No answer for request_id={request_id} client_id={client_id}");
            return Err(ErrorGatewayTimeout("The server took too long to answer"));
        }
    };

    let body = Body {
        stream,
        held,
        limit: Some(limits.response_timeout),
        timer: None,
    };
    respond(&headers, body, req.method() == HttpMethod::HEAD)
}

/// The response with `headers` and `body`.
fn respond(
    RequestHeaders { status, headers }: &RequestHeaders,
    mut body: Body,
    head: bool,
) -> Result<HttpResponse> {
    let status = StatusCode::from_u16(*status)
        .map_err(|_| ErrorBadGateway(format!("Received invalid status code {status}")))?;
    let mut builder = HttpResponse::build(status);

    let get = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    for (key, value) in headers {
        if !HOP_BY_HOP_HEADERS
            .iter()
            .any(|name| key.eq_ignore_ascii_case(name))
        {
            builder.insert_header((key.as_str(), value.as_str()));
        }
    }

    if status == StatusCode::NO_CONTENT || status == StatusCode::NOT_MODIFIED {
        return Ok(builder.finish());
    }

    // Events may be far apart, so the time between them says nothing.
    if get("content-type").is_some_and(|value| value.starts_with("text/event-stream")) {
        body.limit = None;
    }

    // With the length known, a client can tell a response that was cut off
    // even if it speaks HTTP/1.0.
    match get("content-length").and_then(|length| length.trim().parse::<u64>().ok()) {
        Some(length) if length > 0 || head => Ok(builder.body(SizedStream::new(length, body))),
        _ => Ok(builder.streaming(body)),
    }
}

/// A response body that fails when nothing comes for too long.
struct Body {
    stream: TunnelStream,
    /// What came in and wasn't taken from `stream` yet.
    held: Arc<HeldBytes>,
    /// How long that may take.
    limit: Option<Duration>,
    /// Runs while the next part of the body is waited for.
    timer: Option<Pin<Box<Sleep>>>,
}

impl Stream for Body {
    type Item = Result<Bytes, TunnelStreamError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        if let Poll::Ready(next) = Pin::new(&mut this.stream).poll_next(cx) {
            this.timer = None;
            if let Some(Ok(bytes)) = &next {
                this.held.remove(bytes.len());
            }
            return Poll::Ready(next);
        }
        let Some(limit) = this.limit else {
            return Poll::Pending;
        };
        this.timer
            .get_or_insert_with(|| Box::pin(sleep(limit)))
            .as_mut()
            .poll(cx)
            .map(|()| Some(Err(TunnelStreamError::TimedOut)))
    }
}
