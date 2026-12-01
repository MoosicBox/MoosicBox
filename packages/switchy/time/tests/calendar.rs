//! Calendar conversion and RFC 3339 checks.
//!
//! The `fixtures/*.tsv` files were generated once from the `time` crate (0.3.55), which this
//! module replaced, by `fixtures/generate_from_time.rs`; they pin its observable results:
//!
//! * `civil_days.tsv`: days since 1970-01-01 and the date `time` displays for it, every
//!   1009th day over its whole range (-9999-01-01 to 9999-12-31) and every day around the
//!   ends, the epoch, years 0, 1900, 2000 and 2100.
//! * `unix_seconds.tsv`: Unix seconds and nanoseconds, the UTC date, and `time`'s RFC 3339
//!   form (`err` where it has none).
//! * `rfc3339_parse.tsv`: inputs (curated edge cases, then generated near-misses) and the
//!   Unix nanoseconds `time` parsed them to, or `err`.

use std::time::{Duration, UNIX_EPOCH};

use switchy_time::calendar::{Date, UtcDateTime};

fn rows(fixture: &str) -> impl Iterator<Item = Vec<&str>> {
    fixture.lines().map(|line| line.split('\t').collect())
}

#[test]
fn days_match_the_fixture() {
    let mut count = 0;
    for row in rows(include_str!("fixtures/civil_days.tsv")) {
        let days: i64 = row[0].parse().unwrap();
        let date = Date::from_days_since_epoch(days).unwrap();
        assert_eq!(date.to_string(), row[1], "day {days}");
        let (year, month, day) = date.ymd();
        assert_eq!(Date::from_ymd(year, month, day), Some(date), "day {days}");
        count += 1;
    }
    assert!(count > 13_000);
}

#[test]
fn unix_seconds_match_the_fixture() {
    for row in rows(include_str!("fixtures/unix_seconds.tsv")) {
        let seconds: i64 = row[0].parse().unwrap();
        let nanos: u32 = row[1].parse().unwrap();
        let at = UtcDateTime::from_unix(seconds, nanos).unwrap();
        assert_eq!(at.date().to_string(), row[2], "{seconds}.{nanos}");
        if row[3] == "err" {
            let (year, _, _) = at.date().ymd();
            assert!(!(0..=9999).contains(&year), "{seconds}.{nanos}");
        } else {
            assert_eq!(at.to_string(), row[3], "{seconds}.{nanos}");
            assert_eq!(UtcDateTime::parse_rfc3339(row[3]), Ok(at), "{}", row[3]);
        }
    }
}

#[test]
fn rfc3339_parsing_matches_the_fixture() {
    let mut accepted = 0;
    for row in rows(include_str!("fixtures/rfc3339_parse.tsv")) {
        let (input, expected) = (row[0], row[1]);
        let parsed = UtcDateTime::parse_rfc3339(input).ok().map(|at| {
            i128::from(at.unix_seconds()) * 1_000_000_000 + i128::from(at.subsec_nanos())
        });
        let expected = (expected != "err").then(|| expected.parse::<i128>().unwrap());
        assert_eq!(parsed, expected, "{input:?}");
        accepted += usize::from(parsed.is_some());
    }
    assert!(accepted > 1_000);
}

/// Checks every day from `first` to `last` (inclusive) against a calendar that counts one
/// day at a time: its year, month and day both ways, its text, and (for the years RFC 3339
/// can write) parsing that text back. Returns how many days apart the ends are.
fn check_every_day(first: i64, last: i64) -> i64 {
    const fn days_in_month(year: i64, month: u8) -> u8 {
        let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
        match month {
            2 if leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        }
    }

    let start = Date::from_ymd(first, 1, 1).unwrap();
    let end = Date::from_ymd(last, 12, 31).unwrap();
    let (mut year, mut month, mut day) = (first, 1_u8, 1_u8);
    let mut date = start;
    loop {
        assert_eq!(date.ymd(), (year, month, day));
        assert_eq!(Date::from_ymd(year, month, day), Some(date));
        let sign = if year < 0 { "-" } else { "" };
        let text = format!("{sign}{:04}-{month:02}-{day:02}", year.unsigned_abs());
        assert_eq!(date.to_string(), text);
        if (0..=9999).contains(&year) {
            let midnight = UtcDateTime::parse_rfc3339(&format!("{text}T00:00:00Z"));
            assert_eq!(midnight.map(UtcDateTime::date), Ok(date), "{text}");
        }
        if date == end {
            break;
        }
        date = date.next_day().unwrap();
        day += 1;
        if day > days_in_month(year, month) {
            day = 1;
            month += 1;
            if month > 12 {
                month = 1;
                year += 1;
            }
        }
    }
    end.days_since_epoch() - start.days_since_epoch()
}

/// Every day of 20,001 years.
#[test]
fn every_day_from_year_minus_10000_to_10000() {
    assert_eq!(check_every_day(-10_000, 10_000), 7_305_215);
}

/// Every day around 32,800 BC (years -32,799 and earlier as written here), where
/// splitting days into years, months and days changes method.
#[test]
fn every_day_around_year_minus_32800() {
    assert_eq!(check_every_day(-32_810, -32_790), 7_669);
}

#[test]
fn far_days_round_trip() {
    let mut state = 0x5eed_u64;
    let mut far = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        // Spread over the whole range, both signs.
        i64::from_ne_bytes(state.to_ne_bytes()) >> 1
    };
    let ends = [Date::MIN, Date::MAX, Date::UNIX_EPOCH].map(Date::days_since_epoch);
    for days in ends
        .into_iter()
        .chain(std::iter::repeat_with(&mut far).take(100_000))
    {
        let Some(date) = Date::from_days_since_epoch(days) else {
            assert!(days < Date::MIN.days_since_epoch() || days > Date::MAX.days_since_epoch());
            continue;
        };
        let (year, month, day) = date.ymd();
        assert!((1..=12).contains(&month) && (1..=31).contains(&day));
        assert_eq!(Date::from_ymd(year, month, day), Some(date), "day {days}");
        if let Some(next) = date.next_day() {
            let (next_year, next_month, next_day) = next.ymd();
            let rolled = (next_year, next_month, next_day) > (year, month, day);
            assert!(
                rolled && (next_day == day + 1 || next_day == 1),
                "day {days}"
            );
        }
    }
    assert_eq!(Date::MAX.next_day(), None);
    assert_eq!(Date::from_ymd(i64::MAX, 12, 31), None);
    assert_eq!(Date::from_ymd(i64::MIN, 1, 1), None);
}

#[test]
fn invalid_civil_dates_are_rejected() {
    assert_eq!(Date::from_ymd(2023, 2, 29), None);
    assert!(Date::from_ymd(2024, 2, 29).is_some());
    assert!(Date::from_ymd(2000, 2, 29).is_some());
    assert_eq!(Date::from_ymd(1900, 2, 29), None);
    assert_eq!(Date::from_ymd(-4, 2, 30), None);
    assert!(Date::from_ymd(-4, 2, 29).is_some());
    assert_eq!(Date::from_ymd(2026, 0, 1), None);
    assert_eq!(Date::from_ymd(2026, 13, 1), None);
    assert_eq!(Date::from_ymd(2026, 4, 31), None);
    assert_eq!(Date::from_ymd(2026, 1, 0), None);
    assert_eq!(Date::from_ymd(1970, 1, 1), Some(Date::UNIX_EPOCH));
    assert_eq!(
        Date::from_ymd(-1, 12, 31).unwrap().to_string(),
        "-0001-12-31"
    );
    assert_eq!(
        Date::from_ymd(12_345, 6, 7).unwrap().to_string(),
        "12345-06-07"
    );
}

#[test]
fn system_times_convert_on_both_sides_of_the_epoch() {
    let at = |time| UtcDateTime::from(time);
    assert_eq!(at(UNIX_EPOCH), UtcDateTime::UNIX_EPOCH);
    assert_eq!(
        at(UNIX_EPOCH - Duration::from_nanos(1)).to_string(),
        "1969-12-31T23:59:59.999999999Z"
    );
    assert_eq!(
        at(UNIX_EPOCH - Duration::from_secs(1)).to_string(),
        "1969-12-31T23:59:59Z"
    );
    assert_eq!(
        at(UNIX_EPOCH + Duration::new(1_796_083_199, 120_000_000)).to_string(),
        "2026-11-30T23:59:59.12Z"
    );
    assert_eq!(UtcDateTime::from_unix(0, 1_000_000_000), None);
}

#[test]
fn subtraction_borrows_and_stops_at_the_range_end() {
    let at = UtcDateTime::from_unix(10, 100).unwrap();
    assert_eq!(
        at.checked_sub(Duration::new(1, 200)),
        UtcDateTime::from_unix(8, 999_999_900)
    );
    assert_eq!(
        at.checked_sub(Duration::from_secs(20)),
        UtcDateTime::from_unix(-10, 100)
    );
    let earliest = UtcDateTime::from_unix(i64::MIN, 0).unwrap();
    assert_eq!(earliest.checked_sub(Duration::from_nanos(1)), None);
    assert_eq!(at.checked_sub(Duration::MAX), None);
}

#[test]
fn rfc3339_errors_name_the_part() {
    let part = |input| UtcDateTime::parse_rfc3339(input).unwrap_err().part();
    assert_eq!(part("20x6-01-01T00:00:00Z"), "year");
    assert_eq!(part("2026-02-30T00:00:00Z"), "date");
    assert_eq!(part("2026-01-01T24:00:00Z"), "time");
    assert_eq!(part("2026-01-01T00:00:00.Z"), "subsecond");
    assert_eq!(part("2026-01-01T00:00:00+24:00"), "offset");
    assert_eq!(part("2026-01-01T00:00:00Z!"), "trailing input");
    assert_eq!(part("2026-01-30T23:59:60Z"), "second");
    assert_eq!(
        UtcDateTime::parse_rfc3339("").unwrap_err().to_string(),
        "invalid RFC 3339 timestamp: bad year"
    );
}
