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
    error::Error,
    num::ParseIntError,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Arc, LazyLock},
    time::Duration,
};

use crate::queue::GenericProgressEvent;
use async_recursion::async_recursion;
use async_trait::async_trait;
use atomic_float::AtomicF64;
use db::{
    create_download_task,
    models::{CreateDownloadTask, DownloadItem, DownloadTask, DownloaderSettings},
};
use futures::StreamExt;
use id3::Timestamp;
use moosicbox_audiotags::{Tag, TagType};
use moosicbox_config::get_config_dir_path;
use moosicbox_files::{
    GetContentLengthError, SaveBytesStreamToFileError,
    files::{
        album::{AlbumCoverError, get_album_cover_bytes},
        artist::{ArtistCoverError, get_artist_cover_bytes},
        track::{GetTrackBytesError, MediaSourceError, get_track_bytes},
    },
    get_content_length, sanitize_filename, save_bytes_stream_to_file_with_speed_listener,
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
use queue::{DownloadQueue, ProgressListener};
use serde::{Deserialize, Serialize};
use strum::{AsRefStr, EnumDiscriminants, EnumIter, EnumString};
use switchy_async::sync::RwLock;
use switchy_database::profiles::LibraryDatabase;
use thiserror::Error;
use tokio::select;
use video::{DownloadVideoError, DownloadedVideo};

pub use db::{
    create_download_location, delete_download_location, get_download_location,
    get_download_locations,
};
pub use moosicbox_music_api::models::AudioQualityTier;

#[cfg(feature = "api")]
pub mod api;

pub(crate) mod db;
pub mod queue;
pub mod remux;
pub mod video;

static DOWNLOAD_QUEUE: LazyLock<Arc<RwLock<DownloadQueue>>> =
    LazyLock::new(|| Arc::new(RwLock::new(DownloadQueue::new())));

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

/// Creates the download tasks a request asks for and queues them, returning
/// the tasks (each one pending, as its listeners hear).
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
/// download(request, db, media_apis).await?;
/// # Ok(())
/// # }
/// ```
pub async fn download(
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

    let tasks = create_download_tasks(&db, tasks).await?;

    let queue = get_default_download_queue(db.clone(), media_apis).await;
    let mut download_queue = queue.write().await;

    let queued = download_queue.add_tasks_to_queue(tasks.clone()).await;
    download_queue.process();

    drop(download_queue);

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

/// Gets or initializes the global download queue with database and downloader.
///
/// If the global queue doesn't have a database or downloader configured, this function
/// will initialize them with the provided parameters.
pub(crate) async fn get_default_download_queue(
    db: LibraryDatabase,
    media_apis: MediaApis,
) -> Arc<RwLock<DownloadQueue>> {
    let queue = { DOWNLOAD_QUEUE.read().await.clone() };

    if !queue.has_database() {
        let mut queue = DOWNLOAD_QUEUE.write().await;
        *queue = queue.clone().with_database(db.clone());
    }
    if !queue.has_downloader() {
        let mut queue = DOWNLOAD_QUEUE.write().await;
        *queue = queue
            .clone()
            .with_downloader(Box::new(MoosicboxDownloader::new(db, media_apis)));
    }

    DOWNLOAD_QUEUE.clone()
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

/// # Errors
///
/// * If there is a database error
/// * If there are errors fetching track/album/artist info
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

/// # Errors
///
/// * If the download tasks fail to be created in the database
pub async fn create_download_tasks(
    db: &LibraryDatabase,
    tasks: Vec<CreateDownloadTask>,
) -> Result<Vec<DownloadTask>, CreateDownloadTasksError> {
    let mut results = vec![];

    for task in tasks {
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
    /// Failed to get track source
    #[error(transparent)]
    MediaSource(#[from] MediaSourceError),
    /// Failed to get track bytes
    #[error(transparent)]
    GetTrackBytes(#[from] GetTrackBytesError),
    /// I/O operation failed
    #[error(transparent)]
    IO(#[from] tokio::io::Error),
    /// Failed to get content length
    #[error(transparent)]
    GetContentLength(#[from] GetContentLengthError),
    /// Failed to save bytes stream to file
    #[error(transparent)]
    SaveBytesStreamToFile(#[from] SaveBytesStreamToFileError),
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
/// (see [`downloaded_track_path`]); the returned [`DownloadedTrack`] says where.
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

    let track = api
        .track(track_id)
        .await?
        .ok_or(DownloadTrackError::NotFound)?;

    let path = download_track(
        api,
        path,
        &track,
        quality,
        None,
        on_progress,
        speed,
        timeout_duration,
    )
    .await?;

    Ok(DownloadedTrack {
        track,
        path: path.to_str().unwrap_or_default().to_string(),
    })
}

/// Downloads a track with automatic retry on timeout, returning where it was saved.
///
/// This is a wrapper around `download_track_inner` that handles timeout errors by
/// retrying the download from the last known position.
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
#[allow(clippy::too_many_arguments)]
#[async_recursion]
async fn download_track(
    api: &dyn MusicApi,
    path: &str,
    track: &Track,
    quality: AudioQualityTier,
    start: Option<u64>,
    on_progress: Arc<switchy_async::sync::Mutex<ProgressListener>>,
    speed: Arc<AtomicF64>,
    timeout_duration: Option<Duration>,
) -> Result<PathBuf, DownloadTrackError> {
    match download_track_inner(
        api,
        path,
        track,
        quality,
        start,
        on_progress.clone(),
        speed.clone(),
        timeout_duration,
    )
    .await
    {
        Ok(path) => Ok(path),
        Err(e) => Err(match e {
            DownloadTrackInnerError::DatabaseFetch(e) => DownloadTrackError::DatabaseFetch(e),
            DownloadTrackInnerError::MusicApi(e) => DownloadTrackError::MusicApi(e),
            DownloadTrackInnerError::MediaSource(e) => DownloadTrackError::MediaSource(e),
            DownloadTrackInnerError::GetTrackBytes(e) => DownloadTrackError::GetTrackBytes(e),
            DownloadTrackInnerError::IO(e) => DownloadTrackError::IO(e),
            DownloadTrackInnerError::GetContentLength(e) => DownloadTrackError::GetContentLength(e),
            DownloadTrackInnerError::SaveBytesStreamToFile(e) => {
                DownloadTrackError::SaveBytesStreamToFile(e)
            }
            DownloadTrackInnerError::TagTrackFile(e) => DownloadTrackError::TagTrackFile(e),
            DownloadTrackInnerError::InvalidSource => DownloadTrackError::InvalidSource,
            DownloadTrackInnerError::NotFound => DownloadTrackError::NotFound,
            DownloadTrackInnerError::Timeout(start) => {
                log::warn!("Track download timed out. Trying again at start {start:?}");
                return download_track(
                    api,
                    path,
                    track,
                    quality,
                    start,
                    on_progress,
                    speed,
                    timeout_duration,
                )
                .await;
            }
        }),
    }
}

/// Internal error type for track download operations.
///
/// Used internally to handle timeout retries. The `Timeout` variant contains
/// the byte offset for resuming downloads.
#[derive(Debug, Error)]
pub enum DownloadTrackInnerError {
    /// Database fetch operation failed
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// Music API operation failed
    #[error(transparent)]
    MusicApi(#[from] moosicbox_music_api::Error),
    /// Failed to get track source
    #[error(transparent)]
    MediaSource(#[from] MediaSourceError),
    /// Failed to get track bytes
    #[error(transparent)]
    GetTrackBytes(#[from] GetTrackBytesError),
    /// I/O operation failed
    #[error(transparent)]
    IO(#[from] std::io::Error),
    /// Failed to get content length
    #[error(transparent)]
    GetContentLength(#[from] GetContentLengthError),
    /// Failed to save bytes stream to file
    #[error(transparent)]
    SaveBytesStreamToFile(#[from] SaveBytesStreamToFileError),
    /// Failed to tag track file
    #[error(transparent)]
    TagTrackFile(#[from] TagTrackFileError),
    /// Invalid track source
    #[error("Invalid source")]
    InvalidSource,
    /// Track not found
    #[error("Not found")]
    NotFound,
    /// Download timed out, contains byte offset for resume
    #[error("Timeout")]
    Timeout(Option<u64>),
}

/// Internal implementation of track download.
///
/// Performs the actual download operation with timeout monitoring and resume capability.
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
/// * If the download times out (returns `Timeout` variant with resume position)
#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::cognitive_complexity
)]
async fn download_track_inner(
    api: &dyn MusicApi,
    path: &str,
    track: &Track,
    quality: AudioQualityTier,
    mut start: Option<u64>,
    on_progress: Arc<switchy_async::sync::Mutex<ProgressListener>>,
    speed: Arc<AtomicF64>,
    timeout_duration: Option<Duration>,
) -> Result<PathBuf, DownloadTrackInnerError> {
    log::debug!(
        "Starting download for track={track:?} quality={quality:?} path={path} start={start:?}"
    );

    let req = api.media_source(track.into(), MediaQualityRequest::audio_only(quality));

    let result = if let Some(timeout_duration) = timeout_duration {
        select! {
            result = req => result,
            () = tokio::time::sleep(timeout_duration) => {
                return Err(DownloadTrackInnerError::Timeout(start));
            }
        }
    } else {
        req.await
    };

    let source = match result {
        Ok(Some(source)) => source,
        Ok(None) => {
            return Err(DownloadTrackInnerError::InvalidSource);
        }
        Err(e) => {
            let is_timeout = e.source().is_some_and(|source| {
                source.downcast_ref::<hyper::Error>().map_or_else(
                    || source.to_string() == "operation timed out",
                    |error| {
                        error.is_timeout()
                            || error.is_closed()
                            || error.is_canceled()
                            || error.is_incomplete_message()
                    },
                )
            });

            if is_timeout {
                return Err(DownloadTrackInnerError::Timeout(start));
            }

            return Err(e.into());
        }
    };

    // A segmented source is produced in its own format rather than passed on, so a
    // partial download can't be resumed by byte offset: it starts over
    let segmented = matches!(source, MediaStreamSource::Segmented { .. });
    if segmented {
        start = None;
    }

    // Named for what is saved: a lossy quality of a FLAC catalog track is an MP3 or
    // M4A file, a video source's audio a WebM file.
    let format = downloaded_format(&source);
    let track_path = downloaded_track_path(&PathBuf::from_str(path).unwrap(), &format);
    if let Some(saved_path) = track_path.to_str()
        && saved_path != path
    {
        (on_progress.lock().await)(GenericProgressEvent::Path {
            path: saved_path.to_string(),
        })
        .await;
    }

    let size = match &source {
        MediaStreamSource::LocalFilePath { path, .. } => {
            if let Ok(file) = tokio::fs::File::open(path).await {
                (file.metadata().await).map_or(None, |metadata| Some(metadata.len()))
            } else {
                None
            }
        }
        MediaStreamSource::RemoteUrl { url, .. } => get_content_length(url, start, None).await?,
        // Several resources, whose total isn't known until they're read
        MediaStreamSource::Segmented { .. } => None,
    };

    log::debug!("Got track size: {size:?}");

    (on_progress.lock().await)(GenericProgressEvent::Size { bytes: size }).await;

    let mut bytes = get_track_bytes(
        api,
        &track.id,
        source,
        AudioFormat::Source,
        false,
        start,
        None,
    )
    .await?;

    if let Some(size) = size {
        bytes.size.replace(size);
    }

    tokio::fs::create_dir_all(&track_path.parent().unwrap()).await?;

    if !segmented && switchy_fs::unsync::is_file(&track_path).await {
        log::debug!("Track already downloaded");
        if start.is_none() {
            if let Ok(metadata) = switchy_fs::unsync::metadata(&track_path).await {
                let len = metadata.len();
                start = Some(len);
                log::debug!("Resuming track download from {len} bytes");
            } else {
                return Ok(track_path);
            }
        }
    }

    log::debug!(
        "Downloading track to track_path={} start={start:?}",
        track_path.display()
    );

    {
        let mut reader = bytes.stream;

        if let Some(timeout_duration) = timeout_duration {
            reader = reader.with_timeout(timeout_duration);
        }

        speed.store(0.0, std::sync::atomic::Ordering::SeqCst);

        let result = save_bytes_stream_to_file_with_speed_listener(
            reader.map(|x| match x {
                Ok(Ok(x)) => Ok(x),
                Ok(Err(e)) | Err(e) => Err(e),
            }),
            &track_path,
            start,
            Box::new({
                let speed = speed.clone();
                let speed_progress = on_progress.clone();
                move |x| {
                    let speed = speed.clone();
                    let speed_progress = speed_progress.clone();
                    Box::pin(async move {
                        (speed_progress.lock().await)(GenericProgressEvent::Speed {
                            bytes_per_second: x,
                        })
                        .await;
                        speed.store(x, std::sync::atomic::Ordering::SeqCst);
                    })
                }
            }),
            Some(Box::new(move |read, total| {
                let on_progress = on_progress.clone();
                Box::pin(async move {
                    (on_progress.lock().await)(GenericProgressEvent::BytesRead { read, total })
                        .await;
                })
            })),
        )
        .await;

        speed.store(0.0, std::sync::atomic::Ordering::SeqCst);

        if let Err(e) = result {
            if let SaveBytesStreamToFileError::Read {
                bytes_read,
                ref source,
            } = e
                && source.kind() == tokio::io::ErrorKind::TimedOut
            {
                return Err(DownloadTrackInnerError::Timeout(
                    (!segmented).then_some(bytes_read),
                ));
            }

            return Err(DownloadTrackInnerError::SaveBytesStreamToFile(e));
        }
    }

    log::debug!(
        "Finished downloading track to track_path={}",
        track_path.display()
    );

    if !tag_track_file(&track_path, track, format.container)? {
        log::debug!(
            "Not tagging track_path={}: {} files can't be tagged",
            track_path.display(),
            format.container
        );
    }

    log::debug!(
        "Completed track download for track_path={}",
        track_path.display()
    );

    Ok(track_path)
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

    let mut tag = Tag::new()
        .with_tag_type(tag_type)
        .read_from_path(track_path)?;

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
    /// Failed to save bytes stream to file
    #[error(transparent)]
    SaveBytesStreamToFile(#[from] SaveBytesStreamToFileError),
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
            None,
            on_progress.clone(),
            speed.clone(),
            timeout_duration,
        )
        .await?;
    }

    log::debug!("Completed album download for {} tracks", tracks.len());

    if try_download_album_cover {
        download_album_cover(api, db, path, album_id, on_progress.clone(), speed.clone()).await?;
    }

    if try_download_artist_cover {
        download_artist_cover(api, db, path, album_id, on_progress, speed).await?;
    }

    Ok(())
}

/// # Panics
///
/// * If the track `Path` fails to be converted to a `str`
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
pub async fn download_album_cover(
    api: &dyn MusicApi,
    db: &LibraryDatabase,
    path: &str,
    album_id: &Id,
    on_progress: Arc<switchy_async::sync::Mutex<ProgressListener>>,
    speed: Arc<AtomicF64>,
) -> Result<Album, DownloadAlbumError> {
    log::debug!("Downloading album cover path={path}");

    speed.store(0.0, std::sync::atomic::Ordering::SeqCst);

    let cover_path = PathBuf::from_str(path).unwrap();

    let album = api
        .album(album_id)
        .await?
        .ok_or(DownloadAlbumError::NotFound)?;

    if Path::is_file(&cover_path) {
        log::debug!("Album cover already downloaded");
        return Ok(album);
    }

    let bytes = match get_album_cover_bytes(api, db, &album, ImageCoverSize::Max, true).await {
        Ok(bytes) => bytes,
        Err(e) => match e {
            AlbumCoverError::NotFound(_) => {
                log::debug!("No album cover found");
                return Ok(album);
            }
            _ => {
                return Err(DownloadAlbumError::AlbumCover(e));
            }
        },
    };

    log::debug!("Got album cover size: {:?}", bytes.size);

    (on_progress.lock().await)(GenericProgressEvent::Size { bytes: bytes.size }).await;

    log::debug!("Saving album cover to {}", cover_path.display());

    let result = save_bytes_stream_to_file_with_speed_listener(
        bytes.stream.map(|x| match x {
            Ok(Ok(x)) => Ok(x),
            Ok(Err(e)) | Err(e) => Err(e),
        }),
        &cover_path,
        None,
        Box::new({
            let speed = speed.clone();
            move |x| {
                let speed = speed.clone();
                Box::pin(async move { speed.store(x, std::sync::atomic::Ordering::SeqCst) })
            }
        }),
        None,
    )
    .await;

    speed.store(0.0, std::sync::atomic::Ordering::SeqCst);

    result?;

    log::debug!("Completed album cover download");

    Ok(album)
}

/// # Panics
///
/// * If the track `Path` fails to be converted to a `str`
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
pub async fn download_artist_cover(
    api: &dyn MusicApi,
    db: &LibraryDatabase,
    path: &str,
    album_id: &Id,
    on_progress: Arc<switchy_async::sync::Mutex<ProgressListener>>,
    speed: Arc<AtomicF64>,
) -> Result<Artist, DownloadAlbumError> {
    log::debug!("Downloading artist cover path={path}");

    let cover_path = PathBuf::from_str(path).unwrap();

    let artist = api
        .album_artist(album_id)
        .await?
        .ok_or(DownloadAlbumError::NotFound)?;

    if Path::is_file(&cover_path) {
        log::debug!("Artist cover already downloaded");
        return Ok(artist);
    }

    let bytes = match get_artist_cover_bytes(api, db, &artist, ImageCoverSize::Max, true).await {
        Ok(bytes) => bytes,
        Err(e) => match e {
            ArtistCoverError::NotFound(..) => {
                log::debug!("No artist cover found");
                return Ok(artist);
            }
            _ => {
                return Err(DownloadAlbumError::ArtistCover(e));
            }
        },
    };

    log::debug!("Got artist cover size: {:?}", bytes.size);

    (on_progress.lock().await)(GenericProgressEvent::Size { bytes: bytes.size }).await;

    log::debug!("Saving artist cover to {}", cover_path.display());

    let result = save_bytes_stream_to_file_with_speed_listener(
        bytes.stream.map(|x| match x {
            Ok(Ok(x)) => Ok(x),
            Ok(Err(e)) | Err(e) => Err(e),
        }),
        &cover_path,
        None,
        Box::new({
            let speed = speed.clone();
            move |x| {
                let speed = speed.clone();
                Box::pin(async move { speed.store(x, std::sync::atomic::Ordering::SeqCst) })
            }
        }),
        None,
    )
    .await;

    speed.store(0.0, std::sync::atomic::Ordering::SeqCst);

    result?;

    log::debug!("Completed artist cover download");

    Ok(artist)
}

/// Trait for downloading music content.
///
/// Implementers provide functionality to download tracks, album covers, and artist covers.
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
    ) -> Result<Album, DownloadAlbumError>;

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
    ) -> Result<Artist, DownloadAlbumError>;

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
    ) -> Result<Album, DownloadAlbumError> {
        download_album_cover(
            &**music_api_from_source(&self.media_apis.music_apis(), source.clone())?,
            &self.db,
            path,
            album_id,
            Arc::new(switchy_async::sync::Mutex::new(on_progress)),
            self.speed.clone(),
        )
        .await
    }

    async fn download_artist_cover(
        &self,
        path: &str,
        album_id: &Id,
        source: DownloadApiSource,
        on_progress: ProgressListener,
    ) -> Result<Artist, DownloadAlbumError> {
        download_artist_cover(
            &**music_api_from_source(&self.media_apis.music_apis(), source.clone())?,
            &self.db,
            path,
            album_id,
            Arc::new(switchy_async::sync::Mutex::new(on_progress)),
            self.speed.clone(),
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
mod test {
    use moosicbox_music_api::models::{AudioCodec, VideoCodec, VideoStreamInfo};

    use super::*;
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

        // Downloading again to the path it was saved at announces nothing new.
        let (result, announced) = download_mp3_track(1, &saved_path).await;
        assert_eq!(PathBuf::from(result.unwrap().path), saved_path);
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
