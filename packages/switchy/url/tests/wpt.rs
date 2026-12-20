//! Runners for the vendored web-platform-tests `url/` data (see `tests/data/README.md`).
#![allow(clippy::too_many_lines)]

mod common;

use common::Json;
use switchy_url::{Url, UrlSearchParams};

fn load(name: &str) -> Json {
    let path = format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"));
    common::parse(&std::fs::read_to_string(&path).unwrap())
}

fn getter<'a>(url: &'a Url, name: &str) -> std::borrow::Cow<'a, str> {
    match name {
        "href" => url.href().into(),
        "protocol" => url.protocol().into(),
        "username" => url.username().into(),
        "password" => url.password().into(),
        "host" => url.host_str().into(),
        "hostname" => url.hostname().into(),
        "port" => url.port_str().into(),
        "pathname" => url.pathname().into(),
        "search" => url.search().into(),
        "hash" => url.hash().into(),
        "origin" => url.origin().ascii_serialization().into(),
        "searchParams" => url.search_params().to_string().into(),
        other => panic!("unknown attribute {other}"),
    }
}

fn report(name: &str, total: usize, failures: &[String]) {
    println!("{name}: {} / {total} passed", total - failures.len());
    for f in failures.iter().take(60) {
        println!("  FAIL {f}");
    }
    assert!(failures.is_empty(), "{name}: {} failures", failures.len());
}

fn run_url_test_data(file: &str) {
    let data = load(file);
    let mut total = 0;
    let mut failures = Vec::new();
    for case in data.as_array() {
        if case.as_object().is_none() {
            continue;
        }
        total += 1;
        let input = case.str("input").unwrap();
        let base_str = case.str("base");
        let base = base_str.map(|b| Url::parse(b).expect("base parses"));
        let result = Url::parse_with_base(input, base.as_ref());
        let can_parse = Url::can_parse(input, base_str);
        if case.get("failure") == Some(&Json::Bool(true)) {
            if let Ok(url) = result {
                failures.push(format!(
                    "{input:?} base {base_str:?}: expected failure, got {url}"
                ));
            } else if can_parse {
                failures.push(format!("{input:?}: canParse disagrees"));
            }
            continue;
        }
        let url = match result {
            Ok(url) => url,
            Err(e) => {
                failures.push(format!("{input:?} base {base_str:?}: failed: {e}"));
                continue;
            }
        };
        if !can_parse {
            failures.push(format!("{input:?}: canParse disagrees"));
        }
        let mut errs = Vec::new();
        for attr in [
            "href",
            "protocol",
            "username",
            "password",
            "host",
            "hostname",
            "port",
            "pathname",
            "search",
            "hash",
            "origin",
            "searchParams",
        ] {
            if let Some(expected) = case.str(attr) {
                let got = getter(&url, attr);
                if got != expected {
                    errs.push(format!("{attr}: got {got:?} want {expected:?}"));
                }
            }
        }
        // The serialization reparses to itself.
        if let Ok(again) = Url::parse(url.href()) {
            if again.href() != url.href() {
                errs.push(format!("reparse: {} -> {}", url.href(), again.href()));
            }
        } else {
            errs.push("reparse failed".to_string());
        }
        if !errs.is_empty() {
            failures.push(format!("{input:?} base {base_str:?}: {}", errs.join("; ")));
        }
    }
    report(file, total, &failures);
}

#[test]
fn urltestdata() {
    run_url_test_data("urltestdata.json");
}

#[test]
fn urltestdata_javascript_only() {
    run_url_test_data("urltestdata-javascript-only.json");
}

#[test]
fn setters() {
    let data = load("setters_tests.json");
    let mut total = 0;
    let mut failures = Vec::new();
    for (attr, cases) in data.as_object().unwrap() {
        if attr == "comment" {
            continue;
        }
        for case in cases.as_array() {
            total += 1;
            let href = case.str("href").unwrap();
            let value = case.str("new_value").unwrap();
            let mut url = Url::parse(href).expect("setter base parses");
            match attr.as_str() {
                "href" => {
                    let _ = url.set_href(value);
                }
                "protocol" => url.set_protocol(value),
                "username" => url.set_username(value),
                "password" => url.set_password(value),
                "host" => url.set_host(value),
                "hostname" => url.set_hostname(value),
                "port" => url.set_port(value),
                "pathname" => url.set_pathname(value),
                "search" => url.set_search(value),
                "hash" => url.set_hash(value),
                other => panic!("unknown setter {other}"),
            }
            let mut errs = Vec::new();
            for (key, expected) in case.get("expected").unwrap().as_object().unwrap() {
                let got = getter(&url, key);
                if got != expected.as_str().unwrap() {
                    errs.push(format!("{key}: got {got:?} want {expected:?}"));
                }
            }
            if !errs.is_empty() {
                failures.push(format!(
                    "{attr} on {href:?} = {value:?}: {}",
                    errs.join("; ")
                ));
            }
        }
    }
    report("setters_tests.json", total, &failures);
}

/// The checks of WPT `toascii.window.js` (`setters == true`) and `IdnaTestV2.any.js`.
fn run_host_tests(file: &str, setters: bool) {
    let data = load(file);
    let mut total = 0;
    let mut failures = Vec::new();
    for case in data.as_array() {
        if case.as_object().is_none() {
            continue;
        }
        let input = case.str("input").unwrap();
        if !setters && input.is_empty() {
            // "cannot test empty string input through new URL()"
            continue;
        }
        let output = case.str("output");
        total += 1;
        let mut errs = Vec::new();
        match (Url::parse(&format!("https://{input}/x")), output) {
            (Ok(url), Some(out)) => {
                if url.host_str() != out || url.hostname() != out || url.pathname() != "/x" {
                    errs.push(format!("URL host {:?} want {out:?}", url.host_str()));
                }
                if url.href() != format!("https://{out}/x") {
                    errs.push(format!("href {:?}", url.href()));
                }
            }
            (Ok(url), None) => errs.push(format!("expected failure, got {url}")),
            (Err(e), Some(out)) => errs.push(format!("failed ({e}), want {out:?}")),
            (Err(_), None) => {}
        }
        // Setters: unchanged on failure.
        for setter in if setters {
            &["host", "hostname"][..]
        } else {
            &[]
        } {
            let mut url = Url::parse("https://x/x").unwrap();
            if *setter == "host" {
                url.set_host(input);
            } else {
                url.set_hostname(input);
            }
            let want = output.unwrap_or("x");
            if url.hostname() != want {
                errs.push(format!("{setter} setter gave {:?}", url.hostname()));
            }
        }
        if !errs.is_empty() {
            failures.push(format!("{input:?}: {}", errs.join("; ")));
        }
    }
    report(file, total, &failures);
}

#[test]
fn toascii() {
    run_host_tests("toascii.json", true);
}

#[test]
fn idna_test_v2() {
    run_host_tests("IdnaTestV2.json", false);
}

#[test]
fn idna_test_v2_removed() {
    run_host_tests("IdnaTestV2-removed.json", false);
}

#[test]
fn search_params_update_steps() {
    let mut url = Url::parse("https://example.com/?a=b%20c#f").unwrap();
    let mut params = url.search_params();
    assert_eq!(params.get("a"), Some("b c"));
    params.append("x", "y z");
    url.set_search_params(&params);
    assert_eq!(url.href(), "https://example.com/?a=b+c&x=y+z#f");
    url.set_search_params(&UrlSearchParams::new());
    assert_eq!(url.href(), "https://example.com/#f");
}

#[test]
fn readme_example() {
    let base = Url::parse("https://example.org/a/b").unwrap();
    let mut url = base.join("../c?x=1#top").unwrap();
    assert_eq!(url.href(), "https://example.org/c?x=1#top");
    assert_eq!(url.origin().ascii_serialization(), "https://example.org");

    url.set_hostname("B\u{fc}cher.example");
    url.set_port("8080");
    assert_eq!(url.host_str(), "xn--bcher-kva.example:8080");

    let mut params = url.search_params();
    params.append("q", "a b");
    url.set_search_params(&params);
    assert_eq!(url.search(), "?x=1&q=a+b");
}
