//! The `/media` response, independent of the server that sends it (spec/audio-pipeline
//! Phase 7, spec/media Phase 6).
//!
//! [`serve_media_request`] turns a media request (its query and headers) into a
//! [`TrackHttp`]: status, headers, exact length when known, and a body stream. The HTTP
//! endpoint and the tunnel both send what it returns, so they serve the same bytes the
//! same way:
//!
//! * **Passthrough**: the source's bytes, with exact ranges when the size is known (K3).
//! * **Tier 1, time seek**: a transcode from a start time (`seek`, or the DLNA
//!   `TimeSeekRange.dlna.org` header), streamed with no length (K2).
//! * **Tier 2, range addressable**: a fixed byte layout, so an exact length and real
//!   ranges by restarting the encode at the right frame.
//! * **Tier 3, shared run**: one cached run per track and format, exact once complete.
//!
//! A failed body ends with its error rather than looking like a complete short file (K23).

use std::{pin::Pin, time::Duration};

use bytes::Bytes;
use futures::{Stream, StreamExt as _};
use moosicbox_audio_pipeline::{ErrorKind, PipelineError, models::TranscodeTier};
use moosicbox_media_api::MediaApis;
use moosicbox_media_models::Playable as _;
use moosicbox_music_api::models::{MediaQualityRequest, MediaRef, MediaStreamSource};
use moosicbox_music_models::{ApiSource, AudioFormat, PlaybackQuality};
use thiserror::Error;

use crate::{
    dlna,
    files::{
        filename_from_path_str,
        remote::{SourceRefresher, is_unavailable},
        shared_run::{DEFAULT_WAIT, SharedRuns},
        track::{
            GetTrackBytesError, MediaSourceError, TrackBytes, get_media_source,
            get_or_init_media_size, media_source_refresher, media_source_to_content_type,
            passthrough_bytes,
        },
        track_stream::{self, TranscodeOptions},
    },
    range::{ByteRange, parse_range_header},
};

/// A response body: the bytes, ending with an error if producing them failed.
pub type Body = Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>;

/// A track response, ready for any transport to send.
pub struct TrackHttp {
    /// The HTTP status code.
    pub status: u16,
    /// Response headers (lowercase names).
    pub headers: Vec<(String, String)>,
    /// The exact body length, when known (a `Content-Length`); `None` for chunked.
    pub length: Option<u64>,
    /// The body.
    pub body: Body,
}

impl std::fmt::Debug for TrackHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackHttp")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("length", &self.length)
            .finish_non_exhaustive()
    }
}

impl TrackHttp {
    fn new(status: u16, length: Option<u64>, body: Body) -> Self {
        Self {
            status,
            headers: vec![],
            length,
            body,
        }
    }

    /// A response with no body.
    fn empty(status: u16) -> Self {
        Self::new(status, Some(0), Box::pin(futures::stream::empty()))
    }

    fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.set_header(name, value);
        self
    }

    fn set_header(&mut self, name: &str, value: impl Into<String>) {
        let name = name.to_ascii_lowercase();
        self.headers.retain(|(existing, _)| *existing != name);
        self.headers.push((name, value.into()));
    }

    /// The value of the header `name`, if set.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(existing, _)| *existing == name)
            .map(|(_, value)| value.as_str())
    }

    /// The tier that produced this response, from its `X-MoosicBox-Transcode-Tier`.
    #[must_use]
    pub fn tier(&self) -> Option<TranscodeTier> {
        match self.header(TIER_HEADER)? {
            "passthrough" => Some(TranscodeTier::Passthrough),
            "time-seek" => Some(TranscodeTier::TimeSeek),
            "range-addressable" => Some(TranscodeTier::RangeAddressable),
            "shared-run" => Some(TranscodeTier::SharedRun),
            _ => None,
        }
    }
}

/// The response header naming how a track response was produced (D8).
pub const TIER_HEADER: &str = "x-moosicbox-transcode-tier";
/// The response header naming the item's origin source (`Library`, `Tidal`, `Qobuz`, ...).
pub const SOURCE_ORIGIN_HEADER: &str = "x-moosicbox-source-origin";
/// The response header naming the track's original audio format before any server transcode.
pub const SOURCE_FORMAT_HEADER: &str = "x-moosicbox-source-format";
/// The response header naming the wire audio format served in the response body.
pub const SERVED_FORMAT_HEADER: &str = "x-moosicbox-served-format";

const fn tier_name(tier: TranscodeTier) -> &'static str {
    match tier {
        TranscodeTier::Passthrough => "passthrough",
        TranscodeTier::TimeSeek => "time-seek",
        TranscodeTier::RangeAddressable => "range-addressable",
        TranscodeTier::SharedRun => "shared-run",
    }
}

/// Why a media request could not be served.
#[derive(Debug, Error)]
pub enum MediaRequestError {
    /// The request is malformed.
    #[error("{0}")]
    BadRequest(String),
    /// The item was not found.
    #[error("Not found")]
    NotFound,
    /// The item's source could not be resolved.
    #[error(transparent)]
    Source(#[from] MediaSourceError),
    /// The item's bytes could not be produced.
    #[error(transparent)]
    Bytes(#[from] GetTrackBytesError),
}

impl MediaRequestError {
    /// The HTTP status for this error.
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            Self::Source(error) if error.is_invalid_source() => 400,
            Self::BadRequest(_) | Self::Bytes(GetTrackBytesError::UnsupportedFormat) => 400,
            Self::NotFound | Self::Bytes(GetTrackBytesError::NotFound) => 404,
            // Its source doesn't have it to play: other items may play
            Self::Source(error) if error.is_unavailable() => 404,
            Self::Bytes(GetTrackBytesError::IO(error)) if is_unavailable(error) => 404,
            Self::Bytes(GetTrackBytesError::Pipeline(error)) if is_unavailable(error) => 404,
            Self::Bytes(GetTrackBytesError::RangeNotSatisfiable(_)) => 416,
            Self::Bytes(GetTrackBytesError::Pipeline(error)) => match error.kind {
                ErrorKind::Unsupported => 400,
                // A start position past the end of the track.
                ErrorKind::Seek => 416,
                // The item's file is corrupt: nothing is wrong with the server.
                ErrorKind::Decode => 422,
                _ => 500,
            },
            Self::Source(_) | Self::Bytes(_) => 500,
        }
    }
}

/// A media request: what was asked for, and its request headers.
pub struct MediaRequest<'a> {
    /// The item: its kind, id, and the source that has it.
    pub media: MediaRef,
    /// The quality to resolve the source at (the best audio, no video, when `None`).
    pub quality: Option<MediaQualityRequest>,
    /// The format to serve (the source's own when `None`).
    pub format: Option<AudioFormat>,
    /// The bitrate to encode `format` at, in kbps (lossy formats only).
    pub bitrate: Option<u32>,
    /// The compression level to encode `format` at (FLAC only, 0 to 8).
    pub compression_level: Option<u8>,
    /// Start this many seconds into the item.
    pub seek: Option<f64>,
    /// Looks up a request header by (case-insensitive) name.
    pub header: &'a (dyn Fn(&str) -> Option<String> + Send + Sync),
}

/// Serves a media request.
///
/// It resolves the item's source (see [`get_media_source`]), reads the `Range`, DLNA time
/// seek, and DLNA feature headers, and produces the response. A remote source's URL is
/// resolved again when it's expiring or the upstream refuses it, before or while it's
/// read.
///
/// # Errors
///
/// * If the request is malformed, the item is not found, or its bytes cannot be produced
pub async fn serve_media_request(
    media_apis: &MediaApis,
    request: MediaRequest<'_>,
) -> Result<TrackHttp, MediaRequestError> {
    // Settings that don't fit the format are refused before the track is looked up.
    let mut quality = PlaybackQuality::new(request.format.unwrap_or_default())
        .with_bitrate(request.bitrate)
        .with_compression_level(request.compression_level);
    quality
        .validate()
        .map_err(|error| MediaRequestError::BadRequest(error.to_string()))?;
    let media = &request.media;
    let source = get_media_source(media_apis, media, request.quality).await?;
    log::debug!(
        "media media={media} quality={:?} source={source:?}",
        request.quality
    );
    let refresh = media_source_refresher(media_apis.clone(), media.clone(), request.quality);

    // A DLNA renderer seeks by time with a header; it means the same as `seek`.
    let dlna_seek = (request.header)(dlna::TIME_SEEK_RANGE)
        .map(|value| {
            dlna::parse_time_seek_range(&value)
                .map_err(|error| MediaRequestError::BadRequest(error.to_string()))
        })
        .transpose()?;
    let seek = match (request.seek, dlna_seek) {
        (Some(seconds), _) => Some(
            Duration::try_from_secs_f64(seconds)
                .map_err(|_| MediaRequestError::BadRequest(format!("Invalid seek: {seconds}")))?,
        ),
        (None, Some(range)) => Some(range.start),
        (None, None) => None,
    }
    .filter(|seek| !seek.is_zero());

    // A start time on a passthrough request is a transcode to the source's own format
    // that starts there.
    if seek.is_some() && quality.format == AudioFormat::Source {
        quality.format = source
            .format()
            .nearest_audio_format()
            .unwrap_or(AudioFormat::Source);
    }
    let format = quality.format;

    let range = (request.header)("range").and_then(|value| match parse_range_header(&value) {
        // Several ranges: the first is served (no multipart responses).
        Ok(ranges) => ranges.first().copied(),
        Err(error) => {
            // An invalid Range header is ignored, as RFC 9110 requires.
            log::debug!("Ignoring invalid range {value:?}: {error:?}");
            None
        }
    });

    let size = if seek.is_none() && is_passthrough(&source, quality) {
        // Not every source can say how big its stream is (a signed URL's size is its
        // upstream's to tell): then it's streamed without a length
        match get_or_init_media_size(media_apis, &source, quality).await {
            Ok(size) => Some(size),
            Err(error) => {
                log::debug!("media size unknown: {error:?}");
                None
            }
        }
    } else {
        None
    };

    let mut response = serve(&source, quality, seek, range, size, Some(refresh)).await?;

    // DLNA and signal-path provenance headers.
    if (200..300).contains(&response.status) {
        set_provenance_headers(&mut response, &media.api_source(), &source, format);
        if (request.header)(dlna::TRANSFER_MODE).is_some() {
            response.set_header(dlna::TRANSFER_MODE, "Streaming");
        }
        if (request.header)(dlna::GET_CONTENT_FEATURES).is_some() {
            #[allow(unreachable_patterns)]
            let profile = match format {
                #[cfg(feature = "format-mp3")]
                AudioFormat::Mp3 => Some("MP3"),
                _ => None,
            };
            let tier = response.tier().unwrap_or(TranscodeTier::TimeSeek);
            response.set_header(
                dlna::CONTENT_FEATURES,
                dlna::content_features(tier, profile),
            );
        }
        if let Some(range) = dlna_seek {
            let duration = media_apis
                .item(media)
                .await
                .ok()
                .flatten()
                .and_then(|item| Duration::try_from_secs_f64(item.duration()).ok());
            response.set_header(
                dlna::TIME_SEEK_RANGE,
                dlna::time_seek_range_response(range.start, duration),
            );
        }
    }
    Ok(response)
}

fn set_provenance_headers(
    response: &mut TrackHttp,
    api_source: &ApiSource,
    source: &MediaStreamSource,
    format: AudioFormat,
) {
    response.set_header(SOURCE_ORIGIN_HEADER, api_source.to_string());
    let source_format = source.format().label();
    let served = if format == AudioFormat::Source {
        source_format.clone()
    } else {
        format.to_string()
    };
    response.set_header(SOURCE_FORMAT_HEADER, source_format);
    response.set_header(SERVED_FORMAT_HEADER, served);
}

fn is_passthrough(source: &MediaStreamSource, quality: PlaybackQuality) -> bool {
    // A segmented source's bytes are several resources, not one to pass on
    !matches!(source, MediaStreamSource::Segmented { .. })
        && source.format().passes_through(&quality)
}

/// A compiled-in transcode format to fall back to when a track must go through
/// the pipeline (for example, a server-side `seek` or a segmented source) and
/// the caller asked for [`AudioFormat::Source`] on a source whose own format
/// has no encoder in this build.
fn fallback_transcode_format() -> Option<AudioFormat> {
    let candidates: &[AudioFormat] = &[
        #[cfg(feature = "format-flac")]
        AudioFormat::Flac,
        #[cfg(feature = "format-mp3")]
        AudioFormat::Mp3,
        #[cfg(feature = "format-opus")]
        AudioFormat::Opus,
        #[cfg(feature = "format-aac")]
        AudioFormat::Aac,
    ];
    candidates
        .iter()
        .copied()
        .find(|&candidate| track_stream::output_format(candidate).is_some())
}

/// The format to produce `source` in, when it's served in `format`: for a
/// segmented source or a server-side time seek asked for as
/// [`AudioFormat::Source`], resolve to the source's own format when an encoder
/// is available, or fall back to an available compiled-in encoder.
fn served_format(
    source: &MediaStreamSource,
    format: AudioFormat,
    seek: Option<Duration>,
) -> AudioFormat {
    if format == AudioFormat::Source
        && (matches!(source, MediaStreamSource::Segmented { .. }) || seek.is_some())
    {
        let native = source.format().nearest_audio_format();
        native
            .filter(|&native| track_stream::output_format(native).is_some())
            .or_else(fallback_transcode_format)
            .or(native)
            .unwrap_or(AudioFormat::Source)
    } else {
        format
    }
}

/// The response for `source` in `format` (D8): the source's bytes with exact ranges when
/// `size` is known, or a transcode (Tier 1 from `seek`, otherwise Tier 2 or 3).
///
/// `format` is an [`AudioFormat`], or a [`PlaybackQuality`] that also carries the bitrate
/// or compression level to encode at; a bitrate always encodes, even a source already in
/// that format.
///
/// # Errors
///
/// * If the source cannot be read or transcoded, or `seek` is past its end
/// * If the encoder rejects the bitrate or compression level
/// * [`GetTrackBytesError::NotFound`] if the source is a file that isn't there
pub async fn serve_track(
    source: &MediaStreamSource,
    format: impl Into<PlaybackQuality>,
    seek: Option<Duration>,
    range: Option<ByteRange>,
    size: Option<u64>,
) -> Result<TrackHttp, GetTrackBytesError> {
    serve(source, format.into(), seek, range, size, None).await
}

/// [`serve_track`], renewing a remote source's URL through `refresh` when it's expiring
/// or refused.
async fn serve(
    source: &MediaStreamSource,
    format: PlaybackQuality,
    seek: Option<Duration>,
    range: Option<ByteRange>,
    size: Option<u64>,
    refresh: Option<SourceRefresher>,
) -> Result<TrackHttp, GetTrackBytesError> {
    let filename = match source {
        MediaStreamSource::LocalFilePath { path, .. } => {
            // A shared run would fail only once the response has started
            if let Err(error) = tokio::fs::metadata(path).await
                && error.kind() == std::io::ErrorKind::NotFound
            {
                return Err(GetTrackBytesError::NotFound);
            }
            filename_from_path_str(path)
        }
        MediaStreamSource::RemoteUrl { .. } | MediaStreamSource::Segmented { .. } => None,
    };
    let mut quality = format;
    quality.format = served_format(source, quality.format, seek);
    let format = quality.format;
    let mut response = if seek.is_none() && is_passthrough(source, quality) {
        let mut response = passthrough(source, format, range, size, refresh).await?;
        if response.status < 300
            && let Some(content_type) = media_source_to_content_type(source)
        {
            response.set_header("content-type", content_type);
        }
        response
    } else {
        let mut response = if seek.is_some() {
            time_seek(source, quality, seek, refresh).await?
        } else if let Some(profile) = track_stream::range_profile(source, quality).await {
            range_addressable(source, format, &profile, range).await?
        } else {
            shared_run(source, quality, range, refresh).await?
        };
        // The type of the bytes produced (an AAC transcode is ADTS, Opus is Ogg).
        if response.status < 300
            && let Some(output) = track_stream::output_format(format)
        {
            response.set_header("content-type", output.mime_type());
        }
        response
    };
    if response.status < 300 {
        response.set_header("content-encoding", "identity");
        response.set_header(
            "content-disposition",
            format!(
                "inline{}",
                filename.map_or_else(String::new, |name| format!("; filename=\"{name}\""))
            ),
        );
    }
    Ok(response)
}

/// The source's bytes, with exact ranges when the size is known.
async fn passthrough(
    source: &MediaStreamSource,
    format: AudioFormat,
    range: Option<ByteRange>,
    size: Option<u64>,
    refresh: Option<SourceRefresher>,
) -> Result<TrackHttp, GetTrackBytesError> {
    let selected = match (range, size) {
        (Some(range), Some(size)) => match range.resolve(size) {
            Some(selected) => Some(selected),
            None => return Ok(not_satisfiable(size)),
        },
        _ => None,
    };
    let bytes = passthrough_bytes(
        source.clone(),
        format,
        size,
        selected.map(|range| range.start),
        selected.map(|range| range.end),
        refresh,
    )
    .await?;
    let tier = tier_name(TranscodeTier::Passthrough);
    let Some(size) = size else {
        log::debug!("track: passthrough of unknown size");
        return Ok(TrackHttp::new(200, None, body(bytes)).with_header(TIER_HEADER, tier));
    };
    let mut response = TrackHttp::new(
        if selected.is_some() { 206 } else { 200 },
        Some(selected.map_or(size, |selected| selected.len())),
        body(bytes),
    );
    if let Some(selected) = selected {
        response.set_header("content-range", selected.content_range(size));
    }
    log::debug!("track: passthrough {selected:?} of {size} bytes");
    Ok(response
        .with_header("accept-ranges", "bytes")
        .with_header(TIER_HEADER, tier))
}

/// Tier 1: a transcode streamed as it encodes, from `seek`. Its length is unknown, so a
/// Range header is ignored (a 200 with the whole body is a valid answer to one) and byte
/// ranges are not advertised.
async fn time_seek(
    source: &MediaStreamSource,
    quality: PlaybackQuality,
    seek: Option<Duration>,
    refresh: Option<SourceRefresher>,
) -> Result<TrackHttp, GetTrackBytesError> {
    let options = TranscodeOptions {
        seek,
        refresh,
        ..TranscodeOptions::default()
    };
    let bytes = track_stream::transcode(source, quality, &options).await?;
    log::debug!("track: streaming a transcode to {quality:?} from {seek:?}");
    Ok(TrackHttp::new(200, None, body(bytes))
        .with_header("accept-ranges", "none")
        .with_header(TIER_HEADER, tier_name(TranscodeTier::TimeSeek)))
}

/// Tier 2: the exact length, and `range` (if any) served by restarting the encode at the
/// frame that holds its first byte.
async fn range_addressable(
    source: &MediaStreamSource,
    format: AudioFormat,
    profile: &moosicbox_audio_encoder::pipeline::range::RangeProfile,
    range: Option<ByteRange>,
) -> Result<TrackHttp, GetTrackBytesError> {
    let len = profile.len();
    let selected = match range.map(|range| range.resolve(len)) {
        Some(Some(selected)) => Some(selected),
        Some(None) => return Ok(not_satisfiable(len)),
        None => None,
    };
    let bytes = track_stream::range_encode(
        source,
        format,
        profile,
        selected.map_or(0, |selected| selected.start),
        &TranscodeOptions::default(),
    )
    .await?;
    let length = selected.map_or(len, |selected| selected.len());
    log::debug!("track: range-addressable transcode to {format}, {selected:?} of {len} bytes");
    let mut response = TrackHttp::new(
        if selected.is_some() { 206 } else { 200 },
        Some(length),
        Box::pin(limit(body(bytes), length)),
    );
    if let Some(selected) = selected {
        response.set_header("content-range", selected.content_range(len));
    }
    Ok(response
        .with_header("accept-ranges", "bytes")
        .with_header(TIER_HEADER, tier_name(TranscodeTier::RangeAddressable)))
}

/// Tier 3: served from the track's shared run.
async fn shared_run(
    source: &MediaStreamSource,
    quality: PlaybackQuality,
    range: Option<ByteRange>,
    refresh: Option<SourceRefresher>,
) -> Result<TrackHttp, GetTrackBytesError> {
    let run = SharedRuns::global().get_or_start_with(source, quality, refresh);
    let mut progress = run.progress();
    // A range waits until its first byte exists (a suffix range, until the length does).
    if let Some(range) = range {
        let first = match range {
            ByteRange::FromTo { first, .. } | ByteRange::From { first } => first,
            ByteRange::Suffix { .. } => u64::MAX,
        };
        if progress.outcome.is_none() && progress.produced <= first {
            progress = run.wait_for(first, DEFAULT_WAIT).await;
        }
    }
    if let Some(Err(error)) = &progress.outcome {
        return Err(match source {
            // Its file can't be decoded
            MediaStreamSource::LocalFilePath { .. } => {
                PipelineError::new(ErrorKind::Decode, error.message.clone()).into()
            }
            _ if error.unavailable => GetTrackBytesError::NotFound,
            _ => std::io::Error::other(error.clone()).into(),
        });
    }
    let tier = tier_name(TranscodeTier::SharedRun);

    let response = if let Some(len) = progress.complete_len() {
        // Complete: served like a file.
        let selected = match range.map(|range| range.resolve(len)) {
            Some(Some(selected)) => Some(selected),
            Some(None) => return Ok(not_satisfiable(len)),
            None => None,
        };
        let (start, end) = selected.map_or((0, len), |selected| (selected.start, selected.end));
        let response = TrackHttp::new(
            if selected.is_some() { 206 } else { 200 },
            Some(end - start),
            Box::pin(run.read(start, Some(end))),
        );
        match selected {
            Some(selected) => response.with_header("content-range", selected.content_range(len)),
            None => response,
        }
    } else if let Some(range) = range {
        // In progress: the requested bytes that exist, with the total still unknown.
        let (first, last) = match range {
            ByteRange::FromTo { first, last } => (first, Some(last)),
            ByteRange::From { first } => (first, None),
            ByteRange::Suffix { .. } => (u64::MAX, None),
        };
        if first >= progress.produced {
            return Ok(TrackHttp::empty(503).with_header("retry-after", "5"));
        }
        let end = last.map_or(progress.produced, |last| {
            last.saturating_add(1).min(progress.produced)
        });
        log::debug!("track: shared run of {quality:?}, bytes {first}..{end} of an unfinished run");
        TrackHttp::new(206, Some(end - first), Box::pin(run.read(first, Some(end))))
            .with_header("content-range", format!("bytes {first}-{}/*", end - 1))
    } else {
        // The whole run, following the producer.
        TrackHttp::new(200, None, Box::pin(run.read(0, None)))
    };
    Ok(response
        .with_header("accept-ranges", "bytes")
        .with_header(TIER_HEADER, tier))
}

/// A 416 naming the representation's length.
fn not_satisfiable(len: u64) -> TrackHttp {
    TrackHttp::empty(416).with_header("content-range", format!("bytes */{len}"))
}

/// A track's bytes as a response body. A failure (including a stall) ends the body with
/// the error, so the client sees a broken transfer rather than a short file (K23).
pub(crate) fn body(bytes: TrackBytes) -> Body {
    Box::pin(bytes.stream.map(|item| {
        let item = item.and_then(|chunk| chunk);
        if let Err(error) = &item {
            log::error!("Track body failed: {error}");
        }
        item
    }))
}

/// Ends `stream` after `len` bytes (dropping the rest, which stops its producer).
fn limit(
    stream: impl Stream<Item = Result<Bytes, std::io::Error>> + Send,
    len: u64,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send {
    stream.scan(len, |remaining, item| {
        let item = match item {
            Ok(_) if *remaining == 0 => None,
            Ok(mut chunk) => {
                let take =
                    usize::try_from(*remaining).map_or(chunk.len(), |left| left.min(chunk.len()));
                chunk.truncate(take);
                *remaining -= take as u64;
                Some(Ok(chunk))
            }
            Err(error) => Some(Err(error)),
        };
        futures::future::ready(item)
    })
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "format-mp3")]
    use std::io::{Read as _, Write as _};

    use moosicbox_music_api::{
        Error as MusicError,
        models::{MediaOrigin, MediaRef, StreamFormat},
    };
    use moosicbox_video_api::Error as VideoError;

    use crate::files::remote::UnexpectedStatus;

    use super::*;

    fn track_bytes(
        stream: impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
        timeout: Option<std::time::Duration>,
    ) -> TrackBytes {
        let stream: crate::files::track::BytesStream = Box::pin(stream);
        let mut monitor = moosicbox_stream_utils::stalled_monitor::StalledReadMonitor::new(stream);
        if let Some(timeout) = timeout {
            monitor = monitor.with_timeout(timeout);
        }
        TrackBytes {
            id: 0,
            stream: monitor,
            size: None,
            original_size: None,
            format: AudioFormat::Source,
            filename: None,
        }
    }

    /// K23: a stalled source ends the body with an error (the client sees a failed
    /// transfer), not a silently short body.
    #[test_log::test(switchy_async::test(real_time))]
    async fn a_stalled_track_fails_its_body() {
        let stream = futures::stream::iter([Ok(Bytes::from_static(b"head"))])
            .chain(futures::stream::pending());
        let mut body = body(track_bytes(
            stream,
            Some(std::time::Duration::from_millis(50)),
        ));
        assert_eq!(
            body.next().await.unwrap().unwrap(),
            Bytes::from_static(b"head")
        );
        let stalled = switchy_async::time::timeout(std::time::Duration::from_secs(5), body.next())
            .await
            .expect("the stall was not detected");
        assert!(matches!(stalled, Some(Err(_))), "{stalled:?}");
    }

    /// An item its source won't play is the client's to skip; a source that fails isn't.
    #[test_log::test]
    fn an_unavailable_item_is_not_the_servers_failure() {
        let video = |error: VideoError| MediaSourceError::MediaApi(error.into());
        let answered = |status| {
            let source = "no".into();
            MediaSourceError::MediaApi(MusicError::HttpStatus { status, source }.into())
        };
        for (error, status) in [
            (video(VideoError::Unavailable("private".into())), 404),
            (video(VideoError::Other("rate limited".into())), 500),
            (video(VideoError::Unauthorized), 500),
            (answered(403), 404),
            (answered(404), 404),
            (answered(401), 500),
            (answered(429), 500),
            (answered(503), 500),
        ] {
            let message = error.to_string();
            // Also when its URL is resolved again
            let is_same = is_unavailable(&std::io::Error::other(error));
            assert_eq!(is_same, status == 404, "{message}");
        }
        for (error, status) in [(answered(404), 404), (answered(503), 500)] {
            assert_eq!(MediaRequestError::from(error).status(), status);
        }
        for (answer, status) in [(404, 404), (403, 500), (503, 500)] {
            let error = std::io::Error::other(UnexpectedStatus {
                url: "http://upstream/track".into(),
                start: 0,
                status: answer,
            });
            let error = MediaRequestError::from(GetTrackBytesError::from(error));
            assert_eq!(error.status(), status, "{answer}");
        }
    }

    /// A remote item that turns out to be gone while its shared run reads it is the client's
    /// to skip, as when it is read directly. A server that fails isn't.
    #[cfg(feature = "format-mp3")]
    #[test_log::test(switchy_async::test(real_time))]
    async fn an_item_gone_during_its_shared_run_is_not_the_servers_failure() {
        let request = |(id, answer, status): (u64, u16, u16)| async move {
            let upstream = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/track", upstream.local_addr().unwrap());
            std::thread::spawn(move || {
                for mut socket in upstream.incoming().map_while(Result::ok) {
                    let mut request = vec![];
                    let mut byte = [0];
                    while !request.ends_with(b"\r\n\r\n") && socket.read_exact(&mut byte).is_ok() {
                        request.push(byte[0]);
                    }
                    let _ = write!(
                        socket,
                        "HTTP/1.1 {answer} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                }
            });
            let source = MediaStreamSource::RemoteUrl {
                url,
                format: StreamFormat::from_audio_format(AudioFormat::Flac).unwrap(),
                media: MediaRef::track(id, ApiSource::library()),
                headers: None,
                expires_at: None,
            };
            // The first byte is waited for, so the run has failed before the answer
            let range = Some(ByteRange::From { first: 0 });
            let error = serve_track(&source, AudioFormat::Mp3, None, range, None)
                .await
                .err()
                .unwrap();
            let error = MediaRequestError::from(error);
            assert_eq!(error.status(), status, "{answer}: {error}");
        };
        let answers = [(1, 404, 404), (2, 410, 404), (3, 503, 500)];
        futures::future::join_all(answers.map(request)).await;
    }

    /// A file that is gone or damaged is the client's to skip, not the server's failure.
    #[test_log::test(switchy_async::test(real_fs, real_time))]
    async fn a_missing_or_damaged_file_is_not_the_servers_failure() {
        let damaged = std::env::temp_dir().join(format!("damaged_{}.flac", std::process::id()));
        std::fs::write(&damaged, vec![0x5a; 10_000]).unwrap();
        let later = Some(ByteRange::From { first: 1_000 });
        for (path, format, range, size, status) in [
            ("/nowhere/gone.flac", AudioFormat::Source, None, None, 404),
            (
                "/nowhere/gone.flac",
                AudioFormat::Source,
                None,
                Some(1),
                404,
            ),
            #[cfg(feature = "format-mp3")]
            ("/nowhere/gone.flac", AudioFormat::Mp3, None, None, 404),
            #[cfg(feature = "format-mp3")]
            (
                damaged.to_str().unwrap(),
                AudioFormat::Mp3,
                later,
                None,
                422,
            ),
        ] {
            let source = MediaStreamSource::LocalFilePath {
                path: path.to_string(),
                format: StreamFormat::from_audio_format(AudioFormat::Flac).unwrap(),
                media: MediaRef::track(1, ApiSource::library()),
            };
            let error = serve_track(&source, format, None, range, size)
                .await
                .err()
                .unwrap();
            let error = MediaRequestError::from(error);
            assert_eq!(
                error.status(),
                status,
                "{path} {format:?} {size:?}: {error}"
            );
        }
        std::fs::remove_file(damaged).unwrap();
    }

    /// K23: an error from the source mid stream reaches the body.
    #[test_log::test(switchy_async::test)]
    async fn a_failing_track_fails_its_body() {
        let stream = futures::stream::iter([
            Ok(Bytes::from_static(b"head")),
            Err(std::io::Error::other("decode failed")),
        ]);
        let items: Vec<_> = body(track_bytes(stream, None)).collect().await;
        assert_eq!(items.len(), 2);
        assert!(
            matches!(&items[1], Err(error) if error.to_string().contains("decode failed")),
            "{items:?}"
        );
    }

    #[cfg(feature = "format-mp3")]
    #[test]
    fn served_format_resolves_source_format_for_time_seek() {
        let mp3_local = MediaStreamSource::LocalFilePath {
            format: StreamFormat::from_audio_format(AudioFormat::Mp3)
                .unwrap_or_else(StreamFormat::unknown_audio),
            path: "/tmp/track.mp3".to_string(),
            media: MediaRef::track(0, moosicbox_music_models::TrackApiSource::Local),
        };
        let unknown_remote = MediaStreamSource::RemoteUrl {
            format: StreamFormat::unknown_audio(),
            url: "https://example.com/track".to_string(),
            media: MediaRef::track(0, moosicbox_music_models::TrackApiSource::Local),
            headers: None,
            expires_at: None,
        };

        // Without seek, non-segmented Source stays passthrough.
        assert_eq!(
            served_format(&mp3_local, AudioFormat::Source, None),
            AudioFormat::Source
        );

        // With seek, Source resolves to a concrete encodable format (never Source
        // when any encoder is compiled in).
        let seek = Some(Duration::from_secs(18));
        let resolved_mp3 = served_format(&mp3_local, AudioFormat::Source, seek);
        let resolved_unknown = served_format(&unknown_remote, AudioFormat::Source, seek);
        if fallback_transcode_format().is_some() {
            assert_ne!(resolved_mp3, AudioFormat::Source);
            assert_ne!(resolved_unknown, AudioFormat::Source);
            assert!(track_stream::output_format(resolved_mp3).is_some());
            assert!(track_stream::output_format(resolved_unknown).is_some());
        }
    }

    /// Opus in `WebM` is not an Ogg Opus file: it never passes through as `OPUS`, and
    /// served in its own format it is transcoded to Ogg Opus.
    #[cfg(all(feature = "format-opus", feature = "encoder-opus"))]
    #[test]
    fn opus_in_webm_is_served_as_ogg_opus() {
        use moosicbox_music_api::models::{AudioCodec, ContainerFormat};

        let webm = MediaStreamSource::RemoteUrl {
            format: StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus),
            url: "https://example.com/video".to_string(),
            media: MediaRef::video("abc", MediaOrigin::Local),
            headers: None,
            expires_at: None,
        };
        assert!(is_passthrough(
            &webm,
            PlaybackQuality::new(AudioFormat::Source)
        ));
        assert!(!is_passthrough(
            &webm,
            PlaybackQuality::new(AudioFormat::Opus)
        ));
        assert_eq!(
            served_format(&webm, AudioFormat::Source, Some(Duration::from_secs(1))),
            AudioFormat::Opus
        );
    }

    #[test]
    fn provenance_headers_label_the_source_and_served_formats() {
        use moosicbox_music_api::models::{AudioCodec, ContainerFormat};

        let vorbis = MediaStreamSource::LocalFilePath {
            format: StreamFormat::audio(ContainerFormat::Ogg, AudioCodec::Vorbis),
            path: "/tmp/track.ogg".to_string(),
            media: MediaRef::track(1, MediaOrigin::Local),
        };
        let mut response = TrackHttp::empty(200);
        set_provenance_headers(
            &mut response,
            &ApiSource::library(),
            &vorbis,
            AudioFormat::Source,
        );
        assert_eq!(response.header(SOURCE_FORMAT_HEADER), Some("VORBIS"));
        assert_eq!(response.header(SERVED_FORMAT_HEADER), Some("VORBIS"));
        let unknown = MediaStreamSource::LocalFilePath {
            format: StreamFormat::unknown_audio(),
            path: "/tmp/track".to_string(),
            media: MediaRef::track(1, MediaOrigin::Local),
        };
        let mut response = TrackHttp::empty(200);
        set_provenance_headers(
            &mut response,
            &ApiSource::library(),
            &unknown,
            AudioFormat::Source,
        );
        assert_eq!(response.header(SOURCE_FORMAT_HEADER), Some("SOURCE"));
        assert_eq!(response.header(SERVED_FORMAT_HEADER), Some("SOURCE"));
    }

    #[cfg(feature = "format-flac")]
    #[test_log::test(switchy_async::test)]
    async fn settings_that_do_not_fit_the_format_are_a_bad_request() {
        let header = |_: &str| None;
        for (bitrate, compression_level, message) in [
            (Some(320), None, "FLAC has no bitrate setting"),
            (None, Some(9), "the compression level must be 0 to 8, not 9"),
        ] {
            let result = serve_media_request(
                &MediaApis::new(),
                MediaRequest {
                    media: MediaRef::track(1, ApiSource::library()),
                    quality: None,
                    format: Some(AudioFormat::Flac),
                    bitrate,
                    compression_level,
                    seek: None,
                    header: &header,
                },
            )
            .await;
            assert!(
                matches!(&result, Err(MediaRequestError::BadRequest(error)) if error == message),
                "{:?}",
                result.err()
            );
        }
    }

    fn assert_send<T: Send>(_: &T) {}

    /// The tunnel spawns media requests on a multi-threaded runtime: they must be `Send`.
    #[allow(dead_code)]
    fn serving_is_send(media_apis: &MediaApis, source: &MediaStreamSource) {
        let header = |_: &str| None;
        assert_send(&serve_track(source, AudioFormat::Source, None, None, None));
        assert_send(&serve_media_request(
            media_apis,
            MediaRequest {
                media: MediaRef::track(1, ApiSource::library()),
                quality: None,
                format: None,
                bitrate: None,
                compression_level: None,
                seek: None,
                header: &header,
            },
        ));
    }
}
