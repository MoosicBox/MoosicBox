# MoosicBox NVENC Video Encoder

H.264, HEVC and AV1 encoding on NVIDIA GPUs for the MoosicBox video pipeline. The
driver's `libnvidia-encode.so.1` and `libcuda.so.1` are loaded when the program
runs: building needs neither them nor a GPU, and on a machine without them the
backend says what is missing. The bindings are written by hand against version
12.0 of the NVENC API, which drivers from 520.56 (Linux) on accept. See
`spec/video-pipeline/`.

Keyframes are IDR pictures on the first frame, on request and at the longest
interval allowed, never at scene cuts, and groups of pictures are closed.

## Installation

```toml
[dependencies]
moosicbox_video_encoder_nvenc = "0.6.0"
```

## Usage

```rust
use moosicbox_video_encoder_nvenc::NvencFactory;
use moosicbox_video_pipeline::CodecRegistry;

let mut registry = CodecRegistry::new();
for factory in NvencFactory::all(0) {
    registry.register_encoder(factory); // nvenc-h264, nvenc-hevc, nvenc-av1
}
```

## Tests

The unit tests check the bindings' layout against the sizes and offsets a C
compiler gives for NVIDIA's header, and run the encoder against a stand-in for
the driver. The tests in `tests/gpu.rs` need a GPU and skip without one.
