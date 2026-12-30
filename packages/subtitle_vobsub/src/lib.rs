//! `VobSub` subtitles: the bitmaps (subpictures) of DVDs, as [`SubtitlePicture`]s that
//! `moosicbox_video_filters` draws onto video.
//!
//! * [`VobSubConfig`] - the screen size and the 16 colours of the disc, from the text of an
//!   `.idx` file (which Matroska keeps as the track's codec private data) or from a disc
//! * [`VobSubDecoder`] - subpicture units in, pictures out
//!
//! # Example
//!
//! ```rust
//! use moosicbox_subtitle_vobsub::{
//!     VobSubConfig, VobSubDecoder, VobSubError,
//!     models::{Rational, Timestamp},
//! };
//!
//! fn first(codec_private: &[u8], block: &[u8]) -> Result<(), VobSubError> {
//!     let config = VobSubConfig::from_idx(&String::from_utf8_lossy(codec_private));
//!     let mut decoder = VobSubDecoder::new(config);
//!     decoder.send(block, Timestamp::zero(Rational::MILLISECONDS))?;
//!     while let Some(picture) = decoder.receive() {
//!         println!("{:?} to {:?}", picture.start, picture.end);
//!     }
//!     Ok(())
//! }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod config;
mod decoder;
mod unit;

pub use config::VobSubConfig;
pub use decoder::{VobSubDecoder, VobSubError};
pub use moosicbox_video_filters::{OverlayColor, SubtitleBitmap, SubtitlePicture};
pub use moosicbox_video_pipeline_models as models;
