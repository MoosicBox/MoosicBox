# MoosicBox Audio Pipeline

One architecture for every audio path in MoosicBox: decoding, transforming, encoding,
and playing or streaming audio, with every step observable.

A pipeline is a chain of nodes (source → processors → sink) carrying bytes, compressed
packets, or decoded audio, plus in-band events that order format changes, seeks, and
track boundaries with the data. Nodes are plain synchronous code; a `Segment` runs a chain
on one executor by direct calls, negotiating formats, counting per-node statistics, and
running inline taps. See `spec/audio-pipeline/` for the full design and roadmap.

## Installation

```toml
[dependencies]
moosicbox_audio_pipeline = "0.1.0"
```

## Usage

```rust
use moosicbox_audio_pipeline::{
    Chain,
    models::{ChannelLayout, PortKind, SampleFormat, StreamSpec},
    nodes::{CaptureSink, Gain, Signal, ToneSource},
};

let spec = StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32);
let tone = ToneSource::new(spec, Signal::Sine { frequency: 440.0, amplitude: 0.5 }, 48_000)?;

let mut chain = Chain::new(tone);
let gain = Gain::new();
let volume = gain.volume(); // set from anywhere; changes ramp in without clicks
chain.push(gain);

let (sink, captured) = CaptureSink::new(PortKind::Pcm);
let summary = chain.into_segment(sink)?.run_to_end()?;
# Ok::<(), moosicbox_audio_pipeline::PipelineError>(())
```

## Pipelines across threads

`PipelineBuilder` splits a chain into segments joined by bounded queues, each on its own
thread or async task, and returns a `PipelineHandle` that controls it from anywhere:
`seek`, `pause`, `resume`, `stop`, live graph edits (`insert_after`, `remove`, `replace`,
`bypass`, all crossfaded), taps on any edge, and `snapshot`/`describe` for every node and
queue. Formats are negotiated end to end; a node that needs another rate or layout gets a
converter inserted automatically.

```rust,no_run
use moosicbox_audio_pipeline::{
    PipelineBuilder,
    models::{ChannelLayout, SampleFormat, StreamSpec},
    nodes::{ClockedSink, Signal, ToneSource},
};
use std::time::Duration;

let tone = ToneSource::new(
    StreamSpec::new(44_100, ChannelLayout::Stereo, SampleFormat::F32),
    Signal::Sine { frequency: 440.0, amplitude: 0.5 },
    44_100 * 10,
)?;
// A device sink at 48 kHz: the 44.1 kHz tone is resampled on the way.
let device = ClockedSink::new(
    StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32),
    Duration::from_millis(100),
    Duration::from_millis(5),
);
let handle = PipelineBuilder::new(tone)
    .with_label("example: tone")
    .start(device)?;
handle.blocking().seek(Duration::from_secs(5))?;
handle.pause();
handle.resume();
# Ok::<(), moosicbox_audio_pipeline::PipelineError>(())
```

## Playback building blocks

* **Device sinks** (`nodes::ClockedSink`, and the CPAL sink in `moosicbox_audio_output`):
  a lock-free ring feeds the device callback, and a `SinkClock` reports what was actually
  heard (`Progress`, `TrackStarted`, `TrackEnded`, `Underrun` events). Pause, volume, and
  flush act within one callback. A device that stops asking for audio fails its sink.
* **`nodes::Sequencer`**: a source playing a queue of tracks gaplessly (each track opened
  ahead of time on its own small pipeline), with optional equal-power crossfades.
  `SequencerHandle::set_upcoming` changes what follows the track being heard without a
  break in it, taking back what was buffered of the tracks it replaces.
  A track that fails is announced (`TrackFailed`) and left out; one whose server can't be
  reached ends the stream instead, until a seek.
* **`nodes::DecodeNode`**: decodes packets with the decoders of an `AudioDecoderRegistry`.
  A codec crate implements `AudioPacketDecoder` and its `AudioDecoderFactory`; trims, seeks,
  format changes and corrupt packets are the node's.
* **`nodes::ChannelMap`**: converts between any two layouts by speaker position
  (`ChannelLayout::from_mask`), with ITU-R BS.775 down-mix levels.
* **Branches** (`PipelineBuilder::branch`): one stream to several sinks (audio zones),
  detaching a failing one without stopping the rest.

## Observability

A pipeline built with `with_label` is listed in `live::PipelineRegistry` while it is
alive (weak references only). `live::Monitor` streams one pipeline's events plus the
levels and spectrum of the audio entering its sink, from a lossy tap that never slows
the audio. The `api` feature serves both over HTTP and a websocket:

* `GET /sessions`, `GET /sessions/{id}`: snapshots and descriptions
* `GET /sessions/{id}/ws?intervalMs=50&bands=32&snapshotMs=500`: the monitor stream

## Features

* `serde` (default) - serialization for the shared models
* `resample` (default) - sample-rate conversion (the `Resample` node and automatic rate
  conversion)
* `api` - actix-web endpoints for live pipelines
* `simulator` - run on switchy's deterministic simulator (threads, executor, clock)
