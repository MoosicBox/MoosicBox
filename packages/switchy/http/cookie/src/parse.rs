//! Parsing `Set-Cookie` (RFC 6265bis section 5.6) and cookie dates (section 5.1.1).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A cookie's `SameSite` enforcement (RFC 6265bis section 5.6.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum SameSite {
    /// Sent only with same-site requests.
    Strict,
    /// Also sent with cross-site top-level navigations using safe methods.
    Lax,
    /// Sent with every request (requires `Secure`).
    None,
    /// No (recognised) attribute: enforced like `Lax`.
    Default,
}

/// A parsed `Set-Cookie` field, before the storage model applies it to a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetCookie {
    /// The cookie name (may be empty).
    pub name: String,
    /// The cookie value.
    pub value: String,
    /// The last valid `Expires`.
    pub expires: Option<SystemTime>,
    /// The last valid `Max-Age`, in seconds (may be zero or negative).
    pub max_age: Option<i64>,
    /// The last `Domain` of at most 1024 bytes, lowercased, without a leading dot.
    pub domain: Option<String>,
    /// The last `Path` of at most 1024 bytes; `None` if absent or not starting with `/`
    /// (the default path then applies).
    pub path: Option<String>,
    /// Whether a `Path` attribute was present at all (for the `__Host-` prefix).
    pub path_attribute: bool,
    /// `Secure`.
    pub secure: bool,
    /// `HttpOnly`.
    pub http_only: bool,
    /// The last `SameSite`, if any.
    pub same_site: Option<SameSite>,
}

const fn is_ctl(byte: u8) -> bool {
    matches!(byte, 0x00..=0x08 | 0x0A..=0x1F | 0x7F)
}

fn trim_wsp(text: &str) -> &str {
    text.trim_matches([' ', '\t'])
}

/// Parse a `Set-Cookie` field value (RFC 6265bis section 5.6). `None` means the field
/// is ignored entirely (control characters, or a name and value over 4096 bytes).
#[must_use]
pub fn parse_set_cookie(field: &str) -> Option<SetCookie> {
    if field.bytes().any(is_ctl) {
        return None;
    }
    let (pair, attributes) = field.split_once(';').map_or((field, ""), |(p, a)| (p, a));
    let (name, value) = pair
        .split_once('=')
        .map_or(("", pair), |(name, value)| (name, value));
    let (name, value) = (trim_wsp(name), trim_wsp(value));
    if name.len() + value.len() > 4096 {
        return None;
    }
    let mut cookie = SetCookie {
        name: name.to_owned(),
        value: value.to_owned(),
        expires: None,
        max_age: None,
        domain: None,
        path: None,
        path_attribute: false,
        secure: false,
        http_only: false,
        same_site: None,
    };
    if attributes.is_empty() {
        return Some(cookie);
    }
    for av in attributes.split(';') {
        let (attribute, value) = av.split_once('=').map_or((av, ""), |(n, v)| (n, v));
        let (attribute, value) = (trim_wsp(attribute), trim_wsp(value));
        if value.len() > 1024 {
            continue;
        }
        if attribute.eq_ignore_ascii_case("expires") {
            if let Some(time) = parse_cookie_date(value) {
                cookie.expires = Some(time);
            }
        } else if attribute.eq_ignore_ascii_case("max-age") {
            if let Some(seconds) = parse_max_age(value) {
                cookie.max_age = Some(seconds);
            }
        } else if attribute.eq_ignore_ascii_case("domain") {
            let domain = value.strip_prefix('.').unwrap_or(value);
            cookie.domain = Some(domain.to_ascii_lowercase());
        } else if attribute.eq_ignore_ascii_case("path") {
            cookie.path_attribute = true;
            cookie.path = value.starts_with('/').then(|| value.to_owned());
        } else if attribute.eq_ignore_ascii_case("secure") {
            cookie.secure = true;
        } else if attribute.eq_ignore_ascii_case("httponly") {
            cookie.http_only = true;
        } else if attribute.eq_ignore_ascii_case("samesite") {
            cookie.same_site = Some(if value.eq_ignore_ascii_case("none") {
                SameSite::None
            } else if value.eq_ignore_ascii_case("strict") {
                SameSite::Strict
            } else if value.eq_ignore_ascii_case("lax") {
                SameSite::Lax
            } else {
                SameSite::Default
            });
        }
    }
    Some(cookie)
}

/// `Max-Age` (section 5.6.2): an optional `-` then digits. Values too large for an
/// `i64` saturate.
fn parse_max_age(value: &str) -> Option<i64> {
    let (negative, digits) = value
        .strip_prefix('-')
        .map_or((false, value), |rest| (true, rest));
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let magnitude = digits.bytes().fold(0i64, |acc, d| {
        acc.saturating_mul(10).saturating_add(i64::from(d - b'0'))
    });
    Some(if negative { -magnitude } else { magnitude })
}

const fn is_delimiter(byte: u8) -> bool {
    matches!(byte, 0x09 | 0x20..=0x2F | 0x3B..=0x40 | 0x5B..=0x60 | 0x7B..=0x7E)
}

/// Leading digits of `token` (at most `max`), and whether a non-digit follows them.
fn leading_digits(token: &[u8], min: usize, max: usize) -> Option<u32> {
    let count = token.iter().take_while(|b| b.is_ascii_digit()).count();
    if count < min || count > max {
        return None;
    }
    Some(
        token[..count]
            .iter()
            .fold(0, |acc, d| acc * 10 + u32::from(d - b'0')),
    )
}

fn parse_time(token: &[u8]) -> Option<(u32, u32, u32)> {
    let mut fields = [0u32; 3];
    let mut rest = token;
    for (index, field) in fields.iter_mut().enumerate() {
        let count = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        if count == 0 || count > 2 {
            return None;
        }
        *field = rest[..count]
            .iter()
            .fold(0, |acc, d| acc * 10 + u32::from(d - b'0'));
        rest = &rest[count..];
        if index < 2 {
            rest = rest.strip_prefix(b":")?;
        }
    }
    // `time = hms-time [ non-digit *OCTET ]`: anything after is fine if it does not
    // start with a digit (which the field count above already guarantees).
    Some(fields.into())
}

fn parse_month(token: &[u8]) -> Option<u32> {
    const MONTHS: [&[u8; 3]; 12] = [
        b"jan", b"feb", b"mar", b"apr", b"may", b"jun", b"jul", b"aug", b"sep", b"oct", b"nov",
        b"dec",
    ];
    let prefix = token.get(..3)?;
    MONTHS
        .iter()
        .position(|month| prefix.eq_ignore_ascii_case(*month))
        .map(|index| u32::try_from(index).unwrap_or(0) + 1)
}

/// Days from 1970-01-01 to the given civil date (proleptic Gregorian).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day_of_year =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

const fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => {
            29
        }
        2 => 28,
        _ => 31,
    }
}

/// Parse a cookie date (RFC 6265bis section 5.1.1), as in `Expires`.
#[must_use]
pub fn parse_cookie_date(text: &str) -> Option<SystemTime> {
    let mut time = None;
    let mut day = None;
    let mut month = None;
    let mut year = None;
    for token in text
        .as_bytes()
        .split(|&b| is_delimiter(b))
        .filter(|t| !t.is_empty())
    {
        if time.is_none()
            && let Some(found) = parse_time(token)
        {
            time = Some(found);
            continue;
        }
        if day.is_none()
            && let Some(found) = leading_digits(token, 1, 2)
        {
            day = Some(found);
            continue;
        }
        if month.is_none()
            && let Some(found) = parse_month(token)
        {
            month = Some(found);
            continue;
        }
        if year.is_none()
            && let Some(found) = leading_digits(token, 2, 4)
        {
            year = Some(found);
        }
    }
    let (hour, minute, second) = time?;
    let (day, month, mut year) = (day?, month?, year?);
    if (70..=99).contains(&year) {
        year += 1900;
    } else if year <= 69 {
        year += 2000;
    }
    if !(1..=31).contains(&day) || year < 1601 || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    if day > days_in_month(year, month) {
        return None;
    }
    let days = days_from_civil(i64::from(year), month, day);
    let seconds = days * 86_400 + i64::from(hour * 3600 + minute * 60 + second);
    if seconds >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(seconds.unsigned_abs()))
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unix(text: &str) -> Option<i64> {
        parse_cookie_date(text).map(|time| match time.duration_since(UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_secs()).unwrap(),
            Err(e) => -i64::try_from(e.duration().as_secs()).unwrap(),
        })
    }

    #[test]
    fn cookie_dates() {
        // The formats servers send (RFC 1123, RFC 850, asctime) and sloppy variants.
        let expected = Some(784_111_777);
        for text in [
            "Sun, 06 Nov 1994 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
            "06 Nov 1994 08:49:37",
            "Sun, 06-nov-1994 08:49:37 GMT",
            "8:49:37 6 November 1994",
            "Sun, 06 Nov 1994 08:49:37 UTC+5",
        ] {
            assert_eq!(unix(text), expected, "{text}");
        }
        assert_eq!(unix("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(unix("Wed, 31 Dec 1969 23:59:59 GMT"), Some(-1));
        assert_eq!(unix("Mon, 01 Jan 1601 00:00:00 GMT"), Some(-11_644_473_600));
        assert_eq!(unix("Tue, 29 Feb 2000 12:00:00 GMT"), Some(951_825_600));
        for bad in [
            "",
            "Sun, 06 Nov 1994",
            "Sun, 06 Nov 1994 24:00:00 GMT",
            "Sun, 32 Nov 1994 08:49:37 GMT",
            "Sun, 31 Nov 1994 08:49:37 GMT",
            "Fri, 29 Feb 2001 08:49:37 GMT",
            "Sun, 06 Nov 1600 08:49:37 GMT",
            "Sun, 06 Foo 1994 08:49:37 GMT",
            "Sun, 06 Nov 1994 08:60:37 GMT",
        ] {
            assert_eq!(unix(bad), None, "{bad}");
        }
        // Two-digit years.
        assert_eq!(unix("01 Jan 70 00:00:00"), Some(0));
        assert_eq!(unix("01 Jan 69 00:00:00"), Some(3_124_224_000));
    }

    #[test]
    fn set_cookie_fields() {
        let cookie = parse_set_cookie(
            " SID = 31d4d96e407aad42 ; Path=/docs; Domain=.Example.COM; Secure; HttpOnly; \
             SameSite=lax; Max-Age=3600; Expires=Wed, 09 Jun 2021 10:18:14 GMT; Unknown=1",
        )
        .unwrap();
        assert_eq!(cookie.name, "SID");
        assert_eq!(cookie.value, "31d4d96e407aad42");
        assert_eq!(cookie.path.as_deref(), Some("/docs"));
        assert_eq!(cookie.domain.as_deref(), Some("example.com"));
        assert!(cookie.secure && cookie.http_only);
        assert_eq!(cookie.same_site, Some(SameSite::Lax));
        assert_eq!(cookie.max_age, Some(3600));
        assert!(cookie.expires.is_some());
        // No `=`: the whole pair is the value.
        let cookie = parse_set_cookie("justvalue").unwrap();
        assert_eq!(
            (cookie.name.as_str(), cookie.value.as_str()),
            ("", "justvalue")
        );
        // Later attributes win; invalid ones are ignored.
        let cookie =
            parse_set_cookie("a=b; Max-Age=10; Max-Age=x1; Path=relative; SameSite=bogus").unwrap();
        assert_eq!(cookie.max_age, Some(10));
        assert_eq!(cookie.path, None);
        assert!(cookie.path_attribute);
        assert_eq!(cookie.same_site, Some(SameSite::Default));
        assert_eq!(
            parse_set_cookie("a=b; Max-Age=-5").unwrap().max_age,
            Some(-5)
        );
        assert_eq!(parse_set_cookie("a=b; Max-Age=-").unwrap().max_age, None);
        // Control characters reject the field; a tab is whitespace.
        assert!(parse_set_cookie("a=b\x01").is_none());
        assert_eq!(parse_set_cookie("a=\tb\t").unwrap().value, "b");
        // Size limits.
        assert!(parse_set_cookie(&format!("a={}", "x".repeat(4096))).is_none());
        assert!(parse_set_cookie(&format!("a={}", "x".repeat(4095))).is_some());
        let long_path = format!("a=b; Path=/{}", "p".repeat(1024));
        assert_eq!(parse_set_cookie(&long_path).unwrap().path, None);
    }
}
