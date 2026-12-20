//! Unicode normalization (UAX #15), owned and dependency-free: NFC, NFD, NFKC and NFKD,
//! quick checks, `toNFKC_Casefold` and case folding.
//!
//! * [`normalize`] / [`nfc`] / [`nfd`] / [`nfkc`] / [`nfkd`] take a `&str` and return a
//!   [`Cow`] that borrows the input when it is already normalized. [`normalize_to`]
//!   appends to a `String`. [`normalize_utf16`] does the same for UTF-16 text (JavaScript
//!   strings), where lone surrogates pass through unchanged.
//! * [`is_normalized`] answers exactly without allocating; [`quick_check`] is the UAX #15
//!   quick check (`Yes`, `No` or `Maybe`) from the `NF*_QC` properties.
//! * [`NormalizeExt`] adapts any `char` iterator ([`Normalizer`]), streaming one segment
//!   at a time.
//! * [`to_nfkc_casefold`] is `toNFKC_Casefold` (case-insensitive identifier matching, IDNA,
//!   `Changes_When_NFKC_Casefolded`); [`case_fold`] and [`simple_case_fold`] are full and
//!   simple case folding from `CaseFolding.txt`.
//! * Character properties: [`canonical_combining_class`], [`quick_check_char`],
//!   [`canonical_decomposition`], [`compatibility_decomposition`], [`compose_pair`].
//!
//! The tables are generated from the Unicode Character Database, version
//! [`UNICODE_VERSION`], and the crate passes all of `NormalizationTest.txt`.
//!
//! ```
//! use switchy_unicode_normalization::{Form, NormalizeExt, is_nfc, nfc, nfd, normalize};
//!
//! assert_eq!(nfc("e\u{301}"), "\u{e9}");
//! assert_eq!(nfd("\u{e9}"), "e\u{301}");
//! assert_eq!(normalize("\u{fb01}", Form::Nfkc), "fi");
//! assert!(is_nfc("caf\u{e9}"));
//! assert_eq!("e\u{301}".chars().nfc().collect::<String>(), "\u{e9}");
//! ```
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod casefold;
mod iter;
mod normalize;
mod props;
#[rustfmt::skip]
mod tables;

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

pub use casefold::{
    case_fold, case_fold_char, case_fold_utf16, simple_case_fold, simple_case_fold_str,
    simple_case_fold_utf16,
};
pub use iter::{NormalizeExt, Normalizer};
use normalize::{Mode, Utf8, Utf16};
use props::{CWKCF, QC_MAYBE, QC_NO};
pub use tables::UNICODE_VERSION;

/// A Unicode normalization form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Form {
    /// Canonical decomposition followed by canonical composition.
    Nfc,
    /// Canonical decomposition.
    Nfd,
    /// Compatibility decomposition followed by canonical composition.
    Nfkc,
    /// Compatibility decomposition.
    Nfkd,
}

impl Form {
    /// The form's name: `"NFC"`, `"NFD"`, `"NFKC"` or `"NFKD"`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Nfc => "NFC",
            Self::Nfd => "NFD",
            Self::Nfkc => "NFKC",
            Self::Nfkd => "NFKD",
        }
    }

    const fn mode(self) -> Mode {
        match self {
            Self::Nfc => Mode::Nfc,
            Self::Nfd => Mode::Nfd,
            Self::Nfkc => Mode::Nfkc,
            Self::Nfkd => Mode::Nfkd,
        }
    }
}

impl fmt::Display for Form {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The error for a string that names no normalization form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownForm;

impl fmt::Display for UnknownForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a normalization form (expected NFC, NFD, NFKC or NFKD)")
    }
}

impl std::error::Error for UnknownForm {}

impl FromStr for Form {
    type Err = UnknownForm;

    /// Parses `"NFC"`, `"NFD"`, `"NFKC"` or `"NFKD"` exactly (as
    /// `String.prototype.normalize` does).
    ///
    /// # Errors
    ///
    /// * [`UnknownForm`] for any other string
    fn from_str(s: &str) -> Result<Self, UnknownForm> {
        match s {
            "NFC" => Ok(Self::Nfc),
            "NFD" => Ok(Self::Nfd),
            "NFKC" => Ok(Self::Nfkc),
            "NFKD" => Ok(Self::Nfkd),
            _ => Err(UnknownForm),
        }
    }
}

/// The result of a quick check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IsNormalized {
    /// Definitely normalized.
    Yes,
    /// Definitely not normalized.
    No,
    /// Undecided by the quick check; use [`is_normalized`].
    Maybe,
}

impl IsNormalized {
    const fn from_qc(qc: u16) -> Self {
        match qc {
            QC_NO => Self::No,
            QC_MAYBE => Self::Maybe,
            _ => Self::Yes,
        }
    }
}

fn cow_str(s: &str, owned: Option<String>) -> Cow<'_, str> {
    owned.map_or(Cow::Borrowed(s), Cow::Owned)
}

fn cow_utf16(s: &[u16], owned: Option<Vec<u16>>) -> Cow<'_, [u16]> {
    owned.map_or(Cow::Borrowed(s), Cow::Owned)
}

/// Normalizes `s` to `form`, borrowing it when it is already normalized.
#[must_use]
pub fn normalize(s: &str, form: Form) -> Cow<'_, str> {
    cow_str(s, normalize::normalize::<Utf8>(s, form.mode()))
}

/// Normalizes `s` to `form`, appending the result to `out`.
pub fn normalize_to(s: &str, form: Form, out: &mut String) {
    normalize::normalize_to::<Utf8>(s, form.mode(), out);
}

/// The NFC form of `s`.
#[must_use]
pub fn nfc(s: &str) -> Cow<'_, str> {
    normalize(s, Form::Nfc)
}

/// The NFD form of `s`.
#[must_use]
pub fn nfd(s: &str) -> Cow<'_, str> {
    normalize(s, Form::Nfd)
}

/// The NFKC form of `s`.
#[must_use]
pub fn nfkc(s: &str) -> Cow<'_, str> {
    normalize(s, Form::Nfkc)
}

/// The NFKD form of `s`.
#[must_use]
pub fn nfkd(s: &str) -> Cow<'_, str> {
    normalize(s, Form::Nfkd)
}

/// Whether `s` is in normalization form `form` (an exact answer, without allocating the
/// normalized string).
#[must_use]
pub fn is_normalized(s: &str, form: Form) -> bool {
    normalize::is_normalized::<Utf8>(s, form.mode())
}

/// Whether `s` is in NFC.
#[must_use]
pub fn is_nfc(s: &str) -> bool {
    is_normalized(s, Form::Nfc)
}

/// Whether `s` is in NFD.
#[must_use]
pub fn is_nfd(s: &str) -> bool {
    is_normalized(s, Form::Nfd)
}

/// Whether `s` is in NFKC.
#[must_use]
pub fn is_nfkc(s: &str) -> bool {
    is_normalized(s, Form::Nfkc)
}

/// Whether `s` is in NFKD.
#[must_use]
pub fn is_nfkd(s: &str) -> bool {
    is_normalized(s, Form::Nfkd)
}

/// The UAX #15 quick check of `s` for `form`.
#[must_use]
pub fn quick_check(s: &str, form: Form) -> IsNormalized {
    IsNormalized::from_qc(normalize::quick_check::<Utf8>(s, form.mode()))
}

/// Normalizes UTF-16 text to `form`, borrowing it when it is already normalized. Lone
/// surrogates are treated as code points that never change or interact.
#[must_use]
pub fn normalize_utf16(s: &[u16], form: Form) -> Cow<'_, [u16]> {
    cow_utf16(s, normalize::normalize::<Utf16>(s, form.mode()))
}

/// Normalizes UTF-16 text to `form`, appending the result to `out`.
pub fn normalize_utf16_to(s: &[u16], form: Form, out: &mut Vec<u16>) {
    normalize::normalize_to::<Utf16>(s, form.mode(), out);
}

/// Whether UTF-16 text is in normalization form `form`.
#[must_use]
pub fn is_normalized_utf16(s: &[u16], form: Form) -> bool {
    normalize::is_normalized::<Utf16>(s, form.mode())
}

/// The UAX #15 quick check of UTF-16 text for `form`.
#[must_use]
pub fn quick_check_utf16(s: &[u16], form: Form) -> IsNormalized {
    IsNormalized::from_qc(normalize::quick_check::<Utf16>(s, form.mode()))
}

/// `toNFKC_Casefold(s)`: each character mapped by the `NFKC_Casefold` property, then NFC.
/// Borrows `s` when nothing changes.
///
/// ```
/// use switchy_unicode_normalization::to_nfkc_casefold;
///
/// assert_eq!(to_nfkc_casefold("\u{2163}\u{ad}Stra\u{df}e"), "ivstrasse");
/// ```
#[must_use]
pub fn to_nfkc_casefold(s: &str) -> Cow<'_, str> {
    cow_str(s, normalize::normalize::<Utf8>(s, Mode::NfkcCasefold))
}

/// `toNFKC_Simple_Casefold(s)`: like [`to_nfkc_casefold`] with simple case folding.
#[must_use]
pub fn to_nfkc_simple_casefold(s: &str) -> Cow<'_, str> {
    cow_str(s, normalize::normalize::<Utf8>(s, Mode::NfkcSimpleCasefold))
}

/// Whether `to_nfkc_casefold(s) == s`.
#[must_use]
pub fn is_nfkc_casefolded(s: &str) -> bool {
    normalize::is_normalized::<Utf8>(s, Mode::NfkcCasefold)
}

/// `toNFKC_Casefold` of UTF-16 text; lone surrogates are kept.
#[must_use]
pub fn to_nfkc_casefold_utf16(s: &[u16]) -> Cow<'_, [u16]> {
    cow_utf16(s, normalize::normalize::<Utf16>(s, Mode::NfkcCasefold))
}

/// `toNFKC_Simple_Casefold` of UTF-16 text; lone surrogates are kept.
#[must_use]
pub fn to_nfkc_simple_casefold_utf16(s: &[u16]) -> Cow<'_, [u16]> {
    cow_utf16(
        s,
        normalize::normalize::<Utf16>(s, Mode::NfkcSimpleCasefold),
    )
}

/// The `Changes_When_NFKC_Casefolded` property of `c`.
#[must_use]
pub fn changes_when_nfkc_casefolded(c: char) -> bool {
    props::props(c as u32) & CWKCF != 0
}

/// The `Canonical_Combining_Class` of `c`.
#[must_use]
pub fn canonical_combining_class(c: char) -> u8 {
    props::ccc(props::props(c as u32))
}

/// The `NFC_QC`, `NFD_QC`, `NFKC_QC` or `NFKD_QC` property of `c`.
#[must_use]
pub fn quick_check_char(c: char, form: Form) -> IsNormalized {
    IsNormalized::from_qc(form.mode().quick_check(props::props(c as u32)))
}

/// The primary composite of `a` followed by `b` (canonical composition of a pair, Hangul
/// included), if there is one.
#[must_use]
pub fn compose_pair(a: char, b: char) -> Option<char> {
    props::compose(a as u32, b as u32).and_then(char::from_u32)
}

/// The full canonical decomposition of `c`, canonically ordered (`c` itself when it has
/// none).
#[must_use]
pub fn canonical_decomposition(c: char) -> Mapping {
    decomposition_of(c, false)
}

/// The full compatibility decomposition of `c`, canonically ordered (`c` itself when it
/// has none).
#[must_use]
pub fn compatibility_decomposition(c: char) -> Mapping {
    decomposition_of(c, true)
}

fn decomposition_of(c: char, compat: bool) -> Mapping {
    let cp = c as u32;
    if props::is_hangul_syllable(cp) {
        let (l, v, t) = props::hangul_decomposition(cp);
        let to_char = |cp| char::from_u32(cp).unwrap_or(c);
        return Mapping {
            inner: MappingInner::Small {
                chars: [to_char(l), to_char(v), to_char(t)],
                pos: 0,
                len: if t == 0 { 2 } else { 3 },
            },
        };
    }
    props::decomposition(cp, compat).map_or_else(|| Mapping::single(c), Mapping::from_str)
}

/// The characters a character maps to: a decomposition or a case folding.
#[derive(Debug, Clone)]
pub struct Mapping {
    inner: MappingInner,
}

#[derive(Debug, Clone)]
enum MappingInner {
    Small { chars: [char; 3], pos: u8, len: u8 },
    Str(std::str::Chars<'static>),
}

impl Mapping {
    const fn single(c: char) -> Self {
        Self {
            inner: MappingInner::Small {
                chars: [c; 3],
                pos: 0,
                len: 1,
            },
        }
    }

    fn from_str(s: &'static str) -> Self {
        Self {
            inner: MappingInner::Str(s.chars()),
        }
    }
}

impl Iterator for Mapping {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        match &mut self.inner {
            MappingInner::Small { chars, pos, len } => {
                if pos < len {
                    *pos += 1;
                    Some(chars[usize::from(*pos - 1)])
                } else {
                    None
                }
            }
            MappingInner::Str(chars) => chars.next(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.inner {
            MappingInner::Small { pos, len, .. } => {
                let n = usize::from(len - pos);
                (n, Some(n))
            }
            MappingInner::Str(chars) => chars.size_hint(),
        }
    }
}

impl std::iter::FusedIterator for Mapping {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrows_normalized_input() {
        assert!(matches!(nfc("abc \u{e9}"), Cow::Borrowed(_)));
        assert!(matches!(nfd("abc e\u{301}"), Cow::Borrowed(_)));
        // A Maybe character that composes with nothing is still borrowed.
        assert!(matches!(nfc("x\u{301}"), Cow::Borrowed(_)));
        assert!(matches!(nfc("e\u{301}"), Cow::Owned(_)));
    }

    #[test]
    fn hangul() {
        assert_eq!(nfc("\u{1100}\u{1161}\u{11a8}"), "\u{ac01}");
        assert_eq!(nfd("\u{ac01}"), "\u{1100}\u{1161}\u{11a8}");
        assert_eq!(nfc("\u{ac00}\u{11a8}"), "\u{ac01}");
        assert_eq!(
            canonical_decomposition('\u{ac00}').collect::<String>(),
            "\u{1100}\u{1161}"
        );
    }

    #[test]
    fn reorders_marks() {
        assert_eq!(nfd("a\u{301}\u{323}"), "a\u{323}\u{301}");
        assert_eq!(nfc("a\u{301}\u{323}"), "\u{1ea1}\u{301}");
        assert_eq!(quick_check("a\u{301}\u{323}", Form::Nfd), IsNormalized::No);
    }

    #[test]
    fn utf16_keeps_lone_surrogates() {
        let s: Vec<u16> = vec![0xD800, u16::from(b'e'), 0x301, 0xDC00];
        assert_eq!(
            normalize_utf16(&s, Form::Nfc).as_ref(),
            [0xD800, 0xE9, 0xDC00]
        );
        let astral: Vec<u16> = "\u{1d15e}".encode_utf16().collect();
        assert_eq!(
            normalize_utf16(&astral, Form::Nfc).as_ref(),
            "\u{1d157}\u{1d165}".encode_utf16().collect::<Vec<_>>()
        );
    }

    #[test]
    fn nfkc_casefold() {
        assert_eq!(to_nfkc_casefold("ABC"), "abc");
        assert_eq!(to_nfkc_casefold("\u{ad}"), "");
        assert_eq!(to_nfkc_casefold("A\u{30a}"), "\u{e5}");
        assert!(is_nfkc_casefolded("\u{e5}"));
        assert!(!is_nfkc_casefolded("\u{c5}"));
        assert_eq!(
            "\u{ad}\u{ad}X".chars().nfkc_casefold().collect::<String>(),
            "x"
        );
    }

    #[test]
    fn form_names() {
        for form in [Form::Nfc, Form::Nfd, Form::Nfkc, Form::Nfkd] {
            assert_eq!(form.name().parse::<Form>(), Ok(form));
        }
        assert_eq!("nfc".parse::<Form>(), Err(UnknownForm));
    }
}
