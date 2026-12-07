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
- **InnerTube client** (`innertube::InnerTubeClient`): YouTube's own JSON API
  as the web client calls it. Search (all, videos, channels, playlists,
  live), channel tabs, playlists, watch pages, player metadata, and a
  signed-in account's liked videos, Watch Later, subscriptions, and
  playlists. Continuation tokens page through `moosicbox_paging`; requests
  are paced and `429`s retried with backoff; a cookie jar signs requests
  with `SAPISIDHASH`; the session's `visitorData` is assigned by YouTube and
  persisted (`innertube::visitor`). `innertube::convert` maps the results
  onto `moosicbox_video_models`.

The yt-dlp stream extractor and the `VideoApi` implementation follow; see
`spec/youtube/plan.md`.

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

```rust,ignore
use std::sync::Arc;

use moosicbox_youtube::innertube::{InnerTubeClient, visitor::LibraryVisitorDataStore};
use moosicbox_youtube_models::innertube::SearchFilter;

let client = InnerTubeClient::builder()
    .pacing(config.pacing)
    .visitor_store(Arc::new(LibraryVisitorDataStore::new(db.clone())))
    .build()?;

// The first 20 videos for "blender", fetching continuation pages as needed
let page = client.search_paged("blender", SearchFilter::Videos, 0, 20).await?;
for item in page.items() {
    println!("{}", item.id());
}
```

The live tests (`tests/innertube_live.rs`) run against YouTube:
`cargo test -p moosicbox_youtube --test innertube_live -- --ignored`.
