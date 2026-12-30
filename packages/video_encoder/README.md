# MoosicBox Video Encoder

What the video encoder backends of the MoosicBox video pipeline share, so that
each backend holds only what is particular to it. See `spec/video-pipeline/`.

- `Encoder`: what a backend implements, and `PipelineEncoder`, which makes the
  pipeline's `VideoEncoder` of it
- `InputFrame`: borrowed planar or semi-planar pictures, copied row by row into
  whatever layout and pitch a backend wants
- `EncodedPacket` and `EncodeError`: what comes out
- `KeySchedule`: keyframes on the first frame, on request, and at the longest
  interval allowed, and nowhere else
- `Timeline`: presentation and decoding timestamps through B-frame reordering
- `synthetic` (feature): moving test pictures and PSNR, for the backends' tests

The backends are `moosicbox_video_encoder_nvenc`, `moosicbox_video_encoder_vaapi`,
`moosicbox_video_encoder_h264_soft` and `moosicbox_video_encoder_rav1e`.

## Installation

```toml
[dependencies]
moosicbox_video_encoder = "0.6.0"
```
