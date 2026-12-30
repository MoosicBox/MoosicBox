# MoosicBox LPCM Audio Codec

Decoders for the linear PCM of optical discs, which is uncompressed but not plain: every
packet starts with a header, samples are big-endian, and their bytes or channels are
shuffled.

* **DVD** (`DvdLpcmDecoder`, `Codec::DvdLpcm`): 16, 20, and 24 bits, 1 to 8 channels, 48 and
  96 kHz (and the 44.1 and 32 kHz the header can state). Samples over 16 bits come in groups
  of four (two in mono) with their low bits after them. The packet starts with the three header bytes that
  follow the substream's number, frame count, and access unit pointer
* **Blu-ray** (`BlurayLpcmDecoder`, `Codec::BlurayLpcm`): 16, 20, and 24 bits, mono to 7.1, 48,
  96, and 192 kHz. The packet starts with the four header bytes; its channel assignment gives
  the speakers

Samples come out as `f32` in the pipeline's channel order. That is exact for every bit depth.
A stream that changes its format mid-way is followed.

Plain little- or big-endian PCM, such as Matroska's `A_PCM/INT/LIT`, is not this crate's.

## Installation

```toml
[dependencies]
moosicbox_audio_codec_lpcm = "0.6.0"
```

## Usage

```rust
use moosicbox_audio_codec_lpcm::LpcmDecoderFactory;
use moosicbox_audio_pipeline::nodes::{AudioDecoderRegistry, DecodeNode};

let decode = DecodeNode::new(AudioDecoderRegistry::new().with(LpcmDecoderFactory));
```

## What is not decoded

The DVD header's emphasis and mute flags and its dynamic range byte are ignored.


## Testing

`tests/reference.rs` compares with an independent decoder and needs fixtures, without which it
is skipped:

```sh
packages/video_pipeline/test_fixtures/generate.sh     # the video pipeline's
packages/audio_codec_lpcm/test_fixtures/generate.sh   # every layout, with ffmpeg
```

ffmpeg cannot write every layout: 20 bits, and the channel counts it has no layout for on a
DVD, are tested against packets put together by the tests, as is 24-bit 7.1 on a Blu-ray,
which ffmpeg 6.1 writes wrongly.

## See Also

* [MoosicBox Audio Pipeline](../audio_pipeline/README.md)
