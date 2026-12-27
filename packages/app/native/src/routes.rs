//! Route handlers for the native application.
//!
//! This module implements all HTTP-like route handlers for the native desktop application.
//! Routes handle navigation, settings management, music browsing, search, downloads, and
//! music API integration. Most routes communicate with a backend server via HTTP requests
//! and render UI updates using the global renderer.

use std::{
    collections::{BTreeMap, BTreeSet},
    num::ParseIntError,
    str::FromStr,
    sync::{
        LazyLock,
        atomic::{AtomicU64, Ordering},
    },
};

use hyperchad::{
    renderer::{Content, View},
    router::{Container, RouteRequest},
    template::Containers,
    transformer::html::ParseError,
};
use moosicbox_app_models::{
    Connection, DownloadSettings, MusicApiSettings, ScanSettings, ServerSelection, TunnelSettings,
};
use moosicbox_app_native_ui::{
    DialogChoice,
    downloads::DownloadTab,
    search::results_content,
    settings::{
        Connections, MAX_SCAN_ISSUES, ServerData, ServerProfiles, SignIn,
        download_settings_content, scan_settings_content, tunnel_settings_content,
    },
    state::State,
};
use moosicbox_app_state::AppStateError;
use moosicbox_app_state::REMOTE_MEDIA_APIS;
use moosicbox_audio_zone_models::{ApiAudioZoneWithSession, UpdateAudioZone};
use moosicbox_downloader::api::models::{
    ApiDownloadLocation, ApiDownloadTask, ApiDownloaderSettings,
};
use moosicbox_media_api_api::models::{ApiMediaApi, AuthValues};
use moosicbox_music_api_models::search::api::ApiSearchResultsResponse;
use moosicbox_music_models::{
    API_SOURCES, AlbumSort, AlbumType, ApiSource, AudioFormat, PlaybackQuality, TrackApiSource,
    TryFromStringTrackApiSourceError,
    api::{ApiAlbum, ApiArtist},
};
use moosicbox_paging::Page;
use moosicbox_scan_models::api::{
    ApiScanIssues, ApiScanPath, ApiScanPathEstimate, ApiScanPathRemoval, ApiScanSettings,
};
use moosicbox_session_models::{
    ApiConnection, ApiPlayedItem, ApiSession, CreateSession, CreateSessionPlaylist, DeleteSession,
    PlaybackTarget, UpdateSession,
};
use moosicbox_ws::models::{
    CreateSessionPayload, DeleteSessionPayload, InboundPayload, UpdateSessionPayload,
};
use serde::Deserialize;
use switchy::http::models::Method;

use crate::{DEFAULT_PROFILE, RENDERER, STATE, convert_state, profile};

/// Requests to the connected server carry the active profile and, for
/// servers that require one, the access token.
pub trait ForServer {
    /// Adds the active profile and access token to the request.
    fn for_server(self) -> Self;
}

impl ForServer for switchy::http::RequestBuilder {
    fn for_server(self) -> Self {
        use moosicbox_app_native_ui::server;

        let request = self.header("moosicbox-profile", &server::profile());
        match server::token() {
            Some(token) => request.header("authorization", &format!("Bearer {token}")),
            None => request,
        }
    }
}

pub static CLIENT: LazyLock<switchy::http::Client> =
    LazyLock::new(|| switchy::http::Client::builder().build().unwrap());

/// The API URL of the connected server.
///
/// # Errors
///
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::BackendUnavailable`] if the connection isn't ready
pub async fn server_host() -> Result<String, RouteError> {
    let state = convert_state(&STATE).await;
    Ok(require_ready_connection(&state)?.api_url.clone())
}

/// Sends `request` to the server and parses its JSON answer.
///
/// # Errors
///
/// * [`RouteError::Reqwest`] if the request fails or the answer isn't the
///   expected JSON
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn server_json<T: serde::de::DeserializeOwned>(
    request: switchy::http::RequestBuilder,
) -> Result<T, RouteError> {
    let response = server_ok(request).await?;
    Ok(response.json().await?)
}

/// Sends `request` to the server, failing unless it succeeds.
///
/// # Errors
///
/// * [`RouteError::Reqwest`] if the request fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn server_ok(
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

/// Errors that can occur during route handling.
#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    /// A required query parameter is missing from the request.
    #[error("Missing query param: '{0}'")]
    MissingQueryParam(&'static str),
    /// The backend is not ready for this route yet.
    #[error("Backend unavailable while connection is {0:?}")]
    BackendUnavailable(moosicbox_app_models::ConnectionStatus),
    /// No server connection is configured.
    #[error("Missing connection")]
    MissingConnection,
    /// The HTTP method is not supported for this route.
    #[error("Unsupported method")]
    UnsupportedMethod,
    /// Failed to parse the request body.
    #[error("Failed to parse body")]
    ParseBody(#[from] hyperchad::router::ParseError),
    /// Failed to parse an enum value from a string.
    #[error(transparent)]
    StrumParse(#[from] strum::ParseError),
    /// Failed to parse an integer from a string.
    #[error(transparent)]
    ParseInt(#[from] ParseIntError),
    /// An HTTP request to the backend server failed.
    #[error(transparent)]
    Reqwest(#[from] switchy::http::Error),
    /// A generic route failure with a boxed error.
    #[error("Route failed: {0:?}")]
    RouteFailed(Box<dyn std::error::Error>),
    /// Failed to parse HTML content.
    #[error(transparent)]
    Parse(#[from] ParseError),
    /// An error occurred in the music API.
    #[error(transparent)]
    MusicApi(#[from] moosicbox_music_api::Error),
    /// An error occurred in the application state.
    #[error(transparent)]
    AppState(#[from] AppStateError),
    /// Failed to parse an album API source from a string.
    #[error(transparent)]
    FromStringApiSource(#[from] moosicbox_music_models::FromStringApiSourceError),
    /// Failed to parse a track API source from a string.
    #[error(transparent)]
    TryFromStringTrackApiSource(#[from] TryFromStringTrackApiSourceError),
    /// Search error
    #[error(transparent)]
    Search(#[from] SearchError),
    /// A playback quality setting doesn't apply to its format.
    #[error(transparent)]
    InvalidPlaybackQuality(#[from] moosicbox_music_models::InvalidPlaybackQuality),
}

/// Converts expected backend readiness errors into intentional non-error content.
/// A page's view, titled after it for the window or browser tab.
#[must_use]
pub fn titled(page: impl Into<Container>, name: &str) -> View {
    View::from(page.into()).with_title(format!("{name} - MoosicBox"))
}

pub fn handle_route_result<T: Into<Content>>(
    result: Result<T, RouteError>,
) -> Result<Content, RouteError> {
    match result {
        Ok(content) => Ok(crate::rights::limited(content.into())),
        Err(RouteError::BackendUnavailable(status)) => Ok(Content::builder()
            .with_fragment(moosicbox_app_native_ui::connection_status_content(&status))
            .build()),
        Err(error) => Err(error),
    }
}

/// Answers `req` with `route`. While the server is unavailable, a `GET` is
/// answered with the connection's status, which asks for the same content
/// again shortly, so pages fill in by themselves once the server is back.
///
/// # Errors
///
/// * Any error from `route` other than the server being unavailable
pub async fn answer<T: Into<Content>, F: Future<Output = Result<T, RouteError>>>(
    req: RouteRequest,
    route: impl FnOnce(RouteRequest) -> F,
) -> Result<Content, RouteError> {
    let retry = matches!(req.method, Method::Get).then(|| request_url(&req));
    crate::sync_server_context(&STATE).await;
    let result = route(req).await.map(Into::into);
    // A page (a titled view) is where the next page was opened from
    if let (Some(url), Ok(Content::View(view))) = (&retry, &result)
        && let Some(title) = &view.title
    {
        crate::navigation::record(url, title);
    }
    let unavailable = match &result {
        Err(RouteError::BackendUnavailable(status)) => Some(status.clone()),
        // Reconnecting can let a request through before the server is back
        Err(RouteError::Reqwest(error)) if error.is_connect() => {
            Some(moosicbox_app_models::ConnectionStatus::Connecting)
        }
        _ => None,
    };
    match (unavailable, retry) {
        // Nothing comes up by itself without a server to connect to, so
        // there's nothing to ask again for until one is chosen
        (Some(status @ moosicbox_app_models::ConnectionStatus::Unconfigured), Some(_)) => {
            Ok(Content::builder()
                .with_fragment(moosicbox_app_native_ui::connection_status_content(&status))
                .build())
        }
        (Some(status), Some(url)) => Ok(Content::builder()
            .with_fragment(moosicbox_app_native_ui::retry_when_ready(&status, &url))
            .build()),
        _ => handle_route_result(result),
    }
}

/// The URL `req` was made to, with its query.
pub fn request_url(req: &RouteRequest) -> String {
    if req.query.is_empty() {
        return req.path.clone();
    }
    let query = req
        .query
        .iter()
        .map(|(name, value)| {
            format!(
                "{}={}",
                moosicbox_app_native_ui::albums::encode_query_value(name),
                moosicbox_app_native_ui::albums::encode_query_value(value),
            )
        })
        .collect::<Vec<_>>()
        .join("&");
    format!("{}?{query}", req.path)
}

/// Like [`handle_route_result`], for routes that answer some requests with no
/// content, which leaves the page as it is.
pub fn handle_optional_route_result(
    result: Result<Option<Content>, RouteError>,
) -> Result<Option<Content>, RouteError> {
    match result {
        Ok(None) => Ok(None),
        Ok(Some(content)) => handle_route_result(Ok(content)).map(Some),
        Err(error) => handle_route_result::<Content>(Err(error)).map(Some),
    }
}

pub fn require_ready_connection(
    state: &State,
) -> Result<&moosicbox_app_models::Connection, RouteError> {
    // HTTP browsing/settings requests do not depend on the WebSocket handshake.
    // A load-triggered fragment can otherwise become a permanent "Connecting"
    // placeholder even when the HTTP server is already serving the library.
    if !matches!(
        state.connection_status,
        moosicbox_app_models::ConnectionStatus::Ready
            | moosicbox_app_models::ConnectionStatus::Connecting
            | moosicbox_app_models::ConnectionStatus::Reconnecting { .. }
    ) {
        return Err(RouteError::BackendUnavailable(
            state.connection_status.clone(),
        ));
    }

    state
        .connection
        .as_ref()
        .ok_or(RouteError::MissingConnection)
}

/// Parses a comma-separated string of track API sources.
///
/// # Errors
///
/// * [`RouteError::RouteFailed`] if any source string is invalid
fn parse_track_sources(value: &str) -> Result<Vec<TrackApiSource>, RouteError> {
    value
        .split(',')
        .filter(|x| !x.is_empty())
        .map(TryFrom::try_from)
        .collect::<Result<Vec<_>, TryFromStringTrackApiSourceError>>()
        .map_err(|e| RouteError::RouteFailed(e.into()))
}

/// Whether a listing page shows hidden items too (`hidden=true`).
fn shows_hidden(req: &RouteRequest) -> bool {
    req.query.get("hidden").is_some_and(|x| x == "true")
}

/// Which library items are hidden, for a listing that shows hidden items
/// too, or `None` when it doesn't.
///
/// # Errors
///
/// * Any error fetching the hidden items from the server
async fn listing_hidden_items(
    req: &RouteRequest,
) -> Result<Option<moosicbox_app_native_ui::hidden::HiddenItems>, RouteError> {
    if !shows_hidden(req) {
        return Ok(None);
    }
    Ok(Some(crate::hidden::fetch_hidden_items().await?))
}

/// Handles the initial load of the albums list with pagination.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if required query parameters are missing
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::ParseInt`] if numeric query parameters are invalid
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn albums_list_start_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let Some(limit) = req.query.get("limit") else {
        return Err(RouteError::MissingQueryParam("limit"));
    };
    let limit = limit.parse::<u32>()?;
    let limit = limit.clamp(1, 100);
    let Some(size) = req.query.get("size") else {
        return Err(RouteError::MissingQueryParam("size"));
    };
    let size = size.parse::<u16>()?;
    let offset = if let Some(offset) = req.query.get("offset") {
        offset.parse::<u32>()?
    } else {
        0
    };
    let search = req.query.get("search").filter(|x| !x.is_empty());

    let filtered_sources =
        parse_track_sources(req.query.get("sources").map_or_default(String::as_str))?;

    let sort = req
        .query
        .get("sort")
        .map(String::as_str)
        .map(FromStr::from_str)
        .and_then(Result::ok)
        .unwrap_or(AlbumSort::NameAsc);

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;
    let hidden = listing_hidden_items(&req).await?;

    let sources = filtered_sources
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let response = CLIENT
        .get(&format!("{host}/menu/albums"))
        .query_param("offset", &offset.to_string())
        .query_param("limit", &limit.to_string())
        .query_param("sort", &sort.to_string())
        .query_param_opt("sources", (!sources.is_empty()).then_some(sources.as_str()))
        .query_param_opt("search", search.map(String::as_str))
        .query_param_opt("includeHidden", hidden.is_some().then_some("true"))
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    let albums: Page<ApiAlbum> = response.json().await?;

    log::trace!("albums_list_start_route: albums={albums:?}");

    Ok(Content::builder()
        .with_primary_fragment(moosicbox_app_native_ui::albums::albums_list_start(
            &state,
            &albums,
            &filtered_sources,
            sort,
            hidden.as_ref(),
            size,
            search.map_or("", |search| search),
        ))
        .with_fragments(moosicbox_app_native_ui::albums::albums_count(
            albums.total(),
        ))
        .build())
}

/// Handles refreshing the home page's connection status.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
pub async fn home_status_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let status = STATE.connection_status().await;
    let server = STATE.get_active_connection().await?;

    Ok(moosicbox_app_native_ui::home_status(
        &status,
        server.as_ref().map(|server| server.name.as_str()),
        false,
    )
    .into())
}

/// Handles the home page's most recently played albums.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `size` is missing
/// * [`RouteError::ParseInt`] if `size` is not a number
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn recently_played_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let size = req
        .query
        .get("size")
        .ok_or(RouteError::MissingQueryParam("size"))?
        .parse::<u16>()?;

    let state = convert_state(&STATE).await;
    let connection = match require_ready_connection(&state) {
        Ok(connection) => connection,
        // Try again shortly while the server comes up
        Err(RouteError::BackendUnavailable(_) | RouteError::MissingConnection) => {
            return Ok(moosicbox_app_native_ui::recently_played_loader(true).into());
        }
        Err(e) => return Err(e),
    };
    let host = &connection.api_url;

    let response = CLIENT
        .get(&format!("{host}/session/play-history"))
        .query_param("limit", "200")
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    let history: Vec<ApiPlayedItem> = response.json().await?;

    // Only tracks have albums
    Ok(moosicbox_app_native_ui::albums::show_played_albums(
        host,
        history.iter().filter_map(|played| played.item.as_track()),
        size,
        20,
    )
    .into())
}

/// Handles the home page's most recently added albums.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `size` is missing
/// * [`RouteError::ParseInt`] if `size` is not a number
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn recently_added_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let size = req
        .query
        .get("size")
        .ok_or(RouteError::MissingQueryParam("size"))?
        .parse::<u16>()?;

    let state = convert_state(&STATE).await;
    let connection = match require_ready_connection(&state) {
        Ok(connection) => connection,
        // Try again shortly while the server comes up
        Err(RouteError::BackendUnavailable(_) | RouteError::MissingConnection) => {
            return Ok(moosicbox_app_native_ui::recently_added_loader(true).into());
        }
        Err(e) => return Err(e),
    };
    let host = &connection.api_url;

    let response = CLIENT
        .get(&format!("{host}/menu/albums"))
        .query_param("offset", "0")
        .query_param("limit", "20")
        .query_param("sort", &AlbumSort::DateAddedDesc.to_string())
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    let albums: Page<ApiAlbum> = response.json().await?;

    Ok(moosicbox_app_native_ui::albums::show_albums(host, albums.iter(), size).into())
}

/// Handles loading an artist's albums list filtered by album type.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if required query parameters are missing
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::ParseInt`] if numeric query parameters are invalid
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn artist_albums_list_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let Some(artist_id) = req.query.get("artistId") else {
        return Err(RouteError::MissingQueryParam("artistId"));
    };
    let source: ApiSource = req
        .query
        .get("source")
        .map(TryFrom::try_from)
        .transpose()?
        .ok_or(RouteError::MissingQueryParam("source"))?;
    let album_type: AlbumType = req
        .query
        .get("albumType")
        .map(String::as_str)
        .map(TryFrom::try_from)
        .transpose()?
        .ok_or(RouteError::MissingQueryParam(
            "Missing albumType query param",
        ))?;
    let Some(size) = req.query.get("size") else {
        return Err(RouteError::MissingQueryParam("size"));
    };
    let size = size.parse::<u16>()?;

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    let albums = crate::artists::fetch_albums(host, artist_id, &source, album_type).await?;

    log::trace!("albums_list_route: albums={albums:?}");

    Ok(
        moosicbox_app_native_ui::artists::albums_list(host, &albums, source, album_type, size)
            .into(),
    )
}

/// Handles listing, creating, renaming and deleting audio zones.
///
/// * `GET` lists the zones.
/// * `POST` creates a "New Zone".
/// * `PATCH ?id=` renames a zone to the `name` form field.
/// * `DELETE ?id=` deletes a zone. If it was the playback target, the first
///   remaining zone becomes the target.
///
/// Every method answers with the refreshed zones list.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::MissingQueryParam`] if `id` is missing when renaming or deleting
/// * [`RouteError::ParseBody`] if the rename form is invalid
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn audio_zones_route(req: RouteRequest) -> Result<Content, RouteError> {
    let deleting = matches!(req.method, Method::Delete);
    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;
    let zone_id = || {
        req.query
            .get("id")
            .ok_or(RouteError::MissingQueryParam("id"))
            .and_then(|id| Ok(id.parse::<u64>()?))
    };

    let response = match req.method {
        Method::Get => None,
        Method::Post => Some(
            CLIENT
                .post(&format!("{host}/audio-zone"))
                .query_param("name", "New Zone")
                .for_server()
                .send()
                .await?,
        ),
        Method::Patch => {
            let id = zone_id()?;
            let RenameRequest { name } = req.parse_form()?;
            Some(
                CLIENT
                    .patch(&format!("{host}/audio-zone"))
                    .query_param("id", &id.to_string())
                    .json(&UpdateAudioZone {
                        id,
                        name: Some(name),
                        players: None,
                    })
                    .for_server()
                    .send()
                    .await?,
            )
        }
        Method::Delete => {
            let id = zone_id()?;
            let response = CLIENT
                .delete(&format!("{host}/audio-zone"))
                .query_param("id", &id.to_string())
                .for_server()
                .send()
                .await?;

            let was_target = *STATE.current_playback_target.read().await
                == Some(PlaybackTarget::AudioZone { audio_zone_id: id });
            if was_target {
                let zones = fetch_audio_zones(host).await?;
                let fallback = zones.first().map(|zone| PlaybackTarget::AudioZone {
                    audio_zone_id: zone.id,
                });
                STATE.set_playback_target(fallback).await?;
            }

            Some(response)
        }
        _ => return Err(RouteError::UnsupportedMethod),
    };

    if let Some(response) = response
        && !response.status().is_success()
    {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    let mut markup = audio_zones_markup(host).await?;
    if deleting {
        markup.extend(moosicbox_app_native_ui::dialog_slot());
    }

    Ok(Content::builder().with_fragments(markup).build())
}

/// Handles adding a player to an audio zone, or removing it.
///
/// Query: `id` (zone), `playerId`, and `enabled`. Answers with the refreshed
/// zones list.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingQueryParam`] if a query parameter is missing
/// * [`RouteError::ParseInt`] if an id is not a number
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the zone doesn't exist or the server fails
pub async fn audio_zone_players_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let query = |name| {
        req.query
            .get(name)
            .ok_or(RouteError::MissingQueryParam(name))
    };
    let zone_id = query("id")?.parse::<u64>()?;
    let player_id = query("playerId")?.parse::<u64>()?;
    let enabled = query("enabled")? == "true";

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    let zones = fetch_audio_zones(host).await?;
    let zone = zones
        .iter()
        .find(|zone| zone.id == zone_id)
        .ok_or_else(|| RouteError::RouteFailed(format!("No audio zone {zone_id}").into()))?;

    let players = zone
        .players
        .iter()
        .map(|player| player.player_id)
        .filter(|id| *id != player_id)
        .chain(enabled.then_some(player_id))
        .collect();

    let response = CLIENT
        .patch(&format!("{host}/audio-zone"))
        .query_param("id", &zone_id.to_string())
        .json(&UpdateAudioZone {
            id: zone_id,
            name: None,
            players: Some(players),
        })
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    // The toggle is in the zone's players dialog, which updates with the panel
    let panel = audio_zones_markup(host).await?;
    let dialog = zone_players_dialog_markup(host, zone_id).await?;
    Ok(Content::builder()
        .with_fragments(panel)
        .with_fragments(dialog)
        .build())
}

/// Handles choosing where playback goes: an audio zone (`audioZoneId`) or one
/// connection's output (`connectionId` and `outputId`). The choice is
/// remembered across restarts. Answers with the refreshed zones list.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingQueryParam`] if neither target is given
/// * [`RouteError::ParseInt`] if `audioZoneId` is not a number
/// * [`RouteError::AppState`] if the choice can't be saved
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn playback_target_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let target = if let Some(audio_zone_id) = req.query.get("audioZoneId") {
        PlaybackTarget::AudioZone {
            audio_zone_id: audio_zone_id.parse()?,
        }
    } else {
        let query = |name| {
            req.query
                .get(name)
                .ok_or(RouteError::MissingQueryParam(name))
        };
        PlaybackTarget::ConnectionOutput {
            connection_id: query("connectionId")?.clone(),
            output_id: query("outputId")?.clone(),
        }
    };

    STATE.set_playback_target(Some(target.clone())).await?;

    // Move the current session onto the newly chosen target immediately so
    // playback and `#playing-on` always match the selected output.
    if let Some(session) = STATE.get_current_session().await
        && session.playback_target.as_ref() != Some(&target)
        && let Some(profile) = STATE.profile.read().await.clone()
    {
        if session.playing
            && let Some(old_target) = session.playback_target.clone()
        {
            let stop_old = UpdateSession {
                session_id: session.session_id,
                profile: profile.clone(),
                playback_target: old_target,
                play: None,
                stop: Some(true),
                name: None,
                active: None,
                playing: Some(false),
                position: None,
                seek: None,
                volume: None,
                playlist: None,
                quality: None,
                media_quality: None,
                repeat: None,
                shuffle: None,
                buffering: None,
            };
            STATE
                .queue_ws_message(
                    InboundPayload::UpdateSession(UpdateSessionPayload { payload: stop_old }),
                    true,
                )
                .await?;
        }

        let update = UpdateSession {
            session_id: session.session_id,
            profile,
            playback_target: target,
            play: session.playing.then_some(true),
            stop: None,
            name: None,
            active: None,
            playing: session.playing.then_some(true),
            position: session.playing.then_some(session.position).flatten(),
            seek: session.playing.then_some(session.seek).flatten(),
            volume: None,
            playlist: None,
            quality: None,
            media_quality: None,
            repeat: None,
            shuffle: None,
            buffering: None,
        };
        let update = STATE.with_volume_of_target(update).await;
        STATE.apply_session_update(&update.clone().into()).await;
        STATE
            .queue_ws_message(
                InboundPayload::UpdateSession(UpdateSessionPayload { payload: update }),
                true,
            )
            .await?;
    }

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;

    audio_zones_content(&connection.api_url).await
}

/// Handles the playback quality picker. `GET` lists the formats and `POST
/// ?format=` (with an optional `bitrate` in kbps or `compressionLevel`) makes
/// one the format playback is transcoded to, applying it to active players and
/// remembering it. Both answer with the refreshed picker.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::MissingQueryParam`] if `format` is missing when choosing
/// * [`RouteError::StrumParse`] if `format` isn't a known format
/// * [`RouteError::ParseInt`] if `bitrate` or `compressionLevel` isn't a number
/// * [`RouteError::InvalidPlaybackQuality`] if the bitrate or compression level
///   doesn't apply to the format
/// * [`RouteError::AppState`] if the choice can't be saved or applied
pub async fn playback_quality_route(req: RouteRequest) -> Result<Content, RouteError> {
    match req.method {
        Method::Get => {}
        Method::Post => {
            let format = req
                .query
                .get("format")
                .ok_or(RouteError::MissingQueryParam("format"))?
                .parse::<AudioFormat>()?;
            let bitrate = req
                .query
                .get("bitrate")
                .map(|x| x.parse::<u32>())
                .transpose()?;
            let compression_level = req
                .query
                .get("compressionLevel")
                .map(|x| x.parse::<u8>())
                .transpose()?;
            let quality = PlaybackQuality::new(format)
                .with_bitrate(bitrate)
                .with_compression_level(compression_level);
            quality.validate()?;
            STATE.set_playback_quality(quality).await?;
        }
        _ => return Err(RouteError::UnsupportedMethod),
    }

    let current = *STATE.playback_quality.read().await;

    Ok(Content::builder()
        .with_fragments(moosicbox_app_native_ui::playback_quality::playback_quality(
            current,
        ))
        .build())
}

/// Handles the now playing page.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for anything but `GET`
pub async fn now_playing_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let state = convert_state(&STATE).await;

    Ok(titled(
        moosicbox_app_native_ui::now_playing::now_playing(&state),
        "Now Playing",
    )
    .into())
}

/// Handles choosing the profile the current connection uses on its server.
///
/// * `GET` shows the profile prompt when the server doesn't have the
///   connection's profile.
/// * `POST` creates the profile in the `profile` query parameter or form
///   field on the server, if it doesn't have it yet, and reconnects with it.
///   The settings sections that depend on the profile reload.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::ParseBody`] if the form is invalid
/// * [`RouteError::RouteFailed`] if the profile name is empty, or the server
///   can't create it
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::AppState`] if the connection can't be saved or reconnected
pub async fn connection_profile_route(req: RouteRequest) -> Result<Content, RouteError> {
    #[derive(Deserialize)]
    struct ProfileForm {
        profile: String,
    }

    match req.method {
        Method::Get => {
            let status = STATE.connection_status().await;
            return Ok(Content::builder()
                .with_fragments(moosicbox_app_native_ui::profile::profile_prompt(&status))
                .build());
        }
        Method::Post => {}
        _ => return Err(RouteError::UnsupportedMethod),
    }

    let profile = match req.query.get("profile") {
        Some(profile) => profile.clone(),
        None => req.parse_form::<ProfileForm>()?.profile,
    };
    let profile = profile.trim().to_string();
    if profile.is_empty() {
        return Err(RouteError::RouteFailed("A profile needs a name".into()));
    }

    let Some(connection) = STATE.get_current_connection().await? else {
        return use_built_in_profile(profile).await;
    };

    // Creating a profile the server already has just returns it
    create_profile(&connection, &profile).await?;

    let name = connection.name.clone();
    let connection = Connection {
        profile: Some(profile),
        ..connection
    };
    // Saving the current connection reconnects with the profile
    STATE.update_connection(&name, connection.clone()).await?;

    let status = STATE.connection_status().await;

    Ok(Content::builder()
        .with_fragments(moosicbox_app_native_ui::profile::profile_prompt(&status))
        .with_fragments(moosicbox_app_native_ui::settings::connection_profile_field(
            &connection,
            ServerProfiles::Unknown,
        ))
        .with_fragments(moosicbox_app_native_ui::settings::reload_server_sections())
        .build())
}

/// Creates `profile` on the built-in server, when it's the selected one,
/// and connects with it. The built-in server isn't a saved connection, so
/// it's used until the app restarts.
async fn use_built_in_profile(profile: String) -> Result<Content, RouteError> {
    let built_in = match STATE.get_server_selection().await? {
        Some(ServerSelection::BuiltIn) => STATE.built_in_connection(),
        _ => None,
    }
    .ok_or(RouteError::MissingConnection)?;

    create_profile(&built_in, &profile).await?;
    STATE
        .select_server(&ServerSelection::BuiltIn, profile)
        .await?;

    let status = STATE.connection_status().await;

    Ok(Content::builder()
        .with_fragments(moosicbox_app_native_ui::profile::profile_prompt(&status))
        .with_fragments(moosicbox_app_native_ui::settings::reload_server_sections())
        .build())
}

/// Handles reconnecting to the selected server after a failure.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingConnection`] if no server is selected
/// * [`RouteError::AppState`] if reconnecting fails
pub async fn reconnect_route(req: RouteRequest) -> Result<(), RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    if STATE.get_server_selection().await?.is_none() {
        return Err(RouteError::MissingConnection);
    }

    STATE.reconnect(DEFAULT_PROFILE).await?;

    Ok(())
}

/// Handles the server built into the app: `GET` offers to switch to it,
/// when the app has one and it isn't already the selected server, and
/// `POST` switches to it.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the method is not GET or POST
/// * [`RouteError::AppState`] if the app has no built-in server to switch
///   to, or switching fails
pub async fn built_in_server_route(req: RouteRequest) -> Result<Option<Content>, RouteError> {
    match req.method {
        Method::Get => {
            let available = STATE.built_in_endpoint().is_some()
                && STATE.get_server_selection().await? != Some(ServerSelection::BuiltIn);
            Ok(Some(
                Content::builder()
                    .with_fragments(moosicbox_app_native_ui::use_built_in_server(available))
                    .build(),
            ))
        }
        Method::Post => {
            STATE
                .select_server(&ServerSelection::BuiltIn, DEFAULT_PROFILE)
                .await?;
            Ok(None)
        }
        _ => Err(RouteError::UnsupportedMethod),
    }
}

/// What Settings' Connections section shows: the servers the app can
/// connect to, and the one it's connected to.
pub struct ConnectionsSnapshot {
    saved: Vec<Connection>,
    selected: Option<ServerSelection>,
    built_in: Option<Connection>,
    active: Option<Connection>,
    status: moosicbox_app_models::ConnectionStatus,
}

impl ConnectionsSnapshot {
    /// Reads the connections as they are now.
    ///
    /// # Errors
    ///
    /// * [`RouteError::AppState`] if the saved connections can't be read
    pub async fn load() -> Result<Self, RouteError> {
        Ok(Self {
            saved: STATE.get_connections().await?,
            selected: STATE.get_server_selection().await?,
            built_in: STATE.built_in_connection(),
            active: STATE.get_active_connection().await?,
            status: STATE.connection_status().await,
        })
    }

    /// The connections, as the settings templates take them.
    #[must_use]
    pub fn connections(&self) -> Connections<'_> {
        Connections::new(&self.saved, self.selected.as_ref())
            .with_built_in(self.built_in.as_ref())
            .with_active(self.active.as_ref(), &self.status)
    }

    /// The Connections section.
    #[must_use]
    pub fn content(&self) -> Containers {
        moosicbox_app_native_ui::settings::connections_content(&self.connections())
    }
}

/// Handles the first-run setup page.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
pub async fn setup_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    crate::navigation::record(crate::rights::SETUP_URL, "Setup");
    let state = convert_state(&STATE).await;

    Ok(moosicbox_app_native_ui::setup::setup(&state, cfg!(feature = "bundled")).into())
}

/// Handles setup's server step. `GET` shows it; `POST` connects to the
/// server in the `url` (and optional `name`) form fields and moves on to the
/// music step.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET or POST
/// * [`RouteError::ParseBody`] if the form is invalid
/// * [`RouteError::AppState`] if saving or connecting to the server fails
pub async fn setup_server_route(req: RouteRequest) -> Result<Content, RouteError> {
    let step = match req.method {
        Method::Get => moosicbox_app_native_ui::setup::server_step(&discovered_servers().await),
        Method::Post => {
            let SetupServerRequest { url, name } = req.parse_form()?;
            let url = url.trim().trim_end_matches('/').to_string();
            let connection = Connection {
                name: name
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| url.clone()),
                api_url: url,
                profile: None,
                token: None,
            };

            // Setting up the same server again replaces its saved connection
            if STATE
                .get_connections()
                .await?
                .iter()
                .any(|existing| existing.name == connection.name)
            {
                STATE
                    .update_connection(&connection.name, connection.clone())
                    .await?;
            } else {
                STATE.add_connection(connection.clone()).await?;
            }
            STATE
                .select_connection(&connection, DEFAULT_PROFILE)
                .await?;

            // Pair with the server, unless this app already did
            if crate::devices::is_signed_in(&connection).await? {
                moosicbox_app_native_ui::setup::music_step()
            } else {
                crate::devices::setup_step(
                    crate::devices::start_pairing(&connection.api_url, None).await,
                )
            }
        }
        _ => return Err(RouteError::UnsupportedMethod),
    };

    Ok(Content::builder().with_fragments(step).build())
}

/// Handles refreshing setup's list of servers found on the network.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
pub async fn setup_servers_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    Ok(Content::builder()
        .with_fragments(moosicbox_app_native_ui::setup::discovered_servers(
            &discovered_servers().await,
        ))
        .build())
}

/// Handles setup's music step.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
pub fn setup_music_route(req: &RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    Ok(Content::builder()
        .with_fragments(moosicbox_app_native_ui::setup::music_step())
        .build())
}

/// The servers the host found on the network, as `(name, url)` pairs.
async fn discovered_servers() -> Vec<(String, String)> {
    let Some(host) = crate::host::host() else {
        return vec![];
    };

    host.discovered_servers()
        .await
        .into_iter()
        .map(|server| (server.name, server.url))
        .collect()
}

/// Form body for choosing a server during setup.
#[derive(Deserialize)]
struct SetupServerRequest {
    url: String,
    name: Option<String>,
}

/// Renders a dialog that confirms deleting a route's resource: `message`
/// explains what's deleted, and confirming sends a `DELETE` to `url`.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `message` or `url` is missing
pub fn confirm_delete_route(req: &RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let query = |name| {
        req.query
            .get(name)
            .ok_or(RouteError::MissingQueryParam(name))
    };
    let message = query("message")?;
    let url = query("url")?;

    Ok(Content::builder()
        .with_fragments(moosicbox_app_native_ui::confirm_dialog(
            message,
            vec![
                DialogChoice::Dismiss("Cancel"),
                DialogChoice::Delete("Delete", url.clone()),
            ],
        ))
        .build())
}

/// Fetches the server's audio zones with their sessions.
async fn fetch_audio_zones(host: &str) -> Result<Vec<ApiAudioZoneWithSession>, RouteError> {
    let response = CLIENT
        .get(&format!("{host}/audio-zone/with-session"))
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    let zones: Page<ApiAudioZoneWithSession> = response.json().await?;

    Ok(zones.into_items())
}

/// Renders the zones list, with this app's view of the connections and the
/// current playback target.
async fn audio_zones_markup(host: &str) -> Result<Containers, RouteError> {
    let zones = fetch_audio_zones(host).await?;
    STATE.current_audio_zones.write().await.clone_from(&zones);
    let connections = STATE.current_connections.read().await.clone();

    Ok(outputs_panel(&zones, &connections).await)
}

/// Renders the outputs panel and, since what it changes can change where
/// playback goes, the player bar's "playing on" label.
pub async fn outputs_panel(
    zones: &[ApiAudioZoneWithSession],
    connections: &[ApiConnection],
) -> Containers {
    let mut markup = outputs_markup(zones, connections, |view| {
        moosicbox_app_native_ui::audio_zones::audio_zones(view)
    })
    .await;
    markup.extend(playing_on_markup(zones, connections).await);
    markup
}

/// Refreshes the audio zones, "playing on" label, and playback sessions panels
/// from the server after a connection becomes ready.
pub async fn refresh_zones_and_sessions_from_server() {
    let Some(renderer) = RENDERER.get() else {
        return;
    };
    let state = convert_state(&STATE).await;
    let Some(connection) = &state.connection else {
        return;
    };
    let host = &connection.api_url;

    let zones_markup = audio_zones_markup(host).await.map_err(|e| format!("{e:?}"));
    match zones_markup {
        Ok(markup) => {
            if let Err(e) = crate::rights::render(
                renderer.as_ref(),
                View::builder().with_fragments(markup).build(),
            )
            .await
            {
                log::error!(
                    "refresh_zones_and_sessions_from_server: failed to render zones: {e:?}"
                );
            }
        }
        Err(e) => {
            log::debug!("refresh_zones_and_sessions_from_server: failed to fetch zones: {e}");
        }
    }

    let sessions_content = playback_sessions_content(host)
        .await
        .map_err(|e| format!("{e:?}"));
    match sessions_content {
        Ok(Content::View(view)) => {
            if let Err(e) = crate::rights::render(renderer.as_ref(), *view).await {
                log::error!(
                    "refresh_zones_and_sessions_from_server: failed to render sessions: {e:?}"
                );
            }
        }
        Ok(_) => {}
        Err(e) => {
            log::debug!("refresh_zones_and_sessions_from_server: failed to fetch sessions: {e}");
        }
    }
}

/// Renders where Play would go now, by the same choice Play makes.
async fn current_target_label(
    zones: &[ApiAudioZoneWithSession],
    connections: &[ApiConnection],
) -> Option<String> {
    let session_target = STATE
        .get_current_session()
        .await
        .and_then(|session| session.playback_target);
    let chosen_target = STATE.current_playback_target.read().await.clone();
    let own_connection_id = STATE.connection_id.read().await.clone();
    let target = crate::actions::resolve_playback_target(
        session_target,
        chosen_target,
        own_connection_id.as_deref(),
        zones,
        connections,
    );
    target.map(|target| match target {
        PlaybackTarget::AudioZone { audio_zone_id } => zones
            .iter()
            .find(|zone| zone.id == audio_zone_id)
            .map_or_else(|| "An audio zone".to_string(), |zone| zone.name.clone()),
        PlaybackTarget::ConnectionOutput {
            connection_id,
            output_id,
        } => connections
            .iter()
            .find(|connection| connection.connection_id == connection_id)
            .and_then(|connection| {
                connection
                    .players
                    .iter()
                    .find(|player| player.audio_output_id == output_id)
                    .map(|player| format!("{} - {}", connection.name, player.name))
            })
            .unwrap_or(output_id),
    })
}

async fn playing_on_markup(
    zones: &[ApiAudioZoneWithSession],
    connections: &[ApiConnection],
) -> Containers {
    let label = current_target_label(zones, connections).await;
    moosicbox_app_native_ui::playing_on(label.as_deref())
}

/// Computes the live [`moosicbox_audio_pipeline_models::SignalPath`] for the current
/// playback target using cached audio zone / connection names.
pub async fn current_signal_path_snapshot() -> moosicbox_audio_pipeline_models::SignalPath {
    let zones = STATE.current_audio_zones.read().await.clone();
    let connections = STATE.current_connections.read().await.clone();
    let label = current_target_label(&zones, &connections)
        .await
        .unwrap_or_else(|| "This device".to_string());
    STATE.current_signal_path(&label).await
}

/// Handles `GET /signal-path-dot`: returns the live signal-path footer dot fragment.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
pub async fn signal_path_dot_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let path = current_signal_path_snapshot().await;
    let markup = moosicbox_app_native_ui::signal_path::signal_path_dot(path.live, path.quality);
    Ok(Content::builder().with_fragments(markup).build())
}

/// Handles `GET /signal-path` (`?full=true` for the expanded scrollable modal, otherwise
/// the compact anchored popover).
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
pub async fn signal_path_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let full = req
        .query
        .get("full")
        .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1");
    let path = current_signal_path_snapshot().await;
    let dot = moosicbox_app_native_ui::signal_path::signal_path_dot(path.live, path.quality);
    let panel = if full {
        moosicbox_app_native_ui::signal_path::signal_path_modal_content(&path)
    } else {
        moosicbox_app_native_ui::signal_path::signal_path_popover_content(&path)
    };
    Ok(Content::builder()
        .with_fragments(dot)
        .with_fragments(panel)
        .build())
}

/// Handles the player bar's "playing on" label.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if fetching the zones fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn playing_on_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let state = convert_state(&STATE).await;
    // Until the server is ready, the slot keeps its id, so the label shows
    // once the connection is (`events::connection_status_updated` renders it
    // with the zones)
    let Ok(connection) = require_ready_connection(&state) else {
        return Ok(Content::builder()
            .with_fragments(moosicbox_app_native_ui::playing_on_pending())
            .build());
    };
    let host = connection.api_url.clone();
    let zones = fetch_audio_zones(&host).await?;
    STATE.current_audio_zones.write().await.clone_from(&zones);
    let connections = STATE.current_connections.read().await.clone();

    let markup = playing_on_markup(&zones, &connections).await;
    Ok(Content::builder().with_fragments(markup).build())
}

/// Renders part of the outputs panel with `render`, from the app's state:
/// its own connection, where playback goes, and which players are in use.
pub async fn outputs_markup(
    zones: &[ApiAudioZoneWithSession],
    connections: &[ApiConnection],
    render: impl FnOnce(&moosicbox_app_native_ui::audio_zones::OutputsView<'_>) -> Containers,
) -> Containers {
    let own_connection_id = STATE.connection_id.read().await.clone();
    let target = STATE.current_playback_target.read().await.clone();
    let session_targets = STATE
        .current_sessions
        .read()
        .await
        .iter()
        .filter_map(|session| session.playback_target.clone())
        .collect::<Vec<_>>();

    // The player an output target plays on
    let output_player = |target: &PlaybackTarget| match target {
        PlaybackTarget::ConnectionOutput {
            connection_id,
            output_id,
        } => connections
            .iter()
            .filter(|connection| &connection.connection_id == connection_id)
            .flat_map(|connection| &connection.players)
            .find(|player| &player.audio_output_id == output_id)
            .map(|player| player.player_id),
        PlaybackTarget::AudioZone { .. } => None,
    };
    let used_players = zones
        .iter()
        .flat_map(|zone| zone.players.iter().map(|player| player.player_id))
        .chain(
            target
                .iter()
                .chain(&session_targets)
                .filter_map(output_player),
        )
        .collect::<BTreeSet<_>>();

    render(&moosicbox_app_native_ui::audio_zones::OutputsView {
        zones,
        connections,
        own_connection_id: own_connection_id.as_deref(),
        target: target.as_ref(),
        used_players: &used_players,
    })
}

/// Handles the dialog that chooses a zone's players.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `id` is missing
/// * [`RouteError::ParseInt`] if `id` is not a number
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::RouteFailed`] if there's no such zone
pub async fn edit_zone_players_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let zone_id = req
        .query
        .get("id")
        .ok_or(RouteError::MissingQueryParam("id"))?
        .parse::<u64>()?;
    let state = convert_state(&STATE).await;
    let host = require_ready_connection(&state)?.api_url.clone();

    let dialog = zone_players_dialog_markup(&host, zone_id).await?;
    Ok(Content::builder().with_fragments(dialog).build())
}

/// Renders the dialog choosing the players of zone `zone_id`.
async fn zone_players_dialog_markup(host: &str, zone_id: u64) -> Result<Containers, RouteError> {
    let zones = fetch_audio_zones(host).await?;
    let zone = zones
        .iter()
        .find(|zone| zone.id == zone_id)
        .ok_or_else(|| RouteError::RouteFailed(format!("No audio zone {zone_id}").into()))?;
    let connections = STATE.current_connections.read().await.clone();

    Ok(outputs_markup(&zones, &connections, |view| {
        moosicbox_app_native_ui::audio_zones::zone_players_dialog(zone, view)
    })
    .await)
}

/// Handles forgetting an offline device (`connectionId`) and its outputs.
/// A device that's still running registers itself again.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not DELETE
/// * [`RouteError::MissingQueryParam`] if `connectionId` is missing
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn forget_device_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Delete) {
        return Err(RouteError::UnsupportedMethod);
    }
    let connection_id = req
        .query
        .get("connectionId")
        .ok_or(RouteError::MissingQueryParam("connectionId"))?
        .clone();
    let state = convert_state(&STATE).await;
    let host = require_ready_connection(&state)?.api_url.clone();

    let response = CLIENT
        .delete(&format!("{host}/session/connection"))
        .query_param("connectionId", &connection_id)
        .for_server()
        .send()
        .await?;
    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    // Updated connections arrive from the server; until then, leave it out
    STATE
        .current_connections
        .write()
        .await
        .retain(|connection| connection.connection_id != connection_id);

    let panel = audio_zones_markup(&host).await?;
    Ok(Content::builder()
        .with_fragments(moosicbox_app_native_ui::dialog_slot())
        .with_fragments(panel)
        .build())
}

/// Renders the zones list as a response.
async fn audio_zones_content(host: &str) -> Result<Content, RouteError> {
    Ok(Content::builder()
        .with_fragments(audio_zones_markup(host).await?)
        .build())
}

/// Form body for renaming an audio zone or playback session.
#[derive(Deserialize)]
struct RenameRequest {
    name: String,
}

/// Handles listing, creating, renaming and deleting playback sessions.
///
/// * `GET` lists the sessions.
/// * `POST` creates a "New Session" aimed at the current audio zone, if one
///   is the playback target.
/// * `PATCH ?id=` renames a session to the `name` form field.
/// * `DELETE ?id=` deletes a session.
///
/// Changes go to the server over the WebSocket, which pushes the updated
/// sessions back to every client, so only `GET` answers with content.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::MissingQueryParam`] if `id` is missing when renaming or deleting
/// * [`RouteError::ParseInt`] if `id` is not a number
/// * [`RouteError::ParseBody`] if the rename form is invalid
/// * [`RouteError::RouteFailed`] if the session to rename doesn't exist
/// * [`RouteError::AppState`] if the WebSocket message can't be queued
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
pub async fn playback_sessions_route(req: RouteRequest) -> Result<Option<Content>, RouteError> {
    let session_id = || {
        req.query
            .get("id")
            .ok_or(RouteError::MissingQueryParam("id"))
            .and_then(|id| Ok(id.parse::<u64>()?))
    };

    let message = match req.method {
        Method::Get => {
            let state = convert_state(&STATE).await;
            let connection = require_ready_connection(&state)?;
            return playback_sessions_content(&connection.api_url)
                .await
                .map(Some);
        }
        Method::Post => {
            let audio_zone_id = match *STATE.current_playback_target.read().await {
                Some(PlaybackTarget::AudioZone { audio_zone_id }) => Some(audio_zone_id),
                _ => None,
            };
            InboundPayload::CreateSession(CreateSessionPayload {
                payload: CreateSession {
                    name: "New Session".to_string(),
                    audio_zone_id,
                    playlist: CreateSessionPlaylist::default(),
                    media_quality: moosicbox_media_models::MediaQualityRequest::default(),
                },
            })
        }
        Method::Patch => {
            let session_id = session_id()?;
            let RenameRequest { name } = req.parse_form()?;
            let session = STATE
                .current_sessions
                .read()
                .await
                .iter()
                .find(|session| session.session_id == session_id)
                .cloned()
                .ok_or_else(|| {
                    RouteError::RouteFailed(format!("No playback session {session_id}").into())
                })?;
            let Some(profile) = STATE.profile.read().await.clone() else {
                return Err(RouteError::MissingConnection);
            };
            let chosen_target = STATE.current_playback_target.read().await.clone();
            let Some(playback_target) = session.playback_target.or(chosen_target) else {
                return Err(RouteError::RouteFailed(
                    format!("Playback session {session_id} has no playback target").into(),
                ));
            };

            InboundPayload::UpdateSession(UpdateSessionPayload {
                payload: UpdateSession {
                    session_id,
                    profile,
                    playback_target,
                    play: None,
                    stop: None,
                    name: Some(name),
                    active: None,
                    playing: None,
                    position: None,
                    seek: None,
                    volume: None,
                    playlist: None,
                    quality: None,
                    media_quality: None,
                    repeat: None,
                    shuffle: None,
                    buffering: None,
                },
            })
        }
        Method::Delete => InboundPayload::DeleteSession(DeleteSessionPayload {
            payload: DeleteSession {
                session_id: session_id()?,
            },
        }),
        _ => return Err(RouteError::UnsupportedMethod),
    };

    let deleting = matches!(message, InboundPayload::DeleteSession(_));
    STATE.queue_ws_message(message, false).await?;

    Ok(deleting.then(|| {
        Content::builder()
            .with_fragments(moosicbox_app_native_ui::dialog_slot())
            .build()
    }))
}

/// Handles making a playback session the current one, which the player bar
/// and queue then follow.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingQueryParam`] if `id` is missing
/// * [`RouteError::ParseInt`] if `id` is not a number
/// * [`RouteError::RouteFailed`] if the session doesn't exist
pub async fn select_playback_session_route(req: RouteRequest) -> Result<(), RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let session_id = req
        .query
        .get("id")
        .ok_or(RouteError::MissingQueryParam("id"))?
        .parse::<u64>()?;
    let session = STATE
        .current_sessions
        .read()
        .await
        .iter()
        .find(|session| session.session_id == session_id)
        .cloned()
        .ok_or_else(|| {
            RouteError::RouteFailed(format!("No playback session {session_id}").into())
        })?;

    crate::events::set_current_session(session).await;

    Ok(())
}

/// Renders the sessions list, marking the current session.
async fn playback_sessions_content(host: &str) -> Result<Content, RouteError> {
    let response = CLIENT
        .get(&format!("{host}/session/sessions"))
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    let sessions: Page<ApiSession> = response.json().await?;
    *STATE.current_sessions.write().await = sessions.items().to_vec();
    let current_session_id = *STATE.current_session_id.read().await;

    let markup = moosicbox_app_native_ui::playback_sessions::playback_sessions(
        host,
        &sessions,
        current_session_id,
    );

    Ok(Content::builder().with_fragments(markup).build())
}

pub async fn album_music_api(
    source: &ApiSource,
) -> Result<std::sync::Arc<Box<dyn moosicbox_music_api::MusicApi>>, RouteError> {
    REMOTE_MEDIA_APIS
        .get(&profile().await)
        .and_then(|apis| apis.music(source))
        .ok_or_else(|| {
            RouteError::MusicApi(moosicbox_music_api::Error::MusicApiNotFound(source.clone()))
        })
}

/// Handles sending a library album to another saved server, which downloads
/// it from this one.
///
/// * `GET` opens the dialog to pick the server.
/// * `POST` sends the album `albumId` to the saved server named `server`.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the method is not GET or POST
/// * [`RouteError::MissingQueryParam`] if `albumId` or `server` is missing
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::AppState`] if the saved servers can't be read
/// * [`RouteError::Reqwest`] if the request to the other server fails
/// * [`RouteError::RouteFailed`] if there's no such server, or it refuses
pub async fn album_transfer_route(req: RouteRequest) -> Result<Content, RouteError> {
    let query = |name| {
        req.query
            .get(name)
            .ok_or(RouteError::MissingQueryParam(name))
    };
    let album_id = query("albumId")?;
    let state = convert_state(&STATE).await;
    let current = require_ready_connection(&state)?.clone();
    let others = STATE
        .get_connections()
        .await?
        .into_iter()
        .filter(|connection| connection.api_url != current.api_url)
        .collect::<Vec<_>>();

    match req.method {
        Method::Get => {
            let servers = others.into_iter().map(|c| c.name).collect::<Vec<_>>();
            Ok(Content::builder()
                .with_fragments(moosicbox_app_native_ui::albums::transfer_dialog(
                    album_id, &servers,
                ))
                .build())
        }
        Method::Post => {
            let name = query("server")?;
            let target = others
                .into_iter()
                .find(|connection| &connection.name == name)
                .ok_or_else(|| RouteError::RouteFailed(format!("No server named {name}").into()))?;

            let request = CLIENT
                .post(&format!("{}/downloader/download", target.api_url))
                .query_param("albumId", album_id)
                .query_param("source", "MOOSIC_BOX")
                .query_param("url", &current.api_url)
                .header(
                    "moosicbox-profile",
                    target.profile.as_deref().unwrap_or(DEFAULT_PROFILE),
                );
            let request = match &target.token {
                Some(token) => request.header("authorization", &format!("Bearer {token}")),
                None => request,
            };
            let response = request.send().await?;

            if !response.status().is_success() {
                let message = format!("Error: {} {}", response.status(), response.text().await?);
                log::error!("album_transfer_route: {message}");
                return Err(RouteError::RouteFailed(message.into()));
            }

            Ok(Content::builder()
                .with_fragments(moosicbox_app_native_ui::dialog_slot())
                .with_fragments(moosicbox_app_native_ui::toast(&format!(
                    "Sending the album to {name}"
                )))
                .build())
        }
        _ => Err(RouteError::UnsupportedMethod),
    }
}

/// Handles displaying either a specific album or the albums list.
///
/// If an `albumId` query parameter is provided, displays the album details page.
/// Otherwise, displays the paginated albums list.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::MusicApi`] if the music API source is invalid or unavailable
/// * [`RouteError::ParseInt`] if numeric query parameters are invalid
/// * [`RouteError::RouteFailed`] if the server returns an error response or album not found
pub async fn albums_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    Ok(if let Some(album_id) = req.query.get("albumId") {
        let source: ApiSource = req
            .query
            .get("source")
            .map(TryFrom::try_from)
            .transpose()?
            .unwrap_or_default();

        let version_source: Option<TrackApiSource> = req
            .query
            .get("versionSource")
            .map(TryFrom::try_from)
            .transpose()?;

        let sample_rate: Option<u32> = req
            .query
            .get("sampleRate")
            .map(|x| x.parse::<u32>())
            .transpose()?;

        let bit_depth: Option<u8> = req
            .query
            .get("bitDepth")
            .map(|x| x.parse::<u8>())
            .transpose()?;

        if req.query.get("full").map(String::as_str) == Some("true") {
            let state = convert_state(&STATE).await;
            let album_id = album_id.into();
            let api = album_music_api(&source).await?;
            let album = api
                .album(&album_id)
                .await?
                .ok_or_else(|| {
                    RouteError::RouteFailed(format!("No album for album_id={album_id}").into())
                })?
                .into();

            log::debug!("album: {album:?}");

            let versions = api
                .album_versions(&album_id, None, None)
                .await?
                .map(Into::into);

            log::debug!("versions: {versions:?}");

            let liked = crate::playlists::fetch_liked_items()
                .await
                .unwrap_or_else(|e| {
                    log::warn!("Couldn't load the liked tracks: {e:?}");
                    moosicbox_app_native_ui::playlists::LikedItems::default()
                });

            let content = moosicbox_app_native_ui::albums::album_page_content(
                &state,
                &album,
                &versions,
                versions.iter().find(|v| {
                    version_source.as_ref().is_none_or(|x| &v.source == x)
                        && bit_depth.is_none_or(|x| v.bit_depth.is_some_and(|b| b == x))
                        && sample_rate.is_none_or(|x| v.sample_rate.is_some_and(|s| s == x))
                }),
                &liked,
            );
            titled(content, &album.title)
        } else {
            titled(
                moosicbox_app_native_ui::albums::album(
                    &convert_state(&STATE).await,
                    album_id,
                    Some(&source),
                    version_source.as_ref(),
                    sample_rate,
                    bit_depth,
                ),
                "Album",
            )
        }
    } else {
        albums_page(&req).await?
    })
}

/// The albums page, with the sources, sort, search and hidden albums
/// `req` asks for.
///
/// # Errors
///
/// * [`RouteError::RouteFailed`] if `sources` names an unknown source
async fn albums_page(req: &RouteRequest) -> Result<View, RouteError> {
    let filtered_sources =
        parse_track_sources(req.query.get("sources").map_or_default(String::as_str))?;

    let sort = req
        .query
        .get("sort")
        .map(String::as_str)
        .map(FromStr::from_str)
        .and_then(Result::ok)
        .unwrap_or(AlbumSort::NameAsc);

    let search = req
        .query
        .get("search")
        .filter(|x| !x.is_empty())
        .map(String::as_str);

    Ok(titled(
        moosicbox_app_native_ui::albums::albums(
            &convert_state(&STATE).await,
            &filtered_sources,
            sort,
            shows_hidden(req),
            search,
        ),
        "Albums",
    ))
}

/// Handles displaying either a specific artist or the artists list.
///
/// If an `artistId` query parameter is provided, displays the artist details page.
/// Otherwise, displays the full artists list.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn artist_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    Ok(if let Some(artist_id) = req.query.get("artistId") {
        let source: Option<ApiSource> =
            req.query.get("source").map(TryFrom::try_from).transpose()?;

        let artist = crate::artists::fetch_artist(host, artist_id, source.as_ref()).await?;

        log::debug!("artist: {artist:?}");

        titled(
            moosicbox_app_native_ui::artists::artist(&convert_state(&STATE).await, &artist),
            &artist.title,
        )
    } else {
        let descending = req
            .query
            .get("sort")
            .is_some_and(|sort| sort == "name-desc");
        let search = req.query.get("search").map(String::as_str);
        let hidden = listing_hidden_items(&req).await?;
        let artists = fetch_artists(host, descending, hidden.is_some(), search).await?;

        titled(
            moosicbox_app_native_ui::artists::artists(
                &state,
                &artists,
                descending,
                hidden.as_ref(),
                search,
            ),
            "Artists",
        )
    })
}

/// Handles the artist grid, sorted by name (`sort` is `name-asc` or
/// `name-desc`), filtered by `search` and listing hidden artists too with
/// `hidden=true`. Answers with the grid's cards and
/// the updated artist count.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn artists_list_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    let descending = req
        .query
        .get("sort")
        .is_some_and(|sort| sort == "name-desc");
    let search = req.query.get("search").map(String::as_str);
    let hidden = listing_hidden_items(&req).await?;
    let artists = fetch_artists(host, descending, hidden.is_some(), search).await?;

    Ok(Content::builder()
        .with_primary_fragment(moosicbox_app_native_ui::artists::artists_grid(
            host,
            &artists,
            hidden.as_ref(),
        ))
        .with_fragments(moosicbox_app_native_ui::artists::artists_count(
            artists.len(),
        ))
        .build())
}

/// Fetches every artist sorted by name, hidden ones too with `show_hidden`,
/// optionally filtered by `search`.
async fn fetch_artists(
    host: &str,
    descending: bool,
    show_hidden: bool,
    search: Option<&str>,
) -> Result<Vec<ApiArtist>, RouteError> {
    let response = CLIENT
        .get(&format!("{host}/menu/artists"))
        .query_param("sort", if descending { "name-desc" } else { "name-asc" })
        .query_param_opt("search", search.filter(|search| !search.is_empty()))
        .query_param_opt("includeHidden", show_hidden.then_some("true"))
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    Ok(response.json().await?)
}

/// Handles displaying the downloads page with current or historical download tasks.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::ParseInt`] if numeric query parameters are invalid
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn downloads_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let offset = req
        .query
        .get("offset")
        .map(|x| x.parse::<u32>())
        .transpose()?
        .unwrap_or(0);
    let limit = req
        .query
        .get("limit")
        .map(|x| x.parse::<u32>())
        .transpose()?
        .unwrap_or(moosicbox_app_native_ui::downloads::DOWNLOADS_PAGE_SIZE);
    let active_tab = req
        .query
        .get("tab")
        .map(String::as_str)
        .map(DownloadTab::from_str)
        .transpose()?
        .unwrap_or(DownloadTab::Current);

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let tasks = fetch_download_tasks(&connection.api_url, active_tab, offset, limit).await?;

    crate::downloads::set_viewed(active_tab, limit);

    Ok(titled(
        moosicbox_app_native_ui::downloads::downloads(&state, &tasks, active_tab),
        "Downloads",
    ))
}

/// Fetches a page of the download tasks shown in `tab`.
///
/// # Errors
///
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn fetch_download_tasks(
    host: &str,
    tab: DownloadTab,
    offset: u32,
    limit: u32,
) -> Result<Page<ApiDownloadTask>, RouteError> {
    let states = match tab {
        DownloadTab::Current => "PENDING,PAUSED,STARTED",
        DownloadTab::History => "CANCELLED,FINISHED,ERROR",
    };

    let response = CLIENT
        .get(&format!("{host}/downloader/download-tasks"))
        .query_param("offset", &offset.to_string())
        .query_param("limit", &limit.to_string())
        .query_param("state", states)
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    Ok(response.json().await?)
}

/// Handles displaying the settings page with connections and configurations.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::AppState`] if fails to retrieve connections from the app state
/// * [`RouteError::Reqwest`] if music API settings cannot be retrieved
///
/// Returns the primary page and its settings fragment as one response so the
/// fragment cannot be applied before the page creates its target.
pub async fn settings_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let state = convert_state(&STATE).await;
    // Connection controls must remain available even when the configured server is
    // unreachable. Remote sections already have their own load-triggered routes.
    let connections = ConnectionsSnapshot::load().await?;
    let device_name = STATE.get_device_name().await?.unwrap_or_default();

    let page = moosicbox_app_native_ui::settings::settings(
        &state,
        &device_name,
        &connections.connections(),
        &[],
        &crate::version(),
    );
    Ok(titled(page, "Settings").into())
}

/// Handles resetting the app: `GET` asks whether to, and `DELETE` forgets
/// the app's connections and settings and disconnects, so the app starts
/// setup again. Nothing on the server changes.
///
/// An app with a built-in server goes back to it.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the method is not GET or DELETE
/// * [`RouteError::AppState`] if forgetting the saved state, or connecting
///   to the built-in server or disconnecting, fails
pub async fn settings_reset_route(req: RouteRequest) -> Result<Content, RouteError> {
    match req.method {
        Method::Get => Ok(Content::builder()
            .with_fragments(moosicbox_app_native_ui::settings::confirm_reset())
            .build()),
        Method::Delete => {
            STATE.forget_saved_state().await?;
            STATE.activate_persisted_connection(DEFAULT_PROFILE).await?;

            Ok(Content::builder()
                .with_fragments(moosicbox_app_native_ui::dialog_slot())
                .build())
        }
        _ => Err(RouteError::UnsupportedMethod),
    }
}

/// Handles clearing the connected server's data for the active profile.
///
/// * `GET` without a `clear` shows what can be cleared.
/// * `GET` with one asks whether to clear it: `clear=library`,
///   `clear=download-history`, or `clear=profile&profile=…` for a profile
///   other than the active one.
/// * `DELETE` with one clears it, and says so. Where the server won't, the
///   answer says why instead.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the method is not GET or DELETE
/// * [`RouteError::MissingQueryParam`] if a DELETE doesn't say what to clear
/// * [`RouteError::BackendUnavailable`] if the server isn't connected
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the server can't be reached
pub async fn settings_server_data_route(req: RouteRequest) -> Result<Content, RouteError> {
    let data = ServerData::from_query(
        req.query.get("clear").map(String::as_str),
        req.query.get("profile").map(String::as_str),
    );

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;

    match (&req.method, data) {
        (Method::Get, None) => Ok(Content::builder()
            .with_fragments(server_data(connection, None).await)
            .build()),
        (Method::Get, Some(data)) => Ok(Content::builder()
            .with_fragments(moosicbox_app_native_ui::settings::confirm_clear_server_data(&data))
            .build()),
        (Method::Delete, Some(data)) => clear_server_data(connection, &data).await,
        (Method::Delete, None) => Err(RouteError::MissingQueryParam("clear")),
        _ => Err(RouteError::UnsupportedMethod),
    }
}

/// Clears `data` on the connection's server, closing the dialog that asked
/// and saying what happened.
async fn clear_server_data(
    connection: &Connection,
    data: &ServerData,
) -> Result<Content, RouteError> {
    let host = &connection.api_url;
    let (request, done) = match data {
        ServerData::Library => (
            CLIENT.delete(&format!("{host}/library/contents")),
            "Cleared the library".to_string(),
        ),
        ServerData::DownloadHistory => (
            CLIENT.delete(&format!("{host}/downloader/download-history")),
            "Cleared the download history".to_string(),
        ),
        ServerData::Profile(profile) => (
            CLIENT
                .delete(&format!("{host}/config/profiles"))
                .query_param("name", profile),
            format!("Deleted the profile {profile}"),
        ),
    };
    let response = request
        .query_param("confirm", "true")
        .for_server()
        .send()
        .await?;

    let content = Content::builder().with_fragments(moosicbox_app_native_ui::dialog_slot());
    if !response.status().is_success() {
        let status = response.status();
        let reason = response.text().await?;
        log::error!("clear_server_data: {data:?}: {status} {reason}");
        return Ok(content
            .with_fragments(moosicbox_app_native_ui::toast(&format!(
                "The server didn't do it: {reason}"
            )))
            .build());
    }

    Ok(content
        .with_fragments(server_data(connection, Some(&done)).await)
        .build())
}

/// Renders what of the connection's server's data can be cleared, saying
/// what was just `done`.
async fn server_data(connection: &Connection, done: Option<&str>) -> Containers {
    let profiles = fetch_profiles(connection).await;
    if let Err(e) = &profiles {
        log::debug!("server_data: no profiles: {e:?}");
    }

    moosicbox_app_native_ui::settings::server_data_content(
        &moosicbox_app_native_ui::server::profile(),
        profiles.ok().as_deref(),
        done,
    )
}

#[derive(Deserialize)]
struct ConnectionName {
    name: String,
}

/// Handles updating the name this device registers with servers as.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::RouteFailed`] if fails to parse the form data
/// * [`RouteError::AppState`] if fails to save the device name
pub async fn settings_connection_name_route(req: RouteRequest) -> Result<(), RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    log::debug!("settings_connection_name_route: req={req:?}");
    let ConnectionName { name } = req
        .parse_form::<ConnectionName>()
        .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)
        .map_err(RouteError::RouteFailed)?;

    STATE.set_device_name(name).await?;

    Ok(())
}

/// Saves how the navigation looks for future starts: with
/// `sidebarCollapsed`, whether the sidebar is collapsed to a rail of icons,
/// and with `side`, the side it opens from on narrow screens. The page
/// already shows the change through its UI state.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingQueryParam`] if neither setting is given
/// * [`RouteError::AppState`] if the setting can't be saved
pub async fn settings_navigation_route(req: RouteRequest) -> Result<(), RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    if let Some(collapsed) = req.query.get("sidebarCollapsed") {
        STATE.set_sidebar_collapsed(collapsed == "true").await?;
    } else if let Some(side) = req
        .query
        .get("side")
        .and_then(|side| moosicbox_app_models::NavigationSide::from_ui_state(side))
    {
        STATE.set_navigation_side(side).await?;
    } else {
        return Err(RouteError::MissingQueryParam("sidebarCollapsed"));
    }

    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct ConnectionUpdate {
    name: String,
    api_url: String,
    profile: Option<String>,
}

/// Handles a connection's profile field: a dropdown of the profiles its
/// server has, or a text field if the server can't be reached. A `POST`
/// creates the profile in the `new-profile` form field first and selects it.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET or POST
/// * [`RouteError::MissingQueryParam`] if `name` is missing
/// * [`RouteError::ParseBody`] if the new profile form is invalid
/// * [`RouteError::AppState`] if the saved connections can't be read
/// * [`RouteError::Reqwest`] if creating the profile fails to reach the server
/// * [`RouteError::RouteFailed`] if there's no connection by that name, or the
///   server won't create the profile
pub async fn settings_connection_profiles_route(req: RouteRequest) -> Result<Content, RouteError> {
    #[derive(Deserialize)]
    struct NewProfile {
        #[serde(rename = "new-profile")]
        name: String,
    }

    let new_profile = match req.method {
        Method::Get => None,
        Method::Post => Some(req.parse_form::<NewProfile>()?.name.trim().to_string())
            .filter(|name| !name.is_empty()),
        _ => return Err(RouteError::UnsupportedMethod),
    };

    let name = req
        .query
        .get("name")
        .ok_or(RouteError::MissingQueryParam("name"))?;
    let connection = STATE
        .get_connections()
        .await?
        .into_iter()
        .find(|connection| &connection.name == name)
        .ok_or_else(|| RouteError::RouteFailed(format!("No connection named {name}").into()))?;

    // A new profile is created on the server and selected; Save keeps it
    let connection = match new_profile {
        Some(profile) => {
            create_profile(&connection, &profile).await?;
            Connection {
                profile: Some(profile),
                ..connection
            }
        }
        None => connection,
    };

    let profiles = fetch_profiles(&connection).await;
    if let Err(e) = &profiles {
        log::debug!("settings_connection_profiles_route: no profiles for {name}: {e:?}");
    }
    let field = moosicbox_app_native_ui::settings::connection_profile_field(
        &connection,
        profiles
            .as_deref()
            .map_or(ServerProfiles::Unavailable, ServerProfiles::Known),
    );

    Ok(Content::builder().with_fragments(field).build())
}

/// Handles a connection's sign-in.
///
/// * `GET` shows whether it's signed in, or needs to be, checking on a
///   pairing in progress.
/// * `POST` signs in with the `token` form field: an access token, or a magic
///   link from the server, which signs this app in like pairing does.
/// * `DELETE` signs out, signing this device out on the server too when it
///   paired.
///
/// Signing in or out reconnects when it's the active connection.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::MissingQueryParam`] if `name` is missing
/// * [`RouteError::ParseBody`] if the sign-in form is invalid
/// * [`RouteError::AppState`] if the connection can't be read, saved, or reconnected
/// * [`RouteError::RouteFailed`] if there's no connection by that name, or the
///   magic link can't be exchanged
pub async fn settings_connection_sign_in_route(req: RouteRequest) -> Result<Content, RouteError> {
    let name = req
        .query
        .get("name")
        .ok_or(RouteError::MissingQueryParam("name"))?;
    let mut connection = STATE
        .get_connections()
        .await?
        .into_iter()
        .find(|connection| &connection.name == name)
        .ok_or_else(|| RouteError::RouteFailed(format!("No connection named {name}").into()))?;

    match req.method {
        Method::Get => {
            if let Some(state) = crate::devices::pairing_sign_in(&connection).await? {
                return Ok(Content::builder()
                    .with_fragments(moosicbox_app_native_ui::settings::connection_sign_in(
                        &connection,
                        Some(state),
                    ))
                    .build());
            }
        }
        Method::Post => {
            let SignInRequest { token } = req.parse_form()?;
            connection = sign_in_with_token(connection, token.trim()).await?;
        }
        Method::Delete => {
            match crate::devices::sign_out(&connection).await {
                // The server keeps the last device with full rights
                Err(RouteError::RouteFailed(reason)) => {
                    return Ok(Content::builder()
                        .with_fragments(moosicbox_app_native_ui::toast(&format!(
                            "Couldn't sign out: {reason}"
                        )))
                        .build());
                }
                signed_out => signed_out?,
            }
            connection.token = None;
            save_connection_credentials(name, &connection).await?;
        }
        _ => return Err(RouteError::UnsupportedMethod),
    }

    let is_current = STATE
        .get_current_connection()
        .await?
        .is_some_and(|current| current.name == connection.name);
    let state = if crate::devices::is_signed_in(&connection).await? {
        SignIn::SignedIn
    } else if is_current
        && matches!(
            STATE.connection_status().await,
            moosicbox_app_models::ConnectionStatus::AuthenticationRequired
        )
    {
        SignIn::Required
    } else {
        SignIn::NotNeeded
    };

    Ok(Content::builder()
        .with_fragments(moosicbox_app_native_ui::settings::connection_sign_in(
            &connection,
            Some(state),
        ))
        .build())
}

/// What to sign in to a server with.
#[derive(Debug, PartialEq, Eq)]
enum SignInToken {
    /// An access token that's the connection's own.
    Access(String),
    /// This app's own tokens, which it refreshes.
    Device(moosicbox_app_state::DeviceCredentials),
}

/// Signs `connection` in with an access token or a magic link, and returns it
/// with its new credentials.
///
/// # Errors
///
/// * [`RouteError::RouteFailed`] if the server doesn't take the link
/// * [`RouteError::Reqwest`] if the server can't be reached
/// * [`RouteError::AppState`] if the sign-in can't be saved
pub async fn sign_in_with_token(
    mut connection: Connection,
    token: &str,
) -> Result<Connection, RouteError> {
    let name = connection.name.clone();
    let token = sign_in_token(&connection, token).await?;
    match token {
        SignInToken::Access(token) => {
            connection.token = Some(token);
            save_connection_credentials(&name, &connection).await?;
        }
        SignInToken::Device(credentials) => {
            if connection.token.take().is_some() {
                STATE.update_connection(&name, connection.clone()).await?;
            }
            crate::devices::signed_in(&connection.api_url, Some(&credentials)).await?;
        }
    }
    Ok(connection)
}

/// What to sign in with: the token itself, or what a magic link from the
/// server is exchanged for.
async fn sign_in_token(connection: &Connection, value: &str) -> Result<SignInToken, RouteError> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum MagicTokenCredentials {
        Device(moosicbox_auth_models::TokenResponse),
        /// From an older server, or through the tunnel
        #[serde(rename_all = "camelCase")]
        Access {
            access_token: String,
        },
    }

    // A magic link looks like `…/auth?magicToken=…`
    let magic_token = value
        .split_once("magicToken=")
        .and_then(|(_, rest)| rest.split('&').next())
        .filter(|token| !token.is_empty());
    let Some(magic_token) = magic_token else {
        return Ok(SignInToken::Access(value.to_string()));
    };

    let response = CLIENT
        .get(&format!("{}/auth/magic-token", connection.api_url))
        .query_param("magicToken", magic_token)
        .query_param("name", &crate::devices::device_name())
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Couldn't sign in with that link: {}", response.status());
        return Err(RouteError::RouteFailed(message.into()));
    }

    Ok(match response.json().await? {
        MagicTokenCredentials::Device(tokens) => SignInToken::Device(tokens.into()),
        MagicTokenCredentials::Access { access_token } => SignInToken::Access(access_token),
    })
}

/// Saves a connection's new credentials, reconnecting if it's the active one.
async fn save_connection_credentials(
    name: &str,
    connection: &Connection,
) -> Result<(), RouteError> {
    STATE.update_connection(name, connection.clone()).await?;

    if STATE
        .get_current_connection()
        .await?
        .is_some_and(|current| current.name == connection.name)
    {
        STATE.select_connection(connection, DEFAULT_PROFILE).await?;
    }

    Ok(())
}

/// Form body for signing in to a server.
#[derive(Deserialize)]
struct SignInRequest {
    token: String,
}

/// Fetches the names of a server's profiles.
/// Creates the profile `name` on the connection's server.
async fn create_profile(connection: &Connection, name: &str) -> Result<(), RouteError> {
    let request = CLIENT
        .post(&format!("{}/config/profiles", connection.api_url))
        .query_param("name", name);
    let request = match &connection.token {
        Some(token) => request.header("authorization", &format!("Bearer {token}")),
        None => request,
    };
    let response = request.send().await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        return Err(RouteError::RouteFailed(message.into()));
    }

    Ok(())
}

async fn fetch_profiles(connection: &Connection) -> Result<Vec<String>, RouteError> {
    #[derive(Deserialize)]
    struct ApiProfile {
        name: String,
    }

    // This may be a server other than the active one, so it gets its own token
    let request = CLIENT.get(&format!("{}/config/profiles", connection.api_url));
    let request = match &connection.token {
        Some(token) => request.header("authorization", &format!("Bearer {token}")),
        None => request,
    };
    let response = request.send().await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        return Err(RouteError::RouteFailed(message.into()));
    }

    let profiles: Vec<ApiProfile> = response.json().await?;

    Ok(profiles.into_iter().map(|profile| profile.name).collect())
}

/// Handles managing server connections (delete or update).
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not DELETE or PATCH
/// * [`RouteError::MissingQueryParam`] if the `name` query parameter is missing
/// * [`RouteError::RouteFailed`] if fails to parse the form data (for PATCH)
/// * [`RouteError::AppState`] if fails to update connections in the app state
pub async fn settings_connections_route(req: RouteRequest) -> Result<View, RouteError> {
    match req.method {
        Method::Delete => {
            let Some(name) = req.query.get("name") else {
                return Err(RouteError::MissingQueryParam("name"));
            };

            STATE.delete_connection(name).await?;

            // Deleting is confirmed in a dialog, which closes as the list updates
            Ok(View::builder()
                .with_fragments(moosicbox_app_native_ui::dialog_slot())
                .with_fragments(ConnectionsSnapshot::load().await?.content())
                .build())
        }
        Method::Patch => {
            let name = req
                .query
                .get("name")
                .ok_or_else(|| RouteError::MissingQueryParam("name"))?;

            let update = req
                .parse_form::<ConnectionUpdate>()
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)
                .map_err(RouteError::RouteFailed)?;

            // The form doesn't hold the access token, so keep the saved one
            let token = STATE
                .get_connections()
                .await?
                .into_iter()
                .find(|connection| &connection.name == name)
                .and_then(|connection| connection.token);

            STATE
                .update_connection(
                    name,
                    Connection {
                        name: update.name,
                        api_url: update.api_url,
                        profile: update.profile.filter(|profile| !profile.trim().is_empty()),
                        token,
                    },
                )
                .await?;

            Ok(ConnectionsSnapshot::load().await?.content().into())
        }
        Method::Get
        | Method::Post
        | Method::Put
        | Method::Head
        | Method::Options
        | Method::Trace
        | Method::Connect => Err(RouteError::UnsupportedMethod),
    }
}

/// Handles creating a new server connection with a default name.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::AppState`] if fails to add the connection to the app state
pub async fn settings_new_connection_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let connections = STATE.get_connections().await?;
    let mut name = "New connection".to_string();
    let mut i = 2;

    while connections.iter().any(|x| x.name == name) {
        name = format!("New connection {i}");
        i += 1;
    }

    STATE
        .add_connection(Connection {
            name,
            api_url: String::new(),
            profile: None,
            token: None,
        })
        .await?;

    Ok(ConnectionsSnapshot::load().await?.content().into())
}

/// Handles connecting to a server: the saved connection by its `name`, or
/// with `builtin=true`, the server built into the app. It's switched to
/// straight away.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingQueryParam`] if neither `name` nor `builtin` is given
/// * [`RouteError::MissingConnection`] if there's no such server
/// * [`RouteError::AppState`] if it can't be connected to, or selecting it fails
pub async fn settings_select_connection_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let selection = if req
        .query
        .get("builtin")
        .is_some_and(|value| value == "true")
    {
        ServerSelection::BuiltIn
    } else {
        let name = req
            .query
            .get("name")
            .ok_or(RouteError::MissingQueryParam("name"))?;
        ServerSelection::Named(name.clone())
    };
    if STATE.server_connection(&selection).await?.is_none() {
        return Err(RouteError::MissingConnection);
    }

    STATE.select_server(&selection, DEFAULT_PROFILE).await?;

    Ok(ConnectionsSnapshot::load().await?.content().into())
}

/// Handles loading the music API settings section.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
pub async fn settings_music_api_settings_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let state = convert_state(&STATE).await;

    Ok(music_api_settings_response(
        settings_music_api_settings_markup(&state).await?,
    ))
}

/// The music API settings section as a response that replaces the section by
/// its ID, wherever its request came from: the page's section loading it, or
/// a sign-in inside it checking back. The markup's own wrapper has no ID, and
/// would replace the element that asked, nesting a second section inside the
/// first.
fn music_api_settings_response(markup: Container) -> Content {
    Content::builder().with_fragments(markup.children).build()
}

async fn settings_music_api_settings_markup(state: &State) -> Result<Container, RouteError> {
    // The server turns away requests for a profile it doesn't have
    if let moosicbox_app_models::ConnectionStatus::ProfileMissing { profile, .. } =
        &state.connection_status
    {
        let message = format!(
            "Choose a profile for this server to see its services (it doesn't have \"{profile}\")"
        );
        return Ok(
            moosicbox_app_native_ui::settings::music_api_settings_section(&[], Some(&message))
                .into(),
        );
    }

    let Some(connection) = state
        .connection
        .as_ref()
        .filter(|connection| !connection.api_url.trim().is_empty())
    else {
        log::debug!("No connection");
        return Ok(moosicbox_app_native_ui::settings::music_api_settings_section(
            &[],
            Some(
                "Not connected to a server. Enter its address under Connections, Save, and Select it.",
            ),
        )
        .into());
    };

    let response = CLIENT
        .get(&format!("{}/media-api", connection.api_url))
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!(
            "Couldn't load the services of profile \"{}\": {} {}",
            profile().await,
            response.status(),
            response.text().await?
        );
        log::error!("{message}");
        return Ok(
            moosicbox_app_native_ui::settings::music_api_settings_section(&[], Some(&message))
                .into(),
        );
    }

    let music_apis: Page<ApiMediaApi> = response.json().await?;
    let music_api_settings: Vec<MusicApiSettings> = music_apis
        .into_items()
        .into_iter()
        .map(Into::into)
        .collect();
    let extras = source_settings_extras(&music_api_settings).await?;

    Ok(
        moosicbox_app_native_ui::settings::music_api_settings_section_with_extras(
            &music_api_settings,
            None,
            &extras,
        )
        .into(),
    )
}

/// The settings only some services have (`YouTube`'s), by service id, to show
/// under their common ones.
#[cfg(feature = "youtube")]
async fn source_settings_extras(
    settings: &[MusicApiSettings],
) -> Result<BTreeMap<String, Containers>, RouteError> {
    crate::youtube::settings_extras(settings).await
}

/// The settings only some services have: none without `youtube`.
#[cfg(not(feature = "youtube"))]
#[allow(clippy::unused_async)]
async fn source_settings_extras(
    _settings: &[MusicApiSettings],
) -> Result<BTreeMap<String, Containers>, RouteError> {
    Ok(BTreeMap::new())
}

/// Handles triggering a music API scan operation.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingQueryParam`] if the `apiSource` query parameter is missing
/// * [`RouteError::RouteFailed`] if the API source is invalid
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::AppState`] if fails to get the current connection
pub async fn music_api_scan_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let Some(api_source) = req.query.get("apiSource") else {
        return Err(RouteError::MissingQueryParam("apiSource"));
    };
    let api_source = ApiSource::from_str(api_source)
        .inspect_err(|e| {
            moosicbox_assert::die_or_error!("Invalid apiSource: {e:?}");
        })
        .map_err(|e| RouteError::RouteFailed(e.into()))?;

    if let Some(connection) = &STATE.get_active_connection().await? {
        let host = &connection.api_url;

        let music_api: ApiMediaApi = CLIENT
            .post(&format!("{host}/music-api/scan"))
            .query_param("apiSource", api_source.as_ref())
            .for_server()
            .send()
            .await
            .inspect(|x| {
                if !x.status().is_success() {
                    log::error!("Error scanning music_api: status={}", x.status());
                }
            })?
            .json()
            .await?;

        let settings = music_api.into();

        return Ok(Content::builder()
            .with_primary(
                moosicbox_app_native_ui::settings::music_api_settings_content(&settings, None),
            )
            .build());
    }

    Ok(Content::builder()
        .with_fragment(moosicbox_app_native_ui::settings::scan_error_message(
            &api_source,
            Some("Failed to scan"),
        ))
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;
    use moosicbox_app_models::ConnectionStatus;

    /// Exchanges a magic link with a server that answers with `body`, giving
    /// the request it got too.
    fn exchange_magic_link(body: &str) -> (SignInToken, String) {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let connection = Connection {
            name: "Server".to_string(),
            api_url: format!("http://{}", listener.local_addr().unwrap()),
            profile: None,
            token: None,
        };
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = vec![];
            let mut buffer = [0; 1024];
            while !request.ends_with(b"\r\n\r\n") {
                let count = socket.read(&mut buffer).unwrap();
                assert!(count > 0);
                request.extend_from_slice(&buffer[..count]);
            }
            socket.write_all(response.as_bytes()).unwrap();
            String::from_utf8(request).unwrap()
        });

        let token = switchy::unsync::runtime::Builder::new()
            .build()
            .unwrap()
            .block_on(sign_in_token(
                &connection,
                "https://app.example.com/auth?magicToken=magic&apiUrl=x",
            ))
            .unwrap();
        (token, server.join().unwrap())
    }

    #[test]
    fn a_magic_link_signs_this_app_in_as_a_device() {
        let (token, request) = exchange_magic_link(
            r#"{"access_token":"a","token_type":"Bearer","expires_in":3600,"refresh_token":"r","device_id":"d"}"#,
        );

        assert_eq!(
            token,
            SignInToken::Device(moosicbox_app_state::DeviceCredentials {
                device_id: "d".to_string(),
                access_token: "a".to_string(),
                refresh_token: "r".to_string(),
            })
        );
        assert!(request.contains("magicToken=magic"), "{request}");
        assert!(request.contains("name=MoosicBox"), "{request}");
    }

    #[test]
    fn a_magic_link_of_an_older_server_or_the_tunnel_gives_an_access_token() {
        let (token, _) = exchange_magic_link(r#"{"clientId":"c","accessToken":"a"}"#);

        assert_eq!(token, SignInToken::Access("a".to_string()));
    }

    async fn unavailable(_: RouteRequest) -> Result<Content, RouteError> {
        Err(RouteError::BackendUnavailable(ConnectionStatus::Connecting))
    }

    fn markup(content: &Content) -> String {
        let Content::View(view) = content else {
            panic!("expected a view");
        };
        view.fragments
            .iter()
            // Plain markup: `Display` pretty-prints and highlights it when
            // the `format` or `syntax-highlighting` features are on.
            .map(|fragment| {
                fragment
                    .container
                    .display_to_string_default(false, false)
                    .unwrap()
            })
            .collect()
    }

    #[test]
    fn a_newer_search_supersedes_the_results_of_an_older_one() {
        let older = begin_search();
        assert!(is_latest_search(older));

        let newer = begin_search();
        assert!(
            !is_latest_search(older),
            "late results for the old query are dropped"
        );
        assert!(is_latest_search(newer));
    }

    #[switchy::unsync::test]
    async fn unavailable_content_asks_again_until_the_server_is_back() {
        let req = RouteRequest::from_path(
            "/albums-list-start?size=200&search=a b",
            hyperchad::router::RequestInfo::default(),
        );

        crate::init_test_state();
        let html = markup(&answer(req, unavailable).await.unwrap());

        assert!(
            html.contains("/albums-list-start?search=a%20b&amp;size=200"),
            "{html}"
        );
        assert!(html.contains("load delay:2s"), "{html}");
    }

    #[switchy::unsync::test]
    async fn unavailable_actions_are_not_repeated() {
        let mut req =
            RouteRequest::from_path("/download", hyperchad::router::RequestInfo::default());
        req.method = Method::Post;

        crate::init_test_state();
        let html = markup(&answer(req, unavailable).await.unwrap());

        assert!(!html.contains("hx-get"), "{html}");
    }

    #[test]
    fn pages_are_titled_after_themselves_and_the_app() {
        let page = titled(Container::default(), "Albums");
        assert_eq!(page.title.as_deref(), Some("Albums - MoosicBox"));
        assert!(page.primary.is_some());
    }

    #[switchy::unsync::test]
    async fn music_api_settings_replace_the_section_by_its_id() {
        let state = moosicbox_app_native_ui::state::State::default();
        let Content::View(view) =
            music_api_settings_response(settings_music_api_settings_markup(&state).await.unwrap())
        else {
            panic!("expected a view");
        };

        assert_eq!(view.fragments.len(), 1);
        assert_eq!(
            view.fragments[0].selector,
            hyperchad::transformer::models::Selector::Id(
                "settings-music-api-settings-section".to_string()
            )
        );
    }

    #[switchy::unsync::test]
    async fn music_api_settings_fragment_keeps_a_single_target_identity() {
        fn count(container: &Container) -> usize {
            usize::from(container.str_id.as_deref() == Some("settings-music-api-settings-section"))
                + container.children.iter().map(count).sum::<usize>()
        }
        let state = moosicbox_app_native_ui::state::State::default();
        let container = settings_music_api_settings_markup(&state).await.unwrap();
        assert_eq!(count(&container), 1);
    }

    #[test]
    fn test_handle_route_result_converts_backend_unavailable_to_content() {
        for status in [
            ConnectionStatus::Unconfigured,
            ConnectionStatus::StartingBackend,
            ConnectionStatus::Connecting,
            ConnectionStatus::Reconnecting { attempt: 1 },
            ConnectionStatus::AuthenticationRequired,
            ConnectionStatus::ProfileMissing {
                profile: "master".to_string(),
                available: vec![],
            },
            ConnectionStatus::Failed {
                message: "failed".to_string(),
            },
            ConnectionStatus::ShuttingDown,
        ] {
            let result =
                handle_route_result::<Content>(Err(RouteError::BackendUnavailable(status)));
            assert!(result.is_ok());
        }
    }

    #[test]
    fn settings_local_page_has_connection_controls_and_one_remote_section() {
        let state = State {
            connection: Some(Connection {
                name: "Offline".into(),
                api_url: "http://127.0.0.1:1".into(),
                profile: None,
                token: None,
            }),
            ..Default::default()
        };
        let primary: Container = moosicbox_app_native_ui::settings::settings(
            &state,
            "Local app",
            &Connections::new(&[], None).with_active(
                state.connection.as_ref(),
                &moosicbox_app_models::ConnectionStatus::Failed {
                    message: "refused".into(),
                },
            ),
            &[],
            "1.2.3",
        )
        .into();
        assert!(
            primary
                .find_element_by_str_id("settings-connections")
                .is_some()
        );
        assert!(
            primary
                .find_element_by_str_id("settings-music-api-settings-section")
                .is_some()
        );
    }

    #[test]
    fn http_connection_requires_configuration_but_not_websocket_readiness() {
        let mut state = State {
            connection: Some(Connection {
                name: "Remote".into(),
                api_url: "http://127.0.0.1:8500".into(),
                profile: None,
                token: None,
            }),
            ..Default::default()
        };
        for status in [
            ConnectionStatus::Connecting,
            ConnectionStatus::Ready,
            ConnectionStatus::Reconnecting { attempt: 1 },
        ] {
            state.connection_status = status;
            assert!(require_ready_connection(&state).is_ok());
        }
        for status in [
            ConnectionStatus::Unconfigured,
            ConnectionStatus::StartingBackend,
            ConnectionStatus::AuthenticationRequired,
            ConnectionStatus::ProfileMissing {
                profile: "master".into(),
                available: vec![],
            },
            ConnectionStatus::Failed {
                message: "denied".into(),
            },
            ConnectionStatus::ShuttingDown,
        ] {
            state.connection_status = status;
            assert!(matches!(
                require_ready_connection(&state),
                Err(RouteError::BackendUnavailable(_))
            ));
        }
        state.connection_status = ConnectionStatus::Connecting;
        state.connection = None;
        assert!(matches!(
            require_ready_connection(&state),
            Err(RouteError::MissingConnection)
        ));
    }

    #[test]
    fn test_handle_route_result_preserves_real_errors() {
        let result = handle_route_result::<Content>(Err(RouteError::UnsupportedMethod));
        assert!(matches!(result, Err(RouteError::UnsupportedMethod)));
    }

    #[test]
    fn typed_or_pasted_credentials_that_do_not_sign_in_are_a_rejection() {
        let password = AuthValues::UsernamePassword {
            username: "me".to_string(),
            password: "wrong".to_string(),
        };
        let secret = AuthValues::Secret {
            values: BTreeMap::from([("cookies".to_string(), "x".to_string())]),
        };

        assert_eq!(
            sign_in_rejection(&password, false),
            Some("Sign-in failed: check your username and password")
        );
        assert_eq!(
            sign_in_rejection(&secret, false),
            Some("Sign-in failed: check what you entered")
        );
        assert_eq!(sign_in_rejection(&password, true), None);
        assert_eq!(sign_in_rejection(&secret, true), None);
        // A device approval signs in later
        assert_eq!(sign_in_rejection(&AuthValues::Poll, false), None);
        assert_eq!(
            sign_in_rejection(
                &AuthValues::PastedUrl {
                    url: "https://x".to_string()
                },
                false
            ),
            None
        );
    }
}

/// Handles enabling scan origins for a music API.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingQueryParam`] if the `apiSource` query parameter is missing
/// * [`RouteError::RouteFailed`] if the API source is invalid
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::AppState`] if fails to get the current connection
pub async fn music_api_enable_scan_origin_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let Some(api_source) = req.query.get("apiSource") else {
        return Err(RouteError::MissingQueryParam("apiSource"));
    };
    let api_source = ApiSource::from_str(api_source)
        .inspect_err(|e| {
            moosicbox_assert::die_or_error!("Invalid apiSource: {e:?}");
        })
        .map_err(|e| RouteError::RouteFailed(e.into()))?;

    if let Some(connection) = &STATE.get_active_connection().await? {
        let host = &connection.api_url;

        let music_api: ApiMediaApi = CLIENT
            .post(&format!("{host}/music-api/scan-origins"))
            .query_param("apiSource", api_source.as_ref())
            .for_server()
            .send()
            .await?
            .json()
            .await?;

        log::debug!("music_api_enable_scan_origin_route: music_api={music_api:?}");

        let settings = music_api.into();

        return Ok(Content::builder()
            .with_primary(
                moosicbox_app_native_ui::settings::music_api_settings_content(&settings, None),
            )
            .build());
    }

    Ok(Content::builder()
        .with_fragment(moosicbox_app_native_ui::settings::scan_error_message(
            &api_source,
            Some("Failed to enable scan origin"),
        ))
        .build())
}

/// Handles music API authentication with credentials or device flow polling.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingQueryParam`] if the `apiSource` query parameter is missing
/// * [`RouteError::RouteFailed`] if the API source is invalid
/// * [`RouteError::ParseBody`] if fails to parse the authentication form data
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::AppState`] if fails to get the current connection
pub async fn music_api_auth_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Post | Method::Delete) {
        return Err(RouteError::UnsupportedMethod);
    }

    let Some(api_source) = req.query.get("apiSource") else {
        return Err(RouteError::MissingQueryParam("apiSource"));
    };
    let api_source = ApiSource::from_str(api_source)
        .inspect_err(|e| {
            moosicbox_assert::die_or_error!("Invalid apiSource: {e:?}");
        })
        .map_err(|e| RouteError::RouteFailed(e.into()))?;

    if matches!(req.method, Method::Delete) {
        return music_api_sign_out(&api_source).await;
    }

    let auth_values = req.parse_form::<AuthValues>()?;
    log::debug!("music_api_auth_route: auth_type={auth_values:#?}");

    if let Some(connection) = &STATE.get_active_connection().await? {
        let host = &connection.api_url;

        let response = CLIENT
            .post(&format!("{host}/media-api/auth"))
            .query_param("apiSource", api_source.as_ref())
            .form(&auth_values)
            .for_server()
            .send()
            .await?;

        if !response.status().is_success() {
            let message = format!("Sign-in failed: {}", response.text().await?);
            log::error!("music_api_auth_route: {message}");
            return Ok(Content::builder()
                .with_fragment(moosicbox_app_native_ui::settings::auth_error_message(
                    &api_source,
                    Some(&message),
                ))
                .build());
        }

        let music_api: ApiMediaApi = response.json().await?;
        let error = sign_in_rejection(&auth_values, music_api.logged_in);
        let settings = music_api.into();

        return Ok(Content::builder()
            .with_primary(
                moosicbox_app_native_ui::settings::music_api_settings_content(&settings, error),
            )
            .build());
    }

    Ok(Content::builder()
        .with_fragment(moosicbox_app_native_ui::settings::auth_error_message(
            &api_source,
            Some("Failed to authenticate"),
        ))
        .build())
}

/// Why a sign-in with `auth_values` failed, when the source answered without
/// signing in: credentials the user typed or pasted were rejected. Starting
/// or finishing a device approval signs in later, so it isn't a rejection.
const fn sign_in_rejection(auth_values: &AuthValues, logged_in: bool) -> Option<&'static str> {
    if logged_in {
        return None;
    }
    match auth_values {
        AuthValues::UsernamePassword { .. } => {
            Some("Sign-in failed: check your username and password")
        }
        AuthValues::Secret { .. } => Some("Sign-in failed: check what you entered"),
        AuthValues::Poll | AuthValues::PastedUrl { .. } => None,
    }
}

/// Saves a music service's settings from the form of values by setting name,
/// answering with its settings, or why they weren't saved.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingQueryParam`] if the `apiSource` query parameter is missing
/// * [`RouteError::RouteFailed`] if the API source is invalid
/// * [`RouteError::ParseBody`] if the form is invalid
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::BackendUnavailable`] or [`RouteError::MissingConnection`]
///   without a server
pub async fn music_api_settings_save_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let api_source = req
        .query
        .get("apiSource")
        .ok_or(RouteError::MissingQueryParam("apiSource"))?;
    let api_source =
        ApiSource::from_str(api_source).map_err(|e| RouteError::RouteFailed(e.into()))?;
    let values = req.parse_form::<BTreeMap<String, String>>()?;

    let state = convert_state(&STATE).await;
    let host = &require_ready_connection(&state)?.api_url;

    let response = CLIENT
        .post(&format!("{host}/media-api/settings"))
        .query_param("apiSource", api_source.as_ref())
        .form(&values)
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Couldn't save: {}", response.text().await?);
        log::error!("music_api_settings_save_route: {message}");
        return Ok(Content::builder()
            .with_fragment(moosicbox_app_native_ui::settings::source_settings_error(
                api_source.as_ref(),
                Some(&message),
            ))
            .build());
    }

    let music_api: ApiMediaApi = response.json().await?;

    Ok(Content::builder()
        .with_primary(
            moosicbox_app_native_ui::settings::music_api_settings_content(&music_api.into(), None),
        )
        .build())
}

/// Signs out of a music service, answering with its settings signed out.
async fn music_api_sign_out(api_source: &ApiSource) -> Result<Content, RouteError> {
    let state = convert_state(&STATE).await;
    let host = &require_ready_connection(&state)?.api_url;

    let response = CLIENT
        .delete(&format!("{host}/media-api/auth"))
        .query_param("apiSource", api_source.as_ref())
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Sign-out failed: {}", response.text().await?);
        log::error!("music_api_sign_out: {message}");
        return Ok(Content::builder()
            .with_fragment(moosicbox_app_native_ui::settings::auth_error_message(
                api_source,
                Some(&message),
            ))
            .build());
    }

    let music_api: ApiMediaApi = response.json().await?;

    Ok(Content::builder()
        .with_primary(
            moosicbox_app_native_ui::settings::music_api_settings_content(&music_api.into(), None),
        )
        .build())
}

/// Request body for search operations.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct SearchRequest {
    /// The search query string.
    pub query: String,
}

/// Errors that can occur during search operation.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    /// Invalid `api_source`
    #[error("Invalid api_source: {0}")]
    InvalidApiSource(ApiSource),
    /// Search request failed.
    #[error("Search request failed for '{url}': {message}")]
    RequestFailed {
        /// The URL that was requested.
        url: String,
        /// The error message from the failed request.
        message: String,
    },
    /// The HTTP request to the server failed.
    #[error(transparent)]
    Http(#[from] switchy::http::Error),
    /// Rendering the search results failed.
    #[error("Failed to render search results: {0:?}")]
    Render(Box<dyn std::error::Error + Send>),
}

/// The number of the latest search the user asked for.
///
/// Results arrive after the route has already answered, so a newer query
/// cannot cancel them through its request. Each source's results only render
/// while their search is still the latest one.
static LATEST_SEARCH: AtomicU64 = AtomicU64::new(0);

/// Starts a new search, superseding any whose results are still on the way.
fn begin_search() -> u64 {
    LATEST_SEARCH.fetch_add(1, Ordering::SeqCst) + 1
}

/// Whether `search` is still the latest search, so its results may render.
fn is_latest_search(search: u64) -> bool {
    LATEST_SEARCH.load(Ordering::SeqCst) == search
}

/// Handles music search across all registered API sources.
///
/// Spawns concurrent search tasks for each music API source and updates the UI
/// as results arrive. A newer search supersedes this one: results for an older
/// query that arrive late are dropped instead of covering the newer ones.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::ParseBody`] if fails to parse the search form data
///
/// # Panics
///
/// * If the API source registry lock is poisoned
pub async fn search_route(req: RouteRequest) -> Result<(), RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let request = req.parse_form::<SearchRequest>()?;
    let query = request.query.trim();
    let search = begin_search();

    let api_sources = API_SOURCES
        .read()
        .unwrap()
        .iter()
        .cloned()
        .collect::<Vec<_>>();

    if query.is_empty() {
        if let Some(renderer) = RENDERER.get() {
            let markup = moosicbox_app_native_ui::search::search_results(&api_sources, None, false);
            if let Err(e) = crate::rights::render(
                renderer.as_ref(),
                View::builder().with_fragments(markup).build(),
            )
            .await
            {
                log::error!("search_route: failed to reset search results: {e:?}");
            }
        }
        return Ok(());
    }

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    for api_source in api_sources {
        let host = host.clone();
        let query = query.to_owned();

        switchy::unsync::task::spawn(async move {
            if let Err(e) = search_api_source(search, &host, &query, &api_source).await {
                log::error!("search_route: failed to search {api_source}: {e:?}");
            }
        });
    }

    Ok(())
}

/// Searches one API source and renders its results into the search panel,
/// unless a newer search has started by the time they arrive.
///
/// # Errors
///
/// * [`SearchError::RequestFailed`] if the server returns an error response
/// * [`SearchError::InvalidApiSource`] if the response has no results for the source
/// * [`SearchError::Http`] if the HTTP request or response parsing fails
/// * [`SearchError::Render`] if rendering the results fails
async fn search_api_source(
    search: u64,
    host: &str,
    query: &str,
    api_source: &ApiSource,
) -> Result<(), SearchError> {
    let url = format!("{host}/media-api/search");
    let response = CLIENT
        .get(&url)
        .query_param("query", query)
        .query_param("apiSource", api_source.as_ref())
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        return Err(SearchError::RequestFailed { url, message });
    }

    let mut results: BTreeMap<ApiSource, ApiSearchResultsResponse> = response.json().await?;
    let results = results
        .remove(api_source)
        .ok_or_else(|| SearchError::InvalidApiSource(api_source.clone()))?;
    if !is_latest_search(search) {
        log::debug!("search_api_source: dropping {api_source} results for a superseded query");
        return Ok(());
    }
    let downloads = crate::downloads::video_downloads(host).await;
    let markup = results_content(host, api_source, &results.results, &downloads);

    let Some(renderer) = RENDERER.get() else {
        log::debug!("search_api_source: no renderer to show results");
        return Ok(());
    };

    crate::rights::render(
        renderer.as_ref(),
        View::builder().with_fragments(markup).build(),
    )
    .await
    .map_err(SearchError::Render)
}

/// How many videos one download request queues, so a long playlist's ids
/// don't make one overlong URL.
const VIDEO_DOWNLOAD_BATCH: usize = 50;

/// What the server answers a download request with: the tasks it queued
/// (none from a server too old to say).
#[derive(serde::Deserialize)]
struct QueuedDownloads {
    #[serde(default)]
    tasks: Vec<ApiDownloadTask>,
}

/// Handles downloading an album (`albumId`), a track (`trackId`), a video
/// (`videoId`), every video of a video playlist (`videoPlaylistId`), or every
/// video of a channel's tab (`channelId`, `tab` and `sort`).
///
/// It answers with a toast saying what's downloading (linking to the
/// downloads), the videos' download controls showing them queued, and
/// closes the dialog that confirmed downloading many.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingQueryParam`] if required query parameters are missing
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::RouteFailed`] if the API source, tab or sort is invalid, or
///   the download fails
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
pub async fn download(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let queued = queue_download(&req).await?;
    let mut answer = downloading_answer(&queued);
    answer.extend(crate::downloads::record_queued(&queued));
    Ok(Content::builder().with_fragments(answer).build())
}

/// Downloads what `query` names, as posting it to the [`download`] route
/// does, and shows what that route answers
/// (`moosicbox_app_native_ui::Action::Download`): its toast, and the queued
/// videos' download controls as they are by then.
///
/// # Errors
///
/// * As [`download`]'s, but for the request method
pub async fn download_query(query: &str) -> Result<(), RouteError> {
    let req = RouteRequest::from_path(
        &format!(
            "{}?{query}",
            moosicbox_app_native_ui::downloads::DOWNLOAD_URL
        ),
        hyperchad::router::RequestInfo::default(),
    );
    let queued = queue_download(&req).await?;
    crate::downloads::render(downloading_answer(&queued)).await;
    crate::downloads::show_queued(&queued).await;
    Ok(())
}

/// The toast saying `queued` are downloading, and the dialog slot (closing
/// the dialog that confirmed downloading many).
fn downloading_answer(queued: &[ApiDownloadTask]) -> Containers {
    let mut answer = moosicbox_app_native_ui::downloads::downloading_toast(queued);
    answer.extend(moosicbox_app_native_ui::dialog_slot());
    answer
}

/// Queues the downloads `req`'s query names (see [`download`]), answering
/// with the tasks queued.
async fn queue_download(req: &RouteRequest) -> Result<Vec<ApiDownloadTask>, RouteError> {
    let Some(source) = req.query.get("source") else {
        return Err(RouteError::MissingQueryParam("source"));
    };
    let source = ApiSource::from_str(source)
        .inspect_err(|e| {
            moosicbox_assert::die_or_error!("Invalid source: {e:?}");
        })
        .map_err(|e| RouteError::RouteFailed(e.into()))?;

    let album_id = req.query.get("albumId").map(String::as_str);
    let track_id = req.query.get("trackId").map(String::as_str);
    let video_id = req.query.get("videoId").map(String::as_str);
    let many = crate::videos::DownloadAll::from_request(req, &source)?;
    if album_id.is_none() && track_id.is_none() && video_id.is_none() && many.is_none() {
        return Err(RouteError::MissingQueryParam("albumId"));
    }

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    // Downloads go to the default location chosen in settings, if any
    let location_id = match STATE.get_default_download_location() {
        Some(default) => fetch_download_locations(host)
            .await?
            .into_iter()
            .find(|(_, path)| *path == default)
            .map(|(id, _)| id.to_string()),
        None => None,
    };

    let request = || {
        CLIENT
            .post(&format!("{host}/downloader/download"))
            .query_param_opt("locationId", location_id.as_deref())
            .query_param("source", source.as_ref())
    };
    let mut queued = vec![];

    if let Some(many) = many {
        let counted = many.take_video_ids().await?;
        // Comma-separated, never ranges: a video id may hold a `-`
        for batch in counted.ids.chunks(VIDEO_DOWNLOAD_BATCH) {
            let ids = batch
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let answer: QueuedDownloads =
                server_json(request().query_param("videoIds", &ids)).await?;
            queued.extend(answer.tasks);
        }
    }

    if album_id.is_some() || track_id.is_some() || video_id.is_some() {
        let answer: QueuedDownloads = server_json(
            request()
                .query_param_opt("albumId", album_id)
                .query_param_opt("trackId", track_id)
                .query_param_opt("videoId", video_id),
        )
        .await?;
        queued.extend(answer.tasks);
    }

    Ok(queued)
}

/// Handles asking to confirm downloading every video of a video playlist
/// (`videoPlaylistId`) or of a channel's tab (`channelId`, `tab` and
/// `sort`), saying how many; confirmed, it downloads them (see
/// [`download`]). While the videos are counted, the dialog says so.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `source`, or what to download, is
///   missing
/// * [`RouteError::RouteFailed`] if the API source, tab or sort is invalid,
///   or the server returns an error response
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
pub async fn confirm_download_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let Some(source) = req.query.get("source") else {
        return Err(RouteError::MissingQueryParam("source"));
    };
    let source = ApiSource::from_str(source).map_err(|e| RouteError::RouteFailed(e.into()))?;
    let many = crate::videos::DownloadAll::from_request(&req, &source)?
        .ok_or(RouteError::MissingQueryParam("videoPlaylistId"))?;

    crate::downloads::render(moosicbox_app_native_ui::downloads::counting_dialog()).await;
    let what = many.describe().await?;
    let counted = many.video_ids().await?;

    Ok(Content::builder()
        .with_fragments(moosicbox_app_native_ui::downloads::confirm_download_all(
            &what,
            counted.ids.len(),
            counted.more,
            &many.query(),
        ))
        .build())
}

/// Handles re-queueing a failed download task.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingQueryParam`] if the `taskId` query parameter is missing
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::RouteFailed`] if the server fails to re-queue the task
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
pub async fn retry_download_route(req: RouteRequest) -> Result<(), RouteError> {
    download_task_route(&req, "retry-download").await
}

/// Handles clearing the download history: deletes every finished, failed and
/// cancelled download task, and shows the emptied list.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn clear_download_history_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let state = convert_state(&STATE).await;
    let host = require_ready_connection(&state)?.api_url.clone();

    // Pages of 100 shrink as they're deleted; the bound only guards against
    // tasks that never go away
    for _ in 0..1000 {
        let tasks = fetch_download_tasks(&host, DownloadTab::History, 0, 100).await?;
        if tasks.is_empty() {
            break;
        }
        for task in tasks.iter() {
            let response = CLIENT
                .post(&format!("{host}/downloader/delete-download"))
                .query_param("taskId", &task.id.to_string())
                .for_server()
                .send()
                .await?;

            if !response.status().is_success() {
                let message = format!("Error: {} {}", response.status(), response.text().await?);
                log::error!("{message}");
                return Err(RouteError::RouteFailed(message.into()));
            }
        }
    }

    Ok(Content::builder()
        .with_fragments(moosicbox_app_native_ui::downloads::downloads_content(
            &host,
            &Page::WithTotal {
                items: vec![],
                offset: 0,
                limit: moosicbox_app_native_ui::downloads::DOWNLOADS_PAGE_SIZE,
                total: 0,
            },
            DownloadTab::History,
        ))
        .build())
}

/// Handles cancelling a waiting or running download task.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingQueryParam`] if `taskId` is missing
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn cancel_download_route(req: RouteRequest) -> Result<(), RouteError> {
    download_task_route(&req, "cancel-download").await
}

/// Posts the download task `taskId` to the downloader's `endpoint`.
async fn download_task_route(req: &RouteRequest, endpoint: &str) -> Result<(), RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let Some(task_id) = req.query.get("taskId") else {
        return Err(RouteError::MissingQueryParam("taskId"));
    };

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    let response = CLIENT
        .post(&format!("{host}/downloader/{endpoint}"))
        .query_param("taskId", task_id)
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    Ok(())
}

/// Handles adding or removing an album from the library.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST or DELETE
/// * [`RouteError::MissingQueryParam`] if required query parameters are missing
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::RouteFailed`] if the API source is invalid or operation fails
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::Parse`] if fails to create the success response view
pub async fn library_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Post | Method::Delete) {
        return Err(RouteError::UnsupportedMethod);
    }

    // Adding to the library answers with the button that removes it again
    let in_library = matches!(req.method, Method::Post);

    let Some(source) = req.query.get("source") else {
        return Err(RouteError::MissingQueryParam("source"));
    };
    let source = ApiSource::from_str(source)
        .inspect_err(|e| {
            moosicbox_assert::die_or_error!("Invalid source: {e:?}");
        })
        .map_err(|e| RouteError::RouteFailed(e.into()))?;

    let Some(album_id) = req.query.get("albumId") else {
        return Err(RouteError::MissingQueryParam("albumId"));
    };

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    let response = CLIENT
        .request(req.method, &format!("{host}/menu/album"))
        .query_param("albumId", album_id)
        .query_param("source", source.as_ref())
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    Ok(moosicbox_app_native_ui::albums::library_button(&source, album_id, in_library).into())
}

/// Handles loading the download settings section.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn settings_download_settings_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;

    download_settings(&connection.api_url).await
}

/// Handles the app settings: shows them, and with a `POST` changes the one
/// given: `closeToTray`, or `showAllAudioOutputs` (which registers this
/// computer's outputs again to match).
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the method is not GET or POST
/// * [`RouteError::MissingQueryParam`] if a POST names no setting
/// * [`RouteError::AppState`] if the setting can't be read or saved
pub async fn settings_app_route(req: RouteRequest) -> Result<Content, RouteError> {
    match req.method {
        Method::Get => {}
        Method::Post => {
            let setting = |name| req.query.get(name).map(|value| value == "true");
            if let Some(close_to_tray) = setting("closeToTray") {
                STATE.set_close_to_tray(close_to_tray).await?;
            } else if let Some(show_all) = setting("showAllAudioOutputs") {
                STATE.set_show_all_audio_outputs(show_all).await?;
            } else {
                return Err(RouteError::MissingQueryParam("closeToTray"));
            }
        }
        _ => return Err(RouteError::UnsupportedMethod),
    }

    let close_to_tray = if crate::host::has_tray() {
        Some(STATE.close_to_tray().await?)
    } else {
        None
    };
    let show_all_audio_outputs = STATE.show_all_audio_outputs().await?;
    let autoplay_related = STATE.autoplay_related().await?;

    Ok(Content::builder()
        .with_fragments(moosicbox_app_native_ui::settings::app_settings_content(
            close_to_tray,
            show_all_audio_outputs,
            autoplay_related,
        ))
        .build())
}

/// Handles the switch that plays related videos when the queue ends on a
/// video: shows it, and with a `POST` turns it `on` (`true`) or off
/// (`false`), answering with the switch in place of any on the page. Turned
/// on, it follows the current session at once.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the method is not GET or POST
/// * [`RouteError::MissingQueryParam`] if a POST says neither on nor off
/// * [`RouteError::AppState`] if the setting can't be read or saved
pub async fn autoplay_related_route(req: RouteRequest) -> Result<Content, RouteError> {
    match req.method {
        Method::Get => {}
        Method::Post => {
            let on = match req.query.get("on").map(String::as_str) {
                Some("true") => true,
                Some("false") => false,
                _ => return Err(RouteError::MissingQueryParam("on")),
            };
            STATE.set_autoplay_related(on).await?;
            if on {
                crate::autoplay::follow_current_session().await;
            }
        }
        _ => return Err(RouteError::UnsupportedMethod),
    }

    Ok(Content::builder()
        .with_fragments(
            moosicbox_app_native_ui::video_page::autoplay_related_switch(
                STATE.autoplay_related().await?,
            ),
        )
        .build())
}

/// Fetches the server's download locations as `(id, path)` pairs.
async fn fetch_download_locations(host: &str) -> Result<Vec<(u64, String)>, RouteError> {
    let response = CLIENT
        .get(&format!("{host}/downloader/download-locations"))
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    let locations: Page<ApiDownloadLocation> = response.json().await?;

    Ok(locations
        .into_items()
        .into_iter()
        .map(|x| (x.id, x.path))
        .collect())
}

/// Fetches what the server's downloads include when a request doesn't say,
/// or `None` where the server doesn't have the settings, such as an older
/// one.
async fn fetch_downloader_settings(host: &str) -> Option<ApiDownloaderSettings> {
    let response = CLIENT
        .get(&format!("{host}/downloader/settings"))
        .for_server()
        .send()
        .await
        .inspect_err(|e| log::debug!("fetch_downloader_settings: {e:?}"))
        .ok()?;

    if !response.status().is_success() {
        log::debug!("fetch_downloader_settings: {}", response.status());
        return None;
    }

    response
        .json()
        .await
        .inspect_err(|e| log::debug!("fetch_downloader_settings: invalid settings: {e:?}"))
        .ok()
}

/// Renders the download settings section from the server's download
/// locations and settings.
async fn download_settings(host: &str) -> Result<Content, RouteError> {
    let covers = fetch_downloader_settings(host).await;
    let settings = DownloadSettings {
        download_locations: fetch_download_locations(host).await?,
        default_download_location: STATE.get_default_download_location(),
        download_album_cover: covers.map(|x| x.download_album_cover),
        download_artist_cover: covers.map(|x| x.download_artist_cover),
    };

    Ok(Content::builder()
        .with_fragments(download_settings_content(
            &settings,
            crate::host::can_pick_folders(),
        ))
        .build())
}

/// Request body for download location operations.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct DownloadsDownloadLocationRequest {
    /// The download location path.
    pub location: String,
}

/// Handles adding (`POST`) or deleting (`DELETE`) a download location.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST or DELETE
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::ParseBody`] if fails to parse the form data
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
/// * [`RouteError::Parse`] if fails to create the success response view
pub async fn settings_downloads_download_location_route(
    req: RouteRequest,
) -> Result<Content, RouteError> {
    let request = req.parse_form::<DownloadsDownloadLocationRequest>()?;
    let location = &request.location;

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    let request = match req.method {
        Method::Post => CLIENT.post(&format!("{host}/downloader/download-locations")),
        Method::Delete => CLIENT.delete(&format!("{host}/downloader/download-locations")),
        _ => return Err(RouteError::UnsupportedMethod),
    };
    let response = request
        .query_param("path", location)
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    download_settings(host).await
}

/// Request body for setting the default download location.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct DownloadsDefaultDownloadLocationRequest {
    /// The default download location path.
    pub location: String,
}

/// Handles setting the default download location.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::ParseBody`] if fails to parse the form data
/// * [`RouteError::AppState`] if fails to update the default download location
/// * [`RouteError::Parse`] if fails to create the success response view
pub async fn settings_downloads_default_download_location_route(
    req: RouteRequest,
) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let request = req.parse_form::<DownloadsDefaultDownloadLocationRequest>()?;
    let location = request.location;

    STATE.set_default_download_location(location).await?;

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;

    download_settings(&connection.api_url).await
}

/// Handles changing whether downloads include covers: the server's
/// `downloadAlbumCover` or `downloadArtistCover` setting, given in the query.
/// Answers with the refreshed download settings.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingQueryParam`] if neither setting is given
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn settings_downloads_covers_route(req: RouteRequest) -> Result<Content, RouteError> {
    const SETTINGS: [&str; 2] = ["downloadAlbumCover", "downloadArtistCover"];

    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    let mut request = CLIENT.post(&format!("{host}/downloader/settings"));
    let mut given = false;
    for name in SETTINGS {
        if let Some(value) = req.query.get(name) {
            request = request.query_param(name, value);
            given = true;
        }
    }
    if !given {
        return Err(RouteError::MissingQueryParam(SETTINGS[0]));
    }

    let response = request.for_server().send().await?;
    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    download_settings(host).await
}

/// Handles loading the scan settings section.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn settings_scan_settings_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;

    scan_settings(&connection.api_url, vec![]).await
}

/// Fetches how the server scans the library, or `None` where the server
/// doesn't have the settings, such as an older one.
async fn fetch_scan_settings(host: &str) -> Option<ApiScanSettings> {
    let response = CLIENT
        .get(&format!("{host}/scan/settings"))
        .for_server()
        .send()
        .await
        .inspect_err(|e| log::debug!("fetch_scan_settings: {e:?}"))
        .ok()?;

    if !response.status().is_success() {
        log::debug!("fetch_scan_settings: {}", response.status());
        return None;
    }

    response
        .json()
        .await
        .inspect_err(|e| log::debug!("fetch_scan_settings: invalid settings: {e:?}"))
        .ok()
}

/// Fetches the first files the server's scans left out, which are none where
/// the server doesn't say, such as an older one.
async fn fetch_scan_issues(host: &str) -> ApiScanIssues {
    let response = match CLIENT
        .get(&format!("{host}/scan/issues"))
        .query_param("limit", &MAX_SCAN_ISSUES.to_string())
        .for_server()
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => {
            log::debug!("fetch_scan_issues: {}", response.status());
            return ApiScanIssues::default();
        }
        Err(e) => {
            log::debug!("fetch_scan_issues: {e:?}");
            return ApiScanIssues::default();
        }
    };

    response
        .json()
        .await
        .inspect_err(|e| log::debug!("fetch_scan_issues: invalid issues: {e:?}"))
        .unwrap_or_default()
}

/// Handles changing whether folders are scanned again when their files
/// change: the server's `autoScan` setting, given in the query. Answers with
/// the refreshed scan settings.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingQueryParam`] if `autoScan` is not given
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn settings_scan_auto_scan_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }
    let auto_scan = req
        .query
        .get("autoScan")
        .ok_or(RouteError::MissingQueryParam("autoScan"))?;

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    let response = CLIENT
        .post(&format!("{host}/scan/settings"))
        .query_param("autoScan", auto_scan)
        .for_server()
        .send()
        .await?;
    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    scan_settings(host, vec![]).await
}

/// Renders the scan settings section from the server's scan paths and
/// settings, with `fragments` to apply along with it.
async fn scan_settings(host: &str, fragments: Containers) -> Result<Content, RouteError> {
    let response = CLIENT
        .get(&format!("{host}/scan/scan-paths"))
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    let paths: Vec<ApiScanPath> = response.json().await?;
    let paths = paths.into_iter().map(|x| x.path).collect::<Vec<_>>();

    let settings = ScanSettings {
        scan_paths: paths,
        auto_scan: fetch_scan_settings(host).await.map(|x| x.auto_scan),
    };

    let issues = fetch_scan_issues(host).await;
    let markup = scan_settings_content(&settings, &issues, crate::host::can_pick_folders());

    Ok(Content::builder()
        .with_fragments(markup)
        .with_fragments(fragments)
        .build())
}

/// Form for choosing the server's tunnel server.
#[derive(Deserialize)]
pub struct TunnelServerUrlForm {
    /// The tunnel server's WebSocket URL.
    pub url: String,
}

/// Handles the tunnel settings: shows them (`GET`), turns the tunnel on or
/// off (`POST` with `enabled` in the query), or uses another tunnel server
/// (`POST` with the `url` form field). Answers with the refreshed settings,
/// saying why a change the server refused didn't happen.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET or POST
/// * [`RouteError::ParseBody`] if the form data can't be read
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn settings_tunnel_route(req: RouteRequest) -> Result<Content, RouteError> {
    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    let error = match req.method {
        Method::Get => None,
        Method::Post => {
            let request = if let Some(enabled) = req.query.get("enabled") {
                let action = if enabled == "true" {
                    "enable"
                } else {
                    "disable"
                };
                CLIENT.post(&format!("{host}/tunnel/{action}"))
            } else {
                let url = req.parse_form::<TunnelServerUrlForm>()?.url;
                CLIENT
                    .post(&format!("{host}/tunnel/server-url"))
                    .query_param("url", url.trim())
            };
            let response = request.for_server().send().await?;
            let status = response.status();
            if status.is_success() {
                None
            } else if status.as_u16() == 401 {
                // The server only takes this from apps that are signed in
                Some("Pair this app with the server first, then try again".to_string())
            } else if matches!(status.as_u16(), 400 | 502) {
                // The server says what was wrong with the tunnel server
                let body = response.json::<serde_json::Value>().await.ok();
                Some(
                    body.as_ref()
                        .and_then(|body| body.get("error"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("The server couldn't use that tunnel server")
                        .to_string(),
                )
            } else {
                let message = format!("Error: {status} {}", response.text().await?);
                log::error!("{message}");
                return Err(RouteError::RouteFailed(message.into()));
            }
        }
        _ => return Err(RouteError::UnsupportedMethod),
    };

    let tunnel = fetch_tunnel_settings(host).await;
    Ok(Content::builder()
        .with_fragments(tunnel_settings_content(tunnel.as_ref(), error.as_deref()))
        .build())
}

/// Fetches what the server's tunnel is doing, or `None` for a server
/// without a tunnel, such as one built without it or an older one.
async fn fetch_tunnel_settings(host: &str) -> Option<TunnelSettings> {
    let response = CLIENT
        .get(&format!("{host}/tunnel/status"))
        .for_server()
        .send()
        .await
        .inspect_err(|e| log::debug!("fetch_tunnel_settings: {e:?}"))
        .ok()?;

    if !response.status().is_success() {
        log::debug!("fetch_tunnel_settings: {}", response.status());
        return None;
    }

    response
        .json()
        .await
        .inspect_err(|e| log::debug!("fetch_tunnel_settings: invalid status: {e:?}"))
        .ok()
}

/// Request body for scan path operations.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ScanScanPathRequest {
    /// The scan path to add or delete.
    pub path: String,
}

/// Handles adding (`POST`) or deleting (`DELETE`) a scan path, given in the
/// `path` form field or query parameter. Adding one also turns on local
/// scanning and scans.
///
/// A very large folder is only added once it's `confirmed`: until then the
/// answer is a dialog asking whether to add it anyway, which posts it again
/// confirmed. Deleting one always asks first in the same way, saying how many
/// tracks leave the library with it.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST or DELETE
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::ParseBody`] if fails to parse the form data
/// * [`RouteError::Reqwest`] if the HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
/// * [`RouteError::Parse`] if fails to create the success response view
pub async fn settings_scan_scan_path_route(req: RouteRequest) -> Result<Content, RouteError> {
    let path = match req.query.get("path") {
        Some(path) => path.clone(),
        None => req.parse_form::<ScanScanPathRequest>()?.path,
    };
    let path = &path;
    let confirmed = req.query.contains_key("confirmed");

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    match req.method {
        Method::Post => {
            if !confirmed && let Some(warning) = large_folder_warning(host, path).await {
                return Ok(Content::builder().with_fragments(warning).build());
            }
            add_scan_path(host, path).await?;
        }
        Method::Delete => {
            if !confirmed {
                let removal = fetch_scan_path_removal(host, path).await;
                let dialog = moosicbox_app_native_ui::settings::confirm_delete_scan_path(
                    path,
                    removal.as_ref(),
                );
                return Ok(Content::builder().with_fragments(dialog).build());
            }
            let response = CLIENT
                .delete(&format!("{host}/scan/scan-paths"))
                .query_param("path", path)
                .for_server()
                .send()
                .await?;

            if !response.status().is_success() {
                let message = format!("Error: {} {}", response.status(), response.text().await?);
                log::error!("{message}");
                return Err(RouteError::RouteFailed(message.into()));
            }
        }
        _ => return Err(RouteError::UnsupportedMethod),
    }

    // Confirming happens in a dialog, which closes as the list updates
    let close_dialog = if confirmed {
        moosicbox_app_native_ui::dialog_slot()
    } else {
        vec![]
    };
    scan_settings(host, close_dialog).await
}

/// Fetches what deleting the scan path at `path` does to the library, or
/// `None` when the server doesn't say, such as an older one.
async fn fetch_scan_path_removal(host: &str, path: &str) -> Option<ApiScanPathRemoval> {
    let response = CLIENT
        .get(&format!("{host}/scan/scan-path-removal"))
        .query_param("path", path)
        .for_server()
        .send()
        .await
        .inspect_err(|e| log::debug!("fetch_scan_path_removal: {path}: {e:?}"))
        .ok()?;

    if !response.status().is_success() {
        log::debug!("fetch_scan_path_removal: {path}: {}", response.status());
        return None;
    }

    response
        .json()
        .await
        .inspect_err(|e| log::debug!("fetch_scan_path_removal: invalid for {path}: {e:?}"))
        .ok()
}

/// Counts the folder at `path` on the server, answering a dialog asking
/// whether to add it anyway when it's very large. A server that can't count
/// it, such as an older one, gives no warning.
async fn large_folder_warning(host: &str, path: &str) -> Option<Containers> {
    let response = CLIENT
        .get(&format!("{host}/scan/scan-path-estimate"))
        .query_param("path", path)
        .for_server()
        .send()
        .await
        .inspect_err(|e| log::debug!("large_folder_warning: couldn't count {path}: {e:?}"))
        .ok()?;

    if !response.status().is_success() {
        log::debug!(
            "large_folder_warning: couldn't count {path}: {}",
            response.status()
        );
        return None;
    }

    let estimate: ApiScanPathEstimate = response
        .json()
        .await
        .inspect_err(|e| log::debug!("large_folder_warning: invalid count for {path}: {e:?}"))
        .ok()?;

    estimate
        .is_large()
        .then(|| moosicbox_app_native_ui::settings::confirm_large_scan_path(path, &estimate))
}

/// Adds a music folder: turns on local scanning, adds the folder, and scans.
///
/// # Errors
///
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
async fn add_scan_path(host: &str, path: &str) -> Result<(), RouteError> {
    let requests = [
        CLIENT
            .post(&format!("{host}/scan/scan-origins"))
            .query_param("origin", "LOCAL"),
        CLIENT
            .post(&format!("{host}/scan/scan-paths"))
            .query_param("path", path),
        CLIENT
            .post(&format!("{host}/scan/start-scan"))
            .query_param("origins", "LOCAL"),
    ];

    for request in requests {
        let response = request.for_server().send().await?;

        if !response.status().is_success() {
            let message = format!("Error: {} {}", response.status(), response.text().await?);
            log::error!("{message}");
            return Err(RouteError::RouteFailed(message.into()));
        }
    }

    Ok(())
}

/// Handles choosing a music folder with the system folder picker, then adding
/// it like a typed-in one. Answers with the refreshed scan settings.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn settings_scan_pick_folder_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    if let Some(path) = pick_folder("Choose a music folder").await {
        if let Some(warning) = large_folder_warning(host, &path).await {
            return Ok(Content::builder().with_fragments(warning).build());
        }
        add_scan_path(host, &path).await?;
    }

    scan_settings(host, vec![]).await
}

/// Handles choosing a download location with the system folder picker.
/// Answers with the refreshed download settings.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn settings_downloads_pick_location_route(
    req: RouteRequest,
) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    if let Some(path) = pick_folder("Choose a download location").await {
        let response = CLIENT
            .post(&format!("{host}/downloader/download-locations"))
            .query_param("path", &path)
            .for_server()
            .send()
            .await?;

        if !response.status().is_success() {
            let message = format!("Error: {} {}", response.status(), response.text().await?);
            log::error!("{message}");
            return Err(RouteError::RouteFailed(message.into()));
        }
    }

    download_settings(host).await
}

/// Asks the host to show its folder picker, if it has one.
async fn pick_folder(title: &str) -> Option<String> {
    match crate::host::host() {
        Some(host) => host.pick_folder(title).await,
        None => None,
    }
}
