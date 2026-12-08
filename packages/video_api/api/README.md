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
- `GET /channel/tabs?channelId=&apiSource=`: what a channel's page can show
  (`ChannelTabs`: its tabs in order, and whether it has a search and an about)
- `GET /channel/tab?channelId=&apiSource=&tab=VIDEOS&sort=POPULAR`: a page
  of a tab's items (`ApiChannelItem`s tagged `VIDEO`, `VIDEO_PLAYLIST`, or
  `CHANNEL`), in the tab's own order without `sort`
- `GET /channel/sorts?channelId=&apiSource=&tab=`: the orders the tab can be
  sorted in (`LATEST`, `POPULAR`, `OLDEST`), the first its own
- `GET /channel/shelves?channelId=&apiSource=`: its home page's shelves
- `GET /channel/search?channelId=&apiSource=&query=`: a page of what a search
  of its videos finds (a blank query is a 400)
- `GET /channel/about?channelId=&apiSource=`: `ChannelAbout` (description,
  links, when it joined, views, videos, subscribers, country, address,
  banner)
- `GET /playlist?playlistId=&apiSource=`, `GET /playlists?apiSource=`,
  `POST /playlist`, `DELETE /playlist`
- `GET /playlist/videos?playlistId=&apiSource=`: a playlist's videos in order

Pages default to `offset=0`, `limit=100`. A missing item, or a source without
a video API, is a 404; an unknown source, an invalid id, tab, or sort, a
library request to a source that keeps none (`GET /videos` without
`videoIds` included), or a channel tab, sort, home page, or search the
source doesn't offer is a 400; a source needing sign-in is a 401.

## Installation

```toml
[dependencies]
moosicbox_video_api_api = "0.5.0"
```

## Features

- `openapi` (default): `OpenAPI` schemas
- `fail-on-warnings`: deny warnings
