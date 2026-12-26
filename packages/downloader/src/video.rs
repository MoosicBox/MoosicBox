//! Downloading a video's audio.
//!
//! A video is downloaded as audio only: its source is asked for an audio-only stream
//! (see [`MediaQualityRequest::audio_only`]), whose bytes are saved as they are and
//! then made a file players tag and play:
//!
//! * Opus in `WebM` (or Matroska) is remuxed to Ogg Opus, an `.opus` file, packet for
//!   packet (see [`crate::remux`])
//! * AAC in MP4 is kept as it is, an `.m4a` file
//!
//! Either is tagged with the video's title, its channel as the artist, its upload date,
//! and its thumbnail as the cover: Vorbis comments (with a `METADATA_BLOCK_PICTURE`) in
//! the Opus file's comment header, MP4 atoms in the M4A file. Files are saved under a
//! folder per channel (see [`video_download_path`]), once they're complete (see
//! [`crate::partial`]).
//!
//! The downloaded video is added to the library and linked to its file (see
//! [`moosicbox_library::db::video::set_video_file`]): the library video's source
//! becomes local, and it plays the file from then on.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};

use atomic_float::AtomicF64;
use base64::Engine as _;
use futures::StreamExt as _;
use moosicbox_audiotags::{MimeType, Picture, TagType};
use moosicbox_files::{
    fetch_bytes_from_remote_url,
    files::track::{
        MediaSourceError, forget_media_sources, get_media_source, media_source_refresher,
    },
    sanitize_filename,
};
use moosicbox_library::{db::video::VideoItemKind, video::LibraryVideoError};
use moosicbox_media_api::MediaApis;
use moosicbox_music_api::models::{
    AudioCodec, AudioQualityTier, ContainerFormat, MediaQualityRequest, MediaRef,
    MediaStreamSource, Playable as _, StreamFormat,
};
use moosicbox_music_models::{ApiSource, AudioFormat, PlaybackQuality, id::Id};
use moosicbox_ogg_opus::OpusTags;
use moosicbox_os_interop::path::to_native_path;
use moosicbox_video_api::VideoApi;
use moosicbox_video_models::{Thumbnail, Video};
use switchy_database::profiles::LibraryDatabase;
use thiserror::Error;

use crate::{
    DownloadApiSource, GetCreateDownloadTasksError,
    db::models::{CreateDownloadTask, DownloadItem, DownloadOutcome},
    fetch::{
        FetchError, Progress, fetch_source, is_transient_media_source, is_transient_video_api,
        within,
    },
    partial::{PartialDownload, has_content},
    queue::{GenericProgressEvent, ProgressListener},
    remux::{RemuxError, webm_opus_to_ogg},
};

/// The folder of videos whose channel isn't known.
pub const UNKNOWN_CHANNEL: &str = "Unknown Channel";

/// The vendor string of the Ogg Opus files a download writes.
const OPUS_VENDOR: &[u8] = b"MoosicBox";

/// The largest cover image fetched.
const MAX_COVER_BYTES: usize = 10 * 1024 * 1024;

/// How long a source has to say what a video is and where its stream is: it may run a
/// program that reads several pages to find out, which takes longer than bytes may stall.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(120);

/// Held while a video is added to the library: two of the same channel at once could each
/// add it.
static LINKING: LazyLock<switchy_async::sync::Mutex<()>> =
    LazyLock::new(|| switchy_async::sync::Mutex::new(()));

static CLIENT: LazyLock<switchy_http::Client> =
    LazyLock::new(|| switchy_http::Client::builder().build().unwrap());

/// The file a video's audio is saved as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoAudioFile {
    /// Ogg Opus (`.opus`), remuxed from Opus in `WebM` or Matroska.
    OggOpus,
    /// AAC in MP4 (`.m4a`), as the source has it.
    M4a,
}

impl VideoAudioFile {
    /// The file a stream in `format` is saved as.
    ///
    /// # Errors
    ///
    /// * [`DownloadVideoError::NotAudioOnly`] if the stream has video
    /// * [`DownloadVideoError::UnsupportedFormat`] if its audio is anything but Opus in
    ///   `WebM`/Matroska or AAC in MP4
    pub fn for_stream(format: &StreamFormat) -> Result<Self, DownloadVideoError> {
        if format.has_video() {
            return Err(DownloadVideoError::NotAudioOnly(*format));
        }
        match (format.container, format.audio_codec()) {
            (ContainerFormat::WebM | ContainerFormat::Matroska, Some(AudioCodec::Opus)) => {
                Ok(Self::OggOpus)
            }
            (ContainerFormat::Mp4, Some(AudioCodec::Aac)) => Ok(Self::M4a),
            _ => Err(DownloadVideoError::UnsupportedFormat(*format)),
        }
    }

    /// The file's extension.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::OggOpus => "opus",
            Self::M4a => "m4a",
        }
    }
}

/// Where `video`'s audio is downloaded to in `directory`: a folder per channel, and a
/// file named for its title and id (an `.opus` file until the download finds the
/// format it gets, see [`VideoAudioFile`]).
#[must_use]
pub fn video_download_path(directory: &Path, video: &Video) -> PathBuf {
    let channel = video.channel_name().unwrap_or(UNKNOWN_CHANNEL);
    directory.join(sanitize_filename(channel)).join(format!(
        "{}_{}.{}",
        sanitize_filename(&video.title),
        sanitize_filename(&video.id.to_string()),
        VideoAudioFile::OggOpus.extension()
    ))
}

/// A cover image to tag a file with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverArt {
    /// The image.
    pub data: Vec<u8>,
    /// What it is.
    pub mime: MimeType,
    /// Its width in pixels (0 if unknown).
    pub width: u32,
    /// Its height in pixels (0 if unknown).
    pub height: u32,
}

impl CoverArt {
    /// `data` as a cover of `width` by `height` (0 if unknown), if it is a JPEG or PNG
    /// image (the formats both Vorbis comments and MP4 covers take).
    #[must_use]
    pub fn from_image(data: Vec<u8>, width: u32, height: u32) -> Option<Self> {
        let mime = if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
            MimeType::Jpeg
        } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
            MimeType::Png
        } else {
            return None;
        };
        Some(Self {
            data,
            mime,
            width,
            height,
        })
    }

    /// The FLAC picture block (a front cover) Vorbis comments carry as
    /// `METADATA_BLOCK_PICTURE`, base64 encoded.
    #[must_use]
    pub fn metadata_block_picture(&self) -> String {
        /// The picture type of a front cover.
        const FRONT_COVER: u32 = 3;
        /// The colour depth of a JPEG or PNG image's pixels.
        const DEPTH: u32 = 24;
        let length = |bytes: usize| u32::try_from(bytes).unwrap_or(u32::MAX);
        let mime: &str = self.mime.into();
        let mut block = vec![];
        for value in [FRONT_COVER, length(mime.len())] {
            block.extend(value.to_be_bytes());
        }
        block.extend(mime.as_bytes());
        // No description, the size, the depth, no palette, then the image.
        for value in [
            0,
            self.width,
            self.height,
            DEPTH,
            0,
            length(self.data.len()),
        ] {
            block.extend(value.to_be_bytes());
        }
        block.extend(&self.data);
        base64::engine::general_purpose::STANDARD.encode(block)
    }
}

/// The tags a video's audio file gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoTags {
    /// The video's title.
    pub title: String,
    /// Its channel, as the artist.
    pub artist: Option<String>,
    /// When it was published (`YYYY-MM-DD`).
    pub date: Option<String>,
    /// Its thumbnail.
    pub cover: Option<CoverArt>,
}

impl VideoTags {
    /// `video`'s tags, with `cover` (its fetched thumbnail).
    #[must_use]
    pub fn new(video: &Video, cover: Option<CoverArt>) -> Self {
        Self {
            title: video.title.clone(),
            artist: video.channel_name().map(str::to_string),
            date: video
                .published_at
                .map(|published| published.format("%Y-%m-%d").to_string()),
            cover,
        }
    }

    /// The Ogg Opus comment header: `TITLE`, `ARTIST`, `DATE`, and the cover as a
    /// `METADATA_BLOCK_PICTURE`.
    #[must_use]
    pub fn opus_tags(&self) -> OpusTags {
        let mut comments = vec![format!("TITLE={}", self.title)];
        if let Some(artist) = &self.artist {
            comments.push(format!("ARTIST={artist}"));
        }
        if let Some(date) = &self.date {
            comments.push(format!("DATE={date}"));
        }
        if let Some(cover) = &self.cover {
            comments.push(format!(
                "METADATA_BLOCK_PICTURE={}",
                cover.metadata_block_picture()
            ));
        }
        OpusTags {
            vendor: OPUS_VENDOR.to_vec(),
            comments: comments.into_iter().map(String::into_bytes).collect(),
        }
    }

    /// Tags the MP4 file at `path`: its title, artist, date, and cover atoms.
    ///
    /// # Errors
    ///
    /// * If the file can't be read as MP4 or written
    pub fn write_mp4(&self, path: &Path) -> Result<(), moosicbox_audiotags::Error> {
        let mut tag = crate::read_tag(path, TagType::Mp4)?;
        tag.set_title(&self.title);
        if let Some(artist) = &self.artist {
            tag.set_artist(artist);
        }
        if let Some(date) = &self.date
            && let Ok(timestamp) = date.parse::<id3::Timestamp>()
        {
            tag.set_date(timestamp);
        }
        if let Some(cover) = &self.cover {
            tag.set_album_cover(Picture::new(&cover.data, cover.mime));
        }
        tag.write_to_path(&path.to_string_lossy())
    }
}

/// Fetches the best of `thumbnails` that is a JPEG or PNG image, largest first. `None`
/// when there is none, or none could be fetched (a cover is a nicety, so failures are
/// only logged).
pub async fn fetch_cover(thumbnails: &[Thumbnail]) -> Option<CoverArt> {
    let mut thumbnails = thumbnails
        .iter()
        // WebP images can't be tagged; YouTube offers each thumbnail as a JPEG too.
        .filter(|thumbnail| {
            let path = thumbnail.url.split(['?', '#']).next().unwrap_or_default();
            !Path::new(path)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("webp"))
        })
        .collect::<Vec<_>>();
    thumbnails.sort_by_key(|thumbnail| std::cmp::Reverse(thumbnail.area()));
    for thumbnail in thumbnails {
        match fetch_image(&thumbnail.url).await {
            Ok(data) => {
                if let Some(cover) = CoverArt::from_image(
                    data,
                    thumbnail.width.unwrap_or_default(),
                    thumbnail.height.unwrap_or_default(),
                ) {
                    return Some(cover);
                }
                log::debug!("Thumbnail {} is no JPEG or PNG image", thumbnail.url);
            }
            Err(e) => log::warn!("Failed to fetch thumbnail {}: {e}", thumbnail.url),
        }
    }
    None
}

async fn fetch_image(url: &str) -> Result<Vec<u8>, std::io::Error> {
    let mut stream = fetch_bytes_from_remote_url(&CLIENT, url, None)
        .await
        .map_err(std::io::Error::other)?;
    let mut data = vec![];
    while let Some(bytes) = stream.next().await {
        data.extend_from_slice(&bytes?);
        if data.len() > MAX_COVER_BYTES {
            return Err(std::io::Error::other("the image is too large"));
        }
    }
    Ok(data)
}

/// A downloaded video and where its audio was saved.
#[derive(Debug, Clone)]
pub struct DownloadedVideo {
    /// The library's video, linked to the file.
    pub video: Video,
    /// The file, named for what it holds (see [`VideoAudioFile`]).
    pub path: String,
    /// Whether it replaced a file, or was there already.
    pub outcome: DownloadOutcome,
}

/// Errors downloading a video's audio.
#[derive(Debug, Error)]
pub enum DownloadVideoError {
    /// The source has no video API.
    #[error("{0} has no video API")]
    ApiNotFound(ApiSource),
    /// Videos are only downloaded from a source of this server.
    #[error("Videos can't be downloaded from {0:?}")]
    InvalidSource(DownloadApiSource),
    /// The source has no such video.
    #[error("Video not found")]
    NotFound,
    /// The video API failed.
    #[error(transparent)]
    VideoApi(#[from] moosicbox_video_api::Error),
    /// The video's stream couldn't be resolved, or it has none.
    #[error(transparent)]
    MediaSource(#[from] MediaSourceError),
    /// The stream has video too: only audio is downloaded.
    #[error("The stream has video: {0:?}")]
    NotAudioOnly(StreamFormat),
    /// The stream's audio isn't saved in any file this downloader writes.
    #[error("Unsupported stream format: {0:?}")]
    UnsupportedFormat(StreamFormat),
    /// Fetching the stream's bytes failed.
    #[error(transparent)]
    Fetch(#[from] FetchError),
    /// Remuxing to Ogg Opus failed.
    #[error(transparent)]
    Remux(#[from] RemuxError),
    /// Tagging the file failed.
    #[error(transparent)]
    Tag(#[from] moosicbox_audiotags::Error),
    /// Adding the video to the library failed.
    #[error(transparent)]
    Library(#[from] LibraryVideoError),
    /// A database operation failed.
    #[error(transparent)]
    DatabaseFetch(#[from] moosicbox_json_utils::database::DatabaseFetchError),
    /// A file operation failed.
    #[error(transparent)]
    IO(#[from] std::io::Error),
    /// The file work stopped unexpectedly.
    #[error(transparent)]
    Join(#[from] tokio::task::JoinError),
}

impl DownloadVideoError {
    /// Whether trying again may succeed (see [`FetchError::is_transient`]).
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Fetch(e) => e.is_transient(),
            Self::VideoApi(e) => is_transient_video_api(e),
            Self::MediaSource(e) => is_transient_media_source(e),
            _ => false,
        }
    }
}

/// Downloads the audio of video `video_id` of `source` (see the [module docs](self)), once.
///
/// An attempt that fails isn't repeated here (the download queue does), but keeps what it
/// fetched for the next one to continue.
///
/// It is saved at `path` with the extension of the file it gets (announced with a
/// [`GenericProgressEvent::Path`] when that isn't `path`), once it's complete and tagged,
/// and linked to the library's video. A video that's downloaded already is only linked. A
/// source that says nothing for `timeout_duration` has failed.
///
/// # Errors
///
/// * [`DownloadVideoError::ApiNotFound`] if `source` has no video API
/// * [`DownloadVideoError::NotFound`] if it has no such video, and
///   [`DownloadVideoError::MediaSource`] if it has no stream for it or resolving it fails
/// * [`DownloadVideoError::NotAudioOnly`] and [`DownloadVideoError::UnsupportedFormat`]
///   if the stream isn't one this downloader saves
/// * [`DownloadVideoError::Fetch`] if the source doesn't answer, or fetching or saving the
///   bytes fails
/// * [`DownloadVideoError::Remux`] and [`DownloadVideoError::Tag`] if the file can't be
///   remuxed or tagged
/// * [`DownloadVideoError::Library`] and [`DownloadVideoError::DatabaseFetch`] if the
///   video can't be added to the library or linked to its file
/// * [`DownloadVideoError::IO`] if a file operation fails
// The partial download is held until it's published or given up
#[allow(clippy::too_many_arguments, clippy::significant_drop_tightening)]
pub async fn download_video_id(
    media_apis: &MediaApis,
    db: &LibraryDatabase,
    path: &str,
    source: &ApiSource,
    video_id: &Id,
    quality: AudioQualityTier,
    on_progress: Arc<switchy_async::sync::Mutex<ProgressListener>>,
    speed: Arc<AtomicF64>,
    timeout_duration: Option<Duration>,
) -> Result<DownloadedVideo, DownloadVideoError> {
    log::debug!(
        "download_video_id: video_id={video_id} source={source} quality={quality:?} path={path}"
    );
    let api = media_apis
        .video(source)
        .ok_or_else(|| DownloadVideoError::ApiNotFound(source.clone()))?;
    // Without a limit on the bytes, there's none on the rest either
    let resolve_timeout = timeout_duration.map(|timeout| timeout.max(RESOLVE_TIMEOUT));
    let video = within(resolve_timeout, api.video(video_id))
        .await??
        .ok_or(DownloadVideoError::NotFound)?;
    let media = video.media_ref();
    let request = MediaQualityRequest::audio_only(quality);

    // A video already downloaded (with its file there) is done: its file plays
    let downloaded = within(
        resolve_timeout,
        downloaded_file(media_apis, &media, request),
    )
    .await??;
    if let Some(saved) = downloaded {
        announce_path(&on_progress, Path::new(&saved), path).await;
        return within(
            resolve_timeout,
            already_downloaded(&**api, db, &video.id, saved),
        )
        .await?;
    }
    // Resolved afresh: a cached source may be a file that's gone since
    forget_media_sources(&media);
    let stream = within(
        resolve_timeout,
        get_media_source(media_apis, &media, Some(request)),
    )
    .await??;
    let file = VideoAudioFile::for_stream(&stream.format())?;

    let saved = PathBuf::from(path).with_extension(file.extension());
    announce_path(&on_progress, &saved, path).await;
    let progress = Progress {
        listener: on_progress,
        speed,
    };

    let partial = PartialDownload::acquire(&saved).await?;

    // One kept as the source has it can be compared with it: tagged, it's no smaller. Its
    // library may have lost it, or be another profile's.
    if file == VideoAudioFile::M4a && has_content(&saved).await {
        let size = within(resolve_timeout, stream_size(media_apis, &stream)).await?;
        let len = tokio::fs::metadata(&saved).await?.len();
        if size.is_some_and(|size| len >= size) {
            progress
                .tell(GenericProgressEvent::Size { bytes: size })
                .await;
            partial.discard().await;
            let saved = saved.to_string_lossy().into_owned();
            let linked = already_downloaded(&**api, db, &video.id, saved);
            let downloaded = within(resolve_timeout, linked).await??;
            forget_media_sources(&media);
            return Ok(downloaded);
        }
    }

    let content = format!(
        "video {source} {} {} {}",
        video.id,
        quality.as_ref(),
        stream.format().label()
    );
    let refresher = media_source_refresher(media_apis.clone(), media.clone(), Some(request));
    fetch_source(
        &stream,
        Some(refresher),
        &content,
        &partial,
        &progress,
        timeout_duration,
    )
    .await?;

    // A cover is a nicety: one that takes too long is left out
    let cover = within(resolve_timeout, fetch_cover(&video.thumbnails))
        .await
        .ok()
        .flatten();
    let outcome = make_file(file, partial, VideoTags::new(&video, cover), &progress).await?;
    log::debug!(
        "download_video_id: saved video {video_id} at {}: {outcome:?}",
        saved.display()
    );

    let linked = link_library_video(&**api, db, &video.id, &saved);
    let video = within(resolve_timeout, linked).await??;
    // It plays from its file now, not from where it was cached as playing from
    forget_media_sources(&media);
    Ok(DownloadedVideo {
        video,
        path: saved.to_string_lossy().into_owned(),
        outcome,
    })
}

/// Makes the bytes fetched into `partial` the `file` a video is saved as, tagged with
/// `tags`, and puts it at its target.
///
/// Bytes that can't be made into it are removed, so that downloading the video again
/// fetches them afresh rather than finding them whole and failing the same way.
async fn make_file(
    file: VideoAudioFile,
    partial: PartialDownload,
    tags: VideoTags,
    progress: &Progress,
) -> Result<DownloadOutcome, DownloadVideoError> {
    let fetched = partial.bytes().to_path_buf();
    let (made, result) = match file {
        VideoAudioFile::OggOpus => {
            let made = partial.work();
            let to = made.clone();
            let result =
                tokio::task::spawn_blocking(move || remux_to_ogg(&fetched, &to, &tags)).await?;
            (made, result)
        }
        VideoAudioFile::M4a => {
            // Tagged, they aren't the source's bytes anymore
            partial.forget_record().await;
            let made = fetched.clone();
            let result = tokio::task::spawn_blocking(move || tags.write_mp4(&fetched)).await?;
            (made, result.map_err(DownloadVideoError::from))
        }
    };
    if let Err(e) = result {
        if matches!(e, DownloadVideoError::Remux(_) | DownloadVideoError::Tag(_)) {
            partial.discard().await;
        }
        return Err(e);
    }
    progress.tell(GenericProgressEvent::Publishing).await;
    Ok(partial.publish(&made).await?)
}

/// How big `stream` is, if its source says.
async fn stream_size(media_apis: &MediaApis, stream: &MediaStreamSource) -> Option<u64> {
    media_apis
        .media_size(stream, PlaybackQuality::new(AudioFormat::Source))
        .await
        .inspect_err(|e| {
            log::warn!("download_video_id: failed to size {}: {e}", stream.media());
        })
        .ok()
        .flatten()
}

/// Finishes downloading video `video_id` of `api`'s source, already downloaded to
/// `saved`: its library video is linked to it again.
async fn already_downloaded(
    api: &dyn VideoApi,
    db: &LibraryDatabase,
    video_id: &Id,
    saved: String,
) -> Result<DownloadedVideo, DownloadVideoError> {
    log::debug!("download_video_id: video {video_id} is already downloaded at {saved}");
    let video = link_library_video(api, db, video_id, Path::new(&saved)).await?;
    Ok(DownloadedVideo {
        video,
        path: saved,
        outcome: DownloadOutcome::Skipped,
    })
}

/// The file `media` (a source's video) is already downloaded to, if it is and the file
/// is there (see [`MediaApis::downloaded_copy`]).
///
/// # Errors
///
/// * [`DownloadVideoError::MediaSource`] if looking the download up fails
async fn downloaded_file(
    media_apis: &MediaApis,
    media: &MediaRef,
    request: MediaQualityRequest,
) -> Result<Option<String>, DownloadVideoError> {
    let Some(copy) = media_apis
        .downloaded_copy(media)
        .await
        .map_err(MediaSourceError::from)?
    else {
        return Ok(None);
    };
    Ok(
        match media_apis
            .resolve_item_source(&copy, request)
            .await
            .map_err(MediaSourceError::from)?
        {
            Some(MediaStreamSource::LocalFilePath { path, .. }) => Some(path),
            Some(_) | None => None,
        },
    )
}

/// Tells `on_progress` the download is saved at `path` when that isn't `previous`.
async fn announce_path(
    on_progress: &switchy_async::sync::Mutex<ProgressListener>,
    path: &Path,
    previous: &str,
) {
    let path = path.to_string_lossy();
    if path != previous {
        (on_progress.lock().await)(GenericProgressEvent::Path {
            path: path.into_owned(),
        })
        .await;
    }
}

/// Remuxes the `WebM` Opus file `from` to an Ogg Opus file at `to` tagged with `tags`.
fn remux_to_ogg(from: &Path, to: &Path, tags: &VideoTags) -> Result<(), DownloadVideoError> {
    let input = std::fs::File::open(from)?;
    let output = std::io::BufWriter::new(std::fs::File::create(to)?);
    let remuxed = webm_opus_to_ogg(input, output, &tags.opus_tags())?;
    log::debug!(
        "Remuxed {} to Ogg Opus: {} packets, {} samples",
        from.display(),
        remuxed.packets,
        remuxed.samples
    );
    Ok(())
}

/// Adds video `video_id` of `api`'s source to the library (saved) and links it to its
/// downloaded file at `path`. Returns the library's video, now local.
async fn link_library_video(
    api: &dyn VideoApi,
    db: &LibraryDatabase,
    video_id: &Id,
    path: &Path,
) -> Result<Video, DownloadVideoError> {
    let _linking = LINKING.lock().await;
    let video = moosicbox_library::video::add_video(api, db, video_id).await?;
    let not_in_library = || LibraryVideoError::NotInLibrary {
        kind: VideoItemKind::Video,
        id: video.id.clone(),
        api_source: ApiSource::library(),
    };
    // Library ids are numbers.
    let Id::Number(id) = video.id else {
        return Err(not_in_library().into());
    };
    moosicbox_library::db::video::set_video_file(db, id, &path.to_string_lossy()).await?;
    Ok(moosicbox_library::db::video::get_video(db, id)
        .await?
        .ok_or_else(not_in_library)?)
}

/// Download tasks for the videos `video_ids` of `api`'s source, saved under
/// `download_path` (see [`video_download_path`]) at `quality` (the highest by default).
///
/// # Panics
///
/// * If a video's path isn't valid UTF-8
///
/// # Errors
///
/// * [`GetCreateDownloadTasksError::NotFound`] if the source has no such video
/// * [`GetCreateDownloadTasksError::VideoApi`] if the source fails
pub async fn get_create_download_tasks_for_video_ids(
    api: &dyn VideoApi,
    video_ids: &[Id],
    download_path: &Path,
    quality: Option<AudioQualityTier>,
) -> Result<Vec<CreateDownloadTask>, GetCreateDownloadTasksError> {
    let mut tasks = vec![];
    for video_id in video_ids {
        let video = api
            .video(video_id)
            .await?
            .ok_or(GetCreateDownloadTasksError::NotFound)?;
        let path = video_download_path(download_path, &video);
        tasks.push(CreateDownloadTask {
            file_path: to_native_path(path.to_str().unwrap()),
            item: DownloadItem::Video {
                source: DownloadApiSource::Api(api.source().clone()),
                video_id: video.id.clone(),
                quality: quality.unwrap_or(AudioQualityTier::Highest),
                channel_id: video.channel.as_ref().map(|channel| channel.id.clone()),
                channel: video.channel.as_ref().map(|channel| channel.name.clone()),
                title: video.title.clone(),
                contains_cover: !video.thumbnails.is_empty(),
            },
        });
    }
    Ok(tasks)
}

#[cfg(test)]
mod tests;
