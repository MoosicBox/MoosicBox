//! Encoders as audio pipeline nodes, and the codec registry (spec/audio-pipeline Phase 6).
//!
//! Each encoder is a [`Processor`] from decoded audio to the bytes of its container (ADTS
//! AAC, MP3 frames, native FLAC, Ogg Opus, WAV): the codec libraries frame their own
//! output, so encoding and muxing are one node. Encoders accept any rate and channel
//! layout their codec supports and declare the rest as a [`FormatConstraint`], so the
//! pipeline inserts the resampling or channel mapping they need (no encoder resamples or
//! assumes 44.1 kHz stereo itself, K6). Every failure is an [`ErrorKind::Encode`] error,
//! never a panic (K7).
//!
//! [`encoder`] is the one place codec features are consulted: it builds the node for an
//! [`OutputFormat`], or reports the format as unsupported.

#[cfg(any(
    feature = "aac",
    feature = "mp3",
    feature = "opus",
    feature = "opus-native"
))]
use std::collections::BTreeSet;

use bytes::Bytes;
use moosicbox_audio_pipeline::{
    ByteChunk, Data, Emitter, ErrorKind, FormatInfo, Negotiated, PipelineError, Processor, Result,
    StreamEvent,
    models::{
        ByteFormat, Codec, Container, Epoch, Format, NodeDescriptor, OutputFormat, PortKind,
        SampleFormat,
    },
    node::pcm_spec,
    segment::processor_descriptor,
};
#[cfg(any(
    feature = "aac",
    feature = "mp3",
    feature = "opus",
    feature = "opus-native"
))]
use moosicbox_audio_pipeline::{
    FormatConstraint,
    models::{ChannelLayout, RateControl, StreamSpec},
};

fn encode_error(message: impl std::fmt::Display) -> PipelineError {
    PipelineError::new(ErrorKind::Encode, message.to_string())
}

/// Emits `bytes` as the next chunk of the encoded stream.
fn emit_bytes(out: &mut Emitter<'_>, written: &mut u64, bytes: Vec<u8>) -> Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    let len = bytes.len() as u64;
    let chunk = ByteChunk {
        data: Bytes::from(bytes),
        offset: *written,
        epoch: Epoch::INITIAL,
    };
    *written += len;
    out.emit(Data::Bytes(chunk))
}

fn byte_format(format: &OutputFormat) -> FormatInfo {
    FormatInfo::new(Format::Bytes(ByteFormat {
        container: Some(format.container),
        codec: Some(format.codec),
        mime_type: Some(format.mime_type().to_string()),
        len: None,
    }))
}

#[cfg(any(
    feature = "aac",
    feature = "mp3",
    feature = "opus",
    feature = "opus-native"
))]
/// Requires `rates` and `layouts` unless `input` already satisfies them.
fn require(
    input: &StreamSpec,
    rates: Option<&[u32]>,
    layouts: Option<&[ChannelLayout]>,
) -> Option<FormatConstraint> {
    let rate_ok = rates.is_none_or(|rates| rates.contains(&input.sample_rate));
    let layout_ok = layouts.is_none_or(|layouts| layouts.contains(&input.channels));
    if rate_ok && layout_ok {
        return None;
    }
    Some(FormatConstraint {
        sample_rates: rates.map(|rates| rates.iter().copied().collect::<BTreeSet<_>>()),
        channels: layouts.map(|layouts| layouts.iter().copied().collect::<BTreeSet<_>>()),
    })
}

#[cfg(any(
    feature = "aac",
    feature = "mp3",
    feature = "opus",
    feature = "opus-native"
))]
/// Bits per second requested by `format`, if a bitrate was given.
const fn bitrate(format: &OutputFormat) -> Option<u32> {
    match format.params.rate_control {
        Some(
            RateControl::ConstantBitrate { bits_per_second }
            | RateControl::AverageBitrate { bits_per_second },
        ) => Some(bits_per_second),
        _ => None,
    }
}

/// Builds the encoder node for `format`.
///
/// # Errors
///
/// * If the codec/container pair is not supported, or its feature is not enabled
pub fn encoder(format: &OutputFormat) -> Result<Box<dyn Processor>> {
    match (format.codec, format.container) {
        #[cfg(feature = "aac")]
        (Codec::Aac, Container::Adts) => Ok(Box::new(aac::AacEncoder::new(format.clone()))),
        #[cfg(feature = "mp3")]
        (Codec::Mp3, Container::Mp3 | Container::Raw) => {
            Ok(Box::new(mp3::Mp3Encoder::new(format.clone())))
        }
        #[cfg(feature = "flac")]
        (Codec::Flac, Container::Flac) => Ok(Box::new(flac::FlacEncoder::new(format.clone()))),
        #[cfg(any(feature = "opus", feature = "opus-native"))]
        (Codec::Opus, Container::Ogg) => Ok(Box::new(opus::OpusEncoder::new(format.clone()))),
        (Codec::Pcm(sample_format), Container::Wav) => Ok(Box::new(wav::WavEncoder::new(
            format.clone(),
            sample_format,
        )?)),
        (codec, container) => Err(PipelineError::new(
            ErrorKind::Unsupported,
            format!("encoding {codec:?} in {container:?} is not supported by this build"),
        )),
    }
}

/// Whether [`encoder`] can build an encoder for `format` in this build.
#[must_use]
pub fn supports(format: &OutputFormat) -> bool {
    encoder(format).is_ok()
}

#[cfg(feature = "aac")]
mod aac {
    use fdk_aac::enc::{AudioObjectType, BitRate, ChannelMode, Encoder, EncoderParams, Transport};

    use super::{
        ChannelLayout, Data, Emitter, FormatInfo, Negotiated, NodeDescriptor, OutputFormat,
        PortKind, Processor, Result, StreamEvent, bitrate, byte_format, emit_bytes, encode_error,
        pcm_spec, processor_descriptor, require,
    };

    const RATES: &[u32] = &[
        8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 64_000, 88_200,
        96_000,
    ];
    const LAYOUTS: &[ChannelLayout] = &[ChannelLayout::Mono, ChannelLayout::Stereo];

    /// AAC-LC in ADTS frames (fdk-aac).
    pub struct AacEncoder {
        format: OutputFormat,
        encoder: Option<Encoder>,
        channels: usize,
        pcm: Vec<i16>,
        output: Vec<u8>,
        samples_in: usize,
        written: u64,
    }

    impl AacEncoder {
        pub const fn new(format: OutputFormat) -> Self {
            Self {
                format,
                encoder: None,
                channels: 2,
                pcm: Vec::new(),
                output: Vec::new(),
                samples_in: 0,
                written: 0,
            }
        }

        fn encode(&mut self, out: &mut Emitter<'_>, samples: &[i16]) -> Result<()> {
            let encoder = self
                .encoder
                .as_ref()
                .ok_or_else(|| encode_error("the AAC encoder was not configured"))?;
            let mut input = samples;
            let mut frames = vec![];
            self.output.resize(8_192 * self.channels, 0);
            loop {
                let info = encoder
                    .encode(input, &mut self.output)
                    .map_err(|e| encode_error(format!("AAC: {e:?}")))?;
                frames.extend_from_slice(&self.output[..info.output_size]);
                input = &input[info.input_consumed.min(input.len())..];
                if input.is_empty() || (info.input_consumed == 0 && info.output_size == 0) {
                    break;
                }
            }
            emit_bytes(out, &mut self.written, frames)
        }
    }

    impl Processor for AacEncoder {
        fn descriptor(&self) -> NodeDescriptor {
            processor_descriptor("aac_encoder", PortKind::Pcm, PortKind::Bytes)
        }

        fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
            let spec = pcm_spec(input)?;
            if let Some(constraint) = require(&spec, Some(RATES), Some(LAYOUTS)) {
                return Ok(Negotiated::Requires(constraint));
            }
            self.channels = usize::from(spec.channels.count());
            let encoder = Encoder::new(EncoderParams {
                audio_object_type: AudioObjectType::Mpeg4LowComplexity,
                bit_rate: bitrate(&self.format).map_or(BitRate::VbrVeryHigh, BitRate::Cbr),
                sample_rate: spec.sample_rate,
                transport: Transport::Adts,
                channels: if self.channels == 1 {
                    ChannelMode::Mono
                } else {
                    ChannelMode::Stereo
                },
            })
            .map_err(|e| encode_error(format!("AAC: {e:?}")))?;
            self.encoder = Some(encoder);
            Ok(Negotiated::Output(byte_format(&self.format)))
        }

        fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
            let Data::Pcm(block) = data else {
                return Err(encode_error("an encoder takes decoded audio"));
            };
            let mut pcm = std::mem::take(&mut self.pcm);
            pcm.resize(block.frames() * block.channels(), 0);
            block.write_interleaved(&mut pcm);
            self.samples_in += pcm.len();
            let result = self.encode(out, &pcm);
            self.pcm = pcm;
            result
        }

        fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
            if matches!(event, StreamEvent::EndOfStream) && self.samples_in > 0 {
                // fdk-aac has no flush: feed silence to cover its delay and the last frame.
                let info = self
                    .encoder
                    .as_ref()
                    .ok_or_else(|| encode_error("the AAC encoder was not configured"))?
                    .info()
                    .map_err(|e| encode_error(format!("AAC: {e:?}")))?;
                let frame = info.frameLength as usize * self.channels;
                let delay = info.nDelay as usize * self.channels;
                let padded = (self.samples_in + delay).div_ceil(frame) * frame;
                let silence = vec![0i16; padded - self.samples_in];
                self.encode(out, &silence)?;
                self.samples_in = 0;
            }
            out.emit_event(event.clone())
        }
    }
}

#[cfg(feature = "mp3")]
mod mp3 {
    use mp3lame_encoder::{
        Bitrate, Builder, Encoder, FlushGap, InterleavedPcm, MonoPcm, Quality, VbrMode,
    };

    use super::{
        ChannelLayout, Data, Emitter, FormatInfo, Negotiated, NodeDescriptor, OutputFormat,
        PortKind, Processor, RateControl, Result, StreamEvent, bitrate, byte_format, emit_bytes,
        encode_error, pcm_spec, processor_descriptor, require,
    };

    const RATES: &[u32] = &[
        8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000,
    ];
    const LAYOUTS: &[ChannelLayout] = &[ChannelLayout::Mono, ChannelLayout::Stereo];
    const BITRATES: &[(u32, Bitrate)] = &[
        (8, Bitrate::Kbps8),
        (16, Bitrate::Kbps16),
        (24, Bitrate::Kbps24),
        (32, Bitrate::Kbps32),
        (40, Bitrate::Kbps40),
        (48, Bitrate::Kbps48),
        (64, Bitrate::Kbps64),
        (80, Bitrate::Kbps80),
        (96, Bitrate::Kbps96),
        (112, Bitrate::Kbps112),
        (128, Bitrate::Kbps128),
        (160, Bitrate::Kbps160),
        (192, Bitrate::Kbps192),
        (224, Bitrate::Kbps224),
        (256, Bitrate::Kbps256),
        (320, Bitrate::Kbps320),
    ];

    /// The supported bitrate nearest to `bits_per_second`.
    fn nearest_bitrate(bits_per_second: u32) -> Bitrate {
        let kbps = bits_per_second / 1_000;
        BITRATES
            .iter()
            .min_by_key(|(rate, _)| rate.abs_diff(kbps))
            .map_or(Bitrate::Kbps320, |(_, bitrate)| *bitrate)
    }

    /// MP3 frames (LAME).
    pub struct Mp3Encoder {
        format: OutputFormat,
        encoder: Option<Encoder>,
        mono: bool,
        pcm: Vec<i16>,
        written: u64,
    }

    impl Mp3Encoder {
        pub const fn new(format: OutputFormat) -> Self {
            Self {
                format,
                encoder: None,
                mono: false,
                pcm: Vec::new(),
                written: 0,
            }
        }
    }

    fn lame_error(error: impl std::fmt::Debug) -> moosicbox_audio_pipeline::PipelineError {
        encode_error(format!("MP3: {error:?}"))
    }

    impl Processor for Mp3Encoder {
        fn descriptor(&self) -> NodeDescriptor {
            processor_descriptor("mp3_encoder", PortKind::Pcm, PortKind::Bytes)
        }

        fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
            let spec = pcm_spec(input)?;
            if let Some(constraint) = require(&spec, Some(RATES), Some(LAYOUTS)) {
                return Ok(Negotiated::Requires(constraint));
            }
            self.mono = spec.channels == ChannelLayout::Mono;
            let mut builder = Builder::new().ok_or_else(|| encode_error("MP3: no LAME builder"))?;
            builder
                .set_num_channels(if self.mono { 1 } else { 2 })
                .map_err(lame_error)?;
            builder
                .set_sample_rate(spec.sample_rate)
                .map_err(lame_error)?;
            match self.format.params.rate_control {
                Some(RateControl::VariableQuality { quality }) => {
                    builder.set_vbr_mode(VbrMode::Mtrh).map_err(lame_error)?;
                    let quality = match quality {
                        90.. => Quality::Best,
                        70..90 => Quality::SecondBest,
                        50..70 => Quality::NearBest,
                        30..50 => Quality::VeryNice,
                        _ => Quality::Nice,
                    };
                    builder.set_vbr_quality(quality).map_err(lame_error)?;
                }
                _ => {
                    builder
                        .set_brate(nearest_bitrate(bitrate(&self.format).unwrap_or(320_000)))
                        .map_err(lame_error)?;
                }
            }
            builder.set_quality(Quality::Best).map_err(lame_error)?;
            // A stream cannot go back to fill in a VBR/LAME tag frame.
            builder.set_to_write_vbr_tag(false).map_err(lame_error)?;
            self.encoder = Some(builder.build().map_err(lame_error)?);
            Ok(Negotiated::Output(byte_format(&self.format)))
        }

        fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
            let Data::Pcm(block) = data else {
                return Err(encode_error("an encoder takes decoded audio"));
            };
            let encoder = self
                .encoder
                .as_mut()
                .ok_or_else(|| encode_error("the MP3 encoder was not configured"))?;
            self.pcm.resize(block.frames() * block.channels(), 0);
            block.write_interleaved(&mut self.pcm);
            let mut frames =
                Vec::with_capacity(mp3lame_encoder::max_required_buffer_size(block.frames()));
            if self.mono {
                encoder
                    .encode_to_vec(MonoPcm(self.pcm.as_slice()), &mut frames)
                    .map_err(lame_error)?;
            } else {
                encoder
                    .encode_to_vec(InterleavedPcm(self.pcm.as_slice()), &mut frames)
                    .map_err(lame_error)?;
            }
            emit_bytes(out, &mut self.written, frames)
        }

        fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
            if matches!(event, StreamEvent::EndOfStream)
                && let Some(encoder) = &mut self.encoder
            {
                let mut tail = Vec::with_capacity(7_200);
                encoder
                    .flush_to_vec::<FlushGap>(&mut tail)
                    .map_err(lame_error)?;
                emit_bytes(out, &mut self.written, tail)?;
            }
            out.emit_event(event.clone())
        }
    }
}

#[cfg(feature = "flac")]
mod flac {
    use flacenc::{
        bitsink::ByteSink,
        component::{BitRepr as _, Stream, StreamInfo},
        config,
        error::{Verified, Verify as _},
        source::{Fill as _, FrameBuf},
    };

    use super::{
        Data, Emitter, FormatInfo, Negotiated, NodeDescriptor, OutputFormat, PortKind, Processor,
        Result, SampleFormat, StreamEvent, byte_format, emit_bytes, encode_error, pcm_spec,
        processor_descriptor,
    };

    const BLOCK: usize = 4_096;

    /// A single native FLAC stream (flacenc): one `fLaC` header, then one frame per block
    /// (fixes K5, where every batch was a whole stream).
    pub struct FlacEncoder {
        format: OutputFormat,
        config: Option<Verified<config::Encoder>>,
        info: Option<StreamInfo>,
        framebuf: Option<FrameBuf>,
        channels: usize,
        bits: usize,
        pending: Vec<i32>,
        frame_number: usize,
        header_written: bool,
        written: u64,
    }

    impl FlacEncoder {
        pub const fn new(format: OutputFormat) -> Self {
            Self {
                format,
                config: None,
                info: None,
                framebuf: None,
                channels: 2,
                bits: 16,
                pending: Vec::new(),
                frame_number: 0,
                header_written: false,
                written: 0,
            }
        }

        fn flac_error(error: impl std::fmt::Debug) -> moosicbox_audio_pipeline::PipelineError {
            encode_error(format!("FLAC: {error:?}"))
        }

        fn write_header(&mut self, out: &mut Emitter<'_>) -> Result<()> {
            if self.header_written {
                return Ok(());
            }
            let mut info = self
                .info
                .clone()
                .ok_or_else(|| encode_error("the FLAC encoder was not configured"))?;
            // Streamed, so written before any frame: fixed-size blocks (the last may be
            // shorter), and frame sizes and the total length stated as unknown (0).
            info.set_block_sizes(BLOCK, BLOCK)
                .map_err(Self::flac_error)?;
            info.set_frame_sizes(0, 0).map_err(Self::flac_error)?;
            info.set_total_samples(0);
            let mut sink = ByteSink::new();
            Stream::with_stream_info(info)
                .write(&mut sink)
                .map_err(Self::flac_error)?;
            self.header_written = true;
            emit_bytes(out, &mut self.written, sink.as_slice().to_vec())
        }

        /// Encodes `frames` frames from the front of the pending samples as one FLAC frame.
        fn encode_frame(&mut self, frames: usize, out: &mut Emitter<'_>) -> Result<()> {
            let (Some(config), Some(info), Some(framebuf)) =
                (&self.config, &mut self.info, &mut self.framebuf)
            else {
                return Err(encode_error("the FLAC encoder was not configured"));
            };
            framebuf.resize(frames);
            framebuf
                .fill_interleaved(&self.pending[..frames * self.channels])
                .map_err(Self::flac_error)?;
            let frame = flacenc::encode_fixed_size_frame(config, framebuf, self.frame_number, info)
                .map_err(Self::flac_error)?;
            info.update_frame_info(&frame);
            self.frame_number += 1;
            let mut sink = ByteSink::new();
            frame.write(&mut sink).map_err(Self::flac_error)?;
            self.pending.drain(..frames * self.channels);
            emit_bytes(out, &mut self.written, sink.as_slice().to_vec())
        }
    }

    impl Processor for FlacEncoder {
        fn descriptor(&self) -> NodeDescriptor {
            processor_descriptor("flac_encoder", PortKind::Pcm, PortKind::Bytes)
                .with_config("bits", &self.bits)
        }

        fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
            let spec = pcm_spec(input)?;
            self.channels = usize::from(spec.channels.count());
            if !(1..=8).contains(&self.channels) {
                return Err(encode_error(format!(
                    "FLAC carries 1 to 8 channels, not {}",
                    self.channels
                )));
            }
            self.bits = match spec.source_format {
                SampleFormat::U8 | SampleFormat::S16 => 16,
                SampleFormat::S24 | SampleFormat::S32 | SampleFormat::F32 | SampleFormat::F64 => 24,
            };
            let mut config = config::Encoder::default();
            config.block_size = BLOCK;
            self.config = Some(
                config
                    .into_verified()
                    .map_err(|(_, e)| Self::flac_error(e))?,
            );
            self.info = Some(
                StreamInfo::new(spec.sample_rate as usize, self.channels, self.bits)
                    .map_err(Self::flac_error)?,
            );
            self.framebuf =
                Some(FrameBuf::with_size(self.channels, BLOCK).map_err(Self::flac_error)?);
            Ok(Negotiated::Output(byte_format(&self.format)))
        }

        fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
            let Data::Pcm(block) = data else {
                return Err(encode_error("an encoder takes decoded audio"));
            };
            self.write_header(out)?;
            let scale = f64::from((1u32 << (self.bits - 1)) - 1);
            let start = self.pending.len();
            self.pending
                .resize(start + block.frames() * self.channels, 0);
            for (channel, plane) in block.planes().enumerate() {
                for (frame, sample) in plane.iter().enumerate() {
                    #[allow(clippy::cast_possible_truncation)]
                    let value = (f64::from(sample.clamp(-1.0, 1.0)) * scale).round() as i32;
                    self.pending[start + frame * self.channels + channel] = value;
                }
            }
            while self.pending.len() >= BLOCK * self.channels {
                self.encode_frame(BLOCK, out)?;
            }
            Ok(())
        }

        fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
            if matches!(event, StreamEvent::EndOfStream) && self.config.is_some() {
                self.write_header(out)?;
                let frames = self.pending.len() / self.channels;
                if frames > 0 {
                    self.encode_frame(frames, out)?;
                }
            }
            out.emit_event(event.clone())
        }
    }
}

#[cfg(any(feature = "opus", feature = "opus-native"))]
mod opus {
    use std::io::Write;

    use shared_buffer::SharedBuffer;

    use super::{
        ChannelLayout, Data, Emitter, FormatInfo, Negotiated, NodeDescriptor, OutputFormat,
        PortKind, Processor, Result, StreamEvent, bitrate, byte_format, emit_bytes, encode_error,
        pcm_spec, processor_descriptor, require,
    };
    use crate::opus_stream::{OpusEncodeBackend, OpusEncodeConfig, OpusStreamEncoder};

    /// A writer the encoder owns while this node drains it.
    mod shared_buffer {
        use std::sync::{Arc, Mutex, PoisonError};

        #[derive(Clone, Default)]
        pub struct SharedBuffer(pub Arc<Mutex<Vec<u8>>>);

        impl SharedBuffer {
            pub fn take(&self) -> Vec<u8> {
                std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
            }
        }

        impl std::io::Write for SharedBuffer {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
    }

    const RATES: &[u32] = &[8_000, 12_000, 16_000, 24_000, 48_000];
    const LAYOUTS: &[ChannelLayout] = &[ChannelLayout::Mono, ChannelLayout::Stereo];

    /// Ogg Opus (libopus, or the native encoder), ending with a proper end-of-stream page
    /// (K25).
    pub struct OpusEncoder {
        format: OutputFormat,
        encoder: Option<OpusStreamEncoder<SharedBuffer>>,
        buffer: SharedBuffer,
        pcm: Vec<f32>,
        written: u64,
    }

    impl OpusEncoder {
        pub fn new(format: OutputFormat) -> Self {
            Self {
                format,
                encoder: None,
                buffer: SharedBuffer::default(),
                pcm: Vec::new(),
                written: 0,
            }
        }

        fn drain(&mut self, out: &mut Emitter<'_>) -> Result<()> {
            let bytes = self.buffer.take();
            emit_bytes(out, &mut self.written, bytes)
        }
    }

    impl Processor for OpusEncoder {
        fn descriptor(&self) -> NodeDescriptor {
            processor_descriptor("opus_encoder", PortKind::Pcm, PortKind::Bytes)
        }

        fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
            let spec = pcm_spec(input)?;
            if let Some(constraint) = require(&spec, Some(RATES), Some(LAYOUTS)) {
                return Ok(Negotiated::Requires(constraint));
            }
            let backend = match self.format.params.extras.get("backend").map(String::as_str) {
                Some("native") => OpusEncodeBackend::Native,
                Some("libopus") => OpusEncodeBackend::Libopus,
                // The C encoder when it is built in, otherwise the native one.
                _ if cfg!(feature = "opus") => OpusEncodeBackend::Libopus,
                _ => OpusEncodeBackend::Native,
            };
            let config = OpusEncodeConfig {
                backend,
                sample_rate: spec.sample_rate,
                channels: u8::try_from(spec.channels.count()).unwrap_or(2),
                bitrate: bitrate(&self.format).unwrap_or(128_000),
                frame_size: spec.sample_rate as usize / 50,
                ..OpusEncodeConfig::default()
            };
            let encoder = OpusStreamEncoder::new(self.buffer.clone(), config)
                .map_err(|e| encode_error(format!("Opus: {e}")))?;
            self.encoder = Some(encoder);
            Ok(Negotiated::Output(byte_format(&self.format)))
        }

        fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
            let Data::Pcm(block) = data else {
                return Err(encode_error("an encoder takes decoded audio"));
            };
            let encoder = self
                .encoder
                .as_mut()
                .ok_or_else(|| encode_error("the Opus encoder was not configured"))?;
            self.pcm.resize(block.frames() * block.channels(), 0.0);
            block.write_interleaved(&mut self.pcm);
            encoder
                .write(&self.pcm)
                .map_err(|e| encode_error(format!("Opus: {e}")))?;
            self.drain(out)
        }

        fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
            if matches!(event, StreamEvent::EndOfStream)
                && let Some(encoder) = &mut self.encoder
            {
                if let Some(mut writer) = encoder
                    .finish()
                    .map_err(|e| encode_error(format!("Opus: {e}")))?
                {
                    writer
                        .flush()
                        .map_err(|e| encode_error(format!("Opus: {e}")))?;
                }
                self.drain(out)?;
            }
            out.emit_event(event.clone())
        }
    }
}

mod wav {
    use super::{
        Data, Emitter, ErrorKind, FormatInfo, Negotiated, NodeDescriptor, OutputFormat,
        PipelineError, PortKind, Processor, Result, SampleFormat, StreamEvent, byte_format,
        emit_bytes, encode_error, pcm_spec, processor_descriptor,
    };

    /// RIFF WAVE with integer PCM (16, 24, or 32 bit). The header declares an unknown
    /// length (streamed), which decoders accept.
    pub struct WavEncoder {
        format: OutputFormat,
        bytes_per_sample: usize,
        header: Option<Vec<u8>>,
        written: u64,
    }

    impl WavEncoder {
        pub fn new(format: OutputFormat, sample_format: SampleFormat) -> Result<Self> {
            let bytes_per_sample = match sample_format {
                SampleFormat::S16 => 2,
                SampleFormat::S24 => 3,
                SampleFormat::S32 => 4,
                other => {
                    return Err(PipelineError::new(
                        ErrorKind::Unsupported,
                        format!("WAV output in {other:?} is not supported"),
                    ));
                }
            };
            Ok(Self {
                format,
                bytes_per_sample,
                header: None,
                written: 0,
            })
        }
    }

    impl Processor for WavEncoder {
        fn descriptor(&self) -> NodeDescriptor {
            processor_descriptor("wav_encoder", PortKind::Pcm, PortKind::Bytes)
                .with_config("bits", &(self.bytes_per_sample * 8))
        }

        fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
            let spec = pcm_spec(input)?;
            let channels = u32::from(spec.channels.count());
            let bytes = u32::try_from(self.bytes_per_sample).unwrap_or(2);
            let block_align = channels * bytes;
            let mut header = Vec::with_capacity(44);
            header.extend_from_slice(b"RIFF");
            header.extend_from_slice(&u32::MAX.to_le_bytes());
            header.extend_from_slice(b"WAVEfmt ");
            header.extend_from_slice(&16u32.to_le_bytes());
            header.extend_from_slice(&1u16.to_le_bytes());
            header.extend_from_slice(&u16::try_from(channels).unwrap_or(2).to_le_bytes());
            header.extend_from_slice(&spec.sample_rate.to_le_bytes());
            header.extend_from_slice(&(spec.sample_rate * block_align).to_le_bytes());
            header.extend_from_slice(&u16::try_from(block_align).unwrap_or(4).to_le_bytes());
            header.extend_from_slice(&u16::try_from(bytes * 8).unwrap_or(16).to_le_bytes());
            header.extend_from_slice(b"data");
            header.extend_from_slice(&(u32::MAX - 36).to_le_bytes());
            self.header = Some(header);
            Ok(Negotiated::Output(byte_format(&self.format)))
        }

        fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
            let Data::Pcm(block) = data else {
                return Err(encode_error("an encoder takes decoded audio"));
            };
            let mut bytes = self.header.take().unwrap_or_default();
            let scale = f64::from((1u32 << (self.bytes_per_sample * 8 - 1)) - 1);
            bytes.reserve(block.frames() * block.channels() * self.bytes_per_sample);
            for frame in 0..block.frames() {
                for channel in 0..block.channels() {
                    let sample = f64::from(block.plane(channel)[frame].clamp(-1.0, 1.0));
                    #[allow(clippy::cast_possible_truncation)]
                    let value = (sample * scale).round() as i32;
                    bytes.extend_from_slice(&value.to_le_bytes()[..self.bytes_per_sample]);
                }
            }
            emit_bytes(out, &mut self.written, bytes)
        }

        fn on_event(&mut self, event: &StreamEvent, out: &mut Emitter<'_>) -> Result<()> {
            if matches!(event, StreamEvent::EndOfStream)
                && let Some(header) = self.header.take()
            {
                emit_bytes(out, &mut self.written, header)?;
            }
            out.emit_event(event.clone())
        }
    }
}
