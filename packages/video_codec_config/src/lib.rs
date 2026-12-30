//! Decoder configuration records for MP4 (`avcC`, `hvcC`, `av1C`) built from what encoders
//! write in band, and the bitstream forms MP4 samples use.
//!
//! Encoders produce Annex B NAL units or AV1 temporal units with their parameter sets in band.
//! MP4 wants the parameter sets once, in the sample entry, and samples without them. This
//! crate does that conversion, and reads the records back:
//!
//! * [`avc::AvcConfig`], [`hevc::HevcConfig`], [`av1::Av1Config`] - the three records, built
//!   from an access unit, written as a [`CodecConfig`], and parsed from bytes
//! * [`avc::sample`], [`hevc::sample`], [`av1::sample`] - an access unit as an MP4 sample
//! * [`avc::SpsInfo`], [`hevc::SpsInfo`], [`av1::SequenceHeader`] - what a parameter set says
//! * [`avc::with_vui_signal`] - puts colour and sample aspect into an SPS that lacks them
//! * [`level::h264`], [`level::hevc`], [`level::av1`] - the lowest level a stream fits
//! * [`bits`], [`nal`] - the bit and NAL layers below
//!
//! It parses untrusted bytes: malformed input is a [`ConfigError`], never a panic.
//!
//! [`CodecConfig`]: moosicbox_video_pipeline_models::CodecConfig

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub mod av1;
pub mod avc;
pub mod bits;
pub mod hevc;
pub mod level;
pub mod nal;

/// Why a parameter set or configuration record cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ConfigError {
    /// The data ends inside a field.
    #[error("the data ends too early")]
    Truncated,
    /// A field has a value the format does not allow.
    #[error("invalid: {0}")]
    Invalid(&'static str),
    /// A parameter set the record needs is not there.
    #[error("missing {0}")]
    Missing(&'static str),
}

/// Appends a 16-bit big-endian length and `unit`, as `avcC` and `hvcC` store parameter sets.
fn push_u16_prefixed(out: &mut Vec<u8>, unit: &[u8]) -> Result<(), ConfigError> {
    let length =
        u16::try_from(unit.len()).map_err(|_| ConfigError::Invalid("parameter set too long"))?;
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(unit);
    Ok(())
}

/// Splits a 16-bit-length-prefixed parameter set off `data`.
fn take_u16_prefixed<'a>(data: &mut &'a [u8]) -> Result<&'a [u8], ConfigError> {
    let length = usize::from(u16::from_be_bytes([take_byte(data)?, take_byte(data)?]));
    let (unit, rest) = data
        .split_at_checked(length)
        .ok_or(ConfigError::Truncated)?;
    *data = rest;
    Ok(unit)
}

/// Splits a byte off `data`.
fn take_byte(data: &mut &[u8]) -> Result<u8, ConfigError> {
    let (&byte, rest) = data.split_first().ok_or(ConfigError::Truncated)?;
    *data = rest;
    Ok(byte)
}

/// Adds a parameter set unless the same bytes are there already.
fn push_unique(sets: &mut Vec<Vec<u8>>, unit: &[u8]) {
    if !sets.iter().any(|set| set == unit) {
        sets.push(unit.to_vec());
    }
}
