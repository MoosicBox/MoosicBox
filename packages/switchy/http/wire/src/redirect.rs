//! Redirect decisions (RFC 9110 section 15.4), as a pure function a client applies
//! between hops.

use crate::{Error, Headers, Url};

/// Fields that carry credentials or are bound to the request body. Credentials are
/// dropped when a redirect leaves the origin; body fields when the body is dropped.
const CREDENTIAL_FIELDS: [&str; 4] = [
    "authorization",
    "cookie",
    "proxy-authorization",
    "www-authenticate",
];
const BODY_FIELDS: [&str; 4] = [
    "content-length",
    "content-type",
    "content-encoding",
    "transfer-encoding",
];

/// What a client does after a redirect response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hop {
    /// The URL to request next.
    pub url: Url,
    /// The method of the next request.
    pub method: String,
    /// Whether the request body is sent again (307 and 308 keep it).
    pub keep_body: bool,
    /// Whether the next URL has a different origin, so credentials must be dropped.
    pub cross_origin: bool,
}

/// Why a redirect was not followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The configured number of redirects was reached.
    TooManyRedirects,
    /// The redirect leaves `https` while the client requires it.
    InsecureRedirect,
    /// The `Location` field is not a valid URL reference.
    InvalidLocation(Error),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyRedirects => f.write_str("too many redirects"),
            Self::InsecureRedirect => f.write_str("redirect to a non-https URL"),
            Self::InvalidLocation(error) => write!(f, "invalid redirect location: {error}"),
        }
    }
}

impl std::error::Error for Refusal {}

/// Whether `status` is a redirect this module follows.
#[must_use]
pub const fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// Decide the next hop after a response. Returns `Ok(None)` when the response is final:
/// not a redirect, or a redirect without `Location` (which the caller returns as is).
///
/// `followed` is the number of redirects already followed and `limit` the most allowed;
/// `https_only` refuses any hop to a URL that is not `https`.
///
/// # Errors
///
/// * A [`Refusal`] when the redirect must not be followed
pub fn next_hop(
    current: &Url,
    method: &str,
    status: u16,
    location: Option<&str>,
    followed: usize,
    limit: usize,
    https_only: bool,
) -> Result<Option<Hop>, Refusal> {
    if !is_redirect(status) {
        return Ok(None);
    }
    let Some(location) = location else {
        return Ok(None);
    };
    if followed >= limit {
        return Err(Refusal::TooManyRedirects);
    }
    let url = current.join(location).map_err(Refusal::InvalidLocation)?;
    if https_only && url.scheme() != crate::Scheme::Https {
        return Err(Refusal::InsecureRedirect);
    }
    let (method, keep_body) = match status {
        // 303: any method but HEAD becomes GET.
        303 if method != "HEAD" => ("GET".to_owned(), false),
        // 301/302: user agents historically turn POST into GET.
        301 | 302 if method == "POST" => ("GET".to_owned(), false),
        307 | 308 => (method.to_owned(), true),
        _ => (method.to_owned(), false),
    };
    let cross_origin = !current.same_origin(&url);
    Ok(Some(Hop {
        url,
        method,
        keep_body,
        cross_origin,
    }))
}

/// Remove the fields a hop must not carry forward: body fields when the body is dropped,
/// credentials when the hop leaves the origin.
pub fn prepare_headers(headers: &mut Headers, hop: &Hop) {
    if !hop.keep_body {
        for name in BODY_FIELDS {
            headers.remove(name);
        }
    }
    if hop.cross_origin {
        for name in CREDENTIAL_FIELDS {
            headers.remove(name);
        }
    }
    headers.remove("host");
}
