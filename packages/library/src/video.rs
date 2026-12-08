//! The library's videos, channels, and video playlists.
//!
//! * [`LibraryVideoApi`] is the library source's [`VideoApi`]: it lists and looks up
//!   what was added to the library, by library id.
//! * [`add_video`], [`add_channel`], and [`add_video_playlist`] add an item of a video
//!   source to the library, the way adding a music source's album does: the source
//!   keeps it too (when it keeps a library), and the library links it to its id there
//!   through `api_sources`. [`remove_video`], [`remove_channel`], and
//!   [`remove_video_playlist`] undo it, and [`refresh_video_playlist`] brings a
//!   playlist's videos up to date with its source.
//!
//! A playlist's videos come with it, and a video's channel with the video, but only
//! what the user added themselves is *saved*: the library's videos and channels (its
//! [`VideoApi::videos`] and [`VideoApi::channels`]) are the saved ones. Removing a
//! video or channel that a playlist or video still has keeps it for them, no longer
//! saved; removing a playlist takes its videos that are neither saved nor in another
//! playlist, and channels nothing has any more go too.
//!
//! A library video plays from the source it was added from, whose id is in its
//! `sources`, until its audio is downloaded: the download links the file to the video
//! ([`db::set_video_file`]), whose source becomes local, and the library plays the file
//! from then on.

use std::collections::BTreeMap;

use async_trait::async_trait;
use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_music_api_models::{
    MediaOrigin, MediaQualityRequest, MediaRef, MediaStreamSource, StreamFormat,
};
use moosicbox_music_models::{ApiSource, LIBRARY_API_SOURCE, PlaybackQuality, id::Id};
use moosicbox_paging::{Page, PagingResponse, PagingResult};
use moosicbox_video_api::VideoApi;
use moosicbox_video_models::{Channel, ChannelRef, Video, VideoOrId, VideoPlaylist, VideoSource};
use switchy_database::profiles::LibraryDatabase;
use thiserror::Error;

use crate::db::video::{self as db, VideoItemKind};

/// Errors from the library's video catalog.
#[derive(Debug, Error)]
pub enum LibraryVideoError {
    /// A database operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// The video source failed.
    #[error(transparent)]
    VideoApi(#[from] moosicbox_video_api::Error),
    /// The source has no such item.
    #[error("{api_source} has no {kind} {id}")]
    NotFound {
        /// The kind of item.
        kind: VideoItemKind,
        /// The item's id at the source.
        id: Id,
        /// The source.
        api_source: ApiSource,
    },
    /// The item isn't in the library.
    #[error("The {kind} {id} from {api_source} isn't in the library")]
    NotInLibrary {
        /// The kind of item.
        kind: VideoItemKind,
        /// The item's id at the source.
        id: Id,
        /// The source.
        api_source: ApiSource,
    },
}

impl From<LibraryVideoError> for moosicbox_video_api::Error {
    fn from(value: LibraryVideoError) -> Self {
        match value {
            LibraryVideoError::VideoApi(e) => e,
            e => Self::Other(Box::new(e)),
        }
    }
}

/// The library id `id` names, if it names one: library ids are numbers.
fn library_id(id: &Id) -> Option<u64> {
    match id {
        Id::Number(id) => Some(*id),
        Id::String(id) => id.parse().ok(),
    }
}

/// The library id of the `kind` item whose id at `source` is `id`. For the library
/// itself, `id` is that library id, if there is such an item.
async fn find_library_id(
    db: &LibraryDatabase,
    kind: VideoItemKind,
    source: &ApiSource,
    id: &Id,
) -> Result<Option<u64>, LibraryVideoError> {
    if source.is_library() {
        let Some(id) = library_id(id) else {
            return Ok(None);
        };
        let exists = match kind {
            VideoItemKind::Video => db::get_video(db, id).await?.is_some(),
            VideoItemKind::Channel => db::get_channel(db, id).await?.is_some(),
            VideoItemKind::VideoPlaylist => db::get_video_playlist(db, id).await?.is_some(),
        };
        return Ok(exists.then_some(id));
    }
    Ok(db::get_video_item_id_from_source(db, kind, source, id).await?)
}

/// Asks the source to keep the item too, when it keeps a library at all. A source
/// without one leaves the item only in this library.
fn kept_by_source(result: Result<(), moosicbox_video_api::Error>) -> Result<(), LibraryVideoError> {
    match result {
        Ok(()) | Err(moosicbox_video_api::Error::UnsupportedAction(_)) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Logs a source failing to forget an item: the library forgets it anyway, as
/// removing an album does.
fn forgotten_by_source(
    kind: VideoItemKind,
    id: &Id,
    result: Result<(), moosicbox_video_api::Error>,
) {
    match result {
        Ok(()) | Err(moosicbox_video_api::Error::UnsupportedAction(_)) => {}
        Err(e) => log::error!("Failed to remove {kind} {id} from its source: {e:?}"),
    }
}

/// The library's `kind` item `id`, saved (when `kind` has a saved mark) and shown again
/// if it was hidden.
async fn saved_item<T>(
    db: &LibraryDatabase,
    kind: VideoItemKind,
    id: u64,
    get: impl AsyncFnOnce(&LibraryDatabase, u64) -> Result<Option<T>, DatabaseFetchError>,
) -> Result<T, LibraryVideoError> {
    db::set_video_item_saved(db, kind, id, true).await?;
    db::set_video_item_hidden(db, kind, id, false).await?;
    get(db, id)
        .await?
        .ok_or_else(|| not_in_library(kind, &Id::Number(id), &ApiSource::library()))
}

/// The library channel `channel` of `api`'s source is, added to the library unsaved
/// (and without asking the source to keep it) when it isn't there yet.
async fn library_channel(
    api: &dyn VideoApi,
    db: &LibraryDatabase,
    channel: &ChannelRef,
) -> Result<ChannelRef, LibraryVideoError> {
    let source = api.source();
    if let Some(id) = find_library_id(db, VideoItemKind::Channel, source, &channel.id).await? {
        return Ok(ChannelRef::new(Id::Number(id), channel.name.clone())
            .with_thumbnails(channel.thumbnails.clone()));
    }
    if source.is_library() {
        // A library video's channel that was removed from the library.
        return Err(not_in_library(VideoItemKind::Channel, &channel.id, source));
    }

    let fetched = api.channel(&channel.id).await?.unwrap_or_else(|| Channel {
        id: channel.id.clone(),
        title: channel.name.clone(),
        source: VideoSource::Api(source.clone()),
        api_source: source.clone(),
        ..Channel::default()
    });
    let id = db::add_channel(db, &fetched, false).await?;
    Ok(ChannelRef::new(Id::Number(id), fetched.title).with_thumbnails(fetched.thumbnails))
}

/// The library id of `video` of `api`'s source, added to the library unsaved (with its
/// channel) when it isn't there yet.
async fn library_video(
    api: &dyn VideoApi,
    db: &LibraryDatabase,
    video: &Video,
) -> Result<u64, LibraryVideoError> {
    if let Some(id) = find_library_id(db, VideoItemKind::Video, api.source(), &video.id).await? {
        return Ok(id);
    }
    let channel = match &video.channel {
        Some(channel) => Some(library_channel(api, db, channel).await?),
        None => None,
    };
    Ok(db::add_video(db, video, channel.as_ref(), false).await?)
}

/// Adds the video `video_id` of `api`'s source to the library, with its channel.
///
/// The source is asked to keep it too. A video already in the library (such as one of
/// a playlist's) is saved, and shown again if it was hidden. Returns the library's
/// video.
///
/// # Errors
///
/// * [`LibraryVideoError::NotFound`] if the source has no such video
/// * [`LibraryVideoError::NotInLibrary`] if the source is the library and the video
///   isn't in it
/// * [`LibraryVideoError::VideoApi`] if the source fails, in which case nothing is added
/// * [`LibraryVideoError::DatabaseFetch`] if a database operation fails
pub async fn add_video(
    api: &dyn VideoApi,
    db: &LibraryDatabase,
    video_id: &Id,
) -> Result<Video, LibraryVideoError> {
    let source = api.source();
    log::debug!("add_video: video_id={video_id} source={source}");
    let kind = VideoItemKind::Video;

    let id = if let Some(id) = find_library_id(db, kind, source, video_id).await? {
        if !source.is_library() {
            kept_by_source(api.add_video(video_id).await)?;
        }
        id
    } else {
        if source.is_library() {
            return Err(not_in_library(kind, video_id, source));
        }
        let video = api
            .video(video_id)
            .await?
            .ok_or_else(|| not_found(kind, video_id, source))?;
        kept_by_source(api.add_video(video_id).await)?;
        library_video(api, db, &video).await?
    };

    saved_item(db, kind, id, db::get_video).await
}

/// Adds the channel `channel_id` of `api`'s source to the library.
///
/// The source is asked to keep it too (a subscription). A channel already in the
/// library (such as one of its videos' channel) is saved, and shown again if it was
/// hidden. Returns the library's channel.
///
/// # Errors
///
/// * [`LibraryVideoError::NotFound`] if the source has no such channel
/// * [`LibraryVideoError::NotInLibrary`] if the source is the library and the channel
///   isn't in it
/// * [`LibraryVideoError::VideoApi`] if the source fails, in which case nothing is added
/// * [`LibraryVideoError::DatabaseFetch`] if a database operation fails
pub async fn add_channel(
    api: &dyn VideoApi,
    db: &LibraryDatabase,
    channel_id: &Id,
) -> Result<Channel, LibraryVideoError> {
    let source = api.source();
    log::debug!("add_channel: channel_id={channel_id} source={source}");
    let kind = VideoItemKind::Channel;

    let id = if let Some(id) = find_library_id(db, kind, source, channel_id).await? {
        if !source.is_library() {
            kept_by_source(api.add_channel(channel_id).await)?;
        }
        id
    } else {
        if source.is_library() {
            return Err(not_in_library(kind, channel_id, source));
        }
        let channel = api
            .channel(channel_id)
            .await?
            .ok_or_else(|| not_found(kind, channel_id, source))?;
        kept_by_source(api.add_channel(channel_id).await)?;
        db::add_channel(db, &channel, true).await?
    };

    saved_item(db, kind, id, db::get_channel).await
}

/// Adds the video playlist `playlist_id` of `api`'s source to the library.
///
/// Its videos (and their channels) are added with it, in order, the way adding an
/// album adds its tracks, and the source is asked to keep it too. A playlist already in
/// the library is shown again if it was hidden. Returns the library's playlist.
///
/// # Errors
///
/// * [`LibraryVideoError::NotFound`] if the source has no such playlist
/// * [`LibraryVideoError::NotInLibrary`] if the source is the library and the playlist
///   isn't in it
/// * [`LibraryVideoError::VideoApi`] if the source fails, in which case nothing is added
/// * [`LibraryVideoError::DatabaseFetch`] if a database operation fails, in which case
///   the playlist isn't added (videos added before the failure stay)
pub async fn add_video_playlist(
    api: &dyn VideoApi,
    db: &LibraryDatabase,
    playlist_id: &Id,
) -> Result<VideoPlaylist, LibraryVideoError> {
    let source = api.source();
    log::debug!("add_video_playlist: playlist_id={playlist_id} source={source}");
    let kind = VideoItemKind::VideoPlaylist;

    if let Some(id) = find_library_id(db, kind, source, playlist_id).await? {
        if !source.is_library() {
            kept_by_source(api.add_video_playlist(playlist_id).await)?;
        }
        return saved_item(db, kind, id, db::get_video_playlist).await;
    }
    if source.is_library() {
        return Err(not_in_library(kind, playlist_id, source));
    }

    let playlist = api
        .video_playlist(playlist_id)
        .await?
        .ok_or_else(|| not_found(kind, playlist_id, source))?;
    let items = api
        .video_playlist_items(playlist_id, None, None)
        .await?
        .with_rest_of_items_in_batches()
        .await?;
    kept_by_source(api.add_video_playlist(playlist_id).await)?;

    let owner = match &playlist.owner {
        Some(owner) => Some(library_channel(api, db, owner).await?),
        None => None,
    };
    let mut video_ids = Vec::with_capacity(items.len());
    for video in &items {
        video_ids.push(library_video(api, db, video).await?);
    }

    let id = db::add_video_playlist(db, &playlist, owner.as_ref()).await?;
    if let Err(e) = db::set_video_playlist_items(db, id, &video_ids).await {
        db::delete_video_items(db, kind, &[id]).await?;
        return Err(e.into());
    }

    saved_item(db, kind, id, db::get_video_playlist).await
}

/// Brings the library's copy of the video playlist `playlist_id` of `api`'s source up
/// to date with the source, the way a sync of the source's playlists does.
///
/// The playlist's title, description, owner, count, and thumbnails are updated, and
/// its videos become the source's, in order: videos new to the library are added (not
/// saved, with their channels), and the videos it no longer has go when they were only
/// there (not saved and in no other playlist), as do the channels nothing has any
/// more. The source isn't asked to keep anything. Returns the library's playlist.
///
/// # Errors
///
/// * [`LibraryVideoError::NotInLibrary`] if the playlist isn't in the library, or the
///   source is the library itself
/// * [`LibraryVideoError::NotFound`] if the source no longer has the playlist
/// * [`LibraryVideoError::VideoApi`] if the source fails, in which case nothing changes
/// * [`LibraryVideoError::DatabaseFetch`] if a database operation fails
pub async fn refresh_video_playlist(
    api: &dyn VideoApi,
    db: &LibraryDatabase,
    playlist_id: &Id,
) -> Result<VideoPlaylist, LibraryVideoError> {
    let source = api.source();
    log::debug!("refresh_video_playlist: playlist_id={playlist_id} source={source}");
    let kind = VideoItemKind::VideoPlaylist;
    if source.is_library() {
        return Err(not_in_library(kind, playlist_id, source));
    }
    let id = in_library(db, kind, source, playlist_id).await?;

    let playlist = api
        .video_playlist(playlist_id)
        .await?
        .ok_or_else(|| not_found(kind, playlist_id, source))?;
    let items = api
        .video_playlist_items(playlist_id, None, None)
        .await?
        .with_rest_of_items_in_batches()
        .await?;

    let owner = match &playlist.owner {
        Some(owner) => Some(library_channel(api, db, owner).await?),
        None => None,
    };
    let mut video_ids = Vec::with_capacity(items.len());
    for video in &items {
        video_ids.push(library_video(api, db, video).await?);
    }

    let before = db::get_video_playlist_video_ids(db, id).await?;
    db::update_video_playlist(db, id, &playlist, owner.as_ref()).await?;
    db::set_video_playlist_items(db, id, &video_ids).await?;

    let mut dropped = before
        .into_iter()
        .filter(|x| !video_ids.contains(x))
        .collect::<Vec<_>>();
    dropped.sort_unstable();
    dropped.dedup();
    if !dropped.is_empty() {
        let elsewhere = db::get_videos_in_other_playlists(db, id, &dropped).await?;
        let saved = db::get_saved_video_ids(db, &dropped).await?;
        let gone = dropped
            .into_iter()
            .filter(|x| !elsewhere.contains(x) && !saved.contains(x))
            .collect::<Vec<_>>();
        db::delete_video_items(db, VideoItemKind::Video, &gone).await?;
    }
    db::delete_unreferenced_channels(db).await?;

    db::get_video_playlist(db, id)
        .await?
        .ok_or_else(|| not_in_library(kind, playlist_id, source))
}

fn not_found(kind: VideoItemKind, id: &Id, source: &ApiSource) -> LibraryVideoError {
    LibraryVideoError::NotFound {
        kind,
        id: id.clone(),
        api_source: source.clone(),
    }
}

fn not_in_library(kind: VideoItemKind, id: &Id, source: &ApiSource) -> LibraryVideoError {
    LibraryVideoError::NotInLibrary {
        kind,
        id: id.clone(),
        api_source: source.clone(),
    }
}

/// The library id of the `kind` item `id` of `source`, or
/// [`LibraryVideoError::NotInLibrary`].
async fn in_library(
    db: &LibraryDatabase,
    kind: VideoItemKind,
    source: &ApiSource,
    id: &Id,
) -> Result<u64, LibraryVideoError> {
    find_library_id(db, kind, source, id)
        .await?
        .ok_or_else(|| not_in_library(kind, id, source))
}

/// Removes the video `video_id` of `api`'s source from the library.
///
/// The source is asked to forget it too; a source failing to is logged, and the
/// library forgets it anyway. A video that's in a library playlist stays there, no
/// longer saved; any other video is deleted. Returns the removed video.
///
/// # Errors
///
/// * [`LibraryVideoError::NotInLibrary`] if the video isn't in the library
/// * [`LibraryVideoError::DatabaseFetch`] if a database operation fails
pub async fn remove_video(
    api: &dyn VideoApi,
    db: &LibraryDatabase,
    video_id: &Id,
) -> Result<Video, LibraryVideoError> {
    let source = api.source();
    log::debug!("remove_video: video_id={video_id} source={source}");
    let kind = VideoItemKind::Video;
    let id = in_library(db, kind, source, video_id).await?;
    let video = db::get_video(db, id)
        .await?
        .ok_or_else(|| not_in_library(kind, video_id, source))?;

    if !source.is_library() {
        forgotten_by_source(kind, video_id, api.remove_video(video_id).await);
    }
    if db::is_video_in_a_playlist(db, id).await? {
        db::set_video_item_saved(db, kind, id, false).await?;
    } else {
        db::delete_video_items(db, kind, &[id]).await?;
        db::delete_unreferenced_channels(db).await?;
    }

    Ok(video)
}

/// Removes the channel `channel_id` of `api`'s source from the library.
///
/// The source is asked to forget it too (unsubscribing); a source failing to is
/// logged. A channel the library's videos or playlists still have stays for them, no
/// longer saved; any other channel is deleted. Returns the removed channel.
///
/// # Errors
///
/// * [`LibraryVideoError::NotInLibrary`] if the channel isn't in the library
/// * [`LibraryVideoError::DatabaseFetch`] if a database operation fails
pub async fn remove_channel(
    api: &dyn VideoApi,
    db: &LibraryDatabase,
    channel_id: &Id,
) -> Result<Channel, LibraryVideoError> {
    let source = api.source();
    log::debug!("remove_channel: channel_id={channel_id} source={source}");
    let kind = VideoItemKind::Channel;
    let id = in_library(db, kind, source, channel_id).await?;
    let channel = db::get_channel(db, id)
        .await?
        .ok_or_else(|| not_in_library(kind, channel_id, source))?;

    if !source.is_library() {
        forgotten_by_source(kind, channel_id, api.remove_channel(channel_id).await);
    }
    if db::is_channel_referenced(db, id).await? {
        db::set_video_item_saved(db, kind, id, false).await?;
    } else {
        db::delete_video_items(db, kind, &[id]).await?;
    }

    Ok(channel)
}

/// Removes the video playlist `playlist_id` of `api`'s source from the library.
///
/// Its videos go with it (the way removing an album removes its tracks), except the
/// saved ones and the ones in another library playlist, and so do the channels no
/// longer needed. The source is asked to forget it too; a source failing to is logged.
/// Returns the removed playlist.
///
/// # Errors
///
/// * [`LibraryVideoError::NotInLibrary`] if the playlist isn't in the library
/// * [`LibraryVideoError::DatabaseFetch`] if a database operation fails
pub async fn remove_video_playlist(
    api: &dyn VideoApi,
    db: &LibraryDatabase,
    playlist_id: &Id,
) -> Result<VideoPlaylist, LibraryVideoError> {
    let source = api.source();
    log::debug!("remove_video_playlist: playlist_id={playlist_id} source={source}");
    let kind = VideoItemKind::VideoPlaylist;
    let id = in_library(db, kind, source, playlist_id).await?;
    let playlist = db::get_video_playlist(db, id)
        .await?
        .ok_or_else(|| not_in_library(kind, playlist_id, source))?;

    if !source.is_library() {
        forgotten_by_source(
            kind,
            playlist_id,
            api.remove_video_playlist(playlist_id).await,
        );
    }

    let video_ids = db::get_video_playlist_video_ids(db, id).await?;
    let elsewhere = db::get_videos_in_other_playlists(db, id, &video_ids).await?;
    let saved = db::get_saved_video_ids(db, &video_ids).await?;
    let mut only_here = video_ids
        .into_iter()
        .filter(|x| !elsewhere.contains(x) && !saved.contains(x))
        .collect::<Vec<_>>();
    only_here.sort_unstable();
    only_here.dedup();

    db::delete_video_items(db, kind, &[id]).await?;
    db::delete_video_items(db, VideoItemKind::Video, &only_here).await?;
    db::delete_unreferenced_channels(db).await?;

    Ok(playlist)
}

/// Hides the library's `kind` item `id` from its listings, or shows it again.
///
/// # Errors
///
/// * [`LibraryVideoError::NotInLibrary`] if there's no such item
/// * [`LibraryVideoError::DatabaseFetch`] if a database operation fails
pub async fn set_hidden(
    db: &LibraryDatabase,
    kind: VideoItemKind,
    id: u64,
    hidden: bool,
) -> Result<(), LibraryVideoError> {
    if db::set_video_item_hidden(db, kind, id, hidden).await? {
        Ok(())
    } else {
        Err(not_in_library(kind, &Id::Number(id), &ApiSource::library()))
    }
}

type ListFuture<T> =
    std::pin::Pin<Box<dyn Future<Output = Result<Vec<T>, DatabaseFetchError>> + Send>>;
type CountFuture = std::pin::Pin<Box<dyn Future<Output = Result<u64, DatabaseFetchError>> + Send>>;

/// A page of a library listing from `offset` of at most `limit` items (all from
/// `offset` without a limit): `list` reads the first `n` rows, `count` counts them.
fn page<T, L, C>(
    db: LibraryDatabase,
    offset: Option<u32>,
    limit: Option<u32>,
    list: L,
    count: C,
) -> std::pin::Pin<Box<dyn Future<Output = PagingResult<T, moosicbox_video_api::Error>> + Send>>
where
    T: Send + 'static,
    L: Fn(LibraryDatabase, Option<usize>) -> ListFuture<T> + Clone + Send + Sync + 'static,
    C: Fn(LibraryDatabase) -> CountFuture + Clone + Send + Sync + 'static,
{
    Box::pin(async move {
        let offset = offset.unwrap_or(0);
        let total = u32::try_from(count(db.clone()).await.map_err(LibraryVideoError::from)?)
            .unwrap_or(u32::MAX);
        let items = list(
            db.clone(),
            limit.map(|limit| (offset as usize).saturating_add(limit as usize)),
        )
        .await
        .map_err(LibraryVideoError::from)?
        .into_iter()
        .skip(offset as usize)
        .collect::<Vec<_>>();

        Ok(PagingResponse::new(
            Page::WithTotal {
                items,
                offset,
                limit: limit.unwrap_or(total),
                total,
            },
            move |offset, limit| {
                page(
                    db.clone(),
                    Some(offset),
                    Some(limit),
                    list.clone(),
                    count.clone(),
                )
            },
        ))
    })
}

/// A page of `items` already in memory.
fn page_of<T: Clone + Send + Sync + 'static>(
    items: Vec<T>,
    offset: Option<u32>,
    limit: Option<u32>,
) -> PagingResponse<T, moosicbox_video_api::Error> {
    let offset = offset.unwrap_or(0);
    let total = u32::try_from(items.len()).unwrap_or(u32::MAX);
    let limit = limit.unwrap_or(total);
    let page = items
        .iter()
        .skip(offset as usize)
        .take(limit as usize)
        .cloned()
        .collect();

    PagingResponse::new(
        Page::WithTotal {
            items: page,
            offset,
            limit,
            total,
        },
        move |offset, limit| {
            let items = items.clone();
            Box::pin(async move { Ok(page_of(items, Some(offset), Some(limit))) })
        },
    )
}

/// The library's [`VideoApi`]: the videos, channels, and video playlists added to the
/// library, by library id.
///
/// Its videos and channels are the saved ones (see the [module docs](self)), and its
/// playlists all of them. Listings leave out hidden items and put the most recently
/// added first; a channel's videos and playlists are all the library has of that
/// channel, and a playlist's videos are in the playlist's order. Adding an item by
/// library id saves it and shows it again if it was hidden, and removing one removes
/// it the way [`remove_video`] and the other `remove_*` functions do. Use
/// [`add_video`] and the other `add_*` functions to add an item of another source.
///
/// [`VideoApi::video_source`] is a downloaded video's file (see [`db::set_video_file`]),
/// whatever the quality asked for: the files layer serves or transcodes it. A video
/// without one has no library stream: it plays from the source it was added from,
/// whose id is in its `sources`.
#[derive(Clone)]
pub struct LibraryVideoApi {
    db: LibraryDatabase,
}

impl LibraryVideoApi {
    /// The library video API of `db`.
    #[must_use]
    pub const fn new(db: LibraryDatabase) -> Self {
        Self { db }
    }

    /// The library database.
    #[must_use]
    pub const fn db(&self) -> &LibraryDatabase {
        &self.db
    }
}

impl From<LibraryDatabase> for LibraryVideoApi {
    fn from(value: LibraryDatabase) -> Self {
        Self::new(value)
    }
}

fn list<T: Send + 'static, F, Fut>(
    f: F,
) -> impl Fn(LibraryDatabase, Option<usize>) -> ListFuture<T> + Clone + Send + Sync + 'static
where
    F: Fn(LibraryDatabase, Option<usize>) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<Vec<T>, DatabaseFetchError>> + Send + 'static,
{
    move |db, limit| Box::pin(f(db, limit))
}

fn count<F, Fut>(f: F) -> impl Fn(LibraryDatabase) -> CountFuture + Clone + Send + Sync + 'static
where
    F: Fn(LibraryDatabase) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<u64, DatabaseFetchError>> + Send + 'static,
{
    move |db| Box::pin(f(db))
}

#[async_trait]
impl VideoApi for LibraryVideoApi {
    fn source(&self) -> &ApiSource {
        &LIBRARY_API_SOURCE
    }

    async fn video(&self, video_id: &Id) -> Result<Option<Video>, moosicbox_video_api::Error> {
        let Some(id) = library_id(video_id) else {
            return Ok(None);
        };
        Ok(db::get_video(&self.db, id)
            .await
            .map_err(LibraryVideoError::from)?)
    }

    /// One query for every id, answered in the ids' order.
    async fn lookup_videos(
        &self,
        video_ids: &[Id],
    ) -> Result<Vec<Video>, moosicbox_video_api::Error> {
        let ids = video_ids.iter().filter_map(library_id).collect::<Vec<_>>();
        let found = db::get_videos_by_ids(&self.db, &ids)
            .await
            .map_err(LibraryVideoError::from)?
            .into_iter()
            .filter_map(|video| Some((library_id(&video.id)?, video)))
            .collect::<BTreeMap<_, _>>();
        Ok(video_ids
            .iter()
            .filter_map(|id| found.get(&library_id(id)?).cloned())
            .collect())
    }

    async fn videos(
        &self,
        video_ids: Option<&[Id]>,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, moosicbox_video_api::Error> {
        if let Some(video_ids) = video_ids {
            let ids = video_ids.iter().filter_map(library_id).collect::<Vec<_>>();
            let videos = db::get_videos_by_ids(&self.db, &ids)
                .await
                .map_err(LibraryVideoError::from)?;
            return Ok(page_of(videos, offset, limit));
        }
        page(
            self.db.clone(),
            offset,
            limit,
            list(
                |db: LibraryDatabase, limit| async move { db::get_first_videos(&db, limit).await },
            ),
            count(|db: LibraryDatabase| async move { db::count_videos(&db).await }),
        )
        .await
    }

    async fn add_video(&self, video_id: &Id) -> Result<(), moosicbox_video_api::Error> {
        add_video(self, &self.db, video_id).await?;
        Ok(())
    }

    async fn remove_video(&self, video_id: &Id) -> Result<(), moosicbox_video_api::Error> {
        remove_video(self, &self.db, video_id).await?;
        Ok(())
    }

    async fn channel(
        &self,
        channel_id: &Id,
    ) -> Result<Option<Channel>, moosicbox_video_api::Error> {
        let Some(id) = library_id(channel_id) else {
            return Ok(None);
        };
        Ok(db::get_channel(&self.db, id)
            .await
            .map_err(LibraryVideoError::from)?)
    }

    async fn channels(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Channel, moosicbox_video_api::Error> {
        page(
            self.db.clone(),
            offset,
            limit,
            list(|db: LibraryDatabase, limit| async move {
                db::get_first_channels(&db, limit).await
            }),
            count(|db: LibraryDatabase| async move { db::count_channels(&db).await }),
        )
        .await
    }

    async fn add_channel(&self, channel_id: &Id) -> Result<(), moosicbox_video_api::Error> {
        add_channel(self, &self.db, channel_id).await?;
        Ok(())
    }

    async fn remove_channel(&self, channel_id: &Id) -> Result<(), moosicbox_video_api::Error> {
        remove_channel(self, &self.db, channel_id).await?;
        Ok(())
    }

    async fn channel_videos(
        &self,
        channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, moosicbox_video_api::Error> {
        let Some(channel_id) = library_id(channel_id) else {
            return Ok(PagingResponse::empty());
        };
        page(
            self.db.clone(),
            offset,
            limit,
            list(move |db: LibraryDatabase, limit| async move {
                db::get_first_channel_videos(&db, channel_id, limit).await
            }),
            count(move |db: LibraryDatabase| async move {
                db::count_channel_videos(&db, channel_id).await
            }),
        )
        .await
    }

    async fn channel_playlists(
        &self,
        channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<VideoPlaylist, moosicbox_video_api::Error> {
        let Some(channel_id) = library_id(channel_id) else {
            return Ok(PagingResponse::empty());
        };
        page(
            self.db.clone(),
            offset,
            limit,
            list(move |db: LibraryDatabase, limit| async move {
                db::get_first_channel_playlists(&db, channel_id, limit).await
            }),
            count(move |db: LibraryDatabase| async move {
                db::count_channel_playlists(&db, channel_id).await
            }),
        )
        .await
    }

    async fn video_playlist(
        &self,
        playlist_id: &Id,
    ) -> Result<Option<VideoPlaylist>, moosicbox_video_api::Error> {
        let Some(id) = library_id(playlist_id) else {
            return Ok(None);
        };
        Ok(db::get_video_playlist(&self.db, id)
            .await
            .map_err(LibraryVideoError::from)?)
    }

    async fn video_playlists(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<VideoPlaylist, moosicbox_video_api::Error> {
        page(
            self.db.clone(),
            offset,
            limit,
            list(|db: LibraryDatabase, limit| async move {
                db::get_first_video_playlists(&db, limit).await
            }),
            count(|db: LibraryDatabase| async move { db::count_video_playlists(&db).await }),
        )
        .await
    }

    async fn video_playlist_items(
        &self,
        playlist_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, moosicbox_video_api::Error> {
        let Some(playlist_id) = library_id(playlist_id) else {
            return Ok(PagingResponse::empty());
        };
        page(
            self.db.clone(),
            offset,
            limit,
            list(move |db: LibraryDatabase, limit| async move {
                db::get_first_video_playlist_items(&db, playlist_id, limit).await
            }),
            count(move |db: LibraryDatabase| async move {
                db::count_video_playlist_items(&db, playlist_id).await
            }),
        )
        .await
    }

    async fn add_video_playlist(&self, playlist_id: &Id) -> Result<(), moosicbox_video_api::Error> {
        add_video_playlist(self, &self.db, playlist_id).await?;
        Ok(())
    }

    async fn remove_video_playlist(
        &self,
        playlist_id: &Id,
    ) -> Result<(), moosicbox_video_api::Error> {
        remove_video_playlist(self, &self.db, playlist_id).await?;
        Ok(())
    }

    /// The library's video added from `source` as `video_id`, when it's downloaded
    /// and its file is there.
    async fn downloaded_video(
        &self,
        source: &ApiSource,
        video_id: &Id,
    ) -> Result<Option<Video>, moosicbox_video_api::Error> {
        if source.is_library() {
            return Ok(None);
        }
        let Some(id) =
            db::get_video_item_id_from_source(&self.db, VideoItemKind::Video, source, video_id)
                .await
                .map_err(LibraryVideoError::from)?
        else {
            return Ok(None);
        };
        let Some(path) = db::get_video_file(&self.db, id)
            .await
            .map_err(LibraryVideoError::from)?
        else {
            return Ok(None);
        };
        if !switchy_fs::unsync::is_file(&path).await {
            log::debug!("The file of library video {id} is gone: {path}");
            return Ok(None);
        }
        Ok(db::get_video(&self.db, id)
            .await
            .map_err(LibraryVideoError::from)?)
    }

    async fn downloaded_videos(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, moosicbox_video_api::Error> {
        page(
            self.db.clone(),
            offset,
            limit,
            list(|db: LibraryDatabase, limit| async move {
                db::get_first_downloaded_videos(&db, limit).await
            }),
            count(|db: LibraryDatabase| async move { db::count_downloaded_videos(&db).await }),
        )
        .await
    }

    fn supports_downloads(&self) -> bool {
        true
    }

    /// A downloaded video's file, in the format its extension names. A video without
    /// one (or whose file is gone) has no library stream.
    async fn video_source(
        &self,
        video: VideoOrId,
        _quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, moosicbox_video_api::Error> {
        let Some(id) = library_id(video.id()) else {
            return Ok(None);
        };
        let Some(path) = db::get_video_file(&self.db, id)
            .await
            .map_err(LibraryVideoError::from)?
        else {
            return Ok(None);
        };
        if !switchy_fs::unsync::is_file(&path).await {
            log::warn!("The file of library video {id} is gone: {path}");
            return Ok(None);
        }
        let Some(format) = std::path::Path::new(&path)
            .extension()
            .and_then(|extension| extension.to_str())
            .and_then(StreamFormat::from_extension)
        else {
            log::warn!("The file of library video {id} has no known format: {path}");
            return Ok(None);
        };
        Ok(Some(MediaStreamSource::LocalFilePath {
            path,
            format,
            media: MediaRef::video(id, MediaOrigin::Local),
        }))
    }

    /// The size of a downloaded video's file (the only library stream).
    async fn video_size(
        &self,
        _video: VideoOrId,
        source: &MediaStreamSource,
        _quality: PlaybackQuality,
    ) -> Result<Option<u64>, moosicbox_video_api::Error> {
        let MediaStreamSource::LocalFilePath { path, .. } = source else {
            return Ok(None);
        };
        Ok(switchy_fs::unsync::metadata(path)
            .await
            .ok()
            .map(|metadata| metadata.len()))
    }

    fn supports_library(&self) -> bool {
        true
    }
}
