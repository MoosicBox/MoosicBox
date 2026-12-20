//! `Cache-Control` (RFC 9111 section 5.2), `Pragma`, and HTTP dates (RFC 9110
//! section 5.6.7).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use switchy_http_wire::Headers;

/// The directives of the `Cache-Control` fields of one message.
///
/// Unknown directives are ignored; a directive with an invalid argument is treated as absent, except that an
/// invalid `max-age` on a response counts as already stale (section 4.2.1).
// Each directive is an independent flag of the field, not a mode.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheControl {
    /// `max-age=N` (`Some(0)` for an invalid value on a response).
    pub max_age: Option<u64>,
    /// `s-maxage=N` (shared caches).
    pub s_maxage: Option<u64>,
    /// `max-stale` (request): `Some(None)` accepts any staleness.
    pub max_stale: Option<Option<u64>>,
    /// `min-fresh=N` (request).
    pub min_fresh: Option<u64>,
    /// `no-cache`, possibly with field names (response). The field names are kept but a
    /// cache may treat the directive as unqualified, which this one does.
    pub no_cache: bool,
    /// `no-store`.
    pub no_store: bool,
    /// `no-transform`.
    pub no_transform: bool,
    /// `only-if-cached` (request).
    pub only_if_cached: bool,
    /// `must-revalidate`.
    pub must_revalidate: bool,
    /// `proxy-revalidate`.
    pub proxy_revalidate: bool,
    /// `must-understand`.
    pub must_understand: bool,
    /// `private`.
    pub private: bool,
    /// `public`.
    pub public: bool,
    /// `immutable` (RFC 8246): fresh responses are not revalidated on reload.
    pub immutable: bool,
    /// `stale-while-revalidate=N` (RFC 5861).
    pub stale_while_revalidate: Option<u64>,
    /// `stale-if-error=N` (RFC 5861).
    pub stale_if_error: Option<u64>,
}

/// Split a field value on commas outside quoted strings.
fn split_list(value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    for (index, ch) in value.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ',' if !quoted => {
                parts.push(&value[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&value[start..]);
    parts
}

/// `delta-seconds` (section 1.2.2): digits, saturating at 2^31 as the RFC suggests.
fn delta_seconds(value: &str) -> Option<u64> {
    let value = value.trim().trim_matches('"');
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(
        value
            .bytes()
            .fold(0u64, |acc, d| (acc * 10 + u64::from(d - b'0')).min(1 << 31)),
    )
}

impl CacheControl {
    /// Parse every `Cache-Control` field of `headers`.
    #[must_use]
    pub fn from_headers(headers: &Headers) -> Self {
        let mut out = Self::default();
        for value in headers.get_all("cache-control") {
            let Ok(value) = std::str::from_utf8(value) else {
                continue;
            };
            for directive in split_list(value) {
                let (name, argument) = directive
                    .split_once('=')
                    .map_or((directive, None), |(n, a)| (n, Some(a)));
                let name = name.trim().to_ascii_lowercase();
                match name.as_str() {
                    "max-age" => {
                        out.max_age = Some(argument.and_then(delta_seconds).unwrap_or(0));
                    }
                    "s-maxage" => {
                        out.s_maxage = Some(argument.and_then(delta_seconds).unwrap_or(0));
                    }
                    "max-stale" => {
                        out.max_stale = Some(argument.and_then(delta_seconds));
                    }
                    "min-fresh" => out.min_fresh = argument.and_then(delta_seconds),
                    "no-cache" => out.no_cache = true,
                    "no-store" => out.no_store = true,
                    "no-transform" => out.no_transform = true,
                    "only-if-cached" => out.only_if_cached = true,
                    "must-revalidate" => out.must_revalidate = true,
                    "proxy-revalidate" => out.proxy_revalidate = true,
                    "must-understand" => out.must_understand = true,
                    "private" => out.private = true,
                    "public" => out.public = true,
                    "immutable" => out.immutable = true,
                    "stale-while-revalidate" => {
                        out.stale_while_revalidate = argument.and_then(delta_seconds);
                    }
                    "stale-if-error" => out.stale_if_error = argument.and_then(delta_seconds),
                    _ => {}
                }
            }
        }
        // `Pragma: no-cache` counts as request `no-cache` when there is no
        // `Cache-Control` (section 5.4).
        if !headers.contains("cache-control") && headers.has_token("pragma", "no-cache") {
            out.no_cache = true;
        }
        out
    }
}

const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn month(name: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    MONTHS
        .iter()
        .position(|m| *m == name)
        .and_then(|i| i64::try_from(i + 1).ok())
}

fn number(text: &str, digits: usize) -> Option<i64> {
    (text.len() == digits && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

fn clock(text: &str) -> Option<i64> {
    let mut parts = text.split(':');
    let hour = number(parts.next()?, 2)?;
    let minute = number(parts.next()?, 2)?;
    let second = number(parts.next()?, 2)?;
    if parts.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some(hour * 3600 + minute * 60 + second)
}

/// Parse an HTTP-date (RFC 9110 section 5.6.7): IMF-fixdate, or the obsolete RFC 850
/// and asctime forms.
#[must_use]
pub fn parse_http_date(text: &str) -> Option<SystemTime> {
    let parts: Vec<&str> = text.split_ascii_whitespace().collect();
    let (year, month, day, seconds) = match parts.as_slice() {
        // Sun, 06 Nov 1994 08:49:37 GMT
        [_, day, month_name, year, time, "GMT"] if parts[0].ends_with(',') => (
            number(year, 4)?,
            month(month_name)?,
            number(day, 2)?,
            clock(time)?,
        ),
        // Sunday, 06-Nov-94 08:49:37 GMT
        [_, date, time, "GMT"] if parts[0].ends_with(',') => {
            let mut fields = date.split('-');
            let day = number(fields.next()?, 2)?;
            let month = month(fields.next()?)?;
            let year = number(fields.next()?, 2)?;
            // Two-digit years more than 50 years in the future are in the past; this
            // simplification maps 70-99 to the 1900s and 00-69 to the 2000s.
            let year = if year >= 70 { 1900 + year } else { 2000 + year };
            (year, month, day, clock(time)?)
        }
        // Sun Nov  6 08:49:37 1994
        [_, month_name, day, time, year] => {
            let day = if day.len() == 1 {
                number(day, 1)?
            } else {
                number(day, 2)?
            };
            (number(year, 4)?, month(month_name)?, day, clock(time)?)
        }
        _ => return None,
    };
    if !(1..=31).contains(&day) {
        return None;
    }
    let total = days_from_civil(year, month, day) * 86_400 + seconds;
    if total >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(total.unsigned_abs()))
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(total.unsigned_abs()))
    }
}

/// Format a time as an IMF-fixdate.
#[must_use]
pub fn format_http_date(time: SystemTime) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let days = seconds.div_euclid(86_400);
    let rem = seconds.rem_euclid(86_400);
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let weekday = DAYS[days.rem_euclid(7) as usize];
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let month_name = MONTHS[(month - 1) as usize];
    format!(
        "{weekday}, {day:02} {month_name} {year:04} {:02}:{:02}:{:02} GMT",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(fields: &[(&str, &str)]) -> Headers {
        let mut headers = Headers::new();
        for (name, value) in fields {
            headers.append(name, value).unwrap();
        }
        headers
    }

    #[test]
    fn directives() {
        let cc = CacheControl::from_headers(&headers(&[
            ("Cache-Control", "public, max-age=60, s-maxage=\"120\""),
            (
                "cache-control",
                "no-cache=\"set-cookie, x\", MUST-REVALIDATE, stale-while-revalidate=30",
            ),
            ("Cache-Control", "ext=\"a,b\", immutable"),
        ]));
        assert!(cc.public && cc.no_cache && cc.must_revalidate && cc.immutable);
        assert_eq!(cc.max_age, Some(60));
        assert_eq!(cc.s_maxage, Some(120));
        assert_eq!(cc.stale_while_revalidate, Some(30));
        let cc =
            CacheControl::from_headers(&headers(&[("Cache-Control", "max-age=abc, max-stale")]));
        assert_eq!(cc.max_age, Some(0));
        assert_eq!(cc.max_stale, Some(None));
        let cc = CacheControl::from_headers(&headers(&[("Pragma", "no-cache")]));
        assert!(cc.no_cache);
        let cc = CacheControl::from_headers(&headers(&[
            ("Pragma", "no-cache"),
            ("Cache-Control", "max-age=5"),
        ]));
        assert!(!cc.no_cache);
        let cc = CacheControl::from_headers(&headers(&[("Cache-Control", "max-age=99999999999")]));
        assert_eq!(cc.max_age, Some(1 << 31));
    }

    #[test]
    fn http_dates() {
        let expected = UNIX_EPOCH + Duration::from_secs(784_111_777);
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(expected)
        );
        assert_eq!(
            parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"),
            Some(expected)
        );
        assert_eq!(parse_http_date("Sun Nov  6 08:49:37 1994"), Some(expected));
        assert_eq!(parse_http_date("Sun, 06 Nov 1994 08:49:37 PST"), None);
        assert_eq!(parse_http_date("0"), None);
        assert_eq!(parse_http_date("-1"), None);
        assert_eq!(format_http_date(expected), "Sun, 06 Nov 1994 08:49:37 GMT");
        let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        assert_eq!(parse_http_date(&format_http_date(now)), Some(now));
    }
}
