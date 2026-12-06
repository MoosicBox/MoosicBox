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
packages/video/models/      moosicbox_video_models   (leaf _models crate)
  Video, Channel, VideoPlaylist, ApiVideo, ApiChannel, ApiVideoPlaylist,
  VideoOrId, VideoSource (Local | Api(ApiSource))

packages/media/models/      moosicbox_media_models   (_models crate)
  depends on: moosicbox_music_models, moosicbox_video_models
  MediaKind, MediaItem, ApiMediaItem, MediaRef, MediaOrigin, Playable,
  ContainerFormat, AudioCodec, VideoCodec, StreamFormat, VideoStreamInfo,
  MediaQualityRequest, AudioQualityTier, VideoPreference
```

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
    pub channel: Option<ChannelRef>,       // id + name; a channel is the "artist" in audio-only UI
    pub published_at: Option<NaiveDateTime>,
    pub description: Option<String>,
    pub thumbnails: Vec<Thumbnail>,        // multiple sizes; picks the best for artwork
    pub view_count: Option<u64>,
    pub is_live: bool,
    pub source: VideoSource,               // Local | Api(ApiSource)
    pub sources: ApiSources,               // cross-source ids, same as Track
    pub stream: Option<StreamFormat>,      // known stream properties, if any
}
pub struct Channel { id, title, handle, thumbnails, banner, subscriber_count, source, sources }
pub struct VideoPlaylist { id, title, owner: Option<ChannelRef>, item_count, thumbnails, source, sources }

// moosicbox_media_models
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MediaItem { Track(Track), Video(Video) }
pub enum ApiMediaItem { Track(ApiTrack), Video(ApiVideo) }  // the wire form
pub enum MediaKind { Track, Video }

pub struct MediaRef { pub kind: MediaKind, pub id: Id, pub origin: MediaOrigin }
pub enum MediaOrigin { Local, Api(ApiSource) }  // replaces TrackApiSource

/// What every playback path needs, whatever the kind.
pub trait Playable {
    fn media_ref(&self) -> MediaRef;
    fn title(&self) -> &str;
    fn duration(&self) -> f64;
    fn subtitle(&self) -> Option<&str>;          // artist name / channel name
    fn artwork(&self) -> Option<ArtworkRef>;     // album cover / thumbnail
    fn stream_format(&self) -> Option<&StreamFormat>;
}

pub enum ContainerFormat { Flac, Mp3, Ogg, Mp4, Matroska /* incl. WebM */, MpegTs, Adts, Wav, Unknown }
pub enum AudioCodec { Aac, Flac, Mp3, Opus, Vorbis, Alac, Pcm, Unknown }
pub enum VideoCodec { H264, H265, Vp9, Av1, Unknown }

pub struct StreamFormat {
    pub container: ContainerFormat,
    pub audio: Option<AudioStreamInfo>,   // codec, sample_rate, channels, bit_depth, bitrate
    pub video: Option<VideoStreamInfo>,   // codec, width, height, fps, bitrate (unused by players in phase 1)
}

pub enum AudioQualityTier { Low, Standard, Lossless, HiRes, Highest }  // replaces FLAC-named TrackAudioQuality
pub enum VideoPreference { None, MaxHeight(u32), Best }
pub struct MediaQualityRequest { pub audio: AudioQualityTier, pub video: VideoPreference }
```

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

### Provider traits

```
MusicApi   (existing; track_source → media_source returning MediaStreamSource,
            TrackAudioQuality → MediaQualityRequest)
VideoApi   (new) source, video(s), channel, channel_videos, channel_playlists,
           video_playlist, video_playlist_items, add/remove video|channel|playlist,
           video_source, video_size, search, auth(), settings, supports_* flags,
           cached()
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

### Library storage

New library tables, sqlite + postgres:

- `videos(id, title, duration, channel_id, published_at, description, thumbnail, is_live, source, stream_format JSON, hidden, created, updated)`
- `channels(id, title, handle, thumbnail, source, ...)`
- `video_playlists(id, title, owner_channel_id, thumbnail, source, ...)` and
  `video_playlist_items(playlist_id, video_id, position)`
- `api_sources.entity_type` adds `videos`, `channels`, `video_playlists`
- The cached `api_sources` JSON column is added to the new tables

Queue and list tables are renamed and migrated:

- `session_playlist_tracks` → `session_playlist_items(..., media_type, media_id, data)`
- `playlist_tracks` / `liked_tracks` / `play_history` get the same treatment
- Migrations rewrite each row's `data` into tagged `MediaItem` JSON
  (`{"type":"TRACK", ...}`), written as `switchy_schema` code migrations with
  sqlite and postgres tests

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

### Presentation (audio-only)

`Playable` drives every list row, the now-playing view, and media-session
metadata: title, then subtitle (artist or channel), then artwork (cover or
thumbnail). Video-specific pages (channel, video playlist) reuse the artist and
album page components with video-specific data adapters.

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
