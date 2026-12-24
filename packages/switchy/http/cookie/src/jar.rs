//! The cookie store: the storage model (RFC 6265bis section 5.7) and the retrieval
//! model (section 5.8).

use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime},
};

use switchy_url::{HostRef, Url};

use crate::parse::{SameSite, SetCookie, parse_set_cookie};

/// The longest lifetime a cookie may have (section 5.5): 400 days.
pub const MAX_AGE_LIMIT: Duration = Duration::from_hours(400 * 24);

/// A stored cookie.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Cookie {
    /// The name (may be empty).
    pub name: String,
    /// The value.
    pub value: String,
    /// The canonical (lowercase ASCII) domain, or the host for host-only cookies.
    pub domain: String,
    /// The path.
    pub path: String,
    /// When the cookie expires; `None` for a session cookie (persistent-flag false).
    pub expires: Option<SystemTime>,
    /// When the cookie was first created (kept when it is replaced).
    pub created: SystemTime,
    /// When the cookie was last sent.
    pub last_access: SystemTime,
    /// Sent only to exactly `domain` (no `Domain` attribute).
    pub host_only: bool,
    /// Sent only over secure connections.
    pub secure: bool,
    /// Hidden from non-HTTP APIs.
    pub http_only: bool,
    /// `SameSite` enforcement.
    pub same_site: SameSite,
    /// Creation order, breaking ties between equal creation times.
    pub sequence: u64,
}

impl Cookie {
    /// Whether the cookie has expired at `now`.
    #[must_use]
    pub fn is_expired(&self, now: SystemTime) -> bool {
        self.expires.is_some_and(|expires| expires <= now)
    }

    /// Whether the cookie outlives the session.
    #[must_use]
    pub const fn is_persistent(&self) -> bool {
        self.expires.is_some()
    }
}

/// Where a cookie is set or read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Api {
    /// An HTTP request or response.
    Http,
    /// A "non-HTTP" API such as `document.cookie`, which cannot see or set `HttpOnly`
    /// cookies.
    NonHttp,
}

/// Who is setting or reading cookies, for `SameSite`, `HttpOnly` and similar checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Context {
    /// HTTP or a non-HTTP API.
    pub api: Api,
    /// The request is same-site with the site for cookies (section 5.2).
    pub same_site: bool,
    /// The request navigates a top-level traversable.
    pub top_level_navigation: bool,
    /// The request method is safe (`GET`, `HEAD`, `OPTIONS`, `TRACE`).
    pub safe_method: bool,
}

impl Context {
    /// A same-site, top-level HTTP request with a safe method: what a plain HTTP client
    /// with no notion of sites makes.
    pub const SAME_SITE_HTTP: Self = Self {
        api: Api::Http,
        same_site: true,
        top_level_navigation: true,
        safe_method: true,
    };

    /// A cross-site subresource request (an image or `fetch` from another site).
    pub const CROSS_SITE_SUBRESOURCE: Self = Self {
        api: Api::Http,
        same_site: false,
        top_level_navigation: false,
        safe_method: true,
    };
}

/// Why a cookie was not stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    /// The `Set-Cookie` field could not be parsed (control characters, too long).
    Unparsable,
    /// Both name and value are empty.
    Empty,
    /// The URL has no host, or the `Domain` attribute is not ASCII.
    InvalidDomain,
    /// The `Domain` attribute is a public suffix other than the host itself.
    PublicSuffix,
    /// The host does not domain-match the `Domain` attribute.
    DomainMismatch,
    /// A `Secure` cookie from an insecure URL.
    SecureFromInsecure,
    /// An `HttpOnly` cookie from a non-HTTP API, or one replacing an `HttpOnly` cookie.
    HttpOnly,
    /// A non-secure cookie from an insecure URL would shadow a secure cookie.
    ShadowsSecure,
    /// A `SameSite` cookie from a cross-site request that is not a top-level
    /// navigation.
    CrossSite,
    /// `SameSite=None` without `Secure`.
    SameSiteNoneInsecure,
    /// A `__Secure-` or `__Host-` prefix whose requirements are not met.
    Prefix,
}

/// Limits and policies for a [`CookieJar`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JarConfig {
    /// The most cookies per domain before the excess are removed.
    pub max_per_domain: usize,
    /// The most cookies in the jar before the excess are removed.
    pub max_total: usize,
    /// The longest lifetime (at most [`MAX_AGE_LIMIT`]).
    pub max_age: Duration,
    /// Reject `Domain` attributes that are public suffixes (feature `psl`; without it
    /// only single-label domains are treated as public suffixes).
    pub reject_public_suffixes: bool,
}

impl Default for JarConfig {
    /// Browser-like limits: 180 cookies per domain, 3000 in all, 400 days.
    fn default() -> Self {
        Self {
            max_per_domain: 180,
            max_total: 3000,
            max_age: MAX_AGE_LIMIT,
            reject_public_suffixes: true,
        }
    }
}

/// The key that makes a cookie unique: name, domain, host-only flag and path.
type Key = (String, String, bool, String);

/// A cookie store. Every operation takes the current time, so the jar can run on any
/// clock (the `time` feature adds `*_now` helpers reading `switchy_time`, which follows
/// the simulator).
#[derive(Debug, Clone, Default)]
pub struct CookieJar {
    cookies: BTreeMap<Key, Cookie>,
    config: JarConfig,
    sequence: u64,
}

/// Whether `url` is a secure connection: `https` or `wss`, or a loopback host.
#[must_use]
pub fn is_secure(url: &Url) -> bool {
    matches!(url.scheme(), "https" | "wss")
        || match url.host() {
            Some(HostRef::Domain(domain)) => {
                domain == "localhost" || domain.ends_with(".localhost")
            }
            Some(HostRef::Ipv4(address)) => address >> 24 == 127,
            Some(HostRef::Ipv6(address)) => address == [0, 0, 0, 0, 0, 0, 0, 1],
            _ => false,
        }
}

/// The canonical host of `url` and whether it is a domain (not an IP address).
fn canonical_host(url: &Url) -> Option<(String, bool)> {
    match url.host()? {
        HostRef::Domain(domain) => Some((domain.to_owned(), true)),
        HostRef::Ipv4(_) | HostRef::Ipv6(_) => Some((url.hostname().to_owned(), false)),
        HostRef::Opaque(_) | HostRef::Empty => None,
    }
}

/// Whether `host` domain-matches `domain` (section 5.1.3).
#[must_use]
pub fn domain_match(host: &str, domain: &str, host_is_name: bool) -> bool {
    host == domain
        || (host_is_name
            && host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.')))
}

/// Whether `request_path` path-matches `cookie_path` (section 5.1.4).
#[must_use]
pub fn path_match(request_path: &str, cookie_path: &str) -> bool {
    request_path == cookie_path
        || request_path
            .strip_prefix(cookie_path)
            .is_some_and(|rest| cookie_path.ends_with('/') || rest.starts_with('/'))
}

/// The default path of a request URL (section 5.1.4).
#[must_use]
pub fn default_path(url: &Url) -> String {
    let path = url.path();
    if !path.starts_with('/') || path.matches('/').count() <= 1 {
        return "/".to_owned();
    }
    path[..path.rfind('/').unwrap_or(0)].to_owned()
}

fn is_public_suffix(domain: &str) -> bool {
    #[cfg(feature = "psl")]
    {
        crate::psl::is_public_suffix(domain)
    }
    #[cfg(not(feature = "psl"))]
    {
        !domain.contains('.')
    }
}

const fn has_ctl(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], 0x00..=0x08 | 0x0A..=0x1F | 0x7F) {
            return true;
        }
        i += 1;
    }
    false
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

impl CookieJar {
    /// An empty jar with the default limits.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty jar with these limits.
    #[must_use]
    pub fn with_config(config: JarConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    /// The number of cookies stored (including any not yet evicted as expired).
    #[must_use]
    pub const fn len(&self) -> usize {
        self.cookies.len()
    }

    /// Whether the jar is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }

    /// Every stored cookie.
    pub fn iter(&self) -> impl Iterator<Item = &Cookie> {
        self.cookies.values()
    }

    /// Apply a `Set-Cookie` field received from `url` (sections 5.6 and 5.7).
    ///
    /// # Errors
    ///
    /// * A [`Rejection`] saying why the cookie was ignored
    pub fn set(
        &mut self,
        url: &Url,
        field: &str,
        context: Context,
        now: SystemTime,
    ) -> Result<(), Rejection> {
        let parsed = parse_set_cookie(field).ok_or(Rejection::Unparsable)?;
        self.store(url, parsed, context, now)
    }

    /// Apply every `Set-Cookie` field of a response; rejected cookies are skipped.
    pub fn set_all<'a>(
        &mut self,
        url: &Url,
        fields: impl IntoIterator<Item = &'a str>,
        context: Context,
        now: SystemTime,
    ) {
        for field in fields {
            let _ = self.set(url, field, context, now);
        }
    }

    /// Store a parsed cookie received from `url` (section 5.7).
    ///
    /// # Errors
    ///
    /// * A [`Rejection`] saying why the cookie was ignored
    #[allow(clippy::too_many_lines)]
    pub fn store(
        &mut self,
        url: &Url,
        parsed: SetCookie,
        context: Context,
        now: SystemTime,
    ) -> Result<(), Rejection> {
        // Steps 2-4.
        if parsed.name.is_empty() && parsed.value.is_empty() {
            return Err(Rejection::Empty);
        }
        if has_ctl(&parsed.name) || has_ctl(&parsed.value) {
            return Err(Rejection::Unparsable);
        }
        if parsed.name.len() + parsed.value.len() > 4096 {
            return Err(Rejection::Unparsable);
        }
        // Step 6: expiry, Max-Age over Expires, capped at the age limit.
        let limit = self.config.max_age.min(MAX_AGE_LIMIT);
        let cap = now + limit;
        let expires = if let Some(seconds) = parsed.max_age {
            Some(if seconds <= 0 {
                SystemTime::UNIX_EPOCH
            } else {
                now.checked_add(Duration::from_secs(seconds.unsigned_abs()))
                    .map_or(cap, |time| time.min(cap))
            })
        } else {
            parsed.expires.map(|time| time.min(cap))
        };
        // Steps 7-10: the domain.
        let (host, host_is_name) = canonical_host(url).ok_or(Rejection::InvalidDomain)?;
        let mut domain_attribute = parsed.domain.clone().unwrap_or_default();
        if !domain_attribute.is_ascii() {
            return Err(Rejection::InvalidDomain);
        }
        if self.config.reject_public_suffixes
            && !domain_attribute.is_empty()
            && host_is_name
            && is_public_suffix(&domain_attribute)
        {
            if domain_attribute == host {
                domain_attribute.clear();
            } else {
                return Err(Rejection::PublicSuffix);
            }
        }
        let (domain, host_only) = if domain_attribute.is_empty() {
            (host, true)
        } else {
            if !domain_match(&host, &domain_attribute, host_is_name) {
                return Err(Rejection::DomainMismatch);
            }
            (domain_attribute, false)
        };
        // Step 11.
        let path = parsed.path.clone().unwrap_or_else(|| default_path(url));
        // Steps 12-15.
        let secure_url = is_secure(url);
        if parsed.secure && !secure_url {
            return Err(Rejection::SecureFromInsecure);
        }
        if parsed.http_only && context.api == Api::NonHttp {
            return Err(Rejection::HttpOnly);
        }
        // Step 16: an insecure cookie may not shadow a secure one.
        if !parsed.secure && !secure_url {
            let shadows = self.cookies.values().any(|existing| {
                existing.name == parsed.name
                    && existing.secure
                    && (domain_match(&existing.domain, &domain, true)
                        || domain_match(&domain, &existing.domain, true))
                    && path_match(&path, &existing.path)
                    && !existing.is_expired(now)
            });
            if shadows {
                return Err(Rejection::ShadowsSecure);
            }
        }
        // Steps 17-19: SameSite.
        let same_site = match parsed.same_site {
            Some(flag @ (SameSite::Strict | SameSite::Lax | SameSite::None)) => flag,
            _ => SameSite::Default,
        };
        if same_site != SameSite::None
            && !context.same_site
            && (context.api == Api::NonHttp || !context.top_level_navigation)
        {
            return Err(Rejection::CrossSite);
        }
        if same_site == SameSite::None && !parsed.secure {
            return Err(Rejection::SameSiteNoneInsecure);
        }
        // Steps 20-22: prefixes.
        if starts_with_ignore_case(&parsed.name, "__Secure-") && !parsed.secure {
            return Err(Rejection::Prefix);
        }
        if starts_with_ignore_case(&parsed.name, "__Host-")
            && !(parsed.secure && host_only && parsed.path_attribute && path == "/")
        {
            return Err(Rejection::Prefix);
        }
        if parsed.name.is_empty()
            && (starts_with_ignore_case(&parsed.value, "__Secure-")
                || starts_with_ignore_case(&parsed.value, "__Host-"))
        {
            return Err(Rejection::Prefix);
        }
        // Step 23: replace an existing cookie, keeping its creation time.
        let key: Key = (parsed.name.clone(), domain.clone(), host_only, path.clone());
        let (created, sequence) = if let Some(old) = self.cookies.get(&key) {
            if context.api == Api::NonHttp && old.http_only {
                return Err(Rejection::HttpOnly);
            }
            (old.created, old.sequence)
        } else {
            self.sequence += 1;
            (now, self.sequence - 1)
        };
        let cookie = Cookie {
            name: parsed.name,
            value: parsed.value,
            domain,
            path,
            expires,
            created,
            last_access: now,
            host_only,
            secure: parsed.secure,
            http_only: parsed.http_only,
            same_site,
            sequence,
        };
        // An already-expired cookie deletes the old one and is not stored.
        if cookie.is_expired(now) {
            self.cookies.remove(&key);
        } else {
            self.cookies.insert(key, cookie);
        }
        self.evict(now);
        Ok(())
    }

    /// Remove expired cookies and the excess over the configured limits (section 5.7).
    pub fn evict(&mut self, now: SystemTime) {
        self.cookies.retain(|_, cookie| !cookie.is_expired(now));
        let mut per_domain: BTreeMap<&str, usize> = BTreeMap::new();
        for cookie in self.cookies.values() {
            *per_domain.entry(cookie.domain.as_str()).or_default() += 1;
        }
        let crowded: Vec<String> = per_domain
            .into_iter()
            .filter(|(_, count)| *count > self.config.max_per_domain)
            .map(|(domain, _)| domain.to_owned())
            .collect();
        for domain in crowded {
            let mut victims: Vec<(bool, SystemTime, u64, Key)> = self
                .cookies
                .iter()
                .filter(|(_, c)| c.domain == domain)
                .map(|(key, c)| (c.secure, c.last_access, c.sequence, key.clone()))
                .collect();
            // Insecure cookies first, then least recently used.
            victims.sort();
            let excess = victims.len() - self.config.max_per_domain;
            for (_, _, _, key) in victims.into_iter().take(excess) {
                self.cookies.remove(&key);
            }
        }
        if self.cookies.len() > self.config.max_total {
            let mut victims: Vec<(SystemTime, u64, Key)> = self
                .cookies
                .iter()
                .map(|(key, c)| (c.last_access, c.sequence, key.clone()))
                .collect();
            victims.sort();
            let excess = victims.len() - self.config.max_total;
            for (_, _, key) in victims.into_iter().take(excess) {
                self.cookies.remove(&key);
            }
        }
    }

    /// The cookies to send to `url`, in the recommended order: longer paths first, then
    /// earlier creation (section 5.8.3). Their last-access time is updated.
    pub fn matching(&mut self, url: &Url, context: Context, now: SystemTime) -> Vec<&Cookie> {
        self.cookies.retain(|_, cookie| !cookie.is_expired(now));
        let Some((host, host_is_name)) = canonical_host(url) else {
            return Vec::new();
        };
        let secure = is_secure(url);
        let path = if url.path().starts_with('/') {
            url.path().to_owned()
        } else {
            "/".to_owned()
        };
        let mut keys: Vec<(usize, SystemTime, u64, Key)> = self
            .cookies
            .iter()
            .filter(|(_, cookie)| {
                let domain_ok = if cookie.host_only {
                    host == cookie.domain
                } else {
                    domain_match(&host, &cookie.domain, host_is_name)
                        && !(self.config.reject_public_suffixes
                            && host_is_name
                            && host != cookie.domain
                            && is_public_suffix(&cookie.domain))
                };
                let same_site_ok = cookie.same_site == SameSite::None
                    || context.same_site
                    || (context.api == Api::Http
                        && matches!(cookie.same_site, SameSite::Lax | SameSite::Default)
                        && context.safe_method
                        && context.top_level_navigation);
                domain_ok
                    && path_match(&path, &cookie.path)
                    && (!cookie.secure || secure)
                    && (!cookie.http_only || context.api == Api::Http)
                    && same_site_ok
            })
            .map(|(key, cookie)| {
                (
                    usize::MAX - cookie.path.len(),
                    cookie.created,
                    cookie.sequence,
                    key.clone(),
                )
            })
            .collect();
        keys.sort();
        for (_, _, _, key) in &keys {
            if let Some(cookie) = self.cookies.get_mut(key) {
                cookie.last_access = now;
            }
        }
        keys.iter()
            .filter_map(|(_, _, _, key)| self.cookies.get(key))
            .collect()
    }

    /// The `Cookie` header value for a request to `url`, or `None` if no cookie
    /// applies (section 5.8.3 step 4).
    pub fn header(&mut self, url: &Url, context: Context, now: SystemTime) -> Option<String> {
        let cookies = self.matching(url, context, now);
        if cookies.is_empty() {
            return None;
        }
        let mut out = String::new();
        for (index, cookie) in cookies.iter().enumerate() {
            if index > 0 {
                out.push_str("; ");
            }
            if !cookie.name.is_empty() {
                out.push_str(&cookie.name);
                out.push('=');
            }
            out.push_str(&cookie.value);
        }
        Some(out)
    }

    /// Remove one cookie by its identity.
    pub fn remove(
        &mut self,
        name: &str,
        domain: &str,
        host_only: bool,
        path: &str,
    ) -> Option<Cookie> {
        self.cookies.remove(&(
            name.to_owned(),
            domain.to_owned(),
            host_only,
            path.to_owned(),
        ))
    }

    /// Remove every cookie.
    pub fn clear(&mut self) {
        self.cookies.clear();
    }

    /// End the session: remove every session (non-persistent) cookie.
    pub fn end_session(&mut self) {
        self.cookies.retain(|_, cookie| cookie.is_persistent());
    }

    /// The persistent, unexpired cookies, for saving.
    #[must_use]
    pub fn persistent(&self, now: SystemTime) -> Vec<Cookie> {
        self.cookies
            .values()
            .filter(|cookie| cookie.is_persistent() && !cookie.is_expired(now))
            .cloned()
            .collect()
    }

    /// Load saved cookies (for example from [`CookieJar::persistent`]), dropping expired
    /// ones and enforcing the limits.
    pub fn load(&mut self, cookies: impl IntoIterator<Item = Cookie>, now: SystemTime) {
        for cookie in cookies {
            self.sequence = self.sequence.max(cookie.sequence + 1);
            let key = (
                cookie.name.clone(),
                cookie.domain.clone(),
                cookie.host_only,
                cookie.path.clone(),
            );
            self.cookies.insert(key, cookie);
        }
        self.evict(now);
    }
}

#[cfg(feature = "time")]
impl CookieJar {
    /// [`CookieJar::set`] at `switchy_time::now()`.
    ///
    /// # Errors
    ///
    /// * As [`CookieJar::set`]
    pub fn set_now(&mut self, url: &Url, field: &str, context: Context) -> Result<(), Rejection> {
        self.set(url, field, context, switchy_time::now())
    }

    /// [`CookieJar::header`] at `switchy_time::now()`.
    pub fn header_now(&mut self, url: &Url, context: Context) -> Option<String> {
        self.header(url, context, switchy_time::now())
    }
}
