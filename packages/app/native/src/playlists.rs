//! Saved playlist routes.
//!
//! Playlists live on the server (`/playlist/...`). These routes render the
//! playlists pages and change playlists for them, answering with the parts of
//! the page that changed.
//!
//! Routes that add tracks name them with query parameters: `queue=true` for
//! the current play queue, or a `source` with an `albumId` or a `trackId`.

use hyperchad::{renderer::Content, router::RouteRequest};
use moosicbox_app_native_ui::{TrackList, dialog_slot, playlists as ui, toast};
use moosicbox_music_models::{ApiSource, api::ApiTrack};
use moosicbox_playlist_models::{AddPlaylistTracks, ApiPlaylist, CreatePlaylist, UpdatePlaylist};
use serde::{Deserialize, de::DeserializeOwned};
use switchy::http::models::Method;

use crate::{
    STATE, convert_state,
    routes::{
        CLIENT, ForServer as _, RouteError, album_music_api, require_ready_connection, titled,
    },
};

/// A form naming a playlist.
#[derive(Deserialize)]
struct NameForm {
    name: String,
}

/// Handles the playlists pages and creating, renaming and deleting
/// playlists.
///
/// * `GET` shows the playlist named by `playlistId`, else the list.
/// * `POST` creates a playlist from a `name` form, with the tracks named by
///   the query, if any.
/// * `PATCH` renames the playlist `playlistId` from a `name` form.
/// * `DELETE` deletes the playlist `playlistId` and shows the list.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::MissingQueryParam`] if `playlistId` is missing
/// * [`RouteError::ParseInt`] if `playlistId` is not a number
/// * [`RouteError::ParseBody`] if the form is invalid
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn playlists_route(req: RouteRequest) -> Result<Option<Content>, RouteError> {
    let host = host().await?;

    Ok(Some(match req.method {
        Method::Get => {
            let state = convert_state(&STATE).await;
            if req.query.contains_key("playlistId") {
                let id = playlist_id(&req)?;
                let (playlist, tracks) = fetch_playlist(&host, id).await?;
                titled(
                    ui::playlist_page(&state, &host, &playlist, &tracks),
                    &playlist.name,
                )
                .into()
            } else {
                titled(
                    ui::playlists_page(&state, &fetch_playlists(&host).await?),
                    "Playlists",
                )
                .into()
            }
        }
        Method::Post => {
            let NameForm { name } = req.parse_form()?;
            let tracks = selected_tracks(&req).await?;
            let count = tracks.len();
            let playlist: ApiPlaylist = server_json(
                CLIENT
                    .post(&format!("{host}/playlist/playlists"))
                    .json(&CreatePlaylist { name, tracks }),
            )
            .await?;

            if has_selection(&req) {
                added(&format!("Created {}", playlist.name), count)
            } else {
                fragments(ui::playlists_content(&fetch_playlists(&host).await?))
            }
        }
        Method::Patch => {
            let id = playlist_id(&req)?;
            let NameForm { name } = req.parse_form()?;
            let _: ApiPlaylist = server_json(
                CLIENT
                    .patch(&format!("{host}/playlist/playlist"))
                    .query_param("playlistId", &id.to_string())
                    .json(&UpdatePlaylist { name }),
            )
            .await?;
            return Ok(None);
        }
        Method::Delete => {
            let id = playlist_id(&req)?;
            server_ok(
                CLIENT
                    .delete(&format!("{host}/playlist/playlist"))
                    .query_param("playlistId", &id.to_string()),
            )
            .await?;

            Content::builder()
                .with_fragments(dialog_slot())
                .with_fragments(ui::playlists_content(&fetch_playlists(&host).await?))
                .build()
        }
        _ => return Err(RouteError::UnsupportedMethod),
    }))
}

/// Handles a playlist's tracks.
///
/// * `POST` adds the tracks named by the query to the playlist `playlistId`.
/// * `DELETE` removes the track at `position` from the playlist
///   `playlistId`, and shows the playlist.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::MissingQueryParam`] if a parameter is missing
/// * [`RouteError::ParseInt`] if a number is invalid
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn playlist_tracks_route(req: RouteRequest) -> Result<Content, RouteError> {
    let host = host().await?;
    let id = playlist_id(&req)?;

    match req.method {
        Method::Post => {
            let tracks = selected_tracks(&req).await?;
            let count = tracks.len();
            let playlist: ApiPlaylist = server_json(
                CLIENT
                    .post(&format!("{host}/playlist/playlist-tracks"))
                    .query_param("playlistId", &id.to_string())
                    .json(&AddPlaylistTracks { tracks }),
            )
            .await?;

            Ok(added(&format!("Added to {}", playlist.name), count))
        }
        Method::Delete => {
            let position = req
                .query
                .get("position")
                .ok_or(RouteError::MissingQueryParam("position"))?
                .parse::<usize>()?;
            server_ok(
                CLIENT
                    .delete(&format!("{host}/playlist/playlist-tracks"))
                    .query_param("playlistId", &id.to_string())
                    .query_param("position", &position.to_string()),
            )
            .await?;

            let (playlist, tracks) = fetch_playlist(&host, id).await?;
            Ok(fragments(ui::playlist_content(&host, &playlist, &tracks)))
        }
        _ => Err(RouteError::UnsupportedMethod),
    }
}

/// Moves the track at `from` in the playlist `id` to `to`, and renders the
/// playlist in its new order.
///
/// # Errors
///
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn move_track(
    id: u64,
    from: u16,
    to: u16,
) -> Result<hyperchad::template::Containers, RouteError> {
    let host = host().await?;
    server_ok(
        CLIENT
            .post(&format!("{host}/playlist/playlist-tracks/move"))
            .query_param("playlistId", &id.to_string())
            .query_param("from", &from.to_string())
            .query_param("to", &to.to_string()),
    )
    .await?;

    let (playlist, tracks) = fetch_playlist(&host, id).await?;
    Ok(ui::playlist_content(&host, &playlist, &tracks))
}

/// Handles opening the dialog that adds the tracks named by the query to a
/// playlist.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn add_to_playlist_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = host().await?;

    let selection = ["queue", "source", "albumId", "trackId"]
        .into_iter()
        .filter_map(|name| {
            req.query.get(name).map(|value| {
                format!(
                    "{name}={}",
                    moosicbox_app_native_ui::albums::encode_query_value(value)
                )
            })
        })
        .collect::<Vec<_>>()
        .join("&");

    Ok(fragments(ui::add_to_playlist_dialog(
        &fetch_playlists(&host).await?,
        &selection,
    )))
}

/// Handles the liked tracks.
///
/// * `GET` shows the liked tracks page.
/// * `POST` likes the track named by `source` and `trackId`.
/// * `DELETE` unlikes it.
///
/// Liking and unliking answer with the track's heart in its new state, or
/// with the liked tracks when `from=liked`.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::MissingQueryParam`] if `source` or `trackId` is missing
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::MusicApi`] if the track can't be looked up
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn liked_tracks_route(req: RouteRequest) -> Result<Content, RouteError> {
    let host = host().await?;

    let track = match req.method {
        Method::Get => {
            let state = convert_state(&STATE).await;
            let tracks = fetch_liked(&host).await?;
            return Ok(titled(
                ui::liked_tracks_page(&state, &host, &tracks),
                "Liked Tracks",
            )
            .into());
        }
        Method::Post => {
            let track = selected_tracks(&req)
                .await?
                .into_iter()
                .next()
                .ok_or_else(|| RouteError::RouteFailed("No such track".into()))?;
            server_ok(
                CLIENT
                    .post(&format!("{host}/playlist/liked-tracks"))
                    .json(&track),
            )
            .await?;
            track
        }
        Method::Delete => {
            let query = |name| {
                req.query
                    .get(name)
                    .ok_or(RouteError::MissingQueryParam(name))
            };
            let source = ApiSource::try_from(query("source")?.as_str())?;
            let track_id = query("trackId")?;
            server_ok(
                CLIENT
                    .delete(&format!("{host}/playlist/liked-tracks"))
                    .query_param("trackId", track_id)
                    .query_param("source", source.as_ref()),
            )
            .await?;
            ApiTrack {
                track_id: track_id.into(),
                api_source: source,
                ..ApiTrack::default()
            }
        }
        _ => return Err(RouteError::UnsupportedMethod),
    };

    if req.query.get("from").is_some_and(|from| from == "liked") {
        let tracks = fetch_liked(&host).await?;
        return Ok(fragments(ui::liked_tracks_content(&host, &tracks)));
    }

    Ok(fragments(ui::like_button(
        &track,
        matches!(req.method, Method::Post),
    )))
}

/// Fetches the liked tracks, for marking them.
///
/// # Errors
///
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn fetch_liked_tracks() -> Result<ui::LikedTracks, RouteError> {
    let host = host().await?;
    Ok(ui::LikedTracks::new(&fetch_liked(&host).await?))
}

/// Fetches the tracks of `list`.
///
/// # Errors
///
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn fetch_track_list(list: TrackList) -> Result<Vec<ApiTrack>, RouteError> {
    let host = host().await?;
    match list {
        TrackList::Playlist { id } => fetch_tracks(&host, id).await,
        TrackList::Liked => fetch_liked(&host).await,
    }
}

/// Answers an addition by closing the dialog and saying how it went.
fn added(what: &str, count: usize) -> Content {
    let tracks = if count == 1 {
        "1 track".to_string()
    } else {
        format!("{count} tracks")
    };

    Content::builder()
        .with_fragments(dialog_slot())
        .with_fragments(toast(&format!("{what}: {tracks}")))
        .build()
}

fn fragments(markup: hyperchad::template::Containers) -> Content {
    Content::builder().with_fragments(markup).build()
}

fn has_selection(req: &RouteRequest) -> bool {
    req.query.contains_key("queue") || req.query.contains_key("source")
}

/// The tracks the query names, or none.
async fn selected_tracks(req: &RouteRequest) -> Result<Vec<ApiTrack>, RouteError> {
    if req.query.get("queue").is_some_and(|queue| queue == "true") {
        return Ok(STATE
            .get_current_session()
            .await
            .map(|session| session.playlist.tracks)
            .unwrap_or_default());
    }

    let Some(source) = req.query.get("source") else {
        return Ok(vec![]);
    };
    let source = ApiSource::try_from(source.as_str())?;
    let api = album_music_api(&source).await?;

    if let Some(album_id) = req.query.get("albumId") {
        let versions = api.album_versions(&album_id.into(), None, None).await?;
        return Ok(versions.items().first().map_or_else(Vec::new, |version| {
            version.tracks.iter().cloned().map(Into::into).collect()
        }));
    }

    let track_id = req
        .query
        .get("trackId")
        .ok_or(RouteError::MissingQueryParam("trackId"))?;
    Ok(api
        .tracks(Some(&[track_id.into()]), None, None, None, None)
        .await?
        .map(Into::into)
        .items()
        .to_vec())
}

fn playlist_id(req: &RouteRequest) -> Result<u64, RouteError> {
    Ok(req
        .query
        .get("playlistId")
        .ok_or(RouteError::MissingQueryParam("playlistId"))?
        .parse::<u64>()?)
}

async fn host() -> Result<String, RouteError> {
    let state = convert_state(&STATE).await;
    Ok(require_ready_connection(&state)?.api_url.clone())
}

async fn fetch_playlists(host: &str) -> Result<Vec<ApiPlaylist>, RouteError> {
    server_json(CLIENT.get(&format!("{host}/playlist/playlists"))).await
}

async fn fetch_playlist(host: &str, id: u64) -> Result<(ApiPlaylist, Vec<ApiTrack>), RouteError> {
    let playlist = server_json(
        CLIENT
            .get(&format!("{host}/playlist/playlist"))
            .query_param("playlistId", &id.to_string()),
    )
    .await?;

    Ok((playlist, fetch_tracks(host, id).await?))
}

async fn fetch_liked(host: &str) -> Result<Vec<ApiTrack>, RouteError> {
    server_json(CLIENT.get(&format!("{host}/playlist/liked-tracks"))).await
}

async fn fetch_tracks(host: &str, id: u64) -> Result<Vec<ApiTrack>, RouteError> {
    server_json(
        CLIENT
            .get(&format!("{host}/playlist/playlist-tracks"))
            .query_param("playlistId", &id.to_string()),
    )
    .await
}

/// Sends `request` to the server and parses its JSON answer.
async fn server_json<T: DeserializeOwned>(
    request: switchy::http::RequestBuilder,
) -> Result<T, RouteError> {
    let response = server_ok(request).await?;
    Ok(response.json().await?)
}

/// Sends `request` to the server, failing unless it succeeds.
async fn server_ok(
    request: switchy::http::RequestBuilder,
) -> Result<switchy::http::Response, RouteError> {
    let response = request.for_server().send().await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    Ok(response)
}
