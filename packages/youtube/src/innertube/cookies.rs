//! Keeping a cookie jar current.
//!
//! `YouTube` rotates a signed-in session's cookies (`__Secure-1PSIDTS` and
//! friends) in `Set-Cookie` headers, and clears them when the session ends.
//! yt-dlp rewrites the jar it was given the same way. Both become
//! [`CookieChange`]s ([`parse_set_cookie`], [`CookieJar::changes_to`]) that
//! [`CookieJar::apply`] merges into a jar: a cookie is the same cookie when
//! its name, domain, and path are ([`CookieKey`]), a cookie that already
//! expired deletes it, and [`CookieJar::to_netscape`] writes the result back
//! out as a `cookies.txt` jar.
//!
//! [`CookieJar::session`] says whether the jar still has a signed-in
//! session.

use std::fmt;

use super::auth::{Cookie, CookieJar, HTTP_ONLY_PREFIX};

/// The cookies that carry a signed-in session: requests are signed with
/// them (`SAPISIDHASH`).
pub const SESSION_COOKIES: [&str; 3] = ["SAPISID", "__Secure-1PAPISID", "__Secure-3PAPISID"];

/// The cookie `YouTube` clears when a session is signed out or rotated away
/// (it may leave the `__Secure-3PAPISID` cookie behind; yt-dlp checks it the
/// same way).
pub const LOGIN_INFO: &str = "LOGIN_INFO";

/// What makes two cookies the same cookie: the name, the domain (without a
/// leading `.`, lowercase), and the path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CookieKey {
    /// The domain, lowercase without a leading `.`.
    pub domain: String,
    /// The path.
    pub path: String,
    /// The name.
    pub name: String,
}

impl Cookie {
    /// The cookie's identity in a jar.
    #[must_use]
    pub fn key(&self) -> CookieKey {
        CookieKey {
            domain: self.domain.trim_start_matches('.').to_ascii_lowercase(),
            path: self.path.clone(),
            name: self.name.clone(),
        }
    }

    /// Whether it expired by Unix time `now` (session cookies never do).
    #[must_use]
    pub const fn is_expired(&self, now: u64) -> bool {
        self.expires != 0 && self.expires <= now
    }

    /// Whether `other` has the same name, domain, path, flags, expiry, and
    /// value (whether scripts can read it doesn't count: yt-dlp doesn't
    /// write the `#HttpOnly_` prefix back).
    fn same_as(&self, other: &Self) -> bool {
        self.key() == other.key()
            && self.include_subdomains == other.include_subdomains
            && self.secure == other.secure
            && self.expires == other.expires
            && self.value == other.value
    }
}

/// One change to a jar.
#[derive(Clone, PartialEq, Eq)]
pub enum CookieChange {
    /// Adds the cookie, or replaces the one with its key. One that already
    /// expired removes it instead.
    Set(Cookie),
    /// Removes the cookie with this key.
    Remove(CookieKey),
}

impl fmt::Debug for CookieChange {
    /// Never prints a value ([`Cookie`]'s `Debug` doesn't).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Set(cookie) => f.debug_tuple("Set").field(cookie).finish(),
            Self::Remove(key) => f.debug_tuple("Remove").field(key).finish(),
        }
    }
}

/// Whether a jar still has a signed-in session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionCookies {
    /// A session cookie is there and unexpired.
    SignedIn,
    /// Session cookies are there, but every one expired.
    Expired,
    /// There is no session cookie.
    Missing,
}

impl CookieJar {
    /// Whether the jar has no cookies.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cookies().is_empty()
    }

    /// Applies `change` at Unix time `now`. Answers whether the jar changed
    /// (setting a cookie to what it already is doesn't).
    pub fn apply(&mut self, change: CookieChange, now: u64) -> bool {
        let cookies = self.cookies_mut();
        match change {
            CookieChange::Set(cookie) if cookie.is_expired(now) => {
                let key = cookie.key();
                let before = cookies.len();
                cookies.retain(|existing| existing.key() != key);
                cookies.len() != before
            }
            CookieChange::Set(cookie) => {
                let key = cookie.key();
                match cookies.iter_mut().find(|existing| existing.key() == key) {
                    Some(existing) if existing.same_as(&cookie) => false,
                    Some(existing) => {
                        *existing = cookie;
                        true
                    }
                    None => {
                        cookies.push(cookie);
                        true
                    }
                }
            }
            CookieChange::Remove(key) => {
                let before = cookies.len();
                cookies.retain(|existing| existing.key() != key);
                cookies.len() != before
            }
        }
    }

    /// Applies every change in order at Unix time `now`. Answers whether the
    /// jar changed.
    pub fn apply_all(&mut self, changes: impl IntoIterator<Item = CookieChange>, now: u64) -> bool {
        changes
            .into_iter()
            .fold(false, |changed, change| self.apply(change, now) | changed)
    }

    /// What turned this jar into `after` (a rewritten copy of it): the
    /// cookies `after` added or changed, and the ones it dropped. Applying
    /// them to a jar that changed meanwhile merges both.
    #[must_use]
    pub fn changes_to(&self, after: &Self) -> Vec<CookieChange> {
        let mut changes = after
            .cookies()
            .iter()
            .filter_map(|cookie| {
                let before = self
                    .cookies()
                    .iter()
                    .find(|before| before.key() == cookie.key());
                match before {
                    Some(before) if before.same_as(cookie) => None,
                    Some(before) => Some(CookieChange::Set(Cookie {
                        http_only: cookie.http_only || before.http_only,
                        ..cookie.clone()
                    })),
                    None => Some(CookieChange::Set(cookie.clone())),
                }
            })
            .collect::<Vec<_>>();
        changes.extend(
            self.cookies()
                .iter()
                .map(Cookie::key)
                .filter(|key| !after.cookies().iter().any(|cookie| cookie.key() == *key))
                .map(CookieChange::Remove),
        );
        changes
    }

    /// The jar as a Netscape `cookies.txt` file (what
    /// [`CookieJar::parse`] reads).
    #[must_use]
    pub fn to_netscape(&self) -> String {
        let mut contents = String::from(
            "# Netscape HTTP Cookie File\n# Kept current by MoosicBox. Do not share.\n\n",
        );
        for cookie in self.cookies() {
            let flag = |set: bool| if set { "TRUE" } else { "FALSE" };
            if cookie.http_only {
                contents.push_str(HTTP_ONLY_PREFIX);
            }
            contents.push_str(
                &[
                    cookie.domain.as_str(),
                    flag(cookie.include_subdomains || cookie.domain.starts_with('.')),
                    cookie.path.as_str(),
                    flag(cookie.secure),
                    &cookie.expires.to_string(),
                    cookie.name.as_str(),
                    cookie.value.as_str(),
                ]
                .join("\t"),
            );
            contents.push('\n');
        }
        contents
    }

    /// Whether the jar has a cookie `name` sent to `host`, expired or not.
    #[must_use]
    pub fn has_cookie(&self, name: &str, host: &str) -> bool {
        self.cookies()
            .iter()
            .any(|cookie| cookie.name == name && cookie.matches(host, "/", 0))
    }

    /// Whether the jar has a signed-in session for `www.youtube.com` at Unix
    /// time `now` ([`SESSION_COOKIES`]).
    #[must_use]
    pub fn session(&self, now: u64) -> SessionCookies {
        if self.is_signed_in(now) {
            SessionCookies::SignedIn
        } else if SESSION_COOKIES
            .iter()
            .any(|name| self.has_cookie(name, Self::YOUTUBE_HOST))
        {
            SessionCookies::Expired
        } else {
            SessionCookies::Missing
        }
    }
}

/// The change a `Set-Cookie` header sent in answer to a request to `host` at
/// `request_path` makes at Unix time `now` (RFC 6265, section 5.2), or
/// `None` when the header is malformed or names a domain `host` isn't in.
///
/// Without a `Domain`, the cookie is the host's alone; without a `Path`, it
/// is the request path's directory's. `Max-Age` wins over `Expires`; either
/// in the past deletes the cookie.
#[must_use]
pub fn parse_set_cookie(
    header: &str,
    host: &str,
    request_path: &str,
    now: u64,
) -> Option<CookieChange> {
    let mut parts = header.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let value = value.trim().trim_matches('"');

    let mut domain = None;
    let mut path = None;
    let mut secure = false;
    let mut http_only = false;
    let mut expires = None;
    let mut max_age = None;
    for attribute in parts {
        let (key, attribute_value) = attribute
            .split_once('=')
            .map_or((attribute, ""), |(key, value)| (key, value));
        let attribute_value = attribute_value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "domain" => {
                let value = attribute_value.trim_start_matches('.').to_ascii_lowercase();
                if !value.is_empty() {
                    domain = Some(value);
                }
            }
            "path" if attribute_value.starts_with('/') => path = Some(attribute_value.to_string()),
            "secure" => secure = true,
            "httponly" => http_only = true,
            "expires" => {
                if let Some(at) = parse_cookie_date(attribute_value) {
                    expires = Some(at);
                }
            }
            "max-age" => {
                if let Ok(seconds) = attribute_value.parse::<i64>() {
                    max_age = Some(seconds);
                }
            }
            _ => {}
        }
    }

    let host = host.to_ascii_lowercase();
    let (domain, include_subdomains) = match domain {
        Some(domain) => {
            let in_domain = host == domain
                || (host.ends_with(&domain) && host[..host.len() - domain.len()].ends_with('.'));
            // A bare top-level domain would set cookies for every site.
            if !in_domain || !domain.contains('.') {
                return None;
            }
            (format!(".{domain}"), true)
        }
        None => (host, false),
    };
    let path = path.unwrap_or_else(|| default_path(request_path));

    let expires = match (max_age, expires) {
        (Some(seconds), _) if seconds <= 0 => Some(0),
        (Some(seconds), _) => Some(now.saturating_add(seconds.unsigned_abs())),
        (None, expires) => expires,
    };
    let cookie = Cookie {
        domain,
        include_subdomains,
        path,
        secure,
        http_only,
        expires: expires.unwrap_or(0),
        name: name.to_string(),
        value: value.to_string(),
    };
    match expires {
        Some(at) if at <= now => Some(CookieChange::Remove(cookie.key())),
        _ => Some(CookieChange::Set(cookie)),
    }
}

/// The default path of a cookie set in answer to `request_path`: its
/// directory (RFC 6265, section 5.1.4).
fn default_path(request_path: &str) -> String {
    let path = request_path.split(['?', '#']).next().unwrap_or_default();
    match path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(last) => path[..last].to_string(),
    }
}

/// A `Set-Cookie` date (`Expires`), in Unix seconds: RFC 6265's lenient
/// parsing (section 5.1.1), which reads `Wed, 09 Jun 2027 10:18:14 GMT`,
/// `Wed, 09-Jun-2027 10:18:14 GMT`, and the other forms servers send. Dates
/// before 1970 are 0 (expired).
fn parse_cookie_date(date: &str) -> Option<u64> {
    let mut time = None;
    let mut day = None;
    let mut month = None;
    let mut year = None;
    let is_delimiter = |c: char| {
        c == '\t'
            || (' '..='/').contains(&c)
            || (';'..='@').contains(&c)
            || ('['..='`').contains(&c)
            || ('{'..='~').contains(&c)
    };
    for token in date.split(is_delimiter).filter(|token| !token.is_empty()) {
        if time.is_none()
            && let Some(parsed) = parse_time(token)
        {
            time = Some(parsed);
        } else if day.is_none()
            && let Some(parsed) = leading_number(token, 1, 2)
        {
            day = Some(parsed);
        } else if month.is_none()
            && let Some(parsed) = parse_month(token)
        {
            month = Some(parsed);
        } else if year.is_none()
            && let Some(parsed) = leading_number(token, 2, 4)
        {
            year = Some(parsed);
        }
    }

    let (hour, minute, second) = time?;
    let day = day?;
    let month = month?;
    let year = match year? {
        year @ 70..=99 => year + 1900,
        year @ 0..=69 => year + 2000,
        year => year,
    };
    if !(1..=31).contains(&day) || year < 1601 || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(i64::from(year), month, day);
    let seconds =
        days * 86_400 + i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second);
    Some(u64::try_from(seconds).unwrap_or(0))
}

/// `hh:mm:ss` (one or two digits each, anything after the seconds' digits
/// ignored).
fn parse_time(token: &str) -> Option<(u32, u32, u32)> {
    let mut fields = token.splitn(3, ':');
    let hour = leading_number(fields.next()?, 1, 2)?;
    let minute = leading_number(fields.next()?, 1, 2)?;
    let second = leading_number(fields.next()?, 1, 2)?;
    Some((hour, minute, second))
}

/// The number `token` starts with when it has `min..=max` digits.
fn leading_number(token: &str, min: usize, max: usize) -> Option<u32> {
    let digits = token.bytes().take_while(u8::is_ascii_digit).count();
    (min..=max)
        .contains(&digits)
        .then(|| token[..digits].parse().ok())
        .flatten()
}

/// The month (1-12) a token's first three letters name.
fn parse_month(token: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let prefix = token.get(..3)?.to_ascii_lowercase();
    MONTHS
        .iter()
        .position(|month| *month == prefix)
        .and_then(|index| u32::try_from(index + 1).ok())
}

/// Days from 1970-01-01 to the date (Howard Hinnant's `days_from_civil`).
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

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const NOW: u64 = 1_700_000_000;
    const HOST: &str = "www.youtube.com";
    const PATH: &str = "/youtubei/v1/browse";

    fn jar() -> CookieJar {
        CookieJar::parse(
            ".youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tsapisid\n\
             #HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t1900000000\t__Secure-1PSIDTS\told-ts\n\
             .youtube.com\tTRUE\t/\tTRUE\t1900000000\tLOGIN_INFO\tlogin\n\
             .youtube.com\tTRUE\t/\tFALSE\t0\tPREF\tf6=40000000\n",
        )
        .unwrap()
    }

    fn set(header: &str) -> CookieChange {
        parse_set_cookie(header, HOST, PATH, NOW).unwrap()
    }

    fn value<'a>(jar: &'a CookieJar, name: &str) -> Option<&'a str> {
        jar.cookies()
            .iter()
            .find(|cookie| cookie.name == name)
            .map(|cookie| cookie.value.as_str())
    }

    #[test]
    fn set_cookie_headers_parse_with_their_attributes() {
        let CookieChange::Set(cookie) = set(
            "__Secure-1PSIDTS=new-ts; Domain=.youtube.com; Path=/; \
             Expires=Thu, 07-Dec-2028 10:00:00 GMT; Secure; HttpOnly; Priority=HIGH; SameSite=none",
        ) else {
            panic!("expected a set");
        };
        assert_eq!(
            cookie,
            Cookie {
                domain: ".youtube.com".into(),
                include_subdomains: true,
                path: "/".into(),
                secure: true,
                http_only: true,
                expires: 1_859_796_000,
                name: "__Secure-1PSIDTS".into(),
                value: "new-ts".into(),
            }
        );

        // No domain: the host's alone; no path: the request's directory.
        let CookieChange::Set(cookie) = set("YSC=abc") else {
            panic!("expected a set");
        };
        assert_eq!(cookie.domain, HOST);
        assert!(!cookie.include_subdomains);
        assert_eq!(cookie.path, "/youtubei/v1");
        assert_eq!(cookie.expires, 0, "a session cookie");
        assert!(!cookie.secure && !cookie.http_only);

        // Max-Age wins over Expires.
        let CookieChange::Set(cookie) =
            set("A=1; Max-Age=60; Expires=Thu, 01 Jan 1970 00:00:00 GMT")
        else {
            panic!("expected a set");
        };
        assert_eq!(cookie.expires, NOW + 60);

        // Quoted values lose their quotes; values may hold `=`.
        let CookieChange::Set(cookie) = set("PREF=\"f6=400&tz=UTC\"; Domain=youtube.com") else {
            panic!("expected a set");
        };
        assert_eq!(cookie.value, "f6=400&tz=UTC");
        assert_eq!(cookie.domain, ".youtube.com");
    }

    #[test]
    fn youtubes_own_set_cookie_headers_parse() {
        // The shapes www.youtube.com sent on 2026-12-07 (values replaced):
        // lowercase attributes, dashed dates, `SameSite`, `Partitioned`, and
        // a deletion by a past expiry.
        // When they were sent
        let sent = 1_796_663_740;
        let mut jar = jar();
        let changed = jar.apply_all(
            [
                "__Secure-YNID=ynid; expires=Sat, 05-Jun-2027 17:15:40 GMT; path=/; \
                 domain=.youtube.com; Secure; HttpOnly; SameSite=none",
                "YSC=ysc; Domain=.youtube.com; Path=/; Secure; HttpOnly; SameSite=none",
                "__Secure-YEC=yec; Domain=.youtube.com; Expires=Tue, 12-Mar-2024 17:15:40 GMT; \
                 Path=/; Secure; HttpOnly; SameSite=lax",
                "__Secure-ROLLOUT_TOKEN=rollout; Domain=youtube.com; \
                 Expires=Sat, 05-Jun-2027 17:15:40 GMT; Path=/; Secure; HttpOnly; \
                 SameSite=none; Partitioned",
            ]
            .into_iter()
            .map(|header| parse_set_cookie(header, HOST, PATH, sent).unwrap()),
            sent,
        );
        assert!(changed);
        let ynid = jar
            .cookies()
            .iter()
            .find(|cookie| cookie.name == "__Secure-YNID")
            .unwrap();
        assert_eq!(ynid.expires, 1_812_215_740);
        assert_eq!(ynid.domain, ".youtube.com");
        assert!(ynid.secure && ynid.http_only);
        assert_eq!(value(&jar, "YSC"), Some("ysc"));
        assert_eq!(value(&jar, "__Secure-YEC"), None, "already expired");
        assert_eq!(value(&jar, "__Secure-ROLLOUT_TOKEN"), Some("rollout"));
    }

    #[test]
    fn expired_set_cookies_are_deletions() {
        let remove = CookieChange::Remove(CookieKey {
            domain: "youtube.com".into(),
            path: "/".into(),
            name: "SAPISID".into(),
        });
        assert_eq!(
            set(
                "SAPISID=EXPIRED; Domain=.youtube.com; Path=/; Expires=Thu, 01-Jan-1970 00:00:10 GMT"
            ),
            remove
        );
        assert_eq!(
            set("SAPISID=; Domain=youtube.com; Path=/; Max-Age=0"),
            remove
        );
        assert_eq!(
            set("SAPISID=x; Domain=youtube.com; Path=/; Max-Age=-1"),
            remove
        );
    }

    #[test]
    fn malformed_or_foreign_set_cookies_are_ignored() {
        for header in [
            "",
            "novalue",
            "=value",
            "A=1; Domain=google.com",
            "A=1; Domain=tube.com",
            "A=1; Domain=com",
            "A=1; Domain=music.youtube.com",
        ] {
            assert_eq!(parse_set_cookie(header, HOST, PATH, NOW), None, "{header}");
        }
        // An unreadable expiry or a relative path is ignored, not the cookie.
        let CookieChange::Set(cookie) = set("A=1; Expires=someday; Path=relative") else {
            panic!("expected a set");
        };
        assert_eq!(cookie.expires, 0);
        assert_eq!(cookie.path, "/youtubei/v1");
    }

    #[test]
    fn cookie_dates_parse_leniently() {
        for (date, expected) in [
            ("Wed, 09 Jun 2027 10:18:14 GMT", 1_812_536_294),
            ("Wed, 09-Jun-2027 10:18:14 GMT", 1_812_536_294),
            ("Wednesday, 09-Jun-27 10:18:14 GMT", 1_812_536_294),
            ("Wed Jun  9 10:18:14 2027", 1_812_536_294),
            ("Thu, 01 Jan 1970 00:00:00 GMT", 0),
            ("Mon, 01 Jan 1900 00:00:00 GMT", 0),
            ("Tue, 29 Feb 2028 23:59:59 GMT", 1_835_481_599),
        ] {
            assert_eq!(parse_cookie_date(date), Some(expected), "{date}");
        }
        for date in [
            "",
            "tomorrow",
            "Wed, 09 Jun 2027",
            "Wed, 32 Jun 2027 10:18:14 GMT",
            "Wed, 09 Foo 2027 10:18:14 GMT",
            "Wed, 09 Jun 2027 25:18:14 GMT",
            "Wed, 09 Jun 1500 10:18:14 GMT",
        ] {
            assert_eq!(parse_cookie_date(date), None, "{date}");
        }
        assert_eq!(default_path("/"), "/");
        assert_eq!(default_path("/a"), "/");
        assert_eq!(default_path("/a/b?c=/d"), "/a");
        assert_eq!(default_path(""), "/");
    }

    #[test]
    fn merging_updates_adds_and_deletes_by_name_domain_and_path() {
        let mut jar = jar();
        let changed = jar.apply_all(
            [
                set(
                    "__Secure-1PSIDTS=new-ts; Domain=.youtube.com; Path=/; Secure; HttpOnly; \
                     Expires=Thu, 07-Dec-2028 10:00:00 GMT",
                ),
                set("YSC=fresh; Domain=.youtube.com; Path=/; Secure; HttpOnly"),
                set("PREF=; Domain=.youtube.com; Path=/; Max-Age=0"),
            ],
            NOW,
        );
        assert!(changed);
        assert_eq!(value(&jar, "__Secure-1PSIDTS"), Some("new-ts"));
        assert_eq!(value(&jar, "YSC"), Some("fresh"));
        assert_eq!(value(&jar, "PREF"), None);
        assert_eq!(value(&jar, "SAPISID"), Some("sapisid"), "untouched");
        assert_eq!(
            jar.cookies()
                .iter()
                .map(|cookie| cookie.name.as_str())
                .collect::<Vec<_>>(),
            ["SAPISID", "__Secure-1PSIDTS", "LOGIN_INFO", "YSC"],
            "replaced in place, new ones last"
        );

        // The same cookie on another path is another cookie.
        assert!(jar.apply(set("YSC=other; Domain=.youtube.com; Path=/feed"), NOW));
        assert_eq!(
            jar.cookies()
                .iter()
                .filter(|cookie| cookie.name == "YSC")
                .count(),
            2
        );
        // `.youtube.com` and `youtube.com` are the same domain.
        assert!(jar.apply(set("YSC=again; Domain=youtube.com; Path=/feed"), NOW));
        assert_eq!(
            jar.cookies()
                .iter()
                .filter(|cookie| cookie.name == "YSC")
                .count(),
            2
        );
    }

    #[test]
    fn setting_a_cookie_to_what_it_is_or_deleting_a_missing_one_changes_nothing() {
        let mut jar = jar();
        assert!(!jar.apply(
            set("SAPISID=sapisid; Domain=.youtube.com; Path=/; Secure; \
                 Expires=Fri, 17 Mar 2030 17:46:40 GMT"),
            NOW
        ));
        assert!(!jar.apply(set("GONE=; Domain=.youtube.com; Path=/; Max-Age=0"), NOW));
        assert_eq!(jar, self::jar());
    }

    #[test]
    fn a_rewritten_jar_merges_into_one_that_changed_meanwhile() {
        let given = jar();
        // yt-dlp rotated the timestamp, dropped PREF, added YSC, and wrote
        // the jar without the `#HttpOnly_` prefix.
        let rewritten = CookieJar::parse(
            "# Netscape HTTP Cookie File\n\
             .youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tsapisid\n\
             .youtube.com\tTRUE\t/\tTRUE\t1900000500\t__Secure-1PSIDTS\tytdlp-ts\n\
             .youtube.com\tTRUE\t/\tTRUE\t1900000000\tLOGIN_INFO\tlogin\n\
             .youtube.com\tTRUE\t/\tTRUE\t0\tYSC\tytdlp-ysc\n",
        )
        .unwrap();
        let changes = given.changes_to(&rewritten);
        assert_eq!(changes.len(), 3, "{changes:?}");

        // Meanwhile an InnerTube response set another cookie.
        let mut current = given.clone();
        current.apply(
            set("VISITOR_INFO1_LIVE=v; Domain=.youtube.com; Path=/"),
            NOW,
        );
        assert!(current.apply_all(changes, NOW));
        assert_eq!(value(&current, "__Secure-1PSIDTS"), Some("ytdlp-ts"));
        assert!(
            current
                .cookies()
                .iter()
                .find(|cookie| cookie.name == "__Secure-1PSIDTS")
                .unwrap()
                .http_only,
            "kept HttpOnly"
        );
        assert_eq!(value(&current, "YSC"), Some("ytdlp-ysc"));
        assert_eq!(value(&current, "PREF"), None);
        assert_eq!(value(&current, "VISITOR_INFO1_LIVE"), Some("v"));

        // An unchanged jar has no changes.
        assert_eq!(given.changes_to(&given), vec![]);
    }

    #[test]
    fn a_rewritten_jar_with_an_expired_cookie_deletes_it() {
        let given = jar();
        let rewritten = CookieJar::parse(
            ".youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tsapisid\n\
             .youtube.com\tTRUE\t/\tTRUE\t1900000000\t__Secure-1PSIDTS\told-ts\n\
             .youtube.com\tTRUE\t/\tTRUE\t1000\tLOGIN_INFO\tlogin\n\
             .youtube.com\tTRUE\t/\tFALSE\t0\tPREF\tf6=40000000\n",
        )
        .unwrap();
        let mut current = given.clone();
        assert!(current.apply_all(given.changes_to(&rewritten), NOW));
        assert!(!current.has_cookie(LOGIN_INFO, HOST));
    }

    #[test]
    fn jars_round_trip_through_netscape() {
        let mut jar = jar();
        jar.apply(set("YSC=x; Path=/"), NOW);
        let written = jar.to_netscape();
        assert!(written.starts_with("# Netscape HTTP Cookie File\n"));
        assert!(written.contains(
            "#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t1900000000\t__Secure-1PSIDTS\told-ts\n"
        ));
        assert!(written.contains("www.youtube.com\tFALSE\t/\tFALSE\t0\tYSC\tx\n"));
        assert_eq!(CookieJar::parse(&written).unwrap(), jar);

        let empty = CookieJar::from_cookies(vec![]);
        assert!(empty.is_empty());
        assert!(!jar.is_empty());
    }

    #[test]
    fn sessions_are_signed_in_expired_or_missing() {
        assert_eq!(jar().session(NOW), SessionCookies::SignedIn);
        assert_eq!(jar().session(1_950_000_000), SessionCookies::Expired);
        let mut jar = jar();
        jar.apply(set("SAPISID=; Domain=.youtube.com; Path=/; Max-Age=0"), NOW);
        assert_eq!(jar.session(NOW), SessionCookies::Missing);
        assert!(jar.has_cookie(LOGIN_INFO, HOST));
        assert!(!jar.has_cookie(LOGIN_INFO, "example.com"));
    }
}
