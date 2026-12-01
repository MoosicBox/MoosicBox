//! Writes switchy_regex's Unicode data from regex-syntax 0.8.12's tables.
//!
//! The ranges, names and folds are read from regex-syntax's generated sources (UCD 16.0.0 by
//! ucd-generate) and every set is checked against what regex-syntax's parser makes of the same
//! property, so the data switchy_regex ships is the data `regex` matched with.

use std::fmt::Write as _;
use std::path::Path;

use regex_syntax::hir::{Class, Hir, HirKind};

type Ranges = Vec<(char, char)>;

/// A property family: its source file, the table switchy_regex names it by, and how to ask
/// regex-syntax for one of its sets.
struct Family {
    file: &'static str,
    output: &'static str,
    query: fn(&str) -> String,
}

const FAMILIES: &[Family] = &[
    Family {
        file: "general_category.rs",
        output: "general_category",
        query: |n| format!(r"\p{{gc={n}}}"),
    },
    Family {
        file: "script.rs",
        output: "script",
        query: |n| format!(r"\p{{sc={n}}}"),
    },
    Family {
        file: "script_extension.rs",
        output: "script_extension",
        query: |n| format!(r"\p{{scx={n}}}"),
    },
    Family {
        file: "property_bool.rs",
        output: "property_bool",
        query: |n| format!(r"\p{{{n}}}"),
    },
    Family {
        file: "grapheme_cluster_break.rs",
        output: "grapheme_cluster_break",
        query: |n| format!(r"\p{{gcb={n}}}"),
    },
    Family {
        file: "word_break.rs",
        output: "word_break",
        query: |n| format!(r"\p{{wb={n}}}"),
    },
    Family {
        file: "sentence_break.rs",
        output: "sentence_break",
        query: |n| format!(r"\p{{sb={n}}}"),
    },
];

/// The Perl classes, each one set.
const PERL: &[(&str, &str, &str)] = &[
    ("perl_word.rs", "PERL_WORD", r"\w"),
    ("perl_space.rs", "WHITE_SPACE", r"\s"),
    ("perl_decimal.rs", "DECIMAL_NUMBER", r"\d"),
];

pub fn run(source: &Path, out: &Path) {
    std::fs::create_dir_all(out).expect("create output directory");
    let mut modules = Vec::new();
    for family in FAMILIES {
        let text = read(source, family.file);
        // A set no query reaches (regex-syntax has no alias for its property) is left out.
        let sets: Vec<_> = named_sets(&text)
            .into_iter()
            .filter(|(name, ranges)| {
                let query = (family.query)(name);
                if regex_syntax::parse(&query).is_err() {
                    eprintln!(
                        "{}: {name} is unreachable by {query}; left out",
                        family.file
                    );
                    return false;
                }
                assert_eq!(
                    ranges,
                    &parse_class(&query),
                    "{}: {name} differs",
                    family.file
                );
                true
            })
            .collect();
        write(out, family.output, &render_named_sets(&sets));
        modules.push(family.output);
    }

    // Ages: each set holds what that version assigned; a query unions every version up to it.
    let text = read(source, "age.rs");
    let mut ages = named_sets(&text);
    ages.sort_by_key(|(name, _)| age_order(name));
    let mut so_far: Ranges = Vec::new();
    for (name, ranges) in &ages {
        so_far = canonical(so_far.iter().chain(ranges).copied().collect());
        assert_eq!(
            so_far,
            parse_class(&format!(r"\p{{age={name}}}")),
            "age {name}"
        );
    }
    write(out, "age", &render_named_sets(&ages));
    modules.push("age");

    let mut perl = String::new();
    for (file, constant, query) in PERL {
        let text = read(source, file);
        let ranges = set_after(&text, &format!("pub const {constant}:"));
        assert_eq!(ranges, parse_class(query), "{query}");
        writeln!(
            perl,
            "pub const {constant}: &[(char, char)] = &{};",
            render_ranges(&ranges)
        )
        .unwrap();
    }
    write(out, "perl", &perl);
    modules.push("perl");

    let folds = case_folds(&read(source, "case_folding_simple.rs"));
    let mut text = String::from("pub const CASE_FOLDING_SIMPLE: &[(char, &[char])] = &[\n");
    for (c, mapped) in &folds {
        let mut class: Ranges = vec![(*c, *c)];
        class.extend(mapped.iter().map(|m| (*m, *m)));
        assert_eq!(
            canonical(class),
            parse_class(&format!("(?i){}", escape(*c))),
            "fold {c:?}"
        );
        let mapped = mapped
            .iter()
            .map(|m| render_char(*m))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(text, "    ({}, &[{mapped}]),", render_char(*c)).unwrap();
    }
    text.push_str("];\n");
    write(out, "case_folding_simple", &text);
    modules.push("case_folding_simple");

    let names = string_pairs(&read(source, "property_names.rs"));
    let mut text = String::from("pub const PROPERTY_NAMES: &[(&str, &str)] = &[\n");
    for (alias, canonical) in &names {
        writeln!(text, "    ({alias:?}, {canonical:?}),").unwrap();
    }
    text.push_str("];\n");
    write(out, "property_names", &text);
    modules.push("property_names");

    let values = property_values(&read(source, "property_values.rs"));
    let mut text = String::from("pub const PROPERTY_VALUES: &[(&str, &[(&str, &str)])] = &[\n");
    for (property, aliases) in &values {
        writeln!(text, "    ({property:?}, &[").unwrap();
        for (alias, canonical) in aliases {
            writeln!(text, "        ({alias:?}, {canonical:?}),").unwrap();
        }
        text.push_str("    ]),\n");
    }
    text.push_str("];\n");
    write(out, "property_values", &text);
    modules.push("property_values");

    std::fs::copy(source.join("LICENSE-UNICODE"), out.join("LICENSE-UNICODE"))
        .expect("copy license");
    let mut module = String::from(HEADER);
    module.push_str("//! Unicode data, generated; see `tools/regex-reference`.\n\n");
    for name in modules {
        writeln!(module, "pub mod {name};").unwrap();
    }
    std::fs::write(out.join("mod.rs"), module).expect("write mod.rs");
}

const HEADER: &str = "// Generated by switchy_regex's tools/regex-reference (`tables`) from regex-syntax 0.8.12's\n// tables (Unicode 16.0.0, see LICENSE-UNICODE). Do not edit.\n\n";

fn read(source: &Path, file: &str) -> String {
    std::fs::read_to_string(source.join(file)).unwrap_or_else(|e| panic!("read {file}: {e}"))
}

fn write(out: &Path, module: &str, body: &str) {
    let text = format!("{HEADER}{body}");
    std::fs::write(out.join(format!("{module}.rs")), text).expect("write table");
}

fn age_order(name: &str) -> (u32, u32) {
    let (major, minor) = name
        .trim_start_matches('V')
        .split_once('_')
        .expect("age name");
    (major.parse().unwrap(), minor.parse().unwrap())
}

/// `BY_NAME`'s `(name, CONSTANT)` pairs, resolved to each constant's ranges.
fn named_sets(text: &str) -> Vec<(String, Ranges)> {
    let start = text.find("pub const BY_NAME").expect("BY_NAME");
    let end = start + text[start..].find("];").expect("end of BY_NAME");
    text[start..end]
        .lines()
        .filter_map(|line| {
            let line = line.trim().strip_prefix("(\"")?;
            let (name, rest) = line.split_once("\", ")?;
            let constant = rest.trim_end_matches("),");
            Some((
                name.to_string(),
                set_after(text, &format!("pub const {constant}:")),
            ))
        })
        .collect()
}

/// The `(char, char)` ranges of the constant declared by `declaration`.
fn set_after(text: &str, declaration: &str) -> Ranges {
    let start = text
        .find(declaration)
        .unwrap_or_else(|| panic!("{declaration}"));
    let body = &text[start + declaration.len()..];
    let body = &body[body.find("&[").unwrap()..body.find("];").unwrap()];
    let chars = char_literals(body);
    chars.chunks(2).map(|pair| (pair[0], pair[1])).collect()
}

fn case_folds(text: &str) -> Vec<(char, Vec<char>)> {
    let start = text.find("CASE_FOLDING_SIMPLE").unwrap();
    text[start..]
        .lines()
        .filter(|line| line.trim_start().starts_with("('"))
        .map(|line| {
            let chars = char_literals(line);
            (chars[0], chars[1..].to_vec())
        })
        .collect()
}

fn string_pairs(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim().strip_prefix("(\"")?;
            let (a, rest) = line.split_once("\", \"")?;
            let b = rest.strip_suffix("\"),")?;
            Some((a.to_string(), b.to_string()))
        })
        .collect()
}

fn property_values(text: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut out: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(name) = trimmed
            .strip_prefix('"')
            .and_then(|t| t.strip_suffix("\","))
        {
            out.push((name.to_string(), Vec::new()));
        } else if let Some(pair) = string_pairs(line).pop() {
            out.last_mut().expect("property").1.push(pair);
        }
    }
    out
}

/// Every Rust char literal in `text`, in order.
fn char_literals(text: &str) -> Vec<char> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find('\'') {
        rest = &rest[i + 1..];
        let (c, len) = if let Some(escaped) = rest.strip_prefix('\\') {
            match escaped.chars().next().unwrap() {
                'u' => {
                    let close = escaped.find('}').unwrap();
                    let code = u32::from_str_radix(&escaped[2..close], 16).unwrap();
                    (char::from_u32(code).unwrap(), close + 2)
                }
                '0' => ('\0', 2),
                't' => ('\t', 2),
                'n' => ('\n', 2),
                'r' => ('\r', 2),
                '\\' => ('\\', 2),
                '\'' => ('\'', 2),
                other => panic!("unknown escape {other:?}"),
            }
        } else {
            let c = rest.chars().next().unwrap();
            (c, c.len_utf8())
        };
        assert_eq!(&rest[len..=len], "'", "char literal at {rest:.20}");
        out.push(c);
        rest = &rest[len + 1..];
    }
    out
}

fn escape(c: char) -> String {
    format!(r"\x{{{:x}}}", u32::from(c))
}

fn parse_class(pattern: &str) -> Ranges {
    let hir: Hir = regex_syntax::parse(pattern).unwrap_or_else(|e| panic!("{pattern}: {e}"));
    match hir.kind() {
        HirKind::Class(Class::Unicode(class)) => class
            .ranges()
            .iter()
            .map(|r| (r.start(), r.end()))
            .collect(),
        HirKind::Literal(literal) => {
            let c = std::str::from_utf8(&literal.0)
                .unwrap()
                .chars()
                .next()
                .unwrap();
            vec![(c, c)]
        }
        other => panic!("{pattern}: not a class: {other:?}"),
    }
}

fn canonical(mut ranges: Ranges) -> Ranges {
    ranges.sort_unstable();
    let mut out: Ranges = Vec::new();
    for (start, end) in ranges {
        if let Some(last) = out.last_mut()
            && u32::from(start) <= u32::from(last.1) + 1
        {
            last.1 = last.1.max(end);
            continue;
        }
        out.push((start, end));
    }
    out
}

fn render_char(c: char) -> String {
    format!("'\\u{{{:x}}}'", u32::from(c))
}

fn render_ranges(ranges: &[(char, char)]) -> String {
    let items = ranges
        .iter()
        .map(|(a, b)| format!("({}, {})", render_char(*a), render_char(*b)))
        .collect::<Vec<_>>();
    format!("[{}]", items.join(", "))
}

fn render_named_sets(sets: &[(String, Ranges)]) -> String {
    let mut text = String::from("pub const BY_NAME: &[(&str, &[(char, char)])] = &[\n");
    for (name, ranges) in sets {
        writeln!(text, "    ({name:?}, &{}),", render_ranges(ranges)).unwrap();
    }
    text.push_str("];\n");
    text
}
