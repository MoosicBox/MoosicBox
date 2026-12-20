//! Throughput report (not a test): run with
//!
//! ```sh
//! cargo test --release -p switchy_unicode_normalization --test throughput -- --ignored --nocapture
//! ```

use std::hint::black_box;
use std::time::{Duration, Instant};

use switchy_unicode_normalization::{
    Form, NormalizeExt, case_fold, is_normalized, nfd, normalize, normalize_utf16, to_nfkc_casefold,
};

fn repeat(sample: &str, bytes: usize) -> String {
    let mut s = String::with_capacity(bytes + sample.len());
    while s.len() < bytes {
        s.push_str(sample);
    }
    s
}

/// Runs `f` over `len` bytes for about half a second and returns MB/s.
fn measure(len: usize, mut f: impl FnMut() -> usize) -> f64 {
    let start = Instant::now();
    let mut runs = 0u32;
    while start.elapsed() < Duration::from_millis(500) {
        black_box(f());
        runs += 1;
    }
    #[allow(clippy::cast_precision_loss)]
    let mb = (len as f64) * f64::from(runs) / 1e6;
    mb / start.elapsed().as_secs_f64()
}

#[test]
#[ignore = "throughput report: run by hand in release mode"]
fn throughput() {
    let samples = [
        (
            "ASCII",
            "The quick brown fox jumps over the lazy dog. 0123456789 ",
        ),
        (
            "French (NFC)",
            "L'\u{e9}t\u{e9} \u{e0} No\u{eb}l, \u{e7}a co\u{fb}te tr\u{e8}s cher \u{e0} la for\u{ea}t. ",
        ),
        (
            "Vietnamese (NFC)",
            "Ti\u{1ebf}ng Vi\u{1ec7}t c\u{f3} d\u{1ea5}u thanh v\u{e0} d\u{1ea5}u ph\u{1ee5}. ",
        ),
        (
            "Korean (NFC)",
            "\u{d55c}\u{ad6d}\u{c5b4}\u{b294} \u{c544}\u{b984}\u{b2f5}\u{c2b5}\u{b2c8}\u{b2e4}. ",
        ),
        (
            "Japanese",
            "\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{30c6}\u{30ad}\u{30b9}\u{30c8}\u{3002} ",
        ),
    ];
    println!(
        "{:<18} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9}",
        "MB/s",
        "nfc",
        "nfd",
        "nfkc",
        "nfkd",
        "is_nfc",
        "nfc(nfd)",
        "utf16 nfc",
        "iter nfc",
        "nfkc_cf"
    );
    for (name, sample) in samples {
        let text = repeat(sample, 1 << 20);
        let decomposed = nfd(&text).into_owned();
        let units: Vec<u16> = text.encode_utf16().collect();
        let len = text.len();
        let row = [
            measure(len, || normalize(&text, Form::Nfc).len()),
            measure(len, || normalize(&text, Form::Nfd).len()),
            measure(len, || normalize(&text, Form::Nfkc).len()),
            measure(len, || normalize(&text, Form::Nfkd).len()),
            measure(len, || usize::from(is_normalized(&text, Form::Nfc))),
            measure(decomposed.len(), || normalize(&decomposed, Form::Nfc).len()),
            measure(len, || normalize_utf16(&units, Form::Nfc).len()),
            measure(len, || text.chars().nfc().count()),
            measure(len, || to_nfkc_casefold(&text).len()),
        ];
        let cells: Vec<String> = row.iter().map(|v| format!("{v:>9.0}")).collect();
        println!("{name:<18} {}", cells.join(" "));
        black_box(case_fold(&text));
    }
}
