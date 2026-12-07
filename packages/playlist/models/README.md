# MoosicBox Playlist Models

Data models for saved playlists in MoosicBox: the playlist summary returned by
the API and the request bodies for creating, renaming and adding items to
playlists. A playlist's items are `ApiMediaItem`s (from
`moosicbox_media_models`): tracks and videos, tagged `{"type": "TRACK" | "VIDEO", ...}`.

## Installation

```toml
[dependencies]
moosicbox_playlist_models = "0.5.0"
```

## Features

- `openapi`: derives `utoipa::ToSchema` for the models (default)
- `aac`, `flac`, `mp3`, `opus`: audio format support for the items
