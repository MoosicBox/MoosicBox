//! [`UnicodeData`] from this crate's own tables (Unicode 16.0, as regex-syntax 0.8.12 ships).

use std::collections::BTreeMap;
use std::sync::OnceLock;

use super::UnicodeData;
use crate::class::UnicodeClass;
use crate::unicode::{self, Query};
use crate::unicode_tables::case_folding_simple::CASE_FOLDING_SIMPLE;

/// Unicode data from this crate's tables.
///
/// Property names are matched as regex 1.x matches them (loosely: case, spaces, `_` and `-`
/// ignored), which accepts some names ECMAScript rejects; there are no properties of strings,
/// and the non-Unicode case mapping is the Rust standard library's.
#[derive(Clone, Copy, Debug, Default)]
pub struct Builtin;

/// Inverse case maps and case-varying code points, for one mode.
struct CaseTables {
    inverse: BTreeMap<u32, Vec<u32>>,
    varying: Vec<u32>,
}

impl CaseTables {
    fn build(canonicalize: impl Fn(u32) -> u32, domain: impl Iterator<Item = u32>) -> Self {
        let mut inverse: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for c in domain {
            let k = canonicalize(c);
            if k != c {
                inverse.entry(k).or_default().push(c);
            }
        }
        let mut varying: Vec<u32> = inverse
            .iter()
            .flat_map(|(&k, members)| std::iter::once(k).chain(members.iter().copied()))
            .collect();
        varying.sort_unstable();
        varying.dedup();
        Self { inverse, varying }
    }
}

fn tables(unicode: bool) -> &'static CaseTables {
    static FOLD: OnceLock<CaseTables> = OnceLock::new();
    static UPPER: OnceLock<CaseTables> = OnceLock::new();
    if unicode {
        FOLD.get_or_init(|| {
            CaseTables::build(fold, CASE_FOLDING_SIMPLE.iter().map(|&(c, _)| u32::from(c)))
        })
    } else {
        UPPER.get_or_init(|| CaseTables::build(upper, 0..0x1_0000))
    }
}

/// Simple case folding's representative of `c`: the least member of its orbit (every member of
/// an orbit has the same one, which is all `Canonicalize` comparisons need).
fn fold(c: u32) -> u32 {
    let Some(ch) = char::from_u32(c) else {
        return c;
    };
    CASE_FOLDING_SIMPLE
        .binary_search_by_key(&ch, |&(k, _)| k)
        .map_or(c, |i| {
            CASE_FOLDING_SIMPLE[i]
                .1
                .iter()
                .map(|&m| u32::from(m))
                .fold(c, u32::min)
        })
}

/// The non-Unicode `Canonicalize`: the uppercase mapping when it is one character and does not
/// map a non-ASCII character to ASCII.
fn upper(c: u32) -> u32 {
    let Some(ch) = char::from_u32(c) else {
        return c;
    };
    let mut up = ch.to_uppercase();
    match (up.next(), up.next()) {
        (Some(u), None) if !(c >= 128 && u.is_ascii()) => u32::from(u),
        _ => c,
    }
}

fn ranges(class: &UnicodeClass) -> Vec<(u32, u32)> {
    class
        .ranges()
        .iter()
        .map(|&(a, b)| (u32::from(a), u32::from(b)))
        .collect()
}

fn binary(name: &'static str) -> &'static UnicodeClass {
    static ID_START: OnceLock<UnicodeClass> = OnceLock::new();
    static ID_CONTINUE: OnceLock<UnicodeClass> = OnceLock::new();
    let cell = if name == "ID_Start" {
        &ID_START
    } else {
        &ID_CONTINUE
    };
    cell.get_or_init(|| {
        unicode::class(&Query::Binary(name)).unwrap_or_else(|_| UnicodeClass::empty())
    })
}

fn in_class(class: &UnicodeClass, c: u32) -> bool {
    char::from_u32(c).is_some_and(|ch| class.contains(ch))
}

impl UnicodeData for Builtin {
    fn is_id_start(&self, c: u32) -> bool {
        in_class(binary("ID_Start"), c)
    }

    fn is_id_continue(&self, c: u32) -> bool {
        in_class(binary("ID_Continue"), c)
    }

    fn property(&self, text: &str) -> Option<Vec<(u32, u32)>> {
        let query = match text.split_once('=') {
            Some((name, value)) => Query::ByValue { name, value },
            None => Query::Binary(text),
        };
        unicode::class(&query).ok().map(|class| ranges(&class))
    }

    fn string_property(&self, _name: &str) -> Option<super::StringProperty> {
        None
    }

    fn canonicalize(&self, c: u32, unicode: bool) -> u32 {
        if unicode { fold(c) } else { upper(c) }
    }

    fn canonical_inverse(&self, k: u32, unicode: bool) -> &[u32] {
        tables(unicode).inverse.get(&k).map_or(&[], Vec::as_slice)
    }

    fn case_varying(&self, unicode: bool) -> &[u32] {
        &tables(unicode).varying
    }
}
