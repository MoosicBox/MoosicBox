# MoosicBox Video Filters

What happens to video frames between a decoder and an encoder in the MoosicBox
video pipeline:

* **Pixel formats** - 4:2:0, 4:2:2 and 4:4:4 planar, `NV12` and `P010`, 8 and 10
  bits, limited and full range
* **Scaling** - separable bilinear, bicubic and Lanczos filters with precomputed
  fixed-point taps, to square pixels and even sizes, never upscaling
* **Deinterlacing** - bwdif-style, motion adaptive, at the frame or field rate
* **Inverse telecine** - field matching and decimation (29.97 to 23.976 frames a
  second), with even timestamps
* **Detection** - progressive, interlaced, or telecined, by the decoder's flags
  first and the picture second
* **Bitmap subtitles** - DVD and PGS palette bitmaps with opacity, scaled to the
  frame, optionally only the forced ones
* **Cropping**

The kernels are safe code on plain planar buffers. They split rows among threads
and give the same result whatever the number of threads. See
`spec/video-pipeline/` for the architecture.

## Installation

```toml
[dependencies]
moosicbox_video_filters = "0.6.0"
```

## Usage

```rust
use moosicbox_video_filters::{
    Frame, Threads, convert,
    models::{FrameSpec, PixelFormat},
};

let planar = FrameSpec::new(PixelFormat::Yuv420p, 1920, 1080).unwrap();
let source = Frame::new(planar);

// The form hardware encoders prefer.
let mut upload = Frame::new(planar.with_format(PixelFormat::Nv12));
convert(
    &source.as_frame(),
    &mut upload.as_frame_mut(),
    Threads::available(),
)
.unwrap();
```

In a pipeline, `nodes::converters` gives a chain what its negotiation needs to
convert and scale frames, and `nodes` has a node for every filter:

```rust
use std::num::NonZeroU32;

use moosicbox_video_filters::{
    FieldOptions, Threads,
    nodes::{DeinterlaceNode, ScaleNode, converters},
};
use moosicbox_video_pipeline::{Chain, Source};

fn rung(decoded: impl Source) -> Chain {
    let mut chain = Chain::new(decoded).with_converters(converters(Threads::available()).into());
    chain.push(DeinterlaceNode::new(FieldOptions::default()));
    chain.push(ScaleNode::to_height(NonZeroU32::new(720).unwrap()));
    chain
}
```

## Features

* `simulator` - run the row workers under switchy's deterministic simulator
