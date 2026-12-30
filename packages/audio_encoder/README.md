# MoosicBox Audio Encoder

The audio pipeline's encoder nodes: AAC (ADTS), MP3, FLAC, Ogg Opus (the native Rust encoder),
and WAV.

## Overview

* `pipeline::encoder(&OutputFormat)` - the encoder node for an output format; converters for
  the rates and layouts a codec needs are inserted by the pipeline
* `pipeline::packet_encoder(&OutputFormat)` - the encoder node that emits packets for a muxer
  instead of a stream: `OpusPacketEncoder` (raw Opus packets, mono to 7.1) and
  `AacPacketEncoder` (AAC-LC access units, mono and stereo). Packets carry their position,
  duration, and exact trims; the announced format carries the codec's configuration
  (`OpusHead` or AudioSpecificConfig bytes, `AudioCodecConfig`)
* `pipeline::range` - exact byte ranges of formats with a fixed byte layout (WAV, and MP3 at
  48 kHz CBR without the bit reservoir), encoded from the frames that produce them
* `pipeline::opus` - the Opus node: `OpusSettings` (coding mode, packet duration, bitrate,
  carried in the output format), multistream surround (mapping family one, or an explicit
  layout with `OpusEncoder::multistream`), and `OpusControls` to change bitrate,
  bandwidth, and mode at the next packet boundary while it runs
* `opus_stream::OpusStreamEncoder` - the gapless Ogg Opus stream encoder behind the node:
  exact pre-skip and end trim on the 48 kHz granule clock, and an end-of-stream page.
  `OpusPacketStream` is the same without Ogg

A surround bitrate is split over the streams as libopus splits it.

## Installation

```toml
[dependencies]
moosicbox_audio_encoder = { version = "0.5.0", default-features = false, features = ["opus"] }
```

### Features

* `aac` - fdk-aac, behind its adapter crate `moosicbox_audio_encoder_aac_fdk`; `mp3` - LAME;
  `flac` - flacenc; `opus` - the native Rust Opus encoder (`moosicbox_opus_native`)

All are enabled by default. WAV needs no feature.

## Usage

```rust,no_run
use moosicbox_audio_encoder::{
    opus_stream::OpusEncodeMode,
    pipeline::opus::{OpusEncoder, OpusSettings},
};
use moosicbox_audio_pipeline::{
    Chain,
    models::{ChannelLayout, PortKind, SampleFormat, StreamSpec},
    nodes::{CaptureSink, Signal, ToneSource},
};

let spec = StreamSpec::new(44_100, ChannelLayout::Stereo, SampleFormat::F32);
let tone = ToneSource::new(spec, Signal::Sine { frequency: 440.0, amplitude: 0.5 }, 44_100)?;
let settings = OpusSettings {
    mode: OpusEncodeMode::Silk,
    bitrate: Some(32_000),
    ..OpusSettings::default()
};
let mut chain = Chain::new(tone);
// 44.1 kHz is resampled to an Opus rate automatically.
chain.push(OpusEncoder::new(settings.output_format()));
let (sink, captured) = CaptureSink::new(PortKind::Bytes);
chain.into_segment(sink)?.run_to_end()?;
let ogg_opus = captured.take_bytes();
# Ok::<(), moosicbox_audio_pipeline::PipelineError>(())
```

## Opus modes

`Default` is CELT; `Celt`, `Silk`, and `Hybrid` force a mode; `Auto` lets the encoder
choose and accepts runtime controls. The encoder follows libopus's accepted rates, packet
durations (2.5 to 120 ms), and bitrate clamping; an unsupported combination is an error,
never a silent fallback. Samples beyond full scale are saturated; non-finite samples are an
error.

## See Also

* [MoosicBox Audio Encoder: fdk-aac](aac_fdk/README.md)
* [MoosicBox Audio Pipeline](../audio_pipeline/README.md)
* [MoosicBox Opus Native](../opus_native/README.md)
