//! Which part of the output each segment covers (architecture V5).

use core::{fmt, ops::Range};

use moosicbox_video_pipeline_models::{Rational, Rounding, Timestamp};

/// A title cut into segments: segment `i` covers `[i·S, (i+1)·S)` seconds of output time.
///
/// What is left after the last whole segment becomes a segment of its own when it is at
/// least half a segment long, and otherwise part of the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(rename_all = "SCREAMING_SNAKE_CASE", try_from = "RawTimeline")
)]
pub struct SegmentTimeline {
    segment_seconds: Rational,
    duration: Timestamp,
    #[cfg_attr(feature = "serde", serde(skip_serializing))]
    count: u64,
}

/// The serialized form; the count follows from the rest.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
struct RawTimeline {
    segment_seconds: Rational,
    duration: Timestamp,
}

#[cfg(feature = "serde")]
impl TryFrom<RawTimeline> for SegmentTimeline {
    type Error = InvalidTimeline;

    fn try_from(raw: RawTimeline) -> Result<Self, InvalidTimeline> {
        Self::new(raw.segment_seconds, raw.duration)
    }
}

impl SegmentTimeline {
    /// A title of `duration` in segments of `segment_seconds`.
    ///
    /// # Errors
    ///
    /// * [`InvalidTimeline::NoDuration`] if `duration` is zero or negative
    /// * [`InvalidTimeline::TooLong`] if the segments' times do not fit the arithmetic
    pub fn new(segment_seconds: Rational, duration: Timestamp) -> Result<Self, InvalidTimeline> {
        if duration.ticks() <= 0 {
            return Err(InvalidTimeline::NoDuration);
        }
        // In half segments: an odd count is a remainder of at least S/2, a segment of its own.
        let half = segment_seconds
            .checked_mul(Rational::from_nonzero(
                core::num::NonZeroU32::MIN,
                core::num::NonZeroU32::MIN.saturating_add(1),
            ))
            .ok_or(InvalidTimeline::TooLong)?;
        let halves = duration
            .rescale_with(half, Rounding::Down)
            .and_then(|halves| u64::try_from(halves.ticks()).ok())
            .ok_or(InvalidTimeline::TooLong)?;
        Ok(Self {
            segment_seconds,
            duration,
            count: halves.div_ceil(2).max(1),
        })
    }

    /// The length of a segment, in seconds.
    #[must_use]
    pub const fn segment_seconds(&self) -> Rational {
        self.segment_seconds
    }

    /// The title's length.
    #[must_use]
    pub const fn duration(&self) -> Timestamp {
        self.duration
    }

    /// How many segments the title has; at least one.
    #[must_use]
    pub const fn segment_count(&self) -> u64 {
        self.count
    }

    /// The instant segment `segment` starts, or `None` past the last one.
    #[must_use]
    pub fn start(&self, segment: u64) -> Option<Timestamp> {
        (segment < self.count).then_some(())?;
        Some(Timestamp::new(
            i64::try_from(segment).ok()?,
            self.segment_seconds,
        ))
    }

    /// The instant segment `segment` ends: the next one's start, or the title's end. `None`
    /// past the last segment.
    #[must_use]
    pub fn end(&self, segment: u64) -> Option<Timestamp> {
        (segment < self.count).then_some(())?;
        self.start(segment + 1).or(Some(self.duration))
    }

    /// The segment that covers `at`: the first for a negative time, the last for one past
    /// the end.
    #[must_use]
    pub fn segment_at(&self, at: Timestamp) -> u64 {
        let last = self.count - 1;
        at.rescale_with(self.segment_seconds, Rounding::Down)
            .map_or(last, |segment| {
                u64::try_from(segment.ticks()).unwrap_or(0).min(last)
            })
    }

    /// The units of `grid` in segment `segment`: those that start in it. `None` past the last
    /// segment.
    ///
    /// Every unit that starts before the title ends is in exactly one segment.
    #[must_use]
    pub fn units(&self, segment: u64, grid: UnitGrid) -> Option<Range<u64>> {
        Some(grid.first_at(self.start(segment)?)?..grid.first_at(self.end(segment)?)?)
    }
}

/// A track's output as units of one fixed length laid end to end from time zero: video frames
/// at a constant rate, or audio packets.
///
/// Every run, from whichever segment, places its output on this grid, so segments of
/// different runs join without a gap or an overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct UnitGrid {
    unit_seconds: Rational,
}

impl UnitGrid {
    /// Units of `unit_seconds` each.
    #[must_use]
    pub const fn new(unit_seconds: Rational) -> Self {
        Self { unit_seconds }
    }

    /// The frames of a video at `frame_rate`.
    #[must_use]
    pub const fn frames(frame_rate: Rational) -> Self {
        Self::new(frame_rate.inverse())
    }

    /// The length of a unit, in seconds.
    #[must_use]
    pub const fn unit_seconds(self) -> Rational {
        self.unit_seconds
    }

    /// The instant `unit` starts, or `None` when it does not fit.
    #[must_use]
    pub fn start(self, unit: u64) -> Option<Timestamp> {
        Some(Timestamp::new(i64::try_from(unit).ok()?, self.unit_seconds))
    }

    /// The first unit that starts at or after `at` (zero for a negative time), or `None` when
    /// it does not fit.
    #[must_use]
    pub fn first_at(self, at: Timestamp) -> Option<u64> {
        let unit = at.rescale_with(self.unit_seconds, Rounding::Up)?.ticks();
        Some(u64::try_from(unit).unwrap_or(0))
    }

    /// The unit whose start is nearest to `at` (negative before time zero), or `None` when it
    /// does not fit.
    #[must_use]
    pub fn nearest(self, at: Timestamp) -> Option<i64> {
        Some(at.rescale(self.unit_seconds)?.ticks())
    }
}

/// Why a title cannot be cut into segments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum InvalidTimeline {
    /// The title has no length.
    NoDuration,
    /// The segments' times do not fit the arithmetic.
    TooLong,
}

impl fmt::Display for InvalidTimeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoDuration => "the title has no duration",
            Self::TooLong => "the title's segments do not fit the time arithmetic",
        })
    }
}

impl core::error::Error for InvalidTimeline {}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn seconds(count: u32) -> Rational {
        Rational::new(count, 1).unwrap()
    }

    fn timeline(segment: u32, millis: i64) -> SegmentTimeline {
        SegmentTimeline::new(
            seconds(segment),
            Timestamp::new(millis, Rational::MILLISECONDS),
        )
        .unwrap()
    }

    #[test]
    fn short_remainders_join_the_last_segment() {
        for (millis, count) in [
            (1, 1),
            (2_999, 1),
            (3_000, 1),
            (6_000, 1),
            (8_999, 1),
            (9_000, 2),
            (12_000, 2),
            (14_999, 2),
            (15_000, 3),
        ] {
            assert_eq!(timeline(6, millis).segment_count(), count, "{millis} ms");
        }
        let merged = timeline(6, 14_999);
        assert_eq!(
            merged.end(1),
            Some(Timestamp::new(14_999, Rational::MILLISECONDS))
        );
        assert_eq!(merged.start(2), None);
        assert_eq!(merged.end(2), None);
    }

    #[test]
    fn invalid_durations_are_refused() {
        for ticks in [0, -1] {
            assert_eq!(
                SegmentTimeline::new(seconds(6), Timestamp::new(ticks, Rational::MILLISECONDS)),
                Err(InvalidTimeline::NoDuration)
            );
        }
        assert_eq!(
            SegmentTimeline::new(
                Rational::new(1, u32::MAX).unwrap(),
                Timestamp::new(1, Rational::ONE)
            ),
            Err(InvalidTimeline::TooLong)
        );
        assert_eq!(
            SegmentTimeline::new(
                Rational::new(1, 1_000).unwrap(),
                Timestamp::new(i64::MAX, Rational::ONE)
            ),
            Err(InvalidTimeline::TooLong)
        );
    }

    #[test]
    fn every_unit_is_in_exactly_one_segment() {
        let grids = [
            UnitGrid::frames(Rational::new(24_000, 1_001).unwrap()),
            UnitGrid::frames(Rational::new(30_000, 1_001).unwrap()),
            UnitGrid::frames(Rational::new(25, 1).unwrap()),
            UnitGrid::new(Rational::new(960, 48_000).unwrap()),
            UnitGrid::new(Rational::new(1_024, 48_000).unwrap()),
        ];
        for millis in [500, 5_999, 60_000, 63_100, 7_200_123] {
            let timeline = timeline(4, millis);
            for grid in grids {
                let mut next = 0;
                for segment in 0..timeline.segment_count() {
                    let units = timeline.units(segment, grid).unwrap();
                    assert_eq!(units.start, next);
                    assert!(!units.is_empty());
                    assert!(grid.start(units.start).unwrap() >= timeline.start(segment).unwrap());
                    assert!(
                        units.start == 0
                            || grid.start(units.start - 1).unwrap()
                                < timeline.start(segment).unwrap()
                    );
                    next = units.end;
                }
                assert!(grid.start(next).unwrap() >= timeline.duration());
                assert!(grid.start(next - 1).unwrap() < timeline.duration());
                assert_eq!(timeline.units(timeline.segment_count(), grid), None);
            }
        }
    }

    #[test]
    fn times_find_their_segment() {
        let timeline = timeline(6, 20_000);
        let at = |millis| timeline.segment_at(Timestamp::new(millis, Rational::MILLISECONDS));
        assert_eq!(at(-5), 0);
        assert_eq!(at(5_999), 0);
        assert_eq!(at(6_000), 1);
        assert_eq!(at(19_000), 2);
        assert_eq!(at(99_000), 2);
        assert_eq!(timeline.segment_at(Timestamp::new(i64::MAX, seconds(9))), 2);
    }

    #[test]
    fn millisecond_timestamps_find_their_frame() {
        let film = UnitGrid::frames(Rational::new(24_000, 1_001).unwrap());
        for frame in [0, 1, 2, 1_000, 172_627] {
            let pts = film
                .start(frame)
                .unwrap()
                .rescale(Rational::MILLISECONDS)
                .unwrap();
            assert_eq!(film.nearest(pts), Some(i64::try_from(frame).unwrap()));
        }
    }

    #[cfg(feature = "serde")]
    #[test]
    fn serde_recomputes_the_count_and_checks_the_duration() {
        let timeline = timeline(6, 20_000);
        let mut json = serde_json::to_value(timeline).unwrap();
        assert_eq!(json.get("COUNT"), None);
        assert_eq!(
            serde_json::from_value::<SegmentTimeline>(json.clone()).unwrap(),
            timeline
        );
        json["DURATION"]["TICKS"] = 0.into();
        assert!(serde_json::from_value::<SegmentTimeline>(json).is_err());
    }
}
