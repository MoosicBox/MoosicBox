//! Percent-encoding (URL Standard section 1.3).

use std::borrow::Cow;

/// A percent-encode set: the ASCII bytes it encodes. Bytes above 0x7E are always encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodeSet(u128);

const fn with(mut bits: u128, bytes: &[u8]) -> u128 {
    let mut i = 0;
    while i < bytes.len() {
        bits |= 1 << bytes[i];
        i += 1;
    }
    bits
}

const C0: u128 = ((1 << 0x20) - 1) | (1 << 0x7F);
const FRAGMENT: u128 = with(C0, b" \"<>`");
const QUERY: u128 = with(C0, b" \"#<>");
const SPECIAL_QUERY: u128 = with(QUERY, b"'");
const PATH: u128 = with(QUERY, b"?^`{}");
const USERINFO: u128 = with(PATH, b"/:;=@[\\]|");
const COMPONENT: u128 = with(USERINFO, b"$%&+,");
const FORM: u128 = with(COMPONENT, b"!'()~");

impl EncodeSet {
    /// The C0 control percent-encode set: C0 controls and code points above U+007E.
    pub const C0_CONTROL: Self = Self(C0);
    /// The fragment percent-encode set.
    pub const FRAGMENT: Self = Self(FRAGMENT);
    /// The query percent-encode set.
    pub const QUERY: Self = Self(QUERY);
    /// The special-query percent-encode set (query plus `'`).
    pub const SPECIAL_QUERY: Self = Self(SPECIAL_QUERY);
    /// The path percent-encode set.
    pub const PATH: Self = Self(PATH);
    /// The userinfo percent-encode set.
    pub const USERINFO: Self = Self(USERINFO);
    /// The component percent-encode set (used by `encodeURIComponent`-like APIs).
    pub const COMPONENT: Self = Self(COMPONENT);
    /// The `application/x-www-form-urlencoded` percent-encode set.
    pub const FORM_URLENCODED: Self = Self(FORM);

    /// Whether `byte` is in the set.
    #[must_use]
    pub const fn contains(self, byte: u8) -> bool {
        byte > 0x7E || self.0 & (1 << byte) != 0
    }
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// Appends `%XX` for `byte`.
pub(crate) fn push_byte(out: &mut String, byte: u8) {
    out.push('%');
    out.push(HEX[usize::from(byte >> 4)] as char);
    out.push(HEX[usize::from(byte & 0xF)] as char);
}

/// Appends `input` UTF-8 percent-encoded with `set` to `out`.
pub fn encode_into(out: &mut String, input: &str, set: EncodeSet) {
    let bytes = input.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if set.contains(b) {
            if start < i {
                out.push_str(&input[start..i]);
            }
            push_byte(out, b);
            start = i + 1;
        }
    }
    // Every non-ASCII byte is in every set, so a non-empty unencoded run always starts
    // and ends on character boundaries.
    if start < bytes.len() {
        out.push_str(&input[start..]);
    }
}

/// Appends one code point UTF-8 percent-encoded with `set`.
pub(crate) fn encode_char_into(out: &mut String, c: char, set: EncodeSet) {
    if c.is_ascii() && !set.contains(c as u8) {
        out.push(c);
    } else {
        let mut buf = [0; 4];
        for &b in c.encode_utf8(&mut buf).as_bytes() {
            push_byte(out, b);
        }
    }
}

/// UTF-8 percent-encodes `input` with `set`, borrowing when nothing needs encoding.
#[must_use]
pub fn encode(input: &str, set: EncodeSet) -> Cow<'_, str> {
    if input.bytes().any(|b| set.contains(b)) {
        let mut out = String::with_capacity(input.len() + 8);
        encode_into(&mut out, input, set);
        Cow::Owned(out)
    } else {
        Cow::Borrowed(input)
    }
}

const fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decodes `input`: each `%XX` with two hex digits becomes that byte; anything
/// else is copied.
#[must_use]
pub fn decode(input: &[u8]) -> Cow<'_, [u8]> {
    if !input.contains(&b'%') {
        return Cow::Borrowed(input);
    }
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let b = input[i];
        if b == b'%'
            && i + 2 < input.len()
            && let (Some(h), Some(l)) = (hex_value(input[i + 1]), hex_value(input[i + 2]))
        {
            out.push(h << 4 | l);
            i += 3;
            continue;
        }
        out.push(b);
        i += 1;
    }
    Cow::Owned(out)
}

/// Percent-decodes `input` and decodes the bytes as UTF-8, replacing invalid sequences
/// with U+FFFD ("UTF-8 decode without BOM").
#[must_use]
pub fn decode_utf8_lossy(input: &str) -> Cow<'_, str> {
    match decode(input.as_bytes()) {
        Cow::Borrowed(_) => Cow::Borrowed(input),
        Cow::Owned(bytes) => match String::from_utf8(bytes) {
            Ok(s) => Cow::Owned(s),
            Err(e) => Cow::Owned(String::from_utf8_lossy(e.as_bytes()).into_owned()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets() {
        assert!(EncodeSet::PATH.contains(b'?'));
        assert!(!EncodeSet::QUERY.contains(b'?'));
        assert!(EncodeSet::USERINFO.contains(b'|'));
        assert!(EncodeSet::FORM_URLENCODED.contains(b'~'));
        assert!(!EncodeSet::FORM_URLENCODED.contains(b'*'));
        assert_eq!(encode("a b\u{e9}", EncodeSet::PATH), "a%20b%C3%A9");
        assert_eq!(&*decode(b"%41%4g%"), b"A%4g%");
        assert_eq!(decode_utf8_lossy("%C3%A9%FF"), "\u{e9}\u{fffd}");
    }
}
