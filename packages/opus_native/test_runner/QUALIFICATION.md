# Reusable qualification invocation

This is explicit opt-in native-versus-pinned-C qualification, not a production
C dependency. Normal Cargo qualification tests retain the checked-in fixed-C
fixtures and run without Python, downloads, C builds or a media cache. Never
regenerate those expectations to make a run pass.

## Inputs and license review

`fixtures/qualification_inputs.json` pins the reference revision, whole-file WAV
SHA-256, size, audio format, source, attribution, usage/license URL and transform.
Provision those exact reviewed files in any caller-selected directory. Nothing
in the runner depends on `/tmp`, searches caches, downloads media, or silently
replaces a missing input. Speech is subject to its source site's conditions;
no redistribution permission or CC license is inferred. Music is Kevin MacLeod's
“Carefree,” CC BY 4.0, MP3-derived. Retain attribution and license metadata when
provisioning it. The historical transformed WAV hash includes its header; a
fresh FFmpeg conversion is not assumed byte-identical. Missing/mismatched media
fails before codec launch. Provisioning remains an explicit job-owner action.

## Coherent build evidence

After source settlement, capture `qualification_matrix.native_source_identity()`
before and after the actual native build, and SHA-256 of the tested images. The
identity includes native Rust source, adapter source and Cargo manifests/lock.
Do not generate a build receipt retroactively for an unrelated executable.

The caller supplies a JSON receipt with these required fields:

```json
{
  "schema": "moosicbox.opus.qualification-build.v1",
  "source_before_sha256": "<source identity before build>",
  "source_after_sha256": "<same identity after build>",
  "native_sha256": "<tested native executable SHA-256>",
  "reference_sha256": "<tested reference executable SHA-256>",
  "command": "<exact actual build command>",
  "profile": "release"
}
```

This is local build-owner evidence, not signed provenance. The matrix verifies
both source snapshots against current source and both images against their bytes.
Reference startup additionally verifies its pinned revision, cleanliness, fixed
point, disabled float API and disabled intrinsics/RES24/QEXT. Native source or
image mutation during execution prevents acceptance. Keep the reference Cargo
artifacts available for its own startup archive/config verification.

## Commands (job owner allocates the Cargo slot)

```sh
CARGO_BUILD_JOBS=2 cargo build --locked --offline --release \
  -p moosicbox_opus_native_test_runner --example native_oracle
CARGO_BUILD_JOBS=2 cargo build --locked --offline --release \
  -p moosicbox_opus_native_libopus --example reference_oracle
python3 -B -m unittest discover -s packages/opus_native/test_runner/src \
  -p qualification_inputs_tests.py
python3 -B packages/opus_native/test_runner/src/qualification_matrix.py \
  --native "$NATIVE_IMAGE" --reference "$REFERENCE_IMAGE" \
  --media-directory "$REVIEWED_MEDIA_DIRECTORY" \
  --build-receipt "$COHERENT_BUILD_RECEIPT" \
  --frames 12 --long-frames 6000 --adversarial-cases 128 \
  --output "$QUALIFICATION_REPORT"
```

Every exact test filter must select a compiled test. Before any live test runs,
`qualification_ci` captures each target's `--ignored --list` once and fails the
run, naming every stale filter, unless each exact name (after expanding the
generated decoder_completion `test_case` families) selects exactly one test.
The player oracle tests and the SILK runner have the same preflight, and any
filtered run printing `running 0 tests` fails.

Floor media cases are single indivisible 30-s reviewed streams with pinned-C
parity. The ordinary per-case bound stays 600 s. Extended music, stereo, 10 ms
at <=24 kb/s (20 cases) measured 458-498 s locally under load, versus <=360 s for
every other measured case, and exceeded 600 s on slower runners; that class gets
a 1800-s per-case bound and is dealt first so no floor shard owns more than one
of them. Quality job limits are 120 minutes to fit one such stream, seven
ordinary ones and the release build. Every case still runs and is verified.

Use explicit Cargo artifact paths (or Cargo JSON artifact records), not newest
cache discovery. No automatic reference fallback exists. Strict media coverage
includes Auto and explicit modes, >3-dB waveform SNR and <=2-LSB native/C decode
parity. A diagnostic collection is not acceptance.

Acceptance is libopus-compatible: every requested real-media and silence cell
is constructed exactly as requested (explicit `create` adapter op) and must
encode an ordinary positive stream. A constructor-time `Unsupported` result is
recorded as `constructor_rejected` and is a failure; no substitute legal stream
is ever run in its place. Newly accepted low-rate Auto/Hybrid/CELT requests
(total bitrate below the former 32 kb/s floor) use an explicit **C-relative
gate**: per channel, native passes on the unchanged >3-dB bar or, only when it
misses that bar, when its SNR is at least the pinned C encoder's on the same
input and controls (`c_relative` records both numbers, the basis and policy).
In that scope an explicit mode may also emit the TOC mode pinned C emits for the
same forced request. The Cargo `public_floor_synthetic_matrix` applies the same
per-channel rule to every non-silence synthetic cell, computing pinned C's SNR
with the oracle on the same input and forced-SILK CBR settings (at 24/48 kHz also
capped at wideband with `OPUS_SET_MAX_BANDWIDTH`: uncapped, libopus widens forced
SILK there to hybrid, while explicit SILK stays wideband SILK, so the gate compares
SILK with SILK); its
`public SILK C-RELATIVE` lines are audited for every cell channel. The Cargo
`public_extended_floor_media_matrix` and `public_floor_real_speech_matrix` keep the
absolute bar and turn like-for-like with pinned C only where native misses it:
decoded clipping passes when pinned C, reconstructed the same way, clips at least
as many samples, and a channel at or under 3 dB passes when its SNR is at least
C's (10 ms 24 kbit/s 16 kHz stereo music: native's packets equal pinned C's, which
clip 239 samples and reach 2.1/0.8 dB; 60 ms 16 kbit/s 24 kHz stereo quiet speech:
native reaches 2.96/3.16 dB, pinned C capped at wideband 1.46 dB on channel 0). Silence keeps its 1-LSB bound. Every other absolute gate is unchanged. The finish verifier
reconstructs every requested cell and recomputes each C-relative verdict.

The 1,728-cell public Hybrid/Auto matrix (`hybrid-N` shards) has an approved
**per-region C-relative gate**. The test replays each cell's exact per-frame
requests (`FORCE_MODE`, `BITRATE`, `BANDWIDTH`, CBR) through the pinned C
encoder on the same int16 input and decodes with pinned C at its declared delay
(Fs/400 + Fs/250); no frozen table is used. A region passes on the unchanged bar
(SNR > 3 dB, or zero error on a region with signal; digitally silent regions
RMS error <= 1 LSB). Where pinned C meets
that bar it applies unchanged; only where C also misses it does native pass by
being not worse than C (SNR >= C, or RMS error <= C). Each region prints one
`public hybrid C-RELATIVE` line with both numbers, C's absolute verdict, the
basis and the result; `qualification_ci.py` recomputes every verdict, retains
them as `hybrid_region_gates` and the platform comparison recomputes them again.

`--diagnostic` permits legacy individual WAV paths but cannot
supply strict build/media evidence. The optional transient WAV remains diagnostic,
not a substitute for speech and music. Ordinary `qualification_completion` adds
<=1-LSB encoded-silence coverage with feature-aware constructors.

## Platform and performance evidence

Each report records actual OS/release/architecture/Python and total wall time.
That time includes process setup, JSON IPC and C: **not** a native throughput
benchmark. Codec throughput and memory budget are explicitly unverified. Record
release-profile per-frame encode/decode latency, real-time factor, peak RSS,
CPU/model, toolchain and source/image identities separately before making a
performance claim. Shared debug-worker timing is not a release budget.

Ubuntu/macOS/Windows selection in `clippier.toml` is intended coverage, not proof
those runners executed. Local Linux reports make no other-OS, ARM, hardware,
perceptual or general Opus-conformance claim.

Proposed CI wiring (coordinator-owned, not implemented here): retain ordinary
feature/platform Cargo jobs with fixed fixtures; add an explicitly opted-in job
that provisions reviewed media, builds both release images with coherent receipt,
runs harness tests and strict matrix, and uploads JSON/provenance even on failure.
Keep it separate from normal tests' C-free contract. Do not add a passing skip for
missing media or unexecuted platforms. Preserve high-rate cases and strict
2457-sample integration duration checks in product jobs.

## Offline release performance runner

`examples/qualification_performance.rs` measures codec calls in-process, without
C, subprocess/JSON work inside the timers, media files, network or floating-point
signal synthesis. PCM is exact integer-origin LCG data (seed 2457, signed i16
scaled by the binary factor 1/131072). It is a reproducible workload, **not**
speech/music quality evidence. Ten warm-up frames precede measured frames.
Standard 20-ms cases are CELT mono/stereo at 128k, CELT stereo at 256k, SILK
16-kHz mono at 128k, hybrid stereo at 128k and Auto stereo at 128k. Unsupported
features fail explicitly; use the default/full-feature release image for all six.
Eight additional practical-rate CELT, SILK, hybrid and Auto cases exercise the
currently public supported envelope. The runner requires at least two repetitions;
these timing workloads do not qualify low-rate transitions or release guards.

The receipt helper captures source identities around the actual allocated build
and obtains the executable from Cargo's artifact record:

```sh
python3 -B packages/opus_native/test_runner/src/qualification_build.py \
  --kind performance --target-directory "$PERFORMANCE_TARGET" \
  --receipt "$PERFORMANCE_RECEIPT"
```

After a granted build slot, capture source identity around this actual build:

```sh
CARGO_BUILD_JOBS=2 cargo build --locked --offline --release \
  -p moosicbox_opus_native_test_runner --example qualification_performance
```

Supply a separate local receipt (not a quality-matrix receipt):

```json
{
  "schema": "moosicbox.opus.performance-build.v1",
  "source_before_sha256": "<qualification_matrix.native_source_identity before build>",
  "source_after_sha256": "<same identity after build>",
  "executable_sha256": "<exact release image SHA-256>",
  "profile": "release",
  "command": "<exact actual build command>",
  "rustc_version": "<actual rustc -Vv output>"
}
```

```sh
python3 -B packages/opus_native/test_runner/src/qualification_performance.py \
  --executable "$PERFORMANCE_RELEASE_IMAGE" --build-receipt "$PERFORMANCE_RECEIPT" \
  --frames 500 --repetitions 2 --timeout-seconds 300 --output "$PERFORMANCE_REPORT"
```

Every case uses a fresh child. Report includes per-case encode/decode total,
median, p95 and max nanoseconds, frames/s and audio real-time multiple, actual
CPU/OS, source/image/toolchain identities and deterministic input/packet/PCM
SHA-256. Repeat hashes must agree. The executable rejects debug-assertions builds;
the receipt records release profile (a local observation, not signed attestation).
Linux/macOS `wait4` gives this exact child's peak RSS, normalized to bytes; it
includes the codec, timing arrays, executable/runtime and harness, not isolated
codec allocation. Other platforms report peak memory unavailable, never zero or
invented evidence. Whole-process wall time is separate from codec-only timings.
Timeouts, changed source/image, bad duration or nondeterminism fail and retain a
partial report. No hardware-independent performance budget is asserted. Other OS
execution and CI success remain unverified until actual runs occur.

## Explicit CI media provisioning implementation

The offline default copies only already-reviewed media into a new exclusive
destination and verifies both ends:

```sh
python3 -B packages/opus_native/test_runner/src/qualification_provision.py \
  --source-directory "$APPROVED_MEDIA_ARTIFACT" --destination "$NEW_MEDIA_DIRECTORY"
```

An explicitly opted-in CI job can instead fetch the manifest-pinned speech URL
and an operator-supplied HTTPS location of the exact reviewed music WAV:

```sh
python3 -B packages/opus_native/test_runner/src/qualification_provision.py \
  --download --music-wav-url "$APPROVED_PINNED_MUSIC_WAV_URL" \
  --destination "$NEW_MEDIA_DIRECTORY"
```

Whole-file sizes, SHA-256 and WAV formats are checked before publication. A
missing URL, missing artifact, wrong bytes, HTTP downgrade or existing destination
fails, not skips. No download or upload was performed to implement this tool.
The derived music WAV has no claimed public hosting URL; an approved artifact
location is still required. Do not substitute the MP3 or silently transcode a
new WAV. The dedicated `.github/workflows/opus-native-qualification.yml` and
`src/qualification_ci.py` now provide fail-closed platform execution and artifact
comparison. Workflow implementation is not evidence of a successful platform run:
remote execution still requires separate authorization and reviewed hosted media.
The existing fixed oracle is not rebuilt, modified or used by the performance tool.

## Intended-support ledger and acceptance boundaries

Run the offline inventory without codec launches:

```sh
python3 -B packages/opus_native/test_runner/src/qualification_matrix_ledger.py \
  --media-directory "$REVIEWED_MEDIA" --output "$SUPPORT_LEDGER"
```

It records 88 requested public roundtrip cells (five rates, two layouts,
mode-legal durations), 31 real-media public-constructor requests, 36 encoded
silence cells, the 14 default public-envelope performance cases and two explicitly
unsupported SILK performance candidates. The SILK internal matrix is a separate
192-cell inventory. Actual runner AST loop metadata and function hashes expose
coverage drift. The ledger is **not** a passing report: unsupported requests stay
failures; internal test-only construction is not public-constructor acceptance.
Frozen cases, gain/replay, decode, long-stream and adversarial requirements retain
runner metadata as well. The normal Cargo feature/platform and product duration
checks remain separate required evidence, not satisfied by inventory generation.

At inspection on 2026-10-25 the manifest-pinned speech/music files were available
and hash/format verified in the explicit local directory
`/tmp/opus-complete-oracle-20261020`. No pinned files were missing there; this is
not a durable CI location or permission to publish. Reviewed fullband speech and
additional rate/layout/level variants remain absent if broader public support is
claimed. An approved remotely provisioned exact music-WAV artifact location is
still needed for CI; never substitute a new transcode or arbitrary current media.

Performance now reports `measurement_complete` separately from
`performance_accepted`. Acceptance requires every default public case at least
twice, identical input/packet/PCM hashes, source/image stability, valid integer
latency statistics, and **both total encode and total decode <= audio duration**
(at least 1x real time). Missing cases, malformed/nonfinite timing, slower phases
or candidate-only coverage fail and return nonzero. Median/p95/max remain explicit
observations; no prior numerical headroom promise is inferred. Proposed future
headroom policy, requiring explicit approval: >=2x for each phase and p95 <= one
frame duration. That proposal is not enforced or claimed as existing acceptance.

Only that steady-state benchmark is a blocking realtime requirement. Cold start
(`qualification_performance CASE cold`: fresh-encoder construction, a 320 ms
silence-then-attack clip and `finish()`) is measured for every case and
repetition and recorded under `cold_start` with `blocking: false`, listing any
case slower than its audio. Its timings or failures never change
`performance_accepted`; the finish verifier only requires the record to exist.

Raw `wait4` peak RSS may retain a pre-exec launch footprint; identical RSS across
all cases can be dominated by that floor. It is the measured child high-water
mark, **not isolated codec allocation or a verified codec-memory budget**. Local
throughput acceptance says nothing about another CPU/OS, quality or CI success.
The historical 50-frame r3 report completed 28 measurements but its minimum
encode multiple was about 0.1223x: it is not real-time acceptance. A current-source
coherent release receipt and fresh run remain necessary after any codec changes.

## Explicit CELT: the libopus encoder, bit-exact

`Encoder::new` (explicit CELT) codes through the port of pinned libopus's Opus
layer (`src/encoder/fix.rs`: `opus_encode_native`/`opus_encode_frame_native`) over
the port of its fixed-point CELT encoder (`src/encoder/celt/fix`:
`celt_encode_with_ec` with transient/tone/TF/spreading/dynalloc/trim analysis, the
pitch pre-filter, the forward MDCT, energy quantization, allocation and PVQ). It is
libopus `opus_encode` at `OPUS_APPLICATION_RESTRICTED_LOWDELAY`, CBR at the
requested bitrate and complexity 9, on the input rounded to 16 bits
(`FLOAT2INT16`): every packet is byte-identical to pinned C's, with libopus's
`Fs/400` lookahead, its mono/stereo and bandwidth decisions, its 40..120 ms
multi-frame packets and its TOC-only packets at budgets too small to code. There
is no native deviation. `celt_encoder_matches_pinned_c` (`celt_oracle.c`, 18
cases) and `opus_encoder_matches_pinned_c` (`fix_oracle.c`, 27 cases including
Hybrid and SILK frames) check the ports against the pinned archive; the probe
streams of `celt_all_rates_and_channels_match_common_packet_and_pcm_baselines`
and the 2-minute stream equal pinned C `opus_encode` packet for packet.

## Hybrid and Auto: the libopus encoder with strict modes

`Encoder::new_hybrid` and `Encoder::new_auto` code through the same port at
`OPUS_APPLICATION_AUDIO`, CBR, complexity 9, with libopus's `Fs/400 + Fs/250`
lookahead (312 samples at 48 kHz): forced hybrid at fullband (superwideband at
24 kHz), or libopus's automatic mode, bandwidth, stereo and SILK internal-rate
decisions (`silk_control_encoder`, with the variable low-pass of internal-rate
transitions and the redundant frames of mode and bandwidth switches).
`set_control` on Auto maps to libopus's force-mode, bitrate and bandwidth
controls. The probe stream of `hybrid_stream_matches_common_native_regression_baseline`
equals pinned C `opus_encode` packet for packet. `opus_encoder_matches_pinned_c`
(`fix_oracle.c`, 38 cases) covers SILK internal-rate switches, packet-size
changes and Auto with changing bitrates.

Approved departures, as hooks in `fix.rs`: strict forced modes
(`set_strict_mode`: forced hybrid is never demoted to SILK and forced SILK never
promoted to hybrid or demoted to CELT; the public constructors also keep their
15 kbit/s hybrid floor), and digital-silence coding per mode
(`set_silence_coding`: SILK-only frames take the native 1-LSB gate, hybrid
frames drop their SILK gain on the first silent frame and code stereo mid-only
from the second). Float input is rounded to 16 bits to nearest, ties away from
zero, as the native SILK path and the qualification references convert it.

The native CELT frame encoder, the practical hybrid trial grids and the
adaptive Auto engine are removed.

## SILK encoder core and its native deviations

`Encoder::new_silk` codes 8..48 kHz input through the Opus layer port
(`src/encoder/fix.rs`: `opus_encode` at `OPUS_APPLICATION_AUDIO`, CBR, complexity 9,
the mode forced to SILK and held there by strict mode, capped at wideband) over the
port of pinned libopus's fixed-point SILK encoder (`src/encoder/silk/fix`: `silk_Encode` with its
input resampler (copy, or AR2 + FIR down to the internal rate), mid/side prediction, VAD, bit reservoir, 10..60 ms SILK packets with
conditional coding, and `silk_encode_frame_FIX` with pitch, noise shaping, LPC/NLSF,
LTP, gain processing, CBR rate control and `NSQ_del_dec`), at
libopus's internal rate (its automatic bandwidth: narrowband below its 9 kbit/s
equivalent-rate threshold, otherwise the input's bandwidth up to wideband, with
`opus_encode_frame_native`'s internal-rate limits), plus libopus's 3 Hz `dc_reject`, CBR packet sizing, trailing-zero stripping and its
concealment frame (TOC and one zero byte) for a SILK frame that busts its budget.
80/100/120 ms packets are split and framed as libopus does (2 x 40, 5 x 20, 2 x 60,
with `encode_multiframe_packet`'s per-frame budgets). The approved deviations below
are hooks of the port (`src/encoder/fix_departures.rs`, ranked with a decoder that
follows the sent stream); explicit SILK and Auto's SILK packets take them. The native
SILK search encoder is removed. `public_silk_core_packets_match_c`,
`public_silk_core_media_packets_match_c` (two seconds of reviewed speech and music
with flush packets at 20..120 ms, 21 kbit/s 60/120 ms, stereo below libopus's
mono-stream threshold, rates near the full-bandwidth floor, and one second of 12/16 kHz
input narrowed to 8 kHz near the floors and of resampled 24/48 kHz input, at
10..120 ms) and `public_silk_core_stereo_tone_into_silence_matches_c` check that its
Opus packets equal pinned C's byte for byte wherever no deviation below applies, at
every input rate. The reference is forced SILK, CBR, capped at wideband
(`OPUS_SET_MAX_BANDWIDTH`). The cap exists only because libopus would otherwise
widen forced SILK at 24/48 kHz input to Hybrid; explicit native SILK never changes
mode. The native encoder's output bandwidth for 24/48 kHz SILK is wideband (16 kHz
internal rate), the same as the capped C reference's. Approved native deviations:

* **Digital silence.** A frame whose coded window is digital silence (its input and
  the previous frame's input are all zero; the coded frame lags the input by the
  5 ms shaping lookahead) may drop its first gain as
  far as the decoder allows (16 steps; libopus: 4) and codes stereo as mid-only at
  once, so encoded silence decodes within one LSB (libopus reaches two).
* **Stereo layout ranking.** Where libopus's rate rule codes stereo input as a mono
  stream, a full-width stereo stream is coded too and kept when the downmix misses
  3 dB on a channel and stereo is no worse on either channel. A full-width stream
  that does not fit is no candidate; every other frame that busts its budget
  becomes libopus's concealment frame, as in libopus. The encoder reports which
  packets took the ranked stereo stream; `public_silk_core_media_packets_match_c`
  requires exactly the seventeen expected music streams (16 kbit/s stereo at 20..60
  ms at every input rate, and 10 ms at 8 kHz) to rank. After a ranked
  stereo packet the stream returns to mono through libopus's transition (a
  zero-width stereo frame, or in an 80/100/120 ms packet full-width frames as
  `encode_multiframe_packet` codes them),
  but libopus's multi-frame path then pins its stream to mono for good
  (`force_channels = 1`), while native keeps applying its rate rule and ranking.
  At 24/48 kHz a packet whose two input channels are equal keeps libopus's
  (lossless) downmix without ranking.
* **24/48 kHz mid-only stereo.** For 24/48 kHz stereo input where libopus codes a
  stereo stream, a packet whose stereo frames code only the mid channel (libopus's
  mid-only flag; the decoder rebuilds the side from the coded prediction) is coded
  too. It is kept where it reconstructs no worse on either channel, or where
  libopus's packet busts its budget; the stream keeps its stereo TOC. At low rates
  two channels' frame parameters alone can exceed the packet (24 kbit/s 10 ms
  stereo music busts under 1% of libopus's packets, which the decoder conceals) and
  the side channel's few bits cost more than they return: libopus's stream leaves
  `music/24000/2/10/24000/1` at 3.35/2.21 dB and `music/48000/2/10/24000/1` at
  3.28/2.27 dB, native's at 5.45/5.03 and 5.37/4.95. Streams that differ from
  pinned C: in `public_silk_core_media_packets_match_c`, exactly the 24/48 kHz
  stereo speech streams (equal channels) at 48 kbit/s, 10..120 ms, and 10 ms music
  at 48 kbit/s (`EXPECTED_MID_ONLY`); in the synthetic, speech and media matrices,
  the 24/48 kHz stereo cells where libopus codes a stereo stream. The oracle tests
  compare native's own packets with this layout turned off and list the streams
  that take it. 8/12/16 kHz input and stereo that libopus codes as a mono stream
  never take it.
* **10 ms low-rate stereo.** Below libopus's stereo threshold, 10 ms stereo that
  libopus codes at a 12/16 kHz internal rate keeps libopus's mono stream while the
  input's channels are alike (the downmix keeps 3 dB on both). Where they differ,
  libopus's downmix loses both channels and a full-width stream at 12/16 kHz rarely
  fits the packet, so each packet is coded several ways and the one with the least
  total decoded error is sent: at libopus's rate, the mono stream with and without
  noise shaping; and narrowband, a full-width stream with and without noise shaping
  whose NLSFs weigh rate twice as much. The encoder at the rate not sent keeps coding
  every packet and resets like the decoder (`silk_decoder_set_fs`) when the stream
  switches to it. Offset speech at 16 kbit/s reaches 4.1..5.3 dB per channel (under
  3 dB for the downmix or any one fixed layout).
* **10 ms low-rate stereo at 24/48 kHz.** The same regime codes resampled 24/48
  kHz input, but a departure is sent only for channels within 10 dB of each other
  and only where it gains at least 0.2 dB on both channels over libopus's own mono
  stream: there, smaller per-packet gains turn into losses over the stream
  (unequal-level and noise-like stereo, which then keep libopus's stream).

## Exact 192-case SILK command and serial shards

The case product is speech/music x 8/12/16 kHz x mono/stereo x 10/20/40/60 ms x
16/32 kbit/s per channel x scales 1/0.01. Filters are exact strings such as
`speech/8000/1/10/16000/1`. This executes the public encoder with unchanged
thresholds; it does not establish perceptual certification. (The internal candidate
matrix went with the native SILK search encoder; old internal evidence still
parses, but the command line runs only `--interface public`.)

```sh
python3 -B packages/opus_native/test_runner/src/qualification_silk.py \
  --executable "$PREBUILT_RELEASE_UNIT_TEST_IMAGE" --reference "$FIXED_ORACLE" \
  --media-directory "$REVIEWED_MEDIA" --output-directory "$NEW_EVIDENCE_DIR" \
  --interface public --build-receipt "$RELEASE_UNIT_TEST_RECEIPT" \
  --timeout-seconds 300
```

The exact child command is
`$PREBUILT_RELEASE_UNIT_TEST_IMAGE encoder::silk::public::public_practical_floor_media_matrix --exact --ignored --nocapture`,
with one generated `MOOSICBOX_OPUS_SILK_CASE` and reviewed media/reference env per
child. No Cargo or implicit image discovery occurs. Source/compiler hashes are
runtime observations, not retrospective build receipts.

For serial bounded shards, generate repeated `--cases FILTER` arguments from
`qualification_silk.cases()`, e.g. the 96 entries starting with `speech/`, then
invoke the same output directory with `--resume` for the 96 `music/` entries.
Do not run shards concurrently in one evidence directory. Focused shards return
nonzero until all 192 pass; do not suppress that into full acceptance. Resume
requires identical source/image/reference/media/tool/runner provenance and
revalidates each saved passing log hash, zero exit, exact single-test execution
and single case marker. Changed source needs a new evidence directory;
failures/timeouts retain logs and do not stop later cases. All 192 verified passes
are required for `complete=true`.

## Producing finish evidence

Use a fixed checkout, a provisioned offline Cargo cache and a new bundle directory **outside** the source tree. Each producer builds in a fresh temporary Cargo target and refuses to reuse its output directory. Reserve space for the retained binaries and raw logs. From the workspace root:

```sh
runner=packages/opus_native/test_runner/src
root=/absolute/path/to/new-bundle
python3 -B "$runner/qualification_test_evidence.py" units "$root"
python3 -B "$runner/qualification_test_evidence.py" pipeline "$root"
```

`units` uses the full-suite variant of the unit-shards contract. Each profile must finish every ordinary native library test; ignored tests are listed separately, not counted as passes. `pipeline` executes the required integration targets in both profiles. Both capture the Cargo build command/output, retained executable, named `--list` and `--ignored --list` output, unfiltered suite output, exit status, and source checks around build and execution. `--timeout` bounds each command in seconds. On failure, keep the directory for diagnosis; do not rename a candidate or substitute another run's logs. A final `report.json` is emitted only after the existing section verifier succeeds.

Stage the real performance and public SILK reports under the same root, preserving their logs and paths. Download every hosted native/quality execution artifact for the matching source into a separate directory below `platform/`; a platform comparison summary alone is insufficient. All manifest inputs below are relative to the bundle root:

```sh
python3 -B "$runner/qualification_finish_bundle.py" --root "$root" \
  --performance perf/report.json --public-silk public/report.json \
  --unit-shards units/report.json --pipeline pipeline/report.json \
  --platform-directory platform
python3 -B "$runner/qualification_matrix_acceptance.py" \
  --bundle "$root/finish-bundle.json" --output "$root/finish-verdict.json"
```

The indexer only records paths and hashes; only the final verifier can accept a bundle. Missing, stale, failed or partial evidence is not a pass.

Acceptance remains incomplete: the production default unit run timed out at
200 seconds, and comprehensive public RD, product, public SILK, current-source
debug/release, platform and performance qualification remain pending. The
production 40-cell run took 1059.31 seconds; realtime performance is not proven.
Existing thresholds, frozen expectations, strict duration checks and public
constructor guards remain unchanged.
