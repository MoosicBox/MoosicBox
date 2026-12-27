//! Authentication and authorization for `MoosicBox` applications.
//!
//! This crate provides client authentication using access tokens and magic tokens for secure,
//! temporary credential exchange. It supports client registration, token management, and
//! request authorization guards for Actix-web applications.
//!
//! # Features
//!
//! * Device sign-in ([`device`]): pairing new devices with a short code
//!   (RFC 8628), short-lived PASETO access tokens, rotating refresh tokens
//!   with reuse detection, and signing devices out
//! * [`DeviceAuthMiddleware`], which checks every request's credentials and
//!   turns away unsigned requests on a server that requires sign-in, and
//!   those that a device doesn't have the rights for
//! * Client ID and access token generation and storage
//! * Magic token creation and exchange for temporary authentication
//! * Actix-web request guards for authorization
//! * Optional tunnel integration for distributed authentication
//! * `OpenAPI` documentation support
//!
//! # Main Entry Points
//!
//! * [`get_client_id_and_access_token`] - Obtain or create client credentials
//! * [`fetch_signature_token`] - Get a signature token from the auth server
//! * [`NonTunnelRequestAuthorized`] - Request guard to block tunnel requests
//! * [`api::bind_services`] - Register authentication API endpoints (requires `api` feature)
//!
//! # Example
//!
//! ```rust,no_run
//! # use moosicbox_auth::{get_client_id_and_access_token, fetch_signature_token};
//! # use switchy_database::config::ConfigDatabase;
//! # async fn example(db: &ConfigDatabase) -> Result<(), Box<dyn std::error::Error>> {
//! // Get or create client credentials
//! let (client_id, access_token) = get_client_id_and_access_token(
//!     db,
//!     "https://api.example.com"
//! ).await?;
//!
//! // Fetch a signature token for signing requests
//! let signature_token = fetch_signature_token(
//!     "https://api.example.com",
//!     &client_id,
//!     &access_token
//! ).await?;
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

#[cfg(feature = "api")]
pub mod api;

mod db;
pub mod device;
pub mod middleware;

use std::{sync::LazyLock, time::Duration};

use actix_web::{FromRequest, HttpRequest, dev::Payload, error::ErrorUnauthorized, http};
use futures::future::{Ready, err, ok};
use moosicbox_auth_models::DeviceRights;
use moosicbox_json_utils::{ParseError, database::DatabaseFetchError, serde_json::ToValue};
use serde_json::Value;
use subtle::ConstantTimeEq as _;
use switchy_database::config::ConfigDatabase;
use switchy_uuid::new_v4_string;
use thiserror::Error;

use crate::db::{create_client_access_token, get_client_access_token};

pub use db::adopt_client_access_tokens;

pub use device::{
    DeviceAuth, DeviceAuthError, DeviceChangeError, Grant, PairingError, PairingOrigin, Principal,
    TokenError,
};
pub use middleware::{DeviceAuthMiddleware, SignedIn, SignedInOrBuiltIn};

/// The header a server's own requests to itself carry, such as its tunnel
/// passing on requests the tunnel server already checked.
///
/// Its value is [`internal_auth_secret`]. Without [`INTERNAL_RIGHTS_HEADER`]
/// they may only do what listen-only devices may: [`internal_headers`] makes
/// both.
pub const INTERNAL_AUTH_HEADER: &str = "moosicbox-internal-auth";

/// The header a server's own requests to itself say with what they may do.
///
/// Its value is the name of the [`DeviceRights`]: the server's tunnel says what the client that it
/// passes a request on for may. It only counts beside [`INTERNAL_AUTH_HEADER`].
pub const INTERNAL_RIGHTS_HEADER: &str = "moosicbox-internal-rights";

/// 256 random bits made when the server starts, which never leave its
/// process. `None` where the operating system's random number source isn't
/// available (such as a simulation build), so nothing matches it.
static INTERNAL_AUTH_SECRET: LazyLock<Option<String>> = LazyLock::new(|| {
    let mut bytes = [0_u8; 32];
    switchy_random::os_fill_bytes(&mut bytes)
        .inspect_err(|e| log::warn!("No internal auth secret: {e}"))
        .ok()?;
    Some(hex::encode(bytes))
});

/// The value for the [`INTERNAL_AUTH_HEADER`] header on the server's requests
/// to itself. Never send it anywhere else.
#[must_use]
pub fn internal_auth_secret() -> Option<&'static str> {
    INTERNAL_AUTH_SECRET.as_deref()
}

/// The headers for the server's requests to itself that may do what `rights`
/// say. Never send them anywhere else.
///
/// `None` where there is no [`internal_auth_secret`].
#[must_use]
pub fn internal_headers(rights: DeviceRights) -> Option<[(&'static str, &'static str); 2]> {
    Some([
        (INTERNAL_AUTH_HEADER, internal_auth_secret()?),
        (INTERNAL_RIGHTS_HEADER, rights.as_str()),
    ])
}

/// Whether `value` is this process's [`internal_auth_secret`], compared in
/// constant time.
#[must_use]
pub fn is_internal_auth_secret(value: &str) -> bool {
    internal_auth_secret()
        .is_some_and(|secret| bool::from(value.as_bytes().ct_eq(secret.as_bytes())))
}

/// Authentication errors that can occur during auth operations.
#[derive(Debug, Error)]
pub enum AuthError {
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Failed to parse data.
    #[error(transparent)]
    Parse(#[from] ParseError),
    /// HTTP request failed.
    #[error(transparent)]
    Http(#[from] switchy_http::Error),
    /// The file named by `TUNNEL_CA_FILE` can't be read.
    #[error(transparent)]
    CaFile(#[from] std::io::Error),
    /// Client registration failed.
    #[error("Failed to register client")]
    RegisterClient,
    /// Request was unauthorized.
    #[error("Unauthorized")]
    Unauthorized,
    /// `TUNNEL_ACCESS_TOKEN` isn't set, so this server can't register with
    /// the tunnel server.
    #[error("TUNNEL_ACCESS_TOKEN is not set")]
    MissingTunnelAccessToken,
}

/// How long the tunnel server gets to answer.
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(30);

/// The certificate authorities to trust for the tunnel server on top of the
/// operating system's, from the PEM file that `TUNNEL_CA_FILE` names, if any.
///
/// # Errors
///
/// * If the file can't be read
pub fn tunnel_ca_certificates() -> std::io::Result<Option<Vec<u8>>> {
    let Some(path) = switchy_env::var("TUNNEL_CA_FILE")
        .ok()
        .filter(|path| !path.trim().is_empty())
    else {
        return Ok(None);
    };
    std::fs::read(&path)
        .map(Some)
        .map_err(|e| std::io::Error::new(e.kind(), format!("Can't read {path}: {e}")))
}

/// A client for requests to the tunnel server.
fn tunnel_http_client() -> Result<switchy_http::Client, AuthError> {
    let mut builder = switchy_http::Client::builder().timeout(TUNNEL_TIMEOUT);
    if let Some(pem) = tunnel_ca_certificates()? {
        builder = builder.root_certificates(&pem);
    }
    Ok(builder.build()?)
}

/// Sends a magic token to the tunnel server for synchronization.
///
/// Registers the magic token with the tunnel server so it can be used
/// across distributed authentication endpoints.
///
/// # Errors
///
/// * HTTP request to the tunnel server fails
/// * Response parsing fails
#[cfg(feature = "api")]
async fn tunnel_magic_token(
    tunnel_host: &str,
    client_id: &str,
    access_token: &str,
    magic_token: &str,
) -> Result<bool, AuthError> {
    let url =
        format!("{tunnel_host}/auth/magic-token?clientId={client_id}&magicToken={magic_token}");
    let value: Value = tunnel_http_client()?
        .post(&url)
        .header(switchy_http::Header::Authorization.as_ref(), access_token)
        .send()
        .await?
        .json()
        .await?;

    Ok(value
        .get("success")
        .is_some_and(|success| success.as_bool().unwrap_or(false)))
}

/// Creates a new magic token, which signs one device in.
///
/// With a tunnel server, the token is registered there too, so it can also be
/// used through the tunnel.
///
/// The caller makes sure that whoever gets the token may sign a device in, such
/// as by having access to `db`.
///
/// # Errors
///
/// * Database operations fail
/// * Tunnel synchronization fails
#[cfg(feature = "api")]
pub async fn create_magic_token(
    db: &ConfigDatabase,
    tunnel_host: Option<&str>,
) -> Result<String, AuthError> {
    let magic_token = new_v4_string();

    if let Some(tunnel_host) = tunnel_host
        && let Some((client_id, access_token)) =
            get_client_access_token(db, Some(tunnel_host)).await?
    {
        tunnel_magic_token(tunnel_host, &client_id, &access_token, &magic_token).await?;
    }
    crate::db::save_magic_token(db, &magic_token).await?;

    Ok(magic_token)
}

/// Generates a new client ID.
///
/// Creates a UUID v4 string to uniquely identify a client.
#[must_use]
fn create_client_id() -> String {
    new_v4_string()
}

/// Gets or creates a client ID and access token for authentication.
///
/// If credentials for `host` already exist in the database, they are returned.
/// Otherwise, a new client ID is created and registered with the host.
/// Credentials for another host are never used, since whoever runs `host` gets
/// to see them.
///
/// # Errors
///
/// * Database fetch operations fail
/// * Client registration with the host fails
/// * HTTP requests to the host fail
/// * Response parsing fails
/// * [`AuthError::MissingTunnelAccessToken`] if it has to register and
///   `TUNNEL_ACCESS_TOKEN` is not set
pub async fn get_client_id_and_access_token(
    db: &ConfigDatabase,
    host: &str,
) -> Result<(String, String), AuthError> {
    if let Ok(Some((client_id, token))) = get_client_access_token(db, Some(host)).await {
        Ok((client_id, token))
    } else {
        let client_id = create_client_id();

        let token = register_client(host, &client_id)
            .await?
            .ok_or(AuthError::RegisterClient)?;

        create_client_access_token(db, host, &client_id, &token).await?;

        Ok((client_id, token))
    }
}

/// Registers a new client with the authentication host.
///
/// Sends a registration request to the host with the provided client ID
/// and returns the access token if successful.
///
/// # Errors
///
/// * HTTP request to the host fails
/// * Response parsing fails
/// * [`AuthError::MissingTunnelAccessToken`] if `TUNNEL_ACCESS_TOKEN` is not
///   set
async fn register_client(host: &str, client_id: &str) -> Result<Option<String>, AuthError> {
    let access_token =
        switchy_env::var("TUNNEL_ACCESS_TOKEN").map_err(|_| AuthError::MissingTunnelAccessToken)?;
    let url = format!("{host}/auth/register-client?clientId={client_id}");

    Ok(tunnel_http_client()?
        .post(&url)
        .header(switchy_http::Header::Authorization.as_ref(), &access_token)
        .send()
        .await?
        .json::<Value>()
        .await?
        .to_value("token")?)
}

/// Actix-web request guard that ensures requests are not from the `MoosicBox` tunnel.
///
/// This guard checks the User-Agent header and rejects requests from `MOOSICBOX_TUNNEL`,
/// allowing only non-tunnel requests to proceed.
pub struct NonTunnelRequestAuthorized;

impl FromRequest for NonTunnelRequestAuthorized {
    type Error = actix_web::Error;
    type Future = Ready<Result<Self, actix_web::Error>>;

    fn from_request(req: &HttpRequest, _: &mut Payload) -> Self::Future {
        if is_authorized(req) {
            ok(Self)
        } else {
            log::warn!(
                "Unauthorized NonTunnelRequestAuthorized request to '{}'",
                req.path()
            );
            err(ErrorUnauthorized("Unauthorized"))
        }
    }
}

/// Checks if a request is authorized (not from the `MoosicBox` tunnel).
///
/// Returns `true` if the request does not have a User-Agent header or if
/// the User-Agent is not `"MOOSICBOX_TUNNEL"`.
#[must_use]
fn is_authorized(req: &HttpRequest) -> bool {
    if let Some(user_agent) = req.headers().get(http::header::USER_AGENT)
        && let Ok(user_agent) = user_agent.to_str()
    {
        return user_agent != "MOOSICBOX_TUNNEL";
    }

    true
}

/// Fetches a signature token from the authentication host.
///
/// # Errors
///
/// * If the request is unauthorized
/// * If there was a generic http request error
/// * If there was an error parsing the json response
pub async fn fetch_signature_token(
    host: &str,
    client_id: &str,
    access_token: &str,
) -> Result<Option<String>, AuthError> {
    let url = format!("{host}/auth/signature-token?clientId={client_id}");

    log::debug!("Fetching signature token for client_id={client_id}");
    let response = tunnel_http_client()?
        .post(&url)
        .header(switchy_http::Header::Authorization.as_ref(), access_token)
        .send()
        .await?;

    if response.status() == switchy_http::models::StatusCode::Unauthorized {
        return Err(AuthError::Unauthorized);
    }

    Ok(response.json::<Value>().await?.to_value("token")?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::test::TestRequest;

    #[test_log::test]
    fn test_is_authorized_without_user_agent() {
        let req = TestRequest::default().to_http_request();
        assert!(is_authorized(&req));
    }

    #[test_log::test]
    fn test_is_authorized_with_regular_user_agent() {
        let req = TestRequest::default()
            .insert_header(("User-Agent", "Mozilla/5.0"))
            .to_http_request();
        assert!(is_authorized(&req));
    }

    #[test_log::test]
    fn test_is_authorized_with_tunnel_user_agent() {
        let req = TestRequest::default()
            .insert_header(("User-Agent", "MOOSICBOX_TUNNEL"))
            .to_http_request();
        assert!(!is_authorized(&req));
    }

    #[test_log::test]
    fn test_is_authorized_with_empty_user_agent() {
        let req = TestRequest::default()
            .insert_header(("User-Agent", ""))
            .to_http_request();
        assert!(is_authorized(&req));
    }

    #[test_log::test]
    fn test_is_authorized_with_case_sensitive_tunnel() {
        // Test that the check is case-sensitive
        let req = TestRequest::default()
            .insert_header(("User-Agent", "moosicbox_tunnel"))
            .to_http_request();
        assert!(is_authorized(&req));
    }

    #[test_log::test]
    fn test_is_authorized_with_partial_match() {
        // Test that partial matches don't trigger unauthorized
        let req = TestRequest::default()
            .insert_header(("User-Agent", "MOOSICBOX_TUNNEL_PROXY"))
            .to_http_request();
        assert!(is_authorized(&req));
    }

    #[test_log::test]
    fn test_is_authorized_with_non_utf8_user_agent() {
        // Test that non-UTF8 User-Agent headers are treated as authorized
        // (the code returns true when to_str() fails)
        let req = TestRequest::default()
            .insert_header((
                actix_web::http::header::USER_AGENT,
                actix_web::http::header::HeaderValue::from_bytes(&[0x80, 0x81, 0x82]).unwrap(),
            ))
            .to_http_request();
        assert!(is_authorized(&req));
    }

    #[test_log::test]
    fn test_is_authorized_with_prefix_only() {
        // Test that a prefix of the blocked User-Agent is authorized
        let req = TestRequest::default()
            .insert_header(("User-Agent", "MOOSICBOX_TUNNE"))
            .to_http_request();
        assert!(is_authorized(&req));
    }

    #[test_log::test]
    fn test_non_tunnel_request_authorized_blocks_tunnel() {
        let req = TestRequest::default()
            .insert_header(("User-Agent", "MOOSICBOX_TUNNEL"))
            .to_http_request();

        let mut payload = Payload::None;
        let result = NonTunnelRequestAuthorized::from_request(&req, &mut payload).into_inner();

        assert!(result.is_err());
        if let Err(e) = result {
            assert_eq!(e.to_string(), "Unauthorized");
        }
    }

    #[test_log::test]
    fn test_non_tunnel_request_authorized_allows_regular_requests() {
        let req = TestRequest::default()
            .insert_header(("User-Agent", "Mozilla/5.0"))
            .to_http_request();

        let mut payload = Payload::None;
        let result = NonTunnelRequestAuthorized::from_request(&req, &mut payload).into_inner();

        assert!(result.is_ok());
    }

    #[test_log::test]
    fn test_non_tunnel_request_authorized_allows_no_user_agent() {
        let req = TestRequest::default().to_http_request();

        let mut payload = Payload::None;
        let result = NonTunnelRequestAuthorized::from_request(&req, &mut payload).into_inner();

        assert!(result.is_ok());
    }

    #[test_log::test]
    fn test_create_client_id_returns_valid_uuid() {
        let client_id = create_client_id();
        // UUID v4 format: xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx
        assert_eq!(client_id.len(), 36);
        assert_eq!(client_id.chars().filter(|&c| c == '-').count(), 4);
    }

    #[test_log::test]
    fn test_create_client_id_generates_unique_ids() {
        let id1 = create_client_id();
        let id2 = create_client_id();
        assert_ne!(id1, id2);
    }
}
