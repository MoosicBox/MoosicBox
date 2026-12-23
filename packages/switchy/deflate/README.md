# Switchy Deflate

Owned DEFLATE (RFC 1951) compression and decompression with the zlib (RFC 1950)
and gzip (RFC 1952) framings, CRC-32 and Adler-32. No dependencies. This is the
single DEFLATE implementation for MoosicBox, bmux and trowser; it is a superset of
`bmux_deflate` (see the mapping below).

## Decompression

- `Inflater`: the core decoder. It reads a stream held whole in memory and writes
  into a caller-sized output slice, stopping with `Status::OutputFull` whenever the
  slice is full, so callers bound memory and poll for cancellation between steps.
  The slice must keep the last `inflate::HISTORY` (32 KiB) bytes before the write
  position. `decompress(format, input, limit)` runs it to the end.
  `Inflater::ignoring_checksum` skips the Adler-32 / CRC-32 check (as PNG readers
  do).
- `StreamInflater`: raw DEFLATE fed in pieces split anywhere. When the input runs
  out mid-symbol or mid-header, the core rewinds to the last whole symbol and waits,
  so only the unread input and a window of recent output are kept between pushes.
- `Decoder`: the zlib or gzip container around `StreamInflater`, with Adler-32 /
  CRC-32 and `ISIZE` checks and the gzip `FHCRC` header check. `Format::Gzip`
  decodes concatenated members and ignores anything else after a member;
  `Format::ZlibOrRaw` accepts zlib or raw DEFLATE, as browsers do for
  `Content-Encoding: deflate`. `inflate`, `zlib_decompress` and `gunzip` decode a
  whole buffer through it.
- Every decoder takes an output limit (`decompress`, `StreamInflater`, `Decoder`)
  or a caller-sized buffer (`Inflater`), so a decompression bomb costs at most the
  limit.

## Compression

`compress(format, level, data)` in one call, or `Deflater::new(format, level)` fed
with `write` and ended with `finish`, both appending to a caller's buffer.
`Deflater::with_expected_size` sizes the hash tables for small inputs, and lets
`RunLength` hold input of up to 256 KiB until `finish` to code it with its own
symbols' Huffman code; larger or unannounced input is written as it comes, each block
with the code of the one before it.
`stored_size(format, len)` is the size of `len` bytes in stored blocks; `compress`
never returns more.

| `Level`     | Method                                                     | zlib levels |
| ----------- | ---------------------------------------------------------- | ----------- |
| `Store`     | Stored blocks                                              | 0           |
| `RunLength` | Runs of one byte as distance-1 matches (filtered PNG rows) | (`Z_RLE`)   |
| `Fast`      | Greedy, one probe per position                             | 1-3         |
| `Balanced`  | Lazy matching, 128-candidate chains (miniz level 6)        | 4-6         |
| `Best`      | Lazy matching, 4096-candidate chains (zlib level 9)        | 7-9         |

`Level::from_zlib(n)` maps a numeric level. Each block is written in the cheapest
of stored, fixed or dynamic Huffman form.

```rust
use switchy_deflate::{Format, Level, compress, decompress};

let packed = compress(Format::Gzip, Level::Balanced, b"hello hello hello");
assert_eq!(decompress(Format::Gzip, &packed, 1024).unwrap(), b"hello hello hello");
```

## Checksums

CRC-32 and Adler-32 run on the CPU's vector instructions where it has them, found on each
call with the standard library's (cached) runtime feature detection, and in portable Rust
otherwise and for short inputs:

| Checksum | Tier (what it needs)                         | From      |
| -------- | -------------------------------------------- | --------- |
| CRC-32   | x86_64 VPCLMULQDQ folding, 512-bit (AVX-512) | 256 bytes |
|          | x86_64 VPCLMULQDQ folding, 256-bit (AVX2)    | 256 bytes |
|          | x86_64 PCLMULQDQ folding (SSE4.1)            | 64 bytes  |
|          | aarch64 PMULL folding (`aes` and `crc`)      | 128 bytes |
|          | aarch64 CRC-32 instructions (`crc`)          | 8 bytes   |
| Adler-32 | x86_64 AVX2                                  | 64 bytes  |
|          | aarch64 NEON                                 | 64 bytes  |

Both are exact integer functions and every tier computes the same one, so outputs never
depend on the machine. These tiers are the crate's only unsafe code: loads and stores of
fixed-size arrays, and calls made once detection has found the features.

With the `simulator` feature only the portable code is built, so a simulation also runs the
same instructions everywhere. Cargo unifies features across a build: enable it from a
simulation's own workspace, never from a library.

## Migrating from `bmux_deflate`

Everything `bmux_deflate` exports exists here with the same name, signature and
behaviour, so switching is a rename of the crate path (`bmux_deflate::` to
`switchy_deflate::`):

| `bmux_deflate`                                          | `switchy_deflate`                                            |
| ------------------------------------------------------- | ------------------------------------------------------------ |
| `Format::{Raw, Zlib, Gzip}`                             | same, plus `Format::ZlibOrRaw`                               |
| `compress(format, level, data) -> Vec<u8>`              | same                                                         |
| `Deflater::{new, with_expected_size, write, finish}`    | same                                                         |
| `Level::{Store, RunLength, Fast, Balanced}`             | same, plus `Level::Best` and `Level::from_zlib`              |
| `stored_size(format, len)`                              | same                                                         |
| `Inflater::{new, ignoring_checksum, consumed, inflate}` | same, plus `is_done` and `total_out`                         |
| `Status::{OutputFull, Done}`                            | same                                                         |
| `InflateError` (all variants)                           | same, plus `From<InflateError>` for `Error` and `io::Error`  |
| `decompress(format, input, limit: usize)`               | same                                                         |
| `inflate::HISTORY`                                      | same                                                         |
| `checksum::{Crc32, Adler32, crc32, adler32}`            | same (also at the root), plus `value(&self)` beside `finish` |

Outputs are byte-identical to `bmux_deflate`'s at every level (the compressor is
the same algorithm). Exhaustive `match`es on `Format` or `Level` need an arm for
`Format::ZlibOrRaw` (it compresses as zlib) and `Level::Best`. The one behavioural
difference is a fix: `bmux_deflate`'s inflater could index past an output slice
shorter than 266 bytes (for example `decompress` with a limit under 265); here it
decodes correctly.

The previous `switchy_deflate::Inflater` (push-based raw DEFLATE with a limit) is
now `StreamInflater`; `Decoder` and the whole-buffer functions are unchanged.

## Performance

Measured with an out-of-tree harness (release build, best of several runs, one
core) against `bmux_deflate` at the same revision, the previous `switchy_deflate`
and `flate2` (miniz_oxide) for reference:

| Data                     | Operation                     | bmux_deflate | switchy_deflate      | flate2    |
| ------------------------ | ----------------------------- | ------------ | -------------------- | --------- |
| Rust source (8.4 MB)     | compress `Fast`               | 351 MB/s     | 349 MB/s             |           |
|                          | compress `Balanced` / level 6 | 39 MB/s      | 36 MB/s              | 38 MB/s   |
|                          | decompress (slice)            | 1161 MB/s    | 1163 MB/s            | 635 MB/s  |
|                          | gzip `Decoder`, 16 KiB pushes |              | 839 MB/s (was 342)   |           |
| Image-like rows (8.4 MB) | compress `Fast`               | 2052 MB/s    | 2426 MB/s            |           |
|                          | decompress (slice)            | 7037 MB/s    | 7016 MB/s            | 7437 MB/s |
|                          | gzip `Decoder`, 16 KiB pushes |              | 2474 MB/s (was 1010) |           |

Against miniz_oxide 0.8 at its default level (flate2 1.1, through png 0.18's `Balanced`),
`Balanced` writes PNG image data within 1% of its size (0.99-1.01x on screenshots, UI
diagrams, charts, rendered SVG islands and photos) at 0.87-1.09x its time on screenshots,
diagrams and charts and 1.2-1.4x on small noisy gradients (measured with bmux's
`tools/codec-reference`, `png encode-check` and `png bench`). Text is within 0.2% of
miniz's size at about its speed. The hash chains slide in two vectorized passes per 32 KiB
of input; sliding them through one chained iterator had cost a quarter of the time on
large images.

The checksums alone, in GB/s, on a Ryzen 9 7945HX (Zen 4) shared with other builds (best of
60 runs, repeated twice; the lower result). The aarch64 tiers are tested under QEMU but have
not been timed on hardware:

| Input  | CRC-32 portable | PCLMULQDQ | VPCLMULQDQ 256 | VPCLMULQDQ 512 | Adler-32 portable | AVX2 |
| ------ | --------------- | --------- | -------------- | -------------- | ----------------- | ---- |
| 64 B   | 2.0             | 3.2       |                |                | 1.9               | 4.8  |
| 256 B  | 2.0             | 7.2       | 9.6            | 9.2            | 4.9               | 15.5 |
| 1 KiB  | 2.0             | 7.1       | 14.3           | 22.9           | 6.3               | 27.8 |
| 64 KiB | 2.0             | 7.3       | 18.4           | 37.8           | 7.2               | 39.2 |
| 8 MiB  | 1.9             | 9.0       | 19.5           | 38.8           | 7.9               | 38.6 |

On image-like rows that makes gzip 1.3x (`Fast`) to 1.6x (`RunLength`) faster to compress and
1.5x faster to decompress, and zlib about 1.1x faster to decompress; on text gzip gains
1.1-1.4x. The table above this one predates the hardware tiers.

Compressed sizes are identical to `bmux_deflate`'s; `Best` is about 1% smaller
than `Balanced` on text at a quarter of the speed.

## Known gaps

- `Balanced` on small, noisy images (rendered gradients, 300x300 SVG islands) takes 1.2-1.4x
  miniz_oxide's time at the same size. The time goes to walking hash chains whose candidates
  fail on their first compared bytes (cache misses on the links and the window); miniz's
  128 probes are the same number of candidates, so cutting the chain is no fix (44
  candidates was faster but up to 7% larger). Positions stored relative to the window, as
  miniz does, would avoid sliding and halve the link table.
- `RunLength` (PNG `Fast`) is about 1.4x fdeflate's coding time; its output is 3-12%
  smaller.

## Tests

- `src/checksum/tests.rs`: both checksums against their definitions, and every tier the
  machine has against the portable code at every length up to 1100 bytes, every alignment,
  the largest sums Adler-32 can reach, and random inputs and states. The aarch64 tiers run
  under `qemu-aarch64` with the `aarch64-unknown-linux-musl` target.
- `tests/inflate.rs`: hand-built RFC 1951 blocks (stored, fixed, invalid), gzip
  files written by GNU gzip (`tests/data`, including a two-member file and a header
  with `FNAME`), every optional gzip header field, zlib / raw detection, and
  differential tests against flate2's encoder (a dev-dependency only) at levels 0-9
  with the input split at several sizes and one byte at a time.
- `tests/conformance.rs` and `tests/reference.rs` (from `bmux_deflate`):
  hand-assembled streams for each block type and malformation, compression round
  trips, and the `tests/fixtures` streams written by zlib and flate2 at many
  settings with their expected outcomes and the expected outcomes of deterministic
  corruptions of each (`expected.tsv`, `mutations.tsv`, produced by bmux's
  `tools/codec-reference`; refresh them there and copy the directory).
- `tests/streaming.rs`: every fixture through `Decoder` at splits from one byte up,
  exact output limits while streaming, corruptions agreeing with the slice decoder,
  tiny output buffers and limits, and round trips at every level through every
  decoder.

## Installation

```toml
[dependencies]
switchy_deflate = "0.6.0"
```
