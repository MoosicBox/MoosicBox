# MoosicBox Video Pipeline

Decoding, processing, and encoding video as chains of nodes with replaceable backends.

A pipeline is a chain of nodes (source → processors → sink) carrying compressed packets or
decoded frames, plus in-band events that order format changes and seeks with the data. Nodes
are plain synchronous code; a chain runs on its caller's thread, or split by bounded queues
over threads of its own. The crate holds the runtime and the traits. Codecs, filters, and
containers live in crates of their own. See `spec/video-pipeline/` for the design.

## Installation

```toml
[dependencies]
moosicbox_video_pipeline = "0.6.0"
```

## Usage

```rust
use moosicbox_video_pipeline::{
    Chain, FrameStreamSpec, PortKind, Tee, TeeOptions,
    models::{FrameSpec, PixelFormat, Rational},
    nodes::{CaptureSink, MemorySource},
};

# fn main() -> Result<(), moosicbox_video_pipeline::PipelineError> {
let frames = FrameStreamSpec {
    frame: FrameSpec::new(PixelFormat::Yuv420p, 720, 480).unwrap(),
    frame_rate: Some(Rational::new(30_000, 1_001).unwrap()),
    time_base: Rational::MPEG_CLOCK,
};

// Decode once, hand each frame to every rung of a ladder.
let (tee, outputs) = Tee::new(PortKind::Frames);
let (sink, captured) = CaptureSink::new(PortKind::Frames);
let rung = Chain::from_tee(outputs.add(TeeOptions::new(4))?).start(sink)?;

let trunk = Chain::new(MemorySource::black_frames(frames, 30)?).start(tee)?;
rung.blocking().finished()?;
trunk.blocking().finished()?;
assert_eq!(captured.data().len(), 30);
# Ok(())
# }
```

## Backends

A decoder or encoder implements `VideoDecoder` or `VideoEncoder` and is opened by a factory
that states its `Capabilities`. A `CodecRegistry` tries the factories in a caller's order of
preference and returns the first that can take the job, with the reason each one before it
could not, or every reason if none can. `DecodeNode` and `EncodeNode` put them in a chain.

## Features

- `simulator` - run under switchy's deterministic simulator
