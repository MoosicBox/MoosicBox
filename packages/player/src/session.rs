//! Playback sessions on the audio pipeline (spec/audio-pipeline Phase 9, architecture
//! §12.2).
//!
//! A [`PlaybackSession`] is one long-lived pipeline per output: a
//! [`Sequencer`] playing a queue of tracks, the converters the device needs, and the
//! device sink with its clock. Playing, skipping, seeking, pausing, and volume are calls on
//! it, heard at once: nothing is torn down, nothing is rebuilt, and the device is never
//! reopened between tracks (K16). Tracks follow each other gaplessly (K17), and the
//! device's clock reports exactly what is audible through `TrackStarted`, `Progress`, and
//! `TrackEnded` events.
//!
//! [`track_opener`] turns a [`Track`] into a track pipeline the sequencer can open at any
//! position: the local file, an in-process transcode for a playback quality other than the
//! source's (D12, without the legacy byte re-muxing, K18), or the server's stream, where a
//! position is a server time seek.

use std::{sync::Arc, time::Duration};

use moosicbox_audio_decoder::{
    DecodeOptions,
    pipeline::{SymphoniaDecoder, SymphoniaDemuxer},
};
use moosicbox_audio_pipeline::{
    ErrorKind, EventStream, PipelineBuilder, PipelineError, PipelineHandle, PipelineOptions,
    SinkClock,
    models::{ChannelLayout, OutputFormat, SampleFormat, StreamSpec},
    nodes::{SequencedTrack, Sequencer, SequencerHandle, StartAt, TrackFeed, TrackOpener},
};
use moosicbox_music_api::models::{
    AudioQualityTier, ContainerFormat, MediaQualityRequest, StreamFormat,
};
use moosicbox_music_models::{AudioFormat, PlaybackQuality, Track};
use symphonia::core::formats::probe::Hint;

use crate::PlayerSource;

/// Makes the sink a session plays to (a device, or a simulated one in tests).
///
/// It is given the sample rate the session's audio is at (`None` for the device's
/// default). A device opens at that rate when it can, so the audio plays without
/// resampling, else at the closest rate it supports.
pub type SinkFactory = Arc<
    dyn Fn(Option<u32>) -> Result<Box<dyn moosicbox_audio_pipeline::Sink>, PipelineError>
        + Send
        + Sync,
>;

/// Decoded audio buffered per track (the playing one and the one opened ahead).
const FEED_FRAMES: u64 = 2 * 48_000;

/// One output's long-lived playback pipeline; see the module docs.
pub struct PlaybackSession {
    handle: PipelineHandle,
    sequencer: SequencerHandle,
    /// One per output; the first is the primary (the zone's progress follows it).
    clocks: Vec<SinkClock>,
    /// Per output volume trims, and the session volume they multiply.
    levels: std::sync::Mutex<(Vec<f64>, f64)>,
    /// The rate the outputs were opened for.
    rate: Option<u32>,
}

impl std::fmt::Debug for PlaybackSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaybackSession")
            .field("handle", &self.handle)
            .finish_non_exhaustive()
    }
}

impl PlaybackSession {
    /// Starts a session playing to a sink from `sinks`, silent until [`Self::play`].
    ///
    /// # Errors
    ///
    /// * If the sink cannot be made, has no clock (it is not a device), or the pipeline
    ///   cannot start
    pub fn start(sinks: &SinkFactory) -> Result<Self, PipelineError> {
        Self::start_zone(std::slice::from_ref(sinks))
    }

    /// Starts a session for an audio zone playing to every output in `outputs` at once
    /// (each converted for its own device and with its own volume trim). The first output
    /// is the primary: progress follows its clock. A device that fails is detached and the
    /// others keep playing.
    ///
    /// # Errors
    ///
    /// * If `outputs` is empty, a sink cannot be made or is not a device, or the pipeline
    ///   cannot start
    pub fn start_zone(outputs: &[SinkFactory]) -> Result<Self, PipelineError> {
        Self::start_labelled(outputs, "playback")
    }

    /// [`Self::start_zone`], listed in the live pipeline registry under `label`.
    ///
    /// # Errors
    ///
    /// * See [`Self::start_zone`]
    pub fn start_labelled(outputs: &[SinkFactory], label: &str) -> Result<Self, PipelineError> {
        Self::start_at_rate(outputs, label, None)
    }

    /// [`Self::start_labelled`] with every output opened for audio at `rate` Hz (see
    /// [`SinkFactory`]); `None` opens them at their default rates. The rate is fixed for
    /// the session's life: audio at another rate is resampled for the devices.
    ///
    /// # Errors
    ///
    /// * See [`Self::start_zone`]
    pub fn start_at_rate(
        outputs: &[SinkFactory],
        label: &str,
        rate: Option<u32>,
    ) -> Result<Self, PipelineError> {
        let mut sinks = outputs
            .iter()
            .map(|make| make(rate))
            .collect::<Result<Vec<_>, _>>()?;
        if sinks.is_empty() {
            return Err(PipelineError::new(
                ErrorKind::Unsupported,
                "a playback session needs an output",
            ));
        }
        let clocks = sinks
            .iter()
            .map(|sink| {
                sink.clock().ok_or_else(|| {
                    PipelineError::new(
                        ErrorKind::Unsupported,
                        "a playback session needs device sinks",
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let (sequencer, control) = Sequencer::new(StreamSpec::new(
            rate.unwrap_or(48_000),
            ChannelLayout::Stereo,
            SampleFormat::F32,
        ));
        let mut builder = PipelineBuilder::new(sequencer)
            .with_options(PipelineOptions {
                linger: true,
                ..PipelineOptions::default()
            })
            .with_label(label);
        let handle = if sinks.len() == 1 {
            builder.start_boxed(sinks.remove(0))?
        } else {
            let branches = sinks
                .into_iter()
                .map(|sink| {
                    let branch = builder.branch(moosicbox_audio_pipeline::BranchOptions {
                        capacity: 48_000,
                        policy: moosicbox_audio_pipeline::BranchPolicy::Block,
                        detach_on_failure: true,
                    });
                    (branch, sink)
                })
                .collect();
            builder.start_branches(branches)?
        };
        let trims = vec![1.0; clocks.len()];
        Ok(Self {
            handle,
            sequencer: control,
            clocks,
            levels: std::sync::Mutex::new((trims, 1.0)),
            rate,
        })
    }

    /// The rate the session's outputs were opened for (see [`Self::start_at_rate`]).
    pub const fn rate(&self) -> Option<u32> {
        self.rate
    }

    /// Plays `tracks` (the first from `start`), replacing whatever was playing: the device
    /// drops what it holds and the new audio follows within about a block.
    ///
    /// # Errors
    ///
    /// * If the first track cannot be opened, or the session stopped
    pub async fn play(
        &self,
        tracks: Vec<SequencedTrack>,
        start: Duration,
    ) -> Result<(), PipelineError> {
        self.sequencer.replace(tracks);
        self.handle.seek(start).await?;
        self.handle.resume();
        Ok(())
    }

    /// Moves to `to` in the playing track.
    ///
    /// # Errors
    ///
    /// * If the track cannot be reopened there, or the session stopped
    pub async fn seek(&self, to: Duration) -> Result<(), PipelineError> {
        self.handle.seek(to).await.map(drop)
    }

    /// Pauses: the device fades out within a few milliseconds and holds its place.
    pub fn pause(&self) {
        self.handle.pause();
    }

    /// Resumes from the exact frame it paused at.
    pub fn resume(&self) {
        self.handle.resume();
    }

    /// Whether the session is paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.clocks[0].is_paused()
    }

    /// Whether the session's underlying pipeline has failed and stopped.
    #[must_use]
    pub fn is_failed(&self) -> bool {
        self.handle.failure().is_some()
    }

    /// Overlaps consecutive tracks by `duration` (zero for gapless), from the next track
    /// boundary on. Consecutive tracks of one album are never crossfaded.
    pub fn set_crossfade(&self, duration: Duration) {
        self.sequencer.set_crossfade(duration);
    }

    /// Sets the volume (1.0 = unchanged), heard within one device callback on every
    /// output.
    // Applied under the lock, so concurrent volume and trim changes apply in order.
    #[allow(clippy::significant_drop_tightening)]
    pub fn set_volume(&self, volume: f64) {
        let mut levels = self
            .levels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        levels.1 = volume;
        self.apply(&levels);
    }

    /// Sets output `index`'s volume trim (1.0 = unchanged), on top of the session volume.
    // Applied under the lock, so concurrent volume and trim changes apply in order.
    #[allow(clippy::significant_drop_tightening)]
    pub fn set_trim(&self, index: usize, trim: f64) {
        let mut levels = self
            .levels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = levels.0.get_mut(index) {
            *slot = trim;
        }
        self.apply(&levels);
    }

    fn apply(&self, (trims, volume): &(Vec<f64>, f64)) {
        for (clock, trim) in self.clocks.iter().zip(trims) {
            #[allow(clippy::cast_possible_truncation)]
            clock.set_volume((volume * trim) as f32);
        }
    }

    /// Stops playback: silence at once, nothing queued.
    ///
    /// # Errors
    ///
    /// * If the session stopped
    pub async fn stop(&self) -> Result<(), PipelineError> {
        self.sequencer.replace([]);
        self.handle.seek(Duration::ZERO).await.map(drop)
    }

    /// Events from now on (`TrackStarted`, `Progress`, `TrackEnded`, failures).
    #[must_use]
    pub fn events(&self) -> EventStream {
        self.handle.events()
    }

    /// The primary output's clock (what it played).
    #[must_use]
    pub fn clock(&self) -> &SinkClock {
        &self.clocks[0]
    }

    /// Every output's clock, the primary first.
    #[must_use]
    pub fn clocks(&self) -> &[SinkClock] {
        &self.clocks
    }

    /// The session's pipeline.
    #[must_use]
    pub const fn handle(&self) -> &PipelineHandle {
        &self.handle
    }

    /// The session's sequencer handle (for queue and active track feed inspection).
    #[must_use]
    pub const fn sequencer(&self) -> &SequencerHandle {
        &self.sequencer
    }

    /// The current session volume multiplier (`1.0` = unity).
    #[must_use]
    pub fn volume(&self) -> f64 {
        self.levels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .1
    }

    /// Ends the session and its device.
    pub async fn close(&self) {
        self.handle.stop().await;
    }
}

/// Where a track's audio comes from.
#[derive(Debug, Clone)]
pub enum TrackLocation {
    /// A local file.
    File(String),
    /// A server stream (`seek` appended for positions) with its request headers.
    Stream {
        /// The track URL.
        url: String,
        /// Request headers (profile, authentication).
        headers: Vec<(String, String)>,
    },
}

/// The sample rate `track` plays at in `quality`: its own rate when its audio is played as
/// is, `None` (the device's default) when it is transcoded, or its rate is unknown.
#[must_use]
pub fn playback_rate(track: &Track, quality: PlaybackQuality) -> Option<u32> {
    if quality_format(quality).is_some() {
        return None;
    }
    track.sample_rate.filter(|rate| *rate > 0)
}

/// The pipeline output format for a playback quality other than the source's, with its
/// bitrate (kbps, as a constant bitrate) and compression level.
fn quality_format(quality: PlaybackQuality) -> Option<OutputFormat> {
    let mut output = codec_format(quality.format)?;
    output.params.rate_control = quality.bitrate.map(|kbps| {
        moosicbox_audio_pipeline::models::RateControl::ConstantBitrate {
            bits_per_second: kbps.saturating_mul(1_000),
        }
    });
    output.params.compression_level = quality.compression_level;
    Some(output)
}

// Only const when no output format is compiled in.
#[allow(clippy::missing_const_for_fn)]
fn codec_format(format: AudioFormat) -> Option<OutputFormat> {
    #[allow(unreachable_patterns)]
    match format {
        #[cfg(feature = "format-aac")]
        AudioFormat::Aac => Some(OutputFormat::new(
            moosicbox_audio_pipeline::models::Codec::Aac,
        )),
        #[cfg(feature = "format-flac")]
        AudioFormat::Flac => Some(OutputFormat::new(
            moosicbox_audio_pipeline::models::Codec::Flac,
        )),
        #[cfg(feature = "format-mp3")]
        AudioFormat::Mp3 => Some(OutputFormat::new(
            moosicbox_audio_pipeline::models::Codec::Mp3,
        )),
        #[cfg(feature = "format-opus")]
        AudioFormat::Opus => Some(OutputFormat::new(
            moosicbox_audio_pipeline::models::Codec::Opus,
        )),
        _ => None,
    }
}

/// The probe hint for what the in-process encoder writes `format` in: its container's
/// extension (ADTS for AAC, Ogg for Opus).
fn encoded_extension(format: AudioFormat) -> Option<&'static str> {
    ContainerFormat::of_encoded(format).and_then(ContainerFormat::extension)
}

/// The probe hint for what the server serves: the source file's container when it's
/// passed through, else the container the server's encoder writes (a time seek asked
/// for as the source format is a transcode to that format).
fn served_extension(
    source_format: Option<AudioFormat>,
    format: AudioFormat,
    start: Duration,
) -> Option<&'static str> {
    if format != AudioFormat::Source {
        return encoded_extension(format);
    }
    let source_format = source_format?;
    if start.is_zero() {
        StreamFormat::from_audio_format(source_format)
            .and_then(|format| format.container.extension())
    } else {
        encoded_extension(source_format)
    }
}

fn hint_for(extension: Option<&str>) -> Hint {
    let mut hint = Hint::new();
    if let Some(extension) = extension {
        hint.with_extension(extension);
    }
    hint
}

/// Opens `location` from `start` as a track pipeline: decoded at `quality` (the source's
/// own when its format is `Source` or matches).
///
/// # Errors
///
/// * If the file cannot be opened, the stream cannot be started, or the quality's encoder
///   is not in this build
pub fn open_track(
    location: &TrackLocation,
    source_format: Option<AudioFormat>,
    quality: PlaybackQuality,
    decode: DecodeOptions,
    start: Duration,
) -> Result<TrackFeed, PipelineError> {
    open_track_with_telemetry(location, source_format, quality, decode, start, None)
}

/// Opens `location` from `start` as a track pipeline, optionally publishing live HTTP
/// provenance headers and byte-cache stats into `telemetry`.
///
/// # Errors
///
/// * If the file cannot be opened, the stream cannot be started, or the quality's encoder
///   is not in this build
pub fn open_track_with_telemetry(
    location: &TrackLocation,
    source_format: Option<AudioFormat>,
    quality: PlaybackQuality,
    decode: DecodeOptions,
    start: Duration,
    telemetry: Option<
        Arc<std::sync::Mutex<moosicbox_stream_utils::http_range_source::HttpSourceTelemetry>>,
    >,
) -> Result<TrackFeed, PipelineError> {
    match location {
        TrackLocation::File(path) => {
            if let Some(telemetry) = &telemetry
                && let Ok(mut guard) = telemetry.lock()
            {
                *guard = moosicbox_stream_utils::http_range_source::HttpSourceTelemetry::default();
            }
            let mut builder =
                PipelineBuilder::new(StartAt::new(SymphoniaDemuxer::open(path)?, start));
            builder.push(SymphoniaDecoder::new(decode));
            let transcode = quality.format != AudioFormat::Source
                && source_format.is_none_or(|format| !quality.passes_through(format));
            if transcode {
                // Hear the file at another quality: decode, encode, decode, in process.
                let output = quality_format(quality).ok_or_else(|| {
                    PipelineError::new(
                        ErrorKind::Unsupported,
                        format!("cannot play at {:?}", quality.format),
                    )
                })?;
                builder.push_boxed(moosicbox_audio_encoder::pipeline::encoder(&output)?);
                let hint = hint_for(encoded_extension(quality.format));
                builder.reader(256 * 1024, move |reader| {
                    SymphoniaDemuxer::from_reader(reader, hint)
                });
                builder.push(SymphoniaDecoder::new(decode));
            }
            TrackFeed::start(builder, FEED_FRAMES)
        }
        TrackLocation::Stream { url, headers } => {
            use moosicbox_stream_utils::http_range_source::{HeaderHttpFetcher, HttpRangeSource};

            if let Some(telemetry) = &telemetry
                && let Ok(mut guard) = telemetry.lock()
            {
                *guard = moosicbox_stream_utils::http_range_source::HttpSourceTelemetry::default();
            }
            // A position is a server time seek; the stream then starts there.
            let url = if start.is_zero() {
                url.clone()
            } else {
                format!("{url}&seek={:.3}", start.as_secs_f64())
            };
            let mut fetcher = HeaderHttpFetcher::new(headers.clone());
            if let Some(telemetry) = &telemetry {
                fetcher = fetcher.with_telemetry(Arc::clone(telemetry));
            }
            let mut source = HttpRangeSource::with_fetcher(url, None, fetcher)
                .with_max_reconnects(3)
                .with_cache_limit(64 * 1024 * 1024);
            if let Some(telemetry) = telemetry {
                source = source.with_telemetry(telemetry);
            }
            let mut builder = PipelineBuilder::new_async(source);
            let hint = hint_for(served_extension(source_format, quality.format, start));
            builder.reader(256 * 1024, move |reader| {
                SymphoniaDemuxer::from_reader(reader, hint)
            });
            builder.push(SymphoniaDecoder::new(decode));
            Ok(TrackFeed::start(builder, FEED_FRAMES)?.with_offset(start))
        }
    }
}

/// How the player reaches its tracks.
#[derive(Debug, Clone)]
pub struct TrackContext {
    /// Local files or server streams.
    pub playback_type: crate::PlaybackType,
    /// The server, for streams.
    pub player_source: PlayerSource,
    /// The quality to play at.
    pub quality: PlaybackQuality,
    /// Decoder settings.
    pub decode: DecodeOptions,
    /// The async runtime remote tracks are fetched on.
    pub runtime: switchy_async::runtime::Handle,
    /// Optional live HTTP provenance/cache telemetry sink for signal-path inspection.
    pub telemetry: Option<
        Arc<std::sync::Mutex<moosicbox_stream_utils::http_range_source::HttpSourceTelemetry>>,
    >,
}

/// The sequencer entry for `track` (tagged `tag`, starting at `start`).
#[must_use]
pub fn sequenced(
    track: &Track,
    tag: moosicbox_audio_pipeline::models::TrackTag,
    start: Duration,
    previous: Option<&Track>,
    context: &TrackContext,
) -> SequencedTrack {
    SequencedTrack {
        tag,
        start,
        open: track_opener(track.clone(), context.clone()),
        // A continuous album stays gapless: no crossfade between its consecutive tracks.
        crossfade_into: previous.is_none_or(|previous| previous.album_id != track.album_id),
    }
}

/// Opens `track` at any position (see [`open_track`]), resolving where it is from the
/// playback type: the local file for local tracks played as files, otherwise the server
/// stream.
#[must_use]
pub fn track_opener(track: Track, context: TrackContext) -> TrackOpener {
    Arc::new(move |start| {
        let local_file = matches!(
            context.playback_type,
            crate::PlaybackType::File | crate::PlaybackType::Default
        ) && matches!(
            track.track_source,
            moosicbox_music_models::TrackApiSource::Local
        ) && track.file.is_some();
        let location = if local_file {
            TrackLocation::File(track.file.clone().unwrap_or_default())
        } else {
            let (url, headers) = context
                .runtime
                .block_on(crate::get_track_url(
                    &track.id,
                    &track.api_source,
                    &context.player_source,
                    context.quality,
                    MediaQualityRequest::audio_only(AudioQualityTier::Highest),
                    false,
                ))
                .map_err(|error| PipelineError::new(ErrorKind::Io, error.to_string()))?;
            TrackLocation::Stream {
                url,
                headers: headers.unwrap_or_default().into_iter().collect(),
            }
        };
        let _runtime = context.runtime.enter();
        open_track_with_telemetry(
            &location,
            track.format,
            context.quality,
            context.decode,
            start,
            context.telemetry.clone(),
        )
    })
}

#[cfg(all(test, feature = "format-flac", feature = "format-mp3"))]
mod tests {
    use moosicbox_audio_pipeline::models::{Codec, RateControl};

    use super::*;

    #[test]
    fn in_process_transcodes_are_probed_as_their_container() {
        assert_eq!(encoded_extension(AudioFormat::Flac), Some("flac"));
        assert_eq!(encoded_extension(AudioFormat::Mp3), Some("mp3"));
        assert_eq!(encoded_extension(AudioFormat::Source), None);
    }

    #[test]
    fn streams_are_probed_as_what_the_server_serves() {
        let zero = Duration::ZERO;
        let later = Duration::from_secs(5);
        // A transcode: the encoder's container.
        assert_eq!(
            served_extension(Some(AudioFormat::Flac), AudioFormat::Mp3, zero),
            Some("mp3")
        );
        // Passed through: the source's own container.
        assert_eq!(
            served_extension(Some(AudioFormat::Flac), AudioFormat::Source, zero),
            Some("flac")
        );
        // A time seek on the source format is a transcode to it.
        assert_eq!(
            served_extension(Some(AudioFormat::Mp3), AudioFormat::Source, later),
            Some("mp3")
        );
        // Nothing known: no hint, the probe sniffs the stream.
        assert_eq!(served_extension(None, AudioFormat::Source, zero), None);
        assert_eq!(served_extension(None, AudioFormat::Source, later), None);
    }

    #[test]
    fn the_quality_settings_reach_the_encoder() {
        let mp3 =
            quality_format(PlaybackQuality::new(AudioFormat::Mp3).with_bitrate(Some(128))).unwrap();
        assert_eq!(mp3.codec, Codec::Mp3);
        assert_eq!(
            mp3.params.rate_control,
            Some(RateControl::ConstantBitrate {
                bits_per_second: 128_000
            })
        );

        let flac =
            quality_format(PlaybackQuality::new(AudioFormat::Flac).with_compression_level(Some(3)))
                .unwrap();
        assert_eq!(flac.params.rate_control, None);
        assert_eq!(flac.params.compression_level, Some(3));

        assert_eq!(
            quality_format(PlaybackQuality::new(AudioFormat::Source)),
            None
        );
    }

    #[test]
    fn a_track_plays_at_its_own_rate_unless_transcoded() {
        let track = Track {
            sample_rate: Some(96_000),
            ..Track::default()
        };
        let source = PlaybackQuality::new(AudioFormat::Source);
        assert_eq!(playback_rate(&track, source), Some(96_000));
        assert_eq!(
            playback_rate(&track, PlaybackQuality::new(AudioFormat::Mp3)),
            None
        );
        assert_eq!(playback_rate(&Track::default(), source), None);
    }
}
