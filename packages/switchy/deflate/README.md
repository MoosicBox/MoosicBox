# Switchy Deflate

Owned, streaming decompression for DEFLATE (RFC 1951), zlib (RFC 1950) and gzip
(RFC 1952). No dependencies.

- `Inflater`: raw DEFLATE. Input may be split anywhere; decoding resumes at the
  last whole symbol (or block header), so only a bit position and the 32 KiB
  window are kept between pushes.
- `Decoder`: the zlib or gzip container around it, with Adler-32 / CRC-32 and
  `ISIZE` checks. `Format::Gzip` decodes concatenated members and ignores
  anything else after a member; `Format::ZlibOrRaw` accepts zlib or raw DEFLATE,
  as browsers do for `Content-Encoding: deflate`.
- Every decoder takes an output limit and fails with `Error::OutputLimit` past
  it, so a decompression bomb costs at most the limit.
- `crc32` / `Crc32` (slicing-by-8) and `adler32` / `Adler32`.

```rust
let raw = [0x01, 0x05, 0x00, 0xFA, 0xFF, b'h', b'e', b'l', b'l', b'o'];
assert_eq!(switchy_deflate::inflate(&raw, 1024).unwrap(), b"hello");
```

## Tests

`tests/inflate.rs` covers hand-built RFC 1951 blocks (stored, fixed, invalid),
gzip files written by GNU gzip (`tests/data`, including a two-member file and a
header with `FNAME`), every optional gzip header field, zlib / raw detection, and
differential tests against flate2's encoder (a dev-dependency only) at levels 0-9
with the input split at several sizes and one byte at a time.

## Installation

```toml
[dependencies]
switchy_deflate = "0.6.0"
```
