//! Case folding (`CaseFolding.txt`): full (statuses C and F) and simple (C and S).

use std::borrow::Cow;

use crate::Mapping;
use crate::normalize::{Encoding, Utf8, Utf16};
use crate::props::fold;

/// The full case folding (statuses C + F) of `c`, as an iterator of one to three `char`s.
///
/// ```
/// use switchy_unicode_normalization::case_fold_char;
///
/// assert_eq!(case_fold_char('A').collect::<String>(), "a");
/// assert_eq!(case_fold_char('\u{df}').collect::<String>(), "ss");
/// ```
#[must_use]
pub fn case_fold_char(c: char) -> Mapping {
    match fold(c as u32) {
        None => Mapping::single(c),
        Some((_, Some(full))) => Mapping::from_str(full),
        Some((simple, None)) => Mapping::single(char::from_u32(simple).unwrap_or(c)),
    }
}

/// The simple case folding (statuses C + S) of `c`: always one `char`. This is the folding
/// ECMAScript regular expressions use with the `u` and `v` flags.
///
/// ```
/// use switchy_unicode_normalization::simple_case_fold;
///
/// assert_eq!(simple_case_fold('A'), 'a');
/// assert_eq!(simple_case_fold('\u{1e9e}'), '\u{df}');
/// ```
#[must_use]
pub fn simple_case_fold(c: char) -> char {
    fold(c as u32).map_or(c, |(simple, _)| char::from_u32(simple).unwrap_or(c))
}

fn case_fold_generic<E: Encoding>(s: &E::Slice, simple: bool) -> Option<E::Buf> {
    let mut out: Option<E::Buf> = None;
    let mut copied = 0;
    for (pos, cp) in E::iter(s) {
        if cp < 0x41 || (0x5B..0xB5).contains(&cp) {
            continue;
        }
        let Some((simple_fold, full)) = fold(cp) else {
            continue;
        };
        let len = E::len(s);
        let o = out.get_or_insert_with(|| E::with_capacity(len + len / 8 + 4));
        E::push_slice(o, E::sub(s, copied..pos));
        match full {
            Some(full) if !simple => {
                for c in full.chars() {
                    E::push_cp(o, c as u32);
                }
            }
            _ => E::push_cp(o, simple_fold),
        }
        copied = pos + E::cp_len(cp);
    }
    out.map(|mut o| {
        E::push_slice(&mut o, E::sub(s, copied..E::len(s)));
        o
    })
}

/// Applies full case folding (C + F) to `s`. Borrows `s` when nothing changes.
///
/// ```
/// use switchy_unicode_normalization::case_fold;
///
/// assert_eq!(case_fold("Stra\u{df}e"), "strasse");
/// assert!(matches!(case_fold("already"), std::borrow::Cow::Borrowed(_)));
/// ```
#[must_use]
pub fn case_fold(s: &str) -> Cow<'_, str> {
    case_fold_generic::<Utf8>(s, false).map_or(Cow::Borrowed(s), Cow::Owned)
}

/// Applies simple case folding (C + S) to `s`. Borrows `s` when nothing changes.
#[must_use]
pub fn simple_case_fold_str(s: &str) -> Cow<'_, str> {
    case_fold_generic::<Utf8>(s, true).map_or(Cow::Borrowed(s), Cow::Owned)
}

/// Applies full case folding (C + F) to UTF-16 text; lone surrogates are kept.
#[must_use]
pub fn case_fold_utf16(s: &[u16]) -> Cow<'_, [u16]> {
    case_fold_generic::<Utf16>(s, false).map_or(Cow::Borrowed(s), Cow::Owned)
}

/// Applies simple case folding (C + S) to UTF-16 text; lone surrogates are kept.
#[must_use]
pub fn simple_case_fold_utf16(s: &[u16]) -> Cow<'_, [u16]> {
    case_fold_generic::<Utf16>(s, true).map_or(Cow::Borrowed(s), Cow::Owned)
}
