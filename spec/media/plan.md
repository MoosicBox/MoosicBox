# Media Model - Execution Plan

## Executive Summary

Introduce a media layer (`MediaItem = Track | Video`) above the existing music
model so that MoosicBox can play non-music media, starting with YouTube videos
(see `spec/youtube/`). Stream descriptions become container-aware and
video-capable. This is a hard break on the wire and in the DB, with every
in-repo client updated in lockstep. Presentation stays audio-only.

**Current Status:** ✅ **Complete** - Phases 0 through 7 complete, including the manual mixed track and video queue check with YouTube (2026-12-07)

**Completion Estimate:** 100% complete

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
  api_source }` or `Image(Thumbnail)`. (YouTube Phase 18 later replaced
  `Image(Thumbnail)` with the entity-keyed `Video { kind, id, api_source }`,
  which the server serves; see spec/youtube/plan.md.)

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

## Phase 3: `VideoApi`, `MediaApis`, Shared Auth ✅ **COMPLETE**

- [x] Extract `ApiAuth` into `moosicbox_api_auth`. Add a
      `Secret`/form auth kind (labelled fields, multiline allowed) next to Poll
      and UsernamePassword.
      `packages/api_auth/` (`moosicbox_api_auth`, features `auth-poll`,
      `auth-username-password`, `auth-secret`, `all-auth`): `ApiAuth`,
      `AuthState`, `Account`, `Auth`, `poll`, `username_password` moved from
      `packages/music_api/src/auth/` (git history kept), with its own `Error`
      (`MissingHandler`, `InvalidConfiguration`, `Unauthorized`, `Other`;
      `moosicbox_music_api::Error::Auth` wraps it). `src/secret.rs`:
      `SecretAuth` (builder with instructions, ordered `SecretField`s, and a
      submit handler; build refuses no fields, blank, duplicate, or `type`
      names), `SecretField` (`name`, `label`, `description`, `placeholder`,
      `multiline`, `secret`, `required`), `SecretAuth::{validate, submit}`
      (`SecretFormError::{MissingField, UnknownField}`; blank optional values
      dropped, multiline values kept as sent). `ApiAuth::submit_secret` runs
      the Validating → Authenticated / AuthenticationRequired / Failed
      transitions and refuses invalid values without touching the state.
      Tidal and Qobuz import from `moosicbox_api_auth`. Tests: 13 in
      `secret.rs`, 7 secret and 1 username/password builder test added to
      `lib.rs` (72 in the crate, every feature alone and together clippy-clean).
- [x] Define the `VideoApi` trait and `CachedVideoApi`
      `packages/video_api/` (`moosicbox_video_api`): `VideoApi` with required
      `source`, `video`, `channel`, `channel_videos`, `video_playlist`,
      `video_playlist_items`, `video_source(VideoOrId, MediaQualityRequest)`,
      `video_size`; optional (default `Error::UnsupportedAction`) `videos`,
      `channels`, `video_playlists`, `channel_playlists`, `add_*`/`remove_*`
      for each kind, `search`, `set_settings`; `auth`, `settings`,
      `supports_library`, `supports_search`, `clear_cache`, `cached`.
      `CachedVideoApi` remembers videos, channels, and playlists by id
      (including misses) from lookups and from every listed page (pages
      fetched later too), forgets an item added to or removed from the library
      (so a remembered miss doesn't hide a newly added item), and never
      caches streams. Tests: `src/tests.rs` (12).
- [x] `MediaApis` registry and per-profile storage. `resolve_source` dispatch.
      Update `server/src/events/profiles_event.rs`.
      `packages/media_api/` (`moosicbox_media_api`): `MediaApis` (music APIs
      as `MusicApis` plus video APIs, by source; `from_apis`, `add_music`,
      `add_video`, `music`, `video`, `music_apis`, `sources`, `source`,
      `media_sources`), `MediaSource` (one source's APIs: `kinds`, `auth`,
      `settings`, `set_settings`, `search`), `resolve_source` and
      `media_size` (a track `MediaRef` → `MusicApi::media_source(TrackOrId::Id)`,
      a video → `VideoApi::video_source(VideoOrId::Id)`;
      `Error::ApiNotFound { kind, api_source }` without an API for the kind),
      `search` fan-out. `src/profiles.rs`: `PROFILES: MediaApisProfiles`
      replaces `moosicbox_music_api::profiles` (deleted), with the actix
      `FromRequest` for `MediaApis`. Handlers in files, menu, player, scan,
      library, downloader, and music_api_api extract `MediaApis` and use
      `music_apis()`; menu, tunnel_sender, upnp, music_api_helpers, and
      library tests read `moosicbox_media_api::profiles::PROFILES`.
      `packages/server/src/events/profiles_event.rs` builds a `MediaApis`
      (library, Tidal, Qobuz via `add_music`). The app's
      `REMOTE_MUSIC_APIS` is `REMOTE_MEDIA_APIS: MediaApisProfiles`
      (`packages/app/state/src/lib.rs`, native `actions.rs`/`routes.rs`).
      Fakes for tests: `test_utils::{FakeMusicApi, FakeVideoApi}` (feature
      `test-utils`). Tests: `src/tests.rs` (19).
- [x] Generic HTTP: `/media-api/search` (cross-kind), `/media-api/auth`,
      `/media-api/settings`. `/video-api/*` generic browse endpoints mirroring
      `/music-api/*`.
      `packages/media_api/api/` (`moosicbox_media_api_api`): `GET /media-api`
      (the source listing, moved from `GET /music-api`), `POST`/`DELETE
      /media-api/auth` (username/password, poll, pasted URL, and `secret`:
      values by field name, invalid ones a 400), `POST /media-api/settings`,
      `GET /media-api/search`. Models (moved from `moosicbox_music_api_api`):
      `ApiMediaApi` (was `ApiMusicApi`; adds `kinds`, `supportsSearch`,
      `supportsVideoLibrary`), `AuthMethod::Secret { instructions, fields:
      Vec<ApiSecretField> }`, `AuthValues::Secret { values }` (flattened, so
      a form posts `type=secret&cookies=...`), `convert_to_api_media_api`.
      `packages/music_api/api/` keeps `/music-api/{scan, scan-origins,
      new-releases, lyrics}`; scan endpoints answer an `ApiMediaApi`.
      `packages/video_api/api/` (`moosicbox_video_api_api`): `GET /video`,
      `GET /videos` (library, or `videoIds`), `POST`/`DELETE /video`, the
      same for `/channel(s)` and `/playlist(s)`, `GET /channel/videos`,
      `GET /channel/playlists`, `GET /playlist/videos`. Server features
      `media-api-api` and `video-api-api` (in `slim` and `app-apis`), routes
      in `packages/server/src/lib.rs`, OpenAPI nests in `api/openapi.rs`.
      Clients: `app/models` (`media-api-api` feature, `ApiSecretField`
      re-export), native `routes.rs`/`new_releases.rs` call `/media-api`, the
      settings UI renders a secret form (`secret_auth_fields`: instructions,
      a text area for multiline fields, a password input for secret ones),
      and the bmux acceptance mocks serve `/media-api`.
- [x] `ApiGlobalSearchResult` gains Video, Channel, and VideoPlaylist
      `packages/music_api/models/src/search/api.rs`: `VIDEO(ApiVideo)`,
      `CHANNEL(ApiChannel)`, `VIDEO_PLAYLIST(ApiVideoPlaylist)` and their
      `to_key`; `ApiChannel::thumbnail` and `ApiVideoPlaylist::thumbnail` in
      `packages/video/models/src/api.rs`. The native search lists them with
      thumbnail, title, and kind (`video_kind_result` in
      `packages/app/native/ui/src/search.rs`); their pages and actions are
      Phase 7. Tests: 3 in `search/api.rs`, 1 in the video models, 2 UI.
- [x] Tests with a fake `VideoApi`: registry dispatch, search fan-out, auth
      kinds
      Registry dispatch and fan-out: `packages/media_api/src/tests.rs`
      (tracks and local tracks to music, videos to video, missing APIs per
      kind, sizes, merged auth and settings, search merge/filter/failure,
      profiles, the extractor). HTTP: `packages/media_api/api/tests/api.rs`
      (17: listing, secret sign-in accepted/rejected/failing/invalid,
      wrong method, username/password, unknown and unregistered sources,
      sign-out, settings, search fan-out/filter/invalid/failing) and
      `packages/video_api/api/tests/api.rs` (11) plus the error mapping
      test. Auth kinds: `packages/api_auth/src/{lib,secret}.rs`, and the
      `AuthMethod`/`AuthValues` wire and form tests in
      `packages/media_api/api/src/models.rs`.

### Phase 3 deviations

- **Crates**: `moosicbox_api_auth` (`packages/api_auth`), `moosicbox_video_api`
  (`packages/video_api`) and its HTTP crate `moosicbox_video_api_api`
  (`packages/video_api/api`), `moosicbox_media_api` (`packages/media_api`)
  and its HTTP crate `moosicbox_media_api_api` (`packages/media_api/api`),
  mirroring `music_api`/`music_api/api`. `MediaApis` needs both traits, so
  it can't live in either trait's crate.
- **The source listing moved too**: `GET /music-api` is `GET /media-api`
  (a video-only source must be listed to sign in to it), and
  `ApiMusicApi` is `ApiMediaApi`. `/music-api` keeps only what is
  music-only. The app-side settings type stays `MusicApiSettings` until the
  Phase 7 presentation work.
- **Handlers extract `MediaApis`**, not `MusicApis`: the orphan rule keeps
  `moosicbox_media_api` from implementing `FromRequest` for `MusicApis`.
- **One sign-in per source**: a source offering both kinds signs in through
  its music API's `ApiAuth`, else its video API's; its settings are the
  music API's plus the video API's other ones, and saving routes each value
  to the API that offers it.
- **Secret form upload**: the form carries pasted values (a multiline field
  for a cookies file). Uploading a cookies file is the YouTube provider's own
  route (`spec/youtube` architecture, `/youtube` cookie upload), so the auth
  kind has no file field.
- **Unregistered sources are a 400**: the new query types (and the remaining
  `/music-api` ones) read `apiSource` as text and parse it with
  `ApiSource::try_from`; deserializing an `ApiSource` panics on an
  unregistered id (Phase 0 finding).
- `ApiGlobalSearchResult`'s video variants carry the video wire types
  (`ApiVideo`, ...) rather than new `ApiGlobal*SearchResult` structs: they
  already hold everything a result row needs.

#### Phase 3 Verification Checklist

- [x] `cargo fmt`
- [x] `cargo clippy --all-targets -- -D warnings`
      Clean workspace-wide (exit 0). The new crates are also clean with
      `--no-default-features` and with each `auth-*` feature alone
      (`moosicbox_api_auth`, `moosicbox_media_api_api`), and
      `moosicbox_media_api` with `test-utils`.
- [x] `cargo test`
      Per package, every crate this phase touches: api_auth 72, video_api 12,
      video_api_api 12, media_api 19, media_api_api 32, music_api 65,
      music_api_api 5, music_api_models 8, video_models 14,
      music_api_helpers 1, menu 43, scan 108, library 98, downloader 123,
      tunnel_sender 57, tidal 135, qobuz 124, app_state 66, app_native_ui 214,
      app_native 59, upnp 13, server 28, files 126, player 118 (with the
      shell's `LD_LIBRARY_PATH` unset, as in Phase 2). No failures. The
      workspace-wide run's pre-existing hangs and feature-unification
      failures (Phase 2 notes) are unchanged.
- [x] `cargo machete`
      `cargo-machete` isn't installed; `clippier machete check --static-only`
      finds no unused dependencies, only the 4 pre-existing unverified
      entries (`moosicbox_audio_zone`/log, `hyperchad_color`/log,
      `moosicbox_player`/bytes, `moosicbox_qobuz`/md5). `moosicbox_music_api`
      dropped `actix-web`, `futures`, `log`, and `moosicbox_profiles`, which
      only its removed auth and profiles modules used.

## Phase 4: Library Video Storage ✅ **COMPLETE**

- [x] Migrations: `videos`, `channels`, `video_playlists`,
      `video_playlist_items`, and the `api_sources` entity types (sqlite +
      postgres)
      `packages/schema/migrations/server/library/{sqlite,postgres}/2026-12-06-140000_create_video_library/`:
      the four tables with the columns `moosicbox_video_models`' row
      conversions read, plus `hidden`, `saved` (videos and channels),
      `created`, `updated`; `channel_id`/`owner_channel_id` are library
      channel ids; `video_playlist_items` is keyed by
      `(playlist_id, position)` with a `video_id` index. The entity types are
      the table names (`api_sources.entity_type` is free text, so no DDL);
      `down.sql` drops the tables and their `api_sources` rows. Tests in
      `packages/schema/src/lib.rs` (`video_library_fixtures`,
      `test_video_library_tables_are_created`,
      `video_library_tables_are_created`): rows written on each backend read
      back through the video models' `ToValueType`, positions are unique,
      re-running is a no-op, and rolling back keeps other entities'
      `api_sources`. Both pass, the postgres one against a local
      PostgreSQL 18 via `POSTGRES_TEST_URL`.
- [x] `LibraryVideoApi` (Library source `VideoApi`): list, get, add, and remove
      videos, channels, and playlists. Favorites flow mirrors
      `add_album`/`add_track`.
      `packages/library/src/db/video.rs` (`VideoItemKind`, lookups, listings
      and counts, `get_video_item_id_from_source`, `add_video`/`add_channel`/
      `add_video_playlist` with their `api_sources` rows and JSON copy in one
      transaction, `set_video_playlist_items`, `set_video_item_hidden`,
      `set_video_item_saved`, `delete_video_items`,
      `delete_unreferenced_channels`). `packages/library/src/video.rs`:
      `add_video`/`add_channel`/`add_video_playlist(api, db, id)` and the
      `remove_*` counterparts (fetch from the source, ask it to keep or forget
      the item, link it through `api_sources`; a playlist brings its videos in
      order and a video its channel), `set_hidden`, `LibraryVideoError`, and
      `LibraryVideoApi` (by library id; saved videos and channels, every
      playlist, a channel's videos and playlists, a playlist's items, paged;
      `add_*`/`remove_*` by library id). `db::clear_library` clears the video
      tables too (`ClearedLibrary::{videos, channels, video_playlists}`).
      HTTP (`packages/library/src/api.rs`): `POST`/`DELETE
      /library/favorites/{videos,channels,video-playlists}` run the flows with
      the source's `VideoApi`. `packages/server/src/events/profiles_event.rs`
      registers each profile's `LibraryVideoApi`.
- [x] Tests: add a remote video to the library, link it via `api_sources`,
      list it, remove it
      `packages/library/tests/video_library.rs` (16, the scenarios on sqlite
      and, with `POSTGRES_TEST_URL`, postgres): the spec scenario
      (`a_remote_video_is_added_linked_listed_and_removed`), playlists with
      their videos in order and removal keeping saved/shared videos, channel
      subscriptions, hiding, paging and library-id lookups, clearing, and the
      failure paths (unknown items, not in the library, a source without a
      library, a source failing to keep or forget an item). HTTP:
      `api::tests::video_favorites` (adds and removes each kind, clears the
      library video API's cache, refuses invalid sources/ids/unknown items,
      maps every error to its status) and the clear-library test.

### Phase 4 deviations

- **`saved` column** (not in the original column list): a playlist's videos
  and a video's channel come into the library with it, the way an album's
  tracks and artist do, but a YouTube library lists what the user saved.
  `LibraryVideoApi::videos`/`channels` list the saved ones; removing a video
  or channel that a playlist or video still has only unsaves it, removing a
  playlist takes its unsaved videos that are in no other playlist, and
  channels nothing references are dropped. Without it, removing a playlist
  would delete a video the user saved separately.
- **Channel references are library ids**: `channel_id`/`owner_channel_id`
  point at library channels (the video models read them as the channel's
  `Id`), so a library video's `ChannelRef` is a library item like every other
  id on it.
- **Where it lives**: `LibraryVideoApi` and the flows are in
  `moosicbox_library` (`video` and `db::video` modules), not a
  `library/video_api` crate: unlike `LibraryMusicApi` it needs no files or
  scan crates, and the phase's checks run on `moosicbox_library`.
- **No library streams**: the library keeps no video files, so
  `LibraryVideoApi::video_source`/`video_size` are `None`. A library video
  plays from the source it was added from (its `sources`); resolving it there
  is Phase 6's origin-based opener.
- **HTTP**: the remote→library flow is `POST`/`DELETE
  /library/favorites/{videos,channels,video-playlists}` (the music
  equivalent is `/menu/album`); browsing is the existing
  `/video-api/*?apiSource=Library`. The server registers the library video API
  uncached: its lookups are database reads.
- Hiding has `video::set_hidden` but no HTTP route yet; the `/library/hidden`
  routes take the music `HiddenKind`. The client work (Phase 7) adds one if it
  shows hiding for videos.

#### Phase 4 Verification Checklist

- [x] `cargo fmt`
      `cargo fmt --all -- --check` is clean.
- [x] `cargo clippy --all-targets -- -D warnings`
      Clean workspace-wide (exit 0); `moosicbox_library` is also clean with
      `--no-default-features`.
- [x] `cargo test -p moosicbox_library -p moosicbox_schema`
      library 79 unit + 7 + 5 + 7 + 16 integration + 3 doc, schema 36 + 7 doc,
      all passing with `POSTGRES_TEST_URL` set (local PostgreSQL 18), and
      server 28. `api::tests::clearing_the_library_needs_confirming_and_keeps_scan_paths_and_likes`
      sometimes got a 500 from the endpoint's search-index rebuild: it and two
      other `api` tests (`removing_an_item_needs_confirming_and_keeps_its_files_out_of_scans`,
      `removing_an_artist_with_files_deletes_them`) write the same tests-folder
      search index at once. They now run one at a time
      (`#[serial(search_index)]`), and eight runs in a row of both packages
      pass. `clippier machete check` finds nothing
      unused in `moosicbox_library`, `moosicbox_schema`, or `moosicbox_server`.

## Phase 5: Queue, Session, Playlists, History → `MediaItem` (hard break) ✅ **COMPLETE**

- [x] Session models: `tracks` → `items: Vec<ApiMediaItem>` and
      `quality: MediaQualityRequest`. Update WS message types.
      `packages/session/models/src/lib.rs`: `SessionPlaylist`,
      `ApiSessionPlaylist`, `UpdateSessionPlaylist`, `ApiUpdateSessionPlaylist`,
      and `CreateSessionPlaylist` have `items: Vec<ApiMediaItem>`;
      `SessionPlaylistItems`; `Shuffle::On { unshuffled: Vec<MediaRef> }`
      (`QueuedTrackId` removed, `Shuffle::on(items)`, `unshuffle` over items);
      `ApiPlayedItem { played_at, item }` replaces `ApiPlayedTrack`;
      `Session`/`ApiSession`/`CreateSession` gain `media_quality:
      MediaQualityRequest` and `UpdateSession`/`ApiUpdateSession`
      `media_quality: Option<MediaQualityRequest>`, stored through
      `media_quality_from_row`/`media_quality_to_database_values`. WS
      `UPDATE_SESSION`/`SESSION_UPDATED`/`SESSIONS` carry these models
      (`packages/ws/src/ws.rs` echoes `items` and `media_quality`). Tests: 8 in
      the models crate (tagged queues, old `tracks` refused, shuffle stored by
      `MediaRef`, unregistered/old shuffle forms read as off, quality on the
      wire and in rows, played items) and
      `packages/ws/src/models.rs` `session_updates_carry_tagged_items`.
- [x] DB migrations: rename tables and columns, and rewrite `data` JSON into
      tagged form (code migrations, sqlite + postgres, fixture-driven tests
      from Phase 0)
      Handle `create_session`'s legacy rows (NULL `data`, `type` `'LIBRARY'`,
      the column default the 2025-05-31 rename missed) and register sources
      before parsing stored JSON (`ApiSource` panics on unknown ones).
      `packages/schema/migrations/server/library/{sqlite,postgres}/2026-12-06-150000_store_media_items/`
      (`session_playlist_items`, `playlist_items`, `liked_items`, and
      `play_history` with `media_type`, `media_id`, `api_source`, tagged
      `data`; NULL-`data` queue rows dropped, `'LIBRARY'` read as `Library`;
      `sessions.shuffle` rewritten to `MediaRef`s and
      `session_schedules.track` → `media` keyed by `MediaRef`) and
      `2026-12-06-150100_add_media_quality_to_sessions` (`audio_quality`,
      `video_quality`), each with a `down.sql` that keeps the tracks. Tests in
      `packages/schema/src/lib.rs` (`media_items_fixtures`,
      `test_legacy_track_rows_migrate_to_tagged_media_items`,
      `legacy_track_rows_migrate_to_tagged_media_items`): the Phase 0 DB
      fixtures (`packages/media/models/tests/fixtures/db/*.json`, the legacy
      row included) seeded before the migration, every migrated row compared
      column by column and parsed as the `ApiMediaItem::Track` of its legacy
      `ApiTrack` (sources registered first), shuffle and sleep-timer keys,
      default qualities, ids carrying on, re-running, and rolling back (videos
      dropped, tracks restored byte for byte) and forward again. Both pass, the
      postgres one against a local PostgreSQL 18 via `POSTGRES_TEST_URL`.
      `postgres_tests::tidal_and_qobuz_ids_move_to_api_sources` now stops at
      the migration before this one (it checks the 2025-05-31 rewrite of
      `session_playlist_tracks`).
- [x] `playlist`, liked, and history APIs accept and return `ApiMediaItem`
      `packages/playlist/models/src/lib.rs` (`CreatePlaylist.items`,
      `AddPlaylistItems`, `ApiPlaylist.item_count`),
      `packages/playlist/src/lib.rs` (`get_playlist_items`,
      `add_playlist_items`, `remove_playlist_item`, `move_playlist_item`,
      `get_liked_items`, `like_item`, `unlike_item(kind, id, source)`),
      `packages/playlist/src/api.rs` (`/playlist-items`,
      `/playlist-items/move`, `/liked-items` with `DELETE
      ?type=&id=&source=`). `packages/session/src/{db,lib}.rs`
      (`get_session_playlist_items`, `create_session` storing its items,
      `record_play`/`get_play_history` of items,
      `delete_library_track(s)_from_session_playlists`),
      `packages/session/src/api/mod.rs` (`/session-playlist-items`,
      `/play-history` of `ApiPlayedItem`), `packages/session/src/schedule.rs`
      (end-of-track timers keyed by the item's `MediaRef`). Consumers: player
      (`queue_tracks`/`queue_items`), server and UPnP players, app state, menu,
      native app and UI, Tauri.
- [x] Tests: migrated legacy fixtures load. A mixed track+video queue
      round-trips.
      Migrated fixtures: the schema tests above. Mixed queues:
      `packages/session/tests/media_items.rs` (6: a track/video queue
      round-trips through create, update, and read, stored tagged with its
      columns; shuffle keeps videos by ref; play history of videos and a
      track with a video's id; media quality stored, updated, and kept;
      removing library tracks keeps the rest; unreadable rows are errors),
      `packages/session/src/api/mod.rs`
      `the_queue_and_history_are_tagged_items` (HTTP, old route 404s),
      `packages/session/src/schedule.rs`
      `an_end_of_track_sleep_timer_waits_for_a_video_by_its_ref`,
      `packages/playlist` (`test_playlist_lifecycle` and the moving tests with
      videos, `test_items_are_stored_tagged_with_their_kind_id_and_source`,
      `test_liked_items`, `test_an_unreadable_stored_item_is_an_error`, and the
      HTTP test `playlists_and_likes_take_and_give_tagged_items`),
      `packages/app/native/src/queue.rs`
      `tracks_and_videos_are_restored_as_themselves`,
      `packages/app/native/ui/src/playlists.rs`
      `test_a_video_keeps_its_position_without_a_row`, and
      `packages/player/src/lib.rs` (`a_queue_of_tracks_plays_and_round_trips`,
      `a_queue_with_a_video_is_refused`), and
      (these three were Phase 5's interim tests: Phase 6 replaced the player's
      two when the player took media items, with
      `a_session_queue_of_tracks_and_videos_plays_as_its_items`, and Phase 7
      the UI one when videos got rows, with
      `test_a_video_has_a_row_like_a_track`)
      `packages/app/tauri/src-tauri/src/lib.rs` (`test_convert_item_*`: the OS
      media session's entry for a track, and for a video with and without a
      channel and thumbnail).

### Phase 5 deviations

- **SQL, not code, migrations.** Tagging an `ApiTrack` is a textual prefix
  (`'{"type":"TRACK",' || substr(data, 2)`, lossless per Phase 1's fixture
  checks), so the migration parses no JSON and needs no registered sources; a
  code migration would have pulled the music models into
  `moosicbox_schema_migrations` and panicked on a removed source. The tests do
  the parsing, with sources registered.
- **`media_quality`, not `quality`.** `UpdateSession.quality` already is the
  `PlaybackQuality` players transcode to; the source request is
  `media_quality` (`mediaQuality`) on every session model, stored as
  `sessions.audio_quality`/`video_quality`. It isn't part of
  `playback_updated()`: players don't use it until Phase 6.
- **Column names.** The source column is `api_source` (it was `type`, which
  read badly next to `media_type`), and `play_history` keeps its name. The
  sleep-timer column is `media`.
- **Legacy queue rows are dropped**, not kept: they were never read back.
  `CreateSession` takes `items` (full `ApiMediaItem`s), so the library-id path
  that wrote them is gone.
- **Players still play tracks** (Phase 6 makes them play items):
  `moosicbox_player::queue_tracks` turns a queue into the player's tracks and
  refuses a queue with a video (`PlayerError::InvalidSession`); the server
  and UPnP players log and skip such an update, app state returns the error.
  Phase 6 removes `queue_tracks`/`queue_items`.
- **Clients changed with the wire.** The native app edits the queue, saves
  playlists, likes, and reads history as items (`queue.rs` keyed by
  `MediaRef`); the UI's `PlaybackState.items` keeps every item's position, but
  rows, the now-playing bar, and the play queue render tracks only, and
  liking stays per track, until Phase 7. Tauri's media-session list shows a
  video with its channel and thumbnail. The client's own routes (such as
  `/liked-tracks`) are UI routes and keep their names.
- **Bug fixes found on the way:** `delete_session_playlist_tracks_by_track_id`
  filtered on `type = "'Library'"` (quotes included), so it never removed
  anything; `delete_library_tracks_from_session_playlists` matches.
- `moosicbox_session` no longer depends on `moosicbox_library`.

#### Phase 5 Verification Checklist

- [x] `cargo fmt`
      `cargo fmt --all` leaves nothing to change.
- [x] `cargo clippy --all-targets -- -D warnings`
      Clean workspace-wide (exit 0); `moosicbox_session`,
      `moosicbox_session_models`, `moosicbox_playlist`, and
      `moosicbox_playlist_models` also clean with `--no-default-features`.
- [x] `cargo test`
      Per package, every crate this phase touches and their dependents pass:
      session_models 16, session 58, playlist 9, schema 45 (with
      `POSTGRES_TEST_URL`, local PostgreSQL 18), media_models 37, ws 67, menu
      43, library 117, upnp 13, app_state 66, server 28, player 118 (with the
      shell's `LD_LIBRARY_PATH` unset, as in Phase 2), app_native_ui 215
      (egui layout snapshots unchanged), app_native 60, app (Tauri) 7,
      tunnel_sender 56, audio_zone 2. `clippier machete check --allow-incomplete`
      finds nothing unused in the changed crates.

## Phase 6: Player, Files, Zones, UPnP, Tunnel ✅ **COMPLETE**

- [x] Player: `Playback.items: Vec<MediaItem>`, local opener by origin,
      session quality request (remove the hard-coded `FlacHighestRes`)
      Library videos have no stream of their own
      (`LibraryVideoApi::video_source` is `None`, Phase 4): resolve them
      through the source in their `sources`.
      Phase 5 left a bridge to remove: `moosicbox_player::{queue_tracks,
      queue_items}` (a queue with a video is refused) used by the player,
      `server/src/players/{local,upnp}.rs`, and `app/state/src/ws.rs`. The
      session's request is `Session.media_quality` /
      `UpdateSession.media_quality` (add it to `playback_updated()` once
      players use it).
      `packages/player/src/lib.rs`: `Playback { items: Vec<MediaItem>,
      media_quality: MediaQualityRequest }` with `with_media_quality`,
      `current_item`, and `source_quality` (the session's audio tier, no
      video); `queue_tracks`/`queue_items` are gone (the session's
      `ApiMediaItem`s convert with `Into`); `init_from_session`/
      `init_from_api_session` take the queue and the session's
      `media_quality`; `play_items`/`play_item` (was `play_tracks`/
      `play_track`) and `play_album` take a `MediaQualityRequest`;
      `update_playback(.., items, quality, media_quality, ..)` restarts the
      playing item when either quality changes; `trigger_playback_event`
      reports the queue as `ApiMediaItem`s and a new `media_quality`;
      `same_active_track`/`same_queue` compare `MediaRef`s;
      `ApiPlayback.items: Vec<MediaRef>`; `get_media_url(&MediaRef, ..)`
      (was `get_track_url`) builds `/files/media?type=&id=&source=&quality=`
      (`&video=` only when video is wanted).
      `packages/player/src/session.rs`: `media_opener` (was `track_opener`)
      plays a local track's file (`local_file`: a `TrackApiSource::Local`
      track's `file`; videos never have one) and streams everything else
      from the server at `TrackContext.media_quality`; a passthrough stream
      is opened at its length (`TrackLocation::Stream { len }`, a `HEAD`), so
      MP4's index at the end reads; `open_track` takes the catalog's
      `StreamFormat` (`served_extension` probes Opus in `WebM` as `webm`, and
      as Ogg once seeked); `playback_rate`/`sequenced` take `MediaItem`s
      (only tracks of one album stay gapless). `local.rs` queues items by
      `MediaRef` and re-queues on a new source quality; `signal_path.rs`
      describes the item's origin (a library item's added-from source), its
      catalog audio, and a video's title and channel. Library items resolve
      through the source they were added from in
      `packages/media_api/src/lib.rs`: `MediaApis::item`,
      `resolve_source` (fetches the item) → `resolve_item_source` (redirects
      to the source in `track_source`/`video.source`, by its id in
      `sources`), and `media_size(stream, quality)` (sized by the API of
      `stream.media()`). `UpdateSession::playback_updated()` counts
      `media_quality` (`packages/session/models/src/lib.rs`). Callers:
      `packages/server/src/players/{local,upnp}.rs` and
      `packages/app/state/src/{ws,lib}.rs` pass the queue and
      `update.media_quality`. HTTP: `/player/play/media?type=&ids=&source=
      &quality=` replaces `/play/track` and `/play/tracks`;
      `/update-playback` takes `type`, `ids`, and `quality`
      (`packages/player/src/api.rs`, `get_media_items`).
      Tests: `packages/media_api/src/tests.rs`
      (`items_are_fetched_from_their_sources_api_for_their_kind`,
      `a_library_video_resolves_through_the_source_it_was_added_from`,
      `a_library_track_resolves_through_the_source_it_was_added_from`,
      `a_library_item_its_source_no_longer_has_has_no_stream`,
      `a_library_item_from_a_source_that_is_not_registered_fails_to_resolve`,
      `a_fake_resolves_the_streams_it_is_given_in_turn`),
      `packages/player/src/lib.rs`
      (`a_session_queue_of_tracks_and_videos_plays_as_its_items`,
      `a_new_media_quality_is_kept_and_reported`,
      `a_changed_queue_is_reported_as_its_items`,
      `a_video_and_a_track_with_its_id_are_different_entries`,
      `a_video_is_streamed_from_the_servers_media_route`, and the
      `test_get_media_url_*` URL tests), `packages/player/src/api.rs`
      (`media_items`: `get_media_items` in the order listed for tracks and
      videos, 404 for an item the source lacks, 400 for unparsable ids, an
      unmatched range, a source without an API for the kind, or an unknown
      source), `packages/player/src/session.rs`
      (`only_a_local_track_plays_from_its_file`,
      `only_tracks_of_one_album_are_kept_gapless`,
      `a_video_source_passed_through_is_probed_as_its_container`), and
      `packages/session/src/lib.rs`
      (`test_update_session_playback_updated_returns_true_when_media_quality_is_set`).
- [x] `/files/media`, `/files/media/info`, `/files/medias/info`,
      `/files/medias/url`, and the segmented routes renamed. Remove the
      `/files/track*` routes.
      `packages/files/src/api.rs`: `/files/media` (GET/HEAD; `type`, `id`,
      `source`, `format`, `bitrate`, `compressionLevel`, `quality`, `video`,
      `seek`), `/files/media/info` and `/files/medias/info` (`MediaInfo`:
      the item's `MediaRef`, title, subtitle, duration, artwork, catalog
      `StreamFormat`, and the `ApiMediaItem`), `/files/medias/url`, and
      `/files/media/visualization[/stream]`; `packages/files/src/api/segmented.rs`:
      `/files/media/{hls,dash}/*` with `SegmentedMediaQuery`. Every
      `/files/track*` route is gone. `source` is read as text
      (`parse_media_ref`/`parse_api_source` in
      `packages/files/src/files/track.rs`), so an unknown source is a 400,
      not a panic. Resolution: `get_media_source(&MediaApis, &MediaRef,
      quality)` (cached by `MediaRef` and quality), `refresh_media_source`,
      `forget_media_source`, `MediaSourceError` (replaces
      `TrackSourceError`; 404 not found, 400 unknown source or kind),
      `get_media_info`/`get_medias_info`, `get_or_init_media_size`.
      `packages/files/src/track_http.rs`: `serve_media_request(&MediaApis,
      MediaRequest)` (was `serve_track_request`), `MediaRequestError`.
      Callers: the tunnel sender (`files/media`, `files/media/info`,
      `GetMediaQuery`/`GetMediaInfoQuery`, traffic class), the tunnel
      server's `/files/media` proxy route, `remote_library`'s source URL,
      the native app's visualization, the downloader's error type, and
      `aconverter`. Tests: `packages/files/tests/media_endpoint.rs`
      (`what_isnt_there_is_not_found_and_what_cant_be_asked_is_a_bad_request`
      checks the old routes 404, `the_info_routes_describe_tracks_and_videos_alike`),
      `packages/files/tests/segmented_streaming.rs`
      (`the_endpoints_are_routed_under_files_media`), the segmented player
      harness (`tests/segmented_players*`), the source-cache tests in
      `track.rs` (`the_cache_key_names_the_quality_request` keyed by
      `MediaRef`), and `packages/tunnel_sender/src/sender.rs`
      (`media_items_are_served_through_the_tunnel`) and `lib.rs`
      (`test_get_media_query_deserialization`,
      `test_get_media_info_query_deserialization`).
- [x] Re-resolve on expired or 403 `RemoteUrl` (uses `expires_at`)
      `packages/files/src/files/remote.rs`: `RemoteLocation` (a remote
      source's URL and headers) renews itself through a `SourceRefresher`
      (`media_source_refresher` → `refresh_media_source`) before a request
      once the URL is within `RENEW_MARGIN` (30 s) of `expires_at`, and once
      more when the upstream refuses it (`401`, `403`, `410`); a renewed
      source must be a `RemoteUrl` in the same `StreamFormat` (a stream
      resumed at an offset can't change encodings). Every remote read goes
      through it: passthrough reads and their reconnects
      (`request_track_bytes_from_url`, `ResumableUrlStreamState`, which now
      also refuse an initial answer that isn't `200`/`206`) and the
      pipeline's ranged reads (`RefreshingFetcher` in
      `track_stream::decode_pipeline`, via `TranscodeOptions.refresh`, for
      time seeks and shared runs). The source cache still drops a source
      30 s before its `expires_at` (Phase 2). Tests: `remote.rs`
      (`refused_answers_are_the_ones_a_fresh_url_may_fix`,
      `a_url_is_expiring_within_the_margin_of_its_expiry`,
      `renewing_takes_the_fresh_url_and_headers`,
      `a_url_renews_only_as_the_same_bytes`) and
      `packages/files/tests/media_endpoint.rs` against a local upstream
      (`a_refused_url_is_resolved_again`: passthrough and a FLAC transcode
      of a URL answered with `403` play from the URL resolved again, which
      is then cached; `an_expired_url_is_resolved_again_before_it_is_fetched`:
      an already expired URL is never requested).
- [x] UPnP and tunnel sender: `MediaItem` metadata (DIDL from `Playable`)
      `packages/upnp/src/player.rs`: `update_av_transport` plays
      `Playback::current_item` through `get_media_url` at the session's
      source quality; `didl_item` builds the `DIDL-Lite` item from
      `Playable` (title; subtitle as creator and artist; album and number
      for tracks only; duration; `upnp:albumArtURI` from `artwork_uri`: a
      thumbnail's URL, or the album cover from the serving server with the
      same profile); `served_format` takes the catalog `StreamFormat`
      (a passed-through source is its container's type, e.g.
      `audio/webm`); `renderer_quality` transcodes to FLAC an item that
      may hold video (a video, whose format the source picks, unless its
      catalog says it's audio only, or anything with a video stream) so a
      renderer is never handed a video container; a track whose format its
      catalog doesn't know (Tidal's, Qobuz's) passes through as before.
      `packages/switchy/upnp/src/lib.rs`: `DidlItem` and `didl_metadata`
      (`set_av_transport_uri` takes a `&DidlItem`). The tunnel sender serves
      `files/media/info` as `MediaInfo`, built from `Playable`. Tests:
      `served_format_tests` (`didl_describes_what_is_served`,
      `a_renderer_is_never_handed_a_video_container`,
      `a_videos_didl_has_its_channel_and_thumbnail`,
      `a_tracks_didl_has_its_artist_album_and_cover`,
      `an_album_cover_from_a_source_names_it`), switchy_upnp
      `didl_metadata_describes_the_item_and_its_resource`, and the tunnel
      test above.
- [x] Tests: play, seek, and transcode a video item through the server with a
      fake `VideoApi`
      Server: `packages/files/tests/media_endpoint.rs`
      (`a_video_plays_seeks_and_transcodes_through_the_server`: the VP9+Opus
      `WebM` and H.264+AAC MP4 fixtures from a `FakeVideoApi` pass through
      as `video/webm`/`video/mp4` byte for byte, transcode to 2 s of FLAC,
      and time-seek to the second second;
      `a_library_video_plays_from_the_source_it_was_added_from`). Player:
      `packages/player/tests/video_item.rs` (a `LocalPlayer` streaming from
      a real actix server running the files routes for a `FakeVideoApi`
      profile, played to a simulated device:
      `a_video_plays_its_audio_through_the_server` (passthrough, its signal
      path naming the video's source and channel),
      `a_video_seeks_through_the_server` (time seek: 1 s heard),
      `a_video_is_transcoded_by_the_server` (FLAC)), each for both
      containers. `FakeMusicApi`/`FakeVideoApi` (`packages/media_api/src/test_utils.rs`)
      gained tracks, `with_streams` (resolved in turn, the last repeating,
      counted by `FakeStreams::resolutions`), and realistic sizes for given
      streams.

### Phase 6 deviations

- **Resolution lives in `MediaApis`.** `resolve_source` fetches the item
  and follows it to the source its bytes are in (`track_source`,
  `video.source`), by its id in `sources`; files no longer carry their own
  library-track redirect. `media_size` takes the resolved stream and asks
  the API that resolved it (`stream.media()`), not the requested ref.
- **Players ask for audio only.** `Playback.media_quality` keeps the
  session's whole request (reported back when it changes), but players
  resolve sources at `source_quality()`: its audio tier, `video: NONE`
  (M5). The `video` HTTP parameter exists on `/files/media` and
  `/files/medias/url` for later clients.
- **Unknown sizes stream without a length.** A source whose API can't size
  it (a signed URL's size is its upstream's) is served chunked instead of
  answering `404` as an unsized track did.
- **A passthrough stream's length is asked for.** The player `HEAD`s a
  passthrough stream before opening it, so containers whose index is at the
  end (MP4, YouTube's AAC) can be read; transcodes and time seeks stay
  unsized.
- **UPnP renderers get audio.** A video whose catalog doesn't describe an
  audio-only source, or any item whose catalog lists a video stream, is
  transcoded to FLAC for renderers; a track keeps the session's
  `PlaybackQuality`, even when its catalog has no format (Tidal and Qobuz
  tracks, which were briefly transcoded too until the Phase 6 review).
- **The player API was renamed with the files routes**: `/player/play/media`
  (`type`, `ids`, `source`, `quality`) replaces `/play/track` and
  `/play/tracks` (no in-repo client used them); `/update-playback` takes
  `type`/`ids`/`quality` instead of `trackIds`.
- **Not renewed:** a `Segmented` source's segment URLs (its manifest is
  resolved again only when the source cache drops it); no provider returns
  short-lived segment URLs yet. The native app's visualization still asks
  for `type=TRACK` (its current-track state is tracks only until Phase 7).

#### Phase 6 Verification Checklist

- [x] `cargo fmt`
      `cargo fmt --all` leaves nothing to change.
- [x] `cargo clippy --all-targets -- -D warnings`
      Clean workspace-wide (exit 0), and per package for every crate this
      phase touches; also clean: `moosicbox_player --no-default-features`
      (and `--features local`), `moosicbox_upnp --no-default-features
      --features player`, `moosicbox_files --no-default-features --features
      api` (and `--features files`), `moosicbox_media_api
      --no-default-features --features test-utils`. (Several packages in one
      `cargo clippy -p a -p b` unify features so that `switchy_async`'s
      simulator is on without `switchy_fs`'s, which breaks the
      `real_fs` test macros; per package and workspace-wide are clean.)
- [x] `cargo test`
      Per package, every crate this phase touches and their dependents
      pass: media_api 25, files 93 lib + every integration binary
      (`media_endpoint` 6, `segmented_streaming`, `segmented_players`,
      `video_containers`, ...), player 91 lib + 7 integration binaries
      (`video_item` 3, `session` 10, ...; with the shell's
      `LD_LIBRARY_PATH` unset, as in Phase 2), upnp 17, switchy_upnp 41 + 3
      doc, session 49 + 6 + 4, session_models 14 + 2, app_state 61 + 5,
      server 22 + 5 + 1, tunnel_sender 57 + 1, downloader 122,
      remote_library 13, media_models 37, ws 68, app_native 60, library
      117, video_api, video_api_api, media_api_api, and music_api_api.
      `cargo machete` on the changed crates reports only what it reports on
      the base commit (`files`' `moosicbox_assert`, `moosicbox_async_service`,
      `strum`, `strum_macros`; `player`'s `bytes`; `switchy_upnp`'s
      `tokio`); `files` dropped `moosicbox_parsing_utils`, which it no
      longer uses.

## Phase 7: Clients (audio-only presentation) ✅ **COMPLETE**

- [x] `app/state` and `app/models`: `MediaItem` queue and now-playing
      Phase 6 left: the player plays items (`Playback.items`,
      `Playback::current_item`), so the app's players already play videos;
      the native visualization asks `/files/media/visualization` for
      `type=TRACK` from its track-only `CurrentTrack` (make it the current
      item's kind); the player API is `/player/play/media?type=&ids=`.
      Phase 5 already moved the queue's data: `PlaybackState.items`
      (`current_item`/`current_track`), `queue.rs` over `ApiMediaItem`, and the
      `/playlist/*-items` and `ApiPlayedItem` calls. What's left is rendering
      videos (rows, now playing, play queue, playlist and liked lists, the
      session preview skip them today) and liking videos.
      `app/state` and `app/models` hold no track-typed queue or now-playing
      state any more (the session's `ApiMediaItem`s, `PlaybackState.items`);
      no in-repo client calls the player's HTTP API. Now playing is the
      current item: `PlaybackState::current_item` drives the player bar,
      progress and now playing page (`packages/app/native/ui/src/state.rs`;
      `current_track` stays for what only tracks have: an album table's
      playing mark and lyrics). The visualization follows the current item
      by its `MediaRef` and asks for `type=<kind>&id=&source=`
      (`packages/app/native/src/visualization.rs`, `visualization_query`,
      test `the_visualization_is_asked_for_by_the_items_kind`). Rendering
      videos and liking them are the next checkbox.
- [x] Native UI: list rows, the now-playing bar, and the queue render through
      `Playable`. Search result sections for videos, channels, and playlists.
      Channel page reuses the artist page layout and video playlist page reuses
      the album page layout.
      `packages/app/native/ui/src/media.rs`: an item's artwork
      (`artwork_url`/`artwork_img`: the album cover from the server, or the
      thumbnail), its pages by kind (`item_page_url`, `subtitle_page_url`,
      `playing_from`: a track's album and artist, a video's channel),
      `details_line`, `show_item_menu`, `queue_item`, `item_query`, and
      `channel_page_url`/`video_playlist_page_url`. Through it: the player
      bar (`player_current_item` in `lib.rs`, also on `session_updated`, which
      now clears the bar for an empty queue), the now playing page
      (`now_playing.rs`, `video_details`), the play queue (`play_queue.rs`),
      playlist and liked rows (`playlists.rs`, `item_row`), and the session
      preview (`playback_sessions.rs`). A track renders exactly as before (the
      egui layout snapshots only changed hrefs and the like button's id).
      Likes: `LikedItems` keyed by `MediaRef`, `liked_item_url`/`like_button`
      for any `Playable`, and the app's `/liked-items?type=&source=&id=`
      route (was `/liked-tracks`; `packages/app/native/src/playlists.rs`,
      `liked_items_route`); `/playlists/add` takes a `videoId`. A video menu
      (`menus::video_menu`, `Action::ShowVideoMenu`): play, play next, add
      to queue or a playlist, like, go to channel. Search
      (`search.rs`): music results first, then "Videos" (play, play next,
      queue, menu), "Channels" and "Playlists" sections. Pages: `channels.rs`
      (`channel_page_content` through `artists::artist_layout`, which the
      artist page now uses too; videos and playlists sections load from
      `/channels/videos` and `/channels/playlists`) and `video_playlists.rs`
      (`video_playlist_page_content` through `albums::album_layout` and
      `albums::media_table`, which the album page now uses too). Actions:
      `PlayVideos`, `QueueVideos`, `PlayChannel`, `QueueChannel`,
      `PlayVideoPlaylist`, `QueueVideoPlaylist` (`packages/app/native/src/actions.rs`,
      `play_items`/`queue_items`), fetching from `/video-api`
      (`packages/app/native/src/videos.rs`, with the `/channels*` and
      `/video-playlists` routes). Tests: `media.rs` (6), `play_queue.rs`
      (`test_a_queued_video_shows_like_a_track`), `now_playing.rs`
      (`shows_a_playing_video_with_its_thumbnail_and_channel`),
      `playlists.rs` (`test_a_video_has_a_row_like_a_track`,
      `test_videos_are_liked_apart_from_tracks_with_their_id`, ...),
      `playback_sessions.rs` (`the_preview_shows_upcoming_tracks_and_videos`),
      `menus.rs` (`test_video_menu_plays_queues_likes_and_links_to_the_channel`),
      `search.rs` (`video_results_tests`, 6), `channels.rs` (6),
      `video_playlists.rs` (2), the egui layout snapshots
      (`tests/egui_layout.rs`), and the app against a server with a
      `FakeVideoApi` (`packages/app/native/tests/video_pages.rs`: channel
      page and sections, a 130-video playlist page fetched page by page,
      the actions' fetches, liking and unliking a video, bad requests).
- [x] Tauri: replace the `TrackId::{Tidal,Qobuz}(u64)` enum with `MediaRef`
      (string ids). Update the client and ws crates.
      `packages/app/tauri/src-tauri/src/lib.rs`: `TrackId` is gone (and the
      crate's `strum` dependencies with it); the player plugin's entry for an
      item has its `MediaRef` key as its id (`TRACK:LOCAL:17`,
      `VIDEO:API:YouTube:abc`; documented on
      `tauri-plugin-player/src/models.rs` `Track.id`, which Android uses as
      its media id). The client (`moosicbox_app_client`, an empty `init`)
      and ws (`moosicbox_app_ws`, a transport-only WebSocket client) crates
      name no tracks, so they needed no change. Tests:
      `test_convert_item_ids_name_the_kind_and_source` and the
      `convert_item` tests.
- [x] Media-session/OS metadata from `Playable`
      `convert_item` reads the item through `Playable`: title, subtitle as
      the artist (a video's channel), artwork as the cover (`artwork_url`: the
      album cover from the server, or the thumbnail), and duration; a track
      adds its album and number. The desktop (souvlaki) and Android media
      sessions show that entry. Tests: the `convert_item` tests in
      `packages/app/tauri/src-tauri/src/lib.rs`.
- [x] Screenshot baselines re-blessed where row/now-playing visuals change
      (inside the Nix shell, LFS)
      No baseline changes: a track's row, the player bar, the now playing
      page and the play queue render exactly as before (the egui layout
      snapshots, `packages/app/native/ui/tests/snapshots/egui_layout/*.txt`,
      changed only in hrefs and the like button's id, re-blessed with
      `EGUI_LAYOUT_BLESS=1`), and the seeded library has no videos. The
      whole visual suite (`run-visual-suite`, inside
      `nix develop .#egui-visual-test`) matches every baseline: all 27
      `seeded-*` scenarios, the Wayland ones, `settings-disconnected`, the
      `acceptance-*`, `production-template*` and `feedback-example*` ones,
      except `seeded-volume-drag` and `wayland-seeded-volume-drag`, whose
      drag never lowers the volume. They fail the same way on the base
      commit (`b4696fa9c`, run in a separate worktree), so they're not this
      phase's: recorded, not re-blessed.

### Phase 7 deviations

- **"Liked Tracks" keeps its name.** The sidebar link, the page title and
  summaries ("12 tracks") still say tracks: videos are presented as audio
  (M5), and renaming would change every screenshot for no behavioural gain.
  The app's route is `/liked-items?type=&source=&id=` though, since it likes
  either kind.
- **Videos are fetched one by one.** `PlayVideos`/`QueueVideos` ask
  `/video-api/video` for each id: `/video-api/videos?videoIds=` is the
  user's library on a source, which not every source keeps.
- **A channel plays its latest page** (100 videos, newest first); a video
  playlist is loaded whole, page by page, up to 2000 videos.
- **Video menus have no hide, remove or download items**: hiding and the
  library's removal are for music (`HiddenKind`), and downloading videos
  is a later spec. The channel and video playlist pages link back home:
  there is no channels list to go back to.
- **What stays track-only**: an album table's playing mark (the
  `play-track` event), lyrics, and the home page's recently played albums
  (a video has no album).
- **`switchy_http` fix.** Testing likes against a real server showed the
  reqwest-backed request builder's `json` sent no `content-type`, so actix's
  `Json` extractor refused the app's playlist and like requests; it now
  sends `application/json` (`packages/switchy/http/src/lib.rs`, test
  `test_json_body_is_sent_as_json`).

#### Phase 7 Verification Checklist

- [x] `cargo fmt`
      `cargo fmt --all` leaves nothing to change.
- [x] `cargo clippy --all-targets -- -D warnings`
      Clean workspace-wide (exit 0), and per package for
      `moosicbox_app_native_ui`, `moosicbox_app_native`, `moosicbox_app`
      (Tauri), `app-tauri-plugin-player` and `switchy_http`. Tests:
      app_native_ui 232 + 4 (egui layout) + 2, app_native 61 + 6
      (`video_pages`, also with `--features bmux`, with every bmux test
      binary passing), moosicbox_app 10, app_state 61 + 5, switchy_http 31 +
      2 (player-linked binaries with `LD_LIBRARY_PATH` unset, as before).
      Run each package on its own: `video_pages` talks to a real server, so
      it fails ("EOF while parsing a value") when one `cargo test` also
      builds `switchy_http` with its default `simulator` feature (for
      example `-p moosicbox_app_native -p switchy_http`), which unifies the
      app's HTTP client into the no-op simulator. The test now checks for
      that first (`assert_server_is_reachable`: a probe route the server
      answers with a known body) and fails saying so, with the command to
      run it alone (checked with `--features switchy/http-simulator`).
- [x] clippier feature matrix for app crates passes
      Every feature `clippier features` lists for the app crates
      (`moosicbox_app_native_ui`, `moosicbox_app_models`,
      `moosicbox_app_state`, `moosicbox_app_client`, `moosicbox_app_ws`,
      `app-tauri-plugin-player`, `moosicbox_app_native`, `moosicbox_app`)
      builds alone, as CI's run-matrix does: `cargo clippy --all-targets
      --no-default-features --features fail-on-warnings[,<feature>]`, 100
      runs (`asio` and `android` excluded: the CI transform filters `asio`,
      and `android` needs the Android target). 41 failed at first, none from
      this phase (`AudioFormat` matches in `playback_quality.rs` and
      `formatting.rs` that couldn't cover formats another crate enables, an
      unused `async` without a canvas in `events.rs`, and the Tauri app's
      unused `LOG_LAYER` with `tauri-logger`); fixed, all 100 pass.
- [x] Manual: queue a track and a video, play, seek, skip, and restore the session after restart
      Done on 2026-12-07 with YouTube as the video source (`spec/youtube/`),
      against a debug server (`cargo server:debug`'s features, sqlite, its
      own `HOME`, yt-dlp 2026.11.23 from the flake) driven over its
      WebSocket and HTTP API as a client drives it: a scanned local FLAC
      track and "Big Buck Bunny" (`YE7VzlLtp-4`) queued in one session
      (`CREATE_SESSION` with both `ApiMediaItem`s) on an audio zone of the
      server's own output, volume 0. Played: the track from 5 s (the
      session's seek advanced 5 → 9 s, a `playback: session 1` pipeline
      `RUNNING`); seeked to 30 s (→ 33 s); skipped to the video (position 1,
      the player resolved it ahead through `/files/media/prefetch`, then
      played it: 0 → 10 s); seeked the video to 300 s (→ 308 s); paused.
      Restarted the server: `/session/session?sessionId=1` came back with the
      same queue (`TRACK 1`, `VIDEO YE7VzlLtp-4`), position 1, seek and
      volume, and `playing: true` resumed the video where it was ("Resuming
      playback from position"). The check found three bugs in playing on
      the server's own outputs, none of them in the media layer and all
      already on master, fixed with tests:
      * `get_session_audio_zone` joined the config database's
        `audio_zones` inside the library database, so the server's zone
        player panicked on every update ("no such table: audio_zones"): the
        zone id is now read from the library database and the zone from the
        config database (`packages/session/src/lib.rs`, `db.rs`,
        `packages/server/src/players/local.rs`; tests
        `packages/session/tests/audio_zone.rs`).
      * The server's own player (`PlayerSource::Local`) sent no
        `moosicbox-profile`, so `/files/media` and the prefetch answered
        400: `get_media_url`/`prefetch_media` take the playback's profile
        and send it unless the source names one (`packages/player/src/lib.rs`,
        `session.rs`, `local.rs`, `packages/upnp/src/player.rs`; test
        `the_profile_played_in_is_sent_with_the_servers_media_requests`).
      * `init_from_session` seeded a new server player with the update's
        `playing`, so the update after it found nothing to start (a zone
        session's first play, and resuming after a restart): a new player
        starts not playing, with the stored progress while the update stays
        on its item (tests `a_server_player_made_for_*`).

## Final Audit (2026-12-07)

Every checkbox was checked against the code, and the branch rebased onto
`origin/master` (no merge commits). `cargo fmt --all -- --check` and
`cargo clippy --all-targets -- -D warnings` (inside `nix develop`) pass
workspace-wide. Tests pass per package (`files`, `player`, `session`, `upnp`,
`server`, `youtube`, `app_native`, `app_native_ui`, `downloader`,
`media_api`, `media_models`, `playlist`, `library`, `audio_pipeline`,
`backup`, `app_ws`), run each on its own with `LD_LIBRARY_PATH` unset. A
single workspace-wide `cargo test` is not a valid run here: unifying every
crate's features turns on the `switchy` simulators (async runtime, network,
filesystem) for crates whose tests need real I/O, so about 30 test binaries
fail or hang that pass alone (and `clippier`/`hyperchad` tests this branch
doesn't touch fail the same way).

## Success Criteria

- No playback, queue, or serving path is typed as `Track` where any media
  should be accepted
- A fake video source plays end to end (audio-only) in every client
- Legacy DBs migrate losslessly (fixture tests)
- Adding a third media kind is purely additive (documented walkthrough in the
  architecture doc: "Adding a media kind")

## Risks

- **Migration of stored JSON**: mitigated with fixture-driven tests from real
  rows and a backup step (`moosicbox_backup`) before migrating
- **Scope creep across ~30 crates**: phases keep the workspace building. Each
  phase lands as its own logical commits.
- **Clients drifting**: the hard break means one series. Clippier matrix and
  manual queue/session checks gate completion.
