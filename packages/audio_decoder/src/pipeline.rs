//! Demuxing and decoding as audio pipeline nodes (spec/audio-pipeline Phase 5).
//!
//! [`SymphoniaDemuxer`] is a [`Source`] reading a container (from a file, a
//! [`BlockingByteReader`], or any symphonia `MediaSource`) and producing compressed packets;
//! [`SymphoniaDecoder`] is a [`Processor`] turning those packets into pooled decoded audio.
//! Together they replace every legacy decode loop (`decode*`, `unsync`, and the player's
//! copy).
//!
//! * The end of stream is recognized by error kind, never by message text (K11).
//! * Seeks are frame accurate: the demuxer seeks the container, and the decoder drops every
//!   frame before the landing position the discontinuity announces.
//! * Decoded audio is copied once, straight into pooled planar blocks (no allocation in
//!   steady state).
//! * Corrupt packets are skipped and counted per the decoder's [`ErrorPolicy`].

use std::{fs::File, num::NonZeroU32, path::Path};

use bytes::Bytes;
use moosicbox_audio_pipeline::{
    BlockingByteReader, CodecPrivate, Data, Emitter, EncodedPacket, ErrorKind, ErrorPolicy,
    FormatInfo, Negotiated, PipelineError, Processor, Pull, Result, SeekTarget, Source, SourceCaps,
    StreamEvent, TrackInfo,
    models::{
        ChannelLayout, Codec, Epoch, Format, MediaPos, NodeDescriptor, PacketFormat, PortKind,
        SampleFormat, StreamSpec, TrackTag,
    },
    segment::{processor_descriptor, source_descriptor},
};
use symphonia::core::{
    audio::{GenericAudioBufferRef, sample::SampleFormat as SymphoniaSampleFormat},
    codecs::{
        CodecParameters,
        audio::{AudioCodecParameters, AudioDecoder, CODEC_ID_NULL_AUDIO, well_known as codecs},
    },
    errors::Error as SymphoniaError,
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo, Track, TrackFlags, probe::Hint},
    io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions},
    meta::MetadataOptions,
    packet::Packet,
    units::{Duration as SymphoniaDuration, Time, Timestamp},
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

/// The decoded stream spec a track announces (rate and channels may be refined by the
/// first decoded packet).
fn spec_of(params: &AudioCodecParameters) -> Result<StreamSpec> {
    let sample_rate = params.sample_rate.ok_or_else(|| {
        PipelineError::new(ErrorKind::Unsupported, "the track has no sample rate")
    })?;
    let channels = params
        .channels
        .as_ref()
        .map_or(2, symphonia::core::audio::Channels::count);
    Ok(StreamSpec::new(
        sample_rate,
        ChannelLayout::from_count(u16::try_from(channels).unwrap_or(u16::MAX)),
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

/// Reads a container and emits its audio track's compressed packets.
pub struct SymphoniaDemuxer {
    input: Option<Box<dyn MediaSource>>,
    hint: Hint,
    track_index: Option<usize>,
    reader: Option<Box<dyn FormatReader>>,
    track: Option<Track>,
    rate: NonZeroU32,
    tag: TrackTag,
    announced: bool,
    seekable: bool,
    name: String,
}

impl SymphoniaDemuxer {
    /// A demuxer over any symphonia media source, with a format `hint` (file extension or
    /// MIME type).
    #[must_use]
    pub fn new(input: Box<dyn MediaSource>, hint: Hint) -> Self {
        let seekable = input.is_seekable();
        Self {
            input: Some(input),
            hint,
            track_index: None,
            reader: None,
            track: None,
            rate: NonZeroU32::MIN,
            tag: TrackTag::default(),
            announced: false,
            seekable,
            name: "stream".to_string(),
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
        let mut demuxer = Self::new(Box::new(ReaderSource(reader)), hint);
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

/// `MediaSource` over a [`BlockingByteReader`].
struct ReaderSource(BlockingByteReader);

impl std::io::Read for ReaderSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl std::io::Seek for ReaderSource {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        self.0.seek(pos)
    }
}

impl MediaSource for ReaderSource {
    fn is_seekable(&self) -> bool {
        self.0.can_seek()
    }

    fn byte_len(&self) -> Option<u64> {
        self.0.len()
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
            .map_err(|e| symphonia_error(ErrorKind::Unsupported, e))?;
        self.reader = Some(reader);
        self.select_track()
    }

    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull> {
        if !self.announced {
            self.announced = true;
            out.emit_event(StreamEvent::Track(TrackInfo {
                tag: self.tag,
                duration: self.duration(),
            }))?;
        }
        // The track is borrowed, not cloned, per packet: it carries codec parameters and
        // metadata, and cloning them allocated on every packet.
        loop {
            let (Some(reader), Some(track)) = (&mut self.reader, &self.track) else {
                return Err(PipelineError::new(ErrorKind::Internal, "not started"));
            };
            match reader.next_packet() {
                Ok(None) => return Ok(Pull::End),
                Ok(Some(packet)) => {
                    if packet.track_id != track.id {
                        continue;
                    }
                    let encoded = EncodedPacket {
                        pts: MediaPos::new(
                            ts_to_frames(packet.pts.get(), track, self.rate),
                            self.rate,
                        ),
                        duration: u32::try_from(packet.dur.get()).unwrap_or(u32::MAX),
                        trim_start: u32::try_from(packet.trim_start.get()).unwrap_or(u32::MAX),
                        trim_end: u32::try_from(packet.trim_end.get()).unwrap_or(u32::MAX),
                        keyframe: true,
                        epoch: Epoch::INITIAL,
                        track: self.tag,
                        data: Bytes::from(Vec::from(packet.data)),
                    };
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
        let to = match to {
            SeekTarget::Time(time) => SeekTo::Time {
                time: Time::try_from_secs_f64(time.as_secs_f64())
                    .ok_or_else(|| PipelineError::new(ErrorKind::Seek, "invalid seek time"))?,
                track_id: Some(track.id),
            },
            // A frame position becomes the track timestamp exactly: through seconds, a
            // position that is not a whole number of nanoseconds lands a frame early.
            SeekTarget::Position(pos) => SeekTo::Timestamp {
                ts: Timestamp::new(frames_to_ts(pos, track, self.rate)),
                track_id: track.id,
            },
            SeekTarget::Byte(_) => {
                return Err(PipelineError::new(
                    ErrorKind::Unsupported,
                    "a demuxer seeks by time",
                ));
            }
        };
        let seeked = reader
            .seek(SeekMode::Accurate, to)
            .map_err(|e| symphonia_error(ErrorKind::Seek, e))?;
        Ok(MediaPos::new(
            ts_to_frames(seeked.required_ts.get(), track, self.rate),
            self.rate,
        ))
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
        let pts = encoded.pts.frames()
            + if gapless {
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
                    &mut self.skip_until,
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
            self.consecutive_errors = 0;
        }
        out.emit_event(event.clone())
    }
}

/// Copies a decoded buffer into a pooled block and emits it, announcing a format change
/// first and dropping frames before a seek target.
fn emit_decoded(
    decoded: &GenericAudioBufferRef<'_>,
    pts: u64,
    current_spec: &mut Option<StreamSpec>,
    rate: NonZeroU32,
    skip_until: &mut Option<u64>,
    out: &mut Emitter<'_>,
) -> Result<()> {
    let frames = decoded.frames();
    if frames == 0 {
        return Ok(());
    }
    let channels = decoded.spec().channels().count();
    let source_format = current_spec.map_or(SampleFormat::F32, |spec| spec.source_format);
    let spec = StreamSpec::new(
        decoded.spec().rate(),
        ChannelLayout::from_count(u16::try_from(channels).unwrap_or(u16::MAX)),
        source_format,
    );
    if *current_spec != Some(spec) {
        *current_spec = Some(spec);
        out.emit_event(StreamEvent::Format(FormatInfo::new(Format::Pcm(spec))))?;
    }
    let mut block = out.pool().block(spec, frames, MediaPos::new(pts, rate));
    {
        let mut planes: [&mut [f32]; 8] = Default::default();
        let count = channels.min(planes.len());
        for (slot, plane) in planes.iter_mut().zip(block.planes_mut()) {
            *slot = plane;
        }
        decoded.copy_to_slice_planar(&mut planes[..count]);
    }
    if let Some(target) = *skip_until {
        let skip = usize::try_from(target.saturating_sub(pts)).unwrap_or(usize::MAX);
        if skip >= frames {
            return Ok(());
        }
        block.trim_start(skip);
        *skip_until = None;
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
