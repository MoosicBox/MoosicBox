# MoosicBox Video Pipeline Models

Shared vocabulary of the MoosicBox video pipeline: exact timestamps in rational
time bases, pixel formats and colour information, frame and field descriptions,
video codecs and their decoder configuration, encoder settings, and backend
capabilities with the reasons a backend cannot do something.

The crate has no runtime, codec or I/O dependencies, so API and UI crates can
depend on it without pulling in the pipeline. See `spec/video-pipeline/` for the
architecture.

## Installation

```toml
[dependencies]
moosicbox_video_pipeline_models = "0.6.0"
```

## Usage

```rust
use moosicbox_video_pipeline_models::{Rational, Timestamp};

// One frame of NTSC video, moved from the 90 kHz MPEG clock to Matroska's 1 ms.
let pts = Timestamp::new(3_003, Rational::MPEG_CLOCK);
let millis = pts.rescale(Rational::MILLISECONDS).unwrap();
assert_eq!(millis.ticks(), 33);
assert_eq!(pts, Timestamp::new(1, Rational::new(30_000, 1_001).unwrap().inverse()));
```

## Features

* `serde` (default) - `Serialize`/`Deserialize` for every type
* `media-models` - conversions to and from `moosicbox_media_models::VideoCodec`
