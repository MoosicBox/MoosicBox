# YouTube Provider - Execution Plan

## Executive Summary

Replace the broken `packages/yt` with `moosicbox_youtube`, a `VideoApi`
provider. It uses a native InnerTube client for metadata, search, and browse,
and a pluggable `StreamExtractor` (yt-dlp first) for streams. Auth and yt-dlp
provisioning are fully configurable. The first milestone covers search, browse,
play, library and favorites, and download, all with audio-only presentation.

Phases 13–17 ("Seamless Sign-In") make signing in close to one click and
keep the session alive: a phone sign-in (the TV device flow, shown as a QR
code and the code) leads the settings, with the `TVHTML5` client taking a
token `WEB` refuses; browsers signed in to YouTube are found on the server's
computer or the app's and used with one click; rotated cookies are saved back
and a dead session flips the profile to "needs reconnect", shown as a banner
in the app. Google rejects its sign-in page in a webview (Phase 16), so no
embedded sign-in window ships.

Phases 18–23 ("Browsing, Video Page, and Downloads Polish") serve all
artwork through the server, open a video's own page from its title (with
chapters, a linked description, related videos and a Download button), give
channels real tabs, sorts, search and infinite scroll, make downloading
obvious (a button on every row and page, a toast, per-item state, the
Downloads page with real sizes, Library → Videos → Downloaded playing the
local file), and cover all of it in the visual suite and live. A
completeness audit (2026-12-08, below) walked the whole flow against the
real YouTube in the native app and on Android and fixed what it found.

**Current Status:** 🟡 **In Progress** - Phases 0 through 10, 12, 13, 15,
16, and 18 through 22 complete (16 rejected the webview, as S3 allows);
Phases 11, 14, 17, and 23 implemented and audited end to end ("Seamless
Sign-In Audit" 2026-12-07 and "Browsing Completeness Audit" 2026-12-08
below). What remains are manual checks for the user: the cookies-mode part
of Phase 11's, approving a phone sign-in (Phases 14 and 17), using a
browser signed in to YouTube (Phase 17), and the browsing flow on their own
machine (Phase 23)

**Completion Estimate:** ~98% complete (code complete; the manual checks
wait for the user)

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

## Phase 0: Spikes and Fixtures ✅ **COMPLETE**

- [x] Capture InnerTube fixtures (WEB client): search (all/video/channel/playlist
      filters plus continuation), browse channel (home, videos, playlists tabs
      plus continuation), browse playlist (plus continuation), next, player
      (metadata), and authenticated library/guide. Store under
      `packages/youtube/tests/fixtures/innertube/`.
    - PROOF: 30 files in `packages/youtube/tests/fixtures/innertube/`:
      `search_{all,videos,channels,playlists}.json` and their
      `_continuation.json`, `search_live.json`,
      `browse_channel_{home,videos,playlists}.json`,
      `browse_channel_{videos,playlists}_continuation.json` (the playlists one
      is a last page, no token), `browse_playlist.json` (+ `_continuation`),
      `next.json`, `next_playlist.json`, `player.json` (OK) plus
      `player_{reload_required,age_restricted,members_only,region_locked,live,upcoming}.json`,
      `guide_anonymous.json`, and the anonymous account feeds
      `browse_{library,subscriptions,liked,playlist_aggregation}_anonymous.json`.
    - PROOF: `packages/youtube/tests/fixtures/capture.sh` reproduces them
      (`scrub.py` scrubs visitorData and the public IP, empties ad payloads,
      and cuts long item lists, keeping every renderer kind and the
      continuation item); `README.md` lists every file, its request, and what
      it shows.
    - Deviation: the **authenticated** library and guide fixtures are not
      captured. No account cookies were available for this phase. README
      "Authenticated fixtures (to be captured)" lists the six files, their
      requests, and the shapes Phase 3 parses them as (derived from the public
      shapes they share: `VLLL`/`VLWL` are playlist browses, `FEchannels` is a
      `channelRenderer` shelf, `FEplaylist_aggregation` is a rich grid of
      playlist `lockupViewModel`s, the signed-in guide adds
      `guideSubscriptionsSectionRenderer`). The anonymous responses to the same
      requests are captured, so "not signed in" handling is fixture-tested.
- [x] Capture `yt-dlp -J` fixtures: normal, age-restricted, live, premiere,
      members-only, bot-check error, and region-locked
    - PROOF: `packages/youtube/tests/fixtures/ytdlp/` with `cases.json`
      (video id, exit code, stdout or stderr file per case): `normal`,
      `short`, `age_restricted_embeddable`, `audio_only_hls`, `smpte_bars`,
      `live` (exit 0, JSON) and `age_restricted`, `upcoming`, `members_only`,
      `region_locked`, `removed`, `not_found`, `bot_check` (exit 1, stderr).
      Captured with yt-dlp 2026.11.23 (`ytdlp_fixtures.py` scrubs the IP and
      empties `automatic_captions`).
    - Deviation: `bot_check.stderr` is **synthesized**: YouTube never
      bot-checked the capturing IP. It is the captured `age_restricted.stderr`
      with YouTube's "Sign in to confirm you’re not a bot." reason, which
      yt-dlp formats the same way (`cases.json` marks it `"captured": false`).
    - Note: `upcoming` is a scheduled live stream; a premiere fails with the
      same "This live event will begin in …" error.
    - Note: age-restricted videos split in two. Embeddable ones
      (`HtVdAasjOgU`) extract anonymously with `age_limit: 18` and
      `availability: needs_auth`; others (`Tq92D6wQ1mg`) fail with "Sign in to
      confirm your age". The provider has to handle both.
- [x] Measure: URL lifetime, IP binding, Range behavior, throttling (chunk size
      that avoids it), and yt-dlp resolve latency. Record the numbers here.
    - PROOF: "Phase 0 measurements" below.
- [x] Verify Opus/WebM and AAC/MP4 (itag 251/140) decode and seek through the
      audio pipeline over `HttpRangeSource`. Reuses the `spec/media/` Phase 0
      spike.
    - PROOF: `packages/audio_decoder/tests/youtube_formats.rs` (4 tests at the
      time; 5 after the flip below,
      `cargo test -p moosicbox_audio_decoder --features opus,aac --test
      youtube_formats`) over the real googlevideo bytes in
      `packages/youtube/tests/fixtures/media/`, served by a fetcher that
      answers ranges like googlevideo: itag 140 decodes in full (340 992
      frames, FFmpeg's count), seeks to the exact frame, and seeks back across
      fragments with a new range request at the sample's byte offset
      (1 137 664 frames, landing at 220 500 for 5 s); itag 251 is still
      rejected by `moosicbox_opus` ("Opus channel positions do not match
      header", the spec/media Phase 0 finding).
    - Experiment (not committed; spec/media Phase 2 owns the fix): with
      `opus_channel_order` accepting `Channels::Discrete(n)` when `n` is the
      head's channel count, real itag 251 decodes over `HttpRangeSource`
      (150 s video: 7 205 760 frames; FFmpeg trims pre-skip and padding to
      7 204 502) and seeks with range requests found through the WebM Cues.
      Two findings for spec/media Phase 2 and Phase 9 below.
    - Flipped after rebasing onto spec/media Phase 2 (which taught
      `moosicbox_opus` `Channels::Discrete`): `itag_251_decodes_in_full_over_http`
      (369 600 frames with pre-skip and padding kept; FFmpeg trims to 368 919,
      one open-ended request) and `itag_251_seeks_to_the_cue_point_over_http`.
      The seek reports landing at 4 s but this one-cluster file decodes from
      the start (plus one pre-roll packet), so the Cue-accuracy finding below
      still holds; Phase 9 owns making WebM seeks frame-accurate.

### Phase 0 measurements

Captured 2026-12-06 from one US residential IPv4 address (no IPv6), WEB
client `2.20261203.03.00`.

**yt-dlp version matters.** nixpkgs' registry pin, yt-dlp **2026.06.09**,
still extracts (`-J` exits 0 with plausible formats, `c=ANDROID_VR` URLs), but
googlevideo then serves only about the first minute: itag 251 bytes up to
~1.09 MB (~66 s of audio) and itag 137 up to ~14 MiB (~58 s); every range
beyond that, and yt-dlp's own download, gets `403`. **2026.11.23** (nixos
unstable) gets `c=TVHTML5` URLs that serve the whole file. Consequences:

- `-J` succeeding doesn't prove the extractor is current. Phase 4/9: a `403`
  that survives one re-resolve is reported as "extractor possibly outdated"
  (`ExtractError::Outdated` surfaced in `/youtube/status`), not retried
  forever.
- Phase 5: the flake must not take yt-dlp from an old nixpkgs pin, and
  `Managed` with auto-update is the robust choice.
- yt-dlp needs a JavaScript runtime for YouTube's signature and `n`
  challenges (nixpkgs wraps it with Deno and `yt-dlp-ejs`). Phase 5's managed
  download must check for (or provide) one, and `status()` reports it missing.

| What | Measured |
| --- | --- |
| URL lifetime | `expire` = issue time + 21 600 s (6 h) on every format; `streamingData.expiresInSeconds` is 21 540. A URL still served full ranges 29 min after issue. Changing `expire` by 1 → `403`. |
| IP binding | Every URL carries `ip=<resolver's IPv4>` and lists it in `sparams`; changing it → `403`. A second egress IP wasn't available, so cross-IP use wasn't tried directly; the signature covers it, and Y5 (server proxies) stands. Removing `n` → `403`. |
| Range | `Range: bytes=a-b` → `206` with `Content-Range: bytes a-b/len`; open-ended `bytes=a-` → `206`; past the end → `416` with `Content-Range: bytes */len`; no `Range` → `200`. The `&range=a-b` query parameter → `200` with just those bytes. `HEAD` → `200` with `Content-Length` (it was `403` for the outdated version's URLs). A blank `User-Agent` works; yt-dlp's `http_headers` aren't required. |
| Throttling | A request for at most ~11 MiB arrives at full speed (11 MiB: 0.28 s, ~40 MB/s; 1 MiB: 0.15 s). Anything larger (12 MiB, 16, 20, 30, open-ended, or no `Range`) is paced at ~2× the format's bitrate: ~500 KB/s for itag 137 (250 KB/s), ~33 KB/s for the whole 2.4 MB itag 251 without `Range` (75 s). Ranged requests of ≤ 10 MiB are never throttled; yt-dlp reports `downloader_options.http_chunk_size` = 10 485 760. **Phase 9 chunk size: 10 MiB bounded ranges.** |
| yt-dlp resolve latency | 2026.11.23, `-J`: 3.65–3.95 s for a VOD (3 runs, includes the JS challenge), 3.4 s for a 19 s video, 2.7 s live, 2.3–3.2 s for error cases. 2026.06.09: 2.5–2.7 s (no JS challenge). |
| InnerTube latency | 0.06–0.9 s per call (search 0.6–0.9 s, browse 0.2–0.7 s, player 0.1–0.3 s). No `429` in ~80 anonymous calls over ~40 minutes. |

**Findings for later phases:**

- **WEB `player` is metadata-only.** With a `signatureTimestamp` it returns
  `OK` with `streamingData`, but no format has a `url` or `signatureCipher`,
  only `serverAbrStreamingUrl` (SABR). Without one it is `UNPLAYABLE` "The
  page needs to be reloaded." with full `videoDetails`. Phase 3's `player`
  call is for metadata either way; streams come from the extractor (Y1).
- **Renderers moved to view models** (Phase 3): playlist items (browse and
  search), channel videos (`richItemRenderer` → `lockupViewModel`), channel
  playlists, and related videos are all `lockupViewModel`. There are no
  `playlistRenderer` or `playlistVideoRenderer` items in any capture.
  Playlist continuations are `continuationItemViewModel` with the token at
  `continuationCommand.innertubeCommand.continuationCommand.token`; search
  and channel tabs still use `continuationItemRenderer`. Search continuations
  arrive in `onResponseReceivedCommands`, browse continuations in
  `onResponseReceivedActions`. Region locks show as "Video unavailable" with
  `availableCountries` lacking the client's country.
- **`HttpRangeSource` only makes open-ended requests** (`bytes=N-`). Against
  googlevideo that is throttled to ~2× real time for any format over
  ~11 MiB (a long video's audio, any video format). Phase 9 needs a fetcher
  that requests bounded ≤ 10 MiB ranges back to back.
- **WebM seeks are Cue-accurate, not frame-accurate** (spec/media Phase 2,
  Phase 9): with the Opus experiment above, a seek to 30 s in itag 251
  reported landing at 30 s but decoded from ~20 s (the Cue point before it),
  and a seek to 2 s in the short fixture decoded from the start. The demuxer
  or decoder has to discard packets before the target. MP4 seeks were exact.
- **A seek past the end fails the pipeline** ("requested seek timestamp is
  out-of-range for stream", both formats), and a further seek on the failed
  pipeline never resolves. Phase 9 clamps seeks to the known duration; the
  hang belongs to the pipeline's seek handling.
- yt-dlp's default `FixupM4a` remuxes DASH `.m4a`; the fixtures and the
  server's passthrough use the raw bytes (`--fixup never`).

#### Phase 0 Verification Checklist

- [x] Fixtures committed under `packages/youtube/tests/fixtures/`
      (`innertube/`, `ytdlp/`, `media/`, `README.md`, `capture.sh`)
- [x] Measurements recorded above
- [x] `cargo fmt`
- [x] `cargo clippy -p moosicbox_audio_decoder --all-targets --features opus,aac,fail-on-warnings -- -D warnings`
      Clean.
- [x] `cargo test -p moosicbox_audio_decoder --features opus,aac --test youtube_formats --test video_containers --test remote_decode`
      4 + 5 + 3 tests pass.

## Phase 1: Remove `packages/yt` ✅ **COMPLETE**

- [x] Delete `packages/yt`. Remove the `yt` and `yt-api` features and deps from
      the root `Cargo.toml` (members, default-members, workspace deps) and
      from `server`, `moosicbox`, `app/native` (+bundled), `app/state`, and
      `app/tauri`.
    - PROOF: `packages/yt/` deleted (git rm). Root `Cargo.toml` lost both
      `packages/yt` entries and the `moosicbox_yt` workspace dep;
      `Cargo.lock` no longer lists `moosicbox_yt`.
    - PROOF: `packages/server/Cargo.toml` (dep, `fail-on-warnings`, `scan`,
      `all-sources`, `yt`, `app-apis`/`yt-api`, `openapi`),
      `packages/moosicbox/Cargo.toml` (dep, `fail-on-warnings`, `all-sources`,
      `yt`, `scan`), `packages/app/native/Cargo.toml` (`all-sources`, `yt`),
      `packages/app/native/bundled/Cargo.toml`, `packages/app/state/Cargo.toml`,
      `packages/app/tauri/src-tauri/Cargo.toml`. No `.github` workflow,
      `clippier.toml`, or nix file referenced the crate or features.
    - PROOF (docs): `README.md`, `packages/README.md`,
      `packages/moosicbox/README.md`, `packages/server/README.md`,
      `packages/app/native/bundled/README.md`, `packages/app/state/README.md`,
      `packages/app/tauri/src-tauri/README.md`,
      `packages/library/models/README.md`; crate docs in
      `packages/server/src/lib.rs` and `packages/app/state/src/lib.rs`.
    - PROOF (verification follow-up): the remaining "YouTube Music"
      mentions are gone from `packages/app/native/README.md`, the slim
      feature comment in `packages/server/Cargo.toml`, and the crate docs in
      `packages/moosicbox/src/lib.rs`, `packages/server/src/lib.rs`,
      `packages/server/src/events/profiles_event.rs`, and
      `packages/app/tauri/src-tauri/src/lib.rs`. The never-populated
      `ApiLibraryArtist::yt_id` field in `packages/library/models/src/lib.rs`
      is removed too. Nothing read or wrote it.
- [x] Remove registrations: `server/src/lib.rs`, `profiles_event.rs`,
      `api/openapi.rs`, `app/native/src/lib.rs`
    - PROOF: `packages/server/src/lib.rs` (`ApiSource::register("Yt", ...)`
      and the `/yt` service scope), `packages/server/src/events/profiles_event.rs`
      (`AddProfileError::YtConfig` and the `YtMusicApi` insert),
      `packages/server/src/api/openapi.rs` (`/yt` nest),
      `packages/app/native/src/lib.rs` (`register_api_sources` `Yt` entry),
      `packages/moosicbox/src/lib.rs` (`pub use moosicbox_yt as yt`).
      `packages/app/native/src/new_releases.rs` test used a `Yt` source as a
      generic third service; it now registers `Other` instead.
- [x] Migration dropping `yt_config` (sqlite + postgres)
    - PROOF: `packages/schema/migrations/server/library/{sqlite,postgres}/2026-12-06-120000_drop_yt_config_table/`
      (`up.sql` drops the table if it exists; `down.sql` recreates the
      original 2024-07-10 shape).
    - PROOF (tests): `packages/schema/src/lib.rs`
      `sqlite_tests::test_yt_config_table_is_dropped` and
      `postgres_tests::yt_config_table_is_dropped` (table exists with a row
      before, is gone after, re-run is a no-op, `down` restores an empty
      table, `up` drops it again). The postgres test ran against a local
      PostgreSQL 18 via `POSTGRES_TEST_URL`.
    - Note: historical migrations still mention `YT`/`Yt` source ids (the
      2025-05-31 api source rename and the 2026-12-04 scan origin rename);
      applied migrations are immutable, so they stay. The verification `rg`
      below covers Rust and TOML only.

#### Phase 1 Verification Checklist

- [x] `cargo fmt`
    - PROOF: `cargo fmt --check` is clean.
- [x] `cargo clippy --all-targets -- -D warnings`
    - PROOF: whole workspace, default features, finished with exit 0.
- [x] `cargo test`
    - PROOF: every touched package passes on its own:
      `moosicbox_schema` (32 + 7 tests, plus the 3 postgres tests against a
      live PostgreSQL), `moosicbox_server --lib` (22), `moosicbox_app_native
      --lib` (58), `moosicbox_app_state --lib` (61), `moosicbox`.
    - Pre-existing, unrelated: a workspace-wide `cargo test --no-fail-fast`
      fails 33 targets in crates this phase did not touch (e.g.
      `moosicbox_files`, `moosicbox_audio_pipeline`, `moosicbox_player`,
      `switchy_async`, `clippier`). The panics are "there is no reactor
      running" and simulator-runtime panics from workspace feature
      unification, and a few tests hang (`moosicbox_app_ws`,
      `moosicbox_audio_pipeline --test api`, `moosicbox_files --test
      known_defects`, `moosicbox_player --lib`, `switchy_pty --test
      conformance`). `moosicbox_yt` enabled no feature (`switchy_async/tokio`,
      `switchy_http/reqwest`, `switchy_time/chrono`,
      `moosicbox_files/format-flac`, `moosicbox_music_api_helpers/scan`, ...)
      that other workspace members (`moosicbox_tidal`, `moosicbox_qobuz`,
      `moosicbox_files`, `moosicbox_auth`, `switchy_database`) don't also
      enable, so removing it
      doesn't change the unified feature set those tests see.
- [x] `cargo machete`
    - PROOF: `cargo-machete` isn't installed; the repo's
      `clippier machete check --static-only` reports no findings in any
      touched package (only 4 INCOMPLETE entries in unrelated crates:
      `moosicbox_audio_zone`/log, `hyperchad_color`/log,
      `moosicbox_player`/bytes, `moosicbox_qobuz`/md5).
- [x] `rg -i '\byt\b|moosicbox_yt|yt-api' --type rust --type toml` is clean
    - PROOF: no matches (exit 1).

## Phase 2: Crate Skeleton, Models, Config ✅ **COMPLETE**

- [x] Create `moosicbox_youtube_models` and `moosicbox_youtube`: clippy
      header, `fail-on-warnings`, features `api`, `db`, `openapi`, and
      `ytdlp`, all workspace deps
    - PROOF: `packages/youtube/models/` (`moosicbox_youtube_models`, feature
      `openapi`) and `packages/youtube/` (`moosicbox_youtube`, features `api`,
      `db`, `openapi`, `ytdlp`, all default), each with the clippy header and
      `fail-on-warnings`, and a README. Both are in the root `Cargo.toml`
      `members`, `default-members`, and `[workspace.dependencies]`; every
      dependency is `workspace = true`. No new third-party dependency.
    - Deviation: `api` and `ytdlp` are empty features for now. Their code
      (the `/youtube` routes, Phase 5; the yt-dlp backend, Phase 4) doesn't
      exist yet, and adding `actix-web` with nothing using it would be an
      unused dependency. Those phases fill them in. The models crate has no
      `db` feature: the row conversions live in `moosicbox_youtube::db`, so the
      models stay free of `switchy_database`.
- [x] `API_SOURCE = ApiSource::register("Youtube", "YouTube")`
    - PROOF: `packages/youtube/src/lib.rs` `API_SOURCE`; test
      `the_api_source_is_registered_as_youtube` (id `Youtube`, display
      `YouTube`, parses back, re-registering returns it).
- [x] `YoutubeConfig` (auth mode, cookies, PO token, preferred audio format,
      provisioning, pacing/concurrency) with config-file, env, and DB layering
    - PROOF: `packages/youtube/models/src/config.rs` (`YoutubeConfigLayer` with
      `merge` and `from_vars`, `YoutubeConfig::{from_layers, from_layer,
      active_cookies}`, `PreferredAudioFormat`, `ExtractionConfig`,
      `PacingConfig`, `YoutubeConfigError`, the `env` variable names),
      `src/auth.rs` (`AuthMode`, `BrowserCookies`, `CookieSource`,
      `PoTokenConfig`, `OAuthTokens`), `src/ytdlp.rs` (`ReleaseChannel`,
      `YtDlpProvisioning`). `packages/youtube/src/config.rs`: `env_layer`
      (`switchy_env`), `resolve_config`, and `load_config` (file layer passed
      in, environment, then the profile DB). Layering and string forms are in
      `architecture.md` "Configuration layering".
    - PROOF (tests): models 30 unit tests (string and JSON forms of every
      type, yt-dlp's `--cookies-from-browser` grammar, defaults, field-by-field
      merge, inferred and explicit auth modes, cookie/mode mismatches, invalid
      limits, every env variable and its failures, conflicting cookie
      variables, secrets never in `Debug` or errors, the OpenAPI schemas);
      crate `config` tests (env through the `switchy_env` simulator, DB beats
      env beats file, each load failure kind).
    - Deviations: precedence is file < env < DB (Tidal's order for its
      playback client), recorded in `architecture.md`. `YtDlpProvisioning::Path`
      is a struct variant (`Path { path }`) so the JSON is tagged by `type`
      like the other kinds. Config-file wiring into `moosicbox_config`'s
      `ServiceCredentials` stays in Phase 8 (its checkbox); this phase gives
      the deserializable layer it will embed. Which browsers and keyrings the
      installed yt-dlp supports is Phase 6's check; this phase parses the form.
- [x] `youtube_config` migrations and `db` module, with tests against sqlite
    - PROOF: `packages/schema/migrations/server/library/{sqlite,postgres}/2026-12-06-160000_create_youtube_config/`
      (`up.sql` creates the one-row table, `down.sql` drops it).
    - Deviation: it was `2026-12-06-130000_create_youtube_config` until this
      branch was rebased onto the media lane, whose
      `2026-12-06-130000_rename_download_task_qualities` shares that timestamp.
      It now runs after the media migrations (latest `150100`).
    - PROOF: `packages/youtube/src/db/mod.rs` (`get_youtube_config`,
      `get_youtube_settings`, `save_youtube_settings`,
      `save_youtube_visitor_data`, `save_youtube_oauth_tokens`,
      `clear_youtube_credentials`) and `src/db/models.rs`
      (`YoutubeConfigRow` from a row; parse errors name the column, never the
      value). 7 tests on a migrated sqlite library DB: fresh profile, full
      round trip of every cookie source and provisioning kind, replace keeps
      tokens and `visitorData`, tokens and `visitorData` set and cleared,
      sign-out clears only credentials, every malformed column is a parse
      error, a missing table is a database error.
    - PROOF (verification follow-up): `save_youtube_settings` rejected
      nothing before the database, so an `extract_timeout_secs` or
      `min_request_interval_ms` above `i64::MAX` (valid for the `u64` layer)
      failed as an opaque rusqlite/postgres conversion error. It now returns
      `SaveYoutubeConfigError::OutOfRange { column, value }` before writing;
      test `numbers_too_large_for_their_column_are_rejected_before_saving`
      (both columns rejected, the stored row untouched, `i64::MAX`
      round-trips).
    - PROOF (postgres): `cargo test -p moosicbox_schema --features
      postgres,sqlite postgres_tests` passes against a local PostgreSQL 18.6
      (`POSTGRES_TEST_URL`), and a throwaway (uncommitted) test ran the same
      save/read/clear round trip through `moosicbox_youtube::db` on it.
    - Note: cookies are stored as written; encryption at rest is Phase 6.

#### Phase 2 Verification Checklist

- [x] `cargo fmt`
- [x] `cargo clippy --all-targets -p moosicbox_youtube -p moosicbox_youtube_models -- -D warnings`
      Clean, also with `--no-default-features`, `--all-features`, and each of
      `db`, `openapi`, `api,ytdlp` alone.
- [x] `cargo test -p moosicbox_youtube -p moosicbox_youtube_models`
      46 tests pass (16 + 30); 6 crate tests with `--no-default-features`.
      `cargo test -p moosicbox_schema --features sqlite` still passes (32 + 7).
      `clippier machete check --allow-incomplete --packages
      moosicbox_youtube,moosicbox_youtube_models` finds nothing unused.

## Phase 3: InnerTube Client ✅ **COMPLETE**

- [x] Client context (WEB clientName and version, hl/gl, visitorData
      bootstrap and persistence), plus SAPISIDHASH auth header when cookies
      are present
    - PROOF: `packages/youtube/src/innertube/mod.rs`: `ClientContext`
      (`WEB`, `DEFAULT_CLIENT_VERSION` `2.20261203.03.00`, `hl`/`gl`,
      `User-Agent`), `InnerTubeClient` and `InnerTubeClientBuilder`
      (transport, sleeper, context, base URL, cookies, visitorData, store,
      pacing, retry policy, timeout). Every request carries
      `context.client`, `X-YouTube-Client-Name`/`-Version`, `Origin`, and,
      once known, `visitorData` and `X-Goog-Visitor-Id`.
    - PROOF (visitorData): a request without one gets
      `responseContext.visitorData` (verified live on 2026-12-06); the client
      keeps it (else the `visitor_data` tracking parameter), saves it through
      `innertube/visitor.rs` `VisitorDataStore` (`MemoryVisitorDataStore`,
      and `LibraryVisitorDataStore` on `youtube_config.visitor_data` behind
      `db`), loads the stored one before the first request, and
      `bootstrap_visitor_data()` makes a `guide` request when there is none.
    - PROOF (signing): `innertube/auth.rs` `CookieJar` (Netscape
      `cookies.txt`, `#HttpOnly_` lines, domain/path/expiry matching; `Debug`
      and errors never show values) and `sapisidhash()`:
      `SAPISIDHASH <t>_<sha1("<t> <SAPISID> <origin>")>` plus
      `SAPISID1PHASH`/`SAPISID3PHASH`, falling back to `__Secure-3PAPISID`
      as yt-dlp does. Cookied requests add `Cookie`, `Authorization`,
      `X-Origin`, and `X-Goog-AuthUser`, timed by `switchy_time`.
    - Note: the client takes a parsed `CookieJar`. Building it from a
      `CookieSource::File` or a browser profile is Phase 6's (auth modes).
- [x] Endpoints: search (with filter params), browse (channel tabs, playlist),
      next, player (metadata only), and the authed library feeds (liked,
      subscriptions, user playlists)
    - PROOF: `InnerTubeClient::{search, search_continuation, channel,
      browse_continuation, playlist, playlist_continuation, watch,
      related_continuation, player, guide, liked_videos, watch_later,
      subscriptions, user_playlists}`. `SearchFilter` and `ChannelTab`
      (`packages/youtube/models/src/innertube.rs`) carry the web client's
      `params`. Account feeds answered signed out (`loggedOut`, a sign-in
      prompt, or `401`) are `InnerTubeError::NotSignedIn`.
    - Note: `player` requests always use `hl=en`: its playability reasons
      are classified by their wording. Without a `signatureTimestamp` a
      playable video answers `UNPLAYABLE` "The page needs to be reloaded."
      with full metadata (`Playability::MetadataOnly`); restricted videos
      answer as with one (age, members, region, removed; checked live).
- [x] Renderer parsing → models (`videoRenderer`, `lockupViewModel`,
      `channelRenderer`, `playlistRenderer`, grid and rich items,
      continuations). Unknown renderers are skipped with a debug log, never a
      failure.
    - PROOF: `packages/youtube/src/innertube/parse.rs`: a container walker
      (`sectionListRenderer`, `itemSectionRenderer`, `richGridRenderer`,
      `richItemRenderer`, `gridRenderer`, shelves, horizontal/vertical/
      expanded lists, `playlistVideoListRenderer`, `playlistPanelRenderer`,
      `secondaryResults`) over `videoRenderer`, `compactVideoRenderer`,
      `gridVideoRenderer`, `playlistVideoRenderer`,
      `playlistPanelVideoRenderer`, `channelVideoPlayerRenderer`,
      `channelRenderer`, `gridChannelRenderer`, `playlistRenderer`,
      `gridPlaylistRenderer`, `compactPlaylistRenderer`, and
      `lockupViewModel` (video, playlist, podcast, mix), plus
      `continuationItemRenderer`/`continuationItemViewModel` and the
      `onResponseReceived{Actions,Commands,Endpoints}` continuation pages.
      Page parsers: `search`, `continuation`, `video_continuation`,
      `channel` (header view model or `c4TabbedHeaderRenderer`), `playlist`,
      `watch`, `player` (`Playability`: OK, metadata-only, age-restricted,
      login required, members-only, region-locked against `gl`, upcoming
      with its start, unplayable, unavailable), `guide`, `feed`. Anything
      else is a `log::debug!` and skipped.
    - PROOF: the models are `moosicbox_youtube_models::innertube`
      (`YtVideo`, `YtChannel`, `YtPlaylist`, `SearchItem`, `ItemsPage`,
      `ChannelPage`, `PlaylistPage`, `WatchPage`, `PlayerResponse`,
      `VideoDetails`, `Guide`); `innertube/convert.rs` maps them onto
      `moosicbox_video_models` (`Video`, `Channel`, `VideoPlaylist`) with the
      `Youtube` source and `Id::String` ids.
    - Deviations, from what the fixtures show: lists only give relative
      publish times ("3 weeks ago"), kept as `published_text`;
      `Video::published_at` comes from `player` or the watch page. A
      channel's own page leaves its name out of its uploads and playlists
      (the playlist byline is just "Playlist"), so `parse::fill_channel`
      fills it in from the page (and the client on continuation pages).
      Related videos link their channel from the avatar, not the byline.
      Shorts shelves (`gridShelfViewModel`), paid films (`movieRenderer`),
      ads, and posts are skipped. `playlistRenderer`, `gridPlaylistRenderer`,
      `playlistVideoRenderer`, and `gridVideoRenderer` no longer appear in
      any capture; they are parsed from hand-written JSON in the unit tests.
- [x] Continuation paging mapped to `PagingResponse`
    - PROOF: `innertube/paging.rs`: `Cursor` (items so far and the next
      token, shared by every window of one list) and `paged()`, which
      fetches pages until an `offset`/`limit` window is covered and returns
      `Page::WithHasMore`. A failed fetch keeps the token; an empty page
      handing back its own token, or `MAX_EMPTY_PAGES` empty pages, ends the
      list. Client: `search_paged`, `channel_paged`,
      `channel_videos_paged`, `channel_playlists_paged`,
      `playlist_videos_paged`, `liked_videos_paged`, `subscriptions_paged`,
      `user_playlists_paged`.
- [x] Pacing: configurable rate limit and retry with backoff on 429
    - PROOF: `innertube/pacing.rs`: `Pacer` (each request reserves the next
      slot `min_request_interval` after the previous one, on
      `switchy_time::Instant`), `RetryPolicy` (`max_retries` from
      `PacingConfig`; 1 s doubling to 60 s, or the server's `Retry-After`
      seconds, capped), and the `Sleeper` trait (`RuntimeSleeper` on
      `switchy_async::time`). `InnerTubeError::RateLimited { retries }`
      after the last retry; other statuses are `Http { status, message }`
      (`401` is `NotSignedIn`).
- [x] Tests: every Phase 0 fixture parses into expected snapshots. Unknown
      renderer tolerance. 429 retry under `switchy_time`.
    - PROOF: `packages/youtube/tests/innertube_parse.rs` (15 tests):
      `every_fixture_is_covered` lists all 30 files in
      `tests/fixtures/innertube/`, each parsed into an `insta` JSON snapshot
      (`tests/snapshots/*.snap`, 30 snapshots) with explicit checks of the
      fields that matter (ids in order, channels, counts, durations, live and
      upcoming, region lock against `gl`, owners, continuation tokens);
      unknown renderers injected into a real response change nothing.
    - PROOF (verification follow-up): the four signed-out account fixtures
      (`browse_{library,subscriptions,liked,playlist_aggregation}_anonymous`)
      were asserted but had no snapshot, so only 26 of the 30 fixtures were
      snapshotted. `anonymous_account_responses_are_told_apart` now
      snapshots what each parses as (signed out, sign-in prompt, error alert,
      empty feed), so all 30 have one.
    - PROOF: `packages/youtube/tests/innertube_client.rs` (21 tests) on a
      fake transport serving the fixtures: request shape, custom context and
      base URL, visitorData bootstrap/persistence/failing store, SAPISIDHASH
      at a simulated time, pacing, `429` backoff, `Retry-After`, giving up
      after the configured retries (all on the simulated `switchy_time`
      clock through a sleeper that advances it), error mapping, account
      feeds signed out and signed in, paging through search, channel tab,
      and playlist continuations, watch pages and player metadata.
    - PROOF: unit tests in `innertube/{auth,pacing,paging,parse,transport,
      convert,visitor}.rs` (44, including `HttpTransport` against a local
      TCP server and the `youtube_config` visitor store on sqlite), and 5 in
      `models/src/innertube.rs`.
    - PROOF (live): `packages/youtube/tests/innertube_live.rs` (4
      `#[ignore]`d tests: search paging and visitorData, channel tabs and
      playlists, watch page and player, account feeds signed out) passed
      against YouTube on 2026-12-06.
    - Note: SHA-1 for `SAPISIDHASH` comes from the `sha1` crate (0.11.0,
      already in `Cargo.lock`), added to the workspace dependencies.

#### Phase 3 Verification Checklist

- [x] `cargo fmt`
- [x] `cargo clippy --all-targets -p moosicbox_youtube -- -D warnings`
      Clean, also with `-p moosicbox_youtube_models`, `--no-default-features`,
      `--all-features`, `fail-on-warnings`, and each of `db`, `openapi`,
      `api,ytdlp` alone.
- [x] `cargo test -p moosicbox_youtube`
      96 tests pass (60 unit, 21 client, 15 parse; 4 live tests ignored);
      `moosicbox_youtube_models` 35. With `--no-default-features`, 48 unit
      tests plus the same integration tests.

## Phase 4: StreamExtractor and yt-dlp Backend ✅ **COMPLETE**

- [x] `StreamExtractor` trait, `ExtractedVideo`/`ExtractedFormat` →
      `StreamFormat` mapping (container, audio, and video info)
    - PROOF: `packages/youtube/src/extract/mod.rs` (`StreamExtractor` with
      `name`/`status`/`extract`, `ExtractContext::from_config`, `ExtractError`
      with `UnavailableReason` and `needs_auth()`, `is_video_id`);
      `packages/youtube/models/src/extract.rs` (`ExtractedVideo`,
      `ExtractedFormat` holding a `moosicbox_media_models::StreamFormat`,
      `StreamProtocol`, `VideoMetadata`, `ExtractorStatus`; the models crate
      now depends on `moosicbox_media_models`);
      `packages/youtube/src/extract/ytdlp/json.rs` maps `-J` formats: the
      container from `ext`, audio unless `acodec` is `none` (codec from the
      RFC 6381 string; bitrate, sample rate, channels), video when `vcodec`
      names one (codec, size, fps, bitrate); storyboards, URL-less (SABR) and
      non-itag formats are dropped; `expire` (query or manifest path) gives
      each format's and the video's expiry.
    - PROOF: insta snapshots of every successful fixture's formats
      (`packages/youtube/tests/snapshots/ytdlp_extractor__ytdlp_formats_*.snap`)
      and `a_normal_video_keeps_its_metadata_and_expiry` in
      `packages/youtube/tests/ytdlp_extractor.rs`.
    - Deviation: `ExtractedFormat` has no `segmented: Option<SegmentedStream>`.
      HLS formats carry `protocol: Hls` and their `manifest_url` instead:
      a segment list needs the manifest fetched, which belongs where bytes
      are fetched (Phase 7's `MediaStreamSource::Segmented`, Phase 9), and
      the only HLS-only videos are live streams (out of scope). It also
      keeps `format_id`, `http_chunk_size` (10 MiB, Phase 9's chunk),
      language and its preference, DRC/DRM flags, the note, and a per-format
      `expires_at`.
    - Deviation: `ExtractContext` has `po_token: PoTokenConfig` (which has its
      own `None`) and `player_clients` (the config's name) instead of
      `Option<PoTokenConfig>` and `client_hints`.
- [x] `YtDlpRunner` trait plus the real process runner (timeout, bounded
      concurrency, stderr classification into `ExtractError` variants:
      NotFound, BotCheck, AgeRestricted, Unavailable, Outdated, Timeout)
    - PROOF: `packages/youtube/src/extract/ytdlp/runner.rs` (`YtDlpRunner`,
      `ProcessYtDlpRunner` over `switchy_async::process`: piped output read
      concurrently, killed at the timeout, a missing program is
      `RunError::NotInstalled`); `packages/youtube/src/extract/ytdlp/mod.rs`
      (`YtDlpExtractor` with a semaphore of `max_concurrent` permits, the
      configured timeout, `status()` via `--version`, the id checked against
      the returned JSON); `packages/youtube/src/extract/ytdlp/classify.rs`
      (`ERROR: [youtube] <id>: <reason>` → `NotFound`, `BotCheck`,
      `AgeRestricted`, `Unavailable{MembersOnly, RegionLocked, Private,
      Removed, Upcoming}`, `RateLimited`, `Outdated` for signature/n
      challenge failures, `Failed` otherwise). Behind the `ytdlp` feature
      (now `dep:serde`, `dep:tempfile`, `switchy_async/io`,
      `switchy_async/process`).
    - PROOF: `failed_cases_are_classified` (every Phase 0 error fixture),
      `runner_failures_and_bad_output_are_errors`,
      `concurrent_extractions_are_bounded`,
      `status_reports_the_version_or_why_it_cant_run`, and the `process`
      module (a shell script standing in for yt-dlp: output and exit codes,
      a timed-out run killed, a missing program) in
      `packages/youtube/tests/ytdlp_extractor.rs`; `classify.rs` unit tests.
    - PROOF: `packages/youtube/tests/ytdlp_live.rs` (`--ignored`) passes with
      yt-dlp 2026.11.23 from
      `github:NixOS/nixpkgs/c555305170f8bdcc9d420912c04cdf3d6d61d08c#yt-dlp`:
      it extracts the Phase 0 video, selects Opus and AAC, and googlevideo
      serves a bounded range of each; a bad id is `NotFound`.
    - Note: `ExtractError` also has `InvalidVideoId`, `NotInstalled`, `Spawn`,
      `InvalidOutput`, `InvalidSetting`, `Cookies`, and `NoPlayableFormat`
      (for Phase 7 when `select_format` finds nothing).
- [x] Cookies and PO-token plumbing into args. Cookie files are written to a
      private temp file per invocation and removed afterwards.
    - PROOF: `extract_args` and `RunCookies` in
      `packages/youtube/src/extract/ytdlp/mod.rs`: `-J --no-playlist
      --no-warnings --ignore-config`, `--cookies <temp>` for a pasted jar
      or a cookie file (copied, since yt-dlp rewrites its cookie file),
      `--cookies-from-browser` for a browser profile,
      `--extractor-args youtube:player_client=…;po_token=…` (a bare static
      token is applied to `web.gvs`), and
      `youtubepot-bgutilhttp:base_url=…` for a provider URL; the id goes as a
      watch URL after `--`. The temp file is created 0600 by `tempfile` and
      dropped right after the run, whatever its outcome.
    - PROOF (verification follow-up): a bare static token was treated as
      already carrying its context whenever it contained `+`, which standard
      base64 tokens can. Only a `client.context+` prefix counts now
      (`has_po_token_context`); covered in
      `cookies_po_tokens_and_clients_become_args`.
    - PROOF: unit tests in `ytdlp/mod.rs` (args, rejected ids/clients/tokens
      without echoing the token, 0600 and removal) and
      `cookie_files_exist_only_while_yt_dlp_runs` /
      `runs_carry_the_context_and_the_timeout` /
      `the_real_runner_captures_output_and_exit_codes` in
      `tests/ytdlp_extractor.rs`.
- [x] Format selection (pure fn) per `MediaQualityRequest` and the
      preferred-format setting
    - PROOF: `select_format(formats, MediaQualityRequest,
      PreferredAudioFormat)` and `tier_ceiling` in
      `packages/youtube/src/extract/select.rs`: direct (HTTPS, DRM-free)
      formats only; audio-only first, preferring the original language, the
      preferred codec (`AUTO` = Opus), and non-DRC, then the best bitrate at
      or below the tier's ceiling (`LOW` 160 kbps, `STANDARD` 320 kbps,
      lossless tiers uncapped) or the lowest above it; the lowest muxed
      format when there is no audio-only one; with video wanted, the
      tallest allowed muxed format.
- [x] Resolved-stream cache honoring `expires_at`, and invalidation on 403
      (a 403 that survives one re-resolve is `ExtractError::Outdated`, Phase 0)
    - PROOF: `packages/youtube/src/extract/cache.rs` (`StreamCache`:
      `resolve`, `report_forbidden`, `invalidate`, `clear`, `status`,
      `is_outdated`/`reset_outdated`; fresh until `expires_at` minus a 30
      minute margin, or 30 minutes without an expiry, by `switchy_time`;
      single-flight per video; failures not cached).
    - PROOF (verification follow-up): a retry whose URLs expired within the
      margin wasn't kept, so a `403` on it re-extracted again instead of
      reporting `Outdated` (an endless retry loop). Retries are now kept (not
      served) until their URLs expire; `len()` counts only served entries.
      Test `a_403_on_a_retry_too_short_lived_to_cache_is_still_outdated` in
      `tests/stream_cache.rs`.
    - Deviation: keyed by video id, not (video id, selection): selection is a
      pure function of the cached formats, so every quality shares one
      extraction. A cache serves one configuration; `clear()` it when the
      cookies or PO token change.
- [x] Tests: fixture-driven selection table, error classification, cache
      expiry under simulated time
    - PROOF: `the_selection_table` (19 rows over the six `-J` fixtures) and
      `failed_cases_are_classified` in `tests/ytdlp_extractor.rs`;
      `packages/youtube/tests/stream_cache.rs` (9 tests under the simulated
      clock: expiry and margin, default lifetime, URLs expiring within the
      margin, single flight, failures, `403` → re-extract → `Outdated`, late
      reporters, expired retries, `Outdated` extraction errors,
      invalidate/clear); unit tests in `select.rs`, `json.rs`, `classify.rs`,
      `extract/mod.rs`, and `models/src/extract.rs`.

#### Phase 4 Verification Checklist

- [x] `cargo fmt`
- [x] `cargo clippy --all-targets -p moosicbox_youtube -- -D warnings`
      Clean, also with `--no-default-features`, `--no-default-features
      --features ytdlp`, and for `moosicbox_youtube_models`.
- [x] `cargo test -p moosicbox_youtube`
      84 unit, 21 client, 15 parse, 10 cache, 13 extractor tests pass (6
      live tests ignored); `moosicbox_youtube_models` 39. With
      `--no-default-features`, 60 unit tests plus the InnerTube and cache
      integration tests.

## Phase 5: yt-dlp Provisioning ✅ **COMPLETE**

- [x] `System`, `Path`, and `Managed{channel, auto_update, interval}`
    - PROOF: `packages/youtube/src/extract/ytdlp/provision/mod.rs`:
      `YtDlpProvisioner::program` (`System` → `yt-dlp` on the `PATH`, `Path`
      → the path, `Managed` → `<root>/<channel>/yt-dlp[.exe]`), `runner`
      (a `ProcessYtDlpRunner` for it), `managed_install`, and `apply`, which
      installs a managed binary when none is there and starts the channel's
      background updater (or stops it without `auto_update`); `System` and
      `Path` need nothing. `DATA_SUBDIR` (`youtube/yt-dlp`) is where Phase 8
      roots it in the data directory. The models (`YtDlpProvisioning`,
      `ReleaseChannel`) are Phase 2's; `ManagedInstall` and `UpdateOutcome`
      are new in `packages/youtube/models/src/ytdlp.rs`.
- [x] Managed: platform asset selection, download via `switchy_http`,
      `SHA2-256SUMS` verification, atomic swap, version probe
      (`--version`), and a background update task
      (Phase 0: also check for a JavaScript runtime yt-dlp can use, and keep
      the flake's yt-dlp current; an old one extracts URLs that `403` after
      about a minute)
    - PROOF (assets): `provision/asset.rs` `Platform::asset`:
      `yt-dlp_linux`, `yt-dlp_musllinux`, `yt-dlp_linux_aarch64`,
      `yt-dlp_musllinux_aarch64`, `yt-dlp_linux_armv7l`, `yt-dlp_macos`,
      `yt-dlp.exe`, `yt-dlp_x86.exe`, `yt-dlp_arm64.exe`, the `yt-dlp`
      zipapp on other Unix platforms, none elsewhere; `release_url` points
      at `releases/latest/download` of `yt-dlp/yt-dlp` (stable) or
      `yt-dlp/yt-dlp-nightly-builds` (nightly).
    - PROOF (download): `provision/fetch.rs` `ReleaseFetcher` and
      `HttpReleaseFetcher` (`switchy_http`, streamed with `bytes_stream`,
      redirects followed, non-2xx is `FetchError::Status`, text capped at
      1 MiB).
    - PROOF (verify, swap, probe): `provision/install.rs`
      `ManagedInstaller::update`: parses `SHA2-256SUMS`
      (`provision/checksum.rs`), compares the installed binary's SHA-256
      (equal: up to date, only `lastChecked` moves), else streams the asset
      into a temporary file in the channel directory through a hashing,
      size-capped (256 MiB) writer, rejects a hash mismatch, makes it 0755,
      closes it, runs `--version` on it (retrying `ETXTBSY`), and renames it
      over the binary; `install.json` (a `ManagedInstall`) is written the
      same way. Leftover `.yt-dlp-*.part` files from a killed process are
      removed on the next check. Each failure leaves the old binary.
    - PROOF (background task): `provision/update.rs` `AutoUpdater`
      (`next_wait`: `update_due_in` from the persisted `lastChecked`, or
      `retry_delay` after failures: 1 min doubling to 1 h, capped by the
      interval; `check`; `run`, which sleeps through the `Sleeper` seam or
      wakes on `YtDlpProvisioner::check_now`), spawned per channel by
      `YtDlpProvisioner::start_auto_update` and aborted on stop or drop.
      `UpdateListeners` (`YtDlpProvisioner::on_update`) hear about new
      binaries, for Phase 7 to call `StreamCache::reset_outdated`.
    - PROOF (JavaScript runtime): `packages/youtube/src/extract/ytdlp/runtime.rs`
      asks yt-dlp itself (`--ignore-config --verbose` with no URL prints
      `[debug] JS runtimes: deno-2.9.8`, or `none`), so the Nix wrapper's
      Deno counts. `YtDlpExtractor::status` fills the new
      `ExtractorStatus::js_runtimes` and explains a missing runtime in
      `error`; `YtDlpProvisioner::apply` warns after installing a managed
      binary that finds none.
    - Note: the release binaries don't bundle a JavaScript runtime, so a
      managed install needs Deno on the server's `PATH` (the status says
      so). Providing one is not done.
    - Note: the generic Linux builds don't run on NixOS (no FHS loader); the
      version probe rejects them there with NixOS's own message
      (`BrokenBinary`), and NixOS users use the flake's yt-dlp (`System`).
      Checked live: on NixOS the zipapp asset installed, verified, and
      probed as 2026.12.06.
- [x] Nix: add `yt-dlp` to the flake devShell and wrap the server package's PATH
    - PROOF: `flake.nix`: a separate `nixpkgs-ytdlp` input pinned to
      `c555305170f8bdcc9d420912c04cdf3d6d61d08c` (yt-dlp 2026.11.23,
      wrapped with Deno; the main pin's is 2026.08.19), `ytDlp` added to the
      `default` and `server` devShells, and `packages.default` wraps
      `moosicbox_server` with `--prefix PATH` to it (`makeWrapper`).
      `flake.lock` gained only that input.
    - Note: `packages.default` didn't evaluate before this change either
      (the `bmux_attach_image_protocol` git dependency has no
      `cargoLock.outputHashes`); its `postInstall` evaluates.
- [x] `/youtube/status` (extractor availability, version, auth state) and
      `/youtube/provisioning` (get and set)
    - PROOF: `packages/youtube/src/api.rs` (feature `api`, which now enables
      `db`, `ytdlp`, `actix-web`, and `switchy_database/api`):
      `GET /status` → `YoutubeStatus` (the extractor's `ExtractorStatus`
      with the `StreamCache` outdated flag, `ProvisioningStatus`, and
      `AuthStatus`: mode, cookie kind and whether it is used, OAuth expiry,
      PO-token kind, never a secret); `GET /provisioning`;
      `PUT /provisioning` (validated against every layer, applied, i.e.
      installed, before it is saved); `DELETE /provisioning` (clears the
      profile's setting); `POST /provisioning/update` (checks a managed
      release now). `YoutubeApiError` maps to 400 (invalid settings, not
      managed, unsupported platform), 502 (release fetch or verification),
      or 500. `YoutubeApiState` (provisioner, the config file's layer, an
      optional `StreamCache`) is `web::Data`; `bind_services` and the
      `openapi` `Api` are for Phase 8. Response models are in
      `packages/youtube/models/src/status.rs`.
    - Deviation: `DELETE /provisioning` and `POST /provisioning/update` are
      extra: one falls back to the lower layers, the other is the settings
      UI's "update now".
    - Note: the provisioner (and its per-channel updaters) is shared by every
      profile, so a profile that moves off a managed channel (clearing it, or
      switching to `System`, `Path`, or the other channel) leaves that
      channel's updater running: another profile may still use it, and the
      provisioner doesn't know which profiles do. Phase 8, which applies each
      profile's provisioning at startup, should stop the updaters no profile
      uses (until a restart they keep checking, harmlessly).
- [x] Tests: checksum mismatch rejected, interrupted download leaves the old
      binary intact, update interval logic
    - PROOF: `packages/youtube/tests/ytdlp_provision.rs` (12 tests, a fake
      release server and shell-script binaries): install and record,
      up-to-date rechecks, a new release replacing the binary,
      `a_checksum_mismatch_is_rejected_and_the_old_binary_kept`,
      `an_interrupted_download_leaves_the_old_binary_intact`, oversized and
      broken binaries refused, bad or missing release files, leftovers and
      lost records repaired, `checks_follow_the_interval_and_back_off_after_failures`
      and `the_update_loop_checks_once_per_interval` (simulated
      `switchy_time` clock and sleeper, including a restart), and the
      provisioner applying, waking, updating, and stopping updaters.
    - PROOF: `packages/youtube/tests/youtube_api.rs` (5 actix tests on a
      sqlite profile): the status, a missing runtime, a missing binary, the
      outdated flag, setting/updating/clearing a managed install, rejected
      settings not saved, and unknown profiles. Unit tests in
      `provision/{asset,checksum,fetch,update}.rs` (`HttpReleaseFetcher`
      against a local TCP server: redirects, 404, oversized and non-UTF-8
      text, a refused write, a body cut short), `runtime.rs`, `api.rs`, and
      `models/src/{ytdlp,status}.rs`; `ytdlp_extractor.rs` covers the
      runtime probe in `status()`.
    - PROOF (live): `live_managed_install_verifies_the_github_release` in
      `tests/ytdlp_live.rs` (`--ignored`) installed the real stable release
      (2026.12.06) and rechecked it as up to date.

#### Phase 5 Verification Checklist

- [x] `cargo fmt`
- [x] `cargo clippy --all-targets -p moosicbox_youtube -- -D warnings`
      Clean, also with `--all-features`, `--no-default-features`, each of
      `api`, `db`, `ytdlp`, `openapi,api`, and `fail-on-warnings` alone, and
      for `moosicbox_youtube_models`.
- [x] `cargo test -p moosicbox_youtube`
      99 unit, 21 client, 15 parse, 10 cache, 13 extractor, 12 provision,
      5 API tests pass (7 live tests ignored); `moosicbox_youtube_models` 43.
      The live tests (`ytdlp_live`, under the pinned nixpkgs yt-dlp) pass,
      and the extraction one now also checks `jsRuntimes`.
- [x] `nix develop -c yt-dlp --version`
      `2026.11.23` (and `nix develop .#server` reports `JS runtimes:
      deno-2.9.8`).

## Phase 6: Auth Modes ✅ **COMPLETE**

- [x] `ApiAuth` for the YouTube source exposing the configured mode:
      `Secret`/form (cookies paste or upload), Poll (OAuth device flow,
      experimental flag), or none
    - PROOF: `packages/youtube/src/auth/mod.rs` `YoutubeAuth` (feature `db`,
      on `moosicbox_api_auth` with `auth-poll` and `auth-secret`): one
      `ApiAuth` per sign-in method, `api_auth()` picking the effective mode's
      (`AuthMode::sign_in_method` in `packages/youtube/models/src/auth.rs`:
      anonymous and cookies → `Secret`, OAuth → `Poll`, browser cookies →
      none). The `Secret` form has one required, secret, multiline field,
      `cookies`, with instructions; its handler checks the jar signs in
      (`CookieJar::is_signed_in`, a `SAPISID`-family cookie) and stores it
      in cookies mode. `submit_cookies` takes an uploaded jar the same way.
      The `Poll` auth runs `auth/oauth.rs` `OAuthClient` (the TV client:
      `POST https://www.youtube.com/o/oauth2/device/code`, then `…/token`
      with the device grant; `DeviceAuthorization::url` is
      `https://www.google.com/device?user_code=…`), stores the tokens and
      switches to OAuth once approved, and `access_token()` refreshes them
      60 s before they expire. `refresh()` sets each method's `AuthState`
      from the stored settings; `set_mode` switches modes (cookies modes
      need their cookies). `AuthStatus` (`models/src/status.rs`) gained
      `signIn`, `experimental` (true for OAuth), and `credentialsEncrypted`.
      `YoutubeAuths` keeps one `YoutubeAuth` per profile for the routes and
      (Phase 7) the provider. The OAuth wire format is
      `packages/youtube/models/src/oauth.rs` (`DeviceCode`, `TokenResponse`,
      `TokenError` and its kinds).
    - PROOF (InnerTube): `packages/youtube/src/innertube/auth.rs`
      `Credentials` (`Anonymous | Cookies(jar) | Bearer(token)`, `apply`
      adds `Cookie` + `SAPISIDHASH` or `Authorization: Bearer`) and the
      `CredentialSource` trait; `InnerTubeClientBuilder::credentials` asks
      the source once per request (`InnerTubeError::Credentials` when it
      fails), and `cookies()` is now a fixed source. `YoutubeAuth`
      implements `CredentialSource`.
    - PROOF (routes): `packages/youtube/src/api.rs` `GET /auth`,
      `PUT /auth/mode`, `POST /auth/cookies` (the body is the file, at most
      256 KiB of UTF-8), `PUT /auth/browser-cookies`, `PUT /auth/po-token`,
      `DELETE /auth`, all through the state's `YoutubeAuths`;
      `YoutubeApiState::{with_secret_key, with_auths,
      allow_remote_browser_cookies}`. Request bodies are
      `SetAuthModeRequest`, `SetBrowserCookiesRequest`, `SetPoTokenRequest`
      in `models/src/status.rs`; all are in the OpenAPI `Api`.
    - Deviation: the anonymous mode exposes the cookies form rather than
      none. Cookies mode can't be selected without a jar (the config
      validation refuses it), so the form is how a profile gets from
      anonymous to cookies; "none" is the browser-cookies mode, whose
      credentials are a server setting.
    - Note: OAuth with the `WEB` InnerTube client is unverified: Google
      still answers the TV device flow (`live_oauth_device_flow_endpoints_answer`
      checks the device code, `authorization_pending`, and `invalid_grant`
      live on 2026-12-07), but approving a code needs a person with an
      account, so whether `WEB` browse requests accept the TV client's
      bearer token is not known. yt-dlp dropped OAuth, so extraction in OAuth
      mode is anonymous (cookies are the mode for age-restricted videos).
- [x] Cookies-from-browser option (local server only), validated against
      yt-dlp's supported browsers
    - PROOF: `models/src/auth.rs` `SUPPORTED_BROWSERS` and
      `SUPPORTED_KEYRINGS` (from yt-dlp 2026.11.23's `yt_dlp/cookies.py`) and
      `BrowserCookies::check_supported` (`UnsupportedBrowserError`).
      `YoutubeAuth::set_browser_cookies` checks them, exports the cookies
      once (they must sign in), then saves the source in browser-cookies
      mode. `packages/youtube/src/auth/browser.rs`
      `export_browser_cookies` runs `yt-dlp --ignore-config
      --cookies-from-browser B --cookies FILE` without a URL into a private
      temporary directory (yt-dlp saves the jar on exit, then complains
      about the missing URL; checked by hand and by
      `live_yt_dlp_exports_a_firefox_profile` against a throwaway Firefox
      profile), reporting yt-dlp's `ERROR:` line otherwise;
      `YtDlpCookieExporter` uses the provisioner's yt-dlp. InnerTube uses the
      exported jar for 30 minutes (`BROWSER_JAR_LIFETIME`).
    - PROOF (local only): `PUT /youtube/auth/browser-cookies` answers 403
      unless the request's peer is a loopback address (`LocalRequest`), or
      the server allowed remote requests
      (`YoutubeApiState::allow_remote_browser_cookies`). Browser cookies
      from the config file or the environment are the operator's and aren't
      checked.
- [x] Encrypted-at-rest cookie storage. Logout clears credentials.
    - PROOF: `packages/youtube/src/secrets.rs`: `SecretKey` (from
      `YOUTUBE_SECRET_KEY`, 64 hex digits or base64; or
      `SecretKey::load_or_create(path)`, which writes a random key to a
      `0600` file), `seal`/`open` (XChaCha20-Poly1305, a random 24-byte
      nonce, the column name as associated data, stored as
      `enc:v1:<base64>`). `packages/youtube/src/db/mod.rs`: every function
      that reads or writes credentials takes `Option<&SecretKey>`;
      `cookies`, `oauth_access_token`, and `oauth_refresh_token` are sealed;
      new `save_youtube_cookies`, `save_youtube_auth_mode`,
      `save_youtube_po_token`, `get_youtube_visitor_data` (no key needed),
      and `seal_youtube_credentials` (seals plain values once there is a
      key; `YoutubeAuth::new` runs it). A sealed value without the key, or
      with another, is `GetYoutubeConfigError::Sealed` naming the column.
    - PROOF (logout): each method's `ApiAuth` logout hook and
      `YoutubeAuth::logout` run `clear_youtube_credentials` (auth mode,
      cookies, OAuth tokens; no key needed, so it also recovers from a lost
      key) and re-read the mode; `DELETE /youtube/auth`.
    - Deviation: no server-wide key existed in the workspace (the server
      identity is a public id), so the key is this crate's: Phase 8 passes
      `SecretKey::from_env()` or a key file under the server's config
      directory to `YoutubeApiState::with_secret_key` and the provider's
      `AuthOptions`. Without one, credentials are stored as written and
      `AuthStatus::credentialsEncrypted` is false.
    - Note: `chacha20poly1305` 0.11.0 (the latest; 0.10.1 was already in
      `Cargo.lock` through `age`) is a new workspace dependency
      (`default-features = false`, `alloc` here); `base64` and
      `switchy_random` (`os_fill_bytes`) were already workspace
      dependencies. The static PO token is a setting, stored as written and
      reported only by kind.
- [x] PO-token config (`None | Static | ProviderUrl`)
    - PROOF: `models/src/auth.rs` `PoTokenConfig::check`
      (`InvalidPoTokenError`): a static token without whitespace, `;`, `,`,
      or `:`, a provider URL without `;` or `,`, the rules the yt-dlp
      backend applied (it now calls `check`, `extract/ytdlp/mod.rs`).
      `YoutubeAuth::set_po_token` checks, validates against every layer, and
      saves (`save_youtube_po_token`); `PUT /youtube/auth/po-token` (`null`
      clears it). The setting's forms and layering are Phase 2's.
- [x] Tests: each mode's persistence round-trip, header generation
      (SAPISIDHASH), logout
    - PROOF: `packages/youtube/tests/youtube_auth.rs` (15 tests, sqlite, a
      fake OAuth transport and browser exporter): the anonymous form;
      pasted cookies signing in, stored sealed, read back by a new
      `YoutubeAuth` (a restart), and signing requests with `Cookie` and the
      exact `SAPISIDHASH`; refused jars and forms; sign-out through the
      generic `ApiAuth` and `YoutubeAuth::logout`; config-file cookie files
      surviving sign-out, and a missing one failing; a lost key, and plain
      values sealed once a key appears; browser cookies read, cached,
      persisted, and signed out; unsupported, unreadable, and signed-out
      browsers refused before saving; modes needing their cookies; OAuth
      start/pending/approved, stored sealed, `Bearer` headers, refresh (the
      refresh token kept), revocation, and sign-out; OAuth failures; the
      generic background poll login; the PO token; one sign-in per profile.
    - PROOF: `tests/youtube_api.rs` (+2: the auth endpoints, browser cookies
      only from the server's machine through a stand-in yt-dlp script),
      `tests/innertube_client.rs`
      (`a_credential_source_signs_each_request_as_it_says_then`), unit
      tests in `secrets.rs` (7), `auth/oauth.rs` (6), `auth/browser.rs` (3),
      `db/mod.rs` (+4: sealed at rest, sealing plain values, per-column
      saves, visitor data without a key), `innertube/visitor.rs`, and
      `api.rs` (error statuses, OpenAPI paths); models: `auth.rs` (sign-in
      methods, browsers, PO tokens), `oauth.rs` (3), `status.rs`.
    - PROOF (live): `tests/auth_live.rs` (`--ignored`, inside the Nix
      shell): the OAuth endpoints and the Firefox profile export pass.

#### Phase 6 Verification Checklist

- [x] `cargo fmt`
- [x] `cargo clippy --all-targets -p moosicbox_youtube -- -D warnings`
      Clean, also with `--all-features`, `--no-default-features`, and each
      of `db`, `ytdlp`, `api`, `openapi,api`, `db,ytdlp`, and
      `fail-on-warnings` alone; `moosicbox_youtube_models` too.
- [x] `cargo test -p moosicbox_youtube`
      119 unit, 22 client, 15 parse, 10 cache, 13 extractor, 12 provision,
      7 API, 15 auth tests pass (9 live tests ignored);
      `moosicbox_youtube_models` 52. Also with `--no-default-features` and
      `db` alone.

## Phase 7: `VideoApi` Implementation ✅ **COMPLETE**

- [x] `video(s)`, `channel`, `channel_videos`, `channel_playlists`,
      `video_playlist`, `video_playlist_items`, and `search`
    - PROOF: `packages/youtube/src/provider/mod.rs` `YoutubeVideoApi`
      (feature `video-api`, re-exported from `lib.rs`) and its builder
      (`YoutubeVideoApi::builder(auth, streams)`: transport, sleeper, base
      URL, client context, stream sizer, sync sleeper). It is built from the
      profile's `YoutubeAuth`: `auth()` is `youtube_auth.api_auth()`, the
      `InnerTubeClient` signs requests through
      `.credentials(Arc::new(youtube_auth.clone()))`, is paced as the
      profile's settings say, and keeps `visitorData` in `youtube_config`
      (`LibraryVisitorDataStore`). `video` is the `player` endpoint's
      metadata (`convert::video_details`, with the publish date; an
      unavailable video or an id that isn't 11 URL-safe characters is
      `None`, the latter without a request); `videos(Some(ids))` looks each
      up; `channel` is the home tab's header; `channel_videos`,
      `channel_playlists`, and `video_playlist_items` are the client's
      continuation-paged windows mapped through `convert` (50 per window by
      default); `video_playlist` is the playlist browse page's header;
      `search` is `search_paged(query, All)` mapped onto
      `ApiGlobalSearchResult::{Video, Channel, VideoPlaylist}` with
      `position` = offset + count. `YouTube` answering `400`/`404` or an
      error alert is "not found" (`None`); `NotSignedIn` is
      `Error::Unauthorized`; other failures are `Error::Other`.
      `supports_search` and `supports_library` are true.
- [x] `video_source` (extractor → `MediaStreamSource::RemoteUrl` or
      `Segmented`, with headers and `expires_at`), and `video_size` (filesize
      or content-length)
    - PROOF: `provider/mod.rs` `video_source`: the video's YouTube id (an
      id, a YouTube `Video`, or the YouTube id among a library video's
      `sources`), the extraction context from
      `ExtractContext::from_config(&youtube_auth.config().await?)`
      (`extract_context`, which clears the `StreamCache` when the context
      changed: other cookies or another PO token), the cached extraction
      (`StreamCache::resolve`), and `select_format(formats, quality,
      config.preferred_audio_format)`. `provider/stream.rs` `remote_url`
      maps the format to `MediaStreamSource::RemoteUrl { url, format, media:
      MediaRef::video(id, Youtube), headers (None when empty), expires_at:
      the format's, else the extraction's }`. No direct format (live and
      upcoming videos, DRM, SABR-only) is `Ok(None)` with the reason logged
      (`unplayable_reason`); extractor failures are errors and aren't
      cached.
    - PROOF (size): `video_size` is the extraction's `filesize` of the
      format whose URL the source has, from the cached extraction without
      extracting (`StreamCache::peek`, new in `extract/cache.rs`); otherwise
      `StreamSizer::size` (`provider/stream.rs` `HttpStreamSizer`: a
      `Range: bytes=0-0` GET with the source's headers, the total from
      `Content-Range`, or `Content-Length` when the server ignores the range;
      googlevideo paces open-ended requests). A non-remote source is `None`.
      Like the other providers, it is the source's own size.
    - PROOF (production extractor): `extract/ytdlp/profile.rs`
      `ProfileYtDlpExtractor` (features `db` + `ytdlp`): the yt-dlp the
      profile's provisioning names with its extraction timeout and
      concurrency, read on each use; one `YtDlpExtractor` (and its
      concurrency bound) is kept until those settings change. Phase 8 builds
      each profile's `StreamCache` over it.
    - Deviation (`Segmented`): every source is a `RemoteUrl`. The selection
      only picks direct HTTPS formats (architecture), and yt-dlp only
      offers segmented formats (HLS, and DASH manifests) for live streams
      and premieres, which are out of scope (Future Work). The workspace's
      DASH reader (`moosicbox_dash`) refuses live (`dynamic`) manifests and
      picks the best MP4/MPEG-TS audio itself, and there is no HLS reader,
      so a `Segmented` mapping would have nothing it could play. A video
      with only such formats resolves to `None`, logged with the reason.
- [x] `add/remove_video|channel|playlist` → library via `api_sources`
    - PROOF: `provider/mod.rs` `add_*`/`remove_*` run the library's flows
      (`moosicbox_library::video::{add,remove}_{video,channel,video_playlist}`)
      with the provider's `provider/library.rs` `Catalog` as the source:
      the library row is linked to the YouTube id through `api_sources`, a
      video brings its channel and a playlist its videos in order. `Catalog`
      looks items up through `InnerTube` (or in what a sync already fetched)
      and keeps no library, so the flows never call back into the provider.
      The `/library/favorites/*` routes, which run the same flows with the
      provider as the source, therefore work too (the provider's `add_*`
      runs the flow, then the route's flow finds the item and saves it).
      `videos(None)`, `channels`, and `video_playlists` list the library's
      saved videos, saved channels, and playlists whose `sources` have a
      YouTube id, as YouTube items: YouTube ids, the video's channel and the
      playlist's owner as YouTube channels, and the library id kept in
      `sources` (`provider/library.rs`). `moosicbox_library::video` gained
      `refresh_video_playlist` (and `db::video::update_video_playlist`): a
      library playlist brought up to date with its source (details, videos
      in order, dropped videos and channels that were only there).
- [x] Account sync (when authed): liked videos → favorites, subscriptions →
      channels, user playlists → video playlists. Manual trigger endpoint plus
      optional periodic sync.
    - PROOF: `provider/sync.rs` `YoutubeVideoApi::sync_account`: one sync
      per profile at a time (`YoutubeAuth::sync_lock`); not signed in is
      `SyncError::NotSignedIn`. Subscriptions (`subscriptions_paged`) become
      saved channels, liked videos (`liked_videos_paged`) saved videos,
      and the account's playlists (`user_playlists_paged`, without `LL`)
      library playlists, through the library flows with a `Catalog` that
      already has the fetched items. What a sync brought in is kept by kind
      in the new `youtube_synced_items` table
      (`db::{get,set,clear}_youtube_synced_ids`): a later sync adds only
      what is new, refreshes the playlists it synced
      (`refresh_video_playlist`), and removes what the account dropped; an
      item the user removed in MoosicBox isn't added again, a failed add is
      retried next time, an item the user had already saved before a sync
      saw it (`library::db::video::is_video_item_saved`) is the user's, not
      the sync's, so it isn't recorded and the account dropping it never
      removes it (found in Phase 7 verification), and failures are counted
      and logged
      (`SyncReport`/`SyncCounts` in `models/src/sync.rs`). The finish time
      is `youtube_config.last_synced_at` (`save_youtube_last_synced`).
      Signing out forgets what syncs brought in (it stays in the library,
      and another account's sync doesn't remove it).
    - PROOF (manual): `api.rs` `GET /youtube/sync` (`SyncStatus`: signed
      in, interval, last sync) and `POST /youtube/sync` (`SyncReport`; 401
      when not signed in or YouTube signs the request out, 502 when YouTube
      fails, 404 without the profile's provider), over the providers in
      `YoutubeApiState::with_video_apis(YoutubeVideoApis)` (each profile's
      provider; `remove` stops its periodic sync). Both are in the OpenAPI
      `Api`.
    - PROOF (periodic): `YoutubeVideoApi::start_periodic_sync` (stopped by
      `stop_periodic_sync`, `YoutubeVideoApis::remove`, or dropping the
      provider): every `sync_interval` after the last sync
      (`sync_due_in`, surviving restarts through `last_synced_at`), while
      signed in; with no interval, signed out, or after a failure it looks
      again after `SYNC_RECHECK` (5 min). The interval is the new
      `syncIntervalSecs` setting (`YoutubeConfigLayer::sync_interval_secs`,
      `YOUTUBE_SYNC_INTERVAL_SECS`, the `youtube_config.sync_interval_secs`
      column; at least `MIN_SYNC_INTERVAL`, 5 min; unset is no periodic
      sync), read each time.
    - PROOF (schema): migration `2026-12-07-120000_add_youtube_account_sync`
      (sqlite + postgres): `youtube_config.sync_interval_secs` and
      `last_synced_at`, and `youtube_synced_items(kind, youtube_id)`.
    - PROOF (settings): the provider's `settings`/`set_settings` are
      `preferredAudioFormat` and `syncIntervalSecs` (empty clears one;
      unknown names and invalid values are refused before saving), saved
      through the new `YoutubeAuth::save_settings`, which validates the
      merged settings and keeps the sign-in.
- [x] `cached()` wrapper
    - PROOF: `VideoApi::cached()` wraps the provider in `CachedVideoApi`:
      lookups (`video`, `channel`, `video_playlist`, including "not found")
      are cached, streams never are (the provider's `StreamCache` keeps
      extractions until shortly before they expire, shared by every
      quality), and adding or removing through the wrapper reaches the
      library. `YoutubeVideoApi` is cheap to clone (one `Arc`).
- [x] Tests with fake InnerTube (`switchy_http` test server) and fake runner
    - PROOF: `packages/youtube/tests/common/mod.rs`: a fake `InnerTube`
      `Transport` answering with the captured fixtures (and signed-in
      account feeds built from them, editable per test), a fake extractor
      answering yt-dlp's `normal` and `live` captures (parsed by
      `ytdlp::json::parse`), a recording stream sizer, and a sqlite profile
      at the capture time.
    - PROOF: `tests/video_api.rs` (13): browsing and its failures,
      continuation paging, search, streams (Opus by default, AAC when
      preferred, muxed when video is wanted, library videos by their
      YouTube id, one extraction for every quality, the cache cleared when
      signing in changes the context), live/unknown/failing videos, sizes,
      settings, the shared sign-in signing requests, the library through
      the provider and through the library's own flows, and `cached()`.
      `tests/account_sync.rs` (8): anonymous, a first sync, later syncs
      adding and removing, what the user saved before a sync staying when
      the account drops it, playlist refresh and user removals, a failing
      list, signing out, and the periodic sync's schedule.
      `tests/youtube_api.rs` (+2): the sync endpoints, and
      `ProfileYtDlpExtractor` following the provisioning (stand-in yt-dlp
      scripts). `tests/stream_cache.rs` (+1, `peek`). Unit tests:
      `provider/mod.rs` (3), `provider/stream.rs` (4, including
      `HttpStreamSizer` against a local raw-HTTP server), `provider/sync.rs`
      (1), `db/mod.rs` (+1), `api.rs` (sync error statuses), models
      `sync.rs` (2) and `config.rs` (the sync interval).
      `packages/library/tests/video_library.rs` (+2, sqlite and postgres):
      `refresh_video_playlist`; the saved-state assertions of
      `is_video_item_saved` in the channel and playlist tests.
    - Deviation: the fake InnerTube is a fake `Transport` (as in Phase 3's
      client tests) rather than an HTTP test server: it answers each request
      by endpoint and body, records them, and can fail an endpoint. The
      HTTP layer itself is covered by `innertube/transport.rs`'s and
      `HttpStreamSizer`'s tests against local servers.

### Phase 7 deviations

- **`Segmented`**: no `Segmented` sources (see the second checkbox).
- **The provider's library is the `MoosicBox` library**: YouTube keeps no
  library the provider writes to (no likes, subscriptions, or saved
  playlists are changed on the account: account writes count against the
  account and the spec's sync is one way). Adding a YouTube item puts it in
  the library linked through `api_sources`, and the provider lists the
  library's YouTube items by their YouTube ids.
- **New setting and schema**: `syncIntervalSecs` (config layers, env, DB
  column) and the `youtube_synced_items` table, for the periodic sync and
  for removing what the account dropped without touching what the user
  added.
- **`ProfileYtDlpExtractor`**: added so the provider's extractor follows a
  profile's provisioning changes (Phase 8 wiring needs it).

Notes for Phase 8: build each profile's `StreamCache` over
`ProfileYtDlpExtractor::new(auth, provisioner)`, the provider with
`YoutubeVideoApi::builder(auth, cache).build().await`, insert it into
`MediaApis` (wrapped with `.cached()`) and into the `YoutubeVideoApis`
passed to `YoutubeApiState::with_video_apis`, call
`start_periodic_sync()`, and give the state the cache
(`with_stream_cache`) for the outdated flag. Phase 9's 403 handling should
call `StreamCache::report_forbidden` (the provider's `video_source` returns
the cached URL until it is stale).

#### Phase 7 Verification Checklist

- [x] `cargo fmt`
      `cargo fmt --all -- --check` is clean.
- [x] `cargo clippy --all-targets -p moosicbox_youtube -- -D warnings`
      Clean, also with `--all-features` and `--no-default-features` plus
      each of `db`, `ytdlp`, `db,ytdlp`, `video-api`, `video-api,ytdlp`,
      `api`, `openapi,api`, `openapi,video-api`, and `fail-on-warnings`;
      `moosicbox_youtube_models` (all features) and `moosicbox_library`
      too. `cargo doc -p moosicbox_youtube` is clean with `-D warnings`.
- [x] `cargo test -p moosicbox_youtube`
      128 unit, 8 account sync, 22 client, 15 parse, 11 cache, 13 provider,
      9 API, 15 auth, 13 extractor, 12 provision tests pass (9 live tests
      ignored); `moosicbox_youtube_models` 54; `moosicbox_library`
      `video_library` 18; `moosicbox_schema` 38. Also with
      `--no-default-features` and `video-api` alone. The postgres variants
      (`*_on_postgres`, and the schema tests that run every library
      migration including the new one) were run in verification against a
      local PostgreSQL 18 (`POSTGRES_TEST_URL`) and pass. The youtube
      crate's own `db` functions have no postgres test harness and are
      exercised on sqlite only.
    - Note: `ytdlp_extractor`'s
      `process::the_real_runner_kills_runs_that_time_out` (last changed in
      Phase 5) failed in 2 of 7 runs here with `ETXTBSY` ("Text file
      busy"): it executes a script it just wrote while other tests in the
      binary spawn processes, the classic race where a forked child still
      holds the write descriptor. It passes on rerun; this phase doesn't
      touch it.

## Phase 8: Server and App Wiring ✅ **COMPLETE**

- [x] Features `youtube` and `youtube-api` in server, moosicbox,
      app/native(+bundled), app/state, and app/tauri. Add them to
      `all-sources`.
    - PROOF: `packages/server/Cargo.toml`: `moosicbox_youtube` (`video-api`,
      `ytdlp`) and `moosicbox_video_api` optional deps, `youtube`
      (`moosicbox_config/youtube`, the media API's `auth-poll` and
      `auth-secret` forms) in `all-sources`, `youtube-api`
      (`moosicbox_youtube?/api`) in `app-apis`, `moosicbox_youtube?/openapi`
      in `openapi`, both in `fail-on-warnings`; `tempfile` dev-dependency.
    - PROOF: `packages/moosicbox/Cargo.toml` (`youtube`, `youtube-api`,
      `all-sources`; `pub use moosicbox_youtube as youtube` in
      `src/lib.rs`), `packages/app/native/Cargo.toml` (`youtube`:
      bundled, state, `auth-poll`, `auth-secret`),
      `packages/app/native/bundled/Cargo.toml` (`youtube` →
      `moosicbox_server/youtube`), `packages/app/state/Cargo.toml`,
      `packages/app/tauri/src-tauri/Cargo.toml`, each with `youtube` in
      `all-sources`. READMEs: `packages/server`, `packages/moosicbox`,
      `packages/config`, `packages/app/native/bundled`, `packages/app/state`,
      `packages/app/tauri/src-tauri`, `packages/README.md`.
    - Deviation: `youtube-api` is in server and moosicbox only. The route
      features of the other sources (`tidal-api`, `qobuz-api`, and the
      removed `yt-api`) were server-only too: the bundled app serves the
      server's `app-apis`, which includes `youtube-api`, and the app crates
      have no routes of their own to gate.
- [x] Registration, `MediaApis` insert in `profiles_event.rs`, the `/youtube`
      scope, OpenAPI
    - PROOF: `packages/youtube/src/profiles.rs` (new):
      `YoutubeProfiles` holds the provisioner, one `YoutubeAuths`, and one
      `YoutubeVideoApis`. `add`/`add_with` sign the profile in with its
      config-file layer (`YoutubeAuths::open`, new in `auth/mod.rs`), build
      its `StreamCache` over `ProfileYtDlpExtractor` and its
      `YoutubeVideoApi`, register it (stopping a replaced one), and start
      its periodic sync; `remove` stops and forgets it; `apply_provisioning`
      applies every profile's provisioning, reports failures per profile,
      and stops the updaters no profile auto-updates (none when a profile's
      settings can't be read), one run at a time; `for_data_dir` finds the
      secret key (`secret_key`: `YOUTUBE_SECRET_KEY`, else
      `SECRET_KEY_FILE` = `youtube/secret.key`) and roots managed binaries
      at `DATA_SUBDIR`; `default_options` (now also what
      `YoutubeApiState::new` uses); `api_state()`. A provisioner update
      listener clears every provider's outdated flag.
      `YoutubeVideoApis::all` is new in `provider/mod.rs`.
    - PROOF: `packages/server/src/youtube.rs` (new): `init` (source
      registration, `for_data_dir` on the app's data directory; a simulated
      server uses `YOUTUBE_SECRET_KEY` or a key made for the run),
      `profile_file_layer`, and `apply_provisioning` (spawned, logging
      failures). `packages/server/src/lib.rs`: `youtube::init` at startup,
      passed to `profiles_event::init`; with `youtube-api` the `/youtube`
      scope with `YoutubeProfiles::api_state()` as `web::Data`.
      `packages/server/src/events/profiles_event.rs`: `add_profile` puts the
      provider into `MediaApis` as a video API (`.cached()`),
      `remove_profile` removes it, and each profile change applies the
      provisioning; `AddProfileError::{ConfigFile, Youtube}`.
      `packages/server/src/api/openapi.rs` nests `/youtube`.
      `packages/app/native/src/lib.rs` `register_api_sources` registers
      `Youtube` (with `youtube` or `bmux`).
    - PROOF (routes): `packages/youtube/src/api.rs`: the status and
      provisioning routes take the profile (`ProfileName`) and use its
      sign-in's config-file layer, and report (and clear) the outdated flag
      of the profile provider's stream cache besides the state's own.
    - PROOF (tests): `packages/youtube/tests/youtube_api.rs`
      `the_routes_share_each_profiles_settings_sign_in_and_provider` (the
      profile's config file drives the status and provisioning, the
      provider's outdated cache shows in the status and setting the
      provisioning clears it, a route sign-in signs the provider in, the
      sync routes find it, re-adding replaces and stops the old one,
      removing stops it), `provisioning_is_applied_for_every_profile_and_unused_updaters_stop`
      (a managed install per profile, an orphaned updater stopped, a new
      binary clearing the outdated flag, a failing install reported, an
      unreadable profile keeping every updater), and
      `the_server_setup_finds_its_secret_key` (key file made and reused, the
      variable winning, invalid keys refused, no key);
      `packages/youtube/tests/youtube_auth.rs`
      `a_profiles_config_file_settings_go_over_the_shared_ones`;
      `packages/server/src/youtube.rs` (2 tests: the key file in the data
      directory, a broken key file failing the setup).
    - PROOF (live): a debug server (`HOME` in a scratch directory, a
      profile config file with `services.youtube` naming a missing yt-dlp)
      answered `GET /youtube/status` with that program (and
      `credentialsEncrypted: true`), `GET /youtube/sync`, listed `Youtube`
      in `GET /media-api` with its cookies form and settings, nested the 9
      `/youtube` paths in `/openapi/api-docs/openapi.json`, and
      `GET /media-api/search?apiSource=Youtube` returned live InnerTube
      results.
    - Deviation (with Phase 7's note): the server doesn't call
      `with_stream_cache`. Each profile has its own stream cache, so the
      routes find the profile's through `YoutubeVideoApis` instead;
      `with_stream_cache` stays for a state without providers.
    - Added (security): `LocalRequest` (`packages/youtube/src/api.rs`) also
      refuses requests relayed by the tunnel (its `User-Agent` or the
      internal auth header) or a reverse proxy (`Forwarded`,
      `X-Forwarded-For`, `X-Real-IP`). Wired into the server, tunnel
      requests reach it from `127.0.0.1`, which made a remote client look
      local to `PUT /youtube/auth/browser-cookies`. Covered in
      `browser_cookies_are_only_set_from_the_servers_machine`.
- [x] Config-file credentials support (`config/src/file.rs`)
    - PROOF: `packages/config/Cargo.toml` feature `youtube`
      (`moosicbox_youtube_models`, implies `file`);
      `packages/config/src/file.rs` `ServiceCredentials::youtube`
      (`YoutubeConfigLayer`) and `ProfileConfig::youtube()`; tests
      `test_load_profile_config_with_youtube_settings`,
      `test_profile_config_youtube_settings_are_optional`,
      `test_profile_config_invalid_youtube_settings_are_an_error`. The server
      reads it per profile (`load_profile_config`) and passes it to
      `YoutubeProfiles::add`.
    - Deviation: the layer is per profile (`services` lives in the
      profile's config file), not one server-wide layer in the shared
      `AuthOptions`: `YoutubeAuths::open` merges it over the shared
      options' layer, field by field, and the routes read each profile's.

Note (from Phase 6): the server gives the `YouTube` provider its secret key
(`SecretKey::from_env()`, else `SecretKey::load_or_create` on a key file in
its config directory) in the shared `AuthOptions`
(`AuthOptions::with_secret_key`, and the config file's settings with
`with_file_layer`), builds one `YoutubeAuths` from them, and passes it to the
providers and to `YoutubeApiState::with_auths`. `YoutubeApiState`'s own
`with_secret_key`/`with_file_layer` start a fresh registry, so calling them
after `with_auths` would split the routes' sign-ins from the providers'.
(Done through `YoutubeProfiles`, whose `api_state()` shares its registry.)

Notes for Phase 9: a profile's provider is
`YoutubeProfiles::video_apis().get(profile)` (the server's `YoutubeProfiles`
is built in `moosicbox_server::run` and lives in `profiles_event`'s handler
and the `/youtube` state); `MediaApis` holds its `.cached()` wrapper.

#### Phase 8 Verification Checklist

- [x] `cargo fmt`
      `cargo fmt --all -- --check` is clean.
- [x] `cargo clippy --all-targets -- -D warnings`
      The whole workspace (default features) finishes clean.
- [x] clippier feature matrix passes
      Each feature `clippier features` lists, alone, as CI's run-matrix runs
      it (`cargo clippy --all-targets --no-default-features --features
      fail-on-warnings,<feature>`; `default` with defaults):
      `moosicbox_youtube` (7), `moosicbox_youtube_models` (3),
      `moosicbox_config` (7), `moosicbox_app_state` (11) all pass;
      `moosicbox_app_native_bundled` (`default`, `all-sources`, `qobuz`,
      `tidal`, `youtube`, `tunnel`), `moosicbox_server` (`default`,
      `fail-on-warnings`, `youtube`, `youtube-api`, `all-sources`,
      `app-apis`, `all-apis`, `openapi`, `slim`, `simulator`, `qobuz`,
      `tidal`, `media-api-api`, `library`, `scan`), `moosicbox_app_native`
      and `moosicbox_app` (`youtube`, `all-sources`, `default`, and
      `bundled` for the native app), and `moosicbox` (`default`, `youtube`,
      `youtube-api`, `tidal`, `scan`) pass. Also the youtube crate's
      combinations (`db`, `video-api`, `video-api,ytdlp`, `ytdlp,db`,
      `api`, `api,openapi`), `moosicbox_config` `youtube,api`, server
      `youtube,youtube-api,openapi`, `youtube,sqlite-sqlx`,
      `youtube,media-api-api`, `slim,youtube`, and
      `moosicbox_server_simulator`.
    - Pre-existing, unrelated: `moosicbox` with `qobuz` (and so
      `all-sources`) alone fails in `moosicbox_qobuz` without its `db`
      feature (`sign_in_auth`'s `?` on `UsernamePasswordAuth::build`, from
      the shared `api_auth` extraction); it fails the same way before this
      phase. A short `moosicbox_server_simulator` run panics in its client
      (`tokio::time` outside a tokio runtime in the health checker or fault
      injector), before this phase too.
    - Tests: `moosicbox_youtube` (129 unit; `youtube_api` 12,
      `youtube_auth` 16, and the other suites unchanged and passing),
      `moosicbox_config` (47 + 3 youtube), `moosicbox_server --lib` (24),
      `moosicbox_app_native --lib` (61).

## Phase 9: Playback Through the Server ✅ **COMPLETE**

- [x] `/files/media` passthrough for YouTube `RemoteUrl`: chunked Range
      fetching (chunk size from the Phase 0 measurement), client Range
      support, correct `audio/webm` and `audio/mp4` content types
    - PROOF: `packages/files/src/files/remote.rs`:
      `RemoteLocation::open_range(start, end)` streams a remote source's
      bytes in bounded ranges of at most `DEFAULT_CHUNK_SIZE` (10 MiB, the
      Phase 0 measurement; `with_chunk_size` for tests) asked for back to
      back (`Chunked`): the first range is requested before it returns (a
      source that can't be read fails before the response starts), the
      resource's length is learnt from `Content-Range`/`Content-Length`
      (`known_len`) or a short or `416` answer, a range cut short is asked
      for again from where it stopped (`MAX_RECONNECT_ATTEMPTS`), and an
      upstream that ignores ranges is read whole only from the start.
      Passthrough reads (`request_track_bytes_from_url` in
      `files/track.rs`, replacing the open-ended
      `ResumableUrlStreamState`) and the pipeline's ranged reads
      (`RefreshingFetcher`, whose `HttpRangeSource` asks open-ended ranges)
      go through it. Client ranges and the content types were already
      served by `track_http::passthrough` (`StreamFormat::content_type`:
      `audio/webm` for Opus in `WebM`, `audio/mp4` for AAC in MP4).
    - PROOF: tests: `remote.rs`
      (`bytes_are_fetched_in_bounded_ranges_back_to_back`,
      `a_range_is_fetched_within_its_bounds`,
      `a_resource_of_unknown_length_ends_where_the_upstream_says`,
      `an_upstream_ignoring_ranges_is_read_from_the_start_only`), the
      resume tests in `track.rs`, and `packages/youtube/tests/playback.rs`
      (`passthrough_serves_the_format_as_it_is_with_the_clients_ranges`:
      itag 251 and 140 pass through byte for byte as `audio/webm` and
      `audio/mp4` with `Accept-Ranges`, `bytes=1000-1999`, a suffix range,
      and `416` past the end, googlevideo asked only bounded ranges;
      `a_long_stream_is_fetched_in_bounded_ranges`: 25 MiB sized with a
      one-byte range then fetched as `0-10485759`, `10485760-20971519`,
      `20971520-26214399`, and a client range across a boundary).
- [x] Transcode path via the audio pipeline to the requested `PlaybackQuality`
      (UPnP always receives its requested format)
    - PROOF: the shared-run and time-seek transcodes read a `RemoteUrl`
      through `RefreshingFetcher` (bounded ranges, renewal);
      `files/track_stream.rs` `transcode_to` now sizes a remote source with
      a `HEAD` through its `RemoteLocation` (`sized_location`) when the
      length isn't given, since MP4 (itag 140) reads its index from the
      end and failed with "cannot seek from the end of a stream of unknown
      length" (`decode_pipeline_at` reads through that same location).
      UPnP: `packages/upnp/src/player.rs` `renderer_quality` already asks
      FLAC for a video whose catalog has no format (every `YouTube` video)
      when the session plays `Source`, and keeps any format asked for
      (`a_renderer_is_never_handed_a_video_container`).
    - PROOF: `packages/youtube/tests/playback.rs`
      (`a_transcode_is_the_format_asked_for`: both formats as FLAC with
      DLNA request headers, `audio/flac`, `contentFeatures.dlna.org`, every
      frame decoded; as 128 kbps MP3, `audio/mpeg`).
- [x] Re-resolve and resume at byte offset on 403 or expiry mid-stream
    - PROOF: `packages/video_api/src/lib.rs`:
      `VideoApi::refresh_video_source(video, refused, quality)` (default:
      `video_source` again; `CachedVideoApi` passes it through);
      `packages/media_api/src/lib.rs`: `MediaApis::refresh_refused_source`
      (asks the API of the refused stream's `media()`).
      `packages/files/src/files/remote.rs`: `SourceRefresher` takes a
      `RenewReason` (`Expiring`, or `Refused { source, status }` with the
      source as resolved); `RemoteLocation::send` renews a refused URL up
      to `MAX_RENEWALS` (2) times, so a URL refused again after a fresh
      resolution is reported too; `track.rs`
      `refresh_refused_media_source` and `media_source_refresher` (an
      expiring URL is resolved again, a refused one reported). Every chunk
      request goes through it, so a stream resumes at its byte offset from
      the new URL. `packages/youtube/src/extract/cache.rs`:
      `StreamCache::report_forbidden_url(video_id, url, ctx)` (file serving
      knows the URL, not the extraction; `report_forbidden` shares its
      logic); `packages/youtube/src/provider/mod.rs`:
      `refresh_video_source` reports the URL and selects from the new
      extraction (`selected_source`). Expiry: the cache's 30 min margin
      makes a renewal near `expires_at` re-extract.
    - PROOF: tests: `remote.rs`
      (`a_refused_range_renews_the_url_and_resumes_at_its_offset`,
      `a_url_refused_again_after_renewal_fails_the_stream`),
      `media_api/src/tests.rs`
      (`a_refused_stream_is_reported_to_the_api_that_resolved_it`),
      `video_api/src/tests.rs`
      (`a_refused_stream_is_resolved_again_by_default_and_never_cached`),
      `files/tests/media_endpoint.rs` (`a_refused_url_is_resolved_again`
      checks the refused URL was reported; `an_expired_url_...` that it
      wasn't), `youtube/tests/stream_cache.rs`
      (`a_403_reported_by_url_re_extracts_once_then_reports_an_outdated_extractor`,
      `a_403_reported_by_url_fails_when_extracting_again_fails`),
      `youtube/tests/video_api.rs`
      (`a_refused_stream_is_extracted_again_once_then_reported_outdated`),
      and `youtube/tests/playback.rs`
      (`a_403_mid_stream_extracts_again_and_resumes_at_the_byte_offset`:
      the first URL refused at the second 10 MiB range, extracted again,
      resumed at byte 10 485 760 from the new URL, body byte-identical;
      `a_403_after_a_fresh_extraction_reports_an_outdated_extractor`: the
      body breaks off, two extractions only, `StreamCache::status()`
      outdated).
- [x] Next-item prefetch-resolve in the player and session
    - PROOF: player: `packages/files/src/api.rs` `POST /files/media/prefetch`
      (`media_prefetch_endpoint`, `GetMediaPrefetchQuery`: `type`, `id`,
      `source`, `quality`, `video`; `204`, in the OpenAPI `Api`) resolves
      an item's stream into the server's source cache;
      `packages/player/src/lib.rs` `prefetch_media` posts it (URL built by
      `media_route_url`, which `get_media_url` now shares), and
      `play_playback`'s loop calls `prefetch_next` for the entry
      `next_position` names (`item_to_prefetch`: another entry, not a
      local file) while the current one plays. Session:
      `packages/audio_pipeline/src/nodes/sequencer.rs` opens the following
      track on a thread of its own (`Ahead::{Opening, Open}`), so opening
      a remote track (the server resolving it, then the `HEAD` for its
      length) no longer stalls the playing track; one that fails ahead is
      opened again when due.
    - PROOF: tests: `files/tests/media_endpoint.rs`
      (`a_prefetched_item_plays_from_the_source_it_resolved`: one
      resolution for the prefetch and the play; `404`/`400`s),
      `player/tests/video_item.rs`
      (`the_next_item_is_resolved_ahead_through_the_server`),
      `player/src/lib.rs`
      (`the_next_item_is_resolved_ahead_unless_it_plays_from_a_file`),
      `audio_pipeline/tests/sequencer_simulated.rs`
      (`the_next_track_opens_while_the_current_one_plays`: the current
      track is heard while the next one's opener blocks, gapless after;
      `a_next_track_failing_to_open_ahead_is_retried_when_due`).
- [x] WebM seeks land on the exact frame: after a Cue seek, discard the
      packets before the target (Phase 0 finding). Then flip
      `packages/audio_decoder/tests/youtube_formats.rs`
      `itag_251_seeks_to_the_cue_point_over_http` to expect
      `ITAG_251_FRAMES - ITAG_251_SEEK_4S` decoded frames. Seeks past the end
      are clamped to the known duration.
    - PROOF: `packages/audio_decoder/src/pipeline.rs`: the decoder positions
      packets after a seek from the first one's timestamp, snapped to the
      packet grid when that is within two of the container's ticks
      (`timestamp_tolerance`, `snapped`: `WebM`'s milliseconds can't name a
      frame), plus the exact frames decoded since (`Skip`, `cursor`), and
      drops everything before the target. The demuxer seeks an Opus track
      from `OPUS_SEEK_PRE_ROLL` (80 ms, RFC 7845) before the target and
      reports the target; reads the packet a Matroska seek found before
      the next seek (symphonia 0.6.1 hands it out first otherwise: the
      Phase 0 "decoded from the start" was this); counts positions from a
      first packet that starts before zero with nothing to trim it
      (`origin`: Opus in `WebM`, whose timestamps leave the codec delay
      out); lands at the end of a stream of known length for a seek at or
      past it, and ends a stream the container finds nothing after
      (`ReadState::Ended`) instead of failing. The decoder positions a
      trimmed first packet at zero. `packages/files/src/files/track_stream.rs`
      `transcode_to` checks where a time seek landed and still refuses a
      transcode starting past a stated length (`416`, the
      `a_time_seek_past_the_end_is_not_satisfiable` contract).
    - PROOF: tests: `youtube_formats.rs`
      (`itag_251_seeks_to_the_cue_point_over_http` renamed
      `itag_251_seeks_to_the_exact_frame_over_http`, expecting
      `ITAG_251_FRAMES - ITAG_251_SEEK_4S`; new
      `seeks_past_the_end_land_at_the_end_and_seeking_back_plays` for both
      formats), `pipeline.rs`
      (`coarse_timestamps_snap_to_the_packet_grid_within_their_precision`),
      and `youtube/tests/playback.rs` (`a_time_seek_starts_on_the_exact_frame`:
      `seek=4` through the server is exactly the frames after 4 s in both
      formats; `seek=600` is `416` for the MP4, which states its length,
      and the empty end of the stream for the `WebM`, which doesn't).
- [x] Tests: fake googlevideo server covering Range, a 403 mid-stream, and
      seeking. Passthrough vs transcode.
    - PROOF: `packages/youtube/tests/playback.rs` (new, 6 tests): a
      googlevideo stand-in (`Googlevideo`: `206`/`416`/`200` like
      googlevideo, scripted `403`s, every request recorded), the provider
      over a scripted extractor (`ScriptedExtractor`) and a `player`-only
      `InnerTube` transport, served by the real `/files` routes. Each test
      has a profile and videos of its own. New dev-dependencies:
      `moosicbox_files` (`api`, AAC/Opus decoders, FLAC/MP3 encoders,
      `track-range`), `moosicbox_media_api` (`api`),
      `moosicbox_audio_decoder`, `moosicbox_audio_pipeline`, `symphonia`.

### Phase 9 deviations

- **Positions count decoded frames.** A stream whose first packet starts
  before zero with nothing to trim it (Opus in `WebM`) is counted from that
  packet, so a seek lands where playing from the start would be at that
  time. `video_containers.rs`' `OPUS_FRAMES_AFTER_1S` is now
  `OPUS_FRAMES - 48_000` (it was 240 frames short).
- **The Opus 0.5 s seek characterization line changed**
  (`audio_decoder/tests/characterization.golden`): the 80 ms pre-roll makes
  the audio after an Opus seek match the full decode (max difference
  0.0049, was 0.071). Frame counts are unchanged.
- **Every remote URL is read in bounded ranges**, not only `YouTube`'s: a
  bounded `Range` is plain HTTP, and an upstream ignoring ranges is still
  read whole from the start.
- **Refused URLs are renewed twice per request**: the second report is what
  tells `YouTube`'s cache that the fresh extraction was refused too
  (otherwise the stream failed without the cache ever seeing it).
- **Prefetch is a server route** (`POST /files/media/prefetch`) the player
  calls. The tunnel sender relays it like any route it doesn't answer
  itself (proxied to the server's own address; verification found the
  earlier note that it isn't relayed was wrong):
  `packages/tunnel_sender/src/sender.rs` test
  `a_prefetch_is_relayed_to_the_server`.
- **A seek past the end** lands at the end in the pipeline (a playing
  session carries on); over HTTP a time seek past a stated length is still
  `416`, and past the end of a `WebM` without one (`YouTube`'s Opus) is an
  empty transcode.
- **Pre-existing, unrelated:** `audio_decoder`'s `segmented_decode`
  (`segments_of_unknown_size_are_refused`,
  `a_segment_that_ends_early_fails_instead_of_hanging`) fails about 1 run
  in 15 under load ("no suitable format reader found" at probe), at the
  same rate on the base commit.

#### Phase 9 Verification Checklist

- [x] `cargo fmt`
      `cargo fmt --all -- --check` is clean.
- [x] `cargo clippy --all-targets -- -D warnings`
      The whole workspace finishes clean; also per package with their test
      features: `moosicbox_files --features track-range`,
      `moosicbox_audio_pipeline --features simulator`,
      `moosicbox_audio_decoder --all-features`, `moosicbox_media_api
      --features test-utils`, `moosicbox_player --no-default-features`.
- [x] `cargo test -p moosicbox_files -p moosicbox_player -p moosicbox_youtube`
      `moosicbox_files` (99 lib; `media_endpoint` 7, `track_response` 10,
      the rest unchanged) and `moosicbox_youtube` (129 lib; `playback` 6,
      `stream_cache` 13, `video_api` 14, the rest unchanged) pass in that
      run. `moosicbox_player` passes on its own (97 lib; `session` 10,
      `video_item` 4, `zone` 1, ...; with the shell's `LD_LIBRARY_PATH`
      unset, as in spec/media); in the three-package run its `session`,
      `zone`, and `video_item` suites time out waiting for the device,
      exactly as on the base commit (fd76a50ea, checked in a worktree):
      one build unifies the dev-dependencies' features (`switchy_time`'s
      simulator, which the youtube tests enable), so the players' real-time
      clocks don't advance. Also passing: `moosicbox_audio_decoder
      --all-features` (with the `segmented_decode` flake above),
      `moosicbox_audio_pipeline --features simulator` (`sequencer_simulated`
      13), `moosicbox_media_api --features test-utils`,
      `moosicbox_video_api`.

## Phase 10: Downloads (audio-only extraction) ✅ **COMPLETE**

- [x] Downloader for `Video`: select an audio-only format. Remux
      Opus/WebM → Ogg Opus (`.opus`, packet copy via pipeline Ogg writer) and
      keep AAC/MP4 as `.m4a`.
      `packages/downloader/src/video.rs`: `download_video_id` resolves the
      video's stream for `MediaQualityRequest::audio_only(quality)` through
      `files::get_media_source` (the provider's `select_format`), fetches it
      with `files::passthrough_bytes` (bounded ranges, refused URLs renewed
      through `media_source_refresher`, resumed from a partial file, a stalled
      read retried where the file ends), and saves it as `VideoAudioFile`
      (`for_stream`: Opus in `WebM`/Matroska → `OggOpus`, AAC in MP4 → `M4a`,
      `NotAudioOnly` for a stream with video, `UnsupportedFormat` otherwise).
      `packages/downloader/src/remux/mod.rs`: `webm_opus_to_ogg` copies every
      packet into `moosicbox_ogg_opus::OggOpusWriter` (the pipeline's Ogg
      writer) under the track's `OpusHead`, trimming the end by the last
      block's `DiscardPadding` (`RemuxedOpus`, `RemuxError`);
      `remux/webm.rs`: `WebmOpusReader` (no, Xiph, fixed, and EBML lacing;
      unknown-size segments and clusters). The fetched `.webm` is remuxed to
      `.opus.part`, renamed into place, and removed. Video tasks:
      `DownloadItem::Video` (`db/models.rs`, stored by `create_download_task`
      in `db/mod.rs`), `ApiDownloadItem::Video`/`StrippedApiDownloadItem::Video`
      (`api/models.rs`), `Downloader::download_video_id` (`MoosicboxDownloader`
      now holds `MediaApis`), the queue's `DownloadItem::Video` arm
      (`queue.rs`, `record_saved_path`, `ProcessDownloadQueueError::DownloadVideo`),
      `DownloadRequest.video_id`/`video_ids`, `download(request, db,
      media_apis)` (`DownloadError::VideoApiNotFound`/`InvalidVideoSource`,
      `400`), and `POST /downloader/download?videoId=&videoIds=` (`api/mod.rs`).
      Migration `2026-12-07-130000_add_video_downloads` (sqlite + postgres)
      adds `download_tasks.video_id`/`video`/`channel_id`/`channel`. The app's
      downloads page shows video tasks (`app/native/ui/src/downloads.rs`).
- [x] Tags: title, channel as artist, upload date, thumbnail as cover. Files are
      stored under a channel-based path layout.
      `video.rs`: `VideoTags` (`new(video, cover)`: title, channel, published
      date as `YYYY-MM-DD`) → `opus_tags()` (`TITLE`, `ARTIST`, `DATE`,
      `METADATA_BLOCK_PICTURE` from `CoverArt::metadata_block_picture`, the
      FLAC front-cover block) written as the Ogg Opus comment header by the
      remux, or `write_mp4(path)` (MP4 atoms through `moosicbox_audiotags`,
      fragmented MP4 included). `fetch_cover` takes the largest JPEG/PNG
      thumbnail (WebP skipped, failures logged). `video_download_path`:
      `<dir>/<channel>/<title>_<id>.opus` (`sanitize_filename`d,
      `Unknown_Channel` without a channel); `get_create_download_tasks_for_video_ids`
      creates the tasks.
- [x] The downloaded file links back to the library `videos` row (local origin)
      `video.rs` `link_library_video`: `moosicbox_library::video::add_video`
      then `moosicbox_library::db::video::set_video_file` (`file` set, `source`
      `LOCAL`; `get_video_file`, `get_video_files`). `LibraryVideoApi::video_source`
      is the file (`LocalFilePath`, format from the extension; `None` without
      one or when it's gone) and `video_size` its length
      (`packages/library/src/video.rs`), so `MediaApis` resolves the library
      video (origin `LOCAL`) to the file. Migration
      `2026-12-07-130000_add_video_downloads` adds `videos.file`; local scans
      leave videos' files out (`packages/scan/src/local.rs`).
- [x] Tests: remux produces a valid decodable Ogg Opus. Tags present.
      `downloader/src/remux/tests.rs`: `youtube_opus_is_copied_packet_for_packet_into_a_decodable_ogg_opus`
      (the captured itag 251: 385 packets byte-identical, pre-skip 312,
      368 919 decoded frames as FFmpeg finds), `laced_blocks_of_every_kind_are_split_into_their_frames`,
      `padding_only_trims_the_end_of_the_stream`, `the_last_blocks_discard_padding_is_read_with_its_last_frame`,
      `padding_is_rounded_to_the_nearest_sample_and_negative_padding_drops_nothing`,
      `what_is_not_a_webm_opus_stream_is_refused`, `a_broken_webm_opus_stream_is_refused`.
      `downloader/src/video/tests.rs`: formats, paths, covers (picture block,
      thumbnail choice over HTTP), tags (`a_youtube_m4a_is_tagged_in_place_and_still_decodes`),
      end to end over a `FakeVideoApi` (`a_youtube_opus_stream_is_saved_as_a_tagged_ogg_opus_linked_to_the_library`,
      `a_youtube_aac_stream_is_kept_as_a_tagged_m4a_linked_to_the_library`,
      `a_partial_download_is_resumed_where_it_stopped`,
      `what_has_no_audio_only_stream_is_not_downloaded`), tasks, and
      requests. `db/models.rs`, `db/mod.rs` (`a_video_task_is_stored_with_its_video_and_channel_once`),
      `queue.rs` (`a_video_saved_as_another_file_updates_its_task_path`),
      `api/mod.rs` (`videos_are_queued_by_id_and_refused_from_where_they_cant_come`).
      `youtube/tests/download.rs`: itag 251 → tagged `.opus` and itag 140 →
      tagged `.m4a` through the provider from the fake googlevideo (now in
      `tests/common/googlevideo.rs`, shared with `playback.rs`), a video
      without a stream, and a task through the download queue; each checks
      the library video plays the file. `library/tests/video_library.rs`
      `a_downloaded_video_plays_its_file`, `scan/tests/scan_database.rs`
      `downloaded_videos_on_sqlite`, `schema` `test_video_download_columns_are_added`,
      `app/native/ui` `a_video_download_shows_its_title_channel_file_and_progress`.

### Phase 10 deviations

- **The remux reads the `WebM` itself** rather than through the pipeline's
  `SymphoniaDemuxer`: symphonia 0.6.1's Matroska reader parses
  `DiscardPadding` but never applies it (`trim_end` is always 0), so the
  Ogg file would keep the encoder's end padding (369 samples in the fixture)
  and decode longer than the source. `WebmOpusReader` is a small,
  audio-only reader of what a packet copy needs; the packets still go
  through the pipeline's Ogg writer (`OggOpusWriter`).
- **The library video becomes local.** Linking the file sets the row's
  `source` to `LOCAL` (its `api_sources` keep the YouTube id), which is what
  makes origin-based resolution play the file; the media spec's "the
  library keeps no video files" is updated. Removing the video from the
  library leaves the file on disk, as removing a track from the library
  does.
- **Downloading adds the video to the library as saved**, the way a
  downloaded track is scanned in: the link needs a library row.
- **Only audio-only Opus (`WebM`/Matroska) and AAC (MP4) streams are
  downloaded**; a muxed or other stream is refused (`NotAudioOnly`,
  `UnsupportedFormat`) rather than transcoded.
- **Video tasks have columns of their own** (`video_id`, `video`,
  `channel_id`, `channel`) rather than reusing the track and artist ones;
  `DownloadItem::album_id`/`artist_id`/`artist` are now `Option`s.
- **Shared test harness.** `playback.rs`' googlevideo fake, scripted
  extractor, and `player`-only transport moved to
  `tests/common/googlevideo.rs`; the transport can give videos a thumbnail
  URL (`PlayerOnly::with_thumbnail`).
- **`set_downloader_settings` and `DOWNLOAD_HISTORY_STATES` are built only
  with `api`** (and the former for tests): `moosicbox_youtube`'s
  dev-dependency builds the downloader without `api`, where they were dead
  code.

#### Phase 10 Verification Checklist

- [x] `cargo fmt`
      Workspace `cargo fmt` changes nothing.
- [x] `cargo clippy --all-targets -- -D warnings`
      The workspace-wide run is clean (verification pass). Also clean per
      package: `moosicbox_downloader` (default, `--all-features`,
      `--no-default-features`), `moosicbox_youtube`, `moosicbox_library`,
      `moosicbox_scan`, `moosicbox_schema` (`--all-features`),
      `moosicbox_app_native_ui`.
- [x] `cargo test -p moosicbox_downloader -p moosicbox_youtube`
      `moosicbox_downloader` 147 lib + 1 doc; `moosicbox_youtube` 129 lib,
      `download` 4, `playback` 6, the rest unchanged. Also passing:
      `moosicbox_library --test video_library` (20), `moosicbox_scan --test
      scan_database` (8), `moosicbox_schema --features sqlite` (39),
      `moosicbox_app_native_ui` downloads tests. Note: testing
      `moosicbox_library` or `moosicbox_scan` in one `cargo test` with
      `moosicbox_youtube` fails three time-based tests
      (`cache::tests::get_or_set_to_cache_recomputes_value_when_expired`,
      `db::tests::test_purging_deletes_long_missing_tracks_and_what_they_leave_empty`,
      `scan_database` `missing_files_on_sqlite`): `moosicbox_youtube`'s
      dev-dependency on `switchy_time` with `simulator` (from before this
      phase) unifies into them. Each passes tested on its own.

## Phase 11: UI (audio-only presentation) 🟡 **IMPLEMENTED** (the cookies-mode manual check waits for an account)

- [x] Settings: YouTube section with auth mode selector, cookies paste or
      upload, OAuth poll, PO-token config, yt-dlp provisioning and status
      (version, update now), preferred audio format
      `packages/app/native/ui/src/youtube.rs`: `youtube_settings` renders,
      under YouTube's own sign-in in the music services' settings
      (`settings::music_api_settings_section_with_extras`, the services'
      extras by id), the sign-in (`Signed in with:`, whether credentials are
      encrypted, the auth mode dropdown, "Upload cookies.txt" when the host
      has a file picker, the browser form in browser-cookies mode, a note in
      OAuth mode), the PO token, the account sync (last synced, interval,
      "Sync now"), and yt-dlp (version, outdated and missing-runtime
      warnings, JavaScript runtime, program, managed install, "Update now",
      and the provisioning form). Form parsing is in the UI crate
      (`auth_mode_from_form`, `browser_cookies_from_form`,
      `po_token_from_form`, `provisioning_from_form`, `FormError`), with
      `sync_report_message` and `update_outcome_message`. The paste form
      (`Secret`) and the OAuth poll (`Poll`) are the generic source sign-in,
      which follows the auth mode. The preferred audio format is the
      provider's setting, now a dropdown: `SourceSetting.choices`
      (`packages/music_api/models/src/lib.rs`, rendered by
      `settings::setting_choice`; YouTube offers
      `PreferredAudioFormat::ALL`). App routes
      (`packages/app/native/src/youtube.rs`, feature `youtube`):
      `/settings/youtube`, `/settings/youtube/{auth-mode, cookies-file,
      browser-cookies, po-token, provisioning, provisioning/update, sync}`,
      passing to the server's `/youtube` endpoints and answering with the
      section (or, after a sign-in change, every service's settings);
      `/settings/music-api-settings` brings the section along
      (`youtube::settings_extras`). The
      upload uses a new `Host::pick_file`/`can_pick_files`
      (`packages/app/native/src/host.rs`; the Tauri host implements it on
      desktop, `packages/app/tauri/src-tauri/src/host.rs`). Tests: the
      `youtube` module (12), `settings` (`a_setting_with_choices_is_a_dropdown_of_them`,
      `a_service_shows_its_own_settings_under_its_sign_in`),
      `music_api/models` `a_setting_lists_its_choices_only_when_it_has_some`,
      `youtube/tests/video_api.rs` (the format's choices), and
      `packages/app/native/tests/youtube_settings.rs` (11: the app against a
      server answering `/youtube` like the provider's routes: loading,
      mode changes, refused sign-ins, invalid forms, PO token,
      provisioning set/clear/update, sync, no file picker, and, through a
      test `Host`, an uploaded `cookies.txt` signing in, a cancelled pick,
      an unreadable file, and a file the server refuses).
- [x] Search: Videos, Channels, and Playlists sections
      Built in spec/media Phase 7 (`packages/app/native/ui/src/search.rs`
      `results_content`: music results, then "Videos", "Channels" and
      "Playlists"); the provider's search maps InnerTube's mixed results onto
      them (`YoutubeVideoApi::search`). Each source's tab now has an id
      (`results_tab_id`, test `each_source_has_a_tab_for_its_results`), and
      the screenshot `seeded-youtube-search` shows YouTube's sections.
- [x] Channel page (uploads plus playlists, paged), playlist page (paged),
      video rows with thumbnail, channel, duration, and published date
      `channels.rs`: `channel_videos`/`channel_playlists` render a page
      (`CHANNEL_PAGE_SIZE` 30) and a button that loads the next once
      revealed (`cards_page`, `channel_videos_page_url`,
      `channel_playlists_page_url`). `video_playlists.rs`: the page shows the
      first page of videos (`VIDEO_PLAYLIST_PAGE_SIZE` 100) and
      `video_playlist_rows` ends with a row that loads the next
      (`/video-playlists/videos`); each row has the thumbnail and title, the
      channel, the publish date, the time and the actions, under
      `albums::media_table_with_columns`; the summary counts videos
      (`videos_summary`). App routes in `packages/app/native/src/videos.rs`
      (`channel_videos_route`, `channel_playlists_route` with
      `offset`/`limit`, `video_playlist_videos_route`). Times of an hour or
      more read `1:23:31` (`formatting::TimeFormat` gave `1:83:31`). Tests:
      `channels.rs` (8), `video_playlists.rs` (6), `formatting.rs`, and
      `packages/app/native/tests/video_pages.rs` (channel pages, a playlist's
      later pages).
- [x] Add to library, favorite, and download actions. "YouTube Opus 160k"
      style quality label in `formatting.rs`.
      Library: `video_library.rs` (`VideoLibraryKind`,
      `video_library_button`, `/video-library?kind=&source=&id=`, POST adds
      and DELETE removes through `/video-api/{video,channel,playlist}`,
      answered with the button by its id), on the channel and playlist pages
      and in the video menu (`menus::video_menu`) for a source's items.
      Favorite: liking videos (spec/media Phase 7) stays in the menu and
      rows. Download: the video menu's "Download" (`media::video_origin`:
      the source and id a video comes from) and the playlist page's
      "Download" (`OnClick::Post`), sent by `routes::download` as
      `videoId`, or a playlist's ids in batches of 50 `videoIds`. Quality:
      `formatting::format_stream_quality` ("YouTube Opus 160k"; a lossless
      stream's rate and depth; no source for a local file) and
      `audio_codec_name`; the now playing page shows it for a video
      (`media::video_quality_url`, app route `/video-quality`) from the new
      `GET /video-api/video/stream-format` (`moosicbox_video_api_api`, the
      format the video plays from at the default quality). Tests:
      `formatting.rs` `stream_quality` (4), `media.rs`, `menus.rs`
      (`test_a_source_video_is_added_to_the_library_and_downloaded`),
      `video_library.rs` (3), `now_playing.rs`, `video_api/api/tests/api.rs`
      (`a_videos_stream_format_is_the_one_it_plays_from`), `video_pages.rs`
      (`source_items_are_added_to_and_removed_from_the_library`,
      `videos_and_whole_video_playlists_are_downloaded`,
      `a_video_plays_as_the_quality_of_its_stream`).
- [x] Replace the "Sign in to Tidal or Qobuz" copy with source-generic text
      The new releases page already named the signed-out services that list
      new releases from the server (a video source never does); it now names
      them as alternatives (`new_releases::or_list`: "Tidal, Qobuz or
      Deezer"). The remaining music-only copy is generic: "None of your
      services list new releases.", "This server has no services to sign in
      to", the setup page's "streaming services", the search placeholder
      "Search for music and videos", and the app's profile messages
      (`routes.rs`). The egui layout snapshots `search-open` and `settings`
      re-blessed.
- [x] Screenshot baselines for the new pages (inside the Nix shell, LFS)
      `packages/hyperchad/renderer/egui/scripts/scenarios/seeded-youtube-{search,channel,playlist,settings}.json`
      and their baselines (`youtube-search`, `youtube-channel`,
      `youtube-playlist`, `youtube-settings`, `youtube-yt-dlp`), committed
      inside the Nix shell as LFS objects. The seeded server's YouTube is a
      stand-in, `scripts/fake_youtube.py`: InnerTube from the captured
      fixtures (a search for "blender", any `UC…` channel, any `VL…`
      playlist, each list's next page, then empty pages), thumbnails
      rewritten to PNGs made from their URLs, and a stand-in `yt-dlp` on the
      server's `PATH` (version 2026.11.23, a Deno runtime). The server finds
      it through the new `YOUTUBE_INNERTUBE_URL`
      (`moosicbox_youtube::profiles::INNERTUBE_URL_ENV`,
      `YoutubeProfiles::with_innertube_url[_from_env]`, read by
      `packages/server/src/youtube.rs`; tests
      `profiles_ask_the_innertube_endpoint_they_are_given` and
      `the_innertube_endpoint_comes_from_the_environment` in
      `youtube/tests/youtube_api.rs`). The suite's app is built with
      `youtube` (`visual_suite.py`), which adds the YouTube search tab:
      `seeded-search`, `seeded-shortcuts`, `seeded-search-as-you-type` and
      `seeded-ime-search` re-blessed (the IME scenario's "No results" is the
      library's now), and `seeded-external-link` scrolls once more on the
      longer settings page. Python tests: `test_visual_suite.py`
      `FakeYoutube` (6).

### Phase 11 deviations

- **YouTube's own settings sit under its sign-in, rendered with the music
  services.** The generic source section keeps the paste form (`Secret`),
  the OAuth poll (`Poll`) and the source settings; `YoutubeSettings` adds
  the rest below it. It's rendered in the same answer, not loaded by a
  placeholder: the egui renderer drops a `load` that the settings' periodic
  section reload cancels and never asks again.
- **The preferred audio format is a generic source setting with choices**
  (`SourceSetting.choices`, a dropdown) rather than a YouTube-only control.
- **Uploading cookies needs the host's file picker** (`Host::pick_file`;
  the Tauri app on desktop). Elsewhere the cookies are pasted.
- **The quality label comes from the server.** A video's catalogue entry
  has no stream format (the source picks it on resolution), so the now
  playing page asks `GET /video-api/video/stream-format` (the format the
  video plays from at the default quality; a cached resolution answers at
  once) and shows "YouTube Opus 137k" in place of "Video".
- **"Favorite" is liking for videos** (spec/media Phase 7); channels and
  playlists are saved to the library ("Add to Library"), which is also
  what account sync fills. Whether a source item is already in the
  library isn't looked up: the button starts at "Add to Library".
- **The "Sign in to Tidal or Qobuz" copy was already generated** from the
  server's sources that list new releases (spec/media); this phase made it
  read as alternatives and made the rest of the music-only copy generic.
- **Times of an hour or more were wrong everywhere** (`1:83:31`); fixed in
  `TimeFormat`, whose tests had codified the bug.
- **Listing downloads failed while a video downloaded** (500: the task's
  `.opus` doesn't exist while its `.webm` is fetched). Found by the manual
  check; `downloader::api::downloaded_len` counts a file not made yet as
  nothing downloaded (`a_file_not_made_yet_has_nothing_downloaded`).

#### Phase 11 Verification Checklist

- [x] `cargo fmt`
      `cargo fmt --all -- --check` passes.
- [x] `cargo clippy --all-targets -- -D warnings`
      Clean workspace-wide (inside `nix develop`, so the Tauri app and its
      new `pick_file` are linted too), and per package for
      `moosicbox_app_native_ui` (default, `--no-default-features`, and with
      only `youtube`), `moosicbox_app_native` (default,
      `--no-default-features`, and with only `youtube`),
      `moosicbox_downloader` and `moosicbox_youtube`. Tests:
      `moosicbox_app_native_ui` 266 + 4 (egui layout, `search-open` and
      `settings` re-blessed) + 2, `moosicbox_app_native` `youtube_settings`
      11 and `video_pages` 9 (each run on its own, `LD_LIBRARY_PATH` unset),
      `moosicbox_video_api_api` 12, `moosicbox_youtube` `youtube_api` 14 and
      `video_api` (settings), `moosicbox_music_api_models`,
      `moosicbox_media_api(_api)`, `moosicbox_downloader` `api` 34.
- [x] Screenshot tests pass
      `run-visual-suite` (inside `nix develop .#egui-visual-test`): every
      scenario matches its baseline, the new `seeded-youtube-*` ones
      included (stable over repeated runs), except `seeded-volume-drag` and
      `wayland-seeded-volume-drag`, whose drag never lowers the volume
      (recorded failing on the base in spec/media Phase 7).
      `settings-disconnected` matches every capture but can fail its final
      handshake ("stale request revision/frame") when the machine is busy
      building; it passed 3 of 3 runs on an idle machine. Re-verified:
      the full suite again matched every capture with the same three
      exceptions, and `settings-disconnected` fails its handshake under
      load just as often with an app built without `youtube`, so the flake
      isn't this phase's. The Python tests
      pass (61).
- [ ] Manual end to end: anonymous search → play → seek → add to favorites →
      download; cookies mode → liked sync
      Anonymous, done against the real YouTube through the server's HTTP
      API (what the app's routes call; the app's side of each step is
      covered by `video_pages.rs`, `youtube_settings.rs` and the
      screenshots): a server built with `--features all-encoders`, yt-dlp
      2026.11.23 from the flake (Deno found): search "blender open movie
      spring" (50 results, 48 videos), play "Spring - Blender Open Movie"
      (`/files/media`, a 206 of `audio/webm`, source OPUS, 4 s to first
      byte), seek by range (bytes 4000000-…) and by time (`seek=60`:
      Ogg Opus, FLAC and MP3 transcodes, tier `time-seek`), the stream
      format (WebM Opus, 137 434 bps: "YouTube Opus 137k"), like it, add
      it to the library, and download it (finished as
      `Blender_Studio/Spring___Blender_Open_Movie_WhWc3b3KhnY.opus`). Not
      done: cookies mode and liked sync need a signed-in account's
      cookies, which this environment doesn't have (as in Phase 0); the
      sync itself is covered by `tests/account_sync.rs` and the app's
      "Sync now" by `youtube_settings.rs`. A server built without
      encoders (the visual suite's) refuses time seeks of a video with 400
      "encoding … is not supported by this build", as for any source.
      Re-run anonymously on 2026-12-07 (final audit, a `cargo server:debug`
      build, sqlite, a fresh `HOME`, the flake's yt-dlp 2026.11.23 with Deno
      2.9.8 reported by `/youtube/status`): `/media-api/search?query=big buck
      bunny blender&apiSource=Youtube` (50 results, 2.9 s);
      `/video-api/video/stream-format` for `YE7VzlLtp-4` (WebM Opus 48 kHz
      stereo, 130 501 bps, 5.8 s cold); `/files/media?type=VIDEO` a `200` of
      `audio/webm` (9 730 538 bytes, passthrough, source and served `OPUS`)
      that ffmpeg decodes without an error (596.5 s); a `Range: bytes=
      5000000-5065535` is a `206` whose bytes equal the whole file's;
      `seek=540` with FLAC, MP3, Opus and AAC is tier `time-seek` and decodes
      to the last 55-57 s; HEAD answers the length; liked through
      `/playlist/liked-items` and added to the library (`POST /video-api/video`,
      listed by `/video-api/videos`); downloaded (`/downloader/download?
      videoId=`, `FINISHED`, `Blender/Big_Buck_Bunny_YE7VzlLtp_4.opus`, Ogg
      Opus, 596.5 s). The same video also played, seeked and resumed after a
      restart in a mixed queue on the server's own output (spec/media Phase
      7's manual check, which found and fixed three server-zone playback
      bugs). Cookies mode and liked sync are still not done: they need a
      signed-in account's cookies.

## Phase 12: Live Smoke Tests and Docs ✅ **COMPLETE**

- [x] `#[ignore]`d live tests: search, channel browse, resolve plus the first
      10s of decode
    - PROOF: `packages/youtube/tests/live_smoke.rs` (`[[test]] live_smoke`,
      features `video-api` + `ytdlp`, in `packages/youtube/Cargo.toml`): the
      provider as the server builds it (`YoutubeVideoApi` over the real
      InnerTube and `ProcessYtDlpRunner::system()`, a sqlite profile,
      registered in `MediaApis` for the `/files` routes).
      `live_search_finds_videos_channels_and_playlists` (30 results then a
      continuation window, Blender Studio videos, the Blender channel, a
      playlist); `live_channel_browse_pages_uploads_and_playlists` (the
      channel's handle, two non-overlapping windows of uploads across a
      continuation, its playlists, a playlist and its items);
      `live_play_decodes_the_first_ten_seconds_and_seeks` (`video_source` is
      a googlevideo Opus URL with an expiry; `/files/media` serves the first
      MiB as a `206` of `audio/webm` from `Youtube`, decoded forward-only
      until 10 s of 48 kHz audio with a non-silent peak; a 64 KiB byte range
      from the middle has its `Content-Range`; a `seek` 10 s before the end
      transcodes to FLAC through the `time-seek` tier and decodes to 9–11 s).
    - Run locally on 2026-12-07 with the flake's yt-dlp 2026.11.23 (Deno) on
      the `PATH`, outside the shell's `LD_LIBRARY_PATH`:
      `cargo test -p moosicbox_youtube --all-features --test innertube_live
      --test ytdlp_live --test auth_live --test live_smoke -- --ignored`:
      all 12 pass (`auth_live` 2, `innertube_live` 4, `live_smoke` 3 in
      9.3 s, `ytdlp_live` 3). Without yt-dlp on the `PATH` the playback test
      fails at `video_source` with `NotInstalled { program: "yt-dlp" }`.
- [x] Nightly CI job (optional, allowed to fail) running the live tests
    - PROOF: `.github/workflows/youtube-live.yml` (daily cron and
      `workflow_dispatch`, `continue-on-error: true`, a matrix of the flake's
      pinned yt-dlp and the latest release (`pipx install 'yt-dlp[default]'`
      with `denoland/setup-deno`), running the four live test binaries with
      `--ignored --test-threads 1` and a step summary). `flake.nix` exposes
      the pinned yt-dlp as `packages.yt-dlp` for it (`nix build .#yt-dlp`).
      `actionlint` passes.
- [x] README for both crates (full version numbers), settings docs, and
      troubleshooting (bot checks, PO tokens, outdated yt-dlp)
    - PROOF: `packages/youtube/README.md`: installation of both crates
      (`0.5.0`) and the server features, the usage example's
      `load_config(&db, key, file)`, **Settings** (the three layers with a
      config-file example, a table of every setting with its config-file
      field, environment variable, values, default, and where the app sets
      it; the HTTP endpoints; server-wide `YOUTUBE_SECRET_KEY` and
      `YOUTUBE_INNERTUBE_URL`; **yt-dlp** provisioning and its JavaScript
      runtime), **Troubleshooting** (bot checks, PO tokens and the bgutil
      provider, "possibly outdated" and how to update per provisioning, no
      JavaScript runtime, not installed / NixOS, age-restricted, rate
      limits, expired cookies, OAuth, the secret key, timeouts), and
      **Testing** (each live test binary and the nightly workflow).
      `packages/youtube/models/README.md`: **Settings forms** (each setting's
      config-file and environment form, and what `from_layers` validates).
      `packages/server/README.md`: the `YOUTUBE_*` variables in its
      environment table and a troubleshooting entry linking the provider's.
      All three are Prettier-formatted (`--ignore-path /dev/null`, since
      `.prettierignore` skips Markdown).

### Phase 12 deviations

- The spec's smoke flow is "search → play first 10s → seek": the playback
  test plays through the server's `/files/media` (not the extractor alone),
  so it also covers bounded upstream ranges and the transcode's time seek.
  Its first 10 s are decoded forward-only (`ReadOnlySource`), as the bytes
  of a stream arrive: symphonia's seekable Matroska reader refuses the first
  MiB of a file ("missing segment element") because the segment it
  declares runs past the bytes it has.
- The nightly job also runs `auth_live` (the OAuth endpoints and a browser
  cookie export), and tests the latest yt-dlp beside the pinned one, so a
  failure says whether bumping `nixpkgs-ytdlp` would fix it.

## Seamless Sign-In (Phases 13–17)

Added 2026-12-07. The shipped sign-in is "export a cookies.txt and paste it",
which is manual, and pasted jars die when the browser rotates them. These
phases make signing in close to one click and keep the session alive.

### Design Decisions (RESOLVED)

#### S1. TV device sign-in is the primary path ✅

- **Decision**: the settings page leads with "Sign in with your phone": a QR
  code of the verification URL with the user code prefilled, plus the code in
  text. Library calls (likes, subscriptions, playlists) use the bearer token.
  If the `WEB` InnerTube client rejects it, fall back automatically to the
  `TVHTML5` client for account browse (SmartTube's approach). The working
  client is remembered per profile.
- **Limit**: yt-dlp dropped OAuth, so extraction stays anonymous in this mode.
  The UI says age-restricted playback needs a browser sign-in.

#### S2. Detect existing browser logins ✅

- **Decision**: enumerate the browsers and profiles yt-dlp supports, find the
  ones with a signed-in youtube.com session (SAPISID and the `__Secure-*PSID`
  cookies present and unexpired), and offer each as a one-click option
  ("Use the account you're signed into in Firefox (Default)").
- **Server-side detection**: the existing browser-cookies path, for a server
  on the same machine.
- **Client-side detection**: the native and Tauri desktop apps detect on the
  user's machine and upload the jar to the server's existing cookies endpoint,
  so remote servers work too.
- **Limit**: Chrome on Windows uses app-bound encryption and is reported as
  "can't be read", not hidden.

#### S3. Embedded sign-in window (Tauri) after a spike ✅

- **Decision**: a spike checks whether Google's sign-in accepts a wry webview
  (custom user agent) or answers "This browser or app may not be secure". It
  can be told without an account: submit a non-existent email and see which
  error comes back. If accepted, a "Sign in with Google" window loads
  accounts.google.com, waits for youtube.com session cookies, reads them from
  the webview cookie store, uploads them, and closes. If rejected, record why
  in this plan and don't ship the window.

#### S4. Keep cookie sessions alive ✅

- **Decision**: persist rotated cookies. That means `Set-Cookie` headers from
  InnerTube responses and the jar yt-dlp rewrites after each run, written back
  encrypted.
- Detect a dead session (signed-out responses, `LOGIN_REQUIRED`, missing
  SAPISID) and flip the profile to a "needs reconnect" state that the UI shows
  as a banner and a settings prompt with the one-click options. Never silently
  fall back to anonymous without telling the user.

#### S5. Login stays optional; advanced options are tucked away ✅

- **Decision**: the sign-in section states that search, browse, and play work
  without an account, and that signing in adds likes, subscriptions,
  playlists, and age-restricted videos.
- Paste/upload cookies, pick a browser by hand, and PO-token settings move
  behind an "Advanced" disclosure.

## Phase 13: Cookie Keep-Alive and Session Health ✅ **COMPLETE**

- [x] Capture `Set-Cookie` from every InnerTube response made with a cookie
      jar. Merge it into the stored jar (by name, domain, and path, honoring
      expiry and deletion) and persist it encrypted, debounced.
    - PROOF (capture): `switchy_http`'s `GenericResponse::header_values`
      (`packages/switchy/http/src/lib.rs`, the reqwest backend's
      `HeaderMap::get_all` in `reqwest.rs`): the one-value-per-name
      `headers()` map kept only the last `Set-Cookie`.
      `packages/youtube/src/innertube/transport.rs`
      `TransportResponse::set_cookies` (every header, in order;
      `with_set_cookie` for fakes). `innertube/mod.rs` `post_with` reports
      every response to a signed-in request (any status) through the new
      `CredentialSource::report` (`innertube/auth.rs` `ResponseReport {
      cookie_changes, session }`; the default ignores it); the changes are
      the `Set-Cookie` headers parsed against `www.youtube.com` and the
      endpoint's path, only for requests sent with cookies.
    - PROOF (merge): `packages/youtube/src/innertube/cookies.rs`:
      `parse_set_cookie` (RFC 6265: `Domain` must contain the host and a
      dot, else ignored; host-only without one; default path; `Max-Age`
      over `Expires`; the lenient cookie-date parser; a past expiry is a
      `CookieChange::Remove`), `CookieKey` (name, domain without the `.`,
      path), `CookieJar::apply`/`apply_all` (replace in place, add, delete;
      an expired `Set` deletes; unchanged cookies aren't a change),
      `to_netscape` (keeps `#HttpOnly_`; `Cookie::http_only` is new),
      `session` (signed in, expired, missing) and `has_cookie`.
    - PROOF (persist): `packages/youtube/src/auth/session.rs` (new): the
      profile's `LiveJar` (origin, the text it was read or saved as, the
      merged jar, dirty, save scheduled); `YoutubeAuth::merge_cookies`
      schedules `save_rotated_cookies` `COOKIE_SAVE_DELAY` (10 s,
      `AuthOptions::with_cookie_save_delay`) after the first change, one
      save per burst. A stored jar is saved with the new
      `db::save_youtube_rotated_cookies` (only the `cookies` column, sealed
      with the key) unless a new sign-in replaced it meanwhile; a cookie
      file is written back through a `0600` temporary file renamed over it
      unless it changed meanwhile (a stale temporary file is removed and the
      new one created exclusively, so it never keeps an old file's mode or
      writes through a link; a symlinked cookie file stays a link and its
      target is replaced: `auth/session.rs` `write_cookie_file` and its
      tests). Requests use the merged jar at once
      (`jar_of`/`source_jar` in `auth/mod.rs`). `YoutubeAuths::remove` and
      `save_rotated_cookies` (the server's shutdown, `packages/server/src/lib.rs`)
      save what is pending. The provider's stream cache keeps its entries
      across rotations (`provider/mod.rs` `extract_context` compares
      `YoutubeAuth::session_epoch` and the context without a jar's text).
    - Deviation (where jars go): only the profile database's jar is
      "stored"; a cookie file is the operator's plaintext file and is
      written back in place, as yt-dlp's own `--cookies FILE` does; a jar
      from the config file or the environment, and a browser's export, are
      kept current in memory only (the operator's settings aren't
      rewritten; the browser owns its cookies and is re-exported every 30
      minutes).
    - Note: a response's session signal is applied before its cookies, so
      a signed-in answer that clears `LOGIN_INFO` still breaks the session
      for the requests after it.
- [x] yt-dlp runs with a writable per-run copy of the jar. Merge the
      rewritten jar back after each run.
    - PROOF: `extract/ytdlp/mod.rs` `YtDlpExtractor::extract_reporting`
      (what `extract` runs) reads the private temporary `--cookies` file
      back before removing it (`RunCookies::rewritten`) into a
      `CookieReport { rewritten, cookies_rejected }` (`extract/mod.rs`).
      `extract/ytdlp/profile.rs` `ProfileYtDlpExtractor::extract` runs with
      `YoutubeAuth::extraction_cookies` (a pasted jar's or cookie file's
      live jar as the run's jar; a browser profile as it is) and hands the
      report to `YoutubeAuth::extraction_finished`, which diffs the given
      jar against the rewritten one (`CookieJar::changes_to`) and merges
      the difference, so a rotation InnerTube saw during the run survives;
      a run from before a new sign-in (another `session_epoch`) is ignored.
    - Deviation: runs with cookies no longer pass `--no-warnings`, so
      yt-dlp's "The provided YouTube account cookies are no longer valid"
      warning reaches `classify::cookies_rejected`; anonymous runs keep it.
- [x] Session health: `AuthHealth { Ok, NeedsReconnect { reason, since } }`
      per profile, set by signed-out detection (InnerTube `responseContext`
      logged-out markers, `LOGIN_REQUIRED` playability, yt-dlp sign-in errors,
      missing or expired SAPISID). Cleared by a successful signed-in request
      or a new sign-in.
    - PROOF: `packages/youtube/models/src/health.rs` (new): `AuthHealth`
      (`{"state": "OK"}` / `{"state": "NEEDS_RECONNECT", "reason", "since"}`,
      `broken` keeps the first reason and time), `ReconnectReason`
      (`SIGNED_OUT`, `LOGIN_REQUIRED`, `EXTRACTOR_SIGNED_OUT`,
      `SESSION_COOKIES_MISSING`, `SESSION_COOKIES_EXPIRED`,
      `TOKEN_REVOKED`, `TOKEN_EXPIRED`, with a user `message`),
      `AuthHealthEvent { profile, health }`. Signals:
      `innertube/parse.rs` `session_state` (logged in, out, or unknown) and
      `is_login_required`, mapped by `innertube/mod.rs` `session_signal`
      (`SessionSignal`; a `401` is signed out); `auth/session.rs` `hear`
      (signed in clears, signed out and `LOGIN_REQUIRED` break),
      `check_jar`/`jar_trouble` whenever a jar is read or merged (session
      cookies missing or all expired, or `LOGIN_INFO` cleared after the jar
      had it, the way yt-dlp checks), `extraction_finished` (yt-dlp's
      warning); `auth/mod.rs` `access_token` (a revoked refresh token, or an
      expired token without one). `signed_in_anew` (new cookies, a browser,
      an approved device code, `set_mode`, sign-out, and `save_settings`
      when the mode or cookies change) clears it; an anonymous profile is
      always `OK`. Stored in the new `youtube_config.auth_health` column
      (`packages/schema/migrations/server/library/{sqlite,postgres}/2026-12-07-200000_add_youtube_auth_health`,
      `NULL` while `OK`; `db::save_youtube_auth_health`,
      `YoutubeConfigRow::auth_health`, cleared by
      `clear_youtube_credentials`) and read back when the sign-in is made,
      so the prompt survives a restart.
    - Deviation: OAuth sign-ins count too (`TOKEN_REVOKED`,
      `TOKEN_EXPIRED`), and a bearer request answered signed out breaks the
      session; Phase 14's `TVHTML5` fallback must report through the same
      `CredentialSource::report` once the working client is known. (Done in
      Phase 14: only account requests both clients reject report signed
      out.)
- [x] Expose health in `AuthStatus` and `/youtube/status`, and emit a WS
      event when it changes
    - PROOF: `models/src/status.rs` `AuthStatus::health` (`#[serde(default)]`
      for older servers; `with_health`), filled by `YoutubeAuth::status`
      (`GET /youtube/auth` and every auth route) and `api.rs`
      `youtube_status` (`GET /youtube/status`); the OpenAPI `Api` lists
      `AuthHealth`, `ReconnectReason`, and `AuthHealthEvent`. Events:
      `auth/session.rs` `HealthListeners` (shared by `AuthOptions` clones;
      `AuthOptions::add_health_listener`, `YoutubeAuths::add_health_listener`;
      `AuthOptions::with_profile` names the profile, set by
      `YoutubeAuths::get`/`open`), told once per change.
      `packages/ws/src/models.rs` `OutboundPayload::YoutubeAuthHealth`
      (`YOUTUBE_AUTH_HEALTH`, `YoutubeAuthHealthPayload`) and
      `packages/ws/src/ws.rs` `send_youtube_auth_health_event` (to every
      client); `packages/server/src/events/youtube_event.rs` registers the
      listener at startup. The app's existing `AuthStatus` literals gained
      `health` (`packages/app/native/ui/src/youtube.rs`,
      `packages/app/native/tests/youtube_settings.rs`); showing it is
      Phase 17.
- [x] Tests: merge semantics (update, delete, expiry), yt-dlp write-back,
      each health transition, no cookie values in logs or errors
    - PROOF (merge): `innertube/cookies.rs` (11 tests: attributes, YouTube's
      own header shapes captured live on 2026-12-07 with values replaced,
      deletions by `Max-Age`/past `Expires`, foreign and malformed headers,
      cookie dates, update/add/delete by name, domain, and path, no-op sets,
      rewritten-jar diffs merged into a jar that changed meanwhile, expired
      rewrites, Netscape round trip, session states);
      `transport.rs` (repeated `Set-Cookie` over a real socket);
      `switchy_http` `reqwest.rs`/`simulator.rs` (`header_values`);
      `tests/innertube_client.rs` (+2: reports carry rotated cookies and
      each `SessionSignal`, foreign domains ignored, bearer requests report
      no cookies, anonymous ones nothing).
    - PROOF (persistence, write-back, health): `tests/auth_session.rs`
      (new, 20 tests): rotations used at once, saved sealed only when saved,
      read back after a restart; the debounced save (both changes of a burst
      in one save); deletions and `Max-Age`; a new sign-in dropping pending
      rotations; cookie files written back `0600`, skipped when replaced, a
      write failure naming the file; config-file and browser jars in memory
      only; the jar a scripted yt-dlp rewrites merged and saved through
      `ProfileYtDlpExtractor`; a rotation during a run surviving the
      rewrite; a run from before a new sign-in ignored; and each transition
      (signed out and back with one event per change and the reconnect
      surviving a restart, `401`, `LOGIN_REQUIRED` with and without a
      signed-in marker, `LOGIN_INFO` cleared (a later signed-in answer
      doesn't clear it), session cookies deleted,
      expired session cookies, yt-dlp's warning, a revoked and an expired
      OAuth token, stale tokens not breaking a cookie sign-in, anonymous
      profiles, and new sign-ins, modes, and unrelated settings). A logger captures every log line of the binary:
      no line, error, or `Debug` output contains a cookie value (every
      value there contains `SECRET`).
    - PROOF (also): `auth/session.rs` (2), `extract/ytdlp/classify.rs`
      (the warning), `extract/ytdlp/mod.rs` (args with cookies keep
      warnings), `db/mod.rs` (+2: health stored and cleared, rotated jar
      saved alone and sealed), `parse.rs` (+1), models `health.rs` (4) and
      `status.rs` (+1), `packages/ws/src/ws.rs` (+2),
      `tests/youtube_api.rs` (`/youtube/status` reports the health).
    - PROOF (live): `tests/auth_live.rs`
      `live_yt_dlp_rotations_are_merged_and_a_dead_session_needs_a_reconnect`
      (inside the Nix shell, 2026-12-07): the real yt-dlp 2026.11.23 run with
      a made-up signed-in jar; YouTube cleared `SAPISID`, `SID`, and
      `LOGIN_INFO` (keeping `__Secure-3PAPISID`) and set `YSC`,
      `VISITOR_INFO1_LIVE`, and others; yt-dlp warned the cookies are no
      longer valid; the merged jar was saved and the profile needs a
      reconnect.

#### Phase 13 Verification Checklist

- [x] `cargo fmt`
- [x] `cargo clippy --all-targets -- -D warnings`
      The whole workspace, clean (inside the Nix shell); also
      `moosicbox_youtube` with `--no-default-features` and each of `db`,
      `ytdlp`, `db,ytdlp`, `api`, `fail-on-warnings`, and `--all-features`.
- [x] `cargo test -p moosicbox_youtube -p moosicbox_youtube_models`
      146 unit, 8 account sync, 4 download, 24 client, 15 parse, 6 playback,
      13 cache, 14 video API, 14 API, 16 auth, 20 auth session, 14 extractor,
      12 provision tests pass (12 live tests ignored; with `--ignored` in
      the Nix shell, `auth_live` 3 and `ytdlp_live` 3 pass);
      `moosicbox_youtube_models` 59. Also `switchy_http` (33), `moosicbox_ws`
      (70), `moosicbox_schema` (sqlite), `moosicbox_app_native`'s
      `youtube_settings` (11) and `moosicbox_app_native_ui`'s YouTube tests.

## Phase 14: TV Sign-In as the Primary Path 🟡 **IMPLEMENTED** (the device-flow manual check waits for the user)

- [x] Promote OAuth from experimental to the primary sign-in. Sign-in start
      returns the verification URL with the user code (`?user_code=` form)
      for the QR code.
    - PROOF: `models/src/auth.rs` `AuthMode::sign_in_method`: anonymous
      profiles offer `Poll` (the device flow) like OAuth; `Secret` only in
      cookies mode (uploads through `POST /youtube/auth/cookies` work from
      any mode); `is_experimental` is gone, and `AuthStatus.experimental`
      became `accountClient` (`models/src/status.rs`, `#[serde(default)]`;
      an older server's `experimental` is ignored). `auth/mod.rs`
      `poll_api_auth`: the start answers `DeviceAuthorization.url` =
      `DeviceCode::verification_url_complete`
      (`https://www.google.com/device?user_code=<code>`);
      `models/src/oauth.rs` `user_code_in` reads the code back out of it
      (for Phase 17's code-in-text next to the QR code; today the app's
      generic device-flow prompt links the `?user_code=` URL, which opens
      with the code filled in). The device flow's `ApiAuth` is only `Authenticated`
      (and only validates) in OAuth mode, so stale tokens don't sign an
      anonymous profile in; a failed settings read fails both the device
      flow and the cookies form with the reason (`refresh`). Docs: crate
      `lib.rs`, `auth/oauth.rs`, `README.md`, the `/auth/mode` OpenAPI text,
      `architecture.md` "Auth modes".
    - PROOF (live, 2026-12-07): a fresh device code's
      `https://www.google.com/device?user_code=<code>` redirects (`302`) to
      `https://accounts.google.com/o/oauth2/device/usercode?user_code=<code>`
      with the code filled in (`200`). Codes now look like `XXX-XXX-XXXX`.
    - App: `packages/app/native/ui/src/youtube.rs`: OAuth is "Sign in with
      your phone", with the note that age-restricted videos still need a
      browser's cookies; the anonymous profile's paste form moved from the
      generic `Secret` form into the section (`cookies_form`,
      `YOUTUBE_COOKIES_URL`, `cookies_from_form`; upload stays where the
      host has a file picker), routed by `packages/app/native/src/youtube.rs`
      `cookies_route` (shares `upload_cookies` with the file upload) and
      `lib.rs`. The QR code and the rest of the layout are Phase 17.
- [x] Account browse with the bearer token: try `WEB`; on an auth rejection,
      use the `TVHTML5` client (context, browse ids, and a parser for its
      renderer shapes: `tileRenderer` and the like). Capture anonymous
      TVHTML5 fixtures live, and add the authenticated shape as soon as a
      signed-in run exists. Remember the working client per profile.
    - PROOF (client): `packages/youtube/src/innertube/mod.rs`:
      `ClientContext::tv()` (+ `client_id`, sent as
      `X-YouTube-Client-Name`), `InnerTubeClientBuilder::tv_context` (`hl`/`gl`
      follow the main context). `exchange` (one request with its `429`
      retries as a given client; cookie answers reported at once as
      before, a bearer answer's session left to the caller).
      `account_browse`: with a bearer token the remembered client (else
      `WEB`) then the other; a rejection is `401`/`400`/`403`/`404` or a
      signed-out / sign-in-prompt answer; the client that answers is
      remembered (`CredentialSource::account_client_works`) and only then
      is its `SIGNED_IN` reported; both rejecting reports `SIGNED_OUT` once
      when the TV client (the token's own) rejected it outright (`401` or a
      signed-out answer), while a `400`/`404` from both is the page's
      fault and reports nothing (live, 2026-12-07: a playlist that doesn't
      exist answers `400 INVALID_ARGUMENT` to both clients, so a valid
      token must not be broken by it); a playlist, being `public`, is
      then fetched without the token.
      Browse ids: liked `VLLL`, Watch Later `VLWL`, subscriptions
      `FEchannels` (TV: `FEsubscriptions`), playlists
      `FEplaylist_aggregation`, playlists `VL<id>` (`account_playlist`).
      Continuations go to the client that answered the first page
      (`account_next`/`account_continuation`). Public requests
      (`post_with`): a token known rejected (remembered `TV`) isn't sent;
      a `WEB` rejection retries without it; only `SIGNED_IN` answers are
      reported, which resolves the Phase 13 deviation (a bearer request
      answered signed out no longer breaks the sign-in). Cookie and
      anonymous requests never use the TV client.
    - PROOF (parser): `src/innertube/parse/tv.rs` (new): `tile`
      (`TILE_CONTENT_TYPE_VIDEO`/`SHORTS`/`PLAYLIST`/`CHANNEL`; channel tab
      shortcuts skipped; the channel from a linked byline or the long-press
      menu and its `Name • @handle` subtitle; views after the play icon or
      "… views"; published "… ago"/"Streamed …"), `feed` (an unknown page
      is `ParseError::Missing`, never an empty account; the subscriptions
      page's `tvSecondaryNavRenderer` channel tabs), `playlist`
      (`twoColumnRenderer`: `entityMetadataRenderer` title, video count,
      thumbnail or the first video's), `continuation`/`video_continuation`
      (`continuationContents`). The shared walker (`parse.rs`) knows the TV
      wrappers, `tileRenderer`, `continuations[].nextContinuationData`, and
      `LOCKUP_CONTENT_TYPE_CHANNEL`; `is_sign_in_prompt` knows the TV
      client's `genericPromoRenderer`.
    - PROOF (remembered per profile): `youtube_config.account_client`
      (`packages/schema/migrations/server/library/{sqlite,postgres}/2026-12-07-210000_add_youtube_account_client`,
      `db::save_youtube_account_client`, `YoutubeConfigRow::account_client`,
      cleared by `clear_youtube_credentials`); `auth/mod.rs`
      `remember_account_client` (memory + database, read back in
      `YoutubeAuth::new`), the `CredentialSource` impl (only in OAuth
      mode), `AuthStatus.accountClient` (OAuth mode); `auth/session.rs`
      `signed_in_anew` forgets it.
    - PROOF (fixtures, live 2026-12-07): `tests/fixtures/capture.sh tv`
      (`capture_tv`; `scrub.py` cuts `tileRenderer` lists and replaced the
      capturing IP the tiles' `initplayback` URLs carried) wrote
      `tests/fixtures/innertube/tv/` (11 files, described in the fixtures
      README): a public playlist and its continuation, a channel page,
      channel search lockups, the signed-out account pages
      (`FEsubscriptions`/`FEmy_youtube` sign-in prompts, `FEchannels`
      empty, `VLLL` `404`, `FEplaylist_aggregation` `401`), and a made-up
      token's `401` from both clients.
    - Deviation (authenticated shape): no signed-in run exists yet, so the
      signed-in TV pages aren't captured; the parsers take the public
      pages' shapes (and SmartTube's `tvSecondaryNavRenderer` for the
      subscriptions page). The manual test below prints what it reads;
      the fixtures README says how to add the captures from it.
- [x] Token refresh failure → `NeedsReconnect` (Phase 13)
    - PROOF: `auth/mod.rs` `access_token`: `invalid_grant` →
      `TOKEN_REVOKED` (tokens forgotten), no refresh token →
      `TOKEN_EXPIRED` (Phase 13), and now any other refusal (another OAuth
      error such as `invalid_client`, or a `4xx` status) →
      `TOKEN_REFRESH_REJECTED` (a `408`/`429` is a passing failure, not a
      refusal) (new `ReconnectReason`,
      `models/src/health.rs`), the device flow `Expired`, requests without
      the token, the tokens kept so a later renewal recovers (the device
      flow is `Authenticated` again and the next signed-in answer clears
      the health); a `5xx` or no connection stays an error that changes
      nothing. Only in OAuth mode (`oauth_broken`).
- [x] An `#[ignore]`d live test that walks the whole device flow when a person
      approves it (prints the code, waits, then fetches liked videos). This is
      the manual check for this phase.
    - PROOF: `tests/auth_live.rs` `live_device_flow_sign_in_syncs_the_account`
      (`#[ignore = "manual: …"]`): a fresh sqlite profile's anonymous sign-in
      starts the device flow, prints the `?user_code=` URL and the code,
      waits up to 15 minutes, then reads liked videos, subscriptions, and
      playlists (100 each) through `YoutubeAuth`'s credentials, prints the
      counts and the client that took the token, checks the health and the
      remembered client, and signs out. Run:
      `nix develop -c cargo test -p moosicbox_youtube --test auth_live -- --ignored --nocapture live_device_flow`.
      Also live and unattended (both pass, 2026-12-07):
      `live_a_token_both_clients_reject_is_signed_out_and_public_pages_still_show`
      (a made-up token: `NotSignedIn` and one `SIGNED_OUT` report; a public
      playlist and search still answer) and
      `live_the_tv_client_parses_a_public_playlist` (the TV client's live
      playlist, its continuation, and the signed-out subscriptions prompt).
- [x] Tests: client fallback decision, TV parser fixtures, refresh failure
      health
    - PROOF: `tests/account_client.rs` (new, 12): fallback on `401`, on a
      signed-out answer, `404`, `403`, `400`; a `WEB` that takes the token;
      a remembered TV client tried first, then `WEB`; both rejecting
      (`SIGNED_OUT` once per account request, a public playlist without
      the token); both answering `400`/`404` (a missing playlist, a page
      neither serves) leaving the sign-in alone with the request's error;
      `500` not falling back nor telling; public requests
      without a rejected token; TV continuations; TV subscriptions and
      playlists, an unknown TV page an error; cookies and anonymous never
      on TV; a custom TV identity keeping the language. `tests/innertube_tv.rs`
      (new, 7) over the TV fixtures; `parse/tv.rs` (5 unit tests);
      `tests/auth_session.rs` (+4): the fallback reported through the
      sign-in (no break from the `WEB` rejection, `TV` stored and read back
      after a restart, both rejecting breaks it, a new sign-in forgets
      it), a public signed-out bearer answer not breaking it, only OAuth
      remembering a client, and refusals (`invalid_client`, `403`) needing
      a reconnect while a `503` or `429` doesn't. `db/mod.rs` (+1), models
      `auth.rs` (+1), `status.rs`, `oauth.rs`, `health.rs`;
      `tests/youtube_auth.rs`/`youtube_api.rs` updated for the anonymous
      `POLL`; app: `youtube.rs` UI tests (+1, OAuth note, paste form) and
      `packages/app/native/tests/youtube_settings.rs`
      `a_pasted_cookies_txt_signs_in`.

#### Phase 14 Verification Checklist

- [x] `cargo fmt`
- [x] `cargo clippy --all-targets -- -D warnings`
      The whole workspace, clean (inside the Nix shell); also
      `moosicbox_youtube` with `--no-default-features` and each of `db`,
      `ytdlp`, `db,ytdlp`, `api`, and `--all-features`.
- [x] `cargo test -p moosicbox_youtube -p moosicbox_youtube_models`
      155 unit, 12 account client, 8 account sync, 24 auth session, 4
      download, 24 client, 15 parse, 7 TV parse, 6 playback, 13 cache, 14
      video API, 14 API, 16 auth, 14 extractor, 12 provision tests pass (19
      live tests ignored; `auth_live`'s
      `live_oauth_device_flow_endpoints_answer`,
      `live_a_token_both_clients_reject_…`, and
      `live_the_tv_client_parses_a_public_playlist` pass live);
      `moosicbox_youtube_models` 60. Also `moosicbox_schema` (sqlite),
      `moosicbox_app_native_ui`'s YouTube tests (13),
      `moosicbox_app_native`'s `youtube_settings` (12), and the egui visual
      suite's `seeded-settings` and `seeded-youtube-*` scenarios
      (`seeded-youtube-settings` re-blessed: the section's paste form and
      wording; the blessed baselines then match on a rerun).
- [ ] Manual (needs the user): approve a device code, then liked videos,
      subscriptions, and playlists sync
      Run `nix develop -c cargo test -p moosicbox_youtube --test auth_live -- --ignored --nocapture live_device_flow`
      and approve the printed code; it prints the counts and the client
      that took the token.

## Phase 15: Browser Login Detection ✅ **COMPLETE**

- [x] Detection core in the `moosicbox_youtube` crate behind a `detect`
      feature: list installed browsers and profiles, export each one's
      youtube.com cookies (via yt-dlp, or a Rust reader where yt-dlp can't
      list profiles), and classify each as signed in (with the account name
      or handle when InnerTube can tell), signed out, or unreadable (with a
      reason, e.g. Chrome app-bound encryption).
    - PROOF (models): `models/src/detect.rs` (new): `DetectedBrowser`
      (`browser` in yt-dlp's `BROWSER[:PROFILE]` form, `browserName`,
      `profileName`, `login`, `label()` "Firefox (default)"),
      `BrowserLogin` (`SIGNED_IN {account}` | `SIGNED_OUT {reason}` |
      `UNREADABLE {reason, message}`), `SignedOutReason` (`NO_SESSION`,
      `SESSION_EXPIRED`, `REJECTED`) and `UnreadableReason`
      (`APP_BOUND_ENCRYPTION`, `NO_KEY`, `UNDECRYPTABLE`,
      `DATABASE_LOCKED`, `EXTRACTOR_MISSING`, `TIMED_OUT`, `FAILED`), each
      with `message()`; `models/src/innertube.rs` `YoutubeAccount` (`name`,
      `handle`, `photoUrl`, `display_name()`).
    - PROOF (profiles, a Rust reader since yt-dlp can't list them):
      `src/detect/profiles.rs`: `BrowserDirs` (`from_env`: home,
      `XDG_CONFIG_HOME`, `%APPDATA%`, `%LOCALAPPDATA%`; `Platform`), the
      locations yt-dlp 2026.11.23 reads (`_firefox_browser_dirs`: XDG,
      classic, Flatpak, Snap, macOS, Windows and its Store install;
      `_get_chromium_based_browser_settings` for brave, chrome, chromium,
      edge, opera, vivaldi, whale), `find_profiles`: Firefox from each
      root's (or its parent's) `profiles.ini` plus stray `cookies.sqlite`
      directories, by absolute path; Chromium from `Local State`
      `profile.info_cache` (its display names) plus `Default`/`Profile N`
      directories with `Cookies` or `Network/Cookies`; Opera without
      profiles; Safari's `Cookies.binarycookies` on macOS; the Windows
      app-bound key (`os_crypt.app_bound_encrypted_key`) flagged per
      profile. Nothing opens a cookie database.
    - PROOF (export): `src/extract/ytdlp/cookies.rs` (moved from
      `auth/browser.rs`, which keeps `YtDlpCookieExporter` and re-exports):
      `export_browser_cookies_report` (`--ignore-config --no-update
      --cookies-from-browser B --cookies FILE`, a private temporary
      directory) answers `BrowserExport { jar, undecryptable, warnings }`:
      yt-dlp's "Extracted N cookies from B (M could not be decrypted)"
      line (on standard output) and its `WARNING:`/`ERROR:` lines (standard
      error, without the update and long-argument nags); `Debug` never
      prints the jar.
    - PROOF (classification): `src/detect/classify.rs`: only youtube.com
      cookies are kept (`youtube_cookies`); signed in =
      `has_signed_in_session` (an unexpired `SAPISID`-family cookie and
      `__Secure-1PSID` or `__Secure-3PSID`); undecryptable cookies with no
      session left → `APP_BOUND_ENCRYPTION` (the flag), `NO_KEY` (nothing
      decrypted, or a keyring/`KWallet`/Keychain/`Local State` warning),
      else `UNDECRYPTABLE`; export failures → `EXTRACTOR_MISSING`,
      `TIMED_OUT`, `DATABASE_LOCKED` ("Could not copy Chrome cookie
      database"), `NO_KEY`, `FAILED`; else signed out, `SESSION_EXPIRED`
      when a session cookie expired, `NO_SESSION` otherwise.
    - PROOF (account): `InnerTubeClient::account` (`account/account_menu`;
      signed out → `None`), `parse::account` (`activeAccountHeaderRenderer`
      `accountName`, `channelHandle`, the largest `accountPhoto`; a
      signed-in answer without it is an unnamed account).
      `src/detect/mod.rs`: `AccountLookup` / `InnerTubeAccountLookup`
      (the jar's cookies and `SAPISIDHASH`, 15 s), `ProfileExporter` /
      `YtDlpProfileExporter`, `BrowserDetector` (`detect`: every profile at
      once, a signed-in one shown to the account menu: `REJECTED` when it
      answers signed out, an unknown account when it can't be reached;
      `youtube_cookies`: a signed-in profile's youtube.com cookies as a
      `cookies.txt`, else `DetectError::SignedOut`/`Unreadable`),
      `local_provisioning` (a yt-dlp that answers `--version`, else the
      managed stable release, not auto-updated). Feature `detect =
      ["dep:home", "ytdlp"]`; `api` enables it. Docs: crate `lib.rs`,
      `README.md`, `architecture.md` "Browser login detection".
    - PROOF (live, 2026-12-07, this machine, read only):
      `tests/detect_live.rs` `live_detection_lists_this_machines_browsers`
      (yt-dlp 2026.11.23 from the flake) found 5 profiles: Firefox
      (default) signed out (its session expired), Chromium (Work) signed
      out (no session), Chromium (Braden) signed out (expired), and Microsoft
      Edge (Profile 1) and (Profile 2) unreadable, `NO_KEY` ("219"/"96 of
      its cookies couldn't be decrypted; cannot decrypt v11 cookies: no key
      found"). `live_detection_reads_throwaway_firefox_profiles`: the real
      yt-dlp reading made-up Firefox profiles, and YouTube's account menu
      answering a made-up session signed out (`REJECTED`).
    - Deviation (fixed on the way): yt-dlp writes a Chromium cookie's
      `expires_utc` as it is (microseconds since 1601), so every exported
      Chromium cookie looked unexpired (also to the browser-cookies mode's
      health checks); `CookieJar::parse` now converts expiries at or past
      the 1601→1970 offset (`innertube/auth.rs` `unix_expiry`). And
      yt-dlp's "could not be decrypted" count is on standard output, not
      standard error (found live; the first live run missed Edge's).
    - Deviation (signed-in shape): no browser here has a live session, so
      `tests/fixtures/innertube/account_menu_signed_in.json` is made by hand
      from the captured `account_menu_anonymous.json` (the fixtures README
      says so and how to replace it). Windows app-bound encryption can't be
      run here: it is tested with a fixture `Local State` and yt-dlp's
      Windows output shape (no decryption, "(N could not be decrypted)").
- [x] Server: `GET /youtube/auth/detected-browsers` and
      `POST /youtube/auth/use-browser` (local server only, as today)
    - PROOF: `src/api.rs` `detected_browsers` (the profile's yt-dlp, the
      state's `BrowserDetector`, `YoutubeApiState::with_browser_detector`)
      and `detected_browsers_endpoint`; `use_browser_endpoint` signs in
      through `set_browser_cookies` (the browser-cookies mode: yt-dlp reads
      it each time, as `PUT /auth/browser-cookies` does; its body is the
      same `SetBrowserCookiesRequest`). Both use `LocalRequest` and
      `allow_remote_browser_cookies`; `NotLocal`'s message now covers
      listing. OpenAPI paths and the detection schemas are documented.
- [x] Desktop clients (native app, Tauri): detect locally and upload the jar
      to `POST /youtube/auth/cookies`. The app shows client-side results when
      the server is remote.
    - PROOF: `packages/app/native/src/youtube_browsers.rs` (new, feature
      `youtube-detect`, on by default and in the Tauri app's `youtube`
      feature): `LocalBrowsers` (yt-dlp on the `PATH`, else a managed one
      under the app data directory's `youtube/`, chosen once),
      `set_local_browsers`, `detect`, `youtube_cookies`; not on
      Android/iOS (`available`). `src/youtube.rs` `detect_browsers_route`
      (`/settings/youtube/detect-browsers`): the server's list, or, when
      the server answers `403` (it is elsewhere) or `404` (an older
      server), this computer's; `use_browser_route`
      (`/settings/youtube/use-browser`, fields `browser` and `location`):
      the server's via `POST /youtube/auth/use-browser`, this computer's
      by uploading `youtube_cookies` (youtube.com cookies only) to
      `POST /youtube/auth/cookies`. UI (`ui/src/youtube.rs`):
      "Find signed-in browsers", then "Browsers on the server's computer" /
      "Browsers on this computer", each profile's state (the account when
      named), unreadable ones with why, and "Use this account" for the
      signed-in ones (`BrowserLocation`, `DetectedBrowsers`,
      `use_browser_from_form`). Tauri: `cargo check -p moosicbox_app` in
      `nix develop .#tauri-hyperchad-vanilla-js` passes.
    - Deviation: detection runs when asked (the button), not on every
      section load: it starts yt-dlp per profile and may wake a keyring.
      Phase 17 lays the results out as one-click buttons.
- [x] Tests: classification over fixture jars, endpoint behavior, local-only
      guard, upload path
    - PROOF: `src/detect/profiles.rs` (8: Firefox ini/stray/XDG/Flatpak,
      absolute paths, Chromium `Local State`, Opera, Windows with the
      app-bound flag, macOS with Safari, nothing installed),
      `src/detect/classify.rs` (7: youtube.com-only jars, the PSID rule,
      expired/Chromium-epoch/no session, app-bound/no-key/undecryptable,
      export failures, an unparsable jar), `extract/ytdlp/cookies.rs` (4),
      `innertube/auth.rs` (+1, Chromium expiries); `tests/detect.rs` (new,
      8: every state over a made-up home, YouTube rejecting or unreachable,
      no home, the upload jar, the account menu over the fixtures, and
      `local_provisioning`'s PATH/managed/failed download);
      `tests/innertube_parse.rs` (+1, the account menu fixtures);
      `tests/youtube_api.rs`
      `detected_browsers_are_listed_and_used_only_from_the_servers_machine`
      (remote and tunnel refused, the list, a signed-out one refused, the
      signed-in one saved, remote allowed); models `detect.rs` (3),
      `innertube.rs` (+1); app UI (+2); `packages/app/native/tests/youtube_settings.rs`
      (+5: the server's browsers listed and used, an invalid form refused,
      a remote server signed in with this computer's browser: only its
      youtube.com cookies uploaded, a signed-out one not; a server from
      before detection (`404`) falls back to this computer's browsers, a
      server failing to list its own (`500`) says so without reading this
      computer's).
    - Verified (adversarial pass, 2026-12-07): the real server
      (`moosicbox_server`, a home linking this machine's browser
      directories) answered `GET /youtube/auth/detected-browsers` from
      `127.0.0.1` with the five profiles above and `403` from the LAN
      address; `POST /youtube/auth/use-browser` answered `403` remotely and
      `400` locally for the expired Chromium profile (the auth mode stayed
      anonymous). Fixed on the way: that `400` said "there is no SAPISID
      cookie" for an expired one (now "no unexpired SAPISID cookie",
      `auth/mod.rs` `NotSignedIn`), and the app logged the expected
      `403`/`404` fallback as an error (now `debug`; other refusals still
      `error`, `native/src/youtube.rs`).

#### Phase 15 Verification Checklist

- [x] `cargo fmt`
- [x] `cargo clippy --all-targets -- -D warnings`
      The whole workspace, clean (inside the Nix shell); also
      `moosicbox_youtube` with `--no-default-features` and each of `db`,
      `ytdlp`, `db,ytdlp`, `detect`, `db,detect`, `api`, and
      `--all-features`; `moosicbox_app_native` with and without
      `youtube-detect`.
- [x] `cargo test -p moosicbox_youtube` and the app packages touched
      `moosicbox_youtube`: 172 unit, 8 detect, 16 parse, 15 API, and the
      rest as in Phase 14, all pass; `detect_live` (2) and `auth_live`'s
      `live_yt_dlp_exports_a_firefox_profile` pass live;
      `moosicbox_youtube_models` 64; `moosicbox_app_native_ui`'s YouTube
      tests (15); `moosicbox_app_native`'s `youtube_settings` (17); the
      egui visual suite's `seeded-settings`, `settings-disconnected`, and
      `seeded-youtube-settings` (re-blessed for the search button; the
      blessed baselines then match on a rerun).
- [x] Manual: with a signed-out Firefox profile present, detection lists it
      as signed out
      This machine's Firefox profile (default) is signed out (its session
      expired in January); `live_detection_lists_this_machines_browsers`
      lists it as "signed out: Its YouTube sign-in expired" (above). Run:
      `nix develop -c cargo test -p moosicbox_youtube --test detect_live -- --ignored --nocapture`.

## Phase 16: Embedded Sign-In Window Spike (Tauri) ✅ **COMPLETE** (rejected: the window isn't shipped)

- [x] Spike: load accounts.google.com in a wry webview (default and custom
      user agents), submit a non-existent email, and record whether Google
      answers "couldn't find your account" (accepted) or "This browser or app
      may not be secure" (rejected). Record the result here.
    - PROOF: **rejected.** With a Chrome or Firefox user agent, Google
      answered "Couldn't sign you in. This browser or app may not be
      secure." With the WebKitGTK default or a Safari user agent, it showed
      a CAPTCHA ("Type the text you hear or see"). Real browsers on the same
      machine, network, and minute got "Couldn't find this account" straight
      away. A custom user agent only reaches Google once WebKitGTK's
      site-specific quirks are off (see the notes below). Details and method
      in "Phase 16 spike" below.
- [x] ~~If accepted: a Tauri "Sign in with Google" window that waits for the
      youtube.com session cookies, reads them from the webview cookie store,
      uploads them to the server, and closes. Use a separate data directory
      per sign-in, wiped afterwards.~~ N/A: the spike didn't accept the
      webview, so no window ships (S3).
- [x] If rejected: record the evidence and mark the remaining items N/A
    - PROOF: "Phase 16 spike" below. The window item above is N/A, and Phase
      17's "Sign in with Google" entry is N/A with it.

#### Phase 16 Verification Checklist

- [x] `cargo fmt`
    - PROOF: `cargo fmt --all -- --check` passes. The phase changes no Rust
      code: the spike harness lived outside the workspace (below).
- [x] `cargo clippy --all-targets -- -D warnings`
    - PROOF: passes workspace-wide inside `nix develop` on this phase's tree.
- [x] Spike evidence recorded
    - PROOF: "Phase 16 spike" below.

### Phase 16 spike

Run 2026-12-07 from this repo's development machine (Linux x86_64, US
residential IPv4 address, the network the Phase 0 measurements came from).

**Harness.** A standalone crate outside the workspace (`tao` 0.38.0, `wry`
0.58.2, the versions the Tauri app resolves) built in `nix develop` against
WebKitGTK 2.52.6 (`webkitgtk_4_1`). It opens one window whose webview uses a
fresh data directory (`WebContext::new(Some(dir))`, deleted after the run)
and loads
`accounts.google.com/ServiceLogin?service=youtube&continue=…youtube.com/signin…`.
Each run used a fresh made-up address
`moosicbox-spike-<8 random hex>@example.com`. An initialization script
reports the page text, URL, user agent, `navigator.webdriver`, and whether
WebGL exists over the IPC handler every 2 s. After the run, the harness
lists the cookie names (never values) with `WebView::cookies()`. Everything
ran under `Xvfb` (1280x900x24). The address was typed with real X key events
(`xdotool type --delay 90`, then `Return`), and the result was screenshotted
with ImageMagick `import`. The first attempt set the field from JavaScript
and clicked Next. It got the same CAPTCHA, so typing wasn't the cause. For
the custom user agent runs the harness also turns off WebKitGTK's
site-specific quirks (`webkit2gtk` 3.1.0,
`Settings::set_enable_site_specific_quirks(false)` on the `WebViewExtUnix`
webview) before the first load.

Notes on the harness:

- WebKitGTK from nixpkgs has no TLS on its own. The first load ended with
  "TLS support is not available" until `GIO_EXTRA_MODULES` pointed at
  `glib-networking`'s `lib/gio/modules`. Revisiting this needs the same
  setting. A Linux build of the app outside Nix gets it from the distro.
- `WebViewBuilder::build(&window)` on X11 left the webview as a 1x1 child
  that never painted. `build_gtk(window.default_vbox())`, which is what
  Tauri does, rendered normally.
- **WebKitGTK replaces a custom user agent on Google's sites.** With
  site-specific quirks on (WebKitGTK's default, and what wry and Tauri
  leave), `with_user_agent` works elsewhere (httpbin.org reported the Chrome
  string) but `navigator.userAgent` and the requests on accounts.google.com
  carry the default `… Version/60.5 Safari/605.1.15` string. The first
  round of custom user agent runs below hit this, so they were really
  default user agent runs. They were redone with quirks off and the user
  agent checked in each report.

**Results.** Each row is one run with a fresh webview or browser profile.

| Client | User agent Google received | Answer to the non-existent address |
| --- | --- | --- |
| wry webview | WebKitGTK default (`… AppleWebKit/605.1.15 (KHTML, like Gecko) Version/60.5 Safari/605.1.15`) | CAPTCHA |
| wry webview, Chrome 142 user agent set, quirks on | WebKitGTK default (the quirk replaced it) | CAPTCHA |
| wry webview, Firefox 145 user agent set, quirks on | WebKitGTK default (the quirk replaced it) | CAPTCHA |
| wry webview, Safari 18.6 user agent set, quirks on | WebKitGTK default (the quirk replaced it) | CAPTCHA |
| wry webview | default, rerun right after the Firefox control below | CAPTCHA |
| wry webview | default, opened youtube.com first (picked up `VISITOR_INFO1_LIVE`, `YSC`, `PREF` and so on), then went to sign-in | CAPTCHA |
| wry webview, quirks off | Chrome 142 on Linux | "Couldn't sign you in. This browser or app may not be secure." |
| wry webview, quirks off | Firefox 145 on Linux | "Couldn't sign you in. This browser or app may not be secure." |
| wry webview, quirks off | Safari 18.6 on macOS | CAPTCHA |
| wry webview, quirks off | WebKitGTK default | CAPTCHA |
| Chromium 152 (nixpkgs, fresh profile, same Xvfb setup) | its own | "Couldn't find this account" |
| Firefox 155 (nixpkgs, fresh profile, same Xvfb setup) | its own | "Couldn't find this account" |

- In every webview run, `navigator.webdriver` was `false` and WebGL was
  present. Neither an automation flag nor a missing GPU context explains
  the answers.
- The webview claiming to be Chrome or Firefox gets the same page the real
  browser does at first (including "Not your computer? Use Guest mode / a
  Private Window to sign in"), then the "may not be secure" block once the
  address is submitted. Google checks more than the user agent string and
  rejects the webview by name. Claiming to be Safari or sending WebKitGTK's
  own string gets a page without that line and a CAPTCHA instead.
- The CAPTCHAs weren't solved. Getting past a bot check isn't something to
  automate around, and the Chrome and Firefox user agent runs already got
  the explicit rejection.

**Decision (S3): don't ship the window.** The spike's pass condition, Google
treating the webview like a browser ("couldn't find your account"), failed
for every user agent. With a Chrome or Firefox user agent Google answers
"This browser or app may not be secure", the rejection S3 names. With the
default or a Safari user agent every sign-in would start with a CAPTCHA that
real browsers never see from this network. Google has blocked sign-in from
embedded browser frameworks since 2019, and these answers fit that. The phone sign-in (Phase 14) and the detected browser accounts
(Phase 15) cover the same need without Google's sign-in page in a webview.

**Deviation from the spike's design.** S3 expected one of two answers. The
Chrome and Firefox user agents gave the rejection S3 names, but the default
and Safari user agents gave a third answer (a CAPTCHA). The plan counts
anything other than "couldn't find your account" as not accepted. What
follows a solved CAPTCHA wasn't checked and doesn't change the decision.

## Phase 17: Sign-In UX 🟡 **IMPLEMENTED** (the manual sign-ins wait for the user)

- [x] Settings YouTube section, top to bottom:
    * an "optional" explainer
    * "Sign in with your phone" (QR code plus code, live status)
    * detected browser accounts as one-click buttons
    * ~~"Sign in with Google" window (Tauri, if Phase 16 accepted)~~ N/A:
      Phase 16 didn't accept the webview (see "Phase 16 spike")
    * "Advanced" disclosure: paste or upload cookies, pick a browser by hand,
      PO token, yt-dlp provisioning
    - PROOF (layout): `packages/app/native/ui/src/youtube.rs`
      `youtube_settings` → `sign_in_section` ("Signing in is optional:
      search, browse and play work without an account…", then
      `reconnect_notice`, `account_card`, and, when not signed in, needing
      a reconnect, or a phone sign-in/browser search is under way,
      `phone_sign_in` and `detected_browsers`), `sync_section`,
      `extractor_section` (whether yt-dlp runs stays in sight), and
      `advanced` (`details`/`summary` "Advanced": `auth_mode_section` with
      the encryption note, `cookies_form` paste/upload, `browser_cookies_form`
      by hand, `po_token_section`, `provisioning_form`).
      The music services leave YouTube's generic sign-in out
      (`settings.rs` `signs_in_elsewhere`; its source settings stay).
    - PROOF (phone): the server starts the device flow in any mode
      (`packages/youtube/src/auth/account.rs`
      `YoutubeAuth::start_device_sign_in` / `device_sign_in`;
      `POST /youtube/auth/device`, `api.rs` `start_device_sign_in`;
      `AuthStatus.deviceSignIn` = `DeviceSignIn::{Waiting {url, userCode},
      Failed {message}}`, `models/src/status.rs`; a denied or refused code
      is remembered until the next sign-in; `refresh` no longer ends a
      waiting flow). The app (`packages/app/native/src/youtube.rs`
      `phone_sign_in_route`): `POST` starts it, `GET` checks every 2 s
      (`hx-trigger="load delay:2s"`) and answers with the phone part alone
      while it waits (typing elsewhere survives), then the section: "Signed
      in with your phone", why it failed, or "The code expired before it
      was approved". The UI shows the QR code, the code in big text
      (`user_code_in`), the verification page as a link, "Waiting for you
      to approve MoosicBox on your phone…", and "Get a new code".
    - PROOF (browsers): each signed-in profile is a button "Use
      @moosicboxtest from Firefox (default)" (`use_browser_button`,
      `use_browser_label`), the others listed with why
      (`detected_browser`), then "Search again".
    - Deviation (phone sign-in in any mode): the generic `/media-api/auth`
      poll only works while the profile's `ApiAuth` is the device flow
      (anonymous or OAuth), so a cookies profile that needs a reconnect
      couldn't sign in by phone. The new endpoint drives the same `Poll`
      `ApiAuth` whatever the mode. Fixed on the way: a replaced poll login
      ending (timing out) reset the newer login's state; and (found in the
      Phase 17 review) a replaced login kept asking Google for its old code
      for up to 15 minutes, so a refusal of it, or a failed check, showed
      "The phone sign-in didn't finish" under an account the new code had
      signed in. A replaced login now stops checking
      (`packages/api_auth/src/lib.rs` `begin_poll_login` with
      `poll.rs` `PollAuth::wait_for_authorization_while`; tests
      `a_replaced_poll_login_stops_and_changes_nothing`,
      `wait_for_authorization_while_stops_once_unwanted`, and
      `youtube_auth.rs`
      `a_phone_sign_in_starts_in_any_mode_and_switches_to_oauth_once_approved`).
- [x] Signed-in state shows the account (name or handle and avatar when
      known), the method, and "Sign out"
    - PROOF: `AuthStatus.account` (`YoutubeAccount`, `#[serde(default)]`):
      `YoutubeAuth::account` asks the account menu through the profile's
      provider once per sign-in (keyed by `session_epoch`; a failed lookup
      retried after `ACCOUNT_RETRY_AFTER`, 1 min), filled by `api.rs`
      `auth_status` for every auth answer and `/youtube/status` (the
      health is read after it, since a signed-out answer breaks the
      session). UI `account_card`: the avatar (`image`, 48 px round), the
      name, the handle under it, `signed_in_with` ("Signed in with your
      phone" / "a browser's cookies" / "a cookies.txt"), the phone's note
      on age-restricted videos, and "Sign out" (`YOUTUBE_SIGN_OUT_URL` →
      `DELETE /youtube/auth`, `sign_out_route`). An OAuth sign-in's account
      is shown when the account menu answers the token (else "Signed in to
      YouTube").
- [x] `NeedsReconnect` banner in the app shell, linking to the sign-in section
    - PROOF: `ui/src/youtube.rs` `youtube_reconnect_banner` (in the sidebar
      under the connection's status, `ui/src/lib.rs` `sidebar_navigation`;
      hidden and roomless while `OK`): "YouTube needs you to sign in
      again", `ReconnectReason::message()`, and "Sign in to YouTube" →
      `YOUTUBE_SIGN_IN_PAGE_URL` (`/settings/youtube/sign-in`, a page with
      the section alone, `sign_in_page_route`). Its state
      (`ui::state::State::youtube_reconnect`, set by `convert_state`) comes
      from `native/src/youtube.rs`: the `YOUTUBE_AUTH_HEALTH` websocket
      event for the profile in use (`handle_ws_message`, registered in
      `init_app_state`), `refresh_health` when the connection is ready
      (`events.rs`), and every section load (each answer carries the banner
      fragment). The section shows the same notice (`reconnect_notice`) and
      offers the ways in again.
    - Deviation: the banner first floated over the page, but it covered the
      page it leads to; the sidebar shows it on every page without
      covering any.
- [x] QR rendering: add a workspace QR crate (latest version,
      `default-features = false`) and render as an image or SVG through
      hyperchad
    - PROOF: `qrcode = { version = "0.15.0", default-features = false }`
      (latest on crates.io, 2026-11-19) in the workspace `Cargo.toml`;
      `moosicbox_app_native_ui` opts into `svg` under its `youtube`
      feature. `youtube::qr_code_svg` (level M, quiet zone, 8 px modules,
      black on white), served as `image/svg+xml` by
      `qr_code_route` (`YOUTUBE_QR_CODE_URL?text=…`) and shown with
      `image src=(qr_code_url(url))`. Fixed on the way: egui's app image
      routes lost their URL's query (`hyperchad_renderer_egui`
      `feedback.rs` `load_router_resource` now uses
      `RouteRequest::from_path`; test
      `raw_asset_routes_get_the_query_of_their_url`).
- [x] Screenshot baselines for each state (signed out, waiting for the phone,
      detected browsers, signed in, needs reconnect), committed inside the Nix
      shell
    - PROOF: `packages/hyperchad/renderer/egui/scripts/scenarios/`
      `seeded-youtube-settings` (`signed-out`, `youtube-yt-dlp`,
      `advanced`), `seeded-youtube-phone-sign-in` (`waiting-for-phone`: the
      QR code and `MBX-QRS-TUVW`), `seeded-youtube-browsers`
      (`detected-browsers`, then `signed-in` after the one-click button: the
      stand-in account's avatar, name, handle, method, Sign out),
      `seeded-youtube-reconnect` (`banner` on the home page, then
      `needs-reconnect` on the page it leads to). Baselines under
      `baselines/seeded-youtube-*/` (git LFS, committed with `nix develop
      -c git commit`). The stand-ins: `fake_youtube.py` (account menu by the
      jar's `SAPISID`, the OAuth device flow, `write_fake_browsers`, the
      stand-in yt-dlp exporting their cookies), `seeded_server.py`
      (`YOUTUBE_OAUTH_URL`, a scenario's `youtube_sign_in:
      "revoked-cookies"`), `profiles.rs` `OAUTH_URL_ENV`
      (`YOUTUBE_OAUTH_URL`) and the server's browser detection asking the
      same `InnerTube` URL as the providers.
    - Fixed on the way (renderer bugs the scenarios found):
      `hyperchad_transformer` `layout/calc.rs` panicked on justified
      content whose children are all out of the flow (test
      `justify_content_with_only_out_of_flow_children_lays_out`); egui
      didn't lay a `details` out again when toggled (`widgets/dispatch.rs`,
      test `toggling_a_disclosure_asks_for_a_new_layout`); and the music
      services section kept its load trigger around its answer, so egui
      loaded it again when anything inside changed, dropping the browsers a
      search found (`settings.rs` `music_api_settings_loader`, the answer
      now replaces the loader).

#### Phase 17 Verification Checklist

- [x] `cargo fmt`
    - PROOF: `cargo fmt --all -- --check` passes.
- [x] `cargo clippy --all-targets -- -D warnings`
    - PROOF: passes workspace-wide inside `nix develop`; also
      `moosicbox_youtube` with `--no-default-features` and each of `db`,
      `db,ytdlp`, `detect`, `api`, and `--all-features`;
      `moosicbox_app_native_ui` with and without default features;
      `moosicbox_app_native` without `youtube`, with `youtube` but not
      `youtube-detect`, and with its defaults; `hyperchad_renderer_egui`
      with `feedback`. Tauri: `cargo check -p moosicbox_app` in
      `nix develop .#tauri-hyperchad-vanilla-js` passes.
- [x] Tests pass for the touched packages
    - PROOF: `moosicbox_youtube` (172 unit; `youtube_auth` 19, +3: a phone
      sign-in in any mode switching to OAuth once approved, a denied one
      saying why until the next sign-in, the account asked once per
      sign-in and retried after a failure; `youtube_api` 17, +2: the
      account and the phone sign-in in the auth state over a local
      stand-in, `YOUTUBE_OAUTH_URL`; the rest as in Phase 15),
      `moosicbox_youtube_models` 66 (+2), `moosicbox_api_auth` 74 (+2),
      `moosicbox_app_native_ui` 277 (+8 YouTube UI: layout order, Advanced,
      the account card, reconnect, waiting and failed phone sign-ins, QR
      codes, the banner; +1 settings: YouTube's sign-in left out of its
      music service) and `egui_layout` 4 (snapshots re-blessed for the
      banner slot and the music services loader), `moosicbox_app_native`
      lib 61, `youtube_settings` 21 (+4: phone sign-in waiting/approved/
      sign out, expired/failed, the QR route, the banner following the
      health), `bmux_settings`/`bmux_actual_app`/`bmux_background` with
      `bmux`, `hyperchad_renderer_egui` 293 (+2), `hyperchad_transformer`
      (`layout`) 537 (+1). Each run on its own, `LD_LIBRARY_PATH` unset.
- [x] Screenshot tests pass
    - PROOF: `run-visual-suite 'seeded-youtube-*' seeded-settings
      settings-disconnected` (run `p17-verify`, after blessing): all 9
      pass, the new baselines matching on the rerun. Python contract tests
      (`test_*.py`, 64) pass in `nix develop .#egui-visual-test`.
- [ ] Manual (needs the user): sign in by phone; sign in by detected browser
      Not done: it needs a real Google account approving a code on a phone,
      and a browser signed in to YouTube on this machine (none is: Phase 15).
      In the app: Settings → YouTube → "Sign in with your phone", scan the
      QR code and approve; and "Find signed-in browsers" → "Use … from …".

## Browsing, Video Page, and Downloads Polish (Phases 18–23)

Added 2026-12-07 after the user's first real use. Sign-in is good. Finding,
playing, and downloading videos is rough:

- **No artwork anywhere.** The native client fetches `i.ytimg.com` and
  `yt3.ggpht.com` itself (`ArtworkRef::Image` holds the raw URL,
  `ui/src/media.rs` `artwork_url`/`thumbnail_img`). A failed fetch silently
  shows `album.svg`. The visual harness rewrites every thumbnail to localhost,
  so this path was never exercised.
- **Search results open the channel.** `media::item_page_url` sends videos to
  `/channels`, and no video page exists.
- **The channel page is thin.** It reuses `artist_layout` with Videos and
  Playlists sections only, and has no tabs, sort, search, banner, or about.
  `VideoApi::channel_videos`/`channel_playlists` take only an offset and a
  limit. Every page request re-walks InnerTube continuations from the first
  page (`innertube/paging.rs`).
- **Metadata is dropped.** `convert.rs` drops the published date for list
  items, view counts, shorts/members/live flags, like count, channel video
  count, and the owner avatar. The watch (`next`) parser exists but is never
  used. Chapters aren't parsed.
- **Downloading is undiscoverable.** In the user's words: "dont know what
  button to press, or action to do to do it". Download is only inside the
  "more" menu and on the playlist page, and nothing confirms that it started
  or shows where it went. Finished tasks report 0 progress and 0 bytes.
- **Playing is slow.** `PlayVideos`/`QueueVideos` re-fetch every video through
  a player request, one at a time.

### Design Decisions (RESOLVED)

#### B1. The server serves all artwork ✅

- **Decision**: video, channel, and video-playlist artwork is served by the
  server, like album covers. Routes are `/files/videos/{id}/{w}x{h}`,
  `/files/channels/{id}/{w}x{h}`, and `/files/video-playlists/{id}/{w}x{h}`,
  each with `?source=&profile=`. The server picks the smallest thumbnail at
  least the requested size, fetches it, resizes and encodes it with
  `moosicbox_image`, and caches it on disk. A cache miss for an entity that
  isn't stored is resolved through `VideoApi`.
- **Client side**: `ArtworkRef` gains entity-keyed variants (or `Image`
  carries the entity) so `artwork_url` always builds a server URL. Clients
  never fetch remote image hosts.
- **Errors**: image fetch failures are logged at warn level in the egui
  renderer.
- **Root cause**: reproduce why the direct fetch fails today and record it.

#### B2. A video page; titles open pages ✅

- **Decision**: add `/videos?videoId=&source=`. A video's thumbnail and title
  open its page, the channel name opens the channel, and the hover play button
  plays immediately. This applies everywhere: search, channel tabs, playlist
  rows, related videos, the queue, and now-playing.
- **Page contents**:
    * a large thumbnail
    * title, channel card (avatar, subscribers, link), views, date, duration
    * actions: Play, Play next, Add to queue, Like, Add to library,
      **Download**, Add to playlist
    * a collapsible description with links and timestamps that seek
    * chapters shown as a tracklist: clicking one plays from it, and the player
      and now-playing show the current chapter
    * related videos, plus an "autoplay related when the queue ends" setting
      (off by default)

#### B3. A real channel page ✅

- **Header**: banner, avatar, name, handle, subscribers, video count,
  Add to library, Play, and Shuffle.
- **Tabs as routes**: Home (featured shelves), Videos, Shorts, Live,
  Podcasts, Playlists, and About. Each tab is shown only when the channel has
  it, according to the browse response's tab list.
- **Sort**: Latest, Popular, and Oldest where YouTube offers the chips.
- **Search within channel**: YouTube's channel search.
- **Paging**: infinite scroll everywhere.
- **Play and Shuffle**: act on the current tab and sort, and keep loading past
  the first page as the queue drains.
- **Generic model**: `VideoApi` gains generic `ChannelTab`, `ChannelSort`,
  `channel_tabs`, `channel_tab_items`, `channel_search`, and `channel_about`,
  with capability flags so other video sources can opt in.

#### B4. Continuation cursors are cached server-side ✅

- **Decision**: InnerTube cursors are kept in a TTL'd cache keyed by
  (endpoint, params, query, sort, offset). Page N+1 continues from page N's
  token instead of re-walking from the start. A cache miss falls back to the
  walk.

#### B5. Downloading is obvious ✅

- **Where**: a visible Download button on the video page (primary row), on
  every video row (an inline icon beside play and queue, not only in the menu),
  on playlist pages ("Download all"), and on channel tabs ("Download all in
  this tab", confirming the count).
- **Feedback**: a toast ("Downloading “X” · View downloads"), and per-item state
  on rows and the video page (queued, then downloading with %, then downloaded
  ✓, or failed with a retry), fed by WS download events.
- **Downloads page**: a nav entry. Finished tasks show their real size and
  progress (this fixes the pre-existing bug), with readable errors.
- **Afterwards**: downloaded videos appear in Library → Videos with a
  "Downloaded" filter, and play from the local file.

#### B6. Fast play and queue ✅

- **Decision**: play and queue actions send the `ApiVideo` data the page
  already has, or fetch it in one batch call. Streams resolve lazily at play
  time with next-item prefetch, so there is never a player request per queued
  video up front.

## Phase 18: Artwork Through the Server ✅ **COMPLETE**

- [x] Reproduce and record why direct thumbnail fetches fail in the app
      PROOF: see "Phase 18 root cause" below (real `moosicbox_server` +
      the native app in the visual harness's launcher, real YouTube, a
      search for "blender").
- [x] `/files/videos|channels|video-playlists/{id}/{w}x{h}` routes: thumbnail
      selection, fetch, resize/encode, disk cache, `VideoApi` resolution on a
      miss, correct cache headers, 404 when nothing exists
      PROOF: `packages/files/src/files/video_artwork.rs`
      (`get_video_artwork`, `get_account_artwork`, `load`, `read_cached`,
      `cache`, `fetch_image`, `resize`); endpoints `video_artwork_endpoint`,
      `channel_artwork_endpoint`, `video_playlist_artwork_endpoint`,
      `account_artwork_endpoint` in `packages/files/src/api.rs`
      (`Cache-Control: public, max-age=1209600`; 400/401/404/502/500
      mapping); selection `moosicbox_video_models::thumbnails_for_size`;
      resizing `moosicbox_image::covering_size`,
      `image::try_resize_bytes_covering(_async)`,
      `libvips::resize_bytes_covering`; resolution
      `VideoApi::artwork`/`account_artwork` (`packages/video_api/src/lib.rs`,
      answered from `CachedVideoApi`'s listings and search results), and
      `YoutubeVideoApi::artwork` (a video's 16:9 thumbnails from its id at
      `YOUTUBE_THUMBNAIL_URL`; channels' and playlists' artwork remembered
      from searches, listings, and lookups by `KnownArtwork`, since the
      server doesn't wrap the provider in `CachedVideoApi`,
      `packages/youtube/src/provider/mod.rs`). Every image of an item
      answering 404/410 is a 404 (`VideoArtworkError::Missing`); the
      account avatar is `Cache-Control: private, max-age=300`.
- [x] Entity-keyed `ArtworkRef`. `artwork_url`/`thumbnail_img` build server
      URLs honoring the requested size (1x and 2x srcset).
      PROOF: `ArtworkRef::{AlbumCover, Video { kind, id, api_source },
      Account { api_source }}` and `ArtworkRef::server_path`
      (`packages/media/models/src/lib.rs`); `media::artwork_url`,
      `artwork_ref_img`, `artwork_img`, `channel_avatar_img`,
      `video_playlist_thumbnail_img` (`packages/app/native/ui/src/media.rs`,
      `thumbnail_img` is gone) used by search, channel, video playlist,
      downloads, queue, now-playing, sessions, player bar and the YouTube
      account card; the Tauri media session (`artwork_url` in
      `packages/app/tauri/src-tauri/src/lib.rs`) and UPnP's DIDL
      (`artwork_uri` in `packages/upnp/src/player.rs`) use `server_path` too.
- [x] egui logs image failures at warn level
      PROOF: `Load::fail` and the selection/raster paths in
      `packages/hyperchad/renderer/egui/src/resources.rs`
      (`hyperchad egui: image <source> failed: <why>`); the entry budget
      that blanked real search pages is 4096 (`ResourceLimits::default`).
- [x] Visual harness: the fake YouTube serves thumbnails on its own hosts and
      the app gets them only through the server proxy (no localhost rewrite on
      the client side)
      PROOF: `fake_youtube.py` (`/img/<host>/...`, `thumbnail_url`, records
      `img:` fetches), `seeded_server.py` (`YOUTUBE_THUMBNAIL_URL`),
      `visual_suite.py` (`direct_image_sources`: a seeded scenario fails when
      any recorded image source is the stand-in YouTube; `youtube_images`
      counts the server's fetches), README "Seeded server"; re-blessed
      `baselines/seeded-youtube-{search,channel,playlist}` (images now
      resized by the server).
- [x] Tests: selection by size, caching, miss resolution, error paths, and URL
      building for every surface (search, channel, playlist, queue,
      now-playing, player bar)
      PROOF: `moosicbox_video_models` (`the_smallest_thumbnail_covering_the_box_comes_first`, ...),
      `moosicbox_image` (`covering_size` and byte-resize tests),
      `moosicbox_video_api` (`the_artwork_of_search_results_needs_no_lookup`, ...),
      `moosicbox_files` (`files::video_artwork::tests`, including
      `artwork_whose_every_image_does_not_exist_is_missing`;
      `tests/video_artwork_endpoint.rs`, including
      `the_accounts_avatar_is_served_resized_and_kept_briefly`;
      `tests/media_endpoint.rs`),
      `moosicbox_youtube` (`tests/video_api.rs`
      `a_videos_thumbnails_are_known_from_its_id_and_the_rest_are_looked_up`,
      `the_artwork_of_search_results_needs_no_lookup`,
      `the_accounts_avatar_is_its_photo_once_looked_up`;
      `tests/youtube_api.rs` thumbnail URL env), `moosicbox_app_native_ui`
      (media, search, channels, video_playlists, downloads, play_queue,
      now_playing, playback_sessions, playlists, youtube, and the player bar
      `the_player_bar_shows_a_playing_videos_thumbnail_from_the_server`),
      `moosicbox_app_native` `tests/video_pages.rs`, `moosicbox_app` (Tauri),
      `moosicbox_upnp`, `hyperchad_renderer_egui`
      (`every_failed_image_is_logged_at_warn_level_with_its_source`,
      `a_page_with_hundreds_of_images_loads_them`), `test_visual_suite.py`
      (`ImagesThroughTheServer`, `test_the_fake_serves_images_and_records_each_fetch`).

#### Phase 18 Verification Checklist

- [x] `cargo fmt`
- [x] `cargo clippy --all-targets -- -D warnings` (each touched package on
      its own, `moosicbox_files` also with `--no-default-features --features
      api` and `api,libvips`)
- [x] Touched packages' tests (each run on its own)
- [x] Live: the real server shows real YouTube thumbnails in the app (screenshot recorded)
      PROOF: `spec/youtube/screenshots/phase-18-live-search.png` and
      `phase-18-live-channel.png`: the debug server against real YouTube, the
      native app's search for "blender" and a channel page; every image node
      in the recorded states came from the server (`127.0.0.1:<port>/files/...`)
      and the app logged no image failure.

### Phase 18 root cause

Reproduced 2026-12-07 with the real `moosicbox_server` (fresh HOME, real
InnerTube) and the native app (egui, wgpu on llvmpipe) driven by the visual
harness's launcher: search "blender", YouTube tab.

1. **The search page paints no image at all.** A real YouTube search answers
   50 results; with each row's action icons the document holds 272-273
   `<img>` nodes. The egui image adapter's `ResourceLimits::max_entries` was
   256, and `ImageResources::reconcile` refuses the whole document past it
   ("never claim partial image membership is ready"): every entry is
   cleared, so every image on the page (thumbnails and icons alike) fails to
   paint, logged only as one ERROR "image entry budget exceeded: 272 > 256"
   and a flood of "image adapter must reconcile before painting". The fake
   YouTube's captured search has fewer results, so the harness never crossed
   the budget. Raised to 4096 (entries are bookkeeping; textures keep their
   own 64 MiB budget).
2. **With the budget raised, the client's direct fetch of `i.ytimg.com`
   works** (the same run showed real thumbnails), so the fetch itself was
   not broken, but it loaded each thumbnail at the largest size the source
   lists (720x404, 1.1 MiB of texture each, ~55 to exhaust the texture
   budget), and every failure was silent: `Load::install` set
   `ResourceStatus::Failed` without logging, leaving the `album.svg`
   placeholder. Failures now log at warn, and the server serves each image
   at the size the box needs.
3. The signed-in account's avatar in the YouTube settings was fetched from
   `yt3.ggpht.com` directly as well (found by the harness's new
   direct-image check); it is served by `/files/account/{w}x{h}` now.

### Phase 18 deviations

- `ArtworkRef::Image(Thumbnail)` is replaced (hard break) by
  `ArtworkRef::Video { kind: VideoArtworkKind, id, api_source }` (one variant
  with a kind rather than three), plus `ArtworkRef::Account { api_source }`
  for the signed-in account's avatar, which the problem list didn't name.
  `VideoApi` gained `artwork(kind, id)` and `account_artwork()` (generic,
  with defaults), and the files package `/files/account/{w}x{h}`.
- The server scales images to *cover* the requested box (never cropping or
  enlarging) rather than fitting inside it, so 16:9 thumbnails shown in
  square boxes stay sharp.
- `YoutubeVideoApi` answers a video's thumbnails from its id
  (`mqdefault`, `hq720`, `maxresdefault`; the 4:3 `hqdefault`/`sddefault`
  are letterboxed) instead of a player request per video; the place is
  configurable with `YOUTUBE_THUMBNAIL_URL` (the harness points it at the
  stand-in). A failing candidate (an old video has no `hq720`) falls back to
  the next.
- The renderer's image entry budget fix (root cause 1) is in
  `hyperchad_renderer_egui`, outside the phase's file list.
- Spec PNGs are stored in Git LFS (`.gitattributes`: `spec/**/*.png`).
- Android (AGENTS.md): the debug APK built, installed and launched on the
  `moosicbox-dev` emulator, connected to its bundled server, and its home
  page rendered (screenshot looked at). The YouTube search couldn't be
  reached there: at phone width the search button lays out at (0, 0)
  (`android.sh ui`), a pre-existing layout problem outside this phase, so
  the thumbnails were verified live on the desktop app instead (above).

## Phase 19: Metadata Fidelity, Cursor Cache, Fast Play ✅ **COMPLETE**

- [x] `convert.rs` keeps:
    * the published date for list items (relative text → approximate date,
      raw text kept)
    * view count
    * short, members-only, and live/upcoming flags
    * like count, keywords, category
    * channel video count
      PROOF: `Video`/`ApiVideo` gained `published_text`, `like_count`,
      `is_upcoming`, `is_short`, `members_only`, `keywords`, `category`,
      `chapters`, and `Channel`/`ApiChannel` `video_count`
      (`packages/video/models/src/{lib,api}.rs`, `#[serde(default)]` so older
      wire forms still read); `parse::parse_relative_date`
      (`packages/youtube/src/innertube/parse.rs`: `3 weeks ago`, `Streamed 12
      days ago`, the TV client's `13y ago`; a month is 30 days, a year 365);
      `convert::video`/`video_at` (approximate date counting from now, to the
      second, words kept), `video_details` (likes, tags, category),
      `watch_video` (likes, chapters), `channel` (video count)
      (`packages/youtube/src/innertube/convert.rs`).
- [x] `ChannelRef` gains the avatar. The owner avatar is parsed from watch and
      lockup data.
      PROOF: `ChannelRef { id, name, thumbnails }` with `ChannelRef::new`,
      `with_thumbnails`, `thumbnail` (`packages/video/models/src/lib.rs`);
      `YtChannelRef.thumbnails` (`packages/youtube/models/src/innertube.rs`);
      parsed from the watch page's `videoOwnerRenderer.thumbnail`, a lockup's
      `decoratedAvatarViewModel` (only when it links the byline's channel, not
      a collaborator's), a classic result's
      `channelThumbnailSupportedRenderers`, and a channel page's header for its
      own items (`with_avatar`, `avatar_channel`, `video_renderer`, `channel`
      in `parse.rs`); `Channel::channel_ref` carries it.
- [x] Chapters: parse them from the watch page (macro markers) with a
      description-timestamp fallback, into `Video.chapters`
      (`Chapter { title, start, thumbnails }`)
      PROOF: `Chapter`, `chapters_from_description` (at least 3, the first at
      `0:00`, ascending; a time at the start or end of a line, bracketed or
      not), `chapter_at`/`Video::chapter_at`
      (`packages/video/models/src/lib.rs`); `parse::marker_chapters` (the
      description chapters' macro markers panel, else the auto chapters', else
      the player bar's `chapterRenderer`s), `macro_marker`,
      `player_bar_chapter`, with the description fallback in `parse::watch`;
      new fixture `tests/fixtures/innertube/next_chapters.json` (Blender 4.0
      New Features, captured live; `capture.sh` and the fixtures README record
      it).
- [x] `VideoApi::video_page` (watch: details, chapters, related, channel
      subscriber count) wired to `client.watch`
      PROOF: `VideoPage { video, channel_subscriber_count, related }` and
      `VideoPage::of` (`packages/video/models/src/lib.rs`), `ApiVideoPage`
      (`api.rs`); `VideoApi::video_page` (default: the video alone with its
      description's chapters; `CachedVideoApi` asks every time but remembers
      the video and the related ones) (`packages/video_api/src/lib.rs`);
      `GET /video-api/video/page` (`video_page_endpoint`,
      `packages/video_api/api/src/lib.rs`); `YoutubeVideoApi::video_page`
      asks `next` and `player` at once and merges them with
      `convert::video_page` (`packages/youtube/src/provider/mod.rs`).
- [x] Cursor cache (B4) for search, channel tabs, and playlists
      PROOF: `paging::{CursorCache, CursorKey, cached_paged}`
      (`packages/youtube/src/innertube/paging.rs`; 10 minutes, 256 lists,
      injectable clock); `InnerTubeClient::{search_paged, channel_paged,
      channel_videos_paged, channel_playlists_paged, playlist_videos_paged}`
      go through it, `InnerTubeClientBuilder::cursor_cache`,
      `InnerTubeClient::cursors` (`innertube/mod.rs`);
      `YoutubeVideoApi::lists_client` clears it when the sign-in changes and
      `sync_account` before reading the account
      (`provider/{mod,sync}.rs`).
- [x] Fast play and queue (B6): play actions carry `ApiVideo`, plus a batch
      `/video-api/videos` lookup
      PROOF: `ActionVideos::{Videos, Ids}` and `ActionVideos::of` (without
      descriptions, tags, and image URLs) carried by `Action::PlayVideos` and
      `QueueVideos` (`packages/app/native/ui/src/lib.rs`; built in
      `search.rs`, `channels.rs`, `menus.rs`, `media.rs`);
      `videos::action_videos` and the batched `videos::fetch_videos` (one
      request per 100 ids) (`packages/app/native/src/videos.rs`,
      `actions.rs`); `VideoApi::lookup_videos` (default: every id at once;
      `LibraryVideoApi` one query; `CachedVideoApi` asks only for what it
      lacks; `YoutubeVideoApi` answers the videos it listed or found
      (`KnownVideos`) without a request) behind `GET
      /video-api/videos?videoIds=`, which any source answers now, in the ids'
      order.
- [x] Tests: fixtures for each new field, chapter parsing (both sources),
      cursor cache hit/miss/expiry, and that play actions make no per-video
      player request
      PROOF: `moosicbox_video_models` (`descriptions_list_chapters_one_per_line`,
      `descriptions_that_merely_mention_times_have_no_chapters`,
      `the_chapter_at_a_position_is_the_last_one_started`,
      `a_video_page_of_a_video_alone_reads_its_descriptions_chapters`,
      `older_wire_forms_without_the_newer_fields_still_read`,
      `a_video_page_converts_both_ways`); `moosicbox_youtube`
      `tests/innertube_parse.rs` (`a_watch_pages_chapters_are_its_macro_markers`,
      `without_markers_a_watch_pages_chapters_are_its_descriptions_timestamps`,
      avatars and likes on `search_all`, `browse_channel_videos`,
      `browse_playlist`, `next`; snapshots re-accepted), `parse.rs`
      (`relative_publish_times_parse_into_approximate_dates`,
      `a_lockups_avatar_is_its_bylines_channels_only`,
      `a_classic_results_avatar_is_its_channels`,
      `like_counts_read_the_exact_text_else_the_rounded_title`,
      `player_bar_markers_are_chapters_when_the_panel_is_missing`),
      `convert.rs` (`list_flags_carry_over`,
      `details_add_likes_tags_and_category`,
      `a_video_page_merges_the_watch_page_with_the_players_metadata`, ...),
      `paging.rs` (`a_cached_list_continues_from_its_last_token`,
      `an_expired_list_is_walked_again_from_its_first_page`,
      `lists_are_cached_apart_by_key_and_item_type`,
      `a_failed_first_page_caches_nothing`), `tests/video_api.rs`
      (`a_videos_page_is_its_watch_page_and_metadata_asked_for_at_once`,
      `a_videos_page_has_its_chapters`,
      `a_missing_videos_page_is_none_and_a_failed_one_an_error`,
      `a_batch_lookup_asks_only_for_videos_not_listed_yet`,
      `a_lists_next_window_continues_from_its_cached_cursor`,
      `signing_in_forgets_the_cached_lists`), live
      (`innertube_live::live_watch_page_and_player_metadata`,
      `live_smoke::live_a_videos_page_has_its_chapters_related_videos_and_metadata`);
      `moosicbox_video_api` (`a_batch_lookup_finds_each_video_in_order_and_leaves_out_missing_ones`,
      `a_cached_batch_lookup_asks_the_source_only_for_what_it_lacks`,
      `a_cached_video_page_is_asked_again_but_remembers_the_video`, ...);
      `moosicbox_video_api_api` (`looks_the_videos_with_some_ids_up_at_once_in_order`,
      `gets_a_videos_page`); `moosicbox_library` (batch lookup in
      `the_library_api_pages_by_library_id_and_has_no_streams`);
      `moosicbox_app_native_ui` (`play_actions_carry_videos_without_what_playing_doesnt_use`,
      `queue_actions_can_carry_only_ids`); `moosicbox_app_native`
      `tests/video_pages.rs` (`play_actions_carry_their_videos_and_ask_the_server_nothing`:
      no `/video-api` request for carried videos, one `/video-api/videos`
      per hundred ids, recorded by the test server).

#### Phase 19 Verification Checklist

- [x] `cargo fmt`
- [x] `cargo clippy --all-targets -- -D warnings`
      PROOF: each touched package on its own (`moosicbox_video_models`,
      `moosicbox_youtube_models`, `moosicbox_youtube` (also
      `--no-default-features` and `--no-default-features --features
      video-api`), `moosicbox_video_api`, `moosicbox_video_api_api`,
      `moosicbox_library`, `moosicbox_media_models`,
      `moosicbox_music_api_models`, `moosicbox_schema`,
      `moosicbox_app_native_ui`, `moosicbox_app_native`, `moosicbox_app`,
      `moosicbox_downloader`, `moosicbox_upnp`, `moosicbox_session`,
      `moosicbox_player`, `moosicbox_files`, `moosicbox_tunnel_sender`).
- [x] Touched packages' tests
      PROOF: each run on its own, all passing: `moosicbox_video_models` 24,
      `moosicbox_youtube_models` 66, `moosicbox_youtube` 400 (in `nix
      develop`; plus the ignored live `innertube_live` 4/4 and `live_smoke`
      4/4 against the real YouTube), `moosicbox_video_api` 22,
      `moosicbox_video_api_api` 14, `moosicbox_library` 121,
      `moosicbox_media_models` 39, `moosicbox_music_api_models` 9,
      `moosicbox_schema` 46, `moosicbox_downloader` 149, `moosicbox_upnp` 17,
      `moosicbox_session` 62, `moosicbox_player` 140, `moosicbox_files` 158,
      `moosicbox_tunnel_sender` 59, `moosicbox_app_native_ui` 290,
      `moosicbox_app_native` 92, `moosicbox_app` 12 (app crates with
      `LD_LIBRARY_PATH` unset).

### Phase 19 live check

The debug `moosicbox_server` with a fresh HOME against the real YouTube
(2026-12-08):

- `GET /video-api/video/page?videoId=LcQkk7NbOoY` answered in 0.8 s: 694 s
  long, 8,002 likes, "Film & Animation", 18 tags, the 8 chapters (Intro 0 s
  … Video & Compositing 628 s), 1.26M subscribers, the owner's avatar (3
  sizes), and 20 related videos ("3w ago" dated three weeks back).
- The Blender channel's uploads, 30 at a time: offsets 0, 30, and 60 took
  0.21, 0.18, and 0.21 s (the log shows the first page fetched once, then
  "continues from its cached cursor"); offset 0 again took 3.5 ms.
- After a search, `GET /video-api/videos?videoIds=` of 10 listed results
  answered in 1.9 ms (no request to YouTube); two videos never listed took
  0.18 s (their `player` requests at once).

### Phase 19 deviations

- **Cursor cache key.** B4 names (endpoint, params, query, sort, offset). The
  cache keeps one entry per list, keyed by (endpoint, query or browse id,
  params, item type), holding the list's cursor: the items fetched so far,
  the last token, and how the next page is fetched (an OAuth playlist's
  continuations go to the client that answered it). Any window already
  fetched is answered from it, and the next continues from the last token,
  so an offset in the key isn't needed; a sort is part of `params` (Phase
  21). Entries expire 10 minutes after the first page (never refreshed by
  use, so a list is never older than that); the cache holds 256 lists, and
  a sign-in change or an account sync clears it.
- **Video page.** A watch page has no duration, thumbnails, tags, or
  category, so `YoutubeVideoApi::video_page` asks `player` at the same time
  and merges the two (`convert::video_page`). Without the metadata the watch
  page alone is the page. `VideoApi::video_page` has a working default (the
  video alone, its description's chapters), so it needs no capability flag.
- **Batch lookup.** It is a generic `VideoApi::lookup_videos` behind the
  existing `GET /video-api/videos?videoIds=`, which every source answers now
  (it was the library's listing before, so sources without a library refused
  it), in the ids' order. Play actions carry the videos (`ActionVideos`)
  without their descriptions, tags, and image URLs: the server serves every
  image by id (Phase 18), and the markup stays small.
- **Library.** The library doesn't store the new fields (relative publish
  text, likes, flags, tags, chapters); its videos have them empty.
- **Chapter frames.** Chapters keep YouTube's frame URLs
  (`i.ytimg.com/.../hqdefault_*.jpg?sqp=…`). Clients never load a source's
  images (Phase 18), so Phase 20 needs a server route before it shows them.
- **`struct_excessive_bools`** is allowed on `Video` and `ApiVideo`: the
  flags are flat on the wire, and `isLive` (also a library column) predates
  the rest.
- **Android** (AGENTS.md): not run. The shared UI change is the play and
  queue actions' payload. At phone width the YouTube search can't be reached
  (Phase 18's finding), so no video surface is reachable there yet; the
  actions are covered by the UI and route tests and the live server check
  above.

### Phase 19 verification fixes

An adversarial pass over the phase found and fixed:

- **Played videos lost their artwork.** `ActionVideos::of` dropped every
  thumbnail, and `Playable::artwork` is `None` for a video without one, so
  a video played or queued from a page showed no artwork in the queue, the
  player bar, now playing, or the OS media session. A carried video now
  keeps its best thumbnail's size without its URL (it only says there is
  artwork; the server serves it by id, and no source URL reaches the
  markup). PROOF: `ActionVideos::of` (`packages/app/native/ui/src/lib.rs`,
  test `carried_videos_keep_their_artwork`), and
  `play_actions_carry_their_videos_and_ask_the_server_nothing`
  (`packages/app/native/tests/video_pages.rs`) now checks each carried
  video's artwork.
- **Approximate dates shown as exact, moving daily.** With list items dated
  from their relative words, channel cards and playlist rows printed
  "November 25, 2026" for "Streamed 12 days ago": a date that looks exact
  but isn't, and that changes every day (the `seeded-youtube-playlist`
  capture no longer matched its baseline, contrary to the phase's "no
  rendered output changed"). Rows and cards now show the source's own words
  when that is all it said, and the date only when exact.
  PROOF: `media::video_published` (`packages/app/native/ui/src/media.rs`,
  test `a_video_shows_its_sources_publish_words_else_its_date`), used by
  `channels::video_card` (test `videos_are_cards_that_play_them`) and
  `video_playlists` rows; the `seeded-youtube-playlist` baseline re-blessed
  (it shows "Streamed 12 days ago"); `run-visual-suite 'seeded-youtube-*'
  seeded-queue seeded-now-playing seeded-search seeded-downloads` all pass
  (`seeded-youtube-phone-sign-in` once after a seeding flake).
- Re-checked live against the real YouTube with a fresh server: the video
  page (0.75 s, 8 chapters, 8,002 likes, 18 tags, the avatar, 20 related;
  a missing or invalid id is 404), the batch lookup of 44 searched videos
  (4 ms, no YouTube request; 2 unlisted ids 0.22 s, a missing one left
  out), and the Blender uploads in windows of 30 (offset 0 again 3.8 ms,
  120 distinct videos over offsets 0–90).

## Phase 20: Video Page and Click Behavior ✅ **COMPLETE**

- [x] `/videos` native route and UI page per B2
      PROOF: `videos::video_route` and `fetch_video_page`
      (`packages/app/native/src/videos.rs`, registered in `src/lib.rs`)
      render `moosicbox_app_native_ui::video_page`
      (`packages/app/native/ui/src/video_page.rs`): `album_layout` with a
      wide (16:9) thumbnail that plays it (`media::wide_thumbnail_img` over
      the generic `image_box`, the server's `/files/videos/{id}/{w}x{h}`),
      the title, its numbers ("1,086,112 views · 3 years ago · 2:30 · 8,002
      likes", plus Live/Upcoming/Members only/Short), the channel card
      (avatar through the server by channel id, `channel_ref_avatar_img`;
      subscribers; link), and the actions Play, Play next, Add to queue,
      **Download**, Add to playlist, Add to Library and Like (wrapping onto
      a second row; `actions`). Tests: `video_page::tests`
      (`the_page_shows_the_video_its_numbers_and_its_channel`,
      `the_page_acts_on_the_video`,
      `a_library_video_is_neither_added_nor_downloaded_again`), route tests
      `a_video_page_shows_the_video_its_chapters_description_and_related_videos`
      and `a_video_page_for_a_video_that_isnt_there_fails`
      (`packages/app/native/tests/video_pages.rs`).
- [x] Description: linkified URLs, and timestamps that play from that time
      PROOF: `video_page::description_parts` splits each line into text,
      links (`https://…`, without the punctuation after them, keeping a
      bracket the link opened) and moments (`1:23`, `(01:02:03)`; not past
      the video's end), using `moosicbox_video_models::clock_seconds` (now
      public, and minutes/seconds must be under 60). Links open in the
      browser (`target="_blank"`); a moment is a span that runs
      `Action::PlayVideoFrom`. A description longer than 3 lines shows them
      with "Show more" (and "Show less"), switching which is displayed.
      Tests: `descriptions_link_their_urls_and_moments`,
      `the_description_opens_links_and_plays_from_its_moments`,
      `a_short_description_shows_whole`,
      `clock_times_are_minutes_or_hours_and_two_digit_parts`.
- [x] Chapters tracklist with play-from-chapter. The current chapter shows in
      the player bar and now-playing.
      PROOF: `video_page::chapters` is a `media_table_with_columns` (#,
      Chapter, Starts, Length) whose rows run `Action::PlayVideoFrom
      { videos, start }` (`packages/app/native/ui/src/lib.rs`). The action
      (`actions::play_from`, `packages/app/native/src/actions.rs`) seeks the
      video when it's the one playing (resuming it when paused), else plays
      it from there (`play_items` takes a seek). The progress line both the
      player bar and now playing show names the chapter
      (`player_current_progress`: "0:11 / 2:30 · User Interface", the title
      shortened to 40 characters), re-rendered on every seek. A video
      queued from a list has no chapters, so the app remembers the chapters
      of every video page it fetched and fetches the page of a video that
      starts playing without them, once (`videos::remember_chapters`,
      `load_chapters`, `with_known_chapters` in `convert_state`;
      `events::follow_current_item` re-renders the progress when they
      arrive). Tests: `chapters_are_a_track_list_that_plays_from_each`,
      `the_progress_line_names_a_videos_current_chapter`,
      `a_seek_updates_the_chapter_from_the_states_item`,
      `a_moment_of_the_video_playing_seeks_it`,
      `a_moment_of_another_video_plays_it_from_there`,
      `the_player_learns_a_videos_chapters_from_its_page_once`,
      `test_play_video_from_roundtrip`. Seen in the app (seeded harness):
      clicking the "User Interface" chapter played the video from 0:11 and
      the player bar read "0:11 / 2:30 · User Interface"
      (`#player-current-chapter` visible).
- [x] Related videos list, and the autoplay-related setting (off by default)
      in the session/queue logic
      PROOF: `video_page::related`/`related_video`: wide thumbnails with the
      hover play/menu buttons (`artwork_with_controls`, the generic form of
      `cover_with_controls`), titles opening their pages, channels linking
      theirs. The setting is the app's (`PersistenceKey::AutoplayRelated`,
      `AppState::autoplay_related`/`set_autoplay_related`,
      `packages/app/state/src/persistence.rs`), switched on the video page
      beside "Related" and under Settings → App
      (`video_page::autoplay_related_switch`, `routes::autoplay_related_route`
      at `/settings/autoplay-related`). `autoplay::follow`
      (`packages/app/native/src/autoplay.rs`), run on every position,
      queue or repeat change of the current session: when the queue's last
      item is a video, it's current and the session doesn't repeat
      (`ending_video`), it queues the first related video not already queued
      (`next_related`), once per video (`follow_once`). See the deviation
      below. Tests:
      `the_queue_ends_on_its_last_item_when_its_a_video_and_nothing_repeats`,
      `the_next_related_video_is_the_first_not_queued_yet`,
      `each_video_a_session_reaches_is_followed_once`,
      `autoplaying_related_videos_is_off_until_turned_on_and_remembered`,
      `related_videos_open_their_pages_and_play_with_the_switch_for_autoplay`,
      `the_autoplay_switch_turns_playing_related_videos_on_and_off`.
- [x] Click behavior (B2) on every surface, with tests updated (search,
      `media.rs`)
      PROOF: `media::item_page_url` is a video's own page
      (`video_page_url`/`video_url`), so the play queue, the player bar,
      now playing (thumbnail and title), the liked list and the session
      previews open it; the channel stays the subtitle's link
      (`subtitle_page_url`, `video_channel_url`, `media::details`). Search
      results open the page from the thumbnail and title and link the
      channel in "Video by …"; channel cards (`channels::video_card`) and
      playlist rows (`video_playlists::video_row`) open it from the
      thumbnail and title, with the hover play button playing at once;
      related videos likewise; the video menu has "Go to video"; a
      download's thumbnail opens the video and its channel name the
      channel. Tests: `media::tests::a_video_opens_its_page_and_links_its_channel`,
      `a_video_without_a_channel_still_has_its_page`,
      `search::…::a_video_result_shows_its_thumbnail_title_and_kind_and_plays`,
      `a_video_without_a_channel_links_only_to_its_page`,
      `downloads::tests::a_video_download_shows_its_title_channel_file_and_progress`,
      and the route tests' channel and playlist pages
      (`a_channel_page_is_laid_out_like_an_artists_and_loads_its_sections`,
      `a_video_playlist_page_is_laid_out_like_an_albums_a_page_at_a_time`).
- [x] Tests: route tests with `FakeVideoApi`, chapter seeking, autoplay on
      queue end
      PROOF: `FakeVideoApi::with_related` and its `video_page` (the video,
      its description's chapters, its channel's subscribers, related
      videos; `packages/media_api/src/test_utils.rs`); the route,
      chapter-seeking and autoplay tests above.

#### Phase 20 Verification Checklist

- [x] `cargo fmt`
- [x] `cargo clippy --all-targets -- -D warnings`
      PROOF: each touched package on its own (`moosicbox_app_native`,
      `moosicbox_app_native_ui`, `moosicbox_app_state`,
      `moosicbox_video_models`, `moosicbox_media_api`,
      `moosicbox_video_api_api`); the visual suite's app build has no
      warnings.
- [x] Touched packages' tests
      PROOF: `moosicbox_app_native_ui` (lib 303, `egui_layout`),
      `moosicbox_app_native` (every test target: lib 66, `video_pages` 14,
      `youtube_settings` 21), `moosicbox_app_state`,
      `moosicbox_video_models`, `moosicbox_media_api`,
      `moosicbox_video_api_api`, `moosicbox_library` `video_library` (the
      fake's users), each run on its own outside `nix develop`;
      `test_visual_suite.py` in `nix develop .#egui-visual-test`. The
      seeded visual suite: every `seeded-*` scenario and
      `settings-disconnected` match their baselines except the known
      `seeded-volume-drag` failure (Phase 11). Re-blessed for intended
      changes: `seeded-youtube-search` (the channel in "Video by …" is a
      link now), and `seeded-youtube-settings`, `seeded-youtube-browsers`,
      `seeded-youtube-phone-sign-in` and `settings-disconnected` (the
      autoplay switch under Settings → App moves what's below it).
      An unbaselined run of the video page (search "blender", open the
      first video): its header, wrapped actions, expanded description,
      chapters and related videos rendered, and clicking a chapter played
      from it with the chapter in the player bar. The stand-in's yt-dlp
      extracts no stream, so playback keeps retrying and that last capture
      can't settle; the assertion passed. Phase 23 adds the baselines.

### Phase 20 deviations

- **Autoplay queues the next related video ahead.** "When the queue ends"
  isn't detected at the end: an ended queue and a paused last item send
  the same update, and the app can't tell them apart. Instead, once the
  queue's last item is a video and starts playing (and the session doesn't
  repeat), the first related video not already queued is added after it,
  once per video. The player then moves on to it like any next item
  (prefetching it), and the queue shows what plays next; removing it ends
  the queue there. The setting is the app's own (like the App settings
  beside it), and each app acts only on its current session.
- **Chapter frames aren't shown.** Chapters keep the source's frame URLs,
  which clients never load (Phase 18); the track list is the chapters'
  numbers, titles, starts and lengths, which is all B2 asks for. Serving
  frames would need another `VideoArtworkKind`.
- **Chapters reach the player from the video's page.** Lists don't carry
  chapters, so the app remembers them from each video page it fetches (up
  to 256 videos) and fetches the page of a video that starts playing
  without them, once.
- **The stand-in YouTube answers the first "blender" video's watch page
  with the captured chapters page** (`fake_youtube.CHAPTERED_VIDEO`,
  `next_chapters`), so the seeded harness shows a page with chapters; its
  player metadata stays the other capture's (2:30 long), so the last
  chapter shows no length there, and the description's moments past 2:30
  aren't links.
- **Android** (AGENTS.md): not run. At phone width the YouTube search still
  can't be reached (Phase 18's finding), so the video page isn't reachable
  there; the shared UI is covered by the UI and route tests and the seeded
  egui runs above.

### Phase 20 verification fixes

An adversarial pass over the phase found and fixed:

- **Description links went nowhere.** A watch page's description
  (`attributedDescription.content`) shortens long links
  ("https://www.blender.org/download/rele...") and replaces profile links
  with "/ blender", keeping the address in the run over it. The page linked
  the shortened text (`https://www.blender.org/download/rele`, a broken
  address) and showed "X: / blender" as plain text. The parser now puts
  each link run's address in its place (YouTube's `/redirect?q=` target,
  or the link itself made absolute), counting the runs' UTF-16 offsets.
  PROOF: `linked_text`/`link_target` (`packages/youtube/src/innertube/parse.rs`,
  tests `a_descriptions_links_show_where_they_go`,
  `a_link_run_goes_to_its_own_address_or_nowhere`,
  `runs_outside_or_over_each_other_leave_the_text_as_it_is`), the
  `next_chapters` snapshot (full addresses), and the live
  `live_watch_page_and_player_metadata` (no "..." in the chaptered video's
  description) against the real YouTube. Seen in the seeded app: the
  release notes and fund links show their whole addresses.
- **Autoplay's queueing wasn't tested past its parts.** `autoplay::follow`
  is now `related_to_queue` (which related video, if any) and the action
  that queues it; the route test
  `autoplay_queues_a_related_video_once_when_the_queue_is_ending_on_a_video`
  (`packages/app/native/tests/video_pages.rs`) checks it against the fake
  source: nothing (and no request) while off, nothing before the last item
  or while repeating, the first related video not queued, once per video,
  and nothing when every related video is queued or there are none.
- **Chapters could be fetched twice.** Two session updates arriving
  together could both find a video's chapters unknown before either marked
  them; checking and marking are one step now (`videos::claim_chapters`).
- Seen in the seeded app (an unbaselined run): search "blender", open the
  first video: its header and wrapped actions with **Download** in the
  first row, the description's Show more/Show less, the chapters track
  list, and the related videos with their channels and numbers. Clicking
  the "User Interface" chapter played the video from 0:11 (the app log's
  playback progress 11.0).
- Re-run after the fixes: `moosicbox_youtube` (all features, every test
  target), `moosicbox_app_native` (lib 66, `video_pages` 15,
  `youtube_settings` 21), `moosicbox_app_native_ui` 303,
  `moosicbox_app_state`, `moosicbox_video_models`, `moosicbox_media_api`,
  `moosicbox_video_api_api`; clippy `-D warnings` on `moosicbox_youtube`
  (all features) and `moosicbox_app_native`; `run-visual-suite
  'seeded-youtube-*' settings-disconnected seeded-queue seeded-now-playing
  seeded-search seeded-downloads seeded-playlists seeded-album`: all match.

## Phase 21: Channel Page ✅ **COMPLETE**

- [x] `VideoApi` channel extensions (B3) and the YouTube impl:
    * the tab list from the browse response
    * per-tab browse params, including Shorts, Live, and Podcasts
    * sort chips via continuation
    * channel search (browse with the search params and a query)
    * about (description, links, join date, total views, video count, banner)

      PROOF: generic models in `moosicbox_video_models::channel`
      (`packages/video/models/src/channel.rs`: `ChannelTab`, `ChannelSort`,
      `ChannelTabs`, `ChannelItem`, `ChannelShelf`, `ChannelLink`,
      `ChannelAbout`) with wire forms `ApiChannelItem`/`ApiChannelShelf`
      (`api.rs`), and `VideoArtworkKind::ChannelBanner` (served at
      `/files/channel-banners/{id}/{w}x{h}`, `ArtworkRef::channel_banner`,
      `channel_banner_artwork_endpoint` in `packages/files/src/api.rs`).
      `VideoApi` (`packages/video_api/src/lib.rs`) gains `channel_tabs`,
      `channel_tab_items` (sorted), `channel_sorts`, `channel_shelves`,
      `channel_search`, `channel_about`, `supports_channel_search` and
      `supports_channel_about`, with defaults (a Videos and a Playlists tab
      from `channel_videos`/`channel_playlists`, no sorts, home or search,
      an about of the channel's own description and counts) and
      `CachedVideoApi` delegation that remembers what tabs, shelves and
      searches list (tests `a_channel_has_a_videos_and_a_playlists_tab_and_nothing_more_by_default`,
      `the_default_tabs_are_the_channels_videos_and_playlists_and_its_about_its_own`,
      `a_cached_api_remembers_what_channel_tabs_shelves_and_searches_list`,
      `a_channels_banner_is_its_artwork_too` in `src/tests.rs`). YouTube:
      `parse::channel` now reads the tab list (`channel_tabs`, by each tab's
      URL segment or `params`; `ChannelTabParams` in
      `moosicbox_youtube_models::innertube`), a tab's sort chips
      (`sort_chips`, `YtSortChip`), the home page's shelves (`shelves`,
      `YtShelf`), the about's continuation token, and Shorts
      (`shorts_lockup`); `parse::sorted_continuation`,
      `parse::channel_search` and `parse::channel_about`
      (`packages/youtube/src/innertube/parse.rs`). The client
      (`innertube/mod.rs`) keeps the home page and each tab's chips in the
      cursor cache (`CursorCache::keep`/`value`, `paging.rs`), so a
      channel's page asks for each once: `channel_home`,
      `channel_sorts`, `channel_sorted_paged` (a sort is its chip's
      continuation, each sort a list of its own), `channel_search_paged`,
      `channel_about`. `YoutubeVideoApi` implements the trait methods
      (`provider/mod.rs`; a sort the tab has no chip for is unsupported).
      Tests: `innertube_parse.rs` (`a_channel_lists_the_tabs_it_has_and_its_abouts_token`,
      `the_home_page_is_shelves_of_what_the_channel_features`,
      `the_shorts_live_and_podcasts_tabs_parse`,
      `a_tabs_sort_chips_reload_it_sorted`,
      `a_channel_search_finds_its_videos`,
      `a_channels_about_says_when_it_joined_its_links_and_numbers`, and
      snapshots), `innertube_client.rs`
      (`a_channels_home_page_is_asked_for_once_for_its_tabs_shelves_and_about`,
      `a_tab_sorted_by_its_chip_is_a_list_of_its_own`,
      `a_tab_without_a_sort_chip_cant_be_sorted`,
      `the_shorts_live_and_podcasts_tabs_page_like_the_others`,
      `a_channel_search_pages_through_what_it_finds`), `video_api.rs`
      (`a_channels_page_is_its_tabs_sorts_shelves_search_and_about`,
      `a_sort_a_tab_doesnt_offer_and_other_ids_have_nothing`),
      `paging::tests::kept_values_expire_and_are_apart_by_key_and_type_from_lists`.
      Live: `innertube_live::live_channel_tabs_sorts_search_and_about`
      passed against the real YouTube (Popular past its first page is in
      descending views; 40 search results; the about's join date, views
      and links).
- [x] Generic `/video-api/channel/*` endpoints for the above
      PROOF: `GET /video-api/channel/tabs`, `/channel/tab` (`tab`, `sort`,
      paged), `/channel/sorts`, `/channel/shelves`, `/channel/search`
      (`query`, paged; blank is a 400) and `/channel/about`
      (`packages/video_api/api/src/lib.rs`, documented in its README).
      Tests: `a_channels_page_is_its_tabs_sorts_shelves_search_and_about`,
      `channel_page_requests_that_cant_be_answered_say_why`
      (`packages/video_api/api/tests/api.rs`), over
      `FakeVideoApi::with_channel_pages` (`packages/media_api/src/test_utils.rs`).
- [x] UI per B3: header, tab routes, sort control, search box, Home shelves,
      About, infinite scroll, back navigation that returns to where the user
      came from
      PROOF: `moosicbox_app_native_ui::channels`
      (`packages/app/native/ui/src/channels.rs`): the header (the banner
      through the server, `media::channel_banner_img`; the round avatar;
      name; "@handle · N subscribers · N videos"; Play, Shuffle, Add to
      Library, and the channel's search form), the tab bar (the source's
      tabs, then About; each a route `/channels?channelId=&source=&tab=`,
      the open one highlighted), sort chips (`sort=` routes, the first the
      tab's own order), and the open section loading itself:
      `/channels/tab` (cards of videos, playlists and channels, a page at a
      time as the "Auto-load more" button is revealed), `/channels/home`
      (shelves), `/channels/about`, `/channels/search` (results swap into
      the section, and the tab bar is re-rendered with no tab highlighted;
      `/channels?...&q=` opens a search as a page). Routes in
      `packages/app/native/src/videos.rs` (`channel_route`,
      `channel_tab_route`, `channel_home_route`, `channel_about_route`,
      `channel_search_route`; registered in `src/lib.rs`). Back navigation:
      `navigation.rs` records every titled page the app shows (in
      `routes::answer`); a channel page's back link returns to the page it
      was first opened from, past its own tabs and sorts. Tests:
      `channels::tests` (15: sections and their routes, header, Play/Shuffle
      per tab and sort, tab bar and search, loaders, sort chips, cards,
      paging, empty states, search results, shelves, about),
      `navigation::tests`, route tests
      `a_plain_sources_channel_has_its_videos_and_playlists_tabs_a_page_at_a_time`,
      `a_channels_page_has_its_banner_tabs_about_and_search_and_opens_on_home`,
      `a_tab_and_its_sort_are_a_route_whose_pages_load_as_they_scroll`,
      `a_channel_search_shows_what_it_found_and_marks_itself_in_the_tabs`,
      `a_channels_back_link_returns_to_where_it_was_opened_from`,
      `a_channel_the_source_doesnt_know_has_nothing_on_its_tabs`
      (`packages/app/native/tests/video_pages.rs`). Seen in the seeded egui
      app (an unbaselined run at 1280x900 and 1000x900, then removed):
      Home's shelves, the Videos tab with Latest/Popular/Oldest (Popular
      starting at "Big Buck Bunny 60fps 4K"), Shorts, About (description,
      links, numbers), and a search for "geometry" with its results; the
      back link stayed "Home" across tabs.
- [x] Play/Shuffle on the current tab and sort, with lazy queue extension
      PROOF: `Action::PlayChannel` carries `tab` and `sort`
      (`packages/app/native/ui/src/lib.rs`); the header's buttons act on the
      open tab as it's sorted (a tab of playlists, the about and a search
      play the Videos tab). `actions.rs` plays the tab's first 50 videos
      (`videos::fetch_channel_tab_videos`) and follows the session
      (`channel_queue::start`); on every session update,
      `channel_queue::follow` (`packages/app/native/src/channel_queue.rs`,
      run from `events::follow_current_item` before autoplay) adds the
      tab's next page once 5 or fewer videos are left, shuffled when the
      channel was, once per page, until the tab ends or the queue no longer
      ends with the last video it added. Tests: `channel_queue::tests` (4),
      route test `a_played_channel_tab_keeps_loading_as_its_queue_nears_its_end`,
      `play_and_shuffle_act_on_the_open_tab_as_its_sorted`. Seen in the
      seeded app: Play on Videos sorted Popular played "Big Buck Bunny 60fps
      4K - Official Blender Foundation Short Film" first.
- [x] Capture fixtures for every tab, sort, search, and about. Parser tests,
      route tests, and UI tests.
      PROOF: `./capture.sh channel` (`packages/youtube/tests/fixtures/capture.sh`,
      the WEB setup shared with `innertube`) captured, scrubbed, on
      2026-12-08: `browse_channel_shorts`, `_live`, `_podcasts`,
      `_videos_popular` (+ `_continuation`), `_videos_oldest`, `_search`
      (+ `_continuation`), `_about`, and `_home_few_tabs` (Tom Scott: no
      Shorts, Live, or Podcasts tab), each documented in the fixtures
      README. Parser, client, provider, endpoint, route and UI tests above;
      the stand-in YouTube (`fake_youtube.py`) answers them too (tests in
      `test_visual_suite.py`).

#### Phase 21 Verification Checklist

- [x] `cargo fmt`
- [x] `cargo clippy --all-targets -- -D warnings`
      PROOF: each touched package on its own: `moosicbox_youtube` and
      `moosicbox_youtube_models` (all features, in `nix develop`),
      `moosicbox_video_models`, `moosicbox_video_api`,
      `moosicbox_video_api_api`, `moosicbox_media_models`,
      `moosicbox_media_api` (all features), `moosicbox_files`,
      `moosicbox_app_native`, `moosicbox_app_native_ui`.
- [x] Touched packages' tests
      PROOF: each on its own: `moosicbox_youtube` + `moosicbox_youtube_models`
      (all features, every target), `moosicbox_video_models` 31,
      `moosicbox_video_api` 26, `moosicbox_video_api_api` 16,
      `moosicbox_media_models` 39, `moosicbox_media_api` 26,
      `moosicbox_files` video artwork 11, `moosicbox_app_native_ui` 315,
      `moosicbox_app_native` (lib 72, `video_pages` 20, `youtube_settings`
      21), `moosicbox_library` `video_library` 20; `test_visual_suite.py`
      (21) in `nix develop .#egui-visual-test`. Seeded visual suite:
      `seeded-youtube-*`, `settings-disconnected`, `seeded-search`,
      `seeded-queue`, `seeded-now-playing`, `seeded-downloads`,
      `seeded-playlists`, `seeded-album` all match; `seeded-youtube-channel`
      re-blessed for the new page (it now asserts the tabs, the search box
      and the home shelves).

### Phase 21 deviations

- **Two more trait methods.** B3 names `channel_tabs`, `channel_tab_items`,
  `channel_search` and `channel_about`; the sorts a tab offers
  (`channel_sorts`) and the home page's shelves (`channel_shelves`) need
  their own, since a sort is per tab and a home page isn't a list.
  `ChannelTab` is the generic one (`moosicbox_video_models`); YouTube's
  `params` for it are `ChannelTabParams`.
- **About isn't a `ChannelTab`.** YouTube has no About tab any more (its
  `params` answer with the home page); the about is the continuation of
  the header's description panel. It's a section of the page
  (`tab=ABOUT`), offered when `ChannelTabs::about`.
- **The search box is in the header, beside the actions.** In the tab bar
  it overflowed a narrow page (egui doesn't wrap it there); the header's
  action row wraps. Its results replace the open section, and the tab bar
  is answered again with no tab highlighted.
- **Home shelves wrap as grids** rather than scrolling sideways: a
  sideways-scrolling row widened the whole page in egui.
- **Back navigation is the app's own record of pages.** Neither renderer
  tells a route where it was opened from, so the app records each titled
  page it answers (`navigation.rs`); only the channel page uses it so far
  (the video and playlist pages still link home).
- **Shuffle shuffles each page as it's loaded**, not the whole tab, which
  is loaded lazily. The header has Play and Shuffle (B3), not Play next or
  Add to queue (still in search results and menus).
- **Shorts show as 16:9 cards**, the thumbnails the server serves by a
  video's id.
- **A channel a shelf features is cached as its avatar only**, not as the
  channel: a shelf's channel lacks the banner and description, and caching
  it made that channel's own page lose them.
- **The stand-in YouTube answers every channel under the id asked for**
  (the captured Blender channel's id swapped), so a channel's tabs link to
  its own pages and its back link works in the seeded app.
- **Fixtures:** Blender's Shorts tab is one page, so there is no Shorts
  continuation; the channel search fixture keeps its 30 results (each in
  its own `itemSectionRenderer`, which `scrub.py --keep` doesn't cut).
- **"Download all in this tab"** (B5) is Phase 22's.
- **Android** (AGENTS.md): not run. At phone width the YouTube search still
  can't be reached (Phase 18's finding), so a YouTube channel page isn't
  reachable there; the shared UI is covered by the UI and route tests and
  the seeded egui runs above.

### Phase 21 verification fixes

An adversarial pass over the phase (every touched package's fmt, clippy and
tests, the live channel tests against the real YouTube, and a seeded egui run
through Home, Videos, Popular, About, a search and Shorts at 1280x900) found
and fixed:

- **Back links between channels looped.** Opening a channel B that channel
  A's home features, then going back to A, made A's back link return to B
  (and B's to A). `navigation.rs` now knows the key of the page shown last,
  and a page returned to from a page it opened keeps where it was opened
  from (`back_from_a_page_it_opened_a_page_still_returns_where_it_was_opened_from`).
- **A blank channel search did nothing.** Submitting the empty search form
  failed the route (the server answers a blank query with a 400), so the
  section stayed as it was with no word why. The route now answers with
  "Type what to search this channel for." (`channels::channel_search_prompt`;
  route test `a_channel_search_shows_what_it_found_and_marks_itself_in_the_tabs`).
- `YoutubeVideoApi::channel_tabs` said the about was offered only when the
  header links to one; it always is (falling back to what the header says).

## Phase 22: Downloads You Can Find ✅ **COMPLETE**

- [x] Download actions on every surface (B5), with "Download all" confirming
      the count
      Every video row has a download control beside its play and queue
      buttons: search results (`ui/src/search.rs` `video_result`), channel
      tab, search and home cards (`channels.rs` `video_card`), video playlist
      rows (`video_playlists.rs` `video_actions`), and related videos and
      Library → Videos rows (`media.rs` `video_row`, which replaces
      `video_page::related_video`), all through
      `downloads::video_download_icon_for`. The video page's primary row has
      the Download button (`downloads::video_download_button`), and the menus
      keep theirs. A video playlist's "Download all" and a channel tab's
      "Download all in this tab" (`channels::download_tab_button`,
      `#channel-download-tab`, beside the sort chips on a tab of videos) open
      `/download/confirm` (`routes::confirm_download_route`), which shows
      "Counting the videos…" (`downloads::counting_dialog`), counts them
      (`videos::DownloadAll::video_ids`) and asks "Download all 42 videos of
      “The Playlist”?" (`downloads::confirm_download_all`); confirmed,
      `POST /download` (`routes::download`, now also `channelId`/`tab`/`sort`)
      downloads the counted videos (`DownloadAll::take_video_ids`) in batches
      of 50.
- [x] Toast plus per-item download state from WS events (queued,
      downloading %, done, failed + retry)
      `POST /download` answers with a toast ("Downloading “X” · View
      downloads", `downloads::downloading_toast`, `lib.rs` `toast_with_link`),
      closes the confirming dialog, and shows the videos queued. The server
      announces every queued task as pending with what it downloads
      (`DownloadQueue::add_tasks_to_queue`; `ApiProgressEvent::State { item,
      error }`) and answers `POST /downloader/download` with the tasks it
      queued. The app keeps where each video's download is
      (`app/native/src/downloads.rs` `DownloadTracker`: `load` from the
      server's tasks and its downloaded videos, `queued`, `apply` per event),
      loaded once per server and profile (`video_downloads`), and redraws a
      video's controls by their ids as its download moves
      (`handle_ws_message` → `video_download_controls`): queued, a percent,
      downloaded (a check that opens the downloaded videos), or failed with
      its reason and a retry (`/downloads/retry`, which now runs on the queue
      clients hear from).
- [x] Downloads page reachable from the nav. Fix progress and bytes for
      finished tasks. Readable errors.
      The sidebar's "Downloads" (`lib.rs` `sidebar_navigation`, now with
      "Videos" under My Collection); the page links "Downloaded videos →"
      and the video controls link to it while queued or downloading. A
      finished task is 100% at the size of the file it saved
      (`ApiDownloadTask::from`, `ApiDownloadTask::measured`, the
      `download-tasks` endpoint measuring finished files,
      `DownloadQueue::record_saved_size`), shown as "Downloaded · 3.0 MiB"
      (`downloads.rs` `task_status`). A failed task keeps a reason in words a
      person can act on (`ProcessDownloadQueueError::describe`, column
      `download_tasks.error`, migration
      `2026-12-08-120000_add_download_task_errors`), shown in red on the
      page and beside the video page's "Retry download".
- [x] Library → Videos "Downloaded" filter. Downloaded videos play from the
      local file.
      `/library-videos` (`video_library::library_videos_page_content`, tabs
      All and Downloaded, `?downloaded=true`, paged as it scrolls;
      `videos::library_videos_route`/`library_videos_page_route`) from
      `GET /video-api/videos?apiSource=Library[&downloaded=true]`
      (`VideoApi::downloaded_videos`, `supports_downloads`; the library's
      `db::video::get_first_downloaded_videos`/`count_downloaded_videos`). A
      source's video that was downloaded plays from its file wherever it's
      played from: `MediaApis::resolve_source` resolves its
      `MediaApis::downloaded_copy` (`VideoApi::downloaded_video(source, id)`,
      the library's video with that source id and a file that's there)
      first. A finished download forgets the video's cached streams
      (`files::track::forget_media_sources`), and downloading a video already
      downloaded is done at once with its file
      (`downloader/src/video.rs` `downloaded_file`, `already_downloaded`).
- [x] Tests: the state machine from events, the finished-task stats fix, local
      playback of a downloaded video
      State machine: `app/native/src/downloads.rs`
      `a_download_is_queued_then_downloading_then_downloaded`,
      `a_failed_download_says_why_until_it_is_retried_or_cancelled`,
      `unknown_tasks_say_it_is_out_of_date`,
      `loading_shows_each_videos_task_and_the_downloaded_videos`,
      `queued_tasks_show_unless_their_events_came_first`. Finished-task
      stats: `downloader` `api::models::tests::a_finished_task_is_done_at_the_size_it_saved`,
      `a_running_task_is_as_far_as_its_file`,
      `api::tests::finished_tasks_are_listed_done_at_the_size_of_their_file`,
      `queue::tests::a_finished_task_is_the_size_of_the_file_it_saved`.
      Errors: `queue::tests::a_failed_task_says_why_until_it_is_queued_again`,
      `failures_are_described_in_words_a_person_can_act_on`,
      `api::models::tests::a_failed_task_and_its_state_event_say_why`,
      schema `test_download_task_errors_are_kept_and_dropped_with_their_column`.
      Local playback: `media_api` `a_downloaded_video_plays_from_its_file`,
      `downloader` `video::tests::a_downloaded_video_plays_its_file_and_isnt_fetched_again`
      (a real download through the library, then resolving the source's id),
      `library/tests/video_library.rs` `a_downloaded_video_plays_its_file`
      (now also `downloaded_video`/`downloaded_videos` and resolution by the
      source's id), `files` `forgetting_an_items_sources_forgets_every_quality`,
      `video_api_api` `downloaded_videos_are_listed_by_the_source_that_keeps_them`.
      UI: `ui/src/downloads.rs` (controls in each state, the confirm dialog,
      the toast's words, tasks' sizes and reasons), the video page, search,
      channel and playlist tests. Routes (`tests/video_pages.rs`):
      `a_download_says_so_and_shows_it_queued`,
      `downloading_a_whole_playlist_confirms_how_many`,
      `downloading_a_channels_tab_confirms_how_many`,
      `the_librarys_videos_list_the_downloaded_ones`. Others:
      `queue::tests::a_task_already_queued_is_not_queued_again`, the
      `/download` answer's tasks in
      `videos_are_queued_by_id_and_refused_from_where_they_cant_come`.

#### Phase 22 Verification Checklist

- [x] `cargo fmt`
      Workspace `cargo fmt` changes nothing.
- [x] `cargo clippy --all-targets -- -D warnings`
      Clean, per touched package: `moosicbox_downloader` (default,
      `--all-features`, `--no-default-features`), `moosicbox_media_api`,
      `moosicbox_library`, `moosicbox_video_api`, `moosicbox_video_api_api`,
      `moosicbox_files`, `moosicbox_schema` (`--all-features`),
      `moosicbox_app_native_ui` (default and `--all-features`),
      `moosicbox_app_native` (default and `bmux`).
- [x] Touched packages' tests
      `moosicbox_downloader --all-features` 157 lib + 1 doc,
      `moosicbox_media_api` 27, `moosicbox_video_api`,
      `moosicbox_video_api_api` (16 endpoint tests), `moosicbox_files`,
      `moosicbox_library` (`video_library` 20), `moosicbox_schema --features
      sqlite`, `moosicbox_youtube` (in `nix develop`, every test binary),
      `moosicbox_app_native_ui` 319 + `egui_layout` 4 (snapshots blessed:
      the sidebar's new "Videos" entry and the downloads page's new
      progress line), `moosicbox_app_native` 78 lib + `video_pages` 24 +
      `bmux_search`/`bmux_layout` with `bmux`.
- [x] Visual suite (not on this phase's list, but its baselines moved)
      Every app capture moved: the sidebar lists "Videos", and video rows
      carry their download control. A first run
      (`target/egui-visual/p22-check`) differed only there (diffs checked:
      the sidebar's 16 px, search rows' download icons, the playlist's
      "Download all" and its rows' icons, and the downloads page, whose
      "Downloaded videos →" first sat under the floating search button and
      moved to the tab row). Blessed inside the Nix shell; the rerun
      (`p22-verify`) passes all 50 scenarios. `seeded-volume-drag`'s drag
      assertion failed in three of seven runs (it passed in the others,
      including the bless and the final run, and on Wayland): a flake in a
      part (the player's volume slider) this phase doesn't touch.

### Phase 22 deviations

- **Where a video's download is lives in the app.** Rows are rendered by
  routes the server doesn't see, so the app keeps a `DownloadTracker`
  keyed by the source's video a download downloads (`video_download_target`:
  a source's video, or a library video's origin; a library video that is a
  file is downloaded), loaded from `/downloader/download-tasks` and the
  library's downloaded videos once per server and profile, then kept by
  download events. An event of a task it can't place (from a server too old
  to send `item`) makes it load again next time.
- **"Download all in this tab" counts at most 500 videos**
  (`MAX_DOWNLOAD_ALL_CHANNEL_VIDEOS`) and then asks to download "the first
  500"; walking a big channel's whole tab would keep the dialog waiting.
  Playlists keep the existing 2000 cap. The counted ids are kept ten minutes
  for the confirmed download, so a tab isn't walked twice.
- **Library → Videos is new.** The app had no list of the library's videos;
  the Downloaded filter needed one (`/library-videos`, in the sidebar).
- **The Downloads nav entry already existed** in the sidebar; what was
  missing was getting there from a download, so the toast, the queued and
  downloading controls, and the downloads page's "Downloaded videos →" link
  connect them.
- **Downloading a downloaded video again is done at once**, linking its
  existing file, rather than fetching it again (resolution now prefers the
  file, which the downloader mustn't read as its source).
- **Pre-existing bugs fixed on the way:** a retry ran on a fresh queue with
  no listeners, so clients never heard of it; the app read a progress
  event's chunk size as the bytes downloaded; and the progress line printed
  "MiB MiB" and "KiB KiB/s".
- `ApiProgressEvent::State`'s `item` is boxed (`clippy::large_enum_variant`).
- **Android** (AGENTS.md): built and installed on the headless
  emulator (`android.sh start/install/launch`). The sidebar lists "Videos";
  Library → Videos opens with its All and Downloaded tabs, each saying how
  to get videos there ("No downloaded videos yet. Download one with the
  download button on its row or its page."), and Downloads opens with its
  tabs. At phone width the tab row's "Downloaded videos →" link is past the
  right edge (the page is wider than the screen, as Phase 18 found of other
  pages), and YouTube search still can't be reached there, so the video
  rows' controls were checked on the desktop renderer and in tests.

### Phase 22 verification fixes

An adversarial pass (every touched package's fmt, clippy and tests; a real
server against the real YouTube: a download, its size and file, playing it
from the file and from YouTube once the file is gone, downloading it again,
a failure into an unwritable folder with its reason, and a retry; and the
egui app against that server: rows' checks, a download from YouTube search
going Downloading then Downloaded live with its toast, Downloads and
Library → Videos) found and fixed:

- **A download queued again was answered with its old state.**
  `POST /downloader/download` of a finished (or failed) task answered it
  `FINISHED`, and the queue kept that stale copy while its listeners heard
  it pending. `DownloadQueue::add_tasks_to_queue` now queues each task
  pending with no error and returns the ones it queued, which the endpoint
  answers with (`queue::tests::a_failed_task_says_why_until_it_is_queued_again`).
- **Download events missed while disconnected stayed missed.** The app's
  record of videos' downloads is now loaded again whenever the connection
  is ready again (`events::connection_status_updated`), so that limitation
  of the deviation above is gone.
- **A row's "Queued" and percent didn't open the downloads** (the video
  page's did): they link to Downloads now (`downloads::row_download_link`).
- A download whose counted videos had expired counted them again and kept
  that count around; it's now used once.

Not fixed (not this phase's): a row's control is wider while it says
"Downloading" than as an icon, so the row's play and queue buttons shift
while it downloads; and live YouTube search rows can carry a byline as the
channel name (e.g. "TopX English • 6.5B views • 5 seconds ago …").

## Phase 23: Visual and End-to-End Coverage 🟡 **IMPLEMENTED** (the manual run on the user's machine waits for the user)

- [x] Seeded scenarios and baselines:
    * the video page (with chapters, description expanded, related)
    * each channel tab, sorting, channel search, About
    * download states (row badge, toast, downloads page)
    * artwork everywhere

  Commit the PNGs inside the Nix shell.
      PROOF: `packages/hyperchad/renderer/egui/scripts/scenarios/`
      `seeded-youtube-video-page.json` (captures `video-page`,
      `description-expanded`, `chapters`, `related`),
      `seeded-youtube-chapter-play.json` (a chapter clicked plays the video
      from it: `player-chapter`, `queue`, `now-playing`, each with the
      video's artwork and "User Interface"),
      `seeded-youtube-channel-videos.json` (`videos`, `popular`, `oldest`,
      with "Download all in this tab"), `seeded-youtube-channel-tabs.json`
      (`shorts`, `live`, `podcasts`, `playlists`),
      `seeded-youtube-channel-search-about.json` (`search` for "geometry",
      `about`), `seeded-youtube-download.json` (`rows` with each row's
      download button, `failed`: a video that's gone failing at once with
      Retry and the toast still saying it started, `downloaded`: a video
      downloading to its check mark with its toast, `downloads`: both on
      the Downloads page with the readable reason),
      `seeded-youtube-downloaded.json` (`video-page-downloaded`: the page's
      button turned Downloaded, `library-downloaded`: Library → Videos →
      Downloaded), `seeded-youtube-download-all.json` (`confirm`: the
      counted confirmation, Cancel closes it). Artwork: every capture's
      images come from the server's `/files/...` (the suite's
      `direct_image_sources` check fails a scenario otherwise), and the
      captures show it on search rows, cards, the video page and its related
      videos, the channel header and tabs, the player bar, the queue, now
      playing, Downloads and Library → Videos. Baselines under
      `baselines/seeded-youtube-*/`, committed inside the Nix shell (LFS).
      The stand-in YouTube now plays and downloads: the stand-in yt-dlp
      extracts every video as one Opus-in-WebM stream it serves with byte
      ranges (`fake_youtube.STREAM`, `media/video_stream.webm`, 2:30 like
      the captured player), except `UNAVAILABLE_VIDEO` ("Sprite Fright"),
      which fails as YouTube's "This video is unavailable"; each video's
      player is the captured one under its own id and listed title
      (`as_video`, `video_titles`). Contract tests in `test_visual_suite.py`
      (`test_the_fake_yt_dlp_extracts_the_fakes_stream_but_one_gone_video`,
      `test_the_stream_is_two_and_a_half_minutes_of_opus_in_webm`,
      `test_byte_ranges`,
      `test_each_video_is_the_captured_player_under_its_own_id_and_title`,
      `test_the_fake_streams_byte_ranges_and_records_each_request`,
      `IgnoredRegions`).
- [x] Live smoke additions: video page fetch, channel tabs/sort/search, and a
      thumbnail through the proxy
      PROOF: `packages/youtube/tests/live_smoke.rs`:
      `live_a_videos_page_has_its_chapters_related_videos_and_metadata`
      (Phase 20's, the provider's `video_page`),
      `live_channel_tabs_sorts_search_and_about_as_the_channel_page_asks`
      (tabs, home shelves, the Videos sorts, Popular in two windows past the
      first continuation in view order with no repeats, Oldest before
      Latest, Shorts are shorts, a channel search, the about's join date,
      views and links), `live_artwork_comes_through_the_server` (a video's
      thumbnail from `/files/videos/{id}/320x180`, WebP covering the box and
      cached on disk under a temporary config root; a channel's avatar from
      `/files/channels/{id}/88x88`; a 404 for a video that doesn't exist).
      All six `live_smoke` tests pass against the real YouTube (2026-12-08,
      14.5 s, in `nix develop`).
- [x] Live run of the real app against real YouTube: search → open a video →
      play → chapter seek → download → find it in the library, with
      screenshots recorded here
      PROOF: the debug `moosicbox_server` (with the encoders, as `cargo
      server` builds it) on a fresh HOME against the real YouTube and the
      nix yt-dlp, and the native app (egui, llvmpipe) driven by the visual
      harness's launcher at 1280x900, twice (the second after the download
      finished), 2026-12-08:
      `spec/youtube/screenshots/phase-23-live-search.png` (search "Blender
      4.0 New Features Official Overview", real thumbnails through the
      server), `phase-23-live-video-page.png` (its page: thumbnail, numbers,
      the Blender avatar, the actions with Download, the description),
      `phase-23-live-chapter-seek.png` (played, then the "Geometry Nodes"
      chapter clicked: the player bar at 3:18 / 11:34 · Geometry Nodes,
      paused), `phase-23-live-downloaded.png` (Download clicked: the toast
      "Downloading “Blender 4.0 New Features Official Overview” · View
      downloads" and the button turned Downloaded; the task finished at
      11 466 664 bytes), `phase-23-live-library-downloaded.png` (Library →
      Videos → Downloaded lists it with its check),
      `phase-23-live-playing-downloaded.png` (its library page, played from
      the file: 0:02 / 11:34 · Intro; the server then served it as Ogg Opus
      of the file's 11 466 664 bytes) and `phase-23-live-downloads.png`
      (Downloads → History: finished, 10.9 MiB).

#### Phase 23 Verification Checklist

- [x] `cargo fmt`
      `cargo fmt --all` changes nothing; `black --check` passes on the
      harness scripts.
- [x] `cargo clippy --all-targets -- -D warnings`
      Clean, per touched package: `moosicbox_app_native_ui` (default and
      `--all-features`), `moosicbox_app_native`, `moosicbox_app_ws`,
      `moosicbox_opus`, `hyperchad_transformer`, `moosicbox_youtube`
      (`--all-features`, in `nix develop`). Tests: `moosicbox_app_native`
      125 (lib 79, `video_pages` 25, `youtube_settings` 21),
      `moosicbox_app_native_ui` 325 (lib 321, `egui_layout` 4; the
      play queue and downloads snapshots re-blessed for the player bar and
      the task card), `moosicbox_app_ws` 24 (lib 22, doc 2),
      `moosicbox_opus` 112,
      `hyperchad_transformer` 538 + 9, `hyperchad_renderer_egui` 295,
      `moosicbox_youtube --all-features` (in `nix develop`, every test
      binary), `test_visual_suite.py` 29.
- [x] Visual suite passes
      `run-visual-suite` (`target/egui-visual/p23-final`): 56 scenarios
      pass; `seeded-volume-drag`'s drag assertion failed there (the
      Phase 22 flake in the volume slider, which this phase doesn't touch;
      it passed when re-blessed and in `p23-volw` together with
      `wayland-seeded-volume-drag`). Re-blessed for intended changes (the
      player bar keeps what's playing to 320 px, moving the transport 12 px
      while something plays): `seeded-album-menu`, `seeded-drag-seek`,
      `seeded-ime-search`, `seeded-now-playing-scroll`, `seeded-play-album`,
      `seeded-play-from-grid`, `seeded-queue-reorder`, `seeded-shortcuts`,
      `seeded-track-menu`, `seeded-volume-drag` (diffs reviewed: only the
      player bar's controls moved). Verification re-run (after the fixes
      below): all 15 `seeded-youtube-*` pass (`verify-p23`), and with the
      fixes `seeded-downloads`, `seeded-youtube-downloaded`,
      `seeded-youtube-video-page` and the ten player-bar scenarios pass
      (`verify-p23-b`, `verify-p23-c`; `seeded-volume-drag` again failed its
      drag assertion once and passed alone in `verify-p23-vol`);
      `seeded-youtube-chapter-play` (`player-chapter`, `queue`: the title
      cut with "…") and `seeded-youtube-download` (`downloads`: each path
      on one line inside its card) re-blessed after review. Live smoke
      re-run: 6 of 6 pass against the real YouTube.
- [ ] Manual (user): the same flow on their machine
      Not done by the agent: it needs the user's machine and account.

### Phase 23 deviations and fixes

Coverage of the real flow found these, fixed here:

- **A download's toast never showed in the egui app when the download
  started (or failed) at once.** The row's and the page's Download buttons
  were requests of their own (`hx-post`); the download's first event
  redraws its controls, that button among them, and the egui renderer drops
  (and cancels) a request whose source was replaced, so the answer (the
  toast and the queued state) was lost. With the stand-in's quick
  extraction every download lost its toast. The buttons now run
  `Action::Download { query }` (`ui/src/lib.rs`;
  `downloads::video_download_action`), which the app handles off any
  element (`routes::download_query`), showing the same toast. Test:
  `a_download_buttons_action_downloads_and_shows_it_queued`
  (`tests/video_pages.rs`). The confirm dialog's "Download N" and the
  menus keep their requests (nothing redraws them).
- **Download events arrived out of order.** The app's WebSocket client
  forwarded each frame from a task of its own, so "started" could arrive
  after "failed" (seen: PENDING, ERROR, STARTED), leaving a failed video
  saying "Downloading" for good. Frames are forwarded in order now
  (`packages/app/tauri/ws/src/lib.rs`, test
  `test_messages_arrive_in_the_order_they_were_sent`, which fails three
  runs in three without the fix); the app notes download events as they
  arrive (`downloads::track_ws_message`, a before-listener, since handling
  itself runs on a task per message) and redraws controls from the tracker
  as it is then, one redraw at a time (`downloads::redraw_controls`,
  `DownloadTracker::state_of`, test
  `what_is_redrawn_is_where_the_download_is_now`).
- **Playing from a chapter hung on "Loading…".** Playing from a position
  is the server transcoding from there (Ogg Opus for a YouTube stream),
  sent as it encodes with no length. The Ogg Opus reader read any seekable
  stream to its end for its duration before playing, so it waited for the
  whole transcode, and asked for it again from the start. It now scans
  only a stream whose length is known (`packages/opus/src/format.rs`; test
  `a_stream_of_unknown_length_plays_without_being_read_to_its_end_first`).
  The seeded server is now built with the encoders (`visual_suite.py`
  `TARGETS["server"]`), as `cargo server` builds it; without them a time
  seek of an Opus source picked an encoder the build doesn't have.
- **A long title pushed the player bar's queue and sessions buttons out of
  the window.** What's playing is 320 px wide and clips what's longer
  (`ui/src/lib.rs` `PLAYING_WIDTH`, test
  `whats_playing_keeps_its_room_and_no_more`). The layout calculator
  counted a clipped box's content toward its parent's minimum width anyway;
  a fixed-width box that clips (overflow hidden, auto or scroll) now
  contributes only its width (`hyperchad_transformer` `calc.rs`
  `minimum`; test `a_clipping_fixed_width_box_contributes_only_its_width`).
- **Downloads cards:** the Retry/Cancel button sat against the line
  ("APIRetry"); it's spaced beside it now, and the file path has an id
  (`downloads::download_file_id`).
- **The harness's comparison can leave out machine-specific elements**
  (`"ignore": [{"id", "reason"}]`, `visual_suite.ignored_rects`,
  `visual_compare.compare(..., ignore)`): a download's absolute server path
  differs on every machine and run. Only `seeded-youtube-download` uses it,
  for its two tasks' paths.
- **The stand-in's chaptered video keeps two titles**: its watch page is
  the chaptered capture ("Blender 4.0 New Features Official Overview")
  while search lists it as "Spring", so its toast and page say the former
  and Library → Videos the latter.

Found and fixed in the phase's verification:

- **A server closing the WebSocket took the app's connection down for
  good.** Handling messages where they're read (for their order) moved the
  close frame's `unimplemented!()` into the connection's own task, so a
  server that closed cleanly (a restart) panicked it and the app never
  reconnected. A close frame (and a raw frame) is now handed on as nothing;
  the stream ends and the client connects again
  (`packages/app/tauri/ws/src/lib.rs` `message_handler`; tests
  `test_message_handler_close_returns_ok_without_sending`,
  `test_a_server_closing_the_connection_is_reconnected_to`, which panics
  without the fix).
- **The player bar's long title is cut with an ellipsis**: its title and
  subtitle are each one line that ends in "…" when cut, and the text
  column clips (`overflow-x=hidden`) so it takes the room beside the
  artwork and no more; without that its minimum width was the whole title,
  as in CSS, so nothing was cut with an ellipsis and the artwork's box was
  squeezed (`ui/src/lib.rs` `one_line`, `media::inline_link`; tests
  `whats_playing_keeps_its_room_and_no_more`,
  `an_inline_link_is_its_text_in_the_line_linked_when_it_can_be`). The
  "Playing from: …" line stays a row clipped by the item: a block of text
  and a link only gets line boxes while it doesn't clip
  (`inline_formatting::block_of_inline_content`), so it can't ellipsize
  without that changing.
- **The Downloads card's path stays on the card**: one line, cut with "…"
  at the card's edge, its column taking the card's room and no more
  (`ui/src/downloads.rs` `download_task`; the `egui_layout` downloads
  snapshot's fixture is now a long server path). Wrapping it instead would
  make the card's height depend on where the server keeps its files, which
  differs per machine and run.
- `DownloadTracker::state_of`'s doc had slid onto `track` and it carried a
  redundant `#[must_use]` on an `Option`.

A library video's page showed a placeholder avatar for its channel (the
library copy's channel reference keeps no thumbnail); fixed in the
completeness audit below.
Android (AGENTS.md):
built and installed on the headless emulator (`android.sh
start/install/launch`); the home page and the idle player bar render as
before. Something playing (the 320 px item) wasn't reachable there: the
emulator's bundled server has no library, and YouTube search still can't be
reached at phone width (Phase 18).

## Future Work (out of scope)

- Native Rust `StreamExtractor` (InnerTube `player` + rquickjs decipher + PO token)
- YouTube Music mode (`MusicApi`, `WEB_REMIX`) as source `YoutubeMusic`
- Video playback and rendering (separate spec), full-video downloads
- Live streams and premieres, SponsorBlock, chapters, captions as lyrics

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

Found and fixed in the audit:

- `ProcessYtDlpRunner` now tries a program that is "Text file busy"
  again (up to 10 times, 20 ms apart): a managed yt-dlp just written can be
  held open for writing by a process forked elsewhere in the server for a
  moment. It made `the_real_runner_kills_runs_that_time_out` fail about one
  run in three (`packages/youtube/src/extract/ytdlp/runner.rs`
  `ProcessYtDlpRunner::spawn`; test
  `the_real_runner_waits_out_a_program_still_open_for_writing`).

## Seamless Sign-In Audit (2026-12-07)

Phases 13–17 were checked end to end against S1–S5 after rebasing onto
`origin/master` (no merge commits). Every checked box has its proof in the
code; the only unchecked boxes are the manual sign-ins that need a real
Google account (Phases 11, 14, and 17).

Run live, a debug `moosicbox_server` (sqlite, a scratch `HOME`, yt-dlp
2026.11.23 from `nix develop`):

- S1: `POST /youtube/auth/device` from an anonymous profile answered
  `deviceSignIn: WAITING` with `https://www.google.com/device?user_code=…`
  and the code; `GET /youtube/auth` kept answering it while the server
  polled Google; starting again replaced the code; 15 minutes later
  (`OAUTH_SIGN_IN_TIMEOUT`) `deviceSignIn` was gone and the profile still
  anonymous, with nothing logged but the start.
- S2: `GET /youtube/auth/detected-browsers` from `127.0.0.1` listed two
  made-up Firefox profiles through the real yt-dlp (one with a made-up
  session: `SIGNED_OUT`/`REJECTED` by YouTube's account menu; one without:
  `NO_SESSION`), and both browser routes answered `403` from the LAN address.
- S4: `POST /youtube/auth/cookies` with a signed-out jar answered `400`
  ("no unexpired SAPISID cookie"); with a made-up session it signed in and
  answered `NEEDS_RECONNECT`/`SIGNED_OUT` at once, as did
  `GET /youtube/status`. Search
  (`/media-api/search?apiSource=Youtube`) and play (`/files/media`, a
  `206` of WebM) still worked with that dead jar, as the banner says.
- No cookie value appeared in the server's log or log files, the profile
  database (sealed), or a stray temporary file; no device code or token was
  logged.
- S5 and the UI states: `run-visual-suite 'seeded-youtube-*'
  seeded-settings settings-disconnected` (run `audit-final`): all 9 pass
  against the committed baselines (the optional explainer first, the phone
  sign-in's QR code and code, detected browsers, the signed-in account,
  the reconnect banner and notice, and the Advanced disclosure).

Found and fixed:

- Anonymous play failed for some videos (live: `dQw4w9WgXcQ`): googlevideo
  now refuses a fresh URL of some formats with `403` until yt-dlp's
  `available_at` (4 to 14 s after the extraction), so the first request and
  the re-extraction's retry were both refused and the video was reported as
  needing a newer extractor. Not caused by these phases (`origin/master`
  ignores `available_at` too), but it broke the "play works without an
  account" promise S5 makes. `ExtractedFormat::available_at` (models
  `extract.rs`, read by `extract/ytdlp/json.rs`), and the provider answers a
  stream once its URL works (`provider/stream.rs` `availability_wait`, at
  most 30 s; `provider/mod.rs` `selected_source`). Tests:
  `json.rs` `formats_say_when_their_urls_start_working`, `stream.rs`
  `a_format_waits_until_its_url_starts_working`, `tests/video_api.rs`
  `a_stream_is_answered_once_its_url_works`. Live afterwards: both videos
  that failed played (`206`), and `live_smoke` (3) passes.

Verification: `cargo fmt --all -- --check` and `cargo clippy --all-targets
-- -D warnings` (workspace, inside `nix develop`) pass; also
`moosicbox_youtube`/`_models` with `--no-default-features`, `db`, `ytdlp`,
and `--all-features`; Tauri `cargo check -p moosicbox_app` in
`nix develop .#tauri-hyperchad-vanilla-js`. Tests, each package on its own
with `LD_LIBRARY_PATH` unset: `moosicbox_youtube` 373 (18 ignored live),
`moosicbox_youtube_models` 66, `switchy_http` 35, `moosicbox_ws` 70,
`moosicbox_api_auth` 74, `moosicbox_schema` 46, `moosicbox_app_native_ui`
283, `moosicbox_app_native` 91, `moosicbox_server` 30,
`hyperchad_transformer` 546, `hyperchad_renderer_egui` 294. Live (ignored)
tests: `auth_live` 5 (all but the manual device flow), `detect_live` 2,
`ytdlp_live` 3, `live_smoke` 3.

Still manual (needs the user and a Google account):

- Phase 14 / 17 phone sign-in: `nix develop -c cargo test -p
  moosicbox_youtube --test auth_live -- --ignored --nocapture
  live_device_flow` and approve the printed code; or in the app, Settings →
  YouTube → "Sign in with your phone".
- Phase 17 detected browser: sign in to youtube.com in Firefox or Chromium
  on the server's computer, then Settings → YouTube → "Find signed-in
  browsers" → "Use … from …".
- Phase 11 cookies mode: with a signed-in session, liked videos,
  subscriptions, and playlists sync.

## Browsing Completeness Audit (2026-12-08)

Phases 18–23 were walked end to end as the user uses them: a debug
`moosicbox_server` (sqlite, a scratch `HOME`, the seeded library, the real
YouTube, yt-dlp 2026.11.23 from `nix develop`) and the native app (egui,
llvmpipe, 1280x900) driven by the visual harness's launcher with
`--connection`, every capture looked at. Screenshots under
`spec/youtube/screenshots/phase-23-audit-*.png`.

- Search "Blender 4.0 New Features Official Overview": real thumbnails
  through `/files/videos/...`; the title opens `/videos` (thumbnail, views,
  date, length, likes, the Blender avatar and subscribers, Play, Play next,
  Add to queue, Download, Add to playlist, Add to Library, like)
  (`phase-23-audit-video-page.png`).
- Play: 0:0x / 11:34 · Intro; the "Geometry Nodes" chapter played from
  3:15; the description's "07:19" (after Show more) from 7:19 · Shading
  (`phase-23-audit-description-moment.png`); related videos with
  thumbnails, numbers and their own download buttons
  (`phase-23-audit-related.png`), one opened its own page.
- The channel name opened the channel: banner, avatar, handle, 1,260,000
  subscribers, 1,500 videos, Play, Shuffle, Add to Library, search, and the
  tabs Home, Videos, Shorts, Live, Podcasts, Playlists, About; Latest,
  Popular, Oldest; "Download all in this tab"; Popular scrolled through
  three pages (30, 60, 90 videos) with no repeats; a search for "geometry
  nodes"; About with the description and links
  (`phase-23-audit-channel-tabs.png`,
  `phase-23-audit-channel-playlists-about-search-scroll.png`).
- Downloads: a row's download button and the page's Download each showed
  the toast ("Downloading “…” · View downloads"), the row "Downloading"
  then a check, the page's button "Downloading" then "Downloaded"; Downloads
  → History lists each finished with its size (10.9, 12.8, 20.0, 42.2 MiB)
  (`phase-23-audit-downloads.png`); Library → Videos → Downloaded lists all
  four with their checks, and the library page played from the file (0:06 /
  11:34 · Intro) (`phase-23-audit-library-play.png`).
- Music and settings unchanged: Albums, an album, Artists, a library search,
  Settings with Qobuz, Tidal and YouTube (`phase-23-audit-music.png`);
  the seeded suite covers the rest.
- B1–B6 hold: every image the app showed came from the server's `/files/`
  (no `i.ytimg.com`/`yt3` URL in any state); titles open pages on search,
  rows, cards, related, the player bar, the queue and now playing; the
  channel's tabs and sorts are routes with infinite scroll; page N+1 of a
  channel continued from the cached cursor; downloads are visible
  everywhere; play sends the page's videos.

Found and fixed:

- **A collapsed description left a gap as tall as the whole description**
  under "Show more" (and the preview's height under "Show less"): the
  layout counted a hidden child's size toward its parent's
  (`hyperchad_transformer` `layout/calc.rs`: a hidden child is still sized,
  for when it shows, but adds nothing to its parent; test
  `a_hidden_child_takes_no_room_in_its_parent`).
- **A download's toast showed under the search overlay**, dimmed, its
  "View downloads" covered, when started from a search row: the toast slot
  now comes last in the page (`ui/src/lib.rs` `page`; the `egui_layout`
  snapshots moved `div#toast` after `div#search`).
- **A library video's page showed a placeholder for its channel's avatar**:
  the library keeps the channel's artwork, so a library video's channel
  asks the server for it (`ui/src/media.rs` `channel_ref_avatar_img`;
  test `a_videos_channel_shows_its_avatar_from_the_server_when_it_has_one`).
- **Android: every HTTPS request of the bundled server panicked**
  ("Expect rustls-platform-verifier to be initialized"), so the video page
  and the channel page never loaded there (nor would Tidal or Qobuz).
  Pre-existing (not these phases'), but it made YouTube unusable on
  Android. The app initializes the verifier with the JVM and its context
  at startup (`packages/app/tauri/src-tauri/src/lib.rs`
  `init_android_tls`; `jni` 0.22.4 and `ndk-context` 0.1.1 added to the
  workspace, Android-only), and the APK carries the verifier's Kotlin half
  at the version Cargo.lock pins
  (`gen/android/app/build.gradle.kts`, ProGuard keep rule). That library's
  network security config allowed cleartext only to revocation lists,
  which blocked the WebView's images from the bundled server
  (`ERR_CLEARTEXT_NOT_PERMITTED`); the app's own
  `res/xml/network_security_config.xml` keeps cleartext allowed, as its
  `usesCleartextTraffic` says.

Android (AGENTS.md): built, installed and launched on the headless
emulator (`android.sh start/install/launch`). The video page
(`/videos?videoId=LcQkk7NbOoY&source=Youtube`) showed the thumbnail, the
title, the numbers, the channel and its subscribers, Play, Play next, Add
to queue, Download, Add to playlist, the description and the chapters
(`ui`: `download-button-video-youtube-lcqkk7nbooy`, `video-chapters`), with
the thumbnail and avatar loaded from the bundled server
(`phase-23-audit-android-video-page.png`); the channel page showed the
banner, "Blender", the handle and subscribers, Play, Add to Library, the
search box and the tabs Home, Videos, Shorts, Live, Podcasts, Playlists,
About, 16 images from the server loaded
(`phase-23-audit-android-channel.png`). The pages were opened through the
WebView's devtools: at phone width the app keeps its desktop layout (the
sidebar takes most of the screen and the search button is past the right
edge), which is the app-wide layout, not these phases'.

Verification: `cargo fmt --all` changes nothing; `cargo clippy
--all-targets -- -D warnings` (workspace, in `nix develop`) passes, and
`cargo clippy -p moosicbox_app --target x86_64-linux-android --features
android,bundled` reports nothing in the app (the Android build itself
stops `-D warnings` earlier, at `switchy_log`'s `thread_local!`, which
this audit doesn't touch). Tests, each on its own with `LD_LIBRARY_PATH`
unset: `hyperchad_transformer` 539 + 9, `hyperchad_renderer_egui` 295 + 1,
`moosicbox_app_native_ui` 321 + 4 (`egui_layout`, re-blessed: `div#toast`
after `div#search`) + 2, `moosicbox_app_native` (`--features youtube`) lib
79, `video_pages` 25, `youtube_settings` 21. Visual suite
(`run-visual-suite`, run `audit-3`): every scenario passes but the ones
re-blessed for the fixes above (the search overlay's height in
`seeded-search`, `seeded-search-as-you-type` (and its Wayland twin),
`seeded-ime-search`, `seeded-shortcuts`; the toast above search in
`seeded-youtube-download`; the Advanced section in
`seeded-youtube-settings`; the description's height in
`seeded-youtube-video-page` and `seeded-youtube-chapter-play`, whose plan
now scrolls 8 ticks to its chapters; diffs reviewed) and
`seeded-volume-drag`, the known flake in the volume slider (it failed and
passed in two runs on its own, `audit-vol1`/`audit-vol2`, and
`wayland-seeded-volume-drag` passed).

Not fixed (outside these phases):

- At phone width (Android) the whole app keeps its desktop layout: the
  sidebar takes about 60% of the screen and the search button lays out
  past the right edge, so YouTube search can't be reached there without a
  responsive layout.
- The egui app has no emoji font: "🧡" in a description shows as a box.

## Success Criteria

- An anonymous user can search, browse, play (with seeking), favorite, and
  download YouTube audio in the native app, Tauri app, and UPnP
- A cookies-authenticated user sees liked videos, subscriptions, and playlists
  synced
- yt-dlp missing or outdated is reported clearly, and managed mode recovers
  automatically
- No `packages/yt` remnants
