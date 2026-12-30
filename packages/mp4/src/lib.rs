//! A fragmented MP4 (ISO BMFF, ISO/IEC 14496-12) writer for streaming, and a reader of what
//! it writes.
//!
//! * [`InitSegment`] is the header (`ftyp` and `moov`): what the tracks hold, without samples.
//! * [`Fragment`] is a run of samples of one or more tracks (`moof` and `mdat`), at an absolute
//!   time, so that a fragment does not depend on those before it.
//!
//! An init segment followed by any fragments in time order is a playable file; HLS serves them
//! as separate files. Video goes in as H.264, HEVC or AV1, audio as AAC or Opus.
//!
//! Both read back from bytes ([`InitSegment::from_bytes`], [`Fragment::read_all`]), and
//! [`Boxes`] walks any file's boxes. The reader is for tests and for files this crate wrote;
//! it is no general demuxer, but malformed input gives an [`Error`], never a panic.
//!
//! ```rust
//! use std::num::NonZeroU32;
//!
//! use moosicbox_mp4::{Fragment, InitSegment, OpusConfig, SampleEntry, TimedSample, Track, TrackFragment};
//! use moosicbox_video_pipeline_models::{Rational, Timestamp};
//!
//! # fn main() -> Result<(), moosicbox_mp4::Error> {
//! let timescale = NonZeroU32::new(48_000).unwrap();
//! let opus = OpusConfig::stereo(312);
//! let init = InitSegment::new(vec![Track::new(1, timescale, SampleEntry::Opus(opus))]);
//! let mut file = init.to_vec()?;
//!
//! let clock = Rational::per_second(48_000);
//! let packets = (0..50).map(|x| {
//!     let start = Timestamp::new(x * 960, clock);
//!     TimedSample::audio(vec![0xFC, 0xFF, 0xFE], start, Timestamp::new(960, clock))
//! });
//! let run = TrackFragment::from_timed(1, timescale, packets)?;
//! Fragment { sequence: 1, tracks: vec![run] }.write_to(&mut file)?;
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod boxes;
mod entry;
mod error;
mod fragment;
mod init;
mod reader;

pub use boxes::{BoxRef, Boxes};
pub use entry::{AacConfig, OpusConfig, OpusMapping, SampleEntry, VideoEntry};
pub use error::{Error, Result};
pub use fragment::{Fragment, Sample, TimedSample, TrackFragment};
pub use init::{Edit, InitSegment, Track};
