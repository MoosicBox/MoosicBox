//! HTTP endpoint handlers for music API operations.
//!
//! This module provides Actix-Web route handlers for what only music sources do: library
//! scanning, new releases, and lyrics. Listing sources, signing in and out, settings, and
//! search are shared with video sources and live under `/media-api`
//! (`moosicbox_media_api_api`). All endpoints are profile-aware and operate within the
//! context of a `MoosicBox` profile.

use actix_web::{
    Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    error::{ErrorBadRequest, ErrorInternalServerError, ErrorNotFound, ErrorUnauthorized},
    route,
    web::{self, Json},
};
use moosicbox_media_api::{MediaApis, MediaSource};
use moosicbox_media_api_api::models::{ApiMediaApi, convert_to_api_media_api};
#[cfg(feature = "openapi")]
use moosicbox_music_models::lyrics::{LyricsLine, LyricsSource};
use moosicbox_music_models::{ApiSource, api::ApiAlbum, id::Id, lyrics::Lyrics};
use moosicbox_paging::Page;
use moosicbox_profiles::api::ProfileName;
use serde::Deserialize;

/// Binds music API HTTP endpoints to an Actix-Web scope (usually `/music-api`).
///
/// # Examples
///
/// ```rust,ignore
/// use actix_web::web;
/// use moosicbox_music_api_api::api::bind_services;
///
/// let scope = web::scope("/music-api");
/// let scope = bind_services(scope);
/// # let _ = scope;
/// ```
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(scan_music_api_endpoint)
        .service(enable_scan_origin_music_api_endpoint)
        .service(new_releases_music_api_endpoint)
        .service(track_lyrics_endpoint)
}

/// `OpenAPI` specification for music API endpoints.
///
/// Provides `OpenAPI`/Swagger documentation for all music API-related endpoints.
#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "MusicApi")),
    paths(
        scan_music_api_endpoint,
        enable_scan_origin_music_api_endpoint,
        new_releases_music_api_endpoint,
        track_lyrics_endpoint,
    ),
    components(schemas(
        Lyrics,
        LyricsLine,
        LyricsSource,
    ))
)]
pub struct Api;

/// `api_source`'s APIs and its music API.
fn music_source(
    media_apis: &MediaApis,
    api_source: &str,
) -> Result<(
    MediaSource,
    std::sync::Arc<Box<dyn moosicbox_music_api::MusicApi>>,
)> {
    let api_source = parse_source(api_source)?;
    media_apis
        .source(&api_source)
        .and_then(|source| {
            let music_api = source.music()?.clone();
            Some((source, music_api))
        })
        .ok_or_else(|| ErrorNotFound(format!("MusicApi '{api_source}' not found")))
}

/// Parses a source named in a query; an unknown one is a bad request.
fn parse_source(source: &str) -> Result<ApiSource> {
    ApiSource::try_from(source).map_err(|e| ErrorBadRequest(format!("Invalid apiSource: {e:?}")))
}

/// What the HTTP API says about `source` (see `GET /media-api`).
async fn listed(source: &MediaSource) -> Result<Json<ApiMediaApi>> {
    Ok(Json(
        convert_to_api_media_api(source)
            .await
            .map_err(ErrorInternalServerError)?,
    ))
}

/// Query parameters for scanning a music API.
///
/// Specifies which music API source to scan.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanMusicApi {
    /// The music API source to scan
    api_source: String,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["MusicApi"],
        post,
        path = "/scan",
        description = "Scan a specific MusicApi",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("apiSource" = ApiSource, Query, description = "ApiSource to scan"),
        ),
        responses(
            (
                status = 200,
                description = "The updated state for the MusicApi that was scanned",
                body = ApiMediaApi,
            )
        )
    )
)]
#[route("/scan", method = "POST")]
/// Initiates a library scan for a specific music API.
///
/// This triggers the music API to scan and index its available content.
///
/// # Errors
///
/// * Returns a 404 error if the specified music API is not found
/// * Returns a 500 error if the scan operation fails
///
/// # Examples
///
/// ```text
/// POST /music-api/scan?apiSource=TIDAL
/// moosicbox-profile: default
/// ```
pub async fn scan_music_api_endpoint(
    query: web::Query<ScanMusicApi>,
    media_apis: MediaApis,
) -> Result<Json<ApiMediaApi>> {
    let (source, music_api) = music_source(&media_apis, &query.api_source)?;

    music_api.scan().await.map_err(ErrorInternalServerError)?;

    listed(&source).await
}

/// Query parameters for enabling scan for a music API.
///
/// Specifies which music API source to enable for library scanning.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnableScanMusicApi {
    /// The music API source to enable for scanning
    api_source: String,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["MusicApi"],
        post,
        path = "/scan-origins",
        description = "Enable a specific MusicApi scan origin",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("apiSource" = ApiSource, Query, description = "ApiSource to scan"),
        ),
        responses(
            (
                status = 200,
                description = "The updated state for the MusicApi that was enabled",
                body = ApiMediaApi,
            )
        )
    )
)]
#[route("/scan-origins", method = "POST")]
/// Enables library scanning for a specific music API.
///
/// This configures the music API to be included in library scan operations.
///
/// # Errors
///
/// * Returns a 404 error if the specified music API is not found
/// * Returns a 500 error if enabling the scan fails
///
/// # Examples
///
/// ```text
/// POST /music-api/scan-origins?apiSource=QOBUZ
/// moosicbox-profile: default
/// ```
pub async fn enable_scan_origin_music_api_endpoint(
    query: web::Query<EnableScanMusicApi>,
    media_apis: MediaApis,
) -> Result<Json<ApiMediaApi>> {
    let (source, music_api) = music_source(&media_apis, &query.api_source)?;

    music_api
        .enable_scan()
        .await
        .map_err(ErrorInternalServerError)?;

    listed(&source).await
}

/// Query parameters for a music API's new releases.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewReleasesMusicApi {
    /// The music API to list the new releases of
    api_source: String,
    /// Starting offset for pagination (default: 0)
    offset: Option<u32>,
    /// Maximum number of albums to return (default: 50)
    limit: Option<u32>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["MusicApi"],
        get,
        path = "/new-releases",
        description = "Get the albums a music API features as new releases",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("apiSource" = ApiSource, Query, description = "ApiSource to list the new releases of"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses(
            (
                status = 200,
                description = "A paginated response of the new release albums",
                body = Value,
            )
        )
    )
)]
#[route("/new-releases", method = "GET")]
/// Lists the albums a music API features as new releases, in the order the
/// service gives them.
///
/// # Errors
///
/// * Returns a 404 error if the specified music API is not found
/// * Returns a 400 error if the music API doesn't list new releases
/// * Returns a 401 error if the music API isn't signed in
/// * Returns a 500 error if fetching the new releases fails
///
/// # Examples
///
/// ```text
/// GET /music-api/new-releases?apiSource=QOBUZ&offset=0&limit=50
/// moosicbox-profile: default
/// ```
pub async fn new_releases_music_api_endpoint(
    query: web::Query<NewReleasesMusicApi>,
    media_apis: MediaApis,
) -> Result<Json<Page<ApiAlbum>>> {
    let api_source = parse_source(&query.api_source)?;
    let music_api = media_apis
        .music(&api_source)
        .ok_or_else(|| ErrorNotFound(format!("MusicApi '{api_source}' not found")))?;
    let name = api_source.to_string_display();

    if !music_api.supports_new_releases() {
        return Err(ErrorBadRequest(format!("{name} doesn't list new releases")));
    }
    if let Some(auth) = music_api.auth()
        && !auth
            .is_logged_in()
            .await
            .map_err(ErrorInternalServerError)?
    {
        return Err(ErrorUnauthorized(format!(
            "Sign in to {name} to see its new releases"
        )));
    }

    let albums = music_api
        .new_releases(query.offset.or(Some(0)), query.limit.or(Some(50)))
        .await
        .map_err(|e| ErrorInternalServerError(format!("Failed to fetch new releases: {e}")))?;

    Ok(Json(albums.page.map(Into::into)))
}

/// Query parameters for retrieving a track's lyrics.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetTrackLyrics {
    /// The track's ID on its source
    track_id: String,
    /// Where the track is from (default: the library). Read as text so an
    /// unknown source is a bad request rather than a failure.
    source: Option<String>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["MusicApi"],
        get,
        path = "/lyrics",
        description = "Get a track's lyrics, plain or time-synced",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackId" = String, Query, description = "The track's ID"),
            ("source" = Option<ApiSource>, Query, description = "Where the track is from"),
        ),
        responses(
            (
                status = 200,
                description = "The track's lyrics",
                body = Lyrics,
            ),
            (
                status = 404,
                description = "The track has no lyrics",
            )
        )
    )
)]
#[route("/lyrics", method = "GET")]
/// Retrieves a track's lyrics, plain or time-synced.
///
/// Library tracks' lyrics come from an `.lrc` file next to the audio file or
/// from its tags; other sources' from the service, where it has them.
///
/// # Errors
///
/// * Returns a 404 error if the profile or source is not found, or the track
///   has no lyrics
/// * Returns a 400 error if the source is unknown, or the track ID isn't
///   valid for the source
/// * Returns a 500 error if reading the lyrics fails
///
/// # Examples
///
/// ```text
/// GET /music-api/lyrics?trackId=123&source=Library
/// moosicbox-profile: default
/// ```
pub async fn track_lyrics_endpoint(
    query: web::Query<GetTrackLyrics>,
    profile_name: ProfileName,
) -> Result<Json<Lyrics>> {
    let source = query
        .source
        .as_deref()
        .map_or_else(|| Ok(ApiSource::library()), ApiSource::try_from)
        .map_err(|e| ErrorBadRequest(format!("Invalid source: {e:?}")))?;
    let track_id = Id::try_from_str(&query.track_id, &source)
        .map_err(|e| ErrorBadRequest(format!("Invalid trackId: {e:?}")))?;
    let profile_name: String = profile_name.into();
    let music_api = moosicbox_media_api::profiles::PROFILES
        .get(&profile_name)
        .ok_or_else(|| ErrorNotFound(format!("Missing profile '{profile_name}'")))?
        .music(&source)
        .ok_or_else(|| ErrorNotFound(format!("Missing music api for source '{source}'")))?;

    music_api
        .track_lyrics(&track_id)
        .await
        .map_err(|e| {
            log::error!("Failed to get lyrics for track {track_id} from {source}: {e:?}");
            ErrorInternalServerError("Failed to get the track's lyrics")
        })?
        .map(Json)
        .ok_or_else(|| ErrorNotFound("The track has no lyrics"))
}
