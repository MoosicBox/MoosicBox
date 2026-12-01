//! UTC calendar dates and RFC 3339 timestamps, from Unix time.
//!
//! Plain arithmetic over the proleptic Gregorian calendar in UTC: no clock reads, no time
//! zones, no locale. Read the time from this crate's [`now`](crate::now) (or any
//! [`SystemTime`]) and convert it with [`UtcDateTime::from`].
//!
//! ```rust
//! use std::time::{Duration, UNIX_EPOCH};
//! use switchy_time::calendar::{Date, UtcDateTime};
//!
//! let at = UtcDateTime::from(UNIX_EPOCH + Duration::from_secs(1_796_083_199));
//! assert_eq!(at.date(), Date::from_ymd(2026, 11, 30).unwrap());
//! assert_eq!(at.date().to_string(), "2026-11-30");
//! assert_eq!(at.to_string(), "2026-11-30T23:59:59Z");
//!
//! let parsed = UtcDateTime::parse_rfc3339("2026-12-01T00:59:59+01:00").unwrap();
//! assert_eq!(parsed, at);
//! ```

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SECONDS_PER_DAY: i64 = 86_400;
const NANOS_PER_SECOND: u32 = 1_000_000_000;
/// Days in 400 Gregorian years, after which the calendar repeats.
const DAYS_PER_ERA: i64 = 146_097;
/// Days from 0000-03-01 (the start of an era, counting years from March) to 1970-01-01.
const EPOCH_FROM_ERA_START: i64 = 719_468;

/// A day of the proleptic Gregorian calendar, counted in days from 1970-01-01.
///
/// Ordered by time. Displays as `YYYY-MM-DD`: at least four year digits, with a leading
/// `-` before the year for years before 0000.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    days: i64,
}

impl Date {
    /// 1970-01-01.
    pub const UNIX_EPOCH: Self = Self { days: 0 };
    /// The earliest representable day, 2^62 days before 1970-01-01.
    pub const MIN: Self = Self { days: -(1 << 62) };
    /// The latest representable day, 2^62 days after 1970-01-01.
    pub const MAX: Self = Self { days: 1 << 62 };

    /// The day `days` days after (or, negative, before) 1970-01-01, if representable.
    #[must_use]
    pub const fn from_days_since_epoch(days: i64) -> Option<Self> {
        if days < Self::MIN.days || days > Self::MAX.days {
            None
        } else {
            Some(Self { days })
        }
    }

    /// Days from 1970-01-01 to this day, negative before it.
    #[must_use]
    pub const fn days_since_epoch(self) -> i64 {
        self.days
    }

    /// The day `day` of `month` (1–12) in `year`, if that day exists and is representable.
    #[must_use]
    pub fn from_ymd(year: i64, month: u8, day: u8) -> Option<Self> {
        if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
            return None;
        }
        // Count years from March, so the leap day ends the year.
        let year = if month <= 2 {
            year.checked_sub(1)?
        } else {
            year
        };
        let era = year.div_euclid(400);
        let year_of_era = u32::try_from(year.rem_euclid(400)).ok()?;
        let month_from_march = (u32::from(month) + 9) % 12;
        let day_of_year = (153 * month_from_march + 2) / 5 + u32::from(day) - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        let days = era
            .checked_mul(DAYS_PER_ERA)?
            .checked_add(i64::from(day_of_era) - EPOCH_FROM_ERA_START)?;
        Self::from_days_since_epoch(days)
    }

    /// [`Date::from_ymd`] for years 0–9999, the years RFC 3339 can write, in unsigned
    /// arithmetic: shifted one era later, March-based years never go negative.
    // `month` is checked to be at most 12 before it narrows to u8; `From` is not const.
    #[allow(clippy::cast_possible_truncation)]
    const fn from_four_digit_ymd(year: u32, month: u32, day: u32) -> Option<Self> {
        if year > 9_999
            || month == 0
            || month > 12
            || day == 0
            // Every month has 28 days, so only later days need its length.
            || (day > 28 && day > days_in_month(year as i64, month as u8) as u32)
        {
            return None;
        }
        // Neri and Schneider's inverse of `neri_schneider_ymd`: years counted from March,
        // shifted to stay unsigned.
        let january_or_february = month <= 2;
        let year = year + 400 * NERI_SCHNEIDER_SHIFT_ERAS - january_or_february as u32;
        let month = if january_or_february {
            month + 12
        } else {
            month
        };
        let century = year / 100;
        let days_before_year = 1_461 * year / 4 - century + century / 4;
        let days_before_month = (979 * month - 2_919) / 32;
        Some(Self {
            days: (days_before_year + days_before_month + day - 1) as i64
                - NERI_SCHNEIDER_SHIFT_DAYS,
        })
    }

    /// This day's year, month (1–12) and day of the month (1–31).
    #[must_use]
    // Month and day are computed in 1..=12 and 1..=31, the day of the era below 146097;
    // `From` is not const.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_lossless
    )]
    #[inline]
    pub const fn ymd(self) -> (i64, u8, u8) {
        let shifted = self.days + NERI_SCHNEIDER_SHIFT_DAYS;
        if shifted >= 0 && shifted <= u32::MAX as i64 {
            return neri_schneider_ymd(shifted as u32);
        }
        let days = self.days + EPOCH_FROM_ERA_START;
        let era = days.div_euclid(DAYS_PER_ERA);
        // Below 146097, so the rest fits in u32.
        let day_of_era = days.rem_euclid(DAYS_PER_ERA) as u32;
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_from_march = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
        let month = if month_from_march < 10 {
            month_from_march + 3
        } else {
            month_from_march - 9
        };
        let year = year_of_era as i64 + era * 400 + if month <= 2 { 1 } else { 0 };
        (year, month as u8, day as u8)
    }

    /// The following day, if representable.
    #[must_use]
    pub const fn next_day(self) -> Option<Self> {
        Self::from_days_since_epoch(self.days + 1)
    }
}

/// Eras [`neri_schneider_ymd`] shifts dates by so years from 32,800 BC on stay unsigned.
const NERI_SCHNEIDER_SHIFT_ERAS: u32 = 82;
/// Days from that shifted start (March 1st) to the Unix epoch.
const NERI_SCHNEIDER_SHIFT_DAYS: i64 =
    EPOCH_FROM_ERA_START + DAYS_PER_ERA * NERI_SCHNEIDER_SHIFT_ERAS as i64;

/// Year, month and day of `shifted` days after the start [`NERI_SCHNEIDER_SHIFT_DAYS`]
/// names, in multiplications and shifts instead of divisions by era and year lengths
/// (Neri and Schneider, "Euclidean affine functions and their application to calendar
/// algorithms", 2022).
// Every intermediate is bounded by the algorithm: the month is 1–12, the day 1–31.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_lossless
)]
const fn neri_schneider_ymd(shifted: u32) -> (i64, u8, u8) {
    let century_numerator = 4 * shifted as u64 + 3;
    let century = century_numerator / DAYS_PER_ERA as u64;
    let day_of_century = (century_numerator % DAYS_PER_ERA as u64) as u32 / 4;
    let year_numerator = 2_939_745 * (4 * day_of_century as u64 + 3);
    let year_of_century = year_numerator >> 32;
    let day_of_year = (year_numerator as u32) / 2_939_745 / 4;
    let month_numerator = 2_141 * day_of_year + 197_913;
    let month = month_numerator >> 16;
    let day = (month_numerator & 0xffff) / 2_141 + 1;
    let january_or_february = day_of_year >= 306;
    let year = (100 * century + year_of_century) as i64 - 400 * NERI_SCHNEIDER_SHIFT_ERAS as i64
        + january_or_february as i64;
    let month = if january_or_february {
        month - 12
    } else {
        month
    };
    (year, month as u8, day as u8)
}

/// `00` to `99`, so dates format two digits per lookup.
// Each entry is below 100, so its digits fit in u8.
#[allow(clippy::cast_possible_truncation)]
const TWO_DIGITS: [[u8; 2]; 100] = {
    let mut table = [[0; 2]; 100];
    let mut value = 0;
    while value < 100 {
        table[value] = [b'0' + (value / 10) as u8, b'0' + (value % 10) as u8];
        value += 1;
    }
    table
};

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day) = self.ymd();
        if let Ok(four_digit_year) = u16::try_from(year)
            && four_digit_year <= 9_999
        {
            let [century, year_of_century] = [four_digit_year / 100, four_digit_year % 100];
            let [c0, c1] = TWO_DIGITS[usize::from(century)];
            let [y0, y1] = TWO_DIGITS[usize::from(year_of_century)];
            let [m0, m1] = TWO_DIGITS[usize::from(month)];
            let [d0, d1] = TWO_DIGITS[usize::from(day)];
            let text = [c0, c1, y0, y1, b'-', m0, m1, b'-', d0, d1];
            // SAFETY: every byte is an ASCII digit from `TWO_DIGITS` or `-`. Checking that
            // at run time cost half of formatting a date.
            return f.pad(unsafe { std::str::from_utf8_unchecked(&text) });
        }
        let mut text = Backwards::default();
        text.digits(u64::from(day), 2);
        text.byte(b'-');
        text.digits(u64::from(month), 2);
        text.byte(b'-');
        text.digits(year.unsigned_abs(), 4);
        if year < 0 {
            text.byte(b'-');
        }
        f.pad(text.as_str())
    }
}

/// ASCII text written from its end: room for `-`, 20 year digits and `-MM-DD`.
struct Backwards {
    bytes: [u8; 27],
    start: usize,
}

impl Default for Backwards {
    fn default() -> Self {
        Self {
            bytes: [0; 27],
            start: 27,
        }
    }
}

impl Backwards {
    const fn byte(&mut self, byte: u8) {
        self.start -= 1;
        self.bytes[self.start] = byte;
    }

    /// `value` in decimal, zero-padded to at least `min_digits`.
    // Each digit is below 10.
    #[allow(clippy::cast_possible_truncation)]
    const fn digits(&mut self, mut value: u64, min_digits: usize) {
        let end = self.start;
        while value > 0 || end - self.start < min_digits {
            self.byte(b'0' + (value % 10) as u8);
            value /= 10;
        }
    }

    fn as_str(&self) -> &str {
        // Only ASCII is ever written.
        std::str::from_utf8(&self.bytes[self.start..]).unwrap_or_default()
    }
}

impl fmt::Debug for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

const fn is_leap_year(year: i64) -> bool {
    // Divisible by 4, and not by 100 unless by 400: a multiple of 100 is a multiple of 400
    // exactly when it is also a multiple of 16. Trailing zeros count the same for negative
    // years.
    year.trailing_zeros() >= 2 && (year % 25 != 0 || year.trailing_zeros() >= 4)
}

/// Days in `month` (1–12) of `year`.
const fn days_in_month(year: i64, month: u8) -> u8 {
    match month {
        2 if is_leap_year(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// An instant in UTC, to the nanosecond, as Unix time.
///
/// Ordered by time. Displays as an RFC 3339 timestamp in UTC (`2026-11-30T23:59:59.5Z`):
/// the fraction only when non-zero, without trailing zeros. Years outside 0000–9999 have no
/// RFC 3339 form and display in [`Date`]'s year format.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UtcDateTime {
    seconds: i64,
    nanos: u32,
}

impl UtcDateTime {
    /// 1970-01-01T00:00:00Z.
    pub const UNIX_EPOCH: Self = Self {
        seconds: 0,
        nanos: 0,
    };

    /// The instant `seconds` (negative before 1970) plus `nanos` after 1970-01-01T00:00:00Z.
    ///
    /// `None` when `nanos` is a whole second or more.
    #[must_use]
    pub const fn from_unix(seconds: i64, nanos: u32) -> Option<Self> {
        if nanos < NANOS_PER_SECOND {
            Some(Self { seconds, nanos })
        } else {
            None
        }
    }

    /// Whole seconds since 1970-01-01T00:00:00Z, rounded down (negative before it).
    #[must_use]
    pub const fn unix_seconds(self) -> i64 {
        self.seconds
    }

    /// Nanoseconds past [`unix_seconds`](Self::unix_seconds), below one second.
    #[must_use]
    pub const fn subsec_nanos(self) -> u32 {
        self.nanos
    }

    /// The UTC day this instant falls on.
    #[must_use]
    pub const fn date(self) -> Date {
        // |seconds / 86400| is far inside Date's range.
        Date {
            days: self.seconds.div_euclid(SECONDS_PER_DAY),
        }
    }

    /// The instant `duration` earlier, if representable.
    #[must_use]
    pub fn checked_sub(self, duration: Duration) -> Option<Self> {
        let mut seconds = self
            .seconds
            .checked_sub(i64::try_from(duration.as_secs()).ok()?)?;
        let nanos = if self.nanos >= duration.subsec_nanos() {
            self.nanos - duration.subsec_nanos()
        } else {
            seconds = seconds.checked_sub(1)?;
            self.nanos + NANOS_PER_SECOND - duration.subsec_nanos()
        };
        Some(Self { seconds, nanos })
    }

    /// Parses an RFC 3339 timestamp (`2026-11-30T23:59:59.123Z`, `...+01:00`) into the instant
    /// it names.
    ///
    /// Accepts `Z` or `z`, offsets up to ±23:59, any single byte between date and time
    /// (`T`, `t`, a space), and fractions of any length: digits past the ninth are dropped.
    /// A leap second (`:60`) is accepted only where one can occur, at 23:59:60 UTC on the
    /// last day of a month, and stands for the nanosecond before the next minute.
    ///
    /// # Errors
    ///
    /// [`Rfc3339Error`] naming the first part that is missing, malformed or out of range, or
    /// trailing input.
    #[inline]
    pub fn parse_rfc3339(input: &str) -> Result<Self, Rfc3339Error> {
        let mut input = Cursor(input.as_bytes());
        let year = input.digits::<4>("year")?;
        input.literal(b'-', "month")?;
        let month = input.digits::<2>("month")?;
        input.literal(b'-', "day")?;
        let day = input.digits::<2>("day")?;
        input.any_byte("separator")?;
        let hour = input.digits::<2>("hour")?;
        input.literal(b':', "minute")?;
        let minute = input.digits::<2>("minute")?;
        input.literal(b':', "second")?;
        let second = input.digits::<2>("second")?;
        let nanos = if input.literal(b'.', "subsecond").is_ok() {
            input.fraction()?
        } else {
            0
        };
        let offset_seconds = input.offset()?;
        if !input.0.is_empty() {
            return Err(Rfc3339Error::new("trailing input"));
        }

        let leap_second = second == 60;
        let (second, nanos) = if leap_second {
            (59, NANOS_PER_SECOND - 1)
        } else {
            (second, nanos)
        };
        let date = Date::from_four_digit_ymd(year, month, day).ok_or(Rfc3339Error::new("date"))?;
        if hour > 23 || minute > 59 || second > 59 {
            return Err(Rfc3339Error::new("time"));
        }
        let local_seconds = date.days * SECONDS_PER_DAY
            + i64::from(hour) * 3_600
            + i64::from(minute) * 60
            + i64::from(second);
        let at = Self {
            seconds: local_seconds - offset_seconds,
            nanos,
        };
        if leap_second && !at.is_leap_second_stand_in() {
            return Err(Rfc3339Error::new("second"));
        }
        Ok(at)
    }

    /// Whether this is 23:59:59.999999999 UTC on a month's last day.
    const fn is_leap_second_stand_in(self) -> bool {
        let (year, month, day) = self.date().ymd();
        self.nanos == NANOS_PER_SECOND - 1
            && self.seconds.rem_euclid(SECONDS_PER_DAY) == SECONDS_PER_DAY - 1
            && day == days_in_month(year, month)
    }
}

impl From<SystemTime> for UtcDateTime {
    /// Saturates at the ends of the `i64` seconds range, which no system clock reaches.
    fn from(at: SystemTime) -> Self {
        match at.duration_since(UNIX_EPOCH) {
            Ok(after) => Self {
                seconds: i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
                nanos: after.subsec_nanos(),
            },
            Err(before) => {
                let before = before.duration();
                let seconds = 0_i64
                    .checked_sub_unsigned(before.as_secs())
                    .unwrap_or(i64::MIN);
                match before.subsec_nanos() {
                    0 => Self { seconds, nanos: 0 },
                    nanos => Self {
                        seconds: seconds.saturating_sub(1),
                        nanos: NANOS_PER_SECOND - nanos,
                    },
                }
            }
        }
    }
}

impl fmt::Display for UtcDateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let second_of_day = self.seconds.rem_euclid(SECONDS_PER_DAY);
        write!(
            f,
            "{}T{:02}:{:02}:{:02}",
            self.date(),
            second_of_day / 3_600,
            second_of_day / 60 % 60,
            second_of_day % 60
        )?;
        if self.nanos != 0 {
            let mut digits = 9;
            let mut fraction = self.nanos;
            while fraction.is_multiple_of(10) {
                fraction /= 10;
                digits -= 1;
            }
            write!(f, ".{fraction:0digits$}")?;
        }
        f.write_str("Z")
    }
}

impl fmt::Debug for UtcDateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Why [`UtcDateTime::parse_rfc3339`] rejected its input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rfc3339Error {
    part: &'static str,
}

impl Rfc3339Error {
    const fn new(part: &'static str) -> Self {
        Self { part }
    }

    /// The part of the timestamp that was missing, malformed or out of range.
    #[must_use]
    pub const fn part(&self) -> &'static str {
        self.part
    }
}

impl fmt::Display for Rfc3339Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid RFC 3339 timestamp: bad {}", self.part)
    }
}

impl std::error::Error for Rfc3339Error {}

/// The unparsed rest of an RFC 3339 timestamp.
struct Cursor<'a>(&'a [u8]);

impl Cursor<'_> {
    /// Exactly `N` ASCII digits.
    fn digits<const N: usize>(&mut self, part: &'static str) -> Result<u32, Rfc3339Error> {
        let Some((digits, rest)) = self.0.split_first_chunk::<N>() else {
            return Err(Rfc3339Error::new(part));
        };
        let mut value = 0;
        let mut all_digits = true;
        for &digit in digits {
            let digit = digit.wrapping_sub(b'0');
            all_digits &= digit < 10;
            value = value * 10 + u32::from(digit);
        }
        if !all_digits {
            return Err(Rfc3339Error::new(part));
        }
        self.0 = rest;
        Ok(value)
    }

    const fn literal(&mut self, expected: u8, part: &'static str) -> Result<(), Rfc3339Error> {
        match self.0.split_first() {
            Some((&byte, rest)) if byte == expected => {
                self.0 = rest;
                Ok(())
            }
            _ => Err(Rfc3339Error::new(part)),
        }
    }

    fn any_byte(&mut self, part: &'static str) -> Result<(), Rfc3339Error> {
        let (_, rest) = self
            .0
            .split_first()
            .ok_or_else(|| Rfc3339Error::new(part))?;
        self.0 = rest;
        Ok(())
    }

    /// One or more digits after the decimal point, as nanoseconds; digits past the ninth
    /// are dropped.
    fn fraction(&mut self) -> Result<u32, Rfc3339Error> {
        let mut scale = NANOS_PER_SECOND;
        let mut nanos = 0;
        let mut rest = self.0;
        while let Some((&byte, after)) = rest.split_first() {
            let digit = byte.wrapping_sub(b'0');
            if digit >= 10 {
                break;
            }
            scale /= 10;
            nanos += u32::from(digit) * scale;
            rest = after;
        }
        if rest.len() == self.0.len() {
            return Err(Rfc3339Error::new("subsecond"));
        }
        self.0 = rest;
        Ok(nanos)
    }

    /// `Z`, `z`, or `±HH:MM` (hours up to 23, minutes up to 59), as seconds east of UTC.
    fn offset(&mut self) -> Result<i64, Rfc3339Error> {
        let (sign, rest) = match self.0.split_first() {
            Some((b'Z' | b'z', rest)) => {
                self.0 = rest;
                return Ok(0);
            }
            Some((b'+', rest)) => (1, rest),
            Some((b'-', rest)) => (-1, rest),
            _ => return Err(Rfc3339Error::new("offset")),
        };
        self.0 = rest;
        let hours = self.digits::<2>("offset hour")?;
        self.literal(b':', "offset minute")?;
        let minutes = self.digits::<2>("offset minute")?;
        if hours > 23 || minutes > 59 {
            return Err(Rfc3339Error::new("offset"));
        }
        Ok(sign * (i64::from(hours) * 3_600 + i64::from(minutes) * 60))
    }
}
