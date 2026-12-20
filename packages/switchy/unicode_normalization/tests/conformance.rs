//! `NormalizationTest.txt` (UAX #15 conformance), run through every entry point: `&str`,
//! UTF-16, the `char` iterator adapter, `normalize_to`, `is_normalized` and the quick check.

mod common;

use std::borrow::Cow;
use std::collections::BTreeSet;

use switchy_unicode_normalization::{
    Form, IsNormalized, NormalizeExt, UNICODE_VERSION, is_normalized, is_normalized_utf16,
    normalize, normalize_to, normalize_utf16, quick_check, quick_check_utf16,
};

const FORMS: [Form; 4] = [Form::Nfc, Form::Nfd, Form::Nfkc, Form::Nfkd];

/// Checks `normalize(input, form) == expected` through every API, returning a description
/// of the first disagreement.
fn check(input: &str, form: Form, expected: &str) -> Result<(), String> {
    let fail = |api: &str, got: &str| {
        Err(format!(
            "{form} {api}: {:04X?} -> {:04X?}, expected {:04X?}",
            input.chars().map(u32::from).collect::<Vec<_>>(),
            got.chars().map(u32::from).collect::<Vec<_>>(),
            expected.chars().map(u32::from).collect::<Vec<_>>()
        ))
    };
    let got = normalize(input, form);
    if got != expected {
        return fail("str", &got);
    }
    if matches!(got, Cow::Borrowed(_)) != (input == expected) {
        return fail("str borrowing", &got);
    }
    let mut appended = String::from("<");
    normalize_to(input, form, &mut appended);
    if appended[1..] != *expected {
        return fail("normalize_to", &appended[1..]);
    }
    let units: Vec<u16> = input.encode_utf16().collect();
    let got16 = String::from_utf16(&normalize_utf16(&units, form)).unwrap();
    if got16 != expected {
        return fail("utf16", &got16);
    }
    let streamed: String = input.chars().normalized(form).collect();
    if streamed != expected {
        return fail("iterator", &streamed);
    }
    let normalized = input == expected;
    if is_normalized(input, form) != normalized || is_normalized_utf16(&units, form) != normalized {
        return fail("is_normalized", &got);
    }
    let qc = quick_check(input, form);
    if qc != quick_check_utf16(&units, form)
        || (qc == IsNormalized::Yes && !normalized)
        || (qc == IsNormalized::No && normalized)
    {
        return fail(&format!("quick_check ({qc:?})"), &got);
    }
    Ok(())
}

#[test]
fn normalization_test() {
    let text = common::data("NormalizationTest.txt");
    assert_eq!(common::version(&text), UNICODE_VERSION);
    let mut part = "";
    let mut part1_chars: BTreeSet<char> = BTreeSet::new();
    let mut lines = 0;
    let mut checks = 0;
    let mut failures = Vec::new();
    for line in text.lines().skip(1) {
        if let Some(p) = line.strip_prefix('@') {
            part = p.split_whitespace().next().unwrap_or(p);
            continue;
        }
        let cols: Vec<String> = line.split(';').take(5).map(common::hex_string).collect();
        assert_eq!(cols.len(), 5, "{line}");
        if part == "Part1" {
            part1_chars.insert(cols[0].chars().next().unwrap());
        }
        lines += 1;
        // c2 == NFC(c1) == NFC(c2) == NFC(c3); c4 == NFC(c4) == NFC(c5)
        // c3 == NFD(c1) == NFD(c2) == NFD(c3); c5 == NFD(c4) == NFD(c5)
        // c4 == NFKC(c1..c5); c5 == NFKD(c1..c5)
        let expectations: [(Form, [usize; 5]); 4] = [
            (Form::Nfc, [1, 1, 1, 3, 3]),
            (Form::Nfd, [2, 2, 2, 4, 4]),
            (Form::Nfkc, [3; 5]),
            (Form::Nfkd, [4; 5]),
        ];
        for (form, targets) in expectations {
            for (source, target) in targets.into_iter().enumerate() {
                checks += 1;
                if let Err(e) = check(&cols[source], form, &cols[target]) {
                    failures.push(format!("{part} {e}"));
                }
            }
        }
    }
    // Part 1 lists every character that changes; all others are invariant.
    let mut invariant = 0;
    for c in common::scalars().filter(|c| !part1_chars.contains(c)) {
        let s = c.to_string();
        for form in FORMS {
            invariant += 1;
            if let Err(e) = check(&s, form, &s) {
                failures.push(format!("invariant {e}"));
            }
        }
    }
    println!(
        "NormalizationTest.txt {UNICODE_VERSION}: {lines} lines, {} / {checks} checks pass; \
         {} / {invariant} invariant-character checks pass",
        checks
            - failures
                .iter()
                .filter(|f| !f.starts_with("invariant"))
                .count(),
        invariant
            - failures
                .iter()
                .filter(|f| f.starts_with("invariant"))
                .count(),
    );
    assert!(
        failures.is_empty(),
        "{} failures, first: {:#?}",
        failures.len(),
        &failures[..failures.len().min(20)]
    );
}

/// Normalizing many test strings joined by `|` (which composes with nothing) agrees with
/// normalizing them one by one: exercises segmentation in long text.
#[test]
fn concatenations() {
    let text = common::data("NormalizationTest.txt");
    let rows: Vec<Vec<String>> = text
        .lines()
        .skip(1)
        .filter(|l| !l.starts_with('@'))
        .map(|l| l.split(';').take(5).map(common::hex_string).collect())
        .collect();
    for form in FORMS {
        let target = match form {
            Form::Nfc => 1,
            Form::Nfd => 2,
            Form::Nfkc => 3,
            Form::Nfkd => 4,
        };
        for chunk in rows.chunks(97) {
            let input: String = chunk.iter().map(|r| format!("{}|", r[0])).collect();
            let expected: String = chunk.iter().map(|r| format!("{}|", r[target])).collect();
            assert_eq!(normalize(&input, form), expected, "{form}");
            let streamed: String = input.chars().normalized(form).collect();
            assert_eq!(streamed, expected, "{form} iterator");
        }
    }
}
