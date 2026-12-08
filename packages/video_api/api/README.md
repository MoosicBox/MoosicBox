# MoosicBox Video API API

Generic HTTP browse endpoints for video sources, under `/video-api`. Each
names its source with `apiSource` and asks that source's `VideoApi` from the
profile's `MediaApis`.

## Endpoints

- `GET /video?videoId=&apiSource=`: a video (`ApiVideo`)
- `GET /video/page?videoId=&apiSource=`: what a video's page shows
  (`ApiVideoPage`: the video with its chapters, its channel's subscriber
  count, and related videos)
- `GET /videos?apiSource=&offset=&limit=`: the source's library videos
- `GET /videos?apiSource=&videoIds=a,b`: a batch lookup any source answers:
  the videos it has, in the ids' order (all of them unless `offset`/`limit`
  say otherwise)
- `POST /video`, `DELETE /video` (`videoId`, `apiSource`): add to or remove
  from the source's library (204)
- `GET /channel?channelId=&apiSource=`, `GET /channels?apiSource=`,
  `POST /channel`, `DELETE /channel`
- `GET /channel/videos?channelId=&apiSource=`: a channel's videos, newest first
- `GET /channel/playlists?channelId=&apiSource=`: a channel's playlists
- `GET /playlist?playlistId=&apiSource=`, `GET /playlists?apiSource=`,
  `POST /playlist`, `DELETE /playlist`
- `GET /playlist/videos?playlistId=&apiSource=`: a playlist's videos in order

Pages default to `offset=0`, `limit=100`. A missing item, or a source without
a video API, is a 404; an unknown source, an invalid id, or a library request
to a source that keeps none (`GET /videos` without `videoIds` included) is a
400; a source needing sign-in is a 401.

## Installation

```toml
[dependencies]
moosicbox_video_api_api = "0.5.0"
```

## Features

- `openapi` (default): `OpenAPI` schemas
- `fail-on-warnings`: deny warnings
