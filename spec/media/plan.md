# Media Model - Execution Plan

## Executive Summary

Introduce a media layer (`MediaItem = Track | Video`) above the existing music
model so that MoosicBox can play non-music media, starting with YouTube videos
(see `spec/youtube/`). Stream descriptions become container-aware and
video-capable. This is a hard break on the wire and in the DB, with every
in-repo client updated in lockstep. Presentation stays audio-only.

**Current Status:** 🔴 **Not Started** - Specification phase

**Completion Estimate:** ~0% complete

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

## Phase 0: Audit and Characterization 🔴 **NOT STARTED**

- [ ] Inventory every use of `Track`, `ApiTrack`, `TrackSource`,
      `TrackApiSource`, `TrackAudioQuality`, `TrackOrId`, and `/files/track` in
      playback/queue/serving paths. Record it in `spec/media/inventory.md`, with
      each site classified as *catalog* (stays Track) or *playable*
      (becomes MediaItem).
- [ ] Capture fixtures of current wire JSON (session update, WS session
      events, `/files/track/info`) and DB rows (session_playlist_tracks,
      playlist_tracks, liked_tracks, play_history) for the migration tests.
- [ ] Spike: Opus-in-WebM and AAC-in-MP4 (with a video track present) through
      the current symphonia demuxer and `moosicbox_opus`. Record decode and
      seek results.

#### Phase 0 Verification Checklist

- [ ] Inventory reviewed, each site classified
- [ ] Fixtures committed under `packages/media/models/tests/fixtures/`
- [ ] Spike findings recorded here

## Phase 1: `moosicbox_video_models` and `moosicbox_media_models` 🔴 **NOT STARTED**

- [ ] Create both crates: clippy header, `fail-on-warnings`, `openapi` and
      `db` features, workspace deps
- [ ] Video types (`Video`, `Channel`, `VideoPlaylist`, `Api*`, `VideoOrId`,
      `Thumbnail`, `ChannelRef`) with `ToValueType` DB conversions behind `db`
- [ ] Media types (`MediaItem`, `ApiMediaItem`, `MediaKind`, `MediaRef`,
      `MediaOrigin`, `Playable` impls for Track and Video, `StreamFormat` and
      codec/container enums, `MediaQualityRequest`)
- [ ] `ContainerFormat` ↔ extension and MIME helpers, replacing
      `from_extension_to_audio_format` for source description
- [ ] Tests: serde tagging snapshots, `Playable` behavior, MIME and extension
      tables

#### Phase 1 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -p moosicbox_video_models -p moosicbox_media_models -- -D warnings`
- [ ] `cargo test -p moosicbox_video_models -p moosicbox_media_models`
- [ ] `cargo machete`

## Phase 2: Stream Sources and Quality Requests 🔴 **NOT STARTED**

- [ ] `TrackSource` → `MediaStreamSource` with `StreamFormat`, `MediaRef`, and
      `expires_at`
- [ ] `TrackAudioQuality` → `MediaQualityRequest` / `AudioQualityTier`.
      Update Tidal and Qobuz quality mapping.
- [ ] `MusicApi::track_source` → `media_source`, `track_size` → `media_size`.
      Update library, tidal, qobuz, and remote_library impls.
- [ ] `files`: `stream_format_to_content_type`. The track-source cache honors
      `expires_at`.
- [ ] Demuxer: `select_track` picks the default audio track among mixed tracks.
      Container-based probe hints (`session.rs` `extension()` replaced).
- [ ] Downloader: extension and tagging by container
- [ ] Tests: the mixed audio+video fixture plays and seeks. Downloader
      extension per container.

#### Phase 2 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test` (all packages)
- [ ] `cargo machete`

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
