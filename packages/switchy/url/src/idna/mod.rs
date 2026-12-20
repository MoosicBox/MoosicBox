//! UTS #46 IDNA compatibility processing with the URL Standard's settings.
//!
//! The flags are fixed to what "domain to ASCII" uses: `CheckHyphens=false`,
//! `CheckBidi=true`, `CheckJoiners=true`, `UseSTD3ASCIIRules=false`,
//! `Transitional_Processing=false`, `VerifyDnsLength=false`, `IgnoreInvalidPunycode=false`.

mod punycode;
#[allow(clippy::large_stack_arrays)]
mod tables;

use std::cmp::Ordering;

use switchy_unicode_normalization::{canonical_combining_class, is_nfc, nfc};

use tables::{BIDI_CLASSES, IDNA_MAPPING_DATA, IDNA_RANGES, JOINING_TYPES, MARKS};

/// The Unicode version of the IDNA tables (normalization comes from
/// `switchy_unicode_normalization`, at the same version).
pub const UNICODE_VERSION: &str = "18.0.0";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Valid,
    Ignored,
    Mapped(&'static str),
    Deviation,
    Disallowed,
}

fn status(c: char) -> Status {
    let cp = c as u32;
    let i = match IDNA_RANGES.binary_search_by_key(&cp, |&(first, _)| first) {
        Ok(i) => i,
        Err(i) => i - 1,
    };
    let packed = IDNA_RANGES[i].1;
    match packed >> 28 {
        0 => Status::Valid,
        1 => Status::Ignored,
        2 => {
            let len = ((packed >> 20) & 0xFF) as usize;
            let offset = (packed & 0xF_FFFF) as usize;
            Status::Mapped(&IDNA_MAPPING_DATA[offset..offset + len])
        }
        3 => Status::Deviation,
        _ => Status::Disallowed,
    }
}

fn range_lookup<T: Copy>(table: &[(u32, u32, T)], c: char) -> Option<T> {
    let cp = c as u32;
    table
        .binary_search_by(|&(first, last, _)| {
            if last < cp {
                Ordering::Less
            } else if first > cp {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        })
        .ok()
        .map(|i| table[i].2)
}

fn is_mark(c: char) -> bool {
    let cp = c as u32;
    cp >= 0x300
        && MARKS
            .binary_search_by(|&(first, last)| {
                if last < cp {
                    Ordering::Less
                } else if first > cp {
                    Ordering::Greater
                } else {
                    Ordering::Equal
                }
            })
            .is_ok()
}

// Bidi class indexes, as emitted by the generator.
const L: u8 = 0;
const R: u8 = 1;
const AL: u8 = 2;
const EN: u8 = 3;
const ES: u8 = 4;
const ET: u8 = 5;
const AN: u8 = 6;
const CS: u8 = 7;
const NSM: u8 = 8;
const BN: u8 = 9;
const ON: u8 = 13;

fn bidi_class(c: char) -> u8 {
    if c.is_ascii_alphabetic() {
        return L;
    }
    range_lookup(BIDI_CLASSES, c).unwrap_or(L)
}

// Joining type indexes, as emitted by the generator.
const JT_D: u8 = 1;
const JT_L: u8 = 2;
const JT_R: u8 = 3;
const JT_T: u8 = 4;

fn joining_type(c: char) -> u8 {
    range_lookup(JOINING_TYPES, c).unwrap_or(0)
}

const VIRAMA: u8 = 9;

/// UTS #46 section 4 step 1 and 2: map, then normalize to NFC. Disallowed code points
/// are kept; validation rejects them.
fn map(input: &str, out: &mut Vec<char>) {
    out.clear();
    let mut mapped = String::with_capacity(input.len());
    for c in input.chars() {
        match status(c) {
            Status::Valid | Status::Deviation | Status::Disallowed => mapped.push(c),
            Status::Ignored => {}
            Status::Mapped(s) => mapped.push_str(s),
        }
    }
    out.extend(nfc(&mapped).chars());
}

/// RFC 5892 Appendix A.1 and A.2 (`ContextJ`).
fn check_joiners(label: &[char]) -> bool {
    for (i, &c) in label.iter().enumerate() {
        if c != '\u{200C}' && c != '\u{200D}' {
            continue;
        }
        if i > 0 && canonical_combining_class(label[i - 1]) == VIRAMA {
            continue;
        }
        if c == '\u{200D}' {
            return false;
        }
        // ZWNJ: (Joining_Type:{L,D})(Joining_Type:T)* ZWNJ (Joining_Type:T)*(Joining_Type:{R,D})
        let before = label[..i]
            .iter()
            .rev()
            .map(|&c| joining_type(c))
            .find(|&t| t != JT_T);
        let after = label[i + 1..]
            .iter()
            .map(|&c| joining_type(c))
            .find(|&t| t != JT_T);
        let ok_before = matches!(before, Some(JT_L | JT_D));
        let ok_after = matches!(after, Some(JT_R | JT_D));
        if !(ok_before && ok_after) {
            return false;
        }
    }
    true
}

/// RFC 5893 section 2, rules 1-6.
fn check_bidi_label(label: &[char]) -> bool {
    let Some(&first) = label.first() else {
        return true;
    };
    let first = bidi_class(first);
    // Rule 1.
    let rtl = match first {
        L => false,
        R | AL => true,
        _ => return false,
    };
    // Last character that is not NSM.
    let last = label
        .iter()
        .rev()
        .map(|&c| bidi_class(c))
        .find(|&b| b != NSM);
    if rtl {
        // Rule 2.
        let mut european_number = false;
        let mut arabic_number = false;
        for &c in label {
            match bidi_class(c) {
                R | AL | ES | CS | ET | ON | BN | NSM => {}
                EN => european_number = true,
                AN => arabic_number = true,
                _ => return false,
            }
        }
        // Rule 3.
        if !matches!(last, Some(R | AL | EN | AN)) {
            return false;
        }
        // Rule 4.
        !(european_number && arabic_number)
    } else {
        // Rule 5.
        for &c in label {
            if !matches!(bidi_class(c), L | EN | ES | CS | ET | ON | BN | NSM) {
                return false;
            }
        }
        // Rule 6.
        matches!(last, Some(L | EN))
    }
}

fn is_rtl_label(label: &[char]) -> bool {
    label
        .iter()
        .any(|&c| !c.is_ascii() && matches!(bidi_class(c), R | AL | AN))
}

/// UTS #46 section 4.1 validity criteria (Nontransitional, flags as in the module docs),
/// except the Bidi rule, which needs the whole domain.
fn valid_label(label: &[char]) -> bool {
    // 4. Without CheckHyphens the label must not begin with "xn--".
    if label.len() >= 4 && label[..4] == ['x', 'n', '-', '-'] {
        return false;
    }
    // 6. Must not begin with a combining mark.
    if label.first().is_some_and(|&c| is_mark(c)) {
        return false;
    }
    // 5 and 7. No FULL STOP; each code point valid or deviation.
    for &c in label {
        if c == '.' {
            return false;
        }
        if c.is_ascii() {
            continue;
        }
        if !matches!(status(c), Status::Valid | Status::Deviation) {
            return false;
        }
    }
    // 8. ContextJ.
    check_joiners(label)
}

/// One label after processing: its code points (decoded, for a Punycode label).
struct Label {
    chars: Vec<char>,
}

/// UTS #46 `Processing` (section 4) on `input`; returns the labels or `None` on error.
fn process(input: &str) -> Option<Vec<Label>> {
    let mut mapped = Vec::with_capacity(input.len());
    map(input, &mut mapped);
    let mut error = false;
    let mut labels = Vec::new();
    let mut decoded = Vec::new();
    for raw in mapped.split(|&c| c == '.') {
        if raw.len() >= 4 && raw[0] == 'x' && raw[1] == 'n' && raw[2] == '-' && raw[3] == '-' {
            if raw.iter().any(|c| !c.is_ascii()) {
                error = true;
                labels.push(Label {
                    chars: raw.to_vec(),
                });
                continue;
            }
            let ascii: String = raw[4..].iter().collect();
            if !punycode::decode(&ascii, &mut decoded)
                || decoded.is_empty()
                || decoded.iter().all(char::is_ascii)
            {
                error = true;
                labels.push(Label {
                    chars: raw.to_vec(),
                });
                continue;
            }
            if !is_nfc(&decoded.iter().collect::<String>()) || !valid_label(&decoded) {
                error = true;
            }
            labels.push(Label {
                chars: decoded.clone(),
            });
        } else {
            if !valid_label(raw) {
                error = true;
            }
            labels.push(Label {
                chars: raw.to_vec(),
            });
        }
    }
    // CheckBidi: applies when the domain is a Bidi domain name.
    if !error && labels.iter().any(|l| is_rtl_label(&l.chars)) {
        error = labels.iter().any(|l| !check_bidi_label(&l.chars));
    }
    if error { None } else { Some(labels) }
}

/// UTS #46 `ToASCII` with the URL Standard's flags. Returns `None` on any error.
#[must_use]
pub fn to_ascii(input: &str) -> Option<String> {
    // Fast path: ASCII without Punycode labels only needs lowercasing (the mapping of
    // ASCII is the identity except for A-Z, and ASCII has no Bidi or joiner concerns).
    if input.is_ascii()
        && !input
            .split('.')
            .any(|l| l.len() >= 4 && l[..4].eq_ignore_ascii_case("xn--"))
    {
        return Some(input.to_ascii_lowercase());
    }
    let labels = process(input)?;
    let mut out = String::with_capacity(input.len() + 8);
    for (i, label) in labels.iter().enumerate() {
        if i > 0 {
            out.push('.');
        }
        if label.chars.iter().all(char::is_ascii) {
            out.extend(label.chars.iter());
        } else {
            out.push_str("xn--");
            if !punycode::encode(&label.chars, &mut out) {
                return None;
            }
        }
    }
    Some(out)
}

/// UTS #46 `ToUnicode` with the URL Standard's flags: the processed domain and whether
/// an error was recorded (labels that failed are left as they were after mapping).
#[must_use]
pub fn to_unicode(input: &str) -> (String, bool) {
    process(input).map_or_else(
        || {
            let mut mapped = Vec::new();
            map(input, &mut mapped);
            (mapped.into_iter().collect(), true)
        },
        |labels| {
            let mut out = String::with_capacity(input.len());
            for (i, label) in labels.iter().enumerate() {
                if i > 0 {
                    out.push('.');
                }
                out.extend(label.chars.iter());
            }
            (out, false)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_matches_unicode_version() {
        assert_eq!(
            UNICODE_VERSION,
            switchy_unicode_normalization::UNICODE_VERSION
        );
    }

    #[test]
    fn basics() {
        assert_eq!(to_ascii("Fa\u{df}.de").as_deref(), Some("xn--fa-hia.de"));
        assert_eq!(to_ascii("EXAMPLE.com").as_deref(), Some("example.com"));
        assert_eq!(to_ascii("xn--").as_deref(), None);
        assert_eq!(to_ascii("\u{fffd}").as_deref(), None);
        assert_eq!(
            to_unicode("xn--fa-hia.de"),
            ("fa\u{df}.de".to_string(), false)
        );
    }
}
