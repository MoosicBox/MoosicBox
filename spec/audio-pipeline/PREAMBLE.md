# Unified Audio Pipeline - Preamble

MoosicBox currently moves audio through at least eleven separately assembled
pipelines (HTTP transcode, local playback, local "quality" re-encode, tunnel
transcode, visualization, size estimation, silence, conversion, download, ...).
They share no common runtime: there are three decode loops (`audio_decoder`
push, `audio_decoder::unsync` pull, and a copy in `player::symphonia`), three
sink traits that every encoder implements (`AudioDecode`, `AudioWrite`,
`AudioEncoder`), two encoder crates, two Opus encoders, two Ogg writers, three
async→sync `MediaSource` adapters, four independent resampler instantiation
sites, and a dozen error types. Most paths are blocking-in-async, unbounded in
memory, unobservable, and unable to seek or pause without tearing the whole
chain down. Server transcodes do not stream at all: the HTTP response waits for
the entire encode to finish (`files/src/files/track.rs:784-817`).

This specification replaces all of them with **one audio pipeline
architecture** (`moosicbox_audio_pipeline`) that every audio path in the
workspace is built from: a typed, segmented signal chain
(bytes → packets → PCM → packets → bytes) with bounded queues, in-band stream
events, epoch-based seek/flush, format negotiation, zero-cost-when-unused taps
at every edge, built-in per-node metrics, and a single async control handle.
Codecs, devices, and byte transports become pluggable nodes behind that one
architecture instead of each owning its own loop.

The work is implemented as a new core crate plus a `_models` crate, then a
staged migration of existing crates (`audio_decoder`, `audio_encoder`,
`audio_output`, `stream_utils`, `files`, `player`, `tunnel_sender`,
`library/music_api`, `aconverter`) onto it. Each migration phase keeps the
workspace building and behaviorally equivalent (or strictly better, with
regression tests for every known bug fixed), and the legacy APIs are removed only
after their last caller is gone.

## Prerequisites

- Follow MoosicBox coding conventions (BTreeMap/BTreeSet, workspace dependencies,
  `fail-on-warnings`, clippy pedantic/nursery, `_models` pattern)
- All threads, locks, channels, and timers go through `switchy_thread`,
  `switchy_async`, and `switchy_time` so the entire pipeline runs under the
  deterministic simulator (`simvar`)
- Familiarity with symphonia 0.6 (`FormatReader`, `Decoder`, `GenericAudioBuffer`)

## Context

- Specs use checkboxes (`- [ ]`) to track progress
- Four-phase workflow: preliminary check → deep analysis → execution → verification
- NO COMPROMISES - halt on any deviation from spec
    - Includes comprehensive test coverage for all business logic
    - Tests must be written alongside implementation, not deferred
    - Both success and failure paths must be tested
- Living documents that evolve during implementation
- After completing a checkbox, 'check' it and add details under it regarding the file/location updated as PROOF

See `audio-pipeline/architecture.md` for the design and `audio-pipeline/plan.md`
for the current status and what's next to be done.
