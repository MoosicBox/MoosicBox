# MoosicBox UPnP

MoosicBox-specific UPnP player implementation for controlling media playback on UPnP/DLNA devices.

This crate provides the MoosicBox integration layer on top of `switchy_upnp`, including:

- **Player**: `UPnP` player implementation that integrates with `MoosicBox` playback system
- **Listener**: Event listener service for monitoring `UPnP` device state changes

## Features

- `api` - Actix-web API support
- `listener` - Event listener service for `UPnP` device monitoring
- `openapi` - OpenAPI/utoipa schema support
- `player` - `UPnP` player implementation
- `simulator` - Simulated `UPnP` devices for testing

Renderers are told exactly what they will be served: the DIDL-Lite resource names the
MIME type of the passthrough file or of the transcode (ADTS AAC, Ogg Opus, MP3), DLNA
features matching the server's seek support (time seek always, byte seek when the response
is byte addressable), and the size whenever the server states it exactly.

While a track plays, the player asks the renderer once a second what it does and follows it:

- A track that stops at its end is followed by the next one of the queue. One that stops
  before that was stopped by somebody else, such as with the renderer's remote control: the
  queue ends there, and playing resumes at the same position. The same goes for a renderer
  that moves on to somebody else's stream, which is left alone.
- Pausing and resuming with the remote control is followed too.
- What a renderer refuses, or doesn't do in time, is an error (`PlayerError::Renderer`), as
  is one that doesn't answer for 30 seconds.
- A renderer that says that it plays, or is paused, at the end of a track for a few seconds,
  or starts it over, is done with it. One that loads for a minute without getting anywhere
  couldn't play it.
- The renderer keeps its own volume. It's read when a track begins and while it plays, and is
  the session's volume (0.0 to 1.0, mapped from the range of its `RenderingControl`). It's set
  only when somebody asks for another one, and never when the renderer doesn't describe the
  range.
- After a minute of pause, the player asks only every ten seconds.
- A renderer that can't be reached when a track is to begin is looked for on the network, as
  it may have another address by now.
- After a restart, the player still pauses and stops the current track if the renderer plays
  it from this server. The queue goes on once it's played from here again.
- The instances of the services are those the renderer's `ConnectionManager` tells, or else 0.

## Installation

Add to your `Cargo.toml`:

```toml
[dependencies]
moosicbox_upnp = { version = "0.1.0" }
```

## Usage

```rust,no_run
use moosicbox_upnp::player::UpnpPlayer;

// UpnpPlayer::new(
//     source_to_music_api,
//     device,
//     service,
//     source,
// )
```

### Public API

- `player::UpnpPlayer`
    - Main UPnP player type used by MoosicBox playback.
    - Constructor: `UpnpPlayer::new(source_to_music_api, device, service, source)`.
    - Implements `moosicbox_player::Player` for playback control, and converts into an `AudioOutputInfo` (`upnp:<udn>`) to be listed as an output.
- `player::UpnpAvTransportService`
    - Wrapper around a discovered UPnP AVTransport service.
    - Converts into an `AudioOutputInfo` to be listed as an output.
- `player::DEFAULT_SEEK_RETRY_OPTIONS`
    - Default retry policy used for UPnP seek behavior.
- `listener` module (enabled by `listener` feature)
    - Service lifecycle entry points: `Service::new(UpnpContext::new())`, `Service::handle()`, `Service::start()`.
    - `Handle::subscribe_media_info(interval, instance_id, udn, service_id, action)`
    - `Handle::subscribe_position_info(interval, instance_id, udn, service_id, action)`
    - `Handle::subscribe_transport_info(interval, instance_id, udn, service_id, action)`
    - `Handle::unsubscribe(subscription_id)`
    - Shutdown support via `listener::Commander` trait (`handle.shutdown()`).
    - Callback types: `MediaInfoSubscriptionAction`, `PositionInfoSubscriptionAction`, `TransportInfoSubscriptionAction`

## License

MPL-2.0
