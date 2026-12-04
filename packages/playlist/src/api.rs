//! HTTP endpoints for saved playlists.
//!
//! * GET `/playlists` - Every playlist, most recently changed first
//! * POST `/playlists` - Create a playlist
//! * GET `/playlist` - One playlist
//! * PATCH `/playlist` - Rename a playlist
//! * DELETE `/playlist` - Delete a playlist
//! * GET `/playlist-tracks` - A playlist's tracks
//! * POST `/playlist-tracks` - Add tracks to the end of a playlist
//! * DELETE `/playlist-tracks` - Remove a track from a playlist
//! * POST `/playlist-tracks/move` - Move a track to another position
//! * GET `/liked-tracks` - The liked tracks, most recently liked first
//! * POST `/liked-tracks` - Like a track
//! * DELETE `/liked-tracks` - Unlike a track
//!
//! ```rust,no_run
//! # use actix_web::App;
//! # use moosicbox_playlist::api::bind_services;
//! let app = App::new().service(bind_services(actix_web::web::scope("/playlist")));
//! ```

#![allow(clippy::needless_for_each)]

use actix_web::{
    HttpResponse, Result, Scope,
    dev::{ServiceFactory, ServiceRequest},
    error::{ErrorInternalServerError, ErrorNotFound},
    route,
    web::{self, Json},
};
use moosicbox_music_models::api::ApiTrack;
use serde::Deserialize;
use switchy_database::profiles::LibraryDatabase;

use crate::models::{AddPlaylistTracks, ApiPlaylist, CreatePlaylist, UpdatePlaylist};

/// Binds the playlist endpoints to `scope`.
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(playlists_endpoint)
        .service(create_playlist_endpoint)
        .service(playlist_endpoint)
        .service(rename_playlist_endpoint)
        .service(delete_playlist_endpoint)
        .service(playlist_tracks_endpoint)
        .service(add_playlist_tracks_endpoint)
        .service(remove_playlist_track_endpoint)
        .service(move_playlist_track_endpoint)
        .service(liked_tracks_endpoint)
        .service(like_track_endpoint)
        .service(unlike_track_endpoint)
}

/// `OpenAPI` documentation for the playlist endpoints.
#[cfg(feature = "openapi")]
#[derive(utoipa::OpenApi)]
#[openapi(
    tags((name = "Playlist")),
    paths(
        playlists_endpoint,
        create_playlist_endpoint,
        playlist_endpoint,
        rename_playlist_endpoint,
        delete_playlist_endpoint,
        playlist_tracks_endpoint,
        add_playlist_tracks_endpoint,
        remove_playlist_track_endpoint,
        move_playlist_track_endpoint,
        liked_tracks_endpoint,
        like_track_endpoint,
        unlike_track_endpoint,
    ),
    components(schemas(ApiPlaylist, CreatePlaylist, UpdatePlaylist, AddPlaylistTracks))
)]
pub struct Api;

/// Query parameters naming a playlist.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistQuery {
    /// The playlist's ID.
    playlist_id: u64,
}

/// Query parameters naming a track in a playlist.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistTrackQuery {
    /// The playlist's ID.
    playlist_id: u64,
    /// The track's position in the playlist, counting from zero.
    position: usize,
}

/// Query parameters moving a track within a playlist.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MovePlaylistTrackQuery {
    /// The playlist's ID.
    playlist_id: u64,
    /// The track's position, counting from zero.
    from: usize,
    /// The position it moves to.
    to: usize,
}

/// Lists every playlist, most recently changed first.
///
/// # Errors
///
/// * If reading the playlists from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        get,
        path = "/playlists",
        description = "Get every playlist, most recently changed first",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses((status = 200, description = "The playlists", body = Vec<ApiPlaylist>))
    )
)]
#[route("/playlists", method = "GET")]
pub async fn playlists_endpoint(db: LibraryDatabase) -> Result<Json<Vec<ApiPlaylist>>> {
    Ok(Json(
        crate::get_playlists(&db)
            .await
            .map_err(ErrorInternalServerError)?,
    ))
}

/// Creates a playlist.
///
/// # Errors
///
/// * If writing the playlist to the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        post,
        path = "/playlists",
        description = "Create a playlist",
        request_body = CreatePlaylist,
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses((status = 200, description = "The new playlist", body = ApiPlaylist))
    )
)]
#[route("/playlists", method = "POST")]
pub async fn create_playlist_endpoint(
    body: Json<CreatePlaylist>,
    db: LibraryDatabase,
) -> Result<Json<ApiPlaylist>> {
    Ok(Json(
        crate::create_playlist(&db, &body)
            .await
            .map_err(ErrorInternalServerError)?,
    ))
}

/// Gets one playlist.
///
/// # Errors
///
/// * If there's no playlist with that ID
/// * If reading the playlist from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        get,
        path = "/playlist",
        description = "Get a playlist",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = u64, Query, description = "The playlist's ID"),
        ),
        responses(
            (status = 200, description = "The playlist", body = ApiPlaylist),
            (status = 404, description = "There's no playlist with that ID"),
        )
    )
)]
#[route("/playlist", method = "GET")]
pub async fn playlist_endpoint(
    query: web::Query<PlaylistQuery>,
    db: LibraryDatabase,
) -> Result<Json<ApiPlaylist>> {
    crate::get_playlist(&db, query.playlist_id)
        .await
        .map_err(ErrorInternalServerError)?
        .map(Json)
        .ok_or_else(|| ErrorNotFound("Playlist not found"))
}

/// Renames a playlist.
///
/// # Errors
///
/// * If there's no playlist with that ID
/// * If writing the playlist to the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        patch,
        path = "/playlist",
        description = "Rename a playlist",
        request_body = UpdatePlaylist,
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = u64, Query, description = "The playlist's ID"),
        ),
        responses(
            (status = 200, description = "The renamed playlist", body = ApiPlaylist),
            (status = 404, description = "There's no playlist with that ID"),
        )
    )
)]
#[route("/playlist", method = "PATCH")]
pub async fn rename_playlist_endpoint(
    query: web::Query<PlaylistQuery>,
    body: Json<UpdatePlaylist>,
    db: LibraryDatabase,
) -> Result<Json<ApiPlaylist>> {
    crate::rename_playlist(&db, query.playlist_id, &body.name)
        .await
        .map_err(ErrorInternalServerError)?
        .map(Json)
        .ok_or_else(|| ErrorNotFound("Playlist not found"))
}

/// Deletes a playlist and its tracks.
///
/// # Errors
///
/// * If deleting the playlist from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        delete,
        path = "/playlist",
        description = "Delete a playlist",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = u64, Query, description = "The playlist's ID"),
        ),
        responses((status = 204, description = "The playlist is gone"))
    )
)]
#[route("/playlist", method = "DELETE")]
pub async fn delete_playlist_endpoint(
    query: web::Query<PlaylistQuery>,
    db: LibraryDatabase,
) -> Result<HttpResponse> {
    crate::delete_playlist(&db, query.playlist_id)
        .await
        .map_err(ErrorInternalServerError)?;

    Ok(HttpResponse::NoContent().finish())
}

/// Gets a playlist's tracks, in order.
///
/// # Errors
///
/// * If reading the tracks from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        get,
        path = "/playlist-tracks",
        description = "Get a playlist's tracks, in order",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = u64, Query, description = "The playlist's ID"),
        ),
        responses((status = 200, description = "The playlist's tracks", body = Vec<ApiTrack>))
    )
)]
#[route("/playlist-tracks", method = "GET")]
pub async fn playlist_tracks_endpoint(
    query: web::Query<PlaylistQuery>,
    db: LibraryDatabase,
) -> Result<Json<Vec<ApiTrack>>> {
    Ok(Json(
        crate::get_playlist_tracks(&db, query.playlist_id)
            .await
            .map_err(ErrorInternalServerError)?,
    ))
}

/// Adds tracks to the end of a playlist.
///
/// # Errors
///
/// * If there's no playlist with that ID
/// * If writing the tracks to the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        post,
        path = "/playlist-tracks",
        description = "Add tracks to the end of a playlist",
        request_body = AddPlaylistTracks,
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = u64, Query, description = "The playlist's ID"),
        ),
        responses(
            (status = 200, description = "The playlist with its new tracks", body = ApiPlaylist),
            (status = 404, description = "There's no playlist with that ID"),
        )
    )
)]
#[route("/playlist-tracks", method = "POST")]
pub async fn add_playlist_tracks_endpoint(
    query: web::Query<PlaylistQuery>,
    body: Json<AddPlaylistTracks>,
    db: LibraryDatabase,
) -> Result<Json<ApiPlaylist>> {
    if crate::get_playlist(&db, query.playlist_id)
        .await
        .map_err(ErrorInternalServerError)?
        .is_none()
    {
        return Err(ErrorNotFound("Playlist not found"));
    }
    crate::add_playlist_tracks(&db, query.playlist_id, &body.tracks)
        .await
        .map_err(ErrorInternalServerError)?;

    crate::get_playlist(&db, query.playlist_id)
        .await
        .map_err(ErrorInternalServerError)?
        .map(Json)
        .ok_or_else(|| ErrorNotFound("Playlist not found"))
}

/// Removes a track from a playlist.
///
/// # Errors
///
/// * If the playlist has no track at that position
/// * If deleting the track from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        delete,
        path = "/playlist-tracks",
        description = "Remove a track from a playlist",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = u64, Query, description = "The playlist's ID"),
            ("position" = usize, Query, description = "The track's position, counting from zero"),
        ),
        responses(
            (status = 204, description = "The track is gone"),
            (status = 404, description = "The playlist has no track at that position"),
        )
    )
)]
#[route("/playlist-tracks", method = "DELETE")]
pub async fn remove_playlist_track_endpoint(
    query: web::Query<PlaylistTrackQuery>,
    db: LibraryDatabase,
) -> Result<HttpResponse> {
    if crate::remove_playlist_track(&db, query.playlist_id, query.position)
        .await
        .map_err(ErrorInternalServerError)?
    {
        Ok(HttpResponse::NoContent().finish())
    } else {
        Err(ErrorNotFound("Track not found"))
    }
}

/// Moves a track to another position in its playlist, shifting the tracks
/// between by one.
///
/// # Errors
///
/// * If the playlist has no track at either position
/// * If writing the new order to the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        post,
        path = "/playlist-tracks/move",
        description = "Move a track to another position in its playlist",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = u64, Query, description = "The playlist's ID"),
            ("from" = usize, Query, description = "The track's position, counting from zero"),
            ("to" = usize, Query, description = "The position it moves to"),
        ),
        responses(
            (status = 204, description = "The track moved"),
            (status = 404, description = "The playlist has no track at one of the positions"),
        )
    )
)]
#[route("/playlist-tracks/move", method = "POST")]
pub async fn move_playlist_track_endpoint(
    query: web::Query<MovePlaylistTrackQuery>,
    db: LibraryDatabase,
) -> Result<HttpResponse> {
    if crate::move_playlist_track(&db, query.playlist_id, query.from, query.to)
        .await
        .map_err(ErrorInternalServerError)?
    {
        Ok(HttpResponse::NoContent().finish())
    } else {
        Err(ErrorNotFound("Track not found"))
    }
}

/// Query parameters naming a liked track.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LikedTrackQuery {
    /// The track's ID.
    track_id: String,
    /// The track's source.
    source: String,
}

/// Lists the liked tracks, most recently liked first.
///
/// # Errors
///
/// * If reading the liked tracks from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        get,
        path = "/liked-tracks",
        description = "Get the liked tracks, most recently liked first",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses((status = 200, description = "The liked tracks", body = Vec<ApiTrack>))
    )
)]
#[route("/liked-tracks", method = "GET")]
pub async fn liked_tracks_endpoint(db: LibraryDatabase) -> Result<Json<Vec<ApiTrack>>> {
    Ok(Json(
        crate::get_liked_tracks(&db)
            .await
            .map_err(ErrorInternalServerError)?,
    ))
}

/// Likes a track.
///
/// # Errors
///
/// * If writing the track to the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        post,
        path = "/liked-tracks",
        description = "Like a track",
        request_body = ApiTrack,
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses((status = 204, description = "The track is liked"))
    )
)]
#[route("/liked-tracks", method = "POST")]
pub async fn like_track_endpoint(
    body: Json<ApiTrack>,
    db: LibraryDatabase,
) -> Result<HttpResponse> {
    crate::like_track(&db, &body)
        .await
        .map_err(ErrorInternalServerError)?;

    Ok(HttpResponse::NoContent().finish())
}

/// Unlikes a track.
///
/// # Errors
///
/// * If deleting the track from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        delete,
        path = "/liked-tracks",
        description = "Unlike a track",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("trackId" = String, Query, description = "The track's ID"),
            ("source" = String, Query, description = "The track's source"),
        ),
        responses((status = 204, description = "The track isn't liked"))
    )
)]
#[route("/liked-tracks", method = "DELETE")]
pub async fn unlike_track_endpoint(
    query: web::Query<LikedTrackQuery>,
    db: LibraryDatabase,
) -> Result<HttpResponse> {
    crate::unlike_track(&db, &query.track_id, &query.source)
        .await
        .map_err(ErrorInternalServerError)?;

    Ok(HttpResponse::NoContent().finish())
}
