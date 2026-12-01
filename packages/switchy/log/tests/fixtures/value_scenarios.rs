//! Span field values against directive values: `[{v=VALUE}]=trace` over spans whose `v` is
//! recorded as text, through `Debug`, through `Display`, and as the number or boolean it reads
//! as. `value_match.txt` pins which forms each value matched.
//!
//! Shared word for word, like `scenarios.rs`, by `generate_from_tracing.rs` and
//! `tests/fixtures.rs`.

use super::api;

/// Directive values written by hand: literals and substrings, anchors, alternation, classes,
/// repetition, the empty pattern, invalid patterns, numeric and boolean lookalikes, quotes,
/// Unicode, and the characters the directive syntax itself splits on.
pub const PATTERNS: &[&str] = &[
    "",
    "foo",
    "oo",
    "fo",
    "bar",
    "^foo",
    "foo$",
    "^foo$",
    "^",
    "$",
    "^$",
    "\\A",
    "\\z",
    "\\Afoo\\z",
    "f.o",
    "foo|bar",
    "bar|foo",
    "a|ab",
    "ab|a",
    "foo|",
    "|foo",
    "(|a)",
    "(a|)",
    "a*",
    "a+",
    "a?",
    "a+?",
    "(?U)a+",
    "x*",
    "b*$",
    "(foo)+",
    "(?:a|b)c",
    ".",
    "..",
    ".*",
    ".+",
    "(?s).",
    "[a-c]+",
    "[^a]",
    "[^a]*",
    "[[:alpha:]]+",
    "\\d+",
    "\\w+",
    "\\s",
    "\\n",
    "\\\\",
    "\\x22",
    "(?i)FOO",
    "(?m)^b",
    "(?x) f o o",
    "(?<n>x)",
    "\"",
    "\"foo\"",
    "^\"",
    "\"$",
    "\"wanted\"",
    "wanted",
    "é",
    "aé",
    "\\p{Greek}+",
    "日本",
    "(?-u:\\b)foo",
    "(?-u:\\B)",
    "(?-u:\\b)",
    "\\bfoo",
    "\\B",
    "\\<",
    "\\b{start}",
    "(?-u)\\xFF",
    "(?-u).",
    "(",
    ")",
    "[",
    "*",
    "a**",
    "\\",
    "x{2",
    "(?P<n",
    "\\pX",
    "\\p{Bogus}",
    "(?=a)",
    "true",
    "false",
    "TRUE",
    "7",
    "07",
    "-3",
    "1.5",
    "1e3",
    "NaN",
    "nan",
    "inf",
    "-inf",
    "+5",
    "18446744073709551616",
    "0x10",
    "a=b",
    "a,b",
    " foo",
];

/// Field values written by hand.
pub const VALUES: &[&str] = &[
    "",
    "foo",
    "foobar",
    "barfoo",
    "xfoo",
    "xfoox",
    "Foo",
    "FOO",
    "a",
    "aa",
    "ab",
    "b",
    "ac",
    "bc",
    "abc",
    "x",
    "7",
    "07",
    "-3",
    "1.5",
    "true",
    "NaN",
    "inf",
    "é",
    "aé",
    "éa",
    "日本語",
    "αβγ",
    "\"quoted\"",
    "line\nbreak",
    "tab\t",
    "wanted",
    "back\\slash",
    " ",
];

/// Pieces the generated patterns are made of.
const ATOMS: &[&str] = &[
    "a",
    "b",
    "ab",
    "é",
    "\"",
    " ",
    ".",
    "^",
    "$",
    "|",
    "*",
    "+",
    "?",
    "(",
    ")",
    "(?:",
    "[ab]",
    "[^a]",
    "\\b",
    "\\B",
    "(?-u:\\b)",
    "(?-u:\\B)",
    "\\d",
    "\\w",
    "\\s",
    "x*",
    "(a|ab)",
    "\\A",
    "\\z",
    "(?m)",
    "(?i)",
    "(?s)",
];

/// Characters the generated values are made of.
const CHARS: &[char] = &['a', 'b', 'é', '"', ' ', '1', '\n', 'x', 'A'];

/// A fixed sequence of numbers (a linear congruential generator), so both sides generate the
/// same cases.
struct Sequence(u64);

impl Sequence {
    fn below(&mut self, bound: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).unwrap() % bound
    }
}

/// Patterns built from [`ATOMS`], each with values built from [`CHARS`].
pub fn generated() -> Vec<(String, Vec<String>)> {
    let mut sequence = Sequence(1);
    (0..400)
        .map(|_| {
            let atoms = 1 + sequence.below(5);
            let pattern = (0..atoms)
                .map(|_| ATOMS[sequence.below(ATOMS.len())])
                .collect();
            let values = (0..8)
                .map(|_| {
                    let len = sequence.below(5);
                    (0..len)
                        .map(|_| CHARS[sequence.below(CHARS.len())])
                        .collect()
                })
                .collect();
            (pattern, values)
        })
        .collect()
}

/// The directive matching `pattern` against field `v`.
pub fn directive(pattern: &str) -> String {
    format!("[{{v={pattern}}}]=trace")
}

/// `value` in every form a span records it, one span each, with an event inside naming the
/// form.
pub fn probe(value: &str) {
    api::info_span!("holder", v = value).in_scope(|| api::trace!(target: "probe", "str"));
    api::info_span!("holder", v = ?value).in_scope(|| api::trace!(target: "probe", "debug"));
    api::info_span!("holder", v = %value).in_scope(|| api::trace!(target: "probe", "display"));
    if let Ok(number) = value.parse::<u64>() {
        api::info_span!("holder", v = number).in_scope(|| api::trace!(target: "probe", "u64"));
    }
    if let Ok(number) = value.parse::<i64>() {
        api::info_span!("holder", v = number).in_scope(|| api::trace!(target: "probe", "i64"));
    }
    if let Ok(number) = value.parse::<f64>() {
        api::info_span!("holder", v = number).in_scope(|| api::trace!(target: "probe", "f64"));
    }
    if let Ok(flag) = value.parse::<bool>() {
        api::info_span!("holder", v = flag).in_scope(|| api::trace!(target: "probe", "bool"));
    }
}

/// The forms `probe` printed events for, from the sink's text: each line ends with the form.
pub fn forms(text: &str) -> String {
    text.lines()
        .map(|line| line.rsplit(' ').next().unwrap_or_default())
        .map(|form| format!(" {form}"))
        .collect()
}
