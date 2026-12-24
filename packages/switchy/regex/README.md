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
code (`simd.rs` also views a UTF-16 haystack as its bytes), checked with Miri (Stacked and Tree
Borrows, aarch64 and x86-64).
Patterns anchored at either end search only from that end.

## ECMAScript patterns

`switchy_regex::ecma` is a second front end over the same engines, for JavaScript engines:

```rust
use switchy_regex::ecma::{Builtin, Flags, Regex};

let pattern: Vec<u16> = r"(?<y>\d{4})-(?<m>\d{2})".encode_utf16().collect();
let re = Regex::new(&pattern, Flags { unicode: true, ..Flags::default() }, &Builtin).unwrap();
let text: Vec<u16> = "on 2024-05".encode_utf16().collect();
let caps = re.exec_utf16(&text, 0, false).unwrap().unwrap();
assert_eq!(caps[1], Some((3, 7)));
```

- Syntax and meaning follow ECMA-262 §22.2: flags `i m s u v`, Annex B syntax without `u` / `v`,
  `v`-mode set operations and `\q{}` strings (case folded first with `i`), the buffer
  boundaries `\A`, `\z` and `\Z` in Unicode mode, modifiers `(?ims-ims:...)` (compiled into
  the expression, so modified patterns still run on the automata), named groups (duplicates allowed in different
  alternatives), `Canonicalize` case folding, groups cleared at each quantifier iteration, empty
  iterations rejected. Patterns are UTF-16 code units, as `RegExp` sources are.
- Haystacks are UTF-16 (`exec_utf16`) or Latin-1 (`exec_latin1`, one byte per code unit), from a
  start index, optionally sticky, as `RegExpBuiltinExec` searches (by code points in Unicode
  mode).
- Patterns without back references or lookaround are lowered to the shared expression and run
  on the automata, in linear time. Classes become code unit sets (code points as units,
  surrogate pairs, or lone surrogates guarded by assertions); the NFA's transitions take 16-bit
  units, classified by two-level tables, and literal prefilters scan a UTF-16 haystack's bytes
  with the same SIMD scanners, keeping unit-aligned hits. The rest (and quantifiers whose body
  can match empty over a range of counts) run on a backtracking matcher, with a step budget.
- The backtracking matcher (`src/ecma/machine.rs`) runs a pattern compiled to a small
  instruction list on an explicit stack, so it neither recurses nor allocates for most
  matches: a choice taken back restores the groups set since from the stack. Characters are
  classified once, case variants included (a bitmap below 256). A repeated character knows the
  units what follows it can start with: it stops only there, and keeps no choice at all when
  the two are disjoint (`\d+\.`, `\w*$`). Searches skip to the units a match can start with,
  and a pattern anchored at the input's start tries one position. Steps are choices taken back,
  counted iterations and characters scanned (sixteen to a step); one start position may take
  100 million, a whole search 134 million, and a match may hold two million stack entries
  (25 MB).
- Nothing a pattern or subject does takes unbounded memory or time. One run of the NFA
  simulation holds at most 16 MiB of group positions for each of two subject positions (slots
  exist for live threads, not for every state) and stops after a few seconds' work; past
  either, the search fails like one out of steps. Caches over 1 MiB are given back after a
  search, and `Regex::memory_usage` says what the matchers built so far hold.
- A pattern's first executions run on that matcher too, under a step budget linear in the
  subject: building the automata costs more than a handful of matches, and pages compile many
  patterns they run once or twice. Once the pattern has spent 50 000 steps, when it searches
  more than 8192 units (a search of a single position is tried first whatever the length), or
  when a match exceeds its budget, the automata take over, so every search stays linear.
- Unicode data (properties, case mappings, identifier characters) comes from the caller through
  `UnicodeData`; `Builtin` serves this crate's Unicode 16 tables.
- `src/ecma/reference.rs` is the specification's matcher written as the specification writes
  it. `src/ecma/tests.rs` checks every engine against it on generated patterns and subjects
  (each flag, lookaround, references, modifiers, class strings), at every start position,
  sticky or not, over both encodings: a few thousand patterns in each test run, 400 000 with
  `cargo test --release -p switchy_regex -- --ignored generated`. Patterns exponential for a
  backtracker run over 30 000 units on the automata, and out of steps where those cannot run.

## Evidence

- `tests/regex_suite.txt`: regex's published test suite (1.13.2, MIT OR Apache-2.0), converted
  by `tools/regex-reference`, run as regex runs it (`tests/suite.rs`).
- `tools/regex-reference` (not part of the workspace): regenerates the Unicode tables from
  regex-syntax 0.8.12 (checking each against regex-syntax's parser) and the suite fixture,
  compares this crate with regex 1.13.2 on generated patterns and haystacks
  (`cargo test --release` there), and times the two on the workloads that use it
  (`cargo run --release -- bench <bmux>/plugins/agents-plugin/rules`).
