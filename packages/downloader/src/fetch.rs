//! Fetching a download's bytes into its temporary file.
//!
//! What a stopped download already fetched is continued (see [`PartialDownload`]): the
//! source is asked for the bytes that are missing before anything is written. A source
//! that ignores the offset, or whose content is another by now, is fetched from its start
//! instead.
//!
//! One call is one attempt. Whether a failed one is worth another is told by
//! [`FetchError::is_transient`]; the download queue makes it.

use std::{
    error::Error as StdError,
    pin::Pin,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use atomic_float::AtomicF64;
use bytes::Bytes;
use futures::{Stream, StreamExt as _};
use moosicbox_files::{
    SaveBytesStreamToFileError,
    files::{
        remote::{
            ContentChanged, ContentIdentity, DEFAULT_CHUNK_SIZE, RemoteLocation, SourceRefresher,
            UnexpectedStatus, WrongRange,
        },
        track::{GetTrackBytesError, MediaSourceError, passthrough_bytes},
    },
    save_bytes_stream_to_file_with_speed_listener,
};
use moosicbox_music_api::models::MediaStreamSource;
use moosicbox_music_models::AudioFormat;
use thiserror::Error;

use crate::{
    partial::PartialDownload,
    queue::{GenericProgressEvent, ProgressListener},
};

/// Asks for a source's bytes in one request, as far as a signed length goes: some servers
/// can't read a larger one.
const WHOLE: u64 = i64::MAX.unsigned_abs();

/// A download's bytes, or why they stop.
pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>;

/// A listener several parts of a download tell how it goes.
pub type SharedProgressListener = Arc<switchy_async::sync::Mutex<ProgressListener>>;

/// Errors fetching a download's bytes.
#[derive(Debug, Error)]
pub enum FetchError {
    /// The source didn't answer, or stopped sending, for too long.
    #[error("The source stopped responding")]
    TimedOut,
    /// The source refused the bytes, or couldn't be reached.
    #[error("The source couldn't be read: {0}")]
    Source(#[source] std::io::Error),
    /// The source's bytes couldn't be opened.
    #[error(transparent)]
    GetTrackBytes(#[from] GetTrackBytesError),
    /// The bytes stopped partway.
    #[error("The connection was lost after {bytes_read} bytes: {source}")]
    Interrupted {
        /// How many bytes are kept.
        bytes_read: u64,
        /// Why they stopped.
        #[source]
        source: std::io::Error,
    },
    /// The bytes ended before all of them were there.
    #[error("The source sent {fetched} of {} bytes", .size.map_or_else(|| "?".to_string(), |size| size.to_string()))]
    Incomplete {
        /// How many there are.
        fetched: u64,
        /// How many there should be, when known.
        size: Option<u64>,
    },
    /// The bytes couldn't be written.
    #[error(transparent)]
    IO(#[from] std::io::Error),
}

impl FetchError {
    /// Whether trying again may succeed: the source or the way to it failed, rather than
    /// the item being unavailable or the disk refusing it.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Self::TimedOut | Self::Incomplete { .. } => true,
            Self::Source(e) | Self::Interrupted { source: e, .. } => is_transient_io(e),
            Self::GetTrackBytes(e) => match e {
                GetTrackBytesError::Http(_) => true,
                GetTrackBytesError::IO(e) => is_transient_io(e),
                GetTrackBytesError::MusicApi(e) => is_transient_music_api(e),
                _ => false,
            },
            Self::IO(_) => false,
        }
    }

    /// The error an attempt that took too long to answer ends with, or the bytes stopping
    /// with `source`.
    fn interrupted(bytes_read: u64, source: std::io::Error) -> Self {
        if source.kind() == std::io::ErrorKind::TimedOut {
            Self::TimedOut
        } else {
            Self::Interrupted { bytes_read, source }
        }
    }
}

/// Whether a status may be another one the next time. A refused URL (`401`, `403`, `410`)
/// is resolved again by the next attempt.
const fn is_transient_status(status: u16) -> bool {
    matches!(
        status,
        200 | 401 | 403 | 408 | 410 | 416 | 425 | 429 | 500..=599
    )
}

/// Whether a source's API may answer otherwise the next time: it's busy or failing.
///
/// Unlike a file's URL, which is resolved again, an API that refuses a request (`401`,
/// `403`) does so until someone signs in again.
const fn is_transient_api_status(status: u16) -> bool {
    matches!(status, 408 | 425 | 429 | 500..=599)
}

/// Whether reading a source failed in a way that may pass.
#[must_use]
pub fn is_transient_io(error: &std::io::Error) -> bool {
    use std::io::ErrorKind;

    if matches!(
        error.kind(),
        ErrorKind::TimedOut
            | ErrorKind::ConnectionRefused
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::NotConnected
            | ErrorKind::BrokenPipe
            | ErrorKind::HostUnreachable
            | ErrorKind::NetworkUnreachable
            | ErrorKind::NetworkDown
            | ErrorKind::UnexpectedEof
            | ErrorKind::Interrupted
    ) {
        return true;
    }
    let Some(inner) = error.get_ref() else {
        return false;
    };
    if let Some(answer) = inner.downcast_ref::<UnexpectedStatus>() {
        return is_transient_status(answer.status);
    }
    inner.is::<ContentChanged>() || inner.is::<WrongRange>() || is_transient_chain(inner)
}

/// Whether a music source's API failed in a way that may pass.
#[must_use]
pub fn is_transient_music_api(error: &moosicbox_music_api::Error) -> bool {
    match error {
        moosicbox_music_api::Error::HttpStatus { status, .. } => is_transient_api_status(*status),
        moosicbox_music_api::Error::Other(e) => is_transient_chain(e.as_ref()),
        _ => false,
    }
}

/// Whether a video source's API failed in a way that may pass.
#[must_use]
pub fn is_transient_video_api(error: &moosicbox_video_api::Error) -> bool {
    match error {
        moosicbox_video_api::Error::Other(e) => is_transient_chain(e.as_ref()),
        _ => false,
    }
}

/// Whether finding where a media item's bytes are failed in a way that may pass.
#[must_use]
pub fn is_transient_media_source(error: &MediaSourceError) -> bool {
    match error {
        MediaSourceError::MediaApi(moosicbox_media_api::Error::MusicApi(e)) => {
            is_transient_music_api(e)
        }
        MediaSourceError::MediaApi(moosicbox_media_api::Error::VideoApi(e)) => {
            is_transient_video_api(e)
        }
        MediaSourceError::NotFound(_) | MediaSourceError::MediaApi(_) => false,
    }
}

/// Whether `error` or anything it comes from is the network failing.
fn is_transient_chain(error: &(dyn StdError + 'static)) -> bool {
    let mut next = Some(error);
    while let Some(error) = next {
        let transient = error.downcast_ref::<switchy_http::Error>().map_or_else(
            || {
                error.downcast_ref::<std::io::Error>().map_or_else(
                    || {
                        error.downcast_ref::<hyper::Error>().map_or_else(
                            || error.to_string() == "operation timed out",
                            |e| {
                                e.is_timeout()
                                    || e.is_closed()
                                    || e.is_canceled()
                                    || e.is_incomplete_message()
                            },
                        )
                    },
                    is_transient_io,
                )
            },
            |e| !matches!(e, switchy_http::Error::Decode),
        );
        if transient {
            return true;
        }
        next = error.source();
    }
    false
}

/// `future`'s result, or [`FetchError::TimedOut`] once it took `timeout`.
///
/// # Errors
///
/// * [`FetchError::TimedOut`]
pub async fn within<T>(
    timeout: Option<Duration>,
    future: impl Future<Output = T> + Send,
) -> Result<T, FetchError> {
    match timeout {
        Some(timeout) => switchy_async::time::timeout(timeout, future)
            .await
            .map_err(|_| FetchError::TimedOut),
        None => Ok(future.await),
    }
}

/// `stream`, ending with a [`std::io::ErrorKind::TimedOut`] error once nothing comes for
/// `timeout`.
fn stalling_after(stream: ByteStream, timeout: Option<Duration>) -> ByteStream {
    let Some(timeout) = timeout else {
        return stream;
    };
    Box::pin(futures::stream::unfold(
        Some(stream),
        move |stream| async move {
            let mut stream = stream?;
            let Ok(item) = switchy_async::time::timeout(timeout, stream.next()).await else {
                return Some((Err(std::io::ErrorKind::TimedOut.into()), None));
            };
            item.map(|item| (item, Some(stream)))
        },
    ))
}

/// How a download tells how it goes.
#[derive(Clone)]
pub struct Progress {
    /// Who hears of it.
    pub listener: SharedProgressListener,
    /// Its speed in bytes per second, while it runs.
    pub speed: Arc<AtomicF64>,
}

impl Progress {
    /// Tells the listener of `event`.
    pub async fn tell(&self, event: GenericProgressEvent) {
        (self.listener.lock().await)(event).await;
    }
}

/// A source's bytes from an offset.
struct Opened {
    stream: ByteStream,
    /// The whole content's length and version.
    identity: ContentIdentity,
}

/// Opens `source` (a file or a URL) at `start`, for the content `expected` when some of it
/// is kept already. A URL is asked for at most `chunk_size` bytes per request.
async fn open(
    source: &MediaStreamSource,
    refresh: Option<SourceRefresher>,
    start: u64,
    expected: ContentIdentity,
    chunk_size: u64,
) -> Result<Opened, FetchError> {
    if let Some(location) = RemoteLocation::new(source, refresh) {
        let location = location.with_chunk_size(chunk_size).expecting(expected);
        let stream = location
            .open_range(start, None)
            .await
            .map_err(FetchError::Source)?;
        return Ok(Opened {
            stream,
            identity: location.identity(),
        });
    }

    let mut identity = ContentIdentity::default();
    if let MediaStreamSource::LocalFilePath { path, .. } = source {
        let metadata = tokio::fs::metadata(path)
            .await
            .map_err(FetchError::Source)?;
        identity.len = Some(metadata.len());
        identity.last_modified = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|modified| modified.as_nanos().to_string());
        if expected.conflicts_with(&identity) {
            return Err(FetchError::Source(std::io::Error::other(ContentChanged {
                url: path.clone(),
            })));
        }
    }
    let bytes = passthrough_bytes(
        source.clone(),
        AudioFormat::Source,
        identity.len,
        Some(start),
        None,
        None,
    )
    .await?;
    Ok(Opened {
        stream: flattened(bytes.stream),
        identity,
    })
}

/// A monitored stream's bytes, whose errors are the bytes' or the monitor's.
pub fn flattened(
    stream: impl Stream<Item = Result<Result<Bytes, std::io::Error>, std::io::Error>> + Send + 'static,
) -> ByteStream {
    Box::pin(stream.map(|item| item.and_then(|bytes| bytes)))
}

/// Whether `error` says the source has other content than it had.
fn is_changed(error: &FetchError) -> bool {
    let (FetchError::Source(error) | FetchError::Interrupted { source: error, .. }) = error else {
        return false;
    };
    error
        .get_ref()
        .and_then(|error| error.downcast_ref::<ContentChanged>())
        .is_some()
}

/// Whether `error` says the bytes kept can't be continued from this source: it ignored
/// the offset (`200`), has nothing there (`416`), sent other bytes, or its content changed.
fn cannot_resume(error: &FetchError) -> bool {
    let FetchError::Source(error) = error else {
        return false;
    };
    error.get_ref().is_some_and(|error| {
        error.is::<ContentChanged>()
            || error.is::<WrongRange>()
            || error
                .downcast_ref::<UnexpectedStatus>()
                .is_some_and(|answer| matches!(answer.status, 200 | 416))
    })
}

/// Fetches `source`, a file or a URL, whole into `partial`, continuing what an earlier
/// attempt kept of `content` (which names the item, its quality, and its format).
///
/// A source that says nothing for `timeout` has failed. One whose content changes on the
/// way is fetched from its start again, in a single request: the servers a URL leads to
/// may not agree on its version, and one answer is all from the same one.
///
/// # Errors
///
/// * [`FetchError::TimedOut`], [`FetchError::Source`], [`FetchError::Interrupted`] and
///   [`FetchError::Incomplete`] if the source fails; what was fetched is kept
/// * [`FetchError::GetTrackBytes`] if the source has no bytes of its own
/// * [`FetchError::IO`] if the bytes can't be written
pub async fn fetch_source(
    source: &MediaStreamSource,
    refresh: Option<SourceRefresher>,
    content: &str,
    partial: &PartialDownload,
    progress: &Progress,
    timeout: Option<Duration>,
) -> Result<(), FetchError> {
    if let Some((start, identity)) = partial.resumable(content).await {
        let opened = open(source, refresh.clone(), start, identity, DEFAULT_CHUNK_SIZE);
        let result = match within(timeout, opened).await? {
            Ok(opened) => {
                log::debug!("Resuming {} at byte {start}", partial.bytes().display());
                save_source(opened, start, partial, progress, timeout).await
            }
            Err(e) => Err(e),
        };
        match result {
            Err(e) if is_changed(&e) || cannot_resume(&e) => {
                log::debug!("Starting {} over: {e}", partial.bytes().display());
            }
            result => return result,
        }
    }

    let from_start = async |chunk_size| {
        let expected = ContentIdentity::default();
        let opened = open(source, refresh.clone(), 0, expected, chunk_size);
        let opened = within(timeout, opened).await??;
        partial
            .restart(content, Some(opened.identity.clone()))
            .await?;
        save_source(opened, 0, partial, progress, timeout).await
    };
    match from_start(DEFAULT_CHUNK_SIZE).await {
        Err(e) if is_changed(&e) => {
            log::debug!("Fetching {} in one go: {e}", partial.bytes().display());
            from_start(WHOLE).await
        }
        result => result,
    }
}

/// Saves what's `opened` at `start` into `partial`, and checks that all of it is there.
async fn save_source(
    opened: Opened,
    start: u64,
    partial: &PartialDownload,
    progress: &Progress,
    timeout: Option<Duration>,
) -> Result<(), FetchError> {
    let size = opened.identity.len;
    save(opened.stream, size, start, partial, progress, timeout).await?;
    let fetched = switchy_fs::unsync::metadata(partial.bytes()).await?.len();
    if size.is_some_and(|size| size != fetched) {
        return Err(FetchError::Incomplete { fetched, size });
    }
    Ok(())
}

/// Saves `stream`, a whole file that can't be asked for from an offset, into `partial`,
/// at least `size` bytes long when that's known.
///
/// # Errors
///
/// * [`FetchError::TimedOut`], [`FetchError::Interrupted`] and [`FetchError::Incomplete`]
///   if the stream fails, or is empty or shorter
/// * [`FetchError::IO`] if the bytes can't be written
pub async fn fetch_stream(
    stream: ByteStream,
    size: Option<u64>,
    partial: &PartialDownload,
    progress: &Progress,
    timeout: Option<Duration>,
) -> Result<(), FetchError> {
    partial.restart("", None).await?;
    save(stream, size, 0, partial, progress, timeout).await?;
    let fetched = switchy_fs::unsync::metadata(partial.bytes()).await?.len();
    if size.is_some_and(|size| fetched < size) {
        return Err(FetchError::Incomplete { fetched, size });
    }
    Ok(())
}

async fn save(
    stream: ByteStream,
    size: Option<u64>,
    start: u64,
    partial: &PartialDownload,
    progress: &Progress,
    timeout: Option<Duration>,
) -> Result<(), FetchError> {
    progress
        .tell(GenericProgressEvent::Size { bytes: size })
        .await;
    progress.speed.store(0.0, Ordering::SeqCst);

    let result = save_bytes_stream_to_file_with_speed_listener(
        stalling_after(stream, timeout),
        partial.bytes(),
        Some(start),
        Box::new({
            let progress = progress.clone();
            move |bytes_per_second| {
                let progress = progress.clone();
                Box::pin(async move {
                    progress
                        .tell(GenericProgressEvent::Speed { bytes_per_second })
                        .await;
                    progress.speed.store(bytes_per_second, Ordering::SeqCst);
                })
            }
        }),
        Some(Box::new({
            let progress = progress.clone();
            move |read, total| {
                let progress = progress.clone();
                Box::pin(async move {
                    progress
                        .tell(GenericProgressEvent::BytesRead { read, total })
                        .await;
                })
            }
        })),
    )
    .await;

    progress.speed.store(0.0, Ordering::SeqCst);
    result.map_err(|e| match e {
        SaveBytesStreamToFileError::Read { bytes_read, source } => {
            FetchError::interrupted(bytes_read, source)
        }
        SaveBytesStreamToFileError::IO(source)
        | SaveBytesStreamToFileError::Write { source, .. } => FetchError::IO(source),
    })?;

    let fetched = switchy_fs::unsync::metadata(partial.bytes()).await?.len();
    if fetched == 0 {
        return Err(FetchError::Incomplete { fetched, size });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(status: u16) -> std::io::Error {
        std::io::Error::other(UnexpectedStatus {
            url: "https://a".to_string(),
            start: 1,
            status,
        })
    }

    #[test_log::test]
    fn failures_of_the_source_or_the_network_may_pass_and_others_dont() {
        for transient in [
            FetchError::TimedOut,
            FetchError::Incomplete {
                fetched: 1,
                size: Some(2),
            },
            FetchError::Source(status(503)),
            FetchError::Source(status(403)),
            FetchError::Source(std::io::ErrorKind::ConnectionRefused.into()),
            FetchError::Interrupted {
                bytes_read: 1,
                source: std::io::Error::other(ContentChanged { url: String::new() }),
            },
        ] {
            assert!(transient.is_transient(), "{transient:?}");
        }
        for permanent in [
            FetchError::Source(status(404)),
            FetchError::GetTrackBytes(GetTrackBytesError::UnsupportedFormat),
            FetchError::IO(std::io::ErrorKind::StorageFull.into()),
        ] {
            assert!(!permanent.is_transient(), "{permanent:?}");
        }
        assert!(is_transient_music_api(&moosicbox_music_api::Error::Other(
            Box::new(std::io::Error::from(std::io::ErrorKind::TimedOut))
        )));
        assert!(!is_transient_music_api(
            &moosicbox_music_api::Error::Unauthorized
        ));
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    async fn a_stream_that_stalls_times_out_and_ends() {
        let stream: ByteStream = Box::pin(
            futures::stream::iter([Ok(Bytes::from_static(b"a"))]).chain(futures::stream::pending()),
        );
        let items = stalling_after(stream, Some(Duration::from_millis(20)))
            .map(|item| item.map_err(|e| e.kind()))
            .collect::<Vec<_>>()
            .await;
        assert_eq!(
            items,
            vec![
                Ok(Bytes::from_static(b"a")),
                Err(std::io::ErrorKind::TimedOut)
            ]
        );
    }
}
