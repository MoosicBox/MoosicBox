//! Timestamps: RFC 3339 in UTC to the microsecond (`2026-12-01T09:30:00.123456Z`).

use std::fmt::Write as _;

use switchy_time::calendar::UtcDateTime;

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
        write_timestamp(out, UtcDateTime::from(std::time::SystemTime::now()));
    }
}

/// Appends `at` as `YYYY-MM-DDTHH:MM:SS.ffffffZ`: years past 9999 with a `+`, years before 0
/// with a `-` and four digits.
pub fn write_timestamp(out: &mut String, at: UtcDateTime) {
    let (year, month, day) = at.date().ymd();
    let second_of_day = at.unix_seconds().rem_euclid(86_400);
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
        at.subsec_nanos() / 1_000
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
            write_timestamp(
                &mut out,
                UtcDateTime::from_unix(seconds, micros * 1_000).unwrap(),
            );
            assert_eq!(out, expected, "{seconds}s {micros}us");
        }
    }
}
