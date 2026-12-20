//! Storing, freshness, age, reuse and validation (RFC 9111 sections 3 and 4).

use std::time::{Duration, SystemTime};

use switchy_http_wire::Headers;

use crate::directives::{CacheControl, parse_http_date};

/// Statuses that are heuristically cacheable (RFC 9110 section 15.1).
const HEURISTIC_STATUSES: [u16; 12] = [200, 203, 204, 206, 300, 301, 308, 404, 405, 410, 414, 501];

/// Statuses this cache understands well enough to store.
const UNDERSTOOD_STATUSES: [u16; 17] = [
    200, 203, 204, 300, 301, 302, 303, 307, 308, 404, 405, 410, 414, 451, 500, 501, 503,
];

/// Fields never stored or updated from a validation response (sections 3.1 and 3.2):
/// hop-by-hop fields and the length of the original body.
const NOT_UPDATED: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "transfer-encoding",
    "upgrade",
    "content-length",
    "content-encoding",
    "content-range",
];

/// How the cache behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// A shared cache (proxy) rather than a private one (browser). Shared caches honour
    /// `s-maxage`, refuse `private`, and are careful with `Authorization`.
    pub shared: bool,
    /// The fraction of the time since `Last-Modified` used as heuristic freshness, in
    /// percent (section 4.2.2 suggests 10).
    pub heuristic_percent: u32,
    /// The longest heuristic freshness.
    pub max_heuristic: Duration,
}

impl Default for Policy {
    /// A private (browser) cache: 10% heuristics capped at one week.
    fn default() -> Self {
        Self {
            shared: false,
            heuristic_percent: 10,
            max_heuristic: Duration::from_hours(7 * 24),
        }
    }
}

/// A request as the cache sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The method.
    pub method: String,
    /// The target URI, absolute, without a fragment (the primary cache key).
    pub url: String,
    /// The header fields.
    pub headers: Headers,
}

/// A response head as the cache sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The status code.
    pub status: u16,
    /// The header fields.
    pub headers: Headers,
}

/// A stored response with what the age calculation needs.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_field_names)]
pub struct Entry {
    /// The request URI (primary key).
    pub url: String,
    /// The status.
    pub status: u16,
    /// The stored header fields.
    pub headers: Headers,
    /// The body.
    pub body: Vec<u8>,
    /// The request fields named by `Vary`, as `(name, normalized value)`; `None` when
    /// the field was absent. `Vary: *` is stored as a single `("*", None)`.
    pub vary: Vec<(String, Option<String>)>,
    /// When the request that produced the response was sent.
    pub request_time: SystemTime,
    /// When the response was received.
    pub response_time: SystemTime,
}

/// Whether a response may be stored (section 3).
#[must_use]
pub fn is_storable(policy: &Policy, request: &Request, response: &Response) -> bool {
    if !matches!(request.method.as_str(), "GET" | "HEAD") {
        return false;
    }
    if !UNDERSTOOD_STATUSES.contains(&response.status) {
        return false;
    }
    let req = CacheControl::from_headers(&request.headers);
    let res = CacheControl::from_headers(&response.headers);
    if req.no_store || res.no_store {
        return false;
    }
    if policy.shared && res.private {
        return false;
    }
    if policy.shared
        && request.headers.contains("authorization")
        && !(res.must_revalidate || res.public || res.s_maxage.is_some())
    {
        return false;
    }
    if response
        .headers
        .get_all("vary")
        .any(|v| v.split(|&b| b == b',').any(|t| t.trim_ascii() == b"*"))
    {
        // Never matches; storing it is pointless.
        return false;
    }
    res.public
        || (!policy.shared && res.private)
        || response.headers.contains("expires")
        || res.max_age.is_some()
        || (policy.shared && res.s_maxage.is_some())
        || HEURISTIC_STATUSES.contains(&response.status)
}

fn header_time(headers: &Headers, name: &str) -> Option<SystemTime> {
    headers.get(name).and_then(parse_http_date)
}

const fn secs(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn since(later: SystemTime, earlier: SystemTime) -> Duration {
    later.duration_since(earlier).unwrap_or_default()
}

impl Entry {
    /// The freshness lifetime (section 4.2.1), or the heuristic one (section 4.2.2).
    #[must_use]
    pub fn freshness_lifetime(&self, policy: &Policy) -> Duration {
        let cc = CacheControl::from_headers(&self.headers);
        if policy.shared
            && let Some(s_maxage) = cc.s_maxage
        {
            return secs(s_maxage);
        }
        if let Some(max_age) = cc.max_age {
            return secs(max_age);
        }
        if self.headers.contains("expires") {
            // An invalid Expires means already expired (section 5.3).
            let Some(expires) = header_time(&self.headers, "expires") else {
                return Duration::ZERO;
            };
            let date = header_time(&self.headers, "date").unwrap_or(self.response_time);
            return since(expires, date);
        }
        if (HEURISTIC_STATUSES.contains(&self.status) || cc.public)
            && let Some(modified) = header_time(&self.headers, "last-modified")
        {
            let date = header_time(&self.headers, "date").unwrap_or(self.response_time);
            let heuristic = since(date, modified) * policy.heuristic_percent / 100;
            return heuristic.min(policy.max_heuristic);
        }
        Duration::ZERO
    }

    /// The current age at `now` (section 4.2.3).
    #[must_use]
    pub fn current_age(&self, now: SystemTime) -> Duration {
        let age_value = self
            .headers
            .get("age")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(Duration::ZERO, secs);
        let date = header_time(&self.headers, "date").unwrap_or(self.response_time);
        let apparent_age = since(self.response_time, date);
        let response_delay = since(self.response_time, self.request_time);
        let corrected_age_value = age_value + response_delay;
        let corrected_initial_age = apparent_age.max(corrected_age_value);
        corrected_initial_age + since(now, self.response_time)
    }

    /// Whether the entry is fresh at `now`.
    #[must_use]
    pub fn is_fresh(&self, policy: &Policy, now: SystemTime) -> bool {
        self.freshness_lifetime(policy) > self.current_age(now)
    }

    /// Whether the selecting request fields recorded for `Vary` match `request`
    /// (section 4.1).
    #[must_use]
    pub fn matches(&self, request: &Request) -> bool {
        self.vary.iter().all(|(name, value)| {
            name != "*" && normalized(&request.headers, name).as_ref() == value.as_ref()
        })
    }

    /// The strong or weak entity tag, if any.
    #[must_use]
    pub fn etag(&self) -> Option<&str> {
        self.headers.get("etag")
    }
}

/// A field's combined value with whitespace around list members removed, or `None`
/// if absent (for `Vary` matching).
fn normalized(headers: &Headers, name: &str) -> Option<String> {
    let values: Vec<String> = headers
        .get_all(name)
        .map(|v| {
            String::from_utf8_lossy(v)
                .split(',')
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect();
    (!values.is_empty()).then(|| values.join(","))
}

/// The selecting fields of `request` for the response's `Vary`.
#[must_use]
pub fn vary_key(request: &Request, response: &Response) -> Vec<(String, Option<String>)> {
    let mut key = Vec::new();
    for value in response.headers.get_all("vary") {
        for name in String::from_utf8_lossy(value).split(',') {
            let name = name.trim().to_ascii_lowercase();
            if name.is_empty() || key.iter().any(|(n, _)| *n == name) {
                continue;
            }
            if name == "*" {
                return vec![("*".to_owned(), None)];
            }
            let value = normalized(&request.headers, &name);
            key.push((name, value));
        }
    }
    key
}

/// What to do with a stored entry for a request (section 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Use the stored response as is.
    Fresh,
    /// Use the stored response now, and revalidate it in the background with these
    /// conditional fields (`stale-while-revalidate`, RFC 5861).
    StaleWhileRevalidate(Headers),
    /// Send the request with these conditional fields added; a 304 freshens the
    /// entry (see [`freshen`]).
    Revalidate(Headers),
    /// The entry cannot be used or validated; send the request unconditionally.
    Unusable,
}

/// The conditional request fields for validating `entry` (section 4.3.1).
#[must_use]
pub fn conditional_headers(entry: &Entry) -> Headers {
    let mut headers = Headers::new();
    if let Some(etag) = entry.etag() {
        let _ = headers.append("If-None-Match", etag);
    }
    if let Some(modified) = entry.headers.get("last-modified") {
        let _ = headers.append("If-Modified-Since", modified);
    }
    headers
}

/// Decide how `entry` may serve `request` at `now` (sections 4, 4.2.4, 4.3 and 5.2).
#[must_use]
pub fn evaluate(policy: &Policy, request: &Request, entry: &Entry, now: SystemTime) -> Decision {
    if !entry.matches(request) {
        return Decision::Unusable;
    }
    let req = CacheControl::from_headers(&request.headers);
    let res = CacheControl::from_headers(&entry.headers);
    let validators = conditional_headers(entry);
    let revalidate = || {
        if validators.is_empty() {
            Decision::Unusable
        } else {
            Decision::Revalidate(validators.clone())
        }
    };
    if req.no_cache || res.no_cache {
        return revalidate();
    }
    let lifetime = entry.freshness_lifetime(policy);
    let age = entry.current_age(now);
    if let Some(max_age) = req.max_age
        && age > secs(max_age)
    {
        return revalidate();
    }
    let min_fresh = req.min_fresh.map_or(Duration::ZERO, secs);
    if lifetime > age + min_fresh {
        return Decision::Fresh;
    }
    let staleness = (age + min_fresh).saturating_sub(lifetime);
    let no_stale =
        res.must_revalidate || (policy.shared && (res.proxy_revalidate || res.s_maxage.is_some()));
    if !no_stale {
        // The client accepts stale responses.
        if let Some(max_stale) = req.max_stale
            && max_stale.is_none_or(|limit| staleness <= secs(limit))
        {
            return Decision::Fresh;
        }
        if let Some(window) = res.stale_while_revalidate
            && staleness <= secs(window)
            && !validators.is_empty()
        {
            return Decision::StaleWhileRevalidate(validators);
        }
    }
    revalidate()
}

/// Whether `entry` may be served after an error reaching the origin (a 5xx or no
/// response), under `stale-if-error` (RFC 5861).
#[must_use]
pub fn usable_on_error(policy: &Policy, entry: &Entry, now: SystemTime) -> bool {
    let res = CacheControl::from_headers(&entry.headers);
    if res.must_revalidate || res.no_cache {
        return false;
    }
    let Some(window) = res.stale_if_error else {
        return entry.is_fresh(policy, now);
    };
    let staleness = entry
        .current_age(now)
        .saturating_sub(entry.freshness_lifetime(policy));
    staleness <= secs(window)
}

/// Whether a 304 response validates `entry` (section 4.3.4): matching strong or weak
/// entity tags, or no tags and a matching `Last-Modified`, or neither validator.
#[must_use]
pub fn validates(entry: &Entry, not_modified: &Response) -> bool {
    match (not_modified.headers.get("etag"), entry.etag()) {
        (Some(new), Some(old)) => new.trim_start_matches("W/") == old.trim_start_matches("W/"),
        (Some(_), None) => false,
        (None, _) => not_modified
            .headers
            .get("last-modified")
            .is_none_or(|new| entry.headers.get("last-modified") == Some(new)),
    }
}

/// Freshen `entry` with a 304 response (sections 3.2 and 4.3.4).
///
/// The 304 was received at `response_time` for a request sent at `request_time`. Its
/// fields replace the stored
/// ones, except the length and coding fields of the stored body.
pub fn freshen(
    entry: &mut Entry,
    not_modified: &Response,
    request_time: SystemTime,
    response_time: SystemTime,
) {
    let mut headers = entry.headers.clone();
    let mut replaced: Vec<String> = Vec::new();
    for (name, _) in not_modified.headers.iter() {
        let lower = name.to_ascii_lowercase();
        if NOT_UPDATED.contains(&lower.as_str()) || replaced.contains(&lower) {
            continue;
        }
        headers.remove(&lower);
        for value in not_modified.headers.get_all(&lower) {
            let _ = headers.append(&lower, value);
        }
        replaced.push(lower);
    }
    entry.headers = headers;
    entry.request_time = request_time;
    entry.response_time = response_time;
}

/// The URLs a response to an unsafe request invalidates (section 4.4).
///
/// They are the target, and
/// `Location` / `Content-Location` when they are the same origin. `resolve` turns a
/// field value into an absolute URL (or `None`); `same_origin` compares two URLs.
pub fn invalidated(
    request: &Request,
    response: &Response,
    resolve: impl Fn(&str) -> Option<String>,
    same_origin: impl Fn(&str, &str) -> bool,
) -> Vec<String> {
    if matches!(
        request.method.as_str(),
        "GET" | "HEAD" | "OPTIONS" | "TRACE"
    ) || !(200..400).contains(&response.status)
    {
        return Vec::new();
    }
    let mut urls = vec![request.url.clone()];
    for name in ["location", "content-location"] {
        if let Some(target) = response.headers.get(name).and_then(&resolve)
            && same_origin(&target, &request.url)
            && !urls.contains(&target)
        {
            urls.push(target);
        }
    }
    urls
}
