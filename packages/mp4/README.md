# MoosicBox MP4

A fragmented MP4 (ISO BMFF) writer for streaming: init segments that describe
the tracks, and fragments of samples at absolute times, which any run of an
encoder can produce on its own. It takes H.264, HEVC and AV1 video, and AAC and
Opus audio.

It also reads back what it writes, for tests and tools. It is not a general MP4
demuxer.

See `spec/video-pipeline/` for the pipeline it is a part of.

## Installation

```toml
[dependencies]
moosicbox_mp4 = "0.6.0"
```

## Usage

```rust
use std::num::NonZeroU32;

use moosicbox_mp4::{Edit, Fragment, InitSegment, OpusConfig, SampleEntry, TimedSample, Track, TrackFragment};
use moosicbox_video_pipeline_models::{Rational, Timestamp};

# fn main() -> Result<(), moosicbox_mp4::Error> {
let timescale = NonZeroU32::new(48_000).unwrap();
let track = Track::new(1, timescale, SampleEntry::Opus(OpusConfig::stereo(312)))
    .with_edit(Edit { start: 312, duration: None });
let init: Vec<u8> = InitSegment::new(vec![track]).to_vec()?;

let clock = Rational::per_second(48_000);
let packet = TimedSample::audio(
    vec![0xFC, 0xFF, 0xFE],
    Timestamp::new(0, clock),
    Timestamp::new(960, clock),
);
let samples = TrackFragment::from_timed(1, timescale, [packet])?;
let segment: Vec<u8> = Fragment { sequence: 1, tracks: vec![samples] }.to_vec()?;
# Ok(())
# }
```
