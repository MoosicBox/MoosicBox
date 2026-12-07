//! HTTP endpoints for saved playlists.
//!
//! * GET `/playlists` - Every playlist, most recently changed first
//! * POST `/playlists` - Create a playlist
//! * GET `/playlist` - One playlist
//! * PATCH `/playlist` - Rename a playlist
//! * DELETE `/playlist` - Delete a playlist
//! * GET `/playlist-items` - A playlist's items (tracks and videos)
//! * POST `/playlist-items` - Add items to the end of a playlist
//! * DELETE `/playlist-items` - Remove an item from a playlist
//! * POST `/playlist-items/move` - Move an item to another position
//! * GET `/liked-items` - The liked items, most recently liked first
//! * POST `/liked-items` - Like an item
//! * DELETE `/liked-items` - Unlike an item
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
use moosicbox_media_models::{ApiMediaItem, MediaKind};
use serde::Deserialize;
use switchy_database::profiles::LibraryDatabase;

use crate::models::{AddPlaylistItems, ApiPlaylist, CreatePlaylist, UpdatePlaylist};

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
        .service(playlist_items_endpoint)
        .service(add_playlist_items_endpoint)
        .service(remove_playlist_item_endpoint)
        .service(move_playlist_item_endpoint)
        .service(liked_items_endpoint)
        .service(like_item_endpoint)
        .service(unlike_item_endpoint)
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
        playlist_items_endpoint,
        add_playlist_items_endpoint,
        remove_playlist_item_endpoint,
        move_playlist_item_endpoint,
        liked_items_endpoint,
        like_item_endpoint,
        unlike_item_endpoint,
    ),
    components(schemas(
        ApiPlaylist,
        CreatePlaylist,
        UpdatePlaylist,
        AddPlaylistItems,
        ApiMediaItem,
        MediaKind,
    ))
)]
pub struct Api;

/// Query parameters naming a playlist.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistQuery {
    /// The playlist's ID.
    playlist_id: u64,
}

/// Query parameters naming an item in a playlist.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistItemQuery {
    /// The playlist's ID.
    playlist_id: u64,
    /// The item's position in the playlist, counting from zero.
    position: usize,
}

/// Query parameters moving an item within a playlist.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MovePlaylistItemQuery {
    /// The playlist's ID.
    playlist_id: u64,
    /// The item's position, counting from zero.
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

/// Deletes a playlist and its items.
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

/// Gets a playlist's items, in order.
///
/// # Errors
///
/// * If reading the items from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        get,
        path = "/playlist-items",
        description = "Get a playlist's items (tracks and videos), in order",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = u64, Query, description = "The playlist's ID"),
        ),
        responses((status = 200, description = "The playlist's items", body = Vec<ApiMediaItem>))
    )
)]
#[route("/playlist-items", method = "GET")]
pub async fn playlist_items_endpoint(
    query: web::Query<PlaylistQuery>,
    db: LibraryDatabase,
) -> Result<Json<Vec<ApiMediaItem>>> {
    Ok(Json(
        crate::get_playlist_items(&db, query.playlist_id)
            .await
            .map_err(ErrorInternalServerError)?,
    ))
}

/// Adds items to the end of a playlist.
///
/// # Errors
///
/// * If there's no playlist with that ID
/// * If writing the items to the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        post,
        path = "/playlist-items",
        description = "Add items (tracks and videos) to the end of a playlist",
        request_body = AddPlaylistItems,
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = u64, Query, description = "The playlist's ID"),
        ),
        responses(
            (status = 200, description = "The playlist with its new items", body = ApiPlaylist),
            (status = 404, description = "There's no playlist with that ID"),
        )
    )
)]
#[route("/playlist-items", method = "POST")]
pub async fn add_playlist_items_endpoint(
    query: web::Query<PlaylistQuery>,
    body: Json<AddPlaylistItems>,
    db: LibraryDatabase,
) -> Result<Json<ApiPlaylist>> {
    if crate::get_playlist(&db, query.playlist_id)
        .await
        .map_err(ErrorInternalServerError)?
        .is_none()
    {
        return Err(ErrorNotFound("Playlist not found"));
    }
    crate::add_playlist_items(&db, query.playlist_id, &body.items)
        .await
        .map_err(ErrorInternalServerError)?;

    crate::get_playlist(&db, query.playlist_id)
        .await
        .map_err(ErrorInternalServerError)?
        .map(Json)
        .ok_or_else(|| ErrorNotFound("Playlist not found"))
}

/// Removes an item from a playlist.
///
/// # Errors
///
/// * If the playlist has no item at that position
/// * If deleting the item from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        delete,
        path = "/playlist-items",
        description = "Remove an item from a playlist",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = u64, Query, description = "The playlist's ID"),
            ("position" = usize, Query, description = "The item's position, counting from zero"),
        ),
        responses(
            (status = 204, description = "The item is gone"),
            (status = 404, description = "The playlist has no item at that position"),
        )
    )
)]
#[route("/playlist-items", method = "DELETE")]
pub async fn remove_playlist_item_endpoint(
    query: web::Query<PlaylistItemQuery>,
    db: LibraryDatabase,
) -> Result<HttpResponse> {
    if crate::remove_playlist_item(&db, query.playlist_id, query.position)
        .await
        .map_err(ErrorInternalServerError)?
    {
        Ok(HttpResponse::NoContent().finish())
    } else {
        Err(ErrorNotFound("Item not found"))
    }
}

/// Moves an item to another position in its playlist, shifting the items
/// between by one.
///
/// # Errors
///
/// * If the playlist has no item at either position
/// * If writing the new order to the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        post,
        path = "/playlist-items/move",
        description = "Move an item to another position in its playlist",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("playlistId" = u64, Query, description = "The playlist's ID"),
            ("from" = usize, Query, description = "The item's position, counting from zero"),
            ("to" = usize, Query, description = "The position it moves to"),
        ),
        responses(
            (status = 204, description = "The item moved"),
            (status = 404, description = "The playlist has no item at one of the positions"),
        )
    )
)]
#[route("/playlist-items/move", method = "POST")]
pub async fn move_playlist_item_endpoint(
    query: web::Query<MovePlaylistItemQuery>,
    db: LibraryDatabase,
) -> Result<HttpResponse> {
    if crate::move_playlist_item(&db, query.playlist_id, query.from, query.to)
        .await
        .map_err(ErrorInternalServerError)?
    {
        Ok(HttpResponse::NoContent().finish())
    } else {
        Err(ErrorNotFound("Item not found"))
    }
}

/// Query parameters naming a liked item.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LikedItemQuery {
    /// The item's kind.
    #[serde(rename = "type")]
    kind: MediaKind,
    /// The item's ID in its source.
    id: String,
    /// The item's source.
    source: String,
}

/// Lists the liked items, most recently liked first.
///
/// # Errors
///
/// * If reading the liked items from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        get,
        path = "/liked-items",
        description = "Get the liked items (tracks and videos), most recently liked first",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses((status = 200, description = "The liked items", body = Vec<ApiMediaItem>))
    )
)]
#[route("/liked-items", method = "GET")]
pub async fn liked_items_endpoint(db: LibraryDatabase) -> Result<Json<Vec<ApiMediaItem>>> {
    Ok(Json(
        crate::get_liked_items(&db)
            .await
            .map_err(ErrorInternalServerError)?,
    ))
}

/// Likes an item.
///
/// # Errors
///
/// * If writing the item to the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        post,
        path = "/liked-items",
        description = "Like an item (a track or a video)",
        request_body = ApiMediaItem,
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
        ),
        responses((status = 204, description = "The item is liked"))
    )
)]
#[route("/liked-items", method = "POST")]
pub async fn like_item_endpoint(
    body: Json<ApiMediaItem>,
    db: LibraryDatabase,
) -> Result<HttpResponse> {
    crate::like_item(&db, &body)
        .await
        .map_err(ErrorInternalServerError)?;

    Ok(HttpResponse::NoContent().finish())
}

/// Unlikes an item.
///
/// # Errors
///
/// * If the query doesn't name an item kind, id, and source
/// * If deleting the item from the database fails
#[cfg_attr(
    feature = "openapi", utoipa::path(
        tags = ["Playlist"],
        delete,
        path = "/liked-items",
        description = "Unlike an item",
        params(
            ("moosicbox-profile" = String, Header, description = "MoosicBox profile"),
            ("type" = MediaKind, Query, description = "The item's kind: TRACK or VIDEO"),
            ("id" = String, Query, description = "The item's ID in its source"),
            ("source" = String, Query, description = "The item's source"),
        ),
        responses((status = 204, description = "The item isn't liked"))
    )
)]
#[route("/liked-items", method = "DELETE")]
pub async fn unlike_item_endpoint(
    query: web::Query<LikedItemQuery>,
    db: LibraryDatabase,
) -> Result<HttpResponse> {
    crate::unlike_item(&db, query.kind, &query.id, &query.source)
        .await
        .map_err(ErrorInternalServerError)?;

    Ok(HttpResponse::NoContent().finish())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use actix_web::{App, http::StatusCode, test};
    use moosicbox_music_models::{ApiSource, api::ApiTrack, id::Id};
    use moosicbox_video_models::api::ApiVideo;
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};
    use switchy_database::{Database, profiles::PROFILES};

    use super::*;

    async fn profile(name: &str) {
        let db: Arc<Box<dyn Database>> =
            Arc::new(switchy_database_connection::init_sqlite_rusqlite(None).unwrap());
        moosicbox_schema::migrate_library_sqlite(&**db)
            .await
            .unwrap();
        PROFILES.add(name.to_string(), db);
    }

    fn track(id: u64) -> ApiMediaItem {
        ApiTrack {
            track_id: Id::Number(id),
            title: format!("Track {id}"),
            duration: 10.0,
            api_source: ApiSource::library(),
            ..ApiTrack::default()
        }
        .into()
    }

    fn video(id: &str) -> ApiMediaItem {
        ApiVideo {
            video_id: Id::String(id.into()),
            title: format!("Video {id}"),
            duration: 20.0,
            api_source: ApiSource::register("YouTube", "YouTube"),
            ..ApiVideo::default()
        }
        .into()
    }

    #[actix_web::test]
    async fn playlists_and_likes_take_and_give_tagged_items() {
        const PROFILE: &str = "playlist_items_api";
        profile(PROFILE).await;
        let app =
            test::init_service(App::new().service(bind_services(web::scope("/playlist")))).await;
        let request = |method: test::TestRequest, uri: &str| {
            method
                .uri(&format!("/playlist{uri}"))
                .insert_header(("moosicbox-profile", PROFILE))
        };

        // Create a playlist with a track and a video, then add another video
        let created: ApiPlaylist = test::call_and_read_body_json(
            &app,
            request(test::TestRequest::post(), "/playlists")
                .set_json(json!({"name": "Mixed", "items": [track(1), video("a")]}))
                .to_request(),
        )
        .await;
        assert_eq!(created.item_count, 2);
        let added: ApiPlaylist = test::call_and_read_body_json(
            &app,
            request(
                test::TestRequest::post(),
                &format!("/playlist-items?playlistId={}", created.id),
            )
            .set_json(AddPlaylistItems {
                items: vec![video("b")],
            })
            .to_request(),
        )
        .await;
        assert_eq!(added.item_count, 3);
        assert!((added.duration - 50.0).abs() < f64::EPSILON);

        let items: Value = test::call_and_read_body_json(
            &app,
            request(
                test::TestRequest::get(),
                &format!("/playlist-items?playlistId={}", created.id),
            )
            .to_request(),
        )
        .await;
        assert_eq!(
            items
                .as_array()
                .unwrap()
                .iter()
                .map(|item| (item["type"].clone(), item["title"].clone()))
                .collect::<Vec<_>>(),
            vec![
                (json!("TRACK"), json!("Track 1")),
                (json!("VIDEO"), json!("Video a")),
                (json!("VIDEO"), json!("Video b")),
            ]
        );
        let items: Vec<ApiMediaItem> = serde_json::from_value(items).unwrap();
        assert_eq!(items, vec![track(1), video("a"), video("b")]);

        // Move and remove by position
        let response = test::call_service(
            &app,
            request(
                test::TestRequest::post(),
                &format!("/playlist-items/move?playlistId={}&from=2&to=0", created.id),
            )
            .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let response = test::call_service(
            &app,
            request(
                test::TestRequest::delete(),
                &format!("/playlist-items?playlistId={}&position=1", created.id),
            )
            .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let items: Vec<ApiMediaItem> = test::call_and_read_body_json(
            &app,
            request(
                test::TestRequest::get(),
                &format!("/playlist-items?playlistId={}", created.id),
            )
            .to_request(),
        )
        .await;
        assert_eq!(items, vec![video("b"), video("a")]);

        // An untagged track is no item
        let response = test::call_service(
            &app,
            request(
                test::TestRequest::post(),
                &format!("/playlist-items?playlistId={}", created.id),
            )
            .set_json(json!({"items": [{"trackId": 1}]}))
            .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = test::call_service(
            &app,
            request(test::TestRequest::post(), "/playlist-items?playlistId=404")
                .set_json(AddPlaylistItems { items: vec![] })
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = test::call_service(
            &app,
            request(
                test::TestRequest::delete(),
                &format!("/playlist-items?playlistId={}&position=9", created.id),
            )
            .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // Like a video and a track with the same id, then unlike the video
        for item in [video("1"), track(1)] {
            let response = test::call_service(
                &app,
                request(test::TestRequest::post(), "/liked-items")
                    .set_json(&item)
                    .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
        }
        let liked: Vec<ApiMediaItem> = test::call_and_read_body_json(
            &app,
            request(test::TestRequest::get(), "/liked-items").to_request(),
        )
        .await;
        assert_eq!(liked, vec![track(1), video("1")]);

        let response = test::call_service(
            &app,
            request(
                test::TestRequest::delete(),
                "/liked-items?type=VIDEO&id=1&source=YouTube",
            )
            .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let liked: Vec<ApiMediaItem> = test::call_and_read_body_json(
            &app,
            request(test::TestRequest::get(), "/liked-items").to_request(),
        )
        .await;
        assert_eq!(liked, vec![track(1)]);

        // Unliking needs a kind
        for query in ["id=1&source=Library", "type=SONG&id=1&source=Library"] {
            let response = test::call_service(
                &app,
                request(
                    test::TestRequest::delete(),
                    &format!("/liked-items?{query}"),
                )
                .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{query}");
        }
    }
}
