# MoosicBox Video API

The `VideoApi` trait video sources implement, beside `MusicApi` for music
sources, plus `CachedVideoApi`, a caching wrapper for any video API.

A video API offers videos, channels, and video playlists by id, a channel's
videos and playlists, a playlist's videos, and where a video's bytes come from
(`video_source`, a `MediaStreamSource` at a `MediaQualityRequest`). Keeping the
user's library (`videos`, `channels`, `video_playlists`, `add_*`/`remove_*`)
and search are optional (`supports_library`, `supports_search`). Sign-in goes
through `moosicbox_api_auth`.

`artwork(kind, id)` gives a video's, channel's (avatar or banner), or
playlist's artwork in every size the source offers it (by default by looking
the item up), for the server to serve resized. `CachedVideoApi` answers it
from what it has listed, looked up, or found in a search.

A channel's page is generic too: `channel_tabs(id)` says which tabs it has
(`ChannelTab`: Home, Videos, Shorts, Live, Podcasts, Playlists) and whether
it can be searched and has an about; `channel_tab_items(id, tab, sort,
offset, limit)` pages a tab (`ChannelItem`s: videos, playlists, or
channels), sorted by a `ChannelSort` the tab offers (`channel_sorts`, the
first being the tab's own order); `channel_shelves(id)` is its home page,
`channel_search(id, query, ...)` searches it, and `channel_about(id)` says
what it says of itself (`ChannelAbout`). By default a channel has a Videos
and a Playlists tab (`channel_videos`, `channel_playlists`) in their own
order, no home page or search, and an about of its description and counts;
a source opts into more by overriding them and `supports_channel_search` /
`supports_channel_about`.

`lookup_videos(ids)` looks several videos up at once (the ones the source
has, in the ids' order); by default each is looked up with `video`, all at
the same time, and a source that knows its videos already, or can answer
several in one request, overrides it. `video_page(id)` is what a video's page
shows (`VideoPage`: the video with its chapters, its channel's subscriber
count, and related videos); by default it is the video alone, with the
chapters its description lists.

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
