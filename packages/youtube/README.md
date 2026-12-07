# MoosicBox YouTube

The YouTube provider for MoosicBox: videos, channels, and playlists from
YouTube, played as audio.

## Overview

- **`API_SOURCE`**: the `Youtube` API source, shown as "YouTube"
- **Settings** (`YoutubeConfig`): auth mode, cookies, PO token, preferred
  audio format, yt-dlp provisioning, extraction limits, and request pacing.
  They layer the config file, the environment (`YOUTUBE_*` variables, see
  `moosicbox_youtube_models::config::env`), and the profile database, later
  layers winning field by field (`config::load_config`).
- **Persistence** (`db`): the `youtube_config` table holds a profile's
  settings, OAuth tokens, and InnerTube `visitorData`

The InnerTube client, the yt-dlp stream extractor, and the `VideoApi`
implementation follow; see `spec/youtube/plan.md`.

## Features

- `api`: the `/youtube` HTTP endpoints
- `db`: settings and credentials in the profile database
- `openapi`: `utoipa` schemas
- `ytdlp`: the yt-dlp stream extractor backend

## Installation

```toml
[dependencies]
moosicbox_youtube = { version = "0.5.0", features = ["db"] }
```

## Usage

```rust,ignore
use moosicbox_youtube::config::load_config;

// `db` is the profile's `LibraryDatabase`; `file` is the config file's
// `services.youtube` object, if any
let config = load_config(&db, file).await?;
println!("yt-dlp: {}", config.ytdlp.kind());
```
