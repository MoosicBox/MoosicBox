//! Every code point against the vendored `DerivedNormalizationProps.txt` (quick-check
//! values, `NFKC_Casefold`, `NFKC_Simple_Casefold`, `Changes_When_NFKC_Casefolded`) and
//! `CaseFolding.txt` (full and simple folding).

mod common;

use std::collections::{BTreeMap, BTreeSet};

use switchy_unicode_normalization::{
    Form, IsNormalized, NormalizeExt, UNICODE_VERSION, case_fold, case_fold_char, case_fold_utf16,
    changes_when_nfkc_casefolded, is_nfkc_casefolded, quick_check_char, simple_case_fold,
    simple_case_fold_str, simple_case_fold_utf16, to_nfkc_casefold, to_nfkc_casefold_utf16,
    to_nfkc_simple_casefold, to_nfkc_simple_casefold_utf16,
};

#[test]
fn derived_normalization_props() {
    let text = common::data("DerivedNormalizationProps.txt");
    assert_eq!(common::version(&text), UNICODE_VERSION);
    let mut qc: BTreeMap<(&str, u32), &str> = BTreeMap::new();
    let mut cf: BTreeMap<u32, String> = BTreeMap::new();
    let mut scf: BTreeMap<u32, String> = BTreeMap::new();
    let mut cwkcf: BTreeSet<u32> = BTreeSet::new();
    for (first, last, fields) in common::ucd_lines(&text) {
        for cp in first..=last {
            match fields[0] {
                p @ ("NFC_QC" | "NFD_QC" | "NFKC_QC" | "NFKD_QC") => {
                    qc.insert((p, cp), fields[1]);
                }
                "NFKC_CF" => {
                    cf.insert(cp, common::hex_string(fields[1]));
                }
                "NFKC_SCF" => {
                    scf.insert(cp, common::hex_string(fields[1]));
                }
                "Changes_When_NFKC_Casefolded" => {
                    cwkcf.insert(cp);
                }
                _ => {}
            }
        }
    }
    let mut failures = Vec::new();
    for c in common::scalars() {
        let cp = u32::from(c);
        for (name, form) in [
            ("NFC_QC", Form::Nfc),
            ("NFD_QC", Form::Nfd),
            ("NFKC_QC", Form::Nfkc),
            ("NFKD_QC", Form::Nfkd),
        ] {
            let expected = match qc.get(&(name, cp)).copied() {
                Some("N") => IsNormalized::No,
                Some("M") => IsNormalized::Maybe,
                _ => IsNormalized::Yes,
            };
            if quick_check_char(c, form) != expected {
                failures.push(format!("{name} {cp:04X}"));
            }
        }
        let s = c.to_string();
        let units: Vec<u16> = s.encode_utf16().collect();
        let expected_cf = cf.get(&cp).cloned().unwrap_or_else(|| s.clone());
        let got = to_nfkc_casefold(&s);
        let got16 = String::from_utf16(&to_nfkc_casefold_utf16(&units)).unwrap();
        let streamed: String = s.chars().nfkc_casefold().collect();
        if got != expected_cf || got16 != expected_cf || streamed != expected_cf {
            failures.push(format!(
                "NFKC_CF {cp:04X}: {got:?}, expected {expected_cf:?}"
            ));
        }
        let expected_scf = scf.get(&cp).cloned().unwrap_or_else(|| s.clone());
        let got = to_nfkc_simple_casefold(&s);
        let got16 = String::from_utf16(&to_nfkc_simple_casefold_utf16(&units)).unwrap();
        let streamed: String = s.chars().nfkc_simple_casefold().collect();
        if got != expected_scf || got16 != expected_scf || streamed != expected_scf {
            failures.push(format!(
                "NFKC_SCF {cp:04X}: {got:?}, expected {expected_scf:?}"
            ));
        }
        let changes = cwkcf.contains(&cp);
        if changes_when_nfkc_casefolded(c) != changes || is_nfkc_casefolded(&s) == changes {
            failures.push(format!("CWKCF {cp:04X}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} failures: {:#?}",
        failures.len(),
        &failures[..failures.len().min(20)]
    );
}

#[test]
fn nfkc_casefold_strings() {
    // Characters interact after mapping: NFC runs over the mapped string.
    assert_eq!(to_nfkc_casefold("A\u{301}"), "\u{e1}");
    assert_eq!(to_nfkc_casefold("\u{212b}"), "\u{e5}");
    assert_eq!(to_nfkc_casefold("e\u{ad}\u{301}"), "\u{e9}");
    assert_eq!(to_nfkc_casefold("\u{1e9e}\u{fb03}"), "ssffi");
    assert_eq!(to_nfkc_casefold("\u{3392}"), "mhz");
    assert_eq!(to_nfkc_simple_casefold("\u{1e9e}"), "\u{df}");
    assert!(is_nfkc_casefolded("strasse"));
    assert!(!is_nfkc_casefolded("e\u{301}"));
}

#[test]
fn case_folding() {
    let text = common::data("CaseFolding.txt");
    assert_eq!(common::version(&text), UNICODE_VERSION);
    let mut full: BTreeMap<u32, String> = BTreeMap::new();
    let mut simple: BTreeMap<u32, char> = BTreeMap::new();
    for (cp, _, fields) in common::ucd_lines(&text) {
        let mapping = common::hex_string(fields[1]);
        match fields[0] {
            "C" => {
                full.insert(cp, mapping.clone());
                simple.insert(cp, mapping.chars().next().unwrap());
            }
            "F" => {
                full.insert(cp, mapping);
            }
            "S" => {
                simple.insert(cp, mapping.chars().next().unwrap());
            }
            _ => {}
        }
    }
    let mut failures = Vec::new();
    let mut all = String::new();
    let mut all_full = String::new();
    let mut all_simple = String::new();
    for c in common::scalars() {
        let cp = u32::from(c);
        let s = c.to_string();
        let expected_full = full.get(&cp).cloned().unwrap_or_else(|| s.clone());
        let expected_simple = simple.get(&cp).copied().unwrap_or(c);
        if case_fold_char(c).collect::<String>() != expected_full || case_fold(&s) != expected_full
        {
            failures.push(format!("full {cp:04X}"));
        }
        if simple_case_fold(c) != expected_simple
            || simple_case_fold_str(&s) != expected_simple.to_string()
        {
            failures.push(format!("simple {cp:04X}"));
        }
        all.push(c);
        all_full.push_str(&expected_full);
        all_simple.push(expected_simple);
    }
    assert!(failures.is_empty(), "{failures:#?}");
    assert_eq!(case_fold(&all), all_full);
    assert_eq!(simple_case_fold_str(&all), all_simple);
    let units: Vec<u16> = all.encode_utf16().collect();
    assert_eq!(
        String::from_utf16(&case_fold_utf16(&units)).unwrap(),
        all_full
    );
    assert_eq!(
        String::from_utf16(&simple_case_fold_utf16(&units)).unwrap(),
        all_simple
    );
}
