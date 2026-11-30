//! Generates switchy_time calendar fixtures from `time` 0.3.55, once.
use std::fmt::Write as _;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use time::{Date, OffsetDateTime, format_description::well_known::Rfc3339};

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len() as u64) as usize]
    }
}

const EPOCH_JULIAN: i32 = 2_440_588;

fn date_of_secs(secs: i64) -> Option<OffsetDateTime> {
    let st = if secs >= 0 {
        UNIX_EPOCH + Duration::from_secs(secs as u64)
    } else {
        UNIX_EPOCH - Duration::from_secs(secs.unsigned_abs())
    };
    // `From<SystemTime>` panics out of range; stay inside it.
    std::panic::catch_unwind(|| OffsetDateTime::from(st)).ok()
}

fn days_fixture() -> String {
    let min = Date::MIN.to_julian_day() - EPOCH_JULIAN;
    let max = Date::MAX.to_julian_day() - EPOCH_JULIAN;
    let mut out = String::new();
    let mut emit = |days: i32| {
        let date = Date::from_julian_day(days + EPOCH_JULIAN).unwrap();
        writeln!(out, "{days}\t{date}").unwrap();
    };
    let mut days = min;
    while days <= max {
        emit(days);
        days += 1009;
    }
    // Every day of a few windows: the epoch, leap-rule centuries, and the range ends.
    for (from, to) in [
        (min, min + 800),
        (max - 800, max),
        (-800, 800),
        (-25_567 - 400, -25_567 + 400),  // 1900
        (10_957 - 400, 10_957 + 400),    // 2000
        (47_482 - 400, 47_482 + 400),    // 2100
        (-719_528 - 400, -719_528 + 400), // year 0
    ] {
        for days in from..=to {
            emit(days);
        }
    }
    out
}

fn secs_fixture() -> String {
    let mut rng = Lcg(0x5eed_0001);
    let mut out = String::new();
    let mut cases: Vec<(i64, u32)> = Vec::new();
    for base in [0_i64, 86_400, -86_400, 951_782_400, 1_798_675_200, 253_402_300_799, -62_167_219_200] {
        for delta in [-86_401_i64, -86_400, -86_399, -3_601, -1, 0, 1, 59, 3_599, 86_399, 86_400, 86_401] {
            for nanos in [0_u32, 1, 10, 100_000, 120_000_000, 500_000_000, 999_999_999] {
                cases.push((base + delta, nanos));
            }
        }
    }
    for _ in 0..4000 {
        let secs = (rng.next() as i64 % 253_402_300_799) * if rng.below(4) == 0 { -1 } else { 1 };
        let nanos = match rng.below(4) {
            0 => 0,
            1 => (rng.below(1000) as u32) * 1_000_000,
            2 => (rng.below(1_000_000) as u32) * 1_000,
            _ => rng.below(1_000_000_000) as u32,
        };
        cases.push((secs, nanos));
    }
    for (secs, nanos) in cases {
        let Some(at) = date_of_secs(secs) else { continue };
        let at = at.replace_nanosecond(nanos).unwrap();
        let formatted = at.format(&Rfc3339).unwrap_or_else(|_| "err".to_string());
        writeln!(out, "{secs}\t{nanos}\t{}\t{formatted}", at.date()).unwrap();
    }
    out
}

fn curated_rfc3339() -> Vec<String> {
    [
        "2026-03-15T10:30:00Z",
        "2026-03-15T10:30:00.123456Z",
        "2026-11-30T23:59:59.999999999Z",
        "2026-11-30T23:59:59.9999999999Z",
        "2026-11-30T23:59:59.123456789123Z",
        "2026-11-30T23:59:59.Z",
        "2026-11-30T23:59:59z",
        "2026-11-30t23:59:59Z",
        "2026-11-30 23:59:59Z",
        "2026-11-30x23:59:59Z",
        "2026-11-30é23:59:59Z",
        "2026-11-3023:59:59Z",
        "2026-11-30T23:59:59+00:00",
        "2026-11-30T23:59:59-00:00",
        "2026-11-30T23:59:59+23:59",
        "2026-11-30T23:59:59-23:59",
        "2026-11-30T23:59:59+24:00",
        "2026-11-30T23:59:59+05:60",
        "2026-11-30T23:59:59+05:99",
        "2026-11-30T23:59:59+0530",
        "2026-11-30T23:59:59+05",
        "2026-11-30T23:59:59",
        "2026-11-30T23:59:59ZZ",
        "2026-11-30T23:59:59Z ",
        "2026-11-30T24:00:00Z",
        "2026-11-30T23:60:00Z",
        "2026-11-30T23:59:61Z",
        "2016-12-31T23:59:60Z",
        "2016-12-31T23:59:60.5Z",
        "2016-06-30T23:59:60Z",
        "2016-06-29T23:59:60Z",
        "2016-12-31T22:59:60Z",
        "2017-01-01T00:59:60+01:00",
        "2016-12-31T18:59:60-05:00",
        "2016-12-31T23:59:60+01:00",
        "2024-02-29T00:00:00Z",
        "2023-02-29T00:00:00Z",
        "2000-02-29T00:00:00Z",
        "1900-02-29T00:00:00Z",
        "2100-02-29T00:00:00Z",
        "2026-04-31T00:00:00Z",
        "2026-00-10T00:00:00Z",
        "2026-13-10T00:00:00Z",
        "2026-01-00T00:00:00Z",
        "2026-01-32T00:00:00Z",
        "0000-01-01T00:00:00Z",
        "0000-01-01T00:00:00+23:59",
        "0000-01-01T00:00:00-23:59",
        "9999-12-31T23:59:59.999999999Z",
        "9999-12-31T23:59:59-23:59",
        "9999-12-31T23:59:60Z",
        "1969-12-31T23:59:59.999999999Z",
        "1970-01-01T00:00:00Z",
        "1970-01-01T00:00:00.000000001Z",
        "+2026-11-30T00:00:00Z",
        "-2026-11-30T00:00:00Z",
        "02026-11-30T00:00:00Z",
        "226-11-30T00:00:00Z",
        "2026-1-30T00:00:00Z",
        "2026-11-3T00:00:00Z",
        "2026-11-30T0:00:00Z",
        "2026/11/30T00:00:00Z",
        "2026-11-30T00-00-00Z",
        "２０２６-11-30T00:00:00Z",
        "",
        "2026",
        "2026-11-30",
        "2026-11-30T",
        "INFO",
    ]
    .iter()
    .map(ToString::to_string)
    .collect()
}

fn digits(rng: &mut Lcg, n: usize, max: u64) -> String {
    format!("{:0n$}", rng.below(max))
}

fn odd(rng: &mut Lcg, n: usize, usual: u64, rare: u64) -> String {
    let max = if rng.below(8) == 0 { rare } else { usual };
    digits(rng, n, max)
}

fn generated_rfc3339(rng: &mut Lcg) -> String {
        let mut s = String::new();
    s += &match rng.below(20) {
        0 => digits(rng, 3, 1000),
        1 => digits(rng, 5, 100_000),
        2 => rng.pick(&["0000", "1900", "1969", "1970", "2000", "2100", "9999"]).to_string(),
        _ => digits(rng, 4, 10_000),
    };
    s += if rng.below(40) == 0 { "/" } else { "-" };
    s += &if rng.below(30) == 0 { digits(rng, 1, 10) } else { odd(rng, 2, 13, 100) };
    s += "-";
    s += &odd(rng, 2, 32, 100);
    s += rng.pick(&["T", "T", "T", "T", "t", " ", "x", "", "é"]);
    s += &odd(rng, 2, 25, 100);
    s += ":";
    s += &odd(rng, 2, 61, 100);
    s += if rng.below(40) == 0 { "-" } else { ":" };
    s += &match rng.below(6) {
        0 => "60".to_string(),
        1 => "59".to_string(),
        _ => odd(rng, 2, 62, 100),
    };
    if rng.below(2) == 0 {
        s += ".";
        let n = rng.below(13) as usize;
        for _ in 0..n {
            s += &digits(rng, 1, 10);
        }
    }
    s += &match rng.below(8) {
        0 => "Z".to_string(),
        1 => "z".to_string(),
        2 => String::new(),
        3 => rng.pick(&["UTC", "+0000", "+05", "Z ", "Zx"]).to_string(),
        _ => format!(
            "{}{}:{}",
            rng.pick(&["+", "-"]),
            odd(rng, 2, 24, 100),
            odd(rng, 2, 60, 100)
        ),
    };
    // Leap seconds only count on month ends at the end of the UTC day: force some.
    if rng.below(5) == 0 && s.len() > 19 && s.is_char_boundary(19) {
        let month_end = rng.pick(&[
            "2016-12-31T23:59:60",
            "2016-06-30T23:59:60",
            "2024-02-29T23:59:60",
            "2023-02-28T23:59:60",
            "2016-12-31T22:59:60",
            "2017-01-01T00:59:60",
            "2016-12-30T23:59:60",
        ]);
        s.replace_range(..19, month_end);
    }
    s
}

fn rfc3339_fixture() -> String {
    let mut rng = Lcg(0x5eed_3339);
    let mut inputs = curated_rfc3339();
    for _ in 0..8_000 {
        inputs.push(generated_rfc3339(&mut rng));
    }
    let mut out = String::new();
    for input in inputs {
        assert!(!input.contains('\t') && !input.contains('\n'));
        let expected = match OffsetDateTime::parse(&input, &Rfc3339) {
            Ok(at) => at.unix_timestamp_nanos().to_string(),
            Err(_) => "err".to_string(),
        };
        writeln!(out, "{input}\t{expected}").unwrap();
    }
    out
}

fn main() {
    let dir = std::env::args().nth(1).expect("output directory");
    let _ = SystemTime::now();
    std::fs::write(format!("{dir}/civil_days.tsv"), days_fixture()).unwrap();
    std::fs::write(format!("{dir}/unix_seconds.tsv"), secs_fixture()).unwrap();
    std::fs::write(format!("{dir}/rfc3339_parse.tsv"), rfc3339_fixture()).unwrap();
}
