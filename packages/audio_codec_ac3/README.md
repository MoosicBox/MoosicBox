# MoosicBox AC-3 Audio Codec

MoosicBox's own decoder for AC-3 (Dolby Digital; ETSI TS 102 366, ATSC A/52), the sound of
DVDs and of many Blu-rays, and for E-AC-3 (Dolby Digital Plus; annex E of the same), that of
streaming services and of Blu-rays beyond 5.1. Safe Rust throughout, with no third-party codec
code.

* Every channel mode from mono to 5.1, and two independent programmes (1+1); 48, 44.1, and
  32 kHz; 32 to 640 kbit/s
* All of the syntax: coupling with phase flags, rematrixing, delta bit allocation, short
  transforms, noise in place of missing mantissas
* Dynamic range control, all, in part, or not at all
* Down-mixes to stereo, matrix stereo, and mono with the levels the stream asks for
* Both CRCs checked; damage is an error, never a panic, and a `DecodeNode` makes it silence

And for E-AC-3:

* Syncframes of one to six blocks, at up to 6 Mbit/s
* The adaptive hybrid transform, spectral extension, enhanced coupling, and the correction of
  noise before transients
* Dependent substreams, for 7.1 and other layouts beyond 5.1, also on top of AC-3; other
  programmes in the stream are passed over
* The LFE channel in stereo down-mixes, where the stream gives it a level

Not decoded: Atmos objects (the channels they are mixed into play), sample rates below 32 kHz
(reserved in the current edition of the standard; an earlier one had them, without their bit
allocation), and versions 9, 10, and above 16. These last two are refused as unsupported.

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

A packet is one or more whole syncframes, together with the dependent substreams that follow
them. `Ac3Header::parse` gives a syncframe's length and format, and what it is part of, for a
demuxer that has to find them.

Dialogue normalization is not applied: `Ac3Header::dialogue_level` says how far to turn a
programme down to match others.

## Testing

`src/testing.rs` writes random syncframes that use every part of the syntax, with the
coefficients they stand for; `src/testing/enhanced.rs` does so for E-AC-3. `tests/decode.rs`
decodes three small streams of tones.
`tests/reference.rs` compares with an independent decoder and needs fixtures, without which it
is skipped:

```sh
packages/video_pipeline/test_fixtures/generate.sh    # the video pipeline's
packages/audio_codec_ac3/test_fixtures/generate.sh   # every layout and rate, with ffmpeg
AC3_FIXTURES=directory cargo test -p moosicbox_audio_codec_ac3 --test reference -- --nocapture
```

The noise decoders put in place of missing mantissas is random, so two of them agree only to
some 33 to 79 dB, depending on the stream. In the streams ffmpeg encodes, the difference is as
large as two independent noises, to 0.6 dB. Without that noise, the random syncframes decode as
they do in liba52, to the precision of `f32`. E-AC-3 with enough bits to need no noise agrees
with ffmpeg to 107 dB, and to 82 dB after a down-mix, as the standard gives the levels of that
with three digits and ffmpeg has them exact. Of the commercial E-AC-3 streams, those that make up their top by
spectral extension agree to 31 and 34 dB, others to 41 to 62 dB, and one that is next to silent
to 13 dB. ffmpeg's noise is 5 dB louder in channels with a hybrid transform, and there even
where the stream asks for none.

ffmpeg supports neither enhanced coupling nor the correction of noise before transients, and no
stream at hand uses them. They are tested against the standard's text alone.

## See Also

* [MoosicBox Audio Pipeline](../audio_pipeline/README.md)
