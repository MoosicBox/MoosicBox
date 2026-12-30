//! A Matroska and `WebM` demuxer (RFC 9559, over EBML, RFC 8794).
//!
//! [`Demuxer`] reads a file through [`std::io::Read`] and [`std::io::Seek`]: its
//! [`Info`], its [`Track`]s with their codec configuration, and its frames as [`Packet`]s
//! in the order they are stored, with exact timestamps. [`Demuxer::select_tracks`] leaves
//! other tracks' data unread, and [`Demuxer::seek`] goes to the keyframe before a time.
//!
//! Handled: segments and clusters of unknown size, `SimpleBlock`s and `BlockGroup`s, Xiph,
//! EBML and fixed-size lacing, any `TimestampScale`, zlib and header-stripping compression.
//! Chapters, tags and attachments are skipped.
//!
//! Files are untrusted: malformed input gives an [`Error`], never a panic, and elements
//! larger than a fixed limit are refused before memory is allocated for them.
//!
//! ```rust,no_run
//! use moosicbox_matroska::{Demuxer, TrackKind};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut demuxer = Demuxer::open(std::fs::File::open("title.mkv")?)?;
//! let video = demuxer
//!     .tracks()
//!     .iter()
//!     .find(|x| x.kind == TrackKind::Video)
//!     .ok_or("no video")?
//!     .number;
//! demuxer.select_tracks([video])?;
//! while let Some(packet) = demuxer.next_packet()? {
//!     println!("{} {} bytes", packet.timestamp, packet.data.len());
//! }
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod block;
mod demuxer;
mod ebml;
mod error;
mod ids;
mod track;

pub use demuxer::{CuePoint, Demuxer, Info, Packet, Packets};
pub use error::{Error, Result};
pub use track::{AudioTrack, Crop, Track, TrackKind, VideoTrack};
