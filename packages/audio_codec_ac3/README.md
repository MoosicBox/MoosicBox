# MoosicBox AC-3 Audio Codec

MoosicBox's own decoder for AC-3 (Dolby Digital; ETSI TS 102 366, ATSC A/52): the sound of
DVDs and of many Blu-rays. Safe Rust throughout, with no third-party codec code.

* Every channel mode from mono to 5.1, and two independent programmes (1+1); 48, 44.1, and
  32 kHz; 32 to 640 kbit/s
* All of the syntax: coupling with phase flags, rematrixing, delta bit allocation, short
  transforms, noise in place of missing mantissas
* Dynamic range control, all, in part, or not at all
* Down-mixes to stereo, matrix stereo, and mono with the levels the stream asks for
* Both CRCs checked; damage is an error, never a panic, and a `DecodeNode` makes it silence

E-AC-3 and versions of AC-3 above 8 are refused as unsupported.

## Installation

```toml
[dependencies]
moosicbox_audio_codec_ac3 = "0.6.0"
```

## Usage

```rust
use moosicbox_audio_codec_ac3::{Ac3DecoderFactory, Ac3Options, Downmix};
use moosicbox_audio_pipeline::nodes::{AudioDecoderRegistry, DecodeNode};

// Every channel, with the dynamic range its maker meant for a living room.
let decode = DecodeNode::new(AudioDecoderRegistry::new().with(Ac3DecoderFactory::default()));

// Stereo with the full range.
let options = Ac3Options {
    dynamic_range_control: 0.0,
    downmix: Some(Downmix::Stereo),
};
let decode = DecodeNode::new(AudioDecoderRegistry::new().with(Ac3DecoderFactory::new(options)));
```

A packet is one or more whole syncframes. `Ac3Header::parse` gives a syncframe's length and
format, for a demuxer that has to find them.

Dialogue normalization is not applied: `Ac3Header::dialogue_level` says how far to turn a
programme down to match others.

## Testing

`src/testing.rs` writes random syncframes that use every part of the syntax, with the
coefficients they stand for. `tests/decode.rs` decodes two small streams of tones.
`tests/reference.rs` compares with an independent decoder and needs fixtures, without which it
is skipped:

```sh
packages/video_pipeline/test_fixtures/generate.sh    # the video pipeline's
packages/audio_codec_ac3/test_fixtures/generate.sh   # every layout and rate, with ffmpeg
AC3_FIXTURES=directory cargo test -p moosicbox_audio_codec_ac3 --test reference -- --nocapture
```

The noise decoders put in place of missing mantissas is random, so two of them agree only to
some 35 to 80 dB, depending on the stream. Without that noise, the random syncframes decode as
they do in liba52, to the precision of `f32`.

## See Also

* [MoosicBox Audio Pipeline](../audio_pipeline/README.md)
