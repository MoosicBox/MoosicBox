# MoosicBox YouTube Models

Types for the YouTube provider (`moosicbox_youtube`) that other crates need
without depending on the provider: its settings and how they layer, and what
its InnerTube client reads.

## Overview

- **`YoutubeConfigLayer`**: one source's settings, every field optional. The
  config file, the environment (`YOUTUBE_*` variables), and the profile
  database each give one; later layers win field by field.
- **`YoutubeConfig`**: the merged, validated settings with defaults filled in
- **`AuthMode`**: `ANONYMOUS`, `COOKIES`, `BROWSER_COOKIES`, or `OAUTH`
- **`CookieSource`**: a pasted Netscape jar, a `cookies.txt` file, or a
  browser profile for yt-dlp's `--cookies-from-browser`
- **`PoTokenConfig`**: `NONE`, `STATIC:<token>`, or `PROVIDER_URL:<url>`
- **`YtDlpProvisioning`**: yt-dlp from the `PATH`, an explicit binary, or a
  managed download on the stable or nightly channel
- **`innertube`**: videos, channels, and playlists as InnerTube describes
  them (`YtVideo`, `YtChannel`, `YtPlaylist`, `SearchItem`), pages with their
  continuation token (`ItemsPage`), search filters and channel tabs with
  their request `params`, watch pages, and player metadata with its
  `Playability`
- **`extract`**: what a stream extractor resolves a video into:
  `ExtractedVideo` (metadata, formats, and when their URLs expire),
  `ExtractedFormat` (itag, URL, `StreamProtocol`, headers, and a
  `moosicbox_media_models::StreamFormat`), and `ExtractorStatus`
- **`ManagedInstall`**, **`UpdateOutcome`**: a managed yt-dlp install
  (channel, asset, SHA-256, version, install and check times) and what an
  update check did
- **`status`**: what the `/youtube/status` and `/youtube/provisioning`
  endpoints report (`YoutubeStatus`, `ProvisioningStatus`, `AuthStatus`),
  without cookies or tokens

## Features

- `openapi`: `utoipa` schemas

## Installation

```toml
[dependencies]
moosicbox_youtube_models = { version = "0.5.0", features = ["openapi"] }
```

## Usage

```rust
use moosicbox_youtube_models::{
    auth::AuthMode,
    config::{YoutubeConfig, YoutubeConfigLayer},
};

let file: YoutubeConfigLayer = serde_json::from_str(
    r#"{"cookies": {"type": "FILE", "path": "/srv/cookies.txt"}}"#,
)
.unwrap();
let env = YoutubeConfigLayer::from_vars(|name| std::env::var(name).ok()).unwrap();

let config = YoutubeConfig::from_layers([file, env]).unwrap();
assert_eq!(config.auth_mode, AuthMode::Cookies);
```
