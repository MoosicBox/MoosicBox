use std::fmt::Write as _;

use super::parse::Node;
use super::*;

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn flags(text: &str) -> Flags {
    Flags {
        ignore_case: text.contains('i'),
        multiline: text.contains('m'),
        dot_all: text.contains('s'),
        unicode: text.contains('u'),
        unicode_sets: text.contains('v'),
    }
}

fn compile(pattern: &str, f: &str) -> Regex {
    Regex::new(&utf16(pattern), flags(f), &Builtin).unwrap()
}

/// The match's span, searching from 0.
fn find(pattern: &str, f: &str, input: &str) -> Option<(usize, usize)> {
    compile(pattern, f)
        .exec_utf16(&utf16(input), 0, false)
        .unwrap()
        .map(|c| c[0].unwrap())
}

/// What the specification-stepping matcher finds, tried at each start like `RegExpBuiltinExec`.
fn reference(re: &Regex, input: &[u16], start: usize, sticky: bool) -> Option<Captures> {
    let mut at = start;
    loop {
        if let Some(c) =
            reference::match_at(&re.pattern, re.data, input, at, re.flags.matching()).unwrap()
        {
            return Some(c);
        }
        if sticky || at >= input.len() {
            return None;
        }
        at += if re.flags.unicode_mode()
            && is_high(input[at])
            && at + 1 < input.len()
            && is_low(input[at + 1])
        {
            2
        } else {
            1
        };
    }
}

#[test]
fn basics() {
    assert_eq!(find("a+b", "", "xaaab"), Some((1, 5)));
    assert_eq!(find("(a|ab)(c|bcd)(d*)", "", "abcd"), Some((0, 4)));
    assert_eq!(find("^abc$", "m", "x\nabc\ny"), Some((2, 5)));
    assert_eq!(find("^abc$", "m", "x\u{2028}abc\u{2029}y"), Some((2, 5)));
    assert_eq!(find("(?<=\\$)\\d+", "", "cost $42"), Some((6, 8)));
    assert_eq!(find("(?<!\\$)\\b\\d+", "", "$4 5"), Some((3, 4)));
    assert_eq!(find("(a)\\1", "", "aa"), Some((0, 2)));
    assert_eq!(find("(?<x>b)\\k<x>", "", "abb"), Some((1, 3)));
    assert_eq!(find("\\p{Lu}+", "u", "abCDe"), Some((2, 4)));
    assert_eq!(find("\\p{Script=Greek}", "u", "a\u{3B2}"), Some((1, 2)));
    assert_eq!(find("[\\p{L}--[a-z]]", "v", "abC"), Some((2, 3)));
    assert_eq!(find("K", "iu", "\u{212A}"), Some((0, 1)));
    assert_eq!(find("K", "i", "\u{212A}"), None);
    assert_eq!(find("a{2,3}?", "", "aaaa"), Some((0, 2)));
    assert_eq!(find("(a*)*b", "", "aaab"), Some((0, 4)));
    assert_eq!(find(".", "u", "\u{1F600}"), Some((0, 2)));
    assert_eq!(find(".", "", "\u{1F600}"), Some((0, 1)));
    assert_eq!(find("\\bfoo\\b", "", "a foo b"), Some((2, 5)));
    assert_eq!(find("\\w+", "", "\u{e9}t\u{e9}"), Some((1, 2)));
}

#[test]
fn modifiers() {
    assert_eq!(find("(?i:a)b", "", "Ab"), Some((0, 2)));
    assert_eq!(find("(?i:a)b", "", "AB"), None);
    assert_eq!(find("a(?-i:b)", "i", "AB"), None);
    assert_eq!(find("a(?-i:b)", "i", "Ab"), Some((0, 2)));
    assert_eq!(find("(?m:^b)", "", "a\nb"), Some((2, 3)));
    assert_eq!(find("(?s:.)", "", "\n"), Some((0, 1)));
    assert_eq!(find("(?i:(a))\\1", "", "Aa"), None);
    assert_eq!(find("(?i:(a)\\1)", "", "aA"), Some((0, 2)));
    assert_eq!(find("(?i:\\b)\\u017f", "u", " \u{17f}"), Some((1, 2)));
    assert_eq!(find("(?i:[\\q{K}])", "v", "\u{212a}"), Some((0, 1)));
    assert_eq!(find("(?-i:[\\q{K}])", "iv", "k"), None);
    // A Unicode-mode `\P{...}` is the complement set, then case folded.
    assert_eq!(find("\\P{Lu}", "iu", "A"), Some((0, 1)));
    let bad = |p: &str| Regex::validate(&utf16(p), Flags::default(), &Builtin).is_err();
    assert!(bad("(?ii:a)"));
    assert!(bad("(?i-i:a)"));
    assert!(bad("(?-:a)"));
    assert!(bad("(?I:a)"));
    assert!(!bad("(?i-:a)"));
    assert!(!bad("(?-ms:a)"));
}

#[test]
fn buffer_boundaries() {
    assert_eq!(find("x\\Z", "u", "x\r\n"), Some((0, 1)));
    assert_eq!(find("x\\Z", "um", "x\ny"), None);
    assert_eq!(find("\\Ax", "um", "a\nx"), None);
    assert_eq!(find("^x", "um", "a\nx"), Some((2, 3)));
    assert_eq!(find("x\\z", "um", "x\n"), None);
    assert_eq!(find("\\A", "", "A"), Some((0, 1)));
}

#[test]
fn unicode_sets_fold_before_set_operations() {
    assert_eq!(find("[\\q{a}]", "iv", "A"), Some((0, 1)));
    assert_eq!(find("[^\\q{a}]", "iv", "A"), None);
    assert_eq!(find("[\\p{Any}--\\q{K}]", "iv", "k"), None);
    assert_eq!(find("^[\\q{sk}--\\q{\u{17f}K}]$", "iv", "sk"), None);
    assert_eq!(find("^[\\q{sk}--\\q{\u{17f}K}]$", "v", "sk"), Some((0, 2)));
    assert_eq!(find("[\\p{Any}--\\p{ASCII}]", "iv", "\u{17f}"), None);
}

#[test]
fn syntax_errors() {
    let bad = |p: &str, f: &str| Regex::validate(&utf16(p), flags(f), &Builtin).is_err();
    assert!(bad("(", ""));
    assert!(bad("a**", ""));
    assert!(bad("(?<a>.)(?<a>.)", ""));
    assert!(bad("\\k<x>", "u"));
    assert!(bad("{", "u"));
    assert!(!bad("{", ""));
    assert!(!bad("\\1(a)", "u"));
}

#[test]
fn groups_reset_each_iteration() {
    let re = compile("(?:(a)|b)+", "");
    assert!(re.is_linear());
    let caps = re.exec_utf16(&utf16("ab"), 0, false).unwrap().unwrap();
    assert_eq!(caps, vec![Some((0, 2)), None]);
    let caps = compile("(z)((a+)?(b+)?(c))*", "")
        .exec_utf16(&utf16("zaacbbbcac"), 0, false)
        .unwrap()
        .unwrap();
    assert_eq!(
        caps,
        vec![
            Some((0, 10)),
            Some((0, 1)),
            Some((8, 10)),
            Some((8, 9)),
            None,
            Some((9, 10))
        ]
    );
}

#[test]
fn empty_iterations_are_rejected() {
    // A Thompson NFA would stop at the empty alternative; the specification goes on.
    let re = compile("(?:|a)*", "");
    assert_eq!(
        re.exec_utf16(&utf16("aa"), 0, false).unwrap().unwrap()[0],
        Some((0, 2))
    );
    let caps = compile("(a*)*", "")
        .exec_utf16(&utf16("b"), 0, false)
        .unwrap()
        .unwrap();
    assert_eq!(caps, vec![Some((0, 0)), None]);
}

#[test]
fn surrogates() {
    // A lone surrogate never matches half of a pair in Unicode mode.
    assert_eq!(find("\\uDC00", "u", "\u{10000}"), None);
    assert_eq!(find("\\uD800", "u", "\u{10000}"), None);
    let lone: Vec<u16> = vec![0x61, 0xD800, 0x62];
    let re = compile("\\uD800", "u");
    assert_eq!(
        re.exec_utf16(&lone, 0, false).unwrap().unwrap()[0],
        Some((1, 2))
    );
    // Without `u`, units are units.
    assert_eq!(find("\\uDC00", "", "\u{10000}"), Some((1, 2)));
    // A start inside a pair starts at the pair; empty matches never land inside one.
    let re = compile("\\B", "u");
    let text = utf16("a\u{1F600}");
    assert_eq!(
        re.exec_utf16(&text, 1, false).unwrap().unwrap()[0],
        Some((3, 3))
    );
    assert_eq!(
        find("[\u{1F600}-\u{1F64F}]+", "u", "x\u{1F600}\u{1F601}y"),
        Some((1, 5))
    );
    assert_eq!(find("[^a]", "u", "a\u{1F600}"), Some((1, 3)));
}

#[test]
fn sticky() {
    let re = compile("b+", "");
    let text = utf16("abbb");
    assert_eq!(re.exec_utf16(&text, 0, true).unwrap(), None);
    assert_eq!(
        re.exec_utf16(&text, 1, true).unwrap().unwrap()[0],
        Some((1, 4))
    );
    let re = compile("(?=b)b", "");
    assert_eq!(re.exec_utf16(&text, 0, true).unwrap(), None);
    assert_eq!(
        re.exec_utf16(&text, 2, true).unwrap().unwrap()[0],
        Some((2, 3))
    );
}

#[test]
fn latin1_haystacks() {
    for (pattern, f, text) in [
        ("caf\u{e9}", "", "un caf\u{e9}"),
        ("CAF\u{c9}", "i", "un caf\u{e9}"),
        ("\\w+\\s(\\d+)", "", "abc 123"),
        ("[^a-z]+", "", "abc\u{ff}\u{e0}x"),
        ("k", "iu", "K"),
        ("(?<=a)b", "", "ab"),
    ] {
        let re = compile(pattern, f);
        let wide = re.exec_utf16(&utf16(text), 0, false).unwrap();
        let narrow: Vec<u8> = text.chars().map(|c| u8::try_from(c).unwrap()).collect();
        assert_eq!(
            re.exec_latin1(&narrow, 0, false).unwrap(),
            wide,
            "{pattern}"
        );
    }
}

#[test]
fn no_catastrophic_backtracking() {
    // Exponential for a backtracker; the automata take time linear in the haystack.
    let text = utf16(&"a".repeat(30_000));
    for pattern in ["(a+)+b", "(a|a)*b", "(a|aa)+$x", "(x+x+)+y", "(.*a){12}z"] {
        let re = compile(pattern, "");
        assert!(re.is_linear(), "{pattern}");
        let started = std::time::Instant::now();
        assert_eq!(re.exec_utf16(&text, 0, false).unwrap(), None, "{pattern}");
        // A short subject starts on the specification matcher, whose step budget hands the
        // search to the automata.
        let short = utf16(&"a".repeat(60));
        let re = compile(pattern, "");
        assert_eq!(re.exec_utf16(&short, 0, false).unwrap(), None, "{pattern}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{pattern} took {:?}",
            started.elapsed()
        );
    }
}

/// The automata and the specification-stepping matcher agree on regular patterns.
#[test]
fn automata_match_the_specification() {
    let patterns = [
        ("", ""),
        ("(?:)", ""),
        ("a|", ""),
        ("()|b", ""),
        ("a|ab", ""),
        ("(a|ab)(c|bcd)(d*)", ""),
        ("(\\d{4})-(\\d{2})-(\\d{2})T(\\d{2}):(\\d{2})", "g"),
        ("\\b[\\w.+-]+@[\\w-]+\\.[\\w.]+\\b", ""),
        ("<a\\s+href=\"([^\"]*)\">([^<]*)<\\/a>", "i"),
        ("[?&]([^=&\\s]+)=([^&\\s]*)", ""),
        ("\\b[a-z]{4,}\\b", ""),
        ("^\\s+|\\s+$", ""),
        ("^\\s+|\\s+$", "m"),
        ("(a+?)(b*?)", ""),
        ("x{2,4}?y|x+", ""),
        ("(?:(a)|(b))+", ""),
        ("((a)|(b))*?c", ""),
        ("[\u{e0}-\u{ff}]+", "i"),
        ("\\u212a", "iu"),
        ("\\w\\b\\W", "iu"),
        ("\\s*(\\S+)\\s*", ""),
        (".+", ""),
        (".+", "s"),
        (".", "u"),
        ("[^\\uD800-\\uDBFF]", "u"),
        ("[\\uD800-\\uDFFF]", "u"),
        ("[\\uD800-\\uDFFF]", ""),
        ("(?:\\uD83D\\uDE00)+", ""),
        ("\\u{1F600}|\\u{1F601}|x", "u"),
        ("$", "m"),
        ("^", "m"),
        ("\\B", ""),
        ("\\B", "u"),
        ("(?:a|b)*?b", "i"),
        ("[\\q{abc|d}x]", "v"),
        ("(a){2}(b){0,2}", ""),
        ("(?<y>\\d+)|(?<y>[a-z]+)", ""),
        ("\\Ax|x\\z", "um"),
        ("(?i:a|b)c(?-i:d)", "i"),
        ("(?m:^\\w+$)|(?s:x.)", ""),
        ("(?i:\\w\\b)+", "u"),
        ("[\\w--\\q{K}]+", "iv"),
    ];
    let texts = [
        "",
        "abcd",
        "2024-01-10T12:10:00Z user1@example.com GET /api/a?q=b&page=2",
        "<A HREF=\"x\">Y</a> <a href=\"z\">w</a>",
        "  padded 3  ",
        "line\nline2\r\nx\u{2028}y",
        "xxxy xxxxxxy",
        "aabbc abab bac",
        "\u{e0}\u{c0}\u{ff}\u{178}",
        "\u{212a}k K s\u{17f}",
        "x\u{1F600}\u{1F601}y",
        "LONE",
        "abcdxabcx",
        "aab",
        "foo 42 bar",
    ];
    for (pattern, f) in patterns {
        let re = compile(pattern, f);
        assert!(re.is_linear(), "{pattern}");
        for text in texts {
            // Lone surrogates cannot be written in a `&str`.
            let units = if text == "LONE" {
                vec![0x78, 0xD83D, 0xDE00, 0xD800, 0x7A, 0xDC00, 0x61]
            } else {
                utf16(text)
            };
            for start in 0..=units.len() {
                for sticky in [false, true] {
                    let got = re.exec_utf16(&units, start, sticky).unwrap();
                    let mut adjusted = start;
                    if re.flags.unicode_mode()
                        && start > 0
                        && start < units.len()
                        && is_low(units[start])
                        && is_high(units[start - 1])
                    {
                        adjusted -= 1;
                    }
                    let want = reference(&re, &units, adjusted, sticky);
                    assert_eq!(
                        got, want,
                        "/{pattern}/{f} on {text:?} from {start} sticky {sticky}"
                    );
                }
            }
        }
    }
}

/// A pattern run a few times on short subjects never builds its automata; one run often, or on
/// a long subject, does.
#[test]
fn tiers_up_to_the_automata() {
    let re = compile("(\\w+)@(\\w+)", "");
    let short = utf16("mail me@host now");
    for _ in 0..10 {
        assert_eq!(
            re.exec_utf16(&short, 0, false).unwrap().unwrap()[1],
            Some((5, 7))
        );
    }
    assert!(!re.built::<u16>());
    let mut runs = 0;
    while !re.built::<u16>() {
        assert_eq!(
            re.exec_utf16(&short, 0, false).unwrap().unwrap()[2],
            Some((8, 12))
        );
        runs += 1;
        assert!(runs < 100_000, "never tiers up");
    }
    let long = utf16(&format!("{}a@b", " ".repeat(TIER_UP_LEN + 1)));
    let re = compile("(\\w+)@(\\w+)", "");
    assert!(re.exec_utf16(&long, 0, false).unwrap().is_some());
    assert!(re.built::<u16>());
}

#[test]
fn k_without_named_groups_is_a_letter() {
    // Annex B: `\k` names a group only in Unicode mode or when the pattern has named groups.
    assert_eq!(find("\\k<x>", "", "ak<x>"), Some((1, 5)));
    assert_eq!(find("\\k", "", "xk"), Some((1, 2)));
    assert!(Regex::new(&utf16("\\k<x>"), flags("u"), &Builtin).is_err());
    assert!(Regex::new(&utf16("(?<y>a)\\k<x>"), flags(""), &Builtin).is_err());
}

#[test]
fn checking_agrees_with_parsing() {
    // The check-only parse builds no tree; it must accept and reject exactly what parsing does.
    let patterns = [
        "a+b",
        "(a|ab)(c|bcd)(d*)",
        "^abc$",
        "(?<=\\$)\\d+",
        "(?<!\\$)\\b\\d+",
        "(a)\\1",
        "(?<x>b)\\k<x>",
        "\\k<x>",
        "(?<a>.)(?<a>.)",
        "(?<a>.)|(?<a>.)",
        "(?=a)*",
        "(?<=a)*",
        "(?!a){2}",
        "\\b+",
        "^*",
        "$?",
        "[a-z]",
        "[z-a]",
        "[\\d-z]",
        "[\\w-\\d]",
        "[^\\s\\S]",
        "\\p{Lu}",
        "\\p{Foo}",
        "[\\p{L}--[a-z]]",
        "[\\q{abc}]",
        "[^\\q{abc}]",
        "a{2,1}",
        "a{1,2}?",
        "{",
        "}",
        "]",
        "(",
        ")",
        "(?:a",
        "(?i:a)",
        "(?ii:a)",
        "(?i-i:a)",
        "\\1(a)",
        "\\2(a)",
        "(?<n>a)\\k<m>",
        "\\u{1F600}",
        "\\uD83D\\uDE00",
        "[\\uD83D\\uDE00-\\u{1F601}]",
        "\\c",
        "\\ca",
        "\\x4",
        "\\x41",
        "\\0",
        "\\07",
        "[\\1]",
        "a|b|",
        "|",
        "(?:)",
        "\\Z",
        "x\\z",
        "[\\p{RGI_Emoji}]",
        "[\\p{RGI_Emoji}--\\q{a}]",
        "((((a))))*",
    ];
    for p in patterns {
        for f in ["", "u", "v", "i", "iu", "iv", "m", "s"] {
            let units = utf16(p);
            let flags = flags(f).parse();
            let parsed = super::parse::parse_pattern(&units, flags, &Builtin).is_ok();
            let checked = super::parse::check_pattern(&units, flags, &Builtin).is_ok();
            assert_eq!(parsed, checked, "/{p}/{f}");
        }
    }
}

/// A compiled pattern stays small until it is searched: pages compile hundreds of them (mermaid
/// about a thousand), and the automata and first-unit table are built only when needed.
#[test]
fn unbuilt_regex_is_small() {
    assert!(
        std::mem::size_of::<Regex>() <= 256,
        "Regex is {} bytes",
        std::mem::size_of::<Regex>()
    );
}

/// A small deterministic generator (xorshift).
struct Random(u64);

impl Random {
    const fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() >> 16).unwrap_or(0) % n
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len())]
    }
}

const ATOMS: &[&str] = &[
    "a",
    "b",
    "c",
    "A",
    "K",
    "s",
    "k",
    "0",
    "-",
    "\\.",
    ".",
    "\\d",
    "\\D",
    "\\w",
    "\\W",
    "\\s",
    "\\S",
    "[ab]",
    "[^a]",
    "[a-c]",
    "[^a-z]",
    "[A-Z]",
    "[^\\s]",
    "[\\w-]",
    "\\n",
    "\u{e9}",
    "\u{b5}",
    "[\u{e0}-\u{ff}]",
    "\u{17f}",
    "\u{212a}",
    "\\u{1F600}",
    "\u{1F600}",
    "[^]",
    "[]",
    "\\uD83D",
    "\\uDE00",
    "[\u{1F600}-\u{1F601}a]",
    "[\u{100}-\u{20ff}]",
    "\u{3c3}",
    "ab",
    "abc",
];
const COMMON: &[&str] = &["a", "b", ".", "\\w", "[ab]", "[^c]"];
const ASSERTIONS: &[&str] = &["^", "$", "\\b", "\\B"];
const QUANTIFIERS: &[&str] = &[
    "*", "+", "?", "*?", "+?", "??", "{2}", "{0}", "{1,2}", "{2,3}?", "{0,2}", "{1,}", "{2,}?",
];

/// A random pattern: `groups` counts its groups so far.
fn pattern(random: &mut Random, depth: usize, groups: &mut usize, flags: &str) -> String {
    let sets = flags.contains('v');
    let unicode = sets || flags.contains('u');
    let mut out = String::new();
    for _ in 0..=random.below(4) {
        let choice = random.below(if depth == 0 { 8 } else { 20 });
        let mut quantifiable = true;
        match choice {
            0..=5 => {
                // Half of the time one the subjects are full of, so that patterns match.
                let common = random.below(2) == 0;
                let atom = random.pick(if common { COMMON } else { ATOMS });
                // `\u{...}` is a repeated `u` without the flags.
                out.push_str(if atom.starts_with("\\u{") && !unicode {
                    "u"
                } else {
                    atom
                });
            }
            6 => {
                out.push_str(random.pick(ASSERTIONS));
                quantifiable = false;
            }
            7 if sets => out.push_str(random.pick(&[
                "[\\q{ab|b|}]",
                "[\\q{abc|ab}c]",
                "[\\w--[a-b]]",
                "[\\w&&[^k]]",
            ])),
            7 => {
                // A group to come counts too: the reference then matches the empty string.
                let _ = write!(out, "(?:\\{}|b)", random.below(3) + 1);
            }
            8..=12 => {
                *groups += 1;
                out.push('(');
                if random.below(4) == 0 {
                    let _ = write!(out, "?<g{groups}>");
                }
                out.push_str(&pattern(random, depth - 1, groups, flags));
                out.push(')');
            }
            13 | 14 => {
                out.push_str(random.pick(&["(?:", "(?:", "(?i:", "(?-i:", "(?s:", "(?m-i:"]));
                out.push_str(&pattern(random, depth - 1, groups, flags));
                out.push(')');
            }
            15 | 16 => {
                out.push_str("(?:");
                for i in 0..=random.below(3) {
                    if i > 0 {
                        out.push('|');
                    }
                    out.push_str(&pattern(random, depth - 1, groups, flags));
                }
                out.push(')');
            }
            _ => {
                out.push_str(random.pick(&["(?=", "(?!", "(?<=", "(?<!"]));
                out.push_str(&pattern(random, depth - 1, groups, flags));
                out.push(')');
                quantifiable = false;
            }
        }
        if quantifiable && random.below(3) == 0 {
            out.push_str(random.pick(QUANTIFIERS));
        }
    }
    if random.below(6) == 0 {
        out.push('|');
        if random.below(3) > 0 {
            out.push_str(&pattern(random, depth.saturating_sub(1), groups, flags));
        }
    }
    out
}

/// Holds every engine a pattern can run on against the specification's matcher, on generated
/// patterns and subjects, from every start, sticky or not, over both encodings. Returns how
/// many patterns compiled and how many of those matched something.
fn differential(seed: u64, cases: usize) -> (usize, usize) {
    const UNITS: &[u16] = &[
        0x61, 0x61, 0x62, 0x62, 0x63, 0x41, 0x4B, 0x6B, 0x73, 0x53, 0x30, 0x2D, 0x2E, 0x20, 0x0A,
        0xE9, 0xC9, 0xB5, 0x17F, 0x212A, 0x3C3, 0x3C2, 0x3BC, 0xD83D, 0xDE00, 0xDE01, 0x2028,
    ];
    let mut random = Random(seed);
    let (mut compiled, mut matched) = (0, 0);
    for _ in 0..cases {
        let f = random.pick(&[
            "", "", "i", "i", "m", "s", "u", "iu", "v", "iv", "ims", "imsu",
        ]);
        let source = pattern(&mut random, 3, &mut 0, f);
        let Ok(re) = Regex::new(&utf16(&source), flags(f), &Builtin) else {
            continue;
        };
        compiled += 1;
        let mut any = false;
        for _ in 0..4 {
            let narrow = random.below(2) == 0;
            let units: Vec<u16> = (0..random.below(10))
                .map(|_| {
                    let common = random.below(2) == 0;
                    UNITS[random.below(if common { 4 } else { UNITS.len() })]
                })
                .filter(|&u| !narrow || u < 256)
                .collect();
            let bytes: Option<Vec<u8>> = units.iter().map(|&u| u8::try_from(u).ok()).collect();
            for start in 0..=units.len() {
                for sticky in [false, true] {
                    any |= agree(&re, &source, f, &units, bytes.as_deref(), (start, sticky));
                }
            }
        }
        matched += usize::from(any);
    }
    (compiled, matched)
}

/// Whether there was a match, once every engine agrees on it.
fn agree(
    re: &Regex,
    source: &str,
    f: &str,
    units: &[u16],
    bytes: Option<&[u8]>,
    (start, sticky): (usize, bool),
) -> bool {
    let mut from = start;
    if re.flags.unicode_mode()
        && start > 0
        && start < units.len()
        && is_low(units[start])
        && is_high(units[start - 1])
    {
        from -= 1;
    }
    let mut at = from;
    let want = loop {
        // Patterns too complex for the reference are not compared.
        let Ok(found) = reference::match_at(&re.pattern, re.data, units, at, re.flags.matching())
        else {
            return false;
        };
        if found.is_some() || sticky || at >= units.len() {
            break found;
        }
        let pair = re.flags.unicode_mode()
            && is_high(units[at])
            && units.get(at + 1).is_some_and(|&u| is_low(u));
        at += if pair { 2 } else { 1 };
    };
    let what = || format!("/{source}/{f} on {units:x?} from {start} sticky {sticky}");
    let mut budget = u64::MAX;
    let got = re.backtrack(units, from, sticky, &mut budget).unwrap();
    assert_eq!(got, want, "{}", what());
    assert_eq!(
        re.exec_utf16(units, start, sticky).unwrap(),
        want,
        "{}",
        what()
    );
    if let Some(bytes) = bytes {
        let got = re.backtrack(bytes, from, sticky, &mut budget).unwrap();
        assert_eq!(got, want, "latin1 {}", what());
    }
    if let Some(slots) = re
        .program::<u16>()
        .map(|program| program.captures_at(units, from, sticky).unwrap())
    {
        let end = slots.map(|slots| (slots[0], slots[1]));
        assert_eq!(end, want.as_ref().and_then(|c| c[0]), "automata {}", what());
    }
    want.is_some()
}

#[test]
fn engines_match_the_specification_on_generated_patterns() {
    let (compiled, matched) = differential(0x9E37_79B9_7F4A_7C15, 6000);
    // The generator must keep producing patterns that compile and match.
    assert!(compiled > 3500, "{compiled}");
    assert!(matched * 5 > compiled * 2, "{matched} of {compiled}");
}

/// `cargo test --release -p switchy_regex -- --ignored generated`
#[test]
#[ignore = "takes a minute in release builds"]
fn engines_match_the_specification_on_many_generated_patterns() {
    for seed in 1..=20 {
        differential(seed * 0x2545_F491_4F6C_DD1D, 20_000);
    }
}

/// Every group of the match in `text` from `start`, on the backtracking matcher.
fn groups(pattern: &str, f: &str, text: &str, start: usize, sticky: bool) -> Option<Captures> {
    let re = compile(pattern, f);
    let units = utf16(text);
    let found = re
        .backtrack(&units, start, sticky, &mut u64::MAX.clone())
        .unwrap();
    // The automata, when they can run the pattern, and the public search agree.
    assert_eq!(re.exec_utf16(&units, start, sticky).unwrap(), found);
    if let Some(program) = re.program::<u16>() {
        let slots = program.captures_at(&units, start, sticky).unwrap();
        assert_eq!(
            slots.map(|s| (s[0], s[1])),
            found.as_ref().and_then(|c| c[0]),
            "{pattern}"
        );
    }
    found
}

#[test]
fn repeated_characters_stop_where_the_rest_can_go_on() {
    let spans = |c: Option<Captures>| c.unwrap();
    // What follows is disjoint from the run: one place to stop.
    assert_eq!(
        spans(groups("(\\d+)(\\.\\d+)?%", "", "12.50%", 0, false)),
        vec![Some((0, 6)), Some((0, 2)), Some((2, 5))]
    );
    assert_eq!(groups("\\w*$", "", "ab c-", 0, true), None);
    // Not disjoint: the run gives characters back, last first.
    assert_eq!(
        spans(groups("(.*)(a.)", "", "xayaz", 0, false)),
        vec![Some((0, 5)), Some((0, 3)), Some((3, 5))]
    );
    // Never below its least count, nor past its most.
    assert_eq!(groups("a{2,3}ab", "", "aab", 0, false), None);
    assert_eq!(groups("^a{2,3}b", "", "aaaab", 0, false), None);
    assert_eq!(
        spans(groups("(a{2,3})(a*)b", "", "aaaab", 0, false)),
        vec![Some((0, 5)), Some((0, 3)), Some((3, 4))]
    );
    // Lazy: stops where what follows can start, and goes on when it fails there.
    assert_eq!(
        spans(groups("^(.+?)(deg|rad)$", "i", "degreeRAD", 0, false)),
        vec![Some((0, 9)), Some((0, 6)), Some((6, 9))]
    );
    assert_eq!(groups("^a{0,2}?b", "", "aaab", 0, false), None);
    // What follows can be the end, a line's end, or empty.
    assert_eq!(
        spans(groups("a*?$", "m", "aa\nb", 0, false)),
        vec![Some((0, 2))]
    );
    assert_eq!(
        spans(groups("(a*)(?:b|)", "", "aac", 0, false)),
        vec![Some((0, 2)), Some((0, 2))]
    );
    // A pair is one character to give back.
    assert_eq!(
        spans(groups("(.*)(.)", "u", "a\u{1F600}\u{1F601}", 0, false)),
        vec![Some((0, 5)), Some((0, 3)), Some((3, 5))]
    );
    assert_eq!(
        spans(groups(
            "(?<=(.*)(.))b",
            "u",
            "\u{1F600}\u{1F601}b",
            0,
            false
        )),
        vec![Some((4, 5)), Some((0, 2)), Some((2, 4))]
    );
}

#[test]
fn anchored_and_sticky_searches_try_one_position() {
    assert_eq!(groups("^b", "", "ab", 1, false), None);
    assert_eq!(groups("(?:^a|^b)c", "", "xbc", 1, false), None);
    assert_eq!(
        groups("(?:^|b)c", "", "abc", 0, false).unwrap()[0],
        Some((1, 3))
    );
    assert_eq!(
        groups("^b", "m", "a\nb", 0, false).unwrap()[0],
        Some((2, 3))
    );
    assert_eq!(
        groups("(?m:^b)", "", "a\nb", 1, false).unwrap()[0],
        Some((2, 3))
    );
    assert_eq!(groups("(?-m:^b)", "m", "a\nb", 1, false), None);
    assert_eq!(
        groups("(?:^a)?b", "", "xb", 0, false).unwrap()[0],
        Some((1, 2))
    );
    assert_eq!(groups("b", "", "ab", 0, true), None);
    assert_eq!(groups("b", "", "ab", 1, true).unwrap()[0], Some((1, 2)));
    // Empty matches, at the end too.
    assert_eq!(groups("b*", "", "ab", 0, true).unwrap()[0], Some((0, 0)));
    assert_eq!(groups("b*", "", "ab", 2, false).unwrap()[0], Some((2, 2)));
    assert_eq!(groups("$", "", "ab", 0, false).unwrap()[0], Some((2, 2)));
    assert_eq!(groups("b", "", "ab", 2, false), None);
}

#[test]
fn taking_a_choice_back_restores_the_groups() {
    // The first alternative sets a group, then fails.
    assert_eq!(
        groups("(?:(a)b|(a)c)", "", "ac", 0, false).unwrap(),
        vec![Some((0, 2)), None, Some((0, 1))]
    );
    // An iteration that fails leaves the groups of the one before.
    assert_eq!(
        groups("(?:(a)|(b)(?=c))+", "", "abab", 0, false).unwrap(),
        vec![Some((0, 1)), Some((0, 1)), None]
    );
    assert_eq!(
        groups("(?:(?<x>a)|b){2,3}c", "", "aabc", 0, false).unwrap(),
        vec![Some((0, 4)), None]
    );
    // A lookahead's groups stay, one way only; a negative one's never.
    assert_eq!(
        groups("(?=(a*))a*b\\1", "", "aabaa", 0, false).unwrap(),
        vec![Some((0, 5)), Some((0, 2))]
    );
    assert_eq!(
        groups("(?=(a+))\\1b", "", "aab", 0, false).unwrap(),
        vec![Some((0, 3)), Some((0, 2))]
    );
    assert_eq!(groups("^(?=(a+))a\\1", "", "aab", 0, false), None);
    assert_eq!(
        groups("(?!(a)b)a(\\1c)", "", "ac", 0, false).unwrap(),
        vec![Some((0, 2)), None, Some((1, 2))]
    );
    // Lookbehind matches backward: the later group takes first.
    assert_eq!(
        groups("(?<=(\\d+)(\\d+))$", "", "1053", 0, false).unwrap(),
        vec![Some((4, 4)), Some((0, 1)), Some((1, 4))]
    );
    // References in Unicode mode compare characters, with their case variants.
    assert_eq!(
        find("(\u{10400})\\1", "iu", "\u{10400}\u{10428}"),
        Some((0, 4))
    );
    assert_eq!(find("(k)\\1", "iu", "k\u{212A}"), Some((0, 2)));
    let re = compile("(\\uD83D)\\1", "u");
    let units = [0xD83D, 0xD83D, 0xDE00];
    assert_eq!(re.exec_utf16(&units, 0, false).unwrap(), None);
}

#[test]
fn long_subjects_need_no_recursion() {
    // Lookaround keeps these on the backtracking matcher.
    let text = utf16(&"a".repeat(1_000_000));
    for (pattern, end) in [
        ("(?:(?=a)a)*", 1_000_000),
        ("(?:(?!b)[^])*", 1_000_000),
        ("(?:(?=a)(a)){0,200000}", 200_000),
        ("(?:(?=a)a)+?$", 1_000_000),
    ] {
        let re = compile(pattern, "");
        assert!(!re.is_linear());
        let found = re.exec_utf16(&text, 0, false).unwrap().unwrap();
        assert_eq!(found[0], Some((0, end)), "{pattern}");
    }
}

#[test]
fn catastrophic_patterns_run_out_of_steps() {
    // Exponential, and beyond the automata: the step limit must stop each of them.
    let text = utf16(&"a".repeat(64));
    let bytes = [b'a'; 64];
    for (pattern, f) in [
        ("(?=a)(?:a|a)*b", ""),
        ("(?=a)(a+)+b", ""),
        ("(a*)*\\1b", ""),
        ("(?=a)(?:a|aa)+$x", ""),
        ("(?=a)(?:a?){64}b", ""),
        ("(?=(?:a|a)*b)", "i"),
        ("(?<=b(?:a|a)*)$", ""),
        ("(?!(?:a|a)*b)a{99}", "u"),
        ("(?=a)(?:(?:a|a){2,})*?b", ""),
    ] {
        let re = compile(pattern, f);
        assert!(!re.is_linear(), "{pattern}");
        let mut budget = 3_000_000;
        assert_eq!(
            re.backtrack(&text, 0, false, &mut budget),
            Err(MatchError::TooComplex),
            "/{pattern}/{f}"
        );
        let mut budget = 3_000_000;
        assert_eq!(
            re.backtrack(&bytes[..], 0, false, &mut budget),
            Err(MatchError::TooComplex),
            "latin1 /{pattern}/{f}"
        );
    }
    // Iterations that consume nothing are steps too, and memory is bounded.
    let re = compile("(?=a)(?:(?:)){4000000000}", "");
    assert_eq!(
        re.backtrack(&text, 0, false, &mut 3_000_000),
        Err(MatchError::TooComplex)
    );
    let long = utf16(&"a".repeat(3_000_000));
    let re = compile("(?:(?=a)a)*b", "");
    assert_eq!(re.exec_utf16(&long, 0, false), Err(MatchError::TooComplex));
}

#[test]
fn many_groups_on_a_long_subject_stay_within_the_limits() {
    let text = utf16(&"ab".repeat(20_000));
    // As many threads as slots each: giving every state slots took gigabytes.
    let re = compile(&"(a|b)*".repeat(2000), "");
    assert_eq!(re.exec_utf16(&text, 0, false), Err(MatchError::TooComplex));
    assert!(re.memory_usage() < 16 << 20, "{}", re.memory_usage());
    // The same with few groups works.
    let re = compile(&"(a|b)*".repeat(20), "");
    let found = re.exec_utf16(&text, 0, false).unwrap().unwrap();
    assert_eq!(found[0], Some((0, text.len())));
    assert_eq!(found[1], Some((text.len() - 1, text.len())));
}

#[test]
fn scanning_to_the_end_from_every_position_gives_up() {
    // Each attempt reads the whole text and fails: that is work too, though nothing is
    // chosen or repeated.
    let text = utf16(&"a".repeat(1_000_000));
    for pattern in ["(?=a*x)a", "(?=a*?x)a", "(?=a*b*x)a", "(?=a*?b*x)a"] {
        let re = compile(pattern, "");
        assert_eq!(
            re.backtrack(&text, 0, false, &mut 3_000_000),
            Err(MatchError::TooComplex),
            "{pattern}"
        );
    }
}

#[test]
fn steps_add_up() {
    let re = compile("(?=(a*)*b)a", "");
    let text = utf16(&"a".repeat(12));
    assert_eq!(re.steps(), 0);
    re.exec_utf16(&text, 0, false).unwrap();
    let once = re.steps();
    assert!(once > 100, "{once}");
    re.exec_utf16(&text, 0, false).unwrap();
    assert_eq!(re.steps(), 2 * once);
}

#[test]
fn memory_grows_with_what_matches_build() {
    let re = compile("(?:a|b)*a(?:a|b){14}c", "");
    assert_eq!(re.memory_usage(), 0);
    re.exec_utf16(&utf16("ab"), 0, false).unwrap();
    let machine = re.memory_usage();
    assert!(machine > 0);
    let mut seed = 1_u32;
    let text: Vec<u16> = (0..30_000)
        .map(|_| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            0x61 + u16::from(seed >> 16 & 1 == 1)
        })
        .collect();
    re.exec_utf16(&text, 0, false).unwrap();
    // The states of the lazy DFA fill its cache.
    assert!(re.memory_usage() > 1 << 20, "{}", re.memory_usage());
}

#[test]
fn references_to_one_name_share_its_groups() {
    let groups = vec!["(?<a>x)"; 3000].join("|");
    let pattern = format!("(?:{groups}){}", "\\k<a>".repeat(3000));
    let parsed = compile(&pattern, "").pattern;
    let Node::Seq(items) = &parsed.node else {
        panic!("a sequence");
    };
    let shared = |node: &Node| match node {
        Node::BackRef(groups) => std::sync::Arc::clone(groups),
        other => panic!("a back reference, not {other:?}"),
    };
    let first = shared(&items[1]);
    assert_eq!(first.len(), 3000);
    assert!(std::sync::Arc::ptr_eq(&first, &shared(&items[3000])));
    let re = compile("(?:(?<a>x)|(?<a>y))\\k<a>", "");
    let found = re.exec_utf16(&utf16("xyy"), 0, false).unwrap().unwrap();
    assert_eq!(found[0], Some((1, 3)));
}

#[test]
fn groups_of_one_name_must_exclude_each_other() {
    for (pattern, valid) in [
        ("(?<a>x)|(?<a>y)|(?<a>z)", true),
        ("(?:(?<a>x)|(?<a>y))(?<a>z)", false),
        ("(?<a>x)(?:(?<a>y)|(?<a>z))", false),
        ("(?:(?:(?<a>x)|(?<a>y))|(?<a>z))", true),
        ("(?:(?<a>x)|(?:(?<a>y)|(?<a>z)))", true),
        ("(?<a>x)|(?:(?<a>y)|b)(?<a>z)", false),
        ("(?<a>x)|(?<b>y)(?<a>z)|(?<b>.)", true),
        ("(?<a>(?<a>x))", false),
    ] {
        let units = utf16(pattern);
        let flags = flags("u");
        assert_eq!(
            Regex::new(&units, flags, &Builtin).is_ok(),
            valid,
            "{pattern}"
        );
        assert_eq!(
            Regex::validate(&units, flags, &Builtin).is_ok(),
            valid,
            "{pattern}"
        );
    }
}

#[test]
fn case_variants_are_found_when_compiling() {
    // Each class's bitmap against `Canonicalize`, for every unit below 256.
    let classes = [
        "[a-c]",
        "[^k]",
        "\\w",
        "\\W",
        "\\s",
        "[\u{e0}-\u{ef}]",
        "[^\u{b5}]",
        "[\u{3bc}]",
        "[\u{178}]",
        "[\u{17f}]",
        "[\u{212a}\u{212b}]",
        "[^]",
        "[]",
        "[0-9]",
        "[\\x80-\\uffff]",
        "k",
        "s",
        "\u{b5}",
        "\u{df}",
        "\u{1e9e}",
        "\u{e5}",
        "@",
        "[@-\\[]",
    ];
    for class in classes {
        for f in ["", "i", "u", "iu", "v", "iv"] {
            let re = compile(class, f);
            for unit in (0..0x250).chain([0x39C, 0x3BC, 0x1E9E, 0x212A, 0x212B]) {
                let units = [unit];
                let want = reference(&re, &units, 0, true);
                let got = re.backtrack(&units, 0, true, &mut 100_000).unwrap();
                assert_eq!(got, want, "/{class}/{f} on {unit:x}");
                assert_eq!(re.exec_utf16(&units, 0, false).unwrap(), want);
            }
        }
    }
}
