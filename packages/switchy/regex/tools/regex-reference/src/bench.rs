//! Times switchy_regex against regex 1.13.2 on the workloads of the code that calls it, in
//! alternating trials (the machine is shared, so single runs lie): best and median per side.
//!
//! * agent screen rules: every `regex` / `line_regex` pattern in BMUX's bundled agent rule files
//!   (`plugins/agents-plugin/rules`, given on the command line), compiled with the rules' 1 MiB
//!   size limit and evaluated as the rules engine does (`is_match` over the screen, and over each
//!   line for `line_regex`) on agent-like screens;
//! * log filters (moosicbox_log_watch): `unicode(false)` filters, case-sensitive and not, over
//!   many log lines;
//! * pane text rules (bmux_plugin): `find_iter` over every row of a screen;
//! * playbook waits: `(?m)^...$` over a screen;
//! * compiling the rule patterns.

use std::hint::black_box;
use std::path::Path;
use std::time::{Duration, Instant};

const TRIALS: usize = 21;

/// What one side of a workload does once (returns something so the work is not optimized out).
type Run<'a> = Box<dyn FnMut() -> usize + 'a>;

fn time(run: &mut Run<'_>) -> Duration {
    let start = Instant::now();
    black_box(run());
    start.elapsed()
}

/// Alternates `regex` and `ours` for [`TRIALS`] rounds; prints best and median of each.
fn compare(name: &str, mut regex: Run<'_>, mut ours: Run<'_>) {
    assert_eq!(regex(), ours(), "{name}: the two sides disagree");
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for trial in 0..TRIALS {
        if trial % 2 == 0 {
            a.push(time(&mut regex));
            b.push(time(&mut ours));
        } else {
            b.push(time(&mut ours));
            a.push(time(&mut regex));
        }
    }
    a.sort();
    b.sort();
    let (best_a, med_a, best_b, med_b) = (a[0], a[TRIALS / 2], b[0], b[TRIALS / 2]);
    println!(
        "{name:<34} regex best {:>9.1?} median {:>9.1?} | ours best {:>9.1?} median {:>9.1?} | median ratio {:.2}",
        best_a,
        med_a,
        best_b,
        med_b,
        med_b.as_secs_f64() / med_a.as_secs_f64()
    );
}

/// Every `regex` and `line_regex` pattern in the rule files under `dir`.
fn rule_patterns(dir: &Path) -> (Vec<String>, Vec<String>) {
    fn walk(value: &toml::Value, regex: &mut Vec<String>, line: &mut Vec<String>) {
        match value {
            toml::Value::Table(table) => {
                for (key, value) in table {
                    let strings = || {
                        value
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(toml::Value::as_str)
                            .map(str::to_string)
                    };
                    match key.as_str() {
                        "regex" => regex.extend(strings()),
                        "line_regex" => line.extend(strings()),
                        _ => walk(value, regex, line),
                    }
                }
            }
            toml::Value::Array(items) => items.iter().for_each(|v| walk(v, regex, line)),
            _ => {}
        }
    }
    let (mut regex, mut line) = (Vec::new(), Vec::new());
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    for file in files
        .iter()
        .filter(|f| f.extension().is_some_and(|e| e == "toml"))
    {
        let value: toml::Value = toml::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        walk(&value, &mut regex, &mut line);
    }
    (regex, line)
}

/// Screens like the ones agent rules read: box drawing, spinners, prompts, plain shell.
fn screens() -> Vec<String> {
    let claude = [
        "╭───────────────────────────────────────────────────────────────────────────────╮",
        "│ ✻ Welcome to Claude Code!                                                     │",
        "│                                                                               │",
        "│   /help for help, /status for your current setup                              │",
        "╰───────────────────────────────────────────────────────────────────────────────╯",
        "",
        "> refactor the parser so errors carry spans",
        "",
        "⏺ I'll start by reading the parser module to see how errors are built today.",
        "",
        "⏺ Read(src/parse.rs)",
        "  ⎿  Read 1293 lines (ctrl+r to expand)",
        "",
        "⏺ Update(src/parse.rs)",
        "  ⎿  Updated src/parse.rs with 12 additions and 4 removals",
        "       41 -  fn error(kind: Kind) -> Error {",
        "       41 +  fn error(span: Span, kind: Kind) -> Error {",
        "",
        "✳ Pondering… (34s · ↓ 1.2k tokens · esc to interrupt)",
        "",
        "╭───────────────────────────────────────────────────────────────────────────────╮",
        "│ >                                                                             │",
        "╰───────────────────────────────────────────────────────────────────────────────╯",
        "  ⏵⏵ accept edits on (shift+tab to cycle)                    ◯ IDE disconnected",
    ];
    let codex = [
        "› Implement the retry policy described in docs/retry.md",
        "",
        "• Explored",
        "  └ Read retry.md, client.rs",
        "",
        "• Edited src/client.rs (+38 -6)",
        "",
        "⠙ Working (12s • esc to interrupt)",
        "",
        "› Summarize recent commits",
        "",
        "  ⏎ send   ⌃J newline   ⌃T transcript   ⌃C quit   55% context left",
    ];
    let shell = (0..30)
        .map(|i| {
            format!("user@host:~/src/project$ cargo test -p crate_{i} -- --nocapture   ok {i}")
        })
        .collect::<Vec<_>>();
    vec![claude.join("\n"), codex.join("\n"), shell.join("\n")]
}

fn log_lines() -> Vec<String> {
    let levels = ["INFO", "DEBUG", "WARN", "ERROR", "TRACE"];
    let modules = [
        "server::accept",
        "client::attach",
        "pty::reader",
        "plugin::host",
        "net::relay",
    ];
    (0..2000)
        .map(|i| {
            format!(
                "2026-12-01T07:{:02}:{:02}.{:06}Z {:>5} {}: session={} pane={} bytes={} elapsed_ms={} \
                 message=\"{}\"",
                (i / 60) % 60,
                i % 60,
                i * 37 % 1_000_000,
                levels[i % levels.len()],
                modules[i % modules.len()],
                i % 7,
                i % 13,
                i * 131 % 65536,
                i % 900,
                if i % 97 == 0 { "connection refused by peer; retrying" } else { "frame forwarded" }
            )
        })
        .collect()
}

/// Per-pattern times for the rule patterns, slowest (relative to regex) first.
pub fn per_pattern(rules_dir: &Path) {
    let (rule_regex, rule_line) = rule_patterns(rules_dir);
    let screens = screens();
    let lines: Vec<&str> = screens.iter().flat_map(|s| s.lines()).collect();
    let mut rows = Vec::new();
    for (pattern, per_line) in rule_regex
        .iter()
        .map(|p| (p, false))
        .chain(rule_line.iter().map(|p| (p, true)))
    {
        let t = regex::RegexBuilder::new(pattern)
            .size_limit(1 << 20)
            .build()
            .unwrap();
        let o = switchy_regex::RegexBuilder::new(pattern)
            .size_limit(1 << 20)
            .build()
            .unwrap();
        let measure = |f: &dyn Fn(&str) -> bool| {
            let start = Instant::now();
            for _ in 0..50 {
                if per_line {
                    lines.iter().for_each(|l| {
                        black_box(f(l));
                    });
                } else {
                    screens.iter().for_each(|s| {
                        black_box(f(s));
                    });
                }
            }
            start.elapsed()
        };
        let a = (0..5).map(|_| measure(&|h| t.is_match(h))).min().unwrap();
        let b = (0..5).map(|_| measure(&|h| o.is_match(h))).min().unwrap();
        rows.push((b.as_secs_f64() / a.as_secs_f64(), a, b, pattern.clone()));
    }
    rows.sort_by(|x, y| y.0.total_cmp(&x.0));
    for (ratio, a, b, pattern) in rows.iter().take(25) {
        println!("{ratio:>7.1}x regex {a:>9.1?} ours {b:>9.1?}  {pattern}");
    }
}

pub fn run(rules_dir: &Path) {
    let (rule_regex, rule_line) = rule_patterns(rules_dir);
    println!(
        "{} regex and {} line_regex rule patterns",
        rule_regex.len(),
        rule_line.len()
    );
    let build_theirs = |p: &String| {
        regex::RegexBuilder::new(p)
            .size_limit(1 << 20)
            .build()
            .unwrap()
    };
    let build_ours = |p: &String| {
        switchy_regex::RegexBuilder::new(p)
            .size_limit(1 << 20)
            .build()
            .unwrap()
    };
    let (theirs_regex, ours_regex): (Vec<_>, Vec<_>) = rule_regex
        .iter()
        .map(|p| (build_theirs(p), build_ours(p)))
        .unzip();
    let (theirs_line, ours_line): (Vec<_>, Vec<_>) = rule_line
        .iter()
        .map(|p| (build_theirs(p), build_ours(p)))
        .unzip();
    let screens = screens();

    compare(
        "compile agent rule patterns",
        Box::new(|| {
            rule_regex
                .iter()
                .chain(&rule_line)
                .map(|p| build_theirs(p).captures_len())
                .sum()
        }),
        Box::new(|| {
            rule_regex
                .iter()
                .chain(&rule_line)
                .map(|p| build_ours(p).captures_len())
                .sum()
        }),
    );
    compare(
        "agent rules: regex over screens",
        Box::new(|| {
            (0..20)
                .map(|_| {
                    screens
                        .iter()
                        .map(|s| theirs_regex.iter().filter(|r| r.is_match(s)).count())
                        .sum::<usize>()
                })
                .sum()
        }),
        Box::new(|| {
            (0..20)
                .map(|_| {
                    screens
                        .iter()
                        .map(|s| ours_regex.iter().filter(|r| r.is_match(s)).count())
                        .sum::<usize>()
                })
                .sum()
        }),
    );
    compare(
        "agent rules: line_regex over lines",
        Box::new(|| {
            (0..20)
                .map(|_| {
                    screens
                        .iter()
                        .map(|s| {
                            theirs_line
                                .iter()
                                .filter(|r| s.lines().any(|l| r.is_match(l)))
                                .count()
                        })
                        .sum::<usize>()
                })
                .sum()
        }),
        Box::new(|| {
            (0..20)
                .map(|_| {
                    screens
                        .iter()
                        .map(|s| {
                            ours_line
                                .iter()
                                .filter(|r| s.lines().any(|l| r.is_match(l)))
                                .count()
                        })
                        .sum::<usize>()
                })
                .sum()
        }),
    );

    let lines = log_lines();
    for (name, pattern, ci) in [
        ("log filter: literal, ci", "error", true),
        ("log filter: literal", "refused", false),
        ("log filter: alternation", "timeout|refused|denied", false),
        (
            "log filter: class + repeat",
            r"pane=1[0-2] bytes=\d{4,}",
            false,
        ),
        ("log filter: anchored", r"^[0-9-]+T[0-9:.]+Z +WARN ", false),
    ] {
        let t = regex::RegexBuilder::new(pattern)
            .unicode(false)
            .case_insensitive(ci)
            .build()
            .unwrap();
        let o = switchy_regex::RegexBuilder::new(pattern)
            .unicode(false)
            .case_insensitive(ci)
            .build()
            .unwrap();
        compare(
            name,
            Box::new(|| lines.iter().filter(|l| t.is_match(l)).count()),
            Box::new(|| lines.iter().filter(|l| o.is_match(l)).count()),
        );
    }

    let rows: Vec<&str> = screens.iter().flat_map(|s| s.lines()).collect();
    for (name, pattern) in [
        ("pane text rule: AWS key", r"AKIA[0-9A-Z]{16}"),
        ("pane text rule: digits", r"\d+"),
        ("pane text rule: word", r"\b\w+ing\b"),
        ("pane text rule: literal", r"cargo"),
    ] {
        let t = regex::Regex::new(pattern).unwrap();
        let o = switchy_regex::Regex::new(pattern).unwrap();
        compare(
            name,
            Box::new(|| {
                (0..50)
                    .map(|_| rows.iter().map(|r| t.find_iter(r).count()).sum::<usize>())
                    .sum()
            }),
            Box::new(|| {
                (0..50)
                    .map(|_| rows.iter().map(|r| o.find_iter(r).count()).sum::<usize>())
                    .sum()
            }),
        );
    }

    let t = regex::Regex::new(r"(?m)^hello_world_test *$").unwrap();
    let o = switchy_regex::Regex::new(r"(?m)^hello_world_test *$").unwrap();
    let mut screen = screens[2].clone();
    screen.push_str("\nhello_world_test   \n$ ");
    compare(
        "playbook wait-for",
        Box::new(|| (0..200).filter(|_| t.is_match(&screen)).count()),
        Box::new(|| (0..200).filter(|_| o.is_match(&screen)).count()),
    );
    let t = regex::Regex::new(r"(?m)^(\w+)=(\d+)$").unwrap();
    let o = switchy_regex::Regex::new(r"(?m)^(\w+)=(\d+)$").unwrap();
    let text = (0..200)
        .map(|i| format!("key{i}={i}\n"))
        .collect::<String>();
    compare(
        "captures_iter",
        Box::new(|| {
            t.captures_iter(&text)
                .map(|c| c.get(2).unwrap().len())
                .sum()
        }),
        Box::new(|| {
            o.captures_iter(&text)
                .map(|c| c.get(2).unwrap().len())
                .sum()
        }),
    );
}

/// Nanoseconds per call of one small search, ours and regex's, alternating (for finding fixed
/// per-call costs). With `only` (a case name, a side 0 regex or 1 ours, and a call count), runs
/// just that, for counting instructions from outside.
pub fn per_call(only: Option<(&str, usize, u32)>) {
    let line = "2026-12-01T07:12:33.001221Z  INFO server::accept: session=3 pane=7 bytes=4242 \
                elapsed_ms=133 message=\"frame forwarded\"";
    let row = "user@host:~/src/project$ cargo test -p crate_12 -- --nocapture   ok 12";
    let mut screen = format!("{row}\n").repeat(25);
    screen.push_str("hello_world_test   \n$ ");
    let kv = "key12=12\n";
    let cases: [(&str, &str, bool, &str, u8); 12] = [
        ("anchored x", r"^[0-9-]+T[0-9:.]+Z +WARN ", false, "x", 0),
        (
            "anchored 12",
            r"^[0-9-]+T[0-9:.]+Z +WARN ",
            false,
            "2026-12-01Tx",
            0,
        ),
        ("alternation x", "timeout|refused|denied", false, "x", 0),
        ("captures kv find", r"(?m)^(\w+)=(\d+)$", true, kv, 1),
        ("literal line", "refused", false, line, 0),
        ("literal row find_iter", "cargo", true, row, 1),
        ("alternation line", "timeout|refused|denied", false, line, 0),
        (
            "anchored line",
            r"^[0-9-]+T[0-9:.]+Z +WARN ",
            false,
            line,
            0,
        ),
        (
            "class+repeat line",
            r"pane=1[0-2] bytes=\d{4,}",
            false,
            line,
            0,
        ),
        ("aws row find_iter", "AKIA[0-9A-Z]{16}", true, row, 1),
        (
            "wait-for screen",
            r"(?m)^hello_world_test *$",
            true,
            &screen,
            0,
        ),
        ("captures kv", r"(?m)^(\w+)=(\d+)$", true, kv, 2),
    ];
    for (name, pattern, unicode, hay, kind) in cases {
        let t = regex::RegexBuilder::new(pattern)
            .unicode(unicode)
            .build()
            .unwrap();
        let o = switchy_regex::RegexBuilder::new(pattern)
            .unicode(unicode)
            .build()
            .unwrap();
        if let Some((only, side, calls)) = only {
            if only != name {
                continue;
            }
            for _ in 0..calls {
                let hay = black_box(hay);
                black_box(match (side, kind) {
                    (0, 0) => usize::from(t.is_match(hay)),
                    (0, 1) => t.find_iter(hay).count(),
                    (0, _) => t.captures(hay).map_or(0, |c| c.len()),
                    (_, 0) => usize::from(o.is_match(hay)),
                    (_, 1) => o.find_iter(hay).count(),
                    (_, _) => o.captures(hay).map_or(0, |c| c.len()),
                });
            }
            return;
        }
        let calls = 2_000_000_u32;
        let mut best = [Duration::MAX; 2];
        for round in 0..6 {
            for side in [round % 2, 1 - round % 2] {
                let start = Instant::now();
                for _ in 0..calls {
                    let hay = black_box(hay);
                    black_box(match (side, kind) {
                        (0, 0) => usize::from(t.is_match(hay)),
                        (0, 1) => t.find_iter(hay).count(),
                        (0, _) => t.captures(hay).map_or(0, |c| c.len()),
                        (_, 0) => usize::from(o.is_match(hay)),
                        (_, 1) => o.find_iter(hay).count(),
                        (_, _) => o.captures(hay).map_or(0, |c| c.len()),
                    });
                }
                best[side] = best[side].min(start.elapsed());
            }
        }
        let ns = |d: Duration| d.as_secs_f64() * 1e9 / f64::from(calls);
        println!(
            "{name:<24} regex {:>7.1}ns ours {:>7.1}ns ratio {:.2}",
            ns(best[0]),
            ns(best[1]),
            ns(best[1]) / ns(best[0])
        );
    }
}

/// Compiles every rule pattern `rounds` times, one side only (0 regex, 1 ours), for profiling
/// compilation from outside.
pub fn compile_loop(rules_dir: &Path, side: usize, rounds: usize) {
    let (regex, line) = rule_patterns(rules_dir);
    for _ in 0..rounds {
        for p in regex.iter().chain(&line) {
            if side == 0 {
                black_box(
                    regex::RegexBuilder::new(p)
                        .size_limit(1 << 20)
                        .build()
                        .unwrap(),
                );
            } else {
                black_box(
                    switchy_regex::RegexBuilder::new(p)
                        .size_limit(1 << 20)
                        .build()
                        .unwrap(),
                );
            }
        }
    }
}
