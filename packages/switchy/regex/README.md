# switchy_regex

Regular expressions for the switchy stack with the syntax and match semantics of the `regex`
crate (1.x), in time linear in the haystack.

## Usage

```rust
use switchy_regex::{Regex, RegexBuilder};

let re = Regex::new(r"(?m)^(?<key>\w+)=(\d+)$").unwrap();
let caps = re.captures("a=1\nbb=22").unwrap();
assert_eq!(caps.name("key").unwrap().as_str(), "a");
assert_eq!(caps.get(2).unwrap().as_str(), "1");

// Builder options: case-insensitive, ASCII-only classes, a size limit.
let filter = RegexBuilder::new("error").case_insensitive(true).unicode(false).build().unwrap();
assert!(filter.is_match("ERROR: disk full"));

// Bytes that need not be UTF-8.
let bytes = switchy_regex::bytes::Regex::new(r"(?-u)\xFF+").unwrap();
assert_eq!(bytes.find(b"a\xFF\xFFb").unwrap().range(), 1..3);
```

## What matches regex 1.x

- Syntax: everything regex 1.x accepts, and nothing it rejects. A rejected pattern's error text
  (the pattern with the problem underlined, then the reason) is the same, character for character.
- Matches: leftmost-first, with the same capture groups, flags (`i m s U u R x`), assertions
  (`^ $ \A \z \b \B \b{start} \b{end} \b{start-half} \b{end-half} \< \>`), Unicode classes and
  case folding (Unicode 16.0, the data regex-syntax 0.8.12 ships), and the same handling of empty
  matches (never inside a UTF-8 character for `Regex`, never right after the previous match in
  `find_iter`).
- The size limit (default 10 MiB) bounds the compiled program; where exactly a huge pattern
  crosses it is this crate's own accounting.

## How it searches

A pattern is parsed and translated as regex-syntax does, compiled to a Thompson NFA over bytes
(Unicode classes as UTF-8 sequences), and searched by a lazy DFA built on demand; a reverse DFA
finds where a match starts. Capture groups are placed inside a found match by a one-pass DFA
when the pattern is one-pass, else by a bounded backtracker or the NFA simulation (Pike VM),
which also takes over when the DFA gives up: a Unicode word boundary next to non-ASCII text, or
a cache that keeps overflowing. Literal prefixes, required literals and the bytes a match can
start with let searches skip text, scanned sixteen positions at a time with NEON (aarch64) or
SSE2 (x86-64), several literals at once by nibble tables (Teddy: NEON table lookups, or SSSE3
byte shuffles when the CPU has them), in `src/simd.rs`, or a portable fallback. Search caches
come from `src/pool.rs`: the first searching thread owns one behind a single compare-exchange,
other threads share a locked stack of spares. Those two modules are the crate's only unsafe
code, checked with Miri (Stacked and Tree Borrows, aarch64 and x86-64).
Patterns anchored at either end search only from that end.

## Evidence

- `tests/regex_suite.txt`: regex's published test suite (1.13.2, MIT OR Apache-2.0), converted
  by `tools/regex-reference`, run as regex runs it (`tests/suite.rs`).
- `tools/regex-reference` (not part of the workspace): regenerates the Unicode tables from
  regex-syntax 0.8.12 (checking each against regex-syntax's parser) and the suite fixture,
  compares this crate with regex 1.13.2 on generated patterns and haystacks
  (`cargo test --release` there), and times the two on the workloads that use it
  (`cargo run --release -- bench <bmux>/plugins/agents-plugin/rules`).
