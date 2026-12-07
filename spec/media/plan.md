# Media Model - Execution Plan

## Executive Summary

Introduce a media layer (`MediaItem = Track | Video`) above the existing music
model so that MoosicBox can play non-music media, starting with YouTube videos
(see `spec/youtube/`). Stream descriptions become container-aware and
video-capable. This is a hard break on the wire and in the DB, with every
in-repo client updated in lockstep. Presentation stays audio-only.

**Current Status:** 🟡 **In Progress** - Phases 0, 1, and 2 complete

**Completion Estimate:** ~25% complete

## Status Legend

- 🔴 **Critical** - Blocks core functionality
- 🟡 **Important** - Affects user experience or API design
- 🟢 **Minor** - Nice-to-have or polish items
- ✅ **Complete** - Fully implemented and validated
- 🟡 **In Progress** - Currently being worked on
- ❌ **Blocked** - Waiting on dependencies or design decisions

## Design Decisions (RESOLVED)

### M1. Separate domain types plus a `MediaItem` enum, not a `Track` rename ✅

- **Decision**: `Track` stays music-shaped. Add `Video`, `Channel`, and
  `VideoPlaylist`. Everything playable flows as
  `MediaItem { Track | Video }` with a shared `Playable` trait.
- **Rationale**: a single generic media type turns into a bag of `Option`s
  (album, track number, channel, upload date...). Separate types keep each
  domain honest, and new kinds (episodes, movies) are additive.
- **Alternatives Considered**: renaming `Track` to a generic `Media`
  (rejected: Option-heavy and churny). Videos as tracks with an optional album
  (rejected: it would need a second migration later).

### M2. Hard break on wire and DB ✅

- **Decision**: no deprecated `track*` aliases. Migrate stored JSON, rename the
  APIs, and update every in-repo client in the same series.
- **Rationale**: user decision. All clients live in this repo.

### M3. Container-aware `StreamFormat`; `AudioFormat` is output-only ✅

- **Decision**: sources are described by container + audio codec + optional
  video codec. `AudioFormat` remains the transcode target in
  `PlaybackQuality`.
- **Rationale**: YouTube serves Opus in WebM, AAC in MP4, and muxed
  audio+video. The current `AudioFormat` conflates container and codec
  (`Aac` → ADTS).

### M4. `VideoApi` beside `MusicApi`, one `MediaApis` registry ✅

- **Decision**: video catalogs implement `VideoApi`. A source can implement
  either trait or both. Stream resolution is dispatched by `MediaRef.kind`.
- **Rationale**: the music browsing surface (albums, album versions, artist
  albums) doesn't fit channels and playlists. One trait with half its methods
  unsupported would be worse.

### M5. Audio-only presentation and playback in this spec ✅

- **Decision**: players request `VideoPreference::None` and demux audio only.
  UI renders video items through `Playable` like tracks.
- **Rationale**: user decision. The video render path is a later spec.

### M6. Domain `_models` crates ✅

- **Decision**: `moosicbox_video_models` (leaf) and `moosicbox_media_models`
  (depends on music and video models). No generic "common" crate.

## Phase 0: Audit and Characterization ✅ **COMPLETE**

- [x] Inventory every use of `Track`, `ApiTrack`, `TrackSource`,
      `TrackApiSource`, `TrackAudioQuality`, `TrackOrId`, and `/files/track` in
      playback/queue/serving paths. Record it in `spec/media/inventory.md`, with
      each site classified as *catalog* (stays Track) or *playable*
      (becomes MediaItem).
      Written to `spec/media/inventory.md`: every site grouped by enclosing
      item, classified catalog / playable / definition / conversion, with the
      phase that changes it, plus "not ours" name collisions and the findings
      later phases need (legacy NULL rows, `'LIBRARY'` default, unregistered
      `ApiSource` panics, asymmetric `Track` serde, stored quality strings).
- [x] Capture fixtures of current wire JSON (session update, WS session
      events, `/files/track/info`) and DB rows (session_playlist_tracks,
      playlist_tracks, liked_tracks, play_history) for the migration tests.
      `packages/media/models/tests/fixtures/{wire,db}/*.json`, captured by
      running the real session, playlist, ws, and files code (throwaway tests)
      against a migrated in-memory SQLite library DB. Provenance in
      `packages/media/models/tests/fixtures/README.md`. Phase 1's
      `tests/legacy_fixtures.rs` parses every one of them.
- [x] Spike: Opus-in-WebM and AAC-in-MP4 (with a video track present) through
      the current symphonia demuxer and `moosicbox_opus`. Record decode and
      seek results.
      Characterization tests in `packages/audio_decoder/tests/video_containers.rs`
      with fixtures `packages/audio_decoder/tests/fixtures/{sine_opus.webm,
      vp9_opus.webm,h264_aac.mp4,sine_aac.m4a,sine_aac_fragmented.m4a}`
      (FFmpeg commands and SHA-256 in that directory's `README.md`). Findings
      below.

### Spike findings

All five fixtures are 2 s of a 48 kHz stereo sine; the video fixtures put a
32x32 video track **first**, so the demuxer has to look past it. Every case was
run through `SymphoniaDemuxer -> SymphoniaDecoder` with each of the hints `mp4`,
`m4a`, `webm`, `mkv`, `opus`, `flac`, and none, from a seekable file and from a
forward-only source (`ReadOnlySource`, like a plain HTTP body).

| Fixture | Result | Seek to 1 s |
| --- | --- | --- |
| `h264_aac.mp4` (H.264 + AAC, fast start) | Decodes: 97 280 frames (2 s + 1024 priming + 256 padding, not trimmed without gapless), 48 kHz stereo, peak 0.126. Same for every hint, seekable or forward-only. | Lands at frame 48 000; 49 280 frames follow. |
| `sine_aac.m4a` (AAC, `moov` at the end) | Decodes from a seekable source, any hint. Forward-only: `Unsupported`, "isomp4: missing moov atom". | Lands at 48 000. |
| `sine_aac_fragmented.m4a` (fragmented MP4) | Decodes, any hint, seekable or forward-only. | Lands at 48 000. |
| `sine_opus.webm` (Opus) | **Fails** at negotiation, any hint, any source: `Unsupported`, "Opus channel positions do not match header". | n/a |
| `vp9_opus.webm` (VP9 + Opus) | **Fails** the same way: the probe and track selection work, the decoder rejects the track. | n/a |

* **Video tracks are already harmless.** `select_track`'s `first_supported`
  picks the first track with audio codec parameters, so a leading H.264 or VP9
  track is skipped. Phase 2's `select_track` work is about choosing the
  *default* audio track among several, not about video.
* **Hints don't matter for these containers.** symphonia probes by content, so
  an Opus-in-WebM source labelled `AudioFormat::Opus` (hint `opus`) still
  probes as Matroska. Container hints are still worth getting right (cheaper
  probing, formats without magic numbers like ADTS).
* **Opus in Matroska/WebM is broken in `moosicbox_opus`.**
  symphonia-format-mkv 0.6.1 reports `Channels::Discrete(n)` for every audio
  track (`codecs.rs`: `with_channels(Channels::Discrete(..))`), and
  `opus_channel_order` (`packages/opus/src/decoder.rs`) rejects anything but the
  positioned layout of the `OpusHead` mapping. With a local experiment that
  accepted `Discrete(n)` when `n` equals the head's channel count (and used the
  head's layout), both WebM fixtures decoded (96 960 frames, peak 0.0897,
  matching FFmpeg's -20.9 dBFS decode of the same file) and seeked (landing at
  48 000, 48 720 frames after), seekable and forward-only. Added to Phase 2 as
  its own task.
* **Forward-only MP4 needs `moov` first.** YouTube's progressive MP4 (itag 18)
  is fast start and its adaptive audio is fragmented, both of which stream.
  A non-fast-start remote MP4 needs a seekable (range-request) source, which
  `moosicbox_stream_utils::http_range_source::HttpRangeSource` provides.

#### Phase 0 Verification Checklist

- [x] Inventory reviewed, each site classified
      `spec/media/inventory.md`
- [x] Fixtures committed under `packages/media/models/tests/fixtures/`
      Wire and DB fixtures there; container media under
      `packages/audio_decoder/tests/fixtures/`
- [x] Spike findings recorded here
      "Spike findings" above; `cargo test -p moosicbox_audio_decoder
      --features opus,aac --test video_containers` passes (5 tests)

## Phase 1: `moosicbox_video_models` and `moosicbox_media_models` ✅ **COMPLETE**

- [x] Create both crates: clippy header, `fail-on-warnings`, `openapi` and
      `db` features, workspace deps
      `packages/video/models/` (`moosicbox_video_models`, features `db`,
      `openapi`) and `packages/media/models/` (`moosicbox_media_models`,
      features `db`, `openapi`, and `aac`/`flac`/`mp3`/`opus`/`all-formats`
      forwarded to the music models for the `AudioFormat` mappings). Both are
      workspace members and `[workspace.dependencies]` entries in the root
      `Cargo.toml`; every dependency is `workspace = true`.
- [x] Video types (`Video`, `Channel`, `VideoPlaylist`, `Api*`, `VideoOrId`,
      `Thumbnail`, `ChannelRef`) with `ToValueType` DB conversions behind `db`
      `packages/video/models/src/lib.rs` (domain types, `VideoSource`,
      `VideoOrId`, `Thumbnail`, `best_thumbnail`, `ChannelRef`),
      `src/api.rs` (`ApiVideo`, `ApiChannel`, `ApiVideoPlaylist` with
      `videoId`/`channelId`/`playlistId`), `src/db.rs` (`ToValueType` for
      `VideoSource` values and `Video`/`Channel`/`VideoPlaylist` rows, `AsId`,
      `DatabaseValue` conversions). The row columns are documented in
      `db.rs` and `architecture.md` for Phase 4's migrations.
- [x] Media types (`MediaItem`, `ApiMediaItem`, `MediaKind`, `MediaRef`,
      `MediaOrigin`, `Playable` impls for Track and Video, `StreamFormat` and
      codec/container enums, `MediaQualityRequest`)
      `packages/media/models/src/lib.rs` (`MediaKind`, `MediaOrigin`,
      `MediaRef`, `ArtworkRef`, `Playable` for `Track`, `ApiTrack`, `Video`,
      `ApiVideo`, `MediaItem`, `ApiMediaItem`), `src/stream.rs`
      (`ContainerFormat`, `AudioCodec`, `VideoCodec`, `AudioStreamInfo`,
      `VideoStreamInfo`, `StreamFormat`), `src/quality.rs`
      (`AudioQualityTier`, `VideoPreference`, `MediaQualityRequest`),
      `src/db.rs` (`MediaKind`, `MediaOrigin`, `AudioQualityTier`, and
      `ApiMediaItem` JSON from `DatabaseValue`).
- [x] `ContainerFormat` ↔ extension and MIME helpers, replacing
      `from_extension_to_audio_format` for source description
      `ContainerFormat::{from_extension, from_mime, audio_mime, video_mime,
      implied_audio_codec}`, `StreamFormat::{from_extension, from_mime,
      content_type, extension, as_audio_format, from_audio_format}`,
      `AudioCodec::from_codec_string`, `VideoCodec::from_codec_string` in
      `packages/media/models/src/stream.rs`. Callers move over in Phase 2.
- [x] Tests: serde tagging snapshots, `Playable` behavior, MIME and extension
      tables
      Unit tests in each module (video models: 13; media models: 27) and
      `packages/media/models/tests/legacy_fixtures.rs` (5): every Phase 0
      wire and DB fixture parses, each stored `data` string re-serializes
      byte for byte, and its item form is the same JSON with `"type":"TRACK"`
      first. Failure paths: unregistered or malformed origins/sources,
      untagged and unknown-kind items, invalid video preferences, old
      `TrackAudioQuality` names, invalid DB rows and JSON columns.

### Phase 1 deviations from the original design

Recorded in `architecture.md` ("Notes on the types"):

- `Video` has **no `stream: Option<StreamFormat>`**: `StreamFormat` lives in the
  media models, which depend on the video models, so the field would be a
  cycle. A source offers a video in many formats anyway; the format belongs to
  the resolved `MediaStreamSource`.
- `Video`, `Channel`, and `VideoPlaylist` gained **`api_source`** (the source
  their `id` belongs to), like `Track`/`Album`/`Artist`; `source` says where
  the item comes from. `Channel` and `VideoPlaylist` gained `description`.
- `MediaItem` is **`Serialize` only**: `Track` JSON doesn't round-trip (Phase 0
  finding), so `ApiMediaItem` is the only deserializable item form.
- `Playable::stream_format` returns an **owned** `Option<StreamFormat>`: a
  `Track` has no `StreamFormat` field to borrow.
- `MediaOrigin` replaces `TrackApiSource` in playable paths only;
  `Track.track_source` stays a `TrackApiSource` (the music models can't
  depend on the media models). Conversions both ways live in the media models.
- `ContainerFormat` has a separate **`WebM`** (for `audio/webm`/`video/webm`),
  and `VideoCodec` has **`Vp8`**.
- `VideoPreference` (de)serializes as the strings `NONE`, `BEST`, and
  `MAX_HEIGHT:<pixels>` so it works the same in JSON and query strings.
- `ArtworkRef` (not spelled out before) is `AlbumCover { album_id,
  api_source }` or `Image(Thumbnail)`.

#### Phase 1 Verification Checklist

- [x] `cargo fmt`
- [x] `cargo clippy --all-targets -p moosicbox_video_models -p moosicbox_media_models -- -D warnings`
      Clean with default features, `--no-default-features`, and each of
      `db`, `openapi`, `flac` alone.
- [x] `cargo test -p moosicbox_video_models -p moosicbox_media_models`
      45 tests pass (13 + 27 + 5); 20 media unit tests pass with
      `--no-default-features`.
- [x] `cargo machete`
      Clean for `moosicbox_video_models`. For `moosicbox_media_models` it
      reports `strum`, which the `strum_macros` derives need; it is ignored
      in `packages/media/models/clippier.toml` the way
      `moosicbox_session_models` ignores it, and
      `clippier machete check --allow-incomplete --packages
      moosicbox_media_models` finds nothing unused.

## Phase 2: Stream Sources and Quality Requests ✅ **COMPLETE**

- [x] `TrackSource` → `MediaStreamSource` with `StreamFormat`, `MediaRef`, and
      `expires_at`
      `packages/music_api/models/src/lib.rs`: `MediaStreamSource::{LocalFilePath,
      RemoteUrl { expires_at }, Segmented}` with `format()`, `media()`,
      `audio_format()`, `expires_at()`, `is_expired_at()`, and
      `segmented_stream_format`; the media models' types are re-exported there.
      Every constructor and match moved over (files, library, tidal, qobuz,
      remote_library, downloader, aconverter, player/upnp tests). Providers set
      `media` from `Playable::media_ref`.
- [x] `TrackAudioQuality` → `MediaQualityRequest` / `AudioQualityTier`.
      Update Tidal and Qobuz quality mapping.
      `download_tasks.quality` stores `TrackAudioQuality` names
      (`FLAC_HIGHEST_RES`, ...): map them on read or migrate them
      (Phase 0 inventory finding).
      `TrackAudioQuality` is gone. `From<AudioQualityTier>` for
      `TidalAudioQuality` (`packages/tidal/src/lib.rs`, lossy tiers → `High`) and
      `QobuzAudioQuality` (`packages/qobuz/src/lib.rs`, lossy tiers → MP3, plus
      `QobuzAudioQuality::stream_format`). The `quality` query parameter of
      `/files/track*`, the segmented routes, `/files/tracks/url`, the tunnel, and
      `/downloader/download` is an `AudioQualityTier`; the player's
      `get_track_url` takes a `MediaQualityRequest`. Download tasks store the tier
      (`DownloadItem::Track { quality: AudioQualityTier }`); migration
      `2026-12-06-130000_rename_download_task_qualities` (sqlite + postgres)
      renames stored values, tested in `packages/schema/src/lib.rs`
      (`test_download_task_qualities_are_renamed_to_tiers`,
      `download_task_qualities_are_renamed_to_tiers`; both pass, the postgres one
      against a local PostgreSQL 18 via `POSTGRES_TEST_URL`).
- [x] `MusicApi::track_source` → `media_source`, `track_size` → `media_size`.
      Update library, tidal, qobuz, and remote_library impls.
      `packages/music_api/src/lib.rs` (trait + `CachedMusicApi`), all impls and
      test impls. `media_source` keeps `TrackOrId` (a `MusicApi` only has
      tracks); `MediaApis::resolve_source` (Phase 3) dispatches a `MediaRef` to
      it. The library derives a file's format from its extension plus the
      scanned audio properties (`library_stream_format` in
      `packages/library/music_api/src/lib.rs`).
- [x] `files`: `stream_format_to_content_type`. The track-source cache honors
      `expires_at`.
      `packages/files/src/files/track.rs`: `stream_format_to_content_type`,
      `media_source_to_content_type`; the source cache keeps an entry for the
      TTL cut short by `expires_at` less a 30 s margin, never stores a source
      about to expire, and drops expired entries on read
      (`track_source_cache_lifetime`, tests
      `the_source_cache_lifetime_honors_expiry`,
      `an_expired_source_is_not_served_from_the_cache`). Passthrough compares
      `StreamFormat::as_audio_format` (`StreamFormat::passes_through`); time
      seeks and segmented sources transcode to
      `StreamFormat::nearest_audio_format` (Opus in WebM → Ogg Opus);
      provenance headers use `StreamFormat::label` (`track_http.rs`). Shared
      runs are keyed by `MediaRef` (`shared_run::track_key`).
- [x] Demuxer: `select_track` picks the default audio track among mixed tracks.
      Container-based probe hints (`session.rs` `extension()` replaced).
      `packages/audio_decoder/src/pipeline.rs` `default_audio_track` (flagged
      default audio track, else first playable audio track; tests
      `the_default_audio_track_is_picked_among_mixed_tracks`,
      `a_container_without_playable_audio_has_no_default_track`). Hints:
      `packages/files/src/files/track_stream.rs` `hint` (container extension and
      MIME), `packages/player/src/session.rs` `encoded_extension` /
      `served_extension` via `ContainerFormat::{of_encoded, extension}`.
- [x] `moosicbox_opus`: accept the `Channels::Discrete(n)` layout symphonia's
      Matroska reader reports when `n` matches the `OpusHead` channel count
      (take the positions from the head), so Opus in WebM decodes. Flip
      `audio_decoder/tests/video_containers.rs`
      `opus_in_webm_is_rejected_by_the_opus_decoder` into decode and seek tests
      (added by the Phase 0 spike).
      `packages/opus/src/decoder.rs` `discrete_channels_from_head` (+4 unit
      tests); `opus_in_webm_decodes_whatever_the_hint_and_input` and
      `opus_in_webm_seeks` (96 960 frames, peak 0.0897, seek lands at 48 000).
- [x] Downloader: extension and tagging by container
      `packages/downloader/src/lib.rs`: `downloaded_format`,
      `downloaded_track_path`, `tag_type_for_container`, `tag_track_file(..,
      container)`; `download_track_id` returns `DownloadedTrack { track, path }`
      and the queue records a renamed file in `download_tasks.file_path`
      (`queue.rs`) as soon as the download announces it
      (`GenericProgressEvent::Path`). Task paths start with the catalog format's
      extension.
- [x] Tests: the mixed audio+video fixture plays and seeks. Downloader
      extension per container.
      `packages/audio_decoder/tests/video_containers.rs` (decoder level) and
      `packages/files/tests/video_containers.rs` (server pipeline: VP9+Opus WebM
      and H.264+AAC MP4 play, time-seek, and pass through as `video/*`).
      Downloader: `downloads_are_named_for_their_container`,
      `a_download_is_the_source_or_its_transcode`,
      `downloads_are_tagged_in_their_container_format`,
      `containers_without_tags_are_left_untouched`,
      `a_download_is_saved_and_tagged_as_the_container_it_gets` and
      `a_track_without_a_source_is_not_downloaded` (end to end through
      `download_track_id`), `a_track_saved_under_another_extension_updates_its_task_path`,
      `cancelling_a_renamed_download_removes_its_partial_file`,
      `a_task_saved_under_another_path_finishes_with_its_duplicates`.

### Phase 2 deviations

- `MusicApi::media_source` takes `TrackOrId`, not a `MediaRef`: the trait only
  serves tracks; kind dispatch is `MediaApis`' job (Phase 3).
- The HTTP `quality` parameter is an `AudioQualityTier` (`HIGHEST`, ...), not a
  whole `MediaQualityRequest`; a `video` parameter comes with `/files/media`
  (Phase 6). Download tasks store a tier for the same reason (tracks have no
  video).
- `StreamFormat::{as_audio_format, from_audio_format}` now map through
  `AudioFormat`'s names instead of `cfg(feature)` arms, so they hold whichever
  format features the music models were built with (a consumer enabling
  `moosicbox_music_models/flac` without `moosicbox_media_models/flac` silently
  got `None` before). Added `StreamFormat::{unknown_audio, passes_through,
  nearest_audio_format, label}` and `ContainerFormat::{of_encoded, extension}`.
- `MediaStreamSource::media` is required: a source not from a catalog
  (`aconverter`'s command-line file) uses `MediaRef::track(0, Local)`.
- The `x-moosicbox-source-format` header is `StreamFormat::label()` (the
  `AudioFormat` name when there is one, else the codec, else `SOURCE`).
- A download announces the path it saves to before writing
  (`GenericProgressEvent::Path`); the queue records it on the running task and
  in `download_tasks.file_path` right away, so progress reads and cancelling
  (which removes the partial file) use the renamed file.

#### Phase 2 Verification Checklist

- [x] `cargo fmt`
- [x] `cargo clippy --all-targets -- -D warnings`
      Clean workspace-wide; `moosicbox_media_models` and
      `moosicbox_music_api_models` also clean with `--no-default-features` and
      `--no-default-features --features db`.
- [x] `cargo test` (all packages)
      Per package, every crate this phase touches and their server dependent
      pass: media_models 37, video_models 13, music_api_models 5, music_api
      125, music_api_api 15, files 126, downloader 119, player 108, upnp 13,
      library 98, library_music_api 1, tidal 135, qobuz 124, remote_library 13,
      schema 41, opus 111, tunnel_sender 57, app_native_ui 211, app_native 58,
      server 28. Test binaries that link ALSA (`player` `tests/session.rs`) must
      run with the shell's `LD_LIBRARY_PATH` unset when it names another
      alsa-lib than the one linked (an environment mismatch, not a failure).
      `audio_decoder` `truncated.rs` passes with `--all-features`: it needs the
      Opus decoder and isn't gated on it. Pre-existing, not from this phase (fail the same on the base
      commit `99dde2419`): `audio_decoder` `truncated.rs` and the flaky
      `segmented_decode.rs`. The workspace-wide run (`cargo test` at the root,
      one feature set for every crate) hangs in `hyperchad_app`,
      `moosicbox_app_ws`, and `moosicbox_audio_pipeline`'s websocket test
      (untouched crates), and with those features some tests that pass per
      package (`files` `k1_transcode_streams_before_source_ends`, `player`
      `test_play_playback_advances_position_and_resets_seek_on_track_end`,
      `app_native_ui` HTML assertions, which see ANSI-colored HTML) fail or
      hang; `clippier`'s registry tests and the markdown `parity` tests fail
      without network.
- [x] `cargo machete`
      No new findings: the dependencies this phase made unused
      (`moosicbox_music_api_models`' `serde_json` and `switchy_database`) are
      removed; the remaining reports are the ones on the base commit.

## Phase 3: `VideoApi`, `MediaApis`, Shared Auth 🔴 **NOT STARTED**

- [ ] Extract `ApiAuth` into `moosicbox_api_auth`. Add a
      `Secret`/form auth kind (labelled fields, multiline allowed) next to Poll
      and UsernamePassword.
- [ ] Define the `VideoApi` trait and `CachedVideoApi`
- [ ] `MediaApis` registry and per-profile storage. `resolve_source` dispatch.
      Update `server/src/events/profiles_event.rs`.
- [ ] Generic HTTP: `/media-api/search` (cross-kind), `/media-api/auth`,
      `/media-api/settings`. `/video-api/*` generic browse endpoints mirroring
      `/music-api/*`.
- [ ] `ApiGlobalSearchResult` gains Video, Channel, and VideoPlaylist
- [ ] Tests with a fake `VideoApi`: registry dispatch, search fan-out, auth
      kinds

#### Phase 3 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test`
- [ ] `cargo machete`

## Phase 4: Library Video Storage 🔴 **NOT STARTED**

- [ ] Migrations: `videos`, `channels`, `video_playlists`,
      `video_playlist_items`, and the `api_sources` entity types (sqlite +
      postgres)
- [ ] `LibraryVideoApi` (Library source `VideoApi`): list, get, add, and remove
      videos, channels, and playlists. Favorites flow mirrors
      `add_album`/`add_track`.
- [ ] Tests: add a remote video to the library, link it via `api_sources`,
      list it, remove it

#### Phase 4 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test -p moosicbox_library -p moosicbox_schema`

## Phase 5: Queue, Session, Playlists, History → `MediaItem` (hard break) 🔴 **NOT STARTED**

- [ ] Session models: `tracks` → `items: Vec<ApiMediaItem>` and
      `quality: MediaQualityRequest`. Update WS message types.
- [ ] DB migrations: rename tables and columns, and rewrite `data` JSON into
      tagged form (code migrations, sqlite + postgres, fixture-driven tests
      from Phase 0)
      Handle `create_session`'s legacy rows (NULL `data`, `type` `'LIBRARY'`,
      the column default the 2025-05-31 rename missed) and register sources
      before parsing stored JSON (`ApiSource` panics on unknown ones).
- [ ] `playlist`, liked, and history APIs accept and return `ApiMediaItem`
- [ ] Tests: migrated legacy fixtures load. A mixed track+video queue
      round-trips.

#### Phase 5 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test`

## Phase 6: Player, Files, Zones, UPnP, Tunnel 🔴 **NOT STARTED**

- [ ] Player: `Playback.items: Vec<MediaItem>`, local opener by origin,
      session quality request (remove the hard-coded `FlacHighestRes`)
- [ ] `/files/media`, `/files/media/info`, `/files/medias/info`,
      `/files/medias/url`, and the segmented routes renamed. Remove the
      `/files/track*` routes.
- [ ] Re-resolve on expired or 403 `RemoteUrl` (uses `expires_at`)
- [ ] UPnP and tunnel sender: `MediaItem` metadata (DIDL from `Playable`)
- [ ] Tests: play, seek, and transcode a video item through the server with a
      fake `VideoApi`

#### Phase 6 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test`

## Phase 7: Clients (audio-only presentation) 🔴 **NOT STARTED**

- [ ] `app/state` and `app/models`: `MediaItem` queue and now-playing
- [ ] Native UI: list rows, the now-playing bar, and the queue render through
      `Playable`. Search result sections for videos, channels, and playlists.
      Channel page reuses the artist page layout and video playlist page reuses
      the album page layout.
- [ ] Tauri: replace the `TrackId::{Tidal,Qobuz}(u64)` enum with `MediaRef`
      (string ids). Update the client and ws crates.
- [ ] Media-session/OS metadata from `Playable`
- [ ] Screenshot baselines re-blessed where row/now-playing visuals change
      (inside the Nix shell, LFS)

#### Phase 7 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] clippier feature matrix for app crates passes
- [ ] Manual: queue a track and a video, play, seek, skip, and restore the session after restart

## Success Criteria

- No playback, queue, or serving path is typed as `Track` where any media
  should be accepted
- A fake video source plays end to end (audio-only) in every client
- Legacy DBs migrate losslessly (fixture tests)
- Adding a third media kind is purely additive (documented walkthrough in the
  architecture doc)

## Risks

- **Migration of stored JSON**: mitigated with fixture-driven tests from real
  rows and a backup step (`moosicbox_backup`) before migrating
- **Scope creep across ~30 crates**: phases keep the workspace building. Each
  phase lands as its own logical commits.
- **Clients drifting**: the hard break means one series. Clippier matrix and
  manual queue/session checks gate completion.
