# Audio Pipeline - Phase 0 Baseline

Measurements of the legacy implementation, recorded so that later phases can prove
"parity", "faster", and "bounded" claims. Re-run the same benches on the same machine for
comparisons (Phase 5 decode gate, Phase 7 transcode gate, Phase 11 final table).

## Machine and conditions

* Linux 6.12.93, `cargo bench` release profile, 2026-11-29
* **The machine was under heavy unrelated load (load average ≈ 19)**, so wall-clock
  numbers carry roughly ±10 % noise. Allocation counts are exact and unaffected.
  Re-measure on a quiet machine before using these as a hard gate.

## Decode (Spike B) — `cargo bench -p moosicbox_audio_decoder --bench baseline`

Fixtures are held in memory (no file I/O). Times are per full decode of the fixture.

| Fixture | decode_only | legacy_alloc_copy | reused_audiobuffer | planar_slice | legacy_full |
| --- | --- | --- | --- | --- | --- |
| `sine_s16_44100_stereo.flac` (2 s) | 0.99 ms | 1.01 ms | 1.03 ms | 0.96 ms | 1.03 ms |
| `chirp_s24_96000_stereo.flac` (1 s) | 1.25 ms | 1.37 ms | 1.34 ms | 1.21 ms | 1.26 ms |
| `sine_44100_stereo_cbr320.mp3` (2 s) | 1.07 ms | 1.09 ms | 1.00 ms | 0.94 ms | 1.08 ms |
| `sine_44100_stereo.m4a` (2 s) | 0.94 ms | 1.08 ms | 0.93 ms | 1.06 ms | 1.01 ms |

Heap allocations per decoded packet attributable to the copy strategy (decode_only's own
allocations subtracted; the decoders themselves allocate 1.3–2.9 per packet):

| Fixture | legacy_alloc_copy | reused_audiobuffer | planar_slice |
| --- | --- | --- | --- |
| `sine_s16_44100_stereo.flac` | 2.00 | 0.02 | 0.01 |
| `chirp_s24_96000_stereo.flac` | 2.00 | 0.02 | 0.01 |
| `sine_44100_stereo_cbr320.mp3` | 2.00 | 0.03 | 0.03 |
| `sine_44100_stereo.m4a` | 2.00 | 0.02 | 0.01 |
| `chirp_s16_44100_stereo.wav` | 2.00 | 0.03 | 0.01 |

**Spike B conclusion:** copying out of the decoder is within noise of decoding itself for
every strategy; the measurable difference is allocation. `copy_to_slice_planar` into a
reused contiguous `Vec<f32>` split into planes (`planar_slice`) allocates nothing in steady
state, needs no symphonia `AudioBuffer`, and is the method `SymphoniaDecoder` will use to
fill pooled `AudioBlock`s.

## Transcode — `cargo bench -p moosicbox_files --bench transcode`

`sine_s16_44100_stereo.flac` (2.0 s) through `get_audio_bytes`. `ttfb` = time from the call
to the first body chunk; `total` = time to the end of the body.

| Output | ttfb | total |
| --- | --- | --- |
| AAC | 10.1 ms | 8.7 ms |
| MP3 | 74.3 ms | 67.2 ms |
| Opus | 15.3 ms | 15.9 ms |

`ttfb ≈ total` for every format (the difference is noise): the response cannot start until
the whole encode has finished (K1). Scaled linearly, a 5-minute track's MP3 transcode
makes the client wait ≈ 10 s for its first byte, and the encoded file is buffered in full
in memory meanwhile.
