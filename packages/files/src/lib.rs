//! File handling utilities for `MoosicBox` music server.
//!
//! This crate provides comprehensive file operations for the `MoosicBox` music server, including:
//!
//! * **HTTP file operations** - Download and stream files from remote URLs with progress tracking
//! * **Media cover images** - Fetch and cache album/artist cover artwork
//! * **Audio file handling** - Process and serve audio tracks in various formats
//! * **Byte range support** - Handle partial content requests for streaming media
//!
//! # Features
//!
//! * `api` - Actix-web HTTP endpoints for file services
//! * `files` - Core file handling and track management
//! * `range` - Byte range parsing for partial content requests
//! * `encoder-aac` (with `files`) - Segmented streaming: tracks as HLS and MPEG-DASH (`segmented`)
//! * `image` / `libvips` - Image resizing and processing
//! * Format-specific features: `format-aac`, `format-flac`, `format-mp3`, `format-opus`
//!
//! # Examples
//!
//! Download and save a file from a remote URL:
//!
//! ```rust,no_run
//! # use moosicbox_files::{fetch_and_save_bytes_from_remote_url};
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let client = switchy_http::Client::new();
//! let file_path = std::path::Path::new("/tmp/audio.flac");
//! let url = "https://example.com/audio.flac";
//!
//! fetch_and_save_bytes_from_remote_url(&client, file_path, url, None).await?;
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    io::{Seek, Write},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, LazyLock, atomic::AtomicUsize},
};

use atomic_float::AtomicF64;
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use futures_core::{Future, Stream};
use moosicbox_audiotags::AudioTag;
use thiserror::Error;
// switchy_fs's files implement switchy_async's I/O traits (Tokio's only on the Tokio backend).
use switchy_async::io::{AsyncSeekExt, AsyncWriteExt, BufWriter};
use tokio::pin;

/// HTTP API endpoints for file services using Actix-web.
///
/// Provides REST endpoints for streaming tracks, fetching cover images, and retrieving track metadata.
#[cfg(feature = "api")]
pub mod api;

/// Core file handling operations for tracks, albums, and artists.
///
/// Includes functionality for managing track files, cover images, and audio visualization data.
#[cfg(feature = "files")]
pub mod files;

/// Segmented streaming: tracks served as HLS and MPEG-DASH, in fragmented MP4 AAC segments.
#[cfg(all(feature = "files", feature = "encoder-aac"))]
pub mod segmented;

/// DLNA streaming headers: time seeks and content features (spec/audio-pipeline D15).
#[cfg(feature = "files")]
pub mod dlna;

/// The `/track` response, independent of the server that sends it (HTTP or the tunnel).
#[cfg(all(feature = "files", feature = "range"))]
pub mod track_http;

/// Byte range parsing for HTTP partial content requests.
///
/// Supports parsing RFC 7233 byte range specifications for streaming media.
#[cfg(feature = "range")]
pub mod range;

static NON_ALPHA_NUMERIC_REGEX: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"[^A-Za-z0-9_]").expect("Invalid Regex"));

/// Sanitizes a filename by replacing all non-alphanumeric characters with underscores.
///
/// Preserves only ASCII letters (A-Z, a-z), digits (0-9), and underscores.
#[must_use]
pub fn sanitize_filename(string: &str) -> String {
    NON_ALPHA_NUMERIC_REGEX.replace_all(string, "_").to_string()
}

/// The 64-bit FNV-1a hash of `bytes`: a stable name for a cache file.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The name of the file that the cover at `url` is saved in: `stem`, and a hash of the URL, since
/// another image has another URL.
#[must_use]
pub fn remote_cover_filename(stem: &str, url: &str) -> String {
    format!("{stem}_{:016x}.jpg", fnv1a(url.as_bytes()))
}

/// Errors that can occur when retrieving content length from a remote URL.
#[derive(Debug, Error)]
pub enum GetContentLengthError {
    /// HTTP request error
    #[error(transparent)]
    Http(#[from] switchy_http::Error),
    /// Failed to parse content-length header as integer
    #[error(transparent)]
    ParseInt(#[from] std::num::ParseIntError),
}

static CLIENT: LazyLock<switchy_http::Client> =
    LazyLock::new(|| switchy_http::Client::builder().build().unwrap());

/// Retrieves the content length of a remote resource via HTTP HEAD request.
///
/// Optionally supports byte range requests to get the size of a specific range.
///
/// # Errors
///
/// * If the HTTP request fails
/// * If the content-length header value is not a valid `u64`
pub async fn get_content_length(
    url: &str,
    start: Option<u64>,
    end: Option<u64>,
) -> Result<Option<u64>, GetContentLengthError> {
    let mut client = CLIENT.head(url);

    if start.is_some() || end.is_some() {
        let start = start.map_or_else(String::new, |x| x.to_string());
        let end = end.map_or_else(String::new, |x| x.to_string());

        client = client.header(
            switchy_http::Header::Range.as_ref(),
            &format!("bytes={start}-{end}"),
        );
    }

    let mut res = client.send().await?;

    Ok(
        if let Some(header) = res
            .headers()
            .get(switchy_http::Header::ContentLength.as_ref())
        {
            Some(header.parse::<u64>()?)
        } else {
            None
        },
    )
}

/// Saves bytes to a file at the specified path, optionally starting at a byte offset.
///
/// Creates parent directories if they don't exist. If `start` is `None` or `0`, the file is truncated.
///
/// # Panics
///
/// * If the path has no parent directory
///
/// # Errors
///
/// * If there is an IO error creating directories or writing the file
pub fn save_bytes_to_file(
    bytes: &[u8],
    path: &Path,
    start: Option<u64>,
) -> Result<(), std::io::Error> {
    std::fs::create_dir_all(path.parent().expect("No parent directory"))?;

    let file = switchy_fs::sync::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(start.is_none_or(|start| start == 0))
        .open(path)?;

    let mut writer = std::io::BufWriter::new(file);

    if let Some(start) = start {
        writer.seek(std::io::SeekFrom::Start(start))?;
    }

    writer.write_all(bytes)?;
    writer.flush()
}

/// Where a file is written before it's renamed to `path`: hidden, beside it, and never used twice.
fn partial_path(path: &Path) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(
        ".{}-{}.partial",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    path.with_file_name(name)
}

/// Whether `name` is one that [`partial_path`] gives.
fn is_partial_name(name: &str) -> bool {
    let is_number = |x: &str| !x.is_empty() && x.bytes().all(|x| x.is_ascii_digit());

    name.strip_prefix('.')
        .and_then(|x| x.strip_suffix(".partial"))
        .and_then(|x| x.rsplit_once('.'))
        .and_then(|(_, id)| id.split_once('-'))
        .is_some_and(|(process, number)| is_number(process) && is_number(number))
}

/// Removes the partial files that a crash left in `folder`.
///
/// Another process may be writing one, so only those that nothing was written to for
/// [`PARTIAL_MAX_AGE`] go.
fn remove_old_partials(folder: &Path, now: std::time::SystemTime) {
    // The folder may not be there yet
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        if entry.file_name().to_str().is_some_and(is_partial_name)
            && entry.metadata().is_ok_and(|x| {
                x.is_file()
                    && x.modified()
                        .is_ok_and(|x| now.duration_since(x).is_ok_and(|x| x > PARTIAL_MAX_AGE))
            })
        {
            log::debug!("Removing leftover {}", entry.path().display());
            if let Err(e) = std::fs::remove_file(entry.path()) {
                log::warn!("Can't remove leftover {}: {e}", entry.path().display());
            }
        }
    }
}

/// How long a partial file can go without a write before it counts as left over.
const PARTIAL_MAX_AGE: std::time::Duration = std::time::Duration::from_hours(1);

/// A file that's written beside its target, and removed unless it's finished.
struct PartialFile {
    path: PathBuf,
}

impl PartialFile {
    fn new(target: &Path) -> Self {
        if let Some(folder) = target.parent() {
            remove_old_partials(folder, switchy_time::now());
        }
        Self {
            path: partial_path(target),
        }
    }

    /// Puts the file, which is written whole, in the place of `target`.
    fn finish(self, target: &Path) -> std::io::Result<()> {
        // So that a power failure doesn't leave the name without the bytes. Not every file
        // system can.
        if let Err(e) = switchy_fs::sync::OpenOptions::new()
            .write(true)
            .open(&self.path)
            .and_then(|x| x.sync_all())
        {
            log::debug!("Failed to sync {}: {e}", self.path.display());
        }
        switchy_fs::sync::rename(&self.path, target)
    }
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        // It's gone when it was finished
        let _ = switchy_fs::sync::remove_file(&self.path);
    }
}

/// Errors that can occur when saving a byte stream to a file.
#[derive(Debug, Error)]
pub enum SaveBytesStreamToFileError {
    /// General IO error
    #[error(transparent)]
    IO(#[from] tokio::io::Error),
    /// Error reading from the stream after processing some bytes
    #[error("IO Error after read {bytes_read} bytes: {source:?}")]
    Read {
        /// Number of bytes successfully read before error
        bytes_read: u64,
        #[source]
        source: tokio::io::Error,
    },
    /// Error writing to file after reading some bytes
    #[error("IO Error after reading {bytes_read} bytes: {source:?}")]
    Write {
        /// Number of bytes read before write error
        bytes_read: u64,
        /// The underlying IO error
        #[source]
        source: tokio::io::Error,
    },
}

/// Saves a stream of bytes to a file, optionally starting at a byte offset.
///
/// # Panics
///
/// * If `path` has no parent directory
///
/// # Errors
///
/// * If there is an IO error reading from the stream or writing to the file
pub async fn save_bytes_stream_to_file<S: Stream<Item = Result<Bytes, std::io::Error>> + Send>(
    stream: S,
    path: &Path,
    start: Option<u64>,
) -> Result<(), SaveBytesStreamToFileError> {
    save_bytes_stream_to_file_with_progress_listener(stream, path, start, None).await
}

type OnSpeed = Box<dyn (FnMut(f64) -> Pin<Box<dyn Future<Output = ()> + Send>>) + Send + Sync>;
// type OnProgress = Box<dyn FnMut(usize, usize) + Send + Sync>;
type OnProgressFut = Pin<Box<dyn Future<Output = ()> + Send>>;
type OnProgress = Box<dyn (FnMut(usize, usize) -> OnProgressFut) + Send>;

/// How often a download's speed is measured.
const SPEED_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// How many bytes a second `bytes` read in `elapsed` are.
#[allow(clippy::cast_precision_loss)]
fn bytes_per_second(bytes: usize, elapsed: std::time::Duration) -> f64 {
    bytes as f64 / elapsed.as_secs_f64()
}

/// Saves a stream of bytes to a file with download speed and progress callbacks.
///
/// Tracks download speed in bytes per second and invokes callbacks for speed updates and progress.
///
/// # Panics
///
/// * If `path` has no parent directory
///
/// # Errors
///
/// * If there is an IO error reading from the stream or writing to the file
///
/// # Examples
///
/// ```rust,no_run
/// # use bytes::Bytes;
/// # use futures::stream;
/// # use moosicbox_files::save_bytes_stream_to_file_with_speed_listener;
/// # use std::{path::Path, pin::Pin};
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let chunks = vec![Ok(Bytes::from_static(b"abc")), Ok(Bytes::from_static(b"123"))];
/// let stream = stream::iter(chunks);
///
/// save_bytes_stream_to_file_with_speed_listener(
///     stream,
///     Path::new("/tmp/example.bin"),
///     None,
///     Box::new(|_speed| Box::pin(async {})),
///     None,
/// )
/// .await?;
/// # Ok(())
/// # }
/// ```
pub async fn save_bytes_stream_to_file_with_speed_listener<
    S: Stream<Item = Result<Bytes, std::io::Error>> + Send,
>(
    stream: S,
    path: &Path,
    start: Option<u64>,
    on_speed: OnSpeed,
    on_progress: Option<OnProgress>,
) -> Result<(), SaveBytesStreamToFileError> {
    let last_instant = Arc::new(switchy_async::sync::Mutex::new(switchy_time::instant_now()));
    let bytes_since_last_interval = Arc::new(AtomicUsize::new(0));
    let speed = Arc::new(AtomicF64::new(0.0));

    let has_on_progress = on_progress.is_some();
    let on_progress = Arc::new(switchy_async::sync::Mutex::new(
        on_progress.unwrap_or_else(|| Box::new(|_, _| Box::pin(async move {}) as OnProgressFut)),
    ));
    let on_speed = Arc::new(switchy_async::sync::Mutex::new(on_speed));

    save_bytes_stream_to_file_with_progress_listener(
        stream,
        path,
        start,
        Some(Box::new({
            move |read, total| {
                let last_instant = last_instant.clone();
                let bytes_since_last_interval = bytes_since_last_interval.clone();
                let speed = speed.clone();
                let on_progress = on_progress.clone();
                let on_speed = on_speed.clone();
                Box::pin(async move {
                    if has_on_progress {
                        (on_progress.lock().await)(read, total).await;
                    }

                    let mut last_instant = last_instant.lock().await;
                    let bytes = bytes_since_last_interval
                        .fetch_add(read, std::sync::atomic::Ordering::SeqCst)
                        + read;
                    let now = switchy_time::instant_now();
                    let elapsed = now.duration_since(*last_instant);

                    if elapsed >= SPEED_INTERVAL {
                        let bytes_per_second = bytes_per_second(bytes, elapsed);
                        speed.store(bytes_per_second, std::sync::atomic::Ordering::SeqCst);
                        log::debug!(
                            "Speed: {bytes_per_second} b/s {} KiB/s {} MiB/s",
                            bytes_per_second / 1024.0,
                            bytes_per_second / 1024.0 / 1024.0,
                        );
                        (on_speed.lock().await)(bytes_per_second).await;
                        *last_instant = now;
                        drop(last_instant);
                        bytes_since_last_interval.store(0, std::sync::atomic::Ordering::SeqCst);
                    }
                }) as Pin<Box<dyn Future<Output = ()> + Send>>
            }
        })),
    )
    .await
}

/// Saves a stream of bytes to a file with progress tracking.
///
/// Invokes the optional progress callback with bytes written per chunk and total bytes written.
///
/// When reading the stream fails, the bytes read before it did are in the file, so what's
/// there can be resumed from its length.
///
/// # Panics
///
/// * If the path has no parent directory
///
/// # Errors
///
/// * If there is an IO error reading from the stream or writing to the file
pub async fn save_bytes_stream_to_file_with_progress_listener<
    S: Stream<Item = Result<Bytes, std::io::Error>> + Send,
>(
    stream: S,
    path: &Path,
    start: Option<u64>,
    on_progress: Option<OnProgress>,
) -> Result<(), SaveBytesStreamToFileError> {
    std::fs::create_dir_all(path.parent().expect("No parent directory"))?;

    let file = switchy_fs::unsync::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(start.is_none_or(|start| start == 0))
        .open(path)
        .await?;

    let mut writer = BufWriter::new(file);

    if let Some(start) = start {
        writer.seek(std::io::SeekFrom::Start(start)).await?;
    }

    pin!(stream);

    let mut read = usize::try_from(start.unwrap_or(0)).unwrap();

    let has_on_progress = on_progress.is_some();
    let mut on_progress = on_progress.unwrap_or_else(|| {
        Box::new(|_, _| Box::pin(async move {}) as Pin<Box<dyn Future<Output = ()> + Send>>)
    });

    while let Some(bytes) = stream.next().await {
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(source) => {
                writer.flush().await?;
                return Err(SaveBytesStreamToFileError::Read {
                    bytes_read: read as u64,
                    source,
                });
            }
        };

        let len = bytes.len();

        read += len;

        log::trace!("Writing bytes to {}: {len} ({read} total)", path.display());

        writer
            .write_all(&bytes)
            .await
            .map_err(|err| SaveBytesStreamToFileError::Write {
                bytes_read: read as u64,
                source: err,
            })?;

        if has_on_progress {
            on_progress(len, read).await;
        }
    }

    writer.flush().await?;

    Ok(())
}

/// Errors that can occur when fetching cover artwork.
#[derive(Debug, Error)]
pub enum FetchCoverError {
    /// HTTP request error
    #[error(transparent)]
    Http(#[from] switchy_http::Error),
    /// IO error reading or writing cover file
    #[error(transparent)]
    IO(#[from] std::io::Error),
    /// Error getting content length
    #[error(transparent)]
    GetContentLength(#[from] GetContentLengthError),
    /// Error fetching and saving bytes from remote URL
    #[error(transparent)]
    FetchAndSaveBytesFromRemoteUrl(#[from] FetchAndSaveBytesFromRemoteUrlError),
}

#[cfg(feature = "files")]
pub(crate) type BytesStream = Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>;

/// Cover image bytes with optional size information.
///
/// Contains a byte stream for streaming cover image data along with its size (if known).
/// Used for returning cover artwork from albums and artists to HTTP clients.
#[cfg(feature = "files")]
pub struct CoverBytes {
    /// Stream of image bytes
    pub stream: moosicbox_stream_utils::stalled_monitor::StalledReadMonitor<
        Result<Bytes, std::io::Error>,
        BytesStream,
    >,
    /// Optional size of the image in bytes
    pub size: Option<u64>,
}

#[cfg(feature = "files")]
async fn get_or_fetch_cover_bytes_from_remote_url(
    url: &str,
    headers: Option<&[(String, String)]>,
    file_path: &Path,
    try_to_get_stream_size: bool,
) -> Result<CoverBytes, FetchCoverError> {
    use tokio_util::codec::{BytesCodec, FramedRead};

    static IMAGE_CLIENT: LazyLock<switchy_http::Client> = LazyLock::new(switchy_http::Client::new);

    if Path::exists(file_path) {
        let file = tokio::fs::File::open(file_path.to_path_buf()).await?;

        let size = (file.metadata().await).map_or(None, |metadata| Some(metadata.len()));

        return Ok(CoverBytes {
            stream: moosicbox_stream_utils::stalled_monitor::StalledReadMonitor::new(
                FramedRead::new(file, BytesCodec::new())
                    .map_ok(bytes::BytesMut::freeze)
                    .boxed(),
            ),
            size,
        });
    }

    let size = if try_to_get_stream_size {
        get_content_length(url, None, None).await?
    } else {
        None
    };

    Ok(CoverBytes {
        stream: moosicbox_stream_utils::stalled_monitor::StalledReadMonitor::new(
            fetch_bytes_from_remote_url(&IMAGE_CLIENT, url, headers).await?,
        ),
        size,
    })
}

#[cfg(feature = "files")]
async fn get_or_fetch_cover_from_remote_url(
    url: &str,
    headers: Option<&[(String, String)]>,
    file_path: &Path,
) -> Result<String, FetchCoverError> {
    use std::sync::LazyLock;

    static IMAGE_CLIENT: LazyLock<switchy_http::Client> = LazyLock::new(switchy_http::Client::new);

    if Path::exists(file_path) {
        Ok(file_path.to_str().unwrap().to_string())
    } else {
        Ok(
            fetch_and_save_bytes_from_remote_url(&IMAGE_CLIENT, file_path, url, headers)
                .await?
                .to_str()
                .unwrap()
                .to_string(),
        )
    }
}

/// Errors that can occur when fetching and saving bytes from a remote URL.
#[derive(Debug, Error)]
pub enum FetchAndSaveBytesFromRemoteUrlError {
    /// HTTP request error
    #[error(transparent)]
    Http(#[from] switchy_http::Error),
    /// IO error writing to file
    #[error(transparent)]
    IO(#[from] std::io::Error),
    /// Error saving byte stream to file
    #[error(transparent)]
    SaveBytesStreamToFile(#[from] SaveBytesStreamToFileError),
    /// HTTP request returned non-success status code
    #[error("Request failed: (error {status})")]
    RequestFailed {
        /// HTTP status code
        status: u16,
        /// Response body message
        message: String,
    },
}

/// Fetches bytes from a remote URL as a stream.
///
/// Returns a stream of byte chunks that can be processed incrementally.
///
/// # Errors
///
/// * If the HTTP request fails
/// * If the server returns a non-success status code
pub async fn fetch_bytes_from_remote_url(
    client: &switchy_http::Client,
    url: &str,
    headers: Option<&[(String, String)]>,
) -> Result<
    Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>,
    FetchAndSaveBytesFromRemoteUrlError,
> {
    log::debug!("Fetching bytes from remote url: {url}");
    let mut builder = client.get(url);

    for (k, v) in headers.unwrap_or_default() {
        builder = builder.header(k, v);
    }

    let response = builder.send().await?;

    let status = response.status();

    if !status.is_success() {
        let message = response.text().await.unwrap_or_else(|_| String::new());

        log::error!("Request failed: {status} ({message})");
        return Err(FetchAndSaveBytesFromRemoteUrlError::RequestFailed {
            status: status.into(),
            message,
        });
    }

    Ok(response
        .bytes_stream()
        .map_err(std::io::Error::other)
        .boxed())
}

/// Downloads bytes from a remote URL and saves them to a file.
///
/// Creates parent directories if they don't exist. The file appears once it's whole: until then
/// the bytes are in a hidden file beside it, which is removed when the download fails.
///
/// # Errors
///
/// * If the HTTP request fails
/// * If there is an IO error creating directories or writing the file
pub async fn fetch_and_save_bytes_from_remote_url(
    client: &switchy_http::Client,
    file_path: &Path,
    url: &str,
    headers: Option<&[(String, String)]>,
) -> Result<PathBuf, FetchAndSaveBytesFromRemoteUrlError> {
    log::debug!("Saving bytes to file: {}", file_path.display());
    let stream = fetch_bytes_from_remote_url(client, url, headers).await?;
    let partial = PartialFile::new(file_path);
    save_bytes_stream_to_file(stream, &partial.path, None).await?;
    partial.finish(file_path)?;
    Ok(file_path.to_path_buf())
}

/// Searches for cover artwork in a directory or extracts it from audio file tags.
///
/// First searches the directory for files matching the filename pattern. If not found and a tag
/// is provided, extracts embedded cover art and saves it to the `save_path`.
///
/// # Errors
///
/// * If there is an IO error reading the directory or saving the cover file
pub async fn search_for_cover(
    path: PathBuf,
    filename: &str,
    save_path: Option<PathBuf>,
    tag: Option<Box<dyn AudioTag + Send + Sync>>,
) -> Result<Option<PathBuf>, std::io::Error> {
    log::trace!("Searching for cover {}", path.display());
    if let Ok(mut cover_dir) = tokio::fs::read_dir(path.clone()).await {
        let mut entries = vec![];
        while let Ok(Some(p)) = cover_dir.next_entry().await {
            entries.push(p);
        }

        // Sort entries for deterministic processing
        entries.sort_by_key(tokio::fs::DirEntry::file_name);

        for p in entries {
            if p.file_name().to_str().is_some_and(|name| {
                name.to_lowercase()
                    .starts_with(format!("{filename}.").as_str())
            }) {
                return Ok(Some(p.path()));
            }
        }
    }
    if let Some(save_path) = save_path
        && let Some(tag) = tag
        && let Some(tag_cover) = tag.album_cover()
    {
        let cover_file_path = match tag_cover.mime_type {
            moosicbox_audiotags::MimeType::Png => save_path.join(format!("{filename}.png")),
            moosicbox_audiotags::MimeType::Jpeg => save_path.join(format!("{filename}.jpg")),
            moosicbox_audiotags::MimeType::Tiff => save_path.join(format!("{filename}.tiff")),
            moosicbox_audiotags::MimeType::Bmp => save_path.join(format!("{filename}.bmp")),
            moosicbox_audiotags::MimeType::Gif => save_path.join(format!("{filename}.gif")),
        };
        let partial = PartialFile::new(&cover_file_path);
        save_bytes_to_file(tag_cover.data, &partial.path, None)?;
        partial.finish(&cover_file_path)?;
        return Ok(Some(cover_file_path));
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_log::test]
    fn a_speed_is_bytes_over_the_time_they_took() {
        let speed = |bytes, millis| {
            bytes_per_second(bytes, std::time::Duration::from_millis(millis)).round()
        };
        assert!((speed(1000, 1000) - 1000.0).abs() < f64::EPSILON);
        assert!((speed(1000, 2000) - 500.0).abs() < f64::EPSILON);
        assert!((speed(3000, 1500) - 2000.0).abs() < f64::EPSILON);
    }

    /// Chunks larger than a write takes at once are saved whole, and what was read before
    /// the stream failed is in the file.
    #[test_log::test(switchy_async::test(no_simulator))]
    async fn every_byte_read_is_saved_even_when_the_stream_then_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("saved");
        let chunk = |byte: u8, len: usize| Bytes::from(vec![byte; len]);

        let chunks = vec![Ok(chunk(1, 5_000_000)), Ok(chunk(2, 7))];
        save_bytes_stream_to_file(futures::stream::iter(chunks), &path, None)
            .await
            .unwrap();
        let mut expected = vec![1; 5_000_000];
        expected.extend([2; 7]);
        assert!(std::fs::read(&path).unwrap() == expected);

        let chunks = vec![
            Ok(chunk(3, 11)),
            Err(std::io::Error::from(std::io::ErrorKind::TimedOut)),
        ];
        let error = save_bytes_stream_to_file(futures::stream::iter(chunks), &path, None)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            SaveBytesStreamToFileError::Read { bytes_read: 11, .. }
        ));
        assert_eq!(std::fs::read(&path).unwrap(), vec![3; 11]);
    }

    /// Answers one request with `body`, saying that it's `length` bytes long.
    fn serve(body: &'static [u8], length: usize) -> String {
        use std::io::{BufRead as _, BufReader};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/cover.jpg", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            while lines.next().is_some_and(|x| !x.unwrap().is_empty()) {}
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n"
            )
            .unwrap();
            stream.write_all(body).unwrap();
        });
        url
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    async fn a_download_replaces_a_file_only_when_it_is_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("covers").join("cover.jpg");
        let client = switchy_http::Client::new();
        let files = || {
            std::fs::read_dir(path.parent().unwrap())
                .unwrap()
                .map(|x| x.unwrap().file_name())
                .collect::<Vec<_>>()
        };

        fetch_and_save_bytes_from_remote_url(&client, &path, &serve(b"whole", 5), None)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"whole");
        assert_eq!(files(), ["cover.jpg"]);

        // The connection ends in the middle
        fetch_and_save_bytes_from_remote_url(&client, &path, &serve(b"ha", 4), None)
            .await
            .unwrap_err();
        assert_eq!(std::fs::read(&path).unwrap(), b"whole");
        assert_eq!(files(), ["cover.jpg"]);
    }

    #[test_log::test]
    fn a_new_file_removes_what_a_crash_left_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        let hours_ago = |x| std::time::SystemTime::now() - std::time::Duration::from_hours(x);
        for (name, modified) in [
            (".cover.jpg.12-3.partial", hours_ago(2)),
            (".being written.jpg.12-4.partial", hours_ago(0)),
            // Not ours
            ("cover.jpg.12-3.partial", hours_ago(2)),
            (".cover.jpg.partial", hours_ago(2)),
            (".cover.jpg.a-3.partial", hours_ago(2)),
            (".cover.jpg.12-.partial", hours_ago(2)),
            ("song.flac", hours_ago(2)),
        ] {
            std::fs::File::create(dir.path().join(name))
                .unwrap()
                .set_modified(modified)
                .unwrap();
        }
        assert!(is_partial_name(
            partial_path(Path::new("a/b.jpg"))
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
        ));

        let _partial = PartialFile::new(&dir.path().join("new.jpg"));

        let mut left = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|x| x.unwrap().file_name())
            .collect::<Vec<_>>();
        left.sort();
        assert_eq!(
            left,
            [
                ".being written.jpg.12-4.partial",
                ".cover.jpg.12-.partial",
                ".cover.jpg.a-3.partial",
                ".cover.jpg.partial",
                "cover.jpg.12-3.partial",
                "song.flac",
            ]
        );
    }

    #[test_log::test]
    fn test_sanitize_filename_removes_special_characters() {
        assert_eq!(sanitize_filename("hello world"), "hello_world");
        assert_eq!(sanitize_filename("test@file#123"), "test_file_123");
        assert_eq!(sanitize_filename("my-track.mp3"), "my_track_mp3");
    }

    #[test_log::test]
    fn test_sanitize_filename_preserves_alphanumeric_and_underscores() {
        assert_eq!(sanitize_filename("Track_123"), "Track_123");
        assert_eq!(sanitize_filename("Album2024"), "Album2024");
        assert_eq!(sanitize_filename("a_b_c_123"), "a_b_c_123");
    }

    #[test_log::test]
    fn test_sanitize_filename_handles_empty_string() {
        assert_eq!(sanitize_filename(""), "");
    }

    #[test_log::test]
    fn test_sanitize_filename_handles_unicode_characters() {
        assert_eq!(sanitize_filename("café"), "caf_");
        assert_eq!(sanitize_filename("日本語"), "___");
        assert_eq!(sanitize_filename("Ñoño"), "_o_o");
    }

    #[test_log::test]
    fn test_sanitize_filename_multiple_special_chars() {
        assert_eq!(sanitize_filename("!!!???"), "______");
        assert_eq!(sanitize_filename("a!!!b???c"), "a___b___c");
    }
}
