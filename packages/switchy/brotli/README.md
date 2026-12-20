# Switchy Brotli

Owned, streaming Brotli (RFC 7932) decompression with a hard output limit. No
dependencies.

- `Decoder::new(max_output)`, then `push(input, &mut out)` with input split
  anywhere and `finish()` at the end of input. Each step (a header field group,
  one prefix code, one command, one literal, one distance) reads all its bits
  before changing state; when the input runs out inside one, the decoder rewinds
  to its start and resumes there on the next push. Only the unread input, the
  window (grown with the output up to the stream's `1 << WBITS`) and the current
  meta-block's codes are kept between pushes.
- `decompress(data, limit)` decodes a whole buffer (for example a WOFF2 font's
  table data).
- Output past the limit fails with `Error::OutputLimit`, so a decompression bomb
  costs at most the limit. Bytes after the end of the stream are
  `Error::TrailingData`; a stream cut short is `Error::Truncated` at `finish`.

```rust
// The empty stream.
assert_eq!(switchy_brotli::decompress(&[0x06], 1024).unwrap(), b"");
```

## Spec data

`src/dictionary.bin` (the 122,784-byte static dictionary, Appendix A) and
`src/tables.rs` (the 121 word transforms of Appendix B and the context lookup
tables of section 7.1) are generated from the RFC's own text,
`tests/data/rfc7932.txt`, by `tests/generate.rs`, which checks each against the
CRC-32 the RFC gives for it. `committed_tables_are_current` fails if the committed
files drift; regenerate them with

```sh
cargo test -p switchy_brotli --test generate -- --ignored
```

## Conformance

- `tests/testdata.rs`: the google/brotli test corpus (`tests/testdata`, MIT, see its
  `LICENSE`), a curated subset of 56 files: every compressed file decodes to its
  original, whole and split into pieces of 1, 2, 3, 5, 64 and 4096 bytes (7, 1000
  and 4096 for the larger ones); output limits are exact; every truncation and
  trailing byte is rejected. All pass. Originals over 200 KB (`lcet10.txt`,
  `plrabn12.txt`, `mapsdatazrh`, `zerosukkanooa`, `compressed_repeated`,
  `asyoulik.txt`, `bb.binast`) are not vendored; `zeros` is generated. Refresh from
  <https://github.com/google/brotli/tree/master/tests/testdata> by downloading the
  same file names.
- `tests/differential.rs`, against the `brotli` crate (a dev-dependency only, already
  in the workspace lock): text, UTF-8 prose with dictionary words, random, mixed
  and signed-integer inputs compressed at every quality 0-11 and window sizes 10 to
  24, decoded whole and streamed; 5,250 corruptions (bit flips, byte changes,
  truncations, insertions), each decoded whole and one byte at a time, never panic,
  agree with each other, and agree with the reference decoder (both reject, or both
  accept with the same output; switchy_brotli additionally rejects trailing data the
  reference ignores); random byte strings never panic.
- Unit tests cover the transforms, prefix code construction and the window.

## Performance

Release build, one core, against the `brotli` crate's decoder (a port of Google's C
decoder), best of 25 runs on a shared machine: switchy_brotli decodes at 65-85% of
its speed (alice29.txt at quality 5: 246 vs 391 MB/s; 8 MB of Rust source at quality
5: 462 vs 622 MB/s). Streaming in 16 KiB pushes costs little extra.

## Installation

```toml
[dependencies]
switchy_brotli = "0.6.0"
```
