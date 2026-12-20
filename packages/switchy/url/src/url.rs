//! The URL type: one serialized string plus component offsets.

use std::fmt::{self, Write as _};
use std::str::FromStr;

use crate::host::{Host, HostRef, serialize_host};
use crate::parser::{self, ParseError, Record, State};
use crate::percent::{EncodeSet, encode_into};
use crate::search_params::{UrlSearchParams, form_urlencoded_parse};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum HostKind {
    None,
    Domain,
    Ipv4(u32),
    Ipv6([u16; 8]),
    Opaque,
    Empty,
}

/// A URL as defined by the WHATWG URL Standard.
///
/// It holds the serialization (the `href`) and the offsets of each component in it, so
/// getters are slices and the URL is one allocation.
///
/// Layout of the serialization:
///
/// ```text
/// scheme ":" [ "//" [ username [ ":" password ] "@" ] host [ ":" port ] ] [ "/." ] path
///        [ "?" query ] [ "#" fragment ]
/// ```
#[derive(Clone)]
pub struct Url {
    serialization: String,
    /// Index of the `:` after the scheme.
    scheme_end: u32,
    /// End of the username (`scheme_end + 3` when empty and there is a host).
    username_end: u32,
    host_start: u32,
    host_end: u32,
    host: HostKind,
    port: Option<u16>,
    path_start: u32,
    query_start: Option<u32>,
    fragment_start: Option<u32>,
    opaque_path: bool,
}

/// An origin (HTML Standard section 7.1.1).
#[derive(Debug, Clone)]
pub enum Origin {
    /// An opaque origin. Two opaque origins are never [`Origin::same_origin`].
    Opaque,
    /// A tuple origin.
    Tuple {
        /// The scheme.
        scheme: String,
        /// The host.
        host: Host,
        /// The port, `None` for the scheme's default.
        port: Option<u16>,
    },
}

impl Origin {
    /// Whether this is an opaque origin.
    #[must_use]
    pub const fn is_opaque(&self) -> bool {
        matches!(self, Self::Opaque)
    }

    /// "Same origin": both tuple origins with equal scheme, host and port.
    #[must_use]
    pub fn same_origin(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Tuple {
                    scheme: scheme_a,
                    host: host_a,
                    port: port_a,
                },
                Self::Tuple {
                    scheme: scheme_b,
                    host: host_b,
                    port: port_b,
                },
            ) => scheme_a == scheme_b && host_a == host_b && port_a == port_b,
            _ => false,
        }
    }

    /// The ASCII serialization of the origin (`"null"` when opaque).
    #[must_use]
    pub fn ascii_serialization(&self) -> String {
        match self {
            Self::Opaque => "null".to_string(),
            Self::Tuple { scheme, host, port } => {
                let mut s = String::with_capacity(scheme.len() + 24);
                s.push_str(scheme);
                s.push_str("://");
                serialize_host(&mut s, host.as_ref());
                if let Some(port) = port {
                    let _ = write!(s, ":{port}");
                }
                s
            }
        }
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.ascii_serialization())
    }
}

/// Offsets are `u32`: a URL longer than 4 GiB is not supported.
#[allow(clippy::cast_possible_truncation)]
const fn idx(i: usize) -> u32 {
    i as u32
}

impl Url {
    /// Parses `input` as an absolute URL.
    ///
    /// # Errors
    ///
    /// * [`ParseError`] when the basic URL parser returns failure.
    pub fn parse(input: &str) -> Result<Self, ParseError> {
        Self::parse_with_base(input, None)
    }

    /// Parses `input` against an optional base URL (`new URL(input, base)`).
    ///
    /// # Errors
    ///
    /// * [`ParseError`] when the basic URL parser returns failure.
    pub fn parse_with_base(input: &str, base: Option<&Self>) -> Result<Self, ParseError> {
        let mut record = Record::default();
        parser::parse(input, base, &mut record, None)?;
        Ok(Self::from_record(&record))
    }

    /// Resolves `input` against this URL.
    ///
    /// # Errors
    ///
    /// * [`ParseError`] when the basic URL parser returns failure.
    pub fn join(&self, input: &str) -> Result<Self, ParseError> {
        Self::parse_with_base(input, Some(self))
    }

    /// `URL.canParse(input, base)`.
    #[must_use]
    pub fn can_parse(input: &str, base: Option<&str>) -> bool {
        base.map_or_else(
            || Self::parse(input).is_ok(),
            |base| Self::parse(base).is_ok_and(|b| b.join(input).is_ok()),
        )
    }

    /// The URL serializer over a record, sized up front so it allocates once.
    fn from_record(r: &Record) -> Self {
        let mut cap = r.scheme.len() + 1 + r.path.len() + 2;
        if let Some(h) = &r.host {
            cap += 2 + r.username.len() + r.password.len() + 2 + 6;
            cap += match h {
                Host::Domain(s) | Host::Opaque(s) => s.len(),
                Host::Ipv4(_) => 15,
                Host::Ipv6(_) => 41,
                Host::Empty => 0,
            };
        }
        cap += r.query.as_ref().map_or(0, |q| q.len() + 1);
        cap += r.fragment.as_ref().map_or(0, |f| f.len() + 1);
        let mut s = String::with_capacity(cap);
        s.push_str(&r.scheme);
        let scheme_end = idx(s.len());
        s.push(':');
        let (username_end, host_start, host_end, host);
        if let Some(h) = &r.host {
            s.push_str("//");
            s.push_str(&r.username);
            username_end = idx(s.len());
            if !r.password.is_empty() {
                s.push(':');
                s.push_str(&r.password);
            }
            if r.includes_credentials() {
                s.push('@');
            }
            host_start = idx(s.len());
            serialize_host(&mut s, h.as_ref());
            host_end = idx(s.len());
            host = match h {
                Host::Domain(_) => HostKind::Domain,
                Host::Ipv4(a) => HostKind::Ipv4(*a),
                Host::Ipv6(a) => HostKind::Ipv6(*a),
                Host::Opaque(_) => HostKind::Opaque,
                Host::Empty => HostKind::Empty,
            };
            if let Some(port) = r.port {
                let _ = write!(s, ":{port}");
            }
        } else {
            username_end = idx(s.len());
            host_start = username_end;
            host_end = username_end;
            host = HostKind::None;
            // A null host with a path whose first segment is empty would otherwise
            // serialize as a scheme-relative URL.
            if !r.opaque_path && r.path.starts_with("//") {
                s.push_str("/.");
            }
        }
        let path_start = idx(s.len());
        s.push_str(&r.path);
        let query_start = r.query.as_ref().map(|q| {
            let start = idx(s.len());
            s.push('?');
            s.push_str(q);
            start
        });
        let fragment_start = r.fragment.as_ref().map(|f| {
            let start = idx(s.len());
            s.push('#');
            s.push_str(f);
            start
        });
        Self {
            serialization: s,
            scheme_end,
            username_end,
            host_start,
            host_end,
            host,
            port: if r.host.is_some() { r.port } else { None },
            path_start,
            query_start,
            fragment_start,
            opaque_path: r.opaque_path,
        }
    }

    fn to_record(&self) -> Record {
        Record {
            scheme: self.scheme().to_string(),
            username: self.username().to_string(),
            password: self.password().to_string(),
            host: self.host().map(HostRef::to_owned_host),
            port: self.port,
            path: self.path().to_string(),
            opaque_path: self.opaque_path,
            query: self.query().map(str::to_string),
            fragment: self.fragment().map(str::to_string),
        }
    }

    fn slice(&self, start: u32, end: u32) -> &str {
        &self.serialization[start as usize..end as usize]
    }

    const fn len_u32(&self) -> u32 {
        idx(self.serialization.len())
    }

    // ---- Getters ---------------------------------------------------------------------

    /// The serialization (`href`).
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.serialization
    }

    /// The serialization (`href`).
    #[must_use]
    pub fn href(&self) -> &str {
        &self.serialization
    }

    /// Consumes the URL, returning its serialization.
    #[must_use]
    pub fn into_string(self) -> String {
        self.serialization
    }

    /// The scheme, without the `:`.
    #[must_use]
    pub fn scheme(&self) -> &str {
        self.slice(0, self.scheme_end)
    }

    /// The `protocol` getter: the scheme followed by `:`.
    #[must_use]
    pub fn protocol(&self) -> &str {
        self.slice(0, self.scheme_end + 1)
    }

    /// Whether the scheme is special (`ftp`, `file`, `http`, `https`, `ws`, `wss`).
    #[must_use]
    pub fn is_special(&self) -> bool {
        parser::is_special(self.scheme())
    }

    /// The username (percent-encoded).
    #[must_use]
    pub fn username(&self) -> &str {
        if self.host == HostKind::None {
            ""
        } else {
            self.slice(self.scheme_end + 3, self.username_end)
        }
    }

    /// The password (percent-encoded).
    #[must_use]
    pub fn password(&self) -> &str {
        if self.host != HostKind::None
            && self
                .serialization
                .as_bytes()
                .get(self.username_end as usize)
                == Some(&b':')
        {
            self.slice(self.username_end + 1, self.host_start - 1)
        } else {
            ""
        }
    }

    /// The host, or `None` when the URL has a null host.
    #[must_use]
    pub fn host(&self) -> Option<HostRef<'_>> {
        let text = self.slice(self.host_start, self.host_end);
        Some(match self.host {
            HostKind::None => return None,
            HostKind::Domain => HostRef::Domain(text),
            HostKind::Ipv4(a) => HostRef::Ipv4(a),
            HostKind::Ipv6(a) => HostRef::Ipv6(a),
            HostKind::Opaque => HostRef::Opaque(text),
            HostKind::Empty => HostRef::Empty,
        })
    }

    /// The `hostname` getter: the serialized host, or `""`.
    #[must_use]
    pub fn hostname(&self) -> &str {
        self.slice(self.host_start, self.host_end)
    }

    /// The `host` getter: the serialized host and port, or `""`.
    #[must_use]
    pub fn host_str(&self) -> &str {
        let end = if self.host == HostKind::None {
            self.host_end
        } else {
            self.path_start
        };
        self.slice(self.host_start, end)
    }

    /// The port, `None` when null (including when it is the scheme's default).
    #[must_use]
    pub const fn port(&self) -> Option<u16> {
        self.port
    }

    /// The port, or the scheme's default port.
    #[must_use]
    pub fn port_or_known_default(&self) -> Option<u16> {
        self.port.or_else(|| parser::default_port(self.scheme()))
    }

    /// The `port` getter: the port as a string, or `""`.
    #[must_use]
    pub fn port_str(&self) -> &str {
        if self.port.is_some() {
            self.slice(self.host_end + 1, self.path_start)
        } else {
            ""
        }
    }

    fn path_end(&self) -> u32 {
        self.query_start
            .or(self.fragment_start)
            .unwrap_or_else(|| self.len_u32())
    }

    /// The path (`pathname` getter): an opaque path, or `/`-prefixed segments.
    #[must_use]
    pub fn path(&self) -> &str {
        self.slice(self.path_start, self.path_end())
    }

    /// The `pathname` getter.
    #[must_use]
    pub fn pathname(&self) -> &str {
        self.path()
    }

    /// The path segments, or `None` for an opaque path.
    #[must_use]
    pub fn path_segments(&self) -> Option<std::str::Split<'_, char>> {
        if self.opaque_path {
            return None;
        }
        let path = self.path();
        Some(path.strip_prefix('/').unwrap_or(path).split('/'))
    }

    /// Whether the URL has an opaque path (a "cannot-be-a-base" URL).
    #[must_use]
    pub const fn has_opaque_path(&self) -> bool {
        self.opaque_path
    }

    /// The query without the `?`, or `None` when null.
    #[must_use]
    pub fn query(&self) -> Option<&str> {
        let start = self.query_start?;
        let end = self.fragment_start.unwrap_or_else(|| self.len_u32());
        Some(self.slice(start + 1, end))
    }

    /// The `search` getter: `""` when the query is null or empty, else `?` + query.
    #[must_use]
    pub fn search(&self) -> &str {
        self.query_start.map_or("", |start| {
            let end = self.fragment_start.unwrap_or_else(|| self.len_u32());
            let s = self.slice(start, end);
            if s.len() == 1 { "" } else { s }
        })
    }

    /// The fragment without the `#`, or `None` when null.
    #[must_use]
    pub fn fragment(&self) -> Option<&str> {
        let start = self.fragment_start?;
        Some(&self.serialization[start as usize + 1..])
    }

    /// The `hash` getter: `""` when the fragment is null or empty, else `#` + fragment.
    #[must_use]
    pub fn hash(&self) -> &str {
        match self.fragment_start {
            Some(start) if start as usize + 1 < self.serialization.len() => {
                &self.serialization[start as usize..]
            }
            _ => "",
        }
    }

    /// The serialization without the fragment ("exclude fragment").
    #[must_use]
    pub fn without_fragment(&self) -> &str {
        let end = self
            .fragment_start
            .map_or(self.serialization.len(), |f| f as usize);
        &self.serialization[..end]
    }

    /// The URL's origin.
    #[must_use]
    pub fn origin(&self) -> Origin {
        match self.scheme() {
            "blob" => {
                // Blob URL entries are not modelled; the path is parsed instead.
                match Self::parse(self.path()) {
                    Ok(inner) if matches!(inner.scheme(), "http" | "https" | "file") => {
                        inner.origin()
                    }
                    _ => Origin::Opaque,
                }
            }
            "ftp" | "http" | "https" | "ws" | "wss" => Origin::Tuple {
                scheme: self.scheme().to_string(),
                host: self.host().map_or(Host::Empty, HostRef::to_owned_host),
                port: self.port,
            },
            _ => Origin::Opaque,
        }
    }

    /// The query parsed as `application/x-www-form-urlencoded` (the initial
    /// `searchParams` list).
    #[must_use]
    pub fn search_params(&self) -> UrlSearchParams {
        self.query().map_or_else(UrlSearchParams::new, |q| {
            UrlSearchParams::from_pairs(form_urlencoded_parse(q.as_bytes()))
        })
    }

    // ---- Setters ---------------------------------------------------------------------

    fn apply(&mut self, input: &str, state: State, prepare: impl FnOnce(&mut Record)) {
        let mut record = self.to_record();
        prepare(&mut record);
        // A failure keeps whatever the parser changed before it, as the standard does.
        let _ = parser::parse(input, None, &mut record, Some(state));
        *self = Self::from_record(&record);
    }

    fn update(&mut self, change: impl FnOnce(&mut Record)) {
        let mut record = self.to_record();
        change(&mut record);
        *self = Self::from_record(&record);
    }

    /// The `href` setter.
    ///
    /// # Errors
    ///
    /// * [`ParseError`] when `value` does not parse; the URL is unchanged.
    pub fn set_href(&mut self, value: &str) -> Result<(), ParseError> {
        *self = Self::parse(value)?;
        Ok(())
    }

    /// The `protocol` setter.
    pub fn set_protocol(&mut self, value: &str) {
        let mut input = String::with_capacity(value.len() + 1);
        input.push_str(value);
        input.push(':');
        self.apply(&input, State::SchemeStart, |_| {});
    }

    /// "Cannot have a username/password/port": null or empty host, or `file`.
    fn cannot_have_credentials_or_port(&self) -> bool {
        matches!(self.host, HostKind::None | HostKind::Empty) || self.scheme() == "file"
    }

    /// The `username` setter.
    pub fn set_username(&mut self, value: &str) {
        if self.cannot_have_credentials_or_port() {
            return;
        }
        self.update(|r| {
            r.username.clear();
            encode_into(&mut r.username, value, EncodeSet::USERINFO);
        });
    }

    /// The `password` setter.
    pub fn set_password(&mut self, value: &str) {
        if self.cannot_have_credentials_or_port() {
            return;
        }
        self.update(|r| {
            r.password.clear();
            encode_into(&mut r.password, value, EncodeSet::USERINFO);
        });
    }

    /// The `host` setter.
    pub fn set_host(&mut self, value: &str) {
        if self.opaque_path {
            return;
        }
        self.apply(value, State::Host, |_| {});
    }

    /// The `hostname` setter.
    pub fn set_hostname(&mut self, value: &str) {
        if self.opaque_path {
            return;
        }
        self.apply(value, State::Hostname, |_| {});
    }

    /// The `port` setter (`""` clears the port).
    pub fn set_port(&mut self, value: &str) {
        if self.cannot_have_credentials_or_port() {
            return;
        }
        if value.is_empty() {
            self.update(|r| r.port = None);
        } else {
            self.apply(value, State::Port, |_| {});
        }
    }

    /// The `pathname` setter.
    pub fn set_pathname(&mut self, value: &str) {
        if self.opaque_path {
            return;
        }
        self.apply(value, State::PathStart, |r| r.path.clear());
    }

    /// The `search` setter.
    pub fn set_search(&mut self, value: &str) {
        if value.is_empty() {
            self.update(|r| r.query = None);
            return;
        }
        let input = value.strip_prefix('?').unwrap_or(value);
        self.apply(input, State::Query, |r| r.query = Some(String::new()));
    }

    /// The `hash` setter.
    pub fn set_hash(&mut self, value: &str) {
        if value.is_empty() {
            self.update(|r| r.fragment = None);
            return;
        }
        let input = value.strip_prefix('#').unwrap_or(value);
        self.apply(input, State::Fragment, |r| r.fragment = Some(String::new()));
    }

    /// Replaces the query with `params` serialized (the `URLSearchParams` update steps):
    /// an empty list sets the query to null.
    pub fn set_search_params(&mut self, params: &UrlSearchParams) {
        let serialized = params.to_string();
        self.update(|r| {
            r.query = if serialized.is_empty() {
                None
            } else {
                Some(serialized)
            };
        });
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.serialization)
    }
}

impl fmt::Debug for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Url").field(&self.serialization).finish()
    }
}

impl PartialEq for Url {
    fn eq(&self, other: &Self) -> bool {
        self.serialization == other.serialization
    }
}

impl Eq for Url {}

impl PartialOrd for Url {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Url {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.serialization.cmp(&other.serialization)
    }
}

impl std::hash::Hash for Url {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.serialization.hash(state);
    }
}

impl AsRef<str> for Url {
    fn as_ref(&self) -> &str {
        &self.serialization
    }
}

impl FromStr for Url {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<&str> for Url {
    type Error = ParseError;

    fn try_from(s: &str) -> Result<Self, Self::Error> {
        Self::parse(s)
    }
}

impl From<Url> for String {
    fn from(url: Url) -> Self {
        url.serialization
    }
}
