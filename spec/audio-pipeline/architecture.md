# Unified Audio Pipeline - Architecture

## 1. Current State (what this replaces)

Survey of the workspace as of commit `088421f11`. Every row is a separately
hand-assembled pipeline with its own threading, buffering, and error handling.

| #   | Pipeline                                 | Assembled in                                   | Threading / buffering                                                         |
| --- | ---------------------------------------- | ---------------------------------------------- | ----------------------------------------------------------------------------- |
| P1  | HTTP passthrough (local file)            | `files/src/files/track.rs:899`                 | task → `flume::bounded(1)` → HTTP (fine)                                      |
| P2  | HTTP passthrough (remote URL)            | `files/src/files/track.rs:983`                 | async HTTP stream (fine)                                                      |
| P3  | HTTP transcode                           | `files/src/files/track.rs:634-817`             | one `spawn_blocking` decode+encode, **awaited to completion**, unbounded `ByteWriter` |
| P4  | Silence                                  | `files/src/files/track.rs:362`                 | fire-and-forget `spawn_blocking`, errors lost                                 |
| P5  | Waveform visualization                   | `files/src/files/track.rs:1232`                | task + `spawn_blocking` + `TrackBytesMediaSource` (seek panics)               |
| P6  | Size estimation                          | `library/music_api/src/lib.rs:669-735`         | **full transcode** per (track, format) just to count bytes                    |
| P7  | Tunnel transcode                         | `tunnel_sender/src/sender.rs:1351-1603`        | duplicate of P3 via `encode_*_stream` / `player::symphonia`                   |
| P8  | aconverter                               | `aconverter/src/main.rs:142`                   | P3                                                                            |
| P9  | downloader                               | `downloader/src/lib.rs:1001`                   | P1/P2 + blocking `std::fs` in async                                           |
| P10 | Local playback                           | `player/src/local.rs:128`                      | `spawn_blocking` decode for whole track → 30 s SPSC ring → CPAL               |
| P11 | Local "quality" transcode                | `player/src/lib.rs:1657` + `signal_chain.rs`   | decode → encode → **decode again**, extra `std::thread`, unbounded flume      |

### 1.1 Structural problems

1. **Three decode loops**: `audio_decoder::decode*` (push), `audio_decoder::unsync`
   (pull, unbounded, no cancellation, different `ResetRequired` policy),
   `player::symphonia` (copy of the push loop). Return codes are magic `i32`s;
   EOF detection compares an error message string.
2. **Three sink traits** (`AudioDecode`, `AudioWrite`, `AudioEncoder`). Every
   encoder implements all three; `AudioWrite` mixes data plane (`write`) with
   control plane (volume, progress callback, `handle()`), so UPnP implements it
   with `unimplemented!()`.
3. **Two encoder crates** (`audio_encoder` = low-level codec calls,
   `audio_output::encoder` = product layer), two Opus encoders, two Ogg writers,
   the FLAC "encoder" emits a full `fLaC` stream per input batch (concatenated
   streams), AAC/MP3/FLAC hardcode 44.1 kHz stereo and reject other channel counts.
4. **Resampling duplicated four times** (each encoder, `AudioOutput`,
   `SignalChainStep`), each with its own lazy-init logic. No channel remapping
   anywhere (mono input fails).
5. **Three async→sync `MediaSource` adapters** (`ByteStreamSource`,
   `StreamableFileAsync`, `TrackBytesMediaSource`) plus `RemoteByteStream`;
   blocking `recv().unwrap()` in `Read`, seek panics or silently misbehaves,
   can hang forever on mid-stream HTTP errors.
6. **No backpressure / unbounded memory**: `ByteWriter` is unbounded and cannot
   carry errors (worked around with side channels and `filter_map(Result::ok)`).
7. **Control = rebuild the world**: pause, resume, and seek tear down the decoder,
   the HTTP fetch, and the CPAL stream; `AudioCommand::Seek`/`Flush` are stubs;
   a 10 s pre-buffer adds startup/seek latency; no gapless.
8. **Wrong progress after resampled seek** (seek offset in source rate, position
   divided by device rate); two parallel consumed-sample counters.
9. **Realtime-unsafe CPAL callback**: `RwLock`, `log::debug!`, and a user closure
   that takes `playback.read()` on the audio thread.
10. **Zero observability**: no metrics, no way to see buffer fill, underruns,
    per-stage cost, negotiated formats, or to tap the audio at any point.
    Visualization is a separate offline full decode.
11. **Encoder dispatch copy-pasted** as `cfg` ladders with `panic!("No encoder-x
    feature")` in five places; three Opus backend enums.

## 2. System Overview

One architecture, one vocabulary, every path:

```
            ┌──────────── control plane: PipelineHandle (async + blocking API) ───────────┐
            │   seek / pause / resume / stop / set_param / insert / remove / tap / stats   │
            └───────┬──────────────────┬─────────────────────┬─────────────────────┬───────┘
                    │ commands          │ commands            │ commands            │ events
                    ▼                   ▼                     ▼                     ▲
 ┌─────────── Segment A (async) ─┐ ┌──── Segment B (blocking thread) ────────┐ ┌── Segment C ──┐
 │ ByteSource ─▶ (read-ahead)    │═│▶ Demux ─▶ Decode ─▶ Resample ─▶ Gain ─▶ │═│▶ Sink        │
 │  file/http/memory/cache       │Q│  packets    PCM        PCM        PCM   │Q│ cpal / bytes  │
 └───────────────────────────────┘ └────────────▲──────────▲─────────▲─────┘ └───────────────┘
                                                 │          │         │
                                          taps (bytes / packets / PCM) at any edge
                                          per-node stats (atomics) everywhere
```

- **Edges are typed** by `PortKind`: `Bytes`, `Packets`, `Pcm`.
- **Nodes** are `Source`, `Processor`, or `Sink`, and declare their port kinds.
- **Segments** are linear runs of nodes executed synchronously on one executor
  (a blocking thread, an async task, or inline in the consumer). Inside a segment
  data moves by direct calls: no channels, no locks, no copies.
- **Queues** (`Q`) are the only cross-thread hand-off: bounded, measured in
  bytes or frames, epoch-aware, observable, with blocking and async ends.
- **Items** carry data plus **in-band events** (`FormatChanged`,
  `Discontinuity`, `TrackBoundary`, `EndOfStream`) so that format changes,
  seeks, and gapless transitions are sample-accurate and ordered with the data.
- **Control** travels out of band (commands into each segment, checked between
  blocks); its _effects_ travel in band (epochs and events).

### 2.1 Every existing pipeline expressed in the new model

| Today | New composition |
| --- | --- |
| P1/P2 passthrough | `FileSource \| HttpRangeSource` → `ByteStreamSink` (single async segment, range-aware) |
| P3/P7/P8 transcode | `ByteSource` ⇒ `Demux → Decode → [Resample/ChannelMap auto-inserted] → Encode → Mux` ⇒ `ByteStreamSink` (streams immediately) |
| P4 silence | `SilenceSource(duration, spec)` → `Encode → Mux` → `ByteStreamSink` |
| P5 visualization | decode chain → `WaveformAnalyzer` sink (or tap on a live chain) |
| P6 size | estimate from codec params; exact size captured by a `ByteCounter` tap whenever a full transcode completes |
| P10 playback | `PlaybackSession`: `Sequencer(track sources)` ⇒ `Decode chain` ⇒ `Resample → ChannelMap → Gain` ⇒ `RtRingSink(cpal)` |
| P11 quality playback | `Decode → Encode → Decode` processors in one segment (packets direct, no bytes, no extra thread, seekable), for any source |

## 3. Design Goals

### 3.1 Primary

1. **One architecture**: every decode, transform, encode, and device or byte
   output path in the workspace is a pipeline built with this crate. There is no
   second decode loop and no second sink trait.
2. **Streaming and bounded**: first output byte or sample is produced
   in time proportional to one block, not one track. Memory is
   O(sum of queue capacities), independent of track length.
3. **Async-native control, sync-native DSP**: codecs and DSP run as plain
   synchronous code (they are CPU-bound and symphonia is `Read`-based). Every
   boundary to the outside world (HTTP bodies, network sources, control, taps)
   is async. No blocking calls on async workers, ever.
4. **Observability by construction**: every node and queue reports metrics,
   every edge is tappable, the negotiated graph is describable/serializable,
   and every control action and anomaly is an event.
5. **Transform at arbitrary points**: processors can be inserted at build
   time anywhere in the chain, and hot-inserted, removed, replaced, or bypassed at
   runtime at block boundaries (Phase 4).
6. **Correct control**: seek, pause, resume, volume, stop, next track are
   O(queue flush) operations, not rebuilds. Gapless by default.
7. **Deterministic testability**: the full pipeline (including a simulated
   clocked audio device) runs under `simvar` with reproducible seeds.

### 3.2 Secondary

- Zero steady-state allocation per block (buffer pools).
- Zero cost for unused taps (one relaxed atomic load per edge per block).
- Realtime-safe device callback (no locks, no allocation, no logging, no user code).
- Single error type with node attribution; recoverable decode errors counted
  instead of logged-and-forgotten.
- Single codec registry replacing all `cfg` match ladders.
- Bit-transparency for ≤24-bit integer sources when no processor alters samples.

### 3.3 Non-goals

- A general-purpose DAW graph scheduler (arbitrary cycles, sample-accurate
  automation lanes). The topology is linear segments joined by `Tee` (fan-out)
  and `Mix` (fan-in) nodes, which covers every MoosicBox use case.
- Replacing `gpipe` / generic-pipelines (unrelated CI workflow tool).
- Replacing tag/metadata scanning (`audiotags`/`lofty`) in this spec; a
  symphonia-based `probe()` is provided and scan migration is a follow-up.
- UPnP rendering. UPnP is a remote renderer, not a local sink; it keeps
  consuming HTTP URLs (which are themselves pipelines) and stops pretending to
  be an `AudioWrite`.

## 4. Crate Layout

```
packages/audio_pipeline/models   moosicbox_audio_pipeline_models   (leaf, serde types only)
packages/audio_pipeline          moosicbox_audio_pipeline          (core runtime + built-in DSP)
packages/audio_decoder           moosicbox_audio_decoder           (symphonia demux/decode nodes, probe)      [refactored]
packages/audio_encoder           moosicbox_audio_encoder           (ALL encoders + muxers + codec registry)    [refactored; absorbs audio_output::encoder]
packages/audio_output            moosicbox_audio_output            (device sinks: cpal, device scanning)       [refactored; loses encoder/, AudioWrite]
packages/stream_utils             moosicbox_stream_utils            (HttpRangeSource, byte-stream helpers)      [refactored]
packages/resampler               moosicbox_resampler               (unchanged algorithm; wrapped by Resample node)
```

Dependency direction (no cycles, `_models` is the leaf):

```
audio_pipeline_models ◀── audio_pipeline ◀── audio_decoder ─┐
        ▲                       ▲      ◀── audio_encoder ─┤
        │                       │      ◀── audio_output  ─┼──◀ files, player, tunnel_sender,
        │                       │      ◀── stream_utils  ─┘    music_api, aconverter, server
        └── music_models (AudioFormat maps onto Codec/Container via From impls)
```

`moosicbox_audio_pipeline` feature flags: `resample` (rubato via
`moosicbox_resampler`), `spectrum` (FFT analyzer), `loudness` (EBU R128),
`simulator` (enables simulated clocked sink + `switchy_*/simulator`),
`serde` (on by default for snapshots), `fail-on-warnings`.

## 5. Core Data Types

### 5.1 `_models` crate (serializable vocabulary)

```rust
pub struct StreamSpec {
    pub sample_rate: u32,
    pub channels: ChannelLayout,
    /// The source's native sample format, informational (processing is f32).
    pub source_format: SampleFormat,
}
pub enum ChannelLayout { Mono, Stereo, Surround5_1, Surround7_1, Discrete(u16) }
pub enum SampleFormat { U8, S16, S24, S32, F32, F64 }

pub enum Codec { Pcm(SampleFormat), Flac, Mp3, Aac, Opus, Vorbis, Alac }
pub enum Container { Raw, Ogg, Adts, Mp4, Flac, Wav, Mp3 }
pub struct OutputFormat { pub codec: Codec, pub container: Container, pub params: EncoderParams }

/// Frames at the *source* sample rate of the track the samples came from.
pub struct MediaPos { pub frames: u64, pub rate: u32 }     // -> Duration, f64 secs
pub struct Epoch(pub u32);                                  // increments on every flush/seek
pub struct TrackTag(pub u64);                               // identifies the logical track (gapless)
pub struct NodeId(pub u32);

pub enum PortKind { Bytes, Packets, Pcm }

pub struct NodeStats { items_in, items_out, frames_in, frames_out, bytes_in, bytes_out,
                       busy_ns, max_block_ns, recovered_errors, last_error: Option<String> }
pub struct QueueStats { capacity, len, high_watermark, pushes, pops,
                        producer_waits, consumer_waits, flushed_items, dropped_items }
pub struct SinkClockStats { played: MediaPos, epoch, underruns, xruns, latency_frames }
pub struct PipelineSnapshot { nodes: BTreeMap<NodeId, NodeSnapshot>,
                              queues: BTreeMap<QueueId, QueueStats>, clock: Option<SinkClockStats>, state }
pub struct PipelineDescription { nodes, edges(from, to, PortKind, negotiated format), segments(executor) }

pub enum PipelineEvent {           // observable, serializable, timestamped (switchy_time)
    StateChanged { .. }, FormatNegotiated { node, format }, FormatChanged { .. },
    Seeked { epoch, to }, TrackStarted { tag, .. }, TrackEnded { tag, .. },
    Underrun { .. }, RecoveredError { node, message }, Failed { node, message },
    NodeInserted { .. }, NodeRemoved { .. }, EndOfStream,
}
```

`music_models::AudioFormat` gains `TryFrom<AudioFormat> for OutputFormat`
(`Source` stays a request-level sentinel meaning "passthrough", never a codec).
The three Opus backend enums collapse into one `OpusBackend` in `moosicbox_opus`
re-used by both decoder and encoder options.

### 5.2 `AudioBlock`: the PCM unit

```rust
pub struct AudioBlock {
    spec: StreamSpec,            // Copy; changes only via FormatChanged
    data: PooledPlanes<f32>,     // planar, one contiguous allocation, returned to pool on drop
    frames: usize,
    pts: MediaPos,               // position of frame 0 in source timeline
    epoch: Epoch,
    track: TrackTag,
}
impl AudioBlock {
    pub fn plane(&self, ch: usize) -> &[f32];
    pub fn plane_mut(&mut self, ch: usize) -> &mut [f32];
    pub fn planes_mut(&mut self) -> PlanesMut<'_>;            // all channels, disjoint borrows
    pub fn write_interleaved<S: FromSample<f32>>(&self, out: &mut [S]);
    pub fn into_shared(self) -> SharedBlock;                   // Arc, immutable, for async taps/tee
}
```

- **f32 planar** is the single processing format. It is exact for ≤24-bit integer
  sources, symphonia's native layout, and what rubato and the encoders want. No
  generic sample parameter leaks through the API.
- **Block size** is decoder-native (one packet). Nodes that need fixed frame
  counts (Opus 20 ms, AAC 1024, FFT) buffer internally and report `latency()`.
- **Pools**: `BlockPool` per segment hands out `PooledPlanes`. Drop returns the
  allocation to the pool's free list, a `switchy_thread` mutex that is uncontended in
  practice, deterministic under the simulator, and never touched by the realtime thread.
  In steady state nothing allocates (verified with a counting allocator).
- `pts` is in **source time** and is carried through resampling (the resampler
  maps it), so playback progress is always correct regardless of device rate.

### 5.3 `Packet` and `Bytes`

```rust
pub struct EncodedPacket { data: Bytes, pts: MediaPos, dur: u32, epoch: Epoch, track: TrackTag,
                           trim_start: u32, trim_end: u32, keyframe: bool }
// Bytes edges use `bytes::Bytes` chunks plus a `ByteChunkMeta { offset: u64, epoch }`.
```

### 5.4 `Item`: data plus in-band events

```rust
pub enum Data { Bytes(ByteChunk), Packet(EncodedPacket), Pcm(AudioBlock) }   // owned
pub enum Item { Data(Data), Event(StreamEvent) }
pub enum StreamEvent {
    Format(FormatInfo),                                   // first item on every edge, and on every change
    Track(TrackInfo),                                     // a track starts here (gapless boundary)
    Discontinuity { epoch: Epoch, at: Option<MediaPos> }, // after seek/flush: reset state
    EndOfStream,
}
pub struct FormatInfo { pub format: Format, pub private: Option<CodecPrivate> } // + opaque codec setup data
```

Format events are negotiated by the runtime, not forwarded by nodes: when one crosses an
edge, the emitter records it, calls the next node's `negotiate`, and forwards that
node's output format.

Events are ordered with data, so a node never sees samples from after a seek
before it has seen the `Discontinuity`.

## 6. Node Traits

All traits are object safe. Dynamic dispatch happens once per block (hundreds to
thousands of frames), which is negligible next to codec cost and is what makes
runtime graph editing possible.

```rust
pub trait Processor: Send + 'static {
    fn ports(&self) -> (PortKind, PortKind);
    /// Called on Start/FormatChanged. Returns this node's output format or a
    /// requirement the builder can satisfy by inserting a converter.
    fn descriptor(&self) -> NodeDescriptor;            // name, ports, config, for snapshots
    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated>;
    /// Owned data: mutate in place and forward, no copy.
    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()>;
    /// Default: forward. Override to reset state on Discontinuity, drain on EOS, etc.
    fn on_event(&mut self, ev: &StreamEvent, out: &mut Emitter<'_>) -> Result<()>;
    fn latency_frames(&self) -> u64 { 0 }             // frames held internally
}
// Parameters are exposed by each node as typed `ParamHandle`s (e.g. `Gain::volume()`).

pub enum Negotiated { Output(Format), Requires(FormatConstraint) }

/// May block (file/symphonia reads). Runs only on blocking executors.
pub trait Source: Send + 'static {
    fn kind(&self) -> PortKind;
    fn start(&mut self) -> Result<Format, NodeError>;
    fn pull(&mut self, out: &mut Emitter<'_>) -> Result<Pull, NodeError>;   // Pull::{More, End}
    fn seek(&mut self, to: SeekTarget) -> Result<MediaPos, NodeError>;     // Unsupported is an error variant
    fn capabilities(&self) -> SourceCaps;   // seekable, length, duration, live
    fn describe(&self) -> NodeDescriptor;
}

/// Non-blocking IO source for async executors (HTTP, network).
pub trait AsyncSource: Send + 'static {
    fn kind(&self) -> PortKind;
    fn poll_pull(&mut self, cx: &mut Context<'_>, out: &mut Emitter<'_>) -> Poll<Result<Pull, NodeError>>;
    fn start_seek(&mut self, to: SeekTarget) -> Result<(), NodeError>;      // completes via poll_pull
    fn capabilities(&self) -> SourceCaps;
    fn describe(&self) -> NodeDescriptor;
}

pub trait Sink: Send + 'static {
    fn kind(&self) -> PortKind;
    fn negotiate(&mut self, input: &Format) -> Result<Negotiated, NegotiateError>;
    fn consume(&mut self, item: Item<Input<'_>>) -> Result<(), NodeError>;
    fn clock(&self) -> Option<&SinkClock> { None }      // playback position for device sinks
    fn describe(&self) -> NodeDescriptor;
}
```

`Emitter` pushes synchronously into the next node of the segment (or the
segment's outbound queue). It also runs the taps attached to that edge, counts items,
frames, and bytes for both nodes, measures each node's **exclusive** busy time (time in
downstream calls is subtracted), and stamps errors with the node that raised them.
Processors never see a channel or a thread.

### 6.1 Built-in nodes (in `moosicbox_audio_pipeline`)

| Node | Ports | Purpose |
| --- | --- | --- |
| `Resample` (feature `resample`) | Pcm→Pcm | rubato via `moosicbox_resampler`, maps `pts`, flushes on EOS, resets on Discontinuity |
| `ChannelMap` | Pcm→Pcm | up/down-mix (mono→stereo, 5.1→stereo matrix), channel reorder |
| `Gain` | Pcm→Pcm | volume param with per-block linear ramp (no zipper noise), mute |
| `Silence` / `ToneSource` | →Pcm | silence endpoint, tests |
| `Tee` | X→X,X… | `PipelineBuilder::branch`: fan-out into branches, each a queue-fed segment with its own sink; per-branch `Block` or `DropOldest`, optionally detached on failure |
| `MixSource` | →Pcm | sums input chains (each converted automatically to the mix format) with ramped per-input gains; crossfades and overlays |
| `Meter` | Pcm→Pcm | peak/RMS per channel → `Param` readouts (lock-free) |
| `WaveformAnalyzer` | Pcm→∅/Pcm | replaces `files::visualize`, bucketed peaks, fixed for `frames()` vs `capacity()` |
| `SpectrumAnalyzer` (feature `spectrum`) | Pcm→Pcm | windowed FFT bins for live visualization |
| `LoudnessAnalyzer` (feature `loudness`) | Pcm→Pcm | EBU R128 integrated/short-term (ReplayGain later) |
| `ByteCounter` / `Hasher` | X→X | exact output size, verification, golden tests |
| `MemorySink` / `NullSink` / `CaptureSink` | X→∅ | tests, measurement |
| `ByteStreamSink` | Bytes→∅ | `impl Stream<Item = Result<Bytes, PipelineError>>` for HTTP bodies |
| `ClockedSink` (feature `simulator`) | Pcm→∅ | consumes at real rate on `switchy_time`: a deterministic fake audio device |

### 6.2 Nodes provided by other crates

| Crate | Nodes |
| --- | --- |
| `audio_decoder` | `SymphoniaDemuxer` (Bytes→Packets, blocking `Source` wrapper over a `BlockingByteReader`), `SymphoniaDecoder` (Packets→Pcm, gapless trim, `ResetRequired` policy), `probe()` |
| `audio_encoder` | `Encoder` nodes (Pcm→Packets): `Aac`, `Mp3`, `Flac` (true streaming, single header), `Opus` (one implementation, libopus/native backend); `Muxer` nodes (Packets→Bytes): `OggOpus` (via `moosicbox_ogg_opus`), `Adts`, `RawMp3`, `FlacNative`, `Wav` |
| `audio_output` | `CpalSink` (Pcm→device via `RtRing`), device scanner returning `DeviceInfo` + `DeviceSinkFactory` |
| `stream_utils` | `HttpRangeSource` (`AsyncSource`, Bytes), read-ahead and stall monitoring as source config |
| `audio_pipeline` | `FileSource` (`switchy_fs`), `MemorySource` |

### 6.3 Codec registry

```rust
pub struct CodecRegistry { /* BTreeMap<Codec, EncoderFactory>, BTreeMap<Container, MuxerFactory> */ }
impl CodecRegistry {
    pub fn default_registry() -> &'static Self;                 // filled by enabled features
    pub fn encoder(&self, f: &OutputFormat) -> Result<(Box<dyn Processor>, Box<dyn Processor>), RegistryError>;
    pub fn decoder_probe(&self) -> &Probe;                       // symphonia + moosicbox_opus
    pub fn supports(&self, f: &OutputFormat) -> bool;
}
```

This is the only place codec feature flags are consulted. The `cfg` ladders in
`files`, `tunnel_sender`, `player`, and `music_api` are deleted. A missing
feature becomes `RegistryError::Unsupported(format)` instead of a panic.

## 7. Execution Model

### 7.1 Segments and executors

```rust
pub enum Executor {
    Thread { name: String },   // switchy_thread::thread::Builder; for long-lived blocking segments (demux/decode/encode)
    Blocking,                  // switchy_async spawn_blocking; for short-lived jobs (analysis, silence)
    Async,                     // switchy_async task; for AsyncSource and non-blocking processors
    Inline,                    // driven by the consumer's poll (e.g. ByteStreamSink polled by HTTP)
}
```

The builder assigns executors automatically. A blocking `Source` forces
`Thread` or `Blocking`. An `AsyncSource` forces `Async`. Pure processors join
their upstream segment. The user can override the choice, for example to split
a heavy encoder onto its own thread for parallelism.

Segments are split explicitly with `PipelineBuilder::queue(capacity)`, which ends
the current segment with a queue and starts the next one fed by it. An async segment
reserves room in its outbound queue before each pull and then pushes that pull's
output, so it can overshoot the capacity by at most one pull. Segment threads are
joined by blocking waiters (`blocking().stop()`, `wait_exited()`), so none outlives
them.

The segment loop (blocking flavor):

```text
loop {
    drain control inbox (non-blocking): seek / params / insert / remove / stop
    if paused-at-source: wait on inbox
    match source.pull(&mut emitter) {          // emitter runs processors + taps inline
        More => {}, End => { emit EndOfStream; break },
        Err(e) => { report(node, e); propagate Failed downstream; break }
    }
    // backpressure: emitter blocks on the outbound queue when it is full;
    // the wait is interruptible by control (Condvar + inbox flag).
}
```

### 7.2 Queues

`BoundedQueue<Item<T>>` built on `switchy_thread::sync::{Mutex, Condvar}` with
an `AtomicWaker` for the async side:

- capacity in **cost units** (frames for PCM, bytes for Bytes/Packets), not
  item counts, so memory is bounded by duration/size;
- `push_blocking`, `push_async`, `pop_blocking`, `pop_async`, `try_*`;
- **epoch-aware flush**: `flush_before(epoch)` drops stale items in O(n) under
  the lock and wakes both sides;
- every operation updates `QueueStats` (relaxed atomics);
- close/error propagation: the producer closes with `Ok(EOS)` or
  `Err(PipelineError)`, and consumers observe it after draining.

This replaces `ByteWriter` (unbounded, error-less), `flume::bounded(1)` byte
relays, `unsync`'s unbounded channel, and the `TrackBytesMediaSource` forwarding
task.

### 7.3 Realtime device boundary

`RtRing` is the one exception to "queues use locks". It is a lock-free SPSC
interleaved sample ring (`rb`, already a workspace dependency) between the
output segment's thread and the device callback. The callback:

- copies out of the ring, applies nothing else (gain already applied upstream);
- on underrun, writes silence and increments an atomic counter;
- honours `flush_epoch` (an `AtomicU32`): if it is newer than the last epoch the
  callback has seen, it discards the readable region. This is what makes a seek
  cut over instantly;
- honours `paused` (`AtomicBool`) with a short fade-out of a few milliseconds
  and then silence, without consuming;
- publishes `(epoch, track, pts_played)` through a seqlock in `SinkClock`.

There are no locks, logging, allocation, or user callbacks on the audio
thread. A non-RT **clock monitor** task (async, 10 Hz by default) reads
`SinkClock` and emits `Progress`/`TrackStarted`/`Underrun` events. That is the
only way progress reaches `player`.

Default sizing: RT ring ≈ 150 ms, decoded PCM queue ≈ 2 s, compressed/bytes
read-ahead ≈ 4 MiB or 10 s (configurable). Playback starts once the RT ring
holds 50 ms. The current design starts after 10 s are buffered.

### 7.4 Sync↔async bridges (exactly one of each)

- `BlockingByteReader`: `Read + Seek + MediaSource` for symphonia. It reads from a
  bytes queue fed by an `AsyncSource`. `seek` outside the buffered window issues
  `start_seek` to the source and flushes the queue by epoch. Reads are
  interruptible by segment control, never `unwrap`, and propagate source errors as
  `io::Error`. It replaces `ByteStreamSource`, `StreamableFileAsync`,
  `TrackBytesMediaSource`, and `RemoteByteStreamMediaSource`.
- `ByteStreamSink`: `Stream<Item = Result<Bytes, PipelineError>>` fed by a bytes
  queue, or polled `Inline`. It ends with the real error, not a silent `filter_map`.

## 8. Format Negotiation

On `Start` and `FormatChanged`, formats are proposed downstream. Each node
returns `Output(format)` or `Requires(constraint)`. When a node requires
something its upstream does not produce, the builder (or, at runtime, the
segment) **auto-inserts a converter**:

| Mismatch | Inserted node |
| --- | --- |
| sample rate | `Resample` |
| channel layout | `ChannelMap` |
| PCM edge into a Bytes sink | error at build time: the caller must choose an `OutputFormat` |

Examples: the Opus encoder requires a rate in {8,12,16,24,48} kHz, so the pipeline
inserts `Resample(→48k)`. A 2-channel cpal device fed mono gets
`ChannelMap(mono→stereo)`. The four bespoke resamplers and the
`UnsupportedChannels` failures disappear. Inserted converters show up in
`describe()` with `auto: true`, so nothing is hidden.

A mid-stream `FormatChanged`, such as a gapless transition into a 96 kHz track
on a 48 kHz device, reconfigures the existing converters in place. Devices and
encoders keep their output format.

Converters live in an *adapter* inside the slot of the node that required them (not as
separate slots), so the runtime can add, retune, or remove them at any format change
without restructuring a running segment; each adapter is still registered and reported
as one `auto_convert` node. On a format change the adapter's held audio is flushed into
its node before renegotiating, so nothing is lost. Resampling uses rubato directly on
planar buffers; its delay is measured once and removed, and each stream ends at exactly
the converted length.

## 9. Control Plane

```rust
pub struct PipelineHandle { /* Arc<Shared>: command inboxes per segment, event bus, stats, epoch */ }
impl PipelineHandle {
    pub async fn seek(&self, to: Duration) -> Result<MediaPos, PipelineError>;
    pub fn pause(&self);  pub fn resume(&self);
    pub async fn stop(&self) -> Result<(), PipelineError>;
    pub fn param(&self, node: NodeId, name: &str) -> Option<ParamHandle>;   // lock-free f32 param, ramped
    pub async fn insert_after(&self, at: NodeId, p: Box<dyn Processor>) -> Result<NodeId, PipelineError>;
    pub async fn remove(&self, node: NodeId) -> Result<(), PipelineError>;
    pub async fn replace(&self, node: NodeId, p: Box<dyn Processor>) -> Result<(), PipelineError>;
    pub async fn bypass(&self, node: NodeId, bypassed: bool) -> Result<(), PipelineError>;
    pub fn tap(&self, at: TapPoint, opts: TapOptions) -> Result<Tap, PipelineError>;
    pub fn events(&self) -> EventStream;                     // broadcast, lossy, with drop count
    pub fn snapshot(&self) -> PipelineSnapshot;              // cheap: reads atomics
    pub fn describe(&self) -> PipelineDescription;
    pub async fn finished(&self) -> Result<RunSummary, PipelineError>;
    pub fn blocking(&self) -> BlockingPipelineHandle<'_>;   // same API without async, for sync callers
}
```

### 9.1 Seek protocol (epoch flush)

1. `seek(t)` sets `epoch = e+1` (atomic) and sends `Seek(t, e+1)` to the
   segment that owns the seekable source.
2. Every queue and the `RtRing` immediately drop items or samples from epochs
   older than `e+1`. Audio stops within one callback period, with no tear-down.
3. The source seeks (byte-range refetch for HTTP, `FormatReader::seek` for
   demux). It emits `Discontinuity { epoch: e+1, at }`, then data.
4. Stateful processors reset on `Discontinuity`: resampler state, encoder
   lookahead, analyzer windows.
5. The future resolves with the actual landed position (`MediaPos`).

Every data item is stamped with its segment's current epoch by the emitter (sources do
not track epochs), so processors never handle epochs themselves. The sink's epoch check
and its consume are not atomic with a concurrent seek, so at most the one block in flight
at the moment of a seek can still reach a generic sink; a device sink closes that window
with its ring's flush epoch (§7.3).

Pause and resume are sink-level flags. Upstream fills its queues and parks on
backpressure, using no CPU and losing no buffer, and resume is instant. After a
configurable idle timeout the device stream can be released and reacquired
transparently.

Volume is a `Gain` param (`ParamHandle::set(0.5)`), which replaces
`Playback.volume`, `shared_volume`, `AudioCommand::SetVolume`, and the dead
`volume_mixer`.

### 9.2 Gapless and track sequencing

`Sequencer` is a `Source` holding a queue of `TrackSpec`s (a factory for that
track's byte source plus a hint). When the current track's remaining buffered
duration drops below `preroll` (default 5 s), it opens and probes the next one.
When the current track ends, it emits `TrackBoundary { next }` (plus
`FormatChanged` if needed) and continues pulling from the next track. Because
the output segment and device persist, the transition is sample-contiguous. Each
block's `TrackTag` lets the sink clock report exactly when the device starts
playing the new track, and that drives `TrackStarted` events, which in turn drive
the player's `position` and `progress`. `Sequencer` exposes `set_queue`,
`skip`, and `clear` through the handle.

**Changing the queue while it plays** (`SequencerHandle::set_upcoming(after, tracks)`):
the decoder runs ahead of the device, so near the end of a track the start of the next one
is buffered already. Track tags rise along the queue, so "everything after `after`" is a
tag comparison:

1. The device is held at once: `SinkClock` tells the callback to play no track after
   `after`. If that ends now, silence follows, never the old next track.
2. The sequencer drops what it holds of the tracks taken out, puts back the end of `after`
   if it was mixed into one of them, and emits `StreamEvent::Retract { after, serial }`.
   Nodes flush what they hold of `after`.
3. The sink marks the runs in the ring as retracted (the callback skips them) and releases
   the hold of that `serial`. The new tracks follow, without a gap if `after` still plays.

If the stream had ended (the last track is playing out), `PipelineHandle::continue_stream`
makes the source segment pull again. A next track the device had started is cut.

## 10. Observability

Observability is layered from always-on and nearly free to opt-in:

1. **Stats (always on)**: per-node `NodeStats` and per-queue `QueueStats` as
   relaxed atomics (one increment per block per counter). `busy_ns` uses
   `switchy_time` monotonic timing per block. `snapshot()` reads them without
   locking.
2. **Events (always on, lossy fan-out)**: `PipelineEvent` broadcast. Subscribers
   never slow the pipeline; a lagging subscriber sees a `Lagged(n)` marker.
3. **Description**: `describe()` returns the full negotiated graph (nodes, auto
   converters, formats per edge, executors, queue capacities). It is serializable
   for an HTTP/admin view.
4. **Taps (opt-in, zero cost when unused)**: each edge has an `EdgeTaps` slot
   whose "has taps" flag is one atomic load per block. Tap kinds:
    - `TapPoint::{After(NodeId), Before(NodeId), Edge(EdgeId)}` for any `PortKind`;
    - **inline observers**: `Fn(&Item<T>, &TapContext)`, run synchronously in the
      segment, for cheap analysis (counters, meters);
    - **async taps**: bounded queue of `SharedBlock` / `EncodedPacket` / `Bytes`
      with `TapPolicy::{DropOldest, Block}`. `DropOldest` (the default) can never
      stall audio and counts drops. `Block` makes the tap part of backpressure, for
      lossless recording, hashing, or exact byte counting;
    - copies only happen when an async tap is attached: the block is frozen into a
      pooled `SharedBlock`.
5. **Logging/tracing**: `log` at lifecycle points only (build, negotiate,
   seek, EOS, error); never per-block in release. The existing `profiling`
   feature wraps `process()` in scopes.
6. **Exposure**: `GET /audio-pipeline/sessions` (snapshot and description per
   live pipeline) and a websocket stream for events and meter/spectrum taps,
   added in Phase 10. A process-wide `PipelineRegistry` tracks live pipelines
   by weak handle.

## 11. Errors

```rust
pub struct PipelineError { pub node: Option<NodeId>, pub kind: ErrorKind, pub message: String, source: Option<Box<dyn Error + Send + Sync>> }
// One type everywhere: nodes create it without a node id; the runtime stamps the failing node.
pub enum ErrorKind { Io, Unsupported, Negotiation, Decode, Encode, Device, Seek, Cancelled, Closed, Internal }
pub enum ErrorPolicy { Fail, SkipPacket { max_consecutive: u32 } }   // per decoder node, default SkipPacket{8}
```

Errors fail the segment, propagate to downstream consumers (the HTTP body ends
with an error; no silent truncation), and resolve `finished()` with `Err`.
Recoverable decode errors are counted in `NodeStats.recovered_errors` and
emitted as events. Cancellation (`stop()`) is `Cancelled`, distinct from
failure. Crate-level errors in `files` and `player` wrap `PipelineError` with
`#[from]` instead of each defining parallel enums. The magic `i32` return codes
and string-matched EOF detection go away.

## 12. Integration Designs

### 12.1 Server track streaming (`files`)

```rust
pub async fn track_stream(req: TrackStreamRequest) -> Result<TrackStream, TrackStreamError>;
pub struct TrackStreamRequest { source: TrackSource, format: AudioFormat /*Source = passthrough*/,
                                byte_range: Option<ByteRange>, seek: Option<Duration>, encoder: EncoderParams }
pub struct TrackStream { pub body: ByteStreamSink, pub headers: StreamHeaders /* content-type, length?, range? */,
                         pub handle: PipelineHandle }
```

- **Passthrough** is a one-segment pipeline that is byte-range exact. This fixes
  the inclusive/exclusive off-by-one and adds suffix-range support in a correct
  `range` parser.
- **Transcode** streams from the first decoded block, with `Content-Type` from
  the registry. Seeking is fast in every case through three tiers, chosen
  automatically per request (§12.1.1).
- `get_track_bytes` and `get_audio_bytes` become thin wrappers over
  `track_stream` during migration and are later removed. `tunnel_sender`,
  `aconverter`, `downloader`, and `music_api` all call `track_stream`, which
  removes pipeline P7's duplicate.
- **Size**: `track_size` for transcodes returns `SizeEstimate { bytes, exact: bool }`
  from codec params × duration. Exact sizes are recorded opportunistically by a
  `ByteCounter` tap when a full transcode completes. There is no full transcode
  just to count bytes.
- **Visualization**: a decode pipeline into `WaveformAnalyzer`, cached as today.
- **Silence**: `Silence` → encoder → `ByteStreamSink`; errors propagate.
- **Track pool** is replaced by `SharedRun` (Tier 3 below). It covers
  transcodes and remote passthrough and does not serialize on a global write
  lock.

#### 12.1.1 Transcode seeking tiers

| Tier | When | Seek mechanism | HTTP semantics |
| --- | --- | --- | --- |
| 1. Time seek | Always | `?seek=<secs>` or the DLNA `TimeSeekRange.dlna.org: npt=` header: the source is seeked before the first decode; TTFB is about one block | `200`, chunked (or Tier 2/3 headers if also eligible) |
| 2. Range-addressable profile | The encoding has a fixed layout (`RangeProfile`): WAV/PCM, MP3 CBR at 48 kHz (bit reservoir and ATH auto-adjustment off); Opus hard-CBR later | `Range` → `RangeProfile::start` → decode seek to the restart frame (pre-roll included) → the profile's encoder emits exactly `[byte, len)`. Byte-identical to the same slice of a full encode when no resampling is involved; the layout is exact either way | Exact `Content-Length`, `Accept-Ranges: bytes`, real `206` from the first request |
| 3. Shared progressive run | Any other format (VBR MP3, AAC, FLAC, VBR Opus) | One `SharedRun` per (track, format, params): `Tee` into a progressive cache (memory, then disk spill). A range in the produced region is served immediately; one just ahead waits within `lookahead`; one far ahead gets a time-seeked sub-run | Until complete: `200` and chunked (the size is unknowable). After completion: exact passthrough with ranges |

```rust
impl RangeProfile {                              // audio_encoder::pipeline::range
    pub fn new(format: &OutputFormat, input: &StreamSpec, total_frames: u64) -> Option<Self>;
    pub fn len(&self) -> u64;                    // exact, before encoding anything
    pub fn spec(&self) -> StreamSpec;            // what the encoder takes (e.g. 48 kHz for MP3)
    pub fn start(&self, byte: u64) -> Option<RangeStart>;   // restart frame, pre-roll included
    pub fn encoder(&self, start: &RangeStart) -> Result<Box<dyn Processor>>; // emits [byte, len)
}
```

The MoosicBox player always uses Tier 1, which is the lowest-latency path.
Tier 1 is also reachable through the DLNA `TimeSeekRange.dlna.org` request
header, so UPnP/DLNA renderers get the same instant seeks while keeping the
requested format.

#### 12.1.2 UPnP/DLNA renderers

- The renderer always receives the requested format. There is no default codec
  substitution.
- protocolInfo advertises `DLNA.ORG_OP=10` (time seek) for transcodes, or
  `DLNA.ORG_OP=11` (time and byte seek) when the response is byte-addressable:
  passthrough, a Tier 2 profile, or a completed Tier 3 run.
- A renderer that only issues byte ranges is served by Tier 3, so seeking past
  the transcoded region on a first play may be limited until the run completes.
- The per-renderer quirk `needs_byte_ranges` (keyed by UDN) opts a device into
  Tier 2 substitution: MP3 CBR 320 for lossy requests, WAV for lossless requests
  from non-FLAC sources. It is shown in the app, never silent. A second quirk,
  `disable_time_seek`, stops advertising time seek for renderers that misreport
  it.
- DIDL-Lite `res` MIME type and DLNA profile always describe the bytes actually
  served. Duration is always sent, and size is sent whenever it is exact.

The chosen tier is reported in `X-MoosicBox-Transcode-Tier` and in
`describe()`.

### 12.2 Local playback (`player`)

```rust
pub struct PlaybackSession { handle: PipelineHandle, sequencer: SequencerHandle, volume: ParamHandle }
```

- One persistent session per audio zone output, holding the device sink,
  output segment, and `Sequencer`. Track changes, seek, pause, and volume are
  handle calls.
- `LocalPlayer::trigger_*` map one-to-one onto handle calls. The four-hop
  command forwarding chain (coordinator → forwarder → thread-local processor →
  cpal command processor → daemon) collapses into the handle.
- Remote vs local source is just a different `ByteSource` in the `TrackSpec`.
  Remote seeks use the server's Tier 1 time seek (`format=...&seek=...`).
- **Playback quality for any source**: hearing a lossless track at a compressed
  quality is a first-class feature. For local files it is in-process
  `Decode → Encode → Decode` in one segment, with packets going directly from
  encoder to decoder (no muxing, byte serialization, or extra thread). It stays
  seekable through the original source. For remote sources the caller chooses
  between a server transcode and the same in-process conversion.
- Progress comes from `SinkClock` events (correct after resample and seek). The
  1 s end-of-track progress assertion is replaced by `TrackEnded` events.
- **Crossfade**: the `Sequencer` overlaps the outgoing and incoming tracks
  through `Mix` with an equal-power curve and configurable duration
  (0 = gapless): the profile's `playback.crossfadeDuration`, read when a session
  is made. That much more of each track is decoded ahead, so only its end is held
  back: a start or seek is heard at once, and audio that arrives too slowly
  shortens the overlap instead of leaving a gap.
- **Queue changes**: the player keeps the entries after the current one queued in the
  session (up to 16, following the repeat mode, so repeating is gapless) and updates them
  with `set_upcoming` on every change of the queue or repeat mode. A jump to another entry
  replaces the queue and seeks. The end of the queue closes the session, after the latency
  of its devices and a margin: closing one drops what it has not played.
- **Multi-output zones** (`// TODO: handle more than one output`): the output
  segment ends in a `Tee` into N device sinks, each with its own converters and
  trim `Gain`, aligned by per-device latency. Outputs can be added or removed
  live, and a failing device is detached without stopping the zone.
- `signal_chain.rs`, `symphonia.rs`, `symphonia_unsync.rs`, `volume_mixer.rs`
  are deleted.

### 12.3 Devices (`audio_output`)

The `AudioOutput`, `AudioWrite`, `AudioOutputFactory` trio is replaced by
`DeviceInfo { id, name, supported: Vec<StreamSpec>, default_spec }` and
`DeviceSinkFactory: Fn() -> Result<Box<dyn Sink>>`. The `ResourceDaemon` pattern
(owning the `!Send` cpal stream on a dedicated thread) stays, but only for stream
lifecycle; the data path goes through `RtRing`. Output is no longer capped at 2
channels; `ChannelMap` handles layouts. UPnP stops implementing `AudioWrite` and
keeps only its `Player` implementation.

## 13. Concurrency and DST Model

- All threads come from `switchy_thread`, all locks and condvars from
  `switchy_thread::sync`, all tasks from `switchy_async`, and all clocks from
  `switchy_time`. Under `simulator`, every pipeline run is deterministic and
  replayable from its seed.
- Device simulation: `ClockedSink` consumes N frames every period from
  `switchy_time`, so underruns, progress, seek latency, and gapless boundaries
  are testable deterministically. The cpal path is the only non-simulated
  component, and it is a thin shell over `RtRing`.
- Cancellation: `stop()` sets a segment flag and closes queues. Blocked pushes
  and pops wake with `Closed`. Blocking reads in `BlockingByteReader` wake via the
  same mechanism. There is no `CancellationToken` polling in the hot loop.
- Panics in a node are caught at the segment boundary (`catch_unwind`), reported
  as `Internal` errors attributed to that node, and fail the pipeline cleanly.

## 14. Performance Targets (validated by benches in Phase 0 and Phase 11)

| Metric | Today (measure in Phase 0) | Target |
| --- | --- | --- |
| Transcode time-to-first-byte, FLAC→Opus, 5 min track | ≈ full transcode time | < 50 ms + one decode block |
| Transcode memory | O(encoded track size) | O(queue capacities), < 8 MiB |
| Decode-only throughput (FLAC 16/44.1 → `NullSink`) | baseline symphonia loop | ≥ 95 % of baseline |
| Steady-state allocations per block | many | 0 (pooled) |
| Seek latency to audible (local file) | rebuild + 10 s pre-buffer | < 100 ms |
| Pause→resume latency | full rebuild | < 1 device period + fade |
| Unused tap overhead | n/a | ≤ 1 atomic load per edge per block |
| Gapless transition | gap (new stream per track) | 0 samples inserted or dropped |

## 15. Testing Strategy

- **Unit**: every node (negotiation, process, events, reset, flush), queue
  semantics (capacity, epoch flush, close/error, async/blocking mix), param
  ramping, pts mapping through resample.
- **Golden and parity**: fixtures (FLAC, MP3, AAC, Opus, WAV; mono, stereo, 5.1;
  44.1, 48, 96 kHz) are decoded by the old and new paths, and the PCM hash must
  match (or differ only by documented fixes). Encodes must round-trip decode
  within codec tolerance and must be valid single streams (FLAC `metaflac`-style
  check).
- **Regression tests for each known bug** listed in `plan.md` §"Known defects".
- **DST (`simvar`)**: seek storms, pause/resume races, stop during blocked IO,
  HTTP source failure mid-stream, slow consumer backpressure, gapless across
  rate changes, tap lag — all with `ClockedSink`, deterministic by seed.
- **Benches** (`criterion`, already a workspace dependency): throughput,
  TTFB, allocation counting (a counting global allocator in the bench harness).
- **End-to-end**: server HTTP transcode stream consumed by the player pipeline
  in-process (server and client both on the new architecture).
