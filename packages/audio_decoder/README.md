# MoosicBox Audio Decoder

The audio pipeline's demuxer and decoder nodes on [Symphonia](https://github.com/pdeljanov/Symphonia),
with the native Rust Opus decoder (`moosicbox_opus`) for Ogg Opus.

## Overview

* `pipeline::SymphoniaDemuxer` - a pipeline source reading a container (a file, a reader, or
  bytes from an upstream segment) and emitting its audio track's packets; seeks by time or
  by exact frame position
* `pipeline::SymphoniaDecoder` - a pipeline processor decoding packets into pooled
  planar `f32` blocks, with gapless trimming and a per-packet error policy
* `pipeline::probe` / `pipeline::probe_file` - a container's audio format and duration
* `create_format_probe` - symphonia's formats plus the standalone Ogg Opus reader
* `DecodeOptions` - symphonia's decoder options (gapless trimming, verification)

## Installation

```toml
[dependencies]
moosicbox_audio_decoder = { version = "0.5.0", features = ["all-formats"] }
```

### Features

* `aac`, `flac`, `mp3`, `opus` - codec support (`opus` is the native Rust decoder)
* `all-formats` - every codec; `all-os-formats` - all but `mp3`

## Usage

```rust,no_run
use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{Chain, models::PortKind, nodes::CaptureSink};

let mut chain = Chain::new(SymphoniaDemuxer::open("song.flac")?);
chain.push(SymphoniaDecoder::default());
let (sink, captured) = CaptureSink::new(PortKind::Pcm);
chain.into_segment(sink)?.run_to_end()?;
let interleaved = captured.take_interleaved();
# Ok::<(), moosicbox_audio_pipeline::PipelineError>(())
```

For playback, transcoding, and seeking across threads, build these nodes into a
`PipelineBuilder` (see `moosicbox_audio_pipeline`).

## Tests

`tests/characterization.rs` decodes every fixture in `packages/audio_pipeline/test_fixtures/`
and compares a summary (rate, channels, frames, sample hash) with
`tests/characterization.golden`. `tests/opus_decode.rs` decodes real stateful SILK and
hybrid Ogg Opus and compares with pinned reference PCM.

## Limitations

* Gapless AAC in MP4 is not trimmed: symphonia's MP4 reader ignores the edit list (K24 in
  `spec/audio-pipeline/plan.md`).

## See Also

* [MoosicBox Audio Pipeline](../audio_pipeline/README.md)
* [MoosicBox Opus](../opus/README.md)
