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

## Features

* `serde` (default) - serialization for the shared models
