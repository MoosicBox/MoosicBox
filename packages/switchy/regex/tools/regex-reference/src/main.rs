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
        ["compile-loop", rules, side, rounds] => bench::compile_loop(
            Path::new(rules),
            side.parse().unwrap(),
            rounds.parse().unwrap(),
        ),
        ["bench-patterns", rules] => bench::per_pattern(Path::new(rules)),
        ["limits"] => limits(),
        ["per-call"] => bench::per_call(None),
        ["per-call", name, side, calls] => {
            bench::per_call(Some((name, side.parse().unwrap(), calls.parse().unwrap())));
        }
        _ => {
            eprintln!(
                "usage: regex-reference tables <regex-syntax src/unicode_tables> <out dir>\n       \
                 regex-reference fixtures <regex testdata> <out file>\n       \
                 regex-reference bench <bmux>/plugins/agents-plugin/rules\n       \
                 regex-reference bench-patterns <bmux>/plugins/agents-plugin/rules\n       \
                 regex-reference limits\n       \
                 regex-reference probe <pattern> <haystack>..."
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

/// The largest repetition count of each pattern that compiles under each size limit, for regex
/// and for switchy_regex (where each crosses its limit is its own accounting).
fn limits() {
    for limit in [1 << 20, 10 << 20] {
        for unit in [
            r"\w",
            r"\pL",
            r"[a-z]",
            r".",
            r"(?i)\w",
            r"\d",
            r"(?-u:\w)",
            r"(a|b|c)",
        ] {
            let largest = |compiles: &dyn Fn(&str) -> bool| {
                let (mut lo, mut hi) = (0_u32, 200_000_u32);
                while lo < hi {
                    let mid = (lo + hi).div_ceil(2);
                    if compiles(&format!("{unit}{{{mid}}}")) {
                        lo = mid;
                    } else {
                        hi = mid - 1;
                    }
                }
                lo
            };
            let theirs = largest(&|p| {
                regex::RegexBuilder::new(p)
                    .size_limit(limit)
                    .build()
                    .is_ok()
            });
            let ours = largest(&|p| {
                switchy_regex::RegexBuilder::new(p)
                    .size_limit(limit)
                    .build()
                    .is_ok()
            });
            println!(
                "limit {:>8} {unit:<10} regex {theirs:>7} ours {ours:>7}",
                limit
            );
        }
    }
}
