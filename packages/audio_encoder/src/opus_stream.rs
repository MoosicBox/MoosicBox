//! Gapless Opus stream encoding on the native Rust encoder: as packets
//! ([`OpusPacketStream`]), and as an Ogg stream of them ([`OpusStreamEncoder`]).

use moosicbox_ogg_opus::{OggOpusWriter, OpusHead, OpusTags};
pub use moosicbox_opus_native::encoder::{EncoderControl, EncoderMode};
pub use moosicbox_opus_native::multistream::MultistreamLayout;
use std::{
    collections::BTreeSet,
    io::{self, Write},
};

/// Requested packet coding mode. Adaptation requires explicit `Auto` selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpusEncodeMode {
    /// The encoder's default: CELT.
    #[default]
    Default,
    /// Let the native encoder choose the mode. At 24/48 kHz, 10/20 ms and at
    /// least 32 kbps this enables qualified frame-boundary adaptive controls:
    /// construction initially selects CELT; practical 32..=128 kbps Fullband
    /// Hybrid controls require an already-active 48 kHz stereo Hybrid stream.
    /// Unsupported transitions are errors, not fallbacks. Elsewhere (8/12/16
    /// kHz, 2.5/5 ms or below 32 kbps) the mode is fixed at construction by
    /// libopus's SILK/CELT threshold and controls are rejected.
    Auto,
    /// Force native CELT transform coding (2.5..=120 ms; packets above 20 ms
    /// carry 20 ms frames, as in libopus). Like libopus, any positive bitrate
    /// is accepted, clamped to 300 kbps per channel and rounded to the CBR
    /// packet size.
    Celt,
    /// Force native SILK predictive coding (8/12/16/24/48 kHz, 10..=120 ms;
    /// bitrate clamped to 5..=128 kbps mono, 10..=128 kbps stereo, or 7.2 and
    /// 10.4 kbps minimum for 10 ms).
    Silk,
    /// Force native Hybrid coding (24/48 kHz, 10..=120 ms; bitrate clamped to
    /// libopus's 15 kbps hybrid floor, 24 kbps for 10 ms stereo, and 300 kbps
    /// per channel).
    Hybrid,
}

/// Configuration for interleaved Opus PCM encoding.
///
/// Default and explicit modes remain fixed; `Auto` opts in to qualified adaptation. The
/// pipeline's Opus node builds this from an output format (`pipeline::opus::OpusSettings`).
/// Packet durations, pre-skip and EOS granules use the container's 48-kHz clock.
#[derive(Clone, Copy, Debug)]
pub struct OpusEncodeConfig {
    /// Explicit coding mode. Forced modes require the native backend.
    pub mode: OpusEncodeMode,
    /// Input sample rate in Hz.
    pub sample_rate: u32,
    /// Number of interleaved channels (one or two).
    pub channels: u8,
    /// Target bitrate in bits per second.
    pub bitrate: u32,
    /// Samples per channel per packet at `sample_rate`: 2.5, 5, 10, 20, 40,
    /// 60, 80, 100 or 120 ms, as libopus accepts.
    pub frame_size: usize,
}
impl Default for OpusEncodeConfig {
    fn default() -> Self {
        Self {
            mode: OpusEncodeMode::Default,
            sample_rate: 48_000,
            channels: 2,
            bitrate: 128_000,
            frame_size: 960,
        }
    }
}

/// Explicit native multistream Ogg configuration. Bitrates are per elementary stream.
#[derive(Clone, Debug)]
pub struct OpusMultistreamEncodeConfig {
    /// Input rate shared by all streams.
    pub sample_rate: u32,
    /// Samples per channel per packet.
    pub frame_size: usize,
    /// Explicit application-channel mapping.
    pub layout: moosicbox_opus_native::multistream::MultistreamLayout,
    /// Per-stream CELT bitrates, coupled streams first.
    pub bitrates: Vec<u32>,
    /// Ogg mapping family: canonical Vorbis order (1) or explicit mapping (255).
    pub mapping_family: u8,
}

impl OpusMultistreamEncodeConfig {
    fn validate(&self) -> io::Result<()> {
        if self.bitrates.len() != usize::from(self.layout.streams()) {
            return Err(invalid("multistream bitrate count must match stream count"));
        }
        match self.mapping_family {
            255 => Ok(()),
            1 => {
                let expected = OpusHead::new_family1(
                    u8::try_from(self.layout.channels()).map_err(invalid)?,
                    0,
                    self.sample_rate,
                )?;
                if self.layout.streams() != expected.stream_count
                    || self.layout.coupled_streams() != expected.coupled_count
                    || self.layout.mapping() != expected.channel_mapping
                {
                    return Err(invalid(
                        "family 1 requires canonical stream layout and channel order",
                    ));
                }
                Ok(())
            }
            _ => Err(invalid("multistream requires mapping family 1 or 255")),
        }
    }
}

enum Backend {
    Multistream(moosicbox_opus_native::multistream::MultistreamEncoder),
    Native(Box<moosicbox_opus_native::encoder::Encoder>),
}

fn invalid(message: impl std::fmt::Display) -> io::Error {
    io::Error::other(message.to_string())
}

/// Opus packets from arbitrary chunks of PCM, without a container.
///
/// Partial packets are kept until [`Self::finish`], which pads the tail and drains the
/// codec delay. Whoever frames the packets drops [`OpusHead::pre_skip`] samples from the
/// start of the decoded stream and everything past the audible samples from its end.
pub struct OpusPacketStream {
    config: OpusEncodeConfig,
    backend: Backend,
    head: OpusHead,
    pending: Vec<f32>,
    audible: u64,
    encoded: u64,
    finished: bool,
    packets: u64,
    splices: BTreeSet<u64>,
}

impl OpusPacketStream {
    /// The same stream, prepared to be joined with others of the same sound: just before the
    /// packets numbered `splices` (from 0), a decoder can go over from the packets of one such
    /// stream to those of another without a sound.
    ///
    /// The packets on both sides of a splice do without prediction, and are a little worse for
    /// it at the same bitrate. For CELT only.
    #[must_use]
    pub fn with_splices(mut self, splices: BTreeSet<u64>) -> Self {
        self.splices = splices;
        self
    }

    /// A mono or stereo encoder.
    ///
    /// # Errors
    /// * Rejects unsupported configurations or unavailable implementations.
    /// * Propagates codec initialization errors.
    pub fn new(config: OpusEncodeConfig) -> io::Result<Self> {
        use moosicbox_opus_native::{
            Channels, SampleRate,
            encoder::{Encoder, EncoderConfig},
        };
        // Legal Opus durations in tenths of a millisecond.
        let tenths = [25, 50, 100, 200, 400, 600, 800, 1000, 1200];
        if ![8_000, 12_000, 16_000, 24_000, 48_000].contains(&config.sample_rate)
            || !(1..=2).contains(&config.channels)
            || !tenths
                .iter()
                .any(|&tenths| config.sample_rate as usize * tenths / 10_000 == config.frame_size)
        {
            return Err(invalid(
                "Opus stream requires 8/12/16/24/48 kHz, mono/stereo, and 2.5/5/10/20/40/60/80/100/120 ms frames",
            ));
        }
        let codec_config = EncoderConfig {
            sample_rate: SampleRate::from_hz(config.sample_rate).map_err(invalid)?,
            channels: if config.channels == 1 {
                Channels::Mono
            } else {
                Channels::Stereo
            },
            bitrate: config.bitrate,
            frame_size: config.frame_size,
        };
        let encoder = match config.mode {
            OpusEncodeMode::Default | OpusEncodeMode::Celt => Encoder::new(codec_config),
            OpusEncodeMode::Auto => Encoder::new_auto(codec_config),
            OpusEncodeMode::Silk => Encoder::new_silk(codec_config),
            OpusEncodeMode::Hybrid => Encoder::new_hybrid(codec_config),
        }
        .map_err(invalid)?;
        let pre_skip = pre_skip(encoder.lookahead(), config.sample_rate)?;
        Ok(Self {
            head: OpusHead::new(config.channels, pre_skip, config.sample_rate)?,
            config,
            backend: Backend::Native(Box::new(encoder)),
            pending: Vec::new(),
            audible: 0,
            encoded: 0,
            finished: false,
            packets: 0,
            splices: BTreeSet::new(),
        })
    }

    /// A CELT multistream encoder with an explicit channel mapping.
    ///
    /// # Errors
    /// * Rejects invalid family/layout, stream bitrates, rates, frames or delays.
    /// * Propagates native initialization errors. No C fallback is used.
    pub fn new_multistream(config: OpusMultistreamEncodeConfig) -> io::Result<Self> {
        use moosicbox_opus_native::{
            Channels, SampleRate, encoder::EncoderConfig, multistream::MultistreamEncoder,
        };
        config.validate()?;
        let sample_rate = SampleRate::from_hz(config.sample_rate).map_err(invalid)?;
        let configs = config
            .bitrates
            .iter()
            .enumerate()
            .map(|(stream, &bitrate)| EncoderConfig {
                sample_rate,
                channels: if stream < usize::from(config.layout.coupled_streams()) {
                    Channels::Stereo
                } else {
                    Channels::Mono
                },
                bitrate,
                frame_size: config.frame_size,
            })
            .collect();
        let stream_count = config.layout.streams();
        let coupled_count = config.layout.coupled_streams();
        let channel_mapping = config.layout.mapping().to_vec();
        let encoder = MultistreamEncoder::new(config.layout, configs).map_err(invalid)?;
        let channels = u8::try_from(channel_mapping.len()).map_err(invalid)?;
        let bitrate = config
            .bitrates
            .iter()
            .try_fold(0u32, |total, &rate| total.checked_add(rate))
            .ok_or_else(|| invalid("multistream total bitrate overflow"))?;
        Ok(Self {
            head: OpusHead {
                channels,
                pre_skip: pre_skip(encoder.lookahead(), config.sample_rate)?,
                input_sample_rate: config.sample_rate,
                output_gain: 0,
                mapping_family: config.mapping_family,
                stream_count,
                coupled_count,
                channel_mapping,
            },
            config: OpusEncodeConfig {
                mode: OpusEncodeMode::Celt,
                sample_rate: config.sample_rate,
                channels,
                bitrate,
                frame_size: config.frame_size,
            },
            backend: Backend::Multistream(encoder),
            pending: Vec::new(),
            audible: 0,
            encoded: 0,
            finished: false,
            packets: 0,
            splices: BTreeSet::new(),
        })
    }

    /// The input configuration.
    #[must_use]
    pub const fn config(&self) -> OpusEncodeConfig {
        self.config
    }

    /// The identification header describing the packets, with the exact pre-skip.
    #[must_use]
    pub const fn head(&self) -> &OpusHead {
        &self.head
    }

    /// Samples per channel written so far, on the 48 kHz clock.
    #[must_use]
    pub const fn audible_samples(&self) -> u64 {
        self.audible
    }

    /// Samples per channel the packets emitted so far decode to, on the 48 kHz clock.
    #[must_use]
    pub const fn encoded_samples(&self) -> u64 {
        self.encoded
    }

    /// Whether [`Self::finish`] was called.
    #[must_use]
    pub const fn is_finished(&self) -> bool {
        self.finished
    }

    /// Apply native runtime controls only between complete PCM frames.
    ///
    /// # Errors
    /// * Rejects finished streams, partial PCM frames, and multistream encoders.
    /// * Propagates unsupported native controls without consuming PCM.
    pub fn set_control(&mut self, control: EncoderControl) -> io::Result<()> {
        if self.finished || !self.pending.is_empty() {
            return Err(invalid(
                "Opus controls require an open stream at a frame boundary",
            ));
        }
        match &mut self.backend {
            Backend::Multistream(_) => {
                return Err(invalid("multistream runtime controls are not supported"));
            }
            Backend::Native(encoder) => encoder.set_control(control).map_err(invalid)?,
        }
        self.config.bitrate = control.bitrate;
        Ok(())
    }

    /// The requested controls (`None` for a multistream encoder).
    #[must_use]
    pub const fn control(&self) -> Option<EncoderControl> {
        match &self.backend {
            Backend::Multistream(_) => None,
            Backend::Native(encoder) => Some((**encoder).control()),
        }
    }

    /// The mode of the last packet encoded.
    #[must_use]
    pub const fn active_mode(&self) -> EncoderMode {
        match &self.backend {
            Backend::Multistream(_) => EncoderMode::Celt,
            Backend::Native(encoder) => (**encoder).active_mode(),
        }
    }

    /// Frames (per channel) to write before the next packet boundary, where controls
    /// may change; 0 at a boundary.
    #[must_use]
    pub fn frames_to_boundary(&self) -> usize {
        let channels = usize::from(self.config.channels);
        if self.pending.is_empty() {
            0
        } else {
            self.config.frame_size - self.pending.len() / channels
        }
    }

    fn frame(
        &mut self,
        pcm: &[f32],
        emit: &mut impl FnMut(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<()> {
        let index = self.packets;
        let independent = self.splices.contains(&index) || self.splices.contains(&(index + 1));
        let packet = match &mut self.backend {
            Backend::Multistream(encoder) => if independent {
                encoder.encode_independent(pcm)
            } else {
                encoder.encode(pcm)
            }
            .map_err(invalid)?,
            Backend::Native(encoder) => if independent {
                encoder.encode_independent(pcm)
            } else {
                encoder.encode(pcm)
            }
            .map_err(|error| {
                let peak = pcm
                    .iter()
                    .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
                invalid(format!(
                    "{error}; config={:?}, pcm_samples={}, pcm_peak={peak}",
                    self.config,
                    pcm.len()
                ))
            })?,
        };
        self.packets += 1;
        self.encoded += u64::from(moosicbox_ogg_opus::packet_duration(&packet)?);
        emit(packet)
    }

    /// Append normalized interleaved PCM, passing every packet completed to `emit`.
    /// Arbitrary whole-channel chunks are accepted.
    ///
    /// # Errors
    /// * Rejects incomplete channel frames, nonfinite PCM, and writes after finish,
    ///   consuming nothing.
    /// * Propagates codec failures and those of `emit`; the stream cannot go on after one.
    pub fn write(
        &mut self,
        pcm: &[f32],
        mut emit: impl FnMut(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<()> {
        self.check_input(pcm)?;
        self.audible = self
            .audible
            .checked_add(
                u64::try_from(pcm.len() / usize::from(self.config.channels))
                    .map_err(invalid)?
                    .checked_mul(u64::from(48_000 / self.config.sample_rate))
                    .ok_or_else(|| invalid("Opus sample clock overflow"))?,
            )
            .ok_or_else(|| invalid("Opus sample count overflow"))?;
        let frame = self.config.frame_size * usize::from(self.config.channels);
        let mut remaining = pcm;
        if !self.pending.is_empty() {
            let count = (frame - self.pending.len()).min(remaining.len());
            self.pending.extend_from_slice(&remaining[..count]);
            remaining = &remaining[count..];
            if self.pending.len() == frame {
                let mut input = std::mem::take(&mut self.pending);
                self.frame(&input, &mut emit)?;
                input.clear();
                self.pending = input;
            }
        }
        let mut chunks = remaining.chunks_exact(frame);
        for input in &mut chunks {
            self.frame(input, &mut emit)?;
        }
        self.pending.extend_from_slice(chunks.remainder());
        Ok(())
    }

    fn check_input(&self, pcm: &[f32]) -> io::Result<()> {
        if self.finished {
            return Err(invalid("Opus encoder already finished"));
        }
        if !pcm.len().is_multiple_of(usize::from(self.config.channels))
            || pcm.iter().any(|x| !x.is_finite())
        {
            return Err(invalid("invalid interleaved Opus PCM"));
        }
        Ok(())
    }

    /// Pad the tail and drain the codec delay, passing the last packets to `emit`. They
    /// decode to at least the pre-skip and the audible samples; what is past those is
    /// padding, always less than one packet. A second call does nothing.
    ///
    /// # Errors
    /// * Propagates codec drain and packet validation failures and those of `emit`.
    pub fn finish(&mut self, mut emit: impl FnMut(Vec<u8>) -> io::Result<()>) -> io::Result<()> {
        if self.finished {
            return Ok(());
        }
        let frame = self.config.frame_size * usize::from(self.config.channels);
        if !self.pending.is_empty() {
            let mut input = std::mem::take(&mut self.pending);
            input.resize(frame, 0.0);
            self.frame(&input, &mut emit)?;
        }
        // Even an empty stream needs one packet to carry pre-skip and its end.
        if self.encoded == 0 {
            self.frame(&vec![0.0; frame], &mut emit)?;
        }
        let drained = match &mut self.backend {
            Backend::Multistream(encoder) => encoder.finish(),
            Backend::Native(encoder) => encoder.finish(),
        }
        .map_err(invalid)?;
        for packet in drained {
            if self.encoded < self.audible + u64::from(self.head.pre_skip) {
                self.encoded += u64::from(moosicbox_ogg_opus::packet_duration(&packet)?);
                emit(packet)?;
            }
        }
        self.finished = true;
        Ok(())
    }
}

/// The encoder's delay (in input samples) on the 48 kHz clock.
fn pre_skip(lookahead: usize, sample_rate: u32) -> io::Result<u16> {
    u64::try_from(lookahead)
        .map_err(invalid)?
        .checked_mul(u64::from(48_000 / sample_rate))
        .and_then(|samples| u16::try_from(samples).ok())
        .ok_or_else(|| invalid("Opus lookahead overflow"))
}

/// Streaming encoder retaining partial PCM until finalization.
/// The final Ogg granule excludes both encoder delay and zero-padded tail samples.
pub struct OpusStreamEncoder<W: Write> {
    stream: OpusPacketStream,
    writer: Option<OggOpusWriter<W>>,
    failure: Option<(io::ErrorKind, String)>,
}

impl<W: Write> OpusStreamEncoder<W> {
    /// Construct an encoder and write the Ogg identification/comment headers.
    ///
    /// # Errors
    /// * Rejects unsupported configurations or unavailable implementations.
    /// * Propagates codec initialization, header, and output errors.
    pub fn new(sink: W, config: OpusEncodeConfig) -> io::Result<Self> {
        Self::framing(sink, OpusPacketStream::new(config)?)
    }

    /// Construct a native CELT multistream encoder with an explicit Ogg mapping.
    ///
    /// # Errors
    /// * Rejects invalid family/layout, stream bitrates, rates, frames or delays before headers.
    /// * Propagates native initialization and output errors. No C fallback is used.
    pub fn new_multistream(sink: W, config: OpusMultistreamEncodeConfig) -> io::Result<Self> {
        Self::framing(sink, OpusPacketStream::new_multistream(config)?)
    }

    fn framing(sink: W, stream: OpusPacketStream) -> io::Result<Self> {
        let writer = OggOpusWriter::new(
            sink,
            stream.head().clone(),
            &OpusTags {
                vendor: b"MoosicBox".to_vec(),
                comments: Vec::new(),
            },
            1,
        )?;
        Ok(Self {
            stream,
            writer: Some(writer),
            failure: None,
        })
    }

    /// Return the input configuration.
    #[must_use]
    pub const fn config(&self) -> OpusEncodeConfig {
        self.stream.config()
    }

    /// Apply native runtime controls only between complete PCM frames.
    ///
    /// # Errors
    /// * Rejects finished/failed streams, partial PCM frames, and multistream encoders.
    /// * Propagates unsupported native controls without consuming PCM.
    pub fn set_control(&mut self, control: EncoderControl) -> io::Result<()> {
        self.check_failure()?;
        self.stream.set_control(control)
    }

    /// The requested controls (`None` for a multistream encoder).
    pub const fn control(&self) -> Option<EncoderControl> {
        self.stream.control()
    }

    /// The mode of the last packet encoded.
    pub const fn active_mode(&self) -> Option<EncoderMode> {
        Some(self.stream.active_mode())
    }

    /// Frames (per channel) to write before the next packet boundary, where controls
    /// may change; 0 at a boundary.
    #[must_use]
    pub fn frames_to_boundary(&self) -> usize {
        self.stream.frames_to_boundary()
    }

    /// Append normalized interleaved PCM. Arbitrary whole-channel chunks are accepted.
    ///
    /// # Errors
    /// * Rejects incomplete channel frames, nonfinite PCM, and writes after finish.
    /// * Propagates codec and output failures.
    pub fn write(&mut self, pcm: &[f32]) -> io::Result<()> {
        self.check_failure()?;
        // What is refused before anything is consumed doesn't fail the stream.
        self.stream.check_input(pcm)?;
        let Some(writer) = &mut self.writer else {
            return Err(invalid("Opus encoder already finished"));
        };
        let result = self
            .stream
            .write(pcm, |packet| writer.write_packet(&packet));
        self.record(result)
    }

    /// Drain codec delay and close the stream with its exact audible sample count.
    /// Subsequent calls return `None` without emitting a second EOS.
    ///
    /// # Errors
    /// * Propagates codec drain, packet validation, and output errors.
    /// * A codec or output failure permanently closes the stream to further work.
    pub fn finish(&mut self) -> io::Result<Option<W>> {
        self.check_failure()?;
        let Some(mut writer) = self.writer.take() else {
            return Ok(None);
        };
        let result = self
            .stream
            .finish(|packet| writer.write_packet(&packet))
            .and_then(|()| writer.finish(self.stream.audible_samples()))
            .map(Some);
        self.record(result)
    }

    fn record<T>(&mut self, result: io::Result<T>) -> io::Result<T> {
        if let Err(error) = &result {
            self.failure = Some((error.kind(), error.to_string()));
        }
        result
    }

    fn check_failure(&self) -> io::Result<()> {
        match &self.failure {
            Some((kind, message)) => Err(io::Error::new(*kind, message.clone())),
            None => Ok(()),
        }
    }
}
