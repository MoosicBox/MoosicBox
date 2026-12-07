# MoosicBox Playlist

Saved playlists for MoosicBox: named, ordered lists of media items (tracks and
videos) from any source, stored in the library database, and the liked items.
Items are stored and sent as tagged `ApiMediaItem` JSON.

## Installation

```toml
[dependencies]
moosicbox_playlist = "0.5.0"
```

## Endpoints

With the `api` feature, `api::bind_services` serves:

- `GET /playlists`, `POST /playlists`: list and create playlists
- `GET`, `PATCH`, `DELETE /playlist?playlistId=`: get, rename and delete one
- `GET`, `POST /playlist-items?playlistId=`: list and append items
- `DELETE /playlist-items?playlistId=&position=`: remove an item
- `POST /playlist-items/move?playlistId=&from=&to=`: move an item to another position
- `GET /liked-items`, `POST /liked-items` (an `ApiMediaItem` body): list and like items
- `DELETE /liked-items?type=&id=&source=`: unlike an item (`type` is `TRACK` or `VIDEO`)

## Features

- `api`: the Actix Web endpoints (default)
- `openapi`: `OpenAPI` documentation for the endpoints (default)
- `aac`, `flac`, `mp3`, `opus`, `all-os-formats`, `all-formats`: audio format support
