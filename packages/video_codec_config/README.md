# MoosicBox Video Codec Config

Decoder configuration records for MP4 (`avcC`, `hvcC`, `av1C`), built from the
parameter sets encoders write in band, and the matching MP4 sample form of their
access units.

The video encoders (`moosicbox_video_encoder_*`) build their `CodecConfig` with it
and the containers read the records back. See `spec/video-pipeline/`.

## Installation

```toml
[dependencies]
moosicbox_video_codec_config = "0.6.0"
```

## Usage

```rust
use moosicbox_video_codec_config::{ConfigError, avc};

fn first_packet(access_unit: &[u8]) -> Result<(Vec<u8>, Vec<u8>), ConfigError> {
    let config = avc::AvcConfig::from_annex_b(access_unit)?;
    println!("{}x{}", config.info.width, config.info.height);
    let avcc = config.to_codec_config()?.bytes().to_vec();
    Ok((avcc, avc::sample(access_unit)?))
}
```
