# MoosicBox Audio Pipeline Models

Shared vocabulary of the MoosicBox audio pipeline: stream specs, codecs and output
formats, positions in source time, graph descriptions, statistics snapshots, and events.

It also holds what the live pipeline API serves: `LivePipeline`,
`LivePipelineDetail`, and the monitor stream's `MonitorMessage` (events, `MonitorFrame`
levels and spectrum, snapshots).

The crate has no runtime or codec dependencies, so API and UI crates can depend on it
without pulling in the pipeline. See `spec/audio-pipeline/` for the architecture.

## Installation

```toml
[dependencies]
moosicbox_audio_pipeline_models = "0.1.0"
```

## Usage

```rust
use std::{num::NonZeroU32, time::Duration};

use moosicbox_audio_pipeline_models::{ChannelLayout, MediaPos, SampleFormat, StreamSpec};

let spec = StreamSpec::new(44_100, ChannelLayout::Stereo, SampleFormat::S16);
let rate = NonZeroU32::new(spec.sample_rate).unwrap();
let position = MediaPos::from_duration(Duration::from_millis(1_500), rate);
assert_eq!(position.frames(), 66_150);
assert_eq!(position.rescale(NonZeroU32::new(48_000).unwrap()).frames(), 72_000);
```

## Features

* `serde` (default) - `Serialize`/`Deserialize` for every type (`SCREAMING_SNAKE_CASE`)

## `no_std`

The crate is `no_std`, with or without `serde`: it needs only `core` and `alloc`.
