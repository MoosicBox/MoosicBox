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
//! For audio next to video in one container, [`packet_encoder`] builds encoders that emit
//! packets instead, with the codec's configuration for the muxer.
//!
//! [`encoder`] and [`packet_encoder`] are the one place codec features are consulted: they
//! build the node for an [`OutputFormat`], or report the format as unsupported.

use std::collections::BTreeSet;

use bytes::Bytes;
#[cfg(any(feature = "aac", feature = "mp3", feature = "opus"))]
use moosicbox_audio_pipeline::models::RateControl;
use moosicbox_audio_pipeline::{
    ByteChunk, Data, Emitter, ErrorKind, FormatConstraint, FormatInfo, Negotiated, PipelineError,
    Processor, Result, StreamEvent,
    models::{
        ByteFormat, ChannelLayout, Codec, Container, Epoch, Format, NodeDescriptor, OutputFormat,
        PortKind, SampleFormat, StreamSpec,
    },
    node::pcm_spec,
    segment::processor_descriptor,
};

fn encode_error(message: impl std::fmt::Display) -> PipelineError {
    PipelineError::new(ErrorKind::Encode, message.to_string())
}

/// Where an encoder's output sits in the full encoded stream, and the first byte of it to
/// emit. A streamed encode starts at byte 0 and emits everything; a range encode
/// (`range`) starts at a frame boundary and drops bytes until the requested offset. Either
/// way, every chunk's `offset` is its position in the full stream.
#[derive(Debug, Clone, Copy, Default)]
struct ByteOut {
    position: u64,
    emit_from: u64,
    /// The exact length the stream must end at (range encodes).
    end: Option<u64>,
}

impl ByteOut {
    /// Output whose first byte is at `position` in the full stream, emitted from `emit_from`.
    const fn starting_at(position: u64, emit_from: u64) -> Self {
        Self {
            position,
            emit_from,
            end: None,
        }
    }

    /// Output placed for a range encode.
    const fn for_range(plan: &range::RangePlan) -> Self {
        Self {
            position: plan.output_start,
            emit_from: plan.emit_from,
            end: Some(plan.len),
        }
    }

    /// Checks, at the end of the stream, that a range encode produced exactly its promised
    /// length (so a `Content-Length` sent up front was true).
    fn finish(&self) -> Result<()> {
        match self.end {
            Some(end) if end != self.position => Err(encode_error(format!(
                "the encoding is {} bytes, not the {end} promised; the source length was wrong",
                self.position
            ))),
            _ => Ok(()),
        }
    }

    /// Emits the part of `bytes` (the next bytes of the stream) at or after `emit_from`.
    fn emit(&mut self, out: &mut Emitter<'_>, bytes: Vec<u8>) -> Result<()> {
        let start = self.position;
        self.position += bytes.len() as u64;
        if let Some(end) = self.end
            && self.position > end
        {
            return Err(encode_error(format!(
                "the encoding passed its promised {end} bytes (at {}); the source length was wrong",
                self.position
            )));
        }
        if self.position <= self.emit_from {
            return Ok(());
        }
        let mut data = Bytes::from(bytes);
        let offset = start.max(self.emit_from);
        if start < self.emit_from {
            data = data.slice(usize::try_from(self.emit_from - start).map_err(encode_error)?..);
        }
        out.emit(Data::Bytes(ByteChunk {
            data,
            offset,
            epoch: Epoch::INITIAL,
        }))
    }
}

fn byte_format(format: &OutputFormat) -> FormatInfo {
    FormatInfo::new(Format::Bytes(ByteFormat {
        container: Some(format.container),
        codec: Some(format.codec),
        mime_type: Some(format.mime_type().to_string()),
        len: None,
    }))
}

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

#[cfg(any(feature = "aac", feature = "mp3", feature = "opus"))]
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
        (Codec::Flac, Container::Flac) => Ok(Box::new(flac::FlacEncoder::new(format.clone())?)),
        #[cfg(feature = "opus")]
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

/// Builds the encoder node that emits `format`'s codec as packets, for a muxer to frame.
///
/// The node's output format carries the codec's
/// [`AudioCodecConfig`](moosicbox_audio_pipeline::models::AudioCodecConfig) as private data.
/// The container of `format` is the muxer's business and is not looked at.
///
/// # Errors
///
/// * If the codec has no packet encoder, or its feature is not enabled
/// * If the codec's settings are invalid
pub fn packet_encoder(format: &OutputFormat) -> Result<Box<dyn Processor>> {
    match format.codec {
        #[cfg(feature = "aac")]
        Codec::Aac => Ok(Box::new(AacPacketEncoder::new(bitrate(format)))),
        #[cfg(feature = "opus")]
        Codec::Opus => Ok(Box::new(OpusPacketEncoder::new(
            opus::OpusSettings::from_format(format)?,
        ))),
        codec => Err(PipelineError::new(
            ErrorKind::Unsupported,
            format!("encoding {codec:?} to packets is not supported by this build"),
        )),
    }
}

/// How many priming samples (per channel) the encoder for `format` puts before the audio.
///
/// For a stream at `sample_rate` with `channels`, the decoded stream starts with that many
/// samples that aren't the audio's, which a player skips for gapless playback.
///
/// # Errors
///
/// * If the codec's priming isn't known, or its feature is not enabled
/// * If the encoder refuses the rate, channel count or bitrate
pub fn priming_samples(format: &OutputFormat, sample_rate: u32, channels: u16) -> Result<u32> {
    match (format.codec, format.container) {
        #[cfg(feature = "aac")]
        (Codec::Aac, Container::Adts) => aac::priming_samples(format, sample_rate, channels),
        (codec, container) => {
            let _ = (sample_rate, channels);
            Err(PipelineError::new(
                ErrorKind::Unsupported,
                format!("the priming of {codec:?} in {container:?} is not known in this build"),
            ))
        }
    }
}

/// Whether [`encoder`] can build an encoder for `format` in this build.
#[must_use]
pub fn supports(format: &OutputFormat) -> bool {
    encoder(format).is_ok()
}

pub mod range;

#[cfg(feature = "aac")]
mod aac;

#[cfg(feature = "aac")]
pub use aac::AacPacketEncoder;

#[cfg(feature = "mp3")]
mod mp3;

#[cfg(feature = "flac")]
mod flac;

#[cfg(feature = "opus")]
pub mod opus;

#[cfg(feature = "opus")]
mod opus_packet;

#[cfg(feature = "opus")]
pub use opus_packet::OpusPacketEncoder;

#[cfg(any(feature = "aac", feature = "opus"))]
mod packets;

mod wav;
