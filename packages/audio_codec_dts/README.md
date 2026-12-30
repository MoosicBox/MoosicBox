# MoosicBox DTS Audio Codec

A decoder for DTS and DTS-HD, written in safe Rust from ETSI TS 102 114 V1.6.1:

* **DTS core** (DTS Digital Surround): mono to 5.1, 8 to 48 kHz, with its extensions for a
  back centre (XCH, DTS-ES 6.1), more channels (XXCH), 96 kHz (X96), and higher bit rates (XBR)
* **DTS-HD Master Audio** (XLL): lossless up to 7.1 and 192 kHz, 16 and 24 bits, with or
  without a core. The decoded samples are those that were encoded, bit for bit

`DTS:X` streams play their 7.1 base.

## Installation

```toml
[dependencies]
moosicbox_audio_codec_dts = "0.6.0"
```

## Usage

```rust
use moosicbox_audio_codec_dts::DtsDecoderFactory;
use moosicbox_audio_pipeline::nodes::{AudioDecoderRegistry, DecodeNode};

let decode = DecodeNode::new(AudioDecoderRegistry::new().with(DtsDecoderFactory));
```

A packet holds a core frame with the extension substreams that follow it, or several of those.
`Splitter` cuts an elementary stream into such frames, and `Decoder` decodes them without a
pipeline.

Samples come out as `f32` in the pipeline's channel order, which is exact for 24 bits. If the
lossless part of a frame is damaged, its core is played instead.

## Precision

The lossless decoder is exact. For the lossy ones the specification prescribes no arithmetic,
and this decoder computes in fixed point, as DTS-HD Master Audio needs of its core. Against
other decoders the tests ask for:

| Reference      | Channels                | Largest difference, in steps of 24 bits |
| -------------- | ----------------------- | --------------------------------------- |
| Fixed point    | all but LFE             | 0, or 44 in one stream                  |
| Floating point | LFE at 48 kHz           | 1.25, or 2 with XXCH                    |
| Floating point | LFE at 96 kHz           | 3.5, or 4 with XXCH                     |
| Floating point | others of `dts_es.dts`  | 176 (-93 dB)                            |

The causes, found by comparing both sides with the exact result in double precision:

* The fixed-point reference has 185145 for joint scale factor 70. All editions of the
  specification that have the table (1.2.1 to 1.6.1) print 1.41254, which is 185144, and none
  cites an erratum, so this decoder has that. The surround channels of
  `xch_61_24_48_768.dtshd` differ for it, the only ones of the streams at hand.
* At 48 kHz the LFE channel is off by the last rounding, half a step, and the reference by its
  single precision.
* At 96 kHz the reference uses 1/4 and 3/4 in place of the factors of table 6-11, for up to 2.5
  steps. This decoder rounds twice, for up to 1.
* Undoing the down-mix of XXCH streams raises the LFE channel by √2, and these errors with it.
* In the other channels nearly all of the difference is this decoder's: it is up to 173 steps
  off, the reference 3. Its filter bank rounds to 24 bits, or 22 for loud input, between stages
  that then amplify the error. Lossless streams are relative to just that arithmetic.

Some constants of the arithmetic are not in the specification, or only with too few digits.
They were measured on the output of a reference decoder: the last digits of some window and
cosine values, the LFE filter below lossless audio, and the
factors that join the two bands of 96 kHz audio.

The specification leaves out the code books for prediction and high frequency vectors.
`src/vq/` has them from the `oxideav-dts` crate, under the MIT license in `src/vq/LICENSE`.

## What is not decoded

* DTS Express (LBR)
* More than 8 channels, and sampling rates above 192 kHz
* Channel sets that replace others, and lossless audio in more than two frequency bands
* Streams in 14-bit or little-endian words, as on audio CDs
* The objects of `DTS:X`

These are errors, or the core plays if there is one. Dynamic range control and dialogue
normalization are ignored.

## Testing

`tests/synthetic.rs` needs nothing. `tests/reference.rs` compares with another decoder and
needs fixtures, without which it is skipped:

```sh
packages/audio_codec_dts/test_fixtures/generate.sh   # downloads streams, needs ffmpeg
```

## See Also

* [MoosicBox Audio Pipeline](../audio_pipeline/README.md)
