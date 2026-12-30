# MoosicBox VC-1 Decoder

Software VC-1 (SMPTE ST 421) decoding for the MoosicBox video pipeline: the
Advanced profile, which Blu-ray discs and HD DVDs use. Pure Rust, written from
the standard. See `spec/video-pipeline/`.

Decoded are progressive pictures, interlaced frames and field pictures of every
kind (I, P, B, BI and skipped), with slices, intensity compensation, overlap
smoothing, the deblocking filter and range mapping. The Simple and Main
profiles (WMV 9) are refused as unsupported.

## Installation

```toml
[dependencies]
moosicbox_video_codec_vc1 = "0.6.0"
```

## Usage

```rust
use moosicbox_video_codec_vc1::{Packet, Vc1Decoder, Vc1Error};

fn decode(access_unit: &[u8]) -> Result<(), Vc1Error> {
    let mut decoder = Vc1Decoder::new(None)?;
    decoder.send(&Packet::new(access_unit))?;
    decoder.flush();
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

use moosicbox_video_codec_vc1::Vc1DecoderFactory;
use moosicbox_video_pipeline::{BackendPreference, CodecRegistry, nodes::DecodeNode};

let mut registry = CodecRegistry::new();
registry.register_decoder(Vc1DecoderFactory);
let decode = DecodeNode::new(Arc::new(registry), BackendPreference::any());
```

## Tests

`tests/synthetic.rs` builds its streams by hand. `tests/conformance.rs` compares
every frame of the Advanced profile streams in FFmpeg's FATE suite with the
checksums FFmpeg's decoder gives. `test_fixtures/fetch.sh` fetches both; the
tests skip when they are absent (or read them from the directory in
`MOOSICBOX_VC1_FIXTURES`).
