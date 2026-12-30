# MoosicBox Software H.264 Encoder

Software H.264/AVC encoding for the MoosicBox video pipeline, for machines
without a hardware encoder: a quarantined adapter around the pure-Rust crate
[`oxideav-h264`](https://crates.io/crates/oxideav-h264) (MIT, no `unsafe`). No type
of that crate appears in the API, so the backend can be replaced without touching
callers. See `spec/video-pipeline/`.

Encoded are Constrained Baseline, Main and High in 8-bit 4:2:0, with B-frames,
constant quality (optionally capped), VBR and CBR. Keyframes are IDR pictures on
the first frame, on request and at the longest interval allowed. Each requested
keyframe starts a new coding run, so a segment encoded on its own equals the same
segment of a longer run.

## Installation

```toml
[dependencies]
moosicbox_video_encoder_h264_soft = "0.6.0"
```

## Usage

In a pipeline, register `H264EncoderFactory` with the `CodecRegistry`. On its own:

```rust
use moosicbox_video_encoder::{EncodeError, Encoder, InputFrame};
use moosicbox_video_encoder_h264_soft::{EncoderOptions, H264Encoder};
use moosicbox_video_pipeline_models::EncoderSettings;

fn encode(settings: &EncoderSettings, frames: &[InputFrame<'_>]) -> Result<(), EncodeError> {
    let mut encoder = H264Encoder::open(settings, EncoderOptions::default())?;
    println!("avcC: {} bytes", encoder.config().bytes().len());
    for (index, frame) in frames.iter().enumerate() {
        encoder.send(frame, index % 96 == 0)?;
        while let Some(packet) = encoder.receive() {
            println!("{:?} {}", packet.pts, packet.key);
        }
    }
    encoder.flush()?;
    while let Some(packet) = encoder.receive() {
        println!("{:?} {}", packet.pts, packet.key);
    }
    Ok(())
}
```
