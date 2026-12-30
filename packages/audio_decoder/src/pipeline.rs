//! Demuxing and decoding as audio pipeline nodes (spec/audio-pipeline Phase 5).
//!
//! [`SymphoniaDemuxer`] is a [`Source`] reading a container (from a file, a
//! [`BlockingByteReader`], or any symphonia `MediaSource`) and producing compressed packets;
//! [`SymphoniaDecoder`] is a [`Processor`] turning those packets into pooled decoded audio.
//! Together they replace every legacy decode loop (`decode*`, `unsync`, and the player's
//! copy).
//!
//! * The end of stream is recognized by error kind, never by message text (K11).
//! * Seeks are frame accurate: the demuxer seeks the container (an Opus track from its
//!   pre-roll before the target), and the decoder drops every frame before the landing
//!   position the discontinuity announces. Containers that seek to a Cue point (`WebM`)
//!   land before the target, and their timestamps are coarser than a frame (milliseconds):
//!   after a seek the decoder positions what it decodes from the first packet's timestamp
//!   (snapped to the packet grid when that is within the timestamp's precision) and the
//!   exact frame counts after it, so the frames before the target are dropped exactly.
//! * Positions count the frames decoded: a stream whose first packet starts before zero
//!   without being trimmed (Opus in `WebM`, whose timestamps leave out the codec delay)
//!   starts at zero, so a seek lands where playing from the start would be at that time.
//! * A seek past the end of a stream of known length lands at its end; a seek the
//!   container finds nothing after (its end, when the length isn't known) ends the stream
//!   instead of failing it.
//! * Decoded audio is copied once, straight into pooled planar blocks (no allocation in
//!   steady state).
//! * Corrupt packets are skipped and counted per the decoder's [`ErrorPolicy`].

use std::{
    fs::File,
    num::NonZeroU32,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use bytes::Bytes;
use moosicbox_audio_pipeline::{
    BlockingByteReader, CodecPrivate, Data, Emitter, EncodedPacket, ErrorKind, ErrorPolicy,
    FormatInfo, Negotiated, PipelineError, Processor, Pull, Result, SeekTarget, Source, SourceCaps,
    StreamEvent, TrackInfo,
    models::{
        ChannelLayout, ChannelMask, Codec, Epoch, Format, MediaPos, NodeDescriptor, PacketFormat,
        PortKind, SampleFormat, StreamSpec, TrackTag,
    },
    segment::{processor_descriptor, source_descriptor},
};
use symphonia::core::{
    audio::{Channels, GenericAudioBufferRef, sample::SampleFormat as SymphoniaSampleFormat},
    codecs::{
        CodecParameters,
        audio::{AudioCodecParameters, AudioDecoder, CODEC_ID_NULL_AUDIO, well_known as codecs},
    },
    errors::Error as SymphoniaError,
    errors::SeekErrorKind,
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo, Track, TrackFlags, probe::Hint},
    io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions},
    meta::MetadataOptions,
    packet::Packet,
    units::{Duration as SymphoniaDuration, Timestamp},
};

use crate::{DecodeOptions, create_format_probe, options::make_decoder};

fn symphonia_error(kind: ErrorKind, error: SymphoniaError) -> PipelineError {
    PipelineError::from_source(kind, error)
}

/// What the demuxer hands the decoder alongside the packet format.
#[derive(Debug, Clone)]
pub struct DemuxedTrack {
    /// The container's track (codec parameters, time base).
    pub track: Track,
}

/// The pipeline codec for a symphonia codec id.
#[must_use]
pub fn codec_of(params: &AudioCodecParameters) -> Codec {
    let id = params.codec;
    if id == codecs::CODEC_ID_FLAC {
        Codec::Flac
    } else if id == codecs::CODEC_ID_MP3 {
        Codec::Mp3
    } else if id == codecs::CODEC_ID_AAC {
        Codec::Aac
    } else if id == codecs::CODEC_ID_OPUS {
        Codec::Opus
    } else if id == codecs::CODEC_ID_VORBIS {
        Codec::Vorbis
    } else if id == codecs::CODEC_ID_ALAC {
        Codec::Alac
    } else if id == codecs::CODEC_ID_AC3 {
        Codec::Ac3
    } else if (codecs::CODEC_ID_PCM_S32LE..=codecs::CODEC_ID_PCM_F64BE_PLANAR).contains(&id) {
        Codec::Pcm(sample_format_of(params))
    } else {
        Codec::Other
    }
}

const fn sample_format_of(params: &AudioCodecParameters) -> SampleFormat {
    match params.sample_format {
        Some(SymphoniaSampleFormat::U8 | SymphoniaSampleFormat::S8) => SampleFormat::U8,
        Some(SymphoniaSampleFormat::U16 | SymphoniaSampleFormat::S16) => SampleFormat::S16,
        Some(SymphoniaSampleFormat::U24 | SymphoniaSampleFormat::S24) => SampleFormat::S24,
        Some(SymphoniaSampleFormat::U32 | SymphoniaSampleFormat::S32) => SampleFormat::S32,
        Some(SymphoniaSampleFormat::F64) => SampleFormat::F64,
        Some(SymphoniaSampleFormat::F32) => SampleFormat::F32,
        None => match params.bits_per_sample {
            Some(8) => SampleFormat::U8,
            Some(16) => SampleFormat::S16,
            Some(24) => SampleFormat::S24,
            Some(32) => SampleFormat::S32,
            _ => SampleFormat::F32,
        },
    }
}

/// The pipeline layout of symphonia's channels: by speaker when they have positions (the
/// first 18 bits, and the channel order, are WAVE's in both), by count otherwise.
fn layout_of(channels: &Channels) -> ChannelLayout {
    let count = u16::try_from(channels.count()).unwrap_or(u16::MAX);
    match channels {
        Channels::Positioned(positions) => u32::try_from(positions.bits())
            .ok()
            .filter(|bits| bits >> 18 == 0)
            .map_or(ChannelLayout::Discrete(count), |bits| {
                ChannelLayout::from_mask(ChannelMask::from_bits(bits))
            }),
        _ => ChannelLayout::from_count(count),
    }
}

/// The decoded stream spec a track announces (rate and channels may be refined by the
/// first decoded packet).
fn spec_of(params: &AudioCodecParameters) -> Result<StreamSpec> {
    let sample_rate = params.sample_rate.ok_or_else(|| {
        PipelineError::new(ErrorKind::Unsupported, "the track has no sample rate")
    })?;
    Ok(StreamSpec::new(
        sample_rate,
        params
            .channels
            .as_ref()
            .map_or(ChannelLayout::Stereo, layout_of),
        sample_format_of(params),
    ))
}

fn audio_params(track: &Track) -> Option<&AudioCodecParameters> {
    track.codec_params.as_ref().and_then(CodecParameters::audio)
}

fn is_supported_audio(track: &Track) -> bool {
    audio_params(track).is_some_and(|params| params.codec != CODEC_ID_NULL_AUDIO)
}

/// The audio track to play: the first playable audio track the container flags as the
/// default, else its first playable audio track. Video, subtitle, and other tracks are
/// skipped wherever they are, so a video container never fails because of them.
fn default_audio_track(tracks: &[Track]) -> Option<&Track> {
    tracks
        .iter()
        .filter(|track| is_supported_audio(track))
        .find(|track| track.flags.contains(TrackFlags::DEFAULT))
        .or_else(|| tracks.iter().find(|track| is_supported_audio(track)))
}

/// Timestamp `ts` (in `track`'s time base) as frames at `rate`, clamped at 0.
fn ts_to_frames(ts: i64, track: &Track, rate: NonZeroU32) -> u64 {
    let (numer, denom) = track.time_base.map_or_else(
        || (1, rate.get()),
        |base| (base.numer.get(), base.denom.get()),
    );
    let frames = i128::from(ts) * i128::from(numer) * i128::from(rate.get()) / i128::from(denom);
    u64::try_from(frames.max(0)).unwrap_or(u64::MAX)
}

/// Position `pos` as a timestamp in `track`'s time base (frames at `rate` when it has
/// none), the inverse of [`ts_to_frames`], rounded up so a seek never lands before `pos`.
fn frames_to_ts(pos: MediaPos, track: &Track, rate: NonZeroU32) -> i64 {
    let (numer, denom) = track.time_base.map_or_else(
        || (1, rate.get()),
        |base| (base.numer.get(), base.denom.get()),
    );
    let scaled = i128::from(pos.frames()) * i128::from(denom);
    let per = i128::from(numer) * i128::from(pos.rate().get());
    i64::try_from((scaled + per - 1) / per).unwrap_or(i64::MAX)
}

/// How long before a seek target an Opus stream is decoded from, so the decoder converges
/// on the target's audio (RFC 7845 §4.6 recommends at least 80 ms of pre-roll).
pub const OPUS_SEEK_PRE_ROLL: std::time::Duration = std::time::Duration::from_millis(80);

/// The short name of symphonia's Matroska (and `WebM`) reader.
const MATROSKA_READER: &str = "matroska";

/// Reads a container and emits its audio track's compressed packets.
pub struct SymphoniaDemuxer {
    input: Option<Box<dyn MediaSource>>,
    /// The upstream failure the input's reads hit, when reading an upstream segment.
    upstream: Option<UpstreamFailure>,
    hint: Hint,
    track_index: Option<usize>,
    reader: Option<Box<dyn FormatReader>>,
    track: Option<Track>,
    rate: NonZeroU32,
    tag: TrackTag,
    announced: bool,
    seekable: bool,
    name: String,
    /// A packet read ahead (the first, read to find the stream's origin), emitted next.
    pending: Option<Packet>,
    /// The first packet's timestamp when it starts before zero with nothing to trim it
    /// (else zero): positions are counted from it.
    origin: i64,
    /// Where reading stands after the last seek.
    state: ReadState,
}

/// Where a [`SymphoniaDemuxer`] reading stands after its last seek.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadState {
    /// Reading packets.
    Reading,
    /// A seek landed and nothing was read since: the packet the reader found is still
    /// buffered in it.
    Seeked,
    /// A seek found nothing after its target: the stream has ended.
    Ended,
}

impl SymphoniaDemuxer {
    /// A demuxer over any symphonia media source, with a format `hint` (file extension or
    /// MIME type).
    #[must_use]
    pub fn new(input: Box<dyn MediaSource>, hint: Hint) -> Self {
        let seekable = input.is_seekable();
        Self {
            input: Some(input),
            upstream: None,
            hint,
            track_index: None,
            reader: None,
            track: None,
            rate: NonZeroU32::MIN,
            tag: TrackTag::default(),
            announced: false,
            seekable,
            name: "stream".to_string(),
            pending: None,
            origin: 0,
            state: ReadState::Reading,
        }
    }

    /// A demuxer reading the file at `path` (the extension is the format hint).
    ///
    /// # Errors
    ///
    /// * If the file cannot be opened
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let mut hint = Hint::new();
        if let Some(extension) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(extension);
        }
        let mut demuxer = Self::new(Box::new(File::open(path)?), hint);
        demuxer.name = path.display().to_string();
        Ok(demuxer)
    }

    /// A demuxer reading an upstream segment's bytes.
    #[must_use]
    pub fn from_reader(reader: BlockingByteReader, hint: Hint) -> Self {
        let upstream = UpstreamFailure::default();
        let mut demuxer = Self::new(
            Box::new(ReaderSource {
                reader,
                upstream: upstream.clone(),
            }),
            hint,
        );
        demuxer.upstream = Some(upstream);
        demuxer.seekable = true;
        demuxer
    }

    /// Plays the container's track at `index` instead of its default audio track.
    #[must_use]
    pub const fn with_track(mut self, index: usize) -> Self {
        self.track_index = Some(index);
        self
    }

    /// Tags the stream as track `tag`.
    #[must_use]
    pub const fn with_tag(mut self, tag: TrackTag) -> Self {
        self.tag = tag;
        self
    }

    fn select_track(&mut self) -> Result<FormatInfo> {
        let reader = self
            .reader
            .as_ref()
            .ok_or_else(|| PipelineError::new(ErrorKind::Internal, "not probed"))?;
        let tracks = reader.tracks();
        let track = self
            .track_index
            .and_then(|index| tracks.get(index))
            .or_else(|| default_audio_track(tracks))
            .ok_or_else(|| PipelineError::new(ErrorKind::Unsupported, "no supported audio track"))?
            .clone();
        let params = audio_params(&track)
            .ok_or_else(|| PipelineError::new(ErrorKind::Unsupported, "not an audio track"))?;
        let spec = spec_of(params)?;
        self.rate = NonZeroU32::new(spec.sample_rate)
            .ok_or_else(|| PipelineError::new(ErrorKind::Unsupported, "sample rate 0"))?;
        let format = PacketFormat {
            codec: codec_of(params),
            spec,
            frames_per_packet: params
                .max_frames_per_packet
                .and_then(|frames| u32::try_from(frames).ok()),
        };
        self.track = Some(track.clone());
        Ok(FormatInfo::new(Format::Packets(format))
            .with_private(CodecPrivate::new(DemuxedTrack { track })))
    }

    fn duration(&self) -> Option<MediaPos> {
        let track = self.track.as_ref()?;
        track
            .num_frames
            .map(|frames| MediaPos::new(frames, self.rate))
    }
}

impl SymphoniaDemuxer {
    /// Why probing failed: the upstream failure its reads hit (which the probe may have
    /// taken for the end of the stream), else an unsupported stream.
    fn probe_error(&self, error: SymphoniaError) -> PipelineError {
        self.upstream
            .as_ref()
            .and_then(UpstreamFailure::get)
            .unwrap_or_else(|| symphonia_error(ErrorKind::Unsupported, error))
    }

    /// Reads the first packet ahead, to count positions from it when it starts before
    /// zero without being trimmed.
    fn read_origin(&mut self) -> Result<()> {
        let (Some(reader), Some(track)) = (&mut self.reader, &self.track) else {
            return Err(PipelineError::new(ErrorKind::Internal, "not started"));
        };
        loop {
            match reader.next_packet() {
                Ok(Some(packet)) if packet.track_id == track.id => {
                    // Before zero with no delay the decoder could trim it by: a container
                    // whose timestamps leave the codec delay out (Matroska's Opus). Ogg
                    // states its pre-skip as the track's delay instead.
                    if packet.pts.get() < 0
                        && packet.trim_start.get() == 0
                        && track.delay.unwrap_or(0) == 0
                    {
                        self.origin = packet.pts.get();
                    }
                    self.pending = Some(packet);
                    return Ok(());
                }
                Ok(Some(_)) => {}
                // Empty, or read when it's pulled.
                Ok(None) | Err(_) => return Ok(()),
            }
        }
    }

    /// `packet` as the pipeline's packet, positioned from the stream's origin.
    fn encoded(&self, packet: Packet) -> Result<EncodedPacket> {
        let track = self
            .track
            .as_ref()
            .ok_or_else(|| PipelineError::new(ErrorKind::Internal, "not started"))?;
        Ok(EncodedPacket {
            pts: MediaPos::new(
                ts_to_frames(
                    packet.pts.get().saturating_sub(self.origin),
                    track,
                    self.rate,
                ),
                self.rate,
            ),
            duration: u32::try_from(packet.dur.get()).unwrap_or(u32::MAX),
            trim_start: u32::try_from(packet.trim_start.get()).unwrap_or(u32::MAX),
            trim_end: u32::try_from(packet.trim_end.get()).unwrap_or(u32::MAX),
            keyframe: true,
            epoch: Epoch::INITIAL,
            track: self.tag,
            data: Bytes::from(Vec::from(packet.data)),
        })
    }
}

/// The first upstream failure a [`ReaderSource`] hit, shared with its demuxer.
///
/// Symphonia's probe takes a failed read for the end of the stream and reports that it
/// found no format, so the demuxer looks here for what really went wrong.
#[derive(Debug, Clone, Default)]
struct UpstreamFailure(Arc<Mutex<Option<PipelineError>>>);

impl UpstreamFailure {
    /// Remembers the upstream failure `result` carries, if it is the first.
    fn record<T>(&self, result: std::io::Result<T>) -> std::io::Result<T> {
        if let Err(error) = &result
            && let Some(failure) = error
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<PipelineError>())
        {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert_with(|| failure.clone());
        }
        result
    }

    fn get(&self) -> Option<PipelineError> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// `MediaSource` over a [`BlockingByteReader`].
struct ReaderSource {
    reader: BlockingByteReader,
    upstream: UpstreamFailure,
}

impl std::io::Read for ReaderSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.upstream.record(self.reader.read(buf))
    }
}

impl std::io::Seek for ReaderSource {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        self.upstream.record(self.reader.seek(pos))
    }
}

impl MediaSource for ReaderSource {
    fn is_seekable(&self) -> bool {
        self.reader.can_seek()
    }

    fn byte_len(&self) -> Option<u64> {
        self.reader.len()
    }
}

impl Source for SymphoniaDemuxer {
    fn descriptor(&self) -> NodeDescriptor {
        source_descriptor("symphonia_demuxer", PortKind::Packets).with_config("input", &self.name)
    }

    fn start(&mut self) -> Result<FormatInfo> {
        let input = self
            .input
            .take()
            .ok_or_else(|| PipelineError::new(ErrorKind::Internal, "started twice"))?;
        let stream = MediaSourceStream::new(input, MediaSourceStreamOptions::default());
        let reader = create_format_probe()
            .probe(
                &self.hint,
                stream,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|error| self.probe_error(error))?;
        self.reader = Some(reader);
        let format = self.select_track()?;
        self.read_origin()?;
        Ok(format)
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        if !self.announced {
            self.announced = true;
            out.emit_event(StreamEvent::Track(TrackInfo {
                tag: self.tag,
                duration: self.duration(),
            }))?;
        }
        if self.state == ReadState::Ended {
            return Ok(Pull::End);
        }
        if let Some(packet) = self.pending.take() {
            let encoded = self.encoded(packet)?;
            out.emit(Data::Packet(encoded))?;
            return Ok(Pull::More);
        }
        loop {
            let (Some(reader), Some(track)) = (&mut self.reader, &self.track) else {
                return Err(PipelineError::new(ErrorKind::Internal, "not started"));
            };
            let next = reader.next_packet();
            self.state = ReadState::Reading;
            match next {
                Ok(None) => return Ok(Pull::End),
                Ok(Some(packet)) => {
                    if packet.track_id != track.id {
                        continue;
                    }
                    let encoded = self.encoded(packet)?;
                    out.emit(Data::Packet(encoded))?;
                    return Ok(Pull::More);
                }
                Err(SymphoniaError::ResetRequired) => break,
                Err(SymphoniaError::IoError(error))
                    if error.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    // The container ended (some formats report their end this way). K11.
                    return Ok(Pull::End);
                }
                Err(SymphoniaError::IoError(error)) => {
                    return Err(PipelineError::from_source(ErrorKind::Io, error));
                }
                Err(error) => return Err(symphonia_error(ErrorKind::Decode, error)),
            }
        }
        // The reader needs its track selected again.
        let format = self.select_track()?;
        out.emit_event(StreamEvent::Format(format))?;
        Ok(Pull::More)
    }

    fn seek(&mut self, to: SeekTarget) -> Result<MediaPos> {
        let (Some(reader), Some(track)) = (&mut self.reader, &self.track) else {
            return Err(PipelineError::new(ErrorKind::Internal, "not started"));
        };
        let rate = self.rate;
        let target = match to {
            SeekTarget::Time(time) => MediaPos::from_duration(time, rate),
            SeekTarget::Position(pos) => pos.rescale(rate),
            SeekTarget::Byte(_) => {
                return Err(PipelineError::new(
                    ErrorKind::Unsupported,
                    "a demuxer seeks by time",
                ));
            }
        };
        // At or past the end of a stream of known length: it ends there, with nothing to
        // ask the reader for (some fail at the very end, and fail every seek after).
        // (A fragmented MP4 whose `moov` lists no samples states a length of zero.)
        if let Some(frames) = track.num_frames.filter(|&frames| frames > 0)
            && target.frames() >= frames
        {
            self.pending = None;
            self.state = ReadState::Ended;
            return Ok(MediaPos::new(frames, rate));
        }
        // Matroska's reader keeps the packet the last seek found buffered until it is read,
        // and would hand it out first after this seek (symphonia 0.6.1 doesn't clear its
        // frame buffer on a seek): read it now. Other readers haven't read it yet.
        if self.state == ReadState::Seeked && reader.format_info().short_name == MATROSKA_READER {
            let _ = reader.next_packet();
        }
        self.state = ReadState::Reading;
        self.pending = None;
        let pre_roll =
            if audio_params(track).is_some_and(|params| params.codec == codecs::CODEC_ID_OPUS) {
                MediaPos::from_duration(OPUS_SEEK_PRE_ROLL, rate).frames()
            } else {
                0
            };
        let from = MediaPos::new(target.frames().saturating_sub(pre_roll), rate);
        let ts = (frames_to_ts(from, track, rate) + self.origin).max(0);
        match reader.seek(
            SeekMode::Accurate,
            SeekTo::Timestamp {
                ts: Timestamp::new(ts),
                track_id: track.id,
            },
        ) {
            Ok(_) => self.state = ReadState::Seeked,
            // Nothing after the target: the stream ends there.
            Err(SymphoniaError::SeekError(SeekErrorKind::OutOfRange)) => {
                self.state = ReadState::Ended;
            }
            Err(error) => return Err(symphonia_error(ErrorKind::Seek, error)),
        }
        Ok(target)
    }

    fn capabilities(&self) -> SourceCaps {
        SourceCaps {
            seekable: self.seekable,
            duration: self.duration(),
            byte_len: None,
            live: false,
        }
    }
}

/// Decodes compressed packets into pooled decoded audio.
pub struct SymphoniaDecoder {
    options: DecodeOptions,
    policy: ErrorPolicy,
    decoder: Option<Box<dyn AudioDecoder>>,
    track: Option<Track>,
    spec: Option<StreamSpec>,
    rate: NonZeroU32,
    /// Frames before this position are dropped (after a seek).
    skip_until: Option<u64>,
    /// While dropping: where the next decoded packet starts, counted in exact frames from
    /// the first packet after the seek.
    cursor: Option<u64>,
    /// How far (in frames) a timestamp may be from where its packet really starts, when
    /// the container's timestamps are coarser than a frame (`WebM`'s milliseconds).
    tolerance: Option<u64>,
    consecutive_errors: u32,
}

impl Default for SymphoniaDecoder {
    fn default() -> Self {
        Self::new(DecodeOptions::default())
    }
}

impl SymphoniaDecoder {
    /// A decoder with `options` (gapless trimming, verification, Opus backend).
    #[must_use]
    pub fn new(options: DecodeOptions) -> Self {
        Self {
            options,
            policy: ErrorPolicy::default(),
            decoder: None,
            track: None,
            spec: None,
            rate: NonZeroU32::MIN,
            skip_until: None,
            cursor: None,
            tolerance: None,
            consecutive_errors: 0,
        }
    }

    /// What to do with packets that fail to decode.
    #[must_use]
    pub const fn with_error_policy(mut self, policy: ErrorPolicy) -> Self {
        self.policy = policy;
        self
    }
}

impl Processor for SymphoniaDecoder {
    fn descriptor(&self) -> NodeDescriptor {
        processor_descriptor("symphonia_decoder", PortKind::Packets, PortKind::Pcm)
            .with_config("gapless", &self.options.decoder.gapless)
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        let Format::Packets(format) = &input.format else {
            return Err(PipelineError::new(
                ErrorKind::Negotiation,
                format!("a decoder takes packets, got {:?}", input.format),
            ));
        };
        let track = input
            .private
            .as_ref()
            .and_then(|private| private.downcast_ref::<DemuxedTrack>())
            .ok_or_else(|| {
                PipelineError::new(
                    ErrorKind::Negotiation,
                    "a decoder needs the demuxer's track parameters",
                )
            })?
            .track
            .clone();
        let decoder = make_decoder(&track, self.options)
            .map_err(|e| PipelineError::new(ErrorKind::Unsupported, format!("{e}")))?;
        self.rate = NonZeroU32::new(format.spec.sample_rate)
            .ok_or_else(|| PipelineError::new(ErrorKind::Unsupported, "sample rate 0"))?;
        self.tolerance = timestamp_tolerance(&track, self.rate);
        self.decoder = Some(decoder);
        self.track = Some(track);
        self.spec = Some(format.spec);
        Ok(Negotiated::Output(FormatInfo::new(Format::Pcm(
            format.spec,
        ))))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Packet(encoded) = data else {
            return Err(PipelineError::new(
                ErrorKind::Internal,
                "a decoder received non-packet data",
            ));
        };
        let (Some(decoder), Some(track)) = (&mut self.decoder, &self.track) else {
            return Err(PipelineError::new(ErrorKind::Internal, "not negotiated"));
        };
        let mut packet = Packet::new(
            track.id,
            Timestamp::new(i64::try_from(encoded.pts.frames()).unwrap_or(i64::MAX)),
            SymphoniaDuration::new(u64::from(encoded.duration)),
            Vec::from(encoded.data).into_boxed_slice(),
        );
        packet.trim_start = SymphoniaDuration::new(u64::from(encoded.trim_start));
        packet.trim_end = SymphoniaDuration::new(u64::from(encoded.trim_end));
        let gapless = self.options.decoder.gapless;
        // Trimmed, a packet's audio starts after what is trimmed, except at the very start
        // of the stream: what the first packet trims (an encoder's delay, Opus's
        // pre-skip) is before zero, and what's left starts at zero.
        let pts = encoded.pts.frames()
            + if gapless && encoded.pts.frames() > 0 {
                u64::from(encoded.trim_start)
            } else {
                0
            };
        match decoder.decode(&packet) {
            Ok(buffer) => {
                self.consecutive_errors = 0;
                // `buffer` borrows the decoder, so emit through a function that takes only
                // the other fields it needs.
                emit_decoded(
                    &buffer,
                    pts,
                    &mut self.spec,
                    self.rate,
                    &mut Skip {
                        until: &mut self.skip_until,
                        cursor: &mut self.cursor,
                        tolerance: self.tolerance,
                    },
                    out,
                )
            }
            Err(SymphoniaError::DecodeError(message)) => {
                self.consecutive_errors += 1;
                match self.policy {
                    ErrorPolicy::SkipPacket { max_consecutive }
                        if self.consecutive_errors <= max_consecutive =>
                    {
                        out.stats().record_recovered_error(message);
                        Ok(())
                    }
                    _ => Err(PipelineError::new(ErrorKind::Decode, message)),
                }
            }
            Err(SymphoniaError::ResetRequired) => {
                let track = track.clone();
                self.decoder = Some(
                    make_decoder(&track, self.options)
                        .map_err(|e| PipelineError::new(ErrorKind::Decode, format!("{e}")))?,
                );
                Ok(())
            }
            Err(error) => Err(symphonia_error(ErrorKind::Decode, error)),
        }
    }

    fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
        if let StreamEvent::Discontinuity { at, .. } = event {
            if let Some(decoder) = &mut self.decoder {
                decoder.reset();
            }
            self.skip_until = at.map(|pos| pos.rescale(self.rate).frames());
            self.cursor = None;
            self.consecutive_errors = 0;
        }
        out.emit_event(event.clone())
    }
}

/// How far a packet's timestamp may be from where it really starts, in frames at `rate`:
/// two of the track's timestamp ticks (the muxer's rounding and the codec delay's) when a
/// tick is longer than a frame, `None` when timestamps are frame exact.
fn timestamp_tolerance(track: &Track, rate: NonZeroU32) -> Option<u64> {
    let base = track.time_base?;
    let per_tick = u64::from(base.numer.get()).saturating_mul(u64::from(rate.get()))
        / u64::from(base.denom.get());
    (per_tick > 1).then(|| per_tick.saturating_mul(2))
}

/// Where a packet decoded to `frames` frames at timestamp `pts` starts: on the packet
/// grid (a multiple of `frames` from the stream's start) when that is within `tolerance`
/// of `pts`, as it is for a codec of fixed packet length whose container rounds its
/// timestamps; `pts` otherwise.
fn snapped(pts: u64, frames: u64, tolerance: Option<u64>) -> u64 {
    let Some(tolerance) = tolerance.filter(|_| frames > 0) else {
        return pts;
    };
    let grid = (pts + frames / 2) / frames * frames;
    if grid.abs_diff(pts) <= tolerance {
        grid
    } else {
        pts
    }
}

/// What the decoder drops after a seek: the frames before `until`, positioned from
/// `cursor` (see [`SymphoniaDecoder`]'s fields).
struct Skip<'a> {
    until: &'a mut Option<u64>,
    cursor: &'a mut Option<u64>,
    tolerance: Option<u64>,
}

/// Copies a decoded buffer into a pooled block and emits it, announcing a format change
/// first and dropping frames before a seek target.
fn emit_decoded(
    decoded: &GenericAudioBufferRef<'_>,
    pts: u64,
    current_spec: &mut Option<StreamSpec>,
    rate: NonZeroU32,
    skip: &mut Skip<'_>,
    out: &mut Emitter<'_>,
) -> Result<()> {
    let frames = decoded.frames();
    if frames == 0 {
        return Ok(());
    }
    // After a seek, packets are positioned from the first one's timestamp and the exact
    // frame counts decoded since, not each one's own (rounded) timestamp.
    let pts = if skip.until.is_some() {
        let pos = skip
            .cursor
            .unwrap_or_else(|| snapped(pts, frames as u64, skip.tolerance));
        *skip.cursor = Some(pos + frames as u64);
        pos
    } else {
        pts
    };
    let source_format = current_spec.map_or(SampleFormat::F32, |spec| spec.source_format);
    let spec = StreamSpec::new(
        decoded.spec().rate(),
        layout_of(decoded.spec().channels()),
        source_format,
    );
    if *current_spec != Some(spec) {
        *current_spec = Some(spec);
        out.emit_event(StreamEvent::Format(FormatInfo::new(Format::Pcm(spec))))?;
    }
    if let Some(target) = *skip.until
        && target.saturating_sub(pts) >= frames as u64
    {
        // Wholly before the target.
        return Ok(());
    }
    let mut block = out.pool().block(spec, frames, MediaPos::new(pts, rate));
    {
        let mut planes: [&mut [f32]; 8] = Default::default();
        let count = block.channels().min(planes.len());
        for (slot, plane) in planes.iter_mut().zip(block.planes_mut()) {
            *slot = plane;
        }
        decoded.copy_to_slice_planar(&mut planes[..count]);
    }
    if let Some(target) = skip.until.take() {
        *skip.cursor = None;
        let start = usize::try_from(target.saturating_sub(pts)).unwrap_or(usize::MAX);
        block.trim_start(start);
    }
    out.emit(Data::Pcm(block))
}

/// What [`probe`] found: the audio track's packet format and duration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// The codec and the decoded signal it carries.
    pub format: PacketFormat,
    /// The track's duration, when the container states it.
    pub duration: Option<MediaPos>,
}

/// Probes a container: its audio track's codec, decoded format, and duration.
///
/// # Errors
///
/// * If the container is not recognized or has no supported audio track
pub fn probe(input: Box<dyn MediaSource>, hint: Hint) -> Result<Probe> {
    let mut demuxer = SymphoniaDemuxer::new(input, hint);
    let info = demuxer.start()?;
    let Format::Packets(format) = info.format else {
        return Err(PipelineError::new(
            ErrorKind::Internal,
            "a demuxer announced a non-packet format",
        ));
    };
    Ok(Probe {
        format,
        duration: demuxer.duration(),
    })
}

/// Probes the file at `path`; see [`probe`].
///
/// # Errors
///
/// * If the file cannot be opened, or see [`probe`]
pub fn probe_file(path: impl AsRef<Path>) -> Result<Probe> {
    let mut demuxer = SymphoniaDemuxer::open(path)?;
    let info = demuxer.start()?;
    let Format::Packets(format) = info.format else {
        return Err(PipelineError::new(
            ErrorKind::Internal,
            "a demuxer announced a non-packet format",
        ));
    };
    Ok(Probe {
        format,
        duration: demuxer.duration(),
    })
}

#[cfg(test)]
mod tests {
    use moosicbox_audio_pipeline::models::{ChannelLayout, Codec, SampleFormat};

    use super::*;

    fn fixture(name: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../audio_pipeline/test_fixtures")
            .join(name)
    }

    #[test]
    fn probing_reports_codec_spec_and_duration() {
        let flac = probe_file(fixture("chirp_s24_96000_stereo.flac")).unwrap();
        assert_eq!(flac.format.codec, Codec::Flac);
        assert_eq!(
            flac.format.spec,
            StreamSpec::new(96_000, ChannelLayout::Stereo, SampleFormat::S24)
        );
        assert_eq!(flac.duration.map(MediaPos::frames), Some(96_000));

        let mono = probe_file(fixture("sine_s16_48000_mono.flac")).unwrap();
        assert_eq!(mono.format.spec.channels, ChannelLayout::Mono);

        let mp3 = probe_file(fixture("sine_44100_stereo_cbr320.mp3")).unwrap();
        assert_eq!(mp3.format.codec, Codec::Mp3);
        assert_eq!(mp3.duration.map(MediaPos::frames), Some(88_200));

        let wav = probe_file(fixture("sine_s16_48000_5_1.wav")).unwrap();
        assert_eq!(wav.format.codec, Codec::Pcm(SampleFormat::S16));
        assert_eq!(wav.format.spec.channels, ChannelLayout::Surround5_1);
    }

    #[test]
    fn layouts_keep_symphonias_speakers() {
        use symphonia::core::audio::layouts::{
            CHANNEL_LAYOUT_5P1_SIDE, CHANNEL_LAYOUT_OGG_5P0, CHANNEL_LAYOUT_OGG_6P1,
        };
        for (channels, layout) in [
            (CHANNEL_LAYOUT_5P1_SIDE, ChannelLayout::Surround5_1),
            (
                CHANNEL_LAYOUT_OGG_5P0,
                ChannelLayout::Positioned(ChannelMask::SURROUND_5_0),
            ),
            (
                CHANNEL_LAYOUT_OGG_6P1,
                ChannelLayout::Positioned(ChannelMask::SURROUND_6_1),
            ),
            (Channels::Discrete(5), ChannelLayout::Discrete(5)),
        ] {
            assert_eq!(layout_of(&channels), layout);
        }
    }

    fn track(id: u32, params: Option<CodecParameters>, default: bool) -> Track {
        let mut track = Track::new(id);
        if let Some(params) = params {
            track.with_codec_params(params);
        }
        if default {
            track.flags |= TrackFlags::DEFAULT;
        }
        track
    }

    fn audio(codec: symphonia::core::codecs::audio::AudioCodecId) -> CodecParameters {
        let mut params = AudioCodecParameters::new();
        params.for_codec(codec).with_sample_rate(48_000);
        CodecParameters::Audio(params)
    }

    fn video() -> CodecParameters {
        CodecParameters::Video(symphonia::core::codecs::video::VideoCodecParameters::default())
    }

    fn picked(tracks: &[Track]) -> Option<u32> {
        default_audio_track(tracks).map(|track| track.id)
    }

    #[test]
    fn the_default_audio_track_is_picked_among_mixed_tracks() {
        // A flagged audio track wins over an earlier unflagged one, past a flagged video.
        let tracks = [
            track(0, Some(video()), true),
            track(1, Some(audio(codecs::CODEC_ID_AAC)), false),
            track(2, Some(audio(codecs::CODEC_ID_OPUS)), true),
        ];
        assert_eq!(picked(&tracks), Some(2));
        // Without a flagged audio track, the first playable audio track.
        let tracks = [
            track(0, Some(video()), true),
            track(1, None, false),
            track(2, Some(audio(CODEC_ID_NULL_AUDIO)), true),
            track(3, Some(audio(codecs::CODEC_ID_AAC)), false),
            track(4, Some(audio(codecs::CODEC_ID_OPUS)), false),
        ];
        assert_eq!(picked(&tracks), Some(3));
    }

    #[test]
    fn a_container_without_playable_audio_has_no_default_track() {
        assert_eq!(picked(&[]), None);
        assert_eq!(
            picked(&[
                track(0, Some(video()), true),
                track(1, Some(audio(CODEC_ID_NULL_AUDIO)), true),
                track(2, None, true),
            ]),
            None
        );
    }

    #[test]
    fn probing_garbage_is_an_unsupported_error() {
        let error =
            probe(Box::new(std::io::Cursor::new(vec![0u8; 1024])), Hint::new()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
    }

    #[test]
    fn a_probe_cut_off_by_an_upstream_failure_reports_the_failure() {
        // Symphonia's probe takes the failed read for the end of the stream and finds no
        // format in it; the demuxer reports why the stream ended instead.
        let queue = Arc::new(moosicbox_audio_pipeline::queue::BoundedQueue::new(
            moosicbox_audio_pipeline::models::QueueId(0),
            moosicbox_audio_pipeline::models::CostUnit::Bytes,
            1 << 16,
        ));
        queue.fail(PipelineError::new(ErrorKind::Io, "connection reset"));
        let mut demuxer = SymphoniaDemuxer::from_reader(
            BlockingByteReader::new(Arc::clone(&queue), None),
            Hint::new(),
        );
        let error = demuxer.start().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Io, "{error}");
        assert_eq!(error.message, "connection reset");
    }

    /// Decoded interleaved samples of `name`, after seeking to frame `seek`.
    fn decode_from(name: &str, seek: Option<u64>) -> Vec<f32> {
        use moosicbox_audio_pipeline::{Chain, nodes::CaptureSink};
        let mut chain = Chain::new(SymphoniaDemuxer::open(fixture(name)).unwrap());
        chain.push(SymphoniaDecoder::default());
        let (sink, captured) = CaptureSink::new(PortKind::Pcm);
        let mut segment = chain.into_segment(sink).unwrap();
        if let Some(frame) = seek {
            let rate = NonZeroU32::new(44_100).unwrap();
            segment
                .seek(SeekTarget::Position(MediaPos::new(frame, rate)), Epoch(1))
                .unwrap();
        }
        segment.run_to_end().unwrap();
        captured.take_interleaved()
    }

    #[test]
    fn coarse_timestamps_snap_to_the_packet_grid_within_their_precision() {
        let rate = NonZeroU32::new(48_000).unwrap();
        let mut webm = Track::new(1);
        webm.with_time_base(symphonia::core::units::TimeBase::new(
            NonZeroU32::MIN,
            NonZeroU32::new(1_000).unwrap(),
        ));
        // Milliseconds at 48 kHz: 48 frames a tick, two ticks of slack.
        assert_eq!(timestamp_tolerance(&webm, rate), Some(96));
        let mut exact = Track::new(1);
        exact.with_time_base(symphonia::core::units::TimeBase::new(NonZeroU32::MIN, rate));
        assert_eq!(timestamp_tolerance(&exact, rate), None);
        assert_eq!(timestamp_tolerance(&Track::new(1), rate), None);

        // itag 251's packet 196 says 3 921 ms (188 208 frames); it starts at 196 x 960.
        assert_eq!(snapped(188_208, 960, Some(96)), 188_160);
        assert_eq!(snapped(188_112, 960, Some(96)), 188_160);
        // Too far from the grid to be rounding (a packet of another length): kept.
        assert_eq!(snapped(188_400, 960, Some(96)), 188_400);
        // Exact timestamps are never moved.
        assert_eq!(snapped(188_208, 960, None), 188_208);
        assert_eq!(snapped(0, 960, Some(96)), 0);
        assert_eq!(snapped(17, 0, Some(96)), 17);
    }

    /// A frame position is exact: through seconds, 1003 frames at 44.1 kHz rounds to a
    /// whole nanosecond count just short of it and landed on frame 1002.
    #[test]
    fn position_seeks_land_on_the_exact_frame() {
        let name = "sine_s16_44100_stereo.flac";
        let full = decode_from(name, None);
        for frame in [1_003_u64, 44_103, 66_150] {
            let sought = decode_from(name, Some(frame));
            let start = usize::try_from(frame).unwrap() * 2;
            assert_eq!(sought.len(), full.len() - start, "frame {frame}");
            assert!(sought == full[start..], "frame {frame}");
        }
    }
}
