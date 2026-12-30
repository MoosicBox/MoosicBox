//! Exact time: integer ticks in a rational time base (architecture V4).
//!
//! Disc sources mix the 90 kHz MPEG clock, Matroska's millisecond (or `TimestampScale`)
//! ticks, 48 kHz audio, and 30000/1001 frame rates. Floating-point seconds drift across
//! resumed runs, so every position here is an integer count of ticks, and every conversion
//! is exact integer arithmetic (`i128` intermediates) with an explicit rounding mode.

use core::{cmp::Ordering, fmt, num::NonZeroU32, time::Duration};

const NANOS_PER_SEC: u32 = 1_000_000_000;

/// A positive rational number, used as a time base (seconds per tick), a frame rate (frames
/// per second), or a sample aspect ratio.
///
/// Comparison is by value: `2/60` equals `1/30`. The stored numerator and denominator are
/// kept as given (a muxer may need to write them unchanged); [`Rational::reduced`] gives the
/// lowest terms.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct Rational {
    num: NonZeroU32,
    den: NonZeroU32,
}

impl Rational {
    /// One tick per second.
    pub const ONE: Self = Self::from_nonzero(NonZeroU32::MIN, NonZeroU32::MIN);
    /// The MPEG system clock base, 1/90000 s (MPEG-2 PES timestamps, Blu-ray M2TS).
    pub const MPEG_CLOCK: Self = Self::per_second(90_000);
    /// Milliseconds, Matroska's default `TimestampScale`.
    pub const MILLISECONDS: Self = Self::per_second(1_000);
    /// Nanoseconds, the unit Matroska's `TimestampScale` is written in.
    pub const NANOSECONDS: Self = Self::per_second(NANOS_PER_SEC);

    /// `num/den`, or `None` when either is zero.
    #[must_use]
    pub const fn new(num: u32, den: u32) -> Option<Self> {
        match (NonZeroU32::new(num), NonZeroU32::new(den)) {
            (Some(num), Some(den)) => Some(Self::from_nonzero(num, den)),
            _ => None,
        }
    }

    /// `num/den` from values known to be non-zero.
    #[must_use]
    pub const fn from_nonzero(num: NonZeroU32, den: NonZeroU32) -> Self {
        Self { num, den }
    }

    /// `1/ticks`: the time base of a clock that ticks `ticks` times a second.
    ///
    /// # Panics
    ///
    /// * If `ticks` is zero (only reachable from constant expressions, where it fails the
    ///   build)
    #[must_use]
    pub const fn per_second(ticks: u32) -> Self {
        match NonZeroU32::new(ticks) {
            Some(den) => Self::from_nonzero(NonZeroU32::MIN, den),
            None => panic!("a clock must tick at least once a second"),
        }
    }

    /// The numerator.
    #[must_use]
    pub const fn num(self) -> u32 {
        self.num.get()
    }

    /// The denominator.
    #[must_use]
    pub const fn den(self) -> u32 {
        self.den.get()
    }

    /// `den/num`: a frame rate's frame duration, or a time base's tick rate.
    #[must_use]
    pub const fn inverse(self) -> Self {
        Self::from_nonzero(self.den, self.num)
    }

    /// The same value in lowest terms.
    #[must_use]
    pub const fn reduced(self) -> Self {
        let divisor = gcd(self.num.get(), self.den.get());
        // Dividing a non-zero value by one of its divisors leaves it non-zero.
        match Self::new(self.num.get() / divisor, self.den.get() / divisor) {
            Some(reduced) => reduced,
            None => self,
        }
    }

    /// The value as a float, for display and heuristics only.
    #[must_use]
    pub fn as_f64(self) -> f64 {
        f64::from(self.num.get()) / f64::from(self.den.get())
    }

    /// `self * other`, or `None` when a term of the reduced product exceeds `u32`.
    #[must_use]
    pub fn checked_mul(self, other: Self) -> Option<Self> {
        let num = u64::from(self.num.get()) * u64::from(other.num.get());
        let den = u64::from(self.den.get()) * u64::from(other.den.get());
        let divisor = gcd_u64(num, den);
        Self::new(
            u32::try_from(num / divisor).ok()?,
            u32::try_from(den / divisor).ok()?,
        )
    }
}

impl PartialEq for Rational {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Rational {}

impl PartialOrd for Rational {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Rational {
    fn cmp(&self, other: &Self) -> Ordering {
        let left = u64::from(self.num.get()) * u64::from(other.den.get());
        let right = u64::from(other.num.get()) * u64::from(self.den.get());
        left.cmp(&right)
    }
}

impl core::hash::Hash for Rational {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        let reduced = self.reduced();
        reduced.num.hash(state);
        reduced.den.hash(state);
    }
}

impl fmt::Display for Rational {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.num, self.den)
    }
}

/// How a conversion that does not land on a whole tick picks one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum Rounding {
    /// The nearest tick; halfway rounds away from zero.
    #[default]
    Nearest,
    /// The tick at or before the instant (toward negative infinity).
    Down,
    /// The tick at or after the instant (toward positive infinity).
    Up,
}

/// A position or duration: `ticks` ticks of `base` seconds each.
///
/// Comparison is by instant, across bases: 3003 ticks of 1/90000 equal one tick of
/// 1001/30000. Values in different bases are compared exactly, never through floats.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub struct Timestamp {
    ticks: i64,
    base: Rational,
}

impl Timestamp {
    /// `ticks` ticks of `base`.
    #[must_use]
    pub const fn new(ticks: i64, base: Rational) -> Self {
        Self { ticks, base }
    }

    /// The start of a timeline in `base`.
    #[must_use]
    pub const fn zero(base: Rational) -> Self {
        Self::new(0, base)
    }

    /// The tick count.
    #[must_use]
    pub const fn ticks(self) -> i64 {
        self.ticks
    }

    /// The time base.
    #[must_use]
    pub const fn base(self) -> Rational {
        self.base
    }

    /// The same instant in `base`, rounded to the nearest tick, or `None` when it does not
    /// fit an `i64` tick count there.
    #[must_use]
    pub fn rescale(self, base: Rational) -> Option<Self> {
        self.rescale_with(base, Rounding::Nearest)
    }

    /// The same instant in `base`, rounded as `rounding` says, or `None` when it does not fit
    /// an `i64` tick count there.
    #[must_use]
    pub fn rescale_with(self, base: Rational, rounding: Rounding) -> Option<Self> {
        if base.num == self.base.num && base.den == self.base.den {
            return Some(self);
        }
        // ticks * (n1/d1) / (n2/d2) = ticks * n1 * d2 / (d1 * n2). |ticks| <= 2^63 and each
        // term is below 2^32, so the numerator stays below 2^127 and fits an i128.
        let numerator =
            i128::from(self.ticks) * i128::from(self.base.num.get()) * i128::from(base.den.get());
        let denominator = i128::from(self.base.den.get()) * i128::from(base.num.get());
        let ticks = i64::try_from(div_round(numerator, denominator, rounding)).ok()?;
        Some(Self::new(ticks, base))
    }

    /// The instant `duration` after zero in `base`, rounded as `rounding` says, or `None`
    /// when it does not fit an `i64` tick count.
    #[must_use]
    pub fn from_duration(duration: Duration, base: Rational, rounding: Rounding) -> Option<Self> {
        // nanos < 2^94 and den < 2^32, so the product fits an i128.
        let nanos = i128::try_from(duration.as_nanos()).ok()?;
        let numerator = nanos * i128::from(base.den.get());
        let denominator = i128::from(NANOS_PER_SEC) * i128::from(base.num.get());
        let ticks = i64::try_from(div_round(numerator, denominator, rounding)).ok()?;
        Some(Self::new(ticks, base))
    }

    /// The instant `count` units of `unit` seconds after zero, in `base`, rounded as
    /// `rounding` says, or `None` when it does not fit.
    ///
    /// Segment boundaries are defined in seconds and mapped onto each track this way:
    /// segment `i` of `S`-second segments starts at `from_seconds(i, S, base, Up)`.
    #[must_use]
    pub fn from_seconds(
        count: i64,
        unit: Rational,
        base: Rational,
        rounding: Rounding,
    ) -> Option<Self> {
        Self::new(count, unit).rescale_with(base, rounding)
    }

    /// The time from zero, rounded to the nearest nanosecond, or `None` for a negative
    /// timestamp.
    #[must_use]
    pub fn as_duration(self) -> Option<Duration> {
        let ticks = u64::try_from(self.ticks).ok()?;
        // ticks < 2^63, num < 2^32, 10^9 < 2^30: the product fits an i128.
        let nanos = div_round(
            i128::from(ticks) * i128::from(self.base.num.get()) * i128::from(NANOS_PER_SEC),
            i128::from(self.base.den.get()),
            Rounding::Nearest,
        );
        let secs = u64::try_from(nanos / i128::from(NANOS_PER_SEC)).ok()?;
        let subsec = u32::try_from(nanos % i128::from(NANOS_PER_SEC)).ok()?;
        Some(Duration::new(secs, subsec))
    }

    /// The time from zero in seconds, for display and heuristics only.
    #[must_use]
    pub fn as_secs_f64(self) -> f64 {
        #[allow(clippy::cast_precision_loss)] // display only
        let ticks = self.ticks as f64;
        ticks * self.base.as_f64()
    }

    /// `ticks` more ticks in the same base, or `None` on overflow.
    #[must_use]
    pub const fn checked_add_ticks(self, ticks: i64) -> Option<Self> {
        match self.ticks.checked_add(ticks) {
            Some(sum) => Some(Self::new(sum, self.base)),
            None => None,
        }
    }

    /// `self + other`, expressed in `self`'s base (`other` rounded to the nearest tick), or
    /// `None` on overflow.
    #[must_use]
    pub fn checked_add(self, other: Self) -> Option<Self> {
        self.checked_add_ticks(other.rescale(self.base)?.ticks)
    }

    /// `self - other`, expressed in `self`'s base (`other` rounded to the nearest tick), or
    /// `None` on overflow.
    #[must_use]
    pub fn checked_sub(self, other: Self) -> Option<Self> {
        self.checked_add_ticks(other.rescale(self.base)?.ticks.checked_neg()?)
    }
}

impl PartialEq for Timestamp {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Timestamp {}

impl PartialOrd for Timestamp {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Timestamp {
    fn cmp(&self, other: &Self) -> Ordering {
        // ticks * num * other_den: |ticks| <= 2^63 and both terms are below 2^32, so each
        // side stays below 2^127.
        let left = i128::from(self.ticks)
            * i128::from(self.base.num.get())
            * i128::from(other.base.den.get());
        let right = i128::from(other.ticks)
            * i128::from(other.base.num.get())
            * i128::from(self.base.den.get());
        left.cmp(&right)
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}×{}", self.ticks, self.base)
    }
}

/// `numerator / denominator` (denominator positive) rounded as `rounding` says.
const fn div_round(numerator: i128, denominator: i128, rounding: Rounding) -> i128 {
    let quotient = numerator.div_euclid(denominator);
    let remainder = numerator.rem_euclid(denominator);
    if remainder == 0 {
        return quotient;
    }
    match rounding {
        Rounding::Down => quotient,
        Rounding::Up => quotient + 1,
        Rounding::Nearest => {
            // The exact value is quotient + remainder/denominator, 0 < remainder < denominator.
            let twice = remainder * 2;
            if twice > denominator || (twice == denominator && numerator > 0) {
                quotient + 1
            } else {
                quotient
            }
        }
    }
}

const fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let rest = a % b;
        a = b;
        b = rest;
    }
    a
}

const fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let rest = a % b;
        a = b;
        b = rest;
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn ntsc_frame() -> Rational {
        Rational::new(1_001, 30_000).unwrap()
    }

    #[test]
    fn rational_rejects_zero_terms() {
        assert_eq!(Rational::new(0, 1), None);
        assert_eq!(Rational::new(1, 0), None);
    }

    #[test]
    fn rational_compares_by_value_and_reduces() {
        let a = Rational::new(2, 60).unwrap();
        let b = Rational::new(1, 30).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.reduced().num(), 1);
        assert_eq!(a.reduced().den(), 30);
        assert!(Rational::MILLISECONDS > Rational::MPEG_CLOCK);
        assert_eq!(a.to_string(), "2/60");
    }

    #[test]
    fn rational_products_reduce_or_overflow() {
        let product = ntsc_frame().checked_mul(Rational::new(30_000, 1).unwrap());
        assert_eq!(product, Some(Rational::new(1_001, 1).unwrap()));
        let huge = Rational::new(u32::MAX, 1).unwrap();
        assert_eq!(huge.checked_mul(Rational::new(3, 1).unwrap()), None);
    }

    #[test]
    fn ntsc_frames_rescale_exactly_to_the_mpeg_clock() {
        for frame in [1_i64, 7, 1_000, 100_000, -3] {
            let pts = Timestamp::new(frame, ntsc_frame());
            let clock = pts.rescale(Rational::MPEG_CLOCK).unwrap();
            assert_eq!(clock.ticks(), frame * 3_003);
            assert_eq!(clock.rescale(ntsc_frame()).unwrap().ticks(), frame);
        }
    }

    #[test]
    fn rescale_rounds_as_asked() {
        // 3003/90000 s = 33.3667 ms
        let pts = Timestamp::new(3_003, Rational::MPEG_CLOCK);
        let to = Rational::MILLISECONDS;
        assert_eq!(pts.rescale_with(to, Rounding::Nearest).unwrap().ticks(), 33);
        assert_eq!(pts.rescale_with(to, Rounding::Down).unwrap().ticks(), 33);
        assert_eq!(pts.rescale_with(to, Rounding::Up).unwrap().ticks(), 34);
        let negative = Timestamp::new(-3_003, Rational::MPEG_CLOCK);
        assert_eq!(
            negative
                .rescale_with(to, Rounding::Nearest)
                .unwrap()
                .ticks(),
            -33
        );
        assert_eq!(
            negative.rescale_with(to, Rounding::Down).unwrap().ticks(),
            -34
        );
        assert_eq!(
            negative.rescale_with(to, Rounding::Up).unwrap().ticks(),
            -33
        );
    }

    #[test]
    fn halfway_rounds_away_from_zero() {
        let half = Timestamp::new(1, Rational::per_second(2));
        assert_eq!(half.rescale(Rational::ONE).unwrap().ticks(), 1);
        let minus_half = Timestamp::new(-1, Rational::per_second(2));
        assert_eq!(minus_half.rescale(Rational::ONE).unwrap().ticks(), -1);
    }

    #[test]
    fn rescale_reports_overflow() {
        let late = Timestamp::new(i64::MAX, Rational::ONE);
        assert_eq!(late.rescale(Rational::MPEG_CLOCK), None);
        let early = Timestamp::new(i64::MIN, Rational::ONE);
        assert_eq!(early.rescale(Rational::NANOSECONDS), None);
        // The extremes still compare and convert where they fit.
        assert!(late.rescale(Rational::new(u32::MAX, 1).unwrap()).is_some());
    }

    #[test]
    fn timestamps_order_across_bases() {
        let a = Timestamp::new(3_003, Rational::MPEG_CLOCK);
        let b = Timestamp::new(1, ntsc_frame());
        let c = Timestamp::new(34, Rational::MILLISECONDS);
        assert_eq!(a, b);
        assert!(c > a);
        assert!(Timestamp::new(-1, Rational::ONE) < Timestamp::zero(Rational::MPEG_CLOCK));
        assert_eq!(
            Timestamp::new(i64::MAX, Rational::ONE).cmp(&Timestamp::new(i64::MAX, Rational::ONE)),
            Ordering::Equal
        );
        assert!(
            Timestamp::new(i64::MAX, Rational::new(u32::MAX, 1).unwrap())
                > Timestamp::new(i64::MAX, Rational::ONE)
        );
    }

    #[test]
    fn durations_convert_both_ways() {
        let pts = Timestamp::from_duration(
            Duration::from_millis(1_500),
            Rational::MPEG_CLOCK,
            Rounding::Nearest,
        )
        .unwrap();
        assert_eq!(pts.ticks(), 135_000);
        assert_eq!(pts.as_duration(), Some(Duration::from_millis(1_500)));
        assert_eq!(Timestamp::new(-1, Rational::ONE).as_duration(), None);
        let frame = Timestamp::new(1, ntsc_frame()).as_duration().unwrap();
        assert_eq!(frame, Duration::from_nanos(33_366_667));
        assert_eq!(
            Timestamp::from_duration(Duration::MAX, Rational::NANOSECONDS, Rounding::Nearest),
            None
        );
    }

    #[test]
    fn segment_boundaries_map_onto_each_track() {
        // Segment 3 of 6 s segments starts at 18 s.
        let six = Rational::new(6, 1).unwrap();
        let video = Timestamp::from_seconds(3, six, ntsc_frame(), Rounding::Up).unwrap();
        assert_eq!(video.ticks(), 540); // 18 s * 30000/1001 = 539.46 -> first frame at/after
        let audio = Timestamp::from_seconds(3, six, Rational::per_second(48_000), Rounding::Up);
        assert_eq!(audio.unwrap().ticks(), 864_000);
    }

    #[test]
    fn arithmetic_stays_in_the_left_base() {
        let start = Timestamp::new(90_000, Rational::MPEG_CLOCK);
        let sum = start.checked_add(Timestamp::new(1, ntsc_frame())).unwrap();
        assert_eq!(sum.ticks(), 93_003);
        assert_eq!(sum.base(), Rational::MPEG_CLOCK);
        let back = sum
            .checked_sub(Timestamp::new(3_003, Rational::MPEG_CLOCK))
            .unwrap();
        assert_eq!(back, start);
        assert_eq!(
            Timestamp::new(i64::MAX, Rational::ONE).checked_add_ticks(1),
            None
        );
        assert!((start.as_secs_f64() - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn display_shows_ticks_and_base() {
        assert_eq!(
            Timestamp::new(3_003, Rational::MPEG_CLOCK).to_string(),
            "3003×1/90000"
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn serde_round_trips_and_rejects_zero() {
        let pts = Timestamp::new(-42, ntsc_frame());
        let json = serde_json::to_string(&pts).unwrap();
        assert_eq!(json, r#"{"TICKS":-42,"BASE":{"NUM":1001,"DEN":30000}}"#);
        let back: Timestamp = serde_json::from_str(&json).unwrap();
        assert_eq!(back.ticks(), -42);
        assert_eq!(back.base().den(), 30_000);
        assert!(serde_json::from_str::<Rational>(r#"{"NUM":0,"DEN":1}"#).is_err());
    }
}
