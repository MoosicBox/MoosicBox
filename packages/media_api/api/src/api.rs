//! HTTP endpoint handlers for media sources, music and video alike.
//!
//! * `GET /media-api`: every source the profile has, with its state
//! * `POST /media-api/auth`, `DELETE /media-api/auth`: sign in and out
//! * `POST /media-api/settings`: save a source's settings
//! * `GET /media-api/search`: search every source, music and video

use std::collections::BTreeMap;

use actix_web::{
    Result, Scope,
    dev::{ConnectionInfo, ServiceFactory, ServiceRequest},
    error::{ErrorBadRequest, ErrorInternalServerError, ErrorNotFound},
    route,
    web::{self, Json},
};
use moosicbox_auth_models::DeviceRights;
use moosicbox_media_api::{MediaApis, MediaSource};
use moosicbox_music_api::models::search::api::ApiSearchResultsResponse;
use moosicbox_music_models::ApiSource;
use moosicbox_paging::Page;
use serde::Deserialize;

use crate::models::{AccountDetails, ApiMediaApi, AuthValues, convert_to_api_media_api};

/// Binds the media API endpoints to an Actix-Web scope (usually
/// `/media-api`).
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(media_apis_endpoint)
        .service(auth_media_api_endpoint)
        .service(logout_media_api_endpoint)
        .service(settings_media_api_endpoint)
        .service(search_media_apis_endpoint)
}

/// `OpenAPI` specification for the media API endpoints.
#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "MediaApi")),
    paths(
        media_apis_endpoint,
        auth_media_api_endpoint,
        logout_media_api_endpoint,
        settings_media_api_endpoint,
        search_media_apis_endpoint,
    ),
    components(schemas(
        ApiMediaApi,
        AuthValues,
        crate::models::AuthMethod,
        crate::models::ApiSecretField,
        crate::models::AuthState,
        crate::models::AccountDetails,
    ))
)]
pub struct Api;

/// Looks the source named `api_source` up in `media_apis`.
fn media_source(media_apis: &MediaApis, api_source: &str) -> Result<MediaSource> {
    let api_source = ApiSource::try_from(api_source)
        .map_err(|e| ErrorBadRequest(format!("Invalid apiSource: {e:?}")))?;
    media_apis
        .source(&api_source)
        .ok_or_else(|| ErrorNotFound(format!("Source '{api_source}' not found")))
}

/// What the HTTP API says about `source`.
async fn listed(source: &MediaSource) -> Result<Json<ApiMediaApi>> {
    Ok(Json(
        convert_to_api_media_api(source)
            .await
            .map_err(ErrorInternalServerError)?,
    ))
}

/// `source` for those who can't manage it: without whose account it uses, and
/// how it's set up.
fn without_account(source: ApiMediaApi) -> ApiMediaApi {
    ApiMediaApi {
        account: None,
        account_details: AccountDetails::default(),
        settings: vec![],
        ..source
    }
}

/// Query parameters for listing the media sources.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetMediaApis {
    /// Starting offset for pagination (default: 0)
    offset: Option<u32>,
    /// Maximum number of items to return (default: 30)
    limit: Option<u32>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["MediaApi"],
        get,
        path = "",
        description = "Get the media sources the profile has, music and video",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses(
            (
                status = 200,
                description = "A paginated response of the media sources",
                body = Value,
            )
        )
    )
)]
#[route("", method = "GET")]
/// Lists the profile's media sources, music and video, with their state. A
/// device without full rights doesn't get their accounts and settings.
///
/// # Errors
///
/// * Returns a 400 error if the profile is missing or unknown
/// * Returns a 500 error if querying a source's state fails
///
/// # Panics
///
/// * If there are more than `u32::MAX` sources
pub async fn media_apis_endpoint(
    query: web::Query<GetMediaApis>,
    media_apis: MediaApis,
    rights: Option<web::ReqData<DeviceRights>>,
) -> Result<Json<Page<ApiMediaApi>>> {
    let is_full = rights.is_none_or(|rights| *rights == DeviceRights::Full);
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(30);
    let sources = media_apis.media_sources();
    let total = u32::try_from(sources.len()).unwrap();
    let listed = futures::future::join_all(
        sources
            .iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(convert_to_api_media_api),
    )
    .await
    .into_iter()
    .collect::<Result<Vec<_>, _>>()
    .map_err(ErrorInternalServerError)?;
    let listed = if is_full {
        listed
    } else {
        listed.into_iter().map(without_account).collect()
    };

    Ok(Json(Page::WithTotal {
        items: listed,
        offset,
        limit,
        total,
    }))
}

/// Query parameters naming a media source.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaApiQuery {
    /// The source. Read as text so an unknown source is a bad request.
    api_source: String,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["MediaApi"],
        post,
        path = "/auth",
        description = "Sign in to a media source",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("apiSource" = ApiSource, Query, description = "The source to sign in to"),
        ),
        request_body(content = AuthValues, content_type = "application/x-www-form-urlencoded"),
        responses(
            (
                status = 200,
                description = "The source's updated state",
                body = ApiMediaApi,
            )
        )
    )
)]
#[route("/auth", method = "POST")]
#[cfg_attr(not(feature = "_auth"), allow(unreachable_code, unused))]
/// Signs in to a media source with the values its sign-in method takes:
/// a username and password, starting or finishing a device approval, or a
/// filled-in secret form.
///
/// # Errors
///
/// * Returns a 404 error if the source is not found
/// * Returns a 400 error if the source doesn't sign in that way, or a secret
///   form's values don't fit the form
/// * Returns a 500 error if signing in fails
///
/// # Examples
///
/// ```text
/// POST /media-api/auth?apiSource=Youtube
/// moosicbox-profile: default
/// Content-Type: application/x-www-form-urlencoded
///
/// type=secret&cookies=%23+Netscape+HTTP+Cookie+File...
/// ```
pub async fn auth_media_api_endpoint(
    #[cfg_attr(not(feature = "auth-poll"), allow(unused_variables))] connection: ConnectionInfo,
    query: web::Query<MediaApiQuery>,
    form: web::Form<AuthValues>,
    media_apis: MediaApis,
) -> Result<Json<ApiMediaApi>> {
    let source = media_source(&media_apis, &query.api_source)?;
    let auth = source
        .auth()
        .ok_or_else(|| ErrorBadRequest("Auth not supported"))?;

    match form.into_inner() {
        #[cfg_attr(not(feature = "auth-username-password"), allow(unused_variables))]
        AuthValues::UsernamePassword { username, password } => {
            #[cfg(not(feature = "auth-username-password"))]
            return Err(ErrorBadRequest("Auth not supported"));

            #[cfg(feature = "auth-username-password")]
            {
                let user_pass_auth = auth
                    .clone()
                    .into_username_password()
                    .ok_or_else(|| ErrorBadRequest("Auth not supported"))?;

                auth.attempt_login(move |_| {
                    let user_pass_auth = user_pass_auth.clone();
                    let username = username.clone();
                    let password = password.clone();
                    async move { user_pass_auth.login(username, password).await }
                })
                .await
                .map_err(ErrorInternalServerError)?;
            }
        }
        AuthValues::Poll => {
            #[cfg(not(feature = "auth-poll"))]
            return Err(ErrorBadRequest("Auth not supported"));

            // Answers right away with the verification page in the auth
            // state; the login finishes in the background once approved
            #[cfg(feature = "auth-poll")]
            {
                if auth.as_poll().is_none() {
                    return Err(ErrorBadRequest("Auth not supported"));
                }

                // A browser on the asking device reaches this server where
                // that device did, for sources that redirect back here
                let request = moosicbox_api_auth::poll::AuthorizationRequest {
                    server_url: Some(format!("{}://{}", connection.scheme(), connection.host())),
                };

                auth.begin_poll_login(request)
                    .await
                    .map_err(ErrorInternalServerError)?;
            }
        }
        #[cfg_attr(not(feature = "auth-poll"), allow(unused_variables))]
        AuthValues::PastedUrl { url } => {
            #[cfg(not(feature = "auth-poll"))]
            return Err(ErrorBadRequest("Auth not supported"));

            // Finishes the login in progress, which completes in the background
            #[cfg(feature = "auth-poll")]
            auth.complete_poll_login(url.trim())
                .await
                .map_err(ErrorBadRequest)?;
        }
        #[cfg_attr(not(feature = "auth-secret"), allow(unused_variables))]
        AuthValues::Secret { values } => {
            #[cfg(not(feature = "auth-secret"))]
            return Err(ErrorBadRequest("Auth not supported"));

            #[cfg(feature = "auth-secret")]
            {
                let form = auth
                    .as_secret()
                    .ok_or_else(|| ErrorBadRequest("Auth not supported"))?;
                // Values that don't fit the form are the client's mistake
                let values = form.validate(values).map_err(ErrorBadRequest)?;

                auth.submit_secret(values)
                    .await
                    .map_err(ErrorInternalServerError)?;
            }
        }
    }

    listed(&source).await
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["MediaApi"],
        delete,
        path = "/auth",
        description = "Sign out of a media source",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("apiSource" = ApiSource, Query, description = "The source to sign out of"),
        ),
        responses(
            (
                status = 200,
                description = "The source's updated state",
                body = ApiMediaApi,
            )
        )
    )
)]
#[route("/auth", method = "DELETE")]
/// Signs out of a media source, forgetting its stored credentials.
///
/// # Errors
///
/// * Returns a 404 error if the source is not found
/// * Returns a 400 error if the source has no sign-in or can't sign out
/// * Returns a 500 error if forgetting the credentials fails
pub async fn logout_media_api_endpoint(
    query: web::Query<MediaApiQuery>,
    media_apis: MediaApis,
) -> Result<Json<ApiMediaApi>> {
    let source = media_source(&media_apis, &query.api_source)?;
    let auth = source
        .auth()
        .filter(|auth| auth.can_logout())
        .ok_or_else(|| ErrorBadRequest("Sign out not supported"))?;

    auth.logout().await.map_err(ErrorInternalServerError)?;

    listed(&source).await
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["MediaApi"],
        post,
        path = "/settings",
        description = "Save a media source's settings, from a form of values by setting name",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("apiSource" = ApiSource, Query, description = "The source whose settings to save"),
        ),
        responses(
            (
                status = 200,
                description = "The source's updated state",
                body = ApiMediaApi,
            )
        )
    )
)]
#[route("/settings", method = "POST")]
/// Saves a media source's settings from a form of values by setting name.
///
/// # Errors
///
/// * Returns a 404 error if the source is not found
/// * Returns a 400 error if the source has no settings or rejects the values
pub async fn settings_media_api_endpoint(
    query: web::Query<MediaApiQuery>,
    form: web::Form<BTreeMap<String, String>>,
    media_apis: MediaApis,
) -> Result<Json<ApiMediaApi>> {
    let source = media_source(&media_apis, &query.api_source)?;

    source
        .set_settings(form.into_inner())
        .await
        .map_err(ErrorBadRequest)?;

    listed(&source).await
}

/// Query parameters for searching the media sources.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchMediaApis {
    /// The search query string
    query: String,
    /// Comma-separated list of sources to search (every source that
    /// searches if not specified)
    api_source: Option<String>,
    /// Starting offset for pagination
    offset: Option<u32>,
    /// Maximum number of results to return
    limit: Option<u32>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["MediaApi"],
        get,
        path = "/search",
        description = "Search the media sources, music and video",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("query" = String, Query, description = "The search query"),
            ("apiSource" = Option<String>, Query, description = "The source(s) to search"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses(
            (
                status = 200,
                description = "Each searched source's results: artists, albums, tracks, videos, channels, and video playlists",
                body = Value,
            )
        )
    )
)]
#[route("/search", method = "GET")]
/// Searches every source that searches (or the ones asked for), music and
/// video alike. Results are grouped by source; a source offering both
/// kinds lists its music results, then its video results.
///
/// # Errors
///
/// * Returns a 400 error if the profile is missing or a source is invalid
/// * Returns a 500 error if any search fails
///
/// # Examples
///
/// ```text
/// GET /media-api/search?query=radiohead&apiSource=Qobuz,Youtube&offset=0&limit=20
/// moosicbox-profile: default
/// ```
pub async fn search_media_apis_endpoint(
    query: web::Query<SearchMediaApis>,
    media_apis: MediaApis,
) -> Result<Json<BTreeMap<ApiSource, ApiSearchResultsResponse>>> {
    let api_sources = query
        .api_source
        .as_ref()
        .map(|x| {
            x.split(',')
                .map(std::convert::TryInto::try_into)
                .collect::<Result<Vec<ApiSource>, _>>()
                .map_err(|e| ErrorBadRequest(format!("Invalid apiSource: {e:?}")))
        })
        .transpose()?;

    let results = media_apis
        .search(
            &query.query,
            api_sources.as_deref(),
            query.offset,
            query.limit,
        )
        .await
        .map_err(ErrorInternalServerError)?;

    Ok(Json(results))
}
