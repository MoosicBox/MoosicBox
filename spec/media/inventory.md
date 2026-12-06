# Media Model - Inventory (Phase 0)

Every use of `Track`, `ApiTrack`, `TrackSource`, `TrackApiSource`,
`TrackAudioQuality`, `TrackOrId`, and `/files/track` in the workspace at commit
`e9b95348d` (branch `media-youtube`), classified by what it becomes.

## Method

The sites were found with

```sh
rg -n --type rust \
  -e '\b(Track|ApiTrack|TrackSource|TrackApiSource|TrackAudioQuality|TrackOrId)\b' \
  -e 'files/track' packages
```

and grouped by the enclosing function, type, or impl. Sites with the same name
that are not MoosicBox's types (symphonia's `formats::Track`, the audio
pipeline's `TrackInfo`/`TrackTag`, hyperchad, clippier, switchy) are listed
once under [Not ours](#not-ours) and otherwise ignored. Tests are summarized per
file: they follow the code they test.

## Classification

| Class | Meaning | Becomes |
| --- | --- | --- |
| **catalog** | Music browsing and library metadata: albums, artists, album versions, search, scan, the music providers' own APIs. | Stays `Track` / `ApiTrack` / `TrackApiSource`. |
| **playable** | Something that is queued, played, served, downloaded, liked, or recorded as played, whatever the media kind. | `MediaItem` / `ApiMediaItem` (items), `MediaRef` (ids), `MediaOrigin` (origin), `MediaStreamSource` (sources), `MediaQualityRequest` (quality), `/files/media*` (routes). |
| **definition** | Where a replaced type is defined. | Removed or renamed in the phase named. |
| **conversion** | Bridges between catalog and playable types. | Kept, with a `MediaItem` counterpart. |

`TrackApiSource` stays: it is `Track.track_source`, and `moosicbox_music_models`
must not depend on the media models (`Track` stays a leaf). Playable paths use
`MediaOrigin`, which serializes the same way (`"LOCAL"` / `"API:<source>"`) and
converts to and from `TrackApiSource` and `VideoSource` in
`moosicbox_media_models`.

## Type definitions

| Site | Class | Phase | Notes |
| --- | --- | --- | --- |
| `music/models/src/lib.rs` `struct Track`, `TrackInner`, `impl Track` | catalog | - | Stays music-shaped. Its `Deserialize` reads `source`/`apiIds` while `Serialize` writes `trackSource`/`apiSource`/`sources`, so `Track` JSON does not round-trip: only `ApiTrack` is a wire/storage form. `MediaItem` is therefore `Serialize`-only and `ApiMediaItem` is the wire form. |
| `music/models/src/api.rs` `struct ApiTrack`, `From<Track>`, `From<ApiTrack>` | catalog | - | Inner payload of `ApiMediaItem::Track`. |
| `music/models/src/lib.rs` `enum TrackApiSource` (+ serde, `FromStr`, `From`/`TryFrom`, `ToValueType`) | catalog | - | Kept for `Track`, album versions, scan, and library filters. `MediaOrigin` mirrors it for playable paths. |
| `music/models/src/db.rs` `ToValueType<TrackApiSource>`, `AsId` | catalog | - | |
| `music/models/src/lib.rs` `from_extension_to_audio_format` | playable (source description) | 2 | Replaced for source description by `ContainerFormat::from_extension` / `StreamFormat::from_extension` (Phase 1); remaining callers (scan) describe library files and may keep it. |
| `music_api/models/src/lib.rs` `enum TrackSource`, `impl TrackSource` | definition | 2 | → `MediaStreamSource { LocalFilePath, RemoteUrl, Segmented }` with `StreamFormat`, `MediaRef`, `expires_at`. |
| `music_api/models/src/lib.rs` `enum TrackAudioQuality` (+ `ToValueType`) | definition | 2 | → `MediaQualityRequest { audio: AudioQualityTier, video: VideoPreference }`. The downloader's DB rows store `TrackAudioQuality` strings (`FLAC_HIGHEST_RES`, ...): Phase 2 needs a read mapping or a data migration for `download_tasks.quality`. |
| `music_api/src/lib.rs` `enum TrackOrId`, `impl TrackOrId`, `From<Id/&Id/Track/&Track>` | catalog | 2 | `MusicApi::track_source` takes it today; Phase 2's `media_source` takes a `MediaRef`/`MediaItem`. `TrackOrId` stays for track lookups (`track_size`, lyrics). `VideoOrId` is its video twin (Phase 1). |
| `files/src/files/track.rs` `struct TrackInfo`, `From<Track>` | playable | 6 | `/files/track/info` body → a `/files/media/info` body built from `Playable` + `StreamFormat`. Fixture: `files_track_info.json`. |

## Provider trait and implementations

| Site | Class | Phase | Notes |
| --- | --- | --- | --- |
| `music_api/src/lib.rs` `trait MusicApi::{tracks, album_tracks, track}` | catalog | - | |
| `music_api/src/lib.rs` `trait MusicApi::track_source(TrackOrId, TrackAudioQuality) -> TrackSource` | playable | 2 | → `media_source(.., MediaQualityRequest) -> MediaStreamSource`. |
| `music_api/src/lib.rs` `trait MusicApi::track_size(TrackOrId, &TrackSource, PlaybackQuality)` | playable | 2 | → `media_size`. |
| `music_api/src/lib.rs` `CachedMusicApi` (`get_track_from_cache`, `cache_tracks*`, `remove_cache_tracks*`, `track_source`, `track_size`) | catalog (cache) + playable (forwarders) | 2 | The cache stays `Track`; the forwarders follow the trait. |
| `music_api/src/profiles.rs` test `MusicApi` impl | playable | 2/3 | Moves to `MediaApis` per-profile storage (Phase 3). |
| `music_api/api/tests/lyrics.rs` test `MusicApi` impl (`track_source`, `track_size`) | playable (tests) | 2 | Follows the trait rename. |
| `library/music_api/src/lib.rs` `LibraryMusicApi::{tracks, album_tracks, track}` | catalog | - | |
| `library/music_api/src/lib.rs` `LibraryMusicApi::{track_source, track_size, track_lyrics}` | playable | 2 | `track_lyrics` resolves a source to read embedded lyrics. |
| `tidal/src/lib.rs` `TidalApiEndpoint`, `to_url`, `track` | catalog | - | |
| `tidal/src/lib.rs` `From<TrackAudioQuality> for TidalAudioQuality`, `track_source`, `track_size` | playable | 2 | Quality mapping moves to `AudioQualityTier`. |
| `tidal/src/models.rs` `From<TidalTrack> for Track`; `tidal/src/api.rs` `ApiTrack` endpoints | catalog | - | |
| `qobuz/src/lib.rs` `QobuzApiEndpoint`, `to_url`, `track` | catalog | - | |
| `qobuz/src/lib.rs` `From<TrackAudioQuality> for QobuzAudioQuality`, `track_source`, `track_size` | playable | 2 | |
| `qobuz/src/models.rs` `From<QobuzTrack> for Track`; `qobuz/src/api.rs` `ApiTrack` endpoints | catalog | - | |
| `remote_library/src/lib.rs` `RemoteLibraryMusicApi::{tracks, album_tracks, track}` | catalog | - | |
| `remote_library/src/lib.rs` `RemoteLibraryMusicApi::track_source` (builds `{host}/files/track?trackId=`) | playable | 2, 6 | URL becomes `/files/media?type=&id=&source=` in Phase 6. |
| `remote_library/src/lib.rs` `RemoteLibraryMusicApi::track_size` | playable | 2 | |

## Serving (`moosicbox_files`, tunnel)

| Site | Class | Phase | Notes |
| --- | --- | --- | --- |
| `files/src/api.rs` `GetTrackQuery`, `track_endpoint` (`/files/track`), `track_response` | playable | 6 | → `/files/media` (`type`, `id`, `source`, `quality`, `format`, `bitrate`, `seek`). |
| `files/src/api.rs` `GetTrackInfoQuery`, `track_info_endpoint` (`/files/track/info`), `tracks_info_endpoint` (`/files/tracks/info`) | playable | 6 | → `/files/media/info`, `/files/medias/info`. Fixtures: `files_track_info.json`, `files_tracks_info.json`. |
| `files/src/api.rs` `GetTrackUrlQuery`, `track_urls_endpoint` (`/files/tracks/url`) | playable | 6 | → `/files/medias/url`. |
| `files/src/api.rs` `GetTrackVisualizationQuery`, `track_visualization_endpoint`, `track_visualization_stream_endpoint` (`/files/track/visualization*`) | playable | 6 | Visualization works for any audio. |
| `files/src/api/segmented.rs` `SegmentedTrackQuery`, `source`, `serve`, `serve_resource`, `respond`, HLS/DASH endpoints (`/files/track/{hls,dash}/...`) | playable | 6 | Segmented routes renamed with `/files/media`. |
| `files/src/files/track.rs` `track_source_to_content_type`, `audio_format_to_content_type` | playable | 2 | → `stream_format_to_content_type` (`ContainerFormat`/`StreamFormat` MIME helpers from Phase 1). |
| `files/src/files/track.rs` `TrackSourceError`, `CachedTrackSource`, `track_source_cache_key`, `cached_track_source`, `store_cached_track_source` | playable | 2 | The cache must honor `expires_at`. |
| `files/src/files/track.rs` `get_track_id_source`, `get_track_source` | playable | 2 | Resolve by `MediaRef` + `MediaQualityRequest`. |
| `files/src/files/track.rs` `GetTrackBytesError`, `get_track_bytes`, `passthrough_bytes`, `TrackInfoError`, `get_or_init_track_visualization`, `stream_track_visualization`, `get_or_init_track_size` | playable | 2, 6 | |
| `files/src/files/track_stream.rs` `hint`, `decode_pipeline`, `source_label`, `transcode`, `transcode_to`, `track_bytes`, `range_profile`, `range_encode` | playable | 2 | `hint` comes from `ContainerFormat` (the spike shows the probe sniffs the container anyway). |
| `files/src/files/shared_run.rs` `complete_len`, `get_or_start`, `produce`, `track_key` | playable | 2 | |
| `files/src/segmented.rs` `encoding`, `cache_key`, `hls_media_playlist`, `dash_manifest`, `init_segment`, `media_segment`; `segmented/encoding.rs` `Encoding`, `start` | playable | 2 | |
| `files/src/track_http.rs` `TrackRequestError`, `TrackRequest`, `serve_track_request`, `set_provenance_headers`, `is_passthrough`, `served_format`, `serve_track`, `passthrough`, `time_seek`, `range_addressable`, `shared_run`, `body` | playable | 2, 6 | `is_passthrough` compares the source format with the output format: Phase 2 compares `StreamFormat::as_audio_format()`. |
| `files/src/segmented/cache.rs` tests (`TrackSource::LocalFilePath`, `TrackApiSource`) | playable (tests) | 2 | Follow `MediaStreamSource`. |
| `files/benches/*`, `files/tests/*` (known_defects, opus_pipeline, segmented_*, streaming, track_response, transcode_characterization, visualization) | playable (tests) | 2, 6 | Construct `TrackSource`/`TrackApiSource`; follow the renames. |
| `tunnel_sender/src/lib.rs` `GetTrackQuery { quality: TrackAudioQuality }` | playable | 6 | |
| `tunnel_sender/src/sender.rs` `answer_tunnel_request` (`files/track`, `files/track/info`) | playable | 6 | |
| `tunnel_sender/src/priority.rs` `TrafficClass::for_path("files/track...")` | playable | 6 | Audio traffic class matches `files/media`. |
| `tunnel_server/src/api.rs` route `/files/track` (signature-token validation) | playable | 6 | |
| `aconverter/src/main.rs` `main` (`TrackSource::LocalFilePath`, `TrackApiSource::Local`, `from_extension_to_audio_format`) | playable | 2 | |

## Player, zones, UPnP

| Site | Class | Phase | Notes |
| --- | --- | --- | --- |
| `player/src/lib.rs` `struct Playback { tracks: Vec<Track> }`, `Playback::new` | playable | 6 | → `items: Vec<MediaItem>`. |
| `player/src/lib.rs` `PlayerError::{TrackFetchFailed, TrackNotFound, TrackNotLocal}` | playable | 6 | Renamed for media. |
| `player/src/lib.rs` `get_track_url` (`{host}/files/track`, `TrackAudioQuality`) | playable | 6 | Hard-coded `FlacHighestRes` callers become the session's `MediaQualityRequest`. |
| `player/src/lib.rs` `Player::{play_track, play_tracks, update_playback}`, `same_active_track`, `same_queue` | playable | 6 | |
| `player/src/session.rs` `playback_rate`, `sequenced`, `track_opener` (`TrackApiSource::Local` shortcut, `TrackAudioQuality::FlacHighestRes`), `extension` | playable | 2, 6 | Local opener by origin; hint by container. |
| `player/src/signal_path.rs` `build_format_summary`, `resolve_codec_label`, `build_origin_stage` (`TrackApiSource` match), `stage_from_node` | playable | 6 | Origin label from `MediaOrigin`. |
| `player/src/api.rs` `get_track_or_ids_from_track_id_ranges`, `PlayTrackQuery`, `From<PlayerError>` | playable | 6 | |
| `player/tests/session.rs`, `player/src/lib.rs` tests | playable (tests) | 6 | |
| `upnp/src/player.rs` `update_av_transport` (`playback.tracks[..]`, `TrackAudioQuality::FlacHighestRes` x2) | playable | 6 | DIDL metadata from `Playable`. |
| `server/src/players/local.rs`, `server/src/players/upnp.rs` (session `tracks` → player `Track`) | playable | 6 | No type names, converts `ApiTrack` → `Track` with `Into`. |

## Sessions, playlists, history, WS

| Site | Class | Phase | Notes |
| --- | --- | --- | --- |
| `session/models/src/lib.rs` `UpdateSessionPlaylist`, `ApiUpdateSessionPlaylist`, `SessionPlaylist`, `ApiSessionPlaylist`, `SessionPlaylistTracks` (`tracks: Vec<ApiTrack>`) | playable | 5 | → `items: Vec<ApiMediaItem>`. Fixtures: `update_session.json`, `api_update_session.json`, `api_sessions.json`. |
| `session/models/src/lib.rs` `QueuedTrackId`, `From<&ApiTrack>`, `Shuffle::unshuffle` | playable | 5 | → keyed by `MediaRef`. |
| `session/models/src/lib.rs` `ApiPlayedTrack { track: ApiTrack }` | playable | 5 | Fixture: `play_history.json`. |
| `session/models/src/lib.rs` `CreateSessionPlaylist { tracks: Vec<u64> }` | playable | 5 | Library track ids only today. |
| `session/src/db.rs` `get_session_playlist_tracks`, `create_session`, `update_session`, `delete_session_playlist_track(s)_by_track_id`, `record_play` | playable | 5 | Rows in `session_playlist_tracks` / `play_history`. Fixtures: `db/session_playlist_tracks.json`, `db/play_history.json`. |
| `session/src/lib.rs` wrappers of the above | playable | 5 | |
| `session/src/api/mod.rs` `session_playlist_tracks_endpoint` (`Page<ApiTrack>`) | playable | 5 | |
| `session/src/schedule.rs` `track_key` | playable | 5 | |
| `playlist/models/src/lib.rs` `CreatePlaylist`, `AddPlaylistTracks` (`Vec<ApiTrack>`) | playable | 5 | |
| `playlist/src/lib.rs` `get_playlist_tracks`, `add_playlist_tracks`, `get_liked_tracks`, `like_track`, `insert_tracks` | playable | 5 | Rows in `playlist_tracks` / `liked_tracks`. Fixtures: `db/playlist_tracks.json`, `db/liked_tracks.json`, `wire/playlist_tracks.json`. |
| `playlist/src/api.rs` `playlist_tracks_endpoint`, `remove_playlist_track_endpoint`, `move_playlist_track_endpoint`, `LikedTrackQuery`, `liked_tracks_endpoint`, `like_track_endpoint` | playable | 5 | |
| `ws/src/models.rs` `InboundPayload::UpdateSession`, `OutboundPayload::{SessionUpdated, Sessions}` (through session models) | playable | 5 | Fixtures: `ws_inbound_update_session.json`, `ws_outbound_session_updated.json`, `ws_outbound_sessions.json`. |

## Downloader

| Site | Class | Phase | Notes |
| --- | --- | --- | --- |
| `downloader/src/lib.rs` `DownloadRequest`, `get_create_download_tasks*`, `download_album_id` (`TrackAudioQuality`) | playable | 2 | Quality → `MediaQualityRequest`. |
| `downloader/src/lib.rs` `TryFrom<TrackApiSource> for DownloadApiSource` | playable | 2 | → from `MediaOrigin`. |
| `downloader/src/lib.rs` `get_filename_for_track`, `download_track_id`, `download_track`, `download_track_inner` (`TrackSource` match), `tag_track_file`, `DownloadTrackError`, `DownloadTrackInnerError` | playable | 2 | Extension and tagging follow `StreamFormat.container` (`StreamFormat::extension()` from Phase 1). |
| `downloader/src/db/models.rs` `DownloadItem::Track { quality: TrackAudioQuality, .. }` and accessors | playable | 2 | Stored as `TRACK` rows; quality strings need mapping (see `TrackAudioQuality`). |
| `downloader/src/api/models.rs` `ApiDownloadItem::Track`, `StrippedApiDownloadItem::Track` | playable | 2 | |
| `downloader/src/api/mod.rs` `DownloadQuery { quality }`, `bind_services` (OpenAPI schema) | playable | 2 | |
| `downloader/src/queue.rs` `process_task` (+ tests' `FlacHighestRes`) | playable | 2 | |

## Library

| Site | Class | Phase | Notes |
| --- | --- | --- | --- |
| `library/models/src/lib.rs` `LibraryTrack`, `LibraryItemKind::Track`, `From<LibraryTrack> for Track` | catalog | - | |
| `library/models/src/api.rs` `ApiLibraryTrack`, `From<ApiLibraryTrack> for Track`, `From<LibraryTrack> for ApiTrack` | catalog | - | |
| `library/models/src/api.rs` `ApiHiddenItems { tracks: Vec<ApiTrack> }` | catalog | - | |
| `library/models/src/db.rs` `TrackApiSource` row parsing | catalog | - | |
| `library/src/api.rs` `favorite_tracks_endpoint`, `album_tracks_endpoint`, `LibraryTrackQuery`, `track_endpoint`, `hidden_items` | catalog | - | |
| `library/src/db/mod.rs` `table`, `playable_track`, `playable_album_ids`, `AlbumsFilter`, `get_local_track_files`, `get_library_item` | catalog | - | |
| `library/src/lib.rs` `album_page_ids`, `Version`, `LibraryTrackFileUrlError`, `reindex_global_search_index` | catalog | - | |
| `library/src/lib.rs` `TrackSizeError` (`TrackSource`) | playable | 2 | Follows `MediaStreamSource`. |

## Search, scan, menu

| Site | Class | Phase | Notes |
| --- | --- | --- | --- |
| `music_api/models/src/search/api.rs` `ApiGlobalTrackSearchResult { source: TrackApiSource }`, `ApiGlobalSearchResult::Track`, `to_value_type`, `to_key` | catalog | 3 | Phase 3 adds `Video`, `Channel`, `VideoPlaylist` results next to `Track`. |
| `search/src/data.rs` `AsDataValues`/`AsDeleteTerm` for `Track` | catalog | - | |
| `scan/src/{lib,local,missing,music_api,output}.rs` (`ScanItem::Track`, `ScanTrack`, `scan_track`, `update_missing_tracks`, ...) | catalog | - | Local scanning stays audio files only. |
| `menu/models/src/{lib,api}.rs` `AlbumVersion`, `ApiAlbumVersion` | catalog | - | |
| `library/tests/{album_paging,album_versions,artist_and_track_paging}.rs` (`TrackApiSource` album-version sources) | catalog (tests) | - | |
| `menu/src/api.rs` `bind_services`; `menu/src/library/albums.rs` `remove_album` | catalog | - | |

## Clients

| Site | Class | Phase | Notes |
| --- | --- | --- | --- |
| `app/state/src/ws.rs`, `app/state/src/lib.rs` (session `playlist.tracks`, `playback.tracks`) | playable | 7 | |
| `app/native/src/actions.rs` `run_action`, `artist_tracks`, `track_list` | playable | 7 | Queues lists of tracks. |
| `app/native/src/events.rs` `handle_session_update` | playable | 7 | |
| `app/native/src/lyrics.rs` `current_track`, `track_key`, `fetch_lyrics` | playable | 7 | Lyrics only for `MediaItem::Track`. |
| `app/native/src/playlists.rs` `liked_tracks_route`, `fetch_track_list`, `selected_tracks`, `fetch_playlist`, `fetch_liked`, `fetch_tracks` | playable | 7 | |
| `app/native/src/queue.rs` `QueueEdit`, `ids`, `toggle_shuffle`, `add`, `replace` | playable | 7 | |
| `app/native/src/visualization.rs` `stream_visualization`, `fetch_visualization` (`files/track/visualization*`) | playable | 7 | |
| `app/native/src/routes.rs` `parse_track_sources`, `albums_route` | catalog | - | Album version filters. |
| `app/native/ui/src/albums.rs` (album page, versions, filters, `track_actions`, `album_cover_*_from_track`, `show_played_albums`, `track_album`) | catalog | - | `album_cover_*_from_track` serve the now-playing bar too: Phase 7 replaces those uses with `Playable::artwork`. |
| `app/native/ui/src/formatting.rs` `TrackApiSourceFormat` | catalog | - | |
| `app/native/ui/src/lib.rs` `Action` (`TrackApiSource`) | catalog | - | |
| `app/native/ui/src/lib.rs` `player_current_album*`, `player_current_progress_from_state`, `session_updated` | playable | 7 | |
| `app/native/ui/src/menus.rs` `show_track_menu`, `track_menu` | playable | 7 | |
| `app/native/ui/src/now_playing.rs` `track_details`, `track_quality` | playable | 7 | |
| `app/native/ui/src/play_queue.rs` `render_play_queue_item` | playable | 7 | |
| `app/native/ui/src/playlists.rs` (`playlist_*`, `liked_tracks_*`, `track_list`, `track_row`, `like_button`, `liked_track_url`, ...) | playable | 7 | |
| `app/native/ui/src/state.rs` `PlaybackState` | playable | 7 | |
| `app/native/ui/src/{downloads,hidden,removal,search}.rs` (`Track` labels and search results) | catalog | - | |
| `app/native/tests/*`, `app/native/ui/tests/egui_layout.rs` | tests | 7 | |
| `app/tauri/src-tauri/src/lib.rs` `enum TrackId { Library, Tidal, Qobuz }(u64)`, `convert_track`, session `tracks` | playable | 7 | → `MediaRef` with string ids. |
| `app/tauri/tauri-plugin-player/src/{models,desktop,lib}.rs` `Track`, `Playlist { tracks }`, `Playback` | playable | 7 | The plugin's own `Track` is the OS media-session item: built from `Playable`. |
| `app/tauri/client`, `app/tauri/ws` | playable | 7 | No direct type names; follow session/WS changes. |

## Not ours

Same names, different types; untouched by this spec:

* `audio_decoder/src/{options,pipeline}.rs`: symphonia `formats::Track`
* `audio_pipeline/**`: `StreamEvent::Track(TrackInfo)`, `TrackTag`, the track sequencer
* `files/src/segmented/encoding.rs` `on_event`: `StreamEvent::Track`
* `music/models/src/id.rs` `IdType::Track`: an id kind
* `opus/src/format.rs`, `hyperchad/**`, `clippier/**`, `switchy/**`, `tunnel_server/src/ws/server.rs`: unrelated uses of the word

## Wire and storage surfaces captured

Fixtures under `packages/media/models/tests/fixtures/` (see its `README.md`):

| Surface | Fixture | Today | After |
| --- | --- | --- | --- |
| `ApiTrack` | `wire/api_tracks.json` | untagged object | `{"type":"TRACK", ...same fields}` |
| WS `UPDATE_SESSION` (inbound) | `wire/ws_inbound_update_session.json` | `playlist.tracks: ApiTrack[]` | `playlist.items: ApiMediaItem[]` |
| WS `SESSION_UPDATED` (outbound) | `wire/ws_outbound_session_updated.json` | same | same |
| WS `SESSIONS` (outbound) | `wire/ws_outbound_sessions.json` | same | same |
| `UpdateSession` / `ApiUpdateSession` | `wire/update_session.json`, `wire/api_update_session.json` | same | same |
| `ApiSession[]` | `wire/api_sessions.json` | same | same |
| `/session/play-history` | `wire/play_history.json` | `ApiPlayedTrack[]` | `{ playedAt, item: ApiMediaItem }` |
| `/playlist/playlist-tracks`, `/playlist/liked-tracks` | `wire/playlist_tracks.json`, `wire/api_playlist.json` | `ApiTrack[]` | `ApiMediaItem[]` |
| `/files/track/info`, `/files/tracks/info` | `wire/files_track_info.json`, `wire/files_tracks_info.json` | `TrackInfo` | media info with `StreamFormat` |
| `session_playlist_tracks` rows | `db/session_playlist_tracks.json` | `track_id`, `type`, `data` (`ApiTrack` JSON or NULL) | `session_playlist_items(media_type, media_id, data)` |
| `playlist_tracks` rows | `db/playlist_tracks.json` | `track_id`, `type`, `duration`, `data` | items table, tagged `data` |
| `liked_tracks` rows | `db/liked_tracks.json` | `track_id`, `type`, `data` | items table, tagged `data` |
| `play_history` rows | `db/play_history.json` | `track_id`, `type`, `data` | items table, tagged `data` |

## Findings for later phases

* **Legacy NULL rows.** `session::db::create_session` inserts
  `session_playlist_tracks` rows with only `track_id` (library ids): `data` is
  NULL and `type` takes the column default, which is still `'LIBRARY'` (the
  2025-05-31 migration renamed existing values to `'Library'` but not the
  default). Readers skip rows whose `data` is NULL. The Phase 5 migration must
  keep skipping (or drop) them and must not choke on `'LIBRARY'`. The fixture
  includes one.
* **`type` is the `ApiSource` id** (`Library`, `Tidal`, `Qobuz`) in all four
  tables; `track_id` is the id as text. Phase 5's `media_type` column is a new
  column (`TRACK` for every migrated row); the source stays in its own column.
* **Unregistered sources panic.** `ApiSource`'s `Deserialize` unwraps, so
  deserializing stored JSON naming a source that isn't registered (even
  `Library` before `LIBRARY_API_SOURCE` is touched) panics. Migrations and
  fixture tests must register sources first.
* **`Track` JSON is not symmetric** (see Type definitions): only `ApiTrack` is a
  storage/wire form.
* **Quality strings are stored.** `download_tasks.quality` holds
  `TrackAudioQuality` names; Phase 2 must read them (or migrate them).
* **Container probing.** See the spike in `plan.md`: the extension hint does
  not change what symphonia probes, Opus in WebM fails in `moosicbox_opus`,
  and non-fast-start MP4 needs a seekable source.
