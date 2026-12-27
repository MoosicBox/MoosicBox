# MoosicBox Files

A comprehensive file handling and streaming utility library for the MoosicBox ecosystem. Provides functions for downloading, saving, and managing files with support for progress monitoring, cover art extraction, audio track streaming, and HTTP API endpoints for serving media content.

## Features

Core features (always available):

- **File Download**: Download files from remote URLs with HTTP client support
- **Stream Saving**: Save byte streams to files with progress monitoring
- **Progress Tracking**: Monitor download progress and speed during file operations
- **Cover Art Handling**: Extract and save album cover art from audio tags
- **Content Length Detection**: Get remote file sizes via HTTP HEAD requests
- **Filename Sanitization**: Clean filenames for filesystem compatibility
- **Error Handling**: Detailed error types for different failure scenarios

With optional features enabled:

- **Media Streaming**: Serve any media item (tracks and videos) by `type`, `id`, and `source`: its source as it is or its audio transcoded, plus metadata and visualizations (requires `files` feature)
- **Album/Artist Artwork**: Fetch, cache, and manage album and artist cover images (requires `files` feature)
- **HTTP Range Support**: Parse HTTP byte range requests (requires `range` feature); enable `/media` range responses with `track-range`
- **REST API Endpoints**: Actix-web endpoints for serving files, media, and artwork (requires `api` feature)
- **Audio Codec Support**: Decode/encode various audio formats including AAC, FLAC, MP3, and Opus (requires decoder/encoder features)

### Serving media

Every media route names its item with `type` (`TRACK` or `VIDEO`), `id`, and `source` (the
library when not given):

| Endpoint | Returns |
| --- | --- |
| `GET /files/media` | The item's bytes: its source, or its audio transcoded (`format`, `bitrate`, `compressionLevel`, `seek`) |
| `GET /files/media/info` | The item's `MediaInfo`: title, subtitle, duration, artwork, `StreamFormat`, and the item |
| `GET /files/medias/info` | Several items' `MediaInfo` (`ids`, comma separated, ranges for numeric ids) |
| `GET /files/medias/url` | Several items' source URLs at a `quality` (and `video`) |
| `GET /files/media/visualization` | The item's waveform points (`/stream` for them as it decodes) |

### Serving artwork

| Endpoint | Returns |
| --- | --- |
| `GET /files/albums/{id}/{w}x{h}` | An album's cover, resized |
| `GET /files/artists/{id}/{w}x{h}` | An artist's cover, resized |
| `GET /files/videos/{id}/{w}x{h}` | A video's thumbnail, covering the box |
| `GET /files/channels/{id}/{w}x{h}` | A channel's avatar, covering the box |
| `GET /files/video-playlists/{id}/{w}x{h}` | A video playlist's thumbnail, covering the box |

Each takes `source` (the library when not given). Sizes go up to 4096x4096.

Covers are scaled down to fit the size, never enlarged, and cached under the
cache directory's `covers/`. A cover whose image file changes is made again.
Clients may show one for an hour, and then ask with its `ETag` whether it
changed. Cached images are removed after 30 days, and made again when asked for.

Video artwork
(`files::video_artwork`) comes from the source's `VideoApi::artwork`: the
smallest of its sizes that covers the box is fetched (falling back to the
next best when one fails), scaled down without cropping or enlarging,
encoded as WebP, and cached under the cache directory's `covers/`. Clients
never fetch a source's image hosts themselves.

The source is resolved at `quality` (`LOW`, `STANDARD`, `LOSSLESS`, `HI_RES`, `HIGHEST`) and
`video` (`NONE`, `BEST`, `MAX_HEIGHT:<pixels>`), through `MediaApis`: a library item added
from a source plays from that source. A remote source's URL is cached until shortly before
its `expires_at`, and is resolved again when it's expiring or the upstream refuses it (`401`,
`403`, `410`), before or while it's read (`files::remote`).

`/media` responses are built by `track_http::serve_media_request` (transport neutral; the
actix endpoint and the tunnel use it), in one of four tiers:

- **Passthrough**: the file's own bytes with exact byte ranges
- **Time seek**: any transcode started at a time (`seek` query, or DLNA `TimeSeekRange`),
  streamed as it encodes (`files::track_stream::transcode`)
- **Range addressable**: profiles with a fixed byte layout (WAV, and MP3 at 48 kHz CBR
  without the bit reservoir) serve exact ranges by encoding only the requested part
- **Shared run**: other transcodes are encoded once and shared; ranges are exact once the
  run has completed

A transcode encodes at the `bitrate` query parameter (kbps; MP3, AAC, and Opus) or
`compressionLevel` (0 to 8; FLAC) when given. A bitrate always encodes, even a source
already in the requested format, and each setting is its own shared run.

Responses carry `x-moosicbox-transcode-tier` and DLNA headers (`dlna` module) describing what they
are.

### Segmented streaming (HLS and MPEG-DASH)

With the `api` and `encoder-aac` features, an item's audio can also be streamed in segments, for
players that want HLS or DASH. It is encoded to AAC-LC at each bitrate a client asks
for and packaged as fragmented MP4: one initialization segment and numbered media segments of
about the requested duration, which played in order are the whole track. Every bitrate has
the same segments, so a player can switch bitrates between any two of them.

| Endpoint | Returns |
| --- | --- |
| `GET /files/media/hls/master.m3u8` | The HLS multivariant playlist: a media playlist per bitrate |
| `GET /files/media/hls/media.m3u8` | The HLS media playlist of one bitrate |
| `GET /files/media/dash/manifest.mpd` | The DASH manifest, with a representation per bitrate |
| `GET /files/media/{hls,dash}/init.mp4` | The initialization segment of one bitrate |
| `GET /files/media/{hls,dash}/{number}.m4s` | Media segment `number` (from 1) of one bitrate |

They all take the item's `type` and `id`, and optionally its `source` and source `quality`, as
`/media` does, plus:

- `bitrates`: the bitrates a playlist or manifest lists, in kbps, comma separated (320, 256,
  192 and 128 when not given)
- `bitrate`: the bitrate of a media playlist or segment (320 when not given)
- `segmentDuration`: about how long each segment is, in seconds, from 1 to 30 (6 when not
  given)

Addresses in playlists and manifests are relative and keep the query they were requested
with (so a `moosicboxProfile` or credentials there carry over), so a player only needs the
first URL, for example `/files/media/hls/master.m3u8?type=TRACK&id=123&moosicboxProfile=master`.

The first request for a bitrate starts encoding the track, and every request for that track and
bitrate shares the encode. Where the segments are cut follows from the track's length, so the
playlists, the manifest and the initialization segment are answered as soon as the encode has
started, and a media segment as soon as its own audio is encoded. A segment far ahead of the
encode (a player seeking) starts an encode of its own from there, which lines up with
the one from the start. A track whose container doesn't state its length is encoded whole
before its playlists are answered. Encoded tracks are kept in memory, up to 256 MiB, and the
least recently used are dropped first.

The encoder starts its output with a little silence (its priming). The initialization segment
has an edit list that skips it, so players that honor edit lists (browsers playing through
Media Source Extensions, such as hls.js and dash.js) start at the track's first sample and play
consecutive tracks without a gap. HLS and DASH have no playlist or manifest setting of their own
for it.

Every endpoint answers `HEAD`, and a single byte range (`Range: bytes=...`) with `206 Partial
Content`. MPEG-TS and WebM segments aren't offered.

`tests/segmented_players.rs` plays a generated track with hls.js, dash.js and Chromium's own HLS
support in a headless Chromium. It needs a Chromium and the network, so it is ignored by default:

```sh
CHROMIUM=/path/to/chrome cargo test -p moosicbox_files --test segmented_players -- --ignored
```

In the flake's HyperChad shell, `PLAYWRIGHT_BROWSERS_PATH` is set and `CHROMIUM` isn't needed.

## Installation

Add this to your `Cargo.toml`:

```toml
[dependencies]
moosicbox_files = "0.1.4"

# Enable additional features
# moosicbox_files = { version = "0.1.4", features = ["files", "range", "api"] }
```

## Usage

### Basic File Operations

```rust
use moosicbox_files::{save_bytes_to_file, sanitize_filename};
use std::path::Path;

fn main() -> Result<(), std::io::Error> {
    // Sanitize filename for filesystem compatibility
    let safe_filename = sanitize_filename("My Song: The Best! (2023)");
    println!("Safe filename: {}", safe_filename); // "My_Song__The_Best___2023_"

    // Save bytes to file
    let data = b"Hello, world!";
    let path = Path::new("output.txt");
    save_bytes_to_file(data, path, None)?;

    // Save bytes starting at specific position
    let more_data = b"Additional content";
    save_bytes_to_file(more_data, path, Some(13))?; // Append after "Hello, world!"

    Ok(())
}
```

### Downloading Files from URLs

```rust
use moosicbox_files::{fetch_and_save_bytes_from_remote_url, get_content_length};
use switchy_http::Client;
use std::path::Path;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new();
    let url = "https://example.com/file.mp3";
    let path = Path::new("downloaded_file.mp3");

    // Get file size before downloading
    let content_length = get_content_length(url, None, None).await?;
    if let Some(size) = content_length {
        println!("File size: {} bytes", size);
    }

    // Download and save file
    let saved_path = fetch_and_save_bytes_from_remote_url(&client, path, url, None).await?;
    println!("File saved to: {}", saved_path.display());

    Ok(())
}
```

### Streaming with Progress Monitoring

```rust
use moosicbox_files::{fetch_bytes_from_remote_url, save_bytes_stream_to_file_with_progress_listener};
use switchy_http::Client;
use std::path::Path;
use std::pin::Pin;
use std::future::Future;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new();
    let url = "https://example.com/large_file.zip";
    let path = Path::new("large_file.zip");

    // Get stream from URL
    let stream = fetch_bytes_from_remote_url(&client, url, None).await?;

    // Save with progress monitoring
    let progress_callback = Box::new(|bytes_read: usize, total_bytes: usize| {
        let percentage = if total_bytes > 0 {
            (bytes_read as f64 / total_bytes as f64) * 100.0
        } else {
            0.0
        };
        println!("Downloaded: {} / {} bytes ({:.1}%)", bytes_read, total_bytes, percentage);
        Box::pin(async {}) as Pin<Box<dyn Future<Output = ()> + Send>>
    });

    save_bytes_stream_to_file_with_progress_listener(
        stream,
        path,
        None,
        Some(progress_callback),
    ).await?;

    println!("Download completed!");
    Ok(())
}
```

### Speed Monitoring

```rust
use moosicbox_files::{fetch_bytes_from_remote_url, save_bytes_stream_to_file_with_speed_listener};
use switchy_http::Client;
use std::path::Path;
use std::pin::Pin;
use std::future::Future;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new();
    let url = "https://example.com/file.mp4";
    let path = Path::new("file.mp4");

    let stream = fetch_bytes_from_remote_url(&client, url, None).await?;

    // Monitor download speed
    let speed_callback = Box::new(|speed_bps: f64| {
        let speed_kbps = speed_bps / 1024.0;
        let speed_mbps = speed_kbps / 1024.0;
        println!("Download speed: {:.2} Mbps ({:.2} KB/s)", speed_mbps, speed_kbps);
        Box::pin(async {}) as Pin<Box<dyn Future<Output = ()> + Send>>
    });

    let progress_callback = Some(Box::new(|read: usize, total: usize| {
        println!("Progress: {} / {} bytes", read, total);
        Box::pin(async {}) as Pin<Box<dyn Future<Output = ()> + Send>>
    }));

    save_bytes_stream_to_file_with_speed_listener(
        stream,
        path,
        None,
        speed_callback,
        progress_callback,
    ).await?;

    Ok(())
}
```

### Cover Art Handling

```rust
use moosicbox_files::search_for_cover;
use moosicbox_audiotags::AudioTag;
use std::path::PathBuf;

#[tokio::main]
async fn main() -> Result<(), std::io::Error> {
    let music_dir = PathBuf::from("/path/to/music/album");
    let filename = "album";
    let save_path = Some(PathBuf::from("/path/to/covers"));

    // Search for existing cover or extract from audio tags
    let cover_path = search_for_cover(
        music_dir,
        filename,
        save_path,
        None, // Could pass audio tag here for extraction
    ).await?;

    match cover_path {
        Some(path) => println!("Cover found/created at: {}", path.display()),
        None => println!("No cover art available"),
    }

    Ok(())
}
```

### Custom Headers and Range Requests

```rust
use moosicbox_files::{fetch_bytes_from_remote_url, get_content_length};
use switchy_http::Client;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new();
    let url = "https://api.example.com/protected/file.mp3";

    // Custom headers for authentication
    let headers = vec![
        ("Authorization".to_string(), "Bearer token123".to_string()),
        ("User-Agent".to_string(), "MoosicBox/1.0".to_string()),
    ];

    // Get partial content length (range request)
    let partial_length = get_content_length(url, Some(0), Some(1023)).await?;
    println!("First 1024 bytes available: {:?}", partial_length);

    // Fetch with custom headers
    let stream = fetch_bytes_from_remote_url(&client, url, Some(&headers)).await?;

    // Process stream...
    Ok(())
}
```

## API Reference

### Core Functions (always available)

- `save_bytes_to_file()` - Save byte array to file with optional offset
- `save_bytes_stream_to_file()` - Save async byte stream to file
- `fetch_bytes_from_remote_url()` - Get byte stream from URL
- `fetch_and_save_bytes_from_remote_url()` - Download and save in one operation
- `get_content_length()` - Get remote file size via HTTP HEAD
- `sanitize_filename()` - Clean filename for filesystem use

### Progress Monitoring (always available)

- `save_bytes_stream_to_file_with_progress_listener()` - Save with progress callbacks
- `save_bytes_stream_to_file_with_speed_listener()` - Save with speed monitoring

### Cover Art Support (always available)

- `search_for_cover()` - Find existing cover or extract from audio tags

### Additional Modules (feature-gated)

With the `files` feature enabled:

- `files::track` - Media sources (`get_media_source`), info, sizes, bytes, and visualizations
- `files::remote` - Remote URLs renewed when they expire or are refused
- `files::album` - Album cover art handling
- `files::artist` - Artist artwork handling
- `files::track_stream` - Transcodes on the audio pipeline (`transcode`, `transcode_to`)
- `files::shared_run` - Transcodes encoded once and shared by concurrent and later requests

With the `api` feature enabled:

- `api` - Actix-web endpoints for file serving, media streaming, and artwork delivery
- `api::bind_services(scope)` - Register all files endpoints on an Actix `Scope`

With the `range` feature enabled:

- `range` - HTTP byte range parsing utilities
- `range::Range` - Range type with optional `start`/`end` bounds
- `range::parse_range()` / `range::parse_ranges()` - Parse one or more byte range expressions

## Error Handling

The library provides specific error types for different operations:

- `GetContentLengthError` - HTTP or parsing errors when getting content length
- `SaveBytesStreamToFileError` - IO errors during stream-to-file operations
- `FetchAndSaveBytesFromRemoteUrlError` - Network or file errors during downloads
- `FetchCoverError` - Errors when handling cover art operations

## Cargo Features

The package provides several optional features:

- `files` - Enable track management, album/artist handling, and audio file pooling
- `range` - Enable HTTP range request support
- `track-range` - Enable byte-range handling on the `/media` API endpoint
- `api` - Enable Actix-web API endpoints for file serving (implies `files` and `range`)
- `openapi` - Enable OpenAPI/utoipa documentation support
- `image` - Enable image processing with `moosicbox_image`
- `libvips` - Enable libvips backend for image processing
- `profiling` - Enable profiling support

Audio format features (decoder/encoder support):

- `all-decoders` / `all-encoders` - Enable all supported codecs
- `decoder-aac`, `decoder-flac`, `decoder-mp3`, `decoder-opus` - Individual decoder features
- `encoder-aac`, `encoder-flac`, `encoder-mp3`, `encoder-opus` - Individual encoder features

## Dependencies

Core dependencies:

- `switchy_http` - HTTP client functionality with streaming support
- `switchy_fs` - Cross-platform async filesystem operations
- `switchy_time` - Cross-platform time utilities
- `moosicbox_audiotags` - Audio tag parsing for cover art extraction
- `moosicbox_stream_utils` - Stream monitoring and utilities
- `moosicbox_config` - Configuration management
- `tokio` - Async runtime support
- `bytes` - Efficient byte buffer management
- `futures` - Asynchronous stream processing

Optional dependencies (enabled by features):

- `actix-web` / `actix-files` - Web server framework (with `api` feature)
- `moosicbox_music_api` / `moosicbox_music_models` - Music API integration (with `files` feature)
- `moosicbox_audio_decoder` / `moosicbox_audio_encoder` / `moosicbox_audio_pipeline` - Decoding, encoding, and transcoding (with decoder/encoder features)
- `moosicbox_image` - Image processing (with `image` feature)
- `utoipa` - OpenAPI documentation (with `openapi` feature)

### Explicit encoder settings

`files::track_stream::transcode_to(source, &output, format, &options)` transcodes to a
full `OutputFormat`, encoder settings included (for example an Opus mode and packet
duration from `moosicbox_audio_encoder::pipeline::opus::OpusSettings`). Every transcode
streams as it encodes, and a failure mid-stream ends the body with an error.
