# MoosicBox VobSub Subtitles

A decoder for VobSub subtitles, the bitmap subtitles (subpictures) of DVDs, for
the MoosicBox video pipeline. See `spec/video-pipeline/`.

Subpicture units go in as Matroska blocks (`S_VOBSUB`) or DVD packets hold them.
Out come `SubtitlePicture`s: bitmaps of palette indices with their place,
colours, forced flag, start and end. A fade is a picture for each step. The
colour changes within a picture that karaoke discs may use (`CHG_COLCON`) are
ignored.

## Installation

```toml
[dependencies]
moosicbox_subtitle_vobsub = "0.6.0"
```

## Usage

The screen size and palette come from the text of an `.idx` file, which Matroska
keeps as the track's codec private data, or from a disc's program chain.
`moosicbox_video_filters` draws the pictures onto video:

```rust
use moosicbox_subtitle_vobsub::{VobSubConfig, VobSubDecoder, models::Timestamp};
use moosicbox_video_filters::{OverlayMode, SubtitleOverlay};

fn overlay(
    codec_private: &str,
    blocks: &[(Timestamp, &[u8])],
) -> Result<SubtitleOverlay, Box<dyn std::error::Error>> {
    let mut decoder = VobSubDecoder::new(VobSubConfig::from_idx(codec_private));
    let mut overlay = SubtitleOverlay::new(OverlayMode::All);
    for (pts, block) in blocks {
        decoder.send(block, *pts)?;
        while let Some(picture) = decoder.receive() {
            overlay.push(picture)?;
        }
    }
    Ok(overlay)
}
```

## Tests

`tests/decoder.rs` writes its units by hand. Two tests need files and skip
without them: `packages/video_pipeline/test_fixtures/generate.sh` makes one, and
`test_fixtures/fetch.sh` fetches those of a disc.
