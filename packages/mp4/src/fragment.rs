//! Fragments: `moof` and `mdat`.

use std::{io::Write, num::NonZeroU32};

use bytes::Bytes;
use moosicbox_video_pipeline_models::Timestamp;

use crate::{
    boxes::{put_u32, put_u64, to_u32, write_box, write_full_box},
    error::{Error, Result},
    init::seconds,
};

/// `tfhd`: data offsets count from the start of the `moof`.
pub const DEFAULT_BASE_IS_MOOF: u32 = 0x02_0000;

/// `trun` flags: which fields it has.
pub mod run {
    pub const DATA_OFFSET: u32 = 0x00_0001;
    pub const FIRST_SAMPLE_FLAGS: u32 = 0x00_0004;
    pub const DURATION: u32 = 0x00_0100;
    pub const SIZE: u32 = 0x00_0200;
    pub const FLAGS: u32 = 0x00_0400;
    pub const COMPOSITION_OFFSET: u32 = 0x00_0800;
}

/// Sample flags: whether it is no sync sample.
pub const NOT_SYNC: u32 = 0x0001_0000;
/// Sample flags of a keyframe: it depends on no other sample.
const SYNC_FLAGS: u32 = 0x0200_0000;
/// Sample flags of any other frame: it depends on others, and is no sync sample.
const NOT_SYNC_FLAGS: u32 = 0x0100_0000 | NOT_SYNC;

/// The size of the header of the `mdat`.
const MDAT_HEADER: usize = 8;

/// A run of samples of one or more tracks: `moof` and `mdat`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fragment {
    /// The fragment's number, which increases through a file (from 1).
    pub sequence: u32,
    /// The samples of each track, one entry per track.
    pub tracks: Vec<TrackFragment>,
}

/// One track's samples in a fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackFragment {
    /// The id of the track.
    pub track_id: u32,
    /// The decoding time of the first sample, from the start of the track and in ticks of its
    /// timescale.
    pub base_decode_time: u64,
    /// The samples in decoding order.
    pub samples: Vec<Sample>,
}

/// One frame of a track, timed in ticks of the track's timescale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    /// The frame.
    pub data: Bytes,
    /// How long after this one the next sample is decoded.
    pub duration: u32,
    /// The presentation time minus the decoding time.
    pub composition_offset: i32,
    /// Whether decoding can start here.
    pub keyframe: bool,
}

/// One frame with its times in any time base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedSample {
    /// The frame.
    pub data: Bytes,
    /// When it is presented.
    pub pts: Timestamp,
    /// When it is decoded.
    pub dts: Timestamp,
    /// How long it lasts.
    pub duration: Timestamp,
    /// Whether decoding can start here.
    pub keyframe: bool,
}

impl TimedSample {
    /// An audio packet: a keyframe that is decoded when it is presented.
    #[must_use]
    pub fn audio(data: impl Into<Bytes>, pts: Timestamp, duration: Timestamp) -> Self {
        Self {
            data: data.into(),
            pts,
            dts: pts,
            duration,
            keyframe: true,
        }
    }
}

impl TrackFragment {
    /// The samples of track `track_id`, which has `timescale` ticks a second, from their times.
    ///
    /// Each time is rounded to a tick on its own, and durations are the differences, so
    /// rounding never adds up, and a frame has the same time in whichever fragment, of
    /// whichever run, it is.
    ///
    /// # Errors
    ///
    /// * If there are no samples
    /// * If decoding times are negative or go back, or times do not fit their fields
    pub fn from_timed(
        track_id: u32,
        timescale: NonZeroU32,
        samples: impl IntoIterator<Item = TimedSample>,
    ) -> Result<Self> {
        const RANGE: Error = Error::Invalid("a sample's time is out of range");
        let base = seconds(timescale);
        let ticks = |x: Timestamp| x.rescale(base).map(Timestamp::ticks).ok_or(RANGE);
        let mut samples = samples.into_iter().peekable();
        let first = samples
            .peek()
            .ok_or(Error::Invalid("a fragment without samples"))?;
        let base_decode_time = u64::try_from(ticks(first.dts)?).map_err(|_| RANGE)?;
        let mut timed = Vec::with_capacity(samples.size_hint().0);
        while let Some(sample) = samples.next() {
            let start = ticks(sample.dts)?;
            let end = match samples.peek() {
                Some(next) => ticks(next.dts)?,
                None => ticks(sample.dts.checked_add(sample.duration).ok_or(RANGE)?)?,
            };
            let difference = |to: i64| to.checked_sub(start).ok_or(RANGE);
            timed.push(Sample {
                duration: u32::try_from(difference(end)?)
                    .map_err(|_| Error::Invalid("decoding times go back or are too far apart"))?,
                composition_offset: i32::try_from(difference(ticks(sample.pts)?)?)
                    .map_err(|_| RANGE)?,
                keyframe: sample.keyframe,
                data: sample.data,
            });
        }
        Ok(Self {
            track_id,
            base_decode_time,
            samples: timed,
        })
    }

    /// The decoding time after the last sample, where the track's next fragment starts, in
    /// ticks of its timescale.
    #[must_use]
    pub fn end_decode_time(&self) -> u64 {
        self.samples
            .iter()
            .fold(self.base_decode_time, |time, sample| {
                time.saturating_add(sample.duration.into())
            })
    }

    /// Writes the `traf`, returning where in `out` its data offset goes.
    fn write(&self, out: &mut Vec<u8>) -> Result<usize> {
        if self.track_id == 0 || self.samples.is_empty() {
            return Err(Error::Invalid("a fragment without samples or a track id"));
        }
        let mut data_offset = 0;
        write_box(out, *b"traf", |out| {
            write_full_box(out, *b"tfhd", 0, DEFAULT_BASE_IS_MOOF, |out| {
                put_u32(out, self.track_id);
                Ok(())
            })?;
            write_full_box(out, *b"tfdt", 1, 0, |out| {
                put_u64(out, self.base_decode_time);
                Ok(())
            })?;
            // Offsets are signed only in version 1
            let version = u8::from(self.samples.iter().any(|x| x.composition_offset < 0));
            let flags =
                run::DATA_OFFSET | run::DURATION | run::SIZE | run::FLAGS | run::COMPOSITION_OFFSET;
            write_full_box(out, *b"trun", version, flags, |out| {
                put_u32(out, to_u32(self.samples.len())?);
                data_offset = out.len();
                put_u32(out, 0);
                for sample in &self.samples {
                    put_u32(out, sample.duration);
                    put_u32(out, to_u32(sample.data.len())?);
                    put_u32(
                        out,
                        if sample.keyframe {
                            SYNC_FLAGS
                        } else {
                            NOT_SYNC_FLAGS
                        },
                    );
                    put_u32(out, sample.composition_offset.cast_unsigned());
                }
                Ok(())
            })
        })?;
        Ok(data_offset)
    }
}

impl Fragment {
    /// Writes the fragment to `output`.
    ///
    /// # Errors
    ///
    /// * If there are no tracks, or one has no samples, no id, or the id of another
    /// * If the samples have 2 GiB or more
    /// * If writing fails
    pub fn write_to(&self, output: &mut impl Write) -> Result<()> {
        output.write_all(&self.head()?)?;
        for sample in self.samples() {
            output.write_all(&sample.data)?;
        }
        Ok(())
    }

    /// The bytes of the fragment.
    ///
    /// # Errors
    ///
    /// * As [`Self::write_to`], except for writing
    pub fn to_vec(&self) -> Result<Vec<u8>> {
        let mut out = self.head()?;
        out.reserve(self.samples().map(|x| x.data.len()).sum());
        for sample in self.samples() {
            out.extend_from_slice(&sample.data);
        }
        Ok(out)
    }

    fn samples(&self) -> impl Iterator<Item = &Sample> {
        self.tracks.iter().flat_map(|x| &x.samples)
    }

    /// The `moof`, and the header of the `mdat`.
    fn head(&self) -> Result<Vec<u8>> {
        if self.tracks.is_empty() {
            return Err(Error::Invalid("a fragment without tracks"));
        }
        for (index, track) in self.tracks.iter().enumerate() {
            if self.tracks[..index]
                .iter()
                .any(|x| x.track_id == track.track_id)
            {
                return Err(Error::Invalid("a track is in a fragment twice"));
            }
        }
        let mut out = vec![];
        let mut data_offsets = Vec::with_capacity(self.tracks.len());
        write_box(&mut out, *b"moof", |out| {
            write_full_box(out, *b"mfhd", 0, 0, |out| {
                put_u32(out, self.sequence);
                Ok(())
            })?;
            for track in &self.tracks {
                data_offsets.push(track.write(out)?);
            }
            Ok(())
        })?;
        // Each track's samples follow those of the one before
        let mut position = out.len() + MDAT_HEADER;
        let mut size = MDAT_HEADER;
        for (track, at) in self.tracks.iter().zip(data_offsets) {
            // Offsets are signed
            let offset = i32::try_from(position)
                .map_err(|_| Error::Invalid("a fragment of 2 GiB or more"))?;
            out[at..at + 4].copy_from_slice(&offset.to_be_bytes());
            let length: usize = track.samples.iter().map(|x| x.data.len()).sum();
            position += length;
            size += length;
        }
        if i32::try_from(position).is_err() {
            return Err(Error::Invalid("a fragment of 2 GiB or more"));
        }
        put_u32(&mut out, to_u32(size)?);
        out.extend_from_slice(b"mdat");
        Ok(out)
    }
}
