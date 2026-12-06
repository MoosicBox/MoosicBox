//! Positions in a stream's timeline, and the identifiers that order control effects.

use core::{num::NonZeroU32, time::Duration};

const NANOS_PER_SEC: u128 = 1_000_000_000;

/// A position in a track's timeline, in frames at that track's **source** sample rate.
///
/// Blocks carry their position in source time through every processor (a resampler maps it
/// rather than recomputing it at the output rate), so playback progress stays exact whatever
/// rate the device or encoder runs at.
///
/// All conversions are exact integer arithmetic (`u128` intermediates) rounded to the nearest
/// frame or nanosecond, ties away from zero, so repeated conversions never drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct MediaPos {
    frames: u64,
    rate: NonZeroU32,
}

impl MediaPos {
    /// `frames` frames into a stream at `rate` frames per second.
    #[must_use]
    pub const fn new(frames: u64, rate: NonZeroU32) -> Self {
        Self { frames, rate }
    }

    /// The start of a stream at `rate`.
    #[must_use]
    pub const fn zero(rate: NonZeroU32) -> Self {
        Self::new(0, rate)
    }

    /// The frame position nearest to `duration` in a stream at `rate`.
    #[must_use]
    pub fn from_duration(duration: Duration, rate: NonZeroU32) -> Self {
        let frames = div_round(duration.as_nanos() * u128::from(rate.get()), NANOS_PER_SEC);
        Self::new(saturate(frames), rate)
    }

    /// Frames from the start of the stream.
    #[must_use]
    pub const fn frames(self) -> u64 {
        self.frames
    }

    /// The stream's frames per second.
    #[must_use]
    pub const fn rate(self) -> NonZeroU32 {
        self.rate
    }

    /// The position as a duration from the start of the stream, rounded to the nearest
    /// nanosecond.
    #[must_use]
    pub fn as_duration(self) -> Duration {
        let nanos = div_round(
            u128::from(self.frames) * NANOS_PER_SEC,
            u128::from(self.rate.get()),
        );
        let secs = nanos / NANOS_PER_SEC;
        #[allow(clippy::cast_possible_truncation)] // < NANOS_PER_SEC
        let subsec = (nanos % NANOS_PER_SEC) as u32;
        Duration::new(u64::try_from(secs).unwrap_or(u64::MAX), subsec)
    }

    /// The position in seconds.
    #[must_use]
    pub fn as_secs_f64(self) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        let frames = self.frames as f64;
        frames / f64::from(self.rate.get())
    }

    /// The same instant expressed at another rate, rounded to the nearest frame.
    #[must_use]
    pub fn rescale(self, rate: NonZeroU32) -> Self {
        if rate == self.rate {
            return self;
        }
        let frames = div_round(
            u128::from(self.frames) * u128::from(rate.get()),
            u128::from(self.rate.get()),
        );
        Self::new(saturate(frames), rate)
    }

    /// This position moved forward by `frames` frames (saturating).
    #[must_use]
    pub const fn advance(self, frames: u64) -> Self {
        Self::new(self.frames.saturating_add(frames), self.rate)
    }
}

/// `numerator / denominator` rounded to nearest, ties away from zero. `denominator > 0`.
const fn div_round(numerator: u128, denominator: u128) -> u128 {
    (numerator + denominator / 2) / denominator
}

fn saturate(value: u128) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

/// A generation of the pipeline's data. Every seek or flush starts a new, larger epoch;
/// queues and sinks discard anything from an older one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Epoch(pub u64);

impl Epoch {
    /// The first epoch.
    pub const INITIAL: Self = Self(0);

    /// The epoch after this one (saturating; at one seek per microsecond, `u64` lasts
    /// half a million years).
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// Identifies one logical track in a stream (gapless sequences carry several).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TrackTag(pub u64);

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn rate(rate: u32) -> NonZeroU32 {
        NonZeroU32::new(rate).unwrap()
    }

    #[test]
    fn duration_round_trip_is_exact_at_whole_frames() {
        for r in [8_000, 44_100, 48_000, 96_000, 192_000, 352_800] {
            for frames in [0, 1, 441, 44_099, 44_100, 1_000_000_007, 1 << 40] {
                let pos = MediaPos::new(frames, rate(r));
                assert_eq!(MediaPos::from_duration(pos.as_duration(), rate(r)), pos);
            }
        }
    }

    #[test]
    fn rescale_is_exact_for_whole_seconds_and_never_drifts() {
        let a = rate(44_100);
        let b = rate(48_000);
        for seconds in [0u64, 1, 60, 3_600, 1_000_000] {
            let pos = MediaPos::new(seconds * 44_100, a);
            assert_eq!(pos.rescale(b).frames(), seconds * 48_000);
            assert_eq!(pos.rescale(b).rescale(a), pos);
        }
        // 10^9 frames: the result is the exact rational rounded, not an accumulated error.
        let pos = MediaPos::new(1_000_000_000, a);
        assert_eq!(pos.rescale(b).frames(), 1_088_435_374); // 1e9 * 48000 / 44100 = 1088435374.1
    }

    #[test]
    fn rescale_round_trip_error_is_bounded_by_the_rate_ratio() {
        let hi = rate(96_000);
        let lo = rate(44_100);
        for frames in (0..2_000_000).step_by(997) {
            let pos = MediaPos::new(frames, hi);
            let back = pos.rescale(lo).rescale(hi).frames();
            // One low-rate frame is 96000/44100 ≈ 2.18 high-rate frames; rounding to
            // nearest at each step keeps the error within that.
            assert!(back.abs_diff(frames) <= 2, "{frames} -> {back}");
        }
    }

    #[test]
    fn rounding_is_to_nearest() {
        let pos = MediaPos::from_duration(Duration::from_nanos(11_337), rate(44_100));
        // 11337 ns * 44100 = 0.49996... frames -> 0
        assert_eq!(pos.frames(), 0);
        let pos = MediaPos::from_duration(Duration::from_nanos(11_338), rate(44_100));
        // 0.50000... -> rounds up
        assert_eq!(pos.frames(), 1);
    }

    #[test]
    fn saturates_instead_of_overflowing() {
        let pos = MediaPos::new(u64::MAX, rate(1));
        assert_eq!(pos.rescale(rate(192_000)).frames(), u64::MAX);
        assert_eq!(pos.advance(5).frames(), u64::MAX);
        assert_eq!(Epoch(u64::MAX).next(), Epoch(u64::MAX));
    }

    #[test]
    fn as_secs_f64_matches_duration() {
        let pos = MediaPos::new(66_150, rate(44_100));
        assert!((pos.as_secs_f64() - 1.5).abs() < f64::EPSILON);
        assert_eq!(pos.as_duration(), Duration::from_millis(1_500));
    }

    #[test]
    fn epochs_order() {
        assert!(Epoch::INITIAL < Epoch::INITIAL.next());
    }
}
