//! The WHATWG URL Standard, owned, with no third-party dependencies.
//!
//! * [`Url`] parses (`new URL(input, base)`), serializes, and exposes every getter and
//!   setter of the standard's `URL` interface with its exact semantics. A `Url` is one
//!   string (the `href`) plus component offsets.
//! * [`Host`] is the host parser: domains through UTS #46 IDNA processing ([`idna`]),
//!   IPv4 in every number form, IPv6, and opaque hosts.
//! * [`Origin`] is the origin of a URL.
//! * [`percent`] has the percent-encode sets and percent-encoding / decoding.
//! * [`UrlSearchParams`] and [`form_urlencoded_parse`] / [`form_urlencoded_serialize`]
//!   implement `application/x-www-form-urlencoded` and `URLSearchParams`.
//!
//! Everything is sans-IO and deterministic. For server-side RFC 3986 URLs, see
//! `switchy_http_wire::Url`.
//!
//! ```
//! use switchy_url::Url;
//!
//! let base = Url::parse("https://example.org/a/b?q#f").unwrap();
//! let url = base.join("../c?x=1").unwrap();
//! assert_eq!(url.href(), "https://example.org/c?x=1");
//! assert_eq!(Url::parse("http://B\u{fc}cher.de:80/").unwrap().href(), "http://xn--bcher-kva.de/");
//! ```
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod host;
pub mod idna;
mod parser;
pub mod percent;
mod search_params;
mod url;

pub use host::{
    Host, HostError, HostRef, domain_to_ascii, is_forbidden_domain_code_point,
    is_forbidden_host_code_point,
};
pub use parser::{ParseError, default_port, is_special};
pub use search_params::{UrlSearchParams, form_urlencoded_parse, form_urlencoded_serialize};
pub use url::{Origin, Url};
