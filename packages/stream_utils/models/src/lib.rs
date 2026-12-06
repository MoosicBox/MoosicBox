#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![doc = include_str!("../README.md")]
#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::{format, string::String, vec::Vec};
use core::time::Duration;

use serde::{Deserialize, Serialize};

/// How a segmented stream's segments are packaged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Container {
    /// Fragmented MP4 (CMAF): an initialization segment with the stream's
    /// description, then `moof` + `mdat` fragments.
    Mp4,
    /// MPEG transport stream segments, as HLS commonly uses.
    MpegTs,
}

impl Container {
    /// The MIME type of the stream the segments make up.
    #[must_use]
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Mp4 => "audio/mp4",
            Self::MpegTs => "video/mp2t",
        }
    }

    /// The file extension that identifies the stream to a demuxer.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::MpegTs => "ts",
        }
    }
}

/// A range of bytes in a resource, both ends inclusive, as HTTP's `Range`
/// header and DASH's `mediaRange` write them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRange {
    /// The first byte.
    pub start: u64,
    /// The last byte.
    pub end: u64,
}

impl ByteRange {
    /// How many bytes the range covers.
    #[must_use]
    pub const fn len(self) -> u64 {
        self.end.saturating_sub(self.start).saturating_add(1)
    }

    /// Whether the range covers no bytes, which an inclusive range never does.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.end < self.start
    }

    /// The range as an HTTP `Range` header value.
    #[must_use]
    pub fn header_value(self) -> String {
        format!("bytes={}-{}", self.start, self.end)
    }
}

/// One HTTP resource of a segmented stream, or a range of one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    /// Where the segment is.
    pub url: String,
    /// The part of the resource at `url` that is the segment, when segments
    /// are ranges of one file.
    pub byte_range: Option<ByteRange>,
    /// How much audio the segment holds, when the manifest says.
    pub duration: Option<Duration>,
}

impl Segment {
    /// A whole resource as a segment, of unknown duration.
    #[must_use]
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            byte_range: None,
            duration: None,
        }
    }

    /// The segment, holding `duration` of audio.
    #[must_use]
    pub const fn with_duration(mut self, duration: Duration) -> Self {
        self.duration = Some(duration);
        self
    }

    /// The segment, as `range` of its resource.
    #[must_use]
    pub const fn with_byte_range(mut self, range: ByteRange) -> Self {
        self.byte_range = Some(range);
        self
    }
}

/// Audio split across several HTTP resources, read in order as one stream:
/// the initialization segment, if any, then each media segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentedStream {
    /// How the segments are packaged.
    pub container: Container,
    /// The segment that describes the stream, read before any media segment.
    pub init: Option<Segment>,
    /// The media segments, in playback order.
    pub segments: Vec<Segment>,
}

impl SegmentedStream {
    /// The stream's length, when every media segment's duration is known.
    #[must_use]
    pub fn duration(&self) -> Option<Duration> {
        self.segments
            .iter()
            .try_fold(Duration::ZERO, |total, segment| {
                segment.duration.map(|x| total.saturating_add(x))
            })
    }

    /// The media segment that holds `time`, with the time it starts at, when
    /// the durations up to it are known. Past the end, it's the last segment.
    #[must_use]
    pub fn segment_at(&self, time: Duration) -> Option<(usize, Duration)> {
        let mut start = Duration::ZERO;
        let last = self.segments.len().checked_sub(1)?;

        for (index, segment) in self.segments.iter().enumerate() {
            let end = start.saturating_add(segment.duration?);
            if time < end || index == last {
                return Some((index, start));
            }
            start = end;
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn stream(durations: &[Option<u64>]) -> SegmentedStream {
        SegmentedStream {
            container: Container::Mp4,
            init: Some(Segment::new("init.mp4")),
            segments: durations
                .iter()
                .enumerate()
                .map(|(i, duration)| {
                    let segment = Segment::new(format!("{i}.mp4"));
                    match duration {
                        Some(x) => segment.with_duration(Duration::from_secs(*x)),
                        None => segment,
                    }
                })
                .collect(),
        }
    }

    #[test]
    fn duration_is_the_sum_when_every_segment_says() {
        assert_eq!(
            stream(&[Some(4), Some(4), Some(2)]).duration(),
            Some(Duration::from_secs(10))
        );
        assert_eq!(stream(&[Some(4), None]).duration(), None);
        assert_eq!(stream(&[]).duration(), Some(Duration::ZERO));
    }

    #[test]
    fn segment_at_finds_the_segment_holding_a_time() {
        let stream = stream(&[Some(4), Some(4), Some(2)]);
        let at = |secs| stream.segment_at(Duration::from_millis(secs));

        assert_eq!(at(0), Some((0, Duration::ZERO)));
        assert_eq!(at(3_999), Some((0, Duration::ZERO)));
        assert_eq!(at(4_000), Some((1, Duration::from_secs(4))));
        assert_eq!(at(9_000), Some((2, Duration::from_secs(8))));
        // Past the end is the last segment
        assert_eq!(at(60_000), Some((2, Duration::from_secs(8))));
    }

    #[test]
    fn segment_at_needs_the_durations_up_to_the_time() {
        let stream = stream(&[Some(4), None, Some(4)]);

        assert_eq!(
            stream.segment_at(Duration::from_secs(1)),
            Some((0, Duration::ZERO))
        );
        assert_eq!(stream.segment_at(Duration::from_secs(5)), None);
        assert_eq!(self::stream(&[]).segment_at(Duration::ZERO), None);
    }

    #[test]
    fn byte_ranges_are_inclusive() {
        let range = ByteRange {
            start: 100,
            end: 199,
        };

        assert_eq!(range.len(), 100);
        assert!(!range.is_empty());
        assert_eq!(range.header_value(), "bytes=100-199");
    }
}
