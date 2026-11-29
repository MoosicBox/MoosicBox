//! Server audio streams on the audio pipeline (spec/audio-pipeline Phase 7).
//!
//! A transcode is one pipeline: the source (a local file, or HTTP ranges read through a
//! blocking reader) is demuxed, decoded, converted as the encoder requires, encoded, and
//! handed to the response body through a bounded byte queue. Bytes stream as soon as the
//! first block is encoded and memory stays bounded however long the track is (K1). A
//! requested start time seeks the source before anything is decoded, so the first byte
//! is about one block away whatever the position (Tier 1 of D8). A failure ends the body
//! with the error instead of a silently short body (K23).

use std::time::Duration;

use futures::StreamExt as _;
use moosicbox_audio_decoder::{
    DecodeOptions,
    pipeline::{SymphoniaDecoder, SymphoniaDemuxer},
};
use moosicbox_audio_pipeline::{
    PipelineBuilder, PipelineError, PipelineHandle, PipelineOptions,
    models::{Codec, OutputFormat},
    nodes::{ByteStream, byte_stream},
};
use moosicbox_music_api::models::TrackSource;
use moosicbox_music_models::AudioFormat;
use moosicbox_stream_utils::{
    http_range_source::HttpRangeSource, stalled_monitor::StalledReadMonitor,
};
use symphonia::core::formats::probe::Hint;

use super::track::{BytesStreamItem, TrackBytes};
use crate::files::filename_from_path_str;

/// Bytes buffered between a transcode and its response body.
pub const DEFAULT_BUFFER: u64 = 256 * 1024;

/// How to run a transcode.
#[derive(Debug, Clone, Default)]
pub struct TranscodeOptions {
    /// Start from this position in the track instead of the beginning.
    pub seek: Option<Duration>,
    /// The source's size in bytes, when known (saves a remote source a lookup).
    pub source_size: Option<u64>,
    /// Decoder settings.
    pub decode: DecodeOptions,
    /// Bytes buffered between the encoder and the body; [`DEFAULT_BUFFER`] when `None`.
    pub buffer: Option<u64>,
}

/// The pipeline output format for an [`AudioFormat`]; `None` for
/// [`AudioFormat::Source`] (no transcode).
#[must_use]
pub fn output_format(format: AudioFormat) -> Option<OutputFormat> {
    #[allow(unreachable_patterns)]
    match format {
        #[cfg(feature = "format-aac")]
        AudioFormat::Aac => Some(OutputFormat::new(Codec::Aac)),
        #[cfg(feature = "format-flac")]
        AudioFormat::Flac => Some(OutputFormat::new(Codec::Flac)),
        #[cfg(feature = "format-mp3")]
        AudioFormat::Mp3 => Some(OutputFormat::new(Codec::Mp3)),
        #[cfg(feature = "format-opus")]
        AudioFormat::Opus => Some(OutputFormat::new(Codec::Opus)),
        AudioFormat::Source => None,
        _ => None,
    }
}

/// The file extension a demuxer should expect for `format` (its probe hint).
const fn extension(format: AudioFormat) -> Option<&'static str> {
    #[allow(unreachable_patterns)]
    match format {
        #[cfg(feature = "format-aac")]
        AudioFormat::Aac => Some("m4a"),
        #[cfg(feature = "format-flac")]
        AudioFormat::Flac => Some("flac"),
        #[cfg(feature = "format-mp3")]
        AudioFormat::Mp3 => Some("mp3"),
        #[cfg(feature = "format-opus")]
        AudioFormat::Opus => Some("opus"),
        _ => None,
    }
}

fn hint(source: &TrackSource) -> Hint {
    let mut hint = Hint::new();
    let from_path = match source {
        TrackSource::LocalFilePath { path, .. } => std::path::Path::new(path)
            .extension()
            .and_then(|extension| extension.to_str()),
        TrackSource::RemoteUrl { .. } => None,
    };
    if let Some(extension) = from_path.or_else(|| extension(source.format())) {
        hint.with_extension(extension);
    }
    hint
}

/// Starts the decode half of a pipeline for `source`: demuxer and decoder.
///
/// # Errors
///
/// * If a local file cannot be opened
pub fn decode_pipeline(
    source: &TrackSource,
    options: &TranscodeOptions,
    pipeline: PipelineOptions,
) -> Result<PipelineBuilder, PipelineError> {
    let mut builder = match source {
        TrackSource::LocalFilePath { path, .. } => {
            PipelineBuilder::new(SymphoniaDemuxer::open(path)?)
        }
        TrackSource::RemoteUrl { url, .. } => {
            let mut builder =
                PipelineBuilder::new_async(HttpRangeSource::new(url.clone(), options.source_size));
            let hint = hint(source);
            builder.reader(256 * 1024, move |reader| {
                SymphoniaDemuxer::from_reader(reader, hint)
            });
            builder
        }
    }
    .with_options(pipeline);
    builder.push(SymphoniaDecoder::new(options.decode));
    Ok(builder)
}

/// Transcodes `source` to `format` on the pipeline, streaming the encoded bytes as they
/// are produced. The size is unknown (a chunked response).
///
/// # Errors
///
/// * If `format` is [`AudioFormat::Source`] or its encoder is not in this build
/// * If the source cannot be opened, or `options.seek` is past its end
pub async fn transcode(
    source: &TrackSource,
    format: AudioFormat,
    options: &TranscodeOptions,
) -> Result<TrackBytes, PipelineError> {
    let output = output_format(format).ok_or_else(|| {
        PipelineError::new(
            moosicbox_audio_pipeline::ErrorKind::Unsupported,
            format!("no transcode to {format:?}"),
        )
    })?;
    let mut builder = decode_pipeline(
        source,
        options,
        PipelineOptions {
            start_paused: options.seek.is_some(),
            ..PipelineOptions::default()
        },
    )?;
    builder.push_boxed(moosicbox_audio_encoder::pipeline::encoder(&output)?);
    let (sink, stream) = byte_stream(options.buffer.unwrap_or(DEFAULT_BUFFER));
    let handle = builder.start(sink)?;
    if let Some(seek) = options.seek {
        // Paused, so nothing was decoded before the seek lands.
        handle.seek(seek).await?;
        handle.resume();
    }
    Ok(track_bytes(stream, handle, source, format))
}

/// Wraps a pipeline's byte stream as [`TrackBytes`] of unknown size.
pub(crate) fn track_bytes(
    stream: ByteStream,
    handle: PipelineHandle,
    source: &TrackSource,
    format: AudioFormat,
) -> TrackBytes {
    TrackBytes {
        id: moosicbox_stream_utils::new_byte_writer_id(),
        stream: StalledReadMonitor::new(body(stream.with_handle(handle)).boxed()),
        size: None,
        original_size: None,
        format,
        filename: match source {
            TrackSource::LocalFilePath { path, .. } => filename_from_path_str(path),
            TrackSource::RemoteUrl { .. } => None,
        },
    }
}

/// A pipeline byte stream as a body stream: the bytes, then the error if the run failed.
pub(crate) fn body(stream: ByteStream) -> impl futures::Stream<Item = BytesStreamItem> + Send {
    futures::stream::unfold(stream, |mut stream| async move {
        let item = stream.next().await?;
        Some((item.map_err(std::io::Error::other), stream))
    })
}
