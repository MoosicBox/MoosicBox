//! Date and time parsing utilities using the `chrono` crate.
//!
//! This module re-exports all types from the `chrono` crate and provides
//! the [`parse_date_time`] function for flexible date/time string parsing.

pub use chrono::*;

/// Parses a date/time string into a `NaiveDateTime`, in UTC when the string has
/// a time zone.
///
/// Supports the date formats that music tags and APIs use:
/// * Year only (4 digits or less): `"2024"`
/// * Year and month: `"2024-10"`
/// * Date: `"2024-10-24"` or `"20241024"`
///
/// A year that is followed by `-` can't start with a zero: it comes from a tag
/// that has the day or month first, such as `"05-12-1997"`.
///
/// Missing parts, and a month or day of zero (as in `"2003-00-00"`), become 1.
///
/// A date can be followed by `T` and a time, which are:
/// * Hour only: `"12"`
/// * Hour and minute: `"12:30"`
/// * With seconds: `"12:30:45"` or `"12:30:45.123"`
///
/// A time that has minutes can end with a time zone: `Z` or an offset such as
/// `+02:00`, `+0200` or `+02`. The result is converted to UTC.
///
/// # Examples
///
/// ```rust
/// use moosicbox_date_utils::chrono::parse_date_time;
///
/// // Parse an ISO datetime
/// let dt = parse_date_time("2024-10-24T12:30:45Z").unwrap();
/// assert_eq!(dt.to_string(), "2024-10-24 12:30:45");
///
/// // An offset is converted to UTC
/// let dt = parse_date_time("2024-10-24T12:30:45+02:00").unwrap();
/// assert_eq!(dt.to_string(), "2024-10-24 10:30:45");
///
/// // Parse just a date
/// let dt = parse_date_time("2024-10-24").unwrap();
/// assert_eq!(dt.to_string(), "2024-10-24 00:00:00");
///
/// // Parse just a year
/// let dt = parse_date_time("2024").unwrap();
/// assert_eq!(dt.to_string(), "2024-01-01 00:00:00");
/// ```
///
/// # Errors
///
/// Returns `chrono::ParseError` if:
/// * The input string doesn't match any of the supported formats
/// * The date or time components are invalid (e.g., month > 12, day > 31, hour > 23)
pub fn parse_date_time(value: &str) -> Result<NaiveDateTime, chrono::ParseError> {
    let (date, time) = value
        .split_once('T')
        .map_or((value, None), |(date, time)| (date, Some(time)));

    parse_date(date)
        .and_then(|date| {
            time.map_or_else(
                || Ok(date.and_time(NaiveTime::MIN)),
                |time| parse_time(date, time),
            )
        })
        .inspect_err(|e| log::warn!("Failed to parse date '{value}': {e:?}"))
}

/// Parses a date that can lack its day and month, or have zeros for them.
fn parse_date(value: &str) -> Result<NaiveDate, chrono::ParseError> {
    // Tags like `05-12-1997` are stored as `0005-12`, so such a year is a day or a month
    let is_year = |x: &str| x.len() == 4 && !x.starts_with('0');
    let is_date = value.bytes().all(|x| x.is_ascii_digit() || x == b'-');
    let parts = value.split('-').collect::<Vec<_>>();

    let (year, month, day) = match parts[..] {
        [date] if is_date && date.len() == 8 => (&date[..4], &date[4..6], &date[6..]),
        [year] if is_date && (1..=4).contains(&year.len()) => (year, "01", "01"),
        [year, month] if is_date && is_year(year) && month.len() == 2 => (year, month, "01"),
        [year, month, day] if is_date && is_year(year) && month.len() == 2 && day.len() == 2 => {
            (year, month, day)
        }
        // chrono has no public constructor for its error, so let it refuse this
        _ => ("", "", ""),
    };
    let or_first = |part| if part == "00" { "01" } else { part };

    NaiveDate::parse_from_str(
        &format!("{year}-{}-{}", or_first(month), or_first(day)),
        "%Y-%m-%d",
    )
}

/// Parses the time that follows `date`, and converts it to UTC if it has an offset.
fn parse_time(date: NaiveDate, time: &str) -> Result<NaiveDateTime, chrono::ParseError> {
    let hour_only = time.len() == 2;
    let value = format!("{date}T{time}{}", if hour_only { ":00" } else { "" });

    NaiveDateTime::parse_from_str(&value, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(&value, "%Y-%m-%dT%H:%M"))
        .or_else(|_| DateTime::parse_from_str(&value, "%Y-%m-%dT%H:%M%#z").map(|x| x.naive_utc()))
        .or_else(|_| {
            DateTime::parse_from_str(&value, "%Y-%m-%dT%H:%M:%S%.f%#z").map(|x| x.naive_utc())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Tests for year-only parsing
    #[test_log::test]
    fn test_parse_year_only_valid() {
        let dt = parse_date_time("2024").unwrap();
        assert_eq!(dt.to_string(), "2024-01-01 00:00:00");
    }

    #[test_log::test]
    fn test_parse_year_only_single_digit() {
        let dt = parse_date_time("1").unwrap();
        assert_eq!(dt.to_string(), "0001-01-01 00:00:00");
    }

    #[test_log::test]
    fn test_parse_year_only_with_leading_zeros() {
        let dt = parse_date_time("0001").unwrap();
        assert_eq!(dt.to_string(), "0001-01-01 00:00:00");
    }

    #[test_log::test]
    fn test_parse_year_only_max_valid() {
        let dt = parse_date_time("9999").unwrap();
        assert_eq!(dt.to_string(), "9999-01-01 00:00:00");
    }

    #[test_log::test]
    fn test_parse_year_only_invalid_non_numeric() {
        // String with 4 chars but not a number should fail
        let result = parse_date_time("abcd");
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_parse_year_only_too_long() {
        // More than 4 chars shouldn't use year-only path
        let result = parse_date_time("12345");
        assert!(result.is_err());
    }

    // Tests for ISO date parsing (10 characters)
    #[test_log::test]
    fn test_parse_iso_date_valid() {
        let dt = parse_date_time("2024-10-24").unwrap();
        assert_eq!(dt.to_string(), "2024-10-24 00:00:00");
    }

    #[test_log::test]
    fn test_parse_iso_date_leap_year_valid() {
        // Feb 29 on a leap year should succeed
        let dt = parse_date_time("2024-02-29").unwrap();
        assert_eq!(dt.to_string(), "2024-02-29 00:00:00");
    }

    #[test_log::test]
    fn test_parse_iso_date_leap_year_invalid() {
        // Feb 29 on a non-leap year should fail
        let result = parse_date_time("2023-02-29");
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_parse_iso_date_month_zero() {
        let dt = parse_date_time("2024-00-15").unwrap();
        assert_eq!(dt.to_string(), "2024-01-15 00:00:00");
    }

    #[test_log::test]
    fn test_parse_iso_date_invalid_month_thirteen() {
        let result = parse_date_time("2024-13-15");
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_parse_iso_date_day_zero() {
        let dt = parse_date_time("2024-10-00").unwrap();
        assert_eq!(dt.to_string(), "2024-10-01 00:00:00");
    }

    #[test_log::test]
    fn test_parse_iso_date_invalid_day_too_high() {
        let result = parse_date_time("2024-10-32");
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_parse_iso_date_invalid_day_for_month() {
        // April only has 30 days
        let result = parse_date_time("2024-04-31");
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_parse_iso_date_ten_chars_not_date() {
        // String that's 10 chars but not a valid date format
        let result = parse_date_time("abcdefghij");
        assert!(result.is_err());
    }

    // Tests for ISO datetime with Z suffix
    #[test_log::test]
    fn test_parse_iso_datetime_z_valid() {
        let dt = parse_date_time("2024-10-24T12:30:45Z").unwrap();
        assert_eq!(dt.to_string(), "2024-10-24 12:30:45");
    }

    #[test_log::test]
    fn test_parse_iso_datetime_z_midnight() {
        let dt = parse_date_time("2024-10-24T00:00:00Z").unwrap();
        assert_eq!(dt.to_string(), "2024-10-24 00:00:00");
    }

    #[test_log::test]
    fn test_parse_iso_datetime_z_end_of_day() {
        let dt = parse_date_time("2024-10-24T23:59:59Z").unwrap();
        assert_eq!(dt.to_string(), "2024-10-24 23:59:59");
    }

    #[test_log::test]
    fn test_parse_iso_datetime_z_invalid_hour() {
        let result = parse_date_time("2024-10-24T24:00:00Z");
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_parse_iso_datetime_z_invalid_minute() {
        let result = parse_date_time("2024-10-24T12:60:00Z");
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_parse_iso_datetime_z_invalid_second() {
        // Note: Second 60 is actually valid for leap seconds in chrono
        // So we test with 61 instead
        let result = parse_date_time("2024-10-24T12:30:61Z");
        assert!(result.is_err());
    }

    // Tests for ISO datetime with timezone offset
    #[test_log::test]
    fn test_parse_iso_datetime_with_timezone_valid() {
        let dt = parse_date_time("2024-10-24T12:30:45+00:00").unwrap();
        assert_eq!(dt.to_string(), "2024-10-24 12:30:45");
    }

    #[test_log::test]
    fn test_parse_iso_datetime_with_timezone_fractional_seconds() {
        let dt = parse_date_time("2024-10-24T12:30:45.123+00:00").unwrap();
        assert_eq!(dt.to_string(), "2024-10-24 12:30:45.123");
    }

    #[test_log::test]
    fn test_parse_iso_datetime_with_timezone_nanoseconds() {
        let dt = parse_date_time("2024-10-24T12:30:45.123456789+00:00").unwrap();
        assert_eq!(dt.to_string(), "2024-10-24 12:30:45.123456789");
    }

    #[test_log::test]
    fn test_parse_iso_datetime_with_timezone_invalid_hour() {
        let result = parse_date_time("2024-10-24T25:00:00+00:00");
        assert!(result.is_err());
    }

    // Tests for ISO datetime with fractional seconds (no timezone)
    #[test_log::test]
    fn test_parse_iso_datetime_fractional_valid() {
        let dt = parse_date_time("2024-10-24T12:30:45.123").unwrap();
        assert_eq!(dt.to_string(), "2024-10-24 12:30:45.123");
    }

    #[test_log::test]
    fn test_parse_iso_datetime_fractional_single_digit() {
        let dt = parse_date_time("2024-10-24T12:30:45.1").unwrap();
        assert_eq!(dt.to_string(), "2024-10-24 12:30:45.100");
    }

    #[test_log::test]
    fn test_parse_iso_datetime_fractional_nanoseconds() {
        let dt = parse_date_time("2024-10-24T12:30:45.123456789").unwrap();
        assert_eq!(dt.to_string(), "2024-10-24 12:30:45.123456789");
    }

    #[test_log::test]
    fn test_parse_iso_datetime_no_fractional() {
        // This falls through to the final parser which expects fractional
        // but should still work without it
        let dt = parse_date_time("2024-10-24T12:30:45").unwrap();
        assert_eq!(dt.to_string(), "2024-10-24 12:30:45");
    }

    #[test_log::test]
    fn test_parse_iso_datetime_fractional_invalid_hour() {
        let result = parse_date_time("2024-10-24T24:30:45.123");
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_parse_iso_datetime_fractional_invalid_minute() {
        let result = parse_date_time("2024-10-24T12:61:45.123");
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_parse_iso_datetime_fractional_invalid_second() {
        let result = parse_date_time("2024-10-24T12:30:61.123");
        assert!(result.is_err());
    }

    // Tests for format mismatches and edge cases
    #[test_log::test]
    fn test_parse_empty_string() {
        let result = parse_date_time("");
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_parse_wrong_date_separator() {
        let result = parse_date_time("2024/10/24");
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_parse_wrong_datetime_separator() {
        let result = parse_date_time("2024-10-24 12:30:45");
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_parse_mixed_format() {
        let result = parse_date_time("24-10-2024");
        assert!(result.is_err());
    }

    #[test_log::test]
    fn test_parse_with_extra_whitespace() {
        let result = parse_date_time(" 2024-10-24 ");
        assert!(result.is_err());
    }

    // Tests for boundary years
    #[test_log::test]
    fn test_parse_year_boundary_year_1() {
        let dt = parse_date_time("1").unwrap();
        assert_eq!(dt.year(), 1);
    }

    #[test_log::test]
    fn test_parse_date_boundary_year_9999() {
        let dt = parse_date_time("9999-12-31").unwrap();
        assert_eq!(dt.to_string(), "9999-12-31 00:00:00");
    }

    // Additional edge case tests for year-only parsing
    #[test_log::test]
    fn test_parse_year_only_two_digit() {
        // Two-digit years should work since they parse as valid u16
        let dt = parse_date_time("99").unwrap();
        assert_eq!(dt.year(), 99);
    }

    #[test_log::test]
    fn test_parse_year_only_three_digit() {
        // Three-digit years should work
        let dt = parse_date_time("123").unwrap();
        assert_eq!(dt.year(), 123);
    }

    #[test_log::test]
    fn test_parse_year_zero() {
        // Chrono uses the proleptic Gregorian calendar which includes year 0
        // (equivalent to 1 BCE in historical notation)
        let dt = parse_date_time("0").unwrap();
        assert_eq!(dt.year(), 0);
    }

    // Tests for timezone edge cases
    #[test_log::test]
    fn test_parse_iso_datetime_lowercase_z() {
        let dt = parse_date_time("2024-10-24T12:30:45z").unwrap();
        assert_eq!(dt.to_string(), "2024-10-24 12:30:45");
    }

    #[test_log::test]
    fn test_parse_iso_datetime_non_utc_timezone() {
        let dt = parse_date_time("2024-10-24T12:30:45.123-05:00").unwrap();
        assert_eq!(dt.to_string(), "2024-10-24 17:30:45.123");
    }

    #[test_log::test]
    fn test_parse_iso_datetime_positive_non_utc_timezone() {
        let dt = parse_date_time("2024-10-24T12:30:45.123+05:30").unwrap();
        assert_eq!(dt.to_string(), "2024-10-24 07:00:45.123");
    }

    #[test_log::test]
    fn test_parse_real_tag_values() {
        for (value, expected) in [
            // ID3 timestamps, which can end after any part
            ("1997", Some("1997-01-01 00:00:00")),
            ("1997-05", Some("1997-05-01 00:00:00")),
            ("1997-05-12", Some("1997-05-12 00:00:00")),
            ("1997-05-12T10", Some("1997-05-12 10:00:00")),
            ("1997-05-12T10:30", Some("1997-05-12 10:30:00")),
            ("1997-05-12T10:30:15", Some("1997-05-12 10:30:15")),
            // Without separators
            ("20030512", Some("2003-05-12 00:00:00")),
            ("20030000", Some("2003-01-01 00:00:00")),
            // Zeros for unknown parts
            ("2003-00", Some("2003-01-01 00:00:00")),
            ("2003-00-00", Some("2003-01-01 00:00:00")),
            ("2003-05-00", Some("2003-05-01 00:00:00")),
            ("2003-00-00T00:00:00Z", Some("2003-01-01 00:00:00")),
            // Time zones, also into another day and year
            ("2005-08-09T07:00:00Z", Some("2005-08-09 07:00:00")),
            ("2005-08-09T07:00Z", Some("2005-08-09 07:00:00")),
            ("2005-08-09T07:00+02:00", Some("2005-08-09 05:00:00")),
            ("2005-08-09T07:00:00-0700", Some("2005-08-09 14:00:00")),
            ("2005-08-09T07:00:00+02", Some("2005-08-09 05:00:00")),
            ("2005-01-01T00:00:00+01:00", Some("2004-12-31 23:00:00")),
            // Unreadable
            ("Unknown", None),
            ("199x", None),
            ("1997-", None),
            ("1997-5", None),
            ("1997-13", None),
            ("19971301", None),
            ("199705", None),
            ("-997-05-12", None),
            ("12/05/1997", None),
            // What the scanner stores for `05-12-1997`, `24-10-2024` and `0000-00-00`
            ("0005-12", None),
            ("0024-10", None),
            ("0000-00-00", None),
            ("１９９７", None),
            ("1997-05-12T", None),
            ("1997-05-12T10:30:15 CET", None),
        ] {
            assert_eq!(
                parse_date_time(value)
                    .ok()
                    .map(|x| x.to_string())
                    .as_deref(),
                expected,
                "{value}"
            );
        }
    }
}
