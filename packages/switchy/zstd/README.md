# Switchy Zstd

Owned, streaming Zstandard (RFC 8878) decompression with limits on output and
window size. No dependencies.

- `Decoder::new(max_output)` or `Decoder::with_options(Options { max_output,
  max_window })`, then `push(input, &mut out)` with input split anywhere and
  `finish()` at the end of input. The decoder buffers input up to one whole block
  (at most 128 KiB) and decodes a block at a time, so memory stays bounded by the
  window (about twice it) plus a block.
- Frames: concatenated frames, skippable frames, single-segment and windowed frames,
  raw / RLE / compressed blocks, the frame content size (checked) and the content
  checksum (checked, with the owned `xxh64` / `Xxh64`).
- Blocks: raw, RLE, Huffman (1 or 4 streams, direct or FSE-compressed weights) and
  treeless literals; predefined, RLE, FSE-compressed and repeat sequence tables;
  repeat offsets; offset codes up to 31.
- Dictionaries by ID: `Dictionary::new(bytes)` parses a `zstd --train` dictionary
  (entropy tables, repeat offsets and content) or treats other bytes as raw content
  for frames that name no dictionary; `Decoder::add_dictionary` makes it available.
  References into the dictionary are honoured while the frame's output fits in its
  window, as RFC 8878 section 5 specifies.
- Limits: `Error::OutputLimit` once the output passes `max_output`;
  `Error::WindowTooLarge` for a frame whose window (or single-segment content size)
  passes `max_window` (default 128 MiB as the reference decoder; RFC 8878
  recommends supporting at least 8 MiB).
- `decompress(data, limit)` decodes a whole buffer.

```rust
let frame = [0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x00, 0x01, 0x00, 0x00];
assert_eq!(switchy_zstd::decompress(&frame, 1024).unwrap(), b"");
```

## Conformance

- `tests/frames.rs`, with frames written by the zstd 1.5.7 CLI (`tests/frames`): the
  text of RFC 8878 at levels 1, 3, 9, 19 and 22, without a checksum, streamed
  (no content size), with a 1 KiB window and the fast strategy; a 300 KB mixed binary
  input at several levels and a 4 KiB window; concatenated frames; a trained
  dictionary at levels 3 and 19 and a raw-content dictionary. Each decodes whole
  and in pieces of 1, 7, 1000 and 65,536 bytes; limits are exact; checksum
  corruption, truncation, unknown frames and missing dictionaries are detected;
  skippable frames are skipped.
- The reference decoder's golden files (`tests/golden`, BSD, see its `LICENSE`):
  all four `golden-decompression` frames decode, and all seven
  `golden-decompression-errors` frames are rejected, matching the reference decoder's
  development branch (libzstd 1.5.7 still accepts four of them: Huffman weight
  descriptions naming symbols past the largest weight, or needing bytes past their
  end).
- `tests/differential.rs`, against libzstd through the `zstd` crate (a
  dev-dependency only, already in the workspace lock): text, random and mixed
  inputs at levels -5 to 22 and window logs 10, 17 and 23, whole and streamed;
  trained dictionaries at four levels; 3,000 corruptions (bit flips, byte changes,
  truncations, insertions), each decoded whole and in 7-byte pieces, never panic and
  agree with libzstd in every case (0 accepted by only one decoder); random bytes
  never panic.
- Unit tests cover XXH64 against the reference's published values, the backward
  bit reader, the predefined FSE tables and the RFC's Huffman example (whose Table 26
  swaps the codes of symbols 4 and 5 relative to Table 25; the decoder follows Table
  25 and the reference decoder).

To refresh the vendored data, rerun the zstd CLI commands named by the file names
(for example `zstd -19 -c rfc8878.txt > rfc8878.l19.zst`, `zstd --train` on 2 KB
pieces of the RFC for `rfc.dict`), and download
<https://github.com/facebook/zstd/tree/dev/tests/golden-decompression> and
`golden-decompression-errors`.

## Performance

Release build, one core, on a shared machine: 310-670 MB/s (alice29.txt at level 3:
312 MB/s; 8 MB of Rust source at level 19: 667 MB/s), about a third of libzstd's
hand-tuned C decoder. Sequence decoding refills its bit buffer per field; a
per-sequence refill and wider literal copies are the next steps.

## Installation

```toml
[dependencies]
switchy_zstd = "0.6.0"
```
