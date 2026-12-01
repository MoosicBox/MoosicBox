//! switchy_regex against regex 1.x, the crate it replaces: generated patterns (valid and not)
//! and haystacks, compared on compile errors (their exact text), `is_match`, `find_iter`,
//! `captures_iter`, group names and counts, and Unicode word boundaries (against regex-automata's
//! NFA), for `&str` and byte haystacks and the builder options callers use. The generator is
//! seeded, so every run checks the same cases.

use std::fmt::Write as _;

/// A small deterministic generator (xorshift64*).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const LITERALS: &[&str] = &[
    "a",
    "b",
    "c",
    "A",
    "B",
    "x",
    "0",
    "1",
    "9",
    "_",
    " ",
    "-",
    ".",
    "é",
    "É",
    "δ",
    "Δ",
    "ß",
    "ſ",
    "K",
    "☃",
    "💩",
    "\\n",
    "\\r",
    "\\t",
    "\\.",
    "\\*",
    "\\x41",
    "\\x{e9}",
    "\\u0394",
    "\\-",
    "\\[",
    "\\\\",
    "\\x7F",
    "\\xFF",
    "k",
    "s",
    "\\u{212A}",
    ",",
    ":",
    "#",
    "\\#",
    "\\ ",
    "&",
    "~",
];

const CLASSES: &[&str] = &[
    ".",
    "\\d",
    "\\D",
    "\\w",
    "\\W",
    "\\s",
    "\\S",
    "\\pL",
    "\\PL",
    "\\p{Greek}",
    "\\p{Lu}",
    "\\p{Ll}",
    "\\pN",
    "\\p{Alphabetic}",
    "\\p{sc=Latin}",
    "\\p{gc!=Lu}",
    "\\p{Any}",
    "\\p{ASCII}",
    "\\p{Han}",
    "\\p{White_Space}",
    "\\p{age=3.0}",
    "\\p{scx=Greek}",
    "\\p{wb=ALetter}",
    "\\p{Emoji}",
    "[a-c]",
    "[^a-c]",
    "[abc]",
    "[^\\n]",
    "[a-zA-Z]",
    "[[:alpha:]]",
    "[[:^digit:]]",
    "[\\w&&\\D]",
    "[a-z--aeiou]",
    "[\\pL~~\\p{Greek}]",
    "[[a-c][x-z]]",
    "[^[:space:]]",
    "[é-ü]",
    "[δ-ω]",
    "[-a]",
    "[a-]",
    "[]a]",
    "[^]a]",
    "[\\[\\]]",
    "[\\x00-\\x7F]",
    "[\\d\\s]",
    "[.]",
    "[\\p{Greek}\\d]",
    "[a&&b]",
    "[^\\x00-\\x{10FFFF}]",
    "[[:word:]]",
    "[\\x{1F600}-\\x{1F64F}]",
];

const LOOKS: &[&str] = &[
    "^",
    "$",
    "\\A",
    "\\z",
    "\\b",
    "\\B",
    "\\b{start}",
    "\\b{end}",
    "\\b{start-half}",
    "\\b{end-half}",
    "\\<",
    "\\>",
];

const FLAGS: &[&str] = &[
    "i", "m", "s", "U", "u", "-u", "R", "x", "-i", "is", "im", "-s", "ms", "iu", "Rm", "-m",
];

const REPEATS: &[&str] = &[
    "?", "*", "+", "??", "*?", "+?", "{2}", "{0}", "{1,}", "{0,2}", "{2,3}", "{1,2}?", "{3,}?",
    "{,2}", "{1}",
];

/// A pattern of at most `depth` nesting levels.
fn pattern(rng: &mut Rng, depth: usize) -> String {
    let mut out = String::new();
    let parts = 1 + rng.below(4);
    for _ in 0..parts {
        let mut atom = match rng.below(if depth == 0 { 6 } else { 9 }) {
            0..=2 => (*rng.pick(LITERALS)).to_string(),
            3 | 4 => (*rng.pick(CLASSES)).to_string(),
            5 => (*rng.pick(LOOKS)).to_string(),
            6 => format!("({})", pattern(rng, depth - 1)),
            7 => {
                let prefix = match rng.below(5) {
                    0 => "?:".to_string(),
                    1 => format!("?P<g{}>", rng.below(3)),
                    2 => format!("?<n{}>", rng.below(3)),
                    _ => format!("?{}:", rng.pick(FLAGS)),
                };
                format!("({prefix}{})", pattern(rng, depth - 1))
            }
            _ => {
                let branches = 2 + rng.below(3);
                (0..branches)
                    .map(|_| pattern(rng, depth - 1))
                    .collect::<Vec<_>>()
                    .join("|")
            }
        };
        if rng.chance(30) {
            atom = format!("(?:{atom}){}", rng.pick(REPEATS));
        } else if rng.chance(25) {
            atom.push_str(rng.pick(REPEATS));
        }
        if rng.chance(8) {
            let _ = write!(out, "(?{})", rng.pick(FLAGS));
        }
        out.push_str(&atom);
    }
    out
}

/// Random characters of regex syntax: mostly invalid patterns, to compare error reports.
fn soup(rng: &mut Rng) -> String {
    const PIECES: &[&str] = &[
        "(",
        ")",
        "[",
        "]",
        "{",
        "}",
        "^",
        "$",
        "|",
        "?",
        "*",
        "+",
        ".",
        "\\",
        "-",
        "&&",
        "--",
        "~~",
        ":",
        "=",
        "!",
        "<",
        ">",
        "P",
        ",",
        "0",
        "1",
        "2",
        "9",
        "a",
        "b",
        "p",
        "u",
        "x",
        "d",
        "s",
        "w",
        "D",
        "S",
        "W",
        "A",
        "z",
        "B",
        "i",
        "m",
        "U",
        "R",
        "#",
        "\n",
        " ",
        "é",
        "{1,2}",
        "(?",
        "(?P<",
        "(?<",
        "[:",
        ":]",
        "\\p{",
        "\\x{",
        "\\b{",
        "[^",
        "\\u",
        "\\U",
        "'",
        "_",
        "!=",
        "4294967296",
        "δ",
    ];
    let len = 1 + rng.below(10);
    (0..len).map(|_| *rng.pick(PIECES)).collect()
}

fn haystack(rng: &mut Rng) -> String {
    const PIECES: &[&str] = &[
        "a", "b", "c", "A", "B", "C", "x", "0", "1", "_", " ", "-", ".", "é", "É", "δ", "Δ", "ß",
        "ſ", "K", "k", "s", "S", "☃", "💩", "\n", "\r", "\r\n", "\t", "ab", "abc", "aaa", "東",
        "\u{212A}", ",", ":", "#", "[", "]", "\u{7F}", "\u{FF}",
    ];
    let len = rng.below(12);
    (0..len).map(|_| *rng.pick(PIECES)).collect()
}

fn byte_haystack(rng: &mut Rng) -> Vec<u8> {
    let mut out = haystack(rng).into_bytes();
    for _ in 0..rng.below(3) {
        let at = rng.below(out.len() + 1);
        out.insert(at, *rng.pick(&[0xFF, 0x80, 0xC3, 0xE2, 0xCE]));
    }
    out
}

type Groups = Vec<Option<(usize, usize)>>;

/// Everything one regex reports about one haystack.
#[derive(Debug, PartialEq, Eq)]
struct Report {
    is_match: bool,
    found: Vec<(usize, usize)>,
    captures: Vec<Groups>,
}

macro_rules! report {
    ($re:expr, $hay:expr) => {
        Report {
            is_match: $re.is_match($hay),
            found: $re.find_iter($hay).map(|m| (m.start(), m.end())).collect(),
            captures: $re
                .captures_iter($hay)
                .map(|c| c.iter().map(|g| g.map(|m| (m.start(), m.end()))).collect())
                .collect(),
        }
    };
}

/// How many patterns both crates compiled and both rejected.
#[derive(Default)]
struct Tally {
    compiled: usize,
    rejected: usize,
}

/// Compares the two crates on `pattern` with the given options; appends any difference.
fn compare(pattern: &str, ci: bool, unicode: bool, rng: &mut Rng, failures: &mut String) -> Tally {
    let mut tally = Tally::default();
    let theirs = regex::RegexBuilder::new(pattern)
        .case_insensitive(ci)
        .unicode(unicode)
        .build();
    let ours = switchy_regex::RegexBuilder::new(pattern)
        .case_insensitive(ci)
        .unicode(unicode)
        .build();
    let context = format!("pattern {pattern:?} (ci={ci}, unicode={unicode})");
    match (&theirs, &ours) {
        (Err(regex::Error::CompiledTooBig(_)), _) => return tally,
        (Err(t), Err(o)) => {
            tally.rejected += 1;
            if t.to_string() != o.to_string() {
                let _ = writeln!(failures, "{context}: error\n  regex: {t}\n  ours:  {o}");
            }
        }
        (Ok(_), Err(o)) => {
            let _ = writeln!(failures, "{context}: regex compiles, ours fails: {o}");
        }
        (Err(t), Ok(_)) => {
            let _ = writeln!(failures, "{context}: regex fails ({t}), ours compiles");
        }
        (Ok(t), Ok(o)) => {
            tally.compiled += 1;
            if t.captures_len() != o.captures_len() {
                let _ = writeln!(
                    failures,
                    "{context}: {} groups vs {}",
                    t.captures_len(),
                    o.captures_len()
                );
            }
            let unicode_word = regex_automata::nfa::thompson::NFA::compiler()
                .syntax(
                    regex_automata::util::syntax::Config::new()
                        .case_insensitive(ci)
                        .unicode(unicode),
                )
                .build(pattern)
                .unwrap()
                .look_set_any()
                .contains_word_unicode();
            if unicode_word != o.has_unicode_word_boundary() {
                let _ = writeln!(
                    failures,
                    "{context}: Unicode word boundary {unicode_word} vs {}",
                    o.has_unicode_word_boundary()
                );
            }
            let names_t: Vec<_> = t.capture_names().map(|n| n.map(str::to_string)).collect();
            let names_o: Vec<_> = o.capture_names().map(|n| n.map(str::to_string)).collect();
            if names_t != names_o {
                let _ = writeln!(failures, "{context}: names {names_t:?} vs {names_o:?}");
            }
            for round in 0..6 {
                let hay = if round == 5 {
                    long_haystack(rng)
                } else {
                    haystack(rng)
                };
                let (a, b) = (report!(t, &hay), report!(o, &hay));
                if a != b {
                    let _ = writeln!(
                        failures,
                        "{context} on {hay:?}:\n  regex: {a:?}\n  ours:  {b:?}"
                    );
                }
            }
        }
    }

    let theirs = regex::bytes::RegexBuilder::new(pattern)
        .case_insensitive(ci)
        .unicode(unicode)
        .build();
    let ours = switchy_regex::bytes::RegexBuilder::new(pattern)
        .case_insensitive(ci)
        .unicode(unicode)
        .build();
    match (&theirs, &ours) {
        (Err(regex::Error::CompiledTooBig(_)), _) => {}
        (Err(t), Err(o)) => {
            if t.to_string() != o.to_string() {
                let _ = writeln!(
                    failures,
                    "bytes {context}: error\n  regex: {t}\n  ours:  {o}"
                );
            }
        }
        (Ok(_), Err(o)) => {
            let _ = writeln!(failures, "bytes {context}: regex compiles, ours fails: {o}");
        }
        (Err(t), Ok(_)) => {
            let _ = writeln!(
                failures,
                "bytes {context}: regex fails ({t}), ours compiles"
            );
        }
        (Ok(t), Ok(o)) => {
            for _ in 0..4 {
                let hay = byte_haystack(rng);
                let (a, b) = (report!(t, &hay[..]), report!(o, &hay[..]));
                if a != b {
                    let _ = writeln!(
                        failures,
                        "bytes {context} on {hay:?}:\n  regex: {a:?}\n  ours:  {b:?}"
                    );
                }
            }
        }
    }
    tally
}

/// A haystack long enough for many matches and many lazy DFA states.
fn long_haystack(rng: &mut Rng) -> String {
    (0..20 + rng.below(40)).map(|_| haystack(rng)).collect()
}

/// Compares `cases` patterns from `make`; returns how many compiled and how many were rejected.
fn run(seed: u64, cases: usize, make: fn(&mut Rng) -> String) -> Tally {
    let mut rng = Rng(seed);
    let mut failures = String::new();
    let mut total = Tally::default();
    for _ in 0..cases {
        let pattern = make(&mut rng);
        let ci = rng.chance(20);
        let unicode = !rng.chance(20);
        let tally = compare(&pattern, ci, unicode, &mut rng, &mut failures);
        total.compiled += tally.compiled;
        total.rejected += tally.rejected;
        if failures.len() > 20_000 {
            break;
        }
    }
    assert!(failures.is_empty(), "{failures}");
    total
}

#[test]
fn generated_patterns_agree() {
    let tally = run(0x5EED_0001, 20_000, |rng| pattern(rng, 3));
    assert!(
        tally.compiled > 10_000 && tally.rejected > 1_000,
        "{} / {}",
        tally.compiled,
        tally.rejected
    );
}

#[test]
fn shallow_patterns_agree() {
    let tally = run(0x5EED_0002, 20_000, |rng| pattern(rng, 1));
    assert!(tally.compiled > 10_000, "{}", tally.compiled);
}

#[test]
fn syntax_soup_agrees() {
    let tally = run(0x5EED_0003, 40_000, soup);
    assert!(
        tally.compiled > 2_000 && tally.rejected > 20_000,
        "{} / {}",
        tally.compiled,
        tally.rejected
    );
}

/// Words that literal prefixes and required literals are made of, and their near misses.
const WORDS: &[&str] = &[
    "error", "ERROR", "Error", "erro", "refused", "pane=1", "pane=", "bytes=", "abc", "ab", "abd",
    "ready", "Message", "ſ", "K", "k", "é", "δ", "⠋", "⠙", "─", "a", "b", "_", " ", "\n",
];

/// A pattern built mostly from literal words (so prefixes and required literals exist), with
/// classes, repetitions, alternations and assertions between them.
fn literal_pattern(rng: &mut Rng) -> String {
    let mut out = String::new();
    for _ in 0..1 + rng.below(4) {
        let piece = match rng.below(10) {
            0..=4 => (*rng.pick(WORDS)).to_string(),
            5 => format!("(?:{}|{})", rng.pick(WORDS), rng.pick(WORDS)),
            6 => (*rng.pick(&[
                "[0-2]",
                "\\d",
                "[eE]",
                "\\s+",
                "[^\\n]*",
                ".",
                "\\w+",
                "[⠋⠙⠹]",
            ]))
            .to_string(),
            7 => (*rng.pick(LOOKS)).to_string(),
            8 => format!("(?i:{})", rng.pick(WORDS)),
            _ => format!("({})", rng.pick(WORDS)),
        };
        out.push_str(&piece);
        if rng.chance(20) {
            out.push_str(rng.pick(REPEATS));
        }
    }
    out
}

/// A haystack of the same words, long enough to hold several candidates.
fn word_haystack(rng: &mut Rng) -> String {
    (0..rng.below(60))
        .map(|_| (*rng.pick(WORDS)).replace("\\n", "\n"))
        .collect()
}

#[test]
fn literal_heavy_patterns_agree() {
    let mut rng = Rng(0x5EED_0006);
    let mut failures = String::new();
    for _ in 0..20_000 {
        let pattern = literal_pattern(&mut rng);
        let ci = rng.chance(20);
        let unicode = !rng.chance(30);
        let theirs = regex::RegexBuilder::new(&pattern)
            .case_insensitive(ci)
            .unicode(unicode)
            .build();
        let ours = switchy_regex::RegexBuilder::new(&pattern)
            .case_insensitive(ci)
            .unicode(unicode)
            .build();
        match (&theirs, &ours) {
            (Ok(t), Ok(o)) => {
                for _ in 0..4 {
                    let hay = word_haystack(&mut rng);
                    let (a, b) = (report!(t, &hay), report!(o, &hay));
                    if a != b {
                        let _ = writeln!(
                            failures,
                            "{pattern:?} (ci={ci}, unicode={unicode}) on {hay:?}:\n  regex: {a:?}\n  ours:  {b:?}"
                        );
                    }
                }
            }
            (Err(t), Err(o)) if t.to_string() == o.to_string() => {}
            _ => {
                let _ = writeln!(failures, "{pattern:?}: compile results differ");
            }
        }
        if failures.len() > 20_000 {
            break;
        }
    }
    assert!(failures.is_empty(), "{failures}");
}

#[test]
fn hand_picked_patterns_agree() {
    let mut rng = Rng(0x5EED_0004);
    let mut failures = String::new();
    // The patterns bmux and its plugins ship, and the edge cases they exercise.
    for pattern in [
        r"(?m)^hello_world_test *$",
        r"AKIA[0-9A-Z]{16}",
        r"(?i)^\s*╰\s+\S+\s+(thinking|streaming|running tools|waiting)\s+─",
        r"^\s*(⬡|⬢|[\u2800-\u28FF]+)\s+\p{Alphabetic}+\w*ing\b",
        r"(?is)(?:^|\n)\s*esc\s+to\s+close\b(?:[^\n]*\bto\s+navigate\b[^\n]*|.*\bto\s+select\b)\s*\z",
        r"(?m)^(?:[•◦][ \t]+)?[^\s›•◦■✗✓─][^\r\n]* \((?:[0-9]+[hm] )*[0-9]+s\)",
        r"(a*)*",
        r"(a*)+",
        r"(a|ab)(c|bcd)(d*)",
        r"a?ab|a?x?",
        r"(a){0}(b)",
        r"()*",
        r"(\b)*x",
        r"\B",
        r"(?-u:\B)",
        r"",
        r"^",
        r"$",
        r"(?m)$",
        r"(?Rm)^$",
        r"(?U)a+",
        r"x*",
        r"[^\n]*",
        r"(?s).+",
        r"\b\w+\b",
        r"(?<shell_count>\d+) shells?",
        r"bmux-pair:[^ \t\r\n\x1b]+",
        r"([0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4})",
        r"\w{20}",
        r"\d{999}",
        r"IMPOSSIBLE_REGEX_xyz\d{999}",
        r"[invalid regex",
        r"\p{Unknown}",
        r"\p{gc=Unknown}",
        r"(?x) a b # comment",
        r"(?P<a>x)(?P<a>y)",
        r"(?i)ǅ",
        r"(?i)\x{212A}",
        r"(?i)[k-l]",
    ] {
        for (ci, unicode) in [(false, true), (true, true), (false, false), (true, false)] {
            compare(pattern, ci, unicode, &mut rng, &mut failures);
        }
    }
    assert!(failures.is_empty(), "{failures}");
}

#[test]
fn deep_nesting_errors_agree() {
    let mut rng = Rng(0x5EED_0005);
    let mut failures = String::new();
    for depth in [249, 250, 251, 300] {
        for (open, close) in [("(", ")"), ("(?:", ")"), ("[", "]"), ("(?:a", "*)")] {
            let pattern = format!("{}x{}", open.repeat(depth), close.repeat(depth));
            compare(&pattern, false, true, &mut rng, &mut failures);
        }
        let pattern = format!("{}x", "a|".repeat(depth));
        compare(&pattern, false, true, &mut rng, &mut failures);
    }
    assert!(failures.is_empty(), "{failures}");
}

/// Whatever regex compiles under a size limit compiles here too: for repetitions of large and
/// small classes, regex's largest count under the agent rules' 1 MiB limit and the default
/// 10 MiB.
#[test]
fn size_limits_accept_what_regex_accepts() {
    for limit in [1 << 20, 10 << 20] {
        for unit in [
            r"\w",
            r"\pL",
            r"(?i)\w",
            r"\d",
            r".",
            r"[a-z]",
            r"(?-u:\w)",
            r"(a|b|c)",
        ] {
            let (mut lo, mut hi) = (0_u32, 200_000_u32);
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                let pattern = format!("{unit}{{{mid}}}");
                if regex::RegexBuilder::new(&pattern)
                    .size_limit(limit)
                    .build()
                    .is_ok()
                {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            let pattern = format!("{unit}{{{lo}}}");
            assert!(
                switchy_regex::RegexBuilder::new(&pattern)
                    .size_limit(limit)
                    .build()
                    .is_ok(),
                "{pattern} compiles under {limit} bytes with regex but not here"
            );
        }
    }
}
