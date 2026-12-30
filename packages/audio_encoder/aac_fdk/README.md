# MoosicBox AAC Encoder (fdk-aac)

The only crate that knows [fdk-aac](https://crates.io/crates/fdk-aac): an AAC-LC encoder
from interleaved 16-bit PCM to access units, raw (with their `AudioSpecificConfig`, for MP4
and Matroska) or framed as ADTS. No fdk-aac type is in its interface, so another encoder can
take its place.

`moosicbox_audio_encoder` builds the pipeline's nodes on it: `AacPacketEncoder` and the ADTS
encoder.

## Installation

```toml
[dependencies]
moosicbox_audio_encoder_aac_fdk = "0.6.0"
```

## Usage

```rust
use moosicbox_audio_encoder_aac_fdk::{AacConfig, AacFraming, FdkAacEncoder};

let mut encoder = FdkAacEncoder::new(AacConfig {
    sample_rate: 48_000,
    channels: 2,
    bitrate: Some(128_000),
    framing: AacFraming::Raw,
})?;
let mut access_units = vec![];
encoder.encode(&[0; 4_096 * 2], |unit| access_units.push(unit.to_vec()))?;
assert_eq!(access_units.len(), 4_096 / encoder.frame_length());
# Ok::<(), moosicbox_audio_encoder_aac_fdk::AacError>(())
```
