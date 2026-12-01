//! `\p{...}` lookups: property and value names matched loosely (case, spaces, `_` and `-`
//! ignored, an `is` prefix allowed) the way regex 1.x matches them.

use crate::class::UnicodeClass;
use crate::unicode_tables::{
    age, general_category, grapheme_cluster_break, perl, property_bool, property_names,
    property_values, script, script_extension, sentence_break, word_break,
};

type Ranges = &'static [(char, char)];
type NamedSets = &'static [(&'static str, Ranges)];

/// Why a `\p{...}` names no class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LookupError {
    PropertyNotFound,
    PropertyValueNotFound,
}

/// What a `\p{...}` asked for.
pub enum Query<'a> {
    OneLetter(char),
    Binary(&'a str),
    ByValue { name: &'a str, value: &'a str },
}

/// The class `query` names.
pub fn class(query: &Query<'_>) -> Result<UnicodeClass, LookupError> {
    match query {
        Query::OneLetter(c) => binary(&normalize(&c.to_string())),
        Query::Binary(name) => binary(&normalize(name)),
        Query::ByValue { name, value } => {
            let (name, value) = (normalize(name), normalize(value));
            let property = canonical_property(&name).ok_or(LookupError::PropertyNotFound)?;
            match property {
                "General_Category" => general_category_class(
                    canonical_general_category(&value).ok_or(LookupError::PropertyValueNotFound)?,
                ),
                "Script" => named(
                    script::BY_NAME,
                    canonical_value("Script", &value).ok_or(LookupError::PropertyValueNotFound)?,
                ),
                _ => {
                    let values = values_of(property).ok_or(LookupError::PropertyValueNotFound)?;
                    let value = lookup(values, &value).ok_or(LookupError::PropertyValueNotFound)?;
                    match property {
                        "Age" => ages(value),
                        "Script_Extensions" => named(script_extension::BY_NAME, value),
                        "Grapheme_Cluster_Break" => named(grapheme_cluster_break::BY_NAME, value),
                        "Sentence_Break" => named(sentence_break::BY_NAME, value),
                        "Word_Break" => named(word_break::BY_NAME, value),
                        _ => Err(LookupError::PropertyNotFound),
                    }
                }
            }
        }
    }
}

fn binary(name: &str) -> Result<UnicodeClass, LookupError> {
    if name != "cf"
        && name != "sc"
        && name != "lc"
        && let Some(property) = canonical_property(name)
    {
        return match property {
            "Decimal_Number" => Ok(set(perl::DECIMAL_NUMBER)),
            "White_Space" => Ok(set(perl::WHITE_SPACE)),
            _ => find(property_bool::BY_NAME, property)
                .map(set)
                .ok_or(LookupError::PropertyNotFound),
        };
    }
    if let Some(category) = canonical_general_category(name) {
        return general_category_class(category);
    }
    if let Some(script_name) = canonical_value("Script", name) {
        return named(script::BY_NAME, script_name);
    }
    Err(LookupError::PropertyNotFound)
}

fn general_category_class(name: &str) -> Result<UnicodeClass, LookupError> {
    match name {
        "ASCII" => Ok(UnicodeClass::new([('\0', '\x7F')])),
        "Any" => Ok(UnicodeClass::new([('\0', char::MAX)])),
        "Assigned" => {
            let mut class = general_category_class("Unassigned")?;
            class.negate();
            Ok(class)
        }
        "Decimal_Number" => Ok(set(perl::DECIMAL_NUMBER)),
        name => named(general_category::BY_NAME, name),
    }
}

fn canonical_general_category(value: &str) -> Option<&'static str> {
    match value {
        "any" => Some("Any"),
        "assigned" => Some("Assigned"),
        "ascii" => Some("ASCII"),
        _ => canonical_value("General_Category", value),
    }
}

/// Everything assigned in version `name` or before.
fn ages(name: &str) -> Result<UnicodeClass, LookupError> {
    let last = age::BY_NAME
        .iter()
        .position(|(n, _)| *n == name)
        .ok_or(LookupError::PropertyValueNotFound)?;
    Ok(UnicodeClass::new(
        age::BY_NAME[..=last]
            .iter()
            .flat_map(|(_, ranges)| ranges.iter().copied()),
    ))
}

fn named(sets: NamedSets, name: &str) -> Result<UnicodeClass, LookupError> {
    find(sets, name)
        .map(set)
        .ok_or(LookupError::PropertyValueNotFound)
}

fn find(sets: NamedSets, name: &str) -> Option<Ranges> {
    sets.iter().find(|(n, _)| *n == name).map(|(_, r)| *r)
}

fn set(ranges: Ranges) -> UnicodeClass {
    UnicodeClass::new(ranges.iter().copied())
}

fn canonical_property(normalized: &str) -> Option<&'static str> {
    lookup(property_names::PROPERTY_NAMES, normalized)
}

fn values_of(property: &str) -> Option<&'static [(&'static str, &'static str)]> {
    property_values::PROPERTY_VALUES
        .iter()
        .find(|(n, _)| *n == property)
        .map(|(_, v)| *v)
}

fn canonical_value(property: &str, normalized: &str) -> Option<&'static str> {
    lookup(values_of(property)?, normalized)
}

fn lookup(
    table: &'static [(&'static str, &'static str)],
    normalized: &str,
) -> Option<&'static str> {
    table
        .binary_search_by_key(&normalized, |&(alias, _)| alias)
        .ok()
        .map(|i| table[i].1)
}

/// A name with case, spaces, `_` and `-` (and non-ASCII) dropped and a leading `is` removed
/// (`isc` stays: it is a name of its own).
fn normalize(name: &str) -> String {
    let bytes = name.as_bytes();
    let starts_with_is = bytes.len() >= 2 && bytes[..2].eq_ignore_ascii_case(b"is");
    let mut out = String::with_capacity(bytes.len());
    for &b in &bytes[if starts_with_is { 2 } else { 0 }..] {
        match b {
            b' ' | b'_' | b'-' => {}
            b if b.is_ascii() => out.push(char::from(b.to_ascii_lowercase())),
            _ => {}
        }
    }
    if starts_with_is && out == "c" {
        return "isc".to_string();
    }
    out
}
