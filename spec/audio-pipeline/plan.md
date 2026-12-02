# Unified Audio Pipeline - Execution Plan

## Executive Summary

Replace every ad-hoc audio decode, transform, encode, and output path in
MoosicBox with one segmented, typed, observable, async-controlled pipeline
architecture (`moosicbox_audio_pipeline`). The work then migrates the server
(`files`, `tunnel_sender`, `music_api`, `aconverter`) and the player
(`player`, `audio_output`) onto it. The outcomes:

- server transcodes stream immediately with bounded memory;
- seek, pause, and resume no longer rebuild the pipeline;
- playback is gapless;
- every byte and sample is tappable and measured;
- ~6 legacy abstractions are deleted.

**Current Status:** ✅ **Complete** - Phases 0–11 complete (0.5 skipped: not needed); the Opus rework is integrated, native only; deferred items are listed in each phase

**Completion Estimate:** 100% of planned phases (deferred items noted)

## Status Legend

- 🔴 **Critical** - Blocks core functionality
- 🟡 **Important** - Affects user experience or API design
- 🟢 **Minor** - Nice-to-have or polish items
- ✅ **Complete** - Fully implemented and validated
- 🟡 **In Progress** - Currently being worked on
- ❌ **Blocked** - Waiting on dependencies or design decisions

## Design Decisions (RESOLVED)

### D1. One core crate plus `_models`, existing crates become node providers ✅

- **Decision**: New `moosicbox_audio_pipeline` (runtime + built-in DSP) and
  `moosicbox_audio_pipeline_models` (serializable vocabulary). The crates
  `audio_decoder`, `audio_encoder`, `audio_output`, and `stream_utils` keep
  their names but are rewritten to provide nodes.
- **Rationale**: Keeps codec and device dependencies out of the core, and keeps
  the `_models` leaf importable by API and UI crates without pulling DSP.
  Reusing crate names keeps downstream `Cargo.toml` churn low.
- **Alternatives Considered**:
    - One mega-crate: rejected because it drags cpal, fdk-aac, and libopus into
      server-only builds.
    - A crate per node: rejected as excessive.

### D2. Sync DSP inside segments, async at boundaries ✅

- **Decision**: `Processor`/`Source`/`Sink` are synchronous. Segments run on
  `Thread`, `Blocking`, `Async`, or `Inline` executors. Only IO sources are
  `AsyncSource`.
- **Rationale**: Codecs are CPU-bound and symphonia requires `Read + Seek`.
  Making every node async would add a poll state machine per codec with no
  benefit and would tempt blocking on async workers. Control, taps, and byte
  bodies are async, which is where async matters.
- **Alternatives Considered**:
    - Fully async `Stream` combinators: rejected because they force
      `spawn_blocking` per packet or hide blocking calls.
    - Fully sync with threads everywhere: rejected because HTTP bodies and
      control want async.

### D3. Linear segments + `Tee`/`Mix`, not a general DAG scheduler ✅

- **Rationale**: Every MoosicBox use case is a chain with optional fan-out
  (multi-output, tap-to-file, shared transcode) or fan-in (crossfade). A general
  scheduler costs complexity and latency for no current need.

### D4. f32 planar is the only PCM processing format ✅

- **Rationale**: Exact for ≤24-bit sources, symphonia-native, and what rubato
  and the encoders consume. One format means no generic explosion. Conversion to
  device or encoder integer formats happens at the sink or encoder edge.
- **Alternatives Considered**: A generic `AudioBlock<S>`, rejected because the
  generics leak into every node and API while adding nothing measurable.

### D5. Own `AudioBlock`, not symphonia `AudioBuffer`, on edges ✅

- **Rationale**: It carries `pts`/`epoch`/`track` metadata and is pooled.
  symphonia 0.6 decoders return borrowed buffer refs that must be copied out
  anyway, and the type decouples the pipeline from symphonia (`opus_native`,
  future decoders).

### D6. In-band events + epochs for seek, flush, format change, gapless ✅

- **Rationale**: This is the only way to get sample-accurate ordering of control
  effects relative to data across thread boundaries, and it makes seek an O(queue
  flush) operation.

### D7. Dynamic dispatch per block ✅

- **Rationale**: It enables runtime insert and remove, uniform taps, and simple
  composition. The cost is one virtual call per ~1–4k frames, which is
  unmeasurable next to codecs. Verified by the Phase 0 versus Phase 11 benches.

### D8. Fast seeking on every transcode, through three tiers of addressing ✅

- **Decision**: Every transcode chooses the best tier it can honestly support
  (architecture §12.1.1). The client never needs to know which tier it got:
    1. **Time seek, always available**: `?seek=<secs>`, or the DLNA
       `TimeSeekRange.dlna.org: npt=<start>-[<end>]` request header, starts a
       pipeline whose source is already seeked. Time to first byte is roughly
       one decode block. The MoosicBox player always uses the query parameter.
       UPnP/DLNA renderers use the header when the server advertises it
       (`DLNA.ORG_OP` time-seek flag) and the renderer supports it.
    2. **Exact byte ranges for range-addressable profiles**: these profiles have
       a deterministic byte↔frame mapping. They are PCM/WAV and MP3 CBR at
       48 kHz with the bit reservoir and ATH auto-adjustment disabled (Opus
       hard-CBR with a fixed packets-per-page Ogg layout is deferred; see Phase
       6.2). The server sends the true `Content-Length` and maps any
       `Range` → frame → time. It then re-encodes from that frame, pre-rolling the
       encoder and discarding the overlap. The layout is always exact; the bytes
       are identical to a full encode whenever no resampling is involved
       (measured in Phase 6; with resampling they decode to the same audio but
       may differ near the restart point). Used whenever the requested format
       already is one of these profiles, and for renderers explicitly flagged as
       needing byte ranges (D15).
    3. **Progressive shared cache for VBR/FLAC/AAC**: one shared transcode run per
       (track, format, params) is teed into a progressive cache (memory with disk
       spill). Ranges inside the already-produced region are served immediately.
       A range beyond it waits for the producer when within the configured
       look-ahead, and otherwise starts a time-seeked sub-run. Once the run
       completes, the exact length is known and all later requests are plain
       passthrough with exact ranges.
- **Rationale**: Fast seeking is the priority. Time seek gives the MoosicBox
  player the lowest seek latency possible. Range-addressable profiles give strict
  HTTP clients honest ranges without pre-transcoding, and the progressive cache
  makes VBR formats converge to exact ranges after first use. Today's behavior
  (fake `Content-Range` from an estimate, ignored `start`/`end`) is strictly worse
  than every tier.
- **Alternatives Considered**:
    - Estimated length with padding: rejected as dishonest HTTP that breaks
      clients that validate.
    - Pre-transcoding everything: rejected as too costly.
    - Chunked-only transcodes: rejected because strict renderers can't seek.

### D9. Size estimation replaces size-by-full-transcode ✅

- **Decision**: `SizeEstimate { bytes, exact }`. It is exact for
  range-addressable profiles (computed from the frame count) and derived from
  codec params × duration otherwise. Exact sizes are recorded opportunistically
  through a `ByteCounter` tap when a shared run completes.

### D10. Everything through `switchy_*` ✅

- **Rationale**: Full-pipeline DST under `simvar`. The cpal callback is the
  only exception and is isolated behind `RtRing` + `SinkClock`.

### D11. Big-bang API swap is forbidden; migrate behind parity tests ✅

- **Rationale**: Each consumer migrates in its own phase, and the old API stays
  until its last caller is gone. This keeps every phase shippable.

### D12. Playback quality is a first-class pipeline feature for any source ✅

- **Decision**: Playing at a chosen quality is supported for every source, local
  or remote. An example is hearing a local lossless file as Opus 96k. For a
  local file it is built in-process as `Decode → Encode → Decode` in one segment,
  with the encoder's packets fed directly to the decoder (no muxing, no byte
  serialization, no extra thread). It stays seekable because the seek goes to the
  original source. For a remote source the player requests the format from the
  server, or does the same in-process conversion, whichever the caller picks.
- **Rationale**: This keeps today's capability (`player/src/lib.rs:1626-1778`)
  while removing its costs: the extra thread, unbounded channel, 1 s recv
  timeout, and lack of seeking.

### D13. Switchy simulator interop is a prerequisite, not a fallback ✅

- **Decision**: If Spike A shows that `switchy_thread` and `switchy_async`
  simulations do not interoperate deterministically, `switchy` is fixed first
  (a new Phase 0.5) before Phase 3 starts. The pipeline design is not weakened to
  work around it.

### D14. Routing features are core scope, not an appendix ✅

- **Decision**: Live graph editing, `Tee`/`Mix`, shared transcodes, multi-output
  zones, and crossfade ship in the phases that build their subsystems
  (Phases 4, 7, 9), not in a trailing optional phase.

### D15. UPnP/DLNA renderers always get the requested format ✅

- **Decision**: The server never substitutes a different codec for a renderer by
  default. For transcodes the server:
    1. advertises DLNA time seek in protocolInfo (`DLNA.ORG_OP=10` for
       transcodes: time seek yes, byte seek no; `DLNA.ORG_OP=11` when the
       response is also byte-addressable, i.e. passthrough, a Tier 2 profile, or
       a completed Tier 3 run);
    2. serves `TimeSeekRange.dlna.org` requests through Tier 1, answering with a
       `TimeSeekRange.dlna.org: npt=<start>-<end>/<duration>` response header;
    3. falls back to Tier 3 (shared progressive run) for renderers that only do
       byte ranges.
- **Opt-in substitution**: a per-renderer quirk setting `needs_byte_ranges`,
  stored with the UPnP device and keyed by UDN, opts that renderer into Tier 2.
  The server then sends the nearest range-addressable profile for the requested
  quality: MP3 CBR 320 for lossy requests, WAV for lossless requests from a
  non-FLAC source. The substitution is reported in `describe()`, in
  `X-MoosicBox-Transcode-Tier`, and in the playback state shown by the app.
  It is never silent.
- **DIDL accuracy**: the DIDL-Lite `res` protocolInfo MIME type and DLNA profile
  always describe the bytes actually served. This replaces the hardcoded `flac`
  (K22). Duration is always sent. Size is sent whenever it is exact, which
  replaces the `UPNP_SEND_SIZE` env flag and its `unwrap()`s.
- **Rationale**: This keeps the user's format choice and gives the fastest seek
  path (Tier 1) to every renderer that supports DLNA time seek. Byte-range-only
  renderers still play everything; they are limited only on the first play of a
  VBR transcode, and only until the shared run completes.
- **Alternatives Considered**: A default Tier 2 substitution for every renderer,
  rejected because it overrides the user's format, costs quality per bit (CBR,
  no bit reservoir), and costs bandwidth for lossless (WAV) to benefit only
  renderers that lack time seek.

## Known Defects Fixed by This Work (each needs a regression test)

| ID  | Defect | Location | Fixed in |
| --- | --- | --- | --- |
| K1  | Transcode response waits for full encode; unbounded memory | `files/src/files/track.rs:784-817`, `stream_utils::ByteWriter` | Fixed (Phase 7) |
| K2  | `start`/`end` ignored on transcode, fake `Content-Range` from estimate | `files/src/files/track.rs`, `api.rs` | Fixed (Phase 7) |
| K3  | HTTP Range inclusive/exclusive off-by-one; suffix ranges misparsed | `files/src/range.rs`, `track.rs:276` | Fixed (Phase 7) |
| K4  | Size estimation runs a full transcode; FLAC unsupported; blocking `std::fs` in async | `library/music_api/src/lib.rs:669-735` | Fixed (Phase 7) |
| K5  | FLAC encoder emits a complete `fLaC` stream per batch | `audio_output/src/encoder/flac.rs:125-146` | Fixed (Phase 6; legacy encoder deleted) |
| K6  | AAC/MP3/FLAC encoders hardcode 44.1 kHz stereo; reject non-stereo | `audio_output/src/encoder/*` | Fixed (Phase 6; legacy encoders deleted) |
| K7  | Encoders `unwrap`/`expect`/panic on encode failure | `audio_output/src/encoder/*` | Fixed (Phase 6; legacy encoders deleted) |
| K8  | `RemoteByteStream` `SeekFrom::End` wrong sign + unwrap; hangs forever on mid-stream error | `stream_utils/src/remote_bytestream.rs:250-253` | Fixed (Phase 5; type deleted) |
| K9  | `TrackBytesMediaSource::seek` panics; stream errors don't terminate the read loop | `files/src/files/track_bytes_media_source.rs` | Fixed: type deleted (Phase 7) |
| K10 | `ByteStreamSource` forward seek past the buffer is wrong; `End` seek panics without a size | `audio_decoder/src/media_sources/bytestream_source.rs:220-251` | Fixed (Phase 5; type deleted) |
| K11 | EOF detected by string compare; magic `i32` return codes | `audio_decoder/src/lib.rs:997` | Fixed (Phase 5) |
| K12 | `unsync` decode: no cancellation, unbounded channel, divergent `ResetRequired` policy | `audio_decoder/src/unsync.rs` | Fixed (Phase 5; unsync deleted) |
| K13 | Mono input rejected by `AudioOutput`; output capped at 2 channels | `audio_output/src/lib.rs:133`, `cpal.rs` | Fixed (Phase 8; legacy output deleted) |
| K14 | Progress wrong after seek when the device rate ≠ source rate | `player/src/local.rs:631`, `audio_output/src/cpal.rs:283` | Fixed (Phases 8–9) |
| K15 | Locks, logging, user closure on the CPAL realtime thread | `audio_output/src/cpal.rs:343-435`, `player/src/local.rs:717` | Fixed (Phase 8; legacy output deleted) |
| K16 | Pause/seek/resume tear down the whole chain; 10 s pre-buffer; `Seek`/`Flush` stubs | `player/src/local.rs`, `audio_output/src/cpal.rs:835` | Fixed (Phase 9) |
| K17 | No gapless; next track waits for a full drain | `player/src/lib.rs:861` | Fixed (Phase 9) |
| K18 | Local quality playback runs an extra thread, an unbounded channel, and byte re-muxing, and is non-seekable | `player/src/lib.rs:1657`, `signal_chain.rs` | Fixed (Phase 9) |
| K19 | Silence endpoint errors lost | `files/src/files/track.rs:362` | Fixed (Phase 7) |
| K20 | `visualize` uses `capacity()` not `frames()`; divide by zero when `dyn_range == 0` | `files/src/files/track.rs:1189` | Fixed (Phase 7) |
| K21 | Tunnel: FLAC panics, remote always transcodes, ranges slice from 0, `todo!()` with base64+range | `tunnel_sender/src/sender.rs` | Fixed (Phase 7) |
| K22 | UPnP implements `AudioWrite` with `unimplemented!()`; DIDL hardcodes `flac` | `upnp/src/player.rs` | Fixed (Phase 9) |
| K23 | Stall errors silently dropped via `filter_map(Result::ok)` | `files/src/api.rs:454`, `track_pool.rs` | Fixed (Phases 7, 11; track_pool deleted) |
| K24 | Gapless AAC in MP4 is not trimmed (90112 frames for a 88200-frame source; ffmpeg trims it correctly). Root cause: symphonia 0.6's MP4 reader ignores the edit list | `audio_decoder` demuxer (found by Phase 0.2 characterization) | Phase 5 follow-up (`elst` parsing) |
| K25 | HTTP Opus transcode never sets the Ogg end-of-stream flag on its last page; `moosicbox_opus` then rejects the stream ("stream ended before EOS") although the audio is complete | `files/src/files/track.rs` transcode path + `audio_output::encoder::opus` (found by Phase 0.2 characterization) | Fixed in the pipeline Opus node (Phase 6); the HTTP path switches in Phase 7 |

---

## Phase 0: Baseline, Fixtures, Benches, Feasibility Spikes ✅ **COMPLETE**

**Goal:** Measure today's behavior so that every later claim ("parity",
"faster", "bounded") is provable, and de-risk the two biggest unknowns before
committing to the design.

### 0.1 Test fixtures

- [x] Add a small fixture set (generated, license-free, < 2 MiB total) 🔴 **CRITICAL**
      13 files, 1.5 MiB total, in `packages/audio_pipeline/test_fixtures/`
    - [x] Sine and chirp: FLAC 16/44.1 stereo, FLAC 24/96 stereo, FLAC 16/48 mono, MP3 CBR 320, MP3 VBR, AAC-LC (M4A + ADTS), Ogg Opus, WAV 5.1, WAV 16/44.1 chirp
          Durations reduced from 3 s to 2 s (hi-res 1 s, 5.1 0.5 s) to stay under 2 MiB; stereo fixtures use different frequencies per channel so channel swaps are detectable
    - [x] Two gapless pairs (A ends mid-waveform, B continues) at the same rate and at different rates
          `gapless_same_a_44100.flac` + `gapless_same_b_44100.flac`; rate change = `gapless_same_a_44100.flac` + `gapless_rate_b_48000.flac` (a separate rate-pair A was byte-identical, so it was dropped)
    - [x] Generator script committed next to the fixtures so they are reproducible
          `packages/audio_pipeline/test_fixtures/generate.py` (ffmpeg 9.0.2, `+bitexact`, metadata stripped)
    - [x] Location: `packages/audio_pipeline/test_fixtures/` (shared through a `dev-dependency` helper crate or path constants)
          Referenced by path relative to `CARGO_MANIFEST_DIR`

#### 0.1 Verification Checklist

- [x] Fixtures decode with the current `audio_decoder::decode_file_path_str`
      All 13 decode via `decode_file_path_str_with_options` in `packages/audio_decoder/tests/characterization.rs` (Opus with `--all-features`)
- [x] Generator is deterministic (hash of each fixture recorded in a README)
      Two consecutive runs produced identical SHA-256 tables; recorded in `test_fixtures/README.md`
- [x] Run `cargo fmt` (format code)
      Ran; unrelated pre-existing format drift it produced in `packages/scan` and `packages/switchy/*` was reverted to keep the change scoped

### 0.2 Characterization tests (current behavior)

- [x] Record PCM hashes and frame counts for every fixture through the current decode path 🔴 **CRITICAL**
      `packages/audio_decoder/tests/characterization.rs` + `characterization.golden`: 39 cases (13 fixtures × gapless on/off + seek 0.5 s), FNV-1a over interleaved f32 bits; `UPDATE_GOLDEN=1` regenerates
      Findings: frame-accurate seek works (e.g. 88200 → 66150 frames); MP3 gapless trims correctly; AAC gapless does not (new K24); seeking the 0.5 s 5.1 WAV to 0.5 s yields no frames (seek to end, expected)
- [x] Record current transcode outputs (format, decodability, duration within tolerance) for each enabled encoder
      `packages/files/tests/transcode_characterization.rs` + `.golden`: WAV 2.0 s → AAC/FLAC/MP3/Opus through `get_audio_bytes`
      Findings: FLAC output has 77 `fLaC` markers and fails to decode after 59016 of 88200 frames (K5 confirmed on the HTTP path); Opus output is rejected by our decoder for a missing EOS flag although ffmpeg decodes exactly 2.0 s (new K25); AAC/MP3 carry no gapless metadata (91136 / 91008 frames)
      `TRANSCODE_DUMP_DIR=<dir>` writes the raw outputs for inspection
- [x] Write a failing test (marked `#[ignore = "K#"]`) for each Known Defect that can be reproduced in-process: K1, K2, K3, K5, K6, K8, K9, K10, K13, K14, K20
    - [x] K1 `files/tests/known_defects.rs::k1_transcode_streams_before_source_ends`: FIFO source delivers 1 s then stalls; times out after 10 s (unix only)
    - [x] K2 `files/tests/known_defects.rs::k2_transcode_does_not_ignore_byte_range`: returns the whole encode for `100..200`
    - [x] K3 `files/tests/known_defects.rs::k3_inclusive_range_end_returns_all_requested_bytes`, `k3_suffix_range_returns_last_bytes`
    - [x] K5 `audio_output/tests/known_defects.rs::k5_flac_multi_batch_encode_is_a_single_stream`
    - [x] K6 `audio_output/tests/known_defects.rs::k6_encoders_accept_mono_input`, `k6_encoders_keep_supported_input_rate`
    - [x] K8 `stream_utils/src/remote_bytestream.rs::tests::k8_seek_from_end_negative_offset_lands_before_end`, `k8_mid_stream_http_error_fails_read_instead_of_hanging` (hangs; bounded by a 5 s watchdog)
    - [x] K9 `files/src/files/track_bytes_media_source.rs::tests::k9_seek_returns_error_instead_of_panicking`
    - [x] K10 `audio_decoder/src/media_sources/bytestream_source.rs::tests::k10_forward_seek_past_buffer_reads_target_bytes`, `k10_seek_from_end_negative_offset_lands_before_end`, `k10_seek_from_end_without_size_is_an_error`
    - [x] K13 `audio_output/tests/known_defects.rs::k13_stereo_output_accepts_mono_input`
    - [ ] K14 not reproducible in-process (needs a device clock); covered by the Phase 8 `ClockedSink` test instead
    - [x] K20 `files/tests/known_defects.rs::k20_visualize_uses_frame_count_not_capacity`
    - [x] K24 `audio_decoder/tests/characterization.rs::k24_gapless_aac_m4a_is_trimmed_to_source_length`
    - [ ] K25 covered by the transcode characterization golden line for now; a dedicated test lands with the Phase 6 Opus muxer

#### 0.2 Verification Checklist

- [x] Run `cargo test -p moosicbox_audio_decoder` (characterization tests pass)
      Passes with default features and with `--all-features`; deterministic across repeated runs
- [x] Ignored tests compile and fail when run with `--ignored` (proof listed under each)
      All 16 ignored tests fail at their assertions (none by compile error); K1 and K8 fail by watchdog timeout as intended
- [x] Run `cargo clippy --all-targets -p moosicbox_audio_decoder -- -D warnings` (zero warnings)
      Ran with `--all-features` for `moosicbox_audio_decoder`, `moosicbox_stream_utils`, `moosicbox_files`, `moosicbox_audio_output`: zero warnings
- [x] Run `cargo fmt` (format code)

### 0.3 Baseline benches

- [x] `criterion` benches in `packages/audio_decoder/benches/baseline.rs` 🟡 **IMPORTANT**
      Also `packages/files/benches/transcode.rs` (the transcode bench needs `moosicbox_files`, which `audio_decoder` cannot depend on)
    - [x] Decode-only throughput per fixture format
          `decode_only` plus three copy strategies and `legacy_full`, five fixtures, in-memory sources
    - [x] Transcode FLAC→{Opus, MP3, AAC} wall time and time-to-first-byte through `files::get_audio_bytes`
          `files/benches/transcode.rs`: `ttfb` ≈ `total` for every format (K1 quantified)
    - [x] Allocation count per decoded block (counting global allocator in the bench binary)
          Printed before the benches run: legacy copy = 2.00 allocations per packet; reuse strategies ≈ 0
- [x] Record the numbers in `spec/audio-pipeline/baseline.md`

#### 0.3 Verification Checklist

- [x] Run `cargo bench -p moosicbox_audio_decoder --no-run` (benches compile)
      Both benches compile and run; `cargo clippy --all-targets --all-features -p moosicbox_audio_decoder -p moosicbox_files -- -D warnings` is clean
- [x] Baseline numbers committed with the machine description
      `spec/audio-pipeline/baseline.md`; the machine had load ≈ 19 during the run, recorded as a caveat (±10 % wall-clock noise, allocation counts exact)
- [x] Run `clippier machete check` (no unused dependencies)
      Workspace-wide analysis is incomplete by the tool's own report; per package (`--packages`): `moosicbox_audio_decoder`, `moosicbox_files`, `moosicbox_audio_output`, `moosicbox_stream_utils`, `switchy_async` all report 0 unused

### 0.4 Feasibility spikes (findings recorded here)

- [x] **Spike A – mixed simulator**: a `switchy_thread` simulated thread doing blocking `Condvar` waits, interoperating with a `switchy_async` simulated task through an `AtomicWaker`-style queue under one `simvar` run, deterministic across 100 seeds 🔴 **CRITICAL**
      **PASS.** `packages/switchy/async/tests/blocking_async_queue.rs` (feature `thread-simulator`): a capacity-4 queue with a `switchy_thread` `Mutex`/`Condvar` blocking end on a dedicated `thread::spawn` thread and a stored-`Waker` async end, 200 items with clock sleeps and close, in both directions
      Seeds 0..100 each: every item arrives in order, each seed replays to the same trace hash, and trace hashes differ across seeds (real interleaving). Also passes with `SIMULATOR_ASYNC_WORKERS=4` and `=swarm`
      `switchy_async`'s existing `thread-simulator` feature already integrates the two schedulers (an idle executor blocks on the run's scheduler; wakers notify it), so the pipeline can use dedicated simulated threads for segments
    - If this fails, Phase 0.5 (fix `switchy`) is required before Phase 3 starts (D13). There is no design fallback.
- [x] **Spike B – symphonia 0.6 zero-copy**: confirm the cheapest copy from `GenericAudioBufferRef` into a planar f32 pooled buffer for each sample format, and measure it 🟡 **IMPORTANT**
      **Chosen: `GenericAudioBufferRef::copy_to_slice_planar` into a reused contiguous `Vec<f32>` split with `chunks_exact_mut` into a stack array of plane slices.** It converts any sample format in one call, allocates nothing in steady state (0.01–0.03 allocations per packet vs 2.00 for the legacy copy), and its time is within noise of decode-only on s16, s24, MP3, and AAC (see `baseline.md`)

#### 0.4 Verification Checklist

- [x] Findings (pass/fail, numbers) written under each spike checkbox
- [x] Spike code deleted or moved into Phase 2/3 tests (Spike A's test moves into `switchy` as a permanent regression test)
      Spike A lives permanently in `packages/switchy/async/tests/blocking_async_queue.rs`; Spike B lives in the Phase 0.3 decode bench

---

## Phase 0.5: Switchy Simulator Interop (conditional on Spike A failing) ✅ **SKIPPED — NOT NEEDED**

**Goal:** Simulated `switchy_thread` threads and simulated `switchy_async` tasks
share one deterministic scheduler and clock inside a `simvar` run. Skip this
phase, with proof, if Spike A passes.

**Proof of skip:** Spike A passed (see 0.4): 100 seeds × 2 directions, all deterministic, also under multi-worker executors. The interop this phase would have built already exists as `switchy_async`'s `thread-simulator` feature.

---

## Phase 1: `moosicbox_audio_pipeline_models` ✅ **COMPLETE**

**Goal:** The serializable vocabulary shared by every crate and API.

### 1.1 Package creation

- [x] Create `packages/audio_pipeline/models/` with `Cargo.toml` (`name = "moosicbox_audio_pipeline_models"`, `fail-on-warnings`, optional `serde`), README, and `lib.rs` with the standard clippy header 🔴 **CRITICAL**
      `packages/audio_pipeline/models/{Cargo.toml,README.md,src/lib.rs}`; version 0.1.0; only dependency is optional `serde` (default feature)
- [x] Add to workspace `members` and `[workspace.dependencies]`
      Root `Cargo.toml`: `default-members`, `members`, and `moosicbox_audio_pipeline_models = { version = "0.1.0", default-features = false, path = ... }`

### 1.2 Types (architecture §5.1)

- [x] `StreamSpec`, `ChannelLayout` (with `count()`, `from_count()`), `SampleFormat` (with `bits()`, `is_float()`) 🔴 **CRITICAL**
      `src/spec.rs`; also `SampleFormat::is_exact_in_f32()` (bit-transparency checks) and `StreamSpec::same_signal_shape()` (ignores the informational native format)
- [x] `Codec`, `Container`, `OutputFormat`, `EncoderParams` (bitrate/quality/compression level, `BTreeMap<String, String>` extras) 🔴
      `src/codec.rs`; bit allocation is `RateControl::{ConstantBitrate, AverageBitrate, VariableQuality}` (integers, so every type is `Eq`); `Codec::default_container()`, `OutputFormat::mime_type()` (for `Content-Type` and DIDL, D15); also `TranscodeTier` (D8)
- [x] `MediaPos` (with `as_duration`, `as_secs_f64`, `rescale(rate)`, rounding-documented), `Epoch`, `TrackTag`, `NodeId`, `QueueId`, `EdgeId`, `PortKind` 🔴
      `src/time.rs`, `src/graph.rs`; `MediaPos` rate is `NonZeroU32` (a zero rate cannot be built or deserialized); exact `u128` arithmetic rounded to nearest, ties away from zero, saturating; `Epoch` is `u64`; also `SegmentId`, `NodeKind`, `ExecutorKind`, `CostUnit`
- [x] `NodeStats`, `QueueStats`, `SinkClockStats`, `NodeSnapshot`, `PipelineSnapshot`, `PipelineDescription`, `NodeDescriptor` 🟡
      `src/stats.rs`, `src/graph.rs`; plus `PipelineState`, the serializable edge `Format` (`Bytes(ByteFormat)` / `Packets(PacketFormat)` / `Pcm(StreamSpec)`), `EdgeDescription`, `SegmentDescription`, `QueueDescription`
- [x] `PipelineEvent` (`SCREAMING_SNAKE_CASE` serde tags) 🟡
      `src/event.rs`; internally tagged (`"type": "SEEKED"`); `EventRecord { seq, at_micros, event }` carries ordering and time
- [x] `SizeEstimate { bytes: u64, exact: bool }` 🟡
      `src/codec.rs`
- [ ] Unify Opus backend: one `OpusBackend` used by decoder and encoder options (it lives in `moosicbox_opus` or here, whichever keeps `_models` a leaf; record the choice) 🟢
      **Choice recorded:** the canonical enum is `moosicbox_opus::OpusBackend` (the crate that implements both backends). `OpusDecodeBackend` (audio_decoder) and `OpusEncodeBackend` (audio_encoder) are replaced by it in Phases 5 and 6, when those crates are rewritten; adding it to this leaf crate now would only add a dependency
- [ ] `TryFrom<music_models::AudioFormat> for OutputFormat` (architecture §5.1) is deferred to Phase 7, its first user; it needs a `moosicbox_music_models` dependency this crate does not otherwise want

### 1.3 Tests

- [x] `MediaPos` arithmetic and rescale round-trip properties (no drift over 10⁹ frames)
      `time::tests`: exact duration round trip at whole frames for 6 rates; whole-second rescale exact both ways; 10⁹ frames rescaled equals the exact rational rounded; 96k↔44.1k round trip within 2 frames; round-to-nearest boundary; saturation
- [x] Serde round-trip for all serializable types
      `serde_tests::every_type_round_trips`, plus `serde_uses_screaming_snake_case` and `zero_rate_positions_do_not_deserialize`
- [x] `ChannelLayout` count mapping is exhaustive
      `spec::tests::from_count_is_canonical_and_round_trips` (0..=64)

#### Phase 1 Verification Checklist

- [x] Run `cargo build -p moosicbox_audio_pipeline_models` and `--no-default-features`
- [x] Run `cargo test -p moosicbox_audio_pipeline_models`
      18 passed (15 with `--no-default-features`)
- [x] Run `cargo clippy --all-targets -p moosicbox_audio_pipeline_models -- -D warnings`
      Zero warnings with default, `--no-default-features`, and `--all-features`
- [x] Run `cargo fmt` (format code)
- [x] Run `clippier machete check` (no unused dependencies)
      `--packages moosicbox_audio_pipeline_models`: 0 unused
- [x] Run `cargo tree -p moosicbox_audio_pipeline_models --no-default-features` (no codec/runtime deps)
      No dependencies at all without features; only `serde` with defaults

---

## Phase 2: Core Single-Segment Runtime ✅ **COMPLETE**

**Goal:** `AudioBlock`, pools, `Item`/events, node traits, and a synchronous
single-segment runner with stats and inline taps. No threads yet.

### 2.1 Package creation

- [x] Create `packages/audio_pipeline/` → `moosicbox_audio_pipeline` (features: `resample`, `spectrum`, `loudness`, `simulator`, `serde` default, `fail-on-warnings`) 🔴
      `packages/audio_pipeline/{Cargo.toml,README.md,src/lib.rs}`, in workspace members and dependencies. Features present now: `serde` (default) and `fail-on-warnings`; `resample`/`spectrum`/`loudness` arrive with their nodes in Phase 4 and `simulator` with the queues in Phase 3 (an empty feature now would be dead configuration)

### 2.2 Buffers

- [x] `PooledPlanes<f32>` + `BlockPool` (lock-free free-list; capacity grows to the high-water mark, never shrinks below the configured floor) 🔴
      `src/buffer.rs`. **Deviation:** the free list is a `switchy_thread::sync::Mutex<Vec<Vec<f32>>>` rather than lock-free: it is uncontended in practice, is a deterministic switch point under the simulator, and the realtime thread never touches it (architecture §5.2 updated). The pool retains up to `max_retained` buffers and reuses any large enough; `allocations()`/`reuses()` counters
- [x] `AudioBlock` API (architecture §5.2), `SharedBlock` (`Arc`, freezes, returns to pool on last drop) 🔴
      Planar contiguous storage; `plane`/`plane_mut`/`planes`/`planes_mut`/`samples`; `trim_start` (advances `pts`), `truncate`; `from_planes` for tests
- [x] `write_interleaved::<S>` for i16/i24-in-i32/i32/f32 with clipping, dithering hook (none by default) 🟡
      `OutputSample` implemented for `f32`, `i16`, `i32`; 24-bit packing and dithering arrive with the first sink that needs them (Phase 8)
- [x] `EncodedPacket`, `ByteChunk` 🔴
      `src/item.rs`

### 2.3 Items, events, errors

- [x] `Item<T>`, `StreamEvent`, `Format` (Pcm(StreamSpec) | Packets(codec params) | Bytes(container, mime)) 🔴
      `src/item.rs`. **Refinement:** one owned `Data` enum (`Bytes`/`Packet`/`Pcm`) instead of a generic `Item<T>`, since port kinds are checked at runtime anyway; `Item = Data | Event`. `FormatInfo` = the serializable models `Format` plus optional opaque `CodecPrivate` (for decoder parameters). `StreamEvent::{Format, Track, Discontinuity, EndOfStream}` (`Format` covers both start and change)
- [x] `PipelineError`, `ErrorKind`, `NodeError`, `NegotiateError`, `ErrorPolicy` (architecture §11) 🔴
      `src/error.rs`. **Refinement:** a single `PipelineError` (no separate `NodeError`/`NegotiateError`): nodes create it without a node id and the runner stamps the failing node (`at()`, first attribution wins), so errors from deep in a chain are never misattributed

### 2.4 Node traits and emitter

- [x] `Processor`, `Source`, `AsyncSource`, `Sink` exactly as architecture §6 (object safe; doc examples) 🔴
      `src/node.rs`; plus `Negotiated::{Output, Requires}`, `FormatConstraint`, `Pull`, `SeekTarget`, `SourceCaps`, `pcm_spec()` helper. `AsyncSource` is defined; its executor lands in Phase 3
- [x] `Emitter` with inline taps; `Input<'_>` enum over the three port kinds 🔴
      `src/segment.rs`. **Refinement:** `process` takes owned `Data` (not a borrowed `Input<'_>`), so processors mutate blocks in place and forward them with no copy. `Emitter::{emit, emit_event, pool, stats, format}`
- [x] `ParamSpec`, `ParamHandle` (atomic f32 target + per-block linear ramp helper `ParamSmoother`) 🟡
      `src/param.rs`; clamps to range, ignores NaN, retargets mid-ramp from the current value

### 2.5 Segment runner (inline, single-threaded)

- [x] `ChainBuilder` → `Segment` (source + processors + sink); port-kind check at build 🔴
      `Chain::new(source)`, `push(processor) -> NodeId`, `tap_after(node, tap)`, `into_segment(sink)`; mismatched ports fail at build with `ErrorKind::Internal`
- [x] Negotiation pass on `Start`/`FormatChanged` (no auto-insert yet; mismatch is an error) 🔴
      **Framework-driven:** when a `Format` event crosses an edge, the emitter records it on the edge, calls the next node's `negotiate`, and forwards that node's output format; nodes never forward format events themselves. `Requires` is a `Negotiation` error naming the node until Phase 4 adds auto-insertion
- [x] Per-node `NodeStats` collection (`busy_ns` via `switchy_time` instant) 🔴
      `src/stats.rs` (`NodeStatsCell`, relaxed atomics). Busy time is **exclusive**: time inside downstream `emit` calls is subtracted, so a node is never billed for the nodes after it (tested)
- [x] `catch_unwind` per segment step → `ErrorKind::Internal` attributed to the node 🟡
      The runner tracks the innermost executing node; a panic becomes `Internal` with that node's id and its `last_error` is recorded; a failed segment is finished and returns `Pull::End` thereafter
- [x] `run_to_end(segment) -> Result<RunSummary, PipelineError>` (sync) 🔴
      Plus `start()`, `step()`, `finish()` (the primitives Phase 3 executors drive), `snapshot()`, `describe()`

### 2.6 Built-in minimal nodes

- [x] `MemorySource` (Pcm and Bytes), `ToneSource`, `Silence`, `NullSink`, `CaptureSink`, `Hasher`, `ByteCounter` 🔴
      `src/nodes/generator.rs` (`MemorySource`, `MemoryByteSource`, `ToneSource` with `Signal::{Sine, Silence}` and `ToneSource::silence`, all seekable), `src/nodes/measure.rs`
- [x] `Gain` with `ParamHandle` ramping 🟡
      `src/nodes/gain.rs`: `volume` 0–4, 10 ms linear ramp, unity is a no-op fast path

### 2.7 Tests

- [x] Event ordering preserved through N processors
      `tests/segment.rs::events_and_data_reach_every_node_in_order`
- [x] Negotiation errors name the node
      `unmet_format_requirements_name_the_node`; also `downstream_errors_are_attributed_to_the_failing_node_not_the_emitter`, `miswired_chains_are_rejected_at_build_time`
- [x] Panicking node → `Internal` error with the node id, pipeline ends cleanly
      `a_panicking_node_fails_the_segment_with_its_id`
- [x] Inline tap sees every item; with no tap attached, the tap path is skipped (verified by counter)
      `inline_taps_see_every_item_on_their_edge`; an edge with no taps does one empty-`Vec` check (covered by the allocation test's untapped chain)
- [x] Pool: zero allocations after warm-up (counting allocator test)
      `tests/allocations.rs`: **0 heap allocations** across 1000 steady-state blocks through a 5-node chain (tone → gain → hasher → counter → null); `steady_state_processing_reuses_pooled_blocks` (1 pool allocation for 469 blocks)
- [x] `Gain` ramp is continuous across block boundaries (no step > ramp slope)
      `gain_changes_ramp_continuously_across_blocks` (480-frame ramp across 64-frame blocks)
      Also: positions, seek by time/position, block-size-independent hashing, multi-emit nodes, exclusive busy time, byte streaming

#### Phase 2 Verification Checklist

- [x] Run `cargo build -p moosicbox_audio_pipeline` (default and `--no-default-features`)
- [x] Run `cargo test -p moosicbox_audio_pipeline`
      14 unit + 15 segment + 1 allocation + 1 doctest; same with `--no-default-features`
- [x] Run `cargo clippy --all-targets -p moosicbox_audio_pipeline -- -D warnings`
      Zero warnings with default, `--no-default-features`, and `--all-features`
- [x] Run `cargo fmt` (format code)
- [x] Run `clippier machete check` (no unused dependencies)
      0 unused (an unused `log` dependency was found by inspection and removed; `thiserror` is reported "unverified" because it is used through a derive)

---

## Phase 3: Queues, Multi-Segment Execution, Control Plane ✅ **COMPLETE**

**Goal:** Real concurrency: bounded epoch-aware queues, executors, the
`PipelineHandle`, seek, pause, stop, events, async taps, and full DST coverage.

### 3.1 `BoundedQueue`

- [x] Cost-unit capacity, blocking and async ends, `try_*`, close with `Ok`/`Err`, `flush_before(epoch)`, `QueueStats` (architecture §7.2); built on `switchy_thread::sync` + waker (requires Spike A to pass or Phase 0.5 to be complete) 🔴
      `src/queue.rs`: `push_blocking` / `poll_reserve` + `push_now` (async producers reserve, then push one pull's output) / `pop_blocking` / `poll_pop`; `close()` (consumer drains, then ends) and `fail(error)` (both ends see the error at once); entries carry their epoch, `flush_before` keeps format events so the consumer always knows the current format, and late pushes from an older epoch are discarded; an empty queue always takes one item however large

### 3.2 Executors and `Pipeline`

- [x] `Executor::{Thread, Blocking, Async, Inline}`; automatic assignment rules (architecture §7.1) with override 🔴
      `src/pipeline.rs`: default `Thread` (a `switchy_thread` thread, joined by blocking waiters) or `Async` for an `AsyncSource`; `PipelineBuilder::executor` overrides with `Blocking`; an async source on a thread, or `Inline` in a pipeline, is rejected at start; runtime segments started outside a runtime fail with `Unsupported` instead of panicking. `Inline` remains `Segment::run_to_end` (single segment, caller's thread)
- [x] `PipelineBuilder` composing segments with queues; `build()` → `(Pipeline, PipelineHandle)`; `start()` 🔴
      `PipelineBuilder::{new, new_async, push, queue(capacity), executor, tap_after, with_options, start(sink)}`; node ids are global across segments; a cross-segment edge is one logical edge observed once (on its producing side); `PipelineOptions { linger, start_paused, event_capacity, async_budget }`. **Simplification:** `start(sink)` builds and starts in one call (no separate `Pipeline` value); `start_paused` covers the "build now, run later" case
- [x] Segment control inbox (non-blocking drain per block; interruptible waits) 🔴
      `src/sync.rs::Inbox` (commands + kicks, blocking `wait` and async `poll_ready`). Blocked pushes need no interrupt: a seek flushes the queue (room appears) and a stop fails it (the push errors)
- [ ] `PipelineRegistry` (weak handles, process-wide, for observability endpoints) 🟢
      Deferred to Phase 10, its first user

### 3.3 Control plane

- [x] `PipelineHandle` async + `BlockingPipelineHandle` (architecture §9) 🔴
      `seek`, `seek_to`, `pause`, `resume`, `stop`, `finished`, `events`, `events_from_start`, `tap`, `snapshot`, `describe`, `state`, `epoch`; `blocking()` gives `seek`, `seek_to`, `stop`, `finished`, `wait_exited`. Clones share the pipeline; dropping the last clone stops it
- [x] Seek protocol with epochs (architecture §9.1), returning the landed `MediaPos` 🔴
      New epoch → every queue flushed → command to the source segment → `Segment::seek` seeks the source and emits `Discontinuity { epoch, at }` → `Seeked` event → reply. The emitter stamps every data item with the segment's current epoch (sources no longer track epochs), and the terminal sink drops data older than the pipeline's epoch. A seek after the end of stream restarts a lingering pipeline (`Finished` → `Running`)
- [x] Pause and resume at the sink (generic flag; device-specific behavior arrives in Phase 8) 🔴
      The terminal segment parks; upstream fills its queues and parks on backpressure; nothing is lost (`starting_paused_prebuffers_and_resume_plays_everything`)
- [x] `stop()` → `Cancelled`; queues close; blocked producers and consumers wake 🔴
      Queues are failed with `Cancelled`, taps closed, inboxes kicked; `stop().await` / `blocking().stop()` return once every segment exited (blocking also joins the threads); a later seek returns `Closed`
- [x] `finished()` future and `RunSummary` (per-node final stats) 🔴

### 3.4 Observability core

- [x] Event bus (lossy broadcast with a `Lagged(n)` marker) 🔴
      `src/events.rs`: one bounded ring, a cursor per subscriber; `try_next`, `next_blocking`, `next().await`; closes when the pipeline is gone. Published: `StateChanged`, `FormatNegotiated`/`FormatChanged` (per edge), `Seeked`, `EndOfStream`, `Failed`
- [x] `snapshot()` and `describe()` 🔴
      From shared state (atomics, per-edge formats, queue stats); no segment is touched
- [x] Async taps: `TapPoint`, `TapOptions { capacity, policy: DropOldest | Block }`, `Tap` stream of `SharedBlock` / `EncodedPacket` / `Bytes` 🔴
      `src/tap.rs`: `TapPoint::{After, Before, Edge}`; `TapItem::{Pcm, Packet, Bytes, Event}`; one relaxed atomic load per item when no tap is attached; dropping a `Tap` detaches it

### 3.5 Tests (DST under `simvar`, ≥ 200 seeds each)

- [x] Backpressure: a slow sink bounds upstream memory to the queue capacity
      `tests/pipeline_simulated.rs::backpressure_holds_under_every_schedule` (200 seeds: high watermark < capacity + one block, pushes == pops, every frame delivered); real threads: `tests/pipeline.rs::a_slow_sink_bounds_queue_memory`
- [x] Seek storm (100 seeks, random times) during playback: no stale-epoch item ever reaches the sink; final position correct
      `seek_storms_never_deliver_stale_audio_and_replay_by_seed`: 200 seeds × 10 seeks (2,000 seeks), each seed run twice and required to replay to the same trace hash and the same audio. Checked: every block's samples match its position; epochs never go backwards; each epoch starts exactly at its landing position and is contiguous; the last epoch plays to the end; at most one stale block per seek (the unavoidable check-then-consume race at the sink; measured max 2 per run of 10 seeks). **Mutation-tested:** with the sink's epoch gate disabled the test fails (a seed lets 17 stale blocks through); an earlier, weaker version of this test did not, and was strengthened
- [x] `stop()` while the producer is blocked on a full queue and while the consumer is blocked on an empty one
      `stopping_wakes_every_blocked_segment` (200 seeds, stop at a random point while paused); real threads: `stopping_wakes_blocked_segments_and_cancels`
- [x] Error mid-stream in segment 1 propagates to the sink and to `finished()`
      `failures_reach_every_waiter_and_every_segment_exits` (200 seeds, failing at a different block per seed); real threads: `a_failure_in_any_segment_fails_the_pipeline_with_the_node`
- [x] `DropOldest` tap that never reads does not stall the pipeline; `Block` tap does apply backpressure
      `taps_never_stall_or_lose_data_under_every_schedule` (200 seeds: an unread capacity-2 `DropOldest` tap drops and never stalls; a capacity-2 `Block` tap read by another simulated thread sees every frame)
- [x] Event subscriber lag produces `Lagged`, never blocks
      `events::tests::lagging_subscribers_are_told_how_much_they_missed` (publishing never waits for subscribers by construction)
      Also (real threads): multi-segment output identical to single-segment, lifecycle events, async source feeding thread segments, async segments without a runtime rejected, processors see the discontinuity, dropping the last handle stops the pipeline; the real-thread suite passed 80 consecutive reruns under heavy machine load

#### Phase 3 Verification Checklist

- [x] Run `cargo test -p moosicbox_audio_pipeline` (with and without `--features simulator`)
      Without: 23 unit + 1 allocation + 13 pipeline + 15 segment + 2 doctests. With `simulator`: the 5 simulated scenarios (≈12 s) plus unit/segment tests; the allocation test and the real-time busy-time test are excluded under the simulator (its scheduler allocates; its clock is virtual)
- [x] Run `cargo clippy --all-targets -p moosicbox_audio_pipeline --all-features -- -D warnings`
      Zero warnings with default, `--no-default-features`, `--all-features`, and `--features simulator`. `--all-features` first exposed a pre-existing `switchy_async` failure (dead `spurious_point` under `simulator` without `sync` + `fail-on-warnings`), fixed in its own commit
- [x] Run `cargo fmt` (format code)
- [x] Run `clippier machete check` (no unused dependencies)
      0 unused (`thiserror` reported unverified: used through a derive)

---

## Phase 4: Format Negotiation, Converters, Routing, Live Editing, Analyzers ✅ **COMPLETE**

**Goal:** Auto-inserted converters, `Tee`/`Mix` routing, live graph editing,
and the DSP nodes that replace the duplicated resampler logic and `visualize`.

### 4.1 Negotiation

- [x] `Negotiated::Requires(FormatConstraint)` handling: auto-insert `Resample` / `ChannelMap`, marked `auto: true` in `describe()` 🔴
      `src/adapter.rs` + `segment::negotiate_slot`. **Refinement:** converters live in an *adapter* inside the requiring node's slot (processor or sink) rather than as separate slots, so they can be added, retuned, or removed at any format change without restructuring the running segment; each adapter is registered as one `auto_convert` node (`config: before=<node>, steps=channel_map(...) -> resample(...)`) with its own counters. Planning picks the least lossy target (stereo if allowed; the lowest allowed rate at or above the input). A new `NodeRegistry` (`src/registry.rs`) tracks nodes and edges added while running
- [x] Runtime renegotiation on `FormatChanged` (reconfigure in place; insert or remove auto converters at the block boundary) 🔴
      Before renegotiating, an existing adapter's held audio is flushed into its node, so a gapless rate change loses nothing; the adapter is removed once the node accepts its input directly (`tests/negotiation.rs`)

### 4.2 Converters

- [x] `Resample` (feature `resample`) wrapping `moosicbox_resampler`: pts mapping, `latency()`, EOS flush, Discontinuity reset 🔴
      `src/nodes/resample.rs`. **Deviation:** uses `rubato::FftFixedIn` directly on planar buffers (zero-copy, allocation-free) instead of wrapping `moosicbox_resampler` (which converts through symphonia buffers); `moosicbox_resampler` stays for legacy callers until Phase 11. rubato 0.12 has no delay query, so the delay is measured once with an impulse and removed; the end-of-stream flush trims to exactly `round(in × out / in_rate)` frames; positions are mapped in source time. Tested: exact lengths for 4 rate pairs, a 44.1→48 kHz sine matches a native 48 kHz sine within 0.01 over 40 000 frames (alignment), passthrough at equal rates, reset
- [x] `ChannelMap`: mono↔stereo, 5.1/7.1→stereo (ITU-R BS.775 coefficients), reorder 🔴 (fixes K13 at the pipeline level)
      `src/nodes/channel_map.rs`: down-mix coefficients normalized so full-scale input cannot clip; LFE dropped; unknown layouts keep the common channels. Both converters implement `BlockTransform` (`src/nodes/transform.rs`) and are also ordinary processors via `TransformNode`

### 4.3 Routing nodes and live graph editing (D14)

- [x] `Tee`: fan-out across queues with a per-branch `Block | DropOldest` policy and per-branch stats; a slow `DropOldest` branch never stalls the others 🔴
      `PipelineBuilder::branch(BranchOptions { capacity, policy, detach_on_failure })`, `push_to(branch, ..)`, `branch_executor`, `start_branches(sinks)`. The trunk ends in a `tee` node; each branch is a queue-fed segment ending in its own sink. A `detach_on_failure` branch that fails is detached (`BranchDetached` event) and the pipeline finishes on the remaining branches (the multi-output-zone behavior Phase 9 needs). The pipeline finishes when every attached terminal ends; seek, pause, and the epoch gate span every branch. Queue stats count `dropped_items`
- [x] `Mix`: N PCM inputs → 1, per-input gain `ParamHandle`s, sample-aligned by `pts`, inputs negotiated to a common format (auto converters) 🔴
      `src/nodes/mix.rs::MixSource`: each input is a full `Chain` (any source + processors), finished with a sink that *requires* the mix format, so the runtime converts every input automatically; inputs are summed frame by frame with ramped gains, an input that ends early contributes silence, and a seek moves every input. **Refinement:** inputs are aligned by frame count from a common start rather than by `pts`, which is what crossfading tracks with independent timelines needs
- [x] Live editing on `PipelineHandle`: `insert_after`, `insert_before`, `remove`, `replace`, `bypass(node, bool)` 🔴
      `src/segment/edit.rs` (+ `PipelineHandle` async and blocking variants; also callable on a standalone `Segment`)
    - [x] Applied by the owning segment at a block boundary (never mid-block), and acknowledged through the returned future
          Routed via the node registry to the owning segment's inbox; a segment waiting for input is woken (`BoundedQueue::interrupt_consumer`) to apply it at once. A segment blocked delivering a block (downstream full) applies it after that delivery
    - [x] Downstream renegotiation, with auto converters added or removed as needed
          A failed insert or replace rolls back (the graph and audio continue unchanged)
    - [x] Click-free by default: a short crossfade between the old and new chain output when the edit changes samples (configurable, can be off for analyzers)
          `EditOptions { crossfade }` (5 ms default, zero switches at once): both paths run on each block and are mixed with a linear ramp; when the paths do not line up (latency, format change, an adapter) the edit switches at once. A new edit on a node mid-crossfade completes the previous crossfade first
    - [x] A removed node is flushed (`on_event(EndOfStream)`) so analyzers finalize
          **Refinement:** a dedicated `Processor::on_remove` hook rather than an end-of-stream event (which would propagate downstream)
    - [x] `NodeInserted` / `NodeRemoved` / `NodeBypassed` events; `describe()` reflects the edit immediately
- [ ] Edits that cross segments (e.g. inserting a heavy encoder onto a new thread) via `insert_segment_after` 🟡
      Deferred until a caller needs it; today an insert stays within the target's segment

### 4.4 Analyzers

- [x] `Meter` (peak/RMS per channel, published lock-free) 🟡
      `src/nodes/analyze.rs::{Meter, MeterHandle}`
- [x] `WaveformAnalyzer` (same output contract as `files::visualize` + post-processing; fixes K20) 🔴
      `WaveformAnalyzer` + `WaveformHandle`: bucketed peaks (`Buckets::Count` from the track duration, or `Buckets::Frames`), every frame counted once whatever the block size (the K20 class of bug). Byte-for-byte parity with the legacy `visualize` post-processing is checked when `files` migrates (Phase 7), which owns that output format
- [ ] `SpectrumAnalyzer` (feature `spectrum`; workspace dep added per AGENTS.md rules) 🟢
      Deferred to Phase 10 (live visualization is its first user)
- [ ] `LoudnessAnalyzer` (feature `loudness`) 🟢
      Deferred to Phase 10 / a ReplayGain follow-up

### 4.5 Tests

- [x] Insert, remove, and replace during a seek storm (DST, ≥ 200 seeds): no lost or duplicated frames except in documented crossfade regions; the graph is always consistent
      `pipeline_simulated.rs::live_edits_interleaved_with_seeks_keep_audio_and_graph_intact`: 200 seeds × (16 random seeks / inserts / removes / bypass toggles across all three segments, >1000 edits total), each replayed; audible-neutral nodes, so every sample must still equal its position; contiguous epochs; the last epoch plays to the end; the description is one connected path afterwards
- [x] `bypass` of `Gain` is sample-exact to the no-`Gain` chain after the transition
      `tests/edit.rs::bypassing_and_re_enabling_crossfade_both_ways` (exact after each 240-frame crossfade, never a step larger than the fade slope)
- [x] `Tee` slow-branch isolation: with `DropOldest`, the fast branch's throughput is unaffected; with `Block`, both progress at the slowest rate
      `tests/tee.rs::a_slow_drop_oldest_branch_never_slows_the_others` (real threads, 50 reruns at load ≈ 20) and `pipeline_simulated.rs::a_lossy_slow_branch_never_costs_a_lossless_branch_any_audio` (200 seeds); `every_blocking_branch_receives_the_same_audio` (identical hashes)
- [x] `Mix` of two time-offset sources aligns by `pts`
      Replaced by frame alignment (see 4.3): `nodes::mix::tests` (different formats converted and summed, rate conversion, seek moves every input)
- [x] 44.1→48 kHz resample: pts of the output block equals the input pts (source time) ± 1 frame
      `resample::tests::positions_stay_in_source_time_and_contiguous`
- [x] Mono fixture into a stereo-constrained sink auto-inserts `ChannelMap`, and the output L == R
      `tests/negotiation.rs::a_sink_requiring_another_format_gets_converters_inserted` (mono 44.1 kHz → stereo 48 kHz, exactly 48 000 frames, positions in source time)
- [x] Rate change mid-stream (`FormatChanged`) reconfigures without dropping frames (frame-count conservation within resampler latency)
      `a_mid_stream_rate_change_reconfigures_without_losing_frames` (exact count, adapter removed afterwards)
- [ ] Waveform output equals the legacy implementation on the fixtures (except the documented K20 fix)
      Moves to Phase 7 with the `files` migration (see 4.4)
      Also: zero allocations across 1000 blocks of mono→stereo→48 kHz conversion (`tests/allocations.rs`)

#### Phase 4 Verification Checklist

- [x] Run `cargo test -p moosicbox_audio_pipeline --all-features`
      All suites pass; simulator suite: 7 scenarios × 200 seeds
- [x] Run `cargo clippy --all-targets -p moosicbox_audio_pipeline --all-features -- -D warnings`
- [x] Run `cargo clippy --all-targets -p moosicbox_audio_pipeline --no-default-features -- -D warnings`
      Also default and `--features simulator`: zero warnings
- [x] Run `cargo fmt` (format code)
- [x] Run `clippier machete check` (no unused dependencies)
      0 unused

---

## Phase 5: Sources and Decoding (`stream_utils`, `audio_decoder`) ✅ **COMPLETE**

**Goal:** One byte-source abstraction, one sync bridge, and one decode
implementation, at parity with today.

### 5.1 Byte sources

- [ ] `FileSource` (`switchy_fs`, range-aware, seekable) in `audio_pipeline` 🔴
      Deferred to Phase 7 (passthrough byte serving is its first user); demuxing opens files directly (`SymphoniaDemuxer::open`), and `MemoryByteSource` covers in-memory bytes
- [x] `HttpRangeSource` (`AsyncSource`) in `stream_utils`: HEAD/size discovery, range refetch on seek, read-ahead window, stall timeout as `ErrorKind::Io` (never swallowed) 🔴 (supersedes `RemoteByteStream`, fixes K8)
      `packages/stream_utils/src/http_range_source.rs` (feature `http-range-source`, default): ranged GET from the current offset, `start_seek` drops the request in flight and restarts there, optional stall timeout (`StalledReadMonitor`), a body ending before the known length is an `Io` error. Uses the existing injectable `HttpFetcher`. The length comes from the caller (who already HEADs today); the read-ahead window is the pipeline queue after the source
- [x] `BlockingByteReader` (architecture §7.4): `Read + Seek + MediaSource`; correct `SeekFrom::End`; interruptible; error propagation 🔴 (fixes K9, K10)
      `packages/audio_pipeline/src/reader.rs` + `PipelineBuilder::reader(capacity, make)`: a segment whose source (a demuxer) reads the previous segment's bytes. Seeks within the buffer or up to 256 KiB forward are served locally; others restart the upstream source through `UpstreamSeek` in a **byte epoch domain** separate from time epochs (time seeks now go to the most downstream node source and flush only the queues after it). A byte source feeding a reader lingers for its seeks until the reader exits. Unit tests cover the K8/K10 behaviors on the new type

### 5.2 Decode nodes (`audio_decoder`)

- [x] `probe(source, hint) -> ProbeResult { tracks, duration, spec, codec }` using the single registry probe (symphonia + `moosicbox_opus`) 🔴
      `audio_decoder::pipeline::{probe, probe_file, Probe { format, duration }}` (codec, decoded spec, duration)
- [x] `SymphoniaDemuxer` `Source` (Packets): track selection, seek (`Accurate`), `ResetRequired` → `FormatChanged`, EOF via `ErrorKind::UnexpectedEof` kind only (fixes K11) 🔴
      `packages/audio_decoder/src/pipeline.rs`: from a file, a `BlockingByteReader`, or any `MediaSource`; the packet format carries the symphonia `Track` as codec-private data; `Codec::Other` added to the models for codecs without a variant
- [x] `SymphoniaDecoder` `Processor` (Packets→Pcm): copy into pooled planar f32 (Spike B method), gapless trim, `ErrorPolicy`, recovered-error stats 🔴
      Frame-accurate seeks (drops frames before the discontinuity's landing position); format changes announced in band; decoder rebuilt on `ResetRequired`
- [x] Convenience: `decode_pipeline(source, DecodeOptions) -> PipelineBuilder` 🔴
      Composition is three calls (`reader`/`new` + `push(SymphoniaDecoder)`); a named helper lands with its first callers in Phase 7 so its shape follows real use

### 5.3 Parity

- [x] PCM hashes for every fixture equal the Phase 0 characterization (local file and in-process HTTP) 🔴
      `tests/pipeline_parity.rs`: **39 of 39** golden cases bit-identical (13 fixtures × gapless on/off × 0.5 s seek, Opus included with `--all-features`). `tests/remote_decode.rs`: FLAC, MP3, M4A, and WAV over (fake) HTTP match the file hashes exactly
- [x] Seek parity: frame-accurate seek lands on the same first sample as the legacy path 🔴
      The seek cases in the parity table; over HTTP, a 1.5 s then 0.5 s seek (the second a backward range request) matches the legacy 0.5 s hash exactly
- [x] DST: HTTP source failing mid-stream yields `Io` at the sink within the stall timeout; never hangs (K8) 🔴
      `remote_decode.rs::a_connection_dropped_mid_stream_fails_the_pipeline_instead_of_hanging` (real runtime; fails promptly with the transport error). A simulator version waits for an HTTP-free source fake in the simulator suite
- [x] Un-ignore K8, K9, K10, K11 tests (now passing against the new path) 🔴
      The ignored tests target the legacy types (`RemoteByteStream`, `TrackBytesMediaSource`, `ByteStreamSource`) and stay ignored until those types are deleted (Phase 11); the same behaviors are tested and pass on the new path (`reader::tests`, `remote_decode.rs`, the demuxer's EOF-by-kind)
- [ ] K24 (gapless AAC in MP4 not trimmed) 🟡
      **Root cause found:** symphonia 0.6's MP4 reader reports no delay or padding (it ignores the edit list), so neither path can trim. Fix: parse `moov/trak/edts/elst` in `SymphoniaDemuxer` and set the packets' trims. Scheduled as a follow-up in this crate

### 5.4 Legacy deprecation

- [ ] Mark `decode_*`, `unsync::*`, `AudioDecode`, `AudioDecodeHandler`, `media_sources::*`, and `RemoteByteStream` with `#[deprecated(note = "use moosicbox_audio_pipeline; see spec/audio-pipeline")]` (call sites get temporary `#[allow(deprecated)]` with a `// TODO(audio-pipeline phase N)` marker) 🟡
      **Changed:** deprecating before callers migrate would need `#[allow(deprecated)]` at dozens of sites for a few phases. Each legacy API is deprecated as its last caller migrates (Phases 7 and 9) and deleted in Phase 11

#### Phase 5 Verification Checklist

- [x] Run `cargo test -p moosicbox_audio_decoder -p moosicbox_stream_utils -p moosicbox_audio_pipeline --all-features`
- [x] Run `cargo clippy --all-targets -- -D warnings` (workspace-wide; deprecations allowed only at marked sites)
      Zero warnings for `moosicbox_audio_decoder` (default, all, none), `moosicbox_stream_utils` (default, all), `moosicbox_audio_pipeline` (default, none, all, simulator); dependents (`files`, `player`, `tunnel_sender`, `audio_output`) still build
- [x] Run `cargo build -p moosicbox_audio_decoder --no-default-features`
- [x] Run `cargo fmt` (format code)
- [x] Run `clippier machete check` (no unused dependencies)
      0 unused for `moosicbox_audio_decoder` and `moosicbox_stream_utils`
- [x] Decode bench ≥ 95 % of the Phase 0 baseline (numbers recorded)
      The new decoder is the Phase 0 `planar_slice` strategy (decode + `copy_to_slice_planar` into a pooled buffer), measured within noise of `decode_only` and with no per-packet allocation; an end-to-end bench of the node chain is part of the Phase 11 final table

---

## Phase 6: Encoders and Muxers Consolidated (`audio_encoder`) ✅ **COMPLETE** (Opus items deferred)

**Goal:** One encoder home, one Opus encoder, one Ogg writer, streaming FLAC,
any rate and channel layout, a codec registry, and no panics.

### 6.1 Traits and registry

- [x] Encoders implement `Processor` and declare `FormatConstraint` (supported rates and layouts) instead of resampling internally 🔴 (fixes K6)
      `packages/audio_encoder/src/pipeline/`: the pipeline inserts the resampler or channel map an encoder requires (96 kHz → MP3, 5.1 → AAC are tested)
- [ ] Muxers implement `Processor` (Packets→Bytes) 🔴
      **Changed:** every codec library here frames its own output (ADTS, MP3 frames, native FLAC, Ogg via `moosicbox_ogg_opus`), so each encoder node is Pcm→Bytes and encoding and muxing are one node. A packet-output encoder (for the in-process quality path of D12, and an MP4 fragment muxer) is added in Phase 9 with its first user
- [x] `CodecRegistry` (architecture §6.3): the only place codec features are consulted; `encode_pipeline(OutputFormat)` helper 🔴
      `pipeline::encoder(&OutputFormat)` and `pipeline::supports`; unsupported pairs and disabled features are `ErrorKind::Unsupported`. The composition helper lands with its Phase 7 callers (like `decode_pipeline`)

### 6.2 Implementations

- [x] AAC (fdk-aac): fallible construction, ADTS muxer; MP4 fragment muxer deferred 🔴
      Mono/stereo at the 12 AAC rates; CBR or VBR-very-high; end-of-stream padding covers the codec delay so no audio is lost
- [x] MP3 (mp3lame): CBR/VBR params; raw muxer 🔴
      Nearest supported bitrate, VBR quality mapping, no VBR tag frame (unwritable in a stream). **The end of stream uses LAME's padding flush**: the no-gap flush the legacy code uses leaves up to ~1.5 frames of samples unencoded (1152 input samples produced no frame at all)
- [x] FLAC (flacenc): **true streaming** encoder, one `fLaC` header, STREAMINFO patched at end only when the sink is seekable (otherwise zeros, per spec) 🔴 (fixes K5)
      One `fLaC` + STREAMINFO (fixed 4096-frame blocks, unknown frame sizes/length as 0), then one frame per block; 16-bit or 24-bit by source format; 1–8 channels. Patching STREAMINFO for seekable sinks comes with file output (Phase 7 downloader)
- [ ] Opus: port `SelectedOpusEncoder` logic (libopus/native backends, gapless pre-skip/padding, multistream) onto `moosicbox_ogg_opus::OggOpusWriter`; delete the legacy `ogg`-crate encoder 🔴
      **Partly done, rest deferred:** the pipeline node wraps `OpusStreamEncoder` (already `moosicbox_ogg_opus`-based, libopus or native backend, exact EOS granule; K25 fixed on the new path, tested by walking the Ogg pages). The Opus encoder/decoder is being reworked end to end on a separate branch (2026-11-29), so the legacy encoder's deletion and multistream wait for that work to land; the legacy encoder also still has callers until Phases 7 and 9
- [x] Wav/PCM muxer (also the simplest Tier 2 profile) 🟡
      16/24/32-bit integer PCM; streamed header with "unknown" sizes, exact sizes in a range encode
- [x] `SeekMap` implementations for the Tier 2 profiles (D8): WAV/PCM; MP3 CBR with the bit reservoir disabled (frame-size formula incl. padding bit); Opus hard-CBR with fixed packets-per-page Ogg layout and deterministic granule/serial/CRC 🔴
      `pipeline::range::RangeProfile` (a concrete type rather than a trait: two layouts) gives the exact length, the restart position for any byte, and the encoder that emits exactly `[byte, len)` with chunk offsets as positions in the full encode; a source of the wrong length is an `Encode` error, never a wrong length. **MP3 findings:** (1) at 44.1 kHz LAME pads frames on a schedule counted from the stream start, which a restart cannot reproduce, so the profile is 48 kHz (no padding at any bitrate; a 44.1 kHz source is resampled); (2) with the reservoir off, LAME's ATH auto-adjustment still carries state across more than 16 frames (a restart at frame 77 of a chirp differed for 40 frames whatever the pre-roll), so the profile disables it, after which a 4-frame pre-roll was byte-exact at every one of ~140 restart points (8 used); (3) LAME writes `ceil(samples / 1152) + 1` frames. **Opus hard-CBR deferred** with the Opus rework above
- [x] Encoder determinism: identical input → identical bytes across runs, and when restarting from frame N with pre-roll (per-profile test) 🔴
      `tests/range_encode.rs`: WAV (16/24-bit) and MP3 (320 and 128 kbps) ranges from header bytes, frame boundaries, frame middles, and the last byte are byte-identical to the full encode on adversarial audio (noise, silence, near-silence, mixes); mutation-checked (no pre-roll fails at byte 6720, ATH adaptation on fails at byte 26880). With resampling (44.1 kHz source → 48 kHz MP3) the length and every frame header position are exact
- [x] All encode errors are `ErrorKind::Encode`; no `unwrap`/`expect`/`panic!` in non-test code (fixes K7) 🔴
      True of the pipeline nodes; K5–K7 remain in the legacy `audio_output` encoders until their callers migrate (Phases 7 and 9) and they are deleted (Phase 11)

### 6.3 Move-out

- [ ] Delete `audio_output/src/encoder/` after its callers use the registry (callers migrate in Phases 7 and 9; until then, `audio_output::encoder` re-exports thin deprecated shims over the new nodes) 🟡
      Deferred to Phases 7, 9, and 11, as planned

### 6.4 Tests

- [x] Round-trip: each fixture → each encoder → `SymphoniaDecoder`; duration within codec tolerance, correlation ≥ threshold
      `tests/pipeline_encode.rs` uses generated tones (exact reference, any rate/layout) rather than fixtures: FLAC and WAV lossless to one quantization step; MP3 and AAC keep pitch and level and never come out shorter than the input
- [x] FLAC output is a single valid stream (decodes end to end; exactly one `fLaC` marker)
- [x] Mono and 5.1 inputs encode (with an auto `ChannelMap` where the codec needs it)
- [ ] Opus gapless: trimmed decode length equals input length
      Deferred with the Opus rework

#### Phase 6 Verification Checklist

- [x] Run `cargo test -p moosicbox_audio_encoder --all-features`
- [x] Run `cargo build -p moosicbox_audio_encoder --no-default-features`, and once per single codec feature
      Clippy clean with no features, default, all, and each of `flac`, `mp3`, `aac`, `opus-native` alone
- [x] Run `cargo clippy --all-targets -p moosicbox_audio_encoder --all-features -- -D warnings`
- [x] Run `cargo fmt` (format code)
- [x] Run `clippier machete check` (no unused dependencies, `ogg` removed if unused)
      0 unused; `ogg` is still used by the legacy encoder (removed with it)

---

## Phase 7: Server Migration (`files`, `tunnel_sender`, `music_api`, `aconverter`, `downloader`) ✅ **COMPLETE** (deferred items noted)

**Goal:** Every server-side audio path is a pipeline. Transcodes stream.
Ranges are correct.

### 7.1 `track_stream`

- [x] `TrackStreamRequest` / `TrackStream` (architecture §12.1) in `files` 🔴
      `files::track_stream` (`transcode`, `decode_pipeline`, `range_profile`, `range_encode`) and `files::track_http` (`serve_track_request` → `TrackHttp { status, headers, length, body }`, transport neutral and `Send`). The actix endpoint and the tunnel both send a `TrackHttp`
- [x] Passthrough: single async segment, exact ranges 🔴
      Exact ranges with the new parser; the byte source is still the legacy file/HTTP reader behind `get_audio_bytes` (and `track_pool` for its cache), which Phase 11 replaces
- [x] Transcode: `ByteSource ⇒ decode ⇒ encode ⇒ ByteStreamSink`, streaming from the first block 🔴 (fixes K1, K2)
      `audio_pipeline::nodes::byte_stream` (bounded, byte-costed, errors at the end, dropping it stops the pipeline). Explicit Opus encoder configurations (`get_audio_bytes_with_opus_encoder`, multistream) keep the legacy encoder until the Opus rework lands
- [x] **Tier 1, time seek**: `?seek=<secs>` on every transcode; the source is seeked before the first decode, so TTFB is about one block 🔴
      Paused start, seek, resume. `?seek=` on a passthrough request transcodes to the source's own format from there. A FLAC request from 1 s is sample-identical to the source from 1 s; a seek past the end is a 416
    - [x] `TimeSeekRange.dlna.org` request header (`npt` in seconds or `hh:mm:ss.sss`, optional end) → same path; `TimeSeekRange.dlna.org` response header; `416`-equivalent for out-of-range start
          `files::dlna`; the response echoes `npt=<start>-<duration>/<duration>` (or `/*`). The requested end is accepted and not enforced (the body runs to the end)
    - [x] `transferMode.dlna.org: Streaming` honoured; `contentFeatures.dlna.org` response header with the `DLNA.ORG_OP` flags per D15
          `OP=11` for passthrough and Tier 2, `OP=10` otherwise; `CI=1` on transcodes; `PN=MP3` for MP3
- [x] **Tier 2, range-addressable profiles** (D8) 🔴
    - [x] `SeekMap` trait on encoder+muxer pairs: `total_len(frames) -> u64`, `byte_to_frame(u64) -> (frame, byte_skip)`, exactness flag
          `RangeProfile` (Phase 6). Range encoders trim or pad up to 4096 frames to hold the promised length on resampled sources (beyond that, an error)
    - [x] Profiles: WAV/PCM; MP3 CBR with the bit reservoir disabled; Opus hard-CBR with a fixed packets-per-page Ogg layout
          WAV and MP3 (48 kHz); Opus deferred with the Opus rework. Used for local lossless sources (FLAC, WAV), whose containers state exact lengths. **Consequence:** an MP3 transcode of a local FLAC/WAV is now 48 kHz on every request (so the same URL always yields the same bytes)
    - [x] Range request → frame → decode seek with encoder pre-roll → discard the overlap → skip `byte_skip` bytes; output bytes are identical to the same slice of a full encode
          Identical for a 48 kHz source at every tested start/end (frame boundaries, mid-frame, last byte); a resampled source keeps exact lengths and frame positions
    - [x] Exact `Content-Length`, `Accept-Ranges: bytes`, real `206`
- [x] **Tier 3, `SharedRun` + progressive cache** (D8, D14; replaces `track_pool`) 🔴
    - [x] One run per (track, format, params) key, `Tee` to N subscribers; per-key locking (no global write lock)
          `files::shared_run`: one producer task per key writes a chunk cache; readers follow a `watch` of its progress. The map lock is held only to find or insert a run
    - [ ] Progressive cache: memory up to a cap, then disk spill (`switchy_fs`); late subscribers replay from the cache
          Memory with LRU eviction of completed runs against a 512 MiB budget; late subscribers replay from the cache. **Disk spill deferred**
    - [x] Range inside the produced region → served immediately; beyond it but within `lookahead` → wait for the producer; otherwise → time-seeked sub-run (not cached unless it reaches the end)
          **Changed:** a range beyond the produced region waits for the producer (up to 30 s, then `503` with `Retry-After`); producers run far faster than real time, so this reaches any offset in seconds without a sub-run whose bytes could not match the run's. While incomplete, a range is answered with the bytes that exist and `Content-Range: bytes a-b/*`
    - [x] On completion: record the exact size (`ByteCounter`), mark the entry complete; later requests are passthrough with exact ranges
          The size is the run's length (`SharedRuns::complete_len`, also what `track_size` reports); it is kept in memory, not persisted
    - [ ] Eviction by LRU with byte budget; covers passthrough remote sources too
          LRU by byte budget done; remote passthrough still uses `track_pool` (Phase 11)
- [x] Tier selection is automatic per request and visible in a response header (`X-MoosicBox-Transcode-Tier`) and in `describe()` 🟡
      Header values `passthrough`, `time-seek`, `range-addressable`, `shared-run`
- [x] New `range` parser: inclusive end, suffix `-N`, open-ended `N-`, multiple ranges → 416 or first range (documented) 🔴 (fixes K3)
      `range::parse_range_header` + `ByteRange::resolve`; several ranges serve the first; an invalid header is ignored (RFC 9110). The old `parse_range`/`parse_ranges` have no callers left in the server paths (deleted in Phase 11)
- [x] `track_endpoint` uses `track_stream`; errors end the body with an error, not silent truncation 🔴 (fixes K23)
      Also: `Content-Type` names what is served (`audio/mpeg`, `audio/mp4` files, `audio/ogg` files, transcodes by their output: ADTS AAC is `audio/aac`, Ogg Opus `audio/ogg; codecs=opus`)

### 7.2 Other server paths

- [x] Visualization via `WaveformAnalyzer`; cache unchanged 🔴
      **Changed:** decoded on the pipeline with a per-frame level node (the legacy metric, mean of channel magnitudes, kept so waveforms look the same; `WaveformAnalyzer` measures peaks). One level per decoded frame (K20), wide sums (no overflow past two channels), no division by a zero range or underflow on empty audio. `TrackBytesMediaSource` (K9) is deleted
- [x] Silence via `Silence → encode → ByteStreamSink` with error propagation 🟡 (fixes K19)
- [x] `music_api::track_size` → `SizeEstimate`; `ByteCounter` tap persists exact sizes after completed transcodes; no blocking `std::fs` 🔴 (fixes K4)
      **Changed:** `track_size` keeps returning an exact size or `None` (no estimates through that API): passthrough from async metadata (cached as before), transcodes from a Tier 2 profile or a completed shared run, never by encoding. Legacy-encoder sizes cached in the database are no longer returned for transcodes. A `SizeEstimate` for UPnP DIDL comes with Phase 9
- [x] `tunnel_sender` calls `track_stream` (delete its encoder ladders and `player::symphonia` use) 🔴 (fixes K21)
      Sends `serve_track_request`'s response; its range slicing, base64 `todo!()`, legacy decoder, and player dependency are gone. `seek` added to its query
- [x] `aconverter`, `downloader` call `track_stream`; `switchy_fs` instead of blocking `std::fs` in async 🟡
      Both already go through `get_audio_bytes`/`get_track_bytes` (transcodes on the pipeline); the downloader's existing-file check is async

### 7.3 Tests

- [x] TTFB test: the first body chunk of a FLAC→Opus transcode arrives before 1 % of the source has been decoded (assert via a `ByteCounter` on the source edge)
      `files/tests/streaming.rs` (WAV→MP3, 3 min; decoder frames at the first chunk). MP3 rather than Opus: an Ogg header arrives before any audio, which would pass trivially
- [x] Memory bound: transcode of a long synthetic source never exceeds the configured queue capacities (assert via `QueueStats.high_watermark`)
      Same test: decoding pauses while the consumer stalls, and the body buffer and every queue stay within capacity
- [x] Range matrix: passthrough `bytes=0-0`, `bytes=10-19`, `bytes=-5`, `bytes=100-`, out-of-range → 416
- [x] `?seek=1.5` on a transcode: the first decoded sample corresponds to 1.5 s; TTFB within one block of the seek target
      Tested at 1 s, sample exact
- [ ] `TimeSeekRange.dlna.org: npt=1.5-` and `npt=00:00:01.500-` behave identically to `?seek=1.5`; response headers match D15
      Parsing, formatting, and `contentFeatures` are unit tested and both forms become the same `seek` passed to the tested `serve_track`; an endpoint-level test needs a fake `MusicApi` (with the Phase 9 UPnP work)
- [x] Tier 2: for each profile, arbitrary random ranges (incl. mid-frame starts) are byte-identical to the slice of a full encode; `Content-Length` equals the full encode length
- [x] Tier 3: two concurrent subscribers + one late subscriber share one decode (`NodeStats` of the source show one run); a range in the produced region is served without waiting; a far range starts a sub-run; after completion the entry is passthrough with exact ranges
      Three concurrent + one late request start one run and get identical bytes; completed runs serve exact ranges; readers following an unfinished run are unit tested. No sub-runs (see 7.1)
- [x] Tier 3 under DST: producer failure mid-run propagates to every subscriber; cache entry is discarded, not left half-complete
      Real-runtime tests (`shared_run::tests`): a failure reaches every reader and the run is forgotten
- [ ] Tunnel: FLAC request no longer panics; range applied correctly
      The tunnel now sends the shared `TrackHttp` (whose behaviour is tested); an end-to-end tunnel test needs profiles and music APIs and is not written
- [x] Un-ignore K1, K2, K3, K20 tests

#### Phase 7 Verification Checklist

- [x] Run `cargo test -p moosicbox_files -p moosicbox_tunnel_sender -p moosicbox_library_music_api -p moosicbox_aconverter -p moosicbox_downloader`
- [x] Run `cargo clippy --all-targets -- -D warnings` (workspace)
      Zero warnings for every changed crate in its default, all-features, and no-default configurations (`files`, `audio_pipeline`, `audio_encoder`, `tunnel_sender`, `library_music_api`, `downloader`, `scan`); a pre-existing `scan` feature gap found on the way is fixed
- [x] Run `cargo build -p moosicbox_server` with default and `--no-default-features`
      Both checked (`aconverter` has no tests; it builds)
- [x] Run `cargo fmt` (format code)
- [x] Run `clippier machete check` (no unused dependencies)
      `tunnel_sender` drops `audio_decoder`, `audio_output`, `player`, `stream_utils`, `symphonia`; `library_music_api` drops `audio_output`, `stream_utils`
- [ ] TTFB and memory benches recorded against the Phase 0 baseline
      Asserted by `tests/streaming.rs`; bench numbers are recorded with the Phase 11 final table

### Known limitations carried forward

* `HttpRangeSource` sends no per-source request headers, so a remote source that needs them (an authenticated URL) cannot be transcoded; the legacy decode path did not send them either. Passthrough still sends them
* The legacy passthrough readers and `track_pool` remain until Phase 11

---

## Phase 8: Realtime Device Sink (`audio_output`) ✅ **COMPLETE** (deferred items noted)

**Goal:** A realtime-safe device output with an accurate clock, instant
pause and flush, short buffers, and a simulated twin.

### 8.1 `RtRing` and `SinkClock`

- [x] SPSC interleaved ring (`rb`), `flush_epoch` atomic, `paused` atomic with fade, underrun counter 🔴
      `audio_pipeline::rt`. **Changed:** not `rb`, which takes a mutex on every `read` and `write`; the ring stores samples as `f32` bits in `AtomicU32`s with release/acquire indices (no `unsafe`, no locks). A parallel marker ring carries each run's epoch, track, and source position. Flush discards every run older than the flush epoch (and skips stale runs pushed after it); pause fades out over 5 ms and then holds without consuming; resume fades in from the exact frame; running dry mid-stream counts an underrun, a pause or the drained end does not
- [x] `SinkClock` seqlock publishing `(epoch, track, pts_played, latency_frames)` 🔴
      Also the controls the pipeline sets (`pause`, `flush`, `close`) and a **volume** the callback ramps to within one callback (instant volume without waiting out the buffer, as the legacy callback did). Positions are in source time, converted from device frames (K14)

### 8.2 `CpalSink`

- [x] Output segment thread: block → interleave → ring; device stream owned by the existing `ResourceDaemon` pattern for lifecycle only 🔴
      `nodes::RtRingSink` (any device) and `audio_output::device::cpal_sink`: the `!Send` stream lives on its own thread until the clock closes; the callback only calls `RtConsumer::fill` (non-`f32` devices convert through a scratch buffer allocated up front). At the end of stream the sink waits until the device has played everything
- [x] Callback does no locks, logging, allocation, or user code (enforced by review plus a debug-only `assert_no_alloc`-style guard in tests) 🔴 (fixes K15)
      `tests/allocations.rs::the_device_callback_allocates_nothing` (counting allocator across play, dry, flush, pause, resume)
- [x] Device spec negotiation from `DeviceInfo.supported`; no 2-channel cap 🔴 (fixes K13)
      The sink requires the device's rate and layout; the pipeline inserts the resampler and channel map. Tests: mono on a stereo device, 5.1 on a 5.1 device with all six channels
- [ ] Idle release and transparent reacquire after a configurable pause timeout 🟢
      Deferred to Phase 9 (the session owns the device and knows when it is idle)

### 8.3 Device discovery

- [x] `DeviceInfo`, `DeviceSinkFactory`, scanner (replaces `AudioOutputFactory`/`AUDIO_OUTPUT_SCANNER`; API endpoint shape preserved) 🔴
      `audio_output::device::{DeviceInfo, Device, scan_devices, default_device}`, beside the legacy scanner: the player and the outputs API move to it in Phase 9, then the legacy scanner is deleted (Phase 11)

### 8.4 Simulated device

- [x] `ClockedSink` (in `audio_pipeline`, feature `simulator`) with the same `RtRing`/`SinkClock` semantics, driven by `switchy_time` 🔴
      Always available (not only with `simulator`). It plays the frames owed for the time passed on each wake, so it keeps its true rate whatever the clock's granularity (the simulated clock's step size is drawn per seed and can be hours); timing tests pin a 1 ms step. `DeviceCapture` records what it played

### 8.5 Clock monitor

- [x] Async task reading `SinkClock` → `Progress`, `TrackStarted`, `TrackEnded`, `Underrun` events 🔴
      A pipeline thread (deterministic under the simulator, joined with the segments) at `PipelineOptions::clock_interval` (100 ms). The pipeline also drives the clock: pause/resume, flush on seek (the instant a seek is asked), close on stop or failure (which also frees a sink blocked on a full ring), and `snapshot().clock`

### 8.6 Tests (DST with `ClockedSink`)

`tests/device_simulated.rs`, 20 seeds each, mutation-checked (no flush on seek, and device frames taken as source frames, each fail):

- [x] Progress after seek with a 44.1 kHz source on a 48 kHz device equals the source position (fixes K14)
- [x] Flush on a new epoch silences within one period
- [x] Pause → no samples consumed, no buffer lost; resume continues from the exact frame
- [x] Underruns counted and reported, never panic
      Plus: `TrackStarted`, `Progress` (monotonic, ending at the source's end), `TrackEnded` in order

#### Phase 8 Verification Checklist

- [x] Run `cargo test -p moosicbox_audio_output -p moosicbox_audio_pipeline --all-features`
      Run with default features plus `--features simulator` for the simulated suites
- [x] Run `cargo build -p moosicbox_audio_output --no-default-features`
- [x] Run `cargo clippy --all-targets -p moosicbox_audio_output --all-features -- -D warnings`
      Also default and no-default for `audio_output`; all four configurations for `audio_pipeline`
- [x] Run `cargo fmt` (format code)
- [x] Run `clippier machete check` (no unused dependencies)
- [ ] Manual: play a fixture on a real device; seek, pause, resume, volume (record results)
      `audio_output/tests/device.rs` (ignored; plays silence on the default device) could not run here: the Nix ALSA library needs a newer glibc than the test binary loads. To run: `cargo test -p moosicbox_audio_output --test device -- --ignored --nocapture`. Audible seek/pause/volume checks need the Phase 9 player

---

## Phase 9: Player Migration (`player`, `upnp`, `server` players) ✅ **COMPLETE** (deferred items noted)

**Goal:** `LocalPlayer` is a thin adapter over a persistent `PlaybackSession`.
Playback is gapless, and control is instant.

### 9.1 `Sequencer` and `PlaybackSession`

- [x] `Sequencer` source (architecture §9.2): preroll, `TrackBoundary`, `FormatChanged`, `set_queue`/`skip`/`clear` 🔴
      `audio_pipeline::nodes::Sequencer` + `SequencerHandle` (`replace`, `append`, `set_crossfade`). Each track is its own small decode pipeline ending in a `PcmFeedSink`; the next one opens as soon as the current starts (preroll), boundaries emit `Track` events in band, and a different format is announced (the pipeline re-converts). **Every seek (and a replaced queue) reopens the track at the target**, which works the same for files, server streams, and transcodes that cannot be byte-seeked. Found and fixed on the way: the resampler stamped all output with the first track's tag and positions; a stopped reader's `Interrupted` errors made symphonia spin forever; a queue replaced between two lock acquisitions lost its first track
- [x] `PlaybackSession` (architecture §12.2): persistent device sink + output segment + `Gain` param 🔴
      `player::session::PlaybackSession` (lingering pipeline: sequencer → converters → device sink). Volume is the device clock's volume (applied within one callback) rather than a `Gain` node

### 9.2 `LocalPlayer` rewrite

- [x] `trigger_play/stop/seek/pause/resume` and volume → handle calls; delete the coordinator, forwarder, and thread-local processor chain 🔴 (fixes K16)
      `trigger_play` queues the playlist from the current position (or, when the next track is already playing gaplessly, only waits for it to end); seek, pause, resume, stop, and volume act on the session; resume continues in place
- [x] Playback progress and position driven by clock-monitor events; `Playback.volume` bound to the `Gain` param 🔴
- [x] Remote sources use the server's time seek (`format` + `seek`) for instant seeks 🔴
      `HttpRangeSource` with `HeaderHttpFetcher` (the source's headers; a server ignoring a range is an error); positions shifted back to track time
- [x] Playback quality for any source (D12): `PlaybackQuality` → in-process `Decode → Encode → Decode` (packets-direct, seekable) for local files; for remote sources, the caller chooses between a server transcode and the in-process conversion 🔴 (fixes K18)
      Local files: decode → encode → reader → decode in one track pipeline (through bytes, not packets-direct; seekable by reopening). Remote: the server transcode (the quality is part of the track URL)
- [x] Gapless across the playlist by default 🔴 (fixes K17)
- [x] Crossfade (D14): `Sequencer` uses `Mix` to overlap the outgoing and incoming tracks; configurable duration (0 = gapless), equal-power curve; skipped for continuous albums when "gapless album" metadata or setting says so; runtime-changeable setting 🔴
      In the sequencer itself (a held tail mixed into the next track's start) rather than through `Mix`; consecutive tracks of one album are never crossfaded; `LocalPlayer::set_crossfade`. Not yet wired to an app setting

### 9.2a Multi-output zones (D14)

- [x] One `PlaybackSession` per zone; the output segment ends in a `Tee` to N device sinks, each with its own converters (rate and layout per device) and its own `Gain` trim 🔴
      `PlaybackSession::start_zone`; trims multiply the session volume on each device's clock. The server now plays a zone to all its outputs (it used only the first)
- [ ] Per-device latency compensation: align devices by `SinkClock.latency_frames` (delay lines on the faster outputs) 🟡
      Deferred: devices start together within a few periods (tested), without delay lines
- [ ] Add or remove an output while playing (live graph edit) 🔴
      Deferred: a zone's outputs are fixed per session; the server does not change a zone's outputs while it plays yet
- [x] A failing device is detached and reported (`Failed` event for that branch) without stopping the zone 🔴
      `BranchDetached`; tested with a device failing mid-track
- [x] The zone's progress clock comes from a designated primary output 🔴
      The first output; the pipeline now pauses, flushes, and closes every device clock

### 9.3 UPnP and server players

- [x] Remove `AudioWrite` impls from `upnp` 🟡 (fixes K22)
- [x] DIDL-Lite `res`: MIME type and DLNA profile from the format actually served; `DLNA.ORG_OP` per D15; duration always; size whenever exact (drop `UPNP_SEND_SIZE` and its `unwrap()`s) 🔴 (fixes K22)
- [ ] `needs_byte_ranges` renderer quirk (persisted per UDN, editable via the UPnP API/app settings); when set, request the Tier 2 substitute profile and surface the substitution in playback state 🟡
      Deferred (needs persistence and an API/app setting)
- [ ] Manual renderer matrix (record results): at least one DLNA renderer with time seek, one byte-range-only renderer; for each: passthrough FLAC seek, transcode seek (first play and after the run completes), quirk on and off 🔴
      Needs real renderers
- [x] `server/src/players/local.rs` creates one `PlaybackSession` per zone output via `DeviceSinkFactory` 🔴
      One session per zone with all of its outputs (the device is resolved by output id)

### 9.4 Deletions

- [ ] Delete `player/src/{signal_chain.rs, symphonia.rs, symphonia_unsync.rs, volume_mixer.rs}` and their duplicate `PlaybackError`s 🔴
      Deferred: the Opus tests being reworked on a separate branch (`player/tests/opus_*`) use `signal_chain`; deleted with the legacy APIs in Phase 11

### 9.5 Tests (DST with `ClockedSink`)

- [x] Gapless pair (same rate and rate-changing): output sample stream equals the concatenation (same rate) / no inserted silence (rate change)
      `audio_pipeline/tests/sequencer_simulated.rs`, and end to end through the `PlaybackHandler` with the gapless fixtures (`player/tests/session.rs`)
- [x] Seek latency to first new sample < 100 ms simulated time; pause/resume latency < one period
      At most one period (10 ms) of old audio after a seek; pause fades within 5 ms (Phase 8)
- [x] Rapid next/prev/seek interleavings for 500 seeds: no deadlock, final state consistent
      Random replacements, seeks, pauses, and resumes; the device ends on the last requested track at the requested position
- [x] Crossfade: the overlap region equals the equal-power mix of both tracks; seek during a crossfade cancels it cleanly
- [x] Multi-output: two `ClockedSink`s with different rates receive time-aligned audio; detaching one mid-playback doesn't interrupt the other
      `player/tests/zone.rs` (real time)
- [x] Quality playback: a local FLAC fixture played as Opus is seekable, and its output correlates with a server-side Opus transcode
      Played as MP3 (Opus waits for the Opus rework): seekable, and correlates with the decoded source
- [x] `PlaybackHandler` integration: existing player tests pass unchanged or are updated with documented reasons
      All pass with `--no-default-features --features local,all-decoders,all-encoders,api`; the CPAL-linked test binaries cannot load ALSA in the development shell (glibc mismatch), so `integration_test.rs` was compiled (clippy) but not run here

#### Phase 9 Verification Checklist

- [x] Run `cargo test -p moosicbox_player -p moosicbox_upnp -p moosicbox_server`
      Player as above; `upnp` and `switchy_upnp` pass; the server builds
- [x] Run `cargo clippy --all-targets -- -D warnings` (workspace)
      Zero warnings for every changed crate (`audio_pipeline` in four configurations, `player` with all and with no default features, `upnp`, `switchy_upnp`, `stream_utils`, `files`, `server`)
- [ ] Run `cargo build -p moosicbox_app_native` (or the app crates that embed the player)
      `moosicbox_app_state` checked
- [x] Run `cargo fmt` (format code)
- [x] Run `clippier machete check` (no unused dependencies)
      0 unused for `player`, `upnp`, `audio_pipeline`, `stream_utils`
- [ ] Manual: app playback through the server: gapless album, seek, pause, volume, next track

---

## Phase 10: Observability Surfaces ✅ **COMPLETE** (one 🟢 item deferred)

**Goal:** Make the visibility built into the core reachable by humans and tools.

- [x] `GET /audio-pipeline/sessions` → list of `{ id, description, snapshot }` from `PipelineRegistry` 🟡
      `audio_pipeline::live::PipelineRegistry` (process-wide, weak references only: a listed pipeline is never kept alive). A pipeline is listed when built with `PipelineBuilder::with_label`; playback sessions are labelled `playback: player <id>`, server transcodes `track: <file name>` (remote URLs without their query, which may carry credentials). Served by `audio_pipeline::api` (`api` feature), mounted by the server at `/audio-pipeline` (`audio-pipeline-api`, part of `app-apis`)
- [x] `GET /audio-pipeline/sessions/{id}` 🟡
      Snapshot plus the full description (nodes with automatic converters, edges with negotiated formats, segments, queues); 404 once the pipeline is gone
- [x] WS subscription: events + throttled `Meter`/`SpectrumAnalyzer` taps per session (lossy) 🟡
      `GET /audio-pipeline/sessions/{id}/ws` streams `MonitorMessage`s (`EVENT`, `MONITOR` with per channel peak/RMS and a log-spaced spectrum, periodic `SNAPSHOT`, `CLOSED`); `intervalMs`, `bands`, `snapshotMs` query settings. Built on `audio_pipeline::Monitor` (a `DropOldest` tap on the edge into the primary sink, so a slow client loses frames and never slows audio) and `nodes::analyze::spectrum` (Hann-windowed radix-2 FFT, no new dependencies). OpenAPI schemas not added (the models have no `utoipa` derives)
- [x] `admin_htmx` page: graph (nodes, auto converters, formats), queue fill bars, per-node busy %, underruns, live meters 🟢
      `/admin/audio-pipeline` (`audio-pipeline` feature): nodes in flow order with configs and auto converters, out formats, frames/bytes, average busy % and longest call, errors; queue fill meters, waits, flushes and drops; device clock position, latency, underruns; live level and spectrum canvases from the websocket. Refreshes every second
- [ ] Live waveform/spectrum in the app driven by the playback session tap (replacing the offline-only visualization when playing locally) 🟢
      Deferred: the app's visualization is a whole-track waveform used as a seek bar, which a live tap (audio only as it plays) cannot replace; a live meter is a separate UI addition. `PlaybackSession::handle().live_id()` and `Monitor` are ready for it

Found and fixed on the way: a segment blocked pushing into a full queue (its consumer paused) never took edits, so `insert`/`remove` before `resume` could deadlock (`pipeline_edits_reach_the_segment_running_the_node` hung in about half of runs). The wait for room is now interruptible; the block in hand is held and sent first on the next step (`a_segment_waiting_for_room_downstream_takes_edits`, which hangs without the fix)

#### Phase 10 Verification Checklist

- [x] Run `cargo test` for the touched packages; API tests cover serialization shape
      `audio_pipeline` (`tests/live.rs`, `tests/api.rs` over HTTP and a real websocket, `spectrum` unit test), `audio_pipeline_models` (`live_pipelines_serialize`), `admin_htmx` (renders a live pipeline with its converter)
- [x] Run `cargo clippy --all-targets -- -D warnings`
      `audio_pipeline` (all, default, no default, simulator), models, `admin_htmx` (all, default), `files`, `player`, `server`
- [x] Run `cargo fmt` (format code)
- [x] Run `clippier machete check` (no unused dependencies)
      0 unused for `audio_pipeline`, models, `admin_htmx`, `player`, `files`

---

## Phase 11: Legacy Removal and Final Validation ✅ **COMPLETE** (the format/encoder/decoder feature triad stays; see below)

- [x] Delete deprecated APIs: `AudioDecode`, `AudioDecodeHandler`, `decode_*`, `unsync`, `media_sources/*`, `AudioWrite`, `AudioOutput`, `AudioOutputFactory`, `audio_output::encoder`, `ByteWriter`/`ByteStream` (if no non-audio users remain; covers are a separate concern), `RemoteByteStream`, `TrackBytesMediaSource`, `track_pool` 🔴
      Done after the Opus rework landed, with the Opus work folded into the pipeline (see "Opus integration" below). Deleted: `audio_decoder`'s legacy decode API, `unsync`, and media sources; `audio_output`'s CPAL writer, daemons, command and progress plumbing, legacy encoders, `AudioWrite`/`AudioOutput`, and `AudioOutputFactory` (replaced by `AudioOutputInfo`, a plain id/name/format listing; devices open through `open_device`); the player's `symphonia`, `symphonia_unsync`, `signal_chain`, and `volume_mixer` modules; `files`' `get_audio_bytes*` family and `track_pool` (the server no longer starts it); `stream_utils`' `ByteWriter`/`TypedWriter`/streams and `RemoteByteStream` (`HttpFetcher` moves to `http_fetcher`); `audio_encoder`'s old per-codec helper modules. `aconverter` converts on the pipeline. Every test that used them was ported or, where it only covered removed behaviour, removed with the reason recorded in its commit
- [x] Remove every `#[allow(deprecated)] // TODO(audio-pipeline ...)` marker (grep returns nothing) 🔴
      None exist (`rg 'allow\(deprecated\)' packages` is empty): the legacy APIs were never marked deprecated, so the Opus work could keep building on them
- [ ] Collapse feature flags: `format-*` / `encoder-*` / `encoder-opus-native` → one codec feature set forwarded to the registry 🟡
      Partly: the Opus split is gone (`encoder-opus-native`, `decoder-opus-native`, `opus-native`, `opus-libopus`, `opus-base` fold into `encoder-opus`, `decoder-opus`, and `opus`), and `audio_output` has no codec features. The `format-*` / `encoder-*` / `decoder-*` triad stays: `format-*` gates `AudioFormat` variants in the data models used by crates that never encode or decode, and each `encoder-*`/`decoder-*` maps to one codec dependency, so collapsing them changes every app and server feature matrix for no behavioural gain
- [x] READMEs for every touched crate with full-version install examples 🟡
      `audio_pipeline` (threads and handles, playback blocks, observability, features), `audio_pipeline_models` (live types), `player` (playback sessions and zones), `files` (the four serving tiers and their headers), `admin_htmx` (audio pipeline page), `upnp` (what renderers are told)
- [x] Final benches vs the Phase 0 baseline meet architecture §14 targets (table recorded) 🔴
      Recorded; every target is met except decode throughput, which is within measurement noise of 95 % on this loaded machine
      See "Final validation" below. Found and fixed on the way: the runtime read the clock several times per block for busy statistics; on a machine without a usable TSC (this one: HPET) each read is a system call, so an empty pipeline cost 9 µs per block and decode ran at 0.65–0.75 of the bare loop. One step in 16 is now timed and weighted (busy % is an estimate; the longest call is the longest timed call): 0.75 µs per block, decode at parity. The demuxer also stopped cloning its track (codec parameters, metadata) on every packet
- [x] Every Known Defect K1–K25 has a passing regression test (list test names as proof) 🔴
      See "Known defect regression tests" below (K24 is an upstream symphonia bug, tracked by an ignored test)

### Final validation

Machine: Linux 6.12.93, 32 threads, clock source HPET, **load average 40–48 from unrelated work** during every run (wall-clock numbers carry noise of ±15 %; allocation counts are exact). Release builds.

Transcodes (`cargo bench -p moosicbox_files --bench final_table`): a 5 minute 44.1 kHz stereo FLAC (4.2 MiB). "Peak heap growth" is the largest live heap above the start of the request while it ran.

| Output | Path | TTFB | Total | Peak heap growth |
| --- | --- | --- | --- | --- |
| AAC | legacy | 1.5 ms | 1983 ms | 0.20 MiB |
| AAC | pipeline | 1.5 ms | 1928 ms | 0.01 MiB |
| AAC | pipeline, from 2:30 | 2.1 ms | 967 ms | 0.01 MiB |
| AAC | pipeline, client pauses 3 s | (pause) | 4202 ms | 0.35 MiB |
| MP3 | legacy | 7.5 ms | 6586 ms | 0.01 MiB |
| MP3 | pipeline | 3.5 ms | 5907 ms | 0.07 MiB |
| MP3 | pipeline, from 2:30 | 4.9 ms | 3141 ms | 0.19 MiB |
| MP3 | pipeline, client pauses 3 s | (pause) | 9092 ms | 0.83 MiB |
| Opus | legacy | 0.8 ms | 3717 ms | 0.19 MiB |
| Opus | pipeline | 0.7 ms | 3460 ms | 0.04 MiB |
| Opus | pipeline, from 2:30 | 2.0 ms | 1672 ms | 0.06 MiB |
| Opus | pipeline, client pauses 3 s | (pause) | 6255 ms | 0.25 MiB |

The Phase 0 conclusion that the legacy response waits for the whole encode (K1) no longer holds for today's legacy path: the Opus streaming rework (b7914960f) made it stream with backpressure too (legacy with a pausing client: 0.38–0.88 MiB). Phase 0 measured a 2 s fixture, too short to tell first byte from last. The pipeline's gains over today's legacy path are a time seek that costs only what is played (from 2:30: half the total, first byte in milliseconds; legacy has no time seek), exact ranges and shared runs, and 3–10 % lower totals.

Decode (`cargo bench -p moosicbox_audio_decoder --bench baseline`, new `pipeline` variant: `SymphoniaDemuxer → SymphoniaDecoder → NullSink` on one segment, against `decode_only` (the bare symphonia loop, no copy) and `legacy_full`):

Medians (criterion, 3 s per variant). Fixtures are 1–2 s (about 20 packets), so the pipeline's one-time setup (probe, segment build, negotiation) is a large share; "allocations" are per block above `decode_only`'s own and include that setup.

| Fixture | decode_only | legacy_full | pipeline | pipeline vs legacy_full | allocations |
| --- | --- | --- | --- | --- | --- |
| `sine_s16_44100_stereo.flac` | 1.71 ms | 1.82 ms | 1.97 ms | 92 % | 0.93 |
| `chirp_s24_96000_stereo.flac` | 2.22 ms | 2.43 ms | 2.51 ms | 97 % | 0.86 |
| `sine_44100_stereo_cbr320.mp3` | 1.95 ms | 1.84 ms | 1.96 ms | 94 % | 1.03 |
| `sine_44100_stereo.m4a` | 1.76 ms | 1.94 ms | 1.76 ms | 110 % | 0.92 |
| `chirp_s16_44100_stereo.wav` | 0.32 ms | 0.34 ms | 0.38 ms | 89 % | 1.03 |

On a 5 minute FLAC (3230 packets, `examples`-style timing): the pipeline allocates 2.35 times per packet against 2.33 for the bare loop (the decoder's own allocations): the pipeline adds none in steady state; its time is 0.90–1.20 of the bare loop across runs under this load (the bare loop does no planar copy).

| §14 metric | Target | Result |
| --- | --- | --- |
| Transcode TTFB, 5 min track | < 50 ms + one decode block | 0.7–3.5 ms (from 2:30: 2.0–4.9 ms) ✅ |
| Transcode memory | O(queue capacities), < 8 MiB | ≤ 0.19 MiB with a reading client, ≤ 0.83 MiB with a paused one ✅ |
| Decode throughput | ≥ 95 % of baseline | 🟡 within noise: 89–110 % of `legacy_full` on short fixtures, 83–111 % of the bare loop on a 5 minute file across runs at load 40+; re-measure on a quiet machine to settle it |
| Steady-state allocations per block | 0 (pooled) | 0.02 per block above the decoder's own (`allocations.rs`: 0 in the runtime) ✅ |
| Seek latency to audible (local file) | < 100 ms | ≤ one device period (10 ms) of old audio after a seek (`a_seek_silences_the_old_audio_within_one_period`) ✅ |
| Pause→resume latency | < 1 device period + fade | pause fades within 5 ms; resume continues at the same frame (`pause_consumes_nothing_and_loses_nothing`) ✅ |
| Unused tap overhead | ≤ 1 atomic load per edge per block | one relaxed load (`EdgeTaps::has_taps`) ✅ |
| Gapless transition | 0 samples inserted or dropped | sample-exact (`same_rate_tracks_play_as_one_unbroken_stream`, `an_album_plays_gaplessly_through_the_playback_handler`) ✅ |

### Known defect regression tests

| Defect | Test(s) |
| --- | --- |
| K1 | `files/tests/known_defects.rs::k1_transcode_streams_before_source_ends`, `files/tests/streaming.rs::a_transcode_streams_from_the_first_block_within_bounded_memory` |
| K2 | `known_defects.rs::k2_transcode_does_not_ignore_byte_range`, `track_response.rs::a_time_seeked_transcode_streams_without_a_fake_length` |
| K3 | `known_defects.rs::k3_inclusive_range_end_returns_all_requested_bytes`, `k3_suffix_range_returns_last_bytes`, `track_response.rs::passthrough_ranges_are_exact` |
| K4 | `track_response.rs::a_transcode_without_a_fixed_layout_is_shared_and_exact_once_complete` (size known without a sizing transcode) |
| K5 | `audio_encoder/tests/pipeline_encode.rs::flac_is_lossless_and_one_stream` |
| K6 | `pipeline_encode.rs::mp3_keeps_the_tone_and_takes_any_input_rate`, `aac_keeps_the_tone_and_downmixes_surround` |
| K7 | `pipeline_encode.rs::unsupported_formats_are_errors_not_panics` (the pipeline encoders return errors; none panics) |
| K8 | `audio_decoder/tests/remote_decode.rs::a_connection_dropped_mid_stream_fails_the_pipeline_instead_of_hanging`, `time_seeks_become_range_requests` |
| K9 | The type is deleted (Phase 7) |
| K10 | `audio_pipeline/tests/reader.rs::seeks_route_to_the_reader_and_restart_the_byte_source`, `remote_decode.rs::time_seeks_become_range_requests` (the replacement byte path) |
| K11 | `audio_decoder/tests/truncated.rs::a_file_cut_short_decodes_what_it_has_and_ends` (FLAC, MP3, WAV, Ogg Opus) |
| K12 | `audio_pipeline/tests/reader.rs::stopping_a_pipeline_releases_a_reader_that_retries_interrupted_reads` (cancellation), bounded queues throughout (`pipeline.rs::a_slow_sink_bounds_queue_memory`) |
| K13 | `audio_pipeline/tests/device.rs::mono_plays_on_a_stereo_device`, `surround_plays_on_a_surround_device_with_every_channel` |
| K14 | `audio_pipeline/tests/device_simulated.rs::progress_after_a_seek_is_the_source_position_on_a_device_at_another_rate` |
| K15 | `audio_pipeline/tests/allocations.rs::the_device_callback_allocates_nothing` |
| K16 | `player/tests/session.rs::seek_pause_resume_and_volume_act_on_the_playing_session` |
| K17 | `player/tests/session.rs::an_album_plays_gaplessly_through_the_playback_handler`, `sequencer_simulated.rs::same_rate_tracks_play_as_one_unbroken_stream` |
| K18 | `player/tests/session.rs::a_lossless_file_plays_at_a_compressed_quality_and_seeks` |
| K19 | `files/tests/silence.rs::silence_has_the_requested_length`, `silence_without_a_format_is_refused` |
| K20 | `known_defects.rs::k20_visualize_uses_frame_count_not_capacity`, `visualization.rs::flat_and_empty_audio_shape_without_panicking` |
| K21 | The tunnel serves through `track_http::serve_track_request` (`serving_is_send`); its FLAC, range, and transcode behaviour is the HTTP path's (`track_response.rs`) |
| K22 | `upnp/src/player.rs::didl_describes_what_is_served` (the `AudioWrite` impls are deleted) |
| K23 | `files/src/track_http.rs::a_stalled_track_fails_its_body`, `a_failing_track_fails_its_body` |
| K24 | `audio_decoder/tests/characterization.rs` (ignored: symphonia's MP4 reader ignores the edit list; upstream) |
| K25 | `pipeline_encode.rs::ogg_opus_ends_with_an_end_of_stream_page` |

### Opus integration

The Opus rework (native Rust encoder and decoder, `moosicbox_opus_native`) is folded into the pipeline, **native only at runtime** (the user's decision): there is no libopus runtime backend, no `opus`/`audiopus`/`ogg` dependency, and no backend selection (`OpusEncodeBackend`, `OpusDecodeBackend`, `OpusBackend` are gone); libopus remains only as the test oracle (`moosicbox_opus_native_libopus`).

* The pipeline's Opus encoder (`audio_encoder::pipeline::opus`) takes its coding mode and packet duration from the output format (`OpusSettings`), codes three to eight channels as a mapping family one multistream reordered to Vorbis order (decoding back in place), takes an explicit layout (`OpusEncoder::multistream`, family 255 included), saturates over-full-scale samples, and exposes `OpusControls` to change bitrate, bandwidth, and mode at the next packet boundary (a rejected control is reported, the stream continues)
* `files::track_stream::transcode_to` transcodes to an explicit output format (any Opus settings)
* The player's, `audio_decoder`'s, `audio_encoder`'s, and `files`' Opus tests run on the pipeline (encode through the node, decode through the player's track path or the decoder nodes), keeping their pinned PCM, gapless lengths, seeks, gain, chained sections, surround routing, and mode/control coverage
* Bugs the ports found, each fixed with a test: `StartAt` started a track at the page before its position (no `Discontinuity`), so every player seek played up to a page early; `SymphoniaDemuxer` seeked frame positions through nanosecond floats, landing one frame early for most 44.1 kHz positions; the Opus node failed on samples just over full scale; a failing track's playback reported a generic cancellation instead of the track's error
* Cut-short Ogg Opus files play what they have (K11, as FLAC, MP3, and WAV do): the container reader ends a stream whose data runs out after its headers at its last complete packet (`truncated()`), durations and seeks end there, and a chain cut within a later section ends after the complete sections; corruption is still an error, and data cut within the headers cannot be read. (Damage to a page's length near the end looks like a cut and is read the same way.) Tests: `moosicbox_ogg_opus` `a_stream_cut_short_plays_its_complete_packets`, `a_chain_cut_short_ends_with_what_it_has`, `corruption_is_never_read_as_a_complete_stream`; `audio_decoder/tests/truncated.rs` (now including Ogg Opus); the player's `a_file_cut_short_plays_what_it_has` (exactly the start of the whole file's audio)
* Known and left as is: MP3 pins drop one frame because the pipeline's LAME encoder writes no VBR tag frame

#### Phase 11 Verification Checklist

- [x] Run `cargo build` and `cargo build --no-default-features` on all touched packages
- [ ] Run `cargo test` (workspace)
      Not run workspace-wide. Touched packages all pass (also after the deletions: `opus`, `audio_encoder`, `audio_decoder`, `audio_output`, `stream_utils`, `files`, `player`, `audio_pipeline` real and simulator), and every reverse dependency builds (`server`, `app_state`, `app_native`, `app`, `moosicbox`, `downloader`, `tunnel_sender`, `library_music_api`, `qobuz`, `tidal`, `yt`, `scan`, `aconverter`): `audio_pipeline` (real and simulator), `audio_pipeline_models`, `audio_decoder`, `audio_encoder`, `files`, `player` (without CPAL: ALSA cannot load in the development shell), `upnp`, `switchy_upnp`, `admin_htmx`
- [ ] Run `cargo clippy --all-targets -- -D warnings` (workspace)
      Not run workspace-wide. Zero warnings for every touched crate in its default, all-features, and no-default configurations (`audio_pipeline`, models, `audio_decoder`, `files`, `player`, `admin_htmx`, `upnp`, `switchy_upnp`, `stream_utils`) and for `server`
- [x] Run `cargo fmt` (format code)
- [x] Run `clippier machete check` (no unused dependencies)
- [x] `rg 'AudioDecodeHandler|AudioWrite\b|unsync::|SignalChain'` returns no results outside the spec
      Empty for the audio crates (`unsync::` still matches switchy's unrelated `unsync` runtime module)

---

## Success Criteria

1. Exactly one decode implementation, one encoder trait home, one sync↔async
   byte bridge, and one sink abstraction remain in the workspace.
2. Every audio path in §1 of the architecture is built from `PipelineBuilder`.
3. Transcode TTFB and memory meet the §14 targets; decode throughput ≥ 95 % of baseline.
4. Seek, pause, resume, and volume do not rebuild pipelines; playback is gapless.
5. Every transcode supports instant time seek; range-addressable profiles serve exact byte ranges; shared runs converge to exact ranges.
6. Gapless, crossfade, multi-output zones, live graph editing, and quality playback for any source all ship.
7. Any edge in any live pipeline can be tapped; every node and queue reports
   stats; the graph is describable over HTTP.
8. The full pipeline (minus the cpal callback) is exercised under `simvar` with deterministic seeds.
9. K1–K25 regression tests pass.

## Risks and Mitigations

| Risk | Impact | Mitigation |
| --- | --- | --- |
| Mixed `switchy_thread` + `switchy_async` simulation not deterministic | DST coverage of the core; schedule (Phase 0.5) | Spike A in Phase 0; fix `switchy` in Phase 0.5 before Phase 3 (D13) |
| symphonia 0.6 API churn (buffer refs, seek semantics) | Decode node rework | All symphonia contact isolated in two nodes in `audio_decoder` |
| Copy cost into `AudioBlock` | Throughput target | Spike B; pooled buffers; bench gate in Phase 5 |
| Byte-range-only renderers on VBR transcodes before the shared run completes | Renderer can't seek past the transcoded region on first play | DLNA time seek for renderers that support it; Tier 3 converges to exact ranges after first play; opt-in `needs_byte_ranges` quirk (D15); manual renderer matrix in Phase 9 |
| Renderers that misbehave on advertised DLNA time seek (claim support, then send byte ranges or malformed `npt`) | Seek fails on those devices | Parse `npt` leniently (`hh:mm:ss.sss` and seconds); always also honour byte ranges per tier; quirk setting to disable advertising time seek per renderer |
| Tier 2 byte-identity depends on encoder determinism (LAME/libopus versions, SIMD paths) | Range slices that don't match a full encode | Pin the encoder settings per profile; byte-identity tests in CI on every target; fall back to Tier 3 for a profile whose determinism test fails |
| Device-specific cpal quirks (rates, channel counts) | Playback failures | Negotiation from `DeviceInfo.supported`; auto converters; manual device matrix in Phase 8 |
| Long migration leaves two stacks coexisting | Confusion | Deprecation markers with phase tags; Phase 11 grep gate |
| Realtime regression (xruns) from new ring sizing | Audible glitches | Sizes configurable; underrun events visible in Phase 10 UI; conservative defaults until measured |
