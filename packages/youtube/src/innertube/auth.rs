//! Signed-in `InnerTube` requests: a Netscape cookie jar's `Cookie` header and
//! the `SAPISIDHASH` `Authorization` header the web client derives from it,
//! or an OAuth bearer token ([`Credentials`]).
//!
//! `YouTube`'s web client signs each request with
//! `SAPISIDHASH <time>_<sha1("<time> <SAPISID> <origin>")>` (and the same for
//! the `__Secure-1PAPISID` and `__Secure-3PAPISID` cookies, as
//! `SAPISID1PHASH` and `SAPISID3PHASH`). Without the header, `YouTube` treats
//! the cookies as signed out.

use std::{collections::BTreeMap, fmt};

use async_trait::async_trait;
use moosicbox_youtube_models::auth::AccountClient;
use sha1::{Digest as _, Sha1};
use thiserror::Error;

use super::cookies::CookieChange;

/// One cookie from a Netscape `cookies.txt` jar.
#[derive(Clone, PartialEq, Eq)]
pub struct Cookie {
    /// The domain (`.youtube.com` also matches subdomains).
    pub domain: String,
    /// Whether subdomains match too (the jar's second column).
    pub include_subdomains: bool,
    /// The path prefix it is sent for.
    pub path: String,
    /// Whether it is only sent over HTTPS.
    pub secure: bool,
    /// Whether scripts can't read it (the jar's `#HttpOnly_` prefix).
    pub http_only: bool,
    /// When it expires (Unix seconds); 0 for a session cookie.
    pub expires: u64,
    /// Its name.
    pub name: String,
    /// Its value.
    pub value: String,
}

impl Cookie {
    /// Whether the cookie is sent to `host` at `path` (over HTTPS) at Unix
    /// time `now`.
    #[must_use]
    pub fn matches(&self, host: &str, path: &str, now: u64) -> bool {
        let domain = self.domain.trim_start_matches('.').as_bytes();
        let host = host.as_bytes();
        let host_matches = host.eq_ignore_ascii_case(domain)
            || ((self.include_subdomains || self.domain.starts_with('.'))
                && host.len() > domain.len()
                && host[host.len() - domain.len()..].eq_ignore_ascii_case(domain)
                && host[host.len() - domain.len() - 1] == b'.');
        let unexpired = self.expires == 0 || self.expires > now;
        host_matches && path.starts_with(&self.path) && unexpired
    }
}

impl fmt::Debug for Cookie {
    /// Never prints the value.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cookie")
            .field("domain", &self.domain)
            .field("path", &self.path)
            .field("secure", &self.secure)
            .field("http_only", &self.http_only)
            .field("expires", &self.expires)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// A cookie jar line that isn't a Netscape cookie.
///
/// The message names the line, never its contents.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CookieJarError {
    /// A line without the seven tab-separated fields.
    #[error("Cookie jar line {line} doesn't have seven tab-separated fields")]
    Fields {
        /// The 1-based line number.
        line: usize,
    },
    /// A line whose expiry isn't a number.
    #[error("Cookie jar line {line} has an invalid expiry")]
    Expiry {
        /// The 1-based line number.
        line: usize,
    },
    /// A jar without any cookie.
    #[error("The cookie jar has no cookies")]
    Empty,
}

/// Microseconds from 1601-01-01 (Chromium's cookie epoch) to the Unix
/// epoch. A jar expiry at least this large can't be Unix seconds (that
/// would be past the year 370,000): it is a Chromium timestamp.
const CHROMIUM_EPOCH_OFFSET_MICROS: f64 = 11_644_473_600_000_000.0;

/// A jar expiry in Unix seconds. yt-dlp writes a Chromium browser's
/// `expires_utc` as it is (microseconds since 1601), so those are
/// converted.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn unix_expiry(expires: f64) -> u64 {
    if expires >= CHROMIUM_EPOCH_OFFSET_MICROS {
        ((expires - CHROMIUM_EPOCH_OFFSET_MICROS) / 1_000_000.0) as u64
    } else {
        expires as u64
    }
}

/// The prefix of a Netscape jar line holding an `HttpOnly` cookie.
pub const HTTP_ONLY_PREFIX: &str = "#HttpOnly_";

/// A parsed Netscape `cookies.txt` jar.
#[derive(Clone, PartialEq, Eq)]
pub struct CookieJar {
    cookies: Vec<Cookie>,
}

impl CookieJar {
    /// The host `InnerTube` requests go to.
    pub const YOUTUBE_HOST: &str = "www.youtube.com";

    /// Parses a Netscape `cookies.txt` jar (the format yt-dlp and browser
    /// extensions export). `#HttpOnly_` lines are cookies; other `#` lines and
    /// blank lines are skipped.
    ///
    /// # Errors
    ///
    /// * If a cookie line doesn't have seven tab-separated fields
    /// * If a cookie's expiry isn't a number
    /// * If the jar has no cookies
    pub fn parse(contents: &str) -> Result<Self, CookieJarError> {
        let mut cookies = vec![];
        for (index, line) in contents.lines().enumerate() {
            let line_number = index + 1;
            let line = line.trim_end_matches('\r');
            let (line, http_only) = match line.strip_prefix(HTTP_ONLY_PREFIX) {
                Some(cookie) => (cookie, true),
                None if line.trim().is_empty() || line.starts_with('#') => continue,
                None => (line, false),
            };
            let fields = line.split('\t').collect::<Vec<_>>();
            let [
                domain,
                include_subdomains,
                path,
                secure,
                expires,
                name,
                value,
            ] = fields[..]
            else {
                return Err(CookieJarError::Fields { line: line_number });
            };
            let expires = expires
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|expires| expires.is_finite() && *expires >= 0.0)
                .ok_or(CookieJarError::Expiry { line: line_number })?;
            cookies.push(Cookie {
                domain: domain.to_string(),
                include_subdomains: include_subdomains.eq_ignore_ascii_case("TRUE"),
                path: path.to_string(),
                secure: secure.eq_ignore_ascii_case("TRUE"),
                http_only,
                expires: unix_expiry(expires),
                name: name.to_string(),
                value: value.to_string(),
            });
        }
        if cookies.is_empty() {
            return Err(CookieJarError::Empty);
        }
        Ok(Self { cookies })
    }

    /// A jar of `cookies` (it may be empty).
    #[must_use]
    pub const fn from_cookies(cookies: Vec<Cookie>) -> Self {
        Self { cookies }
    }

    /// The jar's cookies.
    #[must_use]
    pub fn cookies(&self) -> &[Cookie] {
        &self.cookies
    }

    /// The jar's cookies, to change ([`super::cookies`]).
    pub(super) const fn cookies_mut(&mut self) -> &mut Vec<Cookie> {
        &mut self.cookies
    }

    /// The value of the cookie `name` sent to `host` at `path` at Unix time
    /// `now` (the last one in the jar when several match).
    #[must_use]
    pub fn value(&self, name: &str, host: &str, path: &str, now: u64) -> Option<&str> {
        self.cookies
            .iter()
            .rev()
            .find(|cookie| cookie.name == name && cookie.matches(host, path, now))
            .map(|cookie| cookie.value.as_str())
    }

    /// The `Cookie` header for a request to `host` at `path` at Unix time
    /// `now`, or `None` when no cookie matches.
    #[must_use]
    pub fn cookie_header(&self, host: &str, path: &str, now: u64) -> Option<String> {
        let header = self
            .cookies
            .iter()
            .filter(|cookie| cookie.matches(host, path, now))
            .map(|cookie| format!("{}={}", cookie.name, cookie.value))
            .collect::<Vec<_>>()
            .join("; ");
        (!header.is_empty()).then_some(header)
    }

    /// The `Authorization` header signing a request from `origin` (such as
    /// `https://www.youtube.com`) to `host` at Unix time `now`, or `None`
    /// when the jar has no `SAPISID`-family cookie (it isn't signed in).
    #[must_use]
    pub fn sapisidhash(&self, origin: &str, host: &str, path: &str, now: u64) -> Option<String> {
        let value = |name| self.value(name, host, path, now);
        // The web client falls back to the 3P cookie when SAPISID is missing.
        let sapisid = value("SAPISID").or_else(|| value("__Secure-3PAPISID"));
        let parts = [
            ("SAPISIDHASH", sapisid),
            ("SAPISID1PHASH", value("__Secure-1PAPISID")),
            ("SAPISID3PHASH", value("__Secure-3PAPISID")),
        ]
        .into_iter()
        .filter_map(|(scheme, sid)| Some(sid_hash(scheme, sid?, origin, now)))
        .collect::<Vec<_>>();
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

impl CookieJar {
    /// Whether the jar signs `YouTube` requests in at Unix time `now`: it has a
    /// `SAPISID`-family cookie for `www.youtube.com`.
    #[must_use]
    pub fn is_signed_in(&self, now: u64) -> bool {
        self.sapisidhash(super::ORIGIN, Self::YOUTUBE_HOST, "/", now)
            .is_some()
    }
}

/// How `InnerTube` requests are signed in.
#[derive(Clone, PartialEq, Eq, Default)]
pub enum Credentials {
    /// Signed out: `visitorData` only
    #[default]
    Anonymous,
    /// A cookie jar: the `Cookie` header and a `SAPISIDHASH` signature
    Cookies(CookieJar),
    /// An OAuth access token: `Authorization: Bearer <token>`
    Bearer(String),
}

impl fmt::Debug for Credentials {
    /// Never prints a cookie value or the token.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Anonymous => f.write_str("Anonymous"),
            Self::Cookies(jar) => f.debug_tuple("Cookies").field(jar).finish(),
            Self::Bearer(_) => f.write_str("Bearer(<redacted>)"),
        }
    }
}

impl Credentials {
    /// Whether requests carry an account (cookies or a token).
    #[must_use]
    pub const fn is_signed_in(&self) -> bool {
        !matches!(self, Self::Anonymous)
    }

    /// Adds the headers that sign a request from `origin` to `host` at `path`
    /// at Unix time `now` in: `Cookie`, `Authorization` (`SAPISIDHASH` or
    /// `Bearer`), `X-Origin`, and `X-Goog-AuthUser`. Anonymous adds nothing.
    pub fn apply(
        &self,
        headers: &mut BTreeMap<String, String>,
        origin: &str,
        host: &str,
        path: &str,
        now: u64,
    ) {
        match self {
            Self::Anonymous => return,
            Self::Cookies(cookies) => {
                if let Some(cookie) = cookies.cookie_header(host, path, now) {
                    headers.insert("Cookie".to_string(), cookie);
                }
                if let Some(authorization) = cookies.sapisidhash(origin, host, path, now) {
                    headers.insert("Authorization".to_string(), authorization);
                }
            }
            Self::Bearer(token) => {
                headers.insert("Authorization".to_string(), format!("Bearer {token}"));
            }
        }
        headers.insert("X-Origin".to_string(), origin.to_string());
        headers.insert("X-Goog-AuthUser".to_string(), "0".to_string());
    }
}

/// Why credentials couldn't be had (a cookie file that can't be read, a
/// token that can't be refreshed). Never carries a secret.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct CredentialsError(pub String);

/// What a response said about the session its request was signed in with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionSignal {
    /// The response was signed in (`responseContext` says logged in).
    SignedIn,
    /// The response was signed out (`responseContext` says logged out, or
    /// HTTP 401).
    SignedOut,
    /// `YouTube` asked to sign in (`LOGIN_REQUIRED` playability) and the
    /// response doesn't say it was signed in.
    LoginRequired,
    /// Nothing either way (an error status, a response without the
    /// markers).
    Unknown,
}

/// What one response to a signed-in request told about its credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseReport {
    /// The changes its `Set-Cookie` headers make to the cookie jar it was
    /// sent with (none unless it was sent with cookies).
    pub cookie_changes: Vec<CookieChange>,
    /// What it said about the session.
    pub session: SessionSignal,
}

/// Gives the credentials for each request, so they can change (a refreshed
/// OAuth token, a new cookie jar) without rebuilding the client, and hears
/// what the responses said about them.
#[async_trait]
pub trait CredentialSource: Send + Sync {
    /// The credentials to sign the next request in with.
    ///
    /// # Errors
    ///
    /// * If the credentials can't be had
    async fn credentials(&self) -> Result<Credentials, CredentialsError>;

    /// Hears what a response to a request signed in with this source's
    /// credentials said: the cookies it rotated and whether it was signed
    /// in. Anonymous requests aren't reported. The default ignores it.
    async fn report(&self, report: ResponseReport) {
        let _ = report;
    }

    /// The client a bearer token's account requests worked through last,
    /// to try first (`WEB` when `None`). [`AccountClient::Tv`] also means
    /// the web client rejects the token, so other requests go out without
    /// it. The default remembers nothing.
    async fn account_client(&self) -> Option<AccountClient> {
        None
    }

    /// Hears that a bearer token's account request worked through `client`.
    /// The default ignores it.
    async fn account_client_works(&self, client: AccountClient) {
        let _ = client;
    }
}

/// A [`CredentialSource`] that always gives the same credentials.
#[derive(Debug, Clone, Default)]
pub struct StaticCredentials(pub Credentials);

#[async_trait]
impl CredentialSource for StaticCredentials {
    async fn credentials(&self) -> Result<Credentials, CredentialsError> {
        Ok(self.0.clone())
    }
}

impl fmt::Debug for CookieJar {
    /// Lists cookie names only, never values.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CookieJar")
            .field(
                "cookies",
                &self
                    .cookies
                    .iter()
                    .map(|cookie| cookie.name.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// One `<scheme> <time>_<sha1 hex>` part of the `Authorization` header.
#[must_use]
pub fn sid_hash(scheme: &str, sid: &str, origin: &str, now: u64) -> String {
    let digest = Sha1::digest(format!("{now} {sid} {origin}").as_bytes());
    format!("{scheme} {now}_{}", hex::encode(digest))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const NOW: u64 = 1_700_000_000;
    const ORIGIN: &str = "https://www.youtube.com";

    fn jar() -> CookieJar {
        CookieJar::parse(
            "# Netscape HTTP Cookie File\n\
             # This file is generated by yt-dlp.  Do not edit.\n\
             \n\
             .youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tSAPISIDvalue\n\
             .youtube.com\tTRUE\t/\tTRUE\t1900000000\t__Secure-1PAPISID\t1Pvalue\n\
             .youtube.com\tTRUE\t/\tTRUE\t1900000000\t__Secure-3PAPISID\t3Pvalue\n\
             #HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t1900000000.5\tSID\tsid\r\n\
             .youtube.com\tTRUE\t/\tFALSE\t0\tPREF\tf6=40000000\n\
             .youtube.com\tTRUE\t/\tTRUE\t1600000000\tEXPIRED\tgone\n\
             .google.com\tTRUE\t/\tTRUE\t1900000000\tNID\tother\n\
             music.youtube.com\tFALSE\t/\tTRUE\t1900000000\tMUSIC\tm\n",
        )
        .unwrap()
    }

    #[test]
    fn parses_a_netscape_jar_including_http_only_lines() {
        let jar = jar();
        let names = jar
            .cookies()
            .iter()
            .map(|cookie| cookie.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "SAPISID",
                "__Secure-1PAPISID",
                "__Secure-3PAPISID",
                "SID",
                "PREF",
                "EXPIRED",
                "NID",
                "MUSIC"
            ]
        );
        let sid = &jar.cookies()[3];
        assert_eq!(sid.domain, ".youtube.com");
        assert!(sid.include_subdomains && sid.secure);
        assert_eq!(sid.expires, 1_900_000_000);
        assert_eq!(sid.value, "sid");
    }

    #[test]
    fn chromium_expiries_yt_dlp_writes_as_they_are_become_unix_seconds() {
        // yt-dlp writes a Chromium cookie's `expires_utc` (microseconds
        // since 1601): 13414962561645748 is 2026-02-07 17:49:21 UTC
        let jar = CookieJar::parse(
            ".youtube.com\tTRUE\t/\tTRUE\t13414962561645748\tSAPISID\tx\n\
             .youtube.com\tTRUE\t/\tTRUE\t1770488961\tSID\ty\n",
        )
        .unwrap();
        assert_eq!(jar.cookies()[0].expires, 1_770_488_961);
        assert_eq!(jar.cookies()[1].expires, 1_770_488_961);
        assert!(jar.is_signed_in(1_770_488_960));
        assert!(!jar.is_signed_in(1_770_488_962));
    }

    #[test]
    fn the_cookie_header_has_the_hosts_unexpired_cookies() {
        let header = jar()
            .cookie_header(CookieJar::YOUTUBE_HOST, "/youtubei/v1/browse", NOW)
            .unwrap();
        assert_eq!(
            header,
            "SAPISID=SAPISIDvalue; __Secure-1PAPISID=1Pvalue; __Secure-3PAPISID=3Pvalue; \
             SID=sid; PREF=f6=40000000"
        );
        // Other hosts get their own cookies only.
        assert_eq!(
            jar().cookie_header("music.youtube.com", "/", NOW).unwrap(),
            "SAPISID=SAPISIDvalue; __Secure-1PAPISID=1Pvalue; __Secure-3PAPISID=3Pvalue; \
             SID=sid; PREF=f6=40000000; MUSIC=m"
        );
        assert_eq!(jar().cookie_header("example.com", "/", NOW), None);
        assert_eq!(jar().cookie_header("notyoutube.com", "/", NOW), None);
    }

    #[test]
    fn sapisidhash_signs_with_every_sid_cookie() {
        let header = jar()
            .sapisidhash(ORIGIN, CookieJar::YOUTUBE_HOST, "/", NOW)
            .unwrap();
        // sha1("1700000000 <sid> https://www.youtube.com"), as yt-dlp computes it.
        assert_eq!(
            header,
            "SAPISIDHASH 1700000000_0a4ca0ae5507d5981e6bb5ebe0f2ce2ab998ee51 \
             SAPISID1PHASH 1700000000_bcd2fe1f5b99f1ca5a408270a7786916a282049d \
             SAPISID3PHASH 1700000000_b9bd854205f990104dcf39c8ee673688ac189849"
        );
    }

    #[test]
    fn sapisidhash_falls_back_to_the_3p_cookie() {
        let jar =
            CookieJar::parse(".youtube.com\tTRUE\t/\tTRUE\t0\t__Secure-3PAPISID\t3Pvalue").unwrap();
        assert_eq!(
            jar.sapisidhash(ORIGIN, CookieJar::YOUTUBE_HOST, "/", NOW)
                .unwrap(),
            "SAPISIDHASH 1700000000_b9bd854205f990104dcf39c8ee673688ac189849 \
             SAPISID3PHASH 1700000000_b9bd854205f990104dcf39c8ee673688ac189849"
        );
    }

    #[test]
    fn a_jar_without_sid_cookies_or_with_expired_ones_doesnt_sign() {
        let jar = CookieJar::parse(
            ".youtube.com\tTRUE\t/\tFALSE\t0\tPREF\tx\n\
             .youtube.com\tTRUE\t/\tTRUE\t1600000000\tSAPISID\told",
        )
        .unwrap();
        assert_eq!(
            jar.sapisidhash(ORIGIN, CookieJar::YOUTUBE_HOST, "/", NOW),
            None
        );
        assert_eq!(
            jar.value("SAPISID", CookieJar::YOUTUBE_HOST, "/", 1_500_000_000),
            Some("old")
        );
    }

    #[test]
    fn malformed_jars_are_rejected_without_echoing_values() {
        assert_eq!(
            CookieJar::parse("# comment\n.youtube.com\tTRUE\t/\tsecret-value"),
            Err(CookieJarError::Fields { line: 2 })
        );
        let error =
            CookieJar::parse(".youtube.com\tTRUE\t/\tTRUE\tsoon\tSID\tsecret-value").unwrap_err();
        assert_eq!(error, CookieJarError::Expiry { line: 1 });
        assert!(!error.to_string().contains("secret"));
        assert_eq!(
            CookieJar::parse("# Netscape HTTP Cookie File\n\n"),
            Err(CookieJarError::Empty)
        );
    }

    #[test]
    fn debug_never_prints_values() {
        let debug = format!("{:?} {:?}", jar(), jar().cookies()[0]);
        assert!(debug.contains("SAPISID"));
        assert!(!debug.contains("SAPISIDvalue"));
        assert!(!debug.contains("1Pvalue"));
    }
}
