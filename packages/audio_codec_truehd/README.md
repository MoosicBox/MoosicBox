# MoosicBox TrueHD Audio Codec

A decoder for the lossless audio of Blu-rays and DVD-Audio, written in safe Rust:

* **Dolby TrueHD**: up to 7.1 channels, 44.1 to 192 kHz. Of the presentations in a stream it
  plays the one with the most channels up to 7.1, which for Dolby Atmos is the 7.1 one
* **Meridian Lossless Packing** (MLP): mono to 5.1, 16 to 24 bits, 44.1 to 192 kHz

The decoded samples are those that were encoded, bit for bit. Streams hold a check of that,
which `Decoder::checks` counts.

## Installation

```toml
[dependencies]
moosicbox_audio_codec_truehd = "0.6.0"
```

## Usage

```rust
use moosicbox_audio_codec_truehd::TrueHdDecoderFactory;
use moosicbox_audio_pipeline::nodes::{AudioDecoderRegistry, DecodeNode};

let decode = DecodeNode::new(AudioDecoderRegistry::new().with(TrueHdDecoderFactory));
```

Both formats are `Codec::TrueHd`. A packet holds one or more whole access units, of 1/1200 or
1/1102.5 s each. `Splitter` cuts an elementary stream into them, and `Decoder` decodes them
without a pipeline.

Samples come out as `f32` in the pipeline's channel order, which is exact for 24 bits.

Decoding can only start at some access units, at least every 128th. After a damaged one there
is silence until the next of those. A damaged unit is found by its checksums, and not played.

## What is not decoded

* The objects of Dolby Atmos, and presentations of up to 16 channels
* MLP with two groups of channels at different sampling rates, which is an error
* The AC-3 frames that Blu-rays put between TrueHD access units: they are for the demuxer to
  separate
* Dynamic range control and dialogue normalization are ignored
* Speakers without a name in the pipeline: a wide or direct pair plays from the sides if
  nothing else does, and other layouts come out as discrete channels

## Testing

`tests/synthetic.rs` needs nothing: a small encoder in it makes streams with what public ones
lack. `tests/reference.rs` compares with another decoder and needs fixtures, without which it
is skipped:

```sh
packages/audio_codec_truehd/test_fixtures/generate.sh   # downloads and encodes, needs ffmpeg
```

There is no public specification of the bit stream. The layout of its fields and the table of
the noise generator are from the source of the `truehd` crate (Apache-2.0).

## See Also

* [MoosicBox Audio Pipeline](../audio_pipeline/README.md)
