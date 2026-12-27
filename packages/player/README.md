# MoosicBox Player

A high-performance audio playback engine with support for multiple audio formats and session-based playback management.

## Opus

Opus encodes and decodes with the native Rust implementation (`decoder-opus`,
`encoder-opus`). `tests/opus_*.rs` play Opus through the player's track path (the
pipeline's demuxer, decoder, and `StartAt` seeks): gapless pre-skip and end trim, header
gain, seeks, chained Ogg sections, surround routing, each coding mode, and encoder
controls, checked against pinned PCM and FFmpeg.

```sh
cargo test -p moosicbox_player --no-default-features \
  --features local,all-decoders,all-encoders --test opus_encode_modes --test opus_backend_tests
```

Two tests compare against the qualified C reference and are ignored unless the runner is
built (see [`opus_native/libopus/README.md`](../opus_native/libopus/README.md)):

```sh
MOOSICBOX_OPUS_REFERENCE_ORACLE=/absolute/path/to/reference_oracle \
cargo test -p moosicbox_player --no-default-features \
  --features local,all-decoders,all-encoders --test opus_encode_modes -- --include-ignored
```

## Overview

The MoosicBox Player is the core audio playback component that provides:

- **Multi-Format Playback**: Support for FLAC, AAC, MP3, and Opus
- **Session Management**: Handle concurrent playback sessions with state tracking
- **Quality Control**: Dynamic format conversion and sample rate resampling
- **Local & Remote Playback**: Play files directly or stream from remote sources
- **HTTP API Integration**: Control playback via REST endpoints

### Playback sessions

`LocalPlayer` plays through a persistent `session::PlaybackSession`: one long-lived audio
pipeline per player (or audio zone) ending in its device sinks. Seek, pause, resume, stop,
and volume act on the running pipeline (nothing is rebuilt or reopened), playlists play
gaplessly with optional crossfades, and progress comes from what the device actually
played. The crossfade is the `playback.crossfadeDuration` of the profile's config file
(`LocalPlayer::with_profile_config`), unless `LocalPlayer::set_crossfade` sets one.

Changing the queue, its order, or how it repeats changes what follows the current track
without a break in it. Nothing buffered of a track that is no longer next is heard: the
device stops at the end of the current track until the new next one is there, which is in
time unless the change comes in the track's last moments. (A next track that has started
already, but was not reported yet, is cut, and so is one started already when the edit comes
from a client that still has the track before it as playing.) Repeating a track or the queue is gapless too.
The end of the queue closes the session and frees its devices, once they had time to play
what they took (their latency and half a second more).

A zone plays to all its outputs at once
(`LocalPlayer::with_outputs`), each converted for its device and trimmed separately; a
failing device is detached while the others keep playing. Playing a local file at another
quality (for example MP3) encodes and decodes it in process and stays seekable.

Playback survives what goes wrong on the way:

* A track that can't be opened or decoded is reported with its reason (`on_playback_error`),
  and the next one plays. When no track of the queue can be played, playback stops after
  one round.
* A server that stalls (10 seconds without data), resets, or answers with an error is asked
  again from the byte reached, with growing pauses for about half a minute; a stream it can't
  continue there (a transcode) is asked for again from the time reached. After that,
  playback stops where it is with that reason, and keeps the queue: play goes on from there.
* An output that takes no audio for 3 seconds is lost. If the player follows the system's
  default output, playback goes on at the same position on the new one, and the listeners
  are told; on Android it pauses, as when headphones are unplugged. If the output was
  chosen, playback pauses with a message that names it, and play uses that output again, or
  says that it is still missing.

## Features

### Audio Format Support

The player supports the following audio formats (when corresponding feature flags are enabled):

- **FLAC** - Lossless high-quality audio (`decoder-flac`, `encoder-flac`)
- **AAC/M4A** - Efficient lossy compression (`decoder-aac`, `encoder-aac`)
- **MP3** - Universal compatibility (`decoder-mp3`, `encoder-mp3`)
- **Opus** - Modern low-latency codec (`decoder-opus`, `encoder-opus`)

### Playback Features

- **Gapless Playback** - Seamless transitions between tracks
- **Seek Support** - Precise position control within tracks
- **Volume Control** - Per-session volume management
- **Pause/Resume** - Full playback state control
- **Queue Management** - Play albums, tracks, or playlists
- **Progress Tracking** - Real-time playback position updates

### Session Management

- **Multiple Sessions** - Support concurrent playback sessions
- **Session State** - Track playing status, position, volume, and quality
- **Playback Targets** - Direct playback to specific audio zones
- **Event System** - Broadcast playback state changes to listeners

## Core Types

### PlaybackHandler

The main interface for controlling playback:

```rust
use moosicbox_player::{PlaybackHandler, Player};

// Create a player implementation (e.g., LocalPlayer)
let mut handler = PlaybackHandler::new(player);

// Control playback
handler.play_item(session_id, profile, item, seek, volume, quality, media_quality, playback_target, retry_options).await?;
handler.pause(retry_options).await?;
handler.resume(retry_options).await?;
handler.seek(position, retry_options).await?;
handler.next_track(seek, retry_options).await?;
handler.previous_track(seek, retry_options).await?;
handler.stop(retry_options).await?;
```

### Player Trait

Implement this trait to create custom player backends:

```rust
#[async_trait]
pub trait Player: std::fmt::Debug + Send {
    // Optional hook: called before play event processing
    // Use this to execute custom logic before playback starts (e.g., state preparation, logging)
    async fn before_play_playback(&self, seek: Option<f64>) -> Result<(), PlayerError> {
        Ok(())
    }
    async fn trigger_play(&self, seek: Option<f64>) -> Result<(), PlayerError>;
    async fn trigger_stop(&self) -> Result<(), PlayerError>;
    async fn trigger_seek(&self, seek: f64) -> Result<(), PlayerError>;
    // Optional hook: called before playback state update
    // Use this to execute custom logic before state changes (e.g., validation, resource preparation)
    async fn before_update_playback(&self) -> Result<(), PlayerError> {
        Ok(())
    }
    // Optional hook: called after playback state update
    // Use this to execute custom logic after state changes (e.g., notifications, cleanup)
    async fn after_update_playback(&self) -> Result<(), PlayerError> {
        Ok(())
    }
    // Optional: sets the volume to the playback's, because somebody asked for it. Only for a
    // player that has a volume of its own, such as a renderer on the network
    async fn trigger_volume(&self, volume: f64) -> Result<(), PlayerError> {
        Ok(())
    }
    async fn trigger_pause(&self) -> Result<(), PlayerError>;
    async fn trigger_resume(&self) -> Result<(), PlayerError>;
    fn player_status(&self) -> Result<ApiPlaybackStatus, PlayerError>;
    fn get_source(&self) -> PlayerSource;
    // Optional: streams from another source from now on, without a break. Returns whether it
    // does: if not, a new player is needed
    fn change_source(&self, source: &PlayerSource) -> bool {
        false
    }
}
```

### Playback

The state object for active playback:

```rust
pub struct Playback {
    pub id: u64,
    pub session_id: u64,
    pub profile: String,
    pub items: Vec<MediaItem>, // tracks and videos
    pub playing: bool,
    pub position: u16,
    pub quality: PlaybackQuality,             // what the server transcodes to
    pub media_quality: MediaQualityRequest,   // what sources are resolved at
    pub progress: f64,
    pub volume: Arc<AtomicF64>,
    pub playback_target: Option<PlaybackTarget>,
    pub abort: CancellationToken,
}
```

## Usage

### Local Player

The `LocalPlayer` (available with the `local` feature) plays audio directly using the audio output backend:

```rust
use moosicbox_player::{PlayerSource, PlaybackHandler};
use moosicbox_player::local::LocalPlayer;
use moosicbox_audio_output::default_output_factory;
use moosicbox_music_models::PlaybackQuality;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Create a local player
    let local_player = LocalPlayer::new(
        PlayerSource::Local,
        None, // playback type (defaults to Default)
    ).await?;

    // Attach an audio output
    let local_player = local_player.with_output(
        default_output_factory().await
            .ok_or("Missing default audio output")?
    );

    // Create a playback handler
    let playback = local_player.playback.clone();
    let output = local_player.output.clone();
    let mut handler = PlaybackHandler::new(local_player)
        .with_playback(playback)
        .with_output(output);

    // Play a track (any media item: a video plays its audio)
    handler.play_item(
        session_id,
        profile,
        MediaItem::Track(track),
        None, // seek
        Some(0.8), // volume
        PlaybackQuality::default(),
        MediaQualityRequest::default(), // the quality to resolve its source at
        None, // playback_target
        None, // retry_options
    ).await?;

    Ok(())
}
```

### Playing Media Items

The queue holds `MediaItem`s: tracks and videos alike. A local track plays from its file
(with the `File` or `Default` playback type); anything else streams from the server's
`/files/media` route, its source resolved at the playback's audio tier with no video
(players play audio only, demuxing it out of a video's container). A library video plays
from the source it was added from.

```rust
use moosicbox_media_models::MediaItem;
use moosicbox_music_api::models::{AudioQualityTier, MediaQualityRequest};
use moosicbox_player::PlaybackHandler;
use moosicbox_music_models::{AudioFormat, PlaybackQuality};

async fn play_example(
    handler: &mut PlaybackHandler,
    items: Vec<MediaItem>,
    session_id: u64,
    profile: String,
) -> Result<(), Box<dyn std::error::Error>> {
    // Play a queue of tracks and videos
    handler.play_items(
        session_id,
        profile.clone(),
        items,
        Some(0),
        None,
        Some(1.0),
        PlaybackQuality::new(AudioFormat::Source),
        MediaQualityRequest::audio_only(AudioQualityTier::Lossless),
        None,
        None,
    ).await?;

    Ok(())
}
```

### Playing Albums

```rust
use moosicbox_music_api::MusicApi;
use moosicbox_music_models::id::Id;

async fn play_album_example(
    handler: &mut PlaybackHandler,
    api: &dyn MusicApi,
    album_id: &Id,
    session_id: u64,
    profile: String,
) -> Result<(), Box<dyn std::error::Error>> {
    // Play an entire album
    handler.play_album(
        api,
        session_id,
        profile,
        album_id,
        None, // position
        None, // seek
        Some(1.0), // volume
        PlaybackQuality::default(),
        MediaQualityRequest::default(),
        None, // playback_target
        None, // retry_options
    ).await?;

    Ok(())
}
```

### Controlling Playback

```rust
use moosicbox_player::DEFAULT_PLAYBACK_RETRY_OPTIONS;

async fn control_playback(
    handler: &mut PlaybackHandler,
) -> Result<(), Box<dyn std::error::Error>> {
    // Pause playback
    handler.pause(Some(DEFAULT_PLAYBACK_RETRY_OPTIONS)).await?;

    // Resume playback
    handler.resume(Some(DEFAULT_PLAYBACK_RETRY_OPTIONS)).await?;

    // Seek to 30 seconds
    handler.seek(30.0, Some(DEFAULT_PLAYBACK_RETRY_OPTIONS)).await?;

    // Skip to next track
    handler.next_track(None, Some(DEFAULT_PLAYBACK_RETRY_OPTIONS)).await?;

    // Go to previous track
    handler.previous_track(None, Some(DEFAULT_PLAYBACK_RETRY_OPTIONS)).await?;

    // Stop playback
    handler.stop(Some(DEFAULT_PLAYBACK_RETRY_OPTIONS)).await?;

    Ok(())
}
```

### Updating Playback State

```rust
async fn update_playback(
    handler: &mut PlaybackHandler,
    session_id: u64,
    profile: String,
) -> Result<(), Box<dyn std::error::Error>> {
    handler.update_playback(
        true,              // modify_playback
        None,              // play
        None,              // stop
        Some(true),        // playing
        Some(2),           // position (track index)
        Some(15.0),        // seek
        Some(0.7),         // volume
        None,              // tracks
        None,              // quality
        Some(session_id),
        Some(profile),
        None,              // playback_target
        true,              // trigger_event
        None,              // retry_options
    ).await?;

    Ok(())
}
```

### Event Handling

Listen for playback state changes:

```rust
use moosicbox_player::{on_playback_event, Playback};
use moosicbox_session::models::UpdateSession;

fn my_event_handler(update: &UpdateSession, playback: &Playback) {
    if let Some(playing) = update.playing {
        println!("Playback state changed: {}", playing);
    }
    if let Some(position) = update.position {
        println!("Track position changed: {}", position);
    }
    if let Some(seek) = update.seek {
        println!("Seek position: {:.2}s", seek);
    }
    if let Some(volume) = update.volume {
        println!("Volume changed: {:.2}", volume);
    }
}

// Register event listener
on_playback_event(my_event_handler);
```

## HTTP API Integration

When used with the MoosicBox Server, the player provides REST endpoints for playback control.
All endpoints require a profile via either `moosicbox-profile` header or `moosicboxProfile` query parameter.

### Play Media Items

```bash
POST /player/play/media?moosicboxProfile=default&sessionId=1&type=TRACK&ids=123&volume=0.8
POST /player/play/media?moosicboxProfile=default&sessionId=1&type=VIDEO&ids=dQw4w9WgXcQ&source=YouTube
```

`type` is `TRACK` or `VIDEO`, `ids` a comma-separated list (ranges for numeric ids), and
`quality` the audio tier to resolve their sources at.

### Play Album

```bash
POST /player/play/album?moosicboxProfile=default&sessionId=1&albumId=456&position=0
```

### Pause/Resume

```bash
POST /player/pause?moosicboxProfile=default
POST /player/resume?moosicboxProfile=default
```

### Seek

```bash
POST /player/seek?moosicboxProfile=default&seek=45.5
```

### Next/Previous Track

```bash
POST /player/next-track?moosicboxProfile=default
POST /player/previous-track?moosicboxProfile=default
```

### Stop

```bash
POST /player/stop?moosicboxProfile=default
```

### Get Status

```bash
GET /player/status?moosicboxProfile=default
```

### Update Playback

```bash
POST /player/update-playback?moosicboxProfile=default&playing=true&position=2&volume=0.7
```

## Configuration

### Feature Flags

The player supports various feature flags for customization:

**Audio Output Backends:**

- `cpal` - Cross-platform audio output (default)
- `jack` - JACK audio server support
- `asio` - ASIO low-latency support (Windows)

**Audio Decoders:**

- `decoder-aac` - AAC audio decoding
- `decoder-flac` - FLAC audio decoding
- `decoder-mp3` - MP3 audio decoding
- `decoder-opus` - Opus audio decoding
- `all-decoders` - Enable all decoders

**Audio Encoders:**

- `encoder-aac` - AAC audio encoding
- `encoder-flac` - FLAC audio encoding
- `encoder-mp3` - MP3 audio encoding
- `encoder-opus` - Opus audio encoding
- `all-encoders` - Enable all encoders

**Other Features:**

- `api` - Enable HTTP API endpoints
- `openapi` - Generate OpenAPI documentation
- `local` - Enable local player implementation
- `profiling` - Enable performance profiling

### PlayerSource

Configure where audio is sourced from:

```rust
use moosicbox_player::PlayerSource;

// Play local files
let source = PlayerSource::Local;

// Stream from remote server
let source = PlayerSource::Remote {
    host: "http://localhost:8001".to_string(),
    query: None,
    headers: None,
};
```

### PlaybackQuality

Specify the output audio format, and optionally the bitrate (kbps, for MP3, AAC, and
Opus) or compression level (0 to 8, for FLAC) to encode it at. `AudioFormat::bitrates`
lists the bitrates offered for each format.

```rust
use moosicbox_music_models::{PlaybackQuality, AudioFormat};

let quality = PlaybackQuality::new(AudioFormat::Source); // Use the source format

let quality = PlaybackQuality::new(AudioFormat::Flac) // Convert to FLAC
    .with_compression_level(Some(8));

let quality = PlaybackQuality::new(AudioFormat::Mp3) // Convert to 192 kbps MP3
    .with_bitrate(Some(192));
quality.validate()?;
```

A stream from a server asks for the same settings with the `bitrate` and
`compressionLevel` query parameters of `/files/media` (and of the player's `/play/*` and
`/update-playback` endpoints).

### PlaybackRetryOptions

Configure retry behavior for operations:

```rust
use moosicbox_player::PlaybackRetryOptions;
use std::time::Duration;

let retry_options = PlaybackRetryOptions {
    max_attempts: 10,
    retry_delay: Duration::from_millis(500),
};
```

## Error Handling

```rust
use moosicbox_player::PlayerError;

match handler.play_item(/* ... */).await {
    Ok(()) => println!("Playback started"),
    Err(PlayerError::TrackNotFound(id)) => {
        eprintln!("Track {} not found", id);
    },
    Err(PlayerError::UnsupportedFormat(format)) => {
        eprintln!("Unsupported audio format: {:?}", format);
    },
    Err(PlayerError::NoPlayersPlaying) => {
        eprintln!("No active playback session");
    },
    Err(PlayerError::PositionOutOfBounds(pos)) => {
        eprintln!("Position {} is out of bounds", pos);
    },
    Err(e) => {
        eprintln!("Playback error: {:?}", e);
    }
}
```

## Architecture

The player is built on several key components:

- **PlaybackHandler** - High-level playback control interface
- **Player trait** - Pluggable player backend system
- **LocalPlayer** - Direct audio output implementation
- **Symphonia integration** - Audio decoding via symphonia
- **Signal chain** - Audio processing pipeline for format conversion
- **Audio output** - Hardware audio output via `moosicbox_audio_output`

## Dependencies

Key dependencies from Cargo.toml:

- `moosicbox_audio_decoder` - Audio format decoding
- `moosicbox_audio_output` - Audio output backends
- `moosicbox_music_api` - Music metadata and track fetching
- `moosicbox_music_models` - Track and album data models
- `moosicbox_session` - Session and playlist management
- `moosicbox_resampler` - Sample rate conversion
- `symphonia` - Audio codec support
- `actix-web` - HTTP API endpoints (with `api` feature)

## See Also

- [MoosicBox Audio Output](../audio_output/README.md) - Audio output backends
- [MoosicBox Audio Decoder](../audio_decoder/README.md) - Audio format decoding
- [MoosicBox Session](../session/README.md) - Session management
- [MoosicBox Music API](../music_api/README.md) - Music metadata API
