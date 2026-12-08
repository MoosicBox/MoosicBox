//! Database operations for the library's videos, channels, and video playlists.
//!
//! Each row is a library item with a library id. Its ids at the sources it was added
//! from are `api_sources` rows whose `entity_type` is the item's table (see
//! [`VideoItemKind::table`]), with a JSON copy in the row's own `api_sources` column. A
//! video's channel and a playlist's owner are library channels. A playlist's videos are
//! `video_playlist_items` rows, by position.
//!
//! A video or channel is *saved* when the user added it themselves, rather than with
//! a playlist (its videos) or a video (its channel). The library's videos and channels
//! are the saved ones; a channel's videos and a playlist's videos are all the library
//! has of them.
//!
//! Listings leave out hidden items and put the most recently added first. Items asked
//! for by id come back whether they're hidden or not.

use std::{collections::BTreeSet, future::Future, pin::Pin};

use moosicbox_json_utils::{ToValueType, database::DatabaseFetchError, database::ToValue as _};
use moosicbox_music_models::{ApiSource, ApiSources, id::Id};
use moosicbox_video_models::{Channel, ChannelRef, Video, VideoPlaylist, VideoSource};
use switchy_database::{
    Database, DatabaseValue, boxed,
    profiles::LibraryDatabase,
    query::{
        FilterableQuery as _, SelectQuery, SortDirection, count_all, identifier, qualified_column,
        select,
    },
};

/// The kinds of video items the library keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum VideoItemKind {
    /// A video (`videos`).
    Video,
    /// A channel (`channels`).
    Channel,
    /// A video playlist (`video_playlists`).
    VideoPlaylist,
}

impl VideoItemKind {
    /// The table this kind of item is kept in, which is also its `api_sources`
    /// `entity_type`.
    #[must_use]
    pub const fn table(self) -> &'static str {
        match self {
            Self::Video => "videos",
            Self::Channel => "channels",
            Self::VideoPlaylist => "video_playlists",
        }
    }
}

impl std::fmt::Display for VideoItemKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Video => "video",
            Self::Channel => "channel",
            Self::VideoPlaylist => "video playlist",
        })
    }
}

/// How many ids go in one `IN (...)` list.
const IDS_PER_QUERY: usize = 500;

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Runs `f` in a transaction: all of it happens, or none of it.
async fn in_transaction<T: Send>(
    db: &LibraryDatabase,
    f: impl for<'a> FnOnce(&'a dyn Database) -> BoxFuture<'a, Result<T, DatabaseFetchError>> + Send,
) -> Result<T, DatabaseFetchError> {
    let tx = db.begin_transaction().await?;
    match f(&*tx).await {
        Ok(value) => {
            tx.commit().await?;
            Ok(value)
        }
        Err(e) => {
            tx.rollback().await?;
            Err(e)
        }
    }
}

/// A kind's rows that are listed: the ones that aren't hidden.
fn listed(kind: VideoItemKind) -> SelectQuery<'static> {
    select(kind.table()).where_eq(format!("{}.hidden", kind.table()), 0_i64)
}

/// A kind's rows that are listed at the top of the library: the saved, unhidden
/// videos and channels, and the unhidden playlists.
fn saved(kind: VideoItemKind) -> SelectQuery<'static> {
    match kind {
        VideoItemKind::Video | VideoItemKind::Channel => {
            listed(kind).where_eq(format!("{}.saved", kind.table()), 1_i64)
        }
        VideoItemKind::VideoPlaylist => listed(kind),
    }
}

/// The first `limit` rows of `query` (all without a limit), most recently added first.
async fn first_rows<T>(
    db: &LibraryDatabase,
    query: SelectQuery<'static>,
    table: &str,
    limit: Option<usize>,
) -> Result<Vec<T>, DatabaseFetchError>
where
    for<'a> &'a switchy_database::Row: ToValueType<T>,
{
    let query = query.sort(format!("{table}.id"), SortDirection::Desc);
    let query = match limit {
        Some(limit) => query.limit(limit),
        None => query,
    };
    let rows = query.execute(&**db).await?;
    Ok(rows
        .iter()
        .map(ToValueType::to_value_type)
        .collect::<Result<Vec<T>, _>>()?)
}

async fn count_rows(
    db: &LibraryDatabase,
    query: SelectQuery<'static>,
) -> Result<u64, DatabaseFetchError> {
    let row = query
        .project_as(count_all(), "count")
        .execute_first(&**db)
        .await?
        .ok_or(DatabaseFetchError::InvalidRequest)?;
    Ok(row.to_value("count")?)
}

async fn get_row<T>(
    db: &LibraryDatabase,
    kind: VideoItemKind,
    id: u64,
) -> Result<Option<T>, DatabaseFetchError>
where
    for<'a> &'a switchy_database::Row: ToValueType<T>,
{
    Ok(db
        .select(kind.table())
        .where_eq("id", id)
        .execute_first(&**db)
        .await?
        .as_ref()
        .map(ToValueType::to_value_type)
        .transpose()?)
}

/// Retrieves the video with library `id`, hidden or not.
///
/// # Errors
///
/// * If there was a database error
/// * If the row isn't a valid video
pub async fn get_video(db: &LibraryDatabase, id: u64) -> Result<Option<Video>, DatabaseFetchError> {
    get_row(db, VideoItemKind::Video, id).await
}

/// Retrieves the videos with library `ids`, hidden or not, in the order of `ids`.
/// Ids without a video are left out.
///
/// # Errors
///
/// * If there was a database error
/// * If a row isn't a valid video
pub async fn get_videos_by_ids(
    db: &LibraryDatabase,
    ids: &[u64],
) -> Result<Vec<Video>, DatabaseFetchError> {
    let mut found = vec![];
    for chunk in ids.chunks(IDS_PER_QUERY) {
        let rows = db
            .select("videos")
            .where_in("id", chunk.to_vec())
            .execute(&**db)
            .await?;
        for row in &rows {
            found.push(ToValueType::<Video>::to_value_type(row)?);
        }
    }
    Ok(ids
        .iter()
        .filter_map(|id| found.iter().find(|x| x.id == Id::Number(*id)).cloned())
        .collect())
}

/// Retrieves the first `limit` saved, unhidden videos (all without a limit), most
/// recently added first.
///
/// # Errors
///
/// * If there was a database error
/// * If a row isn't a valid video
pub async fn get_first_videos(
    db: &LibraryDatabase,
    limit: Option<usize>,
) -> Result<Vec<Video>, DatabaseFetchError> {
    first_rows(db, saved(VideoItemKind::Video), "videos", limit).await
}

/// Counts the videos [`get_first_videos`] lists.
///
/// # Errors
///
/// * If there was a database error
pub async fn count_videos(db: &LibraryDatabase) -> Result<u64, DatabaseFetchError> {
    count_rows(db, saved(VideoItemKind::Video)).await
}

/// The listed videos that are downloaded: the ones with a file.
fn downloaded_videos() -> SelectQuery<'static> {
    listed(VideoItemKind::Video).where_not_eq("videos.file", DatabaseValue::Null)
}

/// Retrieves the first `limit` unhidden videos that are downloaded (have a file; all
/// without a limit), most recently added first.
///
/// # Errors
///
/// * If there was a database error
/// * If a row isn't a valid video
pub async fn get_first_downloaded_videos(
    db: &LibraryDatabase,
    limit: Option<usize>,
) -> Result<Vec<Video>, DatabaseFetchError> {
    first_rows(db, downloaded_videos(), "videos", limit).await
}

/// Counts the videos [`get_first_downloaded_videos`] lists.
///
/// # Errors
///
/// * If there was a database error
pub async fn count_downloaded_videos(db: &LibraryDatabase) -> Result<u64, DatabaseFetchError> {
    count_rows(db, downloaded_videos()).await
}

fn channel_videos(channel_id: u64) -> SelectQuery<'static> {
    listed(VideoItemKind::Video).where_eq("channel_id", channel_id)
}

/// Retrieves the first `limit` listed videos of the library channel `channel_id` (all
/// without a limit), most recently added first.
///
/// # Errors
///
/// * If there was a database error
/// * If a row isn't a valid video
pub async fn get_first_channel_videos(
    db: &LibraryDatabase,
    channel_id: u64,
    limit: Option<usize>,
) -> Result<Vec<Video>, DatabaseFetchError> {
    first_rows(db, channel_videos(channel_id), "videos", limit).await
}

/// Counts the videos [`get_first_channel_videos`] lists.
///
/// # Errors
///
/// * If there was a database error
pub async fn count_channel_videos(
    db: &LibraryDatabase,
    channel_id: u64,
) -> Result<u64, DatabaseFetchError> {
    count_rows(db, channel_videos(channel_id)).await
}

/// Retrieves the channel with library `id`, hidden or not.
///
/// # Errors
///
/// * If there was a database error
/// * If the row isn't a valid channel
pub async fn get_channel(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Option<Channel>, DatabaseFetchError> {
    get_row(db, VideoItemKind::Channel, id).await
}

/// Retrieves the first `limit` saved, unhidden channels (all without a limit), most
/// recently added first.
///
/// # Errors
///
/// * If there was a database error
/// * If a row isn't a valid channel
pub async fn get_first_channels(
    db: &LibraryDatabase,
    limit: Option<usize>,
) -> Result<Vec<Channel>, DatabaseFetchError> {
    first_rows(db, saved(VideoItemKind::Channel), "channels", limit).await
}

/// Counts the channels [`get_first_channels`] lists.
///
/// # Errors
///
/// * If there was a database error
pub async fn count_channels(db: &LibraryDatabase) -> Result<u64, DatabaseFetchError> {
    count_rows(db, saved(VideoItemKind::Channel)).await
}

/// Retrieves the video playlist with library `id`, hidden or not.
///
/// # Errors
///
/// * If there was a database error
/// * If the row isn't a valid playlist
pub async fn get_video_playlist(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Option<VideoPlaylist>, DatabaseFetchError> {
    get_row(db, VideoItemKind::VideoPlaylist, id).await
}

/// Retrieves the first `limit` listed video playlists (all without a limit), most
/// recently added first.
///
/// # Errors
///
/// * If there was a database error
/// * If a row isn't a valid playlist
pub async fn get_first_video_playlists(
    db: &LibraryDatabase,
    limit: Option<usize>,
) -> Result<Vec<VideoPlaylist>, DatabaseFetchError> {
    first_rows(
        db,
        listed(VideoItemKind::VideoPlaylist),
        "video_playlists",
        limit,
    )
    .await
}

/// Counts the playlists [`get_first_video_playlists`] lists.
///
/// # Errors
///
/// * If there was a database error
pub async fn count_video_playlists(db: &LibraryDatabase) -> Result<u64, DatabaseFetchError> {
    count_rows(db, listed(VideoItemKind::VideoPlaylist)).await
}

fn channel_playlists(channel_id: u64) -> SelectQuery<'static> {
    listed(VideoItemKind::VideoPlaylist).where_eq("owner_channel_id", channel_id)
}

/// Retrieves the first `limit` listed playlists the library channel `channel_id` owns
/// (all without a limit), most recently added first.
///
/// # Errors
///
/// * If there was a database error
/// * If a row isn't a valid playlist
pub async fn get_first_channel_playlists(
    db: &LibraryDatabase,
    channel_id: u64,
    limit: Option<usize>,
) -> Result<Vec<VideoPlaylist>, DatabaseFetchError> {
    first_rows(db, channel_playlists(channel_id), "video_playlists", limit).await
}

/// Counts the playlists [`get_first_channel_playlists`] lists.
///
/// # Errors
///
/// * If there was a database error
pub async fn count_channel_playlists(
    db: &LibraryDatabase,
    channel_id: u64,
) -> Result<u64, DatabaseFetchError> {
    count_rows(db, channel_playlists(channel_id)).await
}

/// A playlist's listed videos, joined with their items.
fn playlist_items(playlist_id: u64) -> SelectQuery<'static> {
    listed(VideoItemKind::Video)
        .join(
            "video_playlist_items",
            (
                qualified_column("video_playlist_items", "video_id"),
                qualified_column("videos", "id"),
            ),
        )
        .where_eq("video_playlist_items.playlist_id", playlist_id)
}

/// Retrieves the first `limit` listed videos of the library playlist `playlist_id`
/// (all without a limit), in the playlist's order.
///
/// # Errors
///
/// * If there was a database error
/// * If a row isn't a valid video
pub async fn get_first_video_playlist_items(
    db: &LibraryDatabase,
    playlist_id: u64,
    limit: Option<usize>,
) -> Result<Vec<Video>, DatabaseFetchError> {
    let query = playlist_items(playlist_id)
        .columns(&["videos.*"])
        .sort("video_playlist_items.position", SortDirection::Asc);
    let query = match limit {
        Some(limit) => query.limit(limit),
        None => query,
    };
    let rows = query.execute(&**db).await?;
    Ok(rows
        .iter()
        .map(ToValueType::to_value_type)
        .collect::<Result<Vec<Video>, _>>()?)
}

/// Counts the videos [`get_first_video_playlist_items`] lists.
///
/// # Errors
///
/// * If there was a database error
pub async fn count_video_playlist_items(
    db: &LibraryDatabase,
    playlist_id: u64,
) -> Result<u64, DatabaseFetchError> {
    count_rows(db, playlist_items(playlist_id)).await
}

/// The library ids of the videos in the playlist `playlist_id`, in order, hidden or
/// not.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_video_playlist_video_ids(
    db: &LibraryDatabase,
    playlist_id: u64,
) -> Result<Vec<u64>, DatabaseFetchError> {
    let rows = db
        .select("video_playlist_items")
        .columns(&["video_id"])
        .where_eq("playlist_id", playlist_id)
        .sort("position", SortDirection::Asc)
        .execute(&**db)
        .await?;
    Ok(rows
        .iter()
        .map(|row| row.to_value("video_id"))
        .collect::<Result<Vec<u64>, _>>()?)
}

/// Which of the videos `video_ids` are in a library playlist other than
/// `playlist_id`.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_videos_in_other_playlists(
    db: &LibraryDatabase,
    playlist_id: u64,
    video_ids: &[u64],
) -> Result<BTreeSet<u64>, DatabaseFetchError> {
    let mut found = BTreeSet::new();
    for chunk in video_ids.chunks(IDS_PER_QUERY) {
        let rows = db
            .select("video_playlist_items")
            .columns(&["video_id"])
            .where_in("video_id", chunk.to_vec())
            .where_not_eq("playlist_id", playlist_id)
            .execute(&**db)
            .await?;
        for row in &rows {
            found.insert(row.to_value("video_id")?);
        }
    }
    Ok(found)
}

/// Which of the library videos `video_ids` are saved.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_saved_video_ids(
    db: &LibraryDatabase,
    video_ids: &[u64],
) -> Result<BTreeSet<u64>, DatabaseFetchError> {
    let mut found = BTreeSet::new();
    for chunk in video_ids.chunks(IDS_PER_QUERY) {
        let rows = db
            .select("videos")
            .columns(&["id"])
            .where_in("id", chunk.to_vec())
            .where_eq("saved", 1_i64)
            .execute(&**db)
            .await?;
        for row in &rows {
            found.insert(row.to_value("id")?);
        }
    }
    Ok(found)
}

/// The library id of the `kind` item whose id at `source` is `source_id`.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_video_item_id_from_source(
    db: &LibraryDatabase,
    kind: VideoItemKind,
    source: &ApiSource,
    source_id: &Id,
) -> Result<Option<u64>, DatabaseFetchError> {
    Ok(db
        .select("api_sources")
        .columns(&["entity_id"])
        .where_eq("entity_type", kind.table())
        .where_eq("source", source.as_ref())
        .where_eq("source_id", source_id.to_string())
        .execute_first(&**db)
        .await?
        .map(|row| row.to_value("entity_id"))
        .transpose()?)
}

/// The ids at their sources of an item from `api_source` whose id there is `id`: that
/// id plus the other sources' ids it knows. The library's own id isn't one.
fn source_ids(api_source: &ApiSource, id: &Id, sources: &ApiSources) -> ApiSources {
    let mut ids = ApiSources::default();
    for api_id in sources {
        if !api_id.source.is_library() {
            ids.add_source(api_id.source.clone(), api_id.id.clone());
        }
    }
    if !api_source.is_library() {
        ids.remove_source(api_source);
        ids.add_source(api_source.clone(), id.clone());
    }
    ids
}

fn json(value: &impl serde::Serialize) -> Result<String, DatabaseFetchError> {
    serde_json::to_string(value)
        .map_err(|e| moosicbox_json_utils::ParseError::Parse(e.to_string()).into())
}

fn optional_json(
    value: Option<&impl serde::Serialize>,
) -> Result<DatabaseValue, DatabaseFetchError> {
    Ok(match value {
        Some(value) => DatabaseValue::String(json(value)?),
        None => DatabaseValue::Null,
    })
}

fn optional_string(value: Option<&String>) -> DatabaseValue {
    value.map_or(DatabaseValue::Null, |x| DatabaseValue::String(x.clone()))
}

#[allow(clippy::cast_possible_wrap)]
fn optional_count(value: Option<u64>) -> DatabaseValue {
    value.map_or(DatabaseValue::Null, |x| DatabaseValue::Int64(x as i64))
}

/// A library channel reference's id column and title column values.
fn channel_columns(
    channel: Option<&ChannelRef>,
) -> Result<(DatabaseValue, DatabaseValue), DatabaseFetchError> {
    Ok(match channel {
        Some(channel) => (
            DatabaseValue::UInt64(
                u64::try_from(channel.id.clone())
                    .map_err(|e| moosicbox_json_utils::ParseError::Parse(e.to_string()))?,
            ),
            DatabaseValue::String(channel.name.clone()),
        ),
        None => (DatabaseValue::Null, DatabaseValue::Null),
    })
}

/// Writes the `api_sources` rows of the `kind` item `id`.
async fn insert_api_sources(
    db: &dyn Database,
    kind: VideoItemKind,
    id: u64,
    ids: &ApiSources,
) -> Result<(), DatabaseFetchError> {
    let values = ids
        .iter()
        .map(|api_id| {
            vec![
                (
                    "entity_type",
                    DatabaseValue::String(kind.table().to_string()),
                ),
                ("entity_id", DatabaseValue::UInt64(id)),
                ("source", DatabaseValue::String(api_id.source.to_string())),
                ("source_id", DatabaseValue::String(api_id.id.to_string())),
            ]
        })
        .collect::<Vec<_>>();
    if values.is_empty() {
        return Ok(());
    }
    db.upsert_multi("api_sources")
        .unique(boxed![
            identifier("entity_type"),
            identifier("entity_id"),
            identifier("source"),
        ])
        .values(values)
        .execute(db)
        .await?;
    Ok(())
}

/// Inserts a row of `kind` with `values` and its `api_sources`, returning its library
/// id.
async fn insert_item(
    db: &LibraryDatabase,
    kind: VideoItemKind,
    mut values: Vec<(&'static str, DatabaseValue)>,
    ids: ApiSources,
) -> Result<u64, DatabaseFetchError> {
    values.push(("api_sources", DatabaseValue::String(json(&ids)?)));
    in_transaction(db, move |db| {
        Box::pin(async move {
            let mut insert = db.insert(kind.table());
            for (column, value) in values {
                insert = insert.value(column, value);
            }
            let id: u64 = insert.execute(db).await?.to_value("id")?;
            insert_api_sources(db, kind, id, &ids).await?;
            Ok(id)
        })
    })
    .await
}

/// Adds `channel`, a channel of the source `channel.api_source`, to the library and
/// links it to its id there. Returns its library id.
///
/// # Errors
///
/// * If there was a database error, in which case nothing is added
pub async fn add_channel(
    db: &LibraryDatabase,
    channel: &Channel,
    saved: bool,
) -> Result<u64, DatabaseFetchError> {
    insert_item(
        db,
        VideoItemKind::Channel,
        vec![
            ("title", DatabaseValue::String(channel.title.clone())),
            ("handle", optional_string(channel.handle.as_ref())),
            ("description", optional_string(channel.description.as_ref())),
            (
                "thumbnails",
                DatabaseValue::String(json(&channel.thumbnails)?),
            ),
            ("banner", optional_json(channel.banner.as_ref())?),
            ("subscriber_count", optional_count(channel.subscriber_count)),
            ("saved", DatabaseValue::Int64(i64::from(saved))),
            ("source", (&channel.source).into()),
        ],
        source_ids(&channel.api_source, &channel.id, &channel.sources),
    )
    .await
}

/// Adds `video`, a video of the source `video.api_source`, to the library and links it
/// to its id there. `channel` is its library channel. Returns its library id.
///
/// # Errors
///
/// * If `channel`'s id isn't a library id
/// * If there was a database error, in which case nothing is added
pub async fn add_video(
    db: &LibraryDatabase,
    video: &Video,
    channel: Option<&ChannelRef>,
    saved: bool,
) -> Result<u64, DatabaseFetchError> {
    let (channel_id, channel_title) = channel_columns(channel)?;
    insert_item(
        db,
        VideoItemKind::Video,
        vec![
            ("title", DatabaseValue::String(video.title.clone())),
            ("duration", DatabaseValue::Real64(video.duration)),
            ("channel_id", channel_id),
            ("channel_title", channel_title),
            (
                "published_at",
                video
                    .published_at
                    .map_or(DatabaseValue::Null, DatabaseValue::DateTime),
            ),
            ("description", optional_string(video.description.as_ref())),
            (
                "thumbnails",
                DatabaseValue::String(json(&video.thumbnails)?),
            ),
            ("view_count", optional_count(video.view_count)),
            ("is_live", DatabaseValue::Int64(i64::from(video.is_live))),
            ("saved", DatabaseValue::Int64(i64::from(saved))),
            ("source", (&video.source).into()),
        ],
        source_ids(&video.api_source, &video.id, &video.sources),
    )
    .await
}

/// Adds `playlist`, a playlist of the source `playlist.api_source`, to the library.
///
/// It is linked to its id there, and `owner` is its owner's library channel. Its videos
/// are set with [`set_video_playlist_items`]. Returns its library id.
///
/// # Errors
///
/// * If `owner`'s id isn't a library id
/// * If there was a database error, in which case nothing is added
pub async fn add_video_playlist(
    db: &LibraryDatabase,
    playlist: &VideoPlaylist,
    owner: Option<&ChannelRef>,
) -> Result<u64, DatabaseFetchError> {
    let (owner_id, owner_title) = channel_columns(owner)?;
    insert_item(
        db,
        VideoItemKind::VideoPlaylist,
        vec![
            ("title", DatabaseValue::String(playlist.title.clone())),
            (
                "description",
                optional_string(playlist.description.as_ref()),
            ),
            ("owner_channel_id", owner_id),
            ("owner_channel_title", owner_title),
            (
                "item_count",
                optional_count(playlist.item_count.map(u64::from)),
            ),
            (
                "thumbnails",
                DatabaseValue::String(json(&playlist.thumbnails)?),
            ),
            ("source", (&playlist.source).into()),
        ],
        source_ids(&playlist.api_source, &playlist.id, &playlist.sources),
    )
    .await
}

/// Updates the library playlist `id` with what its source says of it now: its title,
/// description, owner (`owner` is the owner's library channel), video count, and
/// thumbnails. Its `api_sources` stay.
///
/// # Errors
///
/// * If `owner`'s id isn't a library id
/// * If there was a database error
pub async fn update_video_playlist(
    db: &LibraryDatabase,
    id: u64,
    playlist: &VideoPlaylist,
    owner: Option<&ChannelRef>,
) -> Result<(), DatabaseFetchError> {
    let (owner_id, owner_title) = channel_columns(owner)?;
    db.update(VideoItemKind::VideoPlaylist.table())
        .value("title", DatabaseValue::String(playlist.title.clone()))
        .value(
            "description",
            optional_string(playlist.description.as_ref()),
        )
        .value("owner_channel_id", owner_id)
        .value("owner_channel_title", owner_title)
        .value(
            "item_count",
            optional_count(playlist.item_count.map(u64::from)),
        )
        .value(
            "thumbnails",
            DatabaseValue::String(json(&playlist.thumbnails)?),
        )
        .value("updated", DatabaseValue::Now)
        .where_eq("id", id)
        .execute(&**db)
        .await?;
    Ok(())
}

/// Makes the library videos `video_ids`, in that order, what the library playlist
/// `playlist_id` holds.
///
/// # Errors
///
/// * If there was a database error, in which case nothing changes
pub async fn set_video_playlist_items(
    db: &LibraryDatabase,
    playlist_id: u64,
    video_ids: &[u64],
) -> Result<(), DatabaseFetchError> {
    let video_ids = video_ids.to_vec();
    in_transaction(db, move |db| {
        Box::pin(async move {
            db.delete("video_playlist_items")
                .where_eq("playlist_id", playlist_id)
                .execute(db)
                .await?;
            for (chunk_index, chunk) in video_ids.chunks(IDS_PER_QUERY).enumerate() {
                let values = chunk
                    .iter()
                    .enumerate()
                    .map(|(index, video_id)| {
                        vec![
                            ("playlist_id", DatabaseValue::UInt64(playlist_id)),
                            ("video_id", DatabaseValue::UInt64(*video_id)),
                            (
                                "position",
                                DatabaseValue::UInt64((chunk_index * IDS_PER_QUERY + index) as u64),
                            ),
                        ]
                    })
                    .collect::<Vec<_>>();
                db.upsert_multi("video_playlist_items")
                    .unique(boxed![identifier("playlist_id"), identifier("position")])
                    .values(values)
                    .execute(db)
                    .await?;
            }
            Ok(())
        })
    })
    .await
}

/// Marks the video or channel `id` as one the user saved, or not. Returns whether there
/// is such an item. Playlists are always saved.
///
/// # Errors
///
/// * If there was a database error
pub async fn set_video_item_saved(
    db: &LibraryDatabase,
    kind: VideoItemKind,
    id: u64,
    saved: bool,
) -> Result<bool, DatabaseFetchError> {
    if kind == VideoItemKind::VideoPlaylist {
        return Ok(get_video_playlist(db, id).await?.is_some());
    }
    Ok(!db
        .update(kind.table())
        .value("saved", i64::from(saved))
        .where_eq("id", id)
        .execute(&**db)
        .await?
        .is_empty())
}

/// Links the library video `id` to its downloaded file at `path`.
///
/// The library plays it from there, so its source becomes [`VideoSource::Local`] (its
/// ids at the sources it was added from stay). Returns whether there is such a video.
///
/// # Errors
///
/// * If there was a database error
pub async fn set_video_file(
    db: &LibraryDatabase,
    id: u64,
    path: &str,
) -> Result<bool, DatabaseFetchError> {
    Ok(!db
        .update("videos")
        .value("file", path)
        .value("source", DatabaseValue::from(&VideoSource::Local))
        .where_eq("id", id)
        .execute(&**db)
        .await?
        .is_empty())
}

/// The downloaded file of the library video `id`, if it has one (see
/// [`set_video_file`]).
///
/// # Errors
///
/// * If there was a database error
pub async fn get_video_file(
    db: &LibraryDatabase,
    id: u64,
) -> Result<Option<String>, DatabaseFetchError> {
    Ok(select("videos")
        .columns(&["file"])
        .where_eq("id", id)
        .execute_first(&**db)
        .await?
        .map(|row| row.to_value::<Option<String>>("file"))
        .transpose()?
        .flatten())
}

/// The downloaded files of every library video that has one, hidden or not: files that
/// are videos' audio rather than music.
///
/// # Errors
///
/// * If there was a database error
pub async fn get_video_files(db: &LibraryDatabase) -> Result<Vec<String>, DatabaseFetchError> {
    select("videos")
        .columns(&["file"])
        .where_not_eq("file", DatabaseValue::Null)
        .sort("id", SortDirection::Asc)
        .execute(&**db)
        .await?
        .iter()
        .map(|row| Ok(row.to_value("file")?))
        .collect()
}

/// Whether the library `kind` item `id` is saved (added by the user themselves, hidden
/// or not). Playlists are always saved, so a playlist is saved when it exists.
///
/// # Errors
///
/// * If there was a database error
pub async fn is_video_item_saved(
    db: &LibraryDatabase,
    kind: VideoItemKind,
    id: u64,
) -> Result<bool, DatabaseFetchError> {
    let mut query = select(kind.table()).columns(&["id"]).where_eq("id", id);
    if kind != VideoItemKind::VideoPlaylist {
        query = query.where_eq("saved", 1_i64);
    }
    Ok(query.execute_first(&**db).await?.is_some())
}

/// Whether the library video `id` is in a library playlist.
///
/// # Errors
///
/// * If there was a database error
pub async fn is_video_in_a_playlist(
    db: &LibraryDatabase,
    id: u64,
) -> Result<bool, DatabaseFetchError> {
    Ok(db
        .select("video_playlist_items")
        .columns(&["video_id"])
        .where_eq("video_id", id)
        .execute_first(&**db)
        .await?
        .is_some())
}

/// Whether a library video or playlist has the library channel `id` as its channel or
/// owner.
///
/// # Errors
///
/// * If there was a database error
pub async fn is_channel_referenced(
    db: &LibraryDatabase,
    id: u64,
) -> Result<bool, DatabaseFetchError> {
    Ok(db
        .select("videos")
        .columns(&["id"])
        .where_eq("channel_id", id)
        .execute_first(&**db)
        .await?
        .is_some()
        || db
            .select("video_playlists")
            .columns(&["id"])
            .where_eq("owner_channel_id", id)
            .execute_first(&**db)
            .await?
            .is_some())
}

/// Deletes the channels that aren't saved and no library video or playlist has as its
/// channel or owner any more. Returns how many were deleted.
///
/// # Errors
///
/// * If there was a database error
pub async fn delete_unreferenced_channels(
    db: &LibraryDatabase,
) -> Result<usize, DatabaseFetchError> {
    let rows = db
        .select("channels")
        .columns(&["id"])
        .where_eq("saved", 0_i64)
        .execute(&**db)
        .await?;
    let mut unreferenced = vec![];
    for row in &rows {
        let id: u64 = row.to_value("id")?;
        if !is_channel_referenced(db, id).await? {
            unreferenced.push(id);
        }
    }
    delete_video_items(db, VideoItemKind::Channel, &unreferenced).await
}

/// Hides the `kind` item `id` from the library's listings, or shows it again. Returns
/// whether there is such an item.
///
/// # Errors
///
/// * If there was a database error
pub async fn set_video_item_hidden(
    db: &LibraryDatabase,
    kind: VideoItemKind,
    id: u64,
    hidden: bool,
) -> Result<bool, DatabaseFetchError> {
    Ok(!db
        .update(kind.table())
        .value("hidden", i64::from(hidden))
        .where_eq("id", id)
        .execute(&**db)
        .await?
        .is_empty())
}

/// Deletes the `kind` items `ids` and their `api_sources`, all or nothing. Returns how
/// many were deleted.
///
/// A deleted video leaves the playlists it was in, and a deleted playlist's items go
/// with it (its videos stay). A deleted channel's videos and playlists stay, without
/// a channel.
///
/// # Errors
///
/// * If there was a database error, in which case nothing is deleted
pub async fn delete_video_items(
    db: &LibraryDatabase,
    kind: VideoItemKind,
    ids: &[u64],
) -> Result<usize, DatabaseFetchError> {
    let ids = ids.to_vec();
    in_transaction(db, move |db| {
        Box::pin(async move {
            let mut deleted = 0;
            for chunk in ids.chunks(IDS_PER_QUERY) {
                db.delete("api_sources")
                    .where_eq("entity_type", kind.table())
                    .where_in("entity_id", chunk.to_vec())
                    .execute(db)
                    .await?;
                match kind {
                    VideoItemKind::Video => {
                        db.delete("video_playlist_items")
                            .where_in("video_id", chunk.to_vec())
                            .execute(db)
                            .await?;
                    }
                    VideoItemKind::VideoPlaylist => {
                        db.delete("video_playlist_items")
                            .where_in("playlist_id", chunk.to_vec())
                            .execute(db)
                            .await?;
                    }
                    VideoItemKind::Channel => {
                        db.update("videos")
                            .value("channel_id", DatabaseValue::Null)
                            .where_in("channel_id", chunk.to_vec())
                            .execute(db)
                            .await?;
                        db.update("video_playlists")
                            .value("owner_channel_id", DatabaseValue::Null)
                            .where_in("owner_channel_id", chunk.to_vec())
                            .execute(db)
                            .await?;
                    }
                }
                deleted += db
                    .delete(kind.table())
                    .where_in("id", chunk.to_vec())
                    .execute(db)
                    .await?
                    .len();
            }
            Ok(deleted)
        })
    })
    .await
}

/// Deletes every video, channel, and video playlist in the library, with their
/// `api_sources` and playlist items, inside the transaction `db`. Returns how many
/// videos, channels, and playlists were deleted.
///
/// # Errors
///
/// * If there was a database error
pub(crate) async fn clear_video_library(
    db: &dyn Database,
) -> Result<(usize, usize, usize), switchy_database::DatabaseError> {
    // Older databases don't have the tables
    if !db.table_exists("videos").await? {
        return Ok((0, 0, 0));
    }
    db.delete("api_sources")
        .where_in(
            "entity_type",
            vec![
                VideoItemKind::Video.table(),
                VideoItemKind::Channel.table(),
                VideoItemKind::VideoPlaylist.table(),
            ],
        )
        .execute(db)
        .await?;
    db.delete("video_playlist_items").execute(db).await?;
    let videos = db.delete("videos").execute(db).await?.len();
    let channels = db.delete("channels").execute(db).await?.len();
    let playlists = db.delete("video_playlists").execute(db).await?.len();
    Ok((videos, channels, playlists))
}
