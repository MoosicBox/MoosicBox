# MoosicBox PGS Subtitles

A parser and decoder for PGS (HDMV Presentation Graphic Stream), the bitmap
subtitles of Blu-ray discs, for the MoosicBox video pipeline. See
`spec/video-pipeline/`.

Segments go in as Matroska blocks (`S_HDMV/PGS`), transport stream packets or
`.sup` files hold them. Out come `SubtitlePicture`s: bitmaps of palette indices
with their place, colours, forced flag and time. Each replaces the one before; one
without bitmaps clears the screen. Cropped objects, objects in several segments,
palette-only updates (fades), and starting at an acquisition point after a seek
are supported.

## Installation

```toml
[dependencies]
moosicbox_subtitle_pgs = "0.6.0"
```

## Usage

`moosicbox_video_filters` draws the pictures onto video:

```rust
use moosicbox_subtitle_pgs::{PgsDecoder, sup_packets};
use moosicbox_video_filters::{OverlayMode, SubtitleOverlay};

fn overlay(sup: &[u8]) -> Result<SubtitleOverlay, Box<dyn std::error::Error>> {
    let mut decoder = PgsDecoder::new();
    let mut overlay = SubtitleOverlay::new(OverlayMode::All);
    for packet in sup_packets(sup) {
        let packet = packet?;
        decoder.send(packet.data, packet.pts)?;
        while let Some(picture) = decoder.receive() {
            overlay.push(picture)?;
        }
    }
    Ok(overlay)
}
```

## Tests

`tests/decoder.rs` writes its segments by hand. Two tests need files and skip
without them: `packages/video_pipeline/test_fixtures/generate.sh` makes one, and
`test_fixtures/fetch.sh` fetches the stream of a disc.
