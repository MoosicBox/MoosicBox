# YouTube Provider - Execution Plan

## Executive Summary

Replace the broken `packages/yt` with `moosicbox_youtube`, a `VideoApi`
provider. It uses a native InnerTube client for metadata, search, and browse,
and a pluggable `StreamExtractor` (yt-dlp first) for streams. Auth and yt-dlp
provisioning are fully configurable. The first milestone covers search, browse,
play, library and favorites, and download, all with audio-only presentation.

**Current Status:** 🔴 **Not Started** - Specification phase (blocked on `spec/media/` Phases 1–6)

**Completion Estimate:** ~0% complete

## Status Legend

- 🔴 **Critical** - Blocks core functionality
- 🟡 **Important** - Affects user experience or API design
- 🟢 **Minor** - Nice-to-have or polish items
- ✅ **Complete** - Fully implemented and validated
- 🟡 **In Progress** - Currently being worked on
- ❌ **Blocked** - Waiting on dependencies or design decisions

## Design Decisions (RESOLVED)

### Y1. Extractor trait, yt-dlp first; native InnerTube for metadata ✅

- **Rationale**: signature/n-param deciphering, PO tokens, and SABR change
  constantly. yt-dlp absorbs that churn. Browsing natively avoids a process
  spawn per page.
- **Alternatives**: native-only (maintenance treadmill), rustypipe (external
  cadence), yt-dlp for everything (slow browsing, weak paging)

### Y2. All auth modes, configurable ✅

- **Decision**: Anonymous, Cookies (paste/upload), Cookies-from-browser, and
  OAuth device flow (experimental), plus PO-token config

### Y3. yt-dlp provisioning, all options configurable ✅

- **Decision**: System PATH (default), explicit path, Nix flake, and managed
  download with checksum verification and optional auto-update

### Y4. Delete `packages/yt`; one `youtube` crate ✅

- **Decision**: remove the crate, its features, its routes, and the
  `yt_config` table. YouTube Music comes later as a second `ApiSource` in
  `moosicbox_youtube`.

### Y5. Server always proxies media bytes ✅

- **Rationale**: googlevideo URLs are IP-bound and expire. Proxying also lets
  the audio pipeline transcode to the client's `PlaybackQuality`.

### Y6. MVP scope ✅

- **Decision**: search, browse channels and playlists, play, library and
  favorites (with account sync when signed in), and download (audio-only
  extraction). Presentation is audio-only.

## Phase 0: Spikes and Fixtures 🔴 **NOT STARTED**

- [ ] Capture InnerTube fixtures (WEB client): search (all/video/channel/playlist
      filters plus continuation), browse channel (home, videos, playlists tabs
      plus continuation), browse playlist (plus continuation), next, player
      (metadata), and authenticated library/guide. Store under
      `packages/youtube/tests/fixtures/innertube/`.
- [ ] Capture `yt-dlp -J` fixtures: normal, age-restricted, live, premiere,
      members-only, bot-check error, and region-locked
- [ ] Measure: URL lifetime, IP binding, Range behavior, throttling (chunk size
      that avoids it), and yt-dlp resolve latency. Record the numbers here.
- [ ] Verify Opus/WebM and AAC/MP4 (itag 251/140) decode and seek through the
      audio pipeline over `HttpRangeSource`. Reuses the `spec/media/` Phase 0
      spike.

## Phase 1: Remove `packages/yt` 🔴 **NOT STARTED**

- [ ] Delete `packages/yt`. Remove the `yt` and `yt-api` features and deps from
      the root `Cargo.toml` (members, default-members, workspace deps) and
      from `server`, `moosicbox`, `app/native` (+bundled), `app/state`, and
      `app/tauri`.
- [ ] Remove registrations: `server/src/lib.rs`, `profiles_event.rs`,
      `api/openapi.rs`, `app/native/src/lib.rs`
- [ ] Migration dropping `yt_config` (sqlite + postgres)

#### Phase 1 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test`
- [ ] `cargo machete`
- [ ] `rg -i '\byt\b|moosicbox_yt|yt-api' --type rust --type toml` is clean

## Phase 2: Crate Skeleton, Models, Config 🔴 **NOT STARTED**

- [ ] Create `moosicbox_youtube_models` and `moosicbox_youtube`: clippy
      header, `fail-on-warnings`, features `api`, `db`, `openapi`, and
      `ytdlp`, all workspace deps
- [ ] `API_SOURCE = ApiSource::register("Youtube", "YouTube")`
- [ ] `YoutubeConfig` (auth mode, cookies, PO token, preferred audio format,
      provisioning, pacing/concurrency) with config-file, env, and DB layering
- [ ] `youtube_config` migrations and `db` module, with tests against sqlite

#### Phase 2 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -p moosicbox_youtube -p moosicbox_youtube_models -- -D warnings`
- [ ] `cargo test -p moosicbox_youtube -p moosicbox_youtube_models`

## Phase 3: InnerTube Client 🔴 **NOT STARTED**

- [ ] Client context (WEB clientName and version, hl/gl, visitorData
      bootstrap and persistence), plus SAPISIDHASH auth header when cookies
      are present
- [ ] Endpoints: search (with filter params), browse (channel tabs, playlist),
      next, player (metadata only), and the authed library feeds (liked,
      subscriptions, user playlists)
- [ ] Renderer parsing → models (`videoRenderer`, `lockupViewModel`,
      `channelRenderer`, `playlistRenderer`, grid and rich items,
      continuations). Unknown renderers are skipped with a debug log, never a
      failure.
- [ ] Continuation paging mapped to `PagingResponse`
- [ ] Pacing: configurable rate limit and retry with backoff on 429
- [ ] Tests: every Phase 0 fixture parses into expected snapshots. Unknown
      renderer tolerance. 429 retry under `switchy_time`.

#### Phase 3 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -p moosicbox_youtube -- -D warnings`
- [ ] `cargo test -p moosicbox_youtube`

## Phase 4: StreamExtractor and yt-dlp Backend 🔴 **NOT STARTED**

- [ ] `StreamExtractor` trait, `ExtractedVideo`/`ExtractedFormat` →
      `StreamFormat` mapping (container, audio, and video info)
- [ ] `YtDlpRunner` trait plus the real process runner (timeout, bounded
      concurrency, stderr classification into `ExtractError` variants:
      NotFound, BotCheck, AgeRestricted, Unavailable, Outdated, Timeout)
- [ ] Cookies and PO-token plumbing into args. Cookie files are written to a
      private temp file per invocation and removed afterwards.
- [ ] Format selection (pure fn) per `MediaQualityRequest` and the
      preferred-format setting
- [ ] Resolved-stream cache honoring `expires_at`, and invalidation on 403
- [ ] Tests: fixture-driven selection table, error classification, cache
      expiry under simulated time

#### Phase 4 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -p moosicbox_youtube -- -D warnings`
- [ ] `cargo test -p moosicbox_youtube`

## Phase 5: yt-dlp Provisioning 🔴 **NOT STARTED**

- [ ] `System`, `Path`, and `Managed{channel, auto_update, interval}`
- [ ] Managed: platform asset selection, download via `switchy_http`,
      `SHA2-256SUMS` verification, atomic swap, version probe
      (`--version`), and a background update task
- [ ] Nix: add `yt-dlp` to the flake devShell and wrap the server package's PATH
- [ ] `/youtube/status` (extractor availability, version, auth state) and
      `/youtube/provisioning` (get and set)
- [ ] Tests: checksum mismatch rejected, interrupted download leaves the old
      binary intact, update interval logic

#### Phase 5 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -p moosicbox_youtube -- -D warnings`
- [ ] `cargo test -p moosicbox_youtube`
- [ ] `nix develop -c yt-dlp --version`

## Phase 6: Auth Modes 🔴 **NOT STARTED**

- [ ] `ApiAuth` for the YouTube source exposing the configured mode:
      `Secret`/form (cookies paste or upload), Poll (OAuth device flow,
      experimental flag), or none
- [ ] Cookies-from-browser option (local server only), validated against
      yt-dlp's supported browsers
- [ ] Encrypted-at-rest cookie storage. Logout clears credentials.
- [ ] PO-token config (`None | Static | ProviderUrl`)
- [ ] Tests: each mode's persistence round-trip, header generation
      (SAPISIDHASH), logout

#### Phase 6 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -p moosicbox_youtube -- -D warnings`
- [ ] `cargo test -p moosicbox_youtube`

## Phase 7: `VideoApi` Implementation 🔴 **NOT STARTED**

- [ ] `video(s)`, `channel`, `channel_videos`, `channel_playlists`,
      `video_playlist`, `video_playlist_items`, and `search`
- [ ] `video_source` (extractor → `MediaStreamSource::RemoteUrl` or
      `Segmented`, with headers and `expires_at`), and `video_size` (filesize
      or content-length)
- [ ] `add/remove_video|channel|playlist` → library via `api_sources`
- [ ] Account sync (when authed): liked videos → favorites, subscriptions →
      channels, user playlists → video playlists. Manual trigger endpoint plus
      optional periodic sync.
- [ ] `cached()` wrapper
- [ ] Tests with fake InnerTube (`switchy_http` test server) and fake runner

#### Phase 7 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -p moosicbox_youtube -- -D warnings`
- [ ] `cargo test -p moosicbox_youtube`

## Phase 8: Server and App Wiring 🔴 **NOT STARTED**

- [ ] Features `youtube` and `youtube-api` in server, moosicbox,
      app/native(+bundled), app/state, and app/tauri. Add them to
      `all-sources`.
- [ ] Registration, `MediaApis` insert in `profiles_event.rs`, the `/youtube`
      scope, OpenAPI
- [ ] Config-file credentials support (`config/src/file.rs`)

#### Phase 8 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] clippier feature matrix passes

## Phase 9: Playback Through the Server 🔴 **NOT STARTED**

- [ ] `/files/media` passthrough for YouTube `RemoteUrl`: chunked Range
      fetching (chunk size from the Phase 0 measurement), client Range
      support, correct `audio/webm` and `audio/mp4` content types
- [ ] Transcode path via the audio pipeline to the requested `PlaybackQuality`
      (UPnP always receives its requested format)
- [ ] Re-resolve and resume at byte offset on 403 or expiry mid-stream
- [ ] Next-item prefetch-resolve in the player and session
- [ ] Tests: fake googlevideo server covering Range, a 403 mid-stream, and
      seeking. Passthrough vs transcode.

#### Phase 9 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test -p moosicbox_files -p moosicbox_player -p moosicbox_youtube`

## Phase 10: Downloads (audio-only extraction) 🔴 **NOT STARTED**

- [ ] Downloader for `Video`: select an audio-only format. Remux
      Opus/WebM → Ogg Opus (`.opus`, packet copy via pipeline Ogg writer) and
      keep AAC/MP4 as `.m4a`.
- [ ] Tags: title, channel as artist, upload date, thumbnail as cover. Files are
      stored under a channel-based path layout.
- [ ] The downloaded file links back to the library `videos` row (local origin)
- [ ] Tests: remux produces a valid decodable Ogg Opus. Tags present.

#### Phase 10 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test -p moosicbox_downloader -p moosicbox_youtube`

## Phase 11: UI (audio-only presentation) 🔴 **NOT STARTED**

- [ ] Settings: YouTube section with auth mode selector, cookies paste or
      upload, OAuth poll, PO-token config, yt-dlp provisioning and status
      (version, update now), preferred audio format
- [ ] Search: Videos, Channels, and Playlists sections
- [ ] Channel page (uploads plus playlists, paged), playlist page (paged),
      video rows with thumbnail, channel, duration, and published date
- [ ] Add to library, favorite, and download actions. "YouTube Opus 160k"
      style quality label in `formatting.rs`.
- [ ] Replace the "Sign in to Tidal or Qobuz" copy with source-generic text
- [ ] Screenshot baselines for the new pages (inside the Nix shell, LFS)

#### Phase 11 Verification Checklist

- [ ] `cargo fmt`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] Screenshot tests pass
- [ ] Manual end to end: anonymous search → play → seek → add to favorites →
      download; cookies mode → liked sync

## Phase 12: Live Smoke Tests and Docs 🔴 **NOT STARTED**

- [ ] `#[ignore]`d live tests: search, channel browse, resolve plus the first
      10s of decode
- [ ] Nightly CI job (optional, allowed to fail) running the live tests
- [ ] README for both crates (full version numbers), settings docs, and
      troubleshooting (bot checks, PO tokens, outdated yt-dlp)

## Future Work (out of scope)

- Native Rust `StreamExtractor` (InnerTube `player` + rquickjs decipher + PO token)
- YouTube Music mode (`MusicApi`, `WEB_REMIX`) as source `YoutubeMusic`
- Video playback and rendering (separate spec), full-video downloads
- Live streams and premieres, SponsorBlock, chapters, captions as lyrics

## Success Criteria

- An anonymous user can search, browse, play (with seeking), favorite, and
  download YouTube audio in the native app, Tauri app, and UPnP
- A cookies-authenticated user sees liked videos, subscriptions, and playlists
  synced
- yt-dlp missing or outdated is reported clearly, and managed mode recovers
  automatically
- No `packages/yt` remnants
