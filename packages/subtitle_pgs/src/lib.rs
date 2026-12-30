//! PGS (HDMV Presentation Graphic Stream) subtitles: the bitmaps of Blu-ray discs, as
//! [`SubtitlePicture`]s that `moosicbox_video_filters` draws onto video.
//!
//! * [`PgsDecoder`] - segments in, as Matroska blocks and transport stream packets hold them,
//!   and the pictures they compose out
//! * [`sup_packets`] - the packets of a `.sup` file
//!
//! What is on the screen changes with each display set. Its picture replaces the one before,
//! so a picture without bitmaps clears the screen. Fades, which are sets with a new palette
//! only, are pictures of their own.
//!
//! # Example
//!
//! ```rust
//! use moosicbox_subtitle_pgs::{PgsDecoder, PgsError, sup_packets};
//!
//! fn list(sup: &[u8]) -> Result<(), PgsError> {
//!     let mut decoder = PgsDecoder::new();
//!     for packet in sup_packets(sup) {
//!         let packet = packet?;
//!         decoder.send(packet.data, packet.pts)?;
//!         while let Some(picture) = decoder.receive() {
//!             println!("{:?}: {} bitmaps", picture.start, picture.bitmaps.len());
//!         }
//!     }
//!     Ok(())
//! }
//! # list(&[]).unwrap();
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod bytes;
mod decoder;
mod object;
mod sup;

pub use decoder::{PgsDecoder, PgsError};
pub use moosicbox_video_filters::{OverlayColor, SubtitleBitmap, SubtitlePicture};
pub use moosicbox_video_pipeline_models as models;
pub use sup::{SupPacket, SupPackets, sup_packets};
