//! Hidden artists, albums and tracks.
//!
//! The server keeps which library items are hidden (`/library/hidden`). This
//! route renders the hidden items page, and hides and unhides items for it
//! and for the menus.

use std::str::FromStr as _;

use hyperchad::{renderer::Content, router::RouteRequest};
use moosicbox_app_native_ui::{albums, artists, hidden as ui, toast};
use moosicbox_library_models::{HiddenKind, api::ApiHiddenItems};
use moosicbox_music_models::api::{ApiAlbum, ApiArtist};
use switchy::http::models::Method;

use crate::{
    STATE, convert_state,
    routes::{CLIENT, RouteError, server_host, server_json, server_ok, titled},
};

/// Handles the hidden items.
///
/// * `GET` shows the hidden items page.
/// * `POST` hides the item named by `kind` and `id`.
/// * `DELETE` unhides it.
///
/// Hiding and unhiding answer with a message. Unhiding from the hidden items
/// page (`from=hidden`) answers with the hidden items instead, and from a
/// card in the albums (`from=albums`, with the card `size`) or artists
/// (`from=artists`) listing, with the message and the card shown again. An
/// album card stays dimmed while the album's artist is hidden.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::MissingQueryParam`] if `kind` or `id` is missing
/// * [`RouteError::StrumParse`] if `kind` isn't a kind of item
/// * [`RouteError::ParseInt`] if `size` isn't a number
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn hidden_route(req: RouteRequest) -> Result<Content, RouteError> {
    let host = server_host().await?;
    let url = format!("{host}/library/hidden");

    let request = match req.method {
        Method::Get => {
            let state = convert_state(&STATE).await;
            let (items, excluded) = fetch(&host).await?;
            return Ok(titled(ui::hidden_page(&state, &host, &items, &excluded), "Hidden").into());
        }
        Method::Post => CLIENT.post(&url),
        Method::Delete => CLIENT.delete(&url),
        _ => return Err(RouteError::UnsupportedMethod),
    };

    let query = |name| {
        req.query
            .get(name)
            .ok_or(RouteError::MissingQueryParam(name))
    };
    let kind = HiddenKind::from_str(query("kind")?)?;
    let id = query("id")?;
    let request = request
        .query_param("kind", kind.as_ref())
        .query_param("id", id);
    server_ok(request).await?;

    let message = if matches!(req.method, Method::Post) {
        "Hidden. Unhide it from Settings."
    } else {
        "Unhidden."
    };
    let answer = Content::builder().with_fragments(toast(message));

    // A listing that unhid an item from its card gets the card back in place
    Ok(match req.query.get("from").map(String::as_str) {
        Some("hidden") => {
            let (items, excluded) = fetch(&host).await?;
            Content::builder()
                .with_fragments(ui::hidden_content(&host, &items, &excluded))
                .build()
        }
        Some("albums") => {
            let size = req
                .query
                .get("size")
                .map(|x| x.parse::<u16>())
                .transpose()?
                .unwrap_or(moosicbox_app_native_ui::ALBUM_ART_SIZE);
            let album: ApiAlbum = server_json(
                CLIENT
                    .get(&format!("{host}/menu/album"))
                    .query_param("albumId", id),
            )
            .await?;
            // The album stays dimmed while its artist is hidden
            let hidden = ui::HiddenItems::new(&fetch_items(&host).await?);
            answer
                .with_fragments(albums::listed_album(&host, &album, size, &hidden))
                .build()
        }
        Some("artists") => {
            let artist: ApiArtist = server_json(
                CLIENT
                    .get(&format!("{host}/menu/artist"))
                    .query_param("artistId", id),
            )
            .await?;
            let card = artists::artist_card(&host, &artist);
            answer
                .with_fragments(ui::shown_card(HiddenKind::Artist, &artist.artist_id, &card))
                .build()
        }
        _ => answer.build(),
    })
}

/// Fetches which library items are hidden, for the menus.
///
/// # Errors
///
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn fetch_hidden_items() -> Result<ui::HiddenItems, RouteError> {
    let host = server_host().await?;
    Ok(ui::HiddenItems::new(&fetch_items(&host).await?))
}

/// Fetches the hidden items, and the music files removed from the library
/// that scans leave out, for the hidden items page.
///
/// # Errors
///
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn fetch(host: &str) -> Result<(ApiHiddenItems, Vec<String>), RouteError> {
    let items = fetch_items(host).await?;
    let excluded = server_json(CLIENT.get(&format!("{host}/library/excluded-files"))).await?;
    Ok((items, excluded))
}

async fn fetch_items(host: &str) -> Result<ApiHiddenItems, RouteError> {
    server_json(CLIENT.get(&format!("{host}/library/hidden"))).await
}
