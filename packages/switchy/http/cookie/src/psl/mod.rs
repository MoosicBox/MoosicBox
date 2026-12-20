//! The Public Suffix List (<https://publicsuffix.org/>), ICANN and private sections,
//! compiled by `tests/generate_psl.rs` into sorted tables (`data.rs`).
//!
//! Domains are compared in their ASCII (punycode) form, lowercase.

mod data;

use data::{EXCEPTIONS, NORMAL_BLOB, NORMAL_OFFSETS, WILDCARDS};

fn normal_rule(index: usize) -> &'static str {
    let start = NORMAL_OFFSETS[index] as usize;
    let end = NORMAL_OFFSETS
        .get(index + 1)
        .map_or(NORMAL_BLOB.len(), |&end| end as usize);
    &NORMAL_BLOB[start..end]
}

fn is_normal(suffix: &str) -> bool {
    let (mut low, mut high) = (0, NORMAL_OFFSETS.len());
    while low < high {
        let mid = usize::midpoint(low, high);
        match normal_rule(mid).cmp(suffix) {
            std::cmp::Ordering::Less => low = mid + 1,
            std::cmp::Ordering::Greater => high = mid,
            std::cmp::Ordering::Equal => return true,
        }
    }
    false
}

/// How many trailing labels of `domain` form its public suffix (at least 1, the
/// implicit `*` rule), following the list's algorithm: an exception rule wins, else
/// the matching rule with the most labels.
fn suffix_labels(domain: &str) -> usize {
    let labels: Vec<&str> = domain.split('.').collect();
    let count = labels.len();
    let mut best = 1;
    for k in 1..=count {
        let suffix_start: usize = labels[..count - k].iter().map(|l| l.len() + 1).sum();
        let suffix = &domain[suffix_start..];
        if EXCEPTIONS.binary_search(&suffix).is_ok() {
            return k - 1;
        }
        if is_normal(suffix) {
            best = best.max(k);
        }
        if k >= 2 {
            let parent = &suffix[labels[count - k].len() + 1..];
            if WILDCARDS.binary_search(&parent).is_ok() {
                best = best.max(k);
            }
        }
    }
    best
}

/// Whether `domain` (lowercase ASCII, no trailing dot) is a public suffix, such as
/// `com`, `co.uk` or `github.io`.
#[must_use]
pub fn is_public_suffix(domain: &str) -> bool {
    if domain.is_empty() {
        return false;
    }
    suffix_labels(domain) >= domain.split('.').count()
}

/// The public suffix of `domain`.
#[must_use]
pub fn public_suffix(domain: &str) -> &str {
    let labels = suffix_labels(domain);
    let mut start = domain.len();
    for _ in 0..labels {
        start = domain[..start].rfind('.').unwrap_or(0);
        if start == 0 {
            return domain;
        }
    }
    &domain[start + 1..]
}

/// The registrable domain ("eTLD+1", the site) of `domain`, or `None` if `domain` is a
/// public suffix itself.
#[must_use]
pub fn registrable_domain(domain: &str) -> Option<&str> {
    let labels = suffix_labels(domain) + 1;
    let all: Vec<&str> = domain.split('.').collect();
    if all.len() < labels {
        return None;
    }
    let start: usize = all[..all.len() - labels].iter().map(|l| l.len() + 1).sum();
    Some(&domain[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffixes() {
        for suffix in [
            "com",
            "co.uk",
            "uk",
            "github.io",
            "xn--p1ai",
            "c.kawasaki.jp",
            "foo.ck",
        ] {
            assert!(is_public_suffix(suffix), "{suffix}");
        }
        for domain in [
            "example.com",
            "example.co.uk",
            "user.github.io",
            "www.ck",
            "city.kawasaki.jp",
        ] {
            assert!(!is_public_suffix(domain), "{domain}");
        }
        // Unknown TLDs fall back to the `*` rule.
        assert!(is_public_suffix("unknowntld"));
        assert!(!is_public_suffix("a.unknowntld"));
        assert_eq!(public_suffix("www.example.co.uk"), "co.uk");
        assert_eq!(
            registrable_domain("www.example.co.uk"),
            Some("example.co.uk")
        );
        assert_eq!(registrable_domain("co.uk"), None);
        assert_eq!(registrable_domain("a.b.foo.ck"), Some("b.foo.ck"));
        assert_eq!(registrable_domain("www.ck"), Some("www.ck"));
    }
}
