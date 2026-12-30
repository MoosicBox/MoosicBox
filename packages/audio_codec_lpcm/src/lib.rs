//! Decoders for the linear PCM of optical discs: DVD-Video's grouped samples and Blu-ray's
//! packets with a channel assignment.
//!
//! [`LpcmDecoderFactory`] opens them for an audio pipeline's
//! [`DecodeNode`](moosicbox_audio_pipeline::nodes::DecodeNode). [`DvdLpcmHeader`] and
//! [`BlurayLpcmHeader`] read a packet's header alone, for a demuxer that must announce the
//! format before any audio is decoded.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![forbid(unsafe_code)]

mod bluray;
mod dvd;

use moosicbox_audio_pipeline::{
    CodecPrivate, ErrorKind, PipelineError, Result,
    models::{Codec, PacketFormat, SampleFormat},
    nodes::{AudioDecoderFactory, AudioPacketDecoder},
};

pub use bluray::{BlurayLpcmDecoder, BlurayLpcmHeader};
pub use dvd::{DvdLpcmDecoder, DvdLpcmHeader};

/// Opens [`DvdLpcmDecoder`] for [`Codec::DvdLpcm`] and [`BlurayLpcmDecoder`] for
/// [`Codec::BlurayLpcm`].
#[derive(Debug, Clone, Copy, Default)]
pub struct LpcmDecoderFactory;

impl AudioDecoderFactory for LpcmDecoderFactory {
    fn name(&self) -> &'static str {
        "lpcm"
    }

    fn supports(&self, format: &PacketFormat) -> bool {
        matches!(format.codec, Codec::DvdLpcm | Codec::BlurayLpcm)
    }

    fn open(
        &self,
        format: &PacketFormat,
        _private: Option<&CodecPrivate>,
    ) -> Result<Box<dyn AudioPacketDecoder>> {
        match format.codec {
            Codec::DvdLpcm => Ok(Box::new(DvdLpcmDecoder::new())),
            Codec::BlurayLpcm => Ok(Box::new(BlurayLpcmDecoder::new())),
            codec => Err(PipelineError::new(
                ErrorKind::Unsupported,
                format!("{codec:?} is not a disc's LPCM"),
            )),
        }
    }
}

fn corrupt(message: impl Into<String>) -> PipelineError {
    PipelineError::new(ErrorKind::Decode, message)
}

/// The native format of samples of `bits`: 20 bits are carried in 24.
const fn source_format(bits: u8) -> SampleFormat {
    if bits == 16 {
        SampleFormat::S16
    } else {
        SampleFormat::S24
    }
}

fn from_i16(bytes: [u8; 2]) -> f32 {
    f32::from(i16::from_be_bytes(bytes)) / 32_768.0
}

/// A 24-bit sample, or a 20-bit one with its low nibble zero.
#[allow(clippy::cast_precision_loss)] // 24 bits fit an `f32`
fn from_i24([high, middle, low]: [u8; 3]) -> f32 {
    (i32::from_be_bytes([high, middle, low, 0]) >> 8) as f32 / 8_388_608.0
}
