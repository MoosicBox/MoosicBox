//! HLS playlists (RFC 8216) for fragmented MP4, and the RFC 6381 codec strings in them.
//!
//! * [`MasterPlaylist`] lists a title's [`Variant`]s (one video rung each, with bandwidth,
//!   size, frame rate and codecs) and the [`AudioRendition`]s that go with them
//! * [`MediaPlaylist`] lists the segments of one rendition of a whole title
//! * [`codecs`] names codecs from their configuration: `avc1.64001f`, `mp4a.40.2`
//!
//! Playlists are written from plain values, without I/O: `render` checks them and gives the
//! text.
//!
//! ```rust
//! use moosicbox_hls::{AudioRendition, MasterPlaylist, Variant, codecs};
//! use moosicbox_video_pipeline_models::{CodecConfig, Rational};
//!
//! # fn main() -> Result<(), moosicbox_hls::Error> {
//! let avcc = CodecConfig::Avc(vec![1, 0x64, 0, 0x1F, 0xFF, 0xE0, 0]);
//! let master = MasterPlaylist {
//!     audio: vec![AudioRendition::new("audio", "English", "audio/index.m3u8")],
//!     variants: vec![Variant {
//!         average_bandwidth: Some(2_600_000),
//!         resolution: Some((1_280, 720)),
//!         frame_rate: Rational::new(24_000, 1_001),
//!         codecs: vec![codecs::video(&avcc)?, codecs::OPUS.to_string()],
//!         audio_group: Some("audio".to_string()),
//!         ..Variant::new("720p/index.m3u8", 3_200_000)
//!     }],
//! };
//! assert!(master.render()?.contains(r#"CODECS="avc1.64001f,opus",RESOLUTION=1280x720"#));
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub mod codecs;
mod error;
mod master;
mod media;
mod text;

pub use error::Error;
pub use master::{AudioRendition, MasterPlaylist, Variant};
pub use media::{MediaPlaylist, Segment};

/// The media type of playlists, for the `Content-Type` header.
pub const CONTENT_TYPE: &str = "application/vnd.apple.mpegurl";

/// The protocol version of the playlists, the one fragmented MP4 is commonly served with.
const VERSION: u8 = 7;
