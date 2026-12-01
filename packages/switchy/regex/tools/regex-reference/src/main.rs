//! Non-shipping reference tool for switchy_regex; see Cargo.toml.

mod bench;
mod fixtures;
mod tables;

use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["tables", source, out] => tables::run(Path::new(source), Path::new(out)),
        ["fixtures", testdata, out] => fixtures::run(Path::new(testdata), Path::new(out)),
        ["probe", pattern, haystacks @ ..] => probe(pattern, haystacks),
        ["bench", rules] => bench::run(Path::new(rules)),
        ["bench-patterns", rules] => bench::per_pattern(Path::new(rules)),
        ["time", pattern, haystack] => {
            let o = switchy_regex::RegexBuilder::new(pattern)
                .unicode(false)
                .build()
                .unwrap();
            let t = regex::RegexBuilder::new(pattern)
                .unicode(false)
                .build()
                .unwrap();
            for _ in 0..3 {
                let start = std::time::Instant::now();
                for _ in 0..1_000_000 {
                    std::hint::black_box(o.is_match(std::hint::black_box(haystack)));
                }
                let ours = start.elapsed();
                let start = std::time::Instant::now();
                for _ in 0..1_000_000 {
                    std::hint::black_box(t.is_match(std::hint::black_box(haystack)));
                }
                println!(
                    "ours {:?}/call regex {:?}/call",
                    ours / 1_000_000,
                    start.elapsed() / 1_000_000
                );
            }
        }
        _ => {
            eprintln!(
                "usage: regex-reference tables <regex-syntax src/unicode_tables> <out dir>\n       \
                 regex-reference fixtures <regex testdata> <out file>"
            );
            std::process::exit(2);
        }
    }
}

/// Prints what regex (and its engines one by one) and switchy_regex report for `pattern`.
fn probe(pattern: &str, haystacks: &[&str]) {
    use regex_automata::{hybrid, nfa::thompson::pikevm::PikeVM};
    let theirs = regex::Regex::new(pattern);
    let ours = switchy_regex::Regex::new(pattern);
    match (&theirs, &ours) {
        (Ok(t), Ok(o)) => {
            println!(
                "names regex {:?}\n      ours  {:?}",
                t.capture_names().collect::<Vec<_>>(),
                o.capture_names().collect::<Vec<_>>()
            );
            let pike = PikeVM::new(pattern).unwrap();
            let lazy = hybrid::regex::Regex::new(pattern).unwrap();
            for hay in haystacks {
                let t_found: Vec<_> = t.find_iter(hay).map(|m| m.range()).collect();
                let o_found: Vec<_> = o.find_iter(hay).map(|m| m.range()).collect();
                let p_found: Vec<_> = pike
                    .find_iter(&mut pike.create_cache(), hay)
                    .map(|m| m.range())
                    .collect();
                let l_found: Vec<_> = lazy
                    .find_iter(&mut lazy.create_cache(), hay)
                    .map(|m| m.range())
                    .collect();
                println!(
                    "{hay:?}: regex {t_found:?} pikevm {p_found:?} lazy {l_found:?} ours {o_found:?}"
                );
                let t_caps = t
                    .captures(hay)
                    .map(|c| c.iter().map(|g| g.map(|m| m.range())).collect::<Vec<_>>());
                let o_caps = o
                    .captures(hay)
                    .map(|c| c.iter().map(|g| g.map(|m| m.range())).collect::<Vec<_>>());
                println!("  captures regex {t_caps:?}\n           ours  {o_caps:?}");
            }
        }
        _ => {
            println!(
                "regex: {:?}",
                theirs.as_ref().err().map(ToString::to_string)
            );
            println!("ours:  {:?}", ours.as_ref().err().map(ToString::to_string));
        }
    }
}
