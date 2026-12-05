# moosicbox_opus_native

Pure Rust integer-core Opus audio encoding and decoding (RFC 6716), with explicit supported configuration limits.

## Installation

```toml
[dependencies]
moosicbox_opus_native = "0.5.0"
```

The decoder converts SILK output to the output rate itself, with libopus's
fixed-point resampler.

## Usage

```rust
use moosicbox_opus_native::{Decoder, SampleRate, Channels};

// Create decoder
let mut decoder = Decoder::new(SampleRate::Hz48000, Channels::Stereo)?;

// Decode packet to i16 PCM
let mut output = vec![0i16; 960 * 2]; // 20ms @ 48kHz stereo
let samples = decoder.decode(Some(&packet), &mut output, false)?;
```

Critical public API notes:

- `decode_loss(output, samples_per_channel)` explicitly selects loss duration. CELT, SILK and hybrid concealment, burst recovery and reset have qualified fixed-point C coverage. `decode(None, ...)` uses the previous packet duration; explicit fresh-state loss produces silence.
- `fec=true` supports SILK redundancy and missing-LBRR concealment with bounded fixed-point C coverage, including hybrid-to-CELT transitions. Passing these cases does not establish universal conformance.
- SILK delay reporting: `decoder.algorithmic_delay_samples()` reports the integer resampler's included delay (4/9/12 input-rate samples, converted to the output rate), not wrapper history or container pre-skip.
- `decode_float` converts integer PCM output; `reset_state` reconstructs fresh decoder state.

## Features

- `silk` (default): SILK decoder for speech/narrowband content
- `celt` (default): CELT decoder for music/wideband content
- `hybrid` (default): Combined SILK+CELT decoder mode

## Reference Implementation

This implementation is based on the official Opus reference implementation from Xiph.Org Foundation:

- **Official Repository**: https://gitlab.xiph.org/xiph/opus
- **Commit**: `34bba701ae97c913de719b1f7c10686f62cddb15`
- **License**: BSD 3-Clause
- **Specification**: RFC 6716 - https://datatracker.ietf.org/doc/html/rfc6716

All algorithms are independently implemented based on the RFC 6716 specification, with verification against the reference implementation. See [REFERENCES.md](REFERENCES.md) for detailed source mapping.

## Implementation Status

This is an experimental encoder and decoder, not a production-complete native Opus codec.
Passing unit tests do not establish end-to-end waveform correctness.

* The frozen reference corpus passes exact raw PCM comparisons for all 43 cases
  (19 SILK, 15 CELT, 9 hybrid), including persistent nonzero sequences. These
  bounded results do not establish correctness for arbitrary Opus streams.
* Decoder coverage includes persistent channel/bandwidth changes, SILK FEC,
  short losses, recovery, and nonzero Q8 gain. Current exact comparison tests
  cover the previously failing hybrid-to-CELT FEC/PLC transition and assert actual
  TOCs; mode requests alone do not establish that a transition was exercised.
  This coverage remains bounded, including selected long-duration LBRR cases.
* Hybrid mode switches decode their redundant CELT frames and cross-fade as
  libopus does; SILK, CELT and hybrid packet loss concealment and SILK in-band
  FEC are implemented. The `decoder_sweep` tests compare these paths with the
  pinned C decoder sample for sample.
* Malformed input returns an error, never a panic. The `decoder_fuzz` property
  tests decode arbitrary and mutated packet sequences (with losses, FEC, gain
  changes and resets) and check that no call panics, writes past the samples it
  reports, or publishes partial output on error. Packets whose frames exceed
  RFC 6716's 1275-byte limit are rejected. For a longer run:
  `PROPTEST_CASES=100000 cargo test --release -p moosicbox_opus_native --test decoder_fuzz`.
* `reset_state` reconstructs decoder state while preserving configured Q8 gain.
  `decode_float` converts integer decoder output. The Symphonia adapter preserves
  its existing normalized-float gain contract separately from integer codec gain.
* Native audio encoding is available through `Encoder::new` (CELT), `new_silk`,
  `new_hybrid`, and additive `new_auto` / frame-boundary `set_control` APIs.
  Existing constructors and configuration literals retain their meaning.
  * Like libopus, constructors accept any positive bitrate, clamp it to 300
    kbit/s per channel and to what the selected mode can use, and round it to
    libopus's CBR packet size, the nearest byte (`Encoder::bitrate()` reports
    the effective rate). A zero bitrate or a duration libopus rejects returns
    `Error::InvalidArgument`. Every legal duration (2.5–120 ms) is accepted
    where the mode can code it. As in libopus, CELT and hybrid packets above
    20 ms carry 20 ms frames with libopus's per-frame CBR budget and code 1/3
    framing; frames hold at most 1,275 bytes after the TOC and CBR packets
    of every mode are padded (code 3) to exactly their size, as libopus
    pads. Packets too small to code are libopus's TOC-only PLC packets, with
    its TOC (fullband hybrid, or fullband CELT below 10 ms) and padding.
  * CELT: 8/12/16/24/48 kHz, mono/stereo, 2.5–120 ms, up to 300 kbit/s per
    channel. Encoded bandwidth follows libopus: capped by the input rate
    (narrowband at 8 kHz, wideband at 12/16 kHz, super-wideband at 24 kHz)
    and, at low rates, by libopus's bitrate thresholds. Low-rate (especially
    2.5/5 ms) waveform quality is below the C encoder's.
  * SILK: 8/12/16/24/48 kHz, mono/stereo, 10–120 ms. Bitrate is clamped to
    libopus's 5 kbit/s per channel minimum target (5–128 kbit/s mono,
    10–128 kbit/s stereo) from 20 ms; 10 ms packets need 7.2 kbit/s mono or
    10.4 kbit/s stereo to always hold a native SILK frame. Native quality at
    these floors is below libopus's in several cells. A port of libopus's
    fixed-point SILK encoder codes every input rate at libopus's internal
    rate (resampling as libopus does; at most wideband) and its packets equal
    libopus's forced-SILK, at-most-wideband packets byte for byte, apart from
    the deviations listed in `test_runner/QUALIFICATION.md`.
  * Hybrid: 24/48 kHz, mono/stereo, 10–120 ms, up to 300 kbit/s per channel.
    libopus codes forced hybrid as SILK below a 15 kbit/s packet rate; lower
    requests are raised to that floor (24 kbit/s for 10 ms stereo, the
    smallest packet that always fits two native SILK channels and the CELT
    suffix). Single low-rate hybrid frames may leave a byte unused; the CBR
    padding is then code 3 where libopus fills a code 0 frame. Explicit modes never change mode:
    where libopus silently codes forced SILK/hybrid as CELT or SILK (2.5/5
    ms, hybrid at 8/12/16 kHz), the native constructors return
    `Error::Unsupported`. Practical 32/64 kbit/s endpoints and 40/48/96
    kbit/s intermediate rates have independent C waveform and
    synthetic/real-media quality coverage.
  * Auto: within 24/48 kHz, 10/20 ms and at least 32 kbit/s, a fixed 384-sample
    lookahead adaptive encoder supports Fullband CELT/hybrid and Wideband SILK
    controls with qualified transition scheduling. Already-active stereo Hybrid
    supports steady 32–128 kbit/s controls; low-budget mode entry/departure
    remains rejected. Initial low-rate Auto selects CELT. Elsewhere (8/12/16 kHz
    input, 2.5/5 ms, 40–120 ms, or below 32 kbit/s) Auto picks a fixed mode with libopus's
    SILK/CELT threshold: SILK at low rates (wideband SILK at 24/48 kHz, where
    libopus would code hybrid, because native SILK measures better than native
    hybrid there), band-limited CELT above them and below SILK's floor;
    `set_control` then rejects changes. Native low-rate SILK, hybrid and CELT
    are measurably below libopus's waveform SNR in several of these cells, and
    low-rate SILK/hybrid encoding is far slower than real time.
  * Query `lookahead()` and consume every packet returned by `finish()`.
    Voiced SILK and bounded rate-pressure quantization are implemented; real-media
    quality, all rate-control corners and broad perceptual acceptance remain unfinished.
* `multistream` composes validated mono/stereo streams with explicit channel maps,
  self-delimited framing, shared timing, reset and gain. Framing/routing
  interoperability passes; expanded exact waveform checks remain separate acceptance gates.
* `moosicbox_opus` offers explicit native selection, with libopus retained as its
  compatibility default. Native selection never silently falls back to C.
  Container logic belongs to `moosicbox_ogg_opus`, not the codec.
* Public product tests cover chained logical streams, 3/6/8-channel routing,
  arbitrary PCM chunks, terminal output errors, seeking, and exact 2457-sample
  trimming. Hardware playback and cross-platform execution are not established by these tests.

## Qualification through ordinary Cargo tests

`cargo test -p moosicbox_opus_native` runs the native qualification tests without
Python, subprocess orchestration, a C compiler, downloads, audio devices, or a
separate qualification workflow. The existing build-and-test pipeline selects
Ubuntu, macOS and Windows through this package's `clippier.toml`; that selection
is intended coverage, not evidence those runners have executed successfully.
Codec tests have no OS-specific expected values or OS exclusions. Feature gates
only reflect which codec implementations are enabled.

* `qualification_frozen` compares all 43 existing pinned fixed-point C cases
  (58 packets, 39,040 interleaved samples) to exact checked-in raw PCM, including
  persistent decoder sequences. No compensation or sample tolerance is applied.
* `qualification_regression` reuses the optional probe's integer-origin signal
  and malformed corpus, asserting common checked-in packet/PCM fingerprints for
  all five rates and both channel layouts, SILK/hybrid, and a two-minute CELT
  stream. Length-delimited packets and little-endian PCM are platform-neutral.
  These fingerprints are **native regression baselines captured on Linux x86_64**,
  not an independent C oracle, collision-resistant attestation, or perceptual
  quality proof. The native baseline update was explicitly approved on
  2026-10-24 after independent pinned-C validation and a source-stable repeat
  matched all 55 recorded files across 13 streams byte-for-byte. The reviewed
  normal frozen and regression suites passed locally on Linux x86_64; intended
  macOS/Windows coverage remains unverified. Frozen C expectations are unchanged.
  Tests never regenerate expectations. The optional probe prints read-only diagnostic
  fingerprints for deliberately requested capture/review after source settlement.
  Differences must be investigated, not automatically blessed.
* `qualification_completion` exercises deterministic malformed packets, output
  canaries, loss duration, reset and reconstruction reproducibility.

For focused execution use
`cargo test -p moosicbox_opus_native --test qualification_frozen --test qualification_regression --test qualification_completion`.
The optional `qualification_probe` example remains a local timing/file diagnostic;
normal tests do not launch it or require a custom workflow or script. Live pinned
C comparisons remain explicit opt-in tests and are distinct from checked-in
regression coverage. Local Linux execution cannot establish macOS/Windows, ARM,
audio-hardware, general Opus conformance or broad speech/music quality acceptance.

Use the [unpublished feedback runner](test_runner/README.md) for the current
mode-validated corpus, exact raw PCM comparisons, persistent sequences, and
reproducible failures. Its strict command returns nonzero while parity gaps
remain. Diagnostic collection success is not codec acceptance.

The documents under `spec/opus-native/` and `spec/opus/` are historical research.
Their phase-completion and production-readiness claims are not current evidence
or required architecture. Correctness is established by reproducible tests,
independent reference comparisons, and actual MoosicBox integration behavior.

## Acknowledgments

This implementation references the official Opus codec from Xiph.Org Foundation:

- Repository: https://gitlab.xiph.org/xiph/opus
- License: BSD 3-Clause
- Copyright: Xiph.Org Foundation

All algorithms were independently implemented based on RFC 6716 specification, with verification against the reference implementation for bit-exactness.

## License

See workspace LICENSE file.
