#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![allow(clippy::redundant_pub_crate)]
#![doc = "Music download management system for the `MoosicBox` ecosystem."]
#![doc = ""]
#![doc = "Provides functionality for downloading music tracks, album covers, and artist covers"]
#![doc = "from various music API sources with queue management, progress tracking, and automatic"]
#![doc = "file tagging."]

use std::{
    collections::BTreeMap,
    num::ParseIntError,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Arc, LazyLock},
    time::Duration,
};

use crate::{
    cover::is_whole_image,
    fetch::{FetchError, Progress, fetch_source, fetch_stream, flattened, within},
    partial::PartialDownload,
    queue::GenericProgressEvent,
};
use async_trait::async_trait;
use atomic_float::AtomicF64;
use db::{
    claim_track_path, create_download_task,
    models::{CreateDownloadTask, DownloadItem, DownloadTask, DownloaderSettings},
};
use id3::Timestamp;
use moosicbox_audiotags::{AudioTag, FlacTag, Id3v2Tag, Mp4Tag, TagType};
use moosicbox_config::get_config_dir_path;
use moosicbox_files::{
    CoverBytes,
    files::{
        album::{AlbumCoverError, get_album_cover_bytes},
        artist::{ArtistCoverError, get_artist_cover_bytes},
        track::get_track_bytes,
    },
    sanitize_filename,
};
use moosicbox_json_utils::database::DatabaseFetchError;
use moosicbox_media_api::MediaApis;
use moosicbox_music_api::{
    MusicApi, MusicApis, SourceToMusicApi as _,
    models::{
        ContainerFormat, ImageCoverSize, MediaQualityRequest, MediaStreamSource, Playable as _,
        StreamFormat,
    },
};
use moosicbox_music_models::{
    Album, ApiSource, Artist, AudioFormat, Track, TrackApiSource,
    id::{Id, ParseIdsError},
};
use moosicbox_os_interop::path::to_native_path;
use moosicbox_remote_library::RemoteLibraryMusicApi;
use queue::{DownloadQueue, ProgressEvent, ProgressListener, ProgressListenerRefFut};
use serde::{Deserialize, Serialize};
use strum::{AsRefStr, EnumDiscriminants, EnumIter, EnumString};
use switchy_async::sync::RwLock;
use switchy_database::profiles::LibraryDatabase;
use thiserror::Error;
use video::{DownloadVideoError, DownloadedVideo};

pub use db::models::DownloadOutcome;
pub use db::{
    create_download_location, delete_download_location, get_download_location,
    get_download_locations,
};
pub use moosicbox_music_api::models::AudioQualityTier;

#[cfg(feature = "api")]
pub mod api;

mod cover;
pub(crate) mod db;
pub mod fetch;
pub mod partial;
pub mod queue;
pub mod remux;
pub mod video;

/// Each profile's download queue, by the profile's name.
static DOWNLOAD_QUEUES: LazyLock<RwLock<BTreeMap<String, ProfileQueue>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));

/// A profile's download queue, and the library it is for.
struct ProfileQueue {
    db: LibraryDatabase,
    queue: DownloadQueue,
}

/// A listener for how any profile's downloads go. It's told whose download each event is
/// about: task ids are each profile's own.
pub type ProfileProgressListener =
    Box<dyn (Fn(&str, &ProgressEvent) -> ProgressListenerRefFut) + Send + Sync>;

static PROGRESS_LISTENERS: LazyLock<std::sync::RwLock<Vec<ProfileProgressListener>>> =
    LazyLock::new(|| std::sync::RwLock::new(vec![]));

/// Adds a listener for how every profile's downloads go, those queued already included.
///
/// # Panics
///
/// * If the lock of the listeners is poisoned
pub fn add_progress_listener(listener: ProfileProgressListener) {
    PROGRESS_LISTENERS.write().unwrap().push(listener);
}

/// Tells every [`PROGRESS_LISTENERS`] of `event`, about a download of `profile`.
fn tell_listeners(profile: &str, event: &ProgressEvent) -> ProgressListenerRefFut {
    let told = PROGRESS_LISTENERS
        .read()
        .unwrap()
        .iter()
        .map(|listener| listener(profile, event))
        .collect::<Vec<_>>();
    Box::pin(async move {
        for told in told {
            told.await;
        }
    })
}

/// Download API source for identifying where to download content from.
///
/// Specifies either a `MoosicBox` server or a third-party API source.
#[derive(
    Debug, Serialize, Deserialize, EnumString, EnumDiscriminants, AsRefStr, PartialEq, Eq, Clone,
)]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[strum_discriminants(derive(EnumIter, Serialize, Deserialize))]
#[strum_discriminants(serde(rename_all = "SCREAMING_SNAKE_CASE"))]
#[cfg_attr(feature = "openapi", strum_discriminants(derive(utoipa::ToSchema)))]
#[strum_discriminants(name(DownloadApiSourceDiscriminants))]
#[strum_discriminants(vis(pub))]
#[strum_discriminants(doc = "Discriminant variants for `DownloadApiSource`.")]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[serde(tag = "source", content = "url")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum DownloadApiSource {
    /// `MoosicBox` server at the specified URL
    MoosicBox(String),
    /// Third-party API source
    Api(ApiSource),
}

impl From<ApiSource> for DownloadApiSource {
    fn from(value: ApiSource) -> Self {
        Self::Api(value)
    }
}

impl From<&DownloadApiSource> for ApiSource {
    fn from(value: &DownloadApiSource) -> Self {
        value.clone().into()
    }
}

impl From<DownloadApiSource> for ApiSource {
    fn from(value: DownloadApiSource) -> Self {
        match value {
            DownloadApiSource::MoosicBox(..) => Self::library(),
            DownloadApiSource::Api(source) => source,
        }
    }
}

/// Error converting from `TrackApiSource` to `DownloadApiSource`.
#[derive(Debug, Error)]
pub enum TryFromTrackApiSourceError {
    /// Source is not valid for downloads
    #[error("Invalid source")]
    InvalidSource,
}

impl TryFrom<TrackApiSource> for DownloadApiSource {
    type Error = TryFromTrackApiSourceError;

    fn try_from(value: TrackApiSource) -> Result<Self, Self::Error> {
        #[allow(unreachable_code)]
        Ok(match value {
            TrackApiSource::Api(source) => Self::Api(source),
            TrackApiSource::Local => return Err(Self::Error::InvalidSource),
        })
    }
}

/// Error that can occur during the download process.
#[derive(Debug, Error)]
pub enum DownloadError {
    /// Database fetch operation failed
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Failed to get config directory
    #[error("Failed to get config directory")]
    FailedToGetConfigDirectory,
    /// Download item not found
    #[error("Not found")]
    NotFound,
    /// Failed to get download path
    #[error(transparent)]
    GetDownloadPath(#[from] GetDownloadPathError),
    /// Failed to get create download tasks
    #[error(transparent)]
    GetCreateDownloadTasks(#[from] GetCreateDownloadTasksError),
    /// Failed to create download tasks
    #[error(transparent)]
    CreateDownloadTasks(#[from] CreateDownloadTasksError),
    /// Music API operation failed
    #[error(transparent)]
    MusicApi(#[from] moosicbox_music_api::Error),
    /// The source has no video API to download videos from
    #[error("{0} has no video API")]
    VideoApiNotFound(ApiSource),
    /// Videos are only downloaded from a source of this server
    #[error("Videos can't be downloaded from a MoosicBox server")]
    InvalidVideoSource,
}

/// Request parameters for downloading music content.
#[derive(Debug, Clone)]
pub struct DownloadRequest {
    /// Target directory for downloaded files
    pub directory: PathBuf,
    /// Single track ID to download
    pub track_id: Option<Id>,
    /// Multiple track IDs to download
    pub track_ids: Option<Vec<Id>>,
    /// Single album ID to download
    pub album_id: Option<Id>,
    /// Multiple album IDs to download
    pub album_ids: Option<Vec<Id>>,
    /// Whether to download album cover art, else what the saved
    /// [`DownloaderSettings`] say
    pub download_album_cover: Option<bool>,
    /// Whether to download artist cover art, else what the saved
    /// [`DownloaderSettings`] say
    pub download_artist_cover: Option<bool>,
    /// Single video ID to download the audio of
    pub video_id: Option<Id>,
    /// Multiple video IDs to download the audio of
    pub video_ids: Option<Vec<Id>>,
    /// Audio quality for downloaded tracks and videos
    pub quality: Option<AudioQualityTier>,
    /// API source to download from
    pub source: DownloadApiSource,
}

/// Gets a music API instance for the given download source.
///
/// # Errors
///
/// * If the API source is not found in the available music APIs
#[allow(clippy::unnecessary_wraps)]
fn music_api_from_source(
    #[allow(unused)] music_apis: &MusicApis,
    source: DownloadApiSource,
) -> Result<Arc<Box<dyn MusicApi>>, moosicbox_music_api::Error> {
    const PROFILE: &str = "master";

    Ok(match source {
        DownloadApiSource::MoosicBox(host) => Arc::new(Box::new(RemoteLibraryMusicApi::new(
            host,
            ApiSource::library(),
            PROFILE.to_string(),
        ))),
        DownloadApiSource::Api(source) => music_apis
            .get(&source)
            .ok_or_else(|| moosicbox_music_api::Error::MusicApiNotFound(source.clone()))?,
    })
}

/// Creates the download tasks a request of `profile` asks for and queues them in the
/// profile's queue, returning the tasks (each one pending, as its listeners hear).
///
/// # Errors
///
/// * If there is a database error
/// * If there are errors fetching track/album/artist info
/// * If failed to fetch the track source
/// * If failed to add tags to the downloaded audio file
/// * If an IO error occurs
/// * If there is an error saving the bytes stream to the file
/// * If failed to get the content length of the audio data to download
/// * If given an invalid `ApiSource`, or videos to download from a `MoosicBox` server
///   or a source without a video API
/// * If an item is not found
///
/// # Examples
///
/// ```no_run
/// # use std::path::PathBuf;
/// # use moosicbox_downloader::{download, DownloadApiSource, DownloadRequest};
/// # use moosicbox_media_api::MediaApis;
/// # use switchy_database::profiles::LibraryDatabase;
/// # async fn run(db: LibraryDatabase, media_apis: MediaApis) -> Result<(), Box<dyn std::error::Error>> {
/// let request = DownloadRequest {
///     directory: PathBuf::from("/music/downloads"),
///     track_id: None,
///     track_ids: None,
///     album_id: None,
///     album_ids: None,
///     download_album_cover: Some(true),
///     download_artist_cover: Some(true),
///     video_id: None,
///     video_ids: None,
///     quality: None,
///     source: DownloadApiSource::Api("Tidal".try_into()?),
/// };
///
/// download("master", request, db, media_apis).await?;
/// # Ok(())
/// # }
/// ```
pub async fn download(
    profile: &str,
    request: DownloadRequest,
    db: LibraryDatabase,
    media_apis: MediaApis,
) -> Result<Vec<DownloadTask>, DownloadError> {
    let mut tasks = vec![];

    let has_music = request.track_id.is_some()
        || request.track_ids.is_some()
        || request.album_id.is_some()
        || request.album_ids.is_some();
    if has_music {
        // Covers the request doesn't mention follow the saved settings
        let settings =
            if request.download_album_cover.is_none() || request.download_artist_cover.is_none() {
                db::get_downloader_settings(&db).await?
            } else {
                DownloaderSettings::default()
            };

        tasks.extend(
            get_create_download_tasks(
                &**music_api_from_source(&media_apis.music_apis(), request.source.clone())?,
                &request.directory,
                request.track_id,
                request.track_ids,
                request.album_id,
                request.album_ids,
                request
                    .download_album_cover
                    .unwrap_or(settings.download_album_cover),
                request
                    .download_artist_cover
                    .unwrap_or(settings.download_artist_cover),
                request.quality,
                Some(request.source.clone()),
            )
            .await?,
        );
    }

    let video_ids = request
        .video_id
        .into_iter()
        .chain(request.video_ids.into_iter().flatten())
        .collect::<Vec<_>>();
    if !video_ids.is_empty() {
        let DownloadApiSource::Api(source) = &request.source else {
            return Err(DownloadError::InvalidVideoSource);
        };
        let api = media_apis
            .video(source)
            .ok_or_else(|| DownloadError::VideoApiNotFound(source.clone()))?;
        tasks.extend(
            video::get_create_download_tasks_for_video_ids(
                &**api,
                &video_ids,
                &request.directory,
                request.quality,
            )
            .await?,
        );
    }

    // First, so it doesn't take these for downloads left unfinished
    let mut queue = download_queue(profile, &db, &media_apis).await?;
    let tasks = create_download_tasks(&db, tasks).await?;
    let queued = queue.add_tasks_to_queue(tasks.clone()).await;
    queue.process();

    // Each as it's queued now (one queued already is as it was)
    Ok(tasks
        .into_iter()
        .map(|task| {
            queued
                .iter()
                .find(|queued| queued.id == task.id)
                .cloned()
                .unwrap_or(task)
        })
        .collect())
}

/// `profile`'s download queue, with its library and its accounts at the sources.
///
/// The first time it's asked for, its downloads that never finished (the server stopped)
/// are queued again, so no task waits or runs without a queue.
///
/// # Errors
///
/// * If the unfinished downloads can't be read from the database
pub(crate) async fn download_queue(
    profile: &str,
    db: &LibraryDatabase,
    media_apis: &MediaApis,
) -> Result<DownloadQueue, DatabaseFetchError> {
    // Held until its unfinished downloads are queued: nobody gets a queue without them
    let mut queues = DOWNLOAD_QUEUES.write().await;
    if let Some(existing) = queues.get(profile) {
        if Arc::ptr_eq(&existing.db.database, &db.database) {
            return Ok(existing.queue.clone());
        }
        // A profile added again after it was removed: its library is another
        existing.queue.stop();
    }

    let unfinished = db::get_unfinished_download_tasks(db).await?;
    let mut queue = DownloadQueue::new()
        .with_database(db.clone())
        .with_downloader(Box::new(MoosicboxDownloader::new(
            db.clone(),
            media_apis.clone(),
        )))
        .add_progress_listener(Box::new({
            let profile = profile.to_string();
            move |event| tell_listeners(&profile, event)
        }));
    if !unfinished.is_empty() {
        log::info!(
            "Going on with {} unfinished downloads of profile {profile}",
            unfinished.len()
        );
        queue.add_tasks_to_queue(unfinished).await;
        queue.process();
    }
    queues.insert(
        profile.to_string(),
        ProfileQueue {
            db: db.clone(),
            queue: queue.clone(),
        },
    );
    drop(queues);
    Ok(queue)
}

/// `profile`'s download queue, if it has been used or resumed.
#[cfg(feature = "api")]
pub(crate) async fn existing_download_queue(profile: &str) -> Option<DownloadQueue> {
    DOWNLOAD_QUEUES
        .read()
        .await
        .get(profile)
        .map(|existing| existing.queue.clone())
}

/// Goes on with `profile`'s downloads that never finished, as when the server stopped
/// while they were waiting or running. To be called once the profile is set up.
///
/// # Errors
///
/// * If the unfinished downloads can't be read from the database
pub async fn resume_downloads(
    profile: &str,
    db: &LibraryDatabase,
    media_apis: &MediaApis,
) -> Result<(), DatabaseFetchError> {
    download_queue(profile, db, media_apis).await.map(|_| ())
}

/// Stops `profile`'s downloads, for when the profile is removed.
pub async fn stop_downloads(profile: &str) {
    let removed = DOWNLOAD_QUEUES.write().await.remove(profile);
    if let Some(removed) = removed {
        removed.queue.stop();
    }
}

/// Stops every profile's downloads, for when the server stops. Those unfinished go on
/// where they were the next time ([`resume_downloads`]).
pub async fn stop_all_downloads() {
    let stopped = std::mem::take(&mut *DOWNLOAD_QUEUES.write().await);
    for stopped in stopped.values() {
        stopped.queue.stop();
    }
}

/// Error getting the download path.
#[derive(Debug, Error)]
pub enum GetDownloadPathError {
    /// Database fetch operation failed
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Failed to get config directory
    #[error("Failed to get config directory")]
    FailedToGetConfigDirectory,
    /// Download location not found
    #[error("Not found")]
    NotFound,
}

/// # Panics
///
/// * If the path cannot be created from the download location string
///
/// # Errors
///
/// * If there is a database error
/// * If there is no config dir set
/// * If the download path is not found
pub async fn get_download_path(
    db: &LibraryDatabase,
    location_id: Option<u64>,
) -> Result<PathBuf, GetDownloadPathError> {
    Ok(if let Some(location_id) = location_id {
        PathBuf::from_str(
            &get_download_location(db, location_id)
                .await?
                .ok_or(GetDownloadPathError::NotFound)?
                .path,
        )
        .unwrap()
    } else {
        get_default_download_path()?
    })
}

/// # Errors
///
/// * If the config directory path fails to be retrieved
pub fn get_default_download_path() -> Result<PathBuf, GetDownloadPathError> {
    Ok(get_config_dir_path()
        .ok_or(GetDownloadPathError::FailedToGetConfigDirectory)?
        .join("downloads"))
}

/// Error creating download tasks from track or album IDs.
#[derive(Debug, Error)]
pub enum GetCreateDownloadTasksError {
    /// Database fetch operation failed
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Music API operation failed
    #[error(transparent)]
    MusicApi(#[from] moosicbox_music_api::Error),
    /// Failed to parse integer value
    #[error(transparent)]
    ParseInt(#[from] ParseIntError),
    /// Failed to parse IDs
    #[error(transparent)]
    ParseIds(#[from] ParseIdsError),
    /// Video API operation failed
    #[error(transparent)]
    VideoApi(#[from] moosicbox_video_api::Error),
    /// Invalid API source
    #[error("Invalid source")]
    InvalidSource,
    /// Track, album, or video not found
    #[error("Not found")]
    NotFound,
}

/// # Errors
///
/// * If there is a database error
/// * If there are errors fetching track/album/artist info
/// * If IDs fail to parse
/// * If given an invalid `ApiSource`
#[allow(clippy::too_many_arguments)]
pub async fn get_create_download_tasks(
    api: &dyn MusicApi,
    download_path: &Path,
    track_id: Option<Id>,
    track_ids: Option<Vec<Id>>,
    album_id: Option<Id>,
    album_ids: Option<Vec<Id>>,
    download_album_cover: bool,
    download_artist_cover: bool,
    quality: Option<AudioQualityTier>,
    source: Option<DownloadApiSource>,
) -> Result<Vec<CreateDownloadTask>, GetCreateDownloadTasksError> {
    let mut tasks = vec![];

    if let Some(album_id) = album_id {
        tasks.extend(
            #[allow(unreachable_code)]
            get_create_download_tasks_for_album_ids(
                api,
                &[Id::try_from_str(&album_id.to_string(), api.source())?],
                download_path,
                source.clone(),
                quality,
                download_album_cover,
                download_artist_cover,
            )
            .await?,
        );
    }

    if let Some(album_ids) = &album_ids {
        #[allow(unreachable_code)]
        tasks.extend(
            get_create_download_tasks_for_album_ids(
                api,
                album_ids,
                download_path,
                source.clone(),
                quality,
                download_album_cover,
                download_artist_cover,
            )
            .await?,
        );
    }

    if let Some(track_id) = track_id {
        tasks.extend(
            #[allow(unreachable_code)]
            get_create_download_tasks_for_track_ids(
                api,
                &[Id::try_from_str(&track_id.to_string(), api.source())?],
                download_path,
                source.clone(),
                quality,
            )
            .await?,
        );
    }

    if let Some(track_ids) = &track_ids {
        tasks.extend(
            get_create_download_tasks_for_track_ids(api, track_ids, download_path, source, quality)
                .await?,
        );
    }

    Ok(tasks)
}

/// Tracks the source doesn't have any more are left out, unless that leaves
/// none.
///
/// # Errors
///
/// * If there is a database error
/// * If there are errors fetching track/album/artist info
/// * If the source has none of the tracks
/// * If IDs fail to parse
/// * If given an invalid `ApiSource`
pub async fn get_create_download_tasks_for_track_ids(
    api: &dyn MusicApi,
    track_ids: &[Id],
    download_path: &Path,
    source: Option<DownloadApiSource>,
    quality: Option<AudioQualityTier>,
) -> Result<Vec<CreateDownloadTask>, GetCreateDownloadTasksError> {
    let tracks = api.tracks(Some(track_ids), None, None, None, None).await?;
    log::debug!(
        "get_create_download_tasks_for_track_ids: track_ids={track_ids:?} tracks={:?}",
        tracks.items()
    );

    if tracks.is_empty() && !track_ids.is_empty() {
        return Err(GetCreateDownloadTasksError::NotFound);
    }

    get_create_download_tasks_for_tracks(api, &tracks, download_path, source, quality).await
}

/// # Panics
///
/// * If the track `Path` fails to be converted to a `str`
///
/// # Errors
///
/// * If there is a database error
/// * If there are errors fetching track/album/artist info
/// * If IDs fail to parse
/// * If given an invalid `ApiSource`
pub async fn get_create_download_tasks_for_tracks(
    api: &dyn MusicApi,
    tracks: &[Track],
    download_path: &Path,
    source: Option<DownloadApiSource>,
    quality: Option<AudioQualityTier>,
) -> Result<Vec<CreateDownloadTask>, GetCreateDownloadTasksError> {
    let mut tasks = vec![];

    for track in tracks {
        let source = source
            .clone()
            .unwrap_or_else(|| track.track_source.clone().try_into().unwrap());

        let quality = quality.unwrap_or(AudioQualityTier::Highest);

        let album = api.album(&track.album_id).await?;

        let path = download_path
            .join(sanitize_filename(&track.artist))
            .join(sanitize_filename(&track.album))
            .join(get_filename_for_track(
                track,
                track.stream_format().and_then(|format| format.extension()),
            ));
        let path = to_native_path(path.to_str().unwrap());

        tasks.push(CreateDownloadTask {
            file_path: path,
            item: DownloadItem::Track {
                track_id: track.id.clone(),
                source,
                quality,
                artist_id: track.artist_id.clone(),
                artist: track.artist.clone(),
                album_id: track.album_id.clone(),
                album: track.album.clone(),
                title: track.title.clone(),
                contains_cover: album.is_some_and(|x| x.artwork.is_some()),
            },
        });
    }

    Ok(tasks)
}

/// # Panics
///
/// * If the album `Path` fails to be converted to a `str`
///
/// # Errors
///
/// * If there is a database error
/// * If there are errors fetching track/album/artist info
/// * If IDs fail to parse
/// * If given an invalid `ApiSource`
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub async fn get_create_download_tasks_for_album_ids(
    api: &dyn MusicApi,
    album_ids: &[Id],
    download_path: &Path,
    source: Option<DownloadApiSource>,
    quality: Option<AudioQualityTier>,
    download_album_cover: bool,
    download_artist_cover: bool,
) -> Result<Vec<CreateDownloadTask>, GetCreateDownloadTasksError> {
    let mut tasks = vec![];
    let source = source
        .clone()
        .unwrap_or_else(|| api.source().clone().into());

    for album_id in album_ids {
        let album = api
            .album(album_id)
            .await?
            .ok_or(GetCreateDownloadTasksError::NotFound)?;

        if download_album_cover || download_artist_cover {
            let album_path = download_path
                .join(sanitize_filename(&album.artist))
                .join(sanitize_filename(&album.title));

            let path = to_native_path(album_path.join("cover.jpg").to_str().unwrap());

            if download_artist_cover {
                let artist = api
                    .artist(&album.artist_id)
                    .await?
                    .ok_or(GetCreateDownloadTasksError::NotFound)?;

                let path = to_native_path(
                    album_path
                        .parent()
                        .unwrap()
                        .join("artist.jpg")
                        .to_str()
                        .unwrap(),
                );

                if artist.cover.is_some() {
                    #[allow(unreachable_code)]
                    tasks.push(CreateDownloadTask {
                        file_path: path,
                        item: DownloadItem::ArtistCover {
                            album_id: album_id.to_owned(),
                            source: source.clone(),
                            artist_id: artist.id,
                            title: artist.title,
                            contains_cover: artist.cover.is_some(),
                        },
                    });
                }
            }

            if download_album_cover && album.artwork.is_some() {
                #[allow(unreachable_code)]
                tasks.push(CreateDownloadTask {
                    file_path: path,
                    item: DownloadItem::AlbumCover {
                        album_id: album_id.to_owned(),
                        source: source.clone(),
                        artist_id: album.artist_id,
                        artist: album.artist,
                        title: album.title,
                        contains_cover: album.artwork.is_some(),
                    },
                });
            }
        }

        let tracks = api
            .album_tracks(album_id, None, None, None, None)
            .await?
            .with_rest_of_items_in_batches()
            .await?
            .into_iter()
            .filter(|track| match source.clone() {
                DownloadApiSource::MoosicBox(_) => track.track_source == TrackApiSource::Local,
                DownloadApiSource::Api(source) => track.track_source == source.into(),
            })
            .collect::<Vec<_>>();

        if tracks.is_empty() {
            continue;
        }

        tasks.extend(
            get_create_download_tasks_for_tracks(
                api,
                &tracks,
                download_path,
                Some(source.clone()),
                quality,
            )
            .await?,
        );
    }

    Ok(tasks)
}

/// Error creating download tasks in the database.
#[derive(Debug, Error)]
pub enum CreateDownloadTasksError {
    /// Database fetch operation failed
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
}

/// Stores `tasks`, those of tracks with a path no other track was downloaded to (see
/// [`db::claim_track_path`]).
///
/// # Errors
///
/// * If the download tasks fail to be created in the database
pub async fn create_download_tasks(
    db: &LibraryDatabase,
    tasks: Vec<CreateDownloadTask>,
) -> Result<Vec<DownloadTask>, CreateDownloadTasksError> {
    let mut results = vec![];

    for mut task in tasks {
        if let DownloadItem::Track {
            source, track_id, ..
        } = &task.item
        {
            task.file_path = claim_track_path(db, &task.file_path, source, track_id).await?;
        }
        results.push(create_download_task(db, &task).await?);
    }

    Ok(results)
}

/// Generates a filename for a track based on its number and title.
///
/// Returns a sanitized filename in the format `{track_number}_{track_title}.{extension}`,
/// or without an extension when none is given. A download task's file name takes the
/// extension of the track's catalog format; the download itself names the file after the
/// container it actually gets (see [`downloaded_track_path`]).
fn get_filename_for_track(track: &Track, extension: Option<&str>) -> String {
    let stem = format!("{}_{}", track.number, sanitize_filename(&track.title));
    match extension {
        Some(extension) => format!("{stem}.{extension}"),
        None => stem,
    }
}

/// What a download of `source` writes to disk.
///
/// The source's own bytes, or for a segmented source (several resources, never passed on
/// as they are) its audio transcoded to the nearest `AudioFormat`, in the container that
/// encoder writes (ADTS for AAC).
#[must_use]
pub fn downloaded_format(source: &MediaStreamSource) -> StreamFormat {
    let format = source.format();
    if !matches!(source, MediaStreamSource::Segmented { .. }) {
        return format;
    }
    format
        .nearest_audio_format()
        .and_then(|output| {
            Some(StreamFormat::audio(
                ContainerFormat::of_encoded(output)?,
                format.audio_codec()?,
            ))
        })
        .unwrap_or(format)
}

/// Where a download in `format` is saved.
///
/// `path` with the extension of `format`'s container (`.flac`, `.mp3`, `.m4a`, `.webm`,
/// ...), so the file is named for what it holds whatever extension its task was created
/// with. A format without a known container keeps `path` as it is.
#[must_use]
pub fn downloaded_track_path(path: &Path, format: &StreamFormat) -> PathBuf {
    format.extension().map_or_else(
        || path.to_path_buf(),
        |extension| path.with_extension(extension),
    )
}

/// The tag format to write to a file in `container`.
///
/// Vorbis comments for FLAC, `ID3v2` for MP3, and MP4 atoms for MP4. `None` for
/// containers that can't be tagged (Ogg, `WebM`, Matroska, ADTS, WAV, MPEG-TS, unknown).
#[must_use]
pub const fn tag_type_for_container(container: ContainerFormat) -> Option<TagType> {
    match container {
        ContainerFormat::Flac => Some(TagType::Flac),
        ContainerFormat::Mp3 => Some(TagType::Id3v2),
        ContainerFormat::Mp4 => Some(TagType::Mp4),
        ContainerFormat::Ogg
        | ContainerFormat::WebM
        | ContainerFormat::Matroska
        | ContainerFormat::MpegTs
        | ContainerFormat::Adts
        | ContainerFormat::Wav
        | ContainerFormat::Unknown => None,
    }
}

/// A downloaded track and where it was saved.
#[derive(Debug, Clone)]
pub struct DownloadedTrack {
    /// The track.
    pub track: Track,
    /// The file it was saved to, named for its container (see [`downloaded_track_path`]).
    pub path: String,
    /// Whether it replaced a file.
    pub outcome: DownloadOutcome,
}

/// Error downloading a track.
#[derive(Debug, Error)]
pub enum DownloadTrackError {
    /// Database fetch operation failed
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Music API operation failed
    #[error(transparent)]
    MusicApi(#[from] moosicbox_music_api::Error),
    /// Failed to fetch the track's bytes
    #[error(transparent)]
    Fetch(#[from] FetchError),
    /// I/O operation failed
    #[error(transparent)]
    IO(#[from] tokio::io::Error),
    /// Failed to tag track file
    #[error(transparent)]
    TagTrackFile(#[from] TagTrackFileError),
    /// Invalid track source
    #[error("Invalid source")]
    InvalidSource,
    /// Track not found
    #[error("Not found")]
    NotFound,
}

impl DownloadTrackError {
    /// Whether trying again may succeed (see [`FetchError::is_transient`]).
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Fetch(e) => e.is_transient(),
            Self::MusicApi(e) => fetch::is_transient_music_api(e),
            Self::DatabaseFetch(_)
            | Self::IO(_)
            | Self::TagTrackFile(_)
            | Self::InvalidSource
            | Self::NotFound => false,
        }
    }
}

/// Downloads a track, once: an attempt that fails isn't repeated here (the download queue
/// does), but keeps what it fetched for the next one to continue.
///
/// # Errors
///
/// * If there is a database error
/// * If there are errors fetching track/album/artist info
/// * If failed to fetch the track source
/// * If failed to add tags to the downloaded audio file
/// * If an IO error occurs
/// * If there is an error saving the bytes stream to the file
/// * If failed to get the content length of the audio data to download
/// * If given an invalid `ApiSource`
/// * If an item is not found
///
/// The file is saved at `path` with the extension of the container it is downloaded in
/// (see [`downloaded_track_path`]); the returned [`DownloadedTrack`] says where. It gets
/// there once it's complete and tagged (see [`partial`]), replacing the file that's there
/// as a whole.
#[allow(clippy::too_many_arguments)]
pub async fn download_track_id(
    api: &dyn MusicApi,
    path: &str,
    track_id: &Id,
    quality: AudioQualityTier,
    source: DownloadApiSource,
    on_progress: Arc<switchy_async::sync::Mutex<ProgressListener>>,
    speed: Arc<AtomicF64>,
    timeout_duration: Option<Duration>,
) -> Result<DownloadedTrack, DownloadTrackError> {
    log::debug!(
        "Starting download for track_id={track_id} quality={quality:?} source={source:?} path={path}"
    );

    let track = within(timeout_duration, api.track(track_id))
        .await??
        .ok_or(DownloadTrackError::NotFound)?;

    let (path, outcome) = download_track(
        api,
        path,
        &track,
        quality,
        &Progress {
            listener: on_progress,
            speed,
        },
        timeout_duration,
    )
    .await?;

    Ok(DownloadedTrack {
        track,
        path: path.to_str().unwrap_or_default().to_string(),
        outcome,
    })
}

/// Downloads `track`, returning where it was saved and whether it replaced a file there.
///
/// # Errors
///
/// * If the track's source can't be resolved, or it has none
/// * If its bytes can't be fetched or written
/// * If the downloaded file can't be tagged
// The partial download is held until it's published or given up
#[allow(clippy::significant_drop_tightening)]
async fn download_track(
    api: &dyn MusicApi,
    path: &str,
    track: &Track,
    quality: AudioQualityTier,
    progress: &Progress,
    timeout_duration: Option<Duration>,
) -> Result<(PathBuf, DownloadOutcome), DownloadTrackError> {
    log::debug!("Starting download for track={track:?} quality={quality:?} path={path}");

    let source = within(
        timeout_duration,
        api.media_source(track.into(), MediaQualityRequest::audio_only(quality)),
    )
    .await??
    .ok_or(DownloadTrackError::InvalidSource)?;

    // Named for what is saved: a lossy quality of a FLAC catalog track is an MP3 or
    // M4A file, a video source's audio a WebM file.
    let format = downloaded_format(&source);
    let track_path = downloaded_track_path(Path::new(path), &format);
    if let Some(saved_path) = track_path.to_str()
        && saved_path != path
    {
        progress
            .tell(GenericProgressEvent::Path {
                path: saved_path.to_string(),
            })
            .await;
    }

    let partial = PartialDownload::acquire(&track_path).await?;

    if matches!(source, MediaStreamSource::Segmented { .. }) {
        // Produced in its own format rather than passed on, so a partial download can't be
        // resumed by byte offset, and its size isn't known until it's read
        let bytes = within(
            timeout_duration,
            get_track_bytes(
                api,
                &track.id,
                source,
                AudioFormat::Source,
                false,
                None,
                None,
            ),
        )
        .await?
        .map_err(FetchError::from)?;
        fetch_stream(
            flattened(bytes.stream),
            None,
            &partial,
            progress,
            timeout_duration,
        )
        .await?;
    } else {
        let content = format!(
            "track {} {} {} {}",
            api.source(),
            track.id,
            quality.as_ref(),
            format.label()
        );
        fetch_source(
            &source,
            None,
            &content,
            &partial,
            progress,
            timeout_duration,
        )
        .await?;
    }

    // Tagged, they aren't the source's bytes anymore
    partial.forget_record().await;
    match tag_track_file(partial.bytes(), track, format.container) {
        Ok(true) => {}
        Ok(false) => log::debug!(
            "Not tagging {}: {} files can't be tagged",
            track_path.display(),
            format.container
        ),
        Err(e) => {
            partial.discard().await;
            return Err(e.into());
        }
    }
    let file = partial.bytes().to_path_buf();
    progress.tell(GenericProgressEvent::Publishing).await;
    let outcome = partial.publish(&file).await?;

    log::debug!(
        "Completed track download: {outcome:?} {}",
        track_path.display()
    );

    Ok((track_path, outcome))
}

/// Error tagging a track file with metadata.
#[derive(Debug, Error)]
pub enum TagTrackFileError {
    /// Failed to tag audio file
    #[error(transparent)]
    Tag(#[from] moosicbox_audiotags::Error),
}

/// # Panics
///
/// * If the track number fails to be converted to a `u16`
/// * If the track `Path` fails to be converted to a `str`
///
/// Tags the file at `track_path`, a `container` file, with `track`'s metadata, in the tag
/// format of its container (see [`tag_type_for_container`]). Returns whether it was
/// tagged: a container without a tag format is left as it is.
///
/// # Errors
///
/// * If `moosicbox_audiotags` fails to tag the audio file
pub fn tag_track_file(
    track_path: &Path,
    track: &Track,
    container: ContainerFormat,
) -> Result<bool, TagTrackFileError> {
    let Some(tag_type) = tag_type_for_container(container) else {
        return Ok(false);
    };
    log::debug!(
        "Adding {tag_type:?} tags to track_path={}",
        track_path.display()
    );

    let mut tag = read_tag(track_path, tag_type)?;

    tag.set_title(&track.title);
    tag.set_track_number(u16::try_from(track.number).unwrap());
    tag.set_album_title(&track.album);
    tag.set_artist(&track.artist);
    tag.set_album_artist(&track.artist);

    if let Some(date) = &track.date_released
        && let Ok(timestamp) = Timestamp::from_str(date)
    {
        tag.set_date(timestamp);
    }

    tag.write_to_path(track_path.to_str().unwrap())?;

    Ok(true)
}

/// Reads the `tag_type` tag of the file at `path`, whatever its extension
/// (`moosicbox_audiotags::Tag` refuses extensions it doesn't know, even told the type).
pub(crate) fn read_tag(
    path: &Path,
    tag_type: TagType,
) -> Result<Box<dyn AudioTag + Send + Sync>, moosicbox_audiotags::Error> {
    Ok(match tag_type {
        TagType::Id3v2 => match Id3v2Tag::read_from_path(path) {
            Ok(tag) => Box::new(tag),
            // Not every MP3 file comes with one
            Err(moosicbox_audiotags::Error::Id3TagError(id3::Error {
                kind: id3::ErrorKind::NoTag,
                ..
            })) => Box::new(Id3v2Tag::new()),
            Err(e) => return Err(e),
        },
        TagType::Flac => Box::new(FlacTag::read_from_path(path)?),
        TagType::Mp4 => Box::new(Mp4Tag::read_from_path(path)?),
    })
}

/// Error downloading an album.
#[derive(Debug, Error)]
pub enum DownloadAlbumError {
    /// Database fetch operation failed
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Music API operation failed
    #[error(transparent)]
    MusicApi(#[from] moosicbox_music_api::Error),
    /// Failed to download track
    #[error(transparent)]
    DownloadTrack(#[from] DownloadTrackError),
    /// I/O operation failed
    #[error(transparent)]
    IO(#[from] std::io::Error),
    /// Failed to fetch a cover's bytes
    #[error(transparent)]
    Fetch(#[from] FetchError),
    /// Failed to get artist cover
    #[error(transparent)]
    ArtistCover(#[from] ArtistCoverError),
    /// Failed to get album cover
    #[error(transparent)]
    AlbumCover(#[from] AlbumCoverError),
    /// Invalid album source
    #[error("Invalid source")]
    InvalidSource,
    /// Album not found
    #[error("Not found")]
    NotFound,
}

impl DownloadAlbumError {
    /// Whether trying again may succeed (see [`FetchError::is_transient`]).
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Self::DownloadTrack(e) => e.is_transient(),
            Self::Fetch(e) => e.is_transient(),
            Self::MusicApi(e)
            | Self::AlbumCover(AlbumCoverError::MusicApi(e))
            | Self::ArtistCover(ArtistCoverError::MusicApi(e)) => fetch::is_transient_music_api(e),
            // Also how a cover that couldn't be fetched is reported
            Self::AlbumCover(AlbumCoverError::NotFound(_))
            | Self::ArtistCover(ArtistCoverError::NotFound(..)) => true,
            Self::DatabaseFetch(_)
            | Self::IO(_)
            | Self::ArtistCover(_)
            | Self::AlbumCover(_)
            | Self::InvalidSource
            | Self::NotFound => false,
        }
    }
}

/// # Errors
///
/// * If there is a database error
/// * If there are errors fetching track/album/artist info
/// * If failed to fetch the track source
/// * If failed to add tags to the downloaded audio file
/// * If an IO error occurs
/// * If there is an error saving the bytes stream to the file
/// * If failed to get the content length of the audio data to download
/// * If given an invalid `ApiSource`
/// * If an item is not found
///
/// # Panics
///
/// * If `source` is `DownloadApiSource::MoosicBox`, because this code path is not implemented
#[allow(clippy::too_many_arguments)]
pub async fn download_album_id(
    api: &dyn MusicApi,
    db: &LibraryDatabase,
    path: &str,
    album_id: &Id,
    try_download_album_cover: bool,
    try_download_artist_cover: bool,
    quality: AudioQualityTier,
    source: DownloadApiSource,
    on_progress: Arc<switchy_async::sync::Mutex<ProgressListener>>,
    speed: Arc<AtomicF64>,
    timeout_duration: Option<Duration>,
) -> Result<(), DownloadAlbumError> {
    log::debug!(
        "Starting download for album_id={album_id} quality={quality:?} source={source:?} path={path}"
    );

    let tracks = api
        .album_tracks(album_id, None, None, None, None)
        .await?
        .with_rest_of_items_in_batches()
        .await?
        .into_iter()
        .filter(|track| match source.clone() {
            DownloadApiSource::MoosicBox(_) => unimplemented!(),
            DownloadApiSource::Api(source) => track.track_source == source.into(),
        })
        .collect::<Vec<_>>();

    for track in &tracks {
        download_track(
            api,
            path,
            track,
            quality,
            &Progress {
                listener: on_progress.clone(),
                speed: speed.clone(),
            },
            timeout_duration,
        )
        .await?;
    }

    log::debug!("Completed album download for {} tracks", tracks.len());

    if try_download_album_cover {
        download_album_cover(
            api,
            db,
            path,
            album_id,
            on_progress.clone(),
            speed.clone(),
            timeout_duration,
        )
        .await?;
    }

    if try_download_artist_cover {
        download_artist_cover(
            api,
            db,
            path,
            album_id,
            on_progress,
            speed,
            timeout_duration,
        )
        .await?;
    }

    Ok(())
}

/// Saves the cover `cover` gets to `path`, unless a file is there already (it may be one
/// the user chose), which is skipped. One that ends partway, as a download that was
/// stopped used to leave it, is replaced.
async fn download_cover<E>(
    path: &str,
    progress: &Progress,
    timeout_duration: Option<Duration>,
    cover: impl Future<Output = Result<CoverBytes, E>> + Send,
) -> Result<DownloadOutcome, DownloadAlbumError>
where
    DownloadAlbumError: From<E>,
{
    let path = Path::new(path);
    let partial = PartialDownload::acquire(path).await?;
    if is_whole_image(path).await {
        log::debug!("The cover {} is already downloaded", path.display());
        partial.discard().await;
        return Ok(DownloadOutcome::Skipped);
    }

    let cover = within(timeout_duration, cover).await??;
    fetch_stream(
        flattened(cover.stream),
        cover.size,
        &partial,
        progress,
        timeout_duration,
    )
    .await?;
    let file = partial.bytes().to_path_buf();
    progress.tell(GenericProgressEvent::Publishing).await;
    Ok(partial.publish(&file).await?)
}

/// Downloads an album's cover to `path`, unless there is a file already.
///
/// # Errors
///
/// * If there is a database error
/// * If there are errors fetching the album's info, or it isn't found
/// * If its cover can't be fetched, or it has none
/// * If an IO error occurs
#[allow(clippy::too_many_arguments)]
pub async fn download_album_cover(
    api: &dyn MusicApi,
    db: &LibraryDatabase,
    path: &str,
    album_id: &Id,
    on_progress: Arc<switchy_async::sync::Mutex<ProgressListener>>,
    speed: Arc<AtomicF64>,
    timeout_duration: Option<Duration>,
) -> Result<(Album, DownloadOutcome), DownloadAlbumError> {
    log::debug!("Downloading album cover path={path}");

    let album = within(timeout_duration, api.album(album_id))
        .await??
        .ok_or(DownloadAlbumError::NotFound)?;
    let outcome = download_cover(
        path,
        &Progress {
            listener: on_progress,
            speed,
        },
        timeout_duration,
        get_album_cover_bytes(api, db, &album, ImageCoverSize::Max, true),
    )
    .await?;

    log::debug!("Completed album cover download: {outcome:?}");

    Ok((album, outcome))
}

/// Downloads the cover of an album's artist to `path`, unless there is a file already.
///
/// # Errors
///
/// * If there is a database error
/// * If there are errors fetching the artist's info, or they aren't found
/// * If their cover can't be fetched, or they have none
/// * If an IO error occurs
#[allow(clippy::too_many_arguments)]
pub async fn download_artist_cover(
    api: &dyn MusicApi,
    db: &LibraryDatabase,
    path: &str,
    album_id: &Id,
    on_progress: Arc<switchy_async::sync::Mutex<ProgressListener>>,
    speed: Arc<AtomicF64>,
    timeout_duration: Option<Duration>,
) -> Result<(Artist, DownloadOutcome), DownloadAlbumError> {
    log::debug!("Downloading artist cover path={path}");

    let artist = within(timeout_duration, api.album_artist(album_id))
        .await??
        .ok_or(DownloadAlbumError::NotFound)?;
    let outcome = download_cover(
        path,
        &Progress {
            listener: on_progress,
            speed,
        },
        timeout_duration,
        get_artist_cover_bytes(api, db, &artist, ImageCoverSize::Max, true),
    )
    .await?;

    log::debug!("Completed artist cover download: {outcome:?}");

    Ok((artist, outcome))
}

/// Trait for downloading music content.
///
/// Implementers provide functionality to download tracks, album covers, and artist covers.
/// Each call is one attempt: a file is only at its path once it's complete, and what a
/// failed attempt fetched may be kept for the next (see [`partial`]). The download queue
/// makes the attempts.
#[async_trait]
pub trait Downloader {
    /// Returns the current download speed in bytes per second, if available.
    fn speed(&self) -> Option<f64> {
        None
    }

    /// Downloads a track by ID.
    ///
    /// # Errors
    ///
    /// * If there is a database error
    /// * If there are errors fetching track info
    /// * If failed to fetch the track source
    /// * If failed to add tags to the downloaded audio file
    /// * If an IO error occurs
    /// * If there is an error saving the bytes stream to the file
    /// * If failed to get the content length of the audio data to download
    /// * If given an invalid `ApiSource`
    /// * If the track is not found
    async fn download_track_id(
        &self,
        path: &str,
        track_id: &Id,
        quality: AudioQualityTier,
        source: DownloadApiSource,
        on_progress: ProgressListener,
        timeout_duration: Option<Duration>,
    ) -> Result<DownloadedTrack, DownloadTrackError>;

    /// Downloads an album cover by album ID.
    ///
    /// # Errors
    ///
    /// * If there is a database error
    /// * If there are errors fetching album info
    /// * If an IO error occurs
    /// * If there is an error saving the bytes stream to the file
    /// * If the album is not found
    async fn download_album_cover(
        &self,
        path: &str,
        album_id: &Id,
        source: DownloadApiSource,
        on_progress: ProgressListener,
        timeout_duration: Option<Duration>,
    ) -> Result<(Album, DownloadOutcome), DownloadAlbumError>;

    /// Downloads an artist cover by album ID.
    ///
    /// # Errors
    ///
    /// * If there is a database error
    /// * If there are errors fetching artist info
    /// * If an IO error occurs
    /// * If there is an error saving the bytes stream to the file
    /// * If the artist is not found
    async fn download_artist_cover(
        &self,
        path: &str,
        album_id: &Id,
        source: DownloadApiSource,
        on_progress: ProgressListener,
        timeout_duration: Option<Duration>,
    ) -> Result<(Artist, DownloadOutcome), DownloadAlbumError>;

    /// Downloads a video's audio by video ID (see [`video::download_video_id`]).
    ///
    /// # Errors
    ///
    /// * If `source` isn't a source of this server with a video API
    /// * If the video or a stream of it is not found, or the stream isn't audio only
    /// * If fetching, saving, remuxing, or tagging the audio fails
    /// * If the video can't be added to the library and linked to its file
    async fn download_video_id(
        &self,
        path: &str,
        video_id: &Id,
        quality: AudioQualityTier,
        source: DownloadApiSource,
        on_progress: ProgressListener,
        timeout_duration: Option<Duration>,
    ) -> Result<DownloadedVideo, DownloadVideoError>;
}

/// `MoosicBox` implementation of the `Downloader` trait.
///
/// Provides music and video downloading functionality using the `MoosicBox` media APIs.
pub struct MoosicboxDownloader {
    speed: Arc<AtomicF64>,
    db: LibraryDatabase,
    media_apis: MediaApis,
}

impl MoosicboxDownloader {
    /// Creates a new `MoosicboxDownloader` instance.
    #[must_use]
    pub fn new(db: LibraryDatabase, media_apis: MediaApis) -> Self {
        Self {
            speed: Arc::new(AtomicF64::new(0.0)),
            db,
            media_apis,
        }
    }
}

#[async_trait]
impl Downloader for MoosicboxDownloader {
    fn speed(&self) -> Option<f64> {
        Some(self.speed.load(std::sync::atomic::Ordering::SeqCst))
    }

    async fn download_track_id(
        &self,
        path: &str,
        track_id: &Id,
        quality: AudioQualityTier,
        source: DownloadApiSource,
        on_progress: ProgressListener,
        timeout_duration: Option<Duration>,
    ) -> Result<DownloadedTrack, DownloadTrackError> {
        download_track_id(
            &**music_api_from_source(&self.media_apis.music_apis(), source.clone())?,
            path,
            track_id,
            quality,
            source,
            Arc::new(switchy_async::sync::Mutex::new(on_progress)),
            self.speed.clone(),
            timeout_duration,
        )
        .await
    }

    async fn download_album_cover(
        &self,
        path: &str,
        album_id: &Id,
        source: DownloadApiSource,
        on_progress: ProgressListener,
        timeout_duration: Option<Duration>,
    ) -> Result<(Album, DownloadOutcome), DownloadAlbumError> {
        download_album_cover(
            &**music_api_from_source(&self.media_apis.music_apis(), source.clone())?,
            &self.db,
            path,
            album_id,
            Arc::new(switchy_async::sync::Mutex::new(on_progress)),
            self.speed.clone(),
            timeout_duration,
        )
        .await
    }

    async fn download_artist_cover(
        &self,
        path: &str,
        album_id: &Id,
        source: DownloadApiSource,
        on_progress: ProgressListener,
        timeout_duration: Option<Duration>,
    ) -> Result<(Artist, DownloadOutcome), DownloadAlbumError> {
        download_artist_cover(
            &**music_api_from_source(&self.media_apis.music_apis(), source.clone())?,
            &self.db,
            path,
            album_id,
            Arc::new(switchy_async::sync::Mutex::new(on_progress)),
            self.speed.clone(),
            timeout_duration,
        )
        .await
    }

    async fn download_video_id(
        &self,
        path: &str,
        video_id: &Id,
        quality: AudioQualityTier,
        source: DownloadApiSource,
        on_progress: ProgressListener,
        timeout_duration: Option<Duration>,
    ) -> Result<DownloadedVideo, DownloadVideoError> {
        let DownloadApiSource::Api(api_source) = &source else {
            return Err(DownloadVideoError::InvalidSource(source));
        };
        video::download_video_id(
            &self.media_apis,
            &self.db,
            path,
            api_source,
            video_id,
            quality,
            Arc::new(switchy_async::sync::Mutex::new(on_progress)),
            self.speed.clone(),
            timeout_duration,
        )
        .await
    }
}

#[cfg(test)]
mod recovery_tests;

#[cfg(test)]
mod test {
    use moosicbox_music_api::models::{AudioCodec, VideoCodec, VideoStreamInfo};

    use super::*;
    use moosicbox_audiotags::Tag;
    use moosicbox_music_models::Track;
    use pretty_assertions::assert_eq;

    static TIDAL_API_SOURCE: LazyLock<ApiSource> =
        LazyLock::new(|| ApiSource::register("Tidal", "Tidal"));

    #[test_log::test]
    fn can_deserialize_and_serialize_moosicbox_download_api_source() {
        let serialized =
            serde_json::to_string(&DownloadApiSource::MoosicBox("test".to_string())).unwrap();
        log::debug!("serialized: {serialized}");
        serde_json::from_str::<DownloadApiSource>(&serialized).unwrap();
    }

    #[test_log::test]
    fn can_deserialize_and_serialize_api_download_api_source() {
        let serialized =
            serde_json::to_string(&DownloadApiSource::Api(TIDAL_API_SOURCE.clone())).unwrap();
        log::debug!("serialized: {serialized}");
        serde_json::from_str::<DownloadApiSource>(&serialized).unwrap();
    }

    #[test_log::test]
    fn test_download_api_source_from_api_source() {
        let api_source = TIDAL_API_SOURCE.clone();
        let download_source: DownloadApiSource = api_source.clone().into();

        assert_eq!(download_source, DownloadApiSource::Api(api_source));
    }

    #[test_log::test]
    fn test_api_source_from_download_api_source_moosicbox() {
        let download_source = DownloadApiSource::MoosicBox("http://localhost".to_string());
        let api_source: ApiSource = download_source.into();

        assert_eq!(api_source, ApiSource::library());
    }

    #[test_log::test]
    fn test_api_source_from_download_api_source_api() {
        let original_api_source = TIDAL_API_SOURCE.clone();
        let download_source = DownloadApiSource::Api(original_api_source.clone());
        let api_source: ApiSource = download_source.into();

        assert_eq!(api_source, original_api_source);
    }

    #[test_log::test]
    fn test_try_from_track_api_source_api() {
        let track_source = TrackApiSource::Api(TIDAL_API_SOURCE.clone());
        let result: Result<DownloadApiSource, TryFromTrackApiSourceError> = track_source.try_into();

        assert!(result.is_ok());
        assert_eq!(
            result.unwrap(),
            DownloadApiSource::Api(TIDAL_API_SOURCE.clone())
        );
    }

    /// Which of the tracks `asked` for by ID get a download, from a service
    /// that only has track 1.
    async fn downloads_of(
        asked: &[Id],
    ) -> Result<Vec<CreateDownloadTask>, GetCreateDownloadTasksError> {
        let api = moosicbox_media_api::test_utils::FakeMusicApi::new(TIDAL_API_SOURCE.clone())
            .with_tracks(vec![Track {
                id: 1.into(),
                track_source: TIDAL_API_SOURCE.clone().into(),
                api_source: TIDAL_API_SOURCE.clone(),
                ..Default::default()
            }]);
        get_create_download_tasks_for_track_ids(&api, asked, Path::new("/music"), None, None).await
    }

    #[test_log::test(switchy_async::test)]
    async fn tracks_that_are_gone_are_left_out_unless_all_are() {
        let tasks = downloads_of(&[1.into(), 2.into()]).await.unwrap();
        assert_eq!(tasks.len(), 1);
        assert!(matches!(
            &tasks[0].item,
            DownloadItem::Track { track_id, .. } if *track_id == Id::Number(1)
        ));

        assert!(matches!(
            downloads_of(&[2.into(), 3.into()]).await,
            Err(GetCreateDownloadTasksError::NotFound)
        ));

        // Nothing asked for isn't an error
        assert_eq!(downloads_of(&[]).await.unwrap().len(), 0);
    }

    #[test_log::test]
    fn test_try_from_track_api_source_local_fails() {
        let track_source = TrackApiSource::Local;
        let result: Result<DownloadApiSource, TryFromTrackApiSourceError> = track_source.try_into();

        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            TryFromTrackApiSourceError::InvalidSource
        ));
    }

    #[test_log::test]
    fn test_get_filename_for_track_formats_correctly() {
        let track = Track {
            number: 1,
            title: "Test Song".to_string(),
            ..Default::default()
        };

        let filename = get_filename_for_track(&track, Some("flac"));

        // sanitize_filename replaces spaces with underscores
        assert_eq!(filename, "1_Test_Song.flac");
        assert_eq!(
            get_filename_for_track(&track, Some("m4a")),
            "1_Test_Song.m4a"
        );
        // A track whose format isn't known has no extension until it's downloaded.
        assert_eq!(get_filename_for_track(&track, None), "1_Test_Song");
    }

    #[test_log::test]
    fn test_get_filename_for_track_sanitizes_special_characters() {
        let track = Track {
            number: 5,
            title: "Test/Song: With* Special? Chars".to_string(),
            ..Default::default()
        };

        let filename = get_filename_for_track(&track, Some("flac"));

        // Should sanitize special characters that are invalid in filenames
        assert!(filename.starts_with("5_"));
        assert!(
            std::path::Path::new(&filename)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("flac"))
        );
        assert!(!filename.contains('/'));
        assert!(!filename.contains(':'));
    }

    #[test_log::test]
    fn test_get_filename_for_track_handles_double_digit_track_numbers() {
        let track = Track {
            number: 42,
            title: "Answer".to_string(),
            ..Default::default()
        };

        let filename = get_filename_for_track(&track, Some("mp3"));

        assert_eq!(filename, "42_Answer.mp3");
    }

    fn local_source(format: StreamFormat) -> MediaStreamSource {
        MediaStreamSource::LocalFilePath {
            path: "/music/track".to_string(),
            format,
            media: moosicbox_music_api::models::MediaRef::track(1, TrackApiSource::Local),
        }
    }

    fn segmented_source(format: StreamFormat) -> MediaStreamSource {
        MediaStreamSource::Segmented {
            stream: moosicbox_music_api::models::SegmentedStream {
                container: moosicbox_music_api::models::SegmentContainer::Mp4,
                init: None,
                segments: vec![],
            },
            format,
            media: moosicbox_music_api::models::MediaRef::track(1, TrackApiSource::Local),
            headers: None,
        }
    }

    #[test_log::test]
    fn downloads_are_named_for_their_container() {
        let path = Path::new("/music/artist/album/1_Song.flac");
        for (format, expected) in [
            (
                StreamFormat::audio(ContainerFormat::Flac, AudioCodec::Flac),
                "/music/artist/album/1_Song.flac",
            ),
            (
                StreamFormat::audio(ContainerFormat::Mp3, AudioCodec::Mp3),
                "/music/artist/album/1_Song.mp3",
            ),
            (
                StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac),
                "/music/artist/album/1_Song.m4a",
            ),
            (
                StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus),
                "/music/artist/album/1_Song.webm",
            ),
            (
                StreamFormat::audio(ContainerFormat::Ogg, AudioCodec::Opus),
                "/music/artist/album/1_Song.opus",
            ),
            (
                StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac)
                    .with_video(VideoStreamInfo::new(VideoCodec::H264)),
                "/music/artist/album/1_Song.mp4",
            ),
            (
                StreamFormat::audio(ContainerFormat::Adts, AudioCodec::Aac),
                "/music/artist/album/1_Song.aac",
            ),
            // Nothing known about the container: the task's path stays.
            (
                StreamFormat::unknown_audio(),
                "/music/artist/album/1_Song.flac",
            ),
        ] {
            assert_eq!(
                downloaded_track_path(path, &format),
                PathBuf::from(expected),
                "{format:?}"
            );
        }
        // A path without an extension gets one.
        assert_eq!(
            downloaded_track_path(
                Path::new("/music/1_Song"),
                &StreamFormat::audio(ContainerFormat::Mp3, AudioCodec::Mp3)
            ),
            PathBuf::from("/music/1_Song.mp3")
        );
    }

    #[test_log::test]
    fn a_download_is_the_source_or_its_transcode() {
        // A file or URL is saved as it is.
        let webm = StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus);
        assert_eq!(downloaded_format(&local_source(webm)), webm);
        // A segmented stream is transcoded to its codec's own file format.
        let fmp4_flac = StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Flac);
        let saved = downloaded_format(&segmented_source(fmp4_flac));
        if AudioFormat::from_str("FLAC").is_ok() {
            assert_eq!(
                saved,
                StreamFormat::audio(ContainerFormat::Flac, AudioCodec::Flac)
            );
        } else {
            assert_eq!(saved, fmp4_flac);
        }
        // A codec without an AudioFormat stays as it is.
        let vorbis = StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Vorbis);
        assert_eq!(downloaded_format(&segmented_source(vorbis)), vorbis);
    }

    #[test_log::test]
    fn tag_formats_follow_the_container() {
        let tag_type = |container| format!("{:?}", tag_type_for_container(container));
        assert_eq!(tag_type(ContainerFormat::Flac), "Some(Flac)");
        assert_eq!(tag_type(ContainerFormat::Mp3), "Some(Id3v2)");
        assert_eq!(tag_type(ContainerFormat::Mp4), "Some(Mp4)");
        for container in [
            ContainerFormat::Ogg,
            ContainerFormat::WebM,
            ContainerFormat::Matroska,
            ContainerFormat::MpegTs,
            ContainerFormat::Adts,
            ContainerFormat::Wav,
            ContainerFormat::Unknown,
        ] {
            assert_eq!(tag_type(container), "None", "{container}");
        }
    }

    fn resource(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("test")
            .join(name)
    }

    fn tagged_track() -> Track {
        Track {
            number: 3,
            title: "Tagged Title".to_string(),
            album: "Tagged Album".to_string(),
            artist: "Tagged Artist".to_string(),
            ..Default::default()
        }
    }

    #[test_log::test]
    fn downloads_are_tagged_in_their_container_format() {
        let dir = tempfile::tempdir().unwrap();
        for (name, container) in [
            ("test.flac", ContainerFormat::Flac),
            ("test.mp3", ContainerFormat::Mp3),
            ("test.m4a", ContainerFormat::Mp4),
        ] {
            let path = dir.path().join(name);
            std::fs::copy(resource(name), &path).unwrap();
            assert!(
                tag_track_file(&path, &tagged_track(), container).unwrap(),
                "{name}"
            );
            let tag = Tag::new().read_from_path(&path).unwrap();
            assert_eq!(tag.title(), Some("Tagged Title"), "{name}");
            assert_eq!(tag.album_title(), Some("Tagged Album"), "{name}");
            assert_eq!(tag.artist(), Some("Tagged Artist"), "{name}");
            assert_eq!(tag.track_number(), Some(3), "{name}");
        }
    }

    #[test_log::test]
    fn containers_without_tags_are_left_untouched() {
        let dir = tempfile::tempdir().unwrap();
        // An Ogg file saved as WebM: tagging it by its (missing) extension would fail.
        let path = dir.path().join("track.webm");
        std::fs::copy(resource("test.ogg"), &path).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(!tag_track_file(&path, &tagged_track(), ContainerFormat::WebM).unwrap());
        assert!(!tag_track_file(&path, &tagged_track(), ContainerFormat::Ogg).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test_log::test]
    fn tagging_a_file_that_is_not_its_container_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("track.flac");
        std::fs::write(&path, b"not a flac file").unwrap();
        assert!(matches!(
            tag_track_file(&path, &tagged_track(), ContainerFormat::Flac),
            Err(TagTrackFileError::Tag(_))
        ));
    }

    /// A source with one track, `1`, whose file is `test.mp3`; track `2` exists but has
    /// no playable source.
    struct Mp3MusicApi {
        source: ApiSource,
    }

    #[async_trait::async_trait]
    impl MusicApi for Mp3MusicApi {
        fn source(&self) -> &ApiSource {
            &self.source
        }

        async fn artists(
            &self,
            _offset: Option<u32>,
            _limit: Option<u32>,
            _order: Option<moosicbox_music_api::models::ArtistOrder>,
            _order_direction: Option<moosicbox_music_api::models::ArtistOrderDirection>,
        ) -> moosicbox_paging::PagingResult<Artist, moosicbox_music_api::Error> {
            Ok(moosicbox_paging::PagingResponse::empty())
        }

        async fn artist(
            &self,
            _artist_id: &Id,
        ) -> Result<Option<Artist>, moosicbox_music_api::Error> {
            Ok(None)
        }

        async fn add_artist(&self, _artist_id: &Id) -> Result<(), moosicbox_music_api::Error> {
            Ok(())
        }

        async fn remove_artist(&self, _artist_id: &Id) -> Result<(), moosicbox_music_api::Error> {
            Ok(())
        }

        async fn albums(
            &self,
            _request: &moosicbox_music_api::models::AlbumsRequest,
        ) -> moosicbox_paging::PagingResult<Album, moosicbox_music_api::Error> {
            Ok(moosicbox_paging::PagingResponse::empty())
        }

        async fn album(&self, _album_id: &Id) -> Result<Option<Album>, moosicbox_music_api::Error> {
            Ok(None)
        }

        async fn album_versions(
            &self,
            _album_id: &Id,
            _offset: Option<u32>,
            _limit: Option<u32>,
        ) -> moosicbox_paging::PagingResult<
            moosicbox_menu_models::AlbumVersion,
            moosicbox_music_api::Error,
        > {
            Ok(moosicbox_paging::PagingResponse::empty())
        }

        async fn artist_albums(
            &self,
            _artist_id: &Id,
            _album_type: Option<moosicbox_music_models::AlbumType>,
            _offset: Option<u32>,
            _limit: Option<u32>,
            _order: Option<moosicbox_music_api::models::AlbumOrder>,
            _order_direction: Option<moosicbox_music_api::models::AlbumOrderDirection>,
        ) -> moosicbox_paging::PagingResult<Album, moosicbox_music_api::Error> {
            Ok(moosicbox_paging::PagingResponse::empty())
        }

        async fn add_album(&self, _album_id: &Id) -> Result<(), moosicbox_music_api::Error> {
            Ok(())
        }

        async fn remove_album(&self, _album_id: &Id) -> Result<(), moosicbox_music_api::Error> {
            Ok(())
        }

        async fn tracks(
            &self,
            _track_ids: Option<&[Id]>,
            _offset: Option<u32>,
            _limit: Option<u32>,
            _order: Option<moosicbox_music_api::models::TrackOrder>,
            _order_direction: Option<moosicbox_music_api::models::TrackOrderDirection>,
        ) -> moosicbox_paging::PagingResult<Track, moosicbox_music_api::Error> {
            Ok(moosicbox_paging::PagingResponse::empty())
        }

        async fn track(&self, track_id: &Id) -> Result<Option<Track>, moosicbox_music_api::Error> {
            Ok(Some(Track {
                id: track_id.clone(),
                ..tagged_track()
            }))
        }

        async fn album_tracks(
            &self,
            _album_id: &Id,
            _offset: Option<u32>,
            _limit: Option<u32>,
            _order: Option<moosicbox_music_api::models::TrackOrder>,
            _order_direction: Option<moosicbox_music_api::models::TrackOrderDirection>,
        ) -> moosicbox_paging::PagingResult<Track, moosicbox_music_api::Error> {
            Ok(moosicbox_paging::PagingResponse::empty())
        }

        async fn add_track(&self, _track_id: &Id) -> Result<(), moosicbox_music_api::Error> {
            Ok(())
        }

        async fn remove_track(&self, _track_id: &Id) -> Result<(), moosicbox_music_api::Error> {
            Ok(())
        }

        async fn media_source(
            &self,
            track: moosicbox_music_api::TrackOrId,
            _quality: MediaQualityRequest,
        ) -> Result<Option<MediaStreamSource>, moosicbox_music_api::Error> {
            Ok(
                (track.id() == &Id::Number(1)).then(|| MediaStreamSource::LocalFilePath {
                    path: resource("test.mp3").to_str().unwrap().to_string(),
                    format: StreamFormat::audio(ContainerFormat::Mp3, AudioCodec::Mp3),
                    media: moosicbox_music_api::models::MediaRef::track(1, TrackApiSource::Local),
                }),
            )
        }

        async fn media_size(
            &self,
            _track: moosicbox_music_api::TrackOrId,
            _source: &MediaStreamSource,
            _quality: moosicbox_music_models::PlaybackQuality,
        ) -> Result<Option<u64>, moosicbox_music_api::Error> {
            Ok(None)
        }
    }

    #[test_log::test]
    fn a_temporary_file_is_tagged_whatever_its_name() {
        let dir = tempfile::tempdir().unwrap();
        for (name, container) in [
            ("test.flac", ContainerFormat::Flac),
            ("test.mp3", ContainerFormat::Mp3),
            ("test.m4a", ContainerFormat::Mp4),
        ] {
            let partial = dir.path().join(".track.part");
            std::fs::copy(resource(name), &partial).unwrap();
            assert!(tag_track_file(&partial, &tagged_track(), container).unwrap());
            let named = dir.path().join(name);
            std::fs::rename(&partial, &named).unwrap();
            let tag = Tag::new().read_from_path(&named).unwrap();
            assert_eq!(tag.title(), Some("Tagged Title"), "{name}");
        }

        // An MP3 file without a tag gets one
        let untagged = dir.path().join("untagged.mp3");
        std::fs::write(&untagged, [0xFF, 0xFB, 0x90, 0x00]).unwrap();
        assert!(tag_track_file(&untagged, &tagged_track(), ContainerFormat::Mp3).unwrap());
        let tag = Tag::new().read_from_path(&untagged).unwrap();
        assert_eq!(tag.title(), Some("Tagged Title"));
    }

    /// Downloads `track_id` from [`Mp3MusicApi`] to `path`, with the paths its `Path`
    /// events named.
    async fn download_mp3_track(
        track_id: u64,
        path: &Path,
    ) -> (Result<DownloadedTrack, DownloadTrackError>, Vec<String>) {
        let source = ApiSource::register("DownloaderMp3Test", "Downloader Mp3 Test");
        let api = Mp3MusicApi {
            source: source.clone(),
        };
        let paths = Arc::new(std::sync::Mutex::new(vec![]));
        let on_progress: ProgressListener = Box::new({
            let paths = paths.clone();
            move |event| {
                if let GenericProgressEvent::Path { path } = event {
                    paths.lock().unwrap().push(path);
                }
                Box::pin(async {})
            }
        });
        let result = download_track_id(
            &api,
            path.to_str().unwrap(),
            &Id::Number(track_id),
            AudioQualityTier::Highest,
            DownloadApiSource::Api(source),
            Arc::new(switchy_async::sync::Mutex::new(on_progress)),
            Arc::new(AtomicF64::new(0.0)),
            None,
        )
        .await;
        let paths = paths.lock().unwrap().clone();
        (result, paths)
    }

    /// A track whose task guessed `.flac` but whose source is an MP3 file is saved,
    /// announced, and tagged as an `.mp3`.
    #[test_log::test(switchy_async::test(no_simulator))]
    async fn a_download_is_saved_and_tagged_as_the_container_it_gets() {
        let dir = tempfile::tempdir().unwrap();
        let task_path = dir
            .path()
            .join("Artist")
            .join("Album")
            .join("3_Tagged_Title.flac");
        let saved_path = task_path.with_extension("mp3");

        let (result, announced) = download_mp3_track(1, &task_path).await;
        let saved = result.unwrap();

        assert_eq!(PathBuf::from(&saved.path), saved_path);
        assert_eq!(saved.track.id, Id::Number(1));
        assert_eq!(announced, vec![saved.path.clone()]);
        assert!(
            !task_path.exists(),
            "nothing is written under the guessed name"
        );
        let tag = Tag::new().read_from_path(&saved_path).unwrap();
        assert_eq!(tag.title(), Some("Tagged Title"));
        assert_eq!(tag.artist(), Some("Tagged Artist"));
        assert_eq!(tag.track_number(), Some(3));

        assert_eq!(saved.outcome, DownloadOutcome::Downloaded);

        // Downloading again to the path it was saved at announces nothing new, and
        // replaces the file rather than adding to it.
        let before = std::fs::read(&saved_path).unwrap();
        let (result, announced) = download_mp3_track(1, &saved_path).await;
        let again = result.unwrap();
        assert_eq!(PathBuf::from(&again.path), saved_path);
        assert_eq!(again.outcome, DownloadOutcome::Replaced);
        assert_eq!(std::fs::read(&saved_path).unwrap(), before);
        assert!(announced.is_empty(), "{announced:?}");
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    async fn a_track_without_a_source_is_not_downloaded() {
        let dir = tempfile::tempdir().unwrap();
        let task_path = dir.path().join("2_Tagged_Title.flac");

        let (result, announced) = download_mp3_track(2, &task_path).await;

        assert!(
            matches!(result, Err(DownloadTrackError::InvalidSource)),
            "{result:?}"
        );
        assert!(announced.is_empty(), "{announced:?}");
        assert!(!task_path.exists());
        assert!(!task_path.with_extension("mp3").exists());
    }

    #[test_log::test]
    fn test_get_default_download_path_returns_downloads_subdir() {
        let result = get_default_download_path();

        // Should succeed or fail consistently, but the path should end with "downloads"
        if let Ok(path) = result {
            assert!(path.ends_with("downloads"));
        }
    }
}
