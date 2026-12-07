# MoosicBox Video API

The `VideoApi` trait video sources implement, beside `MusicApi` for music
sources, plus `CachedVideoApi`, a caching wrapper for any video API.

A video API offers videos, channels, and video playlists by id, a channel's
videos and playlists, a playlist's videos, and where a video's bytes come from
(`video_source`, a `MediaStreamSource` at a `MediaQualityRequest`). Keeping the
user's library (`videos`, `channels`, `video_playlists`, `add_*`/`remove_*`)
and search are optional (`supports_library`, `supports_search`). Sign-in goes
through `moosicbox_api_auth`.

Sources are registered per profile in `moosicbox_media_api`'s `MediaApis`,
which also dispatches stream resolution by media kind.

## Installation

```toml
[dependencies]
moosicbox_video_api = "0.5.0"
```

## Features

- `openapi` (default): `OpenAPI` schemas for the models it uses
- `fail-on-warnings`: deny warnings
