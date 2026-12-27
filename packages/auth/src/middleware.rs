//! Actix-web middleware that works out who each request is from and, on a
//! server that requires sign-in, turns away the ones that aren't signed in.
//!
//! Requests can sign in with:
//!
//! * `Authorization: Bearer <token>` (or the token alone), or an
//!   `authorization` query parameter for requests that can't set headers,
//!   such as images and `WebSocket`s. The token can be a device's access token,
//!   the server's static token, or its access token for the tunnel.
//! * The [`crate::INTERNAL_AUTH_HEADER`] header, for the server's requests to
//!   itself.
//!
//! A `GET` or `HEAD` request for a signed media address
//! ([`DeviceAuth::sign_media_url`]) is let through without signing in.
//!
//! The answer is a [`Principal`] in the request's extensions, which handlers
//! read with [`SignedIn`] (signed in only) or [`Principal`] itself.
//!
//! Credentials only ever travel in headers or the URL, never in cookies, so
//! a page on another site can't make a browser send them: there's no
//! cross-site request forgery to defend against.

use std::{
    collections::BTreeSet,
    future::{Ready, ready},
    rc::Rc,
    sync::Arc,
};

use actix_web::{
    FromRequest, HttpMessage as _, HttpRequest, HttpResponse,
    dev::{Payload, Service, ServiceRequest, ServiceResponse, Transform, forward_ready},
    error::{ErrorInternalServerError, InternalError},
    http::{self, Method},
    web::Data,
};
use futures::future::LocalBoxFuture;

use crate::device::{DeviceAuth, Principal};

/// Middleware factory for device sign-in. See the [module docs](self).
///
/// `/health`, `/favicon.ico`, `OPTIONS` requests, pairing (`POST
/// /auth/device/code`), tokens (`POST /auth/token`) and exchanging a magic
/// link (`GET /auth/magic-token`) never need sign-in; more can be added with
/// [`with_public_path`](Self::with_public_path) and
/// [`with_public_prefix`](Self::with_public_prefix).
#[derive(Clone)]
pub struct DeviceAuthMiddleware {
    auth: DeviceAuth,
    public: Arc<BTreeSet<(Option<String>, String)>>,
    public_prefixes: Arc<BTreeSet<String>>,
}

impl DeviceAuthMiddleware {
    /// Creates the middleware for `auth`.
    #[must_use]
    pub fn new(auth: DeviceAuth) -> Self {
        let public = [
            (None, "/health"),
            (None, "/favicon.ico"),
            (Some(Method::POST), "/auth/device/code"),
            (Some(Method::POST), "/auth/token"),
            (Some(Method::GET), "/auth/magic-token"),
        ]
        .into_iter()
        .map(|(method, path)| (method.map(|m| m.to_string()), path.to_string()))
        .collect();
        Self {
            auth,
            public: Arc::new(public),
            public_prefixes: Arc::default(),
        }
    }

    /// Lets requests to `path` through without sign-in: requests with
    /// `method`, or any method when it's `None`.
    #[must_use]
    pub fn with_public_path(mut self, method: Option<Method>, path: impl Into<String>) -> Self {
        Arc::make_mut(&mut self.public).insert((method.map(|m| m.to_string()), path.into()));
        self
    }

    /// Lets `GET` and `HEAD` requests to paths that start with `prefix`
    /// through without sign-in.
    #[must_use]
    pub fn with_public_prefix(mut self, prefix: impl Into<String>) -> Self {
        Arc::make_mut(&mut self.public_prefixes).insert(prefix.into());
        self
    }

    fn is_public(&self, method: &Method, path: &str) -> bool {
        *method == Method::OPTIONS
            || self.public.contains(&(None, path.to_string()))
            || self
                .public
                .contains(&(Some(method.to_string()), path.to_string()))
            || (matches!(*method, Method::GET | Method::HEAD)
                && self
                    .public_prefixes
                    .iter()
                    .any(|prefix| path.starts_with(prefix)))
    }
}

impl<S, B> Transform<S, ServiceRequest> for DeviceAuthMiddleware
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = actix_web::Error> + 'static,
    S::Future: 'static,
    B: 'static,
{
    type Response = ServiceResponse<B>;
    type Error = actix_web::Error;
    type InitError = ();
    type Transform = DeviceAuthService<S>;
    type Future = Ready<Result<Self::Transform, Self::InitError>>;

    fn new_transform(&self, service: S) -> Self::Future {
        ready(Ok(DeviceAuthService {
            service: Rc::new(service),
            config: self.clone(),
        }))
    }
}

/// The service [`DeviceAuthMiddleware`] wraps around the app.
pub struct DeviceAuthService<S> {
    service: Rc<S>,
    config: DeviceAuthMiddleware,
}

impl<S, B> Service<ServiceRequest> for DeviceAuthService<S>
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = actix_web::Error> + 'static,
    S::Future: 'static,
    B: 'static,
{
    type Response = ServiceResponse<B>;
    type Error = actix_web::Error;
    type Future = LocalBoxFuture<'static, Result<Self::Response, Self::Error>>;

    forward_ready!(service);

    fn call(&self, req: ServiceRequest) -> Self::Future {
        let service = self.service.clone();
        let auth = self.config.auth.clone();
        let public = self.config.is_public(req.method(), req.path());
        let token = bearer_token(req.request());
        let internal = req
            .headers()
            .get(crate::INTERNAL_AUTH_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(ToString::to_string);

        Box::pin(async move {
            let principal = auth
                .authenticate(token.as_deref(), internal.as_deref())
                .await
                .map_err(|e| {
                    log::error!("Failed to check sign-in: {e:?}");
                    ErrorInternalServerError("Failed to check sign-in")
                })?;

            let principal = match principal {
                Some(principal) => principal,
                None if public || !auth.require_sign_in() || is_signed_media(&auth, &req) => {
                    Principal::Anonymous
                }
                None => {
                    log::warn!("Unauthorized {} request to '{}'", req.method(), req.path());
                    return Err(unauthorized());
                }
            };

            req.extensions_mut().insert(principal);
            service.call(req).await
        })
    }
}

/// Whether `req` reads a file at an address signed for a renderer.
fn is_signed_media(auth: &DeviceAuth, req: &ServiceRequest) -> bool {
    matches!(*req.method(), Method::GET | Method::HEAD)
        && auth.is_signed_media_url(req.path(), req.query_string())
}

/// A 401 that says to sign in with a bearer token.
fn unauthorized() -> actix_web::Error {
    InternalError::from_response(
        "Unauthorized",
        HttpResponse::Unauthorized()
            .insert_header((http::header::WWW_AUTHENTICATE, "Bearer realm=\"MoosicBox\""))
            .body("Unauthorized"),
    )
    .into()
}

/// The bearer token from the `Authorization` header (with or without
/// `Bearer `), or else the `authorization` query parameter.
fn bearer_token(req: &HttpRequest) -> Option<String> {
    if let Some(header) = req.headers().get(http::header::AUTHORIZATION)
        && let Ok(header) = header.to_str()
    {
        let token = match header.split_once(' ') {
            Some((scheme, token)) if scheme.eq_ignore_ascii_case("bearer") => token.trim(),
            _ => header.trim(),
        };
        return Some(token.to_string());
    }

    url::form_urlencoded::parse(req.query_string().as_bytes())
        .find(|(key, _)| key.eq_ignore_ascii_case("authorization"))
        .map(|(_, value)| value.into_owned())
}

/// Whether `req` came straight to the server, rather than through its tunnel
/// or a proxy, either of which would make an outside request look local.
pub(crate) fn came_directly(req: &HttpRequest) -> bool {
    let headers = req.headers();
    let forwarded = ["forwarded", "x-forwarded-for", "x-real-ip"]
        .iter()
        .any(|name| headers.contains_key(*name));
    let tunneled = headers.contains_key(crate::INTERNAL_AUTH_HEADER)
        || headers
            .get(http::header::USER_AGENT)
            .is_some_and(|agent| agent.as_bytes() == b"MOOSICBOX_TUNNEL");

    !forwarded && !tunneled
}

/// Whether `req` comes from a program on the server's own machine, and not
/// from a page in a browser there, which any site can be.
fn is_local_program(req: &HttpRequest) -> bool {
    came_directly(req)
        && !req.headers().contains_key(http::header::ORIGIN)
        && req
            .peer_addr()
            .is_some_and(|address| address.ip().to_canonical().is_loopback())
}

impl FromRequest for Principal {
    type Error = actix_web::Error;
    type Future = Ready<Result<Self, actix_web::Error>>;

    /// Who the request is from, or [`Principal::Anonymous`] where the
    /// middleware isn't installed.
    fn from_request(req: &HttpRequest, _: &mut Payload) -> Self::Future {
        ready(Ok(req
            .extensions()
            .get::<Self>()
            .cloned()
            .unwrap_or(Self::Anonymous)))
    }
}

/// Request guard for signed-in requests only, even on a server that doesn't
/// require sign-in, holding who it's from.
#[derive(Debug, Clone)]
pub struct SignedIn(pub Principal);

impl FromRequest for SignedIn {
    type Error = actix_web::Error;
    type Future = Ready<Result<Self, actix_web::Error>>;

    fn from_request(req: &HttpRequest, _: &mut Payload) -> Self::Future {
        let principal = req.extensions().get::<Principal>().cloned();
        ready(match principal {
            Some(principal) if principal.is_signed_in() => Ok(Self(principal)),
            _ => {
                log::warn!("Request to '{}' isn't signed in", req.path());
                Err(unauthorized())
            }
        })
    }
}

/// Request guard for changes that would let others into the server for good,
/// such as handing out credentials or moving the tunnel.
///
/// Even on a server that doesn't require sign-in, it only lets signed-in
/// requests through. A request that looks like it's from the server's own
/// machine isn't enough, since a proxy there makes any request look like that.
/// The exception is a server built into an app
/// ([`DeviceAuth::is_built_in`]), which its app uses without signing in.
#[derive(Debug, Clone)]
pub struct SignedInOrBuiltIn;

impl FromRequest for SignedInOrBuiltIn {
    type Error = actix_web::Error;
    type Future = Ready<Result<Self, actix_web::Error>>;

    fn from_request(req: &HttpRequest, _: &mut Payload) -> Self::Future {
        let signed_in = req
            .extensions()
            .get::<Principal>()
            .is_some_and(Principal::is_signed_in);
        // Without device sign-in, nothing checked the server's own secret yet
        let internal = || {
            req.headers()
                .get(crate::INTERNAL_AUTH_HEADER)
                .and_then(|value| value.to_str().ok())
                .is_some_and(crate::is_internal_auth_secret)
        };
        let built_in = || {
            req.app_data::<Data<DeviceAuth>>()
                .is_some_and(|auth| auth.is_built_in())
                && is_local_program(req)
        };
        ready(if signed_in || internal() || built_in() {
            Ok(Self)
        } else {
            log::warn!(
                "Request to '{}' needs a signed-in device, even though this server may not \
                 require sign-in for the rest",
                req.path()
            );
            Err(unauthorized())
        })
    }
}
