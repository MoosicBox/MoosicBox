//! Absolute URLs for HTTP and WebSocket requests (RFC 3986, with the normalisation
//! browsers and the WHATWG URL standard apply to these schemes).

use std::{
    fmt,
    net::{Ipv4Addr, Ipv6Addr},
};

use crate::Error;

/// A URL scheme this crate can request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scheme {
    /// `http`
    Http,
    /// `https`
    Https,
    /// `ws`
    Ws,
    /// `wss`
    Wss,
}

impl Scheme {
    /// The scheme's name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::Ws => "ws",
            Self::Wss => "wss",
        }
    }

    /// The port used when the URL names none.
    #[must_use]
    pub const fn default_port(self) -> u16 {
        match self {
            Self::Http | Self::Ws => 80,
            Self::Https | Self::Wss => 443,
        }
    }

    /// Whether the scheme runs over TLS.
    #[must_use]
    pub const fn is_secure(self) -> bool {
        matches!(self, Self::Https | Self::Wss)
    }

    fn parse(name: &str) -> Result<Self, Error> {
        match name.to_ascii_lowercase().as_str() {
            "http" => Ok(Self::Http),
            "https" => Ok(Self::Https),
            "ws" => Ok(Self::Ws),
            "wss" => Ok(Self::Wss),
            _ => Err(Error::UnsupportedScheme),
        }
    }
}

/// A URL host.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Host {
    /// A registered name, lowercased.
    Domain(String),
    /// An IPv4 address.
    Ipv4(Ipv4Addr),
    /// An IPv6 address (written in brackets).
    Ipv6(Ipv6Addr),
}

impl fmt::Display for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Domain(name) => f.write_str(name),
            Self::Ipv4(address) => write!(f, "{address}"),
            Self::Ipv6(address) => write!(f, "[{address}]"),
        }
    }
}

/// An absolute `http`, `https`, `ws` or `wss` URL.
///
/// Parsing normalises like a browser: the scheme and domain are lowercased, a default
/// port is dropped, dot segments are removed, an empty path becomes `/`, and characters
/// outside the URL grammar (including non-ASCII) are percent-encoded. Hosts must be ASCII;
/// internationalised domain names must already be in their `xn--` form.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Url {
    scheme: Scheme,
    username: String,
    password: Option<String>,
    host: Host,
    port: Option<u16>,
    path: String,
    query: Option<String>,
    fragment: Option<String>,
}

const fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

const fn is_sub_delim(byte: u8) -> bool {
    matches!(
        byte,
        b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'='
    )
}

/// Percent-encode every byte of `input` that `keep` rejects; existing `%XX` escapes are
/// kept. Whitespace and control characters are errors, not encoded.
fn encode(input: &str, keep: impl Fn(u8) -> bool) -> Result<String, Error> {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'%' {
            if bytes.len() > index + 2
                && bytes[index + 1].is_ascii_hexdigit()
                && bytes[index + 2].is_ascii_hexdigit()
            {
                out.push_str(&input[index..index + 3]);
                index += 3;
                continue;
            }
            out.push_str("%25");
        } else if byte.is_ascii_control() || byte == b' ' {
            return Err(Error::InvalidUrl);
        } else if keep(byte) {
            out.push(char::from(byte));
        } else {
            push_escape(&mut out, byte);
        }
        index += 1;
    }
    Ok(out)
}

fn push_escape(out: &mut String, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push('%');
    out.push(char::from(HEX[usize::from(byte >> 4)]));
    out.push(char::from(HEX[usize::from(byte & 15)]));
}

const fn path_char(byte: u8) -> bool {
    is_unreserved(byte) || is_sub_delim(byte) || matches!(byte, b':' | b'@' | b'/')
}

const fn query_char(byte: u8) -> bool {
    path_char(byte) || byte == b'?'
}

/// Encode one `application/x-www-form-urlencoded` component.
fn form_encode(value: &str, out: &mut String) {
    for byte in value.bytes() {
        match byte {
            b' ' => out.push('+'),
            b if b.is_ascii_alphanumeric() || matches!(b, b'*' | b'-' | b'.' | b'_') => {
                out.push(char::from(b));
            }
            b => push_escape(out, b),
        }
    }
}

/// RFC 3986 section 5.2.4.
fn remove_dot_segments(path: &str) -> String {
    let mut output: Vec<&str> = Vec::new();
    let segments: Vec<&str> = path.split('/').collect();
    let last = segments.len() - 1;
    for (index, segment) in segments.iter().enumerate() {
        let lower = segment.to_ascii_lowercase();
        let dot = *segment == "." || lower == "%2e";
        let dot_dot = matches!(lower.as_str(), ".." | ".%2e" | "%2e." | "%2e%2e");
        if dot || dot_dot {
            if dot_dot && output.len() > 1 {
                output.pop();
            }
            if index == last {
                // A trailing `.` or `..` leaves a directory: keep the slash.
                output.push("");
            }
        } else {
            output.push(segment);
        }
    }
    let joined = output.join("/");
    if joined.starts_with('/') {
        joined
    } else {
        format!("/{joined}")
    }
}

fn parse_host(host: &str) -> Result<Host, Error> {
    if let Some(inner) = host.strip_prefix('[') {
        let inner = inner.strip_suffix(']').ok_or(Error::InvalidHost)?;
        return inner
            .parse::<Ipv6Addr>()
            .map(Host::Ipv6)
            .map_err(|_| Error::InvalidHost);
    }
    if host.is_empty() || !host.is_ascii() {
        return Err(Error::InvalidHost);
    }
    let host = host.to_ascii_lowercase();
    if host
        .bytes()
        .any(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_')))
    {
        return Err(Error::InvalidHost);
    }
    // A name whose last label is numeric must be an IPv4 address (WHATWG URL).
    let last = host.trim_end_matches('.').rsplit('.').next().unwrap_or("");
    if !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()) {
        return host
            .trim_end_matches('.')
            .parse::<Ipv4Addr>()
            .map(Host::Ipv4)
            .map_err(|_| Error::InvalidHost);
    }
    Ok(Host::Domain(host))
}

impl Url {
    /// Parse an absolute URL.
    ///
    /// # Errors
    ///
    /// * [`Error::InvalidUrl`] if it is not an absolute URL with an authority, or holds
    ///   whitespace or control characters
    /// * [`Error::UnsupportedScheme`] for schemes other than http, https, ws and wss
    /// * [`Error::InvalidHost`] / [`Error::InvalidPort`] for a malformed authority
    pub fn parse(input: &str) -> Result<Self, Error> {
        let input = input.trim_matches(|c: char| c.is_ascii_whitespace() || c.is_ascii_control());
        let colon = input.find(':').ok_or(Error::InvalidUrl)?;
        let scheme_name = &input[..colon];
        if scheme_name.is_empty()
            || !scheme_name.as_bytes()[0].is_ascii_alphabetic()
            || !scheme_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return Err(Error::InvalidUrl);
        }
        let scheme = Scheme::parse(scheme_name)?;
        let rest = input[colon + 1..]
            .strip_prefix("//")
            .ok_or(Error::InvalidUrl)?;
        Self::parse_authority_and_rest(scheme, rest)
    }

    fn parse_authority_and_rest(scheme: Scheme, rest: &str) -> Result<Self, Error> {
        let (rest, fragment) = match rest.split_once('#') {
            Some((rest, fragment)) => (rest, Some(encode(fragment, query_char)?)),
            None => (rest, None),
        };
        let (rest, query) = match rest.split_once('?') {
            Some((rest, query)) => (rest, Some(encode(query, query_char)?)),
            None => (rest, None),
        };
        let authority_end = rest.find('/').unwrap_or(rest.len());
        let (authority, path) = rest.split_at(authority_end);
        let (userinfo, host_port) = authority.rfind('@').map_or((None, authority), |at| {
            (Some(&authority[..at]), &authority[at + 1..])
        });
        let (username, password) = match userinfo {
            Some(info) => match info.split_once(':') {
                Some((user, pass)) => (
                    encode(user, |b| is_unreserved(b) || is_sub_delim(b))?,
                    Some(encode(pass, |b| is_unreserved(b) || is_sub_delim(b))?),
                ),
                None => (encode(info, |b| is_unreserved(b) || is_sub_delim(b))?, None),
            },
            None => (String::new(), None),
        };
        let (host, port) = if host_port.starts_with('[') {
            let close = host_port.find(']').ok_or(Error::InvalidHost)?;
            let after = &host_port[close + 1..];
            let port = match after {
                "" => None,
                _ => Some(after.strip_prefix(':').ok_or(Error::InvalidHost)?),
            };
            (&host_port[..=close], port)
        } else {
            match host_port.rsplit_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (host_port, None),
            }
        };
        let host = parse_host(host)?;
        let port = match port {
            None | Some("") => None,
            Some(port) => {
                if !port.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(Error::InvalidPort);
                }
                let port = port.parse::<u16>().map_err(|_| Error::InvalidPort)?;
                (port != scheme.default_port()).then_some(port)
            }
        };
        let path = if path.is_empty() {
            "/".to_owned()
        } else {
            remove_dot_segments(&encode(path, path_char)?)
        };
        Ok(Self {
            scheme,
            username,
            password,
            host,
            port,
            path,
            query,
            fragment,
        })
    }

    /// Resolve a reference (absolute or relative, as in a `Location` field) against this
    /// URL (RFC 3986 section 5.2).
    ///
    /// # Errors
    ///
    /// * As [`Url::parse`], for the resolved URL
    pub fn join(&self, reference: &str) -> Result<Self, Error> {
        let reference =
            reference.trim_matches(|c: char| c.is_ascii_whitespace() || c.is_ascii_control());
        // A reference with a scheme is absolute.
        if let Some(colon) = reference.find(':')
            && reference[..colon]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
            && reference
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
            && !reference[..colon].contains('/')
        {
            return Self::parse(reference);
        }
        if let Some(rest) = reference.strip_prefix("//") {
            return Self::parse_authority_and_rest(self.scheme, rest);
        }
        let (reference, fragment) = match reference.split_once('#') {
            Some((rest, fragment)) => (rest, Some(encode(fragment, query_char)?)),
            None => (reference, None),
        };
        let (path, query) = match reference.split_once('?') {
            Some((path, query)) => (path, Some(encode(query, query_char)?)),
            None => (reference, None),
        };
        let mut url = self.clone();
        url.fragment = fragment;
        if path.is_empty() {
            if query.is_some() {
                url.query = query;
            }
            return Ok(url);
        }
        let path = encode(path, path_char)?;
        url.path = if path.starts_with('/') {
            remove_dot_segments(&path)
        } else {
            let directory = &self.path[..=self.path.rfind('/').unwrap_or(0)];
            remove_dot_segments(&format!("{directory}{path}"))
        };
        url.query = query;
        Ok(url)
    }

    /// The scheme.
    #[must_use]
    pub const fn scheme(&self) -> Scheme {
        self.scheme
    }

    /// The same URL with another scheme: `http`/`https` and `ws`/`wss` share their
    /// default ports, so the port is kept as written.
    #[must_use]
    pub fn with_scheme(&self, scheme: Scheme) -> Self {
        let mut url = self.clone();
        let port = url.port_or_default();
        url.scheme = scheme;
        url.port = (port != scheme.default_port()).then_some(port);
        url
    }

    /// The host.
    #[must_use]
    pub const fn host(&self) -> &Host {
        &self.host
    }

    /// The host as text: a domain, an IPv4 address, or an IPv6 address without brackets.
    #[must_use]
    pub fn host_str(&self) -> String {
        match &self.host {
            Host::Domain(name) => name.clone(),
            Host::Ipv4(address) => address.to_string(),
            Host::Ipv6(address) => address.to_string(),
        }
    }

    /// The port named in the URL, if it is not the scheme's default.
    #[must_use]
    pub const fn port(&self) -> Option<u16> {
        self.port
    }

    /// The port to connect to.
    #[must_use]
    pub fn port_or_default(&self) -> u16 {
        self.port.unwrap_or_else(|| self.scheme.default_port())
    }

    /// The username, percent-encoded; empty if none.
    #[must_use]
    pub fn username(&self) -> &str {
        &self.username
    }

    /// The password, percent-encoded.
    #[must_use]
    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }

    /// The path, starting with `/`.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The query, without `?`.
    #[must_use]
    pub fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }

    /// The fragment, without `#`.
    #[must_use]
    pub fn fragment(&self) -> Option<&str> {
        self.fragment.as_deref()
    }

    /// Replace the path. It is encoded and normalised as in [`Url::parse`].
    ///
    /// # Errors
    ///
    /// * [`Error::InvalidUrl`] if it holds whitespace or control characters
    pub fn set_path(&mut self, path: &str) -> Result<(), Error> {
        let path = encode(path, path_char)?;
        self.path = if path.starts_with('/') {
            remove_dot_segments(&path)
        } else {
            remove_dot_segments(&format!("/{path}"))
        };
        Ok(())
    }

    /// Replace the query (`None` removes it).
    ///
    /// # Errors
    ///
    /// * [`Error::InvalidUrl`] if it holds whitespace or control characters
    pub fn set_query(&mut self, query: Option<&str>) -> Result<(), Error> {
        self.query = query.map(|q| encode(q, query_char)).transpose()?;
        Ok(())
    }

    /// Append `name=value` to the query, form-encoded.
    pub fn append_query_pair(&mut self, name: &str, value: &str) {
        let query = self.query.get_or_insert_with(String::new);
        if !query.is_empty() {
            query.push('&');
        }
        form_encode(name, query);
        query.push('=');
        form_encode(value, query);
    }

    /// Remove the fragment.
    pub fn clear_fragment(&mut self) {
        self.fragment = None;
    }

    /// The request target for an origin-form request: path and query.
    #[must_use]
    pub fn request_target(&self) -> String {
        self.query.as_ref().map_or_else(
            || self.path.clone(),
            |query| format!("{}?{query}", self.path),
        )
    }

    /// The `Host` field value: the host and any non-default port.
    #[must_use]
    pub fn authority(&self) -> String {
        self.port.map_or_else(
            || self.host.to_string(),
            |port| format!("{}:{port}", self.host),
        )
    }

    /// Whether two URLs have the same origin: scheme, host and port.
    #[must_use]
    pub fn same_origin(&self, other: &Self) -> bool {
        self.scheme == other.scheme
            && self.host == other.host
            && self.port_or_default() == other.port_or_default()
    }

    /// Whether the host is `localhost` or a loopback address.
    #[must_use]
    pub fn is_loopback(&self) -> bool {
        match &self.host {
            Host::Domain(name) => name == "localhost" || name.ends_with(".localhost"),
            Host::Ipv4(address) => address.is_loopback(),
            Host::Ipv6(address) => address.is_loopback(),
        }
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://", self.scheme.as_str())?;
        if !self.username.is_empty() || self.password.is_some() {
            f.write_str(&self.username)?;
            if let Some(password) = &self.password {
                write!(f, ":{password}")?;
            }
            f.write_str("@")?;
        }
        write!(f, "{}{}", self.authority(), self.path)?;
        if let Some(query) = &self.query {
            write!(f, "?{query}")?;
        }
        if let Some(fragment) = &self.fragment {
            write!(f, "#{fragment}")?;
        }
        Ok(())
    }
}

impl std::str::FromStr for Url {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::parse(input)
    }
}
