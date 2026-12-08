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
//! folder per channel (see [`video_download_path`]).
//!
//! The downloaded video is added to the library and linked to its file (see
//! [`moosicbox_library::db::video::set_video_file`]): the library video's source
//! becomes local, and it plays the file from then on.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, atomic::Ordering},
    time::Duration,
};

use atomic_float::AtomicF64;
use base64::Engine as _;
use futures::StreamExt as _;
use moosicbox_audiotags::{MimeType, Picture, Tag, TagType};
use moosicbox_files::{
    SaveBytesStreamToFileError, fetch_bytes_from_remote_url,
    files::track::{
        GetTrackBytesError, MediaSourceError, forget_media_sources, get_media_source,
        media_source_refresher, passthrough_bytes,
    },
    sanitize_filename, save_bytes_stream_to_file_with_speed_listener,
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
    db::models::{CreateDownloadTask, DownloadItem},
    queue::{GenericProgressEvent, ProgressListener},
    remux::{RemuxError, webm_opus_to_ogg},
};

/// The folder of videos whose channel isn't known.
pub const UNKNOWN_CHANNEL: &str = "Unknown Channel";

/// The vendor string of the Ogg Opus files a download writes.
const OPUS_VENDOR: &[u8] = b"MoosicBox";

/// The largest cover image fetched.
const MAX_COVER_BYTES: usize = 10 * 1024 * 1024;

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
        let mut tag = Tag::new()
            .with_tag_type(TagType::Mp4)
            .read_from_path(path)?;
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
    GetTrackBytes(#[from] GetTrackBytesError),
    /// Saving the bytes failed.
    #[error(transparent)]
    SaveBytesStreamToFile(#[from] SaveBytesStreamToFileError),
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

/// Downloads the audio of video `video_id` of `source` (see the [module docs](self)).
///
/// It is saved at `path` with the extension of the file it gets (announced with a
/// [`GenericProgressEvent::Path`] before anything is written: the `WebM` bytes of a
/// stream remuxed to Ogg Opus first, then the `.opus` file), tagged, and linked to the
/// library's video. A partial download at the path is resumed. A read that stalls for
/// `timeout_duration` is retried from where the file ends.
///
/// # Errors
///
/// * [`DownloadVideoError::ApiNotFound`] if `source` has no video API
/// * [`DownloadVideoError::NotFound`] if it has no such video, and
///   [`DownloadVideoError::MediaSource`] if it has no stream for it or resolving it fails
/// * [`DownloadVideoError::NotAudioOnly`] and [`DownloadVideoError::UnsupportedFormat`]
///   if the stream isn't one this downloader saves
/// * [`DownloadVideoError::GetTrackBytes`] and
///   [`DownloadVideoError::SaveBytesStreamToFile`] if fetching or saving the bytes fails
/// * [`DownloadVideoError::Remux`] and [`DownloadVideoError::Tag`] if the file can't be
///   remuxed or tagged
/// * [`DownloadVideoError::Library`] and [`DownloadVideoError::DatabaseFetch`] if the
///   video can't be added to the library or linked to its file
/// * [`DownloadVideoError::IO`] if a file operation fails
#[allow(clippy::too_many_arguments)]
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
    let video = api
        .video(video_id)
        .await?
        .ok_or(DownloadVideoError::NotFound)?;
    let media = video.media_ref();
    let request = MediaQualityRequest::audio_only(quality);

    // A video already downloaded (with its file there) is done: its file plays
    if let Some(saved) = downloaded_file(media_apis, &media, request).await? {
        return already_downloaded(&**api, db, &video.id, saved, &on_progress, path).await;
    }
    // Resolved afresh: a cached source may be a file that's gone since
    forget_media_sources(&media);
    let stream = get_media_source(media_apis, &media, Some(request)).await?;
    let file = VideoAudioFile::for_stream(&stream.format())?;

    let saved = PathBuf::from(path).with_extension(file.extension());
    let fetched = match file {
        VideoAudioFile::OggOpus => {
            saved.with_extension(stream.format().extension().unwrap_or("webm"))
        }
        VideoAudioFile::M4a => saved.clone(),
    };
    announce_path(&on_progress, &fetched, path).await;

    let size = stream_size(media_apis, &stream).await;
    (on_progress.lock().await)(GenericProgressEvent::Size { bytes: size }).await;

    if let Some(parent) = fetched.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let refresher = media_source_refresher(media_apis.clone(), media.clone(), Some(request));
    loop {
        let start = switchy_fs::unsync::metadata(&fetched)
            .await
            .ok()
            .map(|metadata| metadata.len())
            .filter(|len| *len > 0);
        if let (Some(start), Some(size)) = (start, size)
            && start >= size
        {
            log::debug!(
                "download_video_id: {} is already fetched",
                fetched.display()
            );
            break;
        }
        match fetch(
            &stream,
            size,
            start,
            &refresher,
            &fetched,
            &on_progress,
            &speed,
            timeout_duration,
        )
        .await
        {
            Ok(()) => break,
            Err(DownloadVideoError::SaveBytesStreamToFile(SaveBytesStreamToFileError::Read {
                source,
                ..
            })) if source.kind() == std::io::ErrorKind::TimedOut => {
                log::warn!(
                    "download_video_id: fetching video {video_id} stalled; resuming where it stopped"
                );
            }
            Err(e) => return Err(e),
        }
    }

    let tags = VideoTags::new(&video, fetch_cover(&video.thumbnails).await);
    match file {
        VideoAudioFile::OggOpus => {
            let (from, to) = (fetched.clone(), saved.clone());
            tokio::task::spawn_blocking(move || remux_to_ogg(&from, &to, &tags)).await??;
            announce_path(&on_progress, &saved, &fetched.to_string_lossy()).await;
        }
        VideoAudioFile::M4a => {
            let to = saved.clone();
            tokio::task::spawn_blocking(move || tags.write_mp4(&to)).await??;
        }
    }
    log::debug!(
        "download_video_id: saved video {video_id} at {}",
        saved.display()
    );

    let video = link_library_video(&**api, db, &video.id, &saved).await?;
    // It plays from its file now, not from where it was cached as playing from
    forget_media_sources(&media);
    Ok(DownloadedVideo {
        video,
        path: saved.to_string_lossy().into_owned(),
    })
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
/// `saved`: its library video is linked to it again, and it's saved there rather than
/// at `path`.
async fn already_downloaded(
    api: &dyn VideoApi,
    db: &LibraryDatabase,
    video_id: &Id,
    saved: String,
    on_progress: &switchy_async::sync::Mutex<ProgressListener>,
    path: &str,
) -> Result<DownloadedVideo, DownloadVideoError> {
    log::debug!("download_video_id: video {video_id} is already downloaded at {saved}");
    announce_path(on_progress, Path::new(&saved), path).await;
    let video = link_library_video(api, db, video_id, Path::new(&saved)).await?;
    Ok(DownloadedVideo { video, path: saved })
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

/// Fetches `stream`'s bytes from `start` into `path`.
#[allow(clippy::too_many_arguments)]
async fn fetch(
    stream: &MediaStreamSource,
    size: Option<u64>,
    start: Option<u64>,
    refresher: &moosicbox_files::files::remote::SourceRefresher,
    path: &Path,
    on_progress: &Arc<switchy_async::sync::Mutex<ProgressListener>>,
    speed: &Arc<AtomicF64>,
    timeout_duration: Option<Duration>,
) -> Result<(), DownloadVideoError> {
    log::debug!("Fetching {} from {start:?}", path.display());
    let bytes = passthrough_bytes(
        stream.clone(),
        AudioFormat::Source,
        size,
        start,
        None,
        Some(refresher.clone()),
    )
    .await?;
    let mut reader = bytes.stream;
    if let Some(timeout_duration) = timeout_duration {
        reader = reader.with_timeout(timeout_duration);
    }

    speed.store(0.0, Ordering::SeqCst);
    let result = save_bytes_stream_to_file_with_speed_listener(
        reader.map(|x| match x {
            Ok(Ok(x)) => Ok(x),
            Ok(Err(e)) | Err(e) => Err(e),
        }),
        path,
        start,
        Box::new({
            let on_progress = on_progress.clone();
            let speed = speed.clone();
            move |bytes_per_second| {
                let on_progress = on_progress.clone();
                let speed = speed.clone();
                Box::pin(async move {
                    (on_progress.lock().await)(GenericProgressEvent::Speed { bytes_per_second })
                        .await;
                    speed.store(bytes_per_second, Ordering::SeqCst);
                })
            }
        }),
        Some(Box::new({
            let on_progress = on_progress.clone();
            move |read, total| {
                let on_progress = on_progress.clone();
                Box::pin(async move {
                    (on_progress.lock().await)(GenericProgressEvent::BytesRead { read, total })
                        .await;
                })
            }
        })),
    )
    .await;
    speed.store(0.0, Ordering::SeqCst);
    Ok(result?)
}

/// Remuxes the `WebM` Opus file `from` to an Ogg Opus file at `to` tagged with `tags`,
/// then removes `from`. The Ogg file is written next to `to` and renamed into place, so
/// `to` is never a partial file. A `from` that can't be remuxed is removed too, so that
/// downloading the video again fetches it afresh rather than finding it whole and failing
/// the same way.
fn remux_to_ogg(from: &Path, to: &Path, tags: &VideoTags) -> Result<(), DownloadVideoError> {
    let partial = to.with_extension("opus.part");
    let result = (|| {
        let input = std::fs::File::open(from)?;
        let output = std::io::BufWriter::new(std::fs::File::create(&partial)?);
        let remuxed = webm_opus_to_ogg(input, output, &tags.opus_tags())?;
        log::debug!(
            "Remuxed {} to Ogg Opus: {} packets, {} samples",
            from.display(),
            remuxed.packets,
            remuxed.samples
        );
        std::fs::rename(&partial, to)?;
        Ok::<_, DownloadVideoError>(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&partial);
        if matches!(e, DownloadVideoError::Remux(_)) {
            let _ = std::fs::remove_file(from);
        }
        return Err(e);
    }
    std::fs::remove_file(from)?;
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
