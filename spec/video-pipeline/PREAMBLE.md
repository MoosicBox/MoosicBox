# Video Pipeline - Preamble

MoosicBox can describe video (`moosicbox_video_models`, `moosicbox_media_models`'
`VideoCodec` and `StreamFormat`) but cannot decode, process, encode, or package
it: the media spec left "a clear seam for a video decode/render path" and
nothing more. The audio pipeline (`spec/audio-pipeline/`) turns bytes into
packets into PCM into packets into bytes for audio only, and its encoders frame
their own output (Ogg Opus, ADTS AAC), so nothing can put encoded audio next to
video in one container.

The first consumer is **bdvd** (a lossless DVD/Blu-ray library with a web
player), which today transcodes its Matroska archives to a single H.264 + AAC
HLS rendition through libav. It needs, for watching over the internet with
less data:

- an adaptive HLS ladder (several heights and bitrates of one title, a master
  playlist, the player switching with bandwidth, a manual choice),
- Opus audio (about half AAC's bitrate at equal quality), optionally 5.1,
- HEVC and AV1 next to H.264 where encoders and clients allow,
- and no FFmpeg: every stage implemented here, behind traits.

This specification adds a **video pipeline** built like the audio one, the
**containers** both need (Matroska in, fragmented MP4 and HLS out), the **audio
pieces A/V muxing needs** (packet-output encoders with codec-private data, and
decoders for disc audio: AC-3, E-AC-3, DTS, TrueHD, LPCM), and a **transcode
orchestrator** that turns one source into a ladder of HLS renditions.

**Every stage is a trait; the backend is replaceable.** Decoders, encoders,
filters, demuxers, and muxers are nodes behind traits with capability
descriptors and a preference-ordered registry. A backend is MoosicBox's own
code, a hardware API driven directly (NVENC, VA-API), or a third-party
pure-Rust crate **quarantined** in its own adapter crate so it can be rewritten
without touching anything else. An FFmpeg backend would fit the same traits;
none is part of this spec.

## Prerequisites

- Follow MoosicBox coding conventions (BTreeMap/BTreeSet, workspace dependencies,
  `fail-on-warnings`, clippy pedantic/nursery, `_models` pattern)
- `spec/audio-pipeline/` is complete; its runtime and nodes are reused, not
  forked, for every audio path here
- `spec/media/` is complete; its `VideoCodec`/`ContainerFormat` are what the
  pipeline's own types map to at the catalog boundary
- All threads, locks, channels, and timers go through `switchy_thread`,
  `switchy_async`, and `switchy_time`
- Unsafe code only in hardware-API adapter crates (NVENC, VA-API), each block
  with a `// SAFETY:` comment

## Context

- Specs use checkboxes (`- [ ]`) to track progress
- Four-phase workflow: preliminary check → deep analysis → execution → verification
- NO COMPROMISES - halt on any deviation from spec
    - Includes comprehensive test coverage for all business logic
    - Tests must be written alongside implementation, not deferred
    - Both success and failure paths must be tested
- Living documents that evolve during implementation
- After completing a checkbox, 'check' it and add details under it regarding the file/location updated as PROOF

See `video-pipeline/architecture.md` for the design and `video-pipeline/plan.md`
for the current status and what's next to be done.
