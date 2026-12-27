//! HTTP API endpoints for authentication operations.
//!
//! This module provides Actix-web endpoints for signing devices in, by pairing or with a
//! magic token, and for managing them. These endpoints are only available when the `api`
//! feature is enabled.
//!
//! # Endpoints
//!
//! * `POST /magic-token` - Create a new magic token
//! * `GET /magic-token` - Sign a device in with a magic token
//!
//! # Example
//!
//! ```rust,no_run
//! # use actix_web::App;
//! # use moosicbox_auth::api;
//! let app = App::new()
//!     .service(api::bind_services(actix_web::web::scope("/auth")));
//! ```

#![allow(clippy::needless_for_each)]

use actix_web::{
    Either, HttpMessage as _, HttpRequest, HttpResponse, Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    error::{
        ErrorBadRequest, ErrorConflict, ErrorInternalServerError, ErrorNotFound, ErrorUnauthorized,
    },
    route,
    web::{self, Json},
};
use moosicbox_auth_models::{
    AuthSettings, DeviceAuthorizationRequest, DeviceRights, Devices, MediaUrls, Rights,
    TokenErrorCode, TokenErrorResponse, TokenRequest,
};
use moosicbox_middleware::tunnel_info::TunnelInfo;
use serde::Deserialize;
use serde_json::{Value, json};
use url::form_urlencoded;

use crate::{
    DeviceAuth, DeviceChangeError, Grant, NonTunnelRequestAuthorized, PairingError, PairingOrigin,
    Principal, SignedIn, SignedInOrBuiltIn, TokenError, create_magic_token,
    db::{get_client_access_token, take_magic_token},
    middleware::came_directly,
};

/// Binds authentication API endpoints to an Actix-web scope.
///
/// This function registers the magic token endpoints, and the device sign-in
/// endpoints: pairing, tokens, and managing signed-in devices. They need a
/// [`DeviceAuth`] in the app's data (`web::Data<DeviceAuth>`).
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(get_magic_token_endpoint)
        .service(create_magic_token_endpoint)
        .service(device_authorization_endpoint)
        .service(token_endpoint)
        .service(devices_endpoint)
        .service(approve_device_endpoint)
        .service(deny_device_endpoint)
        .service(update_device_endpoint)
        .service(revoke_device_endpoint)
        .service(rights_endpoint)
        .service(auth_settings_endpoint)
        .service(update_auth_settings_endpoint)
        .service(media_urls_endpoint)
}

/// `OpenAPI` documentation structure for authentication endpoints.
#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "Auth")),
    paths(
        get_magic_token_endpoint,
        create_magic_token_endpoint,
        device_authorization_endpoint,
        token_endpoint,
        devices_endpoint,
        approve_device_endpoint,
        deny_device_endpoint,
        update_device_endpoint,
        revoke_device_endpoint,
        rights_endpoint,
        auth_settings_endpoint,
        update_auth_settings_endpoint,
        media_urls_endpoint,
    ),
    components(schemas(
        MagicTokenQuery,
        CreateMagicTokenQuery,
        moosicbox_auth_models::DeviceAuthorizationRequest,
        moosicbox_auth_models::DeviceAuthorizationResponse,
        moosicbox_auth_models::TokenRequest,
        moosicbox_auth_models::TokenResponse,
        moosicbox_auth_models::TokenErrorResponse,
        moosicbox_auth_models::TokenErrorCode,
        moosicbox_auth_models::Devices,
        moosicbox_auth_models::Device,
        moosicbox_auth_models::PendingDevice,
        moosicbox_auth_models::DeviceRights,
        moosicbox_auth_models::Rights,
        moosicbox_auth_models::AuthSettings,
        moosicbox_auth_models::MediaUrls,
    ))
)]
pub struct Api;

/// Query parameters for signing in with a magic token.
#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct MagicTokenQuery {
    /// The magic token to sign in with.
    magic_token: String,
    /// The name the device goes by in the list of signed-in devices.
    /// Only a request through the tunnel can leave it out.
    name: Option<String>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        get,
        path = "/magic-token",
        description = "Sign a new device in with a magic token, which works once. Through the tunnel, this answers with the clientId and accessToken to use the tunnel with instead.",
        params(
            ("magicToken" = String, Query, description = "The magic token to sign in with"),
            ("name" = Option<String>, Query,
                description = "The name the device goes by in the list of signed-in devices. Only a request through the tunnel can leave it out"),
        ),
        responses(
            (status = 200, description = "The device's tokens", body = moosicbox_auth_models::TokenResponse),
            (status = 400, description = "The name is missing. The magic token still works"),
            (status = 401, description = "The magic token isn't valid (anymore)"),
        )
    )
)]
#[route("/magic-token", method = "GET")]
/// Endpoint to sign a new device in with a magic token, which works once.
///
/// The device gets its own tokens, like one that paired. The tunnel server
/// doesn't take those, so a request through the tunnel gets the credentials
/// this server has for the tunnel.
///
/// # Errors
///
/// * If the name is missing, as from an app that's too old to read the
///   device's tokens. The magic token isn't used up then.
/// * If the magic token is invalid or expired
/// * If database operations fail
pub async fn get_magic_token_endpoint(
    query: web::Query<MagicTokenQuery>,
    principal: Principal,
    tunnel_info: Option<TunnelInfo>,
    auth: web::Data<DeviceAuth>,
) -> Result<HttpResponse> {
    let failed = |e: &dyn std::fmt::Debug| {
        log::error!("Failed to sign in with a magic token: {e:?}");
        ErrorInternalServerError("Failed to sign in with the magic token")
    };

    let through_tunnel = principal == Principal::Internal;
    if query.name.is_none() && !through_tunnel {
        return Err(ErrorBadRequest(
            "Update the app to sign in with a link, or pair it instead",
        ));
    }

    let taken = take_magic_token(auth.db(), &query.magic_token)
        .await
        .map_err(|e| failed(&e))?;
    if !taken {
        log::warn!("Unauthorized get magic-token request");
        return Err(ErrorUnauthorized("Unauthorized"));
    }

    if through_tunnel {
        let host = tunnel_info.and_then(|info| info.host());
        let (client_id, access_token) = get_client_access_token(auth.db(), host.as_deref())
            .await
            .map_err(|e| failed(&e))?
            .ok_or_else(|| ErrorUnauthorized("Unauthorized"))?;
        return Ok(no_store(HttpResponse::Ok())
            .json(json!({"clientId": client_id, "accessToken": access_token})));
    }

    let name = query.name.as_deref().unwrap_or_default();
    let tokens = auth.sign_in(name).await.map_err(|e| failed(&e))?;
    Ok(no_store(HttpResponse::Ok()).json(tokens))
}

/// Query parameters for creating a magic token.
///
/// Used with the `POST /magic-token` endpoint to create a new magic token.
#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CreateMagicTokenQuery {
    /// Host URL to generate a complete link with the magic token.
    ///
    /// When provided, the response includes a `url` field containing the
    /// full URL with the magic token appended as a query parameter.
    host: Option<String>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        post,
        path = "/magic-token",
        description = "Create a new magic token",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("host" = Option<String>, Query,
                description = "The host to generate a link with the magic token for"),
        ),
        responses(
            (status = 200, description = "The magic token", body = Value),
            (status = 401, description = "Not signed in")
        )
    )
)]
#[route("/magic-token", method = "POST")]
/// Endpoint to create a new magic token, which signs one device in.
///
/// If a host is provided, returns a complete URL with the token embedded.
/// Only signed-in requests can create one, whether or not the server requires
/// sign-in. On the server's own machine, its `sign-in-link` command does.
///
/// # Errors
///
/// * If the request isn't signed in
/// * If database operations fail
/// * If tunnel synchronization fails
pub async fn create_magic_token_endpoint(
    _: NonTunnelRequestAuthorized,
    _: SignedInOrBuiltIn,
    query: web::Query<CreateMagicTokenQuery>,
    tunnel_info: Option<TunnelInfo>,
    auth: web::Data<DeviceAuth>,
) -> Result<Json<Value>> {
    let tunnel_host = tunnel_info.and_then(|info| info.host());
    let token = create_magic_token(auth.db(), tunnel_host.as_deref())
        .await
        .map_err(|e| {
            log::error!("Failed to create magic token: {e:?}");
            ErrorInternalServerError("Failed to create magic token")
        })?;

    let mut query_string = form_urlencoded::Serializer::new(String::new());

    query_string.append_pair("magicToken", &token);

    if let Some(tunnel_host) = &tunnel_host {
        query_string.append_pair("apiUrl", tunnel_host);
    }

    let query_string = query_string.finish();

    query.host.as_ref().map_or_else(
        || {
            Ok(Json(json!({
                "token": token,
            })))
        },
        |host| {
            Ok(Json(json!({
                "token": token,
                "url": format!("{host}?{query_string}")
            })))
        },
    )
}

/// A request body sent either as a form (as RFC 8628 and RFC 6749 have it)
/// or as JSON.
type FormOrJson<T> = Either<web::Form<T>, web::Json<T>>;

fn form_or_json<T>(body: FormOrJson<T>) -> T {
    match body {
        Either::Left(form) => form.into_inner(),
        Either::Right(json) => json.into_inner(),
    }
}

/// Where a pairing request comes from: its peer address, and whether it came
/// straight to the server rather than through the tunnel or a proxy, which
/// would make an outside request look local.
fn pairing_origin(req: &HttpRequest) -> PairingOrigin {
    PairingOrigin::new(
        req.peer_addr().map(|address| address.ip()),
        came_directly(req),
    )
}

/// Tokens and token errors must never be cached (RFC 6749 section 5.1).
fn no_store(mut builder: actix_web::HttpResponseBuilder) -> actix_web::HttpResponseBuilder {
    builder
        .insert_header((actix_web::http::header::CACHE_CONTROL, "no-store"))
        .insert_header((actix_web::http::header::PRAGMA, "no-cache"));
    builder
}

fn token_error(error: TokenErrorCode, description: Option<String>) -> HttpResponse {
    no_store(HttpResponse::BadRequest()).json(TokenErrorResponse {
        error,
        error_description: description,
    })
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        post,
        path = "/device/code",
        description = "Start pairing a new device (RFC 8628 device authorization). The device shows the user code and asks for tokens with the device code while a signed-in device approves it. The server's first device is approved at once when it's on the server's network, and any device that gives the setup code from the server's log.",
        request_body = moosicbox_auth_models::DeviceAuthorizationRequest,
        responses(
            (status = 200, description = "The pairing request", body = moosicbox_auth_models::DeviceAuthorizationResponse),
            (status = 400, description = "The name or setup code isn't valid", body = TokenErrorResponse),
            (status = 429, description = "Too many devices are waiting to pair", body = TokenErrorResponse),
        )
    )
)]
#[route("/device/code", method = "POST")]
/// Endpoint to start pairing a new device.
///
/// # Errors
///
/// * If the operating system's random number source fails
#[allow(clippy::future_not_send)]
pub async fn device_authorization_endpoint(
    req: HttpRequest,
    body: FormOrJson<DeviceAuthorizationRequest>,
    auth: web::Data<DeviceAuth>,
) -> Result<HttpResponse> {
    let body = form_or_json(body);
    match auth.start_pairing(&body.name, body.setup_code.as_deref(), pairing_origin(&req)) {
        Ok(response) => Ok(no_store(HttpResponse::Ok()).json(response)),
        Err(e @ (PairingError::InvalidName | PairingError::WrongSetupCode)) => Ok(token_error(
            TokenErrorCode::InvalidRequest,
            Some(e.to_string()),
        )),
        Err(e @ PairingError::TooManyRequests) => Ok(no_store(HttpResponse::TooManyRequests())
            .json(TokenErrorResponse {
                error: TokenErrorCode::SlowDown,
                error_description: Some(e.to_string()),
            })),
        Err(PairingError::DeviceAuth(e)) => {
            log::error!("Failed to start pairing: {e:?}");
            Err(ErrorInternalServerError("Failed to start pairing"))
        }
    }
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        post,
        path = "/token",
        description = "Get tokens: a pairing's once it's approved (grant_type urn:ietf:params:oauth:grant-type:device_code), or new ones for a refresh token (grant_type refresh_token). Each refresh token works once (or once more within 2 minutes, for a device that lost the answer, if nothing was refreshed since); using one again later signs its device out.",
        request_body = moosicbox_auth_models::TokenRequest,
        responses(
            (status = 200, description = "The device's tokens", body = moosicbox_auth_models::TokenResponse),
            (status = 400, description = "No tokens, and why", body = TokenErrorResponse),
        )
    )
)]
#[route("/token", method = "POST")]
/// Endpoint to get a device's tokens.
///
/// # Errors
///
/// * If storage or signing fails
pub async fn token_endpoint(
    body: FormOrJson<TokenRequest>,
    auth: web::Data<DeviceAuth>,
) -> Result<HttpResponse> {
    match auth.token(&form_or_json(body)).await {
        Ok(tokens) => Ok(no_store(HttpResponse::Ok()).json(tokens)),
        Err(TokenError::Rejected(error)) => Ok(token_error(error, None)),
        Err(TokenError::DeviceAuth(e)) => {
            log::error!("Failed to hand out tokens: {e:?}");
            Err(ErrorInternalServerError("Failed to hand out tokens"))
        }
    }
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        get,
        path = "/devices",
        description = "The signed-in devices and the ones waiting to be approved. Needs sign-in.",
        responses(
            (status = 200, description = "The devices", body = moosicbox_auth_models::Devices),
            (status = 401, description = "Not signed in"),
        )
    )
)]
#[route("/devices", method = "GET")]
/// Endpoint listing signed-in devices and pending pairing requests.
///
/// # Errors
///
/// * If the request isn't signed in
/// * If the devices can't be read
pub async fn devices_endpoint(
    signed_in: SignedIn,
    auth: web::Data<DeviceAuth>,
) -> Result<Json<Devices>> {
    let devices = auth.devices(signed_in.0.device_id()).await.map_err(|e| {
        log::error!("Failed to list devices: {e:?}");
        ErrorInternalServerError("Failed to list devices")
    })?;
    Ok(Json(devices))
}

/// Query parameters for approving a device.
#[derive(Deserialize)]
pub struct ApproveQuery {
    /// What the device may do.
    #[serde(default)]
    rights: DeviceRights,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        post,
        path = "/devices/pending/{userCode}/approve",
        description = "Approve the device waiting to pair with this code. Needs sign-in with full rights.",
        params(
            ("userCode" = String, Path, description = "The code the new device shows"),
            ("rights" = Option<moosicbox_auth_models::DeviceRights>, Query,
                description = "What the device may do. Everything unless it's given"),
        ),
        responses(
            (status = 204, description = "Approved"),
            (status = 401, description = "Not signed in"),
            (status = 404, description = "No device is waiting with that code"),
        )
    )
)]
#[route("/devices/pending/{user_code}/approve", method = "POST")]
/// Endpoint approving a pending pairing request.
///
/// # Errors
///
/// * If the request isn't signed in
/// * If no device is waiting with that code
pub async fn approve_device_endpoint(
    _: SignedIn,
    path: web::Path<String>,
    query: web::Query<ApproveQuery>,
    auth: web::Data<DeviceAuth>,
) -> Result<HttpResponse> {
    if auth.approve(&path, query.rights) {
        Ok(HttpResponse::NoContent().finish())
    } else {
        Err(ErrorNotFound("No device is waiting with that code"))
    }
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        post,
        path = "/devices/pending/{userCode}/deny",
        description = "Turn down the device waiting to pair with this code. Needs sign-in.",
        params(("userCode" = String, Path, description = "The code the new device shows")),
        responses(
            (status = 204, description = "Turned down"),
            (status = 401, description = "Not signed in"),
            (status = 404, description = "No device is waiting with that code"),
        )
    )
)]
#[route("/devices/pending/{user_code}/deny", method = "POST")]
/// Endpoint turning down a pending pairing request.
///
/// # Errors
///
/// * If the request isn't signed in
/// * If no device is waiting with that code
pub async fn deny_device_endpoint(
    _: SignedIn,
    path: web::Path<String>,
    auth: web::Data<DeviceAuth>,
) -> Result<HttpResponse> {
    if auth.deny(&path) {
        Ok(HttpResponse::NoContent().finish())
    } else {
        Err(ErrorNotFound("No device is waiting with that code"))
    }
}

/// The answer for a device that couldn't be changed.
fn device_change_error(error: &DeviceChangeError, what: &'static str) -> actix_web::Error {
    match error {
        DeviceChangeError::LastFullDevice => ErrorConflict(error.to_string()),
        DeviceChangeError::DeviceAuth(e) => {
            log::error!("{what}: {e:?}");
            ErrorInternalServerError(what)
        }
    }
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        patch,
        path = "/devices/{id}",
        description = "Change what a device may do, which counts at once. Needs sign-in with full rights.",
        params(("id" = String, Path, description = "The device's ID")),
        request_body = moosicbox_auth_models::Rights,
        responses(
            (status = 204, description = "Changed"),
            (status = 401, description = "Not signed in"),
            (status = 403, description = "Signed in without full rights"),
            (status = 404, description = "No signed-in device has that ID"),
            (status = 409, description = "It's the last device with full rights"),
        )
    )
)]
#[route("/devices/{id}", method = "PATCH")]
/// Endpoint changing what a device may do.
///
/// # Errors
///
/// * If the request isn't signed in with full rights
/// * If no signed-in device has that ID
/// * If it would leave no device with full rights
/// * If the device can't be updated
pub async fn update_device_endpoint(
    _: SignedIn,
    path: web::Path<String>,
    body: Json<Rights>,
    auth: web::Data<DeviceAuth>,
) -> Result<HttpResponse> {
    let changed = auth
        .set_device_rights(&path, body.rights)
        .await
        .map_err(|e| device_change_error(&e, "Failed to change the device's rights"))?;
    if changed {
        Ok(HttpResponse::NoContent().finish())
    } else {
        Err(ErrorNotFound("No signed-in device has that ID"))
    }
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        get,
        path = "/rights",
        description = "What the device asking may do on this server. Without required sign-in, that's everything.",
        responses(
            (status = 200, description = "Its rights", body = moosicbox_auth_models::Rights),
        )
    )
)]
#[route("/rights", method = "GET")]
/// Endpoint returning what the request may do.
///
/// # Errors
///
/// Doesn't fail; the `Result` is for Actix-web.
#[allow(clippy::future_not_send)]
pub async fn rights_endpoint(req: HttpRequest) -> Result<Json<Rights>> {
    let rights = req
        .extensions()
        .get::<Grant>()
        .map_or_else(DeviceRights::default, |grant| grant.rights);
    Ok(Json(Rights { rights }))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        delete,
        path = "/devices/{id}",
        description = "Sign a device out. Its tokens stop working at once. Needs sign-in, with full rights unless it's the device itself.",
        params(("id" = String, Path, description = "The device's ID")),
        responses(
            (status = 204, description = "Signed out"),
            (status = 401, description = "Not signed in"),
            (status = 403, description = "Another device, without full rights"),
            (status = 404, description = "No signed-in device has that ID"),
            (status = 409, description = "It's the last device with full rights"),
        )
    )
)]
#[route("/devices/{id}", method = "DELETE")]
/// Endpoint signing a device out.
///
/// # Errors
///
/// * If the request isn't signed in
/// * If no signed-in device has that ID
/// * If it would leave no device with full rights
/// * If the device can't be updated
pub async fn revoke_device_endpoint(
    _: SignedIn,
    path: web::Path<String>,
    auth: web::Data<DeviceAuth>,
) -> Result<HttpResponse> {
    let revoked = auth
        .revoke_device(&path)
        .await
        .map_err(|e| device_change_error(&e, "Failed to sign out the device"))?;
    if revoked {
        Ok(HttpResponse::NoContent().finish())
    } else {
        Err(ErrorNotFound("No signed-in device has that ID"))
    }
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        get,
        path = "/settings",
        description = "The server's sign-in settings.",
        responses(
            (status = 200, description = "The settings", body = moosicbox_auth_models::AuthSettings),
        )
    )
)]
#[route("/settings", method = "GET")]
/// Endpoint returning the server's sign-in settings.
///
/// # Errors
///
/// Doesn't fail; the `Result` is for Actix-web.
pub async fn auth_settings_endpoint(auth: web::Data<DeviceAuth>) -> Result<Json<AuthSettings>> {
    Ok(Json(AuthSettings {
        require_sign_in: auth.require_sign_in(),
    }))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        post,
        path = "/settings",
        description = "Change the server's sign-in settings. Needs sign-in, so whoever turns sign-in on can still get in.",
        request_body = moosicbox_auth_models::AuthSettings,
        responses(
            (status = 200, description = "The new settings", body = moosicbox_auth_models::AuthSettings),
            (status = 401, description = "Not signed in"),
        )
    )
)]
#[route("/settings", method = "POST")]
/// Endpoint changing the server's sign-in settings.
///
/// # Errors
///
/// * If the request isn't signed in
/// * If the settings can't be saved
pub async fn update_auth_settings_endpoint(
    _: SignedIn,
    body: Json<AuthSettings>,
    auth: web::Data<DeviceAuth>,
) -> Result<Json<AuthSettings>> {
    auth.set_require_sign_in(body.require_sign_in)
        .await
        .map_err(|e| {
            log::error!("Failed to save the sign-in settings: {e:?}");
            ErrorInternalServerError("Failed to save the sign-in settings")
        })?;
    Ok(Json(AuthSettings {
        require_sign_in: auth.require_sign_in(),
    }))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        post,
        path = "/media-urls",
        description = "Let whoever has these addresses of files on this server read them for 12 hours without signing in, such as a UPnP renderer",
        request_body = MediaUrls,
        responses(
            (status = 200, description = "The addresses to hand out, in the same order", body = MediaUrls),
            (status = 400, description = "One isn't the address of a file on this server"),
            (status = 401, description = "Not signed in")
        )
    )
)]
#[route("/media-urls", method = "POST")]
/// Signs addresses of files on this server, so that whoever has one can read
/// that file without signing in ([`DeviceAuth::sign_media_url`]).
///
/// # Errors
///
/// * If the request isn't signed in
/// * If one isn't the address of a file on this server
/// * If one can't be signed
pub async fn media_urls_endpoint(
    _: SignedIn,
    body: web::Json<MediaUrls>,
    auth: web::Data<DeviceAuth>,
) -> Result<HttpResponse> {
    let urls = body
        .urls
        .iter()
        .map(|url| auth.sign_media_url(url))
        .collect::<std::result::Result<Option<Vec<_>>, _>>()
        .map_err(|e| {
            log::error!("Failed to sign a media address: {e:?}");
            ErrorInternalServerError("Failed to sign the media addresses")
        })?
        .ok_or_else(|| ErrorBadRequest("Only addresses of files can be signed"))?;
    Ok(no_store(HttpResponse::Ok()).json(MediaUrls { urls }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use actix_web::{
        App, HttpResponse,
        http::StatusCode,
        test::{self, TestRequest},
        web,
    };
    use moosicbox_auth_models::{DeviceAuthorizationResponse, TokenResponse};
    use moosicbox_schema::get_sqlite_config_migrations;
    use pretty_assertions::assert_eq;
    use switchy_database::config::ConfigDatabase;
    use switchy_schema_test_utils::MigrationTestBuilder;

    use super::*;
    use crate::DeviceAuthMiddleware;

    async fn device_auth() -> DeviceAuth {
        let auth = DeviceAuth::init(config_db().await, None, false)
            .await
            .unwrap();
        auth.set_require_sign_in(false).await.unwrap();
        auth
    }

    async fn config_db() -> ConfigDatabase {
        let db = ConfigDatabase {
            database: Arc::new(
                switchy::database_connection::init_sqlite_sqlx(None)
                    .await
                    .unwrap(),
            ),
        };
        MigrationTestBuilder::new(get_sqlite_config_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();
        db
    }

    /// A server with the endpoints, the middleware, and a private `/library`
    /// route.
    macro_rules! server {
        ($auth:expr) => {
            test::init_service(
                App::new()
                    .app_data(web::Data::new($auth.clone()))
                    .service(bind_services(web::scope("/auth")))
                    .route("/library", web::get().to(HttpResponse::Ok))
                    .route("/files/media", web::route().to(HttpResponse::Ok))
                    .wrap(DeviceAuthMiddleware::new($auth.clone())),
            )
            .await
        };
    }

    #[test_log::test(actix_web::test)]
    async fn only_someone_signed_in_creates_magic_tokens() {
        let auth = device_auth().await;
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(auth.clone()))
                .service(create_magic_token_endpoint)
                .wrap(DeviceAuthMiddleware::new(auth.clone())),
        )
        .await;
        let create = |address| {
            from(address)
                .method(actix_web::http::Method::POST)
                .uri("/magic-token")
        };

        for request in [
            create("192.168.1.10:5000"),
            // Which may be a proxy that adds no headers
            create("127.0.0.1:5000"),
        ] {
            let status = test::call_service(&app, request.to_request())
                .await
                .status();
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }

        let [secret, full] = crate::internal_headers(DeviceRights::Full).unwrap();
        let bearer = format!(
            "Bearer {}",
            auth.sign_in("Laptop").await.unwrap().access_token
        );
        for request in [
            create("203.0.113.9:5000").insert_header(("authorization", bearer.as_str())),
            create("127.0.0.1:5000")
                .insert_header(secret)
                .insert_header(full),
        ] {
            let status = test::call_service(&app, request.to_request())
                .await
                .status();
            assert_eq!(status, StatusCode::OK);
        }

        // Turned away in the tunnel's name, even with its secret
        let request = create("127.0.0.1:5000")
            .insert_header(secret)
            .insert_header(full)
            .insert_header(("user-agent", "MOOSICBOX_TUNNEL"));
        let status = test::call_service(&app, request.to_request())
            .await
            .status();
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[test_log::test(actix_web::test)]
    async fn programs_beside_an_app_with_a_built_in_server_create_magic_tokens() {
        let auth = DeviceAuth::init(config_db().await, None, true)
            .await
            .unwrap();
        let app = server!(auth);

        for (request, status) in [
            (from("127.0.0.1:5000"), StatusCode::OK),
            (from("[::ffff:127.0.0.1]:5000"), StatusCode::OK),
            // A page in a browser there
            (
                from("127.0.0.1:5000").insert_header(("origin", "https://example.com")),
                StatusCode::UNAUTHORIZED,
            ),
            (
                from("127.0.0.1:5000").insert_header(("x-forwarded-for", "203.0.113.9")),
                StatusCode::UNAUTHORIZED,
            ),
            (from("192.168.1.10:5000"), StatusCode::UNAUTHORIZED),
        ] {
            let request = request
                .method(actix_web::http::Method::POST)
                .uri("/auth/magic-token")
                .to_request();
            assert_eq!(test::call_service(&app, request).await.status(), status);
        }
    }

    /// Makes a magic token like the server's `sign-in-link` command.
    async fn magic_token(auth: &DeviceAuth) -> String {
        create_magic_token(auth.db(), None).await.unwrap()
    }

    #[test_log::test(actix_web::test)]
    async fn a_magic_token_signs_one_device_in() {
        let auth = device_auth().await;
        let app = server!(auth);
        let uri = format!("/auth/magic-token?magicToken={}", magic_token(&auth).await);

        // An app from before devices had names here can't read the answer, so
        // the link isn't used up
        let request = from("203.0.113.9:4000").uri(&uri).to_request();
        let status = test::call_service(&app, request).await.status();
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!auth.has_devices());

        let uri = format!("{uri}&name=Kitchen%20tablet");
        let exchange = || from("203.0.113.9:4000").uri(&uri).to_request();

        let response = test::call_service(&app, exchange()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers().get("cache-control").unwrap(), "no-store");
        let tokens: TokenResponse = test::read_body_json(response).await;

        // It's a device like one that paired
        assert_eq!(
            auth.verify_access_token(&tokens.access_token),
            Some(tokens.device_id.clone())
        );
        let devices = auth.devices(None).await.unwrap().devices;
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].name, "Kitchen tablet");
        let tokens = auth.refresh(&tokens.refresh_token).await.unwrap();
        assert!(auth.revoke_device(&tokens.device_id).await.unwrap());
        assert_eq!(auth.verify_access_token(&tokens.access_token), None);

        // The link works once
        let status = test::call_service(&app, exchange()).await.status();
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[test_log::test(actix_web::test)]
    async fn an_expired_magic_token_signs_nobody_in() {
        let auth = device_auth().await;
        let app = server!(auth);
        auth.db()
            .insert("magic_tokens")
            .value("magic_token", "old")
            .value(
                "expires",
                switchy_database::DatabaseValue::now().minus_days(1),
            )
            .execute(&**auth.db())
            .await
            .unwrap();

        let request = TestRequest::get()
            .uri("/auth/magic-token?magicToken=old&name=Phone")
            .to_request();
        let status = test::call_service(&app, request).await.status();

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(!auth.has_devices());
    }

    #[test_log::test(actix_web::test)]
    async fn only_through_the_tunnel_a_magic_token_gives_the_tunnel_s_credentials() {
        let auth = device_auth().await;
        crate::db::create_client_access_token(
            auth.db(),
            "https://tunnel.example.com",
            "client",
            "tunnel-token",
        )
        .await
        .unwrap();
        let app = server!(auth);
        let exchange = |token: &str| {
            from("127.0.0.1:4000").uri(&format!("/auth/magic-token?magicToken={token}"))
        };

        let request = exchange(&magic_token(&auth).await).insert_header((
            crate::INTERNAL_AUTH_HEADER,
            crate::internal_auth_secret().unwrap(),
        ));
        let body: Value = test::call_and_read_body_json(&app, request.to_request()).await;
        assert_eq!(
            body,
            json!({"clientId": "client", "accessToken": "tunnel-token"})
        );
        assert!(!auth.has_devices());

        // Saying it's the tunnel isn't enough
        let named = format!("{}&name=Phone", magic_token(&auth).await);
        let request = exchange(&named)
            .insert_header((crate::INTERNAL_AUTH_HEADER, "guess"))
            .insert_header(("user-agent", "MOOSICBOX_TUNNEL"));
        let tokens: TokenResponse = test::call_and_read_body_json(&app, request.to_request()).await;
        assert!(auth.verify_access_token(&tokens.access_token).is_some());
    }

    fn from(address: &str) -> TestRequest {
        TestRequest::default().peer_addr(address.parse().unwrap())
    }

    #[test_log::test(actix_web::test)]
    async fn a_device_pairs_and_is_approved_over_http() {
        let auth = device_auth().await;
        let app = server!(auth);

        // The first device, on the server's network, is the owner at once
        let request = from("192.168.1.10:5000")
            .method(actix_web::http::Method::POST)
            .uri("/auth/device/code")
            .set_form([("name", "Laptop")])
            .to_request();
        let pairing: DeviceAuthorizationResponse =
            test::call_and_read_body_json(&app, request).await;
        let request = TestRequest::post()
            .uri("/auth/token")
            .set_form([
                ("grant_type", moosicbox_auth_models::DEVICE_CODE_GRANT_TYPE),
                ("device_code", pairing.device_code.as_str()),
            ])
            .to_request();
        let response = test::call_service(&app, request).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers().get("cache-control").unwrap(), "no-store");
        let owner: TokenResponse = test::read_body_json(response).await;

        // A phone through a proxy waits for approval
        let request = from("127.0.0.1:5001")
            .method(actix_web::http::Method::POST)
            .uri("/auth/device/code")
            .insert_header(("x-forwarded-for", "203.0.113.9"))
            .set_json(DeviceAuthorizationRequest {
                name: "Phone".to_string(),
                setup_code: None,
            })
            .to_request();
        let pairing: DeviceAuthorizationResponse =
            test::call_and_read_body_json(&app, request).await;
        let poll = || {
            TestRequest::post()
                .uri("/auth/token")
                .set_json(TokenRequest::device_code(pairing.device_code.clone()))
                .to_request()
        };
        let response = test::call_service(&app, poll()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error: TokenErrorResponse = test::read_body_json(response).await;
        assert_eq!(error.error, TokenErrorCode::AuthorizationPending);

        // Only a signed-in device sees and approves it
        let request = TestRequest::get().uri("/auth/devices").to_request();
        let status = test::call_service(&app, request).await.status();
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let bearer = format!("Bearer {}", owner.access_token);
        let request = TestRequest::get()
            .uri("/auth/devices")
            .insert_header(("authorization", bearer.as_str()))
            .to_request();
        let devices: Devices = test::call_and_read_body_json(&app, request).await;
        assert_eq!(devices.pending[0].user_code, pairing.user_code);
        assert!(devices.devices[0].current);

        let request = TestRequest::post()
            .uri(&format!(
                "/auth/devices/pending/{}/approve",
                pairing.user_code
            ))
            .to_request();
        let status = test::call_service(&app, request).await.status();
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let request = TestRequest::post()
            .uri(&format!(
                "/auth/devices/pending/{}/approve",
                pairing.user_code
            ))
            .insert_header(("authorization", bearer.as_str()))
            .to_request();
        assert_eq!(
            test::call_service(&app, request).await.status(),
            StatusCode::NO_CONTENT
        );

        let phone: TokenResponse = test::call_and_read_body_json(&app, poll()).await;

        // The owner signs the phone out
        let request = TestRequest::delete()
            .uri(&format!("/auth/devices/{}", phone.device_id))
            .insert_header(("authorization", bearer.as_str()))
            .to_request();
        assert_eq!(
            test::call_service(&app, request).await.status(),
            StatusCode::NO_CONTENT
        );
        let request = TestRequest::post()
            .uri("/auth/token")
            .set_json(TokenRequest::refresh_token(phone.refresh_token))
            .to_request();
        let error: TokenErrorResponse = test::call_and_read_body_json(&app, request).await;
        assert_eq!(error.error, TokenErrorCode::InvalidGrant);
    }

    #[test_log::test(actix_web::test)]
    async fn only_full_rights_manage_devices_even_where_sign_in_is_off() {
        let auth = device_auth().await;
        let app = server!(auth);
        let bearer = |tokens: &TokenResponse| {
            (
                "authorization",
                format!("Bearer {}", tokens.access_token.as_str()),
            )
        };
        let full = auth.sign_in("Laptop").await.unwrap();
        let limited = auth.sign_in("Display").await.unwrap();
        let limited_uri = format!("/auth/devices/{}", limited.device_id);
        let full_uri = format!("/auth/devices/{}", full.device_id);
        let set = |uri: &str, rights| TestRequest::patch().uri(uri).set_json(Rights { rights });

        let request = set(&limited_uri, DeviceRights::Player).insert_header(bearer(&full));
        let status = test::call_service(&app, request.to_request())
            .await
            .status();
        assert_eq!(status, StatusCode::NO_CONTENT);

        for required in [false, true] {
            auth.set_require_sign_in(required).await.unwrap();

            for request in [
                TestRequest::get().uri("/auth/devices"),
                set(&limited_uri, DeviceRights::Full),
                TestRequest::delete().uri(&full_uri),
                TestRequest::post().uri("/auth/magic-token"),
                TestRequest::post()
                    .uri("/auth/settings")
                    .set_json(AuthSettings {
                        require_sign_in: false,
                    }),
            ] {
                let request = request.insert_header(bearer(&limited)).to_request();
                let refused = match test::try_call_service(&app, request).await {
                    Ok(response) => response.into_parts().1.map_into_boxed_body(),
                    Err(e) => e.error_response(),
                };
                assert_eq!(refused.status(), StatusCode::FORBIDDEN);
                let reason = actix_web::body::to_bytes(refused.into_body())
                    .await
                    .unwrap();
                assert_eq!(reason, DeviceRights::Player.refusal());
            }

            // It may do what anyone may
            let request = TestRequest::get()
                .uri("/library")
                .insert_header(bearer(&limited));
            let result = test::try_call_service(&app, request.to_request()).await;
            assert_eq!(result.is_ok(), !required);
        }

        // The last one that manages the others stays
        for request in [
            set(&full_uri, DeviceRights::Player),
            TestRequest::delete().uri(&full_uri),
        ] {
            let request = request.insert_header(bearer(&full)).to_request();
            let status = test::call_service(&app, request).await.status();
            assert_eq!(status, StatusCode::CONFLICT);
        }

        // Every device may sign itself out
        let request = TestRequest::delete()
            .uri(&limited_uri)
            .insert_header(bearer(&limited));
        let status = test::call_service(&app, request.to_request())
            .await
            .status();
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    #[test_log::test(actix_web::test)]
    async fn a_device_gets_the_rights_it_was_approved_with() {
        let auth = device_auth().await;
        auth.set_require_sign_in(true).await.unwrap();
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(auth.clone()))
                .service(bind_services(web::scope("/auth")))
                .wrap(
                    DeviceAuthMiddleware::new(auth.clone()).with_rights(|_, route| {
                        if route == moosicbox_auth_models::RIGHTS_PATH {
                            DeviceRights::ListenOnly
                        } else {
                            DeviceRights::Full
                        }
                    }),
                ),
        )
        .await;
        let owner = auth.sign_in("Laptop").await.unwrap().access_token;

        for (query, rights) in [
            ("?rights=LISTEN_ONLY", DeviceRights::ListenOnly),
            ("?rights=PLAYER", DeviceRights::Player),
            // As an app from before there were rights approves it
            ("", DeviceRights::Full),
        ] {
            let origin = PairingOrigin::new(None, false);
            let pairing = auth.start_pairing("Phone", None, origin).unwrap();
            let approve = |query| {
                let code = &pairing.user_code;
                TestRequest::post()
                    .uri(&format!("/auth/devices/pending/{code}/approve{query}"))
                    .insert_header(("authorization", owner.as_str()))
                    .to_request()
            };
            let status = test::call_service(&app, approve("?rights=ALL"))
                .await
                .status();
            assert_eq!(status, StatusCode::BAD_REQUEST);
            let status = test::call_service(&app, approve(query)).await.status();
            assert_eq!(status, StatusCode::NO_CONTENT);

            let tokens = auth.poll(&pairing.device_code).await.unwrap();
            let request = TestRequest::get()
                .uri(moosicbox_auth_models::RIGHTS_PATH)
                .insert_header(("authorization", tokens.access_token));
            let own: Rights = test::call_and_read_body_json(&app, request.to_request()).await;
            assert_eq!(own.rights, rights);
        }
    }

    #[test_log::test(actix_web::test)]
    async fn a_renderer_reads_the_file_it_was_given_and_nothing_else() {
        let auth = device_auth().await;
        auth.set_require_sign_in(true).await.unwrap();
        let bearer = format!(
            "Bearer {}",
            auth.sign_in("Phone").await.unwrap().access_token
        );
        let app = server!(auth);
        let sign = |url: &str| {
            TestRequest::post()
                .uri("/auth/media-urls")
                .set_json(MediaUrls {
                    urls: vec![url.to_string()],
                })
        };
        let file = "http://server:8000/files/media?type=track&id=1";

        let request = sign(file).insert_header(("authorization", bearer.as_str()));
        let signed: MediaUrls = test::call_and_read_body_json(&app, request.to_request()).await;
        let signed = signed.urls[0].strip_prefix("http://server:8000").unwrap();

        let token = signed.split_once("&mediaToken=").unwrap().1;
        for (method, uri, status) in [
            (
                actix_web::http::Method::GET,
                signed.to_string(),
                StatusCode::OK,
            ),
            (
                actix_web::http::Method::HEAD,
                signed.to_string(),
                StatusCode::OK,
            ),
            (
                actix_web::http::Method::POST,
                signed.to_string(),
                StatusCode::UNAUTHORIZED,
            ),
            (
                actix_web::http::Method::GET,
                signed.replace("id=1", "id=2"),
                StatusCode::UNAUTHORIZED,
            ),
            (
                actix_web::http::Method::GET,
                format!("/library?mediaToken={token}"),
                StatusCode::UNAUTHORIZED,
            ),
            (
                actix_web::http::Method::GET,
                format!("/library?authorization={token}"),
                StatusCode::UNAUTHORIZED,
            ),
            (
                actix_web::http::Method::GET,
                "/files/media?type=track&id=1".to_string(),
                StatusCode::UNAUTHORIZED,
            ),
        ] {
            let request = TestRequest::default().method(method.clone()).uri(&uri);
            let answered = match test::try_call_service(&app, request.to_request()).await {
                Ok(response) => response.status(),
                Err(e) => e.as_response_error().status_code(),
            };
            assert_eq!(answered, status, "{method} {uri}");
        }

        // Only somebody signed in gets one, and only for files
        let result = test::try_call_service(&app, sign(file).to_request()).await;
        assert!(result.is_err());
        let request = sign("http://server:8000/library")
            .insert_header(("authorization", bearer.as_str()))
            .to_request();
        let status = test::call_service(&app, request).await.status();
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[test_log::test(actix_web::test)]
    async fn only_reading_below_a_public_prefix_needs_no_sign_in() {
        let auth = device_auth().await;
        auth.set_require_sign_in(true).await.unwrap();
        let app = test::init_service(
            App::new()
                .default_service(web::route().to(HttpResponse::Ok))
                .wrap(DeviceAuthMiddleware::new(auth).with_public_prefix("/openapi/")),
        )
        .await;

        for (request, is_public) in [
            (TestRequest::get().uri("/openapi/swagger-ui/"), true),
            (TestRequest::post().uri("/openapi/swagger-ui/"), false),
            (TestRequest::get().uri("/openapi-other"), false),
            (TestRequest::get().uri("/library"), false),
        ] {
            let result = test::try_call_service(&app, request.to_request()).await;
            assert_eq!(result.is_ok(), is_public);
        }
    }

    #[test_log::test(actix_web::test)]
    async fn requiring_sign_in_turns_away_requests_without_a_token() {
        let auth = device_auth().await;
        let app = server!(auth);

        // Open while it's off
        let request = TestRequest::get().uri("/library").to_request();
        assert_eq!(
            test::call_service(&app, request).await.status(),
            StatusCode::OK
        );

        // Turning it on needs sign-in, so nobody locks everyone out
        let request = TestRequest::post()
            .uri("/auth/settings")
            .set_json(AuthSettings {
                require_sign_in: true,
            })
            .to_request();
        let status = test::call_service(&app, request).await.status();
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let pairing = auth
            .start_pairing(
                "Laptop",
                None,
                PairingOrigin::new(Some("127.0.0.1".parse().unwrap()), true),
            )
            .unwrap();
        let tokens = auth.poll(&pairing.device_code).await.unwrap();

        let request = TestRequest::post()
            .uri("/auth/settings")
            .insert_header(("authorization", format!("Bearer {}", tokens.access_token)))
            .set_json(AuthSettings {
                require_sign_in: true,
            })
            .to_request();
        let settings: AuthSettings = test::call_and_read_body_json(&app, request).await;
        assert!(settings.require_sign_in);

        let request = TestRequest::get().uri("/library").to_request();
        let error = test::try_call_service(&app, request).await.err().unwrap();
        let response = error.error_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(
            response
                .headers()
                .get("www-authenticate")
                .is_some_and(|value| value.to_str().unwrap().starts_with("Bearer"))
        );

        // Headers, query parameters (for images and WebSockets) and the
        // server's own requests all sign in
        let request = TestRequest::get()
            .uri("/library")
            .insert_header(("authorization", format!("bearer {}", tokens.access_token)))
            .to_request();
        assert_eq!(
            test::call_service(&app, request).await.status(),
            StatusCode::OK
        );
        let request = TestRequest::get()
            .uri(&format!("/library?authorization={}", tokens.access_token))
            .to_request();
        assert_eq!(
            test::call_service(&app, request).await.status(),
            StatusCode::OK
        );
        let [secret, full] = crate::internal_headers(DeviceRights::Full).unwrap();
        let request = TestRequest::get()
            .uri("/library")
            .insert_header(secret)
            .insert_header(full)
            .to_request();
        assert_eq!(
            test::call_service(&app, request).await.status(),
            StatusCode::OK
        );

        // Pairing and tokens stay open
        let request = from("203.0.113.9:4000")
            .method(actix_web::http::Method::POST)
            .uri("/auth/device/code")
            .set_form([("name", "Phone")])
            .to_request();
        assert_eq!(
            test::call_service(&app, request).await.status(),
            StatusCode::OK
        );
        let request = TestRequest::post()
            .uri("/auth/token")
            .set_json(TokenRequest::refresh_token(tokens.refresh_token))
            .to_request();
        assert_eq!(
            test::call_service(&app, request).await.status(),
            StatusCode::OK
        );
    }
}
