# MoosicBox Video Models

Data models for video catalogs: videos, channels, and video playlists.

## Overview

A video is its own type, never a fake music track. `moosicbox_media_models`
wraps a music `Track` or a `Video` in a `MediaItem`, which is what queues,
sessions, and file serving take.

- **`Video`**: title, duration, channel, publish date, thumbnails, view count,
  live flag, and its sources
- **`Channel`**: who publishes videos (the "artist" when a video is played as
  audio)
- **`VideoPlaylist`**: a playlist of videos with its owner channel
- **`VideoSource`**: `LOCAL` or `API:<source>`, serialized like a track's source
- **`VideoOrId`**: a video or just its id
- **`api`**: the wire forms `ApiVideo`, `ApiChannel`, and `ApiVideoPlaylist`

## Features

- `db`: conversions from `switchy_database` values and library rows
- `openapi`: `utoipa` schemas for the wire forms

## Installation

```toml
[dependencies]
moosicbox_video_models = { version = "0.5.0", features = ["db", "openapi"] }
```

## Usage

```rust
use moosicbox_music_models::{ApiSource, id::Id};
use moosicbox_video_models::{ChannelRef, Thumbnail, Video, VideoSource, api::ApiVideo};

let source = ApiSource::register("YouTube", "YouTube");
let video = Video {
    id: Id::String("dQw4w9WgXcQ".into()),
    title: "A Video".into(),
    duration: 212.0,
    channel: Some(ChannelRef { id: Id::String("UC1".into()), name: "A Channel".into() }),
    thumbnails: vec![Thumbnail::new("https://i.ytimg.com/vi/x/hqdefault.jpg").with_size(480, 360)],
    source: VideoSource::Api(source.clone()),
    api_source: source,
    ..Video::default()
};

assert_eq!(video.channel_name(), Some("A Channel"));
let api: ApiVideo = video.into();
assert_eq!(serde_json::to_value(&api).unwrap()["videoId"], "dQw4w9WgXcQ");
```
