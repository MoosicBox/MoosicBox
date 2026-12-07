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

## Settings forms

How each setting is written in a config file's `services.youtube` (camelCase
fields, unset fields left out) and in the `YOUTUBE_*` environment variables
(`config::env`, every name in `env::ALL`). The provider's README lists every
setting with its default and where the app changes it.

- `AuthMode`: `"ANONYMOUS"`, `"COOKIES"`, `"BROWSER_COOKIES"`, `"OAUTH"`
- `CookieSource`: `{"type": "NETSCAPE", "contents": "..."}`,
  `{"type": "FILE", "path": "..."}`, or
  `{"type": "BROWSER", "browser": "firefox+GNOMEKEYRING:default"}`
  (`BROWSER[+KEYRING][:PROFILE][::CONTAINER]`, checked against
  `auth::SUPPORTED_BROWSERS` and `auth::SUPPORTED_KEYRINGS`). In the
  environment: one of `YOUTUBE_COOKIES` (the jar), `YOUTUBE_COOKIES_FILE`, or
  `YOUTUBE_COOKIES_FROM_BROWSER`.
- `PoTokenConfig`: `"NONE"`, `"STATIC:<token>"`, or `"PROVIDER_URL:<url>"`
- `PreferredAudioFormat`: `"AUTO"`, `"OPUS"`, or `"AAC"`
- `YtDlpProvisioning`: `{"type": "SYSTEM"}`, `{"type": "PATH", "path": "..."}`,
  or `{"type": "MANAGED", "channel": "STABLE", "autoUpdate": true,
"updateIntervalSecs": 86400}` (the managed fields are optional). In the
  environment: `YOUTUBE_YTDLP` (`SYSTEM`, `PATH`, `MANAGED`), with
  `YOUTUBE_YTDLP_PATH`, `YOUTUBE_YTDLP_CHANNEL`, `YOUTUBE_YTDLP_AUTO_UPDATE`,
  and `YOUTUBE_YTDLP_UPDATE_INTERVAL_SECS`; a variable the kind doesn't use is
  an error.
- Numbers: `extractTimeoutSecs`, `maxConcurrentExtractions`,
  `minRequestIntervalMs`, `maxRetries`, `syncIntervalSecs` (at least
  `MIN_SYNC_INTERVAL`, 300 s); `playerClients` is a list (a comma-separated
  `YOUTUBE_PLAYER_CLIENTS`)

`YoutubeConfig::from_layers` merges the layers and checks the result: the
auth mode must have its cookie source, the extraction timeout and concurrency
can't be 0, player clients are plain names (ASCII letters, digits, `_`, `-`),
a managed yt-dlp can't check for updates more often than
`MIN_UPDATE_INTERVAL` (60 s), nor the account sync run more often than
`MIN_SYNC_INTERVAL`. Errors (`YoutubeConfigError`) name the setting but never
repeat a jar or token. `PoTokenConfig::check` says whether yt-dlp's
`--extractor-args` can carry a PO token (the provider checks it on save).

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
