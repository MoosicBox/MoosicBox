# MoosicBox Playlist

Saved playlists for MoosicBox: named, ordered lists of tracks from any music
source, stored in the library database, and the liked tracks.

## Installation

```toml
[dependencies]
moosicbox_playlist = "0.5.0"
```

## Endpoints

With the `api` feature, `api::bind_services` serves:

- `GET /playlists`, `POST /playlists`: list and create playlists
- `GET`, `PATCH`, `DELETE /playlist?playlistId=`: get, rename and delete one
- `GET`, `POST /playlist-tracks?playlistId=`: list and append tracks
- `DELETE /playlist-tracks?playlistId=&position=`: remove a track
- `POST /playlist-tracks/move?playlistId=&from=&to=`: move a track to another position
- `GET`, `POST`, `DELETE /liked-tracks`: list, like and unlike tracks

## Features

- `api`: the Actix Web endpoints (default)
- `openapi`: `OpenAPI` documentation for the endpoints (default)
- `aac`, `flac`, `mp3`, `opus`, `all-os-formats`, `all-formats`: audio format support
