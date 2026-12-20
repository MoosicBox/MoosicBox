//! HTTP/2 field validation and conversion (RFC 9113 section 8).

use super::hpack::Field;
use crate::{Error, Headers, is_tchar};

/// Fields HTTP/2 forbids because they describe the HTTP/1.1 connection (section 8.2.2).
const CONNECTION_SPECIFIC: &[&[u8]] = &[
    b"connection",
    b"proxy-connection",
    b"keep-alive",
    b"transfer-encoding",
    b"upgrade",
];

/// Fields the encoder marks never-indexed.
const SENSITIVE: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
];

/// Check one field's name and value (section 8.2.1). Pseudo-header names are accepted
/// here; their placement is checked by the message checks.
fn check_field(field: &Field) -> Result<(), &'static str> {
    let name = field.name.as_slice();
    let body = name.strip_prefix(b":").unwrap_or(name);
    if body.is_empty() {
        return Err("empty field name");
    }
    if body.iter().any(|&b| !is_tchar(b) || b.is_ascii_uppercase()) {
        return Err("field name is not a lowercase token");
    }
    if field
        .value
        .iter()
        .any(|&b| b == 0 || b == b'\r' || b == b'\n')
    {
        return Err("NUL, CR or LF in a field value");
    }
    if field
        .value
        .first()
        .is_some_and(|b| *b == b' ' || *b == b'\t')
        || field
            .value
            .last()
            .is_some_and(|b| *b == b' ' || *b == b'\t')
    {
        return Err("whitespace around a field value");
    }
    if !name.starts_with(b":") {
        if CONNECTION_SPECIFIC.contains(&name) {
            return Err("connection-specific field");
        }
        if name == b"te" && field.value != b"trailers" {
            return Err("TE other than trailers");
        }
    }
    Ok(())
}

/// Split a field list into pseudo-header fields and regular fields, checking every
/// field and that pseudo-headers come first and do not repeat.
fn split(fields: &[Field]) -> Result<(Vec<&Field>, &[Field]), &'static str> {
    let mut pseudo = Vec::new();
    let mut regular_from = fields.len();
    for (index, field) in fields.iter().enumerate() {
        check_field(field)?;
        if field.name.starts_with(b":") {
            if index > regular_from {
                return Err("pseudo-header after a regular field");
            }
            if pseudo.iter().any(|p: &&Field| p.name == field.name) {
                return Err("repeated pseudo-header");
            }
            pseudo.push(field);
        } else if regular_from == fields.len() {
            regular_from = index;
        }
    }
    if pseudo.len() > regular_from {
        return Err("pseudo-header after a regular field");
    }
    Ok((pseudo, &fields[regular_from..]))
}

/// Check a request's fields (sections 8.2 and 8.3.1).
///
/// # Errors
///
/// * A description of the first violation; the message is malformed
pub fn check_request(fields: &[Field]) -> Result<(), &'static str> {
    let (pseudo, _) = split(fields)?;
    let get = |name: &[u8]| pseudo.iter().find(|f| f.name == name).map(|f| &f.value);
    for field in &pseudo {
        if !matches!(
            field.name.as_slice(),
            b":method" | b":scheme" | b":authority" | b":path" | b":protocol"
        ) {
            return Err("unknown or response pseudo-header in a request");
        }
    }
    let method = get(b":method").ok_or("missing :method")?;
    if !crate::is_token(method) {
        return Err(":method is not a token");
    }
    if method == b"CONNECT" && get(b":protocol").is_none() {
        if get(b":scheme").is_some() || get(b":path").is_some() {
            return Err("CONNECT with :scheme or :path");
        }
        if get(b":authority").is_none_or(Vec::is_empty) {
            return Err("CONNECT without :authority");
        }
        return Ok(());
    }
    let scheme = get(b":scheme").ok_or("missing :scheme")?;
    let path = get(b":path").ok_or("missing :path")?;
    if path.is_empty() {
        return Err("empty :path");
    }
    if (scheme == b"http" || scheme == b"https")
        && !path.starts_with(b"/")
        && !(path == b"*" && method == b"OPTIONS")
    {
        return Err(":path is not absolute or *");
    }
    Ok(())
}

/// Check a response's fields (sections 8.2 and 8.3.2), returning the status.
///
/// # Errors
///
/// * A description of the first violation; the message is malformed
pub fn check_response(fields: &[Field]) -> Result<u16, &'static str> {
    let (pseudo, _) = split(fields)?;
    let mut status = None;
    for field in pseudo {
        if field.name != b":status" {
            return Err("pseudo-header other than :status in a response");
        }
        if field.value.len() != 3 || !field.value.iter().all(u8::is_ascii_digit) {
            return Err(":status is not three digits");
        }
        status = Some(
            field
                .value
                .iter()
                .fold(0u16, |acc, d| acc * 10 + u16::from(d - b'0')),
        );
    }
    status.ok_or("missing :status")
}

/// Check a trailer section's fields: no pseudo-headers (section 8.1).
///
/// # Errors
///
/// * A description of the first violation; the message is malformed
pub fn check_trailers(fields: &[Field]) -> Result<(), &'static str> {
    let (pseudo, _) = split(fields)?;
    if pseudo.is_empty() {
        Ok(())
    } else {
        Err("pseudo-header in trailers")
    }
}

fn regular_fields(headers: &Headers, out: &mut Vec<Field>, skip_host: bool) {
    for (name, value) in headers.iter() {
        let lower = name.to_ascii_lowercase();
        if CONNECTION_SPECIFIC.contains(&lower.as_bytes())
            || (skip_host && lower == "host")
            || (lower == "te" && !value.eq_ignore_ascii_case(b"trailers"))
        {
            continue;
        }
        let sensitive = SENSITIVE.contains(&lower.as_str());
        let value = if lower == "te" {
            b"trailers".to_vec()
        } else {
            value.to_vec()
        };
        if lower == "cookie" {
            // Split cookies so each crumb indexes on its own (section 8.2.3).
            for crumb in value
                .split(|&b| b == b';')
                .map(crate::head::trim)
                .filter(|c| !c.is_empty())
            {
                out.push(Field {
                    name: b"cookie".to_vec(),
                    value: crumb.to_vec(),
                    sensitive: crumb.len() < 20,
                });
            }
            continue;
        }
        out.push(Field {
            name: lower.into_bytes(),
            value,
            sensitive,
        });
    }
}

/// The fields of a request: the pseudo-headers then `headers`.
///
/// Names are lowercased, connection-specific fields and `Host` dropped (`authority` carries it), `TE` kept
/// only as `trailers`, `Cookie` split into crumbs, and credentials marked sensitive.
#[must_use]
pub fn request_fields(
    method: &str,
    scheme: &str,
    authority: &str,
    path: &str,
    headers: &Headers,
) -> Vec<Field> {
    let mut out = Vec::with_capacity(headers.len() + 4);
    out.push(Field::new(":method", method));
    if method != "CONNECT" {
        out.push(Field::new(":scheme", scheme));
    }
    out.push(Field::new(":authority", authority));
    if method != "CONNECT" {
        out.push(Field::new(":path", path));
    }
    regular_fields(headers, &mut out, true);
    out
}

/// The fields of a response: `:status` then `headers`, prepared as
/// [`request_fields`] prepares a request's.
#[must_use]
pub fn response_fields(status: u16, headers: &Headers) -> Vec<Field> {
    let mut out = Vec::with_capacity(headers.len() + 1);
    out.push(Field::new(":status", status.to_string()));
    regular_fields(headers, &mut out, false);
    out
}

/// The fields of a trailer section.
#[must_use]
pub fn trailer_fields(headers: &Headers) -> Vec<Field> {
    let mut out = Vec::with_capacity(headers.len());
    regular_fields(headers, &mut out, false);
    out
}

fn to_headers<'a>(fields: impl Iterator<Item = &'a Field>) -> Result<Headers, Error> {
    let mut headers = Headers::new();
    let mut cookies: Vec<&[u8]> = Vec::new();
    for field in fields {
        if field.name == b"cookie" {
            cookies.push(&field.value);
            continue;
        }
        let name = std::str::from_utf8(&field.name).map_err(|_| Error::InvalidHeaderName)?;
        headers.append(name, &field.value)?;
    }
    if !cookies.is_empty() {
        // Rejoin crumbs into one field for HTTP/1-style consumers (section 8.2.3).
        headers.append("cookie", cookies.join(&b"; "[..]))?;
    }
    Ok(headers)
}

/// The status and headers of a validated response field list.
///
/// # Errors
///
/// * [`Error::InvalidStatus`] if the fields are not a valid response
/// * [`Error::InvalidHeaderName`] / [`Error::InvalidHeaderValue`] for fields
///   [`Headers`] cannot hold
pub fn response_head(fields: &[Field]) -> Result<(u16, Headers), Error> {
    let status = check_response(fields).map_err(|_| Error::InvalidStatus)?;
    let headers = to_headers(fields.iter().filter(|f| !f.name.starts_with(b":")))?;
    Ok((status, headers))
}

/// A request's pseudo-headers and regular fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestHead {
    /// `:method`.
    pub method: String,
    /// `:scheme` (empty for `CONNECT`).
    pub scheme: String,
    /// `:authority` (may be empty).
    pub authority: String,
    /// `:path` (empty for `CONNECT`).
    pub path: String,
    /// The regular fields, with `Cookie` crumbs rejoined.
    pub headers: Headers,
}

/// The parts of a validated request field list.
///
/// # Errors
///
/// * [`Error::InvalidStartLine`] if the fields are not a valid request
/// * [`Error::InvalidHeaderName`] / [`Error::InvalidHeaderValue`] for fields
///   [`Headers`] cannot hold
pub fn request_head(fields: &[Field]) -> Result<RequestHead, Error> {
    check_request(fields).map_err(|_| Error::InvalidStartLine)?;
    let get = |name: &[u8]| {
        fields
            .iter()
            .find(|f| f.name == name)
            .map(|f| String::from_utf8_lossy(&f.value).into_owned())
            .unwrap_or_default()
    };
    Ok(RequestHead {
        method: get(b":method"),
        scheme: get(b":scheme"),
        authority: get(b":authority"),
        path: get(b":path"),
        headers: to_headers(fields.iter().filter(|f| !f.name.starts_with(b":")))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(name: &str, value: &str) -> Field {
        Field::new(name, value)
    }

    #[test]
    fn requests() {
        let ok = [
            f(":method", "GET"),
            f(":scheme", "https"),
            f(":authority", "a.example"),
            f(":path", "/"),
            f("accept", "*/*"),
            f("te", "trailers"),
        ];
        check_request(&ok).unwrap();
        let bad: &[&[Field]] = &[
            &[f(":scheme", "https"), f(":path", "/")],
            &[f(":method", "GET"), f(":path", "/")],
            &[f(":method", "GET"), f(":scheme", "https")],
            &[f(":method", "GET"), f(":scheme", "https"), f(":path", "")],
            &[f(":method", "GET"), f(":scheme", "https"), f(":path", "x")],
            &[
                f(":method", "GET"),
                f(":method", "GET"),
                f(":scheme", "https"),
                f(":path", "/"),
            ],
            &[
                f(":method", "GET"),
                f(":scheme", "https"),
                f("a", "b"),
                f(":path", "/"),
            ],
            &[
                f(":method", "GET"),
                f(":scheme", "https"),
                f(":path", "/"),
                f(":status", "200"),
            ],
            &[
                f(":method", "GET"),
                f(":scheme", "https"),
                f(":path", "/"),
                f("Accept", "x"),
            ],
            &[
                f(":method", "GET"),
                f(":scheme", "https"),
                f(":path", "/"),
                f("connection", "x"),
            ],
            &[
                f(":method", "GET"),
                f(":scheme", "https"),
                f(":path", "/"),
                f("te", "gzip"),
            ],
            &[
                f(":method", "GET"),
                f(":scheme", "https"),
                f(":path", "/"),
                f("a", " b"),
            ],
            &[
                f(":method", "GET"),
                f(":scheme", "https"),
                f(":path", "/"),
                f("a", "b\r\nc"),
            ],
            &[
                f(":method", "CONNECT"),
                f(":authority", "a:443"),
                f(":path", "/"),
            ],
        ];
        for fields in bad {
            assert!(check_request(fields).is_err(), "{fields:?}");
        }
        check_request(&[f(":method", "CONNECT"), f(":authority", "a:443")]).unwrap();
        check_request(&[
            f(":method", "OPTIONS"),
            f(":scheme", "https"),
            f(":path", "*"),
        ])
        .unwrap();
    }

    #[test]
    fn responses() {
        assert_eq!(check_response(&[f(":status", "204"), f("a", "b")]), Ok(204));
        assert!(check_response(&[f("a", "b")]).is_err());
        assert!(check_response(&[f(":status", "20")]).is_err());
        assert!(check_response(&[f(":status", "200"), f(":path", "/")]).is_err());
        assert!(check_trailers(&[f(":status", "200")]).is_err());
        check_trailers(&[f("grpc-status", "0")]).unwrap();
    }

    #[test]
    fn conversions() {
        let mut headers = Headers::new();
        headers.append("Host", "ignored").unwrap();
        headers.append("Connection", "keep-alive").unwrap();
        headers.append("TE", "trailers").unwrap();
        headers.append("Authorization", "Bearer x").unwrap();
        headers.append("Cookie", "a=1; b=2").unwrap();
        headers.append("X-Thing", "v").unwrap();
        let fields = request_fields("GET", "https", "example.com", "/p", &headers);
        check_request(&fields).unwrap();
        let names: Vec<&[u8]> = fields.iter().map(|f| f.name.as_slice()).collect();
        assert_eq!(
            names,
            [
                &b":method"[..],
                b":scheme",
                b":authority",
                b":path",
                b"te",
                b"authorization",
                b"cookie",
                b"cookie",
                b"x-thing"
            ]
        );
        assert!(fields[5].sensitive);
        let head = request_head(&fields).unwrap();
        assert_eq!(head.authority, "example.com");
        assert_eq!(head.headers.get("cookie"), Some("a=1; b=2"));
        let (status, headers) = response_head(&response_fields(404, &head.headers)).unwrap();
        assert_eq!(status, 404);
        assert_eq!(headers.get("x-thing"), Some("v"));
    }
}
