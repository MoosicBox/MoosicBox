# MoosicBox Audio Output

The devices audio can play to, as audio pipeline sinks.

## Overview

* `device` - finds output devices (CPAL with the `cpal` feature) and opens pipeline sinks
  playing to them: a lock-free ring feeds the device callback, and the sink's `SinkClock`
  reports what was actually heard (`device::scan_devices`, `device::default_device`,
  `Device::open`)
* `scan_outputs` / `outputs` / `default_output` - what a scan found, as `AudioOutputInfo`
  (a stable id such as `cpal:<device name>`, a name, and the preferred format), for audio
  zones, the app, and the API; `open_device(id)` opens one
* `api` - `GET /audio-output/audio-outputs` lists them (`api` feature)

## Installation

```toml
[dependencies]
moosicbox_audio_output = "0.5.0"
```

### Features

* `cpal` (default) - CPAL devices; `asio`, `jack` - CPAL host backends
* `api` (default), `openapi` (default) - the HTTP endpoint and its schema

## Usage

```rust,no_run
use moosicbox_audio_output::{default_output, open_device, scan_outputs};

# async fn example() -> Result<(), Box<dyn std::error::Error>> {
scan_outputs().await?;
if let Some(output) = default_output().await
    && let Some(device) = open_device(&output.id).await
{
    // A sink to end a playback pipeline with.
    let sink = device.open()?;
}
# Ok(())
# }
```

Playback itself (sessions, gapless queues, seeking, volume) is in `moosicbox_player`.

## See Also

* [MoosicBox Audio Pipeline](../audio_pipeline/README.md)
* [MoosicBox Player](../player/README.md)
