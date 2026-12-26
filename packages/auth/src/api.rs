//! HTTP API endpoints for authentication operations.
//!
//! This module provides Actix-web endpoints for creating and retrieving magic tokens,
//! which enable temporary credential exchange for authentication. These endpoints are
//! only available when the `api` feature is enabled.
//!
//! # Endpoints
//!
//! * `POST /magic-token` - Create a new magic token
//! * `GET /magic-token` - Retrieve credentials from a magic token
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
    Either, HttpRequest, HttpResponse, Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    error::{ErrorInternalServerError, ErrorNotFound, ErrorUnauthorized},
    route,
    web::{self, Json},
};
use moosicbox_auth_models::{
    AuthSettings, DeviceAuthorizationRequest, Devices, TokenErrorCode, TokenErrorResponse,
    TokenRequest,
};
use moosicbox_middleware::tunnel_info::TunnelInfo;
use serde::Deserialize;
use serde_json::{Value, json};
use switchy_database::config::ConfigDatabase;
use url::form_urlencoded;

use crate::{
    DeviceAuth, NonTunnelRequestAuthorized, PairingError, PairingOrigin, SignedIn, SignedInOrLocal,
    TokenError, create_magic_token, get_credentials_from_magic_token, middleware::came_directly,
};

/// Binds authentication API endpoints to an Actix-web scope.
///
/// This function registers the magic token endpoints for creating and retrieving
/// authentication credentials, and the device sign-in endpoints: pairing,
/// tokens, and managing signed-in devices. Those need a [`DeviceAuth`] in the
/// app's data (`web::Data<DeviceAuth>`).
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
        .service(revoke_device_endpoint)
        .service(auth_settings_endpoint)
        .service(update_auth_settings_endpoint)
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
        revoke_device_endpoint,
        auth_settings_endpoint,
        update_auth_settings_endpoint,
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
        moosicbox_auth_models::AuthSettings,
    ))
)]
pub struct Api;

/// Query parameters for retrieving credentials from a magic token.
///
/// Used with the `GET /magic-token` endpoint to exchange a magic token
/// for client credentials.
#[derive(Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct MagicTokenQuery {
    /// The magic token to exchange for credentials.
    magic_token: String,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        get,
        path = "/magic-token",
        description = "Get the credentials associated with a magic token",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("magicToken" = String, Query,
                description = "The magic token to fetch the credentials for"),
        ),
        responses(
            (status = 200, description = "The credentials for the magic token", body = Value)
        )
    )
)]
#[route("/magic-token", method = "GET")]
/// Endpoint to retrieve client credentials from a magic token.
///
/// Returns the client ID and access token associated with the provided magic token.
/// The magic token is consumed after successful retrieval.
///
/// # Errors
///
/// * If the magic token is invalid or expired
/// * If database operations fail
pub async fn get_magic_token_endpoint(
    query: web::Query<MagicTokenQuery>,
    db: ConfigDatabase,
) -> Result<Json<Value>> {
    if let Some((client_id, access_token)) =
        get_credentials_from_magic_token(&db, &query.magic_token)
            .await
            .map_err(|e| {
                log::error!("Failed to get magic token: {e:?}");
                ErrorInternalServerError("Failed to get magic token")
            })?
    {
        Ok(Json(
            json!({"clientId": client_id, "accessToken": access_token}),
        ))
    } else {
        log::warn!("Unauthorized get magic-token request");
        Err(ErrorUnauthorized("Unauthorized"))
    }
}

/// Query parameters for creating a magic token.
///
/// Used with the `POST /magic-token` endpoint to create a new magic token
/// for temporary credential exchange.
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
            (status = 401, description = "Neither signed in nor from the server's own machine")
        )
    )
)]
#[route("/magic-token", method = "POST")]
/// Endpoint to create a new magic token for authentication.
///
/// Creates a magic token that can be exchanged for client credentials.
/// If a host is provided, returns a complete URL with the token embedded.
/// Only signed-in requests and programs on the server's own machine can create
/// one, whether or not the server requires sign-in.
///
/// # Errors
///
/// * If the request is neither signed in nor from the server's own machine
/// * If database operations fail
/// * If tunnel synchronization fails
pub async fn create_magic_token_endpoint(
    _: NonTunnelRequestAuthorized,
    _: SignedInOrLocal,
    query: web::Query<CreateMagicTokenQuery>,
    tunnel_info: TunnelInfo,
    db: ConfigDatabase,
) -> Result<Json<Value>> {
    let token = create_magic_token(&db, tunnel_info.host())
        .await
        .map_err(|e| {
            log::error!("Failed to create magic token: {e:?}");
            ErrorInternalServerError("Failed to create magic token")
        })?;

    let mut query_string = form_urlencoded::Serializer::new(String::new());

    query_string.append_pair("magicToken", &token);

    if let Some(tunnel_host) = tunnel_info.host() {
        query_string.append_pair("apiUrl", &tunnel_host);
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
        description = "Start pairing a new device (RFC 8628 device authorization). The device shows the user code and asks for tokens with the device code while a signed-in device approves it. The server's first device is approved at once when it's on the server's network or gives the setup code from the server's log.",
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

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        post,
        path = "/devices/pending/{userCode}/approve",
        description = "Approve the device waiting to pair with this code. Needs sign-in.",
        params(("userCode" = String, Path, description = "The code the new device shows")),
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
    auth: web::Data<DeviceAuth>,
) -> Result<HttpResponse> {
    if auth.approve(&path) {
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

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Auth"],
        delete,
        path = "/devices/{id}",
        description = "Sign a device out. Its tokens stop working at once. Needs sign-in.",
        params(("id" = String, Path, description = "The device's ID")),
        responses(
            (status = 204, description = "Signed out"),
            (status = 401, description = "Not signed in"),
            (status = 404, description = "No signed-in device has that ID"),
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
/// * If the device can't be updated
pub async fn revoke_device_endpoint(
    _: SignedIn,
    path: web::Path<String>,
    auth: web::Data<DeviceAuth>,
) -> Result<HttpResponse> {
    let revoked = auth.revoke_device(&path).await.map_err(|e| {
        log::error!("Failed to sign out a device: {e:?}");
        ErrorInternalServerError("Failed to sign out the device")
    })?;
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
    use switchy_schema_test_utils::MigrationTestBuilder;

    use super::*;
    use crate::DeviceAuthMiddleware;

    async fn device_auth() -> DeviceAuth {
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
        DeviceAuth::init(db, None).await.unwrap()
    }

    /// A server with the device endpoints, the middleware, and a private
    /// `/library` route.
    macro_rules! server {
        ($auth:expr) => {
            test::init_service(
                App::new()
                    .app_data(web::Data::new($auth.clone()))
                    .service(
                        web::scope("/auth")
                            .service(device_authorization_endpoint)
                            .service(token_endpoint)
                            .service(devices_endpoint)
                            .service(approve_device_endpoint)
                            .service(deny_device_endpoint)
                            .service(revoke_device_endpoint)
                            .service(auth_settings_endpoint)
                            .service(update_auth_settings_endpoint),
                    )
                    .route("/library", web::get().to(HttpResponse::Ok))
                    .wrap(DeviceAuthMiddleware::new($auth.clone())),
            )
            .await
        };
    }

    #[test_log::test(actix_web::test)]
    async fn only_this_machine_or_someone_signed_in_creates_magic_tokens() {
        let auth = device_auth().await;
        let app = test::init_service(
            App::new()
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
            create("127.0.0.1:5000").insert_header(("x-forwarded-for", "203.0.113.9")),
            create("127.0.0.1:5000").insert_header(("origin", "https://example.com")),
        ] {
            let status = test::call_service(&app, request.to_request())
                .await
                .status();
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }

        let secret = crate::internal_auth_secret().unwrap();
        for request in [
            create("127.0.0.1:5000"),
            create("[::ffff:127.0.0.1]:5000"),
            create("192.168.1.10:5000").insert_header((crate::INTERNAL_AUTH_HEADER, secret)),
        ] {
            let status = test::call_service(&app, request.to_request())
                .await
                .status();
            assert_ne!(status, StatusCode::UNAUTHORIZED);
        }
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
    async fn requiring_sign_in_turns_away_requests_without_a_token() {
        let auth = device_auth().await;
        let app = server!(auth);

        // Open until it's turned on, so existing installs keep working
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
        let request = TestRequest::get()
            .uri("/library")
            .insert_header((
                crate::INTERNAL_AUTH_HEADER,
                crate::internal_auth_secret().unwrap(),
            ))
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
