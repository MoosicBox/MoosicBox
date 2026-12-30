//! Audio encoding for `MoosicBox`: the audio pipeline's encoder nodes.
//!
//! [`pipeline::encoder`] builds the encoder for an output format: AAC in ADTS (`aac`, fdk-aac),
//! MP3 (`mp3`, LAME), FLAC (`flac`), Ogg Opus (`opus`, the native Rust encoder), and WAV.
//! [`pipeline::packet_encoder`] builds the one that emits packets for a muxer (AAC, Opus).
//! [`pipeline::range`] encodes exact byte ranges of formats with a fixed byte layout.
//! [`opus_stream`] is the Ogg Opus stream encoder behind the Opus node.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

#[cfg(feature = "opus")]
pub mod opus_stream;

pub mod pipeline;
