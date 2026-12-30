# MoosicBox MPEG-2 Video Codec

MoosicBox's own decoder for MPEG-2 video (ISO/IEC 13818-2, H.262) and MPEG-1 video
(ISO/IEC 11172-2): DVDs, and the Blu-rays that use it. Safe Rust throughout, with no
third-party codec code.

* Frame and field pictures, with every prediction mode: frame, field, 16x8, and dual prime
* 4:2:0, 4:2:2, and 4:4:4, and MPEG-1 D pictures; scalable streams are refused
* An inverse DCT within IEEE 1180's accuracy limits, the same on every platform
* Frames in display order, with field order, 3:2 pulldown flags, timestamps, and durations
* Slices decoded on several threads, with the same output for any number of them
* Damaged slices concealed and counted; malformed headers are errors, never panics

See `spec/video-pipeline/` for the pipeline it belongs to.

## Installation

```toml
[dependencies]
moosicbox_video_codec_mpeg2 = "0.6.0"
```

## Usage

```rust
use moosicbox_video_codec_mpeg2::{ElementaryStreamParser, Mpeg2Decoder};

fn frames(stream: &[u8]) -> Result<usize, moosicbox_video_codec_mpeg2::DecodeError> {
    // A container that keeps pictures apart, like Matroska, needs no parser.
    let mut parser = ElementaryStreamParser::new();
    parser.push(stream, None);
    parser.finish();

    let mut decoder = Mpeg2Decoder::new();
    while let Some(unit) = parser.next_unit() {
        decoder.send(&unit.data, unit.pts)?;
    }
    decoder.flush();

    let mut count = 0;
    while let Some(frame) = decoder.receive() {
        let luma = frame.rows(0);
        assert_eq!(luma.count(), frame.spec.height.get() as usize);
        count += 1;
    }
    Ok(count)
}
```

In a video pipeline, register the decoder as a backend and let a `DecodeNode` open it:

```rust
use std::sync::Arc;

use moosicbox_video_codec_mpeg2::Mpeg2DecoderFactory;
use moosicbox_video_pipeline::{BackendPreference, CodecRegistry, nodes::DecodeNode};

let mut registry = CodecRegistry::new();
registry.register_decoder(Mpeg2DecoderFactory::default());
let decode = DecodeNode::new(Arc::new(registry), BackendPreference::any());
```

`examples/decode.rs` decodes a file to raw YUV and prints the speed:

```sh
cargo run --release -p moosicbox_video_codec_mpeg2 --example decode -- in.m2v out.yuv
```

## Testing

`tests/prediction.rs` and `tests/streams.rs` build their bitstreams by hand.
`tests/pipeline.rs` runs the decoder in a pipeline's chain, on hand-built streams and on the
pipeline's Matroska fixtures.
`tests/reference.rs` compares frames with those of an independent decoder and needs fixtures,
without which it is skipped:

```sh
packages/video_pipeline/test_fixtures/generate.sh                   # the pipeline's
packages/video_codec_mpeg2/test_fixtures/generate.sh                # encoded with ffmpeg
packages/video_codec_mpeg2/test_fixtures/generate.sh --conformance  # and the ISO streams
```

## Features

* `simulator` - slice threads and the pipeline run under `switchy_thread`'s deterministic
  simulator
