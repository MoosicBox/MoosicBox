//! Hosts (URL Standard section 3).

use std::fmt;

use crate::idna;
use crate::percent::{self, EncodeSet};

/// A parsed host.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Host {
    /// A domain: ASCII, lowercase, after IDNA processing.
    Domain(String),
    /// An IPv4 address as a 32-bit number.
    Ipv4(u32),
    /// An IPv6 address as eight 16-bit pieces.
    Ipv6([u16; 8]),
    /// An opaque host (non-special schemes), percent-encoded.
    Opaque(String),
    /// The empty host.
    Empty,
}

/// A host borrowed from a [`crate::Url`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostRef<'a> {
    /// A domain.
    Domain(&'a str),
    /// An IPv4 address.
    Ipv4(u32),
    /// An IPv6 address.
    Ipv6([u16; 8]),
    /// An opaque host.
    Opaque(&'a str),
    /// The empty host.
    Empty,
}

impl HostRef<'_> {
    /// Converts to an owned [`Host`].
    #[must_use]
    pub fn to_owned_host(self) -> Host {
        match self {
            Self::Domain(d) => Host::Domain(d.to_string()),
            Self::Ipv4(a) => Host::Ipv4(a),
            Self::Ipv6(a) => Host::Ipv6(a),
            Self::Opaque(o) => Host::Opaque(o.to_string()),
            Self::Empty => Host::Empty,
        }
    }
}

/// Host-parsing failures (the URL Standard's failure validation errors).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostError {
    /// `[` without a matching `]`, or a malformed IPv6 address.
    InvalidIpv6,
    /// A malformed IPv4 address in a domain that ends in a number.
    InvalidIpv4,
    /// UTS #46 processing failed, or the result was empty.
    DomainToAscii,
    /// A forbidden host or domain code point.
    ForbiddenCodePoint,
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidIpv6 => "invalid IPv6 address",
            Self::InvalidIpv4 => "invalid IPv4 address",
            Self::DomainToAscii => "invalid domain (IDNA processing failed)",
            Self::ForbiddenCodePoint => "forbidden host code point",
        })
    }
}

impl std::error::Error for HostError {}

/// Whether `c` is a forbidden host code point.
#[must_use]
pub const fn is_forbidden_host_code_point(c: char) -> bool {
    matches!(
        c,
        '\0' | '\t'
            | '\n'
            | '\r'
            | ' '
            | '#'
            | '/'
            | ':'
            | '<'
            | '>'
            | '?'
            | '@'
            | '['
            | '\\'
            | ']'
            | '^'
            | '|'
    )
}

/// Whether `c` is a forbidden domain code point.
#[must_use]
pub const fn is_forbidden_domain_code_point(c: char) -> bool {
    is_forbidden_host_code_point(c) || matches!(c, '\0'..='\u{1F}' | '%' | '\u{7F}')
}

impl Host {
    /// The host parser: parses `input` as a host of a special URL (`is_opaque == false`)
    /// or of a non-special URL (`is_opaque == true`).
    ///
    /// # Errors
    ///
    /// * [`HostError`] when the host parser returns failure.
    pub fn parse(input: &str, is_opaque: bool) -> Result<Self, HostError> {
        if let Some(rest) = input.strip_prefix('[') {
            let inner = rest.strip_suffix(']').ok_or(HostError::InvalidIpv6)?;
            return parse_ipv6(inner)
                .map(Self::Ipv6)
                .ok_or(HostError::InvalidIpv6);
        }
        if is_opaque {
            return parse_opaque(input).map(|s| {
                if s.is_empty() {
                    Self::Empty
                } else {
                    Self::Opaque(s)
                }
            });
        }
        let domain = percent::decode_utf8_lossy(input);
        let ascii = domain_to_ascii(&domain)?;
        if ends_in_a_number(&ascii) {
            return parse_ipv4(&ascii)
                .map(Self::Ipv4)
                .ok_or(HostError::InvalidIpv4);
        }
        Ok(Self::Domain(ascii))
    }

    /// Borrows this host.
    #[must_use]
    pub fn as_ref(&self) -> HostRef<'_> {
        match self {
            Self::Domain(d) => HostRef::Domain(d),
            Self::Ipv4(a) => HostRef::Ipv4(*a),
            Self::Ipv6(a) => HostRef::Ipv6(*a),
            Self::Opaque(o) => HostRef::Opaque(o),
            Self::Empty => HostRef::Empty,
        }
    }
}

impl fmt::Display for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.as_ref(), f)
    }
}

impl fmt::Display for HostRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = String::new();
        serialize_host(&mut s, *self);
        f.write_str(&s)
    }
}

/// The host serializer, appending to `out`.
pub fn serialize_host(out: &mut String, host: HostRef<'_>) {
    match host {
        HostRef::Domain(s) | HostRef::Opaque(s) => out.push_str(s),
        HostRef::Ipv4(a) => serialize_ipv4(out, a),
        HostRef::Ipv6(p) => {
            out.push('[');
            serialize_ipv6(out, &p);
            out.push(']');
        }
        HostRef::Empty => {}
    }
}

/// The "domain parser" with `beStrict` false: ASCII input is lowercased (for web
/// compatibility, whatever UTS #46 would say); other input goes through UTS #46 `ToASCII`.
///
/// # Errors
///
/// * [`HostError::DomainToAscii`] when UTS #46 `ToASCII` fails or yields the empty string.
/// * [`HostError::ForbiddenCodePoint`] when the result has a forbidden domain code point.
pub fn domain_to_ascii(domain: &str) -> Result<String, HostError> {
    let result = if domain.is_ascii() {
        domain.to_ascii_lowercase()
    } else {
        idna::to_ascii(domain).ok_or(HostError::DomainToAscii)?
    };
    if result.is_empty() {
        return Err(HostError::DomainToAscii);
    }
    if result.chars().any(is_forbidden_domain_code_point) {
        return Err(HostError::ForbiddenCodePoint);
    }
    Ok(result)
}

fn parse_opaque(input: &str) -> Result<String, HostError> {
    if input.chars().any(is_forbidden_host_code_point) {
        return Err(HostError::ForbiddenCodePoint);
    }
    Ok(percent::encode(input, EncodeSet::C0_CONTROL).into_owned())
}

fn ends_in_a_number(input: &str) -> bool {
    let mut parts = input.rsplit('.');
    let mut last = parts.next().unwrap_or("");
    if last.is_empty() {
        if !input.contains('.') {
            return false;
        }
        last = parts.next().unwrap_or("");
    }
    if !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    parse_ipv4_number(last).is_some()
}

/// The IPv4 number parser: the value, saturating at `u64::MAX`.
fn parse_ipv4_number(mut input: &str) -> Option<u64> {
    if input.is_empty() {
        return None;
    }
    let mut radix = 10;
    if input.len() >= 2 && (input.starts_with("0x") || input.starts_with("0X")) {
        input = &input[2..];
        radix = 16;
    } else if input.len() >= 2 && input.starts_with('0') {
        input = &input[1..];
        radix = 8;
    }
    if input.is_empty() {
        return Some(0);
    }
    let mut value: u64 = 0;
    for c in input.chars() {
        let d = c.to_digit(radix)?;
        value = value
            .saturating_mul(u64::from(radix))
            .saturating_add(u64::from(d));
    }
    Some(value)
}

/// The IPv4 parser.
fn parse_ipv4(input: &str) -> Option<u32> {
    let mut parts: Vec<&str> = input.split('.').collect();
    if parts.last() == Some(&"") && parts.len() > 1 {
        parts.pop();
    }
    if parts.len() > 4 {
        return None;
    }
    let mut numbers = [0u64; 4];
    for (i, part) in parts.iter().enumerate() {
        numbers[i] = parse_ipv4_number(part)?;
    }
    let count = parts.len();
    if numbers[..count - 1].iter().any(|&n| n > 255) {
        return None;
    }
    let last = numbers[count - 1];
    if last >= 256u64.pow(u32::try_from(5 - count).ok()?) {
        return None;
    }
    let mut ipv4 = last;
    for (i, &n) in numbers[..count - 1].iter().enumerate() {
        ipv4 += n * 256u64.pow(u32::try_from(3 - i).ok()?);
    }
    u32::try_from(ipv4).ok()
}

fn serialize_ipv4(out: &mut String, addr: u32) {
    use std::fmt::Write as _;
    let [a, b, c, d] = addr.to_be_bytes();
    let _ = write!(out, "{a}.{b}.{c}.{d}");
}

/// The IPv6 parser.
fn parse_ipv6(input: &str) -> Option<[u16; 8]> {
    let input: Vec<char> = input.chars().collect();
    let c = |p: usize| input.get(p).copied();
    let mut address = [0u16; 8];
    let mut piece_index = 0usize;
    let mut compress: Option<usize> = None;
    let mut pointer = 0usize;
    if c(pointer) == Some(':') {
        if c(pointer + 1) != Some(':') {
            return None;
        }
        pointer += 2;
        piece_index += 1;
        compress = Some(piece_index);
    }
    while c(pointer).is_some() {
        if piece_index == 8 {
            return None;
        }
        if c(pointer) == Some(':') {
            if compress.is_some() {
                return None;
            }
            pointer += 1;
            piece_index += 1;
            compress = Some(piece_index);
            continue;
        }
        let mut value: u32 = 0;
        let mut length = 0;
        while length < 4
            && let Some(d) = c(pointer).and_then(|ch| ch.to_digit(16))
        {
            value = value * 0x10 + d;
            pointer += 1;
            length += 1;
        }
        if c(pointer) == Some('.') {
            if length == 0 {
                return None;
            }
            pointer -= length;
            if piece_index > 6 {
                return None;
            }
            let mut numbers_seen = 0;
            while c(pointer).is_some() {
                let mut ipv4_piece: Option<u32> = None;
                if numbers_seen > 0 {
                    if c(pointer) == Some('.') && numbers_seen < 4 {
                        pointer += 1;
                    } else {
                        return None;
                    }
                }
                if !c(pointer).is_some_and(|ch| ch.is_ascii_digit()) {
                    return None;
                }
                while let Some(d) = c(pointer).and_then(|ch| ch.to_digit(10)) {
                    match ipv4_piece {
                        None => ipv4_piece = Some(d),
                        Some(0) => return None,
                        Some(v) => ipv4_piece = Some(v * 10 + d),
                    }
                    if ipv4_piece.is_some_and(|v| v > 255) {
                        return None;
                    }
                    pointer += 1;
                }
                let piece = u16::try_from(ipv4_piece?).ok()?;
                address[piece_index] = address[piece_index] * 0x100 + piece;
                numbers_seen += 1;
                if numbers_seen == 2 || numbers_seen == 4 {
                    piece_index += 1;
                }
            }
            if numbers_seen != 4 {
                return None;
            }
            break;
        } else if c(pointer) == Some(':') {
            pointer += 1;
            c(pointer)?;
        } else if c(pointer).is_some() {
            return None;
        }
        address[piece_index] = u16::try_from(value).ok()?;
        piece_index += 1;
    }
    if let Some(compress) = compress {
        let mut swaps = piece_index - compress;
        piece_index = 7;
        while piece_index != 0 && swaps > 0 {
            address.swap(piece_index, compress + swaps - 1);
            piece_index -= 1;
            swaps -= 1;
        }
    } else if piece_index != 8 {
        return None;
    }
    Some(address)
}

fn serialize_ipv6(out: &mut String, address: &[u16; 8]) {
    use std::fmt::Write as _;
    // Find the first longest run of two or more zero pieces.
    let mut compress: Option<(usize, usize)> = None;
    let mut i = 0;
    while i < 8 {
        if address[i] == 0 {
            let start = i;
            while i < 8 && address[i] == 0 {
                i += 1;
            }
            let len = i - start;
            if len >= 2 && compress.is_none_or(|(_, l)| len > l) {
                compress = Some((start, len));
            }
        } else {
            i += 1;
        }
    }
    let mut ignore0 = false;
    for (index, &piece) in address.iter().enumerate() {
        if ignore0 && piece == 0 {
            continue;
        }
        ignore0 = false;
        if compress.is_some_and(|(start, _)| start == index) {
            out.push_str(if index == 0 { "::" } else { ":" });
            ignore0 = true;
            continue;
        }
        let _ = write!(out, "{piece:x}");
        if index != 7 {
            out.push(':');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv4() {
        assert_eq!(parse_ipv4("0x7f.1"), Some(0x7f00_0001));
        assert_eq!(parse_ipv4("4294967295"), Some(u32::MAX));
        assert_eq!(parse_ipv4("4294967296"), None);
        assert_eq!(parse_ipv4("1.2.3.4."), Some(0x0102_0304));
        assert!(ends_in_a_number("foo.09"));
        assert!(!ends_in_a_number("foo.bar"));
    }

    #[test]
    fn ipv6() {
        let a = parse_ipv6("::1").unwrap();
        let mut s = String::new();
        serialize_ipv6(&mut s, &a);
        assert_eq!(s, "::1");
        let a = parse_ipv6("1:0:0:2::3:0").unwrap();
        let mut s = String::new();
        serialize_ipv6(&mut s, &a);
        assert_eq!(s, "1::2:0:0:3:0");
        assert!(parse_ipv6("::ffff:1.2.3.4").is_some());
        assert!(parse_ipv6("1:2").is_none());
    }
}
