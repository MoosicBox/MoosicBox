//! The basic URL parser (URL Standard section 4.4).

use std::fmt;

use crate::Url;
use crate::host::{Host, HostError};
use crate::percent::{EncodeSet, encode_char_into, encode_into};

/// Why parsing failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    /// A relative URL with no base URL.
    RelativeUrlWithoutBase,
    /// A relative URL whose base has an opaque path (and the input is not a fragment).
    RelativeUrlWithOpaqueBase,
    /// A special URL with an empty host, or credentials with no host.
    MissingHost,
    /// The host parser failed.
    InvalidHost(HostError),
    /// The port is not a number below 65536.
    InvalidPort,
    /// A state-override parse (a setter) rejected its input.
    Rejected,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RelativeUrlWithoutBase => f.write_str("relative URL without a base"),
            Self::RelativeUrlWithOpaqueBase => {
                f.write_str("relative URL with a base that has an opaque path")
            }
            Self::MissingHost => f.write_str("missing host"),
            Self::InvalidHost(e) => write!(f, "invalid host: {e}"),
            Self::InvalidPort => f.write_str("invalid port"),
            Self::Rejected => f.write_str("input rejected"),
        }
    }
}

impl std::error::Error for ParseError {}

impl From<HostError> for ParseError {
    fn from(e: HostError) -> Self {
        Self::InvalidHost(e)
    }
}

/// Parser states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    SchemeStart,
    Scheme,
    NoScheme,
    SpecialRelativeOrAuthority,
    PathOrAuthority,
    Relative,
    RelativeSlash,
    SpecialAuthoritySlashes,
    SpecialAuthorityIgnoreSlashes,
    Authority,
    Host,
    Hostname,
    Port,
    File,
    FileSlash,
    FileHost,
    PathStart,
    Path,
    OpaquePath,
    Query,
    Fragment,
}

/// A URL record with owned components; the parser's working form.
#[derive(Debug, Clone, Default)]
pub struct Record {
    pub scheme: String,
    pub username: String,
    pub password: String,
    pub host: Option<Host>,
    pub port: Option<u16>,
    /// The path: an opaque path string, or each segment prefixed with `/`.
    pub path: String,
    pub opaque_path: bool,
    pub query: Option<String>,
    pub fragment: Option<String>,
}

/// The default port of a special scheme.
#[must_use]
pub fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

/// Whether `scheme` is special.
#[must_use]
pub fn is_special(scheme: &str) -> bool {
    matches!(scheme, "ftp" | "file" | "http" | "https" | "ws" | "wss")
}

/// Whether `s` is exactly a Windows drive letter (`normalized` requires `:`).
const fn is_windows_drive_letter(s: &str, normalized: bool) -> bool {
    let b = s.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && (b[1] == b':' || (!normalized && b[1] == b'|'))
}

/// Whether the code points `s` start with a Windows drive letter.
const fn starts_with_windows_drive_letter(s: &[char]) -> bool {
    s.len() >= 2
        && s[0].is_ascii_alphabetic()
        && (s[1] == ':' || s[1] == '|')
        && (s.len() == 2 || matches!(s[2], '/' | '\\' | '?' | '#'))
}

fn is_single_dot(s: &str) -> bool {
    s == "." || s.eq_ignore_ascii_case("%2e")
}

fn is_double_dot(s: &str) -> bool {
    matches!(s.len(), 2 | 4 | 6)
        && (s == ".."
            || s.eq_ignore_ascii_case(".%2e")
            || s.eq_ignore_ascii_case("%2e.")
            || s.eq_ignore_ascii_case("%2e%2e"))
}

impl Record {
    pub fn is_special(&self) -> bool {
        is_special(&self.scheme)
    }

    pub const fn includes_credentials(&self) -> bool {
        !self.username.is_empty() || !self.password.is_empty()
    }

    fn path_segment_count(&self) -> usize {
        self.path.bytes().filter(|&b| b == b'/').count()
    }

    pub fn first_segment(&self) -> Option<&str> {
        let rest = self.path.strip_prefix('/')?;
        Some(rest.split('/').next().unwrap_or(""))
    }

    fn push_segment(&mut self, segment: &str) {
        self.path.push('/');
        self.path.push_str(segment);
    }

    fn shorten_path(&mut self) {
        if self.scheme == "file"
            && self.path_segment_count() == 1
            && self
                .first_segment()
                .is_some_and(|s| is_windows_drive_letter(s, true))
        {
            return;
        }
        if let Some(i) = self.path.rfind('/') {
            self.path.truncate(i);
        }
    }

    fn copy_authority_from(&mut self, base: &Url) {
        self.username = base.username().to_string();
        self.password = base.password().to_string();
        self.host = base.host().map(crate::HostRef::to_owned_host);
        self.port = base.port();
    }
}

/// Runs the basic URL parser on `input`. Without `state_override`, `url` should be a
/// fresh [`Record`]; with it, `url` is modified in place (and keeps any modifications
/// made before a failure, as the setters require).
#[allow(clippy::too_many_lines, clippy::cognitive_complexity)]
pub fn parse(
    input: &str,
    base: Option<&Url>,
    url: &mut Record,
    state_override: Option<State>,
) -> Result<(), ParseError> {
    let mut trimmed = input;
    if state_override.is_none() {
        trimmed = trimmed.trim_matches(|c: char| c <= ' ');
    }
    let input: Vec<char> = trimmed
        .chars()
        .filter(|&c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let len = input.len();

    let mut state = state_override.unwrap_or(State::SchemeStart);
    let mut buffer = String::new();
    let mut at_sign_seen = false;
    let mut inside_brackets = false;
    let mut password_token_seen = false;
    let mut pointer: isize = 0;

    loop {
        #[allow(clippy::cast_sign_loss)]
        let p = pointer as usize;
        let c: Option<char> = if pointer >= 0 {
            input.get(p).copied()
        } else {
            None
        };
        let remaining = |n: usize| -> Option<char> { input.get(p + n).copied() };

        match state {
            State::SchemeStart => {
                if let Some(ch) = c.filter(char::is_ascii_alphabetic) {
                    buffer.push(ch.to_ascii_lowercase());
                    state = State::Scheme;
                } else if state_override.is_none() {
                    state = State::NoScheme;
                    pointer -= 1;
                } else {
                    return Err(ParseError::Rejected);
                }
            }
            State::Scheme => {
                if let Some(ch) = c.filter(|ch| ch.is_ascii_alphanumeric() || "+-.".contains(*ch)) {
                    buffer.push(ch.to_ascii_lowercase());
                } else if c == Some(':') {
                    if state_override.is_some() {
                        if url.is_special() != is_special(&buffer) {
                            return Ok(());
                        }
                        if (url.includes_credentials() || url.port.is_some()) && buffer == "file" {
                            return Ok(());
                        }
                        if url.scheme == "file" && url.host == Some(Host::Empty) {
                            return Ok(());
                        }
                    }
                    url.scheme = std::mem::take(&mut buffer);
                    if state_override.is_some() {
                        if url.port.is_some() && url.port == default_port(&url.scheme) {
                            url.port = None;
                        }
                        return Ok(());
                    }
                    if url.scheme == "file" {
                        state = State::File;
                    } else if url.is_special() && base.is_some_and(|b| b.scheme() == url.scheme) {
                        state = State::SpecialRelativeOrAuthority;
                    } else if url.is_special() {
                        state = State::SpecialAuthoritySlashes;
                    } else if remaining(1) == Some('/') {
                        state = State::PathOrAuthority;
                        pointer += 1;
                    } else {
                        url.path.clear();
                        url.opaque_path = true;
                        state = State::OpaquePath;
                    }
                } else if state_override.is_none() {
                    buffer.clear();
                    state = State::NoScheme;
                    pointer = -1;
                } else {
                    return Err(ParseError::Rejected);
                }
            }
            State::NoScheme => {
                let Some(base) = base else {
                    return Err(ParseError::RelativeUrlWithoutBase);
                };
                if base.has_opaque_path() {
                    if c != Some('#') {
                        return Err(ParseError::RelativeUrlWithOpaqueBase);
                    }
                    url.scheme = base.scheme().to_string();
                    url.path = base.path().to_string();
                    url.opaque_path = true;
                    url.query = base.query().map(str::to_string);
                    url.fragment = Some(String::new());
                    state = State::Fragment;
                } else if base.scheme() != "file" {
                    state = State::Relative;
                    pointer -= 1;
                } else {
                    state = State::File;
                    pointer -= 1;
                }
            }
            State::SpecialRelativeOrAuthority => {
                if c == Some('/') && remaining(1) == Some('/') {
                    state = State::SpecialAuthorityIgnoreSlashes;
                    pointer += 1;
                } else {
                    state = State::Relative;
                    pointer -= 1;
                }
            }
            State::PathOrAuthority => {
                if c == Some('/') {
                    state = State::Authority;
                } else {
                    state = State::Path;
                    pointer -= 1;
                }
            }
            State::Relative => {
                let base = base.ok_or(ParseError::RelativeUrlWithoutBase)?;
                url.scheme = base.scheme().to_string();
                if c == Some('/') || (url.is_special() && c == Some('\\')) {
                    state = State::RelativeSlash;
                } else {
                    url.copy_authority_from(base);
                    url.path = base.path().to_string();
                    url.query = base.query().map(str::to_string);
                    if c == Some('?') {
                        url.query = Some(String::new());
                        state = State::Query;
                    } else if c == Some('#') {
                        url.fragment = Some(String::new());
                        state = State::Fragment;
                    } else if c.is_some() {
                        url.query = None;
                        url.shorten_path();
                        state = State::Path;
                        pointer -= 1;
                    }
                }
            }
            State::RelativeSlash => {
                if url.is_special() && matches!(c, Some('/' | '\\')) {
                    state = State::SpecialAuthorityIgnoreSlashes;
                } else if c == Some('/') {
                    state = State::Authority;
                } else {
                    if let Some(base) = base {
                        url.copy_authority_from(base);
                    }
                    state = State::Path;
                    pointer -= 1;
                }
            }
            State::SpecialAuthoritySlashes => {
                state = State::SpecialAuthorityIgnoreSlashes;
                if c == Some('/') && remaining(1) == Some('/') {
                    pointer += 1;
                } else {
                    pointer -= 1;
                }
            }
            State::SpecialAuthorityIgnoreSlashes => {
                if !matches!(c, Some('/' | '\\')) {
                    state = State::Authority;
                    pointer -= 1;
                }
            }
            State::Authority => {
                if c == Some('@') {
                    if at_sign_seen {
                        buffer.insert_str(0, "%40");
                    }
                    at_sign_seen = true;
                    for ch in buffer.chars() {
                        if ch == ':' && !password_token_seen {
                            password_token_seen = true;
                            continue;
                        }
                        let target = if password_token_seen {
                            &mut url.password
                        } else {
                            &mut url.username
                        };
                        encode_char_into(target, ch, EncodeSet::USERINFO);
                    }
                    buffer.clear();
                } else if c.is_none()
                    || matches!(c, Some('/' | '?' | '#'))
                    || (url.is_special() && c == Some('\\'))
                {
                    if at_sign_seen && buffer.is_empty() {
                        return Err(ParseError::MissingHost);
                    }
                    #[allow(clippy::cast_possible_wrap)]
                    let back = buffer.chars().count() as isize + 1;
                    pointer -= back;
                    buffer.clear();
                    state = State::Host;
                } else if let Some(ch) = c {
                    buffer.push(ch);
                }
            }
            State::Host | State::Hostname => {
                if state_override.is_some() && url.scheme == "file" {
                    pointer -= 1;
                    state = State::FileHost;
                } else if c == Some(':') && !inside_brackets {
                    if buffer.is_empty() {
                        return Err(ParseError::MissingHost);
                    }
                    if state_override == Some(State::Hostname) {
                        return Err(ParseError::Rejected);
                    }
                    let host = Host::parse(&buffer, !url.is_special())?;
                    url.host = Some(host);
                    buffer.clear();
                    state = State::Port;
                } else if c.is_none()
                    || matches!(c, Some('/' | '?' | '#'))
                    || (url.is_special() && c == Some('\\'))
                {
                    pointer -= 1;
                    if url.is_special() && buffer.is_empty() {
                        return Err(ParseError::MissingHost);
                    } else if state_override.is_some()
                        && buffer.is_empty()
                        && (url.includes_credentials() || url.port.is_some())
                    {
                        return Err(ParseError::Rejected);
                    }
                    let host = Host::parse(&buffer, !url.is_special())?;
                    url.host = Some(host);
                    buffer.clear();
                    state = State::PathStart;
                    if state_override.is_some() {
                        return Ok(());
                    }
                } else if let Some(ch) = c {
                    if ch == '[' {
                        inside_brackets = true;
                    } else if ch == ']' {
                        inside_brackets = false;
                    }
                    buffer.push(ch);
                }
            }
            State::Port => {
                if let Some(ch) = c.filter(char::is_ascii_digit) {
                    buffer.push(ch);
                } else if c.is_none()
                    || matches!(c, Some('/' | '?' | '#'))
                    || (url.is_special() && c == Some('\\'))
                    || state_override.is_some()
                {
                    if !buffer.is_empty() {
                        let mut port: u32 = 0;
                        for b in buffer.bytes() {
                            port = port * 10 + u32::from(b - b'0');
                            if port > 65535 {
                                return Err(ParseError::InvalidPort);
                            }
                        }
                        let port = u16::try_from(port).map_err(|_| ParseError::InvalidPort)?;
                        url.port = if default_port(&url.scheme) == Some(port) {
                            None
                        } else {
                            Some(port)
                        };
                        buffer.clear();
                        if state_override.is_some() {
                            return Ok(());
                        }
                    }
                    if state_override.is_some() {
                        return Err(ParseError::Rejected);
                    }
                    state = State::PathStart;
                    pointer -= 1;
                } else {
                    return Err(ParseError::InvalidPort);
                }
            }
            State::File => {
                url.scheme = "file".to_string();
                url.host = Some(Host::Empty);
                if matches!(c, Some('/' | '\\')) {
                    state = State::FileSlash;
                } else if let Some(base) = base.filter(|b| b.scheme() == "file") {
                    url.host = base.host().map(crate::HostRef::to_owned_host);
                    url.path = base.path().to_string();
                    url.query = base.query().map(str::to_string);
                    if c == Some('?') {
                        url.query = Some(String::new());
                        state = State::Query;
                    } else if c == Some('#') {
                        url.fragment = Some(String::new());
                        state = State::Fragment;
                    } else if c.is_some() {
                        url.query = None;
                        if starts_with_windows_drive_letter(&input[p..]) {
                            url.path.clear();
                        } else {
                            url.shorten_path();
                        }
                        state = State::Path;
                        pointer -= 1;
                    }
                } else {
                    state = State::Path;
                    pointer -= 1;
                }
            }
            State::FileSlash => {
                if matches!(c, Some('/' | '\\')) {
                    state = State::FileHost;
                } else {
                    if let Some(base) = base.filter(|b| b.scheme() == "file") {
                        url.host = base.host().map(crate::HostRef::to_owned_host);
                        if !starts_with_windows_drive_letter(&input[p.min(len)..]) {
                            let base_path = base.path();
                            if let Some(first) = base_path
                                .strip_prefix('/')
                                .map(|r| r.split('/').next().unwrap_or(""))
                                && is_windows_drive_letter(first, true)
                            {
                                url.push_segment(first);
                            }
                        }
                    }
                    state = State::Path;
                    pointer -= 1;
                }
            }
            State::FileHost => {
                if c.is_none() || matches!(c, Some('/' | '\\' | '?' | '#')) {
                    pointer -= 1;
                    if state_override.is_none() && is_windows_drive_letter(&buffer, false) {
                        // The buffer is kept and used by the path state.
                        state = State::Path;
                    } else if buffer.is_empty() {
                        url.host = Some(Host::Empty);
                        if state_override.is_some() {
                            return Ok(());
                        }
                        state = State::PathStart;
                    } else {
                        let mut host = Host::parse(&buffer, !url.is_special())?;
                        if host == Host::Domain("localhost".to_string()) {
                            host = Host::Empty;
                        }
                        url.host = Some(host);
                        if state_override.is_some() {
                            return Ok(());
                        }
                        buffer.clear();
                        state = State::PathStart;
                    }
                } else if let Some(ch) = c {
                    buffer.push(ch);
                }
            }
            State::PathStart => {
                if url.is_special() {
                    state = State::Path;
                    if !matches!(c, Some('/' | '\\')) {
                        pointer -= 1;
                    }
                } else if state_override.is_none() && c == Some('?') {
                    url.query = Some(String::new());
                    state = State::Query;
                } else if state_override.is_none() && c == Some('#') {
                    url.fragment = Some(String::new());
                    state = State::Fragment;
                } else if c.is_some() {
                    state = State::Path;
                    if c != Some('/') {
                        pointer -= 1;
                    }
                } else if state_override.is_some() && url.host.is_none() {
                    url.push_segment("");
                }
            }
            State::Path => {
                let special = url.is_special();
                let slash = c == Some('/') || (special && c == Some('\\'));
                if c.is_none()
                    || slash
                    || (state_override.is_none() && matches!(c, Some('?' | '#')))
                {
                    if is_double_dot(&buffer) {
                        url.shorten_path();
                        if !slash {
                            url.push_segment("");
                        }
                    } else if is_single_dot(&buffer) {
                        if !slash {
                            url.push_segment("");
                        }
                    } else {
                        if url.scheme == "file"
                            && url.path.is_empty()
                            && is_windows_drive_letter(&buffer, false)
                        {
                            buffer.replace_range(1..2, ":");
                        }
                        url.push_segment(&buffer);
                    }
                    buffer.clear();
                    if c == Some('?') {
                        url.query = Some(String::new());
                        state = State::Query;
                    } else if c == Some('#') {
                        url.fragment = Some(String::new());
                        state = State::Fragment;
                    }
                } else if let Some(ch) = c {
                    encode_char_into(&mut buffer, ch, EncodeSet::PATH);
                }
            }
            State::OpaquePath => match c {
                Some('?') => {
                    url.query = Some(String::new());
                    state = State::Query;
                }
                Some('#') => {
                    url.fragment = Some(String::new());
                    state = State::Fragment;
                }
                Some(' ') => {
                    if matches!(remaining(1), Some('?' | '#')) {
                        url.path.push_str("%20");
                    } else {
                        url.path.push(' ');
                    }
                }
                Some(ch) => encode_char_into(&mut url.path, ch, EncodeSet::C0_CONTROL),
                None => {}
            },
            State::Query => {
                if (state_override.is_none() && c == Some('#')) || c.is_none() {
                    let set = if url.is_special() {
                        EncodeSet::SPECIAL_QUERY
                    } else {
                        EncodeSet::QUERY
                    };
                    encode_into(url.query.get_or_insert_with(String::new), &buffer, set);
                    buffer.clear();
                    if c == Some('#') {
                        url.fragment = Some(String::new());
                        state = State::Fragment;
                    }
                } else if let Some(ch) = c {
                    buffer.push(ch);
                }
            }
            State::Fragment => {
                if let Some(ch) = c {
                    encode_char_into(
                        url.fragment.get_or_insert_with(String::new),
                        ch,
                        EncodeSet::FRAGMENT,
                    );
                }
            }
        }

        if usize::try_from(pointer).is_ok_and(|p| p >= len) {
            break;
        }
        pointer += 1;
    }
    Ok(())
}
