//! Timestamps: RFC 3339 in UTC to the microsecond (`2026-12-01T09:30:00.123456Z`).

use std::fmt::Write as _;
use std::time::UNIX_EPOCH;

/// Writes the time a record is formatted at.
pub trait FormatTime: Send + Sync + 'static {
    /// Appends the current time to `out`.
    fn format_time(&self, out: &mut String);
}

/// The system clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemTime;

impl FormatTime for SystemTime {
    fn format_time(&self, out: &mut String) {
        Clock(std::time::SystemTime::now).format_time(out);
    }
}

/// The clock this function reads, such as `switchy_time::now`, which is a simulation run's in
/// one.
#[derive(Debug, Clone, Copy)]
pub struct Clock(pub fn() -> std::time::SystemTime);

impl FormatTime for Clock {
    fn format_time(&self, out: &mut String) {
        let (seconds, nanos) = unix_time((self.0)());
        write_timestamp(out, seconds, nanos);
    }
}

/// Seconds (negative before 1970) and the nanoseconds after them.
fn unix_time(at: std::time::SystemTime) -> (i64, u32) {
    match at.duration_since(UNIX_EPOCH) {
        Ok(after) => (
            i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
            after.subsec_nanos(),
        ),
        Err(before) => {
            let before = before.duration();
            let seconds = 0_i64.saturating_sub_unsigned(before.as_secs());
            match before.subsec_nanos() {
                0 => (seconds, 0),
                nanos => (seconds.saturating_sub(1), 1_000_000_000 - nanos),
            }
        }
    }
}

/// The proleptic Gregorian year, month and day `days` after 1970-01-01 (Howard Hinnant's
/// `civil_from_days`).
const fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// Appends `seconds` and `nanos` after 1970-01-01T00:00:00Z as `YYYY-MM-DDTHH:MM:SS.ffffffZ`:
/// years past 9999 with a `+`, years before 0 with a `-` and four digits.
pub fn write_timestamp(out: &mut String, seconds: i64, nanos: u32) {
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    let second_of_day = seconds.rem_euclid(86_400);
    let _ = if year > 9_999 {
        write!(out, "+{year}")
    } else if year < 0 {
        write!(out, "{year:05}")
    } else {
        write!(out, "{year:04}")
    };
    let _ = write!(
        out,
        "-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:06}Z",
        second_of_day / 3_600,
        second_of_day / 60 % 60,
        second_of_day % 60,
        nanos / 1_000
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The vectors `tracing-subscriber` 0.3.23 checks its own timestamps against.
    #[test]
    fn timestamps_match_the_published_vectors() {
        let cases: &[(&str, i64, u32)] = &[
            ("1970-01-01T00:00:00.000000Z", 0, 0),
            ("1970-01-01T00:00:00.000001Z", 0, 1),
            ("1970-01-01T00:00:00.500000Z", 0, 500_000),
            ("1970-01-01T00:00:01.000001Z", 1, 1),
            ("1970-01-01T00:01:01.000001Z", 61, 1),
            ("1970-01-01T01:01:01.000001Z", 3_661, 1),
            ("1970-01-02T01:01:01.000001Z", 90_061, 1),
            ("1969-12-31T23:59:59.000000Z", -1, 0),
            ("1969-12-31T23:59:59.000001Z", -1, 1),
            ("1969-12-31T23:59:59.500000Z", -1, 500_000),
            ("1969-12-31T23:58:59.000001Z", -61, 1),
            ("1969-12-31T22:58:59.000001Z", -3_661, 1),
            ("1969-12-30T22:58:59.000001Z", -90_061, 1),
            ("2038-01-19T03:14:07.000000Z", i64::from(i32::MAX), 0),
            ("2038-01-19T03:14:08.000000Z", i64::from(i32::MAX) + 1, 0),
            ("1901-12-13T20:45:52.000000Z", i64::from(i32::MIN), 0),
            ("1901-12-13T20:45:51.000000Z", i64::from(i32::MIN) - 1, 0),
            ("+292277026596-12-04T15:30:07.000000Z", i64::MAX, 0),
            ("+292277026596-12-04T15:30:06.000000Z", i64::MAX - 1, 0),
            ("-292277022657-01-27T08:29:53.000000Z", i64::MIN + 1, 0),
            ("1900-01-01T00:00:00.000000Z", -2_208_988_800, 0),
            ("1899-12-31T23:59:59.000000Z", -2_208_988_801, 0),
            ("2345-06-07T08:09:01.000000Z", 11_847_456_541, 0),
            ("1234-05-06T07:08:09.000000Z", -23_215_049_511, 0),
            ("0000-01-01T00:00:00.000000Z", -62_167_219_200, 0),
            ("-0001-12-31T23:59:59.000000Z", -62_167_219_201, 0),
            ("-1234-05-06T07:08:09.000000Z", -101_097_651_111, 0),
            ("-2345-06-07T08:09:01.000000Z", -136_154_620_259, 0),
        ];
        for &(expected, seconds, micros) in cases {
            let mut out = String::new();
            write_timestamp(&mut out, seconds, micros * 1_000);
            assert_eq!(out, expected, "{seconds}s {micros}us");
        }
    }

    #[test]
    fn clock_readings_split_like_the_published_vectors() {
        use std::time::Duration;
        assert_eq!(unix_time(UNIX_EPOCH + Duration::new(5, 7)), (5, 7));
        assert_eq!(unix_time(UNIX_EPOCH - Duration::new(1, 0)), (-1, 0));
        assert_eq!(
            unix_time(UNIX_EPOCH - Duration::new(0, 1)),
            (-1, 999_999_999)
        );
        assert_eq!(
            unix_time(UNIX_EPOCH - Duration::new(2, 500)),
            (-3, 999_999_500)
        );
    }
}
