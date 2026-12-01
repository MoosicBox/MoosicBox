//! The regex crate's published test suite (converted to `tests/regex_suite.txt` by
//! `tools/regex-reference`), run the way regex 1.x runs it against its own `Regex` (UTF-8
//! haystacks) and `bytes::Regex` (the rest): every applicable test, `is_match`, `find_iter` and
//! `captures_iter`.

use std::fmt::Write as _;

/// The files regex's own suite loads (`regex-lite.toml` is for another crate).
const SKIPPED_FILES: &[&str] = &["regex-lite.toml"];

#[derive(Debug, Default)]
struct Test {
    name: String,
    patterns: Vec<String>,
    haystack: Vec<u8>,
    anchored: bool,
    unicode: bool,
    utf8: bool,
    case_insensitive: bool,
    compiles: bool,
    match_limit: Option<usize>,
    default_kinds: bool,
    line_terminator: bool,
    full_bounds: bool,
    /// Each expected match: its groups (just group 0 when the test gives only spans).
    matches: Vec<Vec<Option<(usize, usize)>>>,
    spans_only: bool,
}

fn unescape(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            let hex = std::str::from_utf8(&bytes[i + 2..i + 4]).unwrap();
            out.push(u8::from_str_radix(hex, 16).unwrap());
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn span(text: &str) -> Option<(usize, usize)> {
    if text == "-" {
        return None;
    }
    let (a, b) = text.split_once("..").unwrap();
    Some((a.parse().unwrap(), b.parse().unwrap()))
}

fn load() -> Vec<Test> {
    let text = include_str!("regex_suite.txt");
    let mut tests = Vec::new();
    let mut test = Test::default();
    for line in text.lines() {
        if line.starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        match key {
            "test" => {
                test = Test {
                    name: value.to_string(),
                    unicode: true,
                    utf8: true,
                    compiles: true,
                    default_kinds: true,
                    full_bounds: true,
                    ..Test::default()
                };
            }
            "regex" => test
                .patterns
                .push(String::from_utf8(unescape(value)).unwrap()),
            "haystack" => test.haystack = unescape(value),
            "option" => {
                let (name, value) = value.split_once(' ').unwrap();
                match name {
                    "anchored" => test.anchored = value == "true",
                    "unicode" => test.unicode = value == "true",
                    "utf8" => test.utf8 = value == "true",
                    "case-insensitive" => test.case_insensitive = value == "true",
                    "compiles" => test.compiles = value == "true",
                    "match-limit" => test.match_limit = Some(value.parse().unwrap()),
                    "search-kind" => test.default_kinds &= value == "leftmost",
                    "match-kind" => test.default_kinds &= value == "leftmost-first",
                    "line-terminator" => test.line_terminator = value != "\\x0A",
                    "bounds" => {
                        test.full_bounds = span(value) == Some((0, test.haystack.len()));
                    }
                    "patterns" => {}
                    other => panic!("unknown option {other}"),
                }
            }
            "match" => {
                let groups: Vec<_> = value.split(' ').filter(|g| !g.starts_with("id=")).collect();
                test.spans_only = groups.len() == 1;
                test.matches.push(groups.into_iter().map(span).collect());
            }
            "end" => tests.push(std::mem::take(&mut test)),
            other => panic!("unknown line {other}"),
        }
    }
    tests
}

/// Whether regex's suite runs `test` against the API for `utf8` haystacks.
fn applies(test: &Test, utf8: bool) -> bool {
    !SKIPPED_FILES.iter().any(|f| test.name.starts_with(f))
        && test.patterns.len() == 1
        && test.default_kinds
        && (!test.anchored || test.match_limit == Some(1))
        && test.full_bounds
        && !test.line_terminator
        && test.utf8 == utf8
}

type Groups = Vec<Option<(usize, usize)>>;

/// What one search API reported: whether it matched, the matches, and their groups.
struct Outcome {
    is_match: bool,
    found: Vec<(usize, usize)>,
    captures: Vec<Groups>,
}

fn check(test: &Test, outcome: &Outcome, failures: &mut String) {
    let limit = test.match_limit.unwrap_or(usize::MAX);
    let expected_found: Vec<_> = test.matches.iter().map(|m| m[0].unwrap()).collect();
    if outcome.is_match != !test.matches.is_empty() {
        let _ = writeln!(failures, "{}: is_match {}", test.name, outcome.is_match);
    }
    let found: Vec<_> = outcome.found.iter().copied().take(limit).collect();
    if found != expected_found {
        let _ = writeln!(
            failures,
            "{}: find {found:?}, expected {expected_found:?}",
            test.name
        );
    }
    let captures: Vec<Groups> = outcome
        .captures
        .iter()
        .take(limit)
        .map(|groups| {
            if test.spans_only {
                groups[..1].to_vec()
            } else {
                groups.clone()
            }
        })
        .collect();
    if captures != test.matches {
        let _ = writeln!(
            failures,
            "{}: captures {captures:?}, expected {:?}",
            test.name, test.matches
        );
    }
}

fn run(utf8: bool) -> (usize, String) {
    let mut failures = String::new();
    let mut ran = 0;
    for test in load().iter().filter(|t| applies(t, utf8)) {
        ran += 1;
        let pattern = &test.patterns[0];
        let outcome = if utf8 {
            let built = switchy_regex::RegexBuilder::new(pattern)
                .case_insensitive(test.case_insensitive)
                .unicode(test.unicode)
                .build();
            let re = match (built, test.compiles) {
                (Ok(re), true) => re,
                (Err(_), false) => continue,
                (Ok(_), false) => {
                    let _ = writeln!(failures, "{}: compiled, expected an error", test.name);
                    continue;
                }
                (Err(e), true) => {
                    let _ = writeln!(failures, "{}: does not compile: {e}", test.name);
                    continue;
                }
            };
            let Ok(hay) = std::str::from_utf8(&test.haystack) else {
                let _ = writeln!(failures, "{}: haystack is not UTF-8", test.name);
                continue;
            };
            Outcome {
                is_match: re.is_match(hay),
                found: re.find_iter(hay).map(|m| (m.start(), m.end())).collect(),
                captures: re
                    .captures_iter(hay)
                    .map(|c| c.iter().map(|g| g.map(|m| (m.start(), m.end()))).collect())
                    .collect(),
            }
        } else {
            let built = switchy_regex::bytes::RegexBuilder::new(pattern)
                .case_insensitive(test.case_insensitive)
                .unicode(test.unicode)
                .build();
            let re = match (built, test.compiles) {
                (Ok(re), true) => re,
                (Err(_), false) => continue,
                (Ok(_), false) => {
                    let _ = writeln!(failures, "{}: compiled, expected an error", test.name);
                    continue;
                }
                (Err(e), true) => {
                    let _ = writeln!(failures, "{}: does not compile: {e}", test.name);
                    continue;
                }
            };
            let hay = &test.haystack[..];
            Outcome {
                is_match: re.is_match(hay),
                found: re.find_iter(hay).map(|m| (m.start(), m.end())).collect(),
                captures: re
                    .captures_iter(hay)
                    .map(|c| c.iter().map(|g| g.map(|m| (m.start(), m.end()))).collect())
                    .collect(),
            }
        };
        check(test, &outcome, &mut failures);
    }
    (ran, failures)
}

#[test]
fn regex_suite_utf8_haystacks() {
    let (ran, failures) = run(true);
    assert!(ran > 900, "only {ran} tests applied");
    assert!(failures.is_empty(), "{failures}");
}

#[test]
fn regex_suite_byte_haystacks() {
    let (ran, failures) = run(false);
    assert!(ran > 50, "only {ran} tests applied");
    assert!(failures.is_empty(), "{failures}");
}
