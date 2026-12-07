//! Server audio streams on the audio pipeline (spec/audio-pipeline Phase 7).
//!
//! A transcode is one pipeline: the source (a local file, or HTTP ranges read through a
//! blocking reader) is demuxed, decoded, converted as the encoder requires, encoded, and
//! handed to the response body through a bounded byte queue. Bytes stream as soon as the
//! first block is encoded and memory stays bounded however long the track is (K1). A
//! requested start time seeks the source before anything is decoded, so the first byte
//! is about one block away whatever the position (Tier 1 of D8). Formats with a fixed
//! byte layout are range addressable: their exact length is known before encoding, and a
//! range restarts the encode at the frame holding its first byte (Tier 2). A failure ends
//! the body with the error instead of a silently short body (K23).

use std::{
    num::NonZeroU32,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use futures::StreamExt as _;
use moosicbox_audio_decoder::{
    DecodeOptions,
    pipeline::{SymphoniaDecoder, SymphoniaDemuxer},
};
use moosicbox_audio_encoder::pipeline::range::RangeProfile;
use moosicbox_audio_pipeline::{
    ErrorKind, PipelineBuilder, PipelineError, PipelineHandle, PipelineOptions,
    models::{Codec, MediaPos, OutputFormat, RateControl},
    nodes::{ByteStream, byte_stream},
};
use moosicbox_music_api::models::MediaStreamSource;
use moosicbox_music_models::{AudioFormat, PlaybackQuality};
use moosicbox_stream_utils::{
    http_range_source::{HeaderHttpFetcher, HttpRangeSource},
    segmented_http_source::SegmentedHttpSource,
    stalled_monitor::StalledReadMonitor,
};
use symphonia::core::formats::probe::Hint;

use super::{
    remote::{RefreshingFetcher, RemoteLocation},
    track::{BytesStreamItem, TrackBytes},
};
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
    /// Resolves a remote source again when its URL expires or is refused mid read.
    pub refresh: Option<super::remote::SourceRefresher>,
}

/// The pipeline output format for a format and its encoder settings (an [`AudioFormat`]
/// alone, or a [`PlaybackQuality`] with a bitrate or compression level); `None` for
/// [`AudioFormat::Source`] (no transcode).
///
/// A bitrate (kbps) is a constant bitrate for the encoder; a compression level is FLAC's.
#[must_use]
pub fn output_format(quality: impl Into<PlaybackQuality>) -> Option<OutputFormat> {
    let quality = quality.into();
    let mut output = codec_output_format(quality.format)?;
    output.params.rate_control = quality.bitrate.map(|kbps| RateControl::ConstantBitrate {
        bits_per_second: kbps.saturating_mul(1_000),
    });
    output.params.compression_level = quality.compression_level;
    Some(output)
}

// Only const when no output format is compiled in.
#[allow(clippy::missing_const_for_fn)]
fn codec_output_format(format: AudioFormat) -> Option<OutputFormat> {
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

/// The probe hint for `source`: the extension and MIME type of its container, so Opus in
/// `WebM` probes as `WebM` and AAC in MP4 as MP4. A source whose container isn't known
/// falls back to its file's extension, or its segments' container.
fn hint(source: &MediaStreamSource) -> Hint {
    let mut hint = Hint::new();
    let format = source.format();
    let fallback = match source {
        MediaStreamSource::LocalFilePath { path, .. } => std::path::Path::new(path)
            .extension()
            .and_then(|extension| extension.to_str()),
        MediaStreamSource::RemoteUrl { .. } => None,
        MediaStreamSource::Segmented { stream, .. } => Some(stream.container.extension()),
    };
    if let Some(extension) = format.extension().or(fallback) {
        hint.with_extension(extension);
    }
    if let Some(mime) = format.content_type() {
        hint.mime_type(mime);
    }
    hint
}

/// Starts the decode half of a pipeline for `source`: demuxer and decoder.
///
/// # Errors
///
/// * If a local file cannot be opened
pub fn decode_pipeline(
    source: &MediaStreamSource,
    options: &TranscodeOptions,
    pipeline: PipelineOptions,
) -> Result<PipelineBuilder, PipelineError> {
    let location = RemoteLocation::new(source, options.refresh.clone());
    decode_pipeline_at(source, location, options, pipeline)
}

/// A remote source's location, and its length when `options` doesn't give it: asked for
/// with a `HEAD` (through the location, so a refused URL is renewed), since some
/// containers can't be read without it (MP4 reads its index from the end). `None` for a
/// source that isn't a single remote URL.
async fn sized_location(
    source: &MediaStreamSource,
    options: &TranscodeOptions,
) -> (Option<RemoteLocation>, Option<u64>) {
    let Some(location) = RemoteLocation::new(source, options.refresh.clone()) else {
        return (None, options.source_size);
    };
    let size = match options.source_size {
        Some(size) => Some(size),
        None => location.len().await.unwrap_or_else(|error| {
            log::debug!("No length for a remote source: {error}");
            None
        }),
    };
    (Some(location), size)
}

/// [`decode_pipeline`], reading a remote source through `location`.
fn decode_pipeline_at(
    source: &MediaStreamSource,
    location: Option<RemoteLocation>,
    options: &TranscodeOptions,
    pipeline: PipelineOptions,
) -> Result<PipelineBuilder, PipelineError> {
    let mut builder = match source {
        MediaStreamSource::LocalFilePath { path, .. } => {
            PipelineBuilder::new(SymphoniaDemuxer::open(path)?)
        }
        MediaStreamSource::RemoteUrl { url, .. } => {
            // The source's own request headers (authentication) go with every range, and
            // its URL is renewed when it expires or is refused.
            let location =
                location.ok_or_else(|| PipelineError::new(ErrorKind::Io, "not a remote URL"))?;
            let mut builder = PipelineBuilder::new_async(
                HttpRangeSource::with_fetcher(
                    url.clone(),
                    options.source_size,
                    RefreshingFetcher::new(location),
                )
                .with_max_reconnects(3),
            );
            let hint = hint(source);
            builder.reader(256 * 1024, move |reader| {
                SymphoniaDemuxer::from_reader(reader, hint)
            });
            builder
        }
        MediaStreamSource::Segmented {
            stream, headers, ..
        } => {
            // The segments, read in order, are one stream, seekable by byte offset;
            // the source's request headers go with every segment's request
            let fetcher = HeaderHttpFetcher::new(headers.clone().unwrap_or_default());
            let mut builder = PipelineBuilder::new_async(SegmentedHttpSource::with_fetcher(
                stream.clone(),
                fetcher,
            ));
            let hint = hint(source);
            builder.reader(256 * 1024, move |reader| {
                SymphoniaDemuxer::from_reader(reader, hint)
            });
            builder
        }
    }
    .with_options(pipeline)
    .with_label(format!("track: {}", source_label(source)));
    builder.push(SymphoniaDecoder::new(options.decode));
    Ok(builder)
}

/// What the live pipeline list shows for `source`: a local file's name, or a remote URL
/// without its query (which may carry credentials).
fn source_label(source: &MediaStreamSource) -> String {
    match source {
        MediaStreamSource::LocalFilePath { path, .. } => std::path::Path::new(path)
            .file_name()
            .map_or_else(|| path.clone(), |name| name.to_string_lossy().into_owned()),
        MediaStreamSource::RemoteUrl { url, .. } => {
            url.split(['?', '#']).next().unwrap_or_default().to_string()
        }
        MediaStreamSource::Segmented { stream, .. } => {
            let url = stream
                .init
                .as_ref()
                .or_else(|| stream.segments.first())
                .map_or("", |x| x.url.as_str());
            format!(
                "{} ({} segments)",
                url.split(['?', '#']).next().unwrap_or_default(),
                stream.segments.len()
            )
        }
    }
}

/// Transcodes `source` to `format` (a format, with any bitrate or compression level) on
/// the pipeline, streaming the encoded bytes as they are produced. The size is unknown (a
/// chunked response).
///
/// # Errors
///
/// * If `format` is [`AudioFormat::Source`] or its encoder is not in this build
/// * If the encoder rejects the bitrate or compression level
/// * If the source cannot be opened, or `options.seek` is past its end
pub async fn transcode(
    source: &MediaStreamSource,
    format: impl Into<PlaybackQuality>,
    options: &TranscodeOptions,
) -> Result<TrackBytes, PipelineError> {
    let quality = format.into();
    let output = output_format(quality).ok_or_else(|| {
        PipelineError::new(
            moosicbox_audio_pipeline::ErrorKind::Unsupported,
            format!("no transcode to {:?}", quality.format),
        )
    })?;
    transcode_to(source, &output, quality.format, options).await
}

/// Transcodes `source` to an explicit `output` format, streaming the encoded bytes as they
/// are produced.
///
/// The output format carries its encoder settings (for example an Opus mode and packet
/// duration); `format` labels the result.
///
/// # Errors
///
/// * If the encoder for `output` is not in this build, or rejects its settings
/// * If the source cannot be opened, or `options.seek` is past its end
pub async fn transcode_to(
    source: &MediaStreamSource,
    output: &OutputFormat,
    format: AudioFormat,
    options: &TranscodeOptions,
) -> Result<TrackBytes, PipelineError> {
    // A remote source is read knowing its length.
    let (location, source_size) = sized_location(source, options).await;
    let options = &TranscodeOptions {
        source_size,
        ..options.clone()
    };
    let mut builder = decode_pipeline_at(
        source,
        location,
        options,
        PipelineOptions {
            start_paused: options.seek.is_some(),
            ..PipelineOptions::default()
        },
    )?;
    builder.push_boxed(moosicbox_audio_encoder::pipeline::encoder(output)?);
    let (sink, stream) = byte_stream(options.buffer.unwrap_or(DEFAULT_BUFFER));
    let handle = builder.start(sink)?;
    if let Some(seek) = options.seek {
        // Paused, so nothing was decoded before the seek lands.
        let landed = handle.seek(seek).await?;
        // A stream of known length lands at its end for a start past it (a playing
        // pipeline carries on from there); a transcode that would start there is refused.
        if landed.as_duration() + SEEK_TOLERANCE < seek {
            handle.stop().await;
            return Err(past_the_end(seek, landed.as_duration()));
        }
        handle.resume();
    }
    Ok(track_bytes(stream, handle, source, format))
}

/// How far before a requested start a seek may land and still be there (a frame's
/// rounding).
const SEEK_TOLERANCE: Duration = Duration::from_millis(1);

/// The error for a transcode asked to start at `seek`, past the end of a source `len`
/// long.
fn past_the_end(seek: Duration, len: Duration) -> PipelineError {
    PipelineError::new(
        ErrorKind::Seek,
        format!(
            "the start {:.3} s is past the end ({:.3} s)",
            seek.as_secs_f64(),
            len.as_secs_f64()
        ),
    )
}

/// Wraps a pipeline's byte stream as [`TrackBytes`] of unknown size.
pub(crate) fn track_bytes(
    stream: ByteStream,
    handle: PipelineHandle,
    source: &MediaStreamSource,
    format: AudioFormat,
) -> TrackBytes {
    let filename = match source {
        MediaStreamSource::LocalFilePath { path, .. } => filename_from_path_str(path),
        MediaStreamSource::RemoteUrl { .. } | MediaStreamSource::Segmented { .. } => None,
    };
    pipeline_bytes(stream, handle, format, filename)
}

/// Wraps a pipeline's byte stream as [`TrackBytes`] of unknown size.
pub(crate) fn pipeline_bytes(
    stream: ByteStream,
    handle: PipelineHandle,
    format: AudioFormat,
    filename: Option<String>,
) -> TrackBytes {
    TrackBytes {
        id: moosicbox_stream_utils::new_byte_writer_id(),
        stream: StalledReadMonitor::new(body(stream.with_handle(handle)).boxed()),
        size: None,
        original_size: None,
        format,
        filename,
    }
}

/// A pipeline byte stream as a body stream: the bytes, then the error if the run failed.
pub(crate) fn body(stream: ByteStream) -> impl futures::Stream<Item = BytesStreamItem> + Send {
    futures::stream::unfold(stream, |mut stream| async move {
        let item = stream.next().await?;
        Some((item.map_err(std::io::Error::other), stream))
    })
}

/// The range-addressable profile for transcoding `source` to `format` (Tier 2 of D8).
///
/// There is one for a local lossless source whose container states its exact length
/// (FLAC, WAV), to an output with a fixed byte layout (CBR MP3, WAV).
pub async fn range_profile(
    source: &MediaStreamSource,
    format: impl Into<PlaybackQuality>,
) -> Option<RangeProfile> {
    let MediaStreamSource::LocalFilePath { path, .. } = source else {
        return None;
    };
    let output = output_format(format)?;
    let path = path.clone();
    let probe = switchy_async::runtime::Handle::current()
        .spawn_blocking_with_name("files: probe for a range profile", move || {
            moosicbox_audio_decoder::pipeline::probe_file(path)
        })
        .await
        .ok()?
        .ok()?;
    // Only lossless containers state a length that decoding reproduces exactly.
    if !matches!(probe.format.codec, Codec::Flac | Codec::Pcm(_)) {
        return None;
    }
    RangeProfile::new(&output, &probe.format.spec, probe.duration?.frames())
}

/// Transcodes `source` with `profile` from byte `byte` of the encoding to its end: a
/// response body for a range of a Tier 2 transcode (`size` is its exact length).
///
/// # Errors
///
/// * If `byte` is past the end, or the source cannot be opened or seeked
pub async fn range_encode(
    source: &MediaStreamSource,
    format: AudioFormat,
    profile: &RangeProfile,
    byte: u64,
    options: &TranscodeOptions,
) -> Result<TrackBytes, PipelineError> {
    let start = profile.start(byte).ok_or_else(|| {
        PipelineError::new(
            moosicbox_audio_pipeline::ErrorKind::Seek,
            format!("byte {byte} is past the end ({} bytes)", profile.len()),
        )
    })?;
    let restart = start.position.frames() > 0;
    let mut builder = decode_pipeline(
        source,
        options,
        PipelineOptions {
            start_paused: restart,
            ..PipelineOptions::default()
        },
    )?;
    builder.push_boxed(profile.encoder(&start)?);
    let (sink, stream) = byte_stream(options.buffer.unwrap_or(DEFAULT_BUFFER));
    let handle = builder.start(sink)?;
    if restart {
        handle.seek(start.position.as_duration()).await?;
        handle.resume();
    }
    let mut bytes = track_bytes(stream, handle, source, format);
    bytes.size = Some(profile.len() - byte);
    bytes.original_size = Some(profile.len());
    Ok(bytes)
}

/// What [`FrameLevels`] has recorded so far.
#[derive(Debug, Default)]
pub struct Levels {
    /// Each decoded frame's level so far (the average over channels of its magnitude as a
    /// 16-bit sample, over 257: 0 to 127).
    pub levels: Vec<u8>,
    /// The track's length, when its container states it.
    duration: Option<MediaPos>,
    /// The decoded sample rate, once the first audio is decoded.
    rate: Option<NonZeroU32>,
}

impl Levels {
    /// Levels recorded at `rate` from a track whose container doesn't state its length.
    #[cfg(test)]
    pub(crate) const fn decoded(levels: Vec<u8>, rate: u32) -> Self {
        Self {
            levels,
            duration: None,
            rate: NonZeroU32::new(rate),
        }
    }

    /// How many frames the whole track will have: the length its container states, or
    /// else `hint`, counted at the decoded sample rate. `None` until the first audio is
    /// decoded, or when neither length is known.
    #[must_use]
    pub fn expected_frames(&self, hint: Option<Duration>) -> Option<u64> {
        let rate = self.rate?;
        self.duration
            .map(|duration| duration.rescale(rate).frames())
            .or_else(|| hint.map(|hint| MediaPos::from_duration(hint, rate).frames()))
    }
}

/// Locks `levels`, whether or not a panic poisoned it.
fn lock(levels: &Mutex<Levels>) -> MutexGuard<'_, Levels> {
    levels.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Records each decoded frame's level, the input of the track visualization.
struct FrameLevels {
    levels: Arc<Mutex<Levels>>,
}

impl moosicbox_audio_pipeline::Processor for FrameLevels {
    fn descriptor(&self) -> moosicbox_audio_pipeline::models::NodeDescriptor {
        moosicbox_audio_pipeline::segment::processor_descriptor(
            "frame_levels",
            moosicbox_audio_pipeline::models::PortKind::Pcm,
            moosicbox_audio_pipeline::models::PortKind::Pcm,
        )
    }

    fn negotiate(
        &mut self,
        input: &moosicbox_audio_pipeline::FormatInfo,
    ) -> Result<moosicbox_audio_pipeline::Negotiated, PipelineError> {
        if let moosicbox_audio_pipeline::models::Format::Pcm(spec) = &input.format {
            lock(&self.levels).rate = NonZeroU32::new(spec.sample_rate);
        }
        Ok(moosicbox_audio_pipeline::Negotiated::accept(input))
    }

    fn on_event(
        &mut self,
        event: &moosicbox_audio_pipeline::StreamEvent,
        out: &mut moosicbox_audio_pipeline::Emitter<'_>,
    ) -> Result<(), PipelineError> {
        if let moosicbox_audio_pipeline::StreamEvent::Track(track) = event {
            lock(&self.levels).duration = track.duration;
        }
        out.emit_event(event.clone())
    }

    fn process(
        &mut self,
        data: moosicbox_audio_pipeline::Data,
        out: &mut moosicbox_audio_pipeline::Emitter<'_>,
    ) -> Result<(), PipelineError> {
        if let moosicbox_audio_pipeline::Data::Pcm(block) = &data {
            let channels = u32::try_from(block.channels().max(1)).unwrap_or(u32::MAX);
            let mut levels = lock(&self.levels);
            for frame in 0..block.frames() {
                let sum: u32 = block
                    .planes()
                    .map(|plane| {
                        #[allow(clippy::cast_possible_truncation)]
                        let sample = (plane[frame].clamp(-1.0, 1.0) * 32_768.0).round() as i32;
                        sample.unsigned_abs().min(32_767) / 257
                    })
                    .sum();
                levels
                    .levels
                    .push(u8::try_from(sum / channels).unwrap_or(u8::MAX));
            }
        }
        out.emit(data)
    }
}

/// A track being decoded for its frame levels (see [`record_frame_levels`]). Dropping it
/// stops the decode.
pub struct LevelRecording {
    handle: PipelineHandle,
    levels: Arc<Mutex<Levels>>,
}

impl LevelRecording {
    /// Calls `f` with the levels recorded so far.
    pub fn with_levels<T>(&self, f: impl FnOnce(&Levels) -> T) -> T {
        f(&lock(&self.levels))
    }

    /// Resolves when the whole track is decoded.
    ///
    /// # Errors
    ///
    /// * If decoding the track fails
    pub async fn finished(&self) -> Result<(), PipelineError> {
        self.handle.finished().await.map(|_| ())
    }

    /// Stops the decode and returns every level it recorded.
    pub async fn into_levels(self) -> Vec<u8> {
        self.handle.stop().await;
        std::mem::take(&mut lock(&self.levels).levels)
    }
}

/// Starts decoding `source`, recording every frame's level as the decode goes, so the
/// levels can be read before the whole track is decoded.
///
/// # Errors
///
/// * If the source cannot be opened or the decode cannot start
pub fn record_frame_levels(source: &MediaStreamSource) -> Result<LevelRecording, PipelineError> {
    let levels = Arc::new(Mutex::new(Levels::default()));
    let mut builder = decode_pipeline(
        source,
        &TranscodeOptions::default(),
        PipelineOptions::default(),
    )?;
    builder.push(FrameLevels {
        levels: Arc::clone(&levels),
    });
    let handle = builder.start(moosicbox_audio_pipeline::nodes::NullSink::new(
        moosicbox_audio_pipeline::models::PortKind::Pcm,
    ))?;
    Ok(LevelRecording { handle, levels })
}

/// Decodes `source` and returns every frame's level (see the track visualization).
///
/// # Errors
///
/// * If the source cannot be opened or decoded
pub async fn frame_levels(source: &MediaStreamSource) -> Result<Vec<u8>, PipelineError> {
    let recording = record_frame_levels(source)?;
    recording.finished().await?;
    Ok(recording.into_levels().await)
}
