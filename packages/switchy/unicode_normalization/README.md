# Switchy Unicode Normalization

An owned, dependency-free implementation of [UAX #15 Unicode Normalization
Forms](https://www.unicode.org/reports/tr15/) (NFC, NFD, NFKC, NFKD), `toNFKC_Casefold`
and case folding, for browser engines (`String.prototype.normalize`, IDNA, RegExp, font
shaping) and anything else that compares text.

## Usage

```rust
use std::borrow::Cow;

use switchy_unicode_normalization::{
    Form, IsNormalized, NormalizeExt, case_fold, is_nfc, nfc, nfd, normalize, normalize_utf16,
    quick_check, to_nfkc_casefold,
};

assert_eq!(nfc("e\u{301}"), "\u{e9}");
assert_eq!(nfd("\u{ac01}"), "\u{1100}\u{1161}\u{11a8}");
assert_eq!(normalize("\u{fb01}", Form::Nfkc), "fi");

// Already-normalized input is borrowed, not copied.
assert!(matches!(nfc("caf\u{e9}"), Cow::Borrowed(_)));
assert!(is_nfc("caf\u{e9}"));
assert_eq!(quick_check("e\u{301}", Form::Nfc), IsNormalized::Maybe);

// Streaming over chars.
assert_eq!("e\u{301}".chars().nfc().collect::<String>(), "\u{e9}");

// UTF-16 (JavaScript strings); lone surrogates pass through.
let js: Vec<u16> = vec![0xD800, u16::from(b'e'), 0x301];
assert_eq!(normalize_utf16(&js, Form::Nfc).as_ref(), [0xD800, 0xE9]);

assert_eq!(to_nfkc_casefold("\u{2163}\u{ad}Stra\u{df}e"), "ivstrasse");
assert_eq!(case_fold("Stra\u{df}e"), "strasse");
```

## What it covers

- **Normalization** to NFC, NFD, NFKC and NFKD: full canonical / compatibility
  decomposition, canonical ordering by `Canonical_Combining_Class`, canonical composition
  with composition exclusions and the blocking rules, Hangul syllables composed and
  decomposed algorithmically.
- **Entry points**: `&str -> Cow<str>` (`normalize`, `nfc`, ...), `normalize_to` (append to a
  `String`), UTF-16 `&[u16] -> Cow<[u16]>` (`normalize_utf16`, `normalize_utf16_to`), and a
  streaming `char` iterator adapter (`NormalizeExt::nfc()`, ..., `Normalizer`).
- **Checks**: `is_normalized` / `is_nfc` / ... (exact, never allocate the output) and
  `quick_check` (the UAX #15 algorithm over `NFC_QC`, `NFD_QC`, `NFKC_QC`, `NFKD_QC`), for
  `&str` and UTF-16.
- **`toNFKC_Casefold`** and **`toNFKC_Simple_Casefold`** (`to_nfkc_casefold`,
  `to_nfkc_simple_casefold`, UTF-16 and iterator variants, `is_nfkc_casefolded`) and the
  `Changes_When_NFKC_Casefolded` property.
- **Case folding** from `CaseFolding.txt`: full (C + F: `case_fold`, `case_fold_char`,
  `case_fold_utf16`) and simple (C + S: `simple_case_fold`, `simple_case_fold_str`,
  `simple_case_fold_utf16`). The Turkic (T) mappings are not offered.
- **Character properties**: `canonical_combining_class`, `quick_check_char`,
  `canonical_decomposition`, `compatibility_decomposition`, `compose_pair`.

## How it works

Text is cut into segments at *boundaries*: characters with combining class 0 whose
quick-check value is `Yes`. Nothing reorders or composes across a boundary, so a segment
whose characters are all quick-check `Yes` and in canonical order is left alone, and only
the others are decomposed, ordered and recomposed (and compared, so a segment that turns out
unchanged does not force a copy). ASCII runs are skipped a byte at a time. The iterator
adapter buffers one segment, so memory is bounded by the longest run of combining marks.

`toNFKC_Casefold` maps a changing character by its compatibility decomposition, dropping
characters that map to nothing and case folding the rest (then decomposing again); the 64
characters where that differs from `NFKC_Casefold` are stored as exceptions. The tests check
every code point against `DerivedNormalizationProps.txt`.

## Conformance

| Suite | Result |
| --- | --- |
| `NormalizationTest.txt` 18.0.0 (20,171 lines; all 4 forms of every column, via `&str`, `normalize_to`, UTF-16, the iterator, `is_normalized` and `quick_check`) | 403,420 / 403,420 |
| `NormalizationTest.txt` part 1 complement (every other scalar value is invariant in all 4 forms) | 4,379,640 / 4,379,640 |
| `DerivedNormalizationProps.txt` (quick-check values, `NFKC_CF`, `NFKC_SCF`, `CWKCF` for every code point) | all pass |
| `CaseFolding.txt` (full and simple folding for every code point) | all pass |

Run them with `cargo test -p switchy_unicode_normalization -- --nocapture`.

## Performance

`cargo test --release -p switchy_unicode_normalization --test throughput -- --ignored
--nocapture` prints throughput in MB/s of UTF-8 input. On one desktop core (a loaded
machine, so treat these as rough):

| Text | NFC | NFD | NFKC | NFKD | `is_nfc` | NFC of NFD text | UTF-16 NFC | iterator NFC | `toNFKC_Casefold` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| ASCII | 4060 | 4210 | 3960 | 3930 | 4200 | 4220 | 1220 | 660 | 830 |
| French | 870 | 165 | 750 | 165 | 935 | 120 | 1420 | 795 | 415 |
| Vietnamese | 935 | 180 | 870 | 165 | 800 | 95 | 930 | 620 | 350 |
| Korean | 640 | 185 | 660 | 190 | 640 | 215 | 980 | 765 | 720 |
| Japanese | 625 | 590 | 600 | 650 | 655 | 715 | 980 | 705 | 695 |

## Unicode tables

`src/tables.rs` (about 130 KB of data: three-level tries for the per-character properties,
decompositions and case foldings, plus the composition pairs and a shared pool of mapping
strings) is generated from Unicode 18.0.0 by `tests/generate_tables.rs`, which also checks
the invariants the runtime relies on. To regenerate, download into one directory:

- `https://www.unicode.org/Public/UCD/latest/ucd/UnicodeData.txt`
- `https://www.unicode.org/Public/UCD/latest/ucd/CompositionExclusions.txt`
- `https://www.unicode.org/Public/UCD/latest/ucd/DerivedNormalizationProps.txt`
- `https://www.unicode.org/Public/UCD/latest/ucd/CaseFolding.txt`

then run

```sh
SWITCHY_UNICODE_NORMALIZATION_UCD_DIR=/path/to/dir \
    cargo test -p switchy_unicode_normalization --test generate_tables -- --ignored
```

and refresh `tests/data` to the same version (see `tests/data/README.md`).

## Installation

```toml
[dependencies]
switchy_unicode_normalization = "0.6.0"
```
