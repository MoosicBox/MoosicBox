# Video Pipeline Architecture

## System Overview

One source file becomes an HLS ladder: video rungs (one height and bitrate
each, video only) and audio renditions (one per source track and output
format), all cut at the same segment times.

```
                       ┌─ video packets ─► VideoDecoder ─► Deinterlace/IVTC ─► Tee ─┬─► Scale 1080 ─► VideoEncoder ─┐
Matroska ─► Demuxer ───┤                                  (+ subtitle overlay)       ├─► Scale 720  ─► VideoEncoder ─┤
 (archive)             │                                                             └─► Scale 480  ─► VideoEncoder ─┤
                       │                                                                                             ├─► Fmp4Muxer ─► Segmenter ─► init.mp4 / seg_N.m4s
                       └─ audio packets ─► AudioDecoder ─► ChannelMap ─► Resample ─► PacketEncoder (Opus/AAC) ───────┘   (one per rung / rendition)
                                          (AC-3/DTS/TrueHD/LPCM)    (audio pipeline nodes)                                        │
                                                                                                                                   ▼
                                                                                                         HLS master + media playlists
```

Today (bdvd): one libav process per rendition decodes, filters, encodes H.264
and AAC stereo, and muxes both into one fMP4 per segment. Nothing is shared
between renditions, audio is muxed into each video rendition, and no master
playlist exists.

## Design Goals

### Primary Objectives

- **Trait-based, replaceable backends**: every codec, filter, and container is
  a node behind a trait, chosen from a registry by capability and preference.
- **No FFmpeg**: the stages are MoosicBox code, hardware APIs driven directly,
  or quarantined pure-Rust crates.
- **Deterministic segments**: any segment can be (re)encoded on its own and
  splices with segments from other runs and other rungs.
- **Decode once per ladder**: rungs share demux, decode, and deinterlacing.
- **Separate audio renditions**: heights × audio tracks × codecs do not multiply.

### Secondary Objectives

- **Hardware first where present**: NVENC and VA-API for encoding; software
  encoders as the portable fallback. GPU decode is a later phase.
- **Reusable by MoosicBox itself**: the same containers and HLS writers serve
  MoosicBox's own segmented audio (replacing `files/src/segmented/fmp4.rs`) and,
  later, video sources such as YouTube.

## Design Decisions

### V1. A video runtime beside the audio runtime; A/V meet as packets ✅

- **Decision**: new `moosicbox_video_pipeline` (+ `_models`) with the audio
  pipeline's shape: sync `Source`/`Processor`/`Sink` nodes, `Chain` →
  `Segment` run inline or on `switchy_thread`, in-band events (`Format`,
  `Discontinuity { epoch }`, `EndOfStream`), negotiation that auto-inserts
  converters. Audio keeps using `moosicbox_audio_pipeline` unchanged in shape.
  Both produce `EncodedPacket`-like items with timestamps; the muxer consumes
  both.
- **Rationale**: the audio runtime's `AudioBlock`, `MediaPos` (sample-rate
  clock), and f32-only processing (its D4) are audio-specific. Making it
  generic would churn every audio path that just finished migrating.
- **Alternatives considered**: one generic media runtime (rejected: large
  refactor of a complete spec for no audio benefit); video nodes inside the
  audio crate (rejected: unrelated types in one crate).

### V2. Codec traits, a registry, and quarantined backends ✅

- **Decision**: `moosicbox_video_pipeline` defines `VideoDecoder` (packets →
  frames) and `VideoEncoder` (frames → packets) traits plus `DecoderFactory` /
  `EncoderFactory` with `capabilities()` (codecs, profiles, bit depths, max
  size, hardware or not) and `open(config)`. A `CodecRegistry` holds factories
  and opens the first that accepts a config, in a caller-given preference
  order (bdvd's encoder preference list today). Each backend lives in its own
  crate:
  - own implementations: `moosicbox_video_codec_mpeg2`, later others
  - hardware APIs: `moosicbox_video_encoder_nvenc`, `moosicbox_video_encoder_vaapi`
  - quarantined third-party crates: `moosicbox_video_codec_<codec>_<crate>`,
    e.g. `moosicbox_video_codec_h264_rusty`, `moosicbox_video_encoder_av1_rav1e`
- **Rationale**: user requirement: any backend, swappable, third-party code
  replaceable without touching callers. The adapter crate is the only place a
  third-party type appears.

### V3. Frames: planar, pooled, CPU or device ✅

- **Decision**: `VideoFrame { spec: FrameSpec, storage: FrameStorage, pts:
  Timestamp, duration, field: FieldInfo, epoch }`. `FrameSpec` holds
  pixel format (`Yuv420p`, `Yuv422p`, `Yuv444p`, `Nv12`, 8 or 10 bits),
  width/height, sample aspect ratio, colour info (matrix, range, primaries,
  transfer). `FrameStorage::Cpu(PooledPlanes)` is the processing form;
  `FrameStorage::Device(DeviceFrame)` is an opaque handle a hardware backend
  owns (upload/download through the backend). Filters work on CPU frames; an
  encoder that takes device frames uploads itself.
- **Rationale**: one software path everywhere, with room for zero-copy GPU
  paths later without changing node signatures.

### V4. Time is integer ticks in a rational time base ✅

- **Decision**: `Timestamp { ticks: i64, base: Rational }` with exact rescaling;
  every stream keeps its own base (Matroska's 1 ms or its `TimestampScale`,
  90 kHz for MPEG, 48 kHz for audio) and the muxer writes each track's own
  timescale. Segment boundaries are defined in seconds, mapped per track.
- **Rationale**: disc sources mix 90 kHz, 1 ms, and 1001/30000 rates; floating
  time drifts across resumed runs.

### V5. Deterministic segmentation ✅

- **Decision**: segment `i` covers `[i·S, (i+1)·S)` seconds of output time
  (the final remainder shorter than S/2 merges into the last segment, as bdvd
  does). Every video encoder is configured closed-GOP, no scene-cut keyframes,
  and forced IDR/key frames at each boundary; rungs share boundaries. Audio is
  cut at the first packet starting at or after the boundary, with packet
  durations fixed per codec. `tfdt` is absolute, so a segment from any run
  splices. A run starting at segment `n` seeks to the keyframe before
  `n·S − preroll`, decodes, and drops output before the boundary.
- **Rationale**: on-demand transcoding, seeking, and rung switching all need
  segments that can be produced independently.

### V6. Decode once, fan out to rungs ✅

- **Decision**: a ladder job demuxes, decodes, and deinterlaces once, then a
  `Tee` hands each frame to every active rung's chain (scale → optional
  subtitle overlay → encoder) on its own `switchy_thread`, through bounded
  queues. Rungs can be added to or dropped from a running job at a segment
  boundary. Audio renditions are separate jobs (cheap).
- **Rationale**: decoding (H.264 at 1080p especially) dominates; N rungs must
  not cost N decodes.

### V7. Audio: packet-output encoders and disc-audio decoders in the audio crates ✅

- **Decision**: add to `moosicbox_audio_encoder` packet-output nodes,
  `OpusPacketEncoder` and `AacPacketEncoder`, which emit
  `Data::Packet(EncodedPacket)` with pts/duration and put the codec
  configuration (`OpusHead` fields → `dOps`; AudioSpecificConfig) in
  `FormatInfo.private`. Disc-audio decoders are new crates, each a
  packets → PCM `Processor` behind an `AudioPacketDecoder` factory:
  `moosicbox_audio_codec_lpcm` (own), AC-3/E-AC-3, DTS (core first, then
  extensions), TrueHD/MLP (own or quarantined). `ChannelLayout` gains a channel
  mask form so 5.0, 3.x, 6.1, and 7.1 down-mix correctly.
- **Rationale**: the audio pipeline already resamples, down-mixes, and encodes
  Opus natively; what is missing is packets out, codec config, and decoders
  for formats Symphonia lacks.

### V8. Containers are their own crates ✅

- **Decision**:
  - `moosicbox_matroska`: EBML reader, Matroska demuxer (tracks, codec
    private, SimpleBlock/BlockGroup, lacing, Cues for seeking) as a pipeline
    source per track; a writer later for bdvd's archives.
  - `moosicbox_mp4`: fragmented MP4 writer, one or more tracks; sample
    entries `avc1`/`hvc1`/`av01` (from `avcC`/`hvcC`/`av1C`), `mp4a` (`esds`),
    `Opus` (`dOps`); init segment and `moof`/`mdat` fragments with absolute
    `tfdt`.
  - `moosicbox_hls`: master playlist (`EXT-X-STREAM-INF` with `BANDWIDTH`,
    `AVERAGE-BANDWIDTH`, `RESOLUTION`, `FRAME-RATE`, `CODECS`, `AUDIO`
    group; `EXT-X-MEDIA` audio renditions) and VOD media playlists, plus RFC
    6381 codec strings from the codec-private data.
- **Rationale**: muxing is codec-independent and MoosicBox's own segmented
  audio wants the same writer.

### V9. Hardware APIs are loaded at run time ✅

- **Decision**: NVENC (`libnvidia-encode.so.1`) and VA-API (`libva.so.2`,
  `libva-drm.so.2`) are opened with `dlopen` at factory creation; headers'
  types are declared in the adapter crate. A missing library or device makes
  the factory report no capabilities instead of failing to build or start.
- **Rationale**: builds and CI need no GPU SDK; machines without the GPU just
  fall through the preference list.

### V10. Correctness against references, not against ourselves ✅

- **Decision**: fixtures and reference outputs come from a fixture script
  (external tools allowed there, as in `audio_pipeline/test_fixtures`), checked
  in when small or generated and skipped cleanly when absent. Decoders are
  compared with reference frames (bit-exact where the codec defines it, PSNR
  thresholds otherwise); encoders are checked by decoding their output with
  our decoders and measuring PSNR against the input; containers are checked
  structurally and, in ignored interop tests, by external probes.
- **Rationale**: codec bugs are silent; a second, independent implementation
  is the only good oracle.

### V11. The orchestrator owns no cache ✅

- **Decision**: `moosicbox_transcode` turns a source and a `LadderPlan` into
  segment files through a `SegmentSink` the host provides, from any segment,
  with cancellation and progress. Caching, eviction, and job sharing stay with
  the host (bdvd's `RenditionManager`).
- **Rationale**: bdvd already has a tested cache and job model; MoosicBox's
  own hosts will differ.

## Component Architecture

### New crates

```
packages/video_pipeline/models/   moosicbox_video_pipeline_models   (_models, no I/O)
  Rational, Timestamp, PixelFormat, ColorInfo, FrameSpec, FieldInfo,
  VideoCodec (Mpeg2, H264, Hevc, Vc1, Av1, ...), VideoStreamSpec, CodecConfig
  (avcC/hvcC/av1C/sequence header bytes), EncoderSettings (rate control,
  GOP, profile), Capabilities; From<VideoCodec> for moosicbox_media_models::VideoCodec
  behind a `media-models` feature

packages/video_pipeline/          moosicbox_video_pipeline
  VideoFrame, FramePool, EncodedVideoPacket, Item/Data/StreamEvent,
  Source/Processor/Sink, Chain/Segment, Tee, negotiation + auto converters,
  VideoDecoder/VideoEncoder + factories, CodecRegistry

packages/video_filters/           moosicbox_video_filters
  pixel-format conversion, scale (bicubic/lanczos), deinterlace (bwdif-style),
  IVTC (field match + decimate), crop, bitmap subtitle overlay

packages/video_codec/mpeg2/       moosicbox_video_codec_mpeg2        (own)
packages/video_codec/h264_*/      quarantined decoder adapter(s), native later
packages/video_encoder/nvenc/     moosicbox_video_encoder_nvenc      (H.264/HEVC/AV1)
packages/video_encoder/vaapi/     moosicbox_video_encoder_vaapi      (H.264/HEVC[/AV1])
packages/video_encoder/av1_rav1e/ quarantined software AV1
packages/video_encoder/h264_*/    quarantined software H.264 fallback

packages/matroska/                moosicbox_matroska
packages/mp4/                     moosicbox_mp4
packages/hls/                     moosicbox_hls
packages/audio_codec/{lpcm,ac3,dts,truehd}/  disc-audio decoder nodes
packages/transcode/ (+ models)    moosicbox_transcode   LadderPlan, jobs, SegmentSink
```

### Dependency graph

```
transcode ─► matroska, mp4, hls, video_pipeline, video_filters, audio_pipeline,
             audio_encoder (packet encoders), registry-provided backends
backends  ─► video_pipeline (traits) ─► video_pipeline_models
mp4, hls  ─► video_pipeline_models, audio_pipeline_models (codec config types)
```

Hosts pick backends by enabling features of `moosicbox_transcode`
(`mpeg2`, `h264-rusty`, `nvenc`, `vaapi`, `av1-rav1e`, `ac3`, `dts`, ...).

## Interfaces

```rust
pub trait VideoDecoder: Send {
    fn spec(&self) -> &VideoStreamSpec;
    fn send(&mut self, packet: EncodedVideoPacket) -> Result<()>;
    fn receive(&mut self, pool: &FramePool) -> Result<Option<VideoFrame>>;
    fn flush(&mut self) -> Result<()>;           // end of stream: drain
    fn reset(&mut self);                         // seek: drop state
}

pub trait VideoEncoder: Send {
    fn config(&self) -> &CodecConfig;            // avcC/hvcC/av1C, for the init segment
    fn send(&mut self, frame: VideoFrame, force_key: bool) -> Result<()>;
    fn receive(&mut self) -> Result<Option<EncodedVideoPacket>>;
    fn flush(&mut self) -> Result<()>;
}

pub trait EncoderFactory: Send + Sync {
    fn name(&self) -> &'static str;              // "nvenc-av1", "vaapi-hevc", "rav1e"
    fn capabilities(&self) -> Capabilities;      // empty when unavailable
    fn open(&self, settings: &EncoderSettings) -> Result<Box<dyn VideoEncoder>>;
}
```

Nodes wrap these (`DecodeNode`, `EncodeNode`) so chains stay uniform, the way
the audio pipeline wraps its codecs.

## Testing Strategy

- **Unit**: bit readers, EBML, box writers, tables, transforms (DCT/IDCT
  against reference values), colour conversion, filter kernels.
- **Reference**: decoders vs reference frames; encoders round-tripped through
  our decoders with PSNR floors; packet timing and keyframe placement.
- **Container**: our demuxer reads what our muxer writes; MKV fixtures from bdvd
  archives' structure; fMP4 checked box by box; ignored interop tests with
  external probes and players.
- **Determinism**: two runs from different start segments produce
  byte-identical overlapping segments (same backend); rungs share boundaries.
- **Hardware**: tests skip cleanly when a device or library is absent.

## Performance Targets

Measured on the development machine (8+ cores, RTX 4070 laptop GPU, AMD iGPU):

- MPEG-2 480i decode + deinterlace + 480p encode (hardware): ≥ 4× real time
- H.264 1080p decode (software) feeding a 3-rung NVENC ladder: ≥ 1.5× real time
- First segment of an on-demand rendition ready in ≤ 3 s

## Security Considerations

Demuxers and decoders parse untrusted bytes: no panics on malformed input
(errors instead), bounded allocations from header fields, fuzz targets for
`moosicbox_matroska`, `moosicbox_mp4` (reader used in tests), and each decoder.
