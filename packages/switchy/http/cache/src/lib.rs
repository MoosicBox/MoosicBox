//! An HTTP cache (RFC 9111) as a sans-IO policy module.
//!
//! * [`directives`]: `Cache-Control` and `Pragma` parsing, HTTP dates.
//! * [`policy`]: whether a response may be stored (section 3), freshness lifetimes
//!   with heuristics (4.2.1-4.2.2), age (4.2.3), `Vary` (4.1), reuse decisions with
//!   request directives, `stale-while-revalidate` and `stale-if-error` (4.2.4, RFC
//!   5861), conditional requests and freshening from a 304 (4.3), and invalidation by
//!   unsafe methods (4.4).
//! * [`storage`]: the [`Storage`] trait and an in-memory LRU [`MemoryStorage`].
//! * `disk` (with the `disk` feature): a [`Storage`] of files with the recently used
//!   entries in memory, for what should last from one run to the next.
//! * [`HttpCache`] ties them together for a client: look up, store, revalidate,
//!   invalidate.
//!
//! Nothing here reads a clock, and only `disk` performs I/O: callers pass the request and response
//! times, so the cache behaves the same under the simulator.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub mod directives;
#[cfg(feature = "disk")]
pub mod disk;
pub mod policy;
pub mod storage;

use std::time::SystemTime;

pub use directives::{CacheControl, format_http_date, parse_http_date};
#[cfg(feature = "disk")]
pub use disk::{DiskConfig, DiskStorage};
pub use policy::{Decision, Entry, Policy, Request, Response};
pub use storage::{MemoryStorage, Storage};
use switchy_http_wire::Headers;

/// The result of looking a request up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// Serve this entry.
    Fresh(Entry),
    /// Serve this entry and revalidate it in the background with these fields.
    StaleWhileRevalidate(Entry, Headers),
    /// Send the request with these conditional fields; on a 304 call
    /// [`HttpCache::revalidated`] with the entry.
    Revalidate(Entry, Headers),
    /// Nothing usable is stored. With `only_if_cached` the request asked not to go to
    /// the network: answer it with 504 (Gateway Timeout).
    Miss {
        /// The request carried `Cache-Control: only-if-cached`.
        only_if_cached: bool,
    },
}

/// A cache over some [`Storage`].
#[derive(Debug, Clone)]
pub struct HttpCache<S> {
    storage: S,
    policy: Policy,
}

impl<S: Storage> HttpCache<S> {
    /// A cache with `policy` over `storage`.
    #[must_use]
    pub const fn new(storage: S, policy: Policy) -> Self {
        Self { storage, policy }
    }

    /// The storage.
    pub const fn storage(&mut self) -> &mut S {
        &mut self.storage
    }

    /// The policy.
    #[must_use]
    pub const fn policy(&self) -> &Policy {
        &self.policy
    }

    /// Look `request` up at `now`.
    pub fn lookup(&mut self, request: &Request, now: SystemTime) -> Lookup {
        let only_if_cached = CacheControl::from_headers(&request.headers).only_if_cached;
        if !matches!(request.method.as_str(), "GET" | "HEAD") {
            return Lookup::Miss { only_if_cached };
        }
        // The most recent matching variant (section 4.1).
        let Some(entry) = self
            .storage
            .get(&request.url)
            .into_iter()
            .filter(|entry| entry.matches(request))
            .max_by_key(|entry| {
                entry
                    .headers
                    .get("date")
                    .and_then(parse_http_date)
                    .unwrap_or(entry.response_time)
            })
        else {
            return Lookup::Miss { only_if_cached };
        };
        match policy::evaluate(&self.policy, request, &entry, now) {
            Decision::Fresh => Lookup::Fresh(entry),
            Decision::StaleWhileRevalidate(fields) => Lookup::StaleWhileRevalidate(entry, fields),
            // only-if-cached may not go to the network: a stale entry is still better
            // than a 504 only if the request accepts staleness, which `evaluate`
            // already reported as fresh.
            Decision::Revalidate(_) | Decision::Unusable if only_if_cached => {
                Lookup::Miss { only_if_cached }
            }
            Decision::Revalidate(fields) => Lookup::Revalidate(entry, fields),
            Decision::Unusable => Lookup::Miss { only_if_cached },
        }
    }

    /// Store a complete response if it may be stored. Returns whether it was.
    pub fn store(
        &mut self,
        request: &Request,
        response: &Response,
        body: Vec<u8>,
        request_time: SystemTime,
        response_time: SystemTime,
    ) -> bool {
        if request.method != "GET" || !policy::is_storable(&self.policy, request, response) {
            return false;
        }
        let mut headers = response.headers.clone();
        for name in [
            "connection",
            "keep-alive",
            "proxy-connection",
            "te",
            "transfer-encoding",
            "upgrade",
        ] {
            headers.remove(name);
        }
        self.storage.put(Entry {
            url: request.url.clone(),
            status: response.status,
            headers,
            body,
            vary: policy::vary_key(request, response),
            request_time,
            response_time,
        });
        true
    }

    /// A 304 answered the conditional request for `entry`: freshen and store it, and
    /// return the response to serve. If the 304 does not validate the entry, it is
    /// removed and `None` returned (send the request again unconditionally).
    pub fn revalidated(
        &mut self,
        request: &Request,
        mut entry: Entry,
        not_modified: &Response,
        request_time: SystemTime,
        response_time: SystemTime,
    ) -> Option<Entry> {
        if !policy::validates(&entry, not_modified) {
            self.storage.remove(&request.url);
            return None;
        }
        policy::freshen(&mut entry, not_modified, request_time, response_time);
        let as_response = Response {
            status: entry.status,
            headers: entry.headers.clone(),
        };
        if policy::is_storable(&self.policy, request, &as_response) {
            self.storage.put(entry.clone());
        } else {
            self.storage.remove(&request.url);
        }
        Some(entry)
    }

    /// Apply a response to an unsafe request (section 4.4): drop the target and any
    /// same-origin `Location` / `Content-Location`. `resolve` makes a field value
    /// absolute; `same_origin` compares two absolute URLs.
    pub fn invalidate(
        &mut self,
        request: &Request,
        response: &Response,
        resolve: impl Fn(&str) -> Option<String>,
        same_origin: impl Fn(&str, &str) -> bool,
    ) {
        for url in policy::invalidated(request, response, resolve, same_origin) {
            self.storage.remove(&url);
        }
    }
}

impl Entry {
    /// The `Age` value to send when serving this entry at `now`, in seconds.
    #[must_use]
    pub fn age_seconds(&self, now: SystemTime) -> u64 {
        self.current_age(now).as_secs()
    }
}
