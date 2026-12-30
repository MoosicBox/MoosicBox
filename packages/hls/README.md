# MoosicBox HLS

HLS playlists for fragmented MP4: master playlists with video variants and audio
renditions, and video-on-demand media playlists. It also makes the RFC 6381
codec strings that go into them, from the codecs' configuration records.

See `spec/video-pipeline/` for the pipeline it is a part of.

## Installation

```toml
[dependencies]
moosicbox_hls = "0.6.0"
```

## Usage

```rust
use moosicbox_hls::{MediaPlaylist, Segment, codecs};
use moosicbox_video_pipeline_models::{CodecConfig, Rational, Timestamp};

# fn main() -> Result<(), moosicbox_hls::Error> {
let playlist = MediaPlaylist {
    init_uri: "init.mp4".to_string(),
    segments: vec![
        Segment::new("seg_0.m4s", Timestamp::new(6, Rational::ONE)),
        Segment::new("seg_1.m4s", Timestamp::new(4_250, Rational::MILLISECONDS)),
    ],
};
let text = playlist.render()?;
assert!(text.contains("#EXTINF:4.250000,\nseg_1.m4s\n"));

let av1c = CodecConfig::Av1(vec![0x81, 0x08, 0x0C, 0x00]);
assert_eq!(codecs::video(&av1c)?, "av01.0.08M.08");
# Ok(())
# }
```
