# MoosicBox Transcode Models

The plan and the segment arithmetic of `moosicbox_transcode`, without any codec, thread,
or I/O dependencies.

- `LadderPlan`: what to make of one source. Video rungs (`VideoRung`: codec, height, rate
  control), audio renditions (`AudioRendition`: track, codec, layout, bitrate), and the
  segment length they all share
- `SegmentTimeline`: how many segments a title has and when each starts, in exact time
- `UnitGrid`: which frames or audio packets belong to which segment
- `Progress`: what a running job reports

## Usage

```toml
[dependencies]
moosicbox_transcode_models = "0.6.0"
```

```rust
use moosicbox_transcode_models::{SegmentTimeline, UnitGrid};
use moosicbox_video_pipeline_models::{Rational, Timestamp};

let six_seconds = Rational::new(6, 1).unwrap();
let duration = Timestamp::new(20_000, Rational::MILLISECONDS);
let timeline = SegmentTimeline::new(six_seconds, duration).unwrap();
// The 2 s left after three segments are too short for one of their own.
assert_eq!(timeline.segment_count(), 3);

let film = UnitGrid::frames(Rational::new(24_000, 1_001).unwrap());
assert_eq!(timeline.units(1, film), Some(144..288));
```

## Features

- `serde` (default): `Serialize`/`Deserialize` for every type

## License

See the [LICENSE](../../../LICENSE) file for details.
