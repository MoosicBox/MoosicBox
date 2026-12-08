# Media Model Architecture

## System Overview

Today every playable thing is a music `Track`. This spec inserts a media layer:
catalog types stay domain-specific (`Track`/`Album`/`Artist` for music,
`Video`/`Channel`/`VideoPlaylist` for video), and everything that *plays*
(queue, session, playlists, history, player, file serving, downloads) is typed
as `MediaItem`.

```
Current:
  MusicApi ──► Track ──► session/playlist/history (ApiTrack JSON)
                     └─► player ──► /files/track?trackId= ──► TrackSource{AudioFormat}

Proposed:
  MusicApi ──► Track ─┐
                      ├─► MediaItem ──► session/playlist/history (tagged JSON)
  VideoApi ──► Video ─┘            └─► player ──► /files/media?type=&id=&source=
                                                    └─► MediaStreamSource{StreamFormat}
                                                          container + audio? + video?
```

## Design Goals

### Primary Objectives

- **Distinct domain types**: a video is never a fake track. `Track` keeps its
  music semantics (album, track/disc number, ISRC).
- **One playable abstraction**: every playback, queue, and serving path accepts
  `MediaItem` and dispatches on kind only where kinds really differ.
- **Video-ready streams**: stream descriptions, quality requests, and file
  serving can describe and carry video. Phase-one consumers ask for audio only.
- **Audio-only presentation**: UI and players treat video items as audio, using
  thumbnail artwork and channel-as-artist, with no video rendering.

### Secondary Objectives

- **Extensible kinds**: adding `Episode` or `Movie` later is additive (new
  variant, new catalog trait), not another workspace-wide rename.
- **Future video playback**: demuxer, pipeline, and output layering leaves a
  clear seam for a video decode/render path.

## Component Architecture

### New crates

```
packages/video/models/      moosicbox_video_models   (_models crate)
  depends on: moosicbox_music_models (Id, ApiSource, ApiSources only)
  Video, Channel, VideoPlaylist, ApiVideo, ApiChannel, ApiVideoPlaylist,
  VideoOrId, VideoSource (Local | Api(ApiSource)), Thumbnail, ChannelRef

packages/media/models/      moosicbox_media_models   (_models crate)
  depends on: moosicbox_music_models, moosicbox_video_models
  MediaKind, MediaItem, ApiMediaItem, MediaRef, MediaOrigin, ArtworkRef,
  Playable, ContainerFormat, AudioCodec, VideoCodec, StreamFormat,
  AudioStreamInfo, VideoStreamInfo, MediaQualityRequest, AudioQualityTier,
  VideoPreference
```

The video models depend on the music models only for the source-neutral id
types (`Id`, `ApiSource`, `ApiSources`), which every catalog shares. They are
still a leaf with respect to media: `moosicbox_media_models` depends on them,
never the reverse, which is why `Video` carries no `StreamFormat` (that type
lives in the media models).

`moosicbox_music_api_models` gains a dependency on `moosicbox_media_models`
(for `MediaStreamSource`). `moosicbox_music_models` does **not** depend on
media models, so `Track` stays a leaf.

### Core types

```rust
// moosicbox_video_models
pub struct Video {
    pub id: Id,
    pub title: String,
    pub duration: f64,
    pub channel: Option<ChannelRef>,       // id + name + avatar; a channel is the "artist" in audio-only UI
    pub published_at: Option<NaiveDateTime>,
    pub description: Option<String>,
    pub thumbnails: Vec<Thumbnail>,        // multiple sizes; picks the best for artwork
    pub view_count: Option<u64>,
    pub is_live: bool,
    pub source: VideoSource,               // Local | Api(ApiSource): where it comes from
    pub api_source: ApiSource,             // the source `id` belongs to, like Track.api_source
    pub sources: ApiSources,               // cross-source ids, same as Track
    // (YouTube Phase 19) what sources report beyond the catalog basics; the
    // library doesn't store these
    pub published_text: Option<String>,    // "3 weeks ago" when a list only says that;
                                           // published_at is then the approximate date
    pub like_count: Option<u64>,
    pub is_upcoming: bool, pub is_short: bool, pub members_only: bool,
    pub keywords: Vec<String>, pub category: Option<String>,
    pub chapters: Vec<Chapter>,            // Chapter { title, start (s), thumbnails }
}
pub struct ChannelRef { id, name, thumbnails }   // thumbnails: the avatar shown beside the item
pub struct Channel { id, title, handle, description, thumbnails, banner: Option<Thumbnail>,
                     subscriber_count, source, api_source, sources, video_count }
pub struct VideoPage { video, channel_subscriber_count, related: Vec<Video> }
pub struct VideoPlaylist { id, title, description, owner: Option<ChannelRef>, item_count,
                           thumbnails, source, api_source, sources }
pub struct Thumbnail { url, width: Option<u32>, height: Option<u32> }

// moosicbox_media_models
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MediaItem { Track(Track), Video(Video) }           // Serialize only
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ApiMediaItem { Track(ApiTrack), Video(ApiVideo) }  // the wire and storage form
pub enum MediaKind { Track, Video }

pub struct MediaRef { pub kind: MediaKind, pub id: Id, pub origin: MediaOrigin }
pub enum MediaOrigin { Local, Api(ApiSource) }  // "LOCAL" / "API:<id>", like TrackApiSource
// Named by what it belongs to; the server serves every kind (`server_path`:
// /files/albums|videos|channels|video-playlists/{id}/{w}x{h}?source=)
pub enum ArtworkRef { AlbumCover { album_id, api_source }, Video { kind: VideoArtworkKind, id, api_source } }

/// What every playback path needs, whatever the kind.
pub trait Playable {
    fn media_ref(&self) -> MediaRef;
    fn title(&self) -> &str;
    fn duration(&self) -> f64;
    fn subtitle(&self) -> Option<&str>;          // artist name / channel name
    fn artwork(&self) -> Option<ArtworkRef>;     // album cover / thumbnail
    fn stream_format(&self) -> Option<StreamFormat>;  // owned: a Track builds it from its fields
}

pub enum ContainerFormat { Flac, Mp3, Ogg, Mp4, WebM, Matroska, MpegTs, Adts, Wav, Unknown }
pub enum AudioCodec { Aac, Flac, Mp3, Opus, Vorbis, Alac, Pcm, Unknown }
pub enum VideoCodec { H264, H265, Vp8, Vp9, Av1, Unknown }

pub struct StreamFormat {
    pub container: ContainerFormat,
    pub audio: Option<AudioStreamInfo>,   // codec, sample_rate, channels, bit_depth, bitrate
    pub video: Option<VideoStreamInfo>,   // codec, width, height, fps, bitrate (unused by players in phase 1)
}

pub enum AudioQualityTier { Low, Standard, Lossless, HiRes, Highest }  // replaces FLAC-named TrackAudioQuality
pub enum VideoPreference { None, MaxHeight(u32), Best }  // "NONE" / "MAX_HEIGHT:720" / "BEST"
pub struct MediaQualityRequest { pub audio: AudioQualityTier, pub video: VideoPreference }
```

Notes on the types (as built in Phase 1):

- **`MediaRef.origin` is the id's source**, derived from `api_source` for both
  kinds (the library is `MediaOrigin::Local`). That is what resolution
  dispatches on. Whether the *bytes* are local (the player's local-file
  shortcut) is a per-kind detail (`Track.track_source`, `Video.source`).
- **`MediaOrigin` mirrors `TrackApiSource`** and serializes the same way, with
  conversions to and from `TrackApiSource` and `VideoSource`. It replaces
  `TrackApiSource` in playable paths; `Track.track_source` keeps its type
  because the music models can't depend on the media models.
- **`MediaItem` is `Serialize` only.** `Track`'s `Deserialize` reads a
  different shape (`source`, `apiIds`) than its `Serialize` writes, so a
  `Track` never round-trips through JSON. Stored and sent items are
  `ApiMediaItem`s; `ApiTrack` re-serializes byte for byte, so migrating legacy
  rows is adding `"type":"TRACK"` (checked against the Phase 0 fixtures).
- **No `StreamFormat` on `Video`.** A source offers one video in many formats,
  so the format belongs to the resolved `MediaStreamSource`; the library may
  record what it downloaded in its own row type. `Playable::stream_format`
  returns an owned value: `Track` builds one from its `format`, sample rate,
  channels, bit depth, and bitrate; `Video` returns `None`.
- **`WebM` is its own container** (a Matroska profile) so content types can be
  `audio/webm`/`video/webm` rather than `x-matroska`. `VideoCodec::Vp8` is
  there for older WebM.
- `StreamFormat` has the extension (`from_extension`, `extension`), MIME
  (`from_mime` with RFC 6381 `codecs`, `content_type`), and `AudioFormat`
  (`from_audio_format`, `as_audio_format` for pass-through decisions) helpers.

`AudioFormat` stays the **output/transcode** format used by `PlaybackQuality`,
because that's what the player asks the server to produce. It's no longer used
to describe a source.

### Stream sources

```rust
// moosicbox_music_api_models (renamed from TrackSource)
pub enum MediaStreamSource {
    LocalFilePath { path, format: StreamFormat, media: MediaRef },
    RemoteUrl     { url, format: StreamFormat, media: MediaRef, headers, expires_at: Option<SystemTime> },
    Segmented     { stream: SegmentedStream, format: StreamFormat, media: MediaRef, headers },
}
```

`expires_at` lets file serving re-resolve short-lived URLs such as YouTube's
googlevideo URLs instead of caching them past their lifetime.

As built in Phase 2:

- `media` is required. Providers fill it from `Playable::media_ref`.
- The files source cache keeps a source for its TTL (5 minutes) cut short by
  `expires_at` less a 30 s margin, and drops it once expired.
- Passthrough is `StreamFormat::passes_through(&PlaybackQuality)` (the
  `AudioFormat` the source already is). Serving "in the source's format"
  through a transcode (a time seek, a segmented source) uses
  `StreamFormat::nearest_audio_format`, so Opus in WebM becomes Ogg Opus.
- Probe hints come from the container (`ContainerFormat::extension`, plus the
  MIME type); in-process transcodes are probed as the container their encoder
  writes (`ContainerFormat::of_encoded`: ADTS for AAC, Ogg for Opus).
- `MusicApi::media_source` keeps taking `TrackOrId`; `MediaApis` (Phase 3)
  turns a `MediaRef` into the right call. HTTP `quality` parameters are an
  `AudioQualityTier`.
- The downloader names files for `StreamFormat.container` and tags only
  containers with a tag format (FLAC, MP3, MP4).

### Provider traits

```
MusicApi   (existing; track_source → media_source returning MediaStreamSource,
            TrackAudioQuality → MediaQualityRequest)
VideoApi   (new) source, video(s), channel, channel_videos, channel_playlists,
           video_playlist, video_playlist_items, add/remove video|channel|playlist,
           video_source, video_size, search, auth(), settings, supports_* flags,
           cached(); (YouTube Phase 18) artwork, account_artwork; (Phase 19)
           lookup_videos (the batch lookup, default: every id at once through
           video) and video_page (default: the video alone, its description's
           chapters); (Phase 21) channel_tabs, channel_tab_items (sorted),
           channel_sorts, channel_shelves, channel_search, channel_about,
           supports_channel_search/supports_channel_about (default: a Videos
           and a Playlists tab, no sorts, home, or search; an about of the
           channel's own description and counts)
MediaApis  registry: ApiSource → { music: Option<Arc<dyn MusicApi>>, video: Option<Arc<dyn VideoApi>> }
           + resolve_source(&MediaRef, MediaQualityRequest) dispatching on kind
           + per-profile storage (replaces music_api::profiles PROFILES map)
```

`ApiAuth` moves out of `music_api` into a shared `moosicbox_api_auth` crate so
that both traits use it. That crate gains a generic secret/form auth kind,
which YouTube needs for cookies.

Search: `ApiGlobalSearchResult` gains `Video`, `Channel`, and `VideoPlaylist`.
The `/music-api/search` endpoint becomes `/media-api/search` and fans out to
music and video APIs.

As built in Phase 3:

```
packages/api_auth/         moosicbox_api_auth       ApiAuth, AuthState, Auth { Poll | UsernamePassword | Secret }
packages/video_api/        moosicbox_video_api      VideoApi, CachedVideoApi, Error
packages/video_api/api/    moosicbox_video_api_api  /video-api/* browse + library endpoints
packages/media_api/        moosicbox_media_api      MediaApis, MediaSource, profiles::PROFILES (+ test_utils fakes)
packages/media_api/api/    moosicbox_media_api_api  /media-api (listing), /auth, /settings, /search; ApiMediaApi
packages/music_api/api/    moosicbox_music_api_api  /music-api/{scan, scan-origins, new-releases, lyrics} only
```

- `SecretAuth` is an ordered list of `SecretField { name, label, description,
  placeholder, multiline, secret, required }` plus instructions and a handler
  that takes the values by field name. Over HTTP it is `AuthMethod::Secret {
  instructions, fields }`, and a client signs in by posting
  `type=secret&<field>=<value>...` (`AuthValues::Secret`). Secret values are
  never sent back. Uploading a file (YouTube's cookies.txt) is the provider's
  own route; the form takes pasted text.
- `VideoApi`'s required methods are the catalog every source has (a video,
  channel, or playlist by id, a channel's and a playlist's videos, and
  `video_source`/`video_size`); the user's library, a channel's playlists,
  and search default to `UnsupportedAction`, with `supports_library` and
  `supports_search` flags.
- `MediaApis` replaces `music_api::profiles` as what a profile's sources are
  stored as, and is the actix extractor handlers take (`music_apis()` gives
  the `MusicApis`). A source offering both kinds is one `MediaSource`: it
  signs in once (the music API's auth, else the video API's) and merges
  settings.
- The source listing (`ApiMediaApi`, with the `kinds` each source offers)
  moved to `GET /media-api` too: a video-only source must be listed to be
  signed in to.

### Library storage

New library tables, sqlite + postgres:

- `videos(id, title, duration, channel_id, channel_title, published_at, description, thumbnails JSON, view_count, is_live, source, hidden, created, updated)`
- `channels(id, title, handle, description, thumbnails JSON, banner JSON, subscriber_count, source, ...)`
- `video_playlists(id, title, description, owner_channel_id, owner_channel_title, item_count, thumbnails JSON, source, ...)` and
  `video_playlist_items(playlist_id, video_id, position)`
- These are the columns `moosicbox_video_models`' `db` row conversions read
  (Phase 1); Phase 4's migrations create them
- `api_sources.entity_type` adds `videos`, `channels`, `video_playlists`
- The cached `api_sources` JSON column is added to the new tables

As built in Phase 4:

- Migration `2026-12-06-140000_create_video_library` (sqlite + postgres)
  creates the four tables. A video's `channel_id` and a playlist's
  `owner_channel_id` are **library** channel ids (with the title kept beside
  them); `video_playlist_items` is keyed by `(playlist_id, position)`. Every
  row has `hidden`, `created`, `updated`, and videos and channels a `saved`
  flag. `api_sources.entity_type` is free text, so the new entity types
  (`videos`, `channels`, `video_playlists`, the table names) need no DDL.
- `moosicbox_library::db::video` holds the queries and
  `moosicbox_library::video` the flows and `LibraryVideoApi` (in
  `moosicbox_library` rather than a `library/video_api` crate: unlike the
  music API it needs no files or scan crates).
- `video::add_video`/`add_channel`/`add_video_playlist(api, db, id)` mirror
  `menu::add_album`: fetch the item from its source, ask the source to keep it
  (`UnsupportedAction` from a source without a library is fine), insert it with
  its `api_sources`, and return the library item. A playlist brings its videos
  in order, and a video its channel (fetched, or built from the
  `ChannelRef`). An item already linked is reused.
- **Saved vs. brought along**: what the user added is `saved`; a playlist's
  videos and a video's channel are not. `LibraryVideoApi::videos`/`channels`
  list the saved ones (playlists are always listed); a channel's videos and a
  playlist's items are everything the library has. Removing a video or channel
  that something still references just unsaves it; removing a playlist takes
  its unsaved videos that are in no other playlist, and unreferenced unsaved
  channels are dropped. Removal asks the source to forget the item but logs
  rather than fails when it can't (as `remove_album` does).
- `LibraryVideoApi` (source `Library`, `supports_library`) works by library
  id; `add_*` by library id re-saves and unhides. A library video plays from
  the source it was added from (its `sources`), which is Phase 6's
  origin-based resolution, so `video_source`/`video_size` are `None`, until
  its audio is downloaded (spec/youtube Phase 10): the download sets the
  row's `file` and makes its `source` `LOCAL`, and `video_source` is then the
  file (`LocalFilePath`, the format its extension names). Local scans leave
  videos' files out. The server registers it uncached per profile.
- HTTP: `POST`/`DELETE /library/favorites/{videos,channels,video-playlists}`
  (`videoId`/`channelId`/`playlistId` + `apiSource`) run the flows with the
  source's `VideoApi` from `MediaApis`; browsing the library is
  `/video-api/*?apiSource=Library`. `DELETE /library/contents` clears the
  video tables too.

Queue and list tables are renamed and migrated:

- `session_playlist_tracks` → `session_playlist_items(..., media_type, media_id, data)`
- `playlist_tracks` / `liked_tracks` / `play_history` get the same treatment
- Migrations rewrite each row's `data` into tagged `MediaItem` JSON
  (`{"type":"TRACK", ...}`), written as `switchy_schema` code migrations with
  sqlite and postgres tests

As built in Phase 5:

- Migration `2026-12-06-150000_store_media_items` (sqlite + postgres):
  `session_playlist_items(id, session_playlist_id, media_type, media_id,
  api_source, data)`, `playlist_items(id, playlist_id, media_type, media_id,
  api_source, duration, data)`, `liked_items(id, media_type, media_id,
  api_source, data, created)` (unique on source, kind, and id), and
  `play_history(id, session_id, media_type, media_id, api_source, data,
  played_at)`. The old `track_id` is `media_id` and the old `type` (the
  `ApiSource` id) is `api_source`; `data` is `ApiMediaItem` JSON. Ids are kept
  (postgres renames the tables in place, so their sequences carry on).
- The rewrite is **SQL, not a code migration**: an `ApiTrack` re-serializes
  byte for byte and its item form is the same JSON with `"type":"TRACK"` first
  (Phase 1), so `'{"type":"TRACK",' || substr(data, 2)` is lossless and parses
  nothing, so no `ApiSource` has to be registered. The fixture tests parse
  every migrated row (with the sources registered) and compare it with the
  legacy track.
- `create_session`'s legacy rows (`data` NULL, `type` `'LIBRARY'`) were never
  read back; they are dropped. `create_session` now stores full items.
- A shuffled session's order (`sessions.shuffle`) is a list of `MediaRef`s
  (`{"kind":"TRACK","id":17,"origin":"LOCAL"}`), rewritten from
  `{"trackId":17,"apiSource":"Library"}`. An end-of-track sleep timer's
  `session_schedules.track` is `media`, a `MediaRef` key (`TRACK:LOCAL:17`,
  `VIDEO:API:YouTube:abc`), rewritten from `Library:17`.
- `2026-12-06-150100_add_media_quality_to_sessions`: `sessions.audio_quality`
  (`HIGHEST` by default) and `video_quality` (`NONE`), the session's
  `MediaQualityRequest`.
- Rolling back keeps the tracks (untagged again) and drops what's about videos.

Session, playlist, and history models (Phase 5):

- `SessionPlaylist`/`ApiSessionPlaylist`/`UpdateSessionPlaylist`/
  `ApiUpdateSessionPlaylist`/`CreateSessionPlaylist` have `items:
  Vec<ApiMediaItem>`; `Shuffle::On { unshuffled: Vec<MediaRef> }`
  (`QueuedTrackId` is gone; `Shuffle::on(items)` builds it).
- `Session`/`ApiSession`/`CreateSession` have `media_quality:
  MediaQualityRequest` and `UpdateSession`/`ApiUpdateSession`
  `media_quality: Option<MediaQualityRequest>` (`mediaQuality` on the wire).
  `quality` stays the `PlaybackQuality` players transcode to.
- `ApiPlayedItem { played_at, item }` replaces `ApiPlayedTrack`.
- HTTP: `GET /session/session-playlist-items` (`Page<ApiMediaItem>`),
  `GET /session/play-history` (`ApiPlayedItem[]`), `/playlist/playlist-items`
  (GET, POST `AddPlaylistItems { items }`, DELETE by position),
  `POST /playlist/playlist-items/move`, `/playlist/liked-items` (GET, POST an
  `ApiMediaItem`, DELETE `?type=TRACK|VIDEO&id=&source=`). `ApiPlaylist` has
  `itemCount`. WS `UPDATE_SESSION`, `SESSION_UPDATED`, and `SESSIONS` carry the
  same session models.

### Playback path

- The player's `Playback.tracks: Vec<Track>` becomes `items: Vec<MediaItem>`.
  The `track_opener` local-file shortcut works for any kind with a local origin.
  The hard-coded `FlacHighestRes` becomes the session's `MediaQualityRequest`,
  with `video: None` in phase one.
- `/files/track*` becomes `/files/media*` (`type`, `id`, `source`, `quality`,
  `format`, `bitrate`, `seek`). The info endpoints return `StreamFormat`.
- `audio_format_to_content_type` becomes `stream_format_to_content_type`
  (`audio/webm`, `audio/mp4`, `video/*` reserved).
- Demuxer: `select_track` picks the default audio track of multi-track
  containers and never errors because video tracks exist. Extension hints come
  from `ContainerFormat`, so Opus in WebM and AAC in MP4 probe correctly.
- The downloader's file extension and tagging follow
  `StreamFormat.container`, fixing the hard-coded `"flac"`.
- Local scanner: unchanged (still audio files only). Scanning local video is a
  later spec.

As built in Phase 6:

- `Playback { items: Vec<MediaItem>, media_quality: MediaQualityRequest }`.
  Players resolve sources at `Playback::source_quality()` (the session's
  audio tier, `video: NONE`); a new `media_quality` restarts the playing item
  and is reported back, and `UpdateSession::playback_updated()` counts it.
  `media_opener` plays a local track's file (videos have none) and streams
  anything else from `/files/media`; a passthrough stream is opened at its
  length so MP4 indexes at the end read.
- `MediaApis::resolve_source` fetches the item (`MediaApis::item`) and
  resolves it where its bytes are: a library item added from a source
  (`track_source`/`video.source` naming that source) is resolved by its id in
  `sources` there, so a library video plays from YouTube. `media_size` sizes
  a stream through the API that resolved it (`stream.media()`).
- Files routes: `/files/media` (`type`, `id`, `source`, `quality`, `video`,
  `format`, `bitrate`, `compressionLevel`, `seek`), `/files/media/info` and
  `/files/medias/info` (`MediaInfo` from `Playable` plus the catalog
  `StreamFormat`), `/files/medias/url`, `/files/media/visualization[/stream]`,
  and `/files/media/{hls,dash}/*`. `source` is parsed from text, so an
  unknown one is a 400.
- `files::remote::RemoteLocation` renews a `RemoteUrl` through a
  `SourceRefresher` (resolving the item again) when it is within 30 s of
  `expires_at`, or refused with `401`/`403`/`410`, for passthrough reads,
  their reconnects, and the pipeline's ranged reads; the renewed source must
  have the same `StreamFormat`.
- UPnP: DIDL built from `Playable` (`switchy_upnp::DidlItem`, with album art);
  a source that may hold video is transcoded to FLAC for renderers. The
  tunnel sender serves `files/media` and `files/media/info`.

### Presentation (audio-only)

`Playable` drives every list row, the now-playing view, and media-session
metadata: title, then subtitle (artist or channel), then artwork (cover or
thumbnail). Video-specific pages (channel, video playlist) reuse the artist and
album page components with video-specific data adapters.

As built in Phase 7:

- `moosicbox_app_native_ui::media` presents any item through `Playable`
  (artwork: an album cover from the server or a thumbnail; a track links to
  its album and artist, a video to its channel). The player bar, now
  playing page, play queue, playlist and liked rows, and session preview
  use it; a track renders exactly as before.
- A channel page uses the artist page's `artist_layout`, a video playlist
  page the album page's `album_layout` and `media_table`. Search lists
  music results, then sections for videos, channels and video playlists.
  The app fetches videos, channels and playlists from `/video-api`.
  `GET /video-api/video/stream-format?videoId=&apiSource=` answers the
  `StreamFormat` a video plays from at the default quality, which the now
  playing page shows as "YouTube Opus 160k" (spec/youtube Phase 11).
- Likes are by `MediaRef` (`LikedItems`, the app's
  `/liked-items?type=&source=&id=`); videos have a menu (play, queue, add
  to a playlist, like, go to channel).
- Tauri's media session entry (`convert_item`) reads `Playable`, with the
  item's `MediaRef` key as its id.

As built in YouTube Phase 20:

- A video has its own page, `/videos?videoId=&source=`
  (`moosicbox_app_native_ui::video_page`, from `GET /video-api/video/page`):
  `album_layout` with a wide thumbnail, its numbers and channel card, the
  actions (play, queue, download, add to a playlist or the library, like),
  a collapsible description whose links open in the browser and whose
  moments (`1:23`) play from there, its chapters as a track list, and
  related videos. `media::item_page_url` is a video's page, so a video's
  title and artwork open it everywhere; its subtitle still links its
  channel.
- `Action::PlayVideoFrom { videos, start }` seeks the video playing, or
  plays the video from `start`. The progress line (player bar and now
  playing) names a video's current chapter; the app remembers chapters
  from the video pages it fetches, and fetches the page of a video that
  starts playing without them.
- "Autoplay related videos when the queue ends" is an app setting (off by
  default): once a video that ends the queue is current, the app queues
  its first related video not already queued.

As built in YouTube Phase 22:

- A source's video that was downloaded plays from its file wherever it's
  played from: `MediaApis::resolve_source` first asks
  `MediaApis::downloaded_copy` (any `VideoApi` with
  `supports_downloads`, through `VideoApi::downloaded_video(source, id)`;
  the library answers it from its videos' `file`s) and resolves that copy,
  falling back to the source when there's none or its file is gone.
  `VideoApi::downloaded_videos` lists them
  (`GET /video-api/videos?apiSource=Library&downloaded=true`).
- Every video row, card, and page shows a download control
  (`moosicbox_app_native_ui::downloads::video_download_icon` /
  `video_download_button`) keyed by the source's video it downloads
  (`video_download_target`): download, queued, a percent, downloaded (a
  check that opens Library → Videos' downloaded ones), or failed with a
  retry. The app keeps where each video's download is
  (`moosicbox_app_native::downloads::DownloadTracker`), loaded from the
  server's tasks and downloaded videos and kept up to date by download
  events, and redraws the controls by their ids. Library → Videos is
  `/library-videos` (`?downloaded=true`).

### Adding a media kind

A third kind (say podcast episodes) is additive: new variants, a new catalog
trait, and the per-kind arms the compiler asks for. Nothing is renamed, and
nothing stored or sent changes shape. Walking through `Episode`:

1. **Domain models.** A `moosicbox_podcast_models` `_models` crate beside
   `moosicbox_video_models`: `Episode`, `ApiEpisode` (the wire form), `Podcast`,
   with `Id`/`ApiSource`/`ApiSources` from `moosicbox_music_models`, and
   `impl Playable for Episode` (title, the podcast as subtitle, artwork, length).
2. **Media models** (`moosicbox_media_models`): `MediaKind::Episode` (wire and
   DB value `"EPISODE"`), `MediaItem::Episode`, `ApiMediaItem::Episode`,
   `MediaRef::episode`, and their `From` conversions. `MediaItem`,
   `ApiMediaItem` and `MediaKind` are matched exhaustively, so the build now
   lists every place that dispatches on kind; each of the steps below is one
   of those arms.
3. **Catalog** (`moosicbox_media_api`): a `PodcastApi` trait beside `MusicApi`
   and `VideoApi`, with `episode`, `media_source` and `media_size`. `MediaApis`
   gains `add_podcast`/`podcast`, a source's `MediaSource` an optional podcast
   API (`kinds()` lists `Episode` when it has one), and `MediaApis::item`,
   `resolve_item_source`, `refresh_refused_source` and `media_size` get their
   `MediaKind::Episode`/`MediaItem::Episode` arm. Resolution, the source cache (keyed by
   `MediaRef`), `expires_at` renewal, and `/files/media?type=EPISODE` then
   work unchanged; `moosicbox_files`' `get_medias_info` and the player API's
   `get_media_items` fetch items by kind and get an arm each.
4. **Storage: nothing.** Session queues, playlists, likes, and play history
   store `media_type` (a string column) and the tagged `ApiMediaItem` JSON, so
   an episode row is `media_type = 'EPISODE'` with `{"type":"EPISODE",...}`.
   No migration.
5. **Playback: per-kind details only.** The pipeline plays any
   `MediaStreamSource`. What differs is whether an item has local bytes
   (`moosicbox_player::session::local_file`), its origin stage in the signal
   path (`signal_path.rs`), and, for UPnP, whether a renderer may get its
   source as is and its DIDL class (`moosicbox_upnp::player`).
6. **Optional surfaces.** Downloading (`DownloadItem::Episode` in
   `moosicbox_downloader`), search results (`ApiGlobalSearchResult` variants
   and `MediaApis` search), and the app's pages and rows
   (`moosicbox_app_native_ui::media` presents any `Playable` already; menus,
   search sections and a podcast page are new UI).

## Testing Strategy

- Serde round-trip and snapshot tests for every wire type (`MediaItem`
  tagging, `StreamFormat`)
- Migration tests: seed legacy rows with real `ApiTrack` JSON fixtures, migrate,
  assert tagged JSON and row counts on sqlite and postgres
- Player and files integration tests with a fake `VideoApi` serving a WebM-Opus
  and an MP4-AAC fixture that includes a video track: audio plays and seeks
- Client compile matrix: every app feature combination builds (clippier)

## Integration Points

Crates touched: music/models, music_api(+models/api/helpers), library(+models),
session(+models), playlist, player, files, downloader, audio_decoder,
audio_zone, upnp, tunnel_sender, ws, search, server, app/native(+ui),
app/state, app/models, app/tauri(src-tauri, client, ws), tidal, qobuz,
remote_library, scan, schema.
