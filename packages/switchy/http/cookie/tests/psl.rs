//! The Public Suffix List's own test vectors (`tests/data/psl-tests.txt`, public
//! domain): the registrable domain of each input.
#![cfg(feature = "psl")]
#![allow(clippy::unwrap_used)]

use switchy_http_cookie::psl::registrable_domain;

/// Lowercase and convert to ASCII; `None` for inputs that are not domains (a leading
/// dot, or IDNA failure).
fn normalize(input: &str) -> Option<String> {
    if input.starts_with('.') {
        return None;
    }
    switchy_url::domain_to_ascii(input).ok()
}

#[test]
fn psl_test_vectors() {
    let text = include_str!("data/psl-tests.txt");
    let mut checked = 0;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        let (input, expected) = line.split_once(' ').unwrap();
        if input == "null" {
            continue;
        }
        let expected = (expected != "null").then(|| normalize(expected).unwrap());
        let got =
            normalize(input).and_then(|domain| registrable_domain(&domain).map(str::to_owned));
        assert_eq!(got, expected, "{input}");
        checked += 1;
    }
    assert!(checked > 70, "{checked}");
}
