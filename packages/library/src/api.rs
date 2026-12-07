//! HTTP API endpoints for library operations.
//!
//! This module provides Actix-web HTTP endpoints for accessing library functionality
//! including querying artists, albums, and tracks, managing favorites, and searching
//! library content.

#![allow(clippy::needless_for_each)]
#![allow(clippy::module_name_repetitions)]

use std::sync::Arc;

use actix_web::{
    Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    error::{ErrorBadRequest, ErrorInternalServerError, ErrorNotFound, ErrorUnauthorized},
    route,
    web::{self, Json},
};
use moosicbox_auth::NonTunnelRequestAuthorized;
use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_media_api::MediaApis;
use moosicbox_music_api::SourceToMusicApi as _;
use moosicbox_music_api_models::{AlbumsRequest, search::api::ApiSearchResultsResponse};
use moosicbox_music_models::{
    AlbumSort, ApiSource, Track,
    api::ApiAlbum,
    id::{Id, parse_integer_ranges_to_ids},
};
use moosicbox_paging::{Page, PagingRequest};
use moosicbox_video_models::api::{ApiChannel, ApiVideo, ApiVideoPlaylist};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use strum_macros::{AsRefStr, EnumString};
use switchy_database::profiles::LibraryDatabase;

use crate::{
    ClearLibraryError, LibraryAddFavoriteAlbumError, LibraryAddFavoriteArtistError,
    LibraryAddFavoriteTrackError, LibraryAlbumError, LibraryAlbumOrder, LibraryAlbumOrderDirection,
    LibraryAlbumTracksError, LibraryAlbumType, LibraryArtist, LibraryArtistAlbumsError,
    LibraryArtistError, LibraryArtistOrder, LibraryArtistOrderDirection, LibraryAudioQuality,
    LibraryFavoriteAlbumsError, LibraryFavoriteArtistsError, LibraryFavoriteTracksError,
    LibraryRemoveFavoriteAlbumError, LibraryRemoveFavoriteArtistError,
    LibraryRemoveFavoriteTrackError, LibraryTrack, LibraryTrackError, LibraryTrackFileUrlError,
    LibraryTrackOrder, LibraryTrackOrderDirection, ReindexError, RemoveItemError, SearchType,
    SetHiddenError, add_favorite_album, add_favorite_artist, add_favorite_track, album,
    album_tracks, artist, artist_albums, clear_library, db, favorite_albums, favorite_artists,
    favorite_tracks, item_removal,
    models::{
        HiddenKind, LibraryItemKind,
        api::{ApiHiddenItems, ApiItemRemoval, ApiRemovedItems},
    },
    reindex_global_search_index, remove_favorite_album, remove_favorite_artist,
    remove_favorite_track, remove_item, search, set_hidden, track, track_file_url,
};

/// Binds all library API service endpoints to an Actix-web scope.
///
/// Returns the same scope with all library routes registered.
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(track_file_url_endpoint)
        .service(favorite_artists_endpoint)
        .service(add_favorite_artist_endpoint)
        .service(remove_favorite_artist_endpoint)
        .service(favorite_albums_endpoint)
        .service(add_favorite_album_endpoint)
        .service(remove_favorite_album_endpoint)
        .service(favorite_tracks_endpoint)
        .service(add_favorite_track_endpoint)
        .service(remove_favorite_track_endpoint)
        .service(artist_albums_endpoint)
        .service(album_tracks_endpoint)
        .service(album_endpoint)
        .service(artist_endpoint)
        .service(track_endpoint)
        .service(search_endpoint)
        .service(reindex_endpoint)
        .service(clear_library_endpoint)
        .service(hidden_endpoint)
        .service(hide_endpoint)
        .service(unhide_endpoint)
        .service(item_removal_endpoint)
        .service(remove_item_endpoint)
        .service(excluded_files_endpoint)
        .service(include_file_endpoint)
        .service(add_favorite_video_endpoint)
        .service(remove_favorite_video_endpoint)
        .service(add_favorite_channel_endpoint)
        .service(remove_favorite_channel_endpoint)
        .service(add_favorite_video_playlist_endpoint)
        .service(remove_favorite_video_playlist_endpoint)
}

#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "Library")),
    paths(
        track_file_url_endpoint,
        favorite_artists_endpoint,
        add_favorite_artist_endpoint,
        remove_favorite_artist_endpoint,
        favorite_albums_endpoint,
        add_favorite_album_endpoint,
        remove_favorite_album_endpoint,
        add_favorite_track_endpoint,
        remove_favorite_track_endpoint,
        favorite_tracks_endpoint,
        artist_albums_endpoint,
        album_tracks_endpoint,
        album_endpoint,
        artist_endpoint,
        track_endpoint,
        search_endpoint,
        reindex_endpoint,
        clear_library_endpoint,
        hidden_endpoint,
        hide_endpoint,
        unhide_endpoint,
        item_removal_endpoint,
        remove_item_endpoint,
        excluded_files_endpoint,
        include_file_endpoint,
        add_favorite_video_endpoint,
        remove_favorite_video_endpoint,
        add_favorite_channel_endpoint,
        remove_favorite_channel_endpoint,
        add_favorite_video_playlist_endpoint,
        remove_favorite_video_playlist_endpoint,
    ),
    components(schemas(
        LibraryTrackQuery,
        AlbumType,
        ApiArtist,
        ApiAlbum,
        ApiTrack,
        ApiLibraryArtist,
        ApiLibraryAlbum,
        ApiLibraryTrack,
        ApiSearchResultsResponse,
        ApiVideo,
        ApiChannel,
        ApiVideoPlaylist,
        moosicbox_music_api_models::search::api::ApiGlobalSearchResult,
        moosicbox_music_api_models::search::api::ApiGlobalArtistSearchResult,
        moosicbox_music_api_models::search::api::ApiGlobalAlbumSearchResult,
        moosicbox_music_api_models::search::api::ApiGlobalTrackSearchResult,
        LibraryArtistOrder,
        LibraryArtistOrderDirection,
        LibraryAlbumOrder,
        LibraryAlbumOrderDirection,
        LibraryTrackOrder,
        LibraryTrackOrderDirection,
        SearchType,
        LibraryAudioQuality,
        LibraryItemKind,
        ApiHiddenItems,
        ApiItemRemoval,
        ApiRemovedItems,
    ))
)]
/// `OpenAPI` documentation structure for the library API.
pub struct Api;

/// API representation of a library album.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiLibraryAlbum {
    /// Album ID.
    pub id: u64,
    /// Album artist name.
    pub artist: String,
    /// Artist ID.
    pub artist_id: u64,
    /// Whether the album has cover artwork.
    pub contains_cover: bool,
    /// Whether the album contains explicit content.
    pub explicit: bool,
    /// Album release date.
    pub date_released: Option<String>,
    /// Album title.
    pub title: String,
}

/// API representation of a track from any source.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[serde(tag = "type")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ApiTrack {
    /// A track from the local library.
    Library(ApiLibraryTrack),
}

impl From<LibraryTrack> for ApiTrack {
    fn from(value: LibraryTrack) -> Self {
        Self::Library(ApiLibraryTrack {
            id: value.id,
            number: value.number,
            album: value.album,
            album_id: value.album_id,
            artist: value.artist,
            artist_id: value.artist_id,
            contains_cover: value.artwork.is_some(),
            duration: value.duration,
            explicit: value.explicit,
            title: value.title,
        })
    }
}

/// API representation of a library track.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiLibraryTrack {
    /// Track ID.
    pub id: u64,
    /// Track number on album.
    pub number: u32,
    /// Album name.
    pub album: String,
    /// Album ID.
    pub album_id: u64,
    /// Artist name.
    pub artist: String,
    /// Artist ID.
    pub artist_id: u64,
    /// Whether the track has cover artwork.
    pub contains_cover: bool,
    /// Track duration in seconds.
    pub duration: f64,
    /// Whether the track contains explicit content.
    pub explicit: bool,
    /// Track title.
    pub title: String,
}

/// API representation of an artist from any source.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[serde(tag = "type")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ApiArtist {
    /// An artist from the local library.
    Library(ApiLibraryArtist),
}

impl From<LibraryArtist> for ApiArtist {
    fn from(value: LibraryArtist) -> Self {
        Self::Library(ApiLibraryArtist {
            id: value.id,
            contains_cover: value.cover.is_some(),
            title: value.title,
        })
    }
}

/// API representation of a library artist.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiLibraryArtist {
    /// Artist ID.
    pub id: u64,
    /// Whether the artist has cover artwork.
    pub contains_cover: bool,
    /// Artist name.
    pub title: String,
}

impl From<LibraryTrackFileUrlError> for actix_web::Error {
    fn from(e: LibraryTrackFileUrlError) -> Self {
        match e {
            LibraryTrackFileUrlError::NoFile => ErrorNotFound("Track file not found"),
            LibraryTrackFileUrlError::LibraryTrack(_) => ErrorInternalServerError(e.to_string()),
        }
    }
}

/// Query parameters for track file URL endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryTrackFileUrlQuery {
    /// Track ID.
    track_id: u64,
    /// Desired audio quality.
    audio_quality: LibraryAudioQuality,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        get,
        path = "/track/url",
        description = "Get track stream URL for the audio",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackId" = u64, Query, description = "The track ID"),
            ("audioQuality" = LibraryAudioQuality, Query, description = "Page offset"),
        ),
        responses(
            (
                status = 200,
                description = "The track URL",
                body = Value,
            )
        )
    )
)]
#[route("/track/url", method = "GET")]
/// Returns streamable URLs for a track at the requested quality.
///
/// # Errors
///
/// * If query deserialization fails
/// * If retrieving the track URL fails
pub async fn track_file_url_endpoint(
    query: web::Query<LibraryTrackFileUrlQuery>,
    db: LibraryDatabase,
) -> Result<Json<Value>> {
    Ok(Json(serde_json::json!({
        "urls": track_file_url(
            &db,
            query.audio_quality,
            &query.track_id.into(),

        )
        .await?,
    })))
}

impl From<LibraryFavoriteAlbumsError> for actix_web::Error {
    fn from(err: LibraryFavoriteAlbumsError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

/// Query parameters for favorite albums endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFavoriteAlbumsQuery {
    /// Page offset.
    offset: Option<u32>,
    /// Page limit.
    limit: Option<u32>,
    /// Sort order.
    order: Option<LibraryAlbumOrder>,
    /// Sort direction.
    order_direction: Option<LibraryAlbumOrderDirection>,
    /// Whether to list hidden albums too.
    include_hidden: Option<bool>,
}

/// Which hidden items a listing keeps, from its `includeHidden` parameter.
fn listed_hidden(include_hidden: Option<bool>) -> db::Hidden {
    if include_hidden == Some(true) {
        db::Hidden::Include
    } else {
        db::Hidden::Exclude
    }
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        get,
        path = "/favorites/albums",
        description = "List favorite albums",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
            ("order" = Option<LibraryAlbumOrder>, Query, description = "Sort order"),
            ("orderDirection" = Option<LibraryAlbumOrderDirection>, Query, description = "Sort order direction"),
            ("includeHidden" = Option<bool>, Query, description = "List hidden albums, and the albums of hidden artists, too"),
        ),
        responses(
            (
                status = 200,
                description = "Page of album metadata",
                body = Value,
            )
        )
    )
)]
#[route("/favorites/albums", method = "GET")]
/// Returns favorite albums with optional pagination and sorting.
///
/// # Errors
///
/// * If query deserialization fails
/// * If retrieving favorite albums fails
pub async fn favorite_albums_endpoint(
    query: web::Query<LibraryFavoriteAlbumsQuery>,
    db: LibraryDatabase,
) -> Result<Json<Page<ApiAlbum>>> {
    Ok(Json(
        favorite_albums(
            &db,
            &AlbumsRequest {
                sort: match (query.order, query.order_direction) {
                    (None, None) => None,
                    (None, Some(direction)) => Some(match direction {
                        LibraryAlbumOrderDirection::Asc => AlbumSort::ReleaseDateAsc,
                        LibraryAlbumOrderDirection::Desc => AlbumSort::ReleaseDateDesc,
                    }),
                    (Some(order), None) => Some(match order {
                        LibraryAlbumOrder::Date => AlbumSort::ReleaseDateDesc,
                    }),
                    (Some(order), Some(direction)) => Some(match (order, direction) {
                        (LibraryAlbumOrder::Date, LibraryAlbumOrderDirection::Asc) => {
                            AlbumSort::ReleaseDateAsc
                        }
                        (LibraryAlbumOrder::Date, LibraryAlbumOrderDirection::Desc) => {
                            AlbumSort::ReleaseDateDesc
                        }
                    }),
                },
                page: if query.offset.is_some() || query.limit.is_some() {
                    Some(PagingRequest {
                        offset: query.offset.unwrap_or(0),
                        limit: query.limit.unwrap_or(10),
                    })
                } else {
                    None
                },
                include_hidden: query.include_hidden == Some(true),
                ..Default::default()
            },
        )
        .await?
        .ok_try_into_map_err(|e| LibraryFavoriteAlbumsError::RequestFailed(format!("{e:?}")))?
        .into(),
    ))
}

impl From<LibraryFavoriteArtistsError> for actix_web::Error {
    fn from(err: LibraryFavoriteArtistsError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

/// Query parameters for favorite artists endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFavoriteArtistsQuery {
    /// Page offset.
    offset: Option<u32>,
    /// Page limit.
    limit: Option<u32>,
    /// Sort order.
    order: Option<LibraryArtistOrder>,
    /// Sort direction.
    order_direction: Option<LibraryArtistOrderDirection>,
    /// Whether to list hidden artists too.
    include_hidden: Option<bool>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        get,
        path = "/favorites/artists",
        description = "List favorite artists",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
            ("order" = Option<LibraryArtistOrder>, Query, description = "Sort order"),
            ("orderDirection" = Option<LibraryArtistOrderDirection>, Query, description = "Sort order direction"),
            ("includeHidden" = Option<bool>, Query, description = "List hidden artists too"),
        ),
        responses(
            (
                status = 200,
                description = "Page of artist metadata",
                body = Value,
            )
        )
    )
)]
#[route("/favorites/artists", method = "GET")]
/// Returns favorite artists with optional pagination and sorting.
///
/// # Errors
///
/// * If query deserialization fails
/// * If retrieving favorite artists fails
pub async fn favorite_artists_endpoint(
    query: web::Query<LibraryFavoriteArtistsQuery>,
    db: LibraryDatabase,
) -> Result<Json<Page<ApiArtist>>> {
    let artist: Page<LibraryArtist> = favorite_artists(
        &db,
        query.offset,
        query.limit,
        query.order,
        query.order_direction,
        listed_hidden(query.include_hidden),
    )
    .await?
    .into();

    Ok(Json(artist.into()))
}

impl From<LibraryAddFavoriteArtistError> for actix_web::Error {
    fn from(err: LibraryAddFavoriteArtistError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

/// Query parameters for adding favorite artist endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryAddFavoriteArtistsQuery {
    /// Artist ID.
    artist_id: u64,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        post,
        path = "/favorites/artists",
        description = "Add favorite artist",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("artistId" = u64, Query, description = "The artist ID"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[route("/favorites/artists", method = "POST")]
/// Adds an artist to the favorites list.
///
/// # Errors
///
/// * If query deserialization fails
/// * If adding the favorite artist fails
pub async fn add_favorite_artist_endpoint(
    query: web::Query<LibraryAddFavoriteArtistsQuery>,
    db: LibraryDatabase,
) -> Result<Json<Value>> {
    add_favorite_artist(&db, &query.artist_id.into())?;

    Ok(Json(serde_json::json!({
        "success": true
    })))
}

impl From<LibraryRemoveFavoriteArtistError> for actix_web::Error {
    fn from(err: LibraryRemoveFavoriteArtistError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

/// Query parameters for removing favorite artist endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryRemoveFavoriteArtistsQuery {
    /// Artist ID.
    artist_id: u64,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        delete,
        path = "/favorites/artists",
        description = "Delete favorite artist",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("artistId" = u64, Query, description = "The artist ID"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[route("/favorites/artists", method = "DELETE")]
/// Removes an artist from the favorites list.
///
/// # Errors
///
/// * If query deserialization fails
/// * If removing the favorite artist fails
pub async fn remove_favorite_artist_endpoint(
    query: web::Query<LibraryRemoveFavoriteArtistsQuery>,
    db: LibraryDatabase,
) -> Result<Json<Value>> {
    remove_favorite_artist(&db, &query.artist_id.into())?;

    Ok(Json(serde_json::json!({
        "success": true
    })))
}

impl From<LibraryAddFavoriteAlbumError> for actix_web::Error {
    fn from(err: LibraryAddFavoriteAlbumError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

/// Query parameters for adding favorite album endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryAddFavoriteAlbumsQuery {
    /// Album ID.
    album_id: u64,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        post,
        path = "/favorites/albums",
        description = "Add favorite album",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("albumId" = u64, Query, description = "The album ID"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[route("/favorites/albums", method = "POST")]
/// Adds an album to the favorites list.
///
/// # Errors
///
/// * If query deserialization fails
/// * If adding the favorite album fails
pub async fn add_favorite_album_endpoint(
    query: web::Query<LibraryAddFavoriteAlbumsQuery>,
    db: LibraryDatabase,
) -> Result<Json<Value>> {
    add_favorite_album(&db, &query.album_id.into())?;

    Ok(Json(serde_json::json!({
        "success": true
    })))
}

impl From<LibraryRemoveFavoriteAlbumError> for actix_web::Error {
    fn from(err: LibraryRemoveFavoriteAlbumError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

/// Query parameters for removing favorite album endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryRemoveFavoriteAlbumsQuery {
    /// Album ID.
    album_id: u64,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        delete,
        path = "/favorites/albums",
        description = "Delete favorite album",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("albumId" = u64, Query, description = "The album ID"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[route("/favorites/albums", method = "DELETE")]
/// Removes an album from the favorites list.
///
/// # Errors
///
/// * If query deserialization fails
/// * If removing the favorite album fails
pub async fn remove_favorite_album_endpoint(
    query: web::Query<LibraryRemoveFavoriteAlbumsQuery>,
    db: LibraryDatabase,
) -> Result<Json<Value>> {
    remove_favorite_album(&db, &query.album_id.into())?;

    Ok(Json(serde_json::json!({
        "success": true
    })))
}

impl From<LibraryAddFavoriteTrackError> for actix_web::Error {
    fn from(err: LibraryAddFavoriteTrackError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

/// Query parameters for adding favorite track endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryAddFavoriteTracksQuery {
    /// Track ID.
    track_id: u64,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        post,
        path = "/favorites/tracks",
        description = "Add favorite track",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackId" = u64, Query, description = "The track ID"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[route("/favorites/tracks", method = "POST")]
/// Adds a track to the favorites list.
///
/// # Errors
///
/// * If query deserialization fails
/// * If adding the favorite track fails
pub async fn add_favorite_track_endpoint(
    query: web::Query<LibraryAddFavoriteTracksQuery>,
    db: LibraryDatabase,
) -> Result<Json<Value>> {
    add_favorite_track(&db, &query.track_id.into())?;

    Ok(Json(serde_json::json!({
        "success": true
    })))
}

impl From<LibraryRemoveFavoriteTrackError> for actix_web::Error {
    fn from(err: LibraryRemoveFavoriteTrackError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

/// Query parameters for removing favorite track endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryRemoveFavoriteTracksQuery {
    /// Track ID.
    track_id: u64,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        delete,
        path = "/favorites/tracks",
        description = "Delete favorite track",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackId" = u64, Query, description = "The track ID"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[route("/favorites/tracks", method = "DELETE")]
/// Removes a track from the favorites list.
///
/// # Errors
///
/// * If query deserialization fails
/// * If removing the favorite track fails
pub async fn remove_favorite_track_endpoint(
    query: web::Query<LibraryRemoveFavoriteTracksQuery>,
    db: LibraryDatabase,
) -> Result<Json<Value>> {
    remove_favorite_track(&db, &query.track_id.into())?;

    Ok(Json(serde_json::json!({
        "success": true
    })))
}

impl From<LibraryFavoriteTracksError> for actix_web::Error {
    fn from(err: LibraryFavoriteTracksError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

/// Query parameters for favorite tracks endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFavoriteTracksQuery {
    /// Comma-separated list of track IDs to filter.
    track_ids: Option<String>,
    /// Page offset.
    offset: Option<u32>,
    /// Page limit.
    limit: Option<u32>,
    /// Sort order.
    order: Option<LibraryTrackOrder>,
    /// Sort direction.
    order_direction: Option<LibraryTrackOrderDirection>,
    /// Whether to list hidden tracks too.
    include_hidden: Option<bool>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        get,
        path = "/favorites/tracks",
        description = "List favorite tracks",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackIds" = Option<String>, Query, description = "A comma-separated list of track IDs"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
            ("order" = Option<LibraryTrackOrder>, Query, description = "Sort order"),
            ("orderDirection" = Option<LibraryTrackOrderDirection>, Query, description = "Sort order direction"),
            ("includeHidden" = Option<bool>, Query, description = "List hidden tracks, and the tracks of hidden albums and artists, too. Tracks asked for by ID come back either way"),
        ),
        responses(
            (
                status = 200,
                description = "List of artist album metadata",
                body = Value,
            )
        )
    )
)]
#[route("/favorites/tracks", method = "GET")]
/// Returns favorite tracks with optional filtering, pagination, and sorting.
///
/// # Errors
///
/// * If query deserialization fails
/// * If parsing `trackIds` fails
/// * If retrieving favorite tracks fails
pub async fn favorite_tracks_endpoint(
    query: web::Query<LibraryFavoriteTracksQuery>,
    db: LibraryDatabase,
) -> Result<Json<Page<ApiTrack>>> {
    let track_ids = query
        .track_ids
        .as_ref()
        .map(|ids| parse_integer_ranges_to_ids(ids.as_str()))
        .transpose()
        .map_err(|e| ErrorBadRequest(format!("Invalid track id values: {e:?}")))?;

    let tracks: Page<LibraryTrack> = favorite_tracks(
        &db,
        track_ids.as_deref(),
        query.offset,
        query.limit,
        query.order,
        query.order_direction,
        listed_hidden(query.include_hidden),
    )
    .await?
    .into();

    Ok(Json(tracks.into()))
}

impl From<LibraryArtistAlbumsError> for actix_web::Error {
    fn from(err: LibraryArtistAlbumsError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

/// Query parameters for artist albums endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryArtistAlbumsQuery {
    /// Artist ID.
    artist_id: u64,
    /// Page offset.
    offset: Option<u32>,
    /// Page limit.
    limit: Option<u32>,
    /// Filter by album type.
    album_type: Option<AlbumType>,
}

/// Album type categories.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, Copy, Clone)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum AlbumType {
    /// Full-length albums (LPs).
    Lp,
    /// Extended plays and singles.
    EpsAndSingles,
    /// Compilation albums.
    Compilations,
}

impl From<AlbumType> for LibraryAlbumType {
    fn from(value: AlbumType) -> Self {
        match value {
            AlbumType::Lp => Self::Lp,
            AlbumType::EpsAndSingles => Self::EpsAndSingles,
            AlbumType::Compilations => Self::Compilations,
        }
    }
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        get,
        path = "/artists/albums",
        description = "Get the list of artist album metadata for an artistId",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("artistId" = u64, Query, description = "The artist ID"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
            ("albumType" = Option<AlbumType>, Query, description = "Filter to this album type"),
        ),
        responses(
            (
                status = 200,
                description = "List of artist album metadata",
                body = Vec<ApiAlbum>,
            )
        )
    )
)]
#[route("/artists/albums", method = "GET")]
/// Returns albums for an artist with optional pagination and album-type filtering.
///
/// # Errors
///
/// * If query deserialization fails
/// * If retrieving artist albums fails
pub async fn artist_albums_endpoint(
    query: web::Query<LibraryArtistAlbumsQuery>,
    db: LibraryDatabase,
) -> Result<Json<Page<ApiAlbum>>> {
    Ok(Json(
        artist_albums(
            &db,
            &query.artist_id.into(),
            query.offset,
            query.limit,
            query.album_type.map(Into::into),
        )
        .await?
        .map(Into::into)
        .into(),
    ))
}

impl From<LibraryAlbumTracksError> for actix_web::Error {
    fn from(err: LibraryAlbumTracksError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

/// Query parameters for album tracks endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryAlbumTracksQuery {
    /// Album ID.
    album_id: u64,
    /// Page offset.
    offset: Option<u32>,
    /// Page limit.
    limit: Option<u32>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        get,
        path = "/albums/tracks",
        description = "Get the list of album track metadata for an albumId",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("albumId" = u64, Query, description = "The album ID"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
        ),
        responses(
            (
                status = 200,
                description = "List of album track metadata",
                body = Vec<ApiTrack>,
            )
        )
    )
)]
#[route("/albums/tracks", method = "GET")]
/// Returns tracks for an album with optional pagination.
///
/// # Errors
///
/// * If query deserialization fails
/// * If retrieving album tracks fails
pub async fn album_tracks_endpoint(
    query: web::Query<LibraryAlbumTracksQuery>,
    db: LibraryDatabase,
) -> Result<Json<Page<ApiTrack>>> {
    let tracks: Page<LibraryTrack> =
        album_tracks(&db, &query.album_id.into(), query.offset, query.limit)
            .await?
            .into();

    Ok(Json(tracks.into()))
}

impl From<LibraryAlbumError> for actix_web::Error {
    fn from(err: LibraryAlbumError) -> Self {
        log::error!("{err:?}");
        match err {
            LibraryAlbumError::DatabaseFetch(_) => ErrorInternalServerError(err.to_string()),
        }
    }
}

/// Query parameters for album endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryAlbumQuery {
    /// Album ID.
    album_id: u64,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        get,
        path = "/albums",
        description = "Get the album metadata for an albumId",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("albumId" = u64, Query, description = "The album ID"),
        ),
        responses(
            (
                status = 200,
                description = "Album metadata information",
                body = ApiAlbum,
            )
        )
    )
)]
#[route("/albums", method = "GET")]
/// Returns album metadata for a single album ID.
///
/// # Errors
///
/// * If query deserialization fails
/// * If the album is not found
/// * If retrieving album metadata fails
pub async fn album_endpoint(
    query: web::Query<LibraryAlbumQuery>,
    db: LibraryDatabase,
) -> Result<Json<ApiAlbum>> {
    let album = album(&db, &query.album_id.into())
        .await?
        .ok_or_else(|| ErrorNotFound("Album not found"))?;

    Ok(Json(album.into()))
}

impl From<LibraryArtistError> for actix_web::Error {
    fn from(err: LibraryArtistError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

/// Query parameters for artist endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryArtistQuery {
    /// Artist ID.
    artist_id: u64,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        get,
        path = "/artists",
        description = "Get the artist metadata for an artistId",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("artistId" = u64, Query, description = "The artist ID"),
        ),
        responses(
            (
                status = 200,
                description = "Artist metadata information",
                body = ApiArtist,
            )
        )
    )
)]
#[route("/artists", method = "GET")]
/// Returns artist metadata for a single artist ID.
///
/// # Errors
///
/// * If query deserialization fails
/// * If retrieving artist metadata fails
pub async fn artist_endpoint(
    query: web::Query<LibraryArtistQuery>,
    db: LibraryDatabase,
) -> Result<Json<ApiArtist>> {
    let artist = artist(&db, &query.artist_id.into()).await?;

    Ok(Json(artist.into()))
}

impl From<LibraryTrackError> for actix_web::Error {
    fn from(err: LibraryTrackError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

/// Query parameters for track endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LibraryTrackQuery {
    /// Track ID.
    track_id: u64,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        get,
        path = "/tracks",
        description = "Get the track metadata for a trackId",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackId" = u64, Query, description = "The track ID"),
        ),
        responses(
            (
                status = 200,
                description = "Track metadata information",
                body = ApiTrack,
            )
        )
    )
)]
#[route("/tracks", method = "GET")]
/// Returns track metadata for a single track ID.
///
/// # Errors
///
/// * If query deserialization fails
/// * If the track is not found
/// * If retrieving track metadata fails
pub async fn track_endpoint(
    query: web::Query<LibraryTrackQuery>,
    db: LibraryDatabase,
) -> Result<Json<ApiTrack>> {
    let track = track(&db, &query.track_id.into())
        .await?
        .ok_or_else(|| ErrorNotFound("Track not found"))?;

    Ok(Json(track.into()))
}

/// Query parameters for search endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibrarySearchQuery {
    /// Search query string.
    query: String,
    /// Page offset.
    offset: Option<u32>,
    /// Page limit.
    limit: Option<u32>,
    /// Content types to search.
    types: Option<Vec<SearchType>>,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        get,
        path = "/search",
        description = "Search the library for artists/albums/tracks that fuzzy match the query",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("query" = String, Query, description = "The search query"),
            ("offset" = Option<u32>, Query, description = "Page offset"),
            ("limit" = Option<u32>, Query, description = "Page limit"),
            ("types" = Option<Vec<SearchType>>, Query, description = "List of types to filter the search by"),
        ),
        responses(
            (
                status = 200,
                description = "A page of matches for the given search query",
                body = ApiSearchResultsResponse,
            )
        )
    )
)]
#[route("/search", method = "GET")]
/// Searches the library and returns matching content.
///
/// # Errors
///
/// * If query deserialization fails
/// * If executing the search fails
pub async fn search_endpoint(
    query: web::Query<LibrarySearchQuery>,
) -> Result<Json<ApiSearchResultsResponse>> {
    let results = search(
        &query.query,
        query.offset,
        query.limit,
        query
            .types
            .clone()
            .map(|x| x.into_iter().map(Into::into).collect::<Vec<_>>())
            .as_deref(),
    )
    .map_err(ErrorInternalServerError)?;

    Ok(Json(results))
}

impl From<ReindexError> for actix_web::Error {
    fn from(err: ReindexError) -> Self {
        log::error!("{err:?}");
        match err {
            ReindexError::DatabaseFetch(_)
            | ReindexError::RecreateIndex(_)
            | ReindexError::PopulateIndex(_)
            | ReindexError::GetAlbums(_) => ErrorInternalServerError(err.to_string()),
        }
    }
}

/// Query parameters for reindex endpoint (no parameters required).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReindexQuery {}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        post,
        path = "/reindex",
        description = "Reindex the search database with the complete library",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[route("/reindex", method = "POST")]
/// Rebuilds the global search index for the current library.
///
/// # Errors
///
/// * If query deserialization fails
/// * If reindexing fails
pub async fn reindex_endpoint(
    _query: web::Query<ReindexQuery>,
    db: LibraryDatabase,
) -> Result<Json<Value>> {
    reindex_global_search_index(&db).await?;

    Ok(Json(serde_json::json!({"success": true})))
}

impl From<ClearLibraryError> for actix_web::Error {
    fn from(err: ClearLibraryError) -> Self {
        log::error!("{err:?}");
        ErrorInternalServerError(err.to_string())
    }
}

/// Query parameters for the clear library endpoint.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearLibraryQuery {
    /// Must be `true`: the library can't be brought back, only scanned again
    #[serde(default)]
    confirm: bool,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        delete,
        path = "/contents",
        description = "Delete everything in the library: the artists, albums and tracks that were scanned or added from a music service. Scan paths, playlists, liked items, play history, downloads and music service sign-ins stay.",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("confirm" = bool, Query, description = "Must be true"),
        ),
        responses(
            (
                status = 200,
                description = "How many artists, albums, tracks, videos, channels and video playlists were deleted",
                body = Value,
            ),
            (status = 400, description = "Not confirmed"),
        )
    )
)]
#[route("/contents", method = "DELETE")]
/// Deletes everything in the library: the artists, albums and tracks that
/// were scanned or added from a music service, and the videos, channels and
/// video playlists added from a video service. Scanning again brings back
/// what's in the scan paths. It can't be reached through the tunnel.
///
/// # Errors
///
/// * If `confirm` isn't `true`
/// * If the request comes through the tunnel
/// * If deleting the library fails, in which case nothing is deleted
/// * If the search index can't be rebuilt afterwards
pub async fn clear_library_endpoint(
    query: web::Query<ClearLibraryQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
    _: NonTunnelRequestAuthorized,
) -> Result<Json<Value>> {
    let music_apis = media_apis.music_apis();
    if !query.confirm {
        return Err(ErrorBadRequest(
            "The library can't be brought back, only scanned again; send confirm=true to clear it",
        ));
    }

    let cleared = clear_library(&db).await?;

    // What the library's music API remembers is gone too, else it would
    // answer with what was deleted, and with it for whatever reuses the ids
    if let Some(api) = music_apis.get(&ApiSource::library()) {
        api.clear_cache().await;
    }
    library_videos_changed(&media_apis).await;

    Ok(Json(serde_json::json!({
        "artists": cleared.artists,
        "albums": cleared.albums,
        "tracks": cleared.tracks,
        "videos": cleared.videos,
        "channels": cleared.channels,
        "videoPlaylists": cleared.video_playlists,
    })))
}

impl From<SetHiddenError> for actix_web::Error {
    fn from(err: SetHiddenError) -> Self {
        match err {
            SetHiddenError::NotFound => ErrorNotFound(err.to_string()),
            SetHiddenError::DatabaseFetch(_) => {
                log::error!("{err:?}");
                ErrorInternalServerError(err.to_string())
            }
        }
    }
}

/// Query parameters naming a library item to hide or unhide.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HiddenItemQuery {
    /// The kind of item.
    kind: HiddenKind,
    /// The item's library ID.
    id: u64,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        get,
        path = "/hidden",
        description = "List the artists, albums and tracks the user hid",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (
                status = 200,
                description = "The hidden items",
                body = ApiHiddenItems,
            )
        )
    )
)]
#[route("/hidden", method = "GET")]
/// Lists the artists, albums and tracks the user hid.
///
/// # Errors
///
/// * If there was a database error
pub async fn hidden_endpoint(db: LibraryDatabase) -> Result<Json<ApiHiddenItems>> {
    Ok(Json(hidden_items(&db).await.map_err(|e| {
        log::error!("{e:?}");
        ErrorInternalServerError(e.to_string())
    })?))
}

async fn hidden_items(db: &LibraryDatabase) -> Result<ApiHiddenItems, DatabaseFetchError> {
    Ok(ApiHiddenItems {
        artists: db::get_hidden_artists(db)
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
        albums: db::get_hidden_albums(db)
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
        tracks: db::get_hidden_tracks(db)
            .await?
            .into_iter()
            .map(|track| Track::from(track).into())
            .collect(),
    })
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        post,
        path = "/hidden",
        description = "Hide an artist, album or track from the library's listings, search and shuffle",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("kind" = LibraryItemKind, Query, description = "The kind of item"),
            ("id" = u64, Query, description = "The item's ID"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[route("/hidden", method = "POST")]
/// Hides an artist, album or track.
///
/// # Errors
///
/// * If there's no such item
/// * If there was a database error
pub async fn hide_endpoint(
    query: web::Query<HiddenItemQuery>,
    db: LibraryDatabase,
) -> Result<Json<Value>> {
    set_hidden(&db, query.kind, query.id, true).await?;

    Ok(Json(serde_json::json!({"success": true})))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        delete,
        path = "/hidden",
        description = "Show a hidden artist, album or track again",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("kind" = LibraryItemKind, Query, description = "The kind of item"),
            ("id" = u64, Query, description = "The item's ID"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            )
        )
    )
)]
#[route("/hidden", method = "DELETE")]
/// Shows a hidden artist, album or track again.
///
/// # Errors
///
/// * If there's no such item
/// * If there was a database error
pub async fn unhide_endpoint(
    query: web::Query<HiddenItemQuery>,
    db: LibraryDatabase,
) -> Result<Json<Value>> {
    set_hidden(&db, query.kind, query.id, false).await?;

    Ok(Json(serde_json::json!({"success": true})))
}

impl From<RemoveItemError> for actix_web::Error {
    fn from(err: RemoveItemError) -> Self {
        match err {
            RemoveItemError::NotFound => ErrorNotFound(err.to_string()),
            RemoveItemError::DatabaseFetch(_) | RemoveItemError::Database(_) => {
                log::error!("{err:?}");
                ErrorInternalServerError(err.to_string())
            }
        }
    }
}

/// Query parameters naming a library item.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryItemQuery {
    /// The kind of item.
    kind: LibraryItemKind,
    /// The item's library ID.
    id: u64,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        get,
        path = "/items/removal",
        description = "What removing an artist, album or track from the library would take with it",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("kind" = LibraryItemKind, Query, description = "The kind of item"),
            ("id" = u64, Query, description = "The item's ID"),
        ),
        responses(
            (
                status = 200,
                description = "How many tracks the item holds, and how many of them are music files on the server",
                body = ApiItemRemoval,
            ),
            (status = 404, description = "No such item"),
        )
    )
)]
#[route("/items/removal", method = "GET")]
/// Tells what removing an artist, album or track would take with it: how
/// many tracks, and how many music files on the server's disk.
///
/// # Errors
///
/// * If there's no such item
/// * If there was a database error
pub async fn item_removal_endpoint(
    query: web::Query<LibraryItemQuery>,
    db: LibraryDatabase,
) -> Result<Json<ApiItemRemoval>> {
    let item = item_removal(&db, query.kind, query.id).await?;

    Ok(Json(ApiItemRemoval {
        tracks: item.tracks.len(),
        files: item.files().len(),
    }))
}

/// Query parameters for removing a library item.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveItemQuery {
    /// The kind of item.
    kind: LibraryItemKind,
    /// The item's library ID.
    id: u64,
    /// Must be `true`: the item can't be brought back by scanning
    #[serde(default)]
    confirm: bool,
    /// Whether to delete the music files of its local tracks from disk too.
    #[serde(default)]
    delete_files: bool,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        delete,
        path = "/items",
        description = "Remove an artist with their albums and tracks, an album with its tracks, or a track from the library. Albums and artists left without tracks go too. The music files stay on disk and scans leave them out, unless deleteFiles is true, which deletes them.",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("kind" = LibraryItemKind, Query, description = "The kind of item"),
            ("id" = u64, Query, description = "The item's ID"),
            ("confirm" = bool, Query, description = "Must be true"),
            ("deleteFiles" = Option<bool>, Query, description = "Delete the music files of its local tracks from the server's disk too"),
        ),
        responses(
            (
                status = 200,
                description = "What was removed, and which files were deleted",
                body = ApiRemovedItems,
            ),
            (status = 400, description = "Not confirmed"),
            (status = 401, description = "Asked to delete files through the tunnel"),
            (status = 404, description = "No such item"),
        )
    )
)]
#[route("/items", method = "DELETE")]
/// Removes an artist, album or track from the library, and with
/// `deleteFiles=true` deletes its music files from disk. Files can't be
/// deleted through the tunnel.
///
/// # Errors
///
/// * If `confirm` isn't `true`
/// * If `deleteFiles` is `true` and the request comes through the tunnel
/// * If there's no such item
/// * If there was a database error, in which case nothing is removed
pub async fn remove_item_endpoint(
    query: web::Query<RemoveItemQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
    not_tunnel: Option<NonTunnelRequestAuthorized>,
) -> Result<Json<ApiRemovedItems>> {
    let music_apis = media_apis.music_apis();
    if !query.confirm {
        return Err(ErrorBadRequest(
            "Scanning won't bring it back; send confirm=true to remove it",
        ));
    }
    if query.delete_files && not_tunnel.is_none() {
        return Err(ErrorUnauthorized(
            "Files can't be deleted through the tunnel",
        ));
    }

    let removal = remove_item(&db, query.kind, query.id, query.delete_files).await?;

    // What the library's music API remembers about it is gone too
    if let Some(api) = music_apis.get(&ApiSource::library()) {
        api.clear_cache().await;
    }

    Ok(Json(ApiRemovedItems {
        artists: removal.removed.artists,
        albums: removal.removed.albums,
        tracks: removal.removed.tracks,
        files_deleted: removal.files_deleted,
        files_not_deleted: removal.files_not_deleted,
    }))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        get,
        path = "/excluded-files",
        description = "List the music files removed from the library that scans leave out",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses(
            (
                status = 200,
                description = "The paths of the files, in order",
                body = Vec<String>,
            )
        )
    )
)]
#[route("/excluded-files", method = "GET")]
/// Lists the music files removed from the library that scans leave out.
///
/// # Errors
///
/// * If there was a database error
pub async fn excluded_files_endpoint(db: LibraryDatabase) -> Result<Json<Vec<String>>> {
    Ok(Json(db::get_excluded_files(&db).await.map_err(|e| {
        log::error!("{e:?}");
        ErrorInternalServerError(e.to_string())
    })?))
}

/// Query parameters naming a music file.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExcludedFileQuery {
    /// The file's path.
    path: String,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        delete,
        path = "/excluded-files",
        description = "Let a music file removed from the library back into scans; the next scan of its folder adds it again",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("path" = String, Query, description = "The file's path"),
        ),
        responses(
            (
                status = 200,
                description = "Success message",
                body = Value,
            ),
            (status = 404, description = "Scans don't leave the file out"),
        )
    )
)]
#[route("/excluded-files", method = "DELETE")]
/// Lets a music file removed from the library back into scans.
///
/// # Errors
///
/// * If scans don't leave the file out
/// * If there was a database error
pub async fn include_file_endpoint(
    query: web::Query<ExcludedFileQuery>,
    db: LibraryDatabase,
) -> Result<Json<Value>> {
    let removed = db::remove_excluded_file(&db, &query.path)
        .await
        .map_err(|e| {
            log::error!("{e:?}");
            ErrorInternalServerError(e.to_string())
        })?;
    if !removed {
        return Err(ErrorNotFound("Scans don't leave that file out"));
    }

    Ok(Json(serde_json::json!({"success": true})))
}

impl From<crate::video::LibraryVideoError> for actix_web::Error {
    fn from(err: crate::video::LibraryVideoError) -> Self {
        use crate::video::LibraryVideoError;
        use moosicbox_video_api::Error as VideoApiError;

        match err {
            LibraryVideoError::NotFound { .. } | LibraryVideoError::NotInLibrary { .. } => {
                ErrorNotFound(err.to_string())
            }
            LibraryVideoError::VideoApi(VideoApiError::UnsupportedAction(action)) => {
                ErrorBadRequest(format!("Unsupported action: {action}"))
            }
            LibraryVideoError::VideoApi(
                VideoApiError::Unauthorized
                | VideoApiError::Auth(moosicbox_api_auth::Error::Unauthorized),
            ) => ErrorUnauthorized("Sign in to this source first"),
            LibraryVideoError::VideoApi(_) | LibraryVideoError::DatabaseFetch(_) => {
                log::error!("{err:?}");
                ErrorInternalServerError(err.to_string())
            }
        }
    }
}

/// The video API of the source named `source`, and the id `id` there.
fn video_source_and_id(
    media_apis: &MediaApis,
    source: &str,
    id: &str,
    name: &str,
) -> Result<(Arc<Box<dyn moosicbox_video_api::VideoApi>>, Id)> {
    let source = ApiSource::try_from(source)
        .map_err(|e| ErrorBadRequest(format!("Invalid apiSource: {e:?}")))?;
    let api = media_apis
        .video(&source)
        .ok_or_else(|| ErrorNotFound(format!("No video API for source '{source}'")))?;
    let id = Id::try_from_str(id, &source)
        .map_err(|e| ErrorBadRequest(format!("Invalid {name}: {e:?}")))?;
    Ok((api, id))
}

/// Forgets what the library's video API remembers, after the library changed.
async fn library_videos_changed(media_apis: &MediaApis) {
    if let Some(api) = media_apis.video(&ApiSource::library()) {
        api.clear_cache().await;
    }
}

/// A video of a source, to add to or remove from the library.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryVideoQuery {
    /// The video's id at its source
    video_id: String,
    /// Its source
    api_source: String,
}

/// A channel of a source, to add to or remove from the library.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryChannelQuery {
    /// The channel's id at its source
    channel_id: String,
    /// Its source
    api_source: String,
}

/// A video playlist of a source, to add to or remove from the library.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryVideoPlaylistQuery {
    /// The playlist's id at its source
    playlist_id: String,
    /// Its source
    api_source: String,
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        post,
        path = "/favorites/videos",
        description = "Add a video of a source to the library, with its channel. The source keeps it too when it keeps a library.",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("videoId" = String, Query, description = "The video's id at its source"),
            ("apiSource" = String, Query, description = "The video's source"),
        ),
        responses(
            (status = 200, description = "The library's video", body = ApiVideo),
            (status = 400, description = "Invalid source or id"),
            (status = 401, description = "The source needs signing in"),
            (status = 404, description = "No video API for the source, or no such video"),
        )
    )
)]
#[route("/favorites/videos", method = "POST")]
/// Adds a video of a source to the library.
///
/// # Errors
///
/// * 400 if the source or the id is invalid
/// * 401 if the source needs signing in
/// * 404 if the source has no video API or no such video
/// * 500 if the source or the database fails
pub async fn add_favorite_video_endpoint(
    query: web::Query<LibraryVideoQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
) -> Result<Json<ApiVideo>> {
    let (api, id) =
        video_source_and_id(&media_apis, &query.api_source, &query.video_id, "videoId")?;
    let video = crate::video::add_video(&**api, &db, &id).await?;
    library_videos_changed(&media_apis).await;
    Ok(Json(video.into()))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        delete,
        path = "/favorites/videos",
        description = "Remove a video of a source from the library. The source forgets it too.",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("videoId" = String, Query, description = "The video's id at its source"),
            ("apiSource" = String, Query, description = "The video's source"),
        ),
        responses(
            (status = 200, description = "The removed video", body = ApiVideo),
            (status = 400, description = "Invalid source or id"),
            (status = 404, description = "No video API for the source, or the video isn't in the library"),
        )
    )
)]
#[route("/favorites/videos", method = "DELETE")]
/// Removes a video of a source from the library.
///
/// # Errors
///
/// * 400 if the source or the id is invalid
/// * 404 if the source has no video API or the video isn't in the library
/// * 500 if the database fails
pub async fn remove_favorite_video_endpoint(
    query: web::Query<LibraryVideoQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
) -> Result<Json<ApiVideo>> {
    let (api, id) =
        video_source_and_id(&media_apis, &query.api_source, &query.video_id, "videoId")?;
    let video = crate::video::remove_video(&**api, &db, &id).await?;
    library_videos_changed(&media_apis).await;
    Ok(Json(video.into()))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        post,
        path = "/favorites/channels",
        description = "Add a channel of a source to the library. The source keeps it too (a subscription) when it keeps a library.",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("channelId" = String, Query, description = "The channel's id at its source"),
            ("apiSource" = String, Query, description = "The channel's source"),
        ),
        responses(
            (status = 200, description = "The library's channel", body = ApiChannel),
            (status = 400, description = "Invalid source or id"),
            (status = 401, description = "The source needs signing in"),
            (status = 404, description = "No video API for the source, or no such channel"),
        )
    )
)]
#[route("/favorites/channels", method = "POST")]
/// Adds a channel of a source to the library.
///
/// # Errors
///
/// * 400 if the source or the id is invalid
/// * 401 if the source needs signing in
/// * 404 if the source has no video API or no such channel
/// * 500 if the source or the database fails
pub async fn add_favorite_channel_endpoint(
    query: web::Query<LibraryChannelQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
) -> Result<Json<ApiChannel>> {
    let (api, id) = video_source_and_id(
        &media_apis,
        &query.api_source,
        &query.channel_id,
        "channelId",
    )?;
    let channel = crate::video::add_channel(&**api, &db, &id).await?;
    library_videos_changed(&media_apis).await;
    Ok(Json(channel.into()))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        delete,
        path = "/favorites/channels",
        description = "Remove a channel of a source from the library. Its videos and playlists stay. The source forgets it too.",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("channelId" = String, Query, description = "The channel's id at its source"),
            ("apiSource" = String, Query, description = "The channel's source"),
        ),
        responses(
            (status = 200, description = "The removed channel", body = ApiChannel),
            (status = 400, description = "Invalid source or id"),
            (status = 404, description = "No video API for the source, or the channel isn't in the library"),
        )
    )
)]
#[route("/favorites/channels", method = "DELETE")]
/// Removes a channel of a source from the library.
///
/// # Errors
///
/// * 400 if the source or the id is invalid
/// * 404 if the source has no video API or the channel isn't in the library
/// * 500 if the database fails
pub async fn remove_favorite_channel_endpoint(
    query: web::Query<LibraryChannelQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
) -> Result<Json<ApiChannel>> {
    let (api, id) = video_source_and_id(
        &media_apis,
        &query.api_source,
        &query.channel_id,
        "channelId",
    )?;
    let channel = crate::video::remove_channel(&**api, &db, &id).await?;
    library_videos_changed(&media_apis).await;
    Ok(Json(channel.into()))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        post,
        path = "/favorites/video-playlists",
        description = "Add a video playlist of a source to the library with its videos. The source keeps it too when it keeps a library.",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = String, Query, description = "The playlist's id at its source"),
            ("apiSource" = String, Query, description = "The playlist's source"),
        ),
        responses(
            (status = 200, description = "The library's playlist", body = ApiVideoPlaylist),
            (status = 400, description = "Invalid source or id"),
            (status = 401, description = "The source needs signing in"),
            (status = 404, description = "No video API for the source, or no such playlist"),
        )
    )
)]
#[route("/favorites/video-playlists", method = "POST")]
/// Adds a video playlist of a source to the library, with its videos.
///
/// # Errors
///
/// * 400 if the source or the id is invalid
/// * 401 if the source needs signing in
/// * 404 if the source has no video API or no such playlist
/// * 500 if the source or the database fails
pub async fn add_favorite_video_playlist_endpoint(
    query: web::Query<LibraryVideoPlaylistQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
) -> Result<Json<ApiVideoPlaylist>> {
    let (api, id) = video_source_and_id(
        &media_apis,
        &query.api_source,
        &query.playlist_id,
        "playlistId",
    )?;
    let playlist = crate::video::add_video_playlist(&**api, &db, &id).await?;
    library_videos_changed(&media_apis).await;
    Ok(Json(playlist.into()))
}

#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Library"],
        delete,
        path = "/favorites/video-playlists",
        description = "Remove a video playlist of a source from the library, with its videos that are in no other library playlist. The source forgets it too.",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = String, Query, description = "The playlist's id at its source"),
            ("apiSource" = String, Query, description = "The playlist's source"),
        ),
        responses(
            (status = 200, description = "The removed playlist", body = ApiVideoPlaylist),
            (status = 400, description = "Invalid source or id"),
            (status = 404, description = "No video API for the source, or the playlist isn't in the library"),
        )
    )
)]
#[route("/favorites/video-playlists", method = "DELETE")]
/// Removes a video playlist of a source from the library.
///
/// # Errors
///
/// * 400 if the source or the id is invalid
/// * 404 if the source has no video API or the playlist isn't in the library
/// * 500 if the database fails
pub async fn remove_favorite_video_playlist_endpoint(
    query: web::Query<LibraryVideoPlaylistQuery>,
    db: LibraryDatabase,
    media_apis: MediaApis,
) -> Result<Json<ApiVideoPlaylist>> {
    let (api, id) = video_source_and_id(
        &media_apis,
        &query.api_source,
        &query.playlist_id,
        "playlistId",
    )?;
    let playlist = crate::video::remove_video_playlist(&**api, &db, &id).await?;
    library_videos_changed(&media_apis).await;
    Ok(Json(playlist.into()))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use actix_web::{App, http::StatusCode, test};
    use moosicbox_schema::get_sqlite_library_migrations;
    use pretty_assertions::assert_eq;
    use serial_test::serial;
    use switchy_database::{Database, profiles::PROFILES, query::FilterableQuery as _};
    use switchy_schema_test_utils::MigrationTestBuilder;

    use super::*;

    /// A profile of its own with a migrated library database.
    async fn profile(name: &str) -> LibraryDatabase {
        let database: Arc<Box<dyn Database>> = Arc::new(
            switchy::database_connection::init_sqlite_sqlx(None)
                .await
                .unwrap(),
        );
        MigrationTestBuilder::new(get_sqlite_library_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&**database)
            .await
            .unwrap();
        moosicbox_media_api::profiles::PROFILES
            .add(name.to_string(), moosicbox_media_api::MediaApis::new());
        PROFILES.add_fetch(name, database)
    }

    async fn count(db: &LibraryDatabase, table: &str) -> usize {
        db.select(table).execute(&**db).await.unwrap().len()
    }

    /// A library with an artist, an album of two tracks, and what's kept
    /// apart from it: where it's scanned from and a liked item.
    async fn fill(db: &LibraryDatabase) {
        db.insert("artists")
            .value("id", 1)
            .value("title", "Artist")
            .execute(&**db)
            .await
            .unwrap();
        db.insert("albums")
            .value("id", 1)
            .value("artist_id", 1)
            .value("title", "Album")
            .execute(&**db)
            .await
            .unwrap();
        for id in [1, 2] {
            db.insert("tracks")
                .value("id", id)
                .value("album_id", 1)
                .value("number", id)
                .value("title", format!("Track {id}"))
                .value("duration", 60.0)
                .value("file", format!("/music/{id}.flac"))
                .execute(&**db)
                .await
                .unwrap();
            db.insert("track_sizes")
                .value("track_id", id)
                .value("bytes", 1000)
                .value("format", "FLAC")
                .execute(&**db)
                .await
                .unwrap();
        }
        db.insert("api_sources")
            .value("entity_type", "albums")
            .value("entity_id", 1)
            .value("source", "Tidal")
            .value("source_id", "123")
            .execute(&**db)
            .await
            .unwrap();
        db.insert("scan_locations")
            .value("origin", "LOCAL")
            .value("path", "/music")
            .execute(&**db)
            .await
            .unwrap();
        db.insert("liked_items")
            .value("media_type", "TRACK")
            .value("media_id", "1")
            .value("api_source", "Library")
            .value("data", "{}")
            .execute(&**db)
            .await
            .unwrap();
    }

    #[actix_web::test]
    #[serial(search_index)]
    async fn clearing_the_library_needs_confirming_and_keeps_scan_paths_and_likes() {
        const PROFILE: &str = "clearing_the_library";
        let db = profile(PROFILE).await;
        fill(&db).await;
        db.insert("videos")
            .value("title", "Video")
            .value("source", "LOCAL")
            .execute(&*db)
            .await
            .unwrap();

        let app =
            test::init_service(App::new().service(bind_services(web::scope("/library")))).await;
        let clear = |query: &str| {
            test::TestRequest::delete()
                .uri(&format!("/library/contents?{query}"))
                .insert_header(("moosicbox-profile", PROFILE))
        };

        let response = test::call_service(&app, clear("").to_request()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = test::call_service(&app, clear("confirm=false").to_request()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = test::call_service(
            &app,
            clear("confirm=true")
                .insert_header(("user-agent", "MOOSICBOX_TUNNEL"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(count(&db, "tracks").await, 2);

        // Confirmed, the endpoint also rebuilds the search index, which goes
        // in a folder of the test's own rather than the real config folder
        moosicbox_config::set_root_dir(moosicbox_config::get_tests_dir_path());
        let response = test::call_service(&app, clear("confirm=true").to_request()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = test::read_body_json(response).await;
        assert_eq!(
            body,
            serde_json::json!({
                "artists": 1,
                "albums": 1,
                "tracks": 2,
                "videos": 1,
                "channels": 0,
                "videoPlaylists": 0,
            })
        );
        for table in [
            "artists",
            "albums",
            "tracks",
            "track_sizes",
            "api_sources",
            "videos",
        ] {
            assert_eq!(count(&db, table).await, 0, "{table}");
        }
        assert_eq!(count(&db, "scan_locations").await, 1);
        assert_eq!(count(&db, "liked_items").await, 1);

        PROFILES.remove(PROFILE);
        moosicbox_media_api::profiles::PROFILES.remove(PROFILE);
    }

    #[actix_web::test]
    #[serial(search_index)]
    async fn removing_an_item_needs_confirming_and_keeps_its_files_out_of_scans() {
        const PROFILE: &str = "removing_an_item";
        let db = profile(PROFILE).await;
        fill(&db).await;
        moosicbox_config::set_root_dir(moosicbox_config::get_tests_dir_path());

        let app =
            test::init_service(App::new().service(bind_services(web::scope("/library")))).await;
        let request = |method: test::TestRequest, uri: &str| {
            method
                .uri(&format!("/library{uri}"))
                .insert_header(("moosicbox-profile", PROFILE))
                .to_request()
        };

        let response = test::call_service(
            &app,
            request(test::TestRequest::get(), "/items/removal?kind=ALBUM&id=1"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: ApiItemRemoval = test::read_body_json(response).await;
        assert_eq!(
            body,
            ApiItemRemoval {
                tracks: 2,
                files: 2
            }
        );
        let response = test::call_service(
            &app,
            request(test::TestRequest::get(), "/items/removal?kind=ALBUM&id=404"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // Unconfirmed, or deleting files through the tunnel, removes nothing
        let response = test::call_service(
            &app,
            request(test::TestRequest::delete(), "/items?kind=TRACK&id=1"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = test::call_service(
            &app,
            test::TestRequest::delete()
                .uri("/library/items?kind=TRACK&id=1&confirm=true&deleteFiles=true")
                .insert_header(("moosicbox-profile", PROFILE))
                .insert_header(("user-agent", "MOOSICBOX_TUNNEL"))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(count(&db, "tracks").await, 2);

        // A track goes on its own while its album has another
        let response = test::call_service(
            &app,
            request(
                test::TestRequest::delete(),
                "/items?kind=TRACK&id=1&confirm=true",
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: ApiRemovedItems = test::read_body_json(response).await;
        assert_eq!(
            body,
            ApiRemovedItems {
                tracks: 1,
                ..ApiRemovedItems::default()
            }
        );
        assert_eq!(count(&db, "albums").await, 1);

        // The last one takes its album and artist with it
        let response = test::call_service(
            &app,
            request(
                test::TestRequest::delete(),
                "/items?kind=TRACK&id=2&confirm=true",
            ),
        )
        .await;
        let body: ApiRemovedItems = test::read_body_json(response).await;
        assert_eq!(
            body,
            ApiRemovedItems {
                artists: 1,
                albums: 1,
                tracks: 1,
                ..ApiRemovedItems::default()
            }
        );
        for table in ["artists", "albums", "tracks", "track_sizes", "api_sources"] {
            assert_eq!(count(&db, table).await, 0, "{table}");
        }
        assert_eq!(count(&db, "liked_items").await, 1);

        // Their files stay out of scans until they're let back in
        let response =
            test::call_service(&app, request(test::TestRequest::get(), "/excluded-files")).await;
        let body: Vec<String> = test::read_body_json(response).await;
        assert_eq!(body, ["/music/1.flac", "/music/2.flac"]);
        let response = test::call_service(
            &app,
            request(
                test::TestRequest::delete(),
                "/excluded-files?path=%2Fmusic%2F1.flac",
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let response = test::call_service(
            &app,
            request(
                test::TestRequest::delete(),
                "/excluded-files?path=%2Fmusic%2F1.flac",
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            db::get_excluded_files(&db).await.unwrap(),
            ["/music/2.flac"]
        );

        PROFILES.remove(PROFILE);
        moosicbox_media_api::profiles::PROFILES.remove(PROFILE);
    }

    #[actix_web::test]
    #[serial(search_index)]
    async fn removing_an_artist_with_files_deletes_them() {
        const PROFILE: &str = "removing_an_artist_with_files";
        let db = profile(PROFILE).await;
        fill(&db).await;
        moosicbox_config::set_root_dir(moosicbox_config::get_tests_dir_path());

        let folder = tempfile::tempdir().unwrap();
        let first = folder.path().join("1.flac");
        std::fs::write(&first, b"music").unwrap();
        db.update("tracks")
            .value("file", first.to_str().unwrap())
            .where_eq("id", 1)
            .execute(&*db)
            .await
            .unwrap();
        // Track 2's file at /music/2.flac was never there

        let app =
            test::init_service(App::new().service(bind_services(web::scope("/library")))).await;
        let response = test::call_service(
            &app,
            test::TestRequest::delete()
                .uri("/library/items?kind=ARTIST&id=1&confirm=true&deleteFiles=true")
                .insert_header(("moosicbox-profile", PROFILE))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: ApiRemovedItems = test::read_body_json(response).await;
        assert_eq!(
            body,
            ApiRemovedItems {
                artists: 1,
                albums: 1,
                tracks: 2,
                files_deleted: 1,
                files_not_deleted: vec![],
            }
        );
        assert!(!first.exists());
        assert!(folder.path().exists());
        assert_eq!(count(&db, "excluded_files").await, 0);

        PROFILES.remove(PROFILE);
        moosicbox_media_api::profiles::PROFILES.remove(PROFILE);
    }

    mod video_favorites {
        use actix_web::{App, http::StatusCode, test};
        use moosicbox_media_api::{MediaApis, test_utils::FakeVideoApi};
        use moosicbox_music_models::{ApiSource, id::Id};
        use moosicbox_video_api::VideoApi as _;
        use moosicbox_video_models::{Channel, ChannelRef, Video, VideoPlaylist, VideoSource};
        use pretty_assertions::assert_eq;
        use serde_json::Value;
        use switchy_database::profiles::PROFILES;

        use super::{super::*, profile};
        use crate::{
            db::video::VideoItemKind,
            video::{LibraryVideoApi, LibraryVideoError},
        };

        fn tube() -> ApiSource {
            ApiSource::register("LibraryApiVideoTube", "Library Api Video Tube")
        }

        fn sid(id: &str) -> Id {
            Id::String(id.to_string())
        }

        fn source() -> FakeVideoApi {
            let channel = ChannelRef {
                id: sid("UC1"),
                name: "Channel".into(),
            };
            let video = |id: &str| Video {
                id: sid(id),
                title: format!("Video {id}"),
                duration: 10.0,
                channel: Some(channel.clone()),
                source: VideoSource::Api(tube()),
                api_source: tube(),
                ..Video::default()
            };
            FakeVideoApi::new(tube())
                .with_videos(vec![video("v1"), video("v2")])
                .with_channels(vec![Channel {
                    id: sid("UC1"),
                    title: "Channel".into(),
                    source: VideoSource::Api(tube()),
                    api_source: tube(),
                    ..Channel::default()
                }])
                .with_playlist(
                    VideoPlaylist {
                        id: sid("PL1"),
                        title: "Playlist".into(),
                        owner: Some(channel),
                        source: VideoSource::Api(tube()),
                        api_source: tube(),
                        ..VideoPlaylist::default()
                    },
                    vec![sid("v2"), sid("v1")],
                )
                .with_library()
        }

        /// A profile whose sources are the fake video source and the library's
        /// (cached) video API.
        async fn video_profile(name: &str) -> LibraryDatabase {
            let db = profile(name).await;
            let mut apis = MediaApis::new();
            apis.add_video(source().boxed());
            apis.add_video(std::sync::Arc::new(Box::new(
                LibraryVideoApi::new(db.clone()).cached(),
            )));
            moosicbox_media_api::profiles::PROFILES.add(name.to_string(), apis);
            db
        }

        fn request(
            method: actix_web::http::Method,
            profile: &str,
            path: &str,
        ) -> actix_web::test::TestRequest {
            test::TestRequest::default()
                .method(method)
                .uri(&format!("/library{path}"))
                .insert_header(("moosicbox-profile", profile))
        }

        #[actix_web::test]
        async fn videos_channels_and_playlists_are_added_and_removed() {
            const PROFILE: &str = "library_video_favorites";
            let db = video_profile(PROFILE).await;
            let app =
                test::init_service(App::new().service(bind_services(web::scope("/library")))).await;
            let library = moosicbox_media_api::profiles::PROFILES
                .get(PROFILE)
                .unwrap()
                .video(&ApiSource::library())
                .unwrap();

            // The library's cached API remembers the video isn't there yet.
            assert!(library.video(&Id::Number(1)).await.unwrap().is_none());

            let response = test::call_service(
                &app,
                request(
                    actix_web::http::Method::POST,
                    PROFILE,
                    "/favorites/videos?videoId=v1&apiSource=LibraryApiVideoTube",
                )
                .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let body: Value = test::read_body_json(response).await;
            assert_eq!(body["videoId"], 1);
            assert_eq!(body["title"], "Video v1");
            assert_eq!(body["apiSource"], "Library");

            // Adding cleared what it remembered.
            assert_eq!(
                library
                    .video(&Id::Number(1))
                    .await
                    .unwrap()
                    .map(|x| x.title),
                Some("Video v1".to_string())
            );

            let response = test::call_service(
                &app,
                request(
                    actix_web::http::Method::POST,
                    PROFILE,
                    "/favorites/channels?channelId=UC1&apiSource=LibraryApiVideoTube",
                )
                .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let body: Value = test::read_body_json(response).await;
            assert_eq!(body["title"], "Channel");

            let response = test::call_service(
                &app,
                request(
                    actix_web::http::Method::POST,
                    PROFILE,
                    "/favorites/video-playlists?playlistId=PL1&apiSource=LibraryApiVideoTube",
                )
                .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let body: Value = test::read_body_json(response).await;
            assert_eq!(body["title"], "Playlist");
            assert_eq!(
                library
                    .video_playlist_items(&Id::Number(1), None, None)
                    .await
                    .unwrap()
                    .page
                    .into_items()
                    .into_iter()
                    .map(|x| x.title)
                    .collect::<Vec<_>>(),
                vec!["Video v2".to_string(), "Video v1".to_string()]
            );

            for (path, title) in [
                (
                    "/favorites/video-playlists?playlistId=PL1&apiSource=LibraryApiVideoTube",
                    "Playlist",
                ),
                (
                    "/favorites/videos?videoId=v1&apiSource=LibraryApiVideoTube",
                    "Video v1",
                ),
                (
                    "/favorites/channels?channelId=UC1&apiSource=LibraryApiVideoTube",
                    "Channel",
                ),
            ] {
                let response = test::call_service(
                    &app,
                    request(actix_web::http::Method::DELETE, PROFILE, path).to_request(),
                )
                .await;
                assert_eq!(response.status(), StatusCode::OK, "{path}");
                let body: Value = test::read_body_json(response).await;
                assert_eq!(body["title"], title, "{path}");

                // Gone, so removing it again finds nothing.
                let response = test::call_service(
                    &app,
                    request(actix_web::http::Method::DELETE, PROFILE, path).to_request(),
                )
                .await;
                assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
            }
            assert!(library.video(&Id::Number(1)).await.unwrap().is_none());
            assert_eq!(
                db.select("api_sources").execute(&*db).await.unwrap().len(),
                0
            );

            PROFILES.remove(PROFILE);
            moosicbox_media_api::profiles::PROFILES.remove(PROFILE);
        }

        #[actix_web::test]
        async fn invalid_requests_are_refused() {
            const PROFILE: &str = "library_video_favorites_invalid";
            let _db = video_profile(PROFILE).await;
            ApiSource::register("LibraryApiNoVideos", "No Videos");
            let app =
                test::init_service(App::new().service(bind_services(web::scope("/library")))).await;

            for (method, path, status) in [
                (
                    actix_web::http::Method::POST,
                    "/favorites/videos?videoId=v1&apiSource=NotARegisteredSource",
                    StatusCode::BAD_REQUEST,
                ),
                (
                    actix_web::http::Method::POST,
                    "/favorites/videos?videoId=v1&apiSource=LibraryApiNoVideos",
                    StatusCode::NOT_FOUND,
                ),
                (
                    actix_web::http::Method::POST,
                    "/favorites/videos?videoId=nope&apiSource=LibraryApiVideoTube",
                    StatusCode::NOT_FOUND,
                ),
                (
                    actix_web::http::Method::POST,
                    "/favorites/videos?videoId=abc&apiSource=Library",
                    StatusCode::BAD_REQUEST,
                ),
                (
                    actix_web::http::Method::POST,
                    "/favorites/videos?videoId=5&apiSource=Library",
                    StatusCode::NOT_FOUND,
                ),
                (
                    actix_web::http::Method::POST,
                    "/favorites/channels?channelId=nope&apiSource=LibraryApiVideoTube",
                    StatusCode::NOT_FOUND,
                ),
                (
                    actix_web::http::Method::POST,
                    "/favorites/video-playlists?playlistId=nope&apiSource=LibraryApiVideoTube",
                    StatusCode::NOT_FOUND,
                ),
                (
                    actix_web::http::Method::DELETE,
                    "/favorites/videos?videoId=v1&apiSource=LibraryApiVideoTube",
                    StatusCode::NOT_FOUND,
                ),
                (
                    actix_web::http::Method::POST,
                    "/favorites/videos?apiSource=LibraryApiVideoTube",
                    StatusCode::BAD_REQUEST,
                ),
            ] {
                let response =
                    test::call_service(&app, request(method, PROFILE, path).to_request()).await;
                assert_eq!(response.status(), status, "{path}");
            }

            PROFILES.remove(PROFILE);
            moosicbox_media_api::profiles::PROFILES.remove(PROFILE);
        }

        #[test_log::test]
        fn library_video_errors_map_to_statuses() {
            let status = |error: LibraryVideoError| {
                actix_web::Error::from(error)
                    .as_response_error()
                    .status_code()
            };
            assert_eq!(
                status(LibraryVideoError::NotFound {
                    kind: VideoItemKind::Video,
                    id: sid("v"),
                    api_source: tube(),
                }),
                StatusCode::NOT_FOUND
            );
            assert_eq!(
                status(LibraryVideoError::NotInLibrary {
                    kind: VideoItemKind::Channel,
                    id: sid("c"),
                    api_source: tube(),
                }),
                StatusCode::NOT_FOUND
            );
            assert_eq!(
                status(LibraryVideoError::VideoApi(
                    moosicbox_video_api::Error::UnsupportedAction("add_video")
                )),
                StatusCode::BAD_REQUEST
            );
            assert_eq!(
                status(LibraryVideoError::VideoApi(
                    moosicbox_video_api::Error::Unauthorized
                )),
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                status(LibraryVideoError::VideoApi(
                    moosicbox_video_api::Error::Auth(moosicbox_api_auth::Error::Unauthorized)
                )),
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                status(LibraryVideoError::VideoApi(
                    moosicbox_video_api::Error::Other(Box::new(std::io::Error::other("down")))
                )),
                StatusCode::INTERNAL_SERVER_ERROR
            );
            assert_eq!(
                status(LibraryVideoError::DatabaseFetch(
                    moosicbox_json_utils::database::DatabaseFetchError::InvalidRequest
                )),
                StatusCode::INTERNAL_SERVER_ERROR
            );
        }
    }
}
