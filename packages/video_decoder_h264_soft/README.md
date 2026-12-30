# MoosicBox Software H.264 Decoder

Software H.264/AVC decoding for the MoosicBox video pipeline: a quarantined
adapter around the pure-Rust crate [`altc264`](https://crates.io/crates/altc264)
(MIT, no dependencies). No type of that crate appears in the API, so the backend
can be replaced without touching callers. See `spec/video-pipeline/`.

Decoded are Baseline to High 4:4:4 Predictive in 8 or 10 bits, with CAVLC and
CABAC, B-frames, field pictures and MBAFF, in Annex B or `avcC` framing. Of a
Blu-ray 3D stream the base view is decoded.

## Installation

```toml
[dependencies]
moosicbox_video_decoder_h264_soft = "0.6.0"
```

## Usage

```rust
use moosicbox_video_decoder_h264_soft::{DecoderOptions, H264Decoder, H264Error, Packet};

fn decode(annex_b: &[u8]) -> Result<(), H264Error> {
    let mut decoder = H264Decoder::new(None, DecoderOptions::default())?;
    decoder.send(&Packet::new(annex_b))?;
    decoder.flush()?;
    while let Some(picture) = decoder.receive()? {
        println!("{:?} {:?}", picture.spec(), picture.field());
    }
    Ok(())
}
```

In a video pipeline, register the decoder as a backend and let a `DecodeNode`
open it:

```rust
use std::sync::Arc;

use moosicbox_video_decoder_h264_soft::H264DecoderFactory;
use moosicbox_video_pipeline::{BackendPreference, CodecRegistry, nodes::DecodeNode};

let mut registry = CodecRegistry::new();
registry.register_decoder(H264DecoderFactory::default());
let decode = DecodeNode::new(Arc::new(registry), BackendPreference::any());
```

## Tests

`test_fixtures/fetch.sh` fetches the conformance streams of FFmpeg's FATE suite
and FFmpeg's checksums of their frames. The conformance tests compare every frame
with them, and skip when they are absent (or read them from the directory in
`MOOSICBOX_H264_FIXTURES`).
