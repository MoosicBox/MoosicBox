//! Audio decoding for `MoosicBox`: the audio pipeline's demuxer and decoder nodes
//! ([`pipeline::SymphoniaDemuxer`], [`pipeline::SymphoniaDecoder`]) on symphonia, with the
//! native Opus decoder registered for Ogg Opus, and probing of a file's format and duration
//! ([`pipeline::probe`], [`pipeline::probe_file`]).

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![warn(rust_2018_idioms)]
#![forbid(unsafe_code)]

use thiserror::Error;

/// The format probe: symphonia's formats, plus the standalone Ogg Opus reader when Opus
/// is enabled.
#[must_use]
pub fn create_format_probe() -> symphonia::core::formats::probe::Probe {
    #[cfg(feature = "opus-base")]
    {
        moosicbox_opus::create_opus_probe()
    }
    #[cfg(not(feature = "opus-base"))]
    {
        let mut probe = symphonia::core::formats::probe::Probe::new();
        symphonia::default::register_enabled_formats(&mut probe);
        probe
    }
}

pub use options::{DecodeOptions, OpusDecodeBackend};
mod options;

pub mod pipeline;

/// Errors creating a decoder.
#[derive(Debug, Error)]
pub enum DecodeError {
    /// An error from the symphonia media framework.
    #[error(transparent)]
    Symphonia(#[from] symphonia::core::errors::Error),
    /// The media source is invalid or unsupported.
    #[error("Invalid source")]
    InvalidSource,
}
