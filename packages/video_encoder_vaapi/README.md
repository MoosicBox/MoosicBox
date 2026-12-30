# MoosicBox VA-API Video Encoder

H.264, HEVC and AV1 encoding on Intel and AMD GPUs under Linux for the MoosicBox
video pipeline. `libva.so.2` and `libva-drm.so.2` are loaded when the program
runs: building needs neither them nor a GPU, and on a machine without them the
backend says what is missing. The bindings are written by hand against libva's
headers. See `spec/video-pipeline/`.

Keyframes are IDR pictures (AV1: key frames) on the first frame, on request and at
the longest interval allowed, never at scene cuts. There are no B-frames: every
other frame is predicted from the one before it.

The parameter sets and slice headers are written here and handed to the driver.
Some drivers replace them with their own, so opening an encoder codes one grey
picture first and takes the codec configuration from what comes out. A driver
that fails that, or codes another size than asked for, is refused, so that the
next backend can be tried.

## Installation

```toml
[dependencies]
moosicbox_video_encoder_vaapi = "0.6.0"
```

## Usage

```rust
use std::path::Path;

use moosicbox_video_encoder_vaapi::{DEFAULT_DEVICE, VaapiFactory};
use moosicbox_video_pipeline::CodecRegistry;

let mut registry = CodecRegistry::new();
for factory in VaapiFactory::all(Path::new(DEFAULT_DEVICE)) {
    registry.register_encoder(factory); // vaapi-h264, vaapi-hevc, vaapi-av1
}
```

## Tests

The unit tests check the bindings' layout against the sizes and offsets a C
compiler gives for libva's headers, and run the encoder against a stand-in for
the driver. The tests in `tests/gpu.rs` need a GPU and skip without one. They
encode on the first render node with a working VA-API driver, or on
`VAAPI_DEVICE` if set (`LIBVA_DRIVER_NAME` picks the driver, as for any libva
program). With `VAAPI_DUMP_DIR` set they write each stream there as Annex B, for
a decoder to check:

```sh
LIBVA_DRIVER_NAME=radeonsi VAAPI_DEVICE=/dev/dri/renderD129 VAAPI_DUMP_DIR=/tmp \
    cargo test -p moosicbox_video_encoder_vaapi --test gpu -- --nocapture
ffmpeg -v error -i /tmp/h264-1280x720.h264 -f null -
```
