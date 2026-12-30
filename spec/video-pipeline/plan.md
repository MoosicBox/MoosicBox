# Video Pipeline - Execution Plan

## Executive Summary

Build a trait-based video pipeline, the containers and HLS writer, the audio
pieces A/V muxing needs, and a ladder transcode orchestrator, with no FFmpeg.
Order follows the first consumer (bdvd, remote streaming with less data):

1. Foundations: models, runtime, containers (Phases 1-3)
2. **DVDs end to end**: LPCM/AC-3 audio, Opus/AAC packet encoders, MPEG-2,
   deinterlace/scale, hardware and software encoders, the ladder (Phases 4-8),
   then bdvd switches its renditions over (Phase 9)
3. **Blu-rays**: H.264, DTS, E-AC-3, TrueHD, VC-1 decoders (Phase 10)
4. Hardware decode, native rewrites of quarantined crates, MoosicBox's own
   segmented audio on the new writers (Phase 11)

**Current Status:** 🟡 **In progress** - Phases 0-8 and 10 complete; Phase 9 (bdvd) and 11 remain (2026-12-30)

**Completion Estimate:** ~80% complete

## Status Legend

- 🔴 **Critical** - Blocks core functionality
- 🟡 **Important** - Affects user experience or API design
- 🟢 **Minor** - Nice-to-have or polish items
- ✅ **Complete** - Fully implemented and validated
- 🟡 **In Progress** - Currently being worked on
- ❌ **Blocked** - Waiting on dependencies or design decisions

## Design Decisions (RESOLVED)

See `architecture.md` V1-V11. Resolved with the user (2026-12-22):

- Quality is adaptive (HLS ladder) with a manual choice in the player
- Codecs: Opus audio (stereo and optional 5.1), HEVC and AV1 video beside
  H.264, which stays the universal fallback
- No FFmpeg: own code, hardware APIs driven directly, or pure-Rust crates
  quarantined in adapter crates; everything behind traits so any backend
  (FFmpeg included, in principle) fits
- Native only from the start; remote streaming is the first milestone
- bdvd depends on these crates through a git dependency on MoosicBox
  `master` (local `[patch]` paths during development)

## Phase 0: Fixtures, References, Baseline ✅ **COMPLETE** (2026-12-30)

- [x] Fixture script `packages/video_pipeline/test_fixtures/generate.sh`
      (external tools allowed here only): MPEG-2 480i NTSC with telecine and
      true-interlaced clips, 576i PAL, H.264 720p/1080p (CAVLC and CABAC,
      B-frames), Matroska wrappers like bdvd's archives (MPEG-2 + AC-3 2.0/5.1,
      H.264 + AC-3/DTS/TrueHD/LPCM), bitmap subtitle tracks; reference decoded
      frames (raw YUV + per-frame checksums) and PCM
    - `generate.sh` (15 s on 4 cores) and `make_pgs.py` (PGS bitmaps) write to
      `test_fixtures/generated/` (gitignored, 620 MB; 70 MB with `--no-raw`):
      5 MPEG-2, 4 H.264, 8 audio, 2 subtitle and 9 Matroska files, two of them by
      `mkvmerge` with lacing and compressed subtitles. `README.md` there documents
      each file, the commands and the list formats
    - References next to each file: `.yuv` + `.frames` (type, field flags, MD5 per
      frame), `.f32le`/`.s16le`/`.s24le` + `.pcm`, `.packets` (every Matroska
      packet), `.rgba` + `.events` (subtitle pictures)
    - Beyond the list, for later phases: hard telecine (Phase 6 IVTC), dual-prime
      prediction (Phase 5), LPCM packets with DVD and Blu-ray headers (Phase 4)
    - Checked: two runs are byte-identical; every Matroska file decodes to its
      elementary stream's frames and holds its audio bytes; TrueHD equals its
      source; libmpeg2 agrees with the MPEG-2 references to 59 dB PSNR per frame
      or better, with no sample off by more than 3 (the IDCT's rounding is open)
    - Gap: no MPEG-2 field pictures. ffmpeg can't write them and `mpeg2enc -I 2`
      (mjpegtools 2.1.0) crashes. Phase 5 needs another source for them; the
      README names public candidates
- [x] Tests skip cleanly when fixtures are absent
    - The rule and the path convention, with a Rust snippet, are in
      `test_fixtures/README.md`: skip when `generated/` is absent, fail when it is
      there and a file is missing. `generated/` only ever appears complete. No test
      uses the fixtures yet; each later phase applies the rule in its own tests
- [x] Baseline: bdvd's current libav transcode speed for one DVD and one
      Blu-ray title per rung, recorded here as the targets' reference
    - Deviation: measured with ffmpeg/libav on two fixtures, not with bdvd and
      disc titles, which this machine doesn't have. The clips are synthetic, so
      real titles will differ
    - `test_fixtures/baseline.sh`, ffmpeg 6.1.1, 4-core AMD EPYC VM, no GPU.
      Frames per second (× real time), one rung at a time, video only, libx264
      `veryfast` CRF 23; 480i through `bwdif` at one frame per frame, 4:3 with square
      pixels. A second run was within 11%

        | Source                  | Decode only   | 1080p      | 720p       | 480p        | 360p        |
        | ----------------------- | ------------- | ---------- | ---------- | ----------- | ----------- |
        | MPEG-2 480i, 29.97 fps  | 4697 (156.7×) | 122 (4.1×) | 250 (8.3×) | 379 (12.6×) | 612 (20.4×) |
        | H.264 1080p, 23.976 fps | 256 (10.7×)   | 85 (3.5×)  | 131 (5.5×) | 166 (6.9×)  | 187 (7.8×)  |

    - 480i at 1080p and 720p is upscaled, which the ladder never does (Phase 6);
      those two are here only for comparison

## Phase 1: `moosicbox_video_pipeline_models` ✅ **COMPLETE** (2026-12-29)

- [x] Package: clippy header, `fail-on-warnings`, `serde` feature, no I/O,
      workspace member and dependency entry
    - `packages/video_pipeline/models/` (`Cargo.toml`, `README.md`, `src/lib.rs`);
      `no_std` + `alloc` unless `media-models` is on; root `Cargo.toml` lists it in
      both member lists and `[workspace.dependencies]`
- [x] `Rational`, `Timestamp` (exact rescale, ordering across bases)
    - `src/time.rs`: `i128` intermediates, `Rounding::{Nearest, Down, Up}`
      (`rescale_with`), `from_duration`, `from_seconds` (segment boundaries per
      track), `checked_add`/`checked_sub`; `Eq`/`Ord`/`Hash` by value across bases
- [x] `PixelFormat`, `ColorInfo`, `FrameSpec`, `FieldInfo` (progressive,
      top/bottom first, repeat-field flags)
    - `src/frame.rs`: 8/10-bit planar and semi-planar formats with `plane_size`;
      H.273 code mappings; `ColorInfo::resolved_for_height` (NTSC/PAL/BT.709
      defaults); `FrameSpec::display_aspect`/`square_pixel_width`
- [x] `VideoCodec`, `VideoStreamSpec`, `CodecConfig`, `EncoderSettings`
      (rate control CQ/VBR/CBR, max rate, buffer, GOP/keyframe policy,
      profile/level), `Capabilities`
    - `src/codec.rs` (Matroska codec IDs, `CodecConfig` per codec),
      `src/encoder.rs` (`RateControl` with capped CQ, `KeyframePolicy::for_segments`,
      `EncoderSettings::validate` → `InvalidSettings`),
      `src/capabilities.rs` (`BackendKind`, `check_decode`/`check_encode` →
      `Unsupported` "why not" reasons)
- [x] `media-models` feature: conversions to `moosicbox_media_models::VideoCodec`
    - `src/codec.rs`: `From<VideoCodec>` (MPEG-2/VC-1 → `Unknown`) and `TryFrom`
      back (VP8/VP9/unknown refused)
- [x] Tests: rescale exactness and overflow, serde round trips
    - 36 unit tests (`cargo test -p moosicbox_video_pipeline_models --all-features`);
      clippy clean with `fail-on-warnings` under `--all-features` and
      `--no-default-features`

## Phase 2: `moosicbox_video_pipeline` Runtime ✅ **COMPLETE** (2026-12-30)

- [x] `VideoFrame`, `FramePool` (planar, aligned strides, reuse), `DeviceFrame`
    - `packages/video_pipeline/src/frame.rs`: planes and strides aligned to 64 bytes
      without unsafe code; memory returns to the pool on drop; clones share samples and
      copy on write (`planes_mut`), so a tee copies nothing; `MAX_DIMENSION` bounds
      allocations from stream headers; `DeviceFrame` (`backend`, `download`, `as_any`) and
      `VideoFrame::to_cpu`
- [x] `EncodedVideoPacket` (data, pts, dts, duration, keyframe, epoch)
    - `src/packet.rs`; `dts` and `duration` are optional (Matroska stores no `dts`),
      encoders always set `dts`
- [x] Items, events, errors; `Source`/`Processor`/`Sink`; `Chain`/`Segment`
      (inline and `switchy_thread`), bounded queues, `Tee` with dynamic outputs
    - `src/item.rs`, `src/error.rs`, `src/node.rs`, `src/segment.rs` (`Emitter`, `Segment`),
      `src/pipeline.rs` (`Chain::queue`/`into_segment`/`start`, `PipelineHandle` with
      `seek`/`stop`/`finished`, async and blocking), `src/queue.rs` (capacity in packets or
      frames), `src/tee.rs` (`TeeHandle::add`/`remove`/`remove_at`, `TeeOptions::from` for
      segment boundaries, blocking or drop-oldest, detach on failure)
    - `Processor::drain` (not in the audio runtime): held pictures leave a node before a
      format change and before the end of the stream
- [x] Negotiation: `Requires(FrameConstraint)` auto-inserts format conversion
      and scaling (Phase 6 nodes registered later)
    - `src/node.rs` (`FrameConstraint`: pixel formats, exact size, largest size;
      `target` picks the closest format and keeps the display aspect), `src/convert.rs`
      (`ConverterFactory`, `FrameConverter`, `ConverterRegistry::plan`: fewest steps, no
      detour through less depth or chroma, shrinks first); given to a chain with
      `Chain::with_converters`
- [x] `VideoDecoder`/`VideoEncoder` traits, factories, `CodecRegistry` with
      preference order and "why not" reasons per rejected backend
    - `src/codec.rs`, `src/registry.rs` (`BackendPreference::{any, first, only}`,
      `Selected::rejected`, `SelectError::NoBackend`); a backend that fails to open falls
      through like one that refuses; `src/nodes/{decode,encode}.rs` wrap both as nodes
      (`segment_starts` forces keyframes at segment boundaries, V5)
- [x] Tests: synthetic source → processors → capture sink; seek epochs;
      tee backpressure; registry selection and fallback
    - 28 unit tests, 46 integration tests (`tests/{segment,negotiation,codecs,pipeline,tee}.rs`,
      toy codecs and converters in `tests/common`), 3 doc tests. The threaded ones run on
      real threads by default and under 100 seeded schedules each with the `simulator`
      feature (`--all-features`)

Deviations and additions to the architecture:

- `Epoch`, `NodeId`, `QueueId`, `NodeKind`, and `PipelineState` come from
  `moosicbox_audio_pipeline_models` (a `no_std` leaf crate) instead of being defined again,
  so the muxer sees one epoch type for both kinds of packet. Port kinds, formats, and
  descriptors are the video crate's own: the audio ones name audio types.
- `DecoderFactory`/`EncoderFactory` have an `availability()` besides `capabilities()`:
  empty capabilities alone could only say "does not handle the codec", not "the driver is
  not loaded".
- `VideoEncoder` has no reset: after a seek `EncodeNode` opens a new encoder from the same
  factory with the same settings, so runs splice.
- `CodecRegistry::open_encoder_any_layout` also accepts a backend that wants the same
  samples in another plane layout (NV12 for planar 4:2:0); the conversion is then
  negotiated. Otherwise hardware encoders would be passed over for planar input.
- Not carried over from the audio runtime, as nothing here needs them yet: async sources,
  taps, live graph edits, pausing, and the process-wide pipeline registry.

## Phase 3: Containers ✅ **COMPLETE** (2026-12-30)

- [x] `moosicbox_matroska`: EBML reader (vint, sizes, unknown-size clusters),
      Segment/Info/Tracks/Cues/Clusters, SimpleBlock/BlockGroup, Xiph/EBML/fixed
      lacing, codec private per track, seek by Cues; pipeline source per track;
      fuzz target
    - `packages/matroska/src/ebml.rs` (vints, element headers, a buffered stream that checks
      bounds before allocating), `src/track.rs` (`Track`: `CodecConfig`, exact frame rates,
      sample aspect, colour, field order, codec delay; zlib through `switchy_deflate`, and
      header stripping), `src/block.rs` (lacing), `src/demuxer.rs` (`Demuxer::next_packet`/
      `packets`/`select_tracks`/`seek`/`rewind`, timestamps in the file's `TimestampScale`)
    - `seek` lands on the last keyframe at or before a time. Cues that the seek head does not
      announce are looked for behind the clusters; files without Cues for the track are
      scanned by block headers
    - Fuzzing: `tests/fuzz.rs` (see the deviations)
- [x] `moosicbox_mp4`: fMP4 writer — `ftyp`/`moov` (`mvhd`, `trak`, `mvex`/`trex`),
      sample entries `avc1`/`hvc1`/`av01`/`mp4a`(`esds`)/`Opus`(`dOps`),
      `moof`(`mfhd`, `tfhd`, absolute `tfdt`, `trun` with sizes/durations/flags/
      composition offsets) + `mdat`; a reader for tests
    - `packages/mp4/src/init.rs` (`InitSegment`, `Track`, `Edit` for encoder priming),
      `src/entry.rs` (sample entries, `colr`, `pasp`; `OpusConfig::from_opus_head`),
      `src/fragment.rs` (`Fragment`; `TrackFragment::from_timed` rounds every decoding time on
      its own, so a frame has one time in whichever run it is, V5), `src/reader.rs` and
      `src/boxes.rs` (`InitSegment::from_bytes`, `Fragment::read_all`, `Boxes`)
- [x] `moosicbox_hls`: master and VOD media playlists; RFC 6381 codec strings
      (`avc1.PPCCLL`, `hvc1.…`, `av01.P.LLT.DD`, `mp4a.40.2`, `opus`)
    - `packages/hls/src/master.rs` (`MasterPlaylist`, `Variant`, `AudioRendition`),
      `src/media.rs` (`MediaPlaylist`), `src/codecs.rs`; contradictions and texts that would
      break out of their attribute are refused
- [x] Tests: MKV fixtures demuxed to the reference packet list; fMP4 box-level
      checks and mux→read round trip; playlist golden files
    - `matroska`: 12 unit tests, 19 in `tests/demux.rs` on files from the writer in
      `tests/common`, 3 fuzz properties, 1 over the generated fixtures, 1 doc test
    - `mp4`: 14 tests in `tests/write.rs` (box level, round trip, refusals), 7 in
      `tests/read.rs` (2 fuzz properties), 1 doc test
    - `hls`: 5 unit tests of codec strings, 5 in `tests/playlists.rs` (golden texts,
      refusals), 1 doc test
    - Checked once by hand with FFmpeg 6.1: packets of eight MKV files (MPEG-2, H.264, HEVC,
      AV1, AC-3, FLAC, AAC, Opus; live and unseekable layouts) equal ffprobe's; three of them
      written as fMP4 (H.264, HEVC and AV1, with Opus or AAC) decode to the same pictures

Deviations and what is open:

- No pipeline source node: the container crates do not depend on the runtime. A source per
  track is one `Demuxer` with `select_tracks`; the node around it belongs to the crate that
  uses both (`moosicbox_transcode`, Phase 8).
- The fuzz targets are `proptest` properties (as in `moosicbox_opus_native`), as the workspace
  has no `cargo fuzz` setup; `PROPTEST_CASES` makes them run longer.
- Phase 0's fixtures do not exist yet, so `packages/matroska/tests/fixtures.rs` skips. The
  script should put the output of `ffprobe -v error -show_entries
  packet=stream_index,pts,size,flags -of csv=p=0` next to each file, as
  `<file>.packets.csv`; the test compares it with the demuxer's packets.
- Matroska stores no decoding times, so whoever muxes its video as it is has to derive them.
- Chapters, block additions (Dolby Vision layers) and HDR mastering metadata are not read, and
  `av01` strings leave out the optional colour fields, which players take for BT.709.

## Phase 4: Audio for A/V ✅ **COMPLETE** (2026-12-30)

- [x] `ChannelLayout` channel-mask form; correct matrices for 5.0, 3.x, 6.1,
      7.1→5.1 (audio pipeline `channel_map`)
    - `packages/audio_pipeline/models/src/spec.rs`: `ChannelMask` (WAVE's bits) and
      `ChannelLayout::Positioned`; `from_mask` returns the named layouts where there is
      one, and `mask` gives any layout's speakers
    - `packages/audio_pipeline/src/nodes/channel_map.rs`: matrices from speaker
      positions with ITU-R BS.775 levels, normalized; the LFE is dropped in a
      down-mix. 10 tests with exact coefficients
    - `packages/audio_decoder/src/pipeline.rs`: Symphonia's speaker positions are kept
- [x] `OpusPacketEncoder` (stereo, and 5.1 multistream with a surround bitrate
      split) emitting packets + `OpusHead` config; pre-skip exact
    - `packages/audio_encoder/src/pipeline/opus_packet.rs`, on the `OpusPacketStream`
      that the Ogg encoder now uses too (`src/opus_stream.rs`): the packets equal
      those in the Ogg stream, byte for byte
    - The split is libopus's `surround_rate_allocation`
      (`split_surround_bitrate` in `src/pipeline/opus.rs`). Ogg Opus surround uses it
      too, so its bitrates per stream changed
    - Mono to 7.1 in mapping family 1; layouts it lacks go to the nearest one
- [x] `AacPacketEncoder` (fdk-aac `Transport::Raw`, quarantined) emitting access
      units + AudioSpecificConfig
    - Adapter crate `packages/audio_encoder/aac_fdk/`
      (`moosicbox_audio_encoder_aac_fdk`), the only one that names fdk-aac; node in
      `packages/audio_encoder/src/pipeline/aac.rs`. The ADTS encoder uses it too
    - Mono and stereo only: the `fdk-aac` crate can't set up more channels
- [x] `moosicbox_audio_codec_lpcm` (DVD and Blu-ray LPCM layouts)
    - `packages/audio_codec_lpcm/`: `src/dvd.rs`, `src/bluray.rs`; 16, 20 and 24 bits,
      every channel count and assignment. 11 tests; bit-exact against 51 files of
      ffmpeg's encoders and the 4 of Phase 0
    - ffmpeg 6.1 writes 24-bit 7.1 Blu-ray LPCM wrongly (it clears the top byte of
      five channels), so that one is tested only with packets built by hand
- [x] AC-3 decoder node (`moosicbox_audio_codec_ac3`): own implementation or
      quarantined adapter, compared with reference PCM
    - Own implementation, `packages/audio_codec_ac3/`, safe Rust from ETSI TS 102 366:
      all of the syntax, CRCs, dynamic range control (`Ac3Options`), and down-mixes to
      stereo, matrix stereo and mono with the stream's levels
    - 29 tests. `src/testing.rs` writes random syncframes that use every part of the
      syntax; `tests/decode.rs` decodes two small committed streams of tones;
      `tests/reference.rs` compares 14 streams, their down-mixes, and Phase 0's two
      with ffmpeg: 33 to 85 dB, limited by the random noise both decoders put in
      place of missing mantissas (without ours, about 3 dB more throughout)
    - Checked by hand, not in the tests: the random syncframes decode as in liba52
      to about 140 dB. ffmpeg 6.1 differs from liba52, the standard and us in short
      transforms of streams with several channels and in the coupling channel's delta
      bit allocation, so don't take it as the reference for those
- [x] Tests: packet timing, config bytes, decode vs reference, down-mix levels
    - `packages/audio_encoder/tests/packet_encode.rs` (10): durations, positions, trims,
      `OpusHead` and AudioSpecificConfig bytes, seeks, and that decoded audio is not a
      frame early or late
    - `packages/audio_pipeline/tests/decode.rs` (7) for `DecodeNode`

Added besides: `AudioPacketDecoder`, `AudioDecoderFactory`, `AudioDecoderRegistry` and
`DecodeNode` (`packages/audio_pipeline/src/nodes/decode.rs`), the audio counterpart of the
video pipeline's codec registry. The node does trims, seeks and format changes, and puts
silence of the same length in place of a corrupt packet, so audio stays in time with video.

Deviation: the codec crates are `packages/audio_codec_lpcm` and `packages/audio_codec_ac3`,
not directories below `packages/audio_codec`.

Open:

- Plain PCM in Matroska (`A_PCM/INT/LIT`) is not disc LPCM and not decoded by these crates
- The packet encoders don't fill gaps between timestamps, and a format change in the middle
  of a stream restarts the encoder without the last partial packet
- E-AC-3 is refused as unsupported (Phase 10)

## Phase 5: MPEG-2 Video Decoder ✅ **COMPLETE** (2026-12-30)

Crate `packages/video_codec_mpeg2/` (`moosicbox_video_codec_mpeg2`): safe Rust
(`forbid(unsafe_code)`), depending only on `moosicbox_video_pipeline_models` and
`switchy_thread` (and `thiserror`).

- [x] `moosicbox_video_codec_mpeg2` (own): sequence/GOP/picture headers and
      extensions, slices, VLC tables, inverse quantisation, IDCT (IEEE 1180
      accurate), motion compensation (frame/field, dual-prime), field pictures,
      repeat-first-field and top-field-first flags carried to frames
    - `src/parser.rs` (`ElementaryStreamParser`: raw stream → access units with their
      timestamps), `src/headers.rs` (MPEG-1 and MPEG-2, 4:2:0/4:2:2/4:4:4, matrices,
      `SequenceInfo`), `src/tables.rs` (Annex B as bit strings, expanded and checked
      for overlaps at compile time), `src/slice.rs`, `src/idct.rs`, `src/motion.rs`,
      `src/decoder.rs` (`Mpeg2Decoder`: field pairing, reordering, closed and broken
      groups, seeks, size changes, timestamps extended without drift, concealment)
    - `DecodedFrame` (`src/frame.rs`): `FieldInfo`, exact `duration` in field periods,
      and `top_field_first`/`progressive_frame`, which `FieldInfo` cannot tell for
      progressive frames under pulldown
    - IEEE 1180-1990 procedure for all six ranges in `src/idct.rs`; 25 unit tests;
      `tests/prediction.rs` (5): every prediction mode against a sample-by-sample model;
      `tests/streams.rs` (18): hand-built streams, damage and random slice data without
      panics
- [x] Bit-exact (or within IEEE 1180 tolerance) against reference frames
    - `tests/reference.rs` (9 tests, skipped without fixtures): the 5 MPEG-2 fixtures of
      Phase 0, with picture types and field flags (at most 3 steps in any sample, at least
      55 dB, the limits its README gives), and 45 streams from this crate's
      `test_fixtures/generate.sh --conformance`, 7 encoded and 38 ISO/IEC 13818-4
      conformance streams, against ffmpeg's floating-point IDCT (at most 2 steps, at least
      70 dB)
    - The conformance streams close Phase 0's gap: field pictures, 16x8 and dual-prime
      vectors, concealment vectors
    - Checked by hand on all 56 downloaded main and 4:2:2 profile streams. ffmpeg does not
      clip coefficients to 12 bits as 7.4.3 demands, so Tek9, teracom_vlc4, and tcela-11
      differ from it (and agree to 1 step with our clipping turned off); D pictures and
      changes of size, which it does not handle fully, agree with libmpeg2
- [x] Multi-threaded slice decoding; performance target recorded
    - One task per macroblock row on scoped `switchy_thread` threads, each owning its rows
      of the frame; the output does not depend on the thread count
    - `examples/decode.rs`, release build, 4-core virtual machine, medians of 5 runs:
      720×480i at 7 Mbit/s 907 frames/s (30× real time) on 1 thread and 1490 (50×) on 4;
      1920×1080i at 25 Mbit/s 233 (7.8×) and 704 (23×). Target: 480i decoding at least
      20× real time on one thread, which leaves the ladder's 4× to the encoder

Notes and deviations:

- The crate is at `packages/video_codec_mpeg2/`, not `packages/video_codec/mpeg2/`.
- MPEG-1 pictures decode on one thread, because their slices may span rows.
- The crate's extra fixtures are in its own `test_fixtures/generated/`, because Phase 0's
  script replaces its directory as a whole and tests take it for complete.
- The adapter to the runtime was added once Phase 2 had landed: `src/pipeline.rs`
  (`Mpeg2DecoderFactory`, backend `mpeg2`, now also depending on `moosicbox_video_pipeline`).
  Frames are copied into the pipeline's pool; durations stay exact, in field periods. The
  sequence header overrides the container's frame spec, except for colours it leaves
  unspecified; the container's frame rate wins, because the header's counts the frames 3:2
  pulldown adds. A seek returns to the container's sequence header, for keyframes without
  one of their own. Malformed headers are `Decode` errors, which `DecodeNode` may skip;
  scalable and oversized streams are `Unsupported` and end the pipeline.
    - `tests/pipeline.rs` (13 tests): registry and refusals, order, fields, seeks, header
      changes and errors through a `DecodeNode`, and 4 of Phase 0's Matroska fixtures
      (skipped when absent) against their references, whole and from a keyframe in the middle
- Open: `VideoFrame` has no place for the count of concealed macroblocks, so a pipeline does
  not report damaged slices; a coverage-guided fuzz target; and a 4:4:4 reference stream (no
  encoder or conformance stream at hand; 4:4:4 is untested).

## Phase 6: Filters ✅ **COMPLETE** (2026-12-30)

Crate `packages/video_filters/` (`moosicbox_video_filters`): safe kernels on plain
planar buffers, rows split among scoped `switchy_thread` threads (`src/rows.rs`),
results independent of the thread count.

- [x] Pixel-format conversion (420/422/444, NV12, 8↔10 bit, range)
    - `src/convert.rs`: any of the eight formats to any other; left-sited chroma;
      every level of every depth and range change tested to be rounded to nearest.
      Changing the colour matrix is refused, not guessed
- [x] Scale (bicubic, lanczos), square-pixel output from SAR, never upscale
    - `src/scale.rs`: `Scaler` with 14-bit taps that sum to exactly one;
      `fit_square` never adds lines (a wide SAR widens the frame: 720×480 at 32:27
      is 854×480), even sizes, colour resolved for the source's height
    - `src/crop.rs`: `crop` (listed in the architecture for this crate)
- [x] Deinterlace (bwdif-style motion adaptive) and IVTC (field matching +
      decimation, 29.97 → 23.976), auto-detection like bdvd's `idet` pass
    - `src/deinterlace.rs`: `deinterlace` for either field's instant (2x rate)
    - `src/telecine.rs`: `match_fields`, `CadenceTracker`; `src/stream.rs`:
      `FieldFilter` (auto, deinterlace, or inverse telecine) with even, drift-free
      times; soft telecine (repeat-field flags) is only retimed
    - `src/detect.rs`: `ContentDetector`, `FieldInfo` flags first, picture second
    - Deterministic segments (V5): with `FieldOptions::frame_rate`, cycles start at
      every fifth frame of the timeline, so runs agree after their first cycle; a
      ladder should fix the mode from the detector's verdict on the whole title,
      because `FieldMode::Auto` can depend on earlier cycles
- [x] Bitmap subtitle overlay (DVD/PGS bitmaps, forced-only option)
    - `src/overlay.rs`: `SubtitleOverlay`, scaled from the source's canvas to each
      rung's frame with opacity multiplied in; `OverlayColor::from_rgb` for DVD
      palettes. Parsing PGS and VobSub is Phase 10's
- [x] Tests against reference outputs (PSNR floors), timing of IVTC output
    - 78 unit tests; `tests/references.rs` against `test_fixtures/generate.sh`
      (skipped when not generated): scaling 67 dB, bwdif 57 dB, inverse telecine
      exact (45 dB after MPEG-2 at 5 Mb/s), 40 frames of 50 at 3753.75 ticks
    - `tests/throughput.rs` (ignored), 4 cores, frames/s: deinterlace 1288 at 480i
      and 170 at 1080i; 1080p to 360p bicubic 896
- [x] `Processor` nodes, and converters for `Requires(FrameConstraint)`
    - `src/nodes/`: `converters()` gives a chain's `ConverterRegistry` the pixel-format
      converter and the scaler; `FormatNode`, `ScaleNode`, `CropNode`,
      `DeinterlaceNode`, and `SubtitleNode` with its `SubtitleFeed` (pictures carry
      their epoch, so a seek mixes nothing); device frames are downloaded
    - 12 integration tests in `tests/nodes.rs`: all format pairs, 3:2 film through a
      chain with and without a frame rate, seeks, shared frames left alone

Notes for the orchestrator:

- Negotiated converters treat frames as progressive: put `DeinterlaceNode` before
  anything that needs another size.
- They also keep unsignalled colour as it is, while `ScaleNode` names it from the
  source's height; use `ScaleNode` for a rung, or resolve the colour first.
- `DeinterlaceNode` announces a constant output frame rate only when it is sure of
  it: with `trust_flags`, inverse telecine and field-rate output may mix rates.

## Phase 7: Encoders ✅ **COMPLETE** (2026-12-30; VA-API run on an AMD GPU, NVENC not yet)

- [x] `moosicbox_video_encoder_nvenc` (dlopen): H.264, HEVC, AV1; forced IDR at
      boundaries, closed GOP, no scene-cut keyframes, rate control mapping
    - `packages/video_encoder_nvenc/`: `src/ffi.rs` (hand-written subset of NVENC API
      12.0 and CUDA), `src/driver.rs` (loads `libcuda.so.1` and
      `libnvidia-encode.so.1`, or names what is missing), `src/session.rs` (safe
      wrapper), `src/params.rs` (settings to driver configuration), `src/factory.rs`
      (`nvenc-h264`, `nvenc-hevc`, `nvenc-av1`; capabilities from the driver)
    - 21 unit tests: structure layouts and bit fields against what gcc gives for
      NVIDIA's header, the parameter mapping, and the encoder against a stand-in
      driver (`src/fake.rs`); 2 tests in `tests/gpu.rs`, one of which skips without
      a GPU
- [x] `moosicbox_video_encoder_vaapi` (dlopen): H.264, HEVC (AV1 where the
      driver offers it); surface upload from CPU frames
    - `packages/video_encoder_vaapi/`: `src/ffi.rs` (hand-written subset of libva),
      `src/driver.rs` (loads `libva.so.2` and `libva-drm.so.2`), `src/limits.rs`
      (capabilities from the driver), `src/session.rs` (surfaces, NV12/P010 upload,
      parameter buffers), `src/h264.rs`, `src/hevc.rs`, `src/av1.rs` (packed headers
      and their structures), `src/rate.rs`, `src/factory.rs` (`vaapi-h264`,
      `vaapi-hevc`, `vaapi-av1`)
    - 35 unit tests, of the same sorts as NVENC's; 2 in `tests/gpu.rs`, one of which
      skips without a GPU (`VAAPI_DEVICE` picks the render node, `VAAPI_DUMP_DIR`
      keeps the streams). Once, by hand: FFmpeg's `trace_headers` read the headers
      of all three codecs back as intended, to their last bit
- [x] Software fallbacks, quarantined: H.264 (pure-Rust crate) and AV1 (`rav1e`)
    - `packages/video_encoder_h264_soft/` around `oxideav-h264` 0.2.3 (MIT, no
      `unsafe`), as `h264-soft`. On 24 frames of 720p at QP 26 it made 3454 kbit/s at
      41.36 dB, x264 `fast` 3496 at 41.28, `rusty_h264` 5148 at 41.34 (and has no
      buffer model). It is slow: 10 to 29 frames/s at 720p
    - `packages/video_encoder_rav1e/` around `rav1e` 0.8.1, as `rav1e`
- [x] Codec config (avcC/hvcC/av1C) for the init segment and codec strings
    - `packages/video_codec_config/`: `avc.rs`, `hevc.rs`, `av1.rs` build and parse the
      records, read SPS and sequence headers and make MP4 samples; `level.rs` picks
      the level; 23 unit tests
- [x] Tests: round trip through our decoders (PSNR floor), keyframes exactly at
      requested frames, skip without hardware
    - H.264: 5 unit and 9 round-trip tests (`tests/round_trip.rs`), decoded by
      `moosicbox_video_decoder_h264_soft`, at least 36 dB
    - AV1: 4 unit and 7 stream tests (`tests/encode.rs`). The round trip is an ignored
      test until there is an AV1 decoder here; once, by hand, libdav1d decoded every
      frame at about 45 dB
    - Shared parts: `packages/video_encoder/` (frames, keyframe schedule, timestamps,
      `PipelineEncoder`, the bridge to the runtime's `VideoEncoder`); 18 unit tests

**Deviations and open points:**

- **NVENC not verified on hardware**: no working NVIDIA GPU was at hand. `cargo test -p
  moosicbox_video_encoder_nvenc --test gpu -- --nocapture` checks keyframes and
  timestamps on a machine with one, and says what it skips; nothing measures the
  picture quality of hardware output yet
- **VA-API ran on a real GPU** (2026-12-30), an AMD Radeon 610M (Raphael) with Mesa
  25.2.6's radeonsi and libva 2.24.1, which encodes H.264 and HEVC but not AV1. The
  first run crashed in Mesa's `vlVaEndPicture`. The structure layouts were right (all
  checked against the C headers, and more offsets now pinned); the call sequence was
  not:
    - Opening restarts the context after the trial picture, and kept the surfaces.
      Mesa never forgets that a surface held a reconstructed picture of a context
      (`is_dpb` outlives the context), so the next context refused it: the picture
      parameters of the first real frame were `VA_STATUS_ERROR_INVALID_PARAMETER`.
      Each context now gets its surfaces anew
    - The picture was ended even when `vaRenderPicture` refused a parameter. Mesa then
      ends a picture with no coded buffer and dereferences null. A refused parameter
      is now an error without `vaEndPicture`
    - The stand-in driver now does both as Mesa does, and the unit tests fail on the
      old code
    - `tests/gpu.rs` on `renderD129` (100 frames each, keyframes asked at 0, 17 and 31
      and due at 79): `h264 1280x720 Nv12: 100 frames, 555114 bytes, keyframes at [0,
      17, 31, 79]`, `hevc 1280x720 Nv12: 894661 bytes`, `h264 854x480 Yuv420p: 278530
      bytes`, `hevc 854x480 Yuv420p: 448085 bytes`, each with keyframes at
      `[0, 17, 31, 79]`; AV1 skipped as the driver has none. FFmpeg 8.0 decoded all
      four streams without an error: 100 frames, I at 0, 17, 31 and 79, P elsewhere
- The crates are at `packages/video_encoder_*`, not `packages/video_encoder/*`, and two
  were added: `video_codec_config` and `video_encoder`, for what backends share
- NVENC needs driver 520.56 or later. B-frames are never references, there is no 10-bit
  H.264, and the output of two runs is not promised to be byte-identical
- VA-API codes no B-frames (`max_b_frames` is 0) and one picture at a time. Opening an
  encoder codes a trial picture, because drivers may write their own headers: the
  configuration comes from its output, and a driver that fails or codes another size
  is refused. AV1 is limited to 4096x2304 (one tile), and refused where the GPU only
  codes multiples of a larger block than the size fits (1080 lines on some AMD GPUs)
- VA-API holds a capped constant quality with QVBR, or where that is missing with VBR
  that may not go below the quality's quantiser
- `oxideav-h264` and `rav1e` start their own threads instead of `switchy_thread`'s; the
  output does not depend on how many
- Every keyframe asked for restarts the software encoders, so segments are
  byte-identical whichever run makes them. `rav1e` holds a VBR peak only over its
  whole reservoir, and is built without its assembly unless `rav1e/asm` (needs nasm)
  is turned on

## Phase 8: `moosicbox_transcode` Orchestrator ✅ **COMPLETE** (2026-12-30)

Crates `packages/transcode/` (`moosicbox_transcode`) and `packages/transcode/models/`
(`moosicbox_transcode_models`: the plan and the segment arithmetic, no I/O).

- [x] `LadderPlan` (rungs: codec, height, bitrates; audio renditions: track,
      codec, layout, bitrate; segment length), `SegmentSink`, progress, cancel
    - `models/src/plan.rs` (`LadderPlan`, `VideoRung`, `AudioRendition`, `FieldProcessing`,
      `validate` → `InvalidPlan`), `models/src/progress.rs`, `src/sink.rs` (`SegmentSink`,
      `InitSegment`, `MediaSegment`, `StreamInfo` for playlists), `src/job.rs` (`Job`,
      `JobSummary`: how every rendition ended). `Job::cancel` does not block, so a sink may
      call it; segments that are not whole are not delivered
- [x] Decode once, tee to rungs; add/drop rungs at boundaries
    - `src/job.rs`: demux → decode → `src/segmenter.rs` (field filter, frames on a
      constant-rate grid) → `Tee` → per rung `ScaleNode`, subtitles, `src/rung.rs`
      (encoder, fMP4). `src/source.rs` is the Matroska source node.
      `Job::add_rung`/`drop_rung` take effect at the next segment; a rung that fails is
      detached and the others go on
    - `src/detect.rs`: `Title::detect_fields` runs `ContentDetector` over the whole title,
      for the plan's `FieldProcessing`; filters never judge for themselves
    - `src/subtitles.rs`: `LadderPlan::subtitles` (`BurnIn`: track, forced only) draws a PGS or
      VobSub track into all rungs after scaling. The source reads 1 s ahead, so a subtitle is
      there before its frames even if it is stored after them
    - Audio renditions (`src/audio/`): each on a thread of its own, through chains of the audio
      pipeline (`DecodeNode` → `ChannelMap` → `Resample` → packet encoder)
- [x] Start at any segment (seek, preroll, drop); deterministic boundaries
    - `models/src/timeline.rs` (`SegmentTimeline`, `UnitGrid`): exact arithmetic, the last
      remainder under S/2 merged (V5)
    - Every segment is made afresh, with its own field filter, encoders, and audio chains fed a
      fixed window of the source, so it does not depend on the run
    - `src/audio/place.rs`: sound is placed to the sample although containers round times to
      milliseconds; encoders are fed ahead by their delay, so no edit list is needed
- [x] Tests: resumed and fresh runs byte-identical on overlap; all rungs share
      boundaries; audio renditions align
    - `moosicbox_transcode_models`: 13 unit tests. `moosicbox_transcode`: 13 unit tests;
      `tests/video.rs` (15), `tests/subtitles.rs` (3) and `tests/audio.rs` (8) with toy codecs whose output shows any
      difference in what they were given, on threads and, with `simulator`, under 8 schedules
      of the deterministic simulator
    - `tests/software.rs` (7, skipped without the Phase 0 fixtures): telecined and interlaced
      NTSC and PAL files through the MPEG-2 decoder and the software H.264 encoder, decoded
      again: the right field processing is detected, every picture is the source's of its time,
      DVD and Blu-ray subtitles (all, forced only) show when they should, and resumed runs are
      byte-identical
    - `tests/sound.rs`: Opus and AAC decoded again are the source sample for sample, also where
      segments meet (at most 0.013 RMS off in any 10 ms of a sweep of amplitude 0.4). ffmpeg,
      by hand, plays the same files without a warning and with the same result

Notes and deviations:

- An encoder per segment instead of one with forced keyframes (V5): rate control remembers, so
  segments after a resume would differ. Encoders must start quickly; hardware encoders open a
  session per segment and rung.
- Decoding times are rewritten to one frame per frame period, so `tfdt` is never negative;
  B-frames can have negative composition offsets (`trun` version 1).
- Opus packets predict from earlier ones, so a change of encoder at a boundary was heard for
  100 ms. `moosicbox_opus_native` (`encode_independent`) and `OpusPacketEncoder::with_splices`
  now code the packets on both sides of a boundary without prediction.
- A container's frame rate that contradicts both the decoder and the packets' times is not
  believed (ffmpeg's muxer says 25 for NTSC).
- Audio renditions are part of the job, not jobs of their own (V6); they do not wait for the
  video, so a host that wants to pace them blocks in its sink.
- The host registers codec backends; the crate depends on none but `moosicbox_audio_encoder`
  (features `aac`, `opus`).
- A rung that is dropped and added again may send its new header before the last segment of its
  first run; the header is the same.
- Subtitles are the ladder's, not each rung's, so that switching rungs changes nothing. They do
  not go through `SubtitleNode`, whose feed starts over at a seek and not at each segment. One
  that appeared over 10 s before a segment is missing from it; one stored over 1 s after its
  picture is left out.
- Open: only Matroska input; audio renditions cannot join a running job; sample rates that are no multiple of 25 Hz are
  refused, and so is a rate that changes within a segment; AC-3 is wired (`Codec::Ac3`) but
  untested end to end until Phase 4 has its decoder; hardware encoders are untested here (no
  device); speed of a whole ladder is not measured.

## Phase 9: bdvd Switch-Over 🟡 **IN PROGRESS** (2026-12-30)

Tracked in bdvd's `docs/PLAN.md`; listed here for the APIs it needs.

- [x] bdvd renditions produced by `moosicbox_transcode` (ladder + audio groups,
      master playlist), its libav transcode path removed
    - bdvd `packages/rendition` (`ladder.rs`: ladder per profile and source;
      `stream.rs`: stream directories, `SegmentSink`, master/media playlists with
      `moosicbox_hls`; `manager.rs`: one `Job` per chunk, fields detected once with
      `Title::detect_fields`, backend pinned per stream); `bdvd_media`'s HLS transcoder
      deleted. Tested against bdvd's DVD fixtures (6 rendition tests transcode them) and by
      hand on real archives (MPEG-2 + AC-3, H.264 + DTS)
    - Found and fixed here on the way: Matroska DTS/E-AC-3/TrueHD tracks reached no decoder
      (`9d565c969`); ending field detection early lost the verdict (`70c0d0cea`); VA-API
      crashed Mesa on real hardware (Phase 7 note)
- [ ] Player level selection (automatic + manual), audio rendition choice
    - Quality menu (automatic + each height) in bdvd's player; not yet tried in a browser.
      Audio: the profile's track in Opus/AAC groups, 5.1 as a second Opus member; other
      source tracks still switch profiles rather than HLS audio renditions

## Phase 10: Blu-ray Codecs ✅ **COMPLETE** (2026-12-30)

- [x] H.264 decoder (quarantined adapter first, measured against references)
    - `packages/video_decoder_h264_soft/` around `altc264` 0.1.1 (pure Rust, no
      dependencies, MIT): CAVLC/CABAC, B-frames, PAFF, MBAFF, 4:2:0/4:2:2/4:4:4 in 8
      and 10 bits; the base view of 3D (MVC) streams. `src/headers.rs` reads
      interlacing (slice headers, picture timing SEI), aspect ratio and colour,
      `src/decoder.rs` carries timestamps through reordering and turns panics of
      the crate into errors
    - Measured: all 185 H.264 conformance streams of FFmpeg's FATE suite are
      bit-exact against FFmpeg's frame checksums (`tests/conformance.rs`, fetched by
      `test_fixtures/fetch.sh`, skipped when absent). Compared on the same streams:
      `rust_h264` 0.6.1 185 of 185 but about half the speed, `rusty_h264-decoder`
      1.0.0 165 of 185 (no 4:2:2 or monochrome; its 10-bit decoder is separate) and
      up to 1.9x the speed
    - 10 unit, 8 synthetic-stream (`tests/synthetic.rs`) and 5 conformance/damage tests
    - Open: `altc264` runs its own OS threads when `DecoderOptions::threads` is not 0
      (default 0), not `switchy_thread`'s; 9, 12 and 14-bit streams are refused
    - `H264DecoderFactory` (`src/pipeline.rs`) registers it with a `CodecRegistry` as
      `h264-soft`; 4 tests in `tests/pipeline.rs` run it in a chain with a seek
- [x] DTS core decoder (then XLL/DTS-HD MA), E-AC-3, TrueHD/MLP
    - DTS: done. `packages/audio_codec_dts/`, own code from ETSI TS 102 114: the core
      with XCH, XXCH, X96 and XBR (`src/core.rs`, `subband.rs`, `synthesis.rs`), extension
      substreams (`exss.rs`), lossless XLL to 7.1 and 192 kHz (`xll.rs`);
      `DtsDecoderFactory` (`src/pipeline.rs`) takes `Codec::Dts`
    - Measured on 21 streams of FFmpeg's FATE suite (`tests/reference.rs`, fetched by
      `test_fixtures/generate.sh`, skipped when absent): the 10 lossless
      streams are bit-exact, five of them compared from their second frame on (one
      from the fifth), as FFmpeg starts those with the lossy core; lossy ones equal
      FFmpeg's fixed-point decoder in all channels but LFE, for which that one uses the
      filter of lossless streams, and one mismatch:
        - Joint scale factor 70 (table D.3): editions 1.2.1 to 1.6.1 of TS 102 114 print
          1.41254, or 185144.44 in the decoder's 17 bits, and cite no erratum. FFmpeg
          behaves as with 185145. We keep the specification's 185144, so the three surround
          channels of `xch_61_24_48_768.dtshd` are up to 44 steps of 24 bits off. The
          lossless streams at hand are exact with it; one whose core uses this factor might
          not be, if its encoder had FFmpeg's value
        - Kept, though measured on FFmpeg's output too: corrections by 1 to 3 in the last
          digit of 11 mirrored pairs of window values and of some cosine factors. The
          specification prescribes no scale or rounding for these, and lossless streams are
          not bit-exact without either set
    - DTS tolerances, in steps of 24 bits. The causes are measured: both decoders were
      compared with the exact result in double precision. XLL has none
        - LFE against the floating-point decoder: 1.25 at 48 kHz (our last rounding 0.5,
          its single precision 0.7); 3.5 at 96 kHz (it doubles the rate with 1/4 and 3/4
          instead of the factors of table 6-11, 2.5; we round twice, 1); 2 and 4 for XXCH,
          where undoing the down-mix raises the channel and its errors by √2. It was 8 for
          all, without a cause: 2 steps were our filter's, rounded to 23 bits, now 30
        - Other channels of `dts_es.dts` against the same: 176 (was 256). Ours are up to 173
          steps off, FFmpeg's 3: the filter bank rounds between stages that amplify the
          error, which lossless streams need just so
        - Unit tests of the filter banks: 4 steps for the same rounding, 0.4 % between the
          levels of the prototype filters, which differ by 0.3 %, and 0.036 % for the ripple
          that the LFE filters have
    - 24 unit, 8 synthetic-stream (`tests/synthetic.rs`, with a small XLL encoder) and
      4 reference/damage/pipeline tests
    - Deviations: the specification omits the prediction and high frequency code books;
      they are vendored from `oxideav-dts` (MIT, `src/vq/`). It also prints some
      constants with too few digits or not at all; these were measured on FFmpeg's
      output (see the README). For the lossless downmix it counts one row of
      coefficients too many
    - Not decoded: DTS Express (LBR), more than 8 channels, replacement channel sets,
      14-bit and little-endian streams, `DTS:X` objects (the 7.1 base plays)
    - TrueHD/MLP: done. `packages/audio_codec_truehd/`, own code: major sync and
      presentations (`src/sync.rs`, `speakers.rs`), restart headers, code books, filters,
      matrices and noise (`substream.rs`, `huffman.rs`, `noise.rs`);
      `TrueHdDecoderFactory` (`src/pipeline.rs`) takes `Codec::TrueHd` for both
    - Bit-exact against FFmpeg for all 34 streams of `tests/reference.rs`: three TrueHD
      (one Atmos) and one MLP stream of its FATE suite, and 30 it encodes, in every
      layout to 5.1 and rate to 192 kHz (`test_fixtures/generate.sh`, skipped when
      absent), without any tolerance. No check of the audio that the streams hold failed
    - 9 unit, 11 synthetic-stream (`tests/synthetic.rs`, with a small encoder for noise
      channels, checked blocks and the like) and 4 reference/pipeline tests
    - Deviations: there is no public specification; field layouts and the noise table
      are from the source of the `truehd` crate (Apache-2.0)
    - Not decoded: Atmos objects and the 16-channel presentation (7.1 plays), MLP with
      two sampling rates; AC-3 frames interleaved on Blu-rays are the demuxer's
    - E-AC-3: done, in `packages/audio_codec_ac3/`, own code from ETSI TS 102 366 annex E:
      syncframes of 1 to 6 blocks (`src/enhanced.rs`, `syncframe.rs`), the adaptive hybrid
      transform (`hybrid.rs`, `vectors.rs`), spectral extension (`extension.rs`), enhanced
      coupling, correction of noise before transients (`prenoise.rs`), and dependent
      substreams for 7.1, also on top of AC-3 (`decoder.rs`, `speakers.rs`);
      `Ac3DecoderFactory` takes `Codec::Eac3` too
    - Measured against FFmpeg (`tests/reference.rs`, streams from
      `test_fixtures/generate.sh`, skipped when absent)
    - AC-3 and E-AC-3 tolerances, and their causes
        - Streams FFmpeg encodes: 32 dB in the worst channel (was 30). Decoders fill bands
          without bits with random noise. The difference is as large as two independent
          noises, to 0.6 dB, which decoding without ours showed
        - The two at 3 and 6 Mbit/s, which need no noise: 100 dB, for single precision; 80 dB
          after a down-mix (82 measured), as the standard prints its levels with three digits,
          like 0.707, and FFmpeg has them exact
        - Six commercial streams of its FATE suite, over all channels: the measured ratios
          rounded down, 31 and 34 dB with spectral extension, 41, 46 and 62 dB for three
          others, and 13 dB for one at -100 dB of full scale. The cause is noise again, and
          FFmpeg's is 5 dB louder with a hybrid transform, there even where none is asked for
        - Levels: 0.4 dB in every channel that can be heard (was 0.5), for that louder noise
          in the stream next to silent (0.32); the others are within 0.03
        - Unit tests: 1e-4 of the loudest value and, for single codes, 1.6e-5 without and
          3.1e-5 with a gain, as the standard rounds the constants of hybrid transforms (one
          and two of them) to 16 bits. Every code with a gain is compared with the points of
          table E.2.5, small ones exactly. Tones: 2e-4 for the encoder's quantization, 0.002
          for noise after a seek or damage
    - 42 unit tests for the crate, among them 2,400 random E-AC-3 syncframes of every mode
      (`src/testing/enhanced.rs`) that decode to what was written, and 10,000 damaged ones; 6
      stream and 4 reference tests
    - Deviations: noise in channels with a hybrid transform has the level the standard gives
      for all others, 5 dB below FFmpeg's; streams without mixing levels are mixed down with
      -3 dB, as the standard names none
    - Untested on real streams, as FFmpeg supports neither and none at hand has them: enhanced
      coupling (amplitudes only, like the current edition) and noise before transients
    - Not decoded: Atmos objects (the 7.1 or 5.1 bed plays), sample rates below 32 kHz (now
      reserved). Packets must hold dependent substreams together with their independent one,
      which is up to demuxers
- [x] VC-1 decoder
    - `packages/video_codec_vc1/`, written from SMPTE ST 421 (no pure-Rust decoder
      exists): the Advanced profile with progressive, interlaced-frame and field
      pictures (I, P, B, BI, skipped), slices, all transforms and quantizer modes,
      intensity compensation, overlap smoothing, deblocking, range mapping. WMV 9's
      Simple and Main profiles, which Blu-ray does not use, are refused
    - Measured: all 7 Advanced profile streams of FFmpeg's FATE suite are bit-exact
      against FFmpeg's frame checksums (`tests/conformance.rs`, fetched by
      `test_fixtures/fetch.sh`, skipped when absent). They hold progressive P and B
      pictures, slices, interlaced frames and field pictures with B, but none of the
      following, which only `tests/synthetic.rs` tests, on flat pictures: intensity
      compensation, range mapping, progressive half-sample vectors, one-reference
      fields. Untested: BI pictures, `FASTUVMC`, quantizers that vary at the edges
    - `Vc1DecoderFactory` (`src/pipeline.rs`) registers it with a `CodecRegistry` as
      `vc1`
    - 38 unit, 15 synthetic-stream, 8 conformance/damage and 4 pipeline tests
    - Speed on one thread: 150 to 200 progressive and 56 interlaced frames/s at
      1080 lines (extrapolated from smaller streams, except the interlaced one)
- [x] PGS bitmap subtitles
    - `packages/subtitle_pgs/`: segments (Matroska blocks, or `.sup` files through
      `sup_packets`) to the `SubtitlePicture`s that `SubtitleOverlay` draws, with
      cropping, objects in parts, palette-only updates and acquisition points
    - `packages/subtitle_vobsub/`: the same for DVD subpicture units, with the
      palette from an `.idx` header or a disc's program chain, forced pictures and
      fades
    - Compared once with FFmpeg's rendering of the disc samples of its FATE suite
      (all of `pgs_sub.sup`, the first 4 pictures of `vobsub.sub`): the opacity of
      every pixel is equal; colours are within 0.54 of 255 for PGS, and red and blue
      within 0.6 for VobSub, whose green was not compared. The tests keep the opacity
      total of PGS and the number of visible pixels of VobSub (`disc_stream`,
      `disc_files`; fetched by `test_fixtures/fetch.sh`, skipped when absent)
    - PGS: 3 unit and 11 integration tests; VobSub: 6 unit and 9 integration tests,
      both with random damage and the fixtures of `generate.sh`
    - Open: PGS windows are not used to cut objects; `CHG_COLCON` (colour changes
      within a DVD picture) is ignored; a PGS display set without its end segment
      comes out only when the next one starts; `.sub` files need a program stream
      demuxer; no demuxer or player feeds the decoders yet

## Phase 11: Hardware Decode, Rewrites, MoosicBox Reuse 🔴 **NOT STARTED**

- [ ] NVDEC / VA-API decode with device frames into hardware encoders
- [ ] Replace quarantined crates with own implementations where they fall short
- [ ] MoosicBox's segmented audio (`files/src/segmented`) on `moosicbox_mp4` and
      `moosicbox_hls`
