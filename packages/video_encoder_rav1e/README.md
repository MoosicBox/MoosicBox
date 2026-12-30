# MoosicBox Software AV1 Encoder

Software AV1 encoding for the MoosicBox video pipeline, for machines without a
hardware encoder: a quarantined adapter around the Rust crate
[`rav1e`](https://crates.io/crates/rav1e) (BSD-2-Clause). No type of that crate
appears in the API, so the backend can be replaced without touching callers. See
`spec/video-pipeline/`.

Encoded is the Main profile in 8 or 10-bit 4:2:0, with constant quality
(optionally capped), VBR and CBR. Key frames come first, on request and at the
longest interval allowed, never at scene cuts. Each requested key frame starts a
new coding run, so a segment encoded on its own equals the same segment of a
longer run.

## Installation

```toml
[dependencies]
moosicbox_video_encoder_rav1e = "0.6.0"
```

## Speed

rav1e is built without its assembly kernels, which need `nasm` on x86 and make it
several times as fast. A build that has `nasm` turns them on with
`--features rav1e/asm` on this package.

## Usage

In a pipeline, register `Av1EncoderFactory` with the `CodecRegistry`. On its own:

```rust
use moosicbox_video_encoder::{EncodeError, Encoder, InputFrame};
use moosicbox_video_encoder_rav1e::{Av1Encoder, EncoderOptions};
use moosicbox_video_pipeline_models::EncoderSettings;

fn encode(settings: &EncoderSettings, frames: &[InputFrame<'_>]) -> Result<(), EncodeError> {
    let mut encoder = Av1Encoder::open(settings, EncoderOptions::default())?;
    println!("av1C: {} bytes", encoder.config().bytes().len());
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
