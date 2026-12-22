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
            backtrack::match_at(&re.pattern, re.data, input, at, re.flags.matching()).unwrap()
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
