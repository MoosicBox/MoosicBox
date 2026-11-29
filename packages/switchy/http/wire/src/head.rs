//! Message heads: start lines, header fields, body framing (RFC 9112 sections 2-6).

use crate::{BodyKind, Error, Limits, is_field_value, is_tchar, is_token};

/// The HTTP version of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Version {
    /// `HTTP/1.0`
    Http10,
    /// `HTTP/1.1`
    Http11,
}

impl Version {
    /// The version as it appears on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http10 => "HTTP/1.0",
            Self::Http11 => "HTTP/1.1",
        }
    }

    const fn parse(bytes: &[u8]) -> Result<Self, Error> {
        match bytes {
            b"HTTP/1.1" => Ok(Self::Http11),
            b"HTTP/1.0" => Ok(Self::Http10),
            [b'H', b'T', b'T', b'P', b'/', major, b'.', minor]
                if major.is_ascii_digit() && minor.is_ascii_digit() =>
            {
                Err(Error::UnsupportedVersion)
            }
            _ => Err(Error::InvalidStartLine),
        }
    }
}

/// An ordered list of header fields.
///
/// Names compare ASCII case-insensitively; repeated fields keep their order. Every stored name is a token and every value a valid field
/// value, so a stored field can always be written back out safely.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers {
    fields: Vec<(String, Vec<u8>)>,
}

impl Headers {
    /// An empty list.
    #[must_use]
    pub const fn new() -> Self {
        Self { fields: Vec::new() }
    }

    /// Add a field after any with the same name.
    ///
    /// # Errors
    ///
    /// * [`Error::InvalidHeaderName`] if `name` is not a token
    /// * [`Error::InvalidHeaderValue`] if `value` contains a control character (CR and LF
    ///   included) or leading or trailing whitespace
    pub fn append(&mut self, name: &str, value: impl AsRef<[u8]>) -> Result<(), Error> {
        let value = value.as_ref();
        if !is_token(name.as_bytes()) {
            return Err(Error::InvalidHeaderName);
        }
        if !is_field_value(value) {
            return Err(Error::InvalidHeaderValue);
        }
        self.fields.push((name.to_owned(), value.to_vec()));
        Ok(())
    }

    /// Replace every field named `name` with one field.
    ///
    /// # Errors
    ///
    /// * As [`Headers::append`]
    pub fn insert(&mut self, name: &str, value: impl AsRef<[u8]>) -> Result<(), Error> {
        self.remove(name);
        self.append(name, value)
    }

    /// Remove every field named `name`.
    pub fn remove(&mut self, name: &str) {
        self.fields
            .retain(|(field, _)| !field.eq_ignore_ascii_case(name));
    }

    /// Whether a field named `name` is present.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.fields
            .iter()
            .any(|(field, _)| field.eq_ignore_ascii_case(name))
    }

    /// The first value of `name`, if it is present and UTF-8.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.get_bytes(name)
            .and_then(|value| std::str::from_utf8(value).ok())
    }

    /// The first value of `name`, as bytes.
    #[must_use]
    pub fn get_bytes(&self, name: &str) -> Option<&[u8]> {
        self.fields
            .iter()
            .find(|(field, _)| field.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_slice())
    }

    /// Every value of `name`, in order.
    pub fn get_all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a [u8]> + 'a {
        self.fields
            .iter()
            .filter(move |(field, _)| field.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_slice())
    }

    /// Whether any value of `name`, read as a comma-separated list, has `token` as an
    /// element (case-insensitively), as for `Connection: close`.
    #[must_use]
    pub fn has_token(&self, name: &str, token: &str) -> bool {
        self.get_all(name).any(|value| {
            list_elements(value).any(|element| element.eq_ignore_ascii_case(token.as_bytes()))
        })
    }

    /// Every field, in order, as name and value bytes.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.fields
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_slice()))
    }

    /// The number of fields.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.fields.len()
    }

    /// Whether there are no fields.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    fn encode(&self, out: &mut Vec<u8>) {
        for (name, value) in &self.fields {
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(b": ");
            out.extend_from_slice(value);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"\r\n");
    }
}

/// The non-empty elements of a comma-separated list value, trimmed of whitespace.
pub fn list_elements(value: &[u8]) -> impl Iterator<Item = &[u8]> {
    value
        .split(|&byte| byte == b',')
        .map(trim)
        .filter(|e| !e.is_empty())
}

pub const fn trim(mut value: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = value {
        value = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = value {
        value = rest;
    }
    value
}

/// A request head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The method, a token such as `GET`. Methods are case-sensitive.
    pub method: String,
    /// The request target, such as `/path?query`.
    pub target: String,
    /// The HTTP version.
    pub version: Version,
    /// The header fields.
    pub headers: Headers,
}

impl Request {
    /// A request head with no fields.
    ///
    /// # Errors
    ///
    /// * [`Error::InvalidMethod`] if `method` is not a token
    /// * [`Error::InvalidTarget`] if `target` is empty or has whitespace or control
    ///   characters
    pub fn new(method: &str, target: &str) -> Result<Self, Error> {
        if !is_token(method.as_bytes()) {
            return Err(Error::InvalidMethod);
        }
        if !is_target(target.as_bytes()) {
            return Err(Error::InvalidTarget);
        }
        Ok(Self {
            method: method.to_owned(),
            target: target.to_owned(),
            version: Version::Http11,
            headers: Headers::new(),
        })
    }

    /// Write the head: request line, fields and the empty line.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.method.as_bytes());
        out.push(b' ');
        out.extend_from_slice(self.target.as_bytes());
        out.push(b' ');
        out.extend_from_slice(self.version.as_str().as_bytes());
        out.extend_from_slice(b"\r\n");
        self.headers.encode(out);
    }
}

/// A response head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The HTTP version.
    pub version: Version,
    /// The status code, from 100 to 999.
    pub status: u16,
    /// The reason phrase, possibly empty.
    pub reason: String,
    /// The header fields.
    pub headers: Headers,
}

impl Response {
    /// A response head with no fields and the status's standard reason phrase.
    ///
    /// # Panics
    ///
    /// * If `status` is not from 100 to 999
    #[must_use]
    pub fn new(status: u16) -> Self {
        assert!((100..=999).contains(&status), "status out of range");
        Self {
            version: Version::Http11,
            status,
            reason: reason_phrase(status).to_owned(),
            headers: Headers::new(),
        }
    }

    /// Write the head: status line, fields and the empty line.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.version.as_str().as_bytes());
        out.push(b' ');
        out.extend_from_slice(self.status.to_string().as_bytes());
        out.push(b' ');
        // Only visible characters and spaces: a reason phrase can never end the line early.
        out.extend(
            self.reason
                .bytes()
                .filter(|byte| *byte == b' ' || *byte == b'\t' || byte.is_ascii_graphic()),
        );
        out.extend_from_slice(b"\r\n");
        self.headers.encode(out);
    }
}

/// The standard reason phrase of a status code, or an empty string.
#[must_use]
pub const fn reason_phrase(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        413 => "Content Too Large",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        426 => "Upgrade Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        _ => "",
    }
}

/// The outcome of parsing from a buffer that may hold only part of a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed<T> {
    /// A complete value, and how many bytes of the buffer it took.
    Complete(T, usize),
    /// More bytes are needed.
    Partial,
}

fn is_target(target: &[u8]) -> bool {
    !target.is_empty() && target.iter().all(|&byte| (0x21..=0x7E).contains(&byte))
}

/// Find the end of the head (after the empty line). Bare CR or LF anywhere is an error.
fn head_end(buf: &[u8], limits: &Limits) -> Result<Option<usize>, Error> {
    let scan = &buf[..buf.len().min(limits.max_head_bytes)];
    let mut line_start = 0;
    let mut index = 0;
    while index < scan.len() {
        match scan[index] {
            b'\r' => {
                let Some(&next) = scan.get(index + 1) else {
                    break;
                };
                if next != b'\n' {
                    return Err(Error::BareLineEnding);
                }
                if index == line_start {
                    return Ok(Some(index + 2));
                }
                index += 2;
                line_start = index;
            }
            b'\n' => return Err(Error::BareLineEnding),
            _ => index += 1,
        }
    }
    if buf.len() >= limits.max_head_bytes {
        return Err(Error::HeadTooLarge);
    }
    Ok(None)
}

/// Split a complete head into lines (without CRLF), excluding the final empty line.
fn lines(head: &[u8]) -> impl Iterator<Item = &[u8]> {
    head[..head.len() - 4]
        .split(|&b| b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
}

fn parse_fields<'a>(
    lines: impl Iterator<Item = &'a [u8]>,
    limits: &Limits,
    fold: bool,
) -> Result<Headers, Error> {
    let mut headers = Headers::new();
    let mut first = true;
    for line in lines {
        if matches!(line.first(), Some(b' ' | b'\t')) {
            // obs-fold (RFC 9112 section 5.2). A server must reject it; a user agent may
            // replace it with a space. Whitespace before the first field is never folding.
            if first || !fold {
                return Err(Error::ObsoleteLineFolding);
            }
            let (_, value) = headers
                .fields
                .last_mut()
                .ok_or(Error::ObsoleteLineFolding)?;
            let more = trim(line);
            check_value(more)?;
            if !more.is_empty() {
                if !value.is_empty() {
                    value.push(b' ');
                }
                value.extend_from_slice(more);
            }
            continue;
        }
        first = false;
        let colon = line
            .iter()
            .position(|&b| b == b':')
            .ok_or(Error::MissingColon)?;
        let name = &line[..colon];
        // No whitespace between name and colon (RFC 9112 section 5.1): it must be rejected.
        if !name.iter().all(|&b| is_tchar(b)) || name.is_empty() {
            return Err(Error::InvalidHeaderName);
        }
        let value = trim(&line[colon + 1..]);
        check_value(value)?;
        if headers.len() >= limits.max_headers {
            return Err(Error::TooManyHeaders);
        }
        // Names are tokens, so ASCII.
        let name = String::from_utf8(name.to_vec()).map_err(|_| Error::InvalidHeaderName)?;
        headers.fields.push((name, value.to_vec()));
    }
    Ok(headers)
}

fn check_value(value: &[u8]) -> Result<(), Error> {
    if value
        .iter()
        .all(|&byte| byte == b'\t' || byte == b' ' || (0x21..=0x7E).contains(&byte) || byte >= 0x80)
    {
        Ok(())
    } else {
        Err(Error::InvalidHeaderValue)
    }
}

/// Parse a request head from the start of `buf`. Empty lines before the request line
/// are skipped (RFC 9112 section 2.2).
///
/// # Errors
///
/// * Any [`Error`] describing the first violation found; a server should answer it with
///   [`Error::status`] and close the connection.
pub fn parse_request(buf: &[u8], limits: &Limits) -> Result<Parsed<Request>, Error> {
    let mut skip = 0;
    while buf[skip..].starts_with(b"\r\n") {
        skip += 2;
    }
    if buf.get(skip) == Some(&b'\n') {
        return Err(Error::BareLineEnding);
    }
    if skip >= limits.max_head_bytes {
        return Err(Error::HeadTooLarge);
    }
    let limits_after = Limits {
        max_head_bytes: limits.max_head_bytes - skip,
        ..*limits
    };
    let Some(end) = head_end(&buf[skip..], &limits_after)? else {
        return Ok(Parsed::Partial);
    };
    let mut lines = lines(&buf[skip..skip + end]);
    let line = lines.next().ok_or(Error::InvalidStartLine)?;
    let mut parts = line.split(|&b| b == b' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Error::InvalidStartLine);
    };
    if !is_token(method) {
        return Err(if method.is_empty() {
            Error::InvalidStartLine
        } else {
            Error::InvalidMethod
        });
    }
    if !is_target(target) {
        return Err(if target.is_empty() {
            Error::InvalidStartLine
        } else {
            Error::InvalidTarget
        });
    }
    let version = Version::parse(version)?;
    let headers = parse_fields(lines, limits, false)?;
    if version == Version::Http11 && headers.get_all("host").count() != 1 {
        // RFC 9112 section 3.2: a server must reject a 1.1 request without exactly one Host.
        return Err(Error::HostField);
    }
    Ok(Parsed::Complete(
        Request {
            // Tokens and targets are visible ASCII.
            method: String::from_utf8_lossy(method).into_owned(),
            target: String::from_utf8_lossy(target).into_owned(),
            version,
            headers,
        },
        skip + end,
    ))
}

/// Parse a response head from the start of `buf`. Folded field lines are joined with a
/// space, as RFC 9112 section 5.2 requires of a user agent.
///
/// # Errors
///
/// * Any [`Error`] describing the first violation found.
pub fn parse_response(buf: &[u8], limits: &Limits) -> Result<Parsed<Response>, Error> {
    let Some(end) = head_end(buf, limits)? else {
        return Ok(Parsed::Partial);
    };
    if end == 2 {
        return Err(Error::InvalidStartLine);
    }
    let mut lines = lines(&buf[..end]);
    let line = lines.next().ok_or(Error::InvalidStartLine)?;
    let (version, rest) = line
        .iter()
        .position(|&b| b == b' ')
        .map(|space| (&line[..space], &line[space + 1..]))
        .ok_or(Error::InvalidStartLine)?;
    let version = Version::parse(version)?;
    // A missing reason phrase (and its space) is tolerated.
    let (code, reason) = rest
        .iter()
        .position(|&b| b == b' ')
        .map_or((rest, &b""[..]), |space| {
            (&rest[..space], &rest[space + 1..])
        });
    let status = match code {
        [a, b, c] if code.iter().all(u8::is_ascii_digit) && *a != b'0' => {
            u16::from(a - b'0') * 100 + u16::from(b - b'0') * 10 + u16::from(c - b'0')
        }
        _ => return Err(Error::InvalidStatus),
    };
    check_value(reason)?;
    let headers = parse_fields(lines, limits, true)?;
    Ok(Parsed::Complete(
        Response {
            version,
            status,
            reason: String::from_utf8_lossy(reason).into_owned(),
            headers,
        },
        end,
    ))
}

/// Every `Content-Length` value must be the same decimal number (RFC 9110 section 8.6).
fn content_length(headers: &Headers) -> Result<Option<u64>, Error> {
    let mut length = None;
    for value in headers.get_all("content-length") {
        for element in value.split(|&b| b == b',').map(trim) {
            if element.is_empty() || !element.iter().all(u8::is_ascii_digit) {
                return Err(Error::InvalidContentLength);
            }
            let parsed = std::str::from_utf8(element)
                .ok()
                .and_then(|text| text.parse::<u64>().ok())
                .ok_or(Error::InvalidContentLength)?;
            if length.is_some_and(|previous| previous != parsed) {
                return Err(Error::InvalidContentLength);
            }
            length = Some(parsed);
        }
    }
    Ok(length)
}

/// The transfer codings, in order. Returns whether the final coding is `chunked`.
fn transfer_codings(headers: &Headers) -> Result<Option<bool>, Error> {
    if !headers.contains("transfer-encoding") {
        return Ok(None);
    }
    let mut codings = Vec::new();
    for value in headers.get_all("transfer-encoding") {
        for element in value.split(|&b| b == b',').map(trim) {
            if element.is_empty() {
                continue;
            }
            // A coding may carry parameters; its name is the token before them.
            let name = trim(element.split(|&b| b == b';').next().unwrap_or_default());
            if !is_token(name) {
                return Err(Error::InvalidTransferEncoding);
            }
            codings.push(name.to_ascii_lowercase());
        }
    }
    let Some(last) = codings.last() else {
        return Err(Error::InvalidTransferEncoding);
    };
    let chunked = last == b"chunked";
    // `chunked` may be applied once, and only last (RFC 9112 section 6.1).
    if codings[..codings.len() - 1].iter().any(|c| c == b"chunked") {
        return Err(Error::InvalidTransferEncoding);
    }
    if !chunked {
        return Ok(Some(false));
    }
    if codings.iter().any(|c| c != b"chunked") {
        return Err(Error::UnsupportedTransferCoding);
    }
    Ok(Some(true))
}

/// How a request's body is framed (RFC 9112 section 6.3).
///
/// Rejects every ambiguous framing:
/// a request with both `Content-Length` and `Transfer-Encoding`, differing lengths,
/// `Transfer-Encoding` in HTTP/1.0, and codings that do not end in `chunked`.
///
/// # Errors
///
/// * The framing violation; a server answers [`Error::status`] and closes the connection.
pub fn request_body(request: &Request) -> Result<BodyKind, Error> {
    let headers = &request.headers;
    if headers.contains("transfer-encoding") {
        if request.version == Version::Http10 {
            return Err(Error::TransferEncodingInHttp10);
        }
        if headers.contains("content-length") {
            return Err(Error::ConflictingFraming);
        }
        return match transfer_codings(headers)? {
            Some(true) => Ok(BodyKind::Chunked),
            _ => Err(Error::InvalidTransferEncoding),
        };
    }
    Ok(match content_length(headers)? {
        Some(0) | None => BodyKind::Empty,
        Some(length) => BodyKind::Length(length),
    })
}

/// How a response's body is framed (RFC 9112 section 6.3), given the request's method.
///
/// # Errors
///
/// * [`Error::InvalidContentLength`] or a transfer-coding error. A client closes the
///   connection after any error.
pub fn response_body(method: &str, response: &Response) -> Result<BodyKind, Error> {
    if method == "HEAD"
        || (100..200).contains(&response.status)
        || response.status == 204
        || response.status == 304
        || (method == "CONNECT" && (200..300).contains(&response.status))
    {
        return Ok(BodyKind::Empty);
    }
    let headers = &response.headers;
    if headers.contains("transfer-encoding") {
        if response.version == Version::Http10 {
            // Section 6.1: a 1.0 message with Transfer-Encoding has faulty framing; read
            // until close and do not reuse the connection.
            return Ok(BodyKind::CloseDelimited);
        }
        return match transfer_codings(headers) {
            Ok(Some(true)) => Ok(BodyKind::Chunked),
            // A final coding other than chunked: the body runs until close.
            Ok(_) => Ok(BodyKind::CloseDelimited),
            Err(error) => Err(error),
        };
    }
    Ok(match content_length(headers)? {
        Some(0) => BodyKind::Empty,
        Some(length) => BodyKind::Length(length),
        None => BodyKind::CloseDelimited,
    })
}

/// Whether the connection may carry another message after this one: HTTP/1.1 unless
/// `Connection: close`, HTTP/1.0 only with `Connection: keep-alive`.
#[must_use]
pub fn keep_alive(version: Version, headers: &Headers) -> bool {
    if headers.has_token("connection", "close") {
        return false;
    }
    match version {
        Version::Http11 => true,
        Version::Http10 => headers.has_token("connection", "keep-alive"),
    }
}
