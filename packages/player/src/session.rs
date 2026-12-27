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
//! [`media_opener`] turns a [`MediaItem`] (a track or a video) into a track pipeline the
//! sequencer can open at any position: the local file of a local track, an in-process
//! transcode for a playback quality other than the source's (D12, without the legacy byte
//! re-muxing, K18), or the server's stream (`/files/media`, its source resolved at the
//! session's quality request, audio only), where a position is a server time seek. A
//! video's audio is demuxed out of its container.

use std::{sync::Arc, time::Duration};

use moosicbox_audio_decoder::{
    DecodeOptions,
    pipeline::{SymphoniaDecoder, SymphoniaDemuxer},
};
use moosicbox_audio_pipeline::{
    ErrorKind, EventStream, PipelineBuilder, PipelineError, PipelineHandle, PipelineOptions,
    SinkClock,
    models::{ChannelLayout, OutputFormat, SampleFormat, StreamSpec},
    nodes::{
        SequencedTrack, Sequencer, SequencerHandle, StartAt, TrackFeed, TrackOpener,
        UpcomingChange, Wanted,
    },
};
use moosicbox_media_models::{MediaItem, Playable as _};
use moosicbox_music_api::models::{ContainerFormat, MediaQualityRequest, StreamFormat};
use moosicbox_music_models::{AudioFormat, PlaybackQuality, TrackApiSource};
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

/// How long a server may leave the player waiting for data before it is asked again.
const STALL_TIMEOUT: Duration = Duration::from_secs(10);

/// How often in a row a server is asked again until its stream has failed: for about half a
/// minute if it can't be reached (see
/// [`reconnect_pause`](moosicbox_stream_utils::http_range_source::reconnect_pause)).
const MAX_RECONNECTS: usize = 8;

/// Audio buffered for each output of a zone, in seconds: an output is noticed to be lost
/// after 3 s, in which the others play what they have.
const ZONE_BUFFER_SECS: u32 = 4;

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
        control.set_clocks(clocks.iter().cloned());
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
                        // In frames of the audio, which may be at any rate if it isn't given
                        capacity: u64::from(rate.unwrap_or(192_000) * ZONE_BUFFER_SECS),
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
    /// drops what it holds and the new audio follows within about a block. A track that
    /// can't be played is announced by a `TrackFailed` event and left out.
    ///
    /// # Errors
    ///
    /// * If the session stopped
    pub async fn play(
        &self,
        tracks: Vec<SequencedTrack>,
        start: Duration,
    ) -> Result<(), PipelineError> {
        self.load(tracks);
        self.start_from(start).await
    }

    /// Replaces whatever is queued with `tracks`, silent until [`Self::start_from`] plays
    /// them ([`Self::play`] is both).
    pub fn load(&self, tracks: Vec<SequencedTrack>) {
        // Paused until the seek lands, so nothing of what played is heard in between
        self.handle.pause();
        self.sequencer.load(tracks);
    }

    /// Plays the tracks loaded, the first from `start`.
    ///
    /// # Errors
    ///
    /// * If the session stopped
    pub async fn start_from(&self, start: Duration) -> Result<(), PipelineError> {
        let seeked = self.handle.seek(start).await;
        self.handle.resume();
        seeked.map(drop)
    }

    /// Makes `tracks` the ones that follow `after`, the track being heard, without a break
    /// in it: they are heard from its end on, gaplessly, and nothing buffered of the tracks
    /// they replace is (see [`SequencerHandle::set_upcoming`] for the tags they need).
    /// `false` if `after` isn't playing.
    pub fn set_upcoming(
        &self,
        after: moosicbox_audio_pipeline::models::TrackTag,
        tracks: Vec<SequencedTrack>,
    ) -> bool {
        match self.sequencer.set_upcoming(after, tracks) {
            UpcomingChange::NotPlaying => false,
            UpcomingChange::Applied { resume } => {
                if resume {
                    self.handle.continue_stream();
                }
                true
            }
        }
    }

    /// Ends playback (until the next seek, or [`Self::play`]) when `limit` tracks in a row
    /// have failed.
    pub fn set_failure_limit(&self, limit: usize) {
        self.sequencer.set_failure_limit(limit);
    }

    /// Moves to `to` in the track being heard.
    ///
    /// # Errors
    ///
    /// * If the session stopped
    pub async fn seek(&self, to: Duration) -> Result<(), PipelineError> {
        // Near its end, the next one is being decoded already.
        if let Some(track) = self.clock().stats().track {
            self.sequencer.seek_next_in(track);
        }
        self.handle.seek(to).await.map(drop)
    }

    /// Whether `track` is the one being heard (or paused in).
    #[must_use]
    pub fn is_playing(&self, track: moosicbox_audio_pipeline::models::TrackTag) -> bool {
        self.clock().stats().track == Some(track)
    }

    /// Where the track being heard is, once the device has played some of one.
    #[must_use]
    pub fn position(&self) -> Option<Duration> {
        let played = self.clock().stats().played?;
        Some(played.as_duration())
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

    /// The primary output's clock (what it played), or the next one's once that was lost.
    #[must_use]
    pub fn clock(&self) -> &SinkClock {
        self.clocks
            .iter()
            .find(|clock| !clock.is_closed())
            .unwrap_or(&self.clocks[0])
    }

    /// How long after the devices took the last audio it is heard on all of them, as far as
    /// they say.
    #[must_use]
    pub fn output_latency(&self) -> Duration {
        let latencies = self.clocks.iter().map(SinkClock::output_latency);
        latencies.max().unwrap_or_default()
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

/// Where an item's audio comes from.
#[derive(Debug, Clone)]
pub enum TrackLocation {
    /// A local file.
    File(String),
    /// A server stream (`seek` appended for positions) with its request headers.
    Stream {
        /// The item's URL.
        url: String,
        /// Request headers (profile, authentication).
        headers: Vec<(String, String)>,
        /// Its length in bytes, when the server says (the source passed through as it is):
        /// a container whose index is at its end (MP4) is read from there.
        len: Option<u64>,
    },
}

/// The sample rate `item` plays at in `quality`.
///
/// That's its own rate when its audio is played as is, `None` (the device's default) when
/// it is transcoded, or its rate is unknown (as a video's is until its source is resolved).
#[must_use]
pub fn playback_rate(item: &MediaItem, quality: PlaybackQuality) -> Option<u32> {
    if quality_format(quality).is_some() {
        return None;
    }
    item.stream_format()
        .and_then(|format| format.audio)
        .and_then(|audio| audio.sample_rate)
        .filter(|rate| *rate > 0)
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

/// The probe hint for what the server serves: the source's container when it's passed
/// through, else the container the server's encoder writes (a time seek asked for as the
/// source format is a transcode to the nearest format it has an encoder for, so Opus in
/// `WebM` comes as Ogg Opus).
fn served_extension(
    source_format: Option<&StreamFormat>,
    format: AudioFormat,
    start: Duration,
) -> Option<&'static str> {
    if format != AudioFormat::Source {
        return encoded_extension(format);
    }
    let source_format = source_format?;
    if start.is_zero() {
        source_format.container.extension()
    } else {
        source_format
            .nearest_audio_format()
            .and_then(encoded_extension)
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
/// own when its format is `Source` or passes through as it).
///
/// # Errors
///
/// * If the file cannot be opened, the stream cannot be started, or the quality's encoder
///   is not in this build
pub fn open_track(
    location: &TrackLocation,
    source_format: Option<StreamFormat>,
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
    source_format: Option<StreamFormat>,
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
                && source_format.is_none_or(|format| !format.passes_through(&quality));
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
        TrackLocation::Stream { url, headers, len } => {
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
            let len = if start.is_zero() { *len } else { None };
            let mut source = HttpRangeSource::with_fetcher(url, len, fetcher)
                .with_max_reconnects(MAX_RECONNECTS)
                .with_stall_timeout(STALL_TIMEOUT)
                .with_cache_limit(64 * 1024 * 1024);
            if let Some(telemetry) = telemetry {
                source = source.with_telemetry(telemetry);
            }
            let mut builder = PipelineBuilder::new_async(source);
            let hint = hint_for(served_extension(
                source_format.as_ref(),
                quality.format,
                start,
            ));
            builder.reader(256 * 1024, move |reader| {
                SymphoniaDemuxer::from_reader(reader, hint)
            });
            builder.push(SymphoniaDecoder::new(decode));
            Ok(TrackFeed::start(builder, FEED_FRAMES)?.with_offset(start))
        }
    }
}

/// How the player reaches its items.
#[derive(Debug, Clone)]
pub struct TrackContext {
    /// Local files or server streams.
    pub playback_type: crate::PlaybackType,
    /// The server, for streams.
    pub player_source: PlayerSource,
    /// The profile the items play in, sent with the server's stream requests.
    pub profile: String,
    /// The quality to play at (what the server transcodes to).
    pub quality: PlaybackQuality,
    /// The quality the server resolves each item's source at (see
    /// [`crate::Playback::source_quality`]).
    pub media_quality: MediaQualityRequest,
    /// Decoder settings.
    pub decode: DecodeOptions,
    /// The async runtime remote tracks are fetched on.
    pub runtime: switchy_async::runtime::Handle,
    /// Optional live HTTP provenance/cache telemetry sink for signal-path inspection.
    pub telemetry: Option<
        Arc<std::sync::Mutex<moosicbox_stream_utils::http_range_source::HttpSourceTelemetry>>,
    >,
}

/// The sequencer entry for `item` (tagged `tag`, starting at `start`).
#[must_use]
pub fn sequenced(
    item: &MediaItem,
    tag: moosicbox_audio_pipeline::models::TrackTag,
    start: Duration,
    previous: Option<&MediaItem>,
    context: &TrackContext,
) -> SequencedTrack {
    SequencedTrack {
        tag,
        start,
        open: media_opener(item.clone(), context.clone()),
        // A continuous album stays gapless: no crossfade between its consecutive tracks.
        crossfade_into: !previous.is_some_and(|previous| same_album(previous, item)),
    }
}

/// Whether `a` and `b` are tracks of one album.
fn same_album(a: &MediaItem, b: &MediaItem) -> bool {
    match (a, b) {
        (MediaItem::Track(a), MediaItem::Track(b)) => a.album_id == b.album_id,
        _ => false,
    }
}

/// The local file `item`'s bytes are in, if they are local.
///
/// That's a library track scanned from a file. Videos have no local files (local video is a
/// later spec), so even a library video streams from the source it was added from.
#[must_use]
pub fn local_file(item: &MediaItem) -> Option<&str> {
    match item {
        MediaItem::Track(track) if matches!(track.track_source, TrackApiSource::Local) => {
            track.file.as_deref()
        }
        MediaItem::Track(_) | MediaItem::Video(_) => None,
    }
}

/// The length of the stream at `url`, when the server says, asking again as the stream
/// itself does while the server can't answer.
async fn stream_len(url: &str, headers: &[(String, String)]) -> Result<Option<u64>, PipelineError> {
    use moosicbox_stream_utils::{
        http_fetcher::probe_resource_len, http_range_source::reconnect_pause,
    };

    let mut attempt = 0;
    loop {
        let probe = probe_resource_len(url, headers);
        let error = match switchy_async::time::timeout(STALL_TIMEOUT, probe).await {
            Ok(Ok(len)) => return Ok(len),
            Ok(Err(error)) => error.to_string(),
            Err(_) => format!("no answer for {} s", STALL_TIMEOUT.as_secs()),
        };
        attempt += 1;
        if attempt > MAX_RECONNECTS {
            return Err(PipelineError::new(
                ErrorKind::Unreachable,
                format!("opening {url}: {error}"),
            ));
        }
        log::debug!("No length for {url} (attempt {attempt}): {error}");
        switchy_async::time::sleep(reconnect_pause(attempt)).await;
    }
}

/// What `opening` a track results in, given up as soon as the track isn't `wanted` any more.
async fn while_wanted<T>(
    wanted: &Wanted,
    opening: impl Future<Output = Result<T, PipelineError>>,
) -> Result<T, PipelineError> {
    let (over, opening) = (std::pin::pin!(wanted.over()), std::pin::pin!(opening));
    match futures::future::select(over, opening).await {
        futures::future::Either::Left(_) => Err(PipelineError::cancelled()),
        futures::future::Either::Right((opened, _)) => opened,
    }
}

/// Opens `item` at any position (see [`open_track`]).
///
/// Where it is comes from its origin and the playback type: the local file of a local item
/// played as files, otherwise the server stream of its source resolved at the context's
/// quality request.
#[must_use]
pub fn media_opener(item: MediaItem, context: TrackContext) -> TrackOpener {
    Arc::new(move |start, wanted: &Wanted| {
        let file = local_file(&item).filter(|_| {
            matches!(
                context.playback_type,
                crate::PlaybackType::File | crate::PlaybackType::Default
            )
        });
        let location = if let Some(file) = file {
            TrackLocation::File(file.to_string())
        } else {
            let (url, headers) = context
                .runtime
                .block_on(crate::get_media_url(
                    &item.media_ref(),
                    &context.player_source,
                    Some(&context.profile),
                    context.quality,
                    context.media_quality,
                    false,
                ))
                .map_err(|error| PipelineError::new(ErrorKind::Io, error.to_string()))?;
            let headers = headers.unwrap_or_default().into_iter().collect::<Vec<_>>();
            // Passed through, the source is the server's resource, of a known length;
            // a transcode or a time seek is streamed without one
            let len = if context.quality.format == AudioFormat::Source && start.is_zero() {
                context
                    .runtime
                    .block_on(while_wanted(wanted, stream_len(&url, &headers)))?
            } else {
                None
            };
            TrackLocation::Stream { url, headers, len }
        };
        let _runtime = context.runtime.enter();
        open_track_with_telemetry(
            &location,
            item.stream_format(),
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
    use moosicbox_music_models::Track;
    use moosicbox_video_models::Video;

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
        let flac = StreamFormat::from_audio_format(AudioFormat::Flac).unwrap();
        let mp3 = StreamFormat::from_audio_format(AudioFormat::Mp3).unwrap();
        // A transcode: the encoder's container.
        assert_eq!(
            served_extension(Some(&flac), AudioFormat::Mp3, zero),
            Some("mp3")
        );
        // Passed through: the source's own container.
        assert_eq!(
            served_extension(Some(&flac), AudioFormat::Source, zero),
            Some("flac")
        );
        // A time seek on the source format is a transcode to it.
        assert_eq!(
            served_extension(Some(&mp3), AudioFormat::Source, later),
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
        let track = MediaItem::Track(Track {
            format: Some(AudioFormat::Flac),
            sample_rate: Some(96_000),
            ..Track::default()
        });
        let source = PlaybackQuality::new(AudioFormat::Source);
        assert_eq!(playback_rate(&track, source), Some(96_000));
        assert_eq!(
            playback_rate(&track, PlaybackQuality::new(AudioFormat::Mp3)),
            None
        );
        assert_eq!(
            playback_rate(&MediaItem::Track(Track::default()), source),
            None
        );
        // A video's rate is its source's, unknown until it's resolved
        assert_eq!(
            playback_rate(&MediaItem::Video(Video::default()), source),
            None
        );
    }

    #[test]
    fn only_a_local_track_plays_from_its_file() {
        let local = MediaItem::Track(Track {
            file: Some("/music/a.flac".to_string()),
            track_source: TrackApiSource::Local,
            ..Track::default()
        });
        assert_eq!(local_file(&local), Some("/music/a.flac"));
        // Added from a source: streamed from it
        let added = MediaItem::Track(Track {
            file: Some("/music/a.flac".to_string()),
            track_source: TrackApiSource::Api(moosicbox_music_models::ApiSource::library()),
            ..Track::default()
        });
        assert_eq!(local_file(&added), None);
        // Videos have no local files, even in the library
        assert_eq!(local_file(&MediaItem::Video(Video::default())), None);
    }

    #[test]
    fn only_tracks_of_one_album_are_kept_gapless() {
        let track = |album: u64| {
            MediaItem::Track(Track {
                album_id: album.into(),
                ..Track::default()
            })
        };
        let video = MediaItem::Video(Video::default());
        assert!(same_album(&track(1), &track(1)));
        assert!(!same_album(&track(1), &track(2)));
        assert!(!same_album(&track(1), &video));
        assert!(!same_album(&video, &video));
    }

    #[test]
    fn a_video_source_passed_through_is_probed_as_its_container() {
        use moosicbox_music_api::models::{AudioCodec, VideoCodec, VideoStreamInfo};

        let webm = StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus)
            .with_video(VideoStreamInfo::new(VideoCodec::Vp9));
        assert_eq!(
            served_extension(Some(&webm), AudioFormat::Source, Duration::ZERO),
            Some("webm")
        );
        // Seeked, it's transcoded to Ogg Opus
        #[cfg(feature = "format-opus")]
        assert_eq!(
            served_extension(Some(&webm), AudioFormat::Source, Duration::from_secs(1)),
            Some("ogg")
        );
    }
}
