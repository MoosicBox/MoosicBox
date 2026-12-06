# MoosicBox Media Models

The media layer above music tracks: everything MoosicBox can play.

## Overview

Catalogs stay domain-specific: `Track`, `Album`, and `Artist` for music
(`moosicbox_music_models`), `Video`, `Channel`, and `VideoPlaylist` for video
(`moosicbox_video_models`). Everything that plays takes a `MediaItem`.

- **`MediaItem` / `ApiMediaItem`**: a track or a video; the wire and storage
  form is tagged, `{"type": "TRACK", ...ApiTrack}` or
  `{"type": "VIDEO", ...ApiVideo}`
- **`MediaKind`, `MediaRef`, `MediaOrigin`**: what an item is, its id, and the
  source its id belongs to (`"LOCAL"` or `"API:<source>"`)
- **`Playable`**: title, subtitle (artist or channel), artwork (album cover or
  thumbnail), duration, and stream format, whatever the kind
- **`StreamFormat`**: a container (`ContainerFormat`) with an audio stream
  (`AudioCodec`) and an optional video stream (`VideoCodec`), with extension,
  MIME type, and RFC 6381 codec-string helpers
- **`MediaQualityRequest`**: an `AudioQualityTier` and a `VideoPreference`

## Features

- `db`: conversions from `switchy_database` values
- `openapi`: `utoipa` schemas
- `aac`, `flac`, `mp3`, `opus` (`all-formats`): map those `AudioFormat`s to and
  from stream formats

## Installation

```toml
[dependencies]
moosicbox_media_models = { version = "0.5.0", features = ["db", "openapi"] }
```

## Usage

```rust
use moosicbox_media_models::{
    ApiMediaItem, AudioCodec, ContainerFormat, MediaKind, Playable, StreamFormat,
};
use moosicbox_music_models::{ApiSource, api::ApiTrack, id::Id};

let item = ApiMediaItem::Track(ApiTrack {
    track_id: Id::Number(17),
    title: "Song".into(),
    artist: "Artist".into(),
    api_source: ApiSource::library(),
    ..ApiTrack::default()
});
assert_eq!(item.kind(), MediaKind::Track);
assert_eq!(item.subtitle(), Some("Artist"));
assert_eq!(serde_json::to_value(&item).unwrap()["type"], "TRACK");

let format = StreamFormat::from_mime("audio/webm; codecs=\"opus\"").unwrap();
assert_eq!(format, StreamFormat::audio(ContainerFormat::WebM, AudioCodec::Opus));
assert_eq!(format.content_type(), Some("audio/webm"));
assert_eq!(format.extension(), Some("webm"));
```
