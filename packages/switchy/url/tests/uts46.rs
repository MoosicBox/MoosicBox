//! UTS #46 conformance: Unicode's `IdnaTestV2.txt` against [`switchy_url::idna`] with
//! the URL Standard's flags (`CheckHyphens`, `VerifyDnsLength` and `UseSTD3ASCIIRules`
//! off, so their status codes `V2`, `V3`, `A4_1`, `A4_2` and `U1` are ignored).

use switchy_url::idna;

const IGNORED: &[&str] = &["V2", "V3", "A4_1", "A4_2", "U1", "X4_2"];

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('\\') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let (hex, len) = if let Some(t) = tail.strip_prefix("\\u") {
            (&t[..4], 6)
        } else if let Some(t) = tail.strip_prefix("\\x{") {
            let end = t.find('}').unwrap();
            (&t[..end], 4 + end)
        } else {
            out.push('\\');
            rest = &tail[1..];
            continue;
        };
        out.push(char::from_u32(u32::from_str_radix(hex, 16).unwrap()).unwrap_or('\u{FFFD}'));
        rest = &tail[len..];
    }
    out.push_str(rest);
    out
}

fn field(s: &str) -> Option<String> {
    let s = s.trim();
    if s.is_empty() {
        None
    } else if s == "\"\"" {
        Some(String::new())
    } else {
        Some(unescape(s))
    }
}

/// Whether a status column has an error that is not ignored.
fn has_error(status: &str) -> bool {
    status
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(str::trim)
        .any(|code| !code.is_empty() && !IGNORED.contains(&code))
}

#[test]
fn idna_test_v2_txt() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/IdnaTestV2.txt");
    let text = std::fs::read_to_string(path).unwrap();
    let mut total = 0;
    let mut failures = Vec::new();
    for line in text.lines() {
        let data = line.split('#').next().unwrap_or("");
        if data.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = data.split(';').collect();
        let source = field(cols[0]).unwrap_or_default();
        let to_unicode = field(cols[1]).unwrap_or_else(|| source.clone());
        let unicode_status = cols[2].trim();
        let to_ascii_n = field(cols[3]).unwrap_or_else(|| to_unicode.clone());
        let ascii_status = if cols[4].trim().is_empty() {
            unicode_status
        } else {
            cols[4].trim()
        };
        total += 1;

        let want_ascii = if has_error(ascii_status) {
            None
        } else {
            Some(to_ascii_n.as_str())
        };
        let got_ascii = idna::to_ascii(&source);
        // The URL Standard fails an empty result; UTS #46 itself does not, so compare raw.
        if got_ascii.as_deref() != want_ascii {
            failures.push(format!(
                "ToASCII({source:?}) = {got_ascii:?}, want {want_ascii:?} [{ascii_status}]"
            ));
        }

        let (got_unicode, error) = idna::to_unicode(&source);
        let want_error = has_error(unicode_status);
        if error != want_error || (!error && got_unicode != to_unicode) {
            failures.push(format!(
                "ToUnicode({source:?}) = ({got_unicode:?}, {error}), want ({to_unicode:?}, {want_error}) [{unicode_status}]"
            ));
        }
    }
    println!(
        "IdnaTestV2.txt: {} / {} checks passed",
        total * 2 - failures.len(),
        total * 2
    );
    for f in failures.iter().take(40) {
        println!("  FAIL {f}");
    }
    assert!(failures.is_empty(), "{} failures", failures.len());
}
