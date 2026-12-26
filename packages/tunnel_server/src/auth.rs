//! Authentication and authorization for tunnel server API endpoints.
//!
//! This module provides request guards that validate different types of authentication:
//! client access tokens, signature tokens (temporary), and the general tunnel access token.
//! It also provides a token hashing utility for secure token comparison.

use std::pin::Pin;

use actix_web::dev::Payload;
use actix_web::error::{ErrorBadRequest, ErrorUnauthorized};
use actix_web::http::header::HeaderValue;
use actix_web::{FromRequest, HttpRequest, http};
use futures_util::Future;
use futures_util::future::{Ready, err, ok};
use qstring::QString;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::db::{DatabaseError, valid_client_access_token, valid_signature_token};

static TUNNEL_ACCESS_TOKEN: &str = std::env!("TUNNEL_ACCESS_TOKEN");

/// Request guard that validates general authorization via the access token header.
///
/// This guard checks the `Authorization` header against the tunnel access token
/// configured via the `TUNNEL_ACCESS_TOKEN` environment variable. It is used for
/// administrative endpoints that require elevated permissions.
pub struct GeneralHeaderAuthorized;

impl FromRequest for GeneralHeaderAuthorized {
    type Error = actix_web::Error;
    type Future = Ready<Result<Self, actix_web::Error>>;

    fn from_request(req: &HttpRequest, _: &mut Payload) -> Self::Future {
        log::trace!("GeneralHeaderAuthorized from_request {}", req.path());
        if is_authorized(req) {
            ok(Self)
        } else {
            log::warn!(
                "Unauthorized GeneralHeaderAuthorized request to '{}'",
                req.path()
            );
            err(ErrorUnauthorized("Unauthorized"))
        }
    }
}

fn is_authorized(req: &HttpRequest) -> bool {
    req.headers()
        .get(http::header::AUTHORIZATION)
        .and_then(token_from_header)
        // Use constant-time comparison to prevent timing attacks
        .is_some_and(|token| {
            token
                .as_bytes()
                .ct_eq(TUNNEL_ACCESS_TOKEN.as_bytes())
                .into()
        })
}

/// The token in an `Authorization` header: `Bearer <token>`, or the token
/// alone, which is how `MoosicBox` servers and players send it.
fn token_from_header(header: &HeaderValue) -> Option<&str> {
    let header = header.to_str().ok()?.trim();
    let token = match header.split_once(' ') {
        Some((scheme, token)) if scheme.eq_ignore_ascii_case("bearer") => token.trim_start(),
        Some(_) => return None,
        None => header,
    };
    (!token.is_empty()).then_some(token)
}

/// The one client ID `query_string` names, if any. Its key matches whatever
/// its case.
///
/// Everything a request does must be for this client ID, the one its token
/// was checked for, so handlers take it from their guard and never read it
/// from the query themselves.
///
/// # Errors
///
/// * Returns [`ErrorBadRequest`] if the query names more than one, since then
///   it isn't clear which server the request is for
fn client_id_from_query(query_string: &str) -> Result<Option<String>, actix_web::Error> {
    let query: Vec<_> = QString::from(query_string).into();
    let mut client_ids = query
        .into_iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case("clientId"))
        .map(|(_, value)| value);

    let client_id = client_ids.next();
    if client_ids.next().is_some() {
        return Err(ErrorBadRequest("More than one clientId"));
    }
    Ok(client_id)
}

/// Request guard that validates client authorization via client access tokens.
///
/// This guard verifies that the request includes a valid client ID in the query
/// parameters and a matching client access token in the `Authorization` header.
/// It queries the database to validate the token against the stored hash.
pub struct ClientHeaderAuthorized {
    /// The client ID the token was checked for.
    pub client_id: String,
}

impl FromRequest for ClientHeaderAuthorized {
    type Error = actix_web::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self, actix_web::Error>>>>;

    fn from_request(req: &HttpRequest, _: &mut Payload) -> Self::Future {
        log::trace!("ClientHeaderAuthorized from_request {}", req.path());
        let path = req.path().to_owned();
        let query_string = req.query_string().to_owned();
        let auth_header = req.headers().get(http::header::AUTHORIZATION).cloned();
        Box::pin(async move {
            match client_is_authorized(client_id_from_query(&query_string)?, auth_header).await {
                Ok(Some(client_id)) => return Ok(Self { client_id }),
                Ok(None) => log::warn!("Unauthorized ClientHeaderAuthorized request to '{path}'"),
                Err(err) => log::error!("ClientHeaderAuthorized Database error: {err:?}"),
            }

            Err(ErrorUnauthorized("Unauthorized"))
        })
    }
}

/// Returns `client_id` if `auth_header` holds an access token for it.
async fn client_is_authorized(
    client_id: Option<String>,
    auth_header: Option<HeaderValue>,
) -> Result<Option<String>, DatabaseError> {
    let Some(client_id) = client_id else {
        log::debug!("UNAUTHORIZED: No client_id in query params");
        return Ok(None);
    };
    let Some(token) = auth_header.as_ref().and_then(token_from_header) else {
        log::debug!("UNAUTHORIZED: No token in the auth header");
        return Ok(None);
    };

    let valid = valid_client_access_token(&client_id, &hash_token(token)).await?;
    Ok(valid.then_some(client_id))
}

/// Request guard that validates signature token authorization.
///
/// This guard verifies that the request includes a valid client ID and signature
/// token in the query parameters. Signature tokens are temporary tokens used for
/// request signing and are validated against the database.
pub struct SignatureAuthorized {
    /// The client ID the token was checked for.
    pub client_id: String,
}

impl FromRequest for SignatureAuthorized {
    type Error = actix_web::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self, actix_web::Error>>>>;

    fn from_request(req: &HttpRequest, _: &mut Payload) -> Self::Future {
        log::trace!("SignatureAuthorized from_request {}", req.path());
        let path = req.path().to_owned();
        let query_string = req.query_string().to_owned();
        Box::pin(async move {
            match is_signature_authorized(client_id_from_query(&query_string)?, &query_string).await
            {
                Ok(Some(client_id)) => Ok(Self { client_id }),
                Ok(None) => {
                    log::warn!("Unauthorized SignatureAuthorized request to '{path}'");
                    Err(ErrorUnauthorized("Unauthorized"))
                }
                Err(error) => {
                    log::error!(
                        "Unauthorized SignatureAuthorized request to '{path}', error: {error:?}"
                    );
                    Err(ErrorUnauthorized("Unauthorized"))
                }
            }
        })
    }
}

/// Returns `client_id` if `query_string` holds a signature token for it.
async fn is_signature_authorized(
    client_id: Option<String>,
    query_string: &str,
) -> Result<Option<String>, DatabaseError> {
    let query: Vec<_> = QString::from(query_string).into();
    let signature = query
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("signature"))
        .map(|(_, value)| value);

    if let (Some(client_id), Some(token)) = (client_id, signature)
        && valid_signature_token(&client_id, &hash_token(token)).await?
    {
        return Ok(Some(client_id));
    }

    Ok(None)
}

/// Request guard for `WebSocket` connections, which can sign in with a client
/// access token in the `Authorization` header or with a signature token.
pub struct WebSocketAuthorized {
    /// The client ID the token was checked for.
    pub client_id: String,
    /// Whether the request holds the client's access token, and not only a
    /// signature token, which is part of every media URL.
    pub has_access_token: bool,
}

impl FromRequest for WebSocketAuthorized {
    type Error = actix_web::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self, actix_web::Error>>>>;

    fn from_request(req: &HttpRequest, payload: &mut Payload) -> Self::Future {
        if req.headers().contains_key(http::header::AUTHORIZATION) {
            let authorized = ClientHeaderAuthorized::from_request(req, payload);
            return Box::pin(async move {
                Ok(Self {
                    client_id: authorized.await?.client_id,
                    has_access_token: true,
                })
            });
        }

        let authorized = SignatureAuthorized::from_request(req, payload);
        Box::pin(async move {
            Ok(Self {
                client_id: authorized.await?.client_id,
                has_access_token: false,
            })
        })
    }
}

/// Hash a token using SHA-256 and return the hexadecimal representation.
#[must_use]
pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}
