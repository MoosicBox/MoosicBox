//! Music library management functionality for `MoosicBox`.
//!
//! This crate provides core functionality for managing music libraries including:
//!
//! * Accessing and querying artists, albums, and tracks
//! * Managing favorite items (artists, albums, tracks)
//! * Searching library content
//! * Filtering and sorting library items
//! * Caching library data for performance
//! * Database operations for library metadata
//!
//! The library supports both local music collections and integration with external
//! music API sources.
//!
//! # Main Entry Points
//!
//! * [`favorite_artists`], [`favorite_albums`], [`favorite_tracks`] - Retrieve favorite items
//! * [`artist`], [`album`], [`track`] - Get individual items by ID
//! * [`artist_albums`], [`album_tracks`] - Get related items
//! * [`search`] - Search library content
//! * [`reindex_global_search_index`] - Rebuild search index
//! * [`clear_library`] - Delete everything in the library
//!
//! # Examples
//!
//! ```rust,no_run
//! # use moosicbox_library::{favorite_albums, album_tracks};
//! # use moosicbox_music_api_models::AlbumsRequest;
//! # use moosicbox_music_models::id::Id;
//! # use switchy_database::profiles::LibraryDatabase;
//! # async fn example(db: &LibraryDatabase) -> Result<(), Box<dyn std::error::Error>> {
//! // Get favorite albums
//! let albums = favorite_albums(db, &AlbumsRequest::default()).await?;
//!
//! // Get tracks for a specific album
//! let tracks = album_tracks(db, &Id::Number(123), None, None).await?;
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use models::{LibraryAlbum, LibraryArtist, LibraryTrack};

use async_recursion::async_recursion;
use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_library_models::LibraryAlbumType;
use moosicbox_menu_models::AlbumVersion;
use moosicbox_music_api_models::{
    AlbumFilters, AlbumOrder, AlbumOrderDirection, AlbumsRequest, ArtistOrder,
    ArtistOrderDirection, MediaStreamSource, TrackOrder, TrackOrderDirection,
    search::api::ApiSearchResultsResponse,
};
use moosicbox_music_models::{
    Album, AlbumSort, ApiSource, Artist, AudioFormat, Track, TrackApiSource, id::Id,
};
use moosicbox_paging::{Page, PagingRequest, PagingResponse, PagingResult};
use moosicbox_search::{
    PopulateIndexError, RecreateIndexError, SearchIndexError, data::AsDataValues as _,
    populate_global_search_index,
};
use serde::{Deserialize, Serialize};
use strum_macros::{AsRefStr, EnumString};
use switchy_async::sync::Mutex;
use switchy_database::{DatabaseError, profiles::LibraryDatabase};
use thiserror::Error;

#[cfg(feature = "api")]
/// HTTP API endpoints for library operations.
pub mod api;

/// Caching functionality for library data.
pub mod cache;
/// Database operations for library metadata.
pub mod db;

pub mod video;

/// Library data models re-exported from `moosicbox_library_models`.
pub mod models {
    pub use moosicbox_library_models::*;
}

/// Sort order for artist listings.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum LibraryArtistOrder {
    /// Sort by date added.
    Date,
}

/// Sort direction for artist listings.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum LibraryArtistOrderDirection {
    /// Ascending order.
    Asc,
    /// Descending order.
    Desc,
}

/// Errors that can occur when retrieving favorite artists.
#[derive(Debug, Error)]
pub enum LibraryFavoriteArtistsError {
    /// No user ID is available for the request.
    #[error("No user ID available")]
    NoUserIdAvailable,
    /// The request failed with an error message.
    #[error("Request failed: {0:?}")]
    RequestFailed(String),
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// How many rows a page from `offset` of at most `limit` items reaches.
const fn rows_through(offset: u32, limit: u32) -> usize {
    (offset as usize).saturating_add(limit as usize)
}

/// Retrieves a paginated list of favorite artists from the library, lowest
/// ID first.
///
/// The database counts the artists and reads only as many as the page
/// reaches. Without a limit, the page holds every artist from `offset` on.
/// Hidden artists are listed when `hidden` keeps them.
///
/// # Errors
///
/// * If there was a database error
#[allow(clippy::too_many_arguments)]
#[async_recursion]
#[must_use = "the artist query must be awaited to retrieve its results"]
pub async fn favorite_artists(
    db: &LibraryDatabase,
    offset: Option<u32>,
    limit: Option<u32>,
    #[allow(clippy::used_underscore_binding)] _order: Option<LibraryArtistOrder>,
    #[allow(clippy::used_underscore_binding)] _order_direction: Option<LibraryArtistOrderDirection>,
    hidden: db::Hidden,
) -> PagingResult<LibraryArtist, LibraryFavoriteArtistsError> {
    let offset = offset.unwrap_or(0);
    let total = u32::try_from(db::count_artists(db, hidden).await?).unwrap_or(u32::MAX);
    let items = db::get_first_artists(db, hidden, limit.map(|limit| rows_through(offset, limit)))
        .await?
        .into_iter()
        .skip(offset as usize)
        .collect::<Vec<_>>();
    let limit = limit.unwrap_or(total);
    log::trace!("Received favorite artists response: {items:?}");

    let db = db.to_owned();

    Ok(PagingResponse {
        page: Page::WithTotal {
            items,
            offset,
            limit,
            total,
        },
        fetch: Arc::new(Mutex::new(Box::new(move |offset, limit| {
            let db = db.clone();

            Box::pin(async move {
                favorite_artists(
                    &db,
                    Some(offset),
                    Some(limit),
                    _order,
                    _order_direction,
                    hidden,
                )
                .await
            })
        }))),
    })
}

/// Errors that can occur when adding a favorite artist.
#[derive(Debug, Error)]
pub enum LibraryAddFavoriteArtistError {
    /// No user ID is available for the request.
    #[error("No user ID available")]
    NoUserIdAvailable,
    /// The request failed with an error message.
    #[error("Request failed: {0:?}")]
    RequestFailed(String),
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// Adds an artist to the user's favorites.
///
/// # Errors
///
/// * If no user id is available for the request
/// * If the request failed
/// * If there was a database error
#[allow(clippy::too_many_arguments)]
pub const fn add_favorite_artist(
    _db: &LibraryDatabase,
    _artist_id: &Id,
) -> Result<(), LibraryAddFavoriteArtistError> {
    Ok(())
}

/// Errors that can occur when removing a favorite artist.
#[derive(Debug, Error)]
pub enum LibraryRemoveFavoriteArtistError {
    /// No user ID is available for the request.
    #[error("No user ID available")]
    NoUserIdAvailable,
    /// The request failed with an error message.
    #[error("Request failed: {0:?}")]
    RequestFailed(String),
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// Removes an artist from the user's favorites.
///
/// # Errors
///
/// * If no user id is available for the request
/// * If the request failed
/// * If there was a database error
#[allow(clippy::too_many_arguments)]
pub const fn remove_favorite_artist(
    _db: &LibraryDatabase,
    _artist_id: &Id,
) -> Result<(), LibraryRemoveFavoriteArtistError> {
    Ok(())
}

/// Sort order for album listings.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum LibraryAlbumOrder {
    /// Sort by date added.
    Date,
}

/// Sort direction for album listings.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum LibraryAlbumOrderDirection {
    /// Ascending order.
    Asc,
    /// Descending order.
    Desc,
}

/// Filters albums based on the provided request criteria.
///
/// Returns an iterator over albums that match the filters specified in the request,
/// including artist ID, album type, name, and search terms.
///
/// # Examples
///
/// ```rust
/// use moosicbox_library::{filter_albums, models::LibraryAlbum};
/// use moosicbox_music_api_models::AlbumsRequest;
///
/// let albums: Vec<LibraryAlbum> = Vec::new();
/// let request = AlbumsRequest::default();
/// let filtered = filter_albums(&albums, &request).collect::<Vec<_>>();
/// assert!(filtered.is_empty());
/// ```
pub fn filter_albums<'a>(
    albums: &'a [LibraryAlbum],
    request: &'a AlbumsRequest,
) -> impl Iterator<Item = &'a LibraryAlbum> {
    let albums = albums.iter().filter(|album| {
        request.filters.as_ref().is_none_or(|x| {
            x.artist_id
                .as_ref()
                .is_none_or(|id| &Id::Number(album.artist_id) == id)
        })
    });

    let albums = albums.filter(|album| {
        request.filters.as_ref().is_none_or(|x| {
            x.artist_api_id.as_ref().is_none_or(|id| {
                album
                    .artist_sources
                    .iter()
                    .filter(|x| x.source == id.source)
                    .map(|x| &x.id)
                    .any(|x| x == &id.id)
            })
        })
    });

    albums
        .filter(|album| {
            request.sources.as_ref().is_none_or(|s| {
                s.iter().any(|source| {
                    album
                        .versions
                        .iter()
                        .any(|v| v.source == source.clone().into())
                })
            })
        })
        .filter(|album| {
            request.filters.as_ref().is_none_or(|x| {
                x.album_type
                    .map(Into::into)
                    .is_none_or(|t| album.album_type == t)
            })
        })
        .filter(|album| {
            request.filters.as_ref().is_none_or(|x| {
                x.name
                    .as_ref()
                    .is_none_or(|s| album.title.to_lowercase().contains(s))
            })
        })
        .filter(|album| {
            request.filters.as_ref().is_none_or(|x| {
                x.artist
                    .as_ref()
                    .is_none_or(|s| album.artist.to_lowercase().contains(s))
            })
        })
        .filter(|album| {
            request.filters.as_ref().is_none_or(|x| {
                x.search.as_ref().is_none_or(|s| {
                    album.title.to_lowercase().contains(s)
                        || album.artist.to_lowercase().contains(s)
                })
            })
        })
}

/// Compares when two albums were released, by the text of their dates.
///
/// Dashes don't count, so that `20030512` is before `2003-12-31`.
fn compare_release_dates(a: &LibraryAlbum, b: &LibraryAlbum) -> Ordering {
    let date = |album: &'_ LibraryAlbum| album.date_released.as_ref().map(|x| x.replace('-', ""));
    date(a).cmp(&date(b))
}

/// Sorts albums based on the provided request criteria.
#[must_use]
pub fn sort_albums<'a>(
    mut albums: Vec<&'a LibraryAlbum>,
    request: &'a AlbumsRequest,
) -> Vec<&'a LibraryAlbum> {
    match request.sort {
        Some(AlbumSort::ArtistAsc) => albums.sort_by(|a, b| a.artist.cmp(&b.artist)),
        Some(AlbumSort::NameAsc) => albums.sort_by(|a, b| a.title.cmp(&b.title)),
        Some(AlbumSort::ArtistDesc) => albums.sort_by(|a, b| b.artist.cmp(&a.artist)),
        Some(AlbumSort::NameDesc) => albums.sort_by(|a, b| b.title.cmp(&a.title)),
        _ => (),
    }
    match request.sort {
        Some(AlbumSort::ArtistAsc) => {
            albums.sort_by_key(|a| a.artist.to_lowercase());
        }
        Some(AlbumSort::NameAsc) => {
            albums.sort_by_key(|a| a.title.to_lowercase());
        }
        Some(AlbumSort::ArtistDesc) => {
            albums.sort_by_key(|b| std::cmp::Reverse(b.artist.to_lowercase()));
        }
        Some(AlbumSort::NameDesc) => {
            albums.sort_by_key(|b| std::cmp::Reverse(b.title.to_lowercase()));
        }
        Some(AlbumSort::ReleaseDateAsc) => albums.sort_by(|a, b| {
            a.date_released
                .is_none()
                .cmp(&b.date_released.is_none())
                .then_with(|| compare_release_dates(a, b))
        }),
        Some(AlbumSort::ReleaseDateDesc) => albums.sort_by(|a, b| {
            a.date_released
                .is_none()
                .cmp(&b.date_released.is_none())
                .then_with(|| compare_release_dates(b, a))
        }),
        Some(AlbumSort::DateAddedAsc) => albums.sort_by(|a, b| a.date_added.cmp(&b.date_added)),
        Some(AlbumSort::DateAddedDesc) => albums.sort_by(|b, a| a.date_added.cmp(&b.date_added)),
        None => (),
    }

    albums
}

/// Errors that can occur when retrieving favorite albums.
#[derive(Debug, Error)]
pub enum LibraryFavoriteAlbumsError {
    /// No user ID is available for the request.
    #[error("No user ID available")]
    NoUserIdAvailable,
    /// The request failed with an error message.
    #[error("Request failed: {0:?}")]
    RequestFailed(String),
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// The order the database sorts `request`'s albums in, when it can also filter
/// them all by itself.
///
/// Name, artist and search filters and the name, artist and release date orders
/// compare text the way [`filter_albums`] and [`sort_albums`] do, which SQL
/// can't match exactly across databases, so those are left to them.
fn database_order(request: &AlbumsRequest) -> Option<db::AlbumsOrder> {
    if let Some(AlbumFilters {
        name,
        artist,
        search,
        album_type,
        artist_id,
        artist_api_id,
    }) = &request.filters
    {
        let artist_id_in_database = artist_id
            .as_ref()
            .is_none_or(|id| matches!(id, Id::Number(_)));

        if name.is_some()
            || artist.is_some()
            || search.is_some()
            || album_type.is_some()
            || artist_api_id.is_some()
            || !artist_id_in_database
        {
            return None;
        }
    }

    match request.sort {
        None => Some(db::AlbumsOrder::Newest),
        Some(AlbumSort::DateAddedAsc) => Some(db::AlbumsOrder::DateAddedAsc),
        Some(AlbumSort::DateAddedDesc) => Some(db::AlbumsOrder::DateAddedDesc),
        Some(
            AlbumSort::ArtistAsc
            | AlbumSort::ArtistDesc
            | AlbumSort::NameAsc
            | AlbumSort::NameDesc
            | AlbumSort::ReleaseDateAsc
            | AlbumSort::ReleaseDateDesc,
        ) => None,
    }
}

/// Finds the IDs of the albums on the page `request` asks for, in order, and
/// how many albums match it in all.
///
/// The database always filters by artist and source. When it can also do the
/// rest (see [`database_order`]) it sorts, counts and reads only as many IDs as
/// the page reaches. Otherwise [`filter_albums`] and [`sort_albums`] run over
/// one summary row per album, which skips the per-track rows the full albums
/// need; only the albums on the page are loaded in full.
async fn album_page_ids(
    db: &LibraryDatabase,
    request: &AlbumsRequest,
) -> Result<(Vec<u64>, u32), DatabaseFetchError> {
    let sources = request.sources.as_ref().map(|sources| {
        sources
            .iter()
            .cloned()
            .map(TrackApiSource::from)
            .collect::<Vec<_>>()
    });
    // An artist's albums show on their page even when the artist is hidden
    let for_artist = request
        .filters
        .as_ref()
        .is_some_and(|x| x.artist_id.is_some() || x.artist_api_id.is_some());
    let filter = db::AlbumsFilter {
        artist_id: match request.filters.as_ref().and_then(|x| x.artist_id.as_ref()) {
            Some(Id::Number(id)) => Some(*id),
            _ => None,
        },
        sources: sources.as_deref(),
        hidden: if request.include_hidden {
            db::Hidden::Include
        } else if for_artist {
            db::Hidden::ExcludeOwn
        } else {
            db::Hidden::Exclude
        },
    };
    let offset = request.page.as_ref().map_or(0, |x| x.offset as usize);
    let limit = request.page.as_ref().map(|x| x.limit as usize);

    if let Some(order) = database_order(request) {
        let total = db::count_albums(db, &filter).await?;
        let ids = db::get_album_ids(
            db,
            &filter,
            order,
            limit.map(|limit| offset.saturating_add(limit)),
        )
        .await?;

        return Ok((
            ids.into_iter().skip(offset).collect(),
            u32::try_from(total).unwrap_or(u32::MAX),
        ));
    }

    let summaries = db::get_album_summaries(db, &filter, db::AlbumsOrder::Newest).await?;
    // The database already kept the albums with a version from the requested
    // sources, and summaries carry no versions to check again.
    let rest = AlbumsRequest {
        sources: None,
        ..request.clone()
    };
    let albums = sort_albums(filter_albums(&summaries, &rest).collect(), &rest);
    let total = u32::try_from(albums.len()).unwrap_or(u32::MAX);
    let ids = albums
        .into_iter()
        .skip(offset)
        .take(limit.unwrap_or(usize::MAX))
        .map(|album| album.id)
        .collect();

    Ok((ids, total))
}

/// Retrieves a paginated list of favorite albums from the library with filtering and sorting.
///
/// # Errors
///
/// * If there was a database error
#[allow(clippy::too_many_arguments)]
#[async_recursion]
#[must_use = "the album query must be awaited to retrieve its results"]
pub async fn favorite_albums(
    db: &LibraryDatabase,
    request: &AlbumsRequest,
) -> PagingResult<LibraryAlbum, LibraryFavoriteAlbumsError> {
    let (ids, total) = album_page_ids(db, request).await?;
    let items = db::get_albums_by_ids(db, &ids).await?;

    let offset = request.page.as_ref().map_or(0, |x| x.offset);
    let limit = request.page.as_ref().map_or(total, |x| x.limit);

    log::trace!("Received favorite albums response: {items:?}");

    let db = db.to_owned();
    let request = request.clone();

    Ok(PagingResponse {
        page: Page::WithTotal {
            items,
            offset,
            limit,
            total,
        },
        fetch: Arc::new(Mutex::new(Box::new(move |offset, limit| {
            let db = db.clone();
            let mut request = request.clone();

            request.page = Some(PagingRequest { offset, limit });

            Box::pin(async move { favorite_albums(&db, &request).await })
        }))),
    })
}

/// Errors that can occur when adding a favorite album.
#[derive(Debug, Error)]
pub enum LibraryAddFavoriteAlbumError {
    /// No user ID is available for the request.
    #[error("No user ID available")]
    NoUserIdAvailable,
    /// The request failed with an error message.
    #[error("Request failed: {0:?}")]
    RequestFailed(String),
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// Adds an album to the user's favorites.
///
/// # Errors
///
/// * If no user id is available for the request
/// * If the request failed
/// * If there was a database error
#[allow(clippy::too_many_arguments)]
pub const fn add_favorite_album(
    _db: &LibraryDatabase,
    _album_id: &Id,
) -> Result<(), LibraryAddFavoriteAlbumError> {
    Ok(())
}

/// Errors that can occur when removing a favorite album.
#[derive(Debug, Error)]
pub enum LibraryRemoveFavoriteAlbumError {
    /// No user ID is available for the request.
    #[error("No user ID available")]
    NoUserIdAvailable,
    /// The request failed with an error message.
    #[error("Request failed: {0:?}")]
    RequestFailed(String),
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// Removes an album from the user's favorites.
///
/// # Errors
///
/// * If no user id is available for the request
/// * If the request failed
/// * If there was a database error
#[allow(clippy::too_many_arguments)]
pub const fn remove_favorite_album(
    _db: &LibraryDatabase,
    _album_id: &Id,
) -> Result<(), LibraryRemoveFavoriteAlbumError> {
    Ok(())
}

/// Sort order for track listings.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum LibraryTrackOrder {
    /// Sort by date added.
    Date,
}

/// Sort direction for track listings.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum LibraryTrackOrderDirection {
    /// Ascending order.
    Asc,
    /// Descending order.
    Desc,
}

/// Errors that can occur when retrieving favorite tracks.
#[derive(Debug, Error)]
pub enum LibraryFavoriteTracksError {
    /// No user ID is available for the request.
    #[error("No user ID available")]
    NoUserIdAvailable,
    /// The request failed with an error message.
    #[error("Request failed: {0:?}")]
    RequestFailed(String),
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// Retrieves a paginated list of favorite tracks from the library, or of the
/// tracks with `track_ids`, lowest ID first.
///
/// The database counts the tracks and reads only as many as the page
/// reaches. Without a limit, the page holds every track from `offset` on.
/// Tracks asked for by ID come back whether they're hidden or not; without
/// IDs, hidden tracks are listed when `hidden` keeps them.
///
/// # Errors
///
/// * If there was a database error
#[allow(clippy::too_many_arguments)]
#[async_recursion]
#[must_use = "the track query must be awaited to retrieve its results"]
pub async fn favorite_tracks(
    db: &LibraryDatabase,
    track_ids: Option<&[Id]>,
    offset: Option<u32>,
    limit: Option<u32>,
    #[allow(clippy::used_underscore_binding)] _order: Option<LibraryTrackOrder>,
    #[allow(clippy::used_underscore_binding)] _order_direction: Option<LibraryTrackOrderDirection>,
    hidden: db::Hidden,
) -> PagingResult<LibraryTrack, LibraryFavoriteTracksError> {
    let offset = offset.unwrap_or(0);
    let total = u32::try_from(db::count_tracks(db, track_ids, hidden).await?).unwrap_or(u32::MAX);
    let items = db::get_first_tracks(
        db,
        track_ids,
        hidden,
        limit.map(|limit| rows_through(offset, limit)),
    )
    .await?
    .into_iter()
    .skip(offset as usize)
    .collect::<Vec<_>>();
    let limit = limit.unwrap_or(total);
    log::trace!("Received favorite tracks response: {items:?}");

    Ok(PagingResponse {
        page: Page::WithTotal {
            items,
            offset,
            limit,
            total,
        },
        fetch: Arc::new(Mutex::new(Box::new({
            let db = db.to_owned();
            let track_ids = track_ids.map(<[Id]>::to_vec);

            move |offset, limit| {
                let db = db.clone();
                let track_ids = track_ids.clone();

                Box::pin(async move {
                    favorite_tracks(
                        &db,
                        track_ids.as_deref(),
                        Some(offset),
                        Some(limit),
                        _order,
                        _order_direction,
                        hidden,
                    )
                    .await
                })
            }
        }))),
    })
}

/// Errors that can occur when adding a favorite track.
#[derive(Debug, Error)]
pub enum LibraryAddFavoriteTrackError {
    /// No user ID is available for the request.
    #[error("No user ID available")]
    NoUserIdAvailable,
    /// The request failed with an error message.
    #[error("Request failed: {0:?}")]
    RequestFailed(String),
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// Adds a track to the user's favorites.
///
/// # Errors
///
/// * If no user id is available for the request
/// * If the request failed
/// * If there was a database error
#[allow(clippy::too_many_arguments)]
pub const fn add_favorite_track(
    _db: &LibraryDatabase,
    _track_id: &Id,
) -> Result<(), LibraryAddFavoriteTrackError> {
    Ok(())
}

/// Errors that can occur when removing a favorite track.
#[derive(Debug, Error)]
pub enum LibraryRemoveFavoriteTrackError {
    /// No user ID is available for the request.
    #[error("No user ID available")]
    NoUserIdAvailable,
    /// The request failed with an error message.
    #[error("Request failed: {0:?}")]
    RequestFailed(String),
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// Removes a track from the user's favorites.
///
/// # Errors
///
/// * If no user id is available for the request
/// * If the request failed
/// * If there was a database error
#[allow(clippy::too_many_arguments)]
pub const fn remove_favorite_track(
    _db: &LibraryDatabase,
    _track_id: &Id,
) -> Result<(), LibraryRemoveFavoriteTrackError> {
    Ok(())
}

/// Errors that can occur when retrieving albums for an artist.
#[derive(Debug, Error)]
pub enum LibraryArtistAlbumsError {
    /// The request failed with an error message.
    #[error("Request failed: {0:?}")]
    RequestFailed(String),
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// Retrieves a paginated list of albums for a specific artist, highest ID
/// first.
///
/// The database counts the albums and reads only as many as the page
/// reaches. Without a limit, the page holds every album from `offset` on.
///
/// # Errors
///
/// * If there was a database error
#[allow(clippy::too_many_arguments)]
#[async_recursion]
#[must_use = "the album query must be awaited to retrieve its results"]
pub async fn artist_albums(
    db: &LibraryDatabase,
    artist_id: &Id,
    offset: Option<u32>,
    limit: Option<u32>,
    album_type: Option<LibraryAlbumType>,
) -> PagingResult<LibraryAlbum, LibraryArtistAlbumsError> {
    let offset = offset.unwrap_or(0);

    // Library albums don't store a type, so every one of them reads as the
    // default type and no album has any other
    let (items, total) = if album_type.is_some_and(|x| x != LibraryAlbumType::default()) {
        (vec![], 0)
    } else {
        let total =
            u32::try_from(db::count_artist_albums(db, artist_id).await?).unwrap_or(u32::MAX);
        let items = db::get_first_artist_albums(
            db,
            artist_id,
            limit.map(|limit| rows_through(offset, limit)),
        )
        .await?
        .into_iter()
        .skip(offset as usize)
        .collect::<Vec<_>>();
        (items, total)
    };
    let limit = limit.unwrap_or(total);
    log::trace!("Received artist albums response: {items:?}");

    let db = db.to_owned();
    let artist_id = artist_id.clone();

    Ok(PagingResponse {
        page: Page::WithTotal {
            items,
            offset,
            limit,
            total,
        },
        fetch: Arc::new(Mutex::new(Box::new(move |offset, limit| {
            let db = db.clone();
            let artist_id = artist_id.clone();

            Box::pin(async move {
                artist_albums(&db, &artist_id, Some(offset), Some(limit), album_type).await
            })
        }))),
    })
}

/// Errors that can occur when retrieving tracks for an album.
#[derive(Debug, Error)]
pub enum LibraryAlbumTracksError {
    /// The request failed with an error message.
    #[error("Request failed: {0:?}")]
    RequestFailed(String),
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// Retrieves a paginated list of tracks for a specific album, by track
/// number.
///
/// The database counts the tracks and reads only as many as the page
/// reaches. Without a limit, the page holds every track from `offset` on.
///
/// # Errors
///
/// * If there was a database error
#[allow(clippy::too_many_arguments)]
#[async_recursion]
#[must_use = "the track query must be awaited to retrieve its results"]
pub async fn album_tracks(
    db: &LibraryDatabase,
    album_id: &Id,
    offset: Option<u32>,
    limit: Option<u32>,
) -> PagingResult<LibraryTrack, LibraryAlbumTracksError> {
    let offset = offset.unwrap_or(0);
    let total = u32::try_from(db::count_album_tracks(db, album_id).await?).unwrap_or(u32::MAX);
    let items =
        db::get_first_album_tracks(db, album_id, limit.map(|limit| rows_through(offset, limit)))
            .await?
            .into_iter()
            .skip(offset as usize)
            .collect::<Vec<_>>();
    let limit = limit.unwrap_or(total);
    log::trace!("Received album tracks response: {items:?}");

    let db = db.to_owned();
    let album_id = album_id.clone();

    Ok(PagingResponse {
        page: Page::WithTotal {
            items,
            offset,
            limit,
            total,
        },
        fetch: Arc::new(Mutex::new(Box::new(move |offset, limit| {
            let db = db.clone();
            let album_id = album_id.clone();

            Box::pin(async move { album_tracks(&db, &album_id, Some(offset), Some(limit)).await })
        }))),
    })
}

/// Errors that can occur when retrieving an album.
#[derive(Debug, Error)]
pub enum LibraryAlbumError {
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// Retrieves album information by ID from a specific API source.
///
/// # Errors
///
/// * If there was a database error
pub async fn album_from_source(
    db: &LibraryDatabase,
    album_id: &Id,
    source: &ApiSource,
) -> Result<Option<LibraryAlbum>, LibraryAlbumError> {
    Ok(db::get_album(db, source, album_id).await?)
}

/// Retrieves album information by ID from the library.
///
/// # Errors
///
/// * If there was a database error
pub async fn album(
    db: &LibraryDatabase,
    album_id: &Id,
) -> Result<Option<LibraryAlbum>, LibraryAlbumError> {
    Ok(db::get_album(db, ApiSource::library_ref(), album_id).await?)
}

/// Sorts album versions by audio quality metrics.
///
/// Versions are ordered by source first, then by bit depth (highest first),
/// then by sample rate (highest first). The sort is stable, so versions that
/// tie keep the order they came in.
pub fn sort_album_versions(versions: &mut [AlbumVersion]) {
    versions.sort_by(|a, b| {
        b.sample_rate
            .unwrap_or_default()
            .cmp(&a.sample_rate.unwrap_or_default())
    });
    versions.sort_by(|a, b| {
        b.bit_depth
            .unwrap_or_default()
            .cmp(&a.bit_depth.unwrap_or_default())
    });
    versions.sort_by(|a, b| a.source.cmp(&b.source));
}

/// Retrieves the versions of an album: the separate copies of it the library
/// holds, from each source.
///
/// See [`group_album_versions`] for how the album's tracks are split into
/// versions.
///
/// # Errors
///
/// * If there was a database error
///
/// # Examples
///
/// ```rust,no_run
/// # use moosicbox_library::album_versions;
/// # use moosicbox_music_models::id::Id;
/// # use switchy_database::profiles::LibraryDatabase;
/// # async fn example(db: &LibraryDatabase) -> Result<(), Box<dyn std::error::Error>> {
/// let versions = album_versions(db, &Id::Number(42)).await?;
/// assert!(!versions.is_empty());
/// # Ok(())
/// # }
/// ```
pub async fn album_versions(
    db: &LibraryDatabase,
    album_id: &Id,
) -> Result<Vec<AlbumVersion>, LibraryAlbumTracksError> {
    log::trace!("album_versions: album_id={album_id}");

    let tracks = album_tracks(db, album_id, None, None)
        .await?
        .with_rest_of_items_in_batches()
        .await?;
    log::trace!("Got {} album id={album_id} tracks", tracks.len());

    Ok(group_album_versions(tracks))
}

/// Splits an album's tracks into versions.
///
/// A version is one copy of the album. Tracks are only split into separate
/// versions when the album holds the same track more than once, so an album
/// whose tracks come in different qualities (some 16-bit/44.1 kHz, some
/// 24-bit/96 kHz, or a mix of formats) stays a single version with all of its
/// tracks, wherever its files live.
///
/// The rules:
///
/// * Tracks from different sources (local files, each streaming service) are
///   always separate versions.
/// * Within a source, tracks with the same number and title (ignoring case)
///   are copies of one track.
/// * The tracks of one folder stay together. When a folder holds several
///   copies of a track, its best copies (by bit depth, then sample rate) go
///   together, then its next best copies, and so on.
/// * Those groups of tracks are then combined into as few versions as
///   possible: a group joins the first version that doesn't already have any
///   of its tracks. So disc folders, or tracks in mixed qualities, make one
///   version, while a full hi-res copy of an album next to the standard one
///   makes two versions with the full track list each.
/// * A version reports the quality of its lowest quality track, so the
///   quality it shows is one every track in it reaches.
///
/// Versions come back sorted with [`sort_album_versions`], so the best
/// quality version comes first, and that's the one played when an album is
/// played without picking a version. Each version keeps its tracks in the
/// order they were given, except when its track numbers repeat (disc folders
/// that each start at track 1): then its tracks go folder by folder, so disc 1
/// plays before disc 2. Rows for the same track id (one per stored size of its
/// format) are kept once.
#[must_use]
pub fn group_album_versions(tracks: Vec<LibraryTrack>) -> Vec<AlbumVersion> {
    struct Version<'a> {
        source: &'a TrackApiSource,
        slots: BTreeSet<(u32, String)>,
        tracks: Vec<usize>,
    }

    fn quality(track: &LibraryTrack) -> (u8, u32) {
        (
            track.bit_depth.unwrap_or_default(),
            track.sample_rate.unwrap_or_default(),
        )
    }

    let mut seen = BTreeSet::new();
    let tracks = tracks
        .into_iter()
        .filter(|track| seen.insert(track.id))
        .collect::<Vec<_>>();
    let slot = |track: &LibraryTrack| (track.number, track.title.trim().to_lowercase());

    // The copies of each track in each folder, as indices into `tracks`
    let mut copies: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    for (index, track) in tracks.iter().enumerate() {
        copies
            .entry((&track.source, track.directory(), slot(track)))
            .or_default()
            .push(index);
    }

    // The folders' tracks, split into their best copies, next best copies...
    let mut groups: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    for ((source, directory, _), mut indices) in copies {
        indices.sort_by(|&a, &b| {
            quality(&tracks[b])
                .cmp(&quality(&tracks[a]))
                .then_with(|| tracks[a].id.cmp(&tracks[b].id))
        });
        for (rank, index) in indices.into_iter().enumerate() {
            groups
                .entry((source, rank, directory.clone()))
                .or_default()
                .push(index);
        }
    }

    let mut versions: Vec<Version> = vec![];
    for ((source, _, _), indices) in groups {
        let slots = indices
            .iter()
            .map(|&index| slot(&tracks[index]))
            .collect::<BTreeSet<_>>();

        if let Some(version) = versions
            .iter_mut()
            .find(|version| version.source == source && version.slots.is_disjoint(&slots))
        {
            version.slots.extend(slots);
            version.tracks.extend(indices);
        } else {
            versions.push(Version {
                source,
                slots,
                tracks: indices,
            });
        }
    }

    let mut versions = versions
        .into_iter()
        .filter_map(|mut version| {
            version.tracks.sort_unstable();
            let mut numbers = BTreeSet::new();
            if !version
                .tracks
                .iter()
                .all(|&index| numbers.insert(tracks[index].number))
            {
                version
                    .tracks
                    .sort_by_cached_key(|&index| (tracks[index].directory(), index));
            }
            let lowest = version
                .tracks
                .iter()
                .map(|&index| &tracks[index])
                .min_by_key(|track| quality(track))?;

            Some(AlbumVersion {
                format: lowest.format,
                bit_depth: lowest.bit_depth,
                sample_rate: lowest.sample_rate,
                channels: lowest.channels,
                source: lowest.source.clone(),
                tracks: version
                    .tracks
                    .iter()
                    .map(|&index| tracks[index].clone().into())
                    .collect(),
            })
        })
        .collect::<Vec<_>>();

    sort_album_versions(&mut versions);

    versions
}

/// Errors that can occur when retrieving an artist.
#[derive(Debug, Error)]
pub enum LibraryArtistError {
    /// The requested artist was not found.
    #[error("Not found")]
    NotFound,
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// Retrieves artist information by ID from the library.
///
/// # Errors
///
/// * If the artist was not found
/// * If there was a database error
#[allow(clippy::too_many_arguments)]
pub async fn artist(
    db: &LibraryDatabase,
    artist_id: &Id,
) -> Result<LibraryArtist, LibraryArtistError> {
    db::get_artist(db, ApiSource::library_ref(), artist_id)
        .await?
        .ok_or(LibraryArtistError::NotFound)
}

/// Errors that can occur when retrieving a track.
#[derive(Debug, Error)]
pub enum LibraryTrackError {
    /// The requested track was not found.
    #[error("Not found")]
    NotFound,
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// Retrieves track information by ID from the library.
///
/// # Errors
///
/// * If the track was not found
/// * If there was a database error
pub async fn track(
    db: &LibraryDatabase,
    track_id: &Id,
) -> Result<Option<LibraryTrack>, LibraryTrackError> {
    Ok(db::get_track(db, track_id).await?)
}

/// Types of content that can be searched in the library.
#[derive(Debug, Copy, Clone, Serialize, Deserialize, EnumString, AsRefStr)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum SearchType {
    /// Search for artists.
    Artists,
    /// Search for albums.
    Albums,
    /// Search for tracks.
    Tracks,
    /// Search for videos.
    Videos,
    /// Search for playlists.
    Playlists,
    /// Search for user profiles.
    UserProfiles,
}

impl From<SearchType> for LibrarySearchType {
    fn from(value: SearchType) -> Self {
        match value {
            SearchType::Artists => Self::Artists,
            SearchType::Albums => Self::Albums,
            SearchType::Tracks => Self::Tracks,
            SearchType::Videos => Self::Videos,
            SearchType::Playlists => Self::Playlists,
            SearchType::UserProfiles => Self::UserProfiles,
        }
    }
}

/// Internal representation of search types for library queries.
#[derive(Debug, Copy, Clone, Serialize, Deserialize, EnumString, AsRefStr)]
#[serde(rename_all = "UPPERCASE")]
#[strum(serialize_all = "UPPERCASE")]
pub enum LibrarySearchType {
    /// Search for artists.
    Artists,
    /// Search for albums.
    Albums,
    /// Search for tracks.
    Tracks,
    /// Search for videos.
    Videos,
    /// Search for playlists.
    Playlists,
    /// Search for user profiles.
    UserProfiles,
}

/// Errors that can occur during library search operations.
#[derive(Debug, Error)]
pub enum SearchError {
    /// Search index operation failed.
    #[error(transparent)]
    SearchIndex(#[from] SearchIndexError),
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// Searches the library for content matching the query string.
///
/// # Errors
///
/// * If there was a database error
#[allow(clippy::too_many_arguments)]
pub fn search(
    query: &str,
    offset: Option<u32>,
    limit: Option<u32>,
    _types: Option<&[LibrarySearchType]>,
) -> Result<ApiSearchResultsResponse, SearchError> {
    let results = moosicbox_search::global_search(query, offset, limit)?;
    log::trace!("Received search response: results={results:?}");

    Ok(results)
}

/// Audio quality levels for library tracks.
#[derive(Debug, Serialize, Deserialize, EnumString, AsRefStr, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum LibraryAudioQuality {
    /// High quality compressed audio.
    High,
    /// Lossless audio quality.
    Lossless,
    /// High-resolution lossless audio quality.
    HiResLossless,
}

/// Errors that can occur when retrieving a track file URL.
#[derive(Debug, Error)]
pub enum LibraryTrackFileUrlError {
    /// The track has no associated file.
    #[error("Track has no file")]
    NoFile,
    /// Track retrieval error.
    #[error(transparent)]
    LibraryTrack(#[from] LibraryTrackError),
}

/// Retrieves the file URL for a track at the specified audio quality.
///
/// # Errors
///
/// * If the track has no associated file
/// * If the track was not found
/// * If there was a database error
pub async fn track_file_url(
    db: &LibraryDatabase,
    _audio_quality: LibraryAudioQuality,
    track_id: &Id,
) -> Result<String, LibraryTrackFileUrlError> {
    let track = track(db, track_id)
        .await?
        .ok_or(LibraryTrackFileUrlError::NoFile)?;
    log::trace!("Received track file url response: {track:?}");

    track.file.ok_or(LibraryTrackFileUrlError::NoFile)
}

impl From<ArtistOrder> for LibraryArtistOrder {
    fn from(value: ArtistOrder) -> Self {
        match value {
            ArtistOrder::DateAdded => Self::Date,
        }
    }
}

impl From<ArtistOrderDirection> for LibraryArtistOrderDirection {
    fn from(value: ArtistOrderDirection) -> Self {
        match value {
            ArtistOrderDirection::Ascending => Self::Asc,
            ArtistOrderDirection::Descending => Self::Desc,
        }
    }
}

impl From<AlbumOrder> for LibraryAlbumOrder {
    fn from(value: AlbumOrder) -> Self {
        match value {
            AlbumOrder::DateAdded => Self::Date,
        }
    }
}

impl From<AlbumOrderDirection> for LibraryAlbumOrderDirection {
    fn from(value: AlbumOrderDirection) -> Self {
        match value {
            AlbumOrderDirection::Ascending => Self::Asc,
            AlbumOrderDirection::Descending => Self::Desc,
        }
    }
}

impl From<TrackOrder> for LibraryTrackOrder {
    fn from(value: TrackOrder) -> Self {
        match value {
            TrackOrder::DateAdded => Self::Date,
        }
    }
}

impl From<TrackOrderDirection> for LibraryTrackOrderDirection {
    fn from(value: TrackOrderDirection) -> Self {
        match value {
            TrackOrderDirection::Ascending => Self::Asc,
            TrackOrderDirection::Descending => Self::Desc,
        }
    }
}

/// Errors that can occur when converting album types.
#[derive(Debug, Error)]
pub enum TryFromAlbumTypeError {
    /// The album type is not supported.
    #[error("Unsupported AlbumType")]
    UnsupportedAlbumType,
}

/// Errors that can occur when determining track size.
#[derive(Debug, Error)]
pub enum TrackSizeError {
    /// The audio format is not supported.
    #[error("Unsupported audio format: {0:?}")]
    UnsupportedFormat(AudioFormat),
    /// The track source is not supported.
    #[error("Unsupported track source: {0:?}")]
    UnsupportedSource(Box<MediaStreamSource>),
}

/// Errors that can occur when reindexing the search database.
#[derive(Debug, Error)]
pub enum ReindexError {
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Failed to recreate the search index.
    #[error(transparent)]
    RecreateIndex(#[from] RecreateIndexError),
    /// Failed to populate the search index.
    #[error(transparent)]
    PopulateIndex(#[from] PopulateIndexError),
    /// Failed to get albums.
    #[error("Failed to get albums: {0:?}")]
    GetAlbums(Box<dyn std::error::Error>),
}

/// Rebuilds the global search index with all library content.
///
/// # Panics
///
/// * If time went backwards
///
/// # Errors
///
/// * If there was a database error
/// * If failed to recreate the index
/// * If failed to populate the index
pub async fn reindex_global_search_index(db: &LibraryDatabase) -> Result<(), ReindexError> {
    let reindex_start = switchy_time::now();

    moosicbox_search::data::recreate_global_search_index().await?;

    let artists = db::get_artists(db)
        .await?
        .into_iter()
        .map(Into::into)
        .map(|artist: Artist| artist.as_data_values())
        .collect::<Vec<_>>();

    populate_global_search_index(&artists, false).await?;

    let albums = db::get_albums(db, db::Hidden::Exclude)
        .await?
        .into_iter()
        .map(TryInto::try_into)
        .map(|album: Result<Album, _>| album.map(|x| x.as_data_values()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ReindexError::GetAlbums(Box::new(e)))?;

    populate_global_search_index(&albums, false).await?;

    let tracks = db::get_tracks(db, None)
        .await?
        .into_iter()
        .map(Into::into)
        .map(|track: Track| track.as_data_values())
        .collect::<Vec<_>>();

    populate_global_search_index(&tracks, false).await?;

    let reindex_end = switchy_time::now();
    log::info!(
        "Finished search reindex update for scan in {}ms",
        reindex_end
            .duration_since(reindex_start)
            .unwrap()
            .as_millis()
    );

    Ok(())
}

/// Errors that can occur when clearing the library.
#[derive(Debug, Error)]
pub enum ClearLibraryError {
    /// Deleting the library failed, so nothing was deleted.
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// The library was cleared, but searching still finds what was in it.
    #[error(transparent)]
    Reindex(#[from] ReindexError),
}

/// Deletes everything in the library.
///
/// That's the artists, albums and tracks that were scanned or added from a
/// music service, and the videos, channels and video playlists added from a
/// video service. Searching stops finding them. Scanning again brings back
/// what's in the scan paths.
///
/// Where the library is scanned from stays, as do playlists, liked tracks,
/// play history, downloads and music service sign-ins.
///
/// # Errors
///
/// * [`ClearLibraryError::Database`] if deleting fails, in which case nothing is deleted
/// * [`ClearLibraryError::Reindex`] if the search index can't be rebuilt
pub async fn clear_library(db: &LibraryDatabase) -> Result<db::ClearedLibrary, ClearLibraryError> {
    let cleared = db::clear_library(db).await?;
    log::info!("clear_library: cleared {cleared:?}");

    cache::clear_cache();
    reindex_global_search_index(db).await?;

    Ok(cleared)
}

/// Errors that can occur when hiding or unhiding a library item.
#[derive(Debug, Error)]
pub enum SetHiddenError {
    /// There's no such item.
    #[error("Not found")]
    NotFound,
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// Hides the library item of `kind` with `id`, or shows it again when
/// `hidden` is false.
///
/// Hidden items, and the albums and tracks of hidden artists and albums,
/// stay out of the library's listings, search and shuffle until they're
/// shown again. The search index is rebuilt to match; if that fails, the
/// item is still hidden and the failure is logged.
///
/// # Errors
///
/// * If there's no such item
/// * If there was a database error
pub async fn set_hidden(
    db: &LibraryDatabase,
    kind: models::HiddenKind,
    id: u64,
    hidden: bool,
) -> Result<(), SetHiddenError> {
    if !db::set_hidden(db, kind, id, hidden).await? {
        return Err(SetHiddenError::NotFound);
    }

    cache::clear_cache();

    if let Err(e) = reindex_global_search_index(db).await {
        log::error!("Failed to update the search index after hiding {kind} {id}: {e:?}");
    }

    Ok(())
}

/// Errors that can occur when removing a library item.
#[derive(Debug, Error)]
pub enum RemoveItemError {
    /// There's no such item.
    #[error("Not found")]
    NotFound,
    /// Database fetch operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Database operation failed.
    #[error(transparent)]
    Database(#[from] DatabaseError),
}

/// What [`remove_item`] removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemRemoval {
    /// The artists, albums and tracks removed from the library.
    pub removed: db::RemovedItems,
    /// How many music files were deleted from disk.
    pub files_deleted: usize,
    /// The music files that couldn't be deleted, which scans leave out.
    pub files_not_deleted: Vec<String>,
}

/// Retrieves what removing the library item of `kind` with `id` would take
/// with it: its tracks, and the music files of the local ones.
///
/// # Errors
///
/// * If there's no such item
/// * If there was a database error
pub async fn item_removal(
    db: &LibraryDatabase,
    kind: models::LibraryItemKind,
    id: u64,
) -> Result<db::LibraryItem, RemoveItemError> {
    db::get_library_item(db, kind, id)
        .await?
        .ok_or(RemoveItemError::NotFound)
}

/// Removes the library item of `kind` with `id` from the library: an artist
/// with their albums and tracks, an album with its tracks, or a track.
///
/// Albums and artists left without tracks go too, and the search index is
/// rebuilt; if that fails, the item is still removed and the failure is
/// logged. Likes, playlists and play history keep the tracks they had.
///
/// Unless `delete_files`, the music files of its local tracks stay on disk,
/// and scans leave them out so they don't come back; see
/// [`db::remove_excluded_file`] to let one back in. With `delete_files`,
/// they're deleted. Their folders, and other files in them such as covers,
/// stay. A file that can't be deleted is left out of scans instead.
///
/// # Errors
///
/// * If there's no such item
/// * If there was a database error, in which case nothing is removed
pub async fn remove_item(
    db: &LibraryDatabase,
    kind: models::LibraryItemKind,
    id: u64,
    delete_files: bool,
) -> Result<ItemRemoval, RemoveItemError> {
    let item = item_removal(db, kind, id).await?;
    let files = item.files();
    let exclude = if delete_files { &[][..] } else { &files[..] };

    let removed = db::remove_library_item(db, &item, exclude).await?;
    log::info!("remove_item: removed {kind} {id}: {removed:?}");

    let mut removal = ItemRemoval {
        removed,
        ..ItemRemoval::default()
    };
    if delete_files {
        for file in files {
            match switchy_fs::unsync::remove_file(&file).await {
                Ok(()) => removal.files_deleted += 1,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    log::warn!("remove_item: couldn't delete {file}: {e}");
                    removal.files_not_deleted.push(file);
                }
            }
        }
        db::exclude_files(db, &removal.files_not_deleted).await?;
    }

    cache::clear_cache();
    if let Err(e) = reindex_global_search_index(db).await {
        log::error!("Failed to update the search index after removing {kind} {id}: {e:?}");
    }

    Ok(removal)
}

#[cfg(test)]
mod test {
    use moosicbox_music_api_models::AlbumFilters;
    use moosicbox_music_models::AlbumSource;

    use super::*;

    #[test_log::test]
    fn filter_albums_empty_albums_returns_empty_albums() {
        let albums = vec![];
        let result = filter_albums(
            &albums,
            &AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: None,
                page: Some(PagingRequest {
                    offset: 0,
                    limit: 10,
                }),
            },
        )
        .cloned()
        .collect::<Vec<_>>();
        assert_eq!(result, vec![]);
    }

    #[test_log::test]
    fn filter_albums_filters_albums_of_sources_that_dont_match() {
        {
            use moosicbox_music_models::{AlbumVersionQuality, TrackApiSource};

            let local = LibraryAlbum {
                id: 0,
                title: String::new(),
                artist: String::new(),
                artwork: None,
                versions: vec![AlbumVersionQuality {
                    source: TrackApiSource::Local,
                    ..Default::default()
                }],
                ..Default::default()
            };
            let tidal = LibraryAlbum {
                id: 0,
                title: String::new(),
                artist: String::new(),
                artwork: None,
                versions: vec![AlbumVersionQuality {
                    source: TrackApiSource::Api(ApiSource::register("Tidal", "Tidal")),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let qobuz = LibraryAlbum {
                id: 0,
                title: String::new(),
                artist: String::new(),
                artwork: None,
                versions: vec![AlbumVersionQuality {
                    source: TrackApiSource::Api(ApiSource::register("Qobuz", "Qobuz")),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let albums = vec![local.clone(), tidal, qobuz];
            let result = filter_albums(
                &albums,
                &AlbumsRequest {
                    include_hidden: false,
                    sources: Some(vec![AlbumSource::Local]),
                    sort: None,
                    filters: None,
                    page: Some(PagingRequest {
                        offset: 0,
                        limit: 10,
                    }),
                },
            )
            .cloned()
            .collect::<Vec<_>>();
            assert_eq!(result, vec![local]);
        }
    }

    #[test_log::test]
    fn filter_albums_filters_albums_of_name_that_dont_match() {
        let bob = LibraryAlbum {
            id: 0,
            title: "bob".to_string(),
            artist: String::new(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let sally = LibraryAlbum {
            id: 0,
            title: "sally".to_string(),
            artist: String::new(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let test = LibraryAlbum {
            id: 0,
            title: "test".to_string(),
            artist: String::new(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let albums = vec![bob, sally, test.clone()];
        let result = filter_albums(
            &albums,
            &AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    name: Some("test".to_string()),
                    ..Default::default()
                }),
                page: Some(PagingRequest {
                    offset: 0,
                    limit: 10,
                }),
            },
        )
        .cloned()
        .collect::<Vec<_>>();
        assert_eq!(result, vec![test]);
    }

    #[test_log::test]
    fn filter_albums_filters_albums_of_name_that_dont_match_and_searches_multiple_words() {
        let bob = LibraryAlbum {
            id: 0,
            title: "bob".to_string(),
            artist: String::new(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let sally = LibraryAlbum {
            id: 0,
            title: "sally".to_string(),
            artist: String::new(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let test = LibraryAlbum {
            id: 0,
            title: "one test two".to_string(),
            artist: String::new(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let albums = vec![bob, sally, test.clone()];
        let result = filter_albums(
            &albums,
            &AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    name: Some("test".to_string()),
                    ..Default::default()
                }),
                page: Some(PagingRequest {
                    offset: 0,
                    limit: 10,
                }),
            },
        )
        .cloned()
        .collect::<Vec<_>>();
        assert_eq!(result, vec![test]);
    }

    #[test_log::test]
    fn filter_albums_filters_albums_of_artist_that_dont_match() {
        let bob = LibraryAlbum {
            id: 0,
            title: String::new(),
            artist: "bob".to_string(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let sally = LibraryAlbum {
            id: 0,
            title: String::new(),
            artist: "sally".to_string(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let test = LibraryAlbum {
            id: 0,
            title: String::new(),
            artist: "test".to_string(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let albums = vec![bob, sally, test.clone()];
        let result = filter_albums(
            &albums,
            &AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    artist: Some("test".to_string()),
                    ..Default::default()
                }),
                page: Some(PagingRequest {
                    offset: 0,
                    limit: 10,
                }),
            },
        )
        .cloned()
        .collect::<Vec<_>>();
        assert_eq!(result, vec![test]);
    }

    #[test_log::test]
    fn filter_albums_filters_albums_of_artist_that_dont_match_and_searches_multiple_words() {
        let bob = LibraryAlbum {
            id: 0,
            title: String::new(),
            artist: "bob".to_string(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let sally = LibraryAlbum {
            id: 0,
            title: String::new(),
            artist: "sally".to_string(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let test = LibraryAlbum {
            id: 0,
            title: String::new(),
            artist: "one test two".to_string(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let albums = vec![bob, sally, test.clone()];
        let result = filter_albums(
            &albums,
            &AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    artist: Some("test".to_string()),
                    ..Default::default()
                }),
                page: Some(PagingRequest {
                    offset: 0,
                    limit: 10,
                }),
            },
        )
        .cloned()
        .collect::<Vec<_>>();
        assert_eq!(result, vec![test]);
    }

    #[test_log::test]
    fn filter_albums_filters_albums_of_search_that_dont_match_artist() {
        let bob = LibraryAlbum {
            id: 0,
            title: String::new(),
            artist: "bob".to_string(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let sally = LibraryAlbum {
            id: 0,
            title: String::new(),
            artist: "sally".to_string(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let test = LibraryAlbum {
            id: 0,
            title: String::new(),
            artist: "test".to_string(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let albums = vec![bob, sally, test.clone()];
        let result = filter_albums(
            &albums,
            &AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    search: Some("test".to_string()),
                    ..Default::default()
                }),
                page: Some(PagingRequest {
                    offset: 0,
                    limit: 10,
                }),
            },
        )
        .cloned()
        .collect::<Vec<_>>();
        assert_eq!(result, vec![test]);
    }

    #[test_log::test]
    fn filter_albums_filters_albums_of_search_that_dont_match_artist_and_searches_multiple_words() {
        let bob = LibraryAlbum {
            id: 0,
            title: String::new(),
            artist: "bob".to_string(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let sally = LibraryAlbum {
            id: 0,
            title: String::new(),
            artist: "sally".to_string(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let test = LibraryAlbum {
            id: 0,
            title: String::new(),
            artist: "one test two".to_string(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let albums = vec![bob, sally, test.clone()];
        let result = filter_albums(
            &albums,
            &AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    search: Some("test".to_string()),
                    ..Default::default()
                }),
                page: Some(PagingRequest {
                    offset: 0,
                    limit: 10,
                }),
            },
        )
        .cloned()
        .collect::<Vec<_>>();
        assert_eq!(result, vec![test]);
    }

    #[test_log::test]
    fn filter_albums_filters_albums_of_search_that_dont_match_name() {
        let bob = LibraryAlbum {
            id: 0,
            title: "bob".to_string(),
            artist: String::new(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let sally = LibraryAlbum {
            id: 0,
            title: "sally".to_string(),
            artist: String::new(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let test = LibraryAlbum {
            id: 0,
            title: "test".to_string(),
            artist: String::new(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let albums = vec![bob, sally, test.clone()];
        let result = filter_albums(
            &albums,
            &AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    search: Some("test".to_string()),
                    ..Default::default()
                }),
                page: Some(PagingRequest {
                    offset: 0,
                    limit: 10,
                }),
            },
        )
        .cloned()
        .collect::<Vec<_>>();
        assert_eq!(result, vec![test]);
    }

    #[test_log::test]
    fn filter_albums_filters_albums_of_search_that_dont_match_name_and_searches_multiple_words() {
        let bob = LibraryAlbum {
            id: 0,
            title: "bob".to_string(),
            artist: String::new(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let sally = LibraryAlbum {
            id: 0,
            title: "sally".to_string(),
            artist: String::new(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let test = LibraryAlbum {
            id: 0,
            title: "one test two".to_string(),
            artist: String::new(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let albums = vec![bob, sally, test.clone()];
        let result = filter_albums(
            &albums,
            &AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    search: Some("test".to_string()),
                    ..Default::default()
                }),
                page: Some(PagingRequest {
                    offset: 0,
                    limit: 10,
                }),
            },
        )
        .cloned()
        .collect::<Vec<_>>();
        assert_eq!(result, vec![test]);
    }

    #[test_log::test]
    fn filter_albums_filters_albums_of_search_that_dont_match_and_searches_across_properties() {
        let bob = LibraryAlbum {
            id: 0,
            title: "bob".to_string(),
            artist: "test".to_string(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let sally = LibraryAlbum {
            id: 0,
            title: "sally".to_string(),
            artist: String::new(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let test = LibraryAlbum {
            id: 0,
            title: "one test two".to_string(),
            artist: String::new(),
            artwork: None,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let albums = vec![bob.clone(), sally, test.clone()];
        let result = filter_albums(
            &albums,
            &AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    search: Some("test".to_string()),
                    ..Default::default()
                }),
                page: Some(PagingRequest {
                    offset: 0,
                    limit: 10,
                }),
            },
        )
        .cloned()
        .collect::<Vec<_>>();
        assert_eq!(result, vec![bob, test]);
    }

    #[test_log::test]
    fn sort_albums_by_artist_asc() {
        let zebra = LibraryAlbum {
            id: 1,
            title: String::new(),
            artist: "Zebra".to_string(),
            ..Default::default()
        };
        let alpha = LibraryAlbum {
            id: 2,
            title: String::new(),
            artist: "Alpha".to_string(),
            ..Default::default()
        };
        let beta = LibraryAlbum {
            id: 3,
            title: String::new(),
            artist: "Beta".to_string(),
            ..Default::default()
        };

        let albums = vec![&zebra, &alpha, &beta];
        let request = AlbumsRequest {
            sort: Some(AlbumSort::ArtistAsc),
            ..Default::default()
        };
        let result = sort_albums(albums, &request);

        assert_eq!(result, vec![&alpha, &beta, &zebra]);
    }

    #[test_log::test]
    fn sort_albums_by_artist_desc() {
        let zebra = LibraryAlbum {
            id: 1,
            title: String::new(),
            artist: "Zebra".to_string(),
            ..Default::default()
        };
        let alpha = LibraryAlbum {
            id: 2,
            title: String::new(),
            artist: "Alpha".to_string(),
            ..Default::default()
        };
        let beta = LibraryAlbum {
            id: 3,
            title: String::new(),
            artist: "Beta".to_string(),
            ..Default::default()
        };

        let albums = vec![&alpha, &beta, &zebra];
        let request = AlbumsRequest {
            sort: Some(AlbumSort::ArtistDesc),
            ..Default::default()
        };
        let result = sort_albums(albums, &request);

        assert_eq!(result, vec![&zebra, &beta, &alpha]);
    }

    #[test_log::test]
    fn sort_albums_by_name_asc() {
        let zoo = LibraryAlbum {
            id: 1,
            title: "Zoo".to_string(),
            artist: String::new(),
            ..Default::default()
        };
        let apple = LibraryAlbum {
            id: 2,
            title: "Apple".to_string(),
            artist: String::new(),
            ..Default::default()
        };
        let banana = LibraryAlbum {
            id: 3,
            title: "Banana".to_string(),
            artist: String::new(),
            ..Default::default()
        };

        let albums = vec![&zoo, &apple, &banana];
        let request = AlbumsRequest {
            sort: Some(AlbumSort::NameAsc),
            ..Default::default()
        };
        let result = sort_albums(albums, &request);

        assert_eq!(result, vec![&apple, &banana, &zoo]);
    }

    #[test_log::test]
    fn sort_albums_by_name_desc() {
        let zoo = LibraryAlbum {
            id: 1,
            title: "Zoo".to_string(),
            artist: String::new(),
            ..Default::default()
        };
        let apple = LibraryAlbum {
            id: 2,
            title: "Apple".to_string(),
            artist: String::new(),
            ..Default::default()
        };
        let banana = LibraryAlbum {
            id: 3,
            title: "Banana".to_string(),
            artist: String::new(),
            ..Default::default()
        };

        let albums = vec![&apple, &banana, &zoo];
        let request = AlbumsRequest {
            sort: Some(AlbumSort::NameDesc),
            ..Default::default()
        };
        let result = sort_albums(albums, &request);

        assert_eq!(result, vec![&zoo, &banana, &apple]);
    }

    #[test_log::test]
    fn sort_albums_by_release_date_asc_with_none_values() {
        let no_date = LibraryAlbum {
            id: 1,
            title: "No Date".to_string(),
            artist: String::new(),
            date_released: None,
            ..Default::default()
        };
        let old = LibraryAlbum {
            id: 2,
            title: "Old".to_string(),
            artist: String::new(),
            date_released: Some("2020-01-01".to_string()),
            ..Default::default()
        };
        let new = LibraryAlbum {
            id: 3,
            title: "New".to_string(),
            artist: String::new(),
            date_released: Some("2024-01-01".to_string()),
            ..Default::default()
        };

        let albums = vec![&no_date, &new, &old];
        let request = AlbumsRequest {
            sort: Some(AlbumSort::ReleaseDateAsc),
            ..Default::default()
        };
        let result = sort_albums(albums, &request);

        // None values should be sorted to the end (Greater)
        assert_eq!(result, vec![&old, &new, &no_date]);
    }

    #[test_log::test]
    fn sort_albums_by_release_date_desc_with_none_values() {
        let no_date = LibraryAlbum {
            id: 1,
            title: "No Date".to_string(),
            artist: String::new(),
            date_released: None,
            ..Default::default()
        };
        let old = LibraryAlbum {
            id: 2,
            title: "Old".to_string(),
            artist: String::new(),
            date_released: Some("2020-01-01".to_string()),
            ..Default::default()
        };
        let new = LibraryAlbum {
            id: 3,
            title: "New".to_string(),
            artist: String::new(),
            date_released: Some("2024-01-01".to_string()),
            ..Default::default()
        };

        let albums = vec![&old, &new, &no_date];
        let request = AlbumsRequest {
            sort: Some(AlbumSort::ReleaseDateDesc),
            ..Default::default()
        };
        let result = sort_albums(albums, &request);

        // None values should be sorted to the end (Greater)
        assert_eq!(result, vec![&new, &old, &no_date]);
    }

    #[test_log::test]
    fn albums_without_release_dates_go_last_in_the_order_they_came() {
        let albums = [None, Some("2003"), None, Some("2004"), None].map(|date| LibraryAlbum {
            date_released: date.map(ToString::to_string),
            ..Default::default()
        });
        let albums = (1..)
            .zip(albums)
            .map(|(id, album)| LibraryAlbum { id, ..album })
            .collect::<Vec<_>>();

        for (sort, expected) in [
            (AlbumSort::ReleaseDateAsc, [2, 4, 1, 3, 5]),
            (AlbumSort::ReleaseDateDesc, [4, 2, 1, 3, 5]),
        ] {
            let request = AlbumsRequest {
                sort: Some(sort),
                ..Default::default()
            };
            let sorted = sort_albums(albums.iter().collect(), &request);
            assert_eq!(sorted.iter().map(|x| x.id).collect::<Vec<_>>(), expected);
        }
    }

    #[test_log::test]
    fn sort_albums_by_release_dates_with_and_without_dashes() {
        let dates = [
            "2002-12-31",
            "2003",
            "2003-05",
            "20030512",
            "2003-12-31",
            "20040101",
        ];
        let mixed = [3, 0, 5, 4, 1, 2].map(|i| LibraryAlbum {
            date_released: Some(dates[i].to_string()),
            ..Default::default()
        });
        let sorted = |sort| {
            let request = AlbumsRequest {
                sort: Some(sort),
                ..Default::default()
            };
            sort_albums(mixed.iter().collect(), &request)
                .into_iter()
                .filter_map(|album| album.date_released.clone())
                .collect::<Vec<_>>()
        };

        let mut expected = dates.to_vec();
        assert_eq!(sorted(AlbumSort::ReleaseDateAsc), expected);
        expected.reverse();
        assert_eq!(sorted(AlbumSort::ReleaseDateDesc), expected);
    }

    #[test_log::test]
    fn sort_albums_by_date_added_asc() {
        let old = LibraryAlbum {
            id: 1,
            title: "Old".to_string(),
            artist: String::new(),
            date_added: Some("2020-01-01T00:00:00Z".to_string()),
            ..Default::default()
        };
        let new = LibraryAlbum {
            id: 2,
            title: "New".to_string(),
            artist: String::new(),
            date_added: Some("2024-01-01T00:00:00Z".to_string()),
            ..Default::default()
        };

        let albums = vec![&new, &old];
        let request = AlbumsRequest {
            sort: Some(AlbumSort::DateAddedAsc),
            ..Default::default()
        };
        let result = sort_albums(albums, &request);

        assert_eq!(result, vec![&old, &new]);
    }

    #[test_log::test]
    fn sort_albums_by_date_added_desc() {
        let old = LibraryAlbum {
            id: 1,
            title: "Old".to_string(),
            artist: String::new(),
            date_added: Some("2020-01-01T00:00:00Z".to_string()),
            ..Default::default()
        };
        let new = LibraryAlbum {
            id: 2,
            title: "New".to_string(),
            artist: String::new(),
            date_added: Some("2024-01-01T00:00:00Z".to_string()),
            ..Default::default()
        };

        let albums = vec![&old, &new];
        let request = AlbumsRequest {
            sort: Some(AlbumSort::DateAddedDesc),
            ..Default::default()
        };
        let result = sort_albums(albums, &request);

        assert_eq!(result, vec![&new, &old]);
    }

    #[test_log::test]
    fn sort_albums_case_insensitive_artist() {
        let upper = LibraryAlbum {
            id: 1,
            title: String::new(),
            artist: "ZEBRA".to_string(),
            ..Default::default()
        };
        let lower = LibraryAlbum {
            id: 2,
            title: String::new(),
            artist: "alpha".to_string(),
            ..Default::default()
        };
        let mixed = LibraryAlbum {
            id: 3,
            title: String::new(),
            artist: "Beta".to_string(),
            ..Default::default()
        };

        let albums = vec![&upper, &lower, &mixed];
        let request = AlbumsRequest {
            sort: Some(AlbumSort::ArtistAsc),
            ..Default::default()
        };
        let result = sort_albums(albums, &request);

        // Should be case-insensitive: alpha, Beta, ZEBRA
        assert_eq!(result, vec![&lower, &mixed, &upper]);
    }

    #[test_log::test]
    fn sort_albums_case_insensitive_name() {
        let upper = LibraryAlbum {
            id: 1,
            title: "ZOO".to_string(),
            artist: String::new(),
            ..Default::default()
        };
        let lower = LibraryAlbum {
            id: 2,
            title: "apple".to_string(),
            artist: String::new(),
            ..Default::default()
        };
        let mixed = LibraryAlbum {
            id: 3,
            title: "Banana".to_string(),
            artist: String::new(),
            ..Default::default()
        };

        let albums = vec![&upper, &lower, &mixed];
        let request = AlbumsRequest {
            sort: Some(AlbumSort::NameAsc),
            ..Default::default()
        };
        let result = sort_albums(albums, &request);

        // Should be case-insensitive: apple, Banana, ZOO
        assert_eq!(result, vec![&lower, &mixed, &upper]);
    }

    fn version_track(id: u64, source: TrackApiSource, sample_rate: u32) -> LibraryTrack {
        LibraryTrack {
            id,
            number: u32::try_from(id).unwrap(),
            title: format!("Track {id}"),
            file: Some(format!("/music/Album/{id}.flac")),
            bit_depth: Some(16),
            sample_rate: Some(sample_rate),
            source,
            ..Default::default()
        }
    }

    fn version_track_ids(versions: &[AlbumVersion]) -> Vec<Vec<Id>> {
        versions
            .iter()
            .map(|version| {
                version
                    .tracks
                    .iter()
                    .map(|track| track.id.clone())
                    .collect()
            })
            .collect()
    }

    #[test_log::test]
    fn group_album_versions_keeps_each_track_id_once() {
        // A track has a row for each stored size of its format
        let tracks = vec![
            version_track(1, TrackApiSource::Local, 44_100),
            version_track(1, TrackApiSource::Local, 44_100),
            version_track(2, TrackApiSource::Local, 96_000),
        ];

        let versions = group_album_versions(tracks);

        assert_eq!(
            version_track_ids(&versions),
            vec![vec![Id::Number(1), Id::Number(2)]]
        );
    }

    #[test_log::test]
    fn group_album_versions_splits_sources() {
        let tidal = TrackApiSource::Api(ApiSource::register("Tidal", "Tidal"));
        let tracks = vec![
            version_track(1, TrackApiSource::Local, 44_100),
            version_track(2, tidal.clone(), 44_100),
            version_track(3, TrackApiSource::Local, 96_000),
        ];

        let versions = group_album_versions(tracks);

        assert_eq!(
            versions
                .iter()
                .map(|version| version.source.clone())
                .collect::<Vec<_>>(),
            vec![TrackApiSource::Local, tidal],
        );
        assert_eq!(
            version_track_ids(&versions),
            vec![vec![Id::Number(1), Id::Number(3)], vec![Id::Number(2)]]
        );
    }

    #[test_log::test]
    fn group_album_versions_of_no_tracks_is_empty() {
        assert!(group_album_versions(vec![]).is_empty());
    }

    #[test_log::test]
    fn sort_album_versions_by_sample_rate() {
        {
            use moosicbox_menu_models::AlbumVersion;
            use moosicbox_music_models::TrackApiSource;

            let mut versions = vec![
                AlbumVersion {
                    tracks: vec![],
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(16),
                    channels: None,
                    source: TrackApiSource::Local,
                },
                AlbumVersion {
                    tracks: vec![],
                    format: None,
                    sample_rate: Some(192_000),
                    bit_depth: Some(24),
                    channels: None,
                    source: TrackApiSource::Local,
                },
                AlbumVersion {
                    tracks: vec![],
                    format: None,
                    sample_rate: Some(96000),
                    bit_depth: Some(24),
                    channels: None,
                    source: TrackApiSource::Local,
                },
            ];

            sort_album_versions(&mut versions);

            // Should be sorted by sample rate descending (highest first)
            assert_eq!(versions[0].sample_rate, Some(192_000));
            assert_eq!(versions[1].sample_rate, Some(96_000));
            assert_eq!(versions[2].sample_rate, Some(44_100));
        }
    }

    #[test_log::test]
    fn sort_album_versions_by_bit_depth() {
        {
            use moosicbox_menu_models::AlbumVersion;
            use moosicbox_music_models::TrackApiSource;

            let mut versions = vec![
                AlbumVersion {
                    tracks: vec![],
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(16),
                    channels: None,
                    source: TrackApiSource::Local,
                },
                AlbumVersion {
                    tracks: vec![],
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(24),
                    channels: None,
                    source: TrackApiSource::Local,
                },
                AlbumVersion {
                    tracks: vec![],
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(32),
                    channels: None,
                    source: TrackApiSource::Local,
                },
            ];

            sort_album_versions(&mut versions);

            // Should be sorted by bit depth descending (highest first) when sample rate is equal
            assert_eq!(versions[0].bit_depth, Some(32));
            assert_eq!(versions[1].bit_depth, Some(24));
            assert_eq!(versions[2].bit_depth, Some(16));
        }
    }

    #[test_log::test]
    fn sort_album_versions_by_source() {
        {
            use moosicbox_menu_models::AlbumVersion;
            use moosicbox_music_models::TrackApiSource;

            let tidal_source = TrackApiSource::Api(ApiSource::register("Tidal", "Tidal"));
            let qobuz_source = TrackApiSource::Api(ApiSource::register("Qobuz", "Qobuz"));

            let mut versions = vec![
                AlbumVersion {
                    tracks: vec![],
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(16),
                    channels: None,
                    source: tidal_source,
                },
                AlbumVersion {
                    tracks: vec![],
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(16),
                    channels: None,
                    source: TrackApiSource::Local,
                },
                AlbumVersion {
                    tracks: vec![],
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(16),
                    channels: None,
                    source: qobuz_source,
                },
            ];

            sort_album_versions(&mut versions);

            // Should be sorted by source when sample rate and bit depth are equal
            // Local < Api sources, and Api sources are sorted by their names
            assert_eq!(versions[0].source, TrackApiSource::Local);
        }
    }

    #[test_log::test]
    fn sort_album_versions_with_none_values() {
        {
            use moosicbox_menu_models::AlbumVersion;
            use moosicbox_music_models::TrackApiSource;

            let mut versions = vec![
                AlbumVersion {
                    tracks: vec![],
                    format: None,
                    sample_rate: None,
                    bit_depth: None,
                    channels: None,
                    source: TrackApiSource::Local,
                },
                AlbumVersion {
                    tracks: vec![],
                    format: None,
                    sample_rate: Some(96000),
                    bit_depth: Some(24),
                    channels: None,
                    source: TrackApiSource::Local,
                },
                AlbumVersion {
                    tracks: vec![],
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: None,
                    channels: None,
                    source: TrackApiSource::Local,
                },
            ];

            sort_album_versions(&mut versions);

            // None values should be treated as 0 and sorted to the end
            assert_eq!(versions[0].sample_rate, Some(96000));
            assert_eq!(versions[1].sample_rate, Some(44100));
            assert_eq!(versions[2].sample_rate, None);
        }
    }

    #[test_log::test]
    fn from_artist_order_to_library_artist_order() {
        {
            use moosicbox_music_api_models::ArtistOrder;

            let result = LibraryArtistOrder::from(ArtistOrder::DateAdded);
            assert_eq!(result, LibraryArtistOrder::Date);
        }
    }

    #[test_log::test]
    fn from_artist_order_direction_to_library_artist_order_direction() {
        {
            use moosicbox_music_api_models::ArtistOrderDirection;

            let asc = LibraryArtistOrderDirection::from(ArtistOrderDirection::Ascending);
            assert_eq!(asc, LibraryArtistOrderDirection::Asc);

            let desc = LibraryArtistOrderDirection::from(ArtistOrderDirection::Descending);
            assert_eq!(desc, LibraryArtistOrderDirection::Desc);
        }
    }

    #[test_log::test]
    fn from_album_order_to_library_album_order() {
        {
            use moosicbox_music_api_models::AlbumOrder;

            let result = LibraryAlbumOrder::from(AlbumOrder::DateAdded);
            assert_eq!(result, LibraryAlbumOrder::Date);
        }
    }

    #[test_log::test]
    fn from_album_order_direction_to_library_album_order_direction() {
        {
            use moosicbox_music_api_models::AlbumOrderDirection;

            let asc = LibraryAlbumOrderDirection::from(AlbumOrderDirection::Ascending);
            assert_eq!(asc, LibraryAlbumOrderDirection::Asc);

            let desc = LibraryAlbumOrderDirection::from(AlbumOrderDirection::Descending);
            assert_eq!(desc, LibraryAlbumOrderDirection::Desc);
        }
    }

    #[test_log::test]
    fn from_track_order_to_library_track_order() {
        {
            use moosicbox_music_api_models::TrackOrder;

            let result = LibraryTrackOrder::from(TrackOrder::DateAdded);
            assert_eq!(result, LibraryTrackOrder::Date);
        }
    }

    #[test_log::test]
    fn from_track_order_direction_to_library_track_order_direction() {
        {
            use moosicbox_music_api_models::TrackOrderDirection;

            let asc = LibraryTrackOrderDirection::from(TrackOrderDirection::Ascending);
            assert_eq!(asc, LibraryTrackOrderDirection::Asc);

            let desc = LibraryTrackOrderDirection::from(TrackOrderDirection::Descending);
            assert_eq!(desc, LibraryTrackOrderDirection::Desc);
        }
    }

    #[test_log::test]
    fn from_search_type_to_library_search_type() {
        assert!(matches!(
            LibrarySearchType::from(SearchType::Artists),
            LibrarySearchType::Artists
        ));
        assert!(matches!(
            LibrarySearchType::from(SearchType::Albums),
            LibrarySearchType::Albums
        ));
        assert!(matches!(
            LibrarySearchType::from(SearchType::Tracks),
            LibrarySearchType::Tracks
        ));
        assert!(matches!(
            LibrarySearchType::from(SearchType::Videos),
            LibrarySearchType::Videos
        ));
        assert!(matches!(
            LibrarySearchType::from(SearchType::Playlists),
            LibrarySearchType::Playlists
        ));
        assert!(matches!(
            LibrarySearchType::from(SearchType::UserProfiles),
            LibrarySearchType::UserProfiles
        ));
    }

    #[test_log::test]
    fn filter_albums_filters_by_artist_id() {
        let first_artist_album = LibraryAlbum {
            id: 1,
            title: "Album 1".to_string(),
            artist: "Artist A".to_string(),
            artist_id: 100,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let second_artist_album = LibraryAlbum {
            id: 2,
            title: "Album 2".to_string(),
            artist: "Artist B".to_string(),
            artist_id: 200,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let another_first_artist_album = LibraryAlbum {
            id: 3,
            title: "Album 3".to_string(),
            artist: "Artist A".to_string(),
            artist_id: 100,
            source: AlbumSource::Local,
            ..Default::default()
        };

        let album_list = vec![
            first_artist_album,
            second_artist_album,
            another_first_artist_album,
        ];
        let request = AlbumsRequest {
            include_hidden: false,
            sources: None,
            sort: None,
            filters: Some(AlbumFilters {
                artist_id: Some(Id::Number(100)),
                ..Default::default()
            }),
            page: None,
        };
        let result = filter_albums(&album_list, &request)
            .cloned()
            .collect::<Vec<_>>();

        assert_eq!(result.len(), 2);
        assert_eq!(result[0].id, 1);
        assert_eq!(result[1].id, 3);
    }

    #[test_log::test]
    fn filter_albums_filters_by_album_type() {
        {
            use moosicbox_library_models::LibraryAlbumType;
            use moosicbox_music_models::AlbumType;

            let lp = LibraryAlbum {
                id: 1,
                title: "LP Album".to_string(),
                artist: String::new(),
                album_type: LibraryAlbumType::Lp,
                source: AlbumSource::Local,
                ..Default::default()
            };
            let single = LibraryAlbum {
                id: 2,
                title: "EP Album".to_string(),
                artist: String::new(),
                album_type: LibraryAlbumType::EpsAndSingles,
                source: AlbumSource::Local,
                ..Default::default()
            };
            let compilation = LibraryAlbum {
                id: 3,
                title: "Compilation Album".to_string(),
                artist: String::new(),
                album_type: LibraryAlbumType::Compilations,
                source: AlbumSource::Local,
                ..Default::default()
            };

            let albums = vec![lp, single, compilation];
            let request = AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    album_type: Some(AlbumType::Lp),
                    ..Default::default()
                }),
                page: None,
            };
            let result = filter_albums(&albums, &request)
                .cloned()
                .collect::<Vec<_>>();

            assert_eq!(result.len(), 1);
            assert_eq!(result[0].title, "LP Album");
        }
    }

    #[test_log::test]
    fn filter_albums_with_multiple_filters_combined() {
        let rock_album = LibraryAlbum {
            id: 1,
            title: "Rock Album".to_string(),
            artist: "Cool Band".to_string(),
            artist_id: 100,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let jazz_album = LibraryAlbum {
            id: 2,
            title: "Jazz Album".to_string(),
            artist: "Cool Band".to_string(),
            artist_id: 100,
            source: AlbumSource::Local,
            ..Default::default()
        };
        let rock_songs_album = LibraryAlbum {
            id: 3,
            title: "Rock Songs".to_string(),
            artist: "Other Band".to_string(),
            artist_id: 200,
            source: AlbumSource::Local,
            ..Default::default()
        };

        let album_list = vec![rock_album, jazz_album, rock_songs_album];
        // Filter for artist_id=100 AND name contains "rock"
        let request = AlbumsRequest {
            include_hidden: false,
            sources: None,
            sort: None,
            filters: Some(AlbumFilters {
                artist_id: Some(Id::Number(100)),
                name: Some("rock".to_string()),
                ..Default::default()
            }),
            page: None,
        };
        let result = filter_albums(&album_list, &request)
            .cloned()
            .collect::<Vec<_>>();

        // Only album1 matches both filters
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].id, 1);
        assert_eq!(result[0].title, "Rock Album");
    }

    #[test_log::test]
    fn filter_albums_search_matches_lowercased_content() {
        let album = LibraryAlbum {
            id: 1,
            title: "UPPERCASE TITLE".to_string(),
            artist: "Lowercase Artist".to_string(),
            source: AlbumSource::Local,
            ..Default::default()
        };

        let albums = vec![album];

        // Search with lowercase should match title (content is lowercased for comparison)
        let result1_count = filter_albums(
            &albums,
            &AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    search: Some("uppercase".to_string()),
                    ..Default::default()
                }),
                page: None,
            },
        )
        .count();
        assert_eq!(result1_count, 1);

        // Search with lowercase should also match artist
        let result2_count = filter_albums(
            &albums,
            &AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    search: Some("lowercase".to_string()),
                    ..Default::default()
                }),
                page: None,
            },
        )
        .count();
        assert_eq!(result2_count, 1);
    }

    #[test_log::test]
    fn sort_albums_no_sort_preserves_order() {
        let zebra_album = LibraryAlbum {
            id: 1,
            title: "Zebra".to_string(),
            artist: String::new(),
            ..Default::default()
        };
        let apple_album = LibraryAlbum {
            id: 2,
            title: "Apple".to_string(),
            artist: String::new(),
            ..Default::default()
        };
        let middle_album = LibraryAlbum {
            id: 3,
            title: "Middle".to_string(),
            artist: String::new(),
            ..Default::default()
        };

        let album_refs = vec![&zebra_album, &apple_album, &middle_album];
        let request = AlbumsRequest {
            sort: None,
            ..Default::default()
        };
        let result = sort_albums(album_refs, &request);

        // Order should be preserved when sort is None
        assert_eq!(result[0].id, 1);
        assert_eq!(result[1].id, 2);
        assert_eq!(result[2].id, 3);
    }

    #[test_log::test]
    fn filter_albums_filters_by_artist_api_id_matching_source() {
        {
            use moosicbox_music_models::{ApiSources, id::ApiId};

            let tidal_source = ApiSource::register("Tidal", "Tidal");
            let qobuz_source = ApiSource::register("Qobuz", "Qobuz");

            // Album with artist that has a Tidal source ID
            let album_with_tidal_artist = LibraryAlbum {
                id: 1,
                title: "Tidal Album".to_string(),
                artist: "Artist A".to_string(),
                artist_id: 100,
                artist_sources: ApiSources::default()
                    .with_source(tidal_source, Id::String("tidal-artist-123".to_string())),
                source: AlbumSource::Local,
                ..Default::default()
            };

            // Album with artist that has a Qobuz source ID
            let album_with_qobuz_artist = LibraryAlbum {
                id: 2,
                title: "Qobuz Album".to_string(),
                artist: "Artist B".to_string(),
                artist_id: 200,
                artist_sources: ApiSources::default()
                    .with_source(qobuz_source, Id::String("qobuz-artist-456".to_string())),
                source: AlbumSource::Local,
                ..Default::default()
            };

            // Album with no artist sources
            let album_no_sources = LibraryAlbum {
                id: 3,
                title: "Local Album".to_string(),
                artist: "Artist C".to_string(),
                artist_id: 300,
                artist_sources: ApiSources::default(),
                source: AlbumSource::Local,
                ..Default::default()
            };

            let albums = vec![
                album_with_tidal_artist,
                album_with_qobuz_artist,
                album_no_sources,
            ];

            // Filter for the specific Tidal artist API ID
            let request = AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    artist_api_id: Some(ApiId::new(
                        ApiSource::register("Tidal", "Tidal"),
                        Id::String("tidal-artist-123".to_string()),
                    )),
                    ..Default::default()
                }),
                page: None,
            };

            let result: Vec<_> = filter_albums(&albums, &request).collect();

            // Should only match the album with the matching Tidal artist source
            assert_eq!(result.len(), 1);
            assert_eq!(result[0].id, 1);
            assert_eq!(result[0].title, "Tidal Album");
        }
    }

    #[test_log::test]
    fn filter_albums_filters_by_artist_api_id_no_match_when_source_differs() {
        {
            use moosicbox_music_models::{ApiSources, id::ApiId};

            let tidal_source = ApiSource::register("Tidal", "Tidal");
            let qobuz_source = ApiSource::register("Qobuz", "Qobuz");

            // Album with artist that has a Tidal source ID
            let album = LibraryAlbum {
                id: 1,
                title: "Test Album".to_string(),
                artist: "Artist A".to_string(),
                artist_id: 100,
                artist_sources: ApiSources::default()
                    .with_source(tidal_source, Id::String("tidal-artist-123".to_string())),
                source: AlbumSource::Local,
                ..Default::default()
            };

            let albums = vec![album];

            // Filter for a Qobuz source with the same ID string - should NOT match
            // because the source is different
            let request = AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    artist_api_id: Some(ApiId::new(
                        qobuz_source,
                        Id::String("tidal-artist-123".to_string()),
                    )),
                    ..Default::default()
                }),
                page: None,
            };

            // Should not match because the source differs
            assert_eq!(filter_albums(&albums, &request).count(), 0);
        }
    }

    #[test_log::test]
    fn filter_albums_filters_by_artist_api_id_no_match_when_id_differs() {
        {
            use moosicbox_music_models::{ApiSources, id::ApiId};

            let tidal_source = ApiSource::register("Tidal", "Tidal");

            // Album with artist that has a Tidal source ID
            let album = LibraryAlbum {
                id: 1,
                title: "Test Album".to_string(),
                artist: "Artist A".to_string(),
                artist_id: 100,
                artist_sources: ApiSources::default()
                    .with_source(tidal_source, Id::String("tidal-artist-123".to_string())),
                source: AlbumSource::Local,
                ..Default::default()
            };

            let albums = vec![album];

            // Filter for the correct source but wrong ID - should NOT match
            let request = AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    artist_api_id: Some(ApiId::new(
                        ApiSource::register("Tidal", "Tidal"),
                        Id::String("wrong-id".to_string()),
                    )),
                    ..Default::default()
                }),
                page: None,
            };

            // Should not match because the ID differs
            assert_eq!(filter_albums(&albums, &request).count(), 0);
        }
    }

    #[test_log::test]
    fn filter_albums_artist_api_id_none_returns_all_albums() {
        {
            use moosicbox_music_models::ApiSources;

            let tidal_source = ApiSource::register("Tidal", "Tidal");

            let album_with_source = LibraryAlbum {
                id: 1,
                title: "Album 1".to_string(),
                artist: "Artist A".to_string(),
                artist_sources: ApiSources::default()
                    .with_source(tidal_source, Id::String("id-1".to_string())),
                source: AlbumSource::Local,
                ..Default::default()
            };
            let album_without_source = LibraryAlbum {
                id: 2,
                title: "Album 2".to_string(),
                artist: "Artist B".to_string(),
                artist_sources: ApiSources::default(),
                source: AlbumSource::Local,
                ..Default::default()
            };

            let album_list = vec![album_with_source, album_without_source];

            // No artist_api_id filter - should return all
            let request = AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    artist_api_id: None,
                    ..Default::default()
                }),
                page: None,
            };

            // Should return all albums when artist_api_id is None
            assert_eq!(filter_albums(&album_list, &request).count(), 2);
        }
    }

    #[test_log::test]
    fn filter_albums_artist_api_id_with_multiple_artist_sources() {
        {
            use moosicbox_music_models::{ApiSources, id::ApiId};

            let tidal_source = ApiSource::register("Tidal", "Tidal");
            let qobuz_source = ApiSource::register("Qobuz", "Qobuz");

            // Album with artist that has both Tidal and Qobuz source IDs
            let album = LibraryAlbum {
                id: 1,
                title: "Multi-Source Album".to_string(),
                artist: "Popular Artist".to_string(),
                artist_id: 100,
                artist_sources: ApiSources::default()
                    .with_source(tidal_source, Id::String("tidal-id".to_string()))
                    .with_source(qobuz_source, Id::String("qobuz-id".to_string())),
                source: AlbumSource::Local,
                ..Default::default()
            };

            let albums = vec![album];

            // Filter for Tidal source should match
            let tidal_request = AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    artist_api_id: Some(ApiId::new(
                        ApiSource::register("Tidal", "Tidal"),
                        Id::String("tidal-id".to_string()),
                    )),
                    ..Default::default()
                }),
                page: None,
            };

            assert_eq!(filter_albums(&albums, &tidal_request).count(), 1);

            // Filter for Qobuz source should also match
            let qobuz_request = AlbumsRequest {
                include_hidden: false,
                sources: None,
                sort: None,
                filters: Some(AlbumFilters {
                    artist_api_id: Some(ApiId::new(
                        ApiSource::register("Qobuz", "Qobuz"),
                        Id::String("qobuz-id".to_string()),
                    )),
                    ..Default::default()
                }),
                page: None,
            };

            assert_eq!(filter_albums(&albums, &qobuz_request).count(), 1);
        }
    }

    #[test_log::test]
    fn library_track_directory_returns_parent_directory() {
        let track = LibraryTrack {
            id: 1,
            file: Some("/music/artist/album/track.flac".to_string()),
            ..Default::default()
        };

        let directory = track.directory();

        assert_eq!(directory, Some("/music/artist/album".to_string()));
    }

    #[test_log::test]
    fn library_track_directory_returns_none_when_no_file() {
        let track = LibraryTrack {
            id: 1,
            file: None,
            ..Default::default()
        };

        let directory = track.directory();

        assert!(directory.is_none());
    }

    #[test_log::test]
    fn library_track_directory_handles_nested_paths() {
        let track = LibraryTrack {
            id: 1,
            file: Some("/a/b/c/d/e/song.mp3".to_string()),
            ..Default::default()
        };

        let directory = track.directory();

        assert_eq!(directory, Some("/a/b/c/d/e".to_string()));
    }

    #[test_log::test]
    fn library_track_directory_handles_relative_paths() {
        let track = LibraryTrack {
            id: 1,
            file: Some("music/album/track.flac".to_string()),
            ..Default::default()
        };

        let directory = track.directory();

        assert_eq!(directory, Some("music/album".to_string()));
    }

    // Tests for models::sort_album_versions (AlbumVersionQuality variant)
    #[test_log::test]
    fn models_sort_album_versions_by_sample_rate() {
        {
            use moosicbox_music_models::{AlbumVersionQuality, TrackApiSource};

            let mut versions = vec![
                AlbumVersionQuality {
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(16),
                    channels: None,
                    source: TrackApiSource::Local,
                },
                AlbumVersionQuality {
                    format: None,
                    sample_rate: Some(192_000),
                    bit_depth: Some(16),
                    channels: None,
                    source: TrackApiSource::Local,
                },
                AlbumVersionQuality {
                    format: None,
                    sample_rate: Some(96000),
                    bit_depth: Some(16),
                    channels: None,
                    source: TrackApiSource::Local,
                },
            ];

            models::sort_album_versions(&mut versions);

            // Should be sorted by sample rate descending (highest first)
            assert_eq!(versions[0].sample_rate, Some(192_000));
            assert_eq!(versions[1].sample_rate, Some(96_000));
            assert_eq!(versions[2].sample_rate, Some(44_100));
        }
    }

    #[test_log::test]
    fn models_sort_album_versions_by_bit_depth_when_sample_rate_equal() {
        {
            use moosicbox_music_models::{AlbumVersionQuality, TrackApiSource};

            let mut versions = vec![
                AlbumVersionQuality {
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(16),
                    channels: None,
                    source: TrackApiSource::Local,
                },
                AlbumVersionQuality {
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(24),
                    channels: None,
                    source: TrackApiSource::Local,
                },
                AlbumVersionQuality {
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(32),
                    channels: None,
                    source: TrackApiSource::Local,
                },
            ];

            models::sort_album_versions(&mut versions);

            // Should be sorted by bit depth descending (highest first) when sample rate is equal
            assert_eq!(versions[0].bit_depth, Some(32));
            assert_eq!(versions[1].bit_depth, Some(24));
            assert_eq!(versions[2].bit_depth, Some(16));
        }
    }

    #[test_log::test]
    fn models_sort_album_versions_by_source_as_final_tie_breaker() {
        {
            use moosicbox_music_models::{AlbumVersionQuality, TrackApiSource};

            let tidal_source = TrackApiSource::Api(ApiSource::register("Tidal", "Tidal"));

            let mut versions = vec![
                AlbumVersionQuality {
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(16),
                    channels: None,
                    source: tidal_source.clone(),
                },
                AlbumVersionQuality {
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(16),
                    channels: None,
                    source: TrackApiSource::Local,
                },
            ];

            models::sort_album_versions(&mut versions);

            // Local should come before API sources when sample rate and bit depth are equal
            assert_eq!(versions[0].source, TrackApiSource::Local);
            assert_eq!(versions[1].source, tidal_source);
        }
    }

    #[test_log::test]
    fn models_sort_album_versions_combined_sorting_criteria() {
        {
            use moosicbox_music_models::{AlbumVersionQuality, TrackApiSource};

            // Test that sorting is stable across all three criteria
            // Higher sample rate and bit depth should come first, with source as tie-breaker
            let mut versions = vec![
                AlbumVersionQuality {
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(16),
                    channels: None,
                    source: TrackApiSource::Local,
                },
                AlbumVersionQuality {
                    format: None,
                    sample_rate: Some(96000),
                    bit_depth: Some(24),
                    channels: None,
                    source: TrackApiSource::Local,
                },
                AlbumVersionQuality {
                    format: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(24),
                    channels: None,
                    source: TrackApiSource::Local,
                },
            ];

            models::sort_album_versions(&mut versions);

            // First: 96000 sample rate, 24-bit (highest sample rate)
            assert_eq!(versions[0].sample_rate, Some(96000));
            assert_eq!(versions[0].bit_depth, Some(24));

            // Second and third should have 44100 sample rate, sorted by bit depth
            assert_eq!(versions[1].sample_rate, Some(44100));
            assert_eq!(versions[1].bit_depth, Some(24));

            assert_eq!(versions[2].sample_rate, Some(44100));
            assert_eq!(versions[2].bit_depth, Some(16));
        }
    }
}
