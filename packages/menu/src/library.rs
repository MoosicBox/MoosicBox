//! Core library functionality for managing music content.
//!
//! This module provides the business logic for working with music library content,
//! including fetching artists, albums, and tracks from various API sources. It
//! handles caching, database queries, and coordination with external music APIs.

pub mod albums;
pub mod artists;

use albums::propagate_api_sources_from_library_album;
use moosicbox_date_utils::chrono;
use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_library::{
    cache::{CacheItemType, CacheRequest, get_or_set_to_cache},
    db,
    models::LibraryAlbum,
};
use moosicbox_music_api::{MusicApi, SourceToMusicApi as _};
use moosicbox_music_models::{Album, ApiSource, Artist, id::Id};
use std::{
    sync::{Arc, PoisonError},
    time::Duration,
};
use switchy_database::profiles::LibraryDatabase;
use thiserror::Error;

/// Error types that can occur when retrieving an artist.
#[derive(Debug, Error)]
pub enum GetArtistError {
    /// Music API error
    #[error(transparent)]
    MusicApi(#[from] moosicbox_music_api::Error),
    /// Invalid request parameters
    #[error("Invalid request")]
    InvalidRequest,
}

/// Retrieves an artist by ID or by album association.
///
/// Fetches an artist either directly by artist ID or indirectly by finding the
/// artist associated with a given album ID. If both `artist_id` and `album_id`
/// are provided, `artist_id` takes precedence.
///
/// # Errors
///
/// * `GetArtistError::MusicApi` if the music API fails to retrieve the artist
/// * `GetArtistError::InvalidRequest` if neither `artist_id` nor `album_id` is provided
#[allow(clippy::too_many_arguments)]
pub async fn get_artist(
    api: &dyn MusicApi,
    artist_id: Option<&Id>,
    album_id: Option<&Id>,
) -> Result<Option<Artist>, GetArtistError> {
    if let Some(artist_id) = artist_id {
        Ok(api.artist(artist_id).await?)
    } else if let Some(album_id) = album_id {
        Ok(api.album_artist(album_id).await?)
    } else {
        Err(GetArtistError::InvalidRequest)
    }
}

/// Error types that can occur when retrieving an album.
#[derive(Debug, Error)]
pub enum GetAlbumError {
    /// Multiple albums found when only one expected
    #[error("Too many albums found with ID {album_id:?}")]
    TooManyAlbumsFound {
        /// Album ID that matched multiple albums
        album_id: i32,
    },
    /// Unknown API source
    #[error("Unknown source: {album_source:?}")]
    UnknownSource {
        /// The unknown source name
        album_source: String,
    },
    /// Lock poisoning error
    #[error("Poison error")]
    PoisonError,
    /// Error retrieving albums
    #[error(transparent)]
    GetAlbums(#[from] GetAlbumsError),
    /// Database fetch error
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Music API error
    #[error(transparent)]
    MusicApi(#[from] moosicbox_music_api::Error),
    /// Invalid request parameters
    #[error("Invalid request")]
    InvalidRequest,
    /// Date/time parsing error
    #[error(transparent)]
    ChronoParse(#[from] chrono::ParseError),
}

impl<T> From<PoisonError<T>> for GetAlbumError {
    fn from(_err: PoisonError<T>) -> Self {
        Self::PoisonError
    }
}

/// Retrieves an album from a specific API source.
///
/// Fetches an album by ID from the specified source (either the local library or
/// an external API). If the album is from an external source, propagates any existing
/// library album source associations to maintain cross-reference information.
///
/// # Errors
///
/// * `GetAlbumError::GetAlbums` if fetching the album list from the database fails
/// * `GetAlbumError::UnknownSource` if the specified API source is not recognized
/// * `GetAlbumError::MusicApi` if the music API fails to retrieve the album
/// * `GetAlbumError::DatabaseFetch` if converting the library album fails
/// * `GetAlbumError::ChronoParse` if album date conversion fails
///
/// # Examples
///
/// ```ignore
/// use moosicbox_menu::library::get_album_from_source;
/// use moosicbox_music_models::{ApiSource, id::Id};
///
/// # async fn demo(db: &switchy_database::profiles::LibraryDatabase) -> Result<(), Box<dyn std::error::Error>> {
/// let album = get_album_from_source(db, "default", &Id::Number(42), &ApiSource::library()).await?;
/// if let Some(album) = album {
///     println!("{}", album.title);
/// }
/// # Ok(())
/// # }
/// ```
pub async fn get_album_from_source(
    db: &LibraryDatabase,
    profile: &str,
    album_id: &Id,
    source: &ApiSource,
) -> Result<Option<Album>, GetAlbumError> {
    let mut album = if source.is_library() {
        let albums = get_albums(db).await?;
        albums
            .iter()
            .find(|album| &Into::<Id>::into(album.id) == album_id)
            .cloned()
            .map(TryInto::try_into)
            .transpose()?
    } else {
        let music_api = moosicbox_media_api::profiles::PROFILES
            .get(profile)
            .map(|apis| apis.music_apis())
            .ok_or_else(|| GetAlbumError::UnknownSource {
                album_source: source.to_string(),
            })?
            .get(source)
            .ok_or_else(|| GetAlbumError::UnknownSource {
                album_source: source.to_string(),
            })?;

        music_api.album(album_id).await?
    };

    if let Some(album) = &mut album {
        let library_albums = get_albums(db).await?;

        propagate_api_sources_from_library_album(source, album, &library_albums);
    }

    Ok(album)
}

/// Retrieves a library album by ID and source.
///
/// Fetches a library album from the database, looking it up either by library ID
/// (if source is library) or by finding an album with a matching source ID in its
/// `album_sources` list (if source is external).
///
/// # Errors
///
/// * `GetAlbumError::GetAlbums` if fetching the album list from the database fails
pub async fn get_library_album(
    db: &LibraryDatabase,
    album_id: &Id,
    source: &ApiSource,
) -> Result<Option<LibraryAlbum>, GetAlbumError> {
    let albums = get_albums(db).await?;

    Ok(if source.is_library() {
        albums
            .iter()
            .find(|album| &Into::<Id>::into(album.id) == album_id)
            .cloned()
    } else {
        albums
            .iter()
            .find(|album| {
                album
                    .album_sources
                    .iter()
                    .any(|x| &x.source == source && &x.id == album_id)
            })
            .cloned()
    })
}

/// Error types that can occur when retrieving albums.
#[derive(Debug, Error)]
pub enum GetAlbumsError {
    /// Lock poisoning error
    #[error("Poison error")]
    Poison,
    /// Database fetch error
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

impl<T> From<PoisonError<T>> for GetAlbumsError {
    fn from(_err: PoisonError<T>) -> Self {
        Self::Poison
    }
}

/// Retrieves all albums from the library with caching, hidden ones included,
/// for looking albums up.
///
/// Fetches all library albums from the database, using a 5-minute cache to improve
/// performance. The cache key is scoped to the local database instance.
///
/// # Panics
///
/// * If the cached value cannot be converted back to the expected `Albums` type
///
/// # Errors
///
/// * `GetAlbumsError::DatabaseFetch` if fetching albums from the database fails
/// * `GetAlbumsError::Poison` if a lock is poisoned
///
/// # Examples
///
/// ```ignore
/// use moosicbox_menu::library::get_albums;
///
/// # async fn demo(db: &switchy_database::profiles::LibraryDatabase) -> Result<(), Box<dyn std::error::Error>> {
/// let albums = get_albums(db).await?;
/// println!("Loaded {} albums", albums.len());
/// # Ok(())
/// # }
/// ```
pub async fn get_albums(db: &LibraryDatabase) -> Result<Arc<Vec<LibraryAlbum>>, GetAlbumsError> {
    let request = CacheRequest {
        key: "sqlite|local_albums",
        expiration: Duration::from_mins(5),
    };

    let start = switchy_time::now();
    let albums = get_or_set_to_cache(request, || async {
        Ok::<CacheItemType, GetAlbumsError>(CacheItemType::Albums(Arc::new(
            db::get_all_albums(db).await?,
        )))
    })
    .await?
    .into_albums()
    .unwrap();
    let elapsed = switchy_time::now()
        .duration_since(start)
        .unwrap()
        .as_millis();
    log::debug!("Took {elapsed}ms to get albums");

    Ok(albums)
}

/// Error types that can occur when retrieving artist albums.
#[derive(Debug, Error)]
pub enum GetArtistAlbumsError {
    /// Lock poisoning error
    #[error("Poison error")]
    Poison,
    /// Database fetch error
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

impl<T> From<PoisonError<T>> for GetArtistAlbumsError {
    fn from(_err: PoisonError<T>) -> Self {
        Self::Poison
    }
}

/// Retrieves all albums for a specific artist with caching.
///
/// Fetches all albums associated with the given artist from the database, using a
/// 5-minute cache to improve performance. The cache key is scoped to the specific
/// artist ID and database instance.
///
/// # Panics
///
/// * If the cached value cannot be converted back to the expected `ArtistAlbums` type
///
/// # Errors
///
/// * `GetArtistAlbumsError::DatabaseFetch` if fetching albums from the database fails
/// * `GetArtistAlbumsError::Poison` if a lock is poisoned
///
/// # Examples
///
/// ```ignore
/// use moosicbox_menu::library::get_artist_albums;
/// use moosicbox_music_models::id::Id;
///
/// # async fn demo(db: &switchy_database::profiles::LibraryDatabase) -> Result<(), Box<dyn std::error::Error>> {
/// let albums = get_artist_albums(&Id::Number(7), db).await?;
/// println!("Found {} artist albums", albums.len());
/// # Ok(())
/// # }
/// ```
pub async fn get_artist_albums(
    artist_id: &Id,
    db: &LibraryDatabase,
) -> Result<Arc<Vec<LibraryAlbum>>, GetArtistAlbumsError> {
    let request = CacheRequest {
        key: &format!("sqlite|local_artist_albums|{artist_id}"),
        expiration: Duration::from_mins(5),
    };

    Ok(get_or_set_to_cache(request, || async {
        Ok::<CacheItemType, GetArtistAlbumsError>(CacheItemType::ArtistAlbums(Arc::new(
            db::get_artist_albums(db, artist_id).await?,
        )))
    })
    .await?
    .into_artist_albums()
    .unwrap())
}
