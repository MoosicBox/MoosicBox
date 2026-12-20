//! An RFC 6265bis cookie jar.
//!
//! * [`parse_set_cookie`] and [`parse_cookie_date`] parse `Set-Cookie` fields the way
//!   browsers do (section 5.6), more permissively than the server grammar.
//! * [`CookieJar`] is the storage model (section 5.7: domain and path rules, `Secure`,
//!   `HttpOnly`, `SameSite`, the `__Secure-` and `__Host-` prefixes, lifetime limits,
//!   eviction) and the retrieval model (section 5.8: matching, ordering, the `Cookie`
//!   header).
//! * [`psl`] (feature `psl`) is the Public Suffix List.
//!
//! The jar never reads a clock: every operation takes the time, so it runs the same
//! under the simulator. URLs are [`switchy_url::Url`] (the WHATWG URL Standard).
//!
//! ```
//! use std::time::SystemTime;
//! use switchy_http_cookie::{Context, CookieJar};
//! use switchy_url::Url;
//!
//! let now = SystemTime::now();
//! let mut jar = CookieJar::new();
//! let url = Url::parse("https://www.example.com/account/login").unwrap();
//! jar.set(&url, "sid=abc; Path=/; Secure; HttpOnly", Context::SAME_SITE_HTTP, now).unwrap();
//! jar.set(&url, "theme=dark", Context::SAME_SITE_HTTP, now).unwrap();
//! let page = Url::parse("https://www.example.com/account/settings").unwrap();
//! assert_eq!(
//!     jar.header(&page, Context::SAME_SITE_HTTP, now).as_deref(),
//!     Some("theme=dark; sid=abc")
//! );
//! ```
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod jar;
mod parse;
#[cfg(feature = "psl")]
pub mod psl;

pub use jar::{
    Api, Context, Cookie, CookieJar, JarConfig, MAX_AGE_LIMIT, Rejection, default_path,
    domain_match, is_secure, path_match,
};
pub use parse::{SameSite, SetCookie, parse_cookie_date, parse_set_cookie};
