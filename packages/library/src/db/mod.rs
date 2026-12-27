//! Database operations for library metadata.
//!
//! This module provides database access functions for managing library data including
//! artists, albums, tracks, and their relationships. It handles CRUD operations and
//! complex queries for the library database.

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDateTime;

use moosicbox_json_utils::{
    ParseError, ToValueType,
    database::{AsModelResultMapped as _, DatabaseFetchError, ToValue as _},
};
use moosicbox_media_models::MediaKind;
use moosicbox_music_models::{
    ApiSource, AudioFormat, PlaybackQuality, TrackApiSource, TrackSize, id::Id,
};
use switchy_database::{
    Database, DatabaseError, DatabaseValue, boxed,
    profiles::LibraryDatabase,
    query::{
        BooleanExpression, Expression, FilterableQuery, JoinCondition, SelectQuery, SortDirection,
        coalesce, count_all, identifier, qualified_column, schema_predicate, select, where_and,
        where_eq, where_in, where_not_eq,
    },
    schema::SchemaExpression,
};
use thiserror::Error;

/// Database model types for library entities.
pub mod models;

/// What scans of local files change, besides adding to the library.
pub mod scanned;
pub mod video;

use crate::{
    db::models::LibraryConfig,
    models::{HiddenKind, LibraryAlbum, LibraryArtist, LibraryItemKind, LibraryTrack},
};

/// Creates or updates a library authentication configuration.
///
/// # Errors
///
/// * If there was a database error
#[allow(clippy::too_many_arguments)]
pub async fn create_library_config(
    db: &LibraryDatabase,
    client_id: &str,
    access_token: &str,
    refresh_token: &str,
    client_name: &str,
    expires_in: u32,
    scope: &str,
    token_type: &str,
    user: &str,
    user_id: u32,
) -> Result<(), DatabaseError> {
    db.upsert("library_config")
        .value("client_id", client_id)
        .value("access_token", access_token)
        .value("refresh_token", refresh_token)
        .value("client_name", client_name)
        .value("expires_in", expires_in)
        .value("scope", scope)
        .value("token_type", token_type)
        .value("user", user)
        .value("user_id", user_id)
        .where_eq("refresh_token", refresh_token)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Deletes a library authentication configuration by refresh token.
///
/// # Errors
///
/// * If there was a database error
pub async fn delete_library_config(
    db: &LibraryDatabase,
    refresh_token: &str,
) -> Result<(), DatabaseError> {
    db.delete("library_config")
        .where_eq("refresh_token", refresh_token)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Errors that can occur when retrieving library configuration.
#[derive(Debug, Error)]
pub enum LibraryConfigError {
    /// Database operation failed.
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// Failed to parse configuration data.
    #[error(transparent)]
    Parse(#[from] moosicbox_json_utils::ParseError),
    /// No library configurations are available.
    #[error("No configs available")]
    NoConfigsAvailable,
}

/// Retrieves the library authentication configuration.
///
/// # Errors
///
/// * If there was a database error
/// * If there were no configs available
pub async fn get_library_config(
    db: &LibraryDatabase,
) -> Result<Option<LibraryConfig>, LibraryConfigError> {
    let mut configs = db
        .select("library_config")
        .execute(&**db)
        .await?
        .to_value_type()?;

    if configs.is_empty() {
        return Err(LibraryConfigError::NoConfigsAvailable);
    }

    configs.sort_by_key(|a: &LibraryConfig| a.issued_at);

    Ok(configs.first().cloned())
}

/// Retrieves the library access token and refresh token pair.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_library_access_tokens(
    db: &LibraryDatabase,
) -> Result<Option<(String, String)>, LibraryConfigError> {
    Ok(get_library_config(db)
        .await?
        .map(|c| (c.access_token.clone(), c.refresh_token)))
}

/// Retrieves the library access token.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_library_access_token(
    db: &LibraryDatabase,
) -> Result<Option<String>, LibraryConfigError> {
    Ok(get_library_access_tokens(db).await?.map(|c| c.0))
}

/// Which hidden items a library listing keeps.
///
/// Hiding is the user's choice to leave an artist, album or track out of the
/// library's listings, search and shuffle without deleting it. An album or
/// track is also out of sight when its artist or album is hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Hidden {
    /// Leaves out hidden items, and the items of hidden artists and albums.
    #[default]
    Exclude,
    /// Leaves out only the items hidden themselves, keeping those whose
    /// artist or album is hidden: for listing what an artist or album holds
    /// once someone opened it.
    ExcludeOwn,
    /// Keeps every item.
    Include,
}

/// The table that holds `kind` of item.
const fn table(kind: LibraryItemKind) -> &'static str {
    match kind {
        LibraryItemKind::Artist => "artists",
        LibraryItemKind::Album => "albums",
        LibraryItemKind::Track => "tracks",
    }
}

/// The filter that keeps the rows of `table` that aren't hidden themselves.
fn not_hidden(table: &str) -> Box<dyn BooleanExpression> {
    Box::new(where_eq(format!("{table}.hidden"), DatabaseValue::Int64(0)))
}

/// The filters that keep the albums the library lists, with the hidden ones
/// `hidden` says to, in a query that joins `albums` with `artists`. Missing
/// albums are never listed.
fn listed_album_filters(hidden: Hidden) -> Vec<Box<dyn BooleanExpression>> {
    let mut filters = vec![not_missing("albums")];
    match hidden {
        Hidden::Exclude => filters.extend([not_hidden("albums"), not_hidden("artists")]),
        Hidden::ExcludeOwn => filters.push(not_hidden("albums")),
        Hidden::Include => {}
    }
    filters
}

/// The filter that keeps the rows of `table` that a scan found, leaving out
/// missing ones: tracks whose file is gone, and albums and artists all of
/// whose tracks are.
fn not_missing(table: &str) -> Box<dyn BooleanExpression> {
    Box::new(where_eq(
        format!("{table}.missing_since"),
        DatabaseValue::Null,
    ))
}

/// The filter that keeps the rows of `table` a scan found missing.
fn is_missing(table: &str) -> Box<dyn BooleanExpression> {
    Box::new(where_not_eq(
        format!("{table}.missing_since"),
        DatabaseValue::Null,
    ))
}

/// The condition a joined `tracks` row meets when it counts towards its
/// album's versions: it isn't missing, unless the whole album is, so a
/// missing album opened by its ID still shows what it was.
fn track_counts_for_album() -> Vec<Box<dyn BooleanExpression>> {
    vec![not_missing("tracks"), is_missing("albums")]
}

/// The filter that keeps the rows of `table` that are hidden themselves.
fn is_hidden(table: &str) -> Box<dyn BooleanExpression> {
    Box::new(where_not_eq(
        format!("{table}.hidden"),
        DatabaseValue::Int64(0),
    ))
}

/// Hides the item of `kind` with `id`, or shows it again when `hidden` is
/// false. Returns whether there is such an item.
///
/// # Errors
///
/// * If there was a database error
pub async fn set_hidden(
    db: &LibraryDatabase,
    kind: HiddenKind,
    id: u64,
    hidden: bool,
) -> Result<bool, DatabaseFetchError> {
    let updated = db
        .update(table(kind))
        .where_eq("id", id)
        .value("hidden", DatabaseValue::Int64(i64::from(hidden)))
        .execute(&**db)
        .await?;

    Ok(!updated.is_empty())
}

/// Retrieves the artists the user hid.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_hidden_artists(
    db: &LibraryDatabase,
) -> Result<Vec<LibraryArtist>, DatabaseFetchError> {
    Ok(db
        .select("artists")
        .filter(is_hidden("artists"))
        .sort("title", SortDirection::Asc)
        .execute(&**db)
        .await?
        .to_value_type()?)
}

/// Retrieves the albums the user hid themselves, not counting the albums of
/// hidden artists.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_hidden_albums(
    db: &LibraryDatabase,
) -> Result<Vec<LibraryAlbum>, DatabaseFetchError> {
    Ok(db
        .select("albums")
        .columns(&[
            "albums.*",
            "artists.title as artist",
            "artists.api_sources as artist_api_sources",
        ])
        .join(
            "artists",
            (
                qualified_column("artists", "id"),
                qualified_column("albums", "artist_id"),
            ),
        )
        .filter(is_hidden("albums"))
        .sort("albums.title", SortDirection::Asc)
        .execute(&**db)
        .await?
        .to_value_type()?)
}

/// Retrieves the tracks the user hid themselves, not counting the tracks of
/// hidden artists and albums.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_hidden_tracks(
    db: &LibraryDatabase,
) -> Result<Vec<LibraryTrack>, DatabaseFetchError> {
    Ok(select_tracks()
        .filter(is_hidden("tracks"))
        .sort("tracks.title", SortDirection::Asc)
        .execute(&**db)
        .await?
        .to_value_type()?)
}

/// The artists the library lists, keeping the hidden ones `hidden` says to.
/// Missing artists, all of whose tracks are gone, are never listed.
fn listed_artists(hidden: Hidden) -> SelectQuery<'static> {
    let query = select("artists").filter(not_missing("artists"));
    match hidden {
        Hidden::Exclude | Hidden::ExcludeOwn => query.filter(not_hidden("artists")),
        Hidden::Include => query,
    }
}

/// Retrieves the artists in the library, leaving out hidden ones, lowest ID
/// first.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_artists(db: &LibraryDatabase) -> Result<Vec<LibraryArtist>, DatabaseFetchError> {
    get_first_artists(db, Hidden::Exclude, None).await
}

/// Retrieves the first `limit` artists in the library, or all of them
/// without a limit, lowest ID first, keeping the hidden ones `hidden` says
/// to.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_first_artists(
    db: &LibraryDatabase,
    hidden: Hidden,
    limit: Option<usize>,
) -> Result<Vec<LibraryArtist>, DatabaseFetchError> {
    let query = listed_artists(hidden).sort("artists.id", SortDirection::Asc);
    let query = match limit {
        Some(limit) => query.limit(limit),
        None => query,
    };

    Ok(query.execute(&**db).await?.to_value_type()?)
}

/// Counts the artists [`get_first_artists`] returns with `hidden` and no
/// limit.
///
/// # Errors
///
/// * If there was a database error
pub async fn count_artists(
    db: &LibraryDatabase,
    hidden: Hidden,
) -> Result<u64, DatabaseFetchError> {
    let row = listed_artists(hidden)
        .project_as(count_all(), "count")
        .execute_first(&**db)
        .await?
        .ok_or(DatabaseFetchError::InvalidRequest)?;

    Ok(row.to_value("count")?)
}

/// Retrieves the albums in the library with audio format information,
/// keeping the hidden ones `hidden` says to.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_albums(
    db: &LibraryDatabase,
    hidden: Hidden,
) -> Result<Vec<LibraryAlbum>, DatabaseFetchError> {
    albums_with_versions()
        .filters(listed_album_filters(hidden))
        .execute(&**db)
        .await?
        .as_model_mapped()
}

/// Retrieves every album in the library with audio format information,
/// hidden and missing ones too, for looking albums up rather than listing
/// them.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_all_albums(db: &LibraryDatabase) -> Result<Vec<LibraryAlbum>, DatabaseFetchError> {
    albums_with_versions()
        .execute(&**db)
        .await?
        .as_model_mapped()
}

/// Retrieves the albums with the given IDs, with audio format information, in
/// the order the IDs are given.
///
/// IDs that don't name an album [`get_albums`] would return with
/// [`Hidden::Include`] are left out; hidden albums come back, since asking
/// for an album by its ID opens it.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_albums_by_ids(
    db: &LibraryDatabase,
    ids: &[u64],
) -> Result<Vec<LibraryAlbum>, DatabaseFetchError> {
    if ids.is_empty() {
        return Ok(vec![]);
    }

    let mut albums: BTreeMap<u64, LibraryAlbum> = albums_with_versions()
        .where_in("albums.id", ids.to_vec())
        .execute(&**db)
        .await?
        .as_model_mapped()?
        .into_iter()
        .map(|album| (album.id, album))
        .collect();

    Ok(ids.iter().filter_map(|id| albums.remove(id)).collect())
}

/// Every album joined with each distinct quality of its playable tracks, one
/// album after another, highest album ID first.
fn albums_with_versions() -> SelectQuery<'static> {
    select("albums")
        .distinct()
        .columns(&[
            "albums.*",
            "albums.id as album_id",
            "track_sizes.bit_depth",
            "track_sizes.sample_rate",
            "track_sizes.channels",
            "track_sizes.format",
            "artists.title as artist",
            "tracks.source",
            "artists.api_sources as artist_api_sources",
        ])
        .left_join(
            "tracks",
            (
                qualified_column("tracks", "album_id"),
                qualified_column("albums", "id"),
            ),
        )
        .left_join(
            "track_sizes",
            (
                qualified_column("track_sizes", "track_id"),
                qualified_column("tracks", "id"),
            ),
        )
        .join(
            "artists",
            (
                qualified_column("artists", "id"),
                qualified_column("albums", "artist_id"),
            ),
        )
        .sort("albums.id", SortDirection::Desc)
        .where_or(playable_track())
        .where_or(track_counts_for_album())
}

/// The condition a joined `tracks`/`track_sizes` row meets when it gives its
/// album a version: anything but a local source-format file.
///
/// An album without tracks never meets it, so it isn't listed.
fn playable_track() -> Vec<Box<dyn BooleanExpression>> {
    boxed![
        where_not_eq("track_sizes.format", AudioFormat::Source.as_ref()),
        where_not_eq("tracks.source", TrackApiSource::Local.to_string())
    ]
}

/// IDs of the albums that have a playable track, counting only tracks from
/// `sources` when given.
///
/// These are exactly the albums [`albums_with_versions`] lists, and with
/// `sources`, exactly those with a version from one of them.
fn playable_album_ids(sources: Option<&[TrackApiSource]>) -> SelectQuery<'static> {
    select("tracks")
        .project(qualified_column("tracks", "album_id"))
        .left_join(
            "track_sizes",
            (
                qualified_column("track_sizes", "track_id"),
                qualified_column("tracks", "id"),
            ),
        )
        .where_or(playable_track())
        .filter(not_missing("tracks"))
        .filter_if_some(sources.map(|sources| {
            where_in(
                "tracks.source",
                sources.iter().map(ToString::to_string).collect::<Vec<_>>(),
            )
        }))
}

/// Which library albums an album listing holds.
///
/// A listing only ever holds albums with a playable track, the albums
/// [`get_albums`] returns.
#[derive(Debug, Clone, Copy, Default)]
pub struct AlbumsFilter<'a> {
    /// Only albums by this artist.
    pub artist_id: Option<u64>,
    /// Only albums with a version from one of these sources. An empty list
    /// matches no album.
    pub sources: Option<&'a [TrackApiSource]>,
    /// Which hidden albums to keep: by default, neither hidden albums nor
    /// the albums of hidden artists.
    pub hidden: Hidden,
}

impl AlbumsFilter<'_> {
    /// Whether the filter rules out every album without asking the database.
    ///
    /// An empty source list is answered this way because some databases
    /// reject the empty `IN ()` it would take to ask them.
    fn matches_nothing(&self) -> bool {
        self.sources.is_some_and(<[_]>::is_empty)
    }
}

/// An order the database lists library albums in by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlbumsOrder {
    /// Highest album ID first, the order [`get_albums`] uses.
    #[default]
    Newest,
    /// Earliest added first; among albums added at the same time, highest ID first.
    DateAddedAsc,
    /// Latest added first; among albums added at the same time, highest ID first.
    DateAddedDesc,
}

/// One row per album matching `filter`, joined with its artist.
fn albums_matching(filter: &AlbumsFilter<'_>) -> SelectQuery<'static> {
    select("albums")
        .join(
            "artists",
            (
                qualified_column("artists", "id"),
                qualified_column("albums", "artist_id"),
            ),
        )
        .where_in("albums.id", playable_album_ids(filter.sources))
        .filter_if_some(filter.artist_id.map(|id| where_eq("albums.artist_id", id)))
        .filters(listed_album_filters(filter.hidden))
}

/// Sorts an [`albums_matching`] query into `order`.
fn in_order(query: SelectQuery<'static>, order: AlbumsOrder) -> SelectQuery<'static> {
    let query = match order {
        AlbumsOrder::Newest => query,
        AlbumsOrder::DateAddedAsc => query.sort("albums.date_added", SortDirection::Asc),
        AlbumsOrder::DateAddedDesc => query.sort("albums.date_added", SortDirection::Desc),
    };

    query.sort("albums.id", SortDirection::Desc)
}

/// Retrieves the albums matching `filter` in `order`, without their versions.
///
/// This reads one row per album, so it stays cheap on large libraries; use
/// [`get_albums_by_ids`] to load the versions of the albums a page shows.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_album_summaries(
    db: &LibraryDatabase,
    filter: &AlbumsFilter<'_>,
    order: AlbumsOrder,
) -> Result<Vec<LibraryAlbum>, DatabaseFetchError> {
    if filter.matches_nothing() {
        return Ok(vec![]);
    }

    Ok(in_order(albums_matching(filter), order)
        .columns(&[
            "albums.*",
            "artists.title as artist",
            "artists.api_sources as artist_api_sources",
        ])
        .execute(&**db)
        .await?
        .to_value_type()?)
}

/// Retrieves the IDs of the first `limit` albums matching `filter` in `order`,
/// or of all of them without a limit.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_album_ids(
    db: &LibraryDatabase,
    filter: &AlbumsFilter<'_>,
    order: AlbumsOrder,
    limit: Option<usize>,
) -> Result<Vec<u64>, DatabaseFetchError> {
    if filter.matches_nothing() {
        return Ok(vec![]);
    }

    let query = in_order(albums_matching(filter), order).columns(&["albums.id"]);
    let query = match limit {
        Some(limit) => query.limit(limit),
        None => query,
    };

    Ok(query
        .execute(&**db)
        .await?
        .iter()
        .map(|row| row.to_value::<u64>("id"))
        .collect::<Result<_, _>>()?)
}

/// Counts the albums matching `filter`.
///
/// # Errors
///
/// * If there was a database error
pub async fn count_albums(
    db: &LibraryDatabase,
    filter: &AlbumsFilter<'_>,
) -> Result<u64, DatabaseFetchError> {
    if filter.matches_nothing() {
        return Ok(0);
    }

    let row = albums_matching(filter)
        .project_as(count_all(), "count")
        .execute_first(&**db)
        .await?
        .ok_or(DatabaseFetchError::InvalidRequest)?;

    Ok(row.to_value("count")?)
}

/// Retrieves a specific artist by ID from a given API source.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_artist(
    db: &LibraryDatabase,
    api_source: &ApiSource,
    id: &Id,
) -> Result<Option<LibraryArtist>, DatabaseFetchError> {
    Ok(if api_source.is_library() {
        db.select("artists")
            .where_eq("id", id)
            .execute_first(&**db)
            .await?
            .as_ref()
            .to_value_type()?
    } else {
        db.select("artists")
            .join(
                "api_sources",
                (
                    qualified_column("api_sources", "entity_id"),
                    qualified_column("artists", "id"),
                ),
            )
            .where_eq_expression(qualified_column("api_sources", "entity_type"), "artists")
            .where_eq("api_sources.source", api_source.as_ref())
            .where_eq("api_sources.source_id", id)
            .execute_first(&**db)
            .await?
            .as_ref()
            .to_value_type()?
    })
}

/// Retrieves the artist associated with a specific album ID.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_artist_by_album_id(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Option<LibraryArtist>, DatabaseFetchError> {
    Ok(db
        .select("artists")
        .where_eq("albums.id", id)
        .join(
            "albums",
            (
                qualified_column("albums", "artist_id"),
                qualified_column("artists", "id"),
            ),
        )
        .execute_first(&**db)
        .await?
        .as_ref()
        .to_value_type()?)
}

/// Retrieves all artists associated with the given album IDs.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_artists_by_album_ids(
    db: &LibraryDatabase,
    album_ids: &[u64],
) -> Result<Vec<LibraryArtist>, DatabaseFetchError> {
    Ok(db
        .select("artists")
        .distinct()
        .join(
            "albums",
            (
                qualified_column("albums", "artist_id"),
                qualified_column("artists", "id"),
            ),
        )
        .where_in("album.id", album_ids.to_vec())
        .execute(&**db)
        .await?
        .to_value_type()?)
}

/// Retrieves the artist for a specific album.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_album_artist(
    db: &LibraryDatabase,
    album_id: u64,
) -> Result<Option<LibraryArtist>, DatabaseFetchError> {
    Ok(db
        .select("artists")
        .join(
            "albums",
            (
                qualified_column("albums", "artist_id"),
                qualified_column("artists", "id"),
            ),
        )
        .where_eq("albums.id", album_id)
        .execute_first(&**db)
        .await?
        .map(|x| x.to_value_type())
        .transpose()?)
}

/// Retrieves a specific album by ID from a given API source.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_album(
    db: &LibraryDatabase,
    api_source: &ApiSource,
    id: &Id,
) -> Result<Option<LibraryAlbum>, DatabaseFetchError> {
    Ok(if api_source.is_library() {
        db.select("albums")
            .columns(&[
                "albums.*",
                "artists.title as artist",
                "artists.api_sources as artist_api_sources",
            ])
            .join(
                "artists",
                (
                    qualified_column("artists", "id"),
                    qualified_column("albums", "artist_id"),
                ),
            )
            .where_eq("albums.id", id)
            .execute_first(&**db)
            .await?
            .as_ref()
            .to_value_type()?
    } else {
        db.select("albums")
            .columns(&[
                "albums.*",
                "artists.title as artist",
                "artists.api_sources as artist_api_sources",
            ])
            .join(
                "artists",
                (
                    qualified_column("artists", "id"),
                    qualified_column("albums", "artist_id"),
                ),
            )
            .join(
                "api_sources",
                (
                    qualified_column("api_sources", "entity_id"),
                    qualified_column("albums", "id"),
                ),
            )
            .where_eq_expression(qualified_column("api_sources", "entity_type"), "albums")
            .where_eq("api_sources.source", api_source.as_ref())
            .where_eq("api_sources.source_id", id)
            .execute_first(&**db)
            .await?
            .as_ref()
            .to_value_type()?
    })
}

/// Retrieves the tracks of an album, leaving out the ones hidden themselves,
/// by track number.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_album_tracks(
    db: &LibraryDatabase,
    album_id: &Id,
) -> Result<Vec<LibraryTrack>, DatabaseFetchError> {
    get_first_album_tracks(db, album_id, None).await
}

/// Retrieves the first `limit` tracks [`get_album_tracks`] returns, or all of
/// them without a limit.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_first_album_tracks(
    db: &LibraryDatabase,
    album_id: &Id,
    limit: Option<usize>,
) -> Result<Vec<LibraryTrack>, DatabaseFetchError> {
    // Tracks with the same number keep their order from page to page
    let query = select_tracks()
        .where_eq("tracks.album_id", album_id)
        .filter(not_hidden("tracks"))
        .filter(not_missing("tracks"))
        .sort("number", SortDirection::Asc)
        .sort("tracks.id", SortDirection::Asc);
    let query = match limit {
        Some(limit) => query.limit(limit),
        None => query,
    };

    Ok(query.execute(&**db).await?.to_value_type()?)
}

/// Counts the tracks [`get_album_tracks`] returns.
///
/// # Errors
///
/// * If there was a database error
pub async fn count_album_tracks(
    db: &LibraryDatabase,
    album_id: &Id,
) -> Result<u64, DatabaseFetchError> {
    let row = track_rows()
        .where_eq("tracks.album_id", album_id)
        .filter(not_hidden("tracks"))
        .filter(not_missing("tracks"))
        .project_as(count_all(), "count")
        .execute_first(&**db)
        .await?
        .ok_or(DatabaseFetchError::InvalidRequest)?;

    Ok(row.to_value("count")?)
}

/// One row per album of the artist, leaving out the ones hidden themselves
/// and missing ones.
fn artist_album_rows(artist_id: &Id) -> SelectQuery<'static> {
    select("albums")
        .where_eq("albums.artist_id", artist_id)
        .filter(not_hidden("albums"))
        .filter(not_missing("albums"))
}

/// Retrieves the albums of an artist, leaving out the ones hidden
/// themselves, highest ID first.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_artist_albums(
    db: &LibraryDatabase,
    artist_id: &Id,
) -> Result<Vec<LibraryAlbum>, DatabaseFetchError> {
    get_first_artist_albums(db, artist_id, None).await
}

/// Retrieves the first `limit` albums [`get_artist_albums`] returns, or all
/// of them without a limit.
///
/// An album has a row for each quality of its tracks, so with a limit the
/// albums are picked by ID first and then read with their qualities.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_first_artist_albums(
    db: &LibraryDatabase,
    artist_id: &Id,
    limit: Option<usize>,
) -> Result<Vec<LibraryAlbum>, DatabaseFetchError> {
    let ids = match limit {
        None => None,
        Some(limit) => {
            let ids = artist_album_rows(artist_id)
                .columns(&["albums.id"])
                .sort("albums.id", SortDirection::Desc)
                .limit(limit)
                .execute(&**db)
                .await?
                .iter()
                .map(|row| row.to_value::<u64>("id"))
                .collect::<Result<Vec<_>, _>>()?;
            if ids.is_empty() {
                return Ok(vec![]);
            }
            Some(ids)
        }
    };

    select("albums")
        .distinct()
        .columns(&[
            "albums.*",
            "albums.id as album_id",
            "track_sizes.bit_depth",
            "track_sizes.sample_rate",
            "track_sizes.channels",
            "artists.title as artist",
            "tracks.format",
            "tracks.source",
            "artists.api_sources as artist_api_sources",
        ])
        .left_join(
            "tracks",
            (
                qualified_column("tracks", "album_id"),
                qualified_column("albums", "id"),
            ),
        )
        .left_join(
            "track_sizes",
            (
                qualified_column("track_sizes", "track_id"),
                qualified_column("tracks", "id"),
            ),
        )
        .join(
            "artists",
            (
                qualified_column("artists", "id"),
                qualified_column("albums", "artist_id"),
            ),
        )
        .where_eq("albums.artist_id", artist_id)
        .filter(not_hidden("albums"))
        .filter(not_missing("albums"))
        .where_or(track_counts_for_album())
        .filter_if_some(ids.map(|ids| where_in("albums.id", ids)))
        .sort("albums.id", SortDirection::Desc)
        .execute(&**db)
        .await?
        .as_model_mapped()
}

/// Counts the albums [`get_artist_albums`] returns.
///
/// # Errors
///
/// * If there was a database error
pub async fn count_artist_albums(
    db: &LibraryDatabase,
    artist_id: &Id,
) -> Result<u64, DatabaseFetchError> {
    let row = artist_album_rows(artist_id)
        .project_as(count_all(), "count")
        .execute_first(&**db)
        .await?
        .ok_or(DatabaseFetchError::InvalidRequest)?;

    Ok(row.to_value("count")?)
}

/// Parameters for creating or updating track size information in the database.
///
/// Contains all the audio quality metadata for a track at a specific playback quality level.
#[derive(Debug, Clone)]
pub struct SetTrackSize {
    /// Track ID.
    pub track_id: u64,
    /// Playback quality.
    pub quality: PlaybackQuality,
    /// File size in bytes.
    pub bytes: Option<Option<u64>>,
    /// Audio bit depth.
    pub bit_depth: Option<Option<u8>>,
    /// Audio bitrate.
    pub audio_bitrate: Option<Option<u32>>,
    /// Overall bitrate.
    pub overall_bitrate: Option<Option<u32>>,
    /// Sample rate.
    pub sample_rate: Option<Option<u32>>,
    /// Number of audio channels.
    pub channels: Option<Option<u8>>,
}

/// Sets the audio size information for a single track.
///
/// # Errors
///
/// * If there was a database error
pub async fn set_track_size(
    db: &LibraryDatabase,
    value: SetTrackSize,
) -> Result<Option<TrackSize>, DatabaseFetchError> {
    Ok(set_track_sizes(db, &[value]).await?.first().cloned())
}

/// Sets the audio size information for multiple tracks. A track has one size for
/// each format, which this replaces.
///
/// # Errors
///
/// * If there was a database error
pub async fn set_track_sizes(
    db: &LibraryDatabase,
    values: &[SetTrackSize],
) -> Result<Vec<TrackSize>, DatabaseFetchError> {
    let values = values
        .iter()
        .map(|v| {
            let mut values = vec![
                (
                    "track_id",
                    #[allow(clippy::cast_possible_wrap)]
                    DatabaseValue::Int64(v.track_id as i64),
                ),
                (
                    "format",
                    DatabaseValue::String(v.quality.format.as_ref().to_string()),
                ),
            ];

            if let Some(bytes) = v.bytes {
                values.push((
                    "bytes",
                    #[allow(clippy::cast_possible_wrap)]
                    DatabaseValue::Int64Opt(bytes.map(|x| x as i64)),
                ));
            }
            if let Some(bit_depth) = v.bit_depth {
                values.push((
                    "bit_depth",
                    DatabaseValue::Int64Opt(bit_depth.map(i64::from)),
                ));
            }
            if let Some(audio_bitrate) = v.audio_bitrate {
                values.push((
                    "audio_bitrate",
                    DatabaseValue::Int64Opt(audio_bitrate.map(i64::from)),
                ));
            }
            if let Some(overall_bitrate) = v.overall_bitrate {
                values.push((
                    "overall_bitrate",
                    DatabaseValue::Int64Opt(overall_bitrate.map(i64::from)),
                ));
            }
            if let Some(sample_rate) = v.sample_rate {
                values.push((
                    "sample_rate",
                    DatabaseValue::Int64Opt(sample_rate.map(i64::from)),
                ));
            }
            if let Some(channels) = v.channels {
                values.push(("channels", DatabaseValue::Int64Opt(channels.map(i64::from))));
            }

            values
        })
        .collect::<Vec<_>>();

    Ok(db
        .upsert_multi("track_sizes")
        .unique(boxed![identifier("track_id"), identifier("format")])
        .values(values.clone())
        .execute(&**db)
        .await?
        .to_value_type()?)
}

/// Retrieves the file size in bytes for a track at a specific quality level.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_track_size(
    db: &LibraryDatabase,
    id: &Id,
    quality: &PlaybackQuality,
) -> Result<Option<u64>, DatabaseFetchError> {
    Ok(db
        .select("track_sizes")
        .columns(&["bytes"])
        .where_eq("track_id", id.to_string())
        .where_eq("format", quality.format.as_ref())
        .execute_first(&**db)
        .await?
        .and_then(|x| x.columns.first().cloned())
        .map(|(_, value)| value)
        .map(|col| col.to_value_type() as Result<Option<u64>, _>)
        .transpose()?
        .flatten())
}

/// Retrieves a specific track by ID.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_track(
    db: &LibraryDatabase,
    id: &Id,
) -> Result<Option<LibraryTrack>, DatabaseFetchError> {
    Ok(get_tracks(db, Some(std::slice::from_ref(id)))
        .await?
        .into_iter()
        .next())
}

/// Retrieves tracks by their IDs, or all tracks if no IDs are provided,
/// lowest ID first.
///
/// Tracks asked for by ID come back whether they're hidden or not. Listing
/// all tracks leaves out hidden ones and the tracks of hidden artists and
/// albums.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_tracks(
    db: &LibraryDatabase,
    ids: Option<&[Id]>,
) -> Result<Vec<LibraryTrack>, DatabaseFetchError> {
    get_first_tracks(db, ids, Hidden::Exclude, None).await
}

/// Retrieves the first `limit` tracks with `ids`, or all of them without a
/// limit, lowest ID first.
///
/// Tracks asked for by ID come back whether they're hidden or not. Without
/// IDs, the tracks the library lists come back, keeping the hidden ones
/// `hidden` says to.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_first_tracks(
    db: &LibraryDatabase,
    ids: Option<&[Id]>,
    hidden: Hidden,
    limit: Option<usize>,
) -> Result<Vec<LibraryTrack>, DatabaseFetchError> {
    let Some(filters) = track_filters(ids, hidden) else {
        return Ok(vec![]);
    };

    let query = select_tracks()
        .filters(filters)
        .sort("tracks.id", SortDirection::Asc);
    let query = match limit {
        Some(limit) => query.limit(limit),
        None => query,
    };

    Ok(query.execute(&**db).await?.to_value_type()?)
}

/// Counts the tracks [`get_first_tracks`] returns for `ids` and `hidden`
/// without a limit.
///
/// # Errors
///
/// * If there was a database error
pub async fn count_tracks(
    db: &LibraryDatabase,
    ids: Option<&[Id]>,
    hidden: Hidden,
) -> Result<u64, DatabaseFetchError> {
    let Some(filters) = track_filters(ids, hidden) else {
        return Ok(0);
    };

    let row = track_rows()
        .filters(filters)
        .project_as(count_all(), "count")
        .execute_first(&**db)
        .await?
        .ok_or(DatabaseFetchError::InvalidRequest)?;

    Ok(row.to_value("count")?)
}

/// The filters that keep the tracks with `ids`, or without IDs the tracks the
/// library lists, keeping the hidden ones `hidden` says to; `None` when the
/// IDs are empty, which no track matches.
fn track_filters(ids: Option<&[Id]>, hidden: Hidden) -> Option<Vec<Box<dyn BooleanExpression>>> {
    match (ids, hidden) {
        (Some([]), _) => None,
        (Some(ids), _) => Some(vec![Box::new(where_in("tracks.id", ids.to_vec()))]),
        (None, Hidden::Exclude) => Some(vec![
            not_missing("tracks"),
            not_hidden("tracks"),
            not_hidden("albums"),
            not_hidden("artists"),
        ]),
        (None, Hidden::ExcludeOwn) => Some(vec![not_missing("tracks"), not_hidden("tracks")]),
        (None, Hidden::Include) => Some(vec![not_missing("tracks")]),
    }
}

/// Selects tracks with their album, artist and audio quality.
fn select_tracks() -> SelectQuery<'static> {
    track_rows().columns(&[
        "tracks.*",
        "albums.title as album",
        "albums.blur as blur",
        "albums.date_released as date_released",
        "albums.date_added as date_added",
        "artists.title as artist",
        "artists.id as artist_id",
        "albums.artwork",
        "track_sizes.format",
        "track_sizes.bytes",
        "track_sizes.bit_depth",
        "track_sizes.audio_bitrate",
        "track_sizes.overall_bitrate",
        "track_sizes.sample_rate",
        "track_sizes.channels",
        "albums.api_sources as album_api_sources",
        "artists.api_sources as artist_api_sources",
    ])
}

/// Tracks joined with their album, artist and the size of their format, if it's
/// known.
fn track_rows() -> SelectQuery<'static> {
    select("tracks")
        .join(
            "albums",
            (
                qualified_column("albums", "id"),
                qualified_column("tracks", "album_id"),
            ),
        )
        .join(
            "artists",
            (
                qualified_column("artists", "id"),
                qualified_column("albums", "artist_id"),
            ),
        )
        .left_join(
            "track_sizes",
            JoinCondition::And(vec![
                (
                    qualified_column("tracks", "id"),
                    qualified_column("track_sizes", "track_id"),
                )
                    .into(),
                (
                    qualified_column("track_sizes", "format"),
                    qualified_column("tracks", "format"),
                )
                    .into(),
            ]),
        )
}

/// Deletes a single track from the database by its ID.
///
/// # Errors
///
/// * If there was a database error
pub async fn delete_track(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Option<LibraryTrack>, DatabaseFetchError> {
    Ok(delete_tracks(db, Some(&vec![id])).await?.into_iter().next())
}

/// Deletes multiple tracks from the database by their IDs.
///
/// # Errors
///
/// * If there was a database error
pub async fn delete_tracks(
    db: &LibraryDatabase,
    ids: Option<&Vec<u64>>,
) -> Result<Vec<LibraryTrack>, DatabaseFetchError> {
    if ids.is_some_and(Vec::is_empty) {
        return Ok(vec![]);
    }

    Ok(db
        .delete("tracks")
        .filter_if_some(ids.map(|ids| where_in("id", ids.clone())))
        .execute(&**db)
        .await?
        .to_value_type()?)
}

/// Deletes track size information for a single track.
///
/// # Errors
///
/// * If there was a database error
pub async fn delete_track_size_by_track_id(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Option<TrackSize>, DatabaseFetchError> {
    Ok(delete_track_sizes_by_track_id(db, Some(&vec![id]))
        .await?
        .into_iter()
        .next())
}

/// Deletes track size information for multiple tracks.
///
/// # Errors
///
/// * If there was a database error
pub async fn delete_track_sizes_by_track_id(
    db: &LibraryDatabase,
    ids: Option<&Vec<u64>>,
) -> Result<Vec<TrackSize>, DatabaseFetchError> {
    if ids.is_some_and(Vec::is_empty) {
        return Ok(vec![]);
    }

    Ok(db
        .delete("track_sizes")
        .filter_if_some(ids.map(|ids| where_in("track_id", ids.clone())))
        .execute(&**db)
        .await?
        .to_value_type()?)
}

/// How much [`clear_library`] deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClearedLibrary {
    /// How many artists were deleted.
    pub artists: usize,
    /// How many albums were deleted.
    pub albums: usize,
    /// How many tracks were deleted.
    pub tracks: usize,
    /// How many videos were deleted.
    pub videos: usize,
    /// How many channels were deleted.
    pub channels: usize,
    /// How many video playlists were deleted.
    pub video_playlists: usize,
}

/// Deletes everything in the library, all or nothing.
///
/// That's the artists, albums and tracks that were scanned or added from a
/// music service, and the videos, channels and video playlists added from a
/// video service, with what's known about them.
///
/// Where the library is scanned from stays, as do playlists, liked items,
/// play history, downloads and music service sign-ins.
///
/// # Errors
///
/// * If there was a database error, in which case nothing is deleted
pub async fn clear_library(db: &LibraryDatabase) -> Result<ClearedLibrary, DatabaseError> {
    // Older databases don't have every table
    let mut tables = vec![];
    for table in ["api_sources", "track_sizes", "tracks", "albums", "artists"] {
        if db.table_exists(table).await? {
            tables.push(table);
        }
    }

    let tx = db.begin_transaction().await?;
    let mut cleared = ClearedLibrary::default();
    let mut result = match video::clear_video_library(&*tx).await {
        Ok((videos, channels, video_playlists)) => {
            cleared.videos = videos;
            cleared.channels = channels;
            cleared.video_playlists = video_playlists;
            Ok(())
        }
        Err(e) => Err(e),
    };
    // Tracks before albums before artists, as each refers to the next
    for table in tables {
        if result.is_err() {
            break;
        }
        match tx.delete(table).execute(&*tx).await {
            Ok(rows) => match table {
                "tracks" => cleared.tracks = rows.len(),
                "albums" => cleared.albums = rows.len(),
                "artists" => cleared.artists = rows.len(),
                _ => {}
            },
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }

    match result {
        Ok(()) => {
            tx.commit().await?;
            Ok(cleared)
        }
        Err(e) => {
            tx.rollback().await?;
            Err(e)
        }
    }
}

/// How many IDs go in one `IN (...)` list, well under every database's limit
/// on bound values.
const IDS_PER_QUERY: usize = 500;

/// A local track's file, as the library last saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTrackFile {
    /// The track's ID.
    pub id: u64,
    /// The path of the track's file.
    pub file: String,
    /// The ID of the track's album.
    pub album_id: u64,
    /// Whether a scan found the file gone.
    pub missing: bool,
    /// The file's size in bytes when it was last read.
    pub size: Option<u64>,
    /// When the file was last changed as of when it was last read, in nanoseconds
    /// since the Unix epoch. `None` has the next scan read it again.
    pub modified: Option<i64>,
}

/// Retrieves the files of every local track in the library, missing ones
/// too, lowest track ID first.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_local_track_files(
    db: &LibraryDatabase,
) -> Result<Vec<LocalTrackFile>, DatabaseFetchError> {
    db.select("tracks")
        .columns(&[
            "id",
            "file",
            "album_id",
            "missing_since",
            "file_size",
            "file_modified",
        ])
        .where_eq("source", TrackApiSource::Local.to_string())
        .where_not_eq("file", DatabaseValue::Null)
        .sort("id", SortDirection::Asc)
        .execute(&**db)
        .await?
        .iter()
        .map(|row| {
            Ok(LocalTrackFile {
                id: row.to_value("id")?,
                file: row.to_value("file")?,
                album_id: row.to_value("album_id")?,
                missing: row.get("missing_since").is_some_and(|x| !x.is_null()),
                size: row.to_value("file_size")?,
                modified: row.to_value("file_modified")?,
            })
        })
        .collect()
}

/// Changes the path of the file of the track with `id` to `file`, for when
/// the same file is found at another path.
///
/// # Errors
///
/// * If there was a database error
pub async fn set_track_file(
    db: &LibraryDatabase,
    id: u64,
    file: &str,
) -> Result<(), DatabaseFetchError> {
    db.update("tracks")
        .value("file", file)
        .where_eq("id", id)
        .execute(&**db)
        .await?;

    Ok(())
}

/// Marks `tracks` missing, or found again when `missing` is false. Returns
/// how many tracks changed.
///
/// A track whose path isn't the one in `tracks` any more is left as it is:
/// another scan found its file elsewhere in the meantime.
///
/// A track already marked missing keeps the time it went missing. Their
/// albums and artists are then brought up to date with
/// [`update_missing_albums_and_artists`].
///
/// Missing tracks stay in the library, so likes, playlists and history keep
/// them, but they're left out of its listings, search and album and artist
/// playback until they're found again or purged with
/// [`purge_missing_tracks`].
///
/// # Errors
///
/// * If there was a database error
pub async fn set_tracks_missing(
    db: &LibraryDatabase,
    tracks: &[LocalTrackFile],
    missing: bool,
) -> Result<usize, DatabaseFetchError> {
    // Each takes two bound values and a condition of its own
    const TRACKS_PER_QUERY: usize = 200;

    let mut changed = 0;
    for tracks in tracks.chunks(TRACKS_PER_QUERY) {
        let (value, filter) = if missing {
            (DatabaseValue::Now, not_missing("tracks"))
        } else {
            (DatabaseValue::Null, is_missing("tracks"))
        };
        let unmoved = tracks
            .iter()
            .map(|track| {
                Box::new(where_and(boxed![
                    where_eq("tracks.id", track.id),
                    where_eq("tracks.file", track.file.clone()),
                ])) as Box<dyn BooleanExpression>
            })
            .collect();
        changed += db
            .update("tracks")
            .value("missing_since", value)
            .where_or(unmoved)
            .filter(filter)
            .execute(&**db)
            .await?
            .len();
    }

    if changed > 0 {
        update_missing_albums_and_artists(db).await?;
    }

    Ok(changed)
}

/// Brings which albums and artists are missing up to date with their tracks.
///
/// An album is missing while it has tracks and every one of them is
/// missing, and an artist while they have albums and every one of them is.
///
/// # Errors
///
/// * If there was a database error
pub async fn update_missing_albums_and_artists(db: &LibraryDatabase) -> Result<(), DatabaseError> {
    update_missing_rows(&**db).await
}

/// [`update_missing_albums_and_artists`]'s work, in `db`'s transaction if
/// it's one.
async fn update_missing_rows(db: &dyn Database) -> Result<(), DatabaseError> {
    let found_tracks = || {
        select("tracks")
            .project(qualified_column("tracks", "album_id"))
            .filter(not_missing("tracks"))
    };
    db.update("albums")
        .value("missing_since", DatabaseValue::Null)
        .filter(is_missing("albums"))
        .where_in("albums.id", found_tracks())
        .execute(db)
        .await?;
    db.update("albums")
        .value("missing_since", DatabaseValue::Now)
        .filter(not_missing("albums"))
        .where_in(
            "albums.id",
            select("tracks").project(qualified_column("tracks", "album_id")),
        )
        .where_not_in("albums.id", found_tracks())
        .execute(db)
        .await?;

    let found_albums = || {
        select("albums")
            .project(qualified_column("albums", "artist_id"))
            .filter(not_missing("albums"))
    };
    db.update("artists")
        .value("missing_since", DatabaseValue::Null)
        .filter(is_missing("artists"))
        .where_in("artists.id", found_albums())
        .execute(db)
        .await?;
    db.update("artists")
        .value("missing_since", DatabaseValue::Now)
        .filter(not_missing("artists"))
        .where_in(
            "artists.id",
            select("albums").project(qualified_column("albums", "artist_id")),
        )
        .where_not_in("artists.id", found_albums())
        .execute(db)
        .await?;

    Ok(())
}

/// What was removed from the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RemovedItems {
    /// How many artists were removed.
    pub artists: usize,
    /// How many albums were removed.
    pub albums: usize,
    /// How many tracks were removed.
    pub tracks: usize,
}

/// Deletes the tracks that have been missing for more than `days` days, with
/// what's known about them, then the albums and artists they leave without
/// tracks. It's all or nothing.
///
/// # Errors
///
/// * If there was a database error, in which case nothing is deleted
pub async fn purge_missing_tracks(
    db: &LibraryDatabase,
    days: u32,
) -> Result<RemovedItems, DatabaseFetchError> {
    // Compared here rather than in SQL, as not every database can subtract
    // days from now in a filter
    let now = switchy_time::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |x| x.as_secs());
    let cutoff = i64::try_from(now.saturating_sub(u64::from(days) * 24 * 60 * 60))
        .ok()
        .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0))
        .map_or_default(|x| x.naive_utc());

    let mut ids = vec![];
    for row in &db
        .select("tracks")
        .columns(&["id", "missing_since"])
        .filter(is_missing("tracks"))
        .execute(&**db)
        .await?
    {
        let since: NaiveDateTime = row.to_value("missing_since")?;
        if since < cutoff {
            ids.push(row.to_value::<u64>("id")?);
        }
    }

    if ids.is_empty() {
        return Ok(RemovedItems::default());
    }

    remove_from_library(db, &ids, &[], &[], &[]).await
}

/// Deletes the tracks with `track_ids`, all or nothing.
///
/// What's known about them goes too, then the albums among theirs and
/// `album_ids` left without tracks, then the artists among theirs and
/// `artist_ids` left without albums. The files `exclude` are left out of
/// scans from then on.
///
/// # Errors
///
/// * If there was a database error, in which case nothing is deleted
async fn remove_from_library(
    db: &LibraryDatabase,
    track_ids: &[u64],
    album_ids: &[u64],
    artist_ids: &[u64],
    exclude: &[String],
) -> Result<RemovedItems, DatabaseFetchError> {
    let tx = db.begin_transaction().await?;
    let result = match add_excluded_files(&*tx, exclude).await {
        Ok(()) => remove_rows(&*tx, track_ids, album_ids, artist_ids).await,
        Err(e) => Err(e.into()),
    };

    match result {
        Ok(removed) => {
            tx.commit().await?;
            Ok(removed)
        }
        Err(e) => {
            tx.rollback().await?;
            Err(e)
        }
    }
}

/// The IDs in the `column` of `table`'s rows whose `filter_column` is one of
/// `ids`.
async fn ids_where_in(
    db: &dyn Database,
    table: &str,
    column: &str,
    filter_column: &str,
    ids: &[u64],
) -> Result<BTreeSet<u64>, DatabaseFetchError> {
    let mut found = BTreeSet::new();
    for ids in ids.chunks(IDS_PER_QUERY) {
        for row in db
            .select(table)
            .columns(&[column])
            .where_in(filter_column, ids.to_vec())
            .execute(db)
            .await?
        {
            found.insert(row.to_value(column)?);
        }
    }
    Ok(found)
}

/// Deletes the rows of `table`, and their `api_sources`, whose IDs are `ids`.
/// Returns how many rows of `table` were deleted.
async fn delete_with_api_sources(
    db: &dyn Database,
    table: &str,
    ids: &[u64],
) -> Result<usize, DatabaseError> {
    let mut deleted = 0;
    for ids in ids.chunks(IDS_PER_QUERY) {
        db.delete("api_sources")
            .where_eq("entity_type", table)
            .where_in("entity_id", ids.to_vec())
            .execute(db)
            .await?;
        deleted += db
            .delete(table)
            .where_in("id", ids.to_vec())
            .execute(db)
            .await?
            .len();
    }
    Ok(deleted)
}

/// A track of a library item, with its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemTrack {
    /// The track's ID.
    pub id: u64,
    /// The path of the track's music file, for local tracks.
    pub file: Option<String>,
}

/// The tracks, albums and artist a library item is made of.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryItem {
    /// The item's tracks: an artist's or album's, or the track itself.
    pub tracks: Vec<ItemTrack>,
    /// The item's albums: an artist's, or the album itself. A track's album
    /// isn't counted, as it isn't removed with the track unless it's left
    /// empty.
    pub albums: Vec<u64>,
    /// The artist, when the item is one.
    pub artists: Vec<u64>,
}

impl LibraryItem {
    /// The music files of the item's local tracks.
    #[must_use]
    pub fn files(&self) -> Vec<String> {
        self.tracks.iter().filter_map(|x| x.file.clone()).collect()
    }
}

/// Retrieves what the library item of `kind` with `id` is made of, or `None`
/// when there's no such item.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_library_item(
    db: &LibraryDatabase,
    kind: LibraryItemKind,
    id: u64,
) -> Result<Option<LibraryItem>, DatabaseFetchError> {
    let exists = db
        .select(table(kind))
        .columns(&["id"])
        .where_eq("id", id)
        .execute_first(&**db)
        .await?
        .is_some();
    if !exists {
        return Ok(None);
    }

    let (albums, artists) = match kind {
        LibraryItemKind::Track => (vec![], vec![]),
        LibraryItemKind::Album => (vec![id], vec![]),
        LibraryItemKind::Artist => (
            ids_where_in(&**db, "albums", "id", "artist_id", &[id])
                .await?
                .into_iter()
                .collect(),
            vec![id],
        ),
    };
    let (column, ids) = match kind {
        LibraryItemKind::Track => ("id", vec![id]),
        LibraryItemKind::Album | LibraryItemKind::Artist => ("album_id", albums.clone()),
    };

    let mut tracks = vec![];
    for ids in ids.chunks(IDS_PER_QUERY) {
        for row in &db
            .select("tracks")
            .columns(&["id", "file", "source"])
            .where_in(column, ids.to_vec())
            .sort("id", SortDirection::Asc)
            .execute(&**db)
            .await?
        {
            let local = row.to_value::<String>("source")? == TrackApiSource::Local.to_string();
            tracks.push(ItemTrack {
                id: row.to_value("id")?,
                file: if local { row.to_value("file")? } else { None },
            });
        }
    }

    Ok(Some(LibraryItem {
        tracks,
        albums,
        artists,
    }))
}

/// Removes `item` from the library, all or nothing.
///
/// Its tracks go with what's known about them, then its albums and artist,
/// and the albums and artists it leaves without tracks. The files `exclude`
/// are left out of scans from then on.
///
/// # Errors
///
/// * If there was a database error, in which case nothing is removed
pub async fn remove_library_item(
    db: &LibraryDatabase,
    item: &LibraryItem,
    exclude: &[String],
) -> Result<RemovedItems, DatabaseFetchError> {
    let tracks = item.tracks.iter().map(|x| x.id).collect::<Vec<_>>();
    remove_from_library(db, &tracks, &item.albums, &item.artists, exclude).await
}

/// What [`remove_album_source`] removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemovedAlbumSource {
    /// The IDs of the tracks removed.
    pub track_ids: Vec<u64>,
    /// Whether the album went too.
    pub album_removed: bool,
}

/// Removes what the music service `source` has of the album with `album_id`,
/// all or nothing: its tracks, hidden ones too, also from session playlists,
/// and the album's link to it.
///
/// The album goes too when that leaves it without tracks and links to other
/// services. Its artist stays. If only missing tracks are left, the album is
/// missing from then on, and so is its artist without any other album.
///
/// # Errors
///
/// * If there was a database error, in which case nothing is removed
pub async fn remove_album_source(
    db: &LibraryDatabase,
    album_id: u64,
    source: &ApiSource,
) -> Result<RemovedAlbumSource, DatabaseFetchError> {
    let tx = db.begin_transaction().await?;

    match remove_album_source_rows(&*tx, album_id, source).await {
        Ok(removed) => {
            tx.commit().await?;
            Ok(removed)
        }
        Err(e) => {
            tx.rollback().await?;
            Err(e)
        }
    }
}

/// [`remove_album_source`]'s work, in `db`'s transaction.
async fn remove_album_source_rows(
    db: &dyn Database,
    album_id: u64,
    source: &ApiSource,
) -> Result<RemovedAlbumSource, DatabaseFetchError> {
    let track_ids = db
        .select("tracks")
        .columns(&["id"])
        .where_eq("album_id", album_id)
        .where_eq("source", TrackApiSource::Api(source.clone()).to_string())
        .execute(db)
        .await?
        .iter()
        .map(|row| row.to_value("id"))
        .collect::<Result<Vec<u64>, _>>()?;

    for ids in track_ids.chunks(IDS_PER_QUERY) {
        db.delete("track_sizes")
            .where_in("track_id", ids.to_vec())
            .execute(db)
            .await?;
        // In the same transaction, as another track may get the ID afterwards
        db.delete("session_playlist_items")
            .where_eq("media_type", MediaKind::Track)
            .where_eq("api_source", ApiSource::library().to_string())
            .where_in(
                "media_id",
                ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
            )
            .execute(db)
            .await?;
    }
    delete_with_api_sources(db, "tracks", &track_ids).await?;

    db.delete("api_sources")
        .where_eq("entity_type", "albums")
        .where_eq("entity_id", album_id)
        .where_eq("source", source.as_ref())
        .execute(db)
        .await?;

    let links = db
        .select("api_sources")
        .columns(&["source", "source_id"])
        .where_eq("entity_type", "albums")
        .where_eq("entity_id", album_id)
        .sort("id", SortDirection::Asc)
        .execute(db)
        .await?
        .iter()
        .map(|row| {
            Ok(ApiSourceJson {
                id: row.to_value("source_id")?,
                source: row.to_value("source")?,
            })
        })
        .collect::<Result<Vec<_>, ParseError>>()?;
    let album_removed = links.is_empty()
        && ids_where_in(db, "tracks", "id", "album_id", &[album_id])
            .await?
            .is_empty();

    if album_removed {
        delete_with_api_sources(db, "albums", &[album_id]).await?;
    } else {
        db.update("albums")
            .value(
                "api_sources",
                serde_json::to_string(&links).map_err(|e| ParseError::Parse(e.to_string()))?,
            )
            .where_eq("id", album_id)
            .execute(db)
            .await?;
    }
    update_missing_rows(db).await?;

    Ok(RemovedAlbumSource {
        track_ids,
        album_removed,
    })
}

/// Leaves the music files `paths` out of scans, so they stay out of the
/// library until they're let back in with [`remove_excluded_file`].
///
/// # Errors
///
/// * If there was a database error
pub async fn exclude_files(db: &LibraryDatabase, paths: &[String]) -> Result<(), DatabaseError> {
    add_excluded_files(&**db, paths).await
}

async fn add_excluded_files(db: &dyn Database, paths: &[String]) -> Result<(), DatabaseError> {
    for paths in paths.chunks(IDS_PER_QUERY) {
        db.upsert_multi("excluded_files")
            .unique(boxed![identifier("path")])
            .values(
                paths
                    .iter()
                    .map(|path| vec![("path", DatabaseValue::String(path.clone()))])
                    .collect(),
            )
            .execute(db)
            .await?;
    }
    Ok(())
}

/// Retrieves the music files scans leave out, in path order.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_excluded_files(db: &LibraryDatabase) -> Result<Vec<String>, DatabaseFetchError> {
    db.select("excluded_files")
        .columns(&["path"])
        .sort("path", SortDirection::Asc)
        .execute(&**db)
        .await?
        .iter()
        .map(|row| Ok(row.to_value("path")?))
        .collect()
}

/// Lets the music file at `path` back into scans, so the next scan of its
/// folder adds it to the library again. Returns whether it was left out.
///
/// # Errors
///
/// * If there was a database error
pub async fn remove_excluded_file(db: &LibraryDatabase, path: &str) -> Result<bool, DatabaseError> {
    Ok(!db
        .delete("excluded_files")
        .where_eq("path", path)
        .execute(&**db)
        .await?
        .is_empty())
}

/// [`remove_from_library`]'s work, in `db`'s transaction.
async fn remove_rows(
    db: &dyn Database,
    track_ids: &[u64],
    album_ids: &[u64],
    artist_ids: &[u64],
) -> Result<RemovedItems, DatabaseFetchError> {
    let mut removed = RemovedItems::default();

    let mut albums = ids_where_in(db, "tracks", "album_id", "id", track_ids).await?;
    albums.extend(album_ids);

    for ids in track_ids.chunks(IDS_PER_QUERY) {
        db.delete("track_sizes")
            .where_in("track_id", ids.to_vec())
            .execute(db)
            .await?;
    }
    removed.tracks = delete_with_api_sources(db, "tracks", track_ids).await?;

    let albums = albums.into_iter().collect::<Vec<_>>();
    let kept_albums = ids_where_in(db, "tracks", "album_id", "album_id", &albums).await?;
    let empty_albums = albums
        .into_iter()
        .filter(|id| !kept_albums.contains(id))
        .collect::<Vec<_>>();
    let mut artists = ids_where_in(db, "albums", "artist_id", "id", &empty_albums).await?;
    artists.extend(artist_ids);
    removed.albums = delete_with_api_sources(db, "albums", &empty_albums).await?;

    let artists = artists.into_iter().collect::<Vec<_>>();
    let kept_artists = ids_where_in(db, "albums", "artist_id", "artist_id", &artists).await?;
    let empty_artists = artists
        .into_iter()
        .filter(|id| !kept_artists.contains(id))
        .collect::<Vec<_>>();
    removed.artists = delete_with_api_sources(db, "artists", &empty_artists).await?;

    Ok(removed)
}

/// Adds a single artist to the database and returns the created/existing artist.
///
/// # Errors
///
/// * If there was a database error
pub async fn add_artist_and_get_artist(
    db: &LibraryDatabase,
    artist: LibraryArtist,
) -> Result<LibraryArtist, DatabaseFetchError> {
    Ok(add_artists_and_get_artists(db, vec![artist]).await?[0].clone())
}

/// Adds a single artist from a field map to the database and returns the created/existing artist.
///
/// # Errors
///
/// * If there was a database error
pub async fn add_artist_map_and_get_artist(
    db: &LibraryDatabase,
    artist: Vec<(&str, DatabaseValue)>,
) -> Result<LibraryArtist, DatabaseFetchError> {
    Ok(add_artist_maps_and_get_artists(db, vec![artist]).await?[0].clone())
}

/// Adds multiple artists to the database and returns the created/existing artists.
///
/// # Errors
///
/// * If there was a database error
pub async fn add_artists_and_get_artists(
    db: &LibraryDatabase,
    artists: Vec<LibraryArtist>,
) -> Result<Vec<LibraryArtist>, DatabaseFetchError> {
    add_artist_maps_and_get_artists(
        db,
        artists
            .into_iter()
            .map(|artist| {
                vec![
                    ("title", DatabaseValue::String(artist.title)),
                    ("cover", DatabaseValue::StringOpt(artist.cover)),
                ]
            })
            .collect(),
    )
    .await
}

/// Adds multiple artists from field maps to the database and returns the created/existing artists.
///
/// # Errors
///
/// * If there was a database error
pub async fn add_artist_maps_and_get_artists(
    db: &LibraryDatabase,
    artists: Vec<Vec<(&str, DatabaseValue)>>,
) -> Result<Vec<LibraryArtist>, DatabaseFetchError> {
    let mut results = vec![];

    for artist in artists {
        let title = artist
            .iter()
            .find(|(key, _)| *key == "title")
            .and_then(|(_, value)| value.as_str().map(ToString::to_string))
            .ok_or(DatabaseFetchError::InvalidRequest)?;

        let row: LibraryArtist = db
            .upsert("artists")
            .where_eq("title", title)
            .values(artist.into_iter().collect::<Vec<_>>())
            .execute_first(&**db)
            .await?
            .to_value_type()?;

        results.push(row);
    }

    Ok(results)
}

/// Adds multiple albums to the database without returning them.
///
/// # Errors
///
/// * If there was a database error
pub async fn add_albums(
    db: &LibraryDatabase,
    albums: Vec<LibraryAlbum>,
) -> Result<Vec<LibraryAlbum>, DatabaseFetchError> {
    let mut data: Vec<LibraryAlbum> = Vec::new();

    for album in albums {
        data.push(
            db.upsert("albums")
                .where_eq("artist_id", album.artist_id)
                .where_eq("title", album.title.clone())
                .where_eq("directory", album.directory.clone())
                .value("artist_id", album.artist_id)
                .value("title", album.title)
                .value("directory", album.directory)
                .value("date_released", album.date_released)
                .value("artwork", album.artwork)
                .execute_first(&**db)
                .await?
                .to_value_type()?,
        );
    }

    Ok(data)
}

/// Adds a single album to the database and returns the created/existing album.
///
/// # Errors
///
/// * If there was a database error
pub async fn add_album_and_get_album(
    db: &LibraryDatabase,
    album: LibraryAlbum,
) -> Result<LibraryAlbum, DatabaseFetchError> {
    Ok(add_albums_and_get_albums(db, vec![album]).await?[0].clone())
}

/// Adds a single album from a field map to the database and returns the created/existing album.
///
/// # Errors
///
/// * If there was a database error
pub async fn add_album_map_and_get_album(
    db: &LibraryDatabase,
    album: Vec<(&str, DatabaseValue)>,
) -> Result<LibraryAlbum, DatabaseFetchError> {
    Ok(add_album_maps_and_get_albums(db, vec![album]).await?[0].clone())
}

/// Adds multiple albums to the database and returns the created/existing albums.
///
/// # Errors
///
/// * If there was a database error
pub async fn add_albums_and_get_albums(
    db: &LibraryDatabase,
    albums: Vec<LibraryAlbum>,
) -> Result<Vec<LibraryAlbum>, DatabaseFetchError> {
    add_album_maps_and_get_albums(
        db,
        albums
            .into_iter()
            .map(|album| {
                vec![
                    (
                        "artist_id",
                        #[allow(clippy::cast_possible_wrap)]
                        DatabaseValue::Int64(album.artist_id as i64),
                    ),
                    ("title", DatabaseValue::String(album.title)),
                    (
                        "date_released",
                        DatabaseValue::StringOpt(album.date_released),
                    ),
                    ("artwork", DatabaseValue::StringOpt(album.artwork)),
                    ("directory", DatabaseValue::StringOpt(album.directory)),
                ]
            })
            .collect(),
    )
    .await
}

/// Adds multiple albums from field maps to the database and returns the created/existing albums.
///
/// The albums don't need to have the same fields. An album that's already
/// there keeps what it has in the fields that are left out.
///
/// # Errors
///
/// * If there was a database error
pub async fn add_album_maps_and_get_albums(
    db: &LibraryDatabase,
    albums: Vec<Vec<(&str, DatabaseValue)>>,
) -> Result<Vec<LibraryAlbum>, DatabaseFetchError> {
    // Albums added with one statement must all have the same fields
    let mut groups = BTreeMap::<Vec<&str>, (Vec<usize>, Vec<Vec<(&str, DatabaseValue)>>)>::new();

    for (position, mut album) in albums.into_iter().enumerate() {
        if !album.iter().any(|(x, _)| *x == "artist_id")
            || !album.iter().any(|(x, _)| *x == "title")
        {
            return Err(DatabaseFetchError::InvalidRequest);
        }

        album.sort_by(|a, b| a.0.cmp(b.0));
        let fields = album.iter().map(|(field, _)| *field).collect();
        let (positions, values) = groups.entry(fields).or_default();
        positions.push(position);
        values.push(album);
    }

    let mut results = vec![];
    for (positions, values) in groups.into_values() {
        let albums: Vec<LibraryAlbum> = db
            .upsert_multi("albums")
            .unique(boxed![identifier("artist_id"), identifier("title")])
            .values(values)
            .execute(&**db)
            .await?
            .to_value_type()?;
        results.extend(positions.into_iter().zip(albums));
    }
    results.sort_by_key(|(position, _)| *position);

    Ok(results.into_iter().map(|(_, album)| album).collect())
}

/// Parameters for inserting a new track into the database.
///
/// Contains the track data along with album association and optional file path.
#[derive(Debug, Clone, Default)]
pub struct InsertTrack {
    /// Track to insert.
    pub track: LibraryTrack,
    /// Album ID.
    pub album_id: u64,
    /// File path.
    pub file: Option<String>,
}

/// Adds multiple tracks to the database and returns the created/existing tracks,
/// in the order of `tracks`.
///
/// A track with a file is that file of its source: when it's there already, it
/// gets the new details and isn't missing any more. No two of `tracks` can have
/// the same file and source.
///
/// # Errors
///
/// * If there was a database error
pub async fn add_tracks(
    db: &LibraryDatabase,
    tracks: Vec<InsertTrack>,
) -> Result<Vec<LibraryTrack>, DatabaseFetchError> {
    insert_tracks(&**db, tracks).await
}

async fn insert_tracks(
    db: &dyn Database,
    tracks: Vec<InsertTrack>,
) -> Result<Vec<LibraryTrack>, DatabaseFetchError> {
    let (mut filed, mut fileless) = ((vec![], vec![]), (vec![], vec![]));

    for (position, insert) in tracks.into_iter().enumerate() {
        let mut values = vec![
            (
                "number",
                DatabaseValue::Int64(i64::from(insert.track.number)),
            ),
            ("duration", DatabaseValue::Real64(insert.track.duration)),
            (
                "album_id",
                #[allow(clippy::cast_possible_wrap)]
                DatabaseValue::Int64(insert.album_id as i64),
            ),
            ("title", DatabaseValue::String(insert.track.title)),
            (
                "format",
                DatabaseValue::String(insert.track.format.unwrap_or_default().as_ref().to_string()),
            ),
            (
                "source",
                DatabaseValue::String(insert.track.source.to_string()),
            ),
            (
                "explicit",
                DatabaseValue::Int64(i64::from(insert.track.explicit)),
            ),
        ];

        let (positions, rows) = insert.file.map_or(&mut fileless, |file| {
            values.push(("file", DatabaseValue::String(file)));
            values.push(("missing_since", DatabaseValue::Null));
            &mut filed
        });
        positions.push(position);
        rows.push(values);
    }

    let by_file: Vec<Box<dyn Expression>> = boxed![identifier("file"), identifier("source")];
    let by_details: Vec<Box<dyn Expression>> = boxed![
        coalesce(boxed![
            identifier("file"),
            schema_predicate(&SchemaExpression::Text(String::new()))?
        ]),
        identifier("album_id"),
        identifier("title"),
        identifier("duration"),
        identifier("number"),
        coalesce(boxed![
            identifier("format"),
            schema_predicate(&SchemaExpression::Text(String::new()))?
        ]),
        identifier("source"),
    ];

    let mut results = vec![];
    for (unique, (positions, rows)) in [(by_file, filed), (by_details, fileless)] {
        if rows.is_empty() {
            continue;
        }
        let tracks: Vec<LibraryTrack> = db
            .upsert_multi("tracks")
            .unique(unique)
            .values(rows)
            .execute(db)
            .await?
            .to_value_type()?;
        results.extend(positions.into_iter().zip(tracks));
    }
    results.sort_by_key(|(position, _)| *position);

    Ok(results.into_iter().map(|(_, track)| track).collect())
}

/// Parameters for inserting an API source mapping into the database.
///
/// Links a library entity (artist, album, or track) to an external API source.
#[derive(Debug, Clone, Default)]
pub struct InsertApiSource {
    /// Entity type.
    pub entity_type: String,
    /// Entity ID.
    pub entity_id: u64,
    /// API source name.
    pub source: String,
    /// API source ID.
    pub source_id: String,
}

/// API source mapping between library entities and external API sources.
///
/// Represents the relationship between a local library entity and its corresponding
/// identifier in an external music API.
pub struct ApiSourceMapping {
    /// Entity type (e.g., "artists", "albums", "tracks").
    pub entity_type: String,
    /// Entity ID.
    pub entity_id: u64,
    /// API source name.
    pub source: String,
    /// API source ID.
    pub source_id: String,
}

impl ToValueType<ApiSourceMapping> for &switchy_database::Row {
    fn to_value_type(self) -> Result<ApiSourceMapping, ParseError> {
        Ok(ApiSourceMapping {
            entity_type: self.to_value("entity_type")?,
            entity_id: self.to_value("entity_id")?,
            source: self.to_value("source")?,
            source_id: self.to_value("source_id")?,
        })
    }
}

/// Adds multiple API source mappings to the database.
///
/// # Errors
///
/// * If there was a database error
pub async fn add_api_sources(
    db: &LibraryDatabase,
    api_sources: Vec<InsertApiSource>,
) -> Result<Vec<ApiSourceMapping>, DatabaseFetchError> {
    let values = api_sources
        .iter()
        .map(|insert| {
            vec![
                (
                    "entity_type",
                    DatabaseValue::String(insert.entity_type.clone()),
                ),
                ("entity_id", DatabaseValue::UInt64(insert.entity_id)),
                ("source", DatabaseValue::String(insert.source.clone())),
                ("source_id", DatabaseValue::String(insert.source_id.clone())),
            ]
        })
        .collect::<Vec<_>>();

    Ok(db
        .upsert_multi("api_sources")
        .unique(boxed![
            identifier("entity_type"),
            identifier("entity_id"),
            identifier("source"),
        ])
        .values(values)
        .execute(&**db)
        .await?
        .to_value_type()?)
}

/// Parameters for updating an existing API source mapping.
///
/// Used to modify the external API source identifier for a library entity.
#[derive(Debug, Clone, Default)]
pub struct UpdateApiSource {
    /// Entity ID.
    pub entity_id: u64,
    /// API source name.
    pub source: String,
    /// API source ID.
    pub source_id: String,
}

/// One entry of the JSON copy of an entity's `api_sources` rows.
#[derive(serde::Serialize)]
struct ApiSourceJson {
    id: String,
    source: String,
}

/// Refreshes the JSON copy of the `api_sources` rows kept on each row of
/// `table` (`artists`, `albums` or `tracks`).
///
/// The JSON is built here rather than in SQL so the same code works on every
/// database backend, and only the rows whose sources changed are written.
/// Returns how many rows were changed.
///
/// # Errors
///
/// * If there was a database error, in which case nothing is changed
pub async fn update_api_sources(
    db: &LibraryDatabase,
    table: &str,
) -> Result<u64, DatabaseFetchError> {
    let rows = db
        .select("api_sources")
        .columns(&["entity_id", "source", "source_id"])
        .where_eq("entity_type", table)
        .sort("id", SortDirection::Asc)
        .execute(&**db)
        .await?;
    let mut sources: BTreeMap<u64, Vec<ApiSourceJson>> = BTreeMap::new();
    for row in &rows {
        sources
            .entry(row.to_value("entity_id")?)
            .or_default()
            .push(ApiSourceJson {
                id: row.to_value("source_id")?,
                source: row.to_value("source")?,
            });
    }

    let rows = db
        .select(table)
        .columns(&["id", "api_sources"])
        .execute(&**db)
        .await?;
    let mut changes = vec![];
    for row in &rows {
        let id: u64 = row.to_value("id")?;
        let current: Option<String> = row.to_value("api_sources")?;
        let wanted = serde_json::to_value(sources.remove(&id).unwrap_or_default())
            .map_err(|e| ParseError::Parse(e.to_string()))?;
        let unchanged = current
            .and_then(|current| serde_json::from_str::<serde_json::Value>(&current).ok())
            .is_some_and(|current| current == wanted);
        if !unchanged {
            changes.push((id, wanted.to_string()));
        }
    }

    if changes.is_empty() {
        return Ok(0);
    }

    let tx = db.begin_transaction().await?;
    let mut result = Ok(());
    for (id, api_sources) in &changes {
        if let Err(e) = tx
            .update(table)
            .value("api_sources", api_sources.as_str())
            .where_eq("id", *id)
            .execute(&*tx)
            .await
        {
            result = Err(e);
            break;
        }
    }

    match result {
        Ok(()) => tx.commit().await?,
        Err(e) => {
            tx.rollback().await?;
            return Err(e.into());
        }
    }

    Ok(changes.len() as u64)
}

#[cfg(test)]
// The two-artist library's tracks are FLAC, which only parses with `format-flac`.
#[cfg_attr(not(feature = "format-flac"), allow(dead_code))]
mod tests {
    use std::sync::Arc;

    use moosicbox_music_api_models::{AlbumFilters, AlbumsRequest};

    use switchy_database::sql_interval::SqlInterval;

    use super::*;

    async fn library() -> LibraryDatabase {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        moosicbox_schema::migrate_library_sqlite(&*db)
            .await
            .unwrap();
        LibraryDatabase::from(Arc::new(db))
    }

    async fn insert(db: &LibraryDatabase, table: &str, values: Vec<(&str, DatabaseValue)>) -> u64 {
        let row = db
            .insert(table)
            .values(values)
            .execute(&**db)
            .await
            .unwrap();
        row.to_value("id").unwrap()
    }

    /// A library of two artists: "First" with the album "One" (tracks "a"
    /// and "b") and "Second" with the album "Two" (track "c").
    struct Library {
        db: LibraryDatabase,
        first: u64,
        one: u64,
        a: u64,
    }

    async fn two_artists() -> Library {
        let db = library().await;
        let mut ids = vec![];

        for (artist, album, tracks) in
            [("First", "One", &["a", "b"][..]), ("Second", "Two", &["c"])]
        {
            let artist_id = insert(&db, "artists", vec![("title", artist.into())]).await;
            #[allow(clippy::cast_possible_wrap)]
            let album_id = insert(
                &db,
                "albums",
                vec![
                    ("title", album.into()),
                    ("artist_id", DatabaseValue::Int64(artist_id as i64)),
                ],
            )
            .await;

            for (number, title) in tracks.iter().enumerate() {
                #[allow(clippy::cast_possible_wrap)]
                let track_id = insert(
                    &db,
                    "tracks",
                    vec![
                        ("title", (*title).into()),
                        ("album_id", DatabaseValue::Int64(album_id as i64)),
                        ("number", DatabaseValue::Int64(number as i64 + 1)),
                        ("duration", DatabaseValue::Real64(60.0)),
                        ("file", format!("/music/{title}.flac").into()),
                        ("format", "FLAC".into()),
                    ],
                )
                .await;
                #[allow(clippy::cast_possible_wrap)]
                insert(
                    &db,
                    "track_sizes",
                    vec![
                        ("track_id", DatabaseValue::Int64(track_id as i64)),
                        ("format", "FLAC".into()),
                        ("bytes", DatabaseValue::Int64(1)),
                    ],
                )
                .await;
                ids.push((artist_id, album_id, track_id));
            }
        }

        Library {
            db,
            first: ids[0].0,
            one: ids[0].1,
            a: ids[0].2,
        }
    }

    async fn artists(db: &LibraryDatabase) -> Vec<String> {
        let mut titles = get_artists(db)
            .await
            .unwrap()
            .into_iter()
            .map(|x| x.title)
            .collect::<Vec<_>>();
        titles.sort();
        titles
    }

    async fn albums(db: &LibraryDatabase, hidden: Hidden) -> Vec<String> {
        let mut titles = get_albums(db, hidden)
            .await
            .unwrap()
            .into_iter()
            .map(|x| x.title)
            .collect::<Vec<_>>();
        titles.sort();
        titles
    }

    fn titles(tracks: Vec<LibraryTrack>) -> Vec<String> {
        let mut titles = tracks.into_iter().map(|x| x.title).collect::<Vec<_>>();
        titles.sort();
        titles
    }

    async fn all_tracks(db: &LibraryDatabase) -> Vec<String> {
        titles(get_tracks(db, None).await.unwrap())
    }

    #[cfg(feature = "format-flac")]
    #[test_log::test(switchy_async::test)]
    async fn test_a_hidden_track_is_left_out_of_listings_but_found_by_id() {
        let Library { db, one, a, .. } = two_artists().await;

        assert!(set_hidden(&db, HiddenKind::Track, a, true).await.unwrap());

        assert_eq!(all_tracks(&db).await, ["b", "c"]);
        assert_eq!(
            titles(get_album_tracks(&db, &one.into()).await.unwrap()),
            ["b"]
        );
        assert_eq!(
            titles(get_tracks(&db, Some(&[a.into()])).await.unwrap()),
            ["a"]
        );
        assert_eq!(titles(get_hidden_tracks(&db).await.unwrap()), ["a"]);
        assert_eq!(albums(&db, Hidden::Exclude).await, ["One", "Two"]);

        assert!(set_hidden(&db, HiddenKind::Track, a, false).await.unwrap());
        assert_eq!(all_tracks(&db).await, ["a", "b", "c"]);
        assert_eq!(get_hidden_tracks(&db).await.unwrap().len(), 0);
    }

    #[cfg(feature = "format-flac")]
    #[test_log::test(switchy_async::test)]
    async fn test_a_hidden_album_hides_its_tracks_but_still_opens() {
        let Library { db, first, one, .. } = two_artists().await;

        set_hidden(&db, HiddenKind::Album, one, true).await.unwrap();

        assert_eq!(albums(&db, Hidden::Exclude).await, ["Two"]);
        assert_eq!(albums(&db, Hidden::ExcludeOwn).await, ["Two"]);
        assert_eq!(albums(&db, Hidden::Include).await, ["One", "Two"]);
        assert_eq!(
            get_artist_albums(&db, &first.into()).await.unwrap().len(),
            0
        );
        assert_eq!(all_tracks(&db).await, ["c"]);
        assert_eq!(
            titles(get_album_tracks(&db, &one.into()).await.unwrap()),
            ["a", "b"]
        );
        let hidden = get_hidden_albums(&db).await.unwrap();
        assert_eq!(hidden.len(), 1);
        assert_eq!(
            (hidden[0].title.as_str(), hidden[0].artist.as_str()),
            ("One", "First")
        );
        assert_eq!(artists(&db).await, ["First", "Second"]);
    }

    #[cfg(feature = "format-flac")]
    #[test_log::test(switchy_async::test)]
    async fn test_a_hidden_artist_hides_their_albums_and_tracks() {
        let Library { db, first, .. } = two_artists().await;

        set_hidden(&db, HiddenKind::Artist, first, true)
            .await
            .unwrap();

        assert_eq!(artists(&db).await, ["Second"]);
        assert_eq!(albums(&db, Hidden::Exclude).await, ["Two"]);
        assert_eq!(albums(&db, Hidden::ExcludeOwn).await, ["One", "Two"]);
        assert_eq!(all_tracks(&db).await, ["c"]);
        assert_eq!(
            get_artist_albums(&db, &first.into()).await.unwrap().len(),
            1
        );
        let hidden = get_hidden_artists(&db).await.unwrap();
        assert_eq!(hidden.len(), 1);
        assert_eq!(hidden[0].title, "First");
        // Only the artist is hidden themselves
        assert_eq!(get_hidden_albums(&db).await.unwrap().len(), 0);

        set_hidden(&db, HiddenKind::Artist, first, false)
            .await
            .unwrap();
        assert_eq!(artists(&db).await, ["First", "Second"]);
        assert_eq!(all_tracks(&db).await, ["a", "b", "c"]);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_an_artist_s_page_lists_their_albums_while_they_re_hidden() {
        let Library { db, first, .. } = two_artists().await;
        set_hidden(&db, HiddenKind::Artist, first, true)
            .await
            .unwrap();

        let titles = |request| {
            let db = db.clone();
            async move {
                crate::favorite_albums(&db, &request)
                    .await
                    .unwrap()
                    .items()
                    .iter()
                    .map(|x| x.title.clone())
                    .collect::<Vec<_>>()
            }
        };

        assert_eq!(titles(AlbumsRequest::default()).await, ["Two"]);
        assert_eq!(
            titles(AlbumsRequest {
                filters: Some(AlbumFilters {
                    artist_id: Some(first.into()),
                    ..AlbumFilters::default()
                }),
                ..AlbumsRequest::default()
            })
            .await,
            ["One"]
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn test_hiding_something_that_isn_t_there_finds_nothing() {
        let db = library().await;

        assert!(!set_hidden(&db, HiddenKind::Album, 404, true).await.unwrap());
    }

    async fn count(db: &LibraryDatabase, table: &str) -> usize {
        db.select(table).execute(&**db).await.unwrap().len()
    }

    /// Makes the missing track `id` look like it went missing `days` ago.
    async fn missing_for(db: &LibraryDatabase, id: u64, days: i32) {
        db.update("tracks")
            .value(
                "missing_since",
                DatabaseValue::NowPlus(SqlInterval::from_days(-days)),
            )
            .where_eq("id", id)
            .execute(&**db)
            .await
            .unwrap();
    }

    /// Marks the tracks with `ids` missing, or found again.
    async fn mark_missing(db: &LibraryDatabase, ids: &[u64], missing: bool) -> usize {
        let mut tracks = get_local_track_files(db).await.unwrap();
        tracks.retain(|track| ids.contains(&track.id));
        set_tracks_missing(db, &tracks, missing).await.unwrap()
    }

    /// A scan that listed the tracks before another one moved one of them
    /// doesn't take that for missing.
    #[test_log::test(switchy_async::test)]
    async fn test_a_track_moved_in_the_meantime_doesnt_go_missing() {
        let Library { db, .. } = two_artists().await;
        let listed = get_local_track_files(&db).await.unwrap();
        // More than fit in one query, with the real ones on both sides
        let mut many = (1000..1500)
            .map(|id| LocalTrackFile {
                id,
                file: format!("/gone/{id}.flac"),
                ..listed[0].clone()
            })
            .collect::<Vec<_>>();
        many.insert(0, listed[0].clone());
        many.extend_from_slice(&listed[1..]);

        set_track_file(&db, listed[0].id, "/elsewhere/a.flac")
            .await
            .unwrap();
        assert_eq!(set_tracks_missing(&db, &many, true).await.unwrap(), 2);
        let missing = async || {
            get_local_track_files(&db)
                .await
                .unwrap()
                .into_iter()
                .map(|track| track.missing)
                .collect::<Vec<_>>()
        };
        assert_eq!(missing().await, [false, true, true]);

        assert_eq!(set_tracks_missing(&db, &many, false).await.unwrap(), 2);
        assert_eq!(missing().await, [false, false, false]);
    }

    /// The IDs of the tracks "a", "b" and "c".
    async fn track_ids(db: &LibraryDatabase) -> Vec<u64> {
        get_local_track_files(db)
            .await
            .unwrap()
            .into_iter()
            .map(|x| x.id)
            .collect()
    }

    #[cfg(feature = "format-flac")]
    #[test_log::test(switchy_async::test)]
    async fn test_a_missing_track_is_left_out_of_listings_but_found_by_id() {
        let Library { db, one, a, .. } = two_artists().await;

        assert_eq!(mark_missing(&db, &[a], true).await, 1);
        // Marking it again changes nothing
        assert_eq!(mark_missing(&db, &[a], true).await, 0);

        assert_eq!(all_tracks(&db).await, ["b", "c"]);
        assert_eq!(count_tracks(&db, None, Hidden::Include).await.unwrap(), 2);
        assert_eq!(
            titles(get_album_tracks(&db, &one.into()).await.unwrap()),
            ["b"]
        );
        assert_eq!(count_album_tracks(&db, &one.into()).await.unwrap(), 1);
        assert_eq!(
            titles(get_tracks(&db, Some(&[a.into()])).await.unwrap()),
            ["a"]
        );
        assert_eq!(albums(&db, Hidden::Exclude).await, ["One", "Two"]);
        assert_eq!(artists(&db).await, ["First", "Second"]);
        let files = get_local_track_files(&db).await.unwrap();
        assert_eq!(
            files.iter().map(|x| x.missing).collect::<Vec<_>>(),
            [true, false, false]
        );

        assert_eq!(mark_missing(&db, &[a], false).await, 1);
        assert_eq!(all_tracks(&db).await, ["a", "b", "c"]);
    }

    #[cfg(feature = "format-flac")]
    #[test_log::test(switchy_async::test)]
    async fn test_an_album_whose_tracks_are_all_missing_drops_out_with_its_artist() {
        let Library {
            db, first, one, a, ..
        } = two_artists().await;
        let ids = track_ids(&db).await;

        mark_missing(&db, &ids[..2], true).await;

        assert_eq!(all_tracks(&db).await, ["c"]);
        for hidden in [Hidden::Exclude, Hidden::ExcludeOwn, Hidden::Include] {
            assert_eq!(albums(&db, hidden).await, ["Two"]);
        }
        assert_eq!(artists(&db).await, ["Second"]);
        assert_eq!(count_artists(&db, Hidden::Include).await.unwrap(), 1);
        assert_eq!(
            count_albums(&db, &AlbumsFilter::default()).await.unwrap(),
            1
        );
        assert_eq!(count_artist_albums(&db, &first.into()).await.unwrap(), 0);
        // It still opens by its ID, with what it was
        let opened = get_albums_by_ids(&db, &[one]).await.unwrap();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].title, "One");
        assert!(
            get_artist(&db, ApiSource::library_ref(), &first.into())
                .await
                .unwrap()
                .is_some()
        );

        // One track coming back brings back the album and the artist
        mark_missing(&db, &[a], false).await;
        assert_eq!(albums(&db, Hidden::Exclude).await, ["One", "Two"]);
        assert_eq!(artists(&db).await, ["First", "Second"]);
        assert_eq!(
            titles(get_album_tracks(&db, &one.into()).await.unwrap()),
            ["a"]
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn test_purging_deletes_long_missing_tracks_and_what_they_leave_empty() {
        let Library { db, .. } = two_artists().await;
        let ids = track_ids(&db).await;
        let (a, b) = (ids[0], ids[1]);

        mark_missing(&db, &[a, b], true).await;
        // Missing only since now, nothing is old enough
        assert_eq!(
            purge_missing_tracks(&db, 30).await.unwrap(),
            RemovedItems::default()
        );
        assert_eq!(count(&db, "tracks").await, 3);

        missing_for(&db, a, 40).await;
        missing_for(&db, b, 10).await;
        assert_eq!(
            purge_missing_tracks(&db, 30).await.unwrap(),
            RemovedItems {
                tracks: 1,
                ..RemovedItems::default()
            }
        );
        assert_eq!(count(&db, "track_sizes").await, 2);
        assert_eq!(count(&db, "albums").await, 2);

        missing_for(&db, b, 31).await;
        assert_eq!(
            purge_missing_tracks(&db, 30).await.unwrap(),
            RemovedItems {
                artists: 1,
                albums: 1,
                tracks: 1,
            }
        );
        assert_eq!(count(&db, "tracks").await, 1);
        assert_eq!(count(&db, "track_sizes").await, 1);
        assert_eq!(artists(&db).await, ["Second"]);
        assert_eq!(albums(&db, Hidden::Include).await, ["Two"]);
    }

    #[test_log::test(switchy_async::test)]
    async fn test_removing_an_album_keeps_an_artist_with_other_albums() {
        let Library { db, first, one, .. } = two_artists().await;
        #[allow(clippy::cast_possible_wrap)]
        let other = insert(
            &db,
            "albums",
            vec![
                ("title", "Other".into()),
                ("artist_id", DatabaseValue::Int64(first as i64)),
            ],
        )
        .await;

        let item = get_library_item(&db, LibraryItemKind::Album, one)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.files(), ["/music/a.flac", "/music/b.flac"]);
        let removed = remove_library_item(&db, &item, &item.files())
            .await
            .unwrap();
        assert_eq!(
            removed,
            RemovedItems {
                artists: 0,
                albums: 1,
                tracks: 2,
            }
        );
        assert_eq!(artists(&db).await, ["First", "Second"]);
        assert_eq!(
            get_excluded_files(&db).await.unwrap(),
            ["/music/a.flac", "/music/b.flac"]
        );

        // The artist then goes with their last album
        let item = get_library_item(&db, LibraryItemKind::Artist, first)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.albums, [other]);
        assert_eq!(
            remove_library_item(&db, &item, &[]).await.unwrap(),
            RemovedItems {
                artists: 1,
                albums: 1,
                tracks: 0,
            }
        );
        assert_eq!(artists(&db).await, ["Second"]);
        assert!(
            get_library_item(&db, LibraryItemKind::Artist, first)
                .await
                .unwrap()
                .is_none()
        );
    }
}
