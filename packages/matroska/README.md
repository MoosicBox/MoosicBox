# MoosicBox Matroska

A Matroska and WebM demuxer: the file's tracks with their codec configuration,
and its frames as packets with exact timestamps, over any `Read + Seek` input.

It reads segments and clusters of known and unknown size, `SimpleBlock`s and
`BlockGroup`s, all three kinds of lacing, any `TimestampScale`, and tracks
compressed with zlib or header stripping, and seeks through the file's index
(Cues), or by scanning where there is none. Chapters, tags and attachments are
skipped. Malformed input gives errors, never panics or unbounded allocations.

See `spec/video-pipeline/` for the pipeline it is a part of.

## Installation

```toml
[dependencies]
moosicbox_matroska = "0.6.0"
```

## Usage

```rust,no_run
use moosicbox_matroska::Demuxer;
use moosicbox_video_pipeline_models::{Rational, Timestamp};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let mut demuxer = Demuxer::open(std::fs::File::open("title.mkv")?)?;
for track in demuxer.tracks() {
    println!("{}: {} ({})", track.number, track.codec_id, track.language);
}

// From the keyframe at or before one minute
demuxer.seek(Timestamp::new(60, Rational::ONE), None)?;
for packet in demuxer.packets() {
    let packet = packet?;
    println!("{} at {}: {} bytes", packet.track, packet.timestamp, packet.data.len());
}
# Ok(())
# }
```

## Tests

`cargo test -p moosicbox_matroska` demuxes files that the tests write, fuzzes the
demuxer briefly (`PROPTEST_CASES` sets for how long), and demuxes the generated
fixtures of `packages/video_pipeline/test_fixtures` when they exist.
