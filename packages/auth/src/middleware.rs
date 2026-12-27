//! Actix-web middleware that works out who each request is from and, on a
//! server that requires sign-in, turns away the ones that aren't signed in.
//!
//! Requests can sign in with:
//!
//! * `Authorization: Bearer <token>` (or the token alone), or an
//!   `authorization` query parameter for requests that can't set headers,
//!   such as images and `WebSocket`s. The token can be a device's access token,
//!   the server's static token, or its access token for the tunnel.
//! * The headers of [`crate::internal_headers`], for the server's requests to
//!   itself.
//!
//! A `GET` or `HEAD` request for a signed media address
//! ([`DeviceAuth::sign_media_url`]) is let through without signing in.
//!
//! The answer is a [`Principal`] in the request's extensions, which handlers
//! read with [`SignedIn`] (signed in only) or [`Principal`] itself, and a
//! [`Grant`] beside it. The [`DeviceRights`] are there by themselves too, for
//! handlers that show less to some.
//!
//! # Rights
//!
//! What a request needs [`DeviceRights`] for is up to
//! [`DeviceAuthMiddleware::with_rights`], in this one place for every route. A
//! route that it doesn't know needs full rights. A request with fewer is
//! turned away with a 403 that says why. While the server doesn't require
//! sign-in, everyone may do everything but what needs a signed-in device, so
//! only [`SignedIn`] and [`SignedInOrBuiltIn`] turn such a request away.
//!
//! A `WebSocket` ends within [`CHECK_EVERY`] of its [`Grant`] not holding
//! anymore ([`DeviceAuth::still_allows`]).
//!
//! Credentials only ever travel in headers or the URL, never in cookies, so
//! a page on another site can't make a browser send them: there's no
//! cross-site request forgery to defend against.

use std::{
    collections::BTreeSet,
    future::{Ready, ready},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use actix_web::{
    FromRequest, HttpMessage as _, HttpRequest, HttpResponse,
    dev::{Payload, Service, ServiceRequest, ServiceResponse, Transform, forward_ready},
    error::{ErrorForbidden, ErrorInternalServerError, InternalError},
    http::{self, Method},
    web::Data,
};
use futures::{StreamExt as _, future::LocalBoxFuture};
use moosicbox_auth_models::{DEVICES_PATH, DeviceRights};

use crate::device::{DeviceAuth, Grant, Principal};

/// How often an open `WebSocket` is checked.
pub const CHECK_EVERY: Duration = Duration::from_secs(1);

/// The rights that a request with a method needs for a route, which is named
/// by its pattern, such as `/auth/devices/{id}`.
pub type RequiredRights = fn(&Method, &str) -> DeviceRights;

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
    required_rights: RequiredRights,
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
            required_rights: |_, _| DeviceRights::Full,
        }
    }

    /// Has `required_rights` say what each route needs. Without it, all of them
    /// need full rights.
    #[must_use]
    pub fn with_rights(mut self, required_rights: RequiredRights) -> Self {
        self.required_rights = required_rights;
        self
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

    /// The rights that `principal` needs for `req`.
    fn required_rights(&self, req: &ServiceRequest, principal: &Principal) -> DeviceRights {
        let Some(route) = req.match_pattern() else {
            return DeviceRights::Full;
        };
        // Every device may sign itself out
        if let Principal::Device(id) = principal
            && req.method() == Method::DELETE
            && req
                .path()
                .strip_prefix(DEVICES_PATH)
                .and_then(|path| path.strip_prefix('/'))
                == Some(id)
        {
            return DeviceRights::ListenOnly;
        }
        (self.required_rights)(req.method(), &route)
    }
}

/// Marks a request that has fewer rights than it needs, which was only let
/// through because the server doesn't require sign-in.
struct Refused(DeviceRights);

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

    fn call(&self, mut req: ServiceRequest) -> Self::Future {
        let service = self.service.clone();
        let config = self.config.clone();
        let public = config.is_public(req.method(), req.path());
        let token = bearer_token(req.request());
        let internal = req
            .headers()
            .get(crate::INTERNAL_AUTH_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(ToString::to_string);

        Box::pin(async move {
            let auth = &config.auth;
            let grant = auth
                .authenticate(token.as_deref(), internal.as_deref())
                .await
                .map_err(|e| {
                    log::error!("Failed to check sign-in: {e:?}");
                    ErrorInternalServerError("Failed to check sign-in")
                })?;

            let mut grant = match grant {
                Some(grant) => grant,
                None if public || !auth.require_sign_in() || is_signed_media(auth, &req) => Grant {
                    principal: Principal::Anonymous,
                    rights: DeviceRights::Full,
                },
                None => {
                    log::warn!("Unauthorized {} request to '{}'", req.method(), req.path());
                    return Err(unauthorized());
                }
            };
            if grant.principal == Principal::Internal {
                grant.rights = internal_rights(req.request());
            }

            if !public && grant.rights < config.required_rights(&req, &grant.principal) {
                if auth.require_sign_in() {
                    return Err(forbidden(req.request(), grant.rights));
                }
                req.extensions_mut().insert(Refused(grant.rights));
            }
            grant.rights = auth.effective(grant.rights);

            req.extensions_mut().insert(grant.principal.clone());
            req.extensions_mut().insert(grant.rights);
            req.extensions_mut().insert(grant.clone());
            if opens_websocket(&req) {
                end_when_not_allowed(&mut req, auth.clone(), grant);
            }
            service.call(req).await
        })
    }
}

/// Whether `req` asks for a `WebSocket`, and not for another protocol such as
/// `h2c`, which a server may ignore.
fn opens_websocket(req: &ServiceRequest) -> bool {
    req.headers()
        .get_all(http::header::UPGRADE)
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|protocol| protocol.trim().eq_ignore_ascii_case("websocket"))
}

/// Ends what the client sends once `grant` doesn't hold anymore, which ends a
/// `WebSocket`.
fn end_when_not_allowed(req: &mut ServiceRequest, auth: DeviceAuth, grant: Grant) {
    let ended = async move {
        while auth.still_allows(&grant) {
            switchy_async::time::sleep(CHECK_EVERY).await;
        }
    };
    let payload = req.take_payload().take_until(Box::pin(ended));
    req.set_payload(Payload::Stream {
        payload: Box::pin(payload),
    });
}

/// What the server's request to itself may do: what it says it may
/// ([`crate::INTERNAL_RIGHTS_HEADER`]). One that doesn't say may only listen, so
/// that forgetting it gives nobody more than they may do.
fn internal_rights(req: &HttpRequest) -> DeviceRights {
    req.headers()
        .get_all(crate::INTERNAL_RIGHTS_HEADER)
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(DeviceRights::from_name)
                .unwrap_or(DeviceRights::ListenOnly)
        })
        .min()
        .unwrap_or(DeviceRights::ListenOnly)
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

/// A 403 that says what `rights` don't allow.
fn forbidden(req: &HttpRequest, rights: DeviceRights) -> actix_web::Error {
    log::warn!(
        "Refused {} request to '{}' with the rights {}",
        req.method(),
        req.path(),
        rights.as_str()
    );
    ErrorForbidden(rights.refusal())
}

/// Turns `req` away if it has too few rights.
fn check_refused(req: &HttpRequest) -> Result<(), actix_web::Error> {
    match req.extensions().get::<Refused>() {
        Some(Refused(rights)) => Err(forbidden(req, *rights)),
        None => Ok(()),
    }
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
/// require sign-in, holding who it's from. They need the rights for the route
/// even there.
#[derive(Debug, Clone)]
pub struct SignedIn(pub Principal);

impl FromRequest for SignedIn {
    type Error = actix_web::Error;
    type Future = Ready<Result<Self, actix_web::Error>>;

    fn from_request(req: &HttpRequest, _: &mut Payload) -> Self::Future {
        if let Err(e) = check_refused(req) {
            return ready(Err(e));
        }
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
        if let Err(e) = check_refused(req) {
            return ready(Err(e));
        }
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

#[cfg(test)]
mod tests {
    use actix_web::test::TestRequest;

    use super::*;

    #[test_log::test]
    fn a_request_of_the_server_that_says_no_rights_may_only_listen() {
        let request = TestRequest::get().to_http_request();
        assert_eq!(internal_rights(&request), DeviceRights::ListenOnly);

        for rights in DeviceRights::ALL {
            let headers = crate::internal_headers(rights).unwrap();
            let request = headers
                .into_iter()
                .fold(TestRequest::get(), TestRequest::insert_header)
                .to_http_request();
            assert_eq!(internal_rights(&request), rights);
        }
    }

    #[test_log::test]
    fn only_websockets_are_watched() {
        for (upgrade, expected) in [
            (None, false),
            (Some("h2c"), false),
            (Some("websocket"), true),
            (Some("h2c, WebSocket"), true),
        ] {
            let mut request = TestRequest::get();
            if let Some(upgrade) = upgrade {
                request = request.insert_header((http::header::UPGRADE, upgrade));
            }
            let request = request.to_srv_request();
            assert_eq!(opens_websocket(&request), expected, "{upgrade:?}");
        }
    }
}
