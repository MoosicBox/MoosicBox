//! WebSocket API endpoint for establishing tunnel connections.
//!
//! This module provides the HTTP endpoint that upgrades connections to WebSocket
//! for persistent tunnel communication. It handles the initial handshake and
//! delegates to the handler module for the connection lifecycle.

use crate::WS_SERVER_HANDLE;
use crate::auth::WebSocketAuthorized;
use crate::limits::Limits;
use crate::ws::{
    ConnectionRole,
    handler::{self, LastSeen},
};
use actix_web::HttpResponse;
use actix_web::error::{ErrorServiceUnavailable, ErrorUnauthorized};
use actix_web::{
    FromRequest as _, Result, get,
    http::header::{HeaderName, HeaderValue},
    web::{self},
};
use moosicbox_profiles::api::ProfileNameUnverified;
use moosicbox_tunnel::{PROTOCOL_HEADER, PROTOCOL_VERSION};
use serde::Deserialize;

/// WebSocket connection request parameters.
///
/// This struct contains the query parameters for establishing a WebSocket connection.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ConnectRequest {
    /// Whether this connection is acting as a sender (true) or receiver (false).
    /// Defaults to false if not specified.
    sender: Option<bool>,
    /// Whether a sender wants to be told how many clients are connected for
    /// it. Defaults to false, since older senders can't read those messages.
    client_counts: Option<bool>,
}

/// Whether a server must show its access token to connect, from
/// `REQUIRE_SENDER_ACCESS_TOKEN` (off unless it's `true` or `1`).
///
/// Servers from before they sent it only show a signature token, so turning
/// this on turns those away.
fn require_sender_access_token() -> bool {
    switchy_env::var("REQUIRE_SENDER_ACCESS_TOKEN")
        .is_ok_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "true" | "1"))
}

const fn may_connect(role: ConnectionRole, has_access_token: bool, required: bool) -> bool {
    has_access_token || !required || !role.is_sender()
}

impl ConnectRequest {
    fn role(&self, protocol: u32) -> ConnectionRole {
        if self.sender.unwrap_or(false) {
            ConnectionRole::Sender {
                client_counts: self.client_counts.unwrap_or(false),
                protocol,
            }
        } else {
            ConnectionRole::Client
        }
    }
}

/// WebSocket endpoint for establishing tunnel connections.
///
/// This endpoint upgrades an HTTP connection to WebSocket and establishes a
/// persistent tunnel connection for the client. The connection can act as either
/// a sender (responding to HTTP requests) or a client (initiating WebSocket requests).
///
/// # Errors
///
/// * Returns an error if the WebSocket handshake fails
/// * Returns [`ErrorUnauthorized`] if the token is invalid, or if a sender only
///   has a signature token and `REQUIRE_SENDER_ACCESS_TOKEN` is on
#[get("/ws")]
#[allow(clippy::similar_names, clippy::future_not_send)]
pub async fn websocket(
    req: actix_web::HttpRequest,
    stream: web::Payload,
    query: web::Query<ConnectRequest>,
    profile: Option<ProfileNameUnverified>,
    client: WebSocketAuthorized,
) -> Result<HttpResponse, actix_web::Error> {
    let protocol = moosicbox_tunnel::protocol_version(
        req.headers()
            .get(PROTOCOL_HEADER)
            .and_then(|version| version.to_str().ok()),
    );
    let role = query.role(protocol);
    if !may_connect(role, client.has_access_token, require_sender_access_token()) {
        log::warn!("Refused a sender without its access token");
        return Err(ErrorUnauthorized("Unauthorized"));
    }
    if role.is_sender() && !client.has_access_token {
        log::warn!(
            "Sender client_id={} connected without its access token; update that server",
            client.client_id
        );
    }

    let Some(ws_server) = WS_SERVER_HANDLE.read().await.clone() else {
        return Err(ErrorServiceUnavailable("Shutting down"));
    };
    let last_seen = LastSeen::now();
    let mut stream = last_seen.watch(stream);
    let stream = web::Payload::from_request(&req, &mut stream).await?;
    let (mut res, session, msg_stream) = actix_ws::handle(&req, stream)?;
    res.headers_mut().insert(
        HeaderName::from_static(PROTOCOL_HEADER),
        HeaderValue::from(PROTOCOL_VERSION),
    );

    // spawn websocket handler (and don't await it) so that the response is returned immediately
    switchy_async::runtime::Handle::current().spawn_local_with_name(
        "tunnel_server_websocket",
        handler::handle_ws(
            ws_server,
            session,
            msg_stream,
            client.client_id,
            role,
            profile.map(|x| x.0),
            last_seen,
            Limits::of(&req),
        ),
    );

    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_senders_can_be_made_to_show_their_access_token() {
        let sender = ConnectionRole::Sender {
            client_counts: true,
            protocol: 2,
        };

        assert!(!may_connect(sender, false, true));
        assert!(may_connect(sender, true, true));
        assert!(may_connect(sender, false, false));
        assert!(may_connect(ConnectionRole::Client, false, true));
    }
}
