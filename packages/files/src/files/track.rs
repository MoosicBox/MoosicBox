//! Track audio streaming, metadata, and visualization.
//!
//! Provides core functionality for streaming track audio with format conversion, retrieving track
//! metadata, generating audio visualizations, and managing track byte sources. Supports both local
//! files and remote URLs with optional transcoding between audio formats.

#![allow(clippy::module_name_repetitions)]

use std::pin::Pin;

use bytes::Bytes;
use flume::RecvError;
use futures::prelude::*;
use futures_core::Stream;
use moosicbox_audio_decoder::DecodeError;
use moosicbox_music_api::{
    MusicApi, MusicApis, SourceToMusicApi as _,
    models::{MediaQualityRequest, MediaStreamSource, StreamFormat},
};
use moosicbox_music_models::{ApiSource, AudioFormat, PlaybackQuality, Track, id::Id};
use moosicbox_stream_utils::{new_byte_writer_id, stalled_monitor::StalledReadMonitor};

use serde::{Deserialize, Serialize};
use symphonia::core::{
    audio::{Audio, AudioBuffer, conv::IntoSample, sample::Sample},
    util::clamp::clamp_i16,
};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::files::filename_from_path_str;

/// Converts a source to its HTTP content-type header value (see
/// [`stream_format_to_content_type`]).
#[must_use]
pub fn media_source_to_content_type(source: &MediaStreamSource) -> Option<String> {
    stream_format_to_content_type(&source.format())
}

/// Converts a source's stream format to its HTTP content-type header value.
///
/// Returns the registered MIME type of its container: the audio type (`audio/flac`,
/// `audio/mp4`, `audio/webm`, `audio/ogg`, ...) when it holds only audio, and the video
/// type (`video/mp4`, `video/webm`, ...) when it holds video. Returns `None` for an
/// unknown container. A transcode's type comes from its output format instead, which
/// can differ (AAC transcodes are ADTS).
#[must_use]
pub fn stream_format_to_content_type(format: &StreamFormat) -> Option<String> {
    format.content_type().map(str::to_string)
}

/// Errors that can occur when retrieving track source information.
#[derive(Debug, Error)]
pub enum TrackSourceError {
    /// Track not found with the specified ID
    #[error("Track not found: {0}")]
    NotFound(Id),
    /// Invalid or unsupported API source
    #[error("Invalid source")]
    InvalidSource,
    /// Music API error
    #[error(transparent)]
    MusicApi(#[from] moosicbox_music_api::Error),
}

const TRACK_SOURCE_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(300);
const TRACK_SOURCE_CACHE_MAX_ENTRIES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct TrackSourceCacheKey {
    source: String,
    track_id: String,
    quality: Option<String>,
}

struct CachedTrackSource {
    source: MediaStreamSource,
    expires_at: std::time::Instant,
}

static TRACK_SOURCE_CACHE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::BTreeMap<TrackSourceCacheKey, CachedTrackSource>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::BTreeMap::new()));

/// How long before a source's own expiry it stops being reused, so a URL handed out from
/// the cache still has time to be fetched.
const TRACK_SOURCE_EXPIRY_MARGIN: std::time::Duration = std::time::Duration::from_secs(30);

fn track_source_cache_key(
    source: &ApiSource,
    track_id: &Id,
    quality: Option<MediaQualityRequest>,
) -> TrackSourceCacheKey {
    TrackSourceCacheKey {
        source: source.to_string(),
        track_id: track_id.to_string(),
        quality: quality.map(|q| format!("{}:{}", q.audio, q.video)),
    }
}

fn cached_track_source(key: &TrackSourceCacheKey) -> Option<MediaStreamSource> {
    cached_track_source_at(key, std::time::Instant::now(), std::time::SystemTime::now())
}

fn cached_track_source_at(
    key: &TrackSourceCacheKey,
    now: std::time::Instant,
    wall_now: std::time::SystemTime,
) -> Option<MediaStreamSource> {
    let mut cache = TRACK_SOURCE_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(entry) = cache.get(key) {
        if entry.expires_at > now && !entry.source.is_expired_at(wall_now) {
            return Some(entry.source.clone());
        }
        cache.remove(key);
    }
    None
}

/// How long `source` may be reused from `wall_now`: the cache's TTL, cut short by the
/// source's own expiry (less [`TRACK_SOURCE_EXPIRY_MARGIN`]). `None` when it must not be
/// cached at all: it's local, or it expires within the margin.
fn track_source_cache_lifetime(
    source: &MediaStreamSource,
    wall_now: std::time::SystemTime,
) -> Option<std::time::Duration> {
    if matches!(source, MediaStreamSource::LocalFilePath { .. }) {
        return None;
    }
    let Some(expires_at) = source.expires_at() else {
        return Some(TRACK_SOURCE_CACHE_TTL);
    };
    let remaining = expires_at
        .duration_since(wall_now)
        .ok()?
        .checked_sub(TRACK_SOURCE_EXPIRY_MARGIN)
        .filter(|remaining| !remaining.is_zero())?;
    Some(remaining.min(TRACK_SOURCE_CACHE_TTL))
}

fn store_cached_track_source(key: TrackSourceCacheKey, source: &MediaStreamSource) {
    store_cached_track_source_at(
        key,
        source,
        std::time::Instant::now(),
        std::time::SystemTime::now(),
    );
}

fn store_cached_track_source_at(
    key: TrackSourceCacheKey,
    source: &MediaStreamSource,
    now: std::time::Instant,
    wall_now: std::time::SystemTime,
) {
    let Some(lifetime) = track_source_cache_lifetime(source, wall_now) else {
        return;
    };
    let mut cache = TRACK_SOURCE_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.retain(|_, entry| entry.expires_at > now && !entry.source.is_expired_at(wall_now));
    if cache.len() >= TRACK_SOURCE_CACHE_MAX_ENTRIES
        && let Some(oldest_key) = cache
            .iter()
            .min_by_key(|(_, entry)| entry.expires_at)
            .map(|(k, _)| k.clone())
    {
        cache.remove(&oldest_key);
    }
    cache.insert(
        key,
        CachedTrackSource {
            source: source.clone(),
            expires_at: now + lifetime,
        },
    );
}

/// Retrieves the track source information for a given track ID.
///
/// Resolves the track through the music API and returns the appropriate source (local file or
/// remote URL) for streaming the track at the requested quality.
///
/// # Errors
///
/// * `TrackSourceError::NotFound` - If the track was not found
/// * `TrackSourceError::MusicApi` - If failed to get the track info
/// * `TrackSourceError::InvalidSource` - If the `ApiSource` is invalid
pub async fn get_track_id_source(
    apis: MusicApis,
    track_id: &Id,
    source: ApiSource,
    quality: Option<MediaQualityRequest>,
) -> Result<MediaStreamSource, TrackSourceError> {
    let cache_key = track_source_cache_key(&source, track_id, quality);
    if let Some(cached) = cached_track_source(&cache_key) {
        log::debug!(
            "get_track_id_source: cache hit track_id={track_id} quality={quality:?} source={source:?}"
        );
        return Ok(cached);
    }

    let track_api = apis
        .get(&source)
        .ok_or_else(|| TrackSourceError::NotFound(track_id.to_owned()))?;

    log::debug!(
        "get_track_id_source: track_id={track_id} quality={quality:?} source={:?}",
        track_api.source()
    );

    let track = track_api
        .track(track_id)
        .await?
        .ok_or_else(|| TrackSourceError::NotFound(track_id.to_owned()))?;

    log::debug!("get_track_id_source: track={track:?}");

    let track_source: ApiSource = track.track_source.clone().into();

    let (api, track) = if track_source == source {
        (track_api, track)
    } else {
        let api = apis
            .get(&track_source)
            .ok_or_else(|| TrackSourceError::NotFound(track_id.to_owned()))?;

        (
            api.clone(),
            api.track(
                track
                    .sources
                    .get(&track_source)
                    .ok_or_else(|| TrackSourceError::NotFound(track_id.to_owned()))?,
            )
            .await?
            .ok_or_else(|| TrackSourceError::NotFound(track_id.to_owned()))?,
        )
    };

    let resolved = get_track_source(&**api, &track, quality).await?;
    store_cached_track_source(cache_key, &resolved);
    Ok(resolved)
}

/// Retrieves the track source from a track object.
///
/// Gets the appropriate source (local file or remote URL) for streaming the track at the
/// requested quality. This is a lower-level function used by `get_track_id_source`.
///
/// # Errors
///
/// * `TrackSourceError::NotFound` - If the track source was not found
/// * `TrackSourceError::MusicApi` - If failed to get the track source
/// * `TrackSourceError::InvalidSource` - If the `ApiSource` is invalid
pub async fn get_track_source(
    api: &dyn MusicApi,
    track: &Track,
    quality: Option<MediaQualityRequest>,
) -> Result<MediaStreamSource, TrackSourceError> {
    log::debug!(
        "get_track_source: track_id={:?} quality={quality:?} source={:?}",
        track.id,
        api.source(),
    );

    log::debug!("Got track {track:?}. Getting source={:?}", api.source());

    api.media_source(track.into(), quality.unwrap_or_default())
        .await?
        .ok_or_else(|| TrackSourceError::NotFound(track.id.clone()))
}

/// Errors that can occur when retrieving track audio bytes.
#[derive(Debug, Error)]
pub enum GetTrackBytesError {
    /// Failed to parse integer value
    #[error(transparent)]
    ParseInt(#[from] std::num::ParseIntError),
    /// IO error reading or writing track data
    #[error(transparent)]
    IO(#[from] std::io::Error),
    /// HTTP request error
    #[error(transparent)]
    Http(#[from] switchy_http::Error),
    /// Tokio task join error
    #[error(transparent)]
    Join(#[from] tokio::task::JoinError),
    /// Semaphore acquire error
    #[error(transparent)]
    Acquire(#[from] switchy_async::sync::AcquireError),
    /// Channel receive error
    #[error(transparent)]
    Recv(#[from] RecvError),
    /// Music API error
    #[error(transparent)]
    MusicApi(#[from] moosicbox_music_api::Error),
    /// Track info retrieval error
    #[error(transparent)]
    TrackInfo(#[from] Box<TrackInfoError>),
    /// Track not found
    #[error("Track not found")]
    NotFound,
    /// Unsupported audio format
    #[error("Unsupported format")]
    UnsupportedFormat,
    /// A byte range was requested that this response cannot serve exactly
    #[error("Byte range not satisfiable: {0}")]
    RangeNotSatisfiable(String),
    /// The audio pipeline failed to start
    #[error(transparent)]
    Pipeline(#[from] moosicbox_audio_pipeline::PipelineError),
}

/// Errors that can occur when processing track byte streams.
#[derive(Debug, Error)]
pub enum TrackByteStreamError {
    /// Unsupported audio format encountered during stream processing
    #[error("Unknown {0:?}")]
    UnsupportedFormat(Box<dyn std::error::Error>),
}

/// A single item from a byte stream, either bytes or an IO error.
pub type BytesStreamItem = Result<Bytes, std::io::Error>;

/// A pinned, sendable stream of byte chunks.
pub type BytesStream = Pin<Box<dyn Stream<Item = BytesStreamItem> + Send>>;

/// Represents a stream of track audio bytes with metadata.
pub struct TrackBytes {
    /// Unique identifier for this byte stream
    pub id: usize,
    /// Monitored stream of audio bytes
    pub stream: StalledReadMonitor<BytesStreamItem, BytesStream>,
    /// Size of the audio data in bytes (may be unknown for some sources)
    pub size: Option<u64>,
    /// Original size before any transformations (e.g., before encoding)
    pub original_size: Option<u64>,
    /// Audio format of the stream
    pub format: AudioFormat,
    /// Filename of the track file (if available)
    pub filename: Option<String>,
}

impl std::fmt::Debug for TrackBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackBytes")
            .field("id", &self.id)
            .field("stream", &"{{stream}}")
            .field("size", &self.size)
            .field("original_size", &self.original_size)
            .field("format", &self.format)
            .field("filename", &self.filename)
            .finish()
    }
}

/// Retrieves the audio bytes for a track as a stream.
///
/// Fetches track audio data from the specified source (local file or remote URL) and returns
/// it as a byte stream. Optionally converts the format if different from the source format.
/// Supports partial content via byte range parameters.
///
/// # Errors
///
/// * `GetTrackBytesError::NotFound` - If the track was not found
/// * `GetTrackBytesError::TrackInfo` - If failed to get the track info
/// * `GetTrackBytesError::IO` - If an IO error occurs
/// * `GetTrackBytesError::MusicApi` - If a music API error occurs
/// * `GetTrackBytesError::UnsupportedFormat` - If the `AudioFormat` is invalid
pub async fn get_track_bytes(
    api: &dyn MusicApi,
    track_id: &Id,
    source: MediaStreamSource,
    format: AudioFormat,
    try_to_get_size: bool,
    start: Option<u64>,
    end: Option<u64>,
) -> Result<TrackBytes, GetTrackBytesError> {
    log::debug!(
        "get_track_bytes: Getting track bytes track_id={track_id} format={format:?} try_to_get_size={try_to_get_size} start={start:?} end={end:?}"
    );

    // A segmented source's bytes are several resources, never passed on as they are:
    // asked for as it is, it's produced in its own format
    let segmented = matches!(source, MediaStreamSource::Segmented { .. });
    let format = if segmented && format == AudioFormat::Source {
        source
            .format()
            .nearest_audio_format()
            .unwrap_or(AudioFormat::Source)
    } else {
        format
    };

    // A transcode's size is not known up front (sizing it used to mean running the whole
    // transcode first, K4); only passthrough has one.
    let passthrough =
        !segmented && (format == AudioFormat::Source || source.audio_format() == Some(format));
    let size = if try_to_get_size && passthrough {
        match get_or_init_track_size(api, track_id, &source, PlaybackQuality::new(format)).await {
            Ok(size) => Some(size),
            Err(err) => match err {
                TrackInfoError::UnsupportedFormat(_) | TrackInfoError::UnsupportedSource(_) => None,
                TrackInfoError::NotFound(_) => {
                    log::error!("get_track_bytes error: {err:?}");
                    return Err(GetTrackBytesError::NotFound);
                }
                _ => {
                    log::error!("get_track_bytes error: {err:?}");
                    return Err(GetTrackBytesError::TrackInfo(Box::new(err)));
                }
            },
        }
    } else {
        None
    };

    log::debug!("get_track_bytes: Got track size: size={size:?} track_id={track_id}");

    let track = api
        .track(track_id)
        .await?
        .ok_or(GetTrackBytesError::NotFound)?;

    log::debug!("get_track_bytes: Got track from api: track={track:?}");

    let format = match format {
        #[cfg(feature = "format-flac")]
        AudioFormat::Flac => {
            if track.format != Some(AudioFormat::Flac) {
                return Err(GetTrackBytesError::UnsupportedFormat);
            }
            format
        }
        AudioFormat::Source => format,
        #[allow(unreachable_patterns)]
        _ => format,
    };

    if passthrough {
        return passthrough_bytes(source, format, size, start, end).await;
    }
    if start.is_some() || end.is_some() {
        // A transcode has no byte layout to select from up front.
        return Err(GetTrackBytesError::RangeNotSatisfiable(
            "byte ranges of a transcode".to_string(),
        ));
    }
    Ok(super::track_stream::transcode(
        &source,
        format,
        &super::track_stream::TranscodeOptions {
            source_size: size,
            ..super::track_stream::TranscodeOptions::default()
        },
    )
    .await?)
}

/// The source file's own bytes (`start..end`, end exclusive), read directly from the file
/// or fetched from the remote URL with the source's headers: no decoding, no cache.
///
/// # Errors
///
/// * If the file cannot be opened or read, or the remote request fails
/// * If the range is outside the source
pub async fn passthrough_bytes(
    source: MediaStreamSource,
    format: AudioFormat,
    size: Option<u64>,
    start: Option<u64>,
    end: Option<u64>,
) -> Result<TrackBytes, GetTrackBytesError> {
    match source {
        MediaStreamSource::LocalFilePath { path, .. } => {
            Ok(request_audio_bytes_from_file(path, format, size, start, end).await?)
        }
        MediaStreamSource::RemoteUrl { url, headers, .. } => {
            request_track_bytes_from_url(&url, headers.as_deref(), start, end, format, size).await
        }
        // Its bytes are several resources: it's served through the pipeline
        MediaStreamSource::Segmented { .. } => Err(GetTrackBytesError::UnsupportedFormat),
    }
}

/// Errors that can occur when generating silent audio bytes.
#[derive(Debug, Error)]
pub enum GetSilenceBytesError {
    /// The requested silence is too long to count in frames.
    #[error("Silence duration exceeds buffer capacity")]
    DurationTooLarge,
    /// Invalid or unsupported audio source
    #[error("Invalid source")]
    InvalidSource,
    /// The audio pipeline could not start the encode
    #[error(transparent)]
    Pipeline(#[from] moosicbox_audio_pipeline::PipelineError),
}

/// Generates silent audio bytes for a specified duration.
///
/// Creates a stream of silent audio in the requested format and duration. Useful for filling
/// gaps in playback or testing audio pipelines.
///
/// # Errors
///
/// * `GetSilenceBytesError::DurationTooLarge` - If the silence cannot fit in a buffer on this platform
/// * `GetSilenceBytesError::AudioOutput` - If failed to encode the audio bytes
/// * `GetSilenceBytesError::InvalidSource` - If the `AudioFormat` is `Source` (invalid for generated audio)
///
/// # Panics
///
/// * If an encoder feature is not enabled for the `AudioFormat`
#[allow(unused_assignments, clippy::too_many_lines)]
pub fn get_silence_bytes(
    format: AudioFormat,
    duration: u64,
) -> Result<TrackBytes, GetSilenceBytesError> {
    use moosicbox_audio_pipeline::{
        PipelineBuilder,
        models::{ChannelLayout, SampleFormat, StreamSpec},
        nodes::{Signal, ToneSource, byte_stream},
    };

    log::debug!("get_silence_bytes: format={format:?} duration={duration:?}");
    let output =
        super::track_stream::output_format(format).ok_or(GetSilenceBytesError::InvalidSource)?;
    let spec = StreamSpec::new(44_100, ChannelLayout::Stereo, SampleFormat::S16);
    let frames = duration
        .checked_mul(u64::from(spec.sample_rate))
        .ok_or(GetSilenceBytesError::DurationTooLarge)?;
    let mut builder = PipelineBuilder::new(ToneSource::new(spec, Signal::Silence, frames)?);
    builder.push_boxed(moosicbox_audio_encoder::pipeline::encoder(&output)?);
    let (sink, stream) = byte_stream(super::track_stream::DEFAULT_BUFFER);
    let handle = builder.start(sink)?;
    Ok(super::track_stream::pipeline_bytes(
        stream, handle, format, None,
    ))
}

/// Validate an end-exclusive byte range and return its selected length.
fn selected_byte_length(
    start: Option<u64>,
    end: Option<u64>,
    original_size: Option<u64>,
) -> std::io::Result<Option<u64>> {
    let start = start.unwrap_or(0);
    if end.is_some_and(|end| end < start)
        || original_size.is_some_and(|size| start > size || end.is_some_and(|end| end > size))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "byte range must satisfy 0 <= start <= end <= source size",
        ));
    }
    Ok(end.or(original_size).map(|end| end - start))
}

#[allow(clippy::too_many_lines)]
async fn request_audio_bytes_from_file(
    path: String,
    format: AudioFormat,
    size: Option<u64>,
    start: Option<u64>,
    end: Option<u64>,
) -> Result<TrackBytes, std::io::Error> {
    log::debug!(
        "request_audio_bytes_from_file path={path} format={format} size={size:?} start={start:?} end={end:?}"
    );
    let mut file = tokio::fs::File::open(&path).await?;

    let original_size = if let Some(size) = size {
        size
    } else {
        file.metadata().await?.len()
    };

    let size = selected_byte_length(start, end, Some(original_size))?
        .ok_or_else(|| std::io::Error::other("missing local file size"))?;
    if let Some(start) = start {
        file.seek(std::io::SeekFrom::Start(start)).await?;
    }

    log::debug!(
        "request_audio_bytes_from_file calculated size={size} original_size={original_size}"
    );

    // A bounded queue applies backpressure and observes consumer cancellation.
    let (sender, receiver) = flume::bounded(1);

    switchy_async::runtime::Handle::current().spawn_with_name(
        "files: Manual file reader",
        async move {
            // Move the already-opened, already-seeked file into the task. Reopening
            // could race with replacement and previously hid open/seek failures.
            let mut remaining = size;
            let mut buffer = vec![0u8; 8192];
            while remaining > 0 && !sender.is_disconnected() {
                let limit = usize::try_from(remaining.min(buffer.len() as u64)).unwrap();
                match file.read(&mut buffer[..limit]).await {
                    Ok(0) => {
                        let _ = sender
                            .send_async(Err(std::io::Error::new(
                                std::io::ErrorKind::UnexpectedEof,
                                "source ended before the selected byte range",
                            )))
                            .await;
                        break;
                    }
                    Ok(count) => {
                        remaining -= count as u64;
                        if sender
                            .send_async(Ok(Bytes::copy_from_slice(&buffer[..count])))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = sender.send_async(Err(error)).await;
                        break;
                    }
                }
            }
        },
    );

    let stream = futures::stream::unfold(receiver, |receiver| async move {
        receiver.recv_async().await.ok().map(|x| (x, receiver))
    })
    .boxed();

    Ok(TrackBytes {
        id: new_byte_writer_id(),
        stream: StalledReadMonitor::new(stream),
        size: Some(size),
        original_size: Some(original_size),
        format,
        filename: filename_from_path_str(&path),
    })
}

const MAX_REMOTE_RECONNECT_ATTEMPTS: usize = 3;

type HttpBytesStream = Pin<Box<dyn Stream<Item = Result<Bytes, switchy_http::Error>> + Send>>;

struct ResumableUrlStreamState {
    url: String,
    headers: Vec<(String, String)>,
    offset: u64,
    end: Option<u64>,
    stream: HttpBytesStream,
    consecutive_failures: usize,
    done: bool,
}

async fn reconnect_track_url_stream(
    url: &str,
    headers: &[(String, String)],
    offset: u64,
    end: Option<u64>,
) -> Result<HttpBytesStream, std::io::Error> {
    let client = switchy_http::Client::new();
    let mut request = client.get(url);

    for (key, value) in headers {
        request = request.header(key, value);
    }

    if offset > 0 || end.is_some() {
        let last = end.map_or_else(String::new, |end| end.saturating_sub(1).to_string());
        request = request.header(
            switchy_http::Header::Range.as_ref(),
            &format!("bytes={offset}-{last}"),
        );
    }

    let response = request.send().await.map_err(std::io::Error::other)?;
    match response.status() {
        switchy_http::models::StatusCode::PartialContent => {}
        switchy_http::models::StatusCode::Ok if offset == 0 => {}
        status => {
            return Err(std::io::Error::other(format!(
                "upstream reconnect for bytes from {offset} returned unexpected status {status}"
            )));
        }
    }

    Ok(Box::pin(response.bytes_stream()))
}

impl ResumableUrlStreamState {
    async fn try_reconnect(&mut self, cause: std::io::Error) -> Result<(), std::io::Error> {
        if self.consecutive_failures >= MAX_REMOTE_RECONNECT_ATTEMPTS {
            return Err(cause);
        }
        self.consecutive_failures += 1;
        log::warn!(
            "request_track_bytes_from_url: upstream stream interrupted at byte {} (attempt {}/{}): {cause}",
            self.offset,
            self.consecutive_failures,
            MAX_REMOTE_RECONNECT_ATTEMPTS,
        );
        match reconnect_track_url_stream(&self.url, &self.headers, self.offset, self.end).await {
            Ok(new_stream) => {
                self.stream = new_stream;
                Ok(())
            }
            Err(reconnect_error) => {
                log::warn!(
                    "request_track_bytes_from_url: reconnect failed at byte {}: {reconnect_error}",
                    self.offset,
                );
                Err(reconnect_error)
            }
        }
    }
}

fn resumable_url_bytes_stream(
    url: String,
    headers: Vec<(String, String)>,
    start_offset: u64,
    end: Option<u64>,
    initial_stream: HttpBytesStream,
) -> BytesStream {
    let state = ResumableUrlStreamState {
        url,
        headers,
        offset: start_offset,
        end,
        stream: initial_stream,
        consecutive_failures: 0,
        done: false,
    };

    futures::stream::unfold(state, |mut state| async move {
        if state.done {
            return None;
        }

        loop {
            match state.stream.next().await {
                Some(Ok(mut chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    state.consecutive_failures = 0;
                    if let Some(end) = state.end {
                        let remaining = end.saturating_sub(state.offset);
                        if remaining == 0 {
                            return None;
                        }
                        if (chunk.len() as u64) > remaining {
                            chunk.truncate(usize::try_from(remaining).unwrap_or(chunk.len()));
                        }
                    }
                    state.offset += chunk.len() as u64;
                    if state.end.is_some_and(|end| state.offset >= end) {
                        state.done = true;
                    }
                    return Some((Ok(chunk), state));
                }
                Some(Err(error)) => {
                    if let Err(error) = state.try_reconnect(std::io::Error::other(error)).await {
                        state.done = true;
                        return Some((Err(error), state));
                    }
                }
                None => {
                    if let Some(end) = state.end
                        && state.offset < end
                    {
                        let eof = std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            format!(
                                "upstream stream ended early at {} of {end} bytes",
                                state.offset
                            ),
                        );
                        if let Err(error) = state.try_reconnect(eof).await {
                            state.done = true;
                            return Some((Err(error), state));
                        }
                        continue;
                    }
                    return None;
                }
            }
        }
    })
    .boxed()
}

async fn request_track_bytes_from_url(
    url: &str,
    headers: Option<&[(String, String)]>,
    start: Option<u64>,
    end: Option<u64>,
    format: AudioFormat,
    size: Option<u64>,
) -> Result<TrackBytes, GetTrackBytesError> {
    let _ = selected_byte_length(start, end, size)?;
    let client = switchy_http::Client::new();

    log::debug!(
        "request_track_bytes_from_url: Getting track source from url={url} headers={headers:?} start={start:?} end={end:?} format={format:?} size={size:?}"
    );

    let mut head_request = client.head(url);
    let mut request = client.get(url);

    if let Some(headers) = headers {
        for (key, value) in headers {
            request = request.header(key, value);
            head_request = head_request.header(key, value);
        }
    }

    // HEAD describes the entire object, never the selected Range response.
    let original_size = if let Some(size) = size {
        Some(size)
    } else {
        let mut head = head_request.send().await?;
        head.headers()
            .get(switchy_http::Header::ContentLength.as_ref())
            .map(|value| value.parse::<u64>())
            .transpose()?
    };
    let selected_size = selected_byte_length(start, end, original_size)?;
    if selected_size == Some(0) {
        return Ok(TrackBytes {
            id: new_byte_writer_id(),
            stream: StalledReadMonitor::new(futures::stream::empty().boxed()),
            size: selected_size,
            original_size,
            format,
            filename: None,
        });
    }
    if start.is_some() || end.is_some() {
        // Public byte ranges are end-exclusive; HTTP ranges are inclusive.
        let start = start.unwrap_or(0);
        let last = end.map_or_else(String::new, |end| (end - 1).to_string());
        request = request.header(
            switchy_http::Header::Range.as_ref(),
            &format!("bytes={start}-{last}"),
        );
    }

    log::debug!("request_track_bytes_from_url: Sending request to url={url}");
    let initial_stream: HttpBytesStream = Box::pin(request.send().await?.bytes_stream());
    let stream = resumable_url_bytes_stream(
        url.to_owned(),
        headers.unwrap_or_default().to_vec(),
        start.unwrap_or(0),
        end.or(original_size),
        initial_stream,
    );

    Ok(TrackBytes {
        id: new_byte_writer_id(),
        stream: StalledReadMonitor::new(stream),
        size: selected_size,
        original_size,
        format,
        filename: None,
    })
}

/// Errors that can occur when retrieving track metadata information.
#[derive(Debug, Error)]
pub enum TrackInfoError {
    /// Decoding the track on the audio pipeline failed
    #[error(transparent)]
    Pipeline(Box<moosicbox_audio_pipeline::PipelineError>),
    /// Audio format is not supported for this operation
    #[error("Format not supported: {0:?}")]
    UnsupportedFormat(AudioFormat),
    /// Track source type is not supported for this operation
    #[error("Source not supported: {0:?}")]
    UnsupportedSource(Box<MediaStreamSource>),
    /// Track not found with the specified ID
    #[error("Track not found: {0}")]
    NotFound(Id),
    /// Tokio task join error
    #[error(transparent)]
    Join(#[from] tokio::task::JoinError),
    /// Audio decoding error
    #[error(transparent)]
    Decode(#[from] DecodeError),
    /// Error retrieving track bytes
    #[error(transparent)]
    GetTrackBytes(#[from] Box<GetTrackBytesError>),
    /// Music API error
    #[error(transparent)]
    MusicApi(#[from] moosicbox_music_api::Error),
}

/// Track metadata information including ID, title, artist, album, and duration.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TrackInfo {
    /// Unique track identifier
    pub id: Id,
    /// Track number within the album
    pub number: u32,
    /// Track title
    pub title: String,
    /// Track duration in seconds
    pub duration: f64,
    /// Album name
    pub album: String,
    /// Album identifier
    pub album_id: Id,
    /// Release date (ISO 8601 format if available)
    pub date_released: Option<String>,
    /// Artist name
    pub artist: String,
    /// Artist identifier
    pub artist_id: Id,
    /// Whether the track should be blurred (e.g., explicit content)
    pub blur: bool,
}

impl From<Track> for TrackInfo {
    fn from(value: Track) -> Self {
        Self {
            id: value.id,
            number: value.number,
            title: value.title,
            duration: value.duration,
            album: value.album,
            album_id: value.album_id,
            date_released: value.date_released,
            artist: value.artist,
            artist_id: value.artist_id,
            blur: value.blur,
        }
    }
}

/// Retrieves metadata information for multiple tracks.
///
/// Fetches track metadata (title, artist, album, duration, etc.) for a list of track IDs
/// from the specified music API source.
///
/// # Errors
///
/// * `TrackInfoError::NotFound` - If any track was not found
/// * `TrackInfoError::MusicApi` - If failed to get the track info
pub async fn get_tracks_info(
    api: &dyn MusicApi,
    track_ids: &[Id],
) -> Result<Vec<TrackInfo>, TrackInfoError> {
    log::debug!("Getting tracks info {track_ids:?}");

    let tracks = api
        .tracks(Some(track_ids), None, None, None, None)
        .await?
        .with_rest_of_items_in_batches()
        .await?;

    log::trace!("Got tracks {tracks:?}");

    Ok(tracks.into_iter().map(Into::into).collect())
}

/// Retrieves metadata information for a single track.
///
/// Fetches track metadata (title, artist, album, duration, etc.) for a track ID from the
/// specified music API source.
///
/// # Errors
///
/// * `TrackInfoError::NotFound` - If the track was not found
/// * `TrackInfoError::MusicApi` - If failed to get the track info
pub async fn get_track_info(
    api: &dyn MusicApi,
    track_id: &Id,
) -> Result<TrackInfo, TrackInfoError> {
    log::debug!("Getting track info {track_id}");

    let track = api.track(track_id).await?;

    log::trace!("Got track {track:?}");

    let Some(track) = track else {
        return Err(TrackInfoError::NotFound(track_id.to_owned()));
    };

    Ok(track.into())
}

const DIV: u16 = u16::MAX / u8::MAX as u16;

/// Generates visualization data from an audio buffer by averaging sample amplitudes.
///
/// Converts audio samples to visual data points by calculating absolute values and averaging
/// across channels. Each output byte represents the amplitude at that point in time.
///
/// # Panics
///
/// * If fails to convert sample into `u16`
#[must_use]
pub fn visualize<S>(input: &AudioBuffer<S>) -> Vec<u8>
where
    S: Sample + IntoSample<i16>,
{
    let channels = input.spec().channels().count();
    // One value per decoded frame, not per allocated frame of capacity (K20); summed wide
    // so more than two channels cannot overflow.
    let mut sums = vec![0u32; input.frames()];
    for c in 0..channels {
        for (sum, x) in sums
            .iter_mut()
            .zip(input.plane(c).expect("valid audio channel"))
        {
            *sum += u32::from(level_of(i32::from((*x).into_sample())));
        }
    }
    sums.into_iter()
        .map(|sum| average_level(sum, channels))
        .collect()
}

/// One sample's level: its magnitude as a 16-bit sample over [`DIV`] (0 to 127).
fn level_of(sample: i32) -> u8 {
    #[allow(clippy::cast_possible_truncation)]
    let level = (clamp_i16(sample.abs()).cast_unsigned() / DIV) as u8;
    level
}

/// The average of `channels` levels summing to `sum`.
fn average_level(sum: u32, channels: usize) -> u8 {
    u8::try_from(sum / u32::try_from(channels.max(1)).unwrap_or(u32::MAX)).unwrap_or(u8::MAX)
}

/// Generates or retrieves visualization data for a track.
///
/// Decodes the track audio and generates amplitude data for visualization purposes (waveform).
/// The data is downsampled to the specified maximum number of points.
///
/// # Errors
///
/// * `TrackInfoError::GetTrackBytes` - If failed to get track bytes
/// * `TrackInfoError::Decode` - If audio decoding fails
/// * `TrackInfoError::UnsupportedFormat` - If the audio format is not supported
/// * `TrackInfoError::UnsupportedSource` - If the track source is not supported
///
/// # Panics
///
/// * If the `RwLock` is poisoned
pub async fn get_or_init_track_visualization(
    source: &MediaStreamSource,
    max: u16,
) -> Result<Vec<u8>, TrackInfoError> {
    log::debug!(
        "Getting track visualization media={} max={max}",
        source.media()
    );
    let levels = super::track_stream::frame_levels(source)
        .await
        .map_err(|error| TrackInfoError::Pipeline(Box::new(error)))?;
    Ok(shape_visualization(&levels, max))
}

/// How often a streamed visualization reports the points decoded since its last update.
const VISUALIZATION_UPDATE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);

/// A track visualization as far as it has been made (see
/// [`stream_track_visualization`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct VisualizationUpdate {
    /// The points so far, from the start of the track, shaped like
    /// [`shape_visualization`] shapes a whole track. Each update holds every point so
    /// far, not only new ones: the points are stretched to the range of every point so
    /// far, so earlier points can change as later ones arrive.
    pub points: Vec<u8>,
    /// How much of the track the points cover, from 0 to 1, when the track's length is
    /// known.
    pub progress: Option<f64>,
    /// Whether this is the whole visualization: the last update, with the same points
    /// [`get_or_init_track_visualization`] returns.
    pub done: bool,
}

/// Visualizes a track while it decodes, a few times a second.
///
/// Updates start before the whole track is decoded. They need the track's length: the
/// length its container states, or else `duration`; when neither is known, the only
/// update is the whole visualization at the end. Dropping the stream stops the decode.
///
/// # Errors
///
/// * `TrackInfoError::Pipeline` - If the track cannot be opened, or (as the stream's
///   last item) if decoding fails partway
pub fn stream_track_visualization(
    source: &MediaStreamSource,
    max: u16,
    duration: Option<std::time::Duration>,
) -> Result<
    impl Stream<Item = Result<VisualizationUpdate, TrackInfoError>> + Send + use<>,
    TrackInfoError,
> {
    log::debug!(
        "Streaming track visualization media={} max={max}",
        source.media()
    );
    let recording = super::track_stream::record_frame_levels(source)
        .map_err(|error| TrackInfoError::Pipeline(Box::new(error)))?;

    Ok(futures::stream::unfold(
        Some(VisualizationProgress {
            recording,
            partial: PartialVisualization::new(max, duration),
        }),
        |progress| async move {
            let mut progress = progress?;
            loop {
                let finished = switchy_async::time::timeout(
                    VISUALIZATION_UPDATE_INTERVAL,
                    progress.recording.finished(),
                )
                .await;
                match finished {
                    Ok(Ok(())) => {
                        let levels = progress.recording.into_levels().await;
                        let update = VisualizationUpdate {
                            points: shape_visualization(&levels, progress.partial.max),
                            progress: Some(1.0),
                            done: true,
                        };
                        return Some((Ok(update), None));
                    }
                    Ok(Err(error)) => {
                        return Some((Err(TrackInfoError::Pipeline(Box::new(error))), None));
                    }
                    Err(_elapsed) => {
                        let VisualizationProgress { recording, partial } = &mut progress;
                        if let Some(update) = recording.with_levels(|x| partial.update(x)) {
                            return Some((Ok(update), Some(progress)));
                        }
                    }
                }
            }
        },
    ))
}

/// A visualization being streamed: the decode, and the points made from it so far.
struct VisualizationProgress {
    recording: super::track_stream::LevelRecording,
    partial: PartialVisualization,
}

/// The points of a track that is still decoding, made a piece at a time.
#[derive(Debug)]
struct PartialVisualization {
    max: u16,
    /// The track's length, when its container doesn't state it.
    duration: Option<std::time::Duration>,
    /// Made once the track's length is known.
    downsampler: Option<Downsampler>,
    /// How many points the last update had.
    sent: usize,
}

impl PartialVisualization {
    const fn new(max: u16, duration: Option<std::time::Duration>) -> Self {
        Self {
            max,
            duration,
            downsampler: None,
            sent: 0,
        }
    }

    /// The points of the levels decoded so far, when there are more than in the last
    /// update. `None` while the track's length is unknown.
    fn update(&mut self, levels: &super::track_stream::Levels) -> Option<VisualizationUpdate> {
        let max = usize::from(self.max);
        let expected = levels.expected_frames(self.duration).filter(|x| *x > 0)?;
        #[allow(clippy::cast_precision_loss)]
        let progress = (levels.levels.len() as f64 / expected as f64).min(1.0);
        let points = if expected > u64::from(self.max) && self.max > 0 {
            #[allow(clippy::cast_precision_loss)]
            let offset = expected as f64 / f64::from(self.max);
            let downsampler = self
                .downsampler
                .get_or_insert_with(|| Downsampler::new(offset));
            downsampler.advance(&levels.levels);
            &downsampler.points[..downsampler.points.len().min(max)]
        } else {
            &levels.levels[..levels.levels.len().min(max)]
        };

        if points.len() <= self.sent {
            return None;
        }
        self.sent = points.len();
        let points = points.to_vec();

        Some(VisualizationUpdate {
            points: stretch_and_smooth(points),
            progress: Some(progress),
            done: false,
        })
    }
}

/// Shapes per-frame levels into at most `max` points: averaged down, stretched to the
/// full byte range, and smoothed so neighbours differ by at most 50.
#[must_use]
pub fn shape_visualization(levels: &[u8], max: u16) -> Vec<u8> {
    let points = if levels.len() > max as usize && max > 0 {
        #[allow(clippy::cast_precision_loss)]
        let offset = (levels.len() as f64) / f64::from(max);
        log::debug!("Trimming visualization: offset={offset}");
        let mut downsampler = Downsampler::new(offset);
        downsampler.advance(levels);
        let mut points = downsampler.points;

        if points.len() < max as usize {
            points.push(levels[levels.len() - 1]);
        }
        points
    } else {
        levels[..std::cmp::min(max as usize, levels.len())].to_vec()
    };

    stretch_and_smooth(points)
}

/// Averages levels down to one point per `offset` levels, a piece at a time: fed a
/// growing prefix of a track's levels, it makes the same points as fed the whole track
/// at once, so a visualization can be drawn while the track is still decoding.
#[derive(Debug, Clone)]
struct Downsampler {
    /// Levels per point.
    offset: f64,
    /// Where the next point ends (exclusive of the fraction).
    pos: f64,
    /// The first level of the next point.
    last_pos: usize,
    /// The points so far.
    points: Vec<u8>,
}

impl Downsampler {
    const fn new(offset: f64) -> Self {
        Self {
            offset,
            pos: offset,
            last_pos: 0,
            points: vec![],
        }
    }

    /// Adds every point whose levels are all in `levels` (the track's levels so far,
    /// from its start) and not yet added.
    fn advance(&mut self, levels: &[u8]) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        while (self.pos as usize) < levels.len() {
            let pos_usize = self.pos as usize;
            let mut sum = levels[self.last_pos] as usize;
            let mut count = 1_usize;

            while pos_usize > self.last_pos {
                self.last_pos += 1;
                count += 1;
                sum += levels[self.last_pos] as usize;
            }

            self.points.push((sum / count) as u8);
            self.pos += self.offset;
        }
    }
}

/// Stretches points to the full byte range and smooths them so neighbours differ by at
/// most 50.
fn stretch_and_smooth(mut ret_viz: Vec<u8>) -> Vec<u8> {
    const MAX_DELTA: i16 = 50;

    let (Some(min_value), Some(max_value)) =
        (ret_viz.iter().copied().min(), ret_viz.iter().copied().max())
    else {
        return ret_viz;
    };
    // A flat waveform stays flat (the legacy code divided by a zero range, K20).
    let dyn_range = max_value - min_value;
    let coefficient = if dyn_range == 0 {
        0.0
    } else {
        f64::from(u8::MAX) / f64::from(dyn_range)
    };

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    for x in &mut ret_viz {
        *x = (f64::from(*x - min_value) * coefficient) as u8;
    }

    let mut last = 0;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    for (i, x) in ret_viz.iter_mut().enumerate() {
        let mut current = i16::from(*x);
        if i > 0 && (current - last).abs() > MAX_DELTA {
            current = if current > last {
                last + MAX_DELTA
            } else {
                last - MAX_DELTA
            };
        }
        last = current;
        *x = current as u8;
    }

    ret_viz
}

/// Retrieves the file size of a track at the specified quality.
///
/// Gets the total size in bytes of the track audio data. This is useful for setting
/// Content-Length headers and calculating download progress.
///
/// # Errors
///
/// * `TrackInfoError::NotFound` - If the track was not found
/// * `TrackInfoError::MusicApi` - If failed to get the track size
pub async fn get_or_init_track_size(
    api: &dyn MusicApi,
    track_id: &Id,
    source: &MediaStreamSource,
    quality: PlaybackQuality,
) -> Result<u64, TrackInfoError> {
    log::debug!("Getting track size track_id={track_id}");

    api.media_size(track_id.into(), source, quality)
        .await?
        .ok_or_else(|| TrackInfoError::NotFound(track_id.to_owned()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn selected_byte_ranges_are_end_exclusive_checked_and_allow_empty() {
        for (start, end, original, expected) in [
            (None, None, Some(10), Some(10)),
            (Some(3), Some(7), Some(10), Some(4)),
            (None, Some(7), Some(10), Some(7)),
            (Some(3), None, Some(10), Some(7)),
            (Some(10), None, Some(10), Some(0)),
            (Some(3), Some(3), None, Some(0)),
            (Some(3), None, None, None),
            (None, Some(0), None, Some(0)),
        ] {
            assert_eq!(
                super::selected_byte_length(start, end, original).unwrap(),
                expected
            );
        }
        for (start, end, original) in [
            (Some(8), Some(7), None),
            (Some(11), None, Some(10)),
            (None, Some(11), Some(10)),
            (Some(u64::MAX), Some(0), Some(10)),
        ] {
            assert_eq!(
                super::selected_byte_length(start, end, original)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::InvalidInput
            );
        }
    }

    #[switchy_async::test]
    async fn local_ranges_preserve_size_empty_and_terminal_eof_errors() {
        use futures::StreamExt;
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/silk.ogg");
        let expected = std::fs::read(path).unwrap();
        for (start, end) in [
            (Some(2), Some(9)),
            (None, Some(0)),
            (Some(expected.len() as u64), None),
        ] {
            let track = super::request_audio_bytes_from_file(
                path.to_owned(),
                super::AudioFormat::Source,
                None,
                start,
                end,
            )
            .await
            .unwrap();
            assert_eq!(track.original_size, Some(expected.len() as u64));
            let first = usize::try_from(start.unwrap_or(0)).unwrap();
            let last = usize::try_from(end.unwrap_or(expected.len() as u64)).unwrap();
            assert_eq!(track.size, Some((last - first) as u64));
            let mut actual = Vec::new();
            for item in track.stream.collect::<Vec<_>>().await {
                actual.extend_from_slice(&item.unwrap().unwrap());
            }
            assert_eq!(actual, expected[first..last]);
        }
        assert!(
            matches!(super::request_audio_bytes_from_file(path.to_owned(), super::AudioFormat::Source, None, Some(9), Some(2)).await, Err(error) if error.kind() == std::io::ErrorKind::InvalidInput)
        );
        // Simulate a source shorter than its supplied metadata without mutating fixtures.
        let track = super::request_audio_bytes_from_file(
            path.to_owned(),
            super::AudioFormat::Source,
            Some(expected.len() as u64 + 1),
            None,
            None,
        )
        .await
        .unwrap();
        let items: Vec<_> = track.stream.collect().await;
        assert!(
            matches!(items.last().unwrap(), Ok(Err(error)) if error.kind() == std::io::ErrorKind::UnexpectedEof)
        );
    }

    #[switchy_async::test]
    async fn remote_empty_and_invalid_ranges_do_not_issue_get() {
        // An unreachable URL proves validated known-size empty ranges need no request.
        let empty = super::request_track_bytes_from_url(
            "http://127.0.0.1:1/unreachable",
            None,
            Some(10),
            Some(10),
            super::AudioFormat::Source,
            Some(10),
        )
        .await
        .unwrap();
        assert_eq!(empty.size, Some(0));
        assert_eq!(empty.original_size, Some(10));
        assert!(empty.stream.collect::<Vec<_>>().await.is_empty());
        let error = super::request_track_bytes_from_url(
            "http://127.0.0.1:1/unreachable",
            None,
            Some(11),
            None,
            super::AudioFormat::Source,
            Some(10),
        )
        .await;
        assert!(
            matches!(error, Err(super::GetTrackBytesError::IO(error)) if error.kind() == std::io::ErrorKind::InvalidInput)
        );
    }

    #[test]
    fn remote_ranges_use_full_head_size_and_inclusive_http_end() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(remote_range_http_case());
    }

    async fn remote_range_http_case() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/audio", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut requests = Vec::new();
            while requests.len() < 2 && std::time::Instant::now() < deadline {
                let (mut socket, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                socket
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut request = Vec::new();
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") {
                    socket.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
                if request.starts_with("head ") {
                    assert!(!request.contains("\r\nrange:"));
                    socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n",
                        )
                        .unwrap();
                } else {
                    assert!(request.contains("\r\nrange: bytes=2-5\r\n"));
                    socket.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 2-5/10\r\nConnection: close\r\n\r\n2345").unwrap();
                }
                requests.push(request);
            }
            assert_eq!(requests.len(), 2);
        });
        let track = super::request_track_bytes_from_url(
            &url,
            None,
            Some(2),
            Some(6),
            super::AudioFormat::Source,
            None,
        )
        .await
        .unwrap();
        assert_eq!(track.original_size, Some(10));
        assert_eq!(track.size, Some(4));
        let mut actual = Vec::new();
        for item in track.stream.collect::<Vec<_>>().await {
            actual.extend_from_slice(&item.unwrap().unwrap());
        }
        assert_eq!(actual, b"2345");
        server.join().unwrap();
    }

    #[test]
    fn remote_stream_resumes_after_mid_stream_disconnect() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(remote_stream_resume_case());
    }

    async fn remote_stream_resume_case() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/audio", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut served = 0usize;
            while served < 2 && std::time::Instant::now() < deadline {
                let (mut socket, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                socket
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut request = Vec::new();
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") {
                    socket.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
                if served == 0 {
                    // Send only the first 4 bytes of a 10-byte body, then drop the socket
                    // (simulating a CDN idle connection reset mid-body).
                    socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123",
                        )
                        .unwrap();
                    socket.flush().unwrap();
                } else {
                    assert!(
                        request.contains("\r\nrange: bytes=4-9\r\n"),
                        "expected ranged reconnect, got: {request}"
                    );
                    socket
                        .write_all(
                            b"HTTP/1.1 206 Partial Content\r\nContent-Length: 6\r\nContent-Range: bytes 4-9/10\r\nConnection: close\r\n\r\n456789",
                        )
                        .unwrap();
                }
                served += 1;
            }
            assert_eq!(served, 2);
        });

        let track = super::request_track_bytes_from_url(
            &url,
            None,
            None,
            None,
            super::AudioFormat::Source,
            Some(10),
        )
        .await
        .unwrap();
        let mut actual = Vec::new();
        for item in track.stream.collect::<Vec<_>>().await {
            actual.extend_from_slice(&item.unwrap().unwrap());
        }
        assert_eq!(actual, b"0123456789");
        server.join().unwrap();
    }

    #[test]
    fn remote_stream_fails_when_upstream_ignores_range_on_reconnect() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(remote_stream_non_range_reconnect_case());
    }

    async fn remote_stream_non_range_reconnect_case() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/audio", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut served = 0usize;
            while served < 2 && std::time::Instant::now() < deadline {
                let (mut socket, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                socket
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut request = Vec::new();
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") {
                    socket.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                if served == 0 {
                    socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123",
                        )
                        .unwrap();
                } else {
                    // Server ignores Range and answers 200 OK from byte 0.
                    socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789",
                        )
                        .unwrap();
                }
                served += 1;
            }
            assert_eq!(served, 2);
        });

        let track = super::request_track_bytes_from_url(
            &url,
            None,
            None,
            None,
            super::AudioFormat::Source,
            Some(10),
        )
        .await
        .unwrap();
        let items: Vec<_> = track.stream.collect().await;
        assert!(matches!(items.last().unwrap(), Ok(Err(_))));
        server.join().unwrap();
    }

    /// An explicit Opus mode re-encodes an Opus source (never passes it through).
    #[cfg(feature = "encoder-opus")]
    #[switchy_async::test]
    async fn explicit_opus_modes_transcode_an_opus_source() {
        use moosicbox_audio_encoder::{opus_stream::OpusEncodeMode, pipeline::opus::OpusSettings};
        use moosicbox_music_api::models::MediaRef;
        use moosicbox_music_models::{ApiSource, TrackApiSource};
        let source = MediaStreamSource::LocalFilePath {
            format: StreamFormat::from_audio_format(AudioFormat::Opus)
                .unwrap_or_else(StreamFormat::unknown_audio),
            path: concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/silk.ogg").to_owned(),
            media: MediaRef::track(0, TrackApiSource::Api(ApiSource::library())),
        };
        for (mode, bitrate) in [
            (OpusEncodeMode::Celt, 96_000),
            (OpusEncodeMode::Silk, 24_000),
            (OpusEncodeMode::Hybrid, 48_000),
        ] {
            let output = OpusSettings {
                mode,
                bitrate: Some(bitrate),
                ..OpusSettings::default()
            }
            .output_format();
            let result = crate::files::track_stream::transcode_to(
                &source,
                &output,
                AudioFormat::Opus,
                &crate::files::track_stream::TranscodeOptions::default(),
            )
            .await
            .unwrap();
            let mut bytes = Vec::new();
            for item in result.stream.collect::<Vec<_>>().await {
                bytes.extend_from_slice(&item.unwrap().unwrap());
            }
            let mut reader =
                moosicbox_ogg_opus::OggOpusReader::new(std::io::Cursor::new(bytes)).unwrap();
            let packet = reader.next_packet().unwrap().unwrap();
            let toc = packet.data[0] >> 3;
            match mode {
                OpusEncodeMode::Celt => assert!(toc >= 16, "{toc}"),
                OpusEncodeMode::Silk => assert!(toc < 12, "{toc}"),
                OpusEncodeMode::Hybrid => assert!((12..16).contains(&toc), "{toc}"),
                OpusEncodeMode::Default | OpusEncodeMode::Auto => unreachable!(),
            }
        }
    }

    use std::time::{Duration, Instant, SystemTime};

    use moosicbox_music_api::models::{
        AudioCodec, AudioQualityTier, ContainerFormat, VideoCodec, VideoPreference, VideoStreamInfo,
    };

    use super::*;
    use crate::files::track_stream::Levels;

    #[test_log::test]
    fn stream_formats_are_served_as_their_container() {
        for (format, content_type) in [
            (
                StreamFormat::audio(ContainerFormat::Flac, AudioCodec::Flac),
                Some("audio/flac"),
            ),
            (
                StreamFormat::audio(ContainerFormat::Mp3, AudioCodec::Mp3),
                Some("audio/mpeg"),
            ),
            (
                StreamFormat::audio(ContainerFormat::Ogg, AudioCodec::Opus),
                Some("audio/ogg"),
            ),
            (
                StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac),
                Some("audio/mp4"),
            ),
            (
                StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus),
                Some("audio/webm"),
            ),
            (
                StreamFormat::audio(ContainerFormat::Adts, AudioCodec::Aac),
                Some("audio/aac"),
            ),
            (
                StreamFormat::audio(ContainerFormat::Mp4, AudioCodec::Aac)
                    .with_video(VideoStreamInfo::new(VideoCodec::H264)),
                Some("video/mp4"),
            ),
            (
                StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus)
                    .with_video(VideoStreamInfo::new(VideoCodec::Vp9)),
                Some("video/webm"),
            ),
            (StreamFormat::unknown_audio(), None),
        ] {
            assert_eq!(
                stream_format_to_content_type(&format).as_deref(),
                content_type,
                "{format:?}"
            );
        }
    }

    fn remote(url: &str, expires_at: Option<std::time::SystemTime>) -> MediaStreamSource {
        MediaStreamSource::RemoteUrl {
            url: url.to_string(),
            format: StreamFormat::unknown_audio(),
            media: moosicbox_music_api::models::MediaRef::track(1, ApiSource::library()),
            headers: None,
            expires_at,
        }
    }

    fn cache_key(track_id: u64) -> TrackSourceCacheKey {
        track_source_cache_key(
            &ApiSource::library(),
            &Id::Number(track_id),
            Some(MediaQualityRequest::default()),
        )
    }

    fn cached_url(key: &TrackSourceCacheKey, wall_now: std::time::SystemTime) -> Option<String> {
        match cached_track_source_at(key, std::time::Instant::now(), wall_now)? {
            MediaStreamSource::RemoteUrl { url, .. } => Some(url),
            other => panic!("{other:?}"),
        }
    }

    #[test_log::test]
    fn the_source_cache_lifetime_honors_expiry() {
        let now = SystemTime::now();
        let local = MediaStreamSource::LocalFilePath {
            path: "/music/track.flac".to_string(),
            format: StreamFormat::unknown_audio(),
            media: moosicbox_music_api::models::MediaRef::track(1, ApiSource::library()),
        };
        assert_eq!(track_source_cache_lifetime(&local, now), None);
        assert_eq!(
            track_source_cache_lifetime(&remote("a", None), now),
            Some(TRACK_SOURCE_CACHE_TTL)
        );
        // Expiring after the TTL: the TTL.
        let later = now + TRACK_SOURCE_CACHE_TTL + TRACK_SOURCE_EXPIRY_MARGIN * 2;
        assert_eq!(
            track_source_cache_lifetime(&remote("a", Some(later)), now),
            Some(TRACK_SOURCE_CACHE_TTL)
        );
        // Expiring sooner: until the margin before it.
        let soon = now + Duration::from_secs(100);
        assert_eq!(
            track_source_cache_lifetime(&remote("a", Some(soon)), now),
            Duration::from_secs(100).checked_sub(TRACK_SOURCE_EXPIRY_MARGIN)
        );
        // Within the margin, or already expired: not cached.
        for expires_at in [
            now + TRACK_SOURCE_EXPIRY_MARGIN,
            now + Duration::from_secs(1),
            now,
            now - Duration::from_secs(60),
        ] {
            assert_eq!(
                track_source_cache_lifetime(&remote("a", Some(expires_at)), now),
                None,
                "{expires_at:?}"
            );
        }
    }

    #[test_log::test]
    fn an_expired_source_is_not_served_from_the_cache() {
        let now = SystemTime::now();
        let key = cache_key(9_000_001);
        store_cached_track_source_at(
            key.clone(),
            &remote("https://signed/1", Some(now + Duration::from_secs(3_600))),
            Instant::now(),
            now,
        );
        assert_eq!(cached_url(&key, now).as_deref(), Some("https://signed/1"));
        // Once the URL has expired (here, the clock moved past it) it's dropped, even if
        // the entry's own lifetime hasn't run out.
        assert_eq!(cached_url(&key, now + Duration::from_secs(3_601)), None);
        assert_eq!(cached_url(&key, now), None, "the expired entry was removed");

        // A source that is about to expire is never stored.
        let key = cache_key(9_000_002);
        store_cached_track_source_at(
            key.clone(),
            &remote("https://signed/2", Some(now + Duration::from_secs(5))),
            Instant::now(),
            now,
        );
        assert_eq!(cached_url(&key, now), None);

        // A source without an expiry is served for the cache's TTL.
        let key = cache_key(9_000_003);
        store_cached_track_source_at(
            key.clone(),
            &remote("https://plain", None),
            Instant::now(),
            now,
        );
        assert_eq!(cached_url(&key, now).as_deref(), Some("https://plain"));
        assert_eq!(
            cached_track_source_at(
                &key,
                Instant::now() + TRACK_SOURCE_CACHE_TTL + Duration::from_secs(1),
                now
            )
            .map(|_| ()),
            None
        );
    }

    #[test_log::test]
    fn the_cache_key_names_the_quality_request() {
        let key = |quality| track_source_cache_key(&ApiSource::library(), &Id::Number(1), quality);
        assert_eq!(key(None).quality, None);
        assert_eq!(
            key(Some(MediaQualityRequest::default())).quality.as_deref(),
            Some("HIGHEST:NONE")
        );
        assert_eq!(
            key(Some(
                MediaQualityRequest::audio_only(AudioQualityTier::Low)
                    .with_video(VideoPreference::MaxHeight(720))
            ))
            .quality
            .as_deref(),
            Some("LOW:MAX_HEIGHT:720")
        );
    }

    #[test_log::test]
    fn test_visualize_empty_buffer() {
        {
            use symphonia::core::audio::AudioBuffer;

            let spec = symphonia::core::audio::AudioSpec::new(
                44100,
                symphonia::core::audio::layouts::CHANNEL_LAYOUT_STEREO,
            );
            let buffer = AudioBuffer::<i16>::new(spec, 0);
            let result = visualize(&buffer);
            assert_eq!(result.len(), 0);
        }
    }

    #[test_log::test]
    fn test_visualize_with_data() {
        {
            use symphonia::core::audio::AudioMut as _;

            let spec = symphonia::core::audio::AudioSpec::new(
                44100,
                symphonia::core::audio::layouts::CHANNEL_LAYOUT_STEREO,
            );
            let mut buffer = AudioBuffer::<i16>::new(spec, 100);
            buffer.render_silence(Some(100));

            // Fill with some test data
            for ch in 0..buffer.spec().channels().count() {
                let chan = buffer.plane_mut(ch).expect("valid audio channel");
                for (i, sample) in chan.iter_mut().enumerate() {
                    #[allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
                    {
                        *sample = (i * 100) as i16;
                    }
                }
            }

            let result = visualize(&buffer);
            assert_eq!(result.len(), 100);
            // First value should be 0 (average of channel samples which are 0)
            assert_eq!(result[0], 0);
        }
    }

    #[test_log::test]
    fn test_visualize_mono_audio() {
        {
            use symphonia::core::audio::AudioMut as _;

            // Test with mono (single channel) audio
            let spec = symphonia::core::audio::AudioSpec::new(
                44100,
                symphonia::core::audio::Channels::from(
                    symphonia::core::audio::Position::FRONT_LEFT,
                ),
            );
            let mut buffer = AudioBuffer::<i16>::new(spec, 50);

            // Render silence first to materialize samples in the buffer
            buffer.render_silence(None);

            // Now modify the samples
            let chan = buffer.plane_mut(0).expect("valid audio channel");
            for (i, sample) in chan.iter_mut().enumerate() {
                #[allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
                {
                    // Values that will produce non-zero visualization after DIV scaling
                    // DIV = 257, so values >= 257 should produce at least 1
                    *sample = ((i + 1) * 300) as i16;
                }
            }

            let result = visualize(&buffer);
            assert_eq!(result.len(), 50);
            // First sample: 300 / DIV = 300 / 257 = 1
            assert_eq!(result[0], 1);
            // Second sample: 600 / DIV = 600 / 257 = 2
            assert_eq!(result[1], 2);
        }
    }

    #[test_log::test]
    fn test_visualize_negative_values() {
        {
            use symphonia::core::audio::AudioMut as _;

            // Test that negative values are correctly converted to positive via abs()
            let spec = symphonia::core::audio::AudioSpec::new(
                44100,
                symphonia::core::audio::layouts::CHANNEL_LAYOUT_STEREO,
            );
            let mut buffer = AudioBuffer::<i16>::new(spec, 10);

            // Render silence first to materialize samples in the buffer
            buffer.render_silence(None);

            // Fill channel 0 with negative values
            let chan0 = buffer.plane_mut(0).expect("valid audio channel");
            for sample in chan0.iter_mut() {
                *sample = -1000; // Negative value
            }

            // Fill channel 1 with same positive values
            let chan1 = buffer.plane_mut(1).expect("valid audio channel");
            for sample in chan1.iter_mut() {
                *sample = 1000; // Positive value
            }

            let result = visualize(&buffer);
            assert_eq!(result.len(), 10);
            // Both channels contribute 1000, after abs() both are 1000
            // 1000 / DIV = 1000 / 257 = 3 per channel
            // Average of 2 channels: (3 + 3) / 2 = 3
            for value in &result {
                assert_eq!(*value, 3);
            }
        }
    }

    #[test_log::test]
    fn test_visualize_asymmetric_channels() {
        {
            use symphonia::core::audio::AudioMut as _;

            // Test averaging with different values per channel
            let spec = symphonia::core::audio::AudioSpec::new(
                44100,
                symphonia::core::audio::layouts::CHANNEL_LAYOUT_STEREO,
            );
            let mut buffer = AudioBuffer::<i16>::new(spec, 5);

            // Render silence first to materialize samples in the buffer
            buffer.render_silence(None);

            // Channel 0: high amplitude
            let chan0 = buffer.plane_mut(0).expect("valid audio channel");
            for sample in chan0.iter_mut() {
                *sample = 2570; // 2570 / DIV = 10
            }

            // Channel 1: low amplitude
            let chan1 = buffer.plane_mut(1).expect("valid audio channel");
            for sample in chan1.iter_mut() {
                *sample = 0;
            }

            let result = visualize(&buffer);
            assert_eq!(result.len(), 5);
            // Channel 0 contributes 10, channel 1 contributes 0
            // Average: (10 + 0) / 2 = 5
            for value in &result {
                assert_eq!(*value, 5);
            }
        }
    }

    #[test_log::test]
    fn test_visualize_maximum_amplitude() {
        {
            use symphonia::core::audio::AudioMut as _;

            // Test with maximum positive amplitude (i16::MAX = 32767)
            // Verifies no overflow when handling maximum sample values
            let spec = symphonia::core::audio::AudioSpec::new(
                44100,
                symphonia::core::audio::layouts::CHANNEL_LAYOUT_STEREO,
            );
            let mut buffer = AudioBuffer::<i16>::new(spec, 5);
            buffer.render_silence(None);

            // Fill both channels with maximum amplitude
            for ch in 0..2 {
                let chan = buffer.plane_mut(ch).expect("valid audio channel");
                for sample in chan.iter_mut() {
                    *sample = i16::MAX; // 32767
                }
            }

            let result = visualize(&buffer);
            assert_eq!(result.len(), 5);
            // i16::MAX (32767) / DIV (257) = 127 per channel
            // Both channels contribute 127, average = (127 + 127) / 2 = 127
            for value in &result {
                assert_eq!(*value, 127);
            }
        }
    }

    #[test_log::test]
    fn test_visualize_minimum_amplitude() {
        {
            use symphonia::core::audio::AudioMut as _;

            // Test with minimum negative amplitude (i16::MIN = -32768)
            // Verifies the clamping behavior for values that would overflow when negated
            let spec = symphonia::core::audio::AudioSpec::new(
                44100,
                symphonia::core::audio::layouts::CHANNEL_LAYOUT_STEREO,
            );
            let mut buffer = AudioBuffer::<i16>::new(spec, 5);
            buffer.render_silence(None);

            // Fill both channels with minimum amplitude
            for ch in 0..2 {
                let chan = buffer.plane_mut(ch).expect("valid audio channel");
                for sample in chan.iter_mut() {
                    *sample = i16::MIN; // -32768
                }
            }

            let result = visualize(&buffer);
            assert_eq!(result.len(), 5);
            // i16::MIN (-32768) -> abs() in i32 = 32768 -> clamped to i16::MAX (32767)
            // 32767 / DIV (257) = 127 per channel
            // Both channels contribute 127, average = (127 + 127) / 2 = 127
            for value in &result {
                assert_eq!(*value, 127);
            }
        }
    }

    /// A track's levels: a slow ramp up and down, so points differ.
    fn ramp(len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| u8::try_from((i * 7 / 13) % 128).unwrap())
            .collect()
    }

    #[test_log::test]
    fn downsampling_a_piece_at_a_time_makes_the_same_points_as_all_at_once() {
        let levels = ramp(10_007);
        #[allow(clippy::cast_precision_loss)]
        let offset = levels.len() as f64 / 333.0;

        let mut whole = Downsampler::new(offset);
        whole.advance(&levels);

        let mut pieces = Downsampler::new(offset);
        for end in (0..levels.len()).step_by(97).chain([levels.len()]) {
            pieces.advance(&levels[..end]);
        }

        assert_eq!(pieces.points, whole.points);
    }

    #[test_log::test]
    fn the_points_of_a_partly_decoded_track_are_the_start_of_the_whole_tracks() {
        let levels = ramp(10_007);
        #[allow(clippy::cast_precision_loss)]
        let offset = levels.len() as f64 / 333.0;

        let mut partial = Downsampler::new(offset);
        partial.advance(&levels[..levels.len() / 3]);

        let mut whole = Downsampler::new(offset);
        whole.advance(&levels);

        assert!(partial.points.len() > 100, "{}", partial.points.len());
        assert_eq!(partial.points, whole.points[..partial.points.len()]);
        // The whole visualization averages the same way, plus its last level.
        let mut expected = whole.points;
        expected.push(levels[levels.len() - 1]);
        expected.truncate(333);
        assert_eq!(
            shape_visualization(&levels, 333),
            stretch_and_smooth(expected)
        );
    }

    #[test_log::test]
    fn a_partly_decoded_track_shows_more_points_as_it_decodes() {
        // 10 seconds at 1 kHz
        let levels = ramp(10_000);
        let mut partial = PartialVisualization::new(333, Some(std::time::Duration::from_secs(10)));

        assert_eq!(partial.update(&Levels::decoded(vec![], 1_000)), None);

        let mut updates = vec![];
        for end in [1_000, 2_500, 2_510, 7_000, 10_000] {
            if let Some(update) = partial.update(&Levels::decoded(levels[..end].to_vec(), 1_000)) {
                updates.push((end, update));
            }
        }

        // A few more levels than last time can make no new point, so no update
        let ends = updates.iter().map(|(end, _)| *end).collect::<Vec<_>>();
        assert_eq!(ends, [1_000, 2_500, 7_000, 10_000]);
        for (end, update) in &updates {
            assert!(!update.done);
            #[allow(clippy::cast_precision_loss)]
            let covered = *end as f64 / 10_000.0;
            assert_eq!(update.progress, Some(covered));
            // One point per 30 levels or so
            let expected = end * 333 / 10_000;
            assert!(
                update.points.len().abs_diff(expected) <= 1,
                "{end}: {} points",
                update.points.len()
            );
        }
        assert!(updates.last().unwrap().1.points.len() <= 333);
    }

    #[test_log::test]
    fn a_track_of_unknown_length_has_no_partial_points() {
        let mut partial = PartialVisualization::new(333, None);
        assert_eq!(partial.update(&Levels::decoded(ramp(5_000), 1_000)), None);
    }
}
