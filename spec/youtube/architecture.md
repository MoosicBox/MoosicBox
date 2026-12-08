# YouTube Provider Architecture

## System Overview

`moosicbox_youtube` is a `VideoApi` implementation built from three layers:

1. an **InnerTube client** (native Rust, `switchy_http`) for everything except
   stream URLs
2. a **`StreamExtractor`** trait that turns a video id into playable stream
   formats (first backend: yt-dlp)
3. the **provider** that maps both onto `Video`/`Channel`/`VideoPlaylist`,
   `MediaStreamSource`, and library operations

The server always proxies media bytes. googlevideo URLs are bound to the IP
that resolved them and expire after about 6 hours, so clients never receive
them directly.

```
 client ──/media-api/search──► server ──► YoutubeVideoApi ──► InnerTube (search/browse/next)
 client ──/files/media?type=VIDEO&source=YOUTUBE&id=…──► server
            └─► MediaApis.resolve_source ──► YoutubeVideoApi.video_source
                    └─► StreamExtractor (yt-dlp -J, cached w/ expiry)
                          └─► MediaStreamSource::RemoteUrl{googlevideo, headers, expires_at}
            └─► files passthrough (chunked Range fetch) or audio pipeline transcode ──► client
```

## Design Goals

### Primary Objectives

- **Reliable playback**: rely on yt-dlp's upkeep for signature, n-param,
  PO-token, and client rotation. Re-resolve transparently on 403 or expiry.
- **Fast browsing**: native InnerTube calls (no process spawn) with
  continuation-token paging mapped onto `moosicbox_paging`
- **Configurable everything**: auth mode, cookies source, PO-token provider,
  yt-dlp provisioning, preferred audio format, and request pacing
- **Video-ready**: formats are captured as full `StreamFormat` (including
  video). Only the selection policy is audio-only for now.

### Secondary Objectives

- Native Rust `StreamExtractor` backend (InnerTube `player` + embedded JS
  decipher) as a drop-in
- YouTube Music mode (`MusicApi`) on the same InnerTube core
- SponsorBlock segment skipping, chapters, captions as lyrics, and live streams

## Component Architecture

### Crates

```
packages/youtube/models/   moosicbox_youtube_models  (InnerTube models (innertube.rs), config enums, extractor format types)
packages/youtube/          moosicbox_youtube
  src/lib.rs               API_SOURCE registration ("Youtube", "YouTube"); re-exports YoutubeVideoApi(s)
  src/provider/mod.rs      (feature `video-api`) YoutubeVideoApi + builder: the VideoApi (InnerTube browse and
                           search, video_source/video_size, settings, auth), YoutubeVideoApis (one per profile)
  src/provider/stream.rs   selected format → MediaStreamSource::RemoteUrl (headers, expires_at); StreamSizer +
                           HttpStreamSizer (Range bytes=0-0 → Content-Range total)
  src/provider/library.rs  the library's YouTube items by YouTube id; Catalog (the provider as the library flows'
                           source, with prefetched items, no library of its own)
  src/provider/sync.rs     account sync (subscriptions, likes, playlists → library), periodic sync
  src/innertube/mod.rs     InnerTubeClient + builder: WEB client context (hl/gl, visitorData) and the TV
                           (TVHTML5) one, endpoints: search, browse (channel tabs, playlists, account feeds),
                           next, player (metadata), guide; continuation-paged variants; (Phase 14) a bearer
                           token's account requests fall back WEB → TVHTML5, remembered per profile
  src/innertube/parse.rs   renderer → model mapping (videoRenderer, channelRenderer, lockupViewModel for
                           playlists/channel videos/related/channels, rich and grid items, continuation items)
  src/innertube/parse/tv.rs  (Phase 14) the TV client's pages: tileRenderer (video, Short, playlist,
                           channel), tvBrowseRenderer/twoColumnRenderer playlists, tvSecondaryNavRenderer
                           subscriptions, nextContinuationData/continuationContents paging
  src/innertube/auth.rs    Netscape CookieJar, Cookie header, SAPISIDHASH signing; Credentials (Anonymous |
                           Cookies | Bearer) and the per-request CredentialSource the client asks, which
                           hears each signed-in response's ResponseReport (rotated cookies, SessionSignal)
  src/innertube/cookies.rs Set-Cookie parsing (RFC 6265 dates, Domain/Path/Max-Age), CookieChange merging by
                           name/domain/path (expired = delete), jar diffs (yt-dlp rewrites), to_netscape,
                           session-cookie checks
  src/innertube/pacing.rs  min request interval, 429 retry/backoff, Sleeper (switchy_async; fake in tests)
  src/innertube/paging.rs  continuation tokens → moosicbox_paging windows
  src/innertube/transport.rs  Transport trait (switchy_http impl, every Set-Cookie kept; fixture-serving fake
                           in tests)
  src/innertube/visitor.rs visitorData persistence (memory, youtube_config)
  src/innertube/convert.rs InnerTube models → moosicbox_video_models
  src/extract/mod.rs       StreamExtractor trait, ExtractContext, ExtractError
  src/extract/select.rs    select_format: the pure format selection
  src/extract/cache.rs     StreamCache: resolved-stream cache keyed by video id, honoring expiry, 403 re-resolve
  src/extract/ytdlp/       (feature `ytdlp`) YtDlpExtractor and its args (mod.rs), YtDlpRunner trait +
                           ProcessYtDlpRunner (runner.rs), `-J` JSON → ExtractedVideo (json.rs),
                           stderr → ExtractError (classify.rs), JS runtime probe (runtime.rs),
                           ProfileYtDlpExtractor: the yt-dlp a profile's settings name (profile.rs, `db`)
  src/extract/ytdlp/provision/  YtDlpProvisioner (mod.rs): System | Path | Managed{channel, auto_update,
                           update_interval}; platform assets and release URLs (asset.rs), SHA2-256SUMS and
                           hashing (checksum.rs), ReleaseFetcher + HttpReleaseFetcher (fetch.rs),
                           ManagedInstaller: verify, probe, atomic swap (install.rs), AutoUpdater (update.rs)
  src/auth/mod.rs          (feature `db`) YoutubeAuth: the mode's ApiAuth (Poll device flow while anonymous
                           and for OAuth | Secret cookies form in cookies mode | none for browser cookies),
                           sign-in/out, PO token, InnerTube CredentialSource (and the account client);
                           YoutubeAuths (one per profile, shared by the routes and the provider), AuthOptions
  src/auth/oauth.rs        OAuthClient: the TV device flow (device code, token poll, refresh) over Transport
  src/auth/browser.rs      (feature `ytdlp`) YtDlpCookieExporter: a browser's jar for the browser-cookies mode
  src/extract/ytdlp/cookies.rs  (Phase 15) export_browser_cookies(_report): yt-dlp
                           `--cookies-from-browser B --cookies FILE` without a URL; the report adds the
                           "(N could not be decrypted)" count (stdout) and the warnings (stderr)
  src/detect/              (Phase 15, feature `detect`) BrowserDetector: profiles.rs (BrowserDirs per
                           platform; Firefox profiles.ini + cookies.sqlite dirs, Chromium Local State
                           info_cache + Default/Profile N with Cookies, Opera, Safari; app-bound key flag),
                           classify.rs (signed in = unexpired SAPISID-family + __Secure-*PSID youtube.com
                           cookies; signed out NO_SESSION/SESSION_EXPIRED; unreadable with the reason),
                           mod.rs (ProfileExporter/YtDlpProfileExporter, AccountLookup/InnerTubeAccountLookup:
                           account/account_menu; detect, youtube_cookies: the youtube.com cookies to upload;
                           local_provisioning: PATH yt-dlp else a managed one)
  src/auth/session.rs      (Phase 13) the live jar: rotated cookies merged, used, and saved (debounced) where
                           the jar came from; AuthHealth (Ok | NeedsReconnect{reason, since}) set by
                           signed-out answers, LOGIN_REQUIRED, yt-dlp's warning, and missing/expired/cleared
                           session cookies or OAuth tokens, stored, and told to HealthListeners; yt-dlp's
                           cookies (extraction_cookies / extraction_finished); the session epoch
  src/profiles.rs          (features `video-api` + `ytdlp`) YoutubeProfiles: a server's provisioner, YoutubeAuths,
                           and YoutubeVideoApis; per profile add (sign-in with its config-file layer, StreamCache
                           over ProfileYtDlpExtractor, provider, periodic sync) and remove; apply_provisioning
                           (each profile's yt-dlp in place, unused updaters stopped); for_data_dir (secret key
                           and managed root); api_state for the /youtube routes
  src/secrets.rs           (feature `db`) SecretKey (YOUTUBE_SECRET_KEY or a key file), seal/open
                           (XChaCha20-Poly1305, column name as associated data)
  src/db/                  youtube_config persistence (credentials sealed with the key)
  src/api.rs               /youtube/* actix routes: status, provisioning (get/set/clear/update) (Phase 5);
                           auth (get, mode, cookie upload, browser cookies, PO token, sign-out) (Phase 6);
                           sync (get status, sync now) (Phase 7); LocalRequest (Phase 8: loopback and not
                           relayed by the tunnel or a reverse proxy); detected-browsers and use-browser
                           (Phase 15, local only); auth/device, the phone sign-in in any mode, and the
                           account in the auth state (Phase 17)
  src/auth/account.rs      (feature `db`) YoutubeAuth::account (the account menu, once per sign-in, a
                           failed lookup retried after a minute), start_device_sign_in / device_sign_in
                           (waiting with the URL and code, or why it failed until the next sign-in)
```

### StreamExtractor

```rust
#[async_trait]
pub trait StreamExtractor: Send + Sync {
    fn name(&self) -> &'static str;
    async fn status(&self) -> ExtractorStatus;       // available, version, outdated?
    async fn extract(&self, video_id: &str, ctx: &ExtractContext) -> Result<ExtractedVideo, ExtractError>;
}
pub struct ExtractContext { pub cookies: Option<CookieSource>, pub po_token: PoTokenConfig, pub player_clients: Vec<String> }
// moosicbox_youtube_models::extract
pub struct ExtractedVideo { pub metadata: VideoMetadata, pub formats: Vec<ExtractedFormat>, pub expires_at: Option<SystemTime> }
pub struct ExtractedFormat { pub format_id: String, pub itag: u32, pub url: String, pub protocol: StreamProtocol,
                             pub manifest_url: Option<String>, pub headers: BTreeMap<String,String>,
                             pub format: StreamFormat, pub filesize: Option<u64>, pub http_chunk_size: Option<u64>,
                             pub language: Option<String>, pub language_preference: Option<i32>,
                             pub is_drc: bool, pub has_drm: bool, pub note: Option<String>, pub expires_at: Option<SystemTime>,
                             pub available_at: Option<SystemTime> }
pub enum StreamProtocol { Https, Hls, Dash, Other(String) }
```

Segmented (HLS) formats are described by `protocol` and `manifest_url`
rather than a resolved `SegmentedStream`: building the segment list means
fetching the manifest, which belongs where the bytes are fetched (Phase 7's
`MediaStreamSource::Segmented` mapping, Phase 9). The selection only picks
direct HTTPS formats for now; live streams (HLS only) are out of scope.

Format selection is a pure function:
`select_format(formats, MediaQualityRequest, PreferredAudioFormat) -> Option<&ExtractedFormat>`.

- Only direct formats count: HTTPS, not DRM protected, with a URL

- With `VideoPreference::None`, it prefers audio-only formats: Opus/WebM
  (itag 251 and similar) or AAC/MP4 (itag 140), chosen by
  `AudioQualityTier` and the configured preference. The original audio
  track wins over dubs, the preferred codec (`AUTO` = Opus) over the other,
  and the plain variant over DRC; the tier picks the best bitrate at or
  below its ceiling (`LOW` 160 kbps, `STANDARD` 320 kbps, lossless tiers
  uncapped)
- It falls back to the lowest muxed format, whose audio gets demuxed
- With video wanted, the tallest muxed format the preference allows wins,
  then the lowest muxed format, then the audio rules
- DRM, SABR-only (no URL), HLS/DASH manifest formats, and storyboards are
  skipped

### yt-dlp backend

- Runs `yt-dlp -J --no-playlist [--no-warnings] --ignore-config [--cookies FILE | --cookies-from-browser B]
  [--extractor-args "youtube:player_client=…;po_token=…"]
  [--extractor-args "youtubepot-bgutilhttp:base_url=…"] -- https://www.youtube.com/watch?v=<id>`
  through a `YtDlpRunner` trait. The real impl (`ProcessYtDlpRunner`) runs
  an async `switchy_async::process` and kills it at the timeout;
  `YtDlpExtractor` bounds concurrent runs with a semaphore. Tests use a fake
  returning captured fixtures, and a shell script standing in for yt-dlp.
- Ids are validated (11 URL-safe characters) and passed as a watch URL
  after `--`; player clients and static PO tokens that would break the
  `--extractor-args` syntax are rejected
- Cookies: a pasted jar or a cookie file is copied into a private (0600)
  temporary file per run, removed when the run ends. yt-dlp rewrites its
  `--cookies` file with what `YouTube` rotated; `extract_reporting` reads it
  back first, and the profile's extractor merges it into the live jar
  (Phase 13). Runs with cookies keep yt-dlp's warnings (no `--no-warnings`):
  one says the cookies no longer sign in
- Failures are classified from yt-dlp's `ERROR: [youtube] <id>: <reason>`
  output: `NotFound`, `BotCheck`, `AgeRestricted`, `Unavailable{MembersOnly |
  RegionLocked | Private | Removed | Upcoming}`, `RateLimited`, `Outdated`
  (signature/n challenge failures), and `Failed` for the rest; runner
  failures are `NotInstalled`, `Spawn`, and `Timeout`
- Provisioning (`YtDlpProvisioning`), every option configurable in
  config, env, and settings:
    - `System`: PATH lookup (default)
    - `Path { path }`: an explicit binary
    - `Managed { channel: Stable | Nightly, auto_update: bool, update_interval }`:
      downloads the platform's standalone binary (`yt-dlp_linux`,
      `yt-dlp_macos`, `yt-dlp.exe`, ...; the zipapp on other Unix) from the
      channel's GitHub `releases/latest` into
      `<data dir>/youtube/yt-dlp/<channel>/`, verifies it against the
      release's `SHA2-256SUMS`, runs `--version` on it, and renames it over
      the old binary (`install.json` records the hash, version, and
      install/check times). Any failure leaves the old binary. With
      `auto_update`, a background task rechecks every `update_interval`
      after the last check (backing off from 1 minute after failures), and
      listeners hear about new binaries. The generic Linux builds don't run
      on NixOS; the flake's yt-dlp does.
    - The Nix flake ships `yt-dlp` (its own nixpkgs pin, kept current) in
      the devShells, and the server package wraps it on PATH
    - `/youtube/provisioning` gets, sets (installing before saving), clears,
      and updates the profile's provisioning
- `status()` (`ExtractorStatus`: available, version, outdated, error) runs
  `yt-dlp --version`; `StreamCache::status()` adds the outdated flag the
  cache raised. It surfaces missing or outdated binaries to the settings UI
  and the `/youtube/status` endpoint
- yt-dlp needs a JavaScript runtime (Deno by default) for YouTube's signature
  and `n` challenges. yt-dlp is asked which it finds (`--ignore-config
  --verbose` prints `[debug] JS runtimes: …`), so a wrapper's Deno counts:
  `status()` reports them (`ExtractorStatus::js_runtimes`) and explains a
  missing one, and `Managed` provisioning warns after an install that finds
  none (the release binaries don't bundle one).
- An outdated yt-dlp can still extract: in Phase 0, version 2026.06.09
  returned URLs that googlevideo cut off with `403` after about a minute of
  audio. A `403` that survives one re-resolve is reported as a possibly
  outdated extractor rather than retried
  (`StreamCache::report_forbidden(video_id, failed, ctx)` re-extracts once,
  hands a newer extraction to streams that report late, and returns
  `ExtractError::Outdated` for a refused retry). File serving knows the
  refused URL, not the extraction: it reports the stream to the API that
  resolved it (`MediaApis::refresh_refused_source` →
  `VideoApi::refresh_video_source`), which the provider turns into
  `StreamCache::report_forbidden_url(video_id, url, ctx)` (Phase 9). Each
  request renews a refused URL up to twice, so a fresh URL refused too is
  reported as well and the stream ends with the `Outdated` error.
- A fresh URL can be refused for a few seconds: googlevideo answers `403`
  to some formats until yt-dlp's `available_at` (seen live on 2026-12-07:
  4 to 14 s after the extraction, on popular music videos). Each format
  carries it (`ExtractedFormat::available_at`), and the provider answers a
  stream only once its URL works (`provider/stream.rs`
  `availability_wait`, at most 30 s), as yt-dlp waits before it downloads.
  Without the wait, the first request and the re-extraction's retry were
  both refused and the video reported as needing a newer extractor.
- Latency mitigation: the extract cache lasts until `expires_at - margin`
  (30 min; 30 min lifetime for URLs without an expiry), concurrent resolves
  of one video share one extraction, failures aren't cached, and
  the next queue item is prefetched-resolved (a resolve took 2.3–4 s in
  Phase 0; URLs live 6 h): the player posts `/files/media/prefetch` for the
  next entry while the current one plays, and the playback session's
  sequencer opens the next track on a thread of its own, so a slow open
  never stalls the playing track (Phase 9)
- Media bytes are fetched in bounded ranges of at most 10 MiB. googlevideo
  paces any larger or open-ended request at ~2× the format's bitrate.
  `files::remote::RemoteLocation::open_range` asks them back to back (for
  passthrough and for the pipeline's open-ended reads), resumes a range cut
  short where it stopped, and renews a URL refused between ranges, so a
  stream resumes at its byte offset from the new URL. A remote source is
  sized (a `HEAD`) before it's transcoded: MP4 reads its index from the
  end.
- Seeks: the decoder lands `WebM` seeks on the exact frame. After the Cue
  seek (an Opus track from 80 ms of pre-roll before the target) it
  positions packets from the first one's millisecond timestamp, snapped to
  the packet grid, plus the exact frames decoded since, and drops what's
  before the target; positions count decoded frames (Opus in `WebM` starts
  before zero by its codec delay). A seek past the end lands at the end
  (refused with `416` for an HTTP time seek past a stated length).

### Auth modes (all configurable)

| Mode | Mechanism | Enables | `ApiAuth` (`SignInMethod`) |
|---|---|---|---|
| Anonymous | visitorData only | search, browse, play public videos | `Poll` (the device flow, to sign in; cookies are uploaded through `/youtube/auth/cookies`) |
| Cookies (pasted/uploaded) | Netscape cookies.txt stored in `youtube_config` (encrypted at rest with the server's secret key if available) | + age-restricted, account library, fewer bot checks; InnerTube uses SAPISIDHASH | `Secret` |
| Cookies from browser | yt-dlp `--cookies-from-browser` (local server only) | same; InnerTube reads the jar yt-dlp exports (kept 30 min) | none (a server setting) |
| OAuth device flow (primary, Phase 14) | `PollAuth` (TV client): the user approves on their phone (`https://www.google.com/device?user_code=…`, a QR code) | account library (InnerTube `Authorization: Bearer`, `WEB` else `TVHTML5`); extraction stays anonymous (yt-dlp dropped OAuth) | `Poll` |

`YoutubeAuth` builds one `ApiAuth` per sign-in method and `api_auth()`
returns the one the effective mode calls for, so switching modes needs no
new provider. Pasting a jar that signs in (it has a `SAPISID`-family cookie)
switches to cookies mode; an approved device code stores the tokens and
switches to OAuth; every method's logout clears the stored mode, cookies,
and tokens. Access tokens are refreshed 60 s before they expire (one refresh
at a time); a revoked refresh token (`invalid_grant`) is forgotten and the
sign-in is `Expired` (`TOKEN_REVOKED`); any other refusal (another OAuth
error, a `4xx` other than a `408`/`429`) keeps the tokens but expires the sign-in until a renewal
works (`TOKEN_REFRESH_REJECTED`); a server error or no connection is an
error that changes nothing.

### OAuth account requests: WEB, then TVHTML5 (Phase 14)

The device flow's token is the TV client's. Account requests (liked
videos `VLLL`, Watch Later `VLWL`, subscriptions `FEchannels` / the TV
client's `FEsubscriptions`, the account's playlists
`FEplaylist_aggregation`, and playlists, which may be the account's own)
try the client that worked last (`WEB` at first) and, when it rejects the
token (`401`, `400`, `403`, `404`, or a signed-out or sign-in-prompt
answer), the other one. The client that answers signed in is remembered
(`CredentialSource::account_client_works`; `YoutubeAuth` stores it in
`youtube_config.account_client`, forgets it on any new sign-in, and
reports it as `AuthStatus.accountClient`), and only then is the answer
reported (`SIGNED_IN`); when both reject the token and the TV client (the
token's own) did so outright (`401`, or a signed-out answer), the sign-in is
reported signed out once. A `400`/`404` from both is the page's fault (a
playlist that doesn't exist answers `400 INVALID_ARGUMENT` to both clients,
signed in or not) and tells the sign-in nothing; the request fails with that
error. Either way a playlist is then fetched without the token. A TV page's
continuations go to the TV client and are parsed by `parse::tv`; a TV page
the parser doesn't know is an error, never an empty account. Requests
that don't need an account (search, channels, watch pages, `player`) send
the token through `WEB` unless it is known to be rejected (the remembered
client is TV), and go out without it when `WEB` rejects it; their answers
only ever clear the health (a token the web client ignores says nothing).
Cookie and anonymous requests always use `WEB`.

Verified live on 2026-12-07 (anonymous, `tests/fixtures/innertube/tv/`):
both clients answer a made-up token with `401 UNAUTHENTICATED`; the TV
client answers public playlists as `twoColumnRenderer` pages of
`tileRenderer`s, channels as shelves of tiles, search as `lockupViewModel`s,
and, signed out, `FEsubscriptions`/`FEmy_youtube` with a sign-in
`genericPromoRenderer`, `FEchannels` with no contents, `VLLL` with `404`,
and `FEplaylist_aggregation` with `401`. `https://www.google.com/device?user_code=<code>`
redirects to `accounts.google.com/o/oauth2/device/usercode?user_code=<code>`
with the code filled in. The signed-in TV pages are the ignored
`live_device_flow_sign_in_syncs_the_account` test's to check. Browser cookies are checked against yt-dlp's
`SUPPORTED_BROWSERS`/`SUPPORTED_KEYRINGS` and exported once before they are
saved; the `/youtube/auth/browser-cookies` route only takes requests from a
loopback peer that weren't relayed (no tunnel `User-Agent`, internal auth
header, or reverse-proxy `Forwarded`/`X-Forwarded-For`/`X-Real-IP` header:
the tunnel reaches the server from `127.0.0.1`) unless the server allows
remote ones. Cookie sources set by the
config file or the environment are the operator's and always apply.

### Browser login detection (Phase 15)

`moosicbox_youtube::detect` (feature `detect`) finds the browsers signed in
to `YouTube`. yt-dlp reads a profile it is told about but can't list them,
so `profiles` looks where yt-dlp looks (yt-dlp 2026.11.23's
`_firefox_browser_dirs` and `_get_chromium_based_browser_settings`) and
lists each profile with a cookie database: Firefox by its absolute path
(`profiles.ini` names, plus stray `cookies.sqlite` directories), the
Chromium browsers by their directory name (`Local State`'s
`profile.info_cache` names them, plus `Default`/`Profile N` directories),
Opera and Safari without profiles. yt-dlp exports each (`--no-update`, a
private temporary jar); a profile is signed in when its youtube.com cookies
have an unexpired `SAPISID`-family cookie and `__Secure-1PSID` or
`__Secure-3PSID`, and `YouTube`'s account menu (`account/account_menu`,
`activeAccountHeaderRenderer`) then names the account, or answers signed out
(`REJECTED`). Otherwise it is signed out (`NO_SESSION`, `SESSION_EXPIRED`) or
unreadable: cookies yt-dlp couldn't decrypt with no youtube.com session left
are `APP_BOUND_ENCRYPTION` when the browser's `Local State` has an
`os_crypt.app_bound_encrypted_key` on Windows, `NO_KEY` when nothing at all
decrypted or yt-dlp says the key is missing (a keyring, `KWallet`, the
Keychain), else `UNDECRYPTABLE`; yt-dlp failing is `DATABASE_LOCKED`
(Windows can't copy a running Chrome's database), `NO_KEY`,
`EXTRACTOR_MISSING`, `TIMED_OUT`, or `FAILED`. Unreadable profiles are listed
with the reason, never hidden. yt-dlp writes Chromium expiries as they are
(microseconds since 1601); `CookieJar::parse` converts them.

The server lists its own machine's browsers (`GET
/youtube/auth/detected-browsers`) and signs in with one (`POST
/youtube/auth/use-browser`, the browser-cookies mode), for local requests
only, like `PUT /youtube/auth/browser-cookies`. The app's "Find signed-in
browsers" asks the server first; a `403` (the server is elsewhere) or `404`
(an older server) lists this computer's browsers instead when the app was
built with `youtube-detect` (the desktop apps: native and Tauri), read with
`yt-dlp` on the `PATH` or a managed one downloaded under the app's data
directory (`youtube`). Signing in with one of those uploads its youtube.com
cookies only (`BrowserDetector::youtube_cookies`) to `POST
/youtube/auth/cookies`, so a remote server works too.

PO token: `None | Static(String) | ProviderUrl(Url)` (a bgutil-style HTTP
provider), passed to yt-dlp as extractor args; `PoTokenConfig::check`
refuses what `--extractor-args` can't carry before it is saved. The source's
generic sign-in (`/media-api/auth`: the Poll UI, the `Secret` form) still
works over HTTP, but the app leaves it out of YouTube's part of the music
services: the app's `YouTube` section (`moosicbox_app_native_ui::youtube`,
routes under `/settings/youtube/*` passing to the server's `/youtube`
endpoints) has the sign-in (Phase 17). Top to bottom: that signing in is
optional, why it needs a reconnect (`AuthStatus.health`), the account
(`AuthStatus.account`: avatar, name or handle; how it signed in; "Sign
out", `DELETE /youtube/auth`), and, when not signed in or reconnecting, the
phone sign-in (`POST /youtube/auth/device`, then `AuthStatus.deviceSignIn`:
a QR code of the verification URL drawn as SVG by the `qrcode` crate at
`/settings/youtube/qr-code`, the code in text, and a check every 2 s that
answers with that part alone while it waits) and the detected browsers as
one-click buttons. Then the account sync, whether yt-dlp runs, and an
"Advanced" disclosure: the auth mode, a pasted or uploaded `cookies.txt`
(the host's file picker, `Host::pick_file`), a browser named by hand, the
PO token, and yt-dlp's provisioning (Phase 11, Phase 14, Phase 17).

The app shell shows a banner while the profile's sign-in needs a reconnect
(`moosicbox_app_native::youtube`: the `YOUTUBE_AUTH_HEALTH` websocket event
for the profile in use, the auth state when the connection is ready, and
every section load). It leads to `/settings/youtube/sign-in`, a page with
the `YouTube` section alone.

### Session keep-alive and health (Phase 13)

A pasted jar dies when the browser it came from rotates its session, so
the server keeps its own copy current. Every signed-in `InnerTube` response
is reported to the `CredentialSource` (`ResponseReport`): its `Set-Cookie`
headers as `CookieChange`s (parsed against `www.youtube.com` and the
endpoint's path; a domain the host isn't in is ignored) and a
`SessionSignal` (`responseContext` logged in or out, `LOGIN_REQUIRED`
playability without a signed-in marker, `401`). `YoutubeAuth` merges the
changes into the live jar (a cookie is its name, domain, and path; an
expired one deletes it), which every later request and yt-dlp run uses.
yt-dlp gets the live jar as its private `--cookies` copy; the jar it leaves
behind is diffed against the one given and the difference merged in, so a
rotation `InnerTube` saw during the run survives. A run started before a new
sign-in (`session_epoch`) is ignored.

Where a changed jar goes, `COOKIE_SAVE_DELAY` (10 s) after the first change
(one save per burst; also when a profile is removed and the server stops):

| Jar from | Saved to |
|---|---|
| the profile database (pasted or uploaded) | the database, sealed with the key (`save_youtube_rotated_cookies`), unless a new sign-in replaced it meanwhile |
| a cookie file | the file, through a private (`0600`) temporary file renamed over it, unless the file changed meanwhile |
| the config file or the environment (`NETSCAPE`) | memory only (the operator's settings aren't rewritten) |
| a browser | memory only, until the next export (`BROWSER_JAR_LIFETIME`) |

The stream cache keeps its entries across rotations (the provider compares
the session epoch, not the jar's contents).

`AuthHealth` (`Ok | NeedsReconnect { reason, since }`, in
`moosicbox_youtube_models::health`) is per profile, stored in
`youtube_config.auth_health` (`NULL` while `OK`), and reported in
`AuthStatus.health` (`GET /youtube/auth`, `GET /youtube/status`). Reasons:
`SIGNED_OUT` (a signed-in request answered signed out, `401`, or `YouTube`
cleared `LOGIN_INFO`), `LOGIN_REQUIRED`, `EXTRACTOR_SIGNED_OUT` (yt-dlp's
"account cookies are no longer valid" warning), `SESSION_COOKIES_MISSING`,
`SESSION_COOKIES_EXPIRED` (checked whenever the jar is read or merged),
`TOKEN_REVOKED`, `TOKEN_EXPIRED`, `TOKEN_REFRESH_REJECTED`. The first reason and time are kept until
a signed-in answer or a new sign-in (cookies, a browser, OAuth, a mode
change, sign-out, or settings that change the mode or cookies) clears it;
an anonymous profile is always `OK`. Each change is told to the
`HealthListener`s of `AuthOptions`/`YoutubeAuths`; the server's
`events::youtube_event` broadcasts it as the `YOUTUBE_AUTH_HEALTH`
websocket event (`AuthHealthEvent { profile, health }`). The UI's banner and
reconnect prompt are Phase 17.

Encryption at rest: with a `SecretKey` (32 bytes, `YOUTUBE_SECRET_KEY` as
hex or base64, or a `0600` key file `SecretKey::load_or_create` makes), the
`cookies`, `oauth_access_token`, and `oauth_refresh_token` columns are stored
as `enc:v1:<base64(nonce || XChaCha20-Poly1305 ciphertext)>` with the column
name as associated data. Plain values still read (and are sealed when a
sign-in is built with a key); a sealed value without the key, or with
another, is an error naming the column, and signing out (which reads
nothing) clears it.

### Mapping

| YouTube | MoosicBox |
|---|---|
| video | `Video` (`channel` with its avatar, `thumbnails`, `published_at` (approximate from a list's "3 weeks ago", kept as `published_text`), `view_count`, `like_count`, `is_live`/`is_upcoming`/`is_short`/`members_only`, `keywords`, `category`, `chapters`) |
| watch page (`next`) + `player` | `VideoApi::video_page`: both asked for at once; chapters from the macro markers panel, else the player bar's markers, else the description's `0:00 Title` lines |
| channel (`UC…`, @handle) | `Channel` (its banner in every size as `ChannelBanner` artwork); the home page's tab list → `channel_tabs` (Home, Videos, Shorts, Live, Podcasts, Playlists by their URL's last segment or `params`; Posts, Store, Courses, Shows are left out); each tab's `params` → `channel_tab_items` (uploads also `channel_videos`, playlists `channel_playlists`); a tab's sort chips ("Latest"/"Popular"/"Oldest", each a continuation that reloads the tab) → `channel_sorts` and a sorted `channel_tab_items`; the home page's shelves → `channel_shelves`; `browse` with the search `params` and a `query` → `channel_search`; the header description panel's continuation (`aboutChannelViewModel`) → `channel_about`. The home page and a tab's chips are kept in the cursor cache, so a channel's page asks for each once |
| playlist (`PL…`, `OLAK…`, `LL`, `WL`) | `VideoPlaylist` + `video_playlist_items` |
| likes / subscriptions / user playlists | library sync (when authed): liked → saved videos, subscriptions → saved channels, playlists → library video playlists |
| the user's videos, channels, playlists | the library's items from YouTube (linked through `api_sources`), listed by YouTube id |
| continuation tokens | `PagingResponse` with opaque cursor state per (endpoint, query) |
| a later window of a list | `CursorCache` (10 min, 256 lists) keyed by (endpoint, query or browse id, params): search, channel tabs, and playlists continue from the last token; a sign-in change or an account sync clears it |

Ids stay as `Id::String`. The source id is `"Youtube"`.

### Artwork

Clients never fetch YouTube's image hosts (`i.ytimg.com`, `yt3.ggpht.com`,
`yt3.googleusercontent.com`). Every piece of artwork is an entity-keyed
`ArtworkRef` (`AlbumCover`, or `Video { kind: Video | Channel |
VideoPlaylist, id, api_source }`) whose `server_path(w, h)` is
`/files/{albums|videos|channels|video-playlists}/{id}/{w}x{h}?source=`.

The server (`moosicbox_files::files::video_artwork`) answers from its disk
cache (`{cache}/covers/{source}/{kind}/{id}_{w}x{h}.{webp|jpeg}`), or asks
`VideoApi::artwork(kind, id)` for the source's sizes, orders them with
`thumbnails_for_size` (the smallest covering the box first, the rest largest
first), fetches the first that loads (16 MiB, 20 s), scales it to cover the
box without cropping or enlarging (`moosicbox_image::covering_size`),
encodes WebP (JPEG when WebP can't, or with only libvips), and caches it.
Responses carry `Cache-Control: public, max-age=1209600` (the account
avatar, whose URL stays the same across accounts: `private, max-age=300`);
errors are 400 (size or id), 401, 404 (nothing to show, including when the
image host answers 404/410 for every size the source offers), and 502 (the
source or every image failed otherwise).

`VideoApi::artwork` defaults to looking the item up. `CachedVideoApi`
answers it from what it has listed, looked up, or found in a search.
The server doesn't wrap `YoutubeVideoApi` in `CachedVideoApi`, so the
provider remembers artwork itself: it knows a video's 16:9 thumbnails from
its id (`{YOUTUBE_THUMBNAIL_URL}/vi/{id}/mqdefault.jpg`, `hq720.jpg`,
`maxresdefault.jpg`; `hqdefault`/`sddefault` are letterboxed 4:3), and
remembers (up to 10,000) the avatars and thumbnails of the channels and
playlists it has searched, listed, or looked up, so a search's channel and
playlist artwork never costs a browse request; any other is looked up.

### Persistence

`youtube_config` (sqlite + postgres), one row per profile: auth_mode, cookies
(a `CookieSource` as JSON, sealed with the secret key), po_token, preferred_audio_format,
ytdlp_provisioning (JSON), extract_timeout_secs, max_concurrent_extractions,
player_clients (JSON), min_request_interval_ms, max_retries, oauth_access_token,
oauth_refresh_token, oauth_token_type, oauth_expires_at, visitor_data, updated,
(Phase 7) sync_interval_secs and last_synced_at, (Phase 13) auth_health, and
(Phase 14) account_client (`WEB`/`TV`, `NULL` until an OAuth account request
worked). `youtube_synced_items(kind,
youtube_id)` holds what the last account sync brought into the library, by kind
(`VIDEO`, `CHANNEL`, `VIDEO_PLAYLIST`). The `yt_config` table is dropped.
Downloads (Phase 10, migration `2026-12-07-130000_add_video_downloads`) add
`videos.file` (a downloaded video's audio) and `download_tasks.video_id`,
`video`, `channel_id`, and `channel` (a video task's video and channel).

### Configuration layering

`moosicbox_youtube_models::config` (built in Phase 2):

- `YoutubeConfigLayer`: every setting optional. Three layers, later ones
  winning field by field: the config file (`services.youtube` in the
  profile's `config.json5`, camelCase JSON, read by `moosicbox_config` with
  its `youtube` feature; `YoutubeAuths::open` puts it over the shared
  options' layer), the environment (`YOUTUBE_*`, listed in `config::env`),
  and the profile database (the settings columns of `youtube_config`, `NULL` =
  unset). This is the Tidal provider's order for its playback client: the
  environment is a server-wide default, a profile's own setting wins.
- `YoutubeConfig::from_layers` merges, fills defaults (anonymous, no PO token,
  `AUTO` audio format, yt-dlp from the `PATH`, 60 s extraction timeout, 2
  concurrent extractions, 100 ms between InnerTube requests, 3 retries on
  `429`, no periodic account sync), and validates (a sync interval is at
  least 5 minutes). An unset auth mode follows the cookie source.
  `active_cookies()` gives the cookies only when the auth mode reads them, so
  switching to anonymous keeps a stored jar without sending it.
- String forms (env, DB): `AuthMode` `ANONYMOUS | COOKIES | BROWSER_COOKIES |
  OAUTH`; `PoTokenConfig` `NONE | STATIC:<token> | PROVIDER_URL:<url>`;
  `PreferredAudioFormat` `AUTO | OPUS | AAC`; `BrowserCookies` in yt-dlp's
  `BROWSER[+KEYRING][:PROFILE][::CONTAINER]` form. `CookieSource` and
  `YtDlpProvisioning` are JSON tagged by `type`. `Debug` and error messages
  never print cookie jars, static PO tokens, or OAuth tokens.

### Provider (Phase 7)

- `YoutubeVideoApi` is built per profile from the profile's `YoutubeAuth`
  (shared with the routes through `YoutubeAuths`) and its `StreamCache`
  (over `ProfileYtDlpExtractor`). `auth()` is `youtube_auth.api_auth()`,
  InnerTube requests take their credentials from the `YoutubeAuth`, and
  extractions run with `ExtractContext::from_config` of the profile's
  settings; a changed context clears the stream cache.
- `video_source` selects a format (`select_format`) and returns it as a
  `RemoteUrl` with its headers and `expires_at`; a video with no direct
  format (live, upcoming) has no source. `video_size` is the extraction's
  file size, else a one-byte `Range` request's `Content-Range` total.
- The user's videos, channels, and playlists are the `MoosicBox` library's
  YouTube items: `add_*`/`remove_*` run `moosicbox_library::video`'s flows
  with the provider's `Catalog` (no library of its own, so the flows don't
  recurse), and the listings show library items by their YouTube ids. The
  account isn't written to.
- Account sync (signed in only, one at a time per profile): subscriptions,
  liked videos, and the account's playlists (not `LL`) into the library;
  later syncs add what is new, refresh synced playlists
  (`refresh_video_playlist`), and remove what the account dropped, leaving
  what the user added or removed. `POST /youtube/sync` runs one now; a
  background task runs one every `syncIntervalSecs` after the last.
- Settings (`VideoApi::settings`): `preferredAudioFormat` and
  `syncIntervalSecs`, the profile's database layer.

### Downloads (Phase 10)

Downloads are audio only, in `moosicbox_downloader` (generic over any
`VideoApi`, nothing YouTube-specific):

```
packages/downloader/src/video.rs        download_video_id, VideoAudioFile, video_download_path, VideoTags,
                                        CoverArt, fetch_cover, get_create_download_tasks_for_video_ids
packages/downloader/src/remux/mod.rs    webm_opus_to_ogg: WebM Opus → Ogg Opus, packet for packet
packages/downloader/src/remux/webm.rs   WebmOpusReader: the audio track's OpusHead, frames (all lacings),
                                        and each block's DiscardPadding
```

- A video task (`DownloadItem::Video { source, video_id, quality,
  channel_id, channel, title, contains_cover }`) is queued by
  `POST /downloader/download?videoId=…&videoIds=…&source=Youtube` (ids are
  comma-separated, never ranges: a YouTube id may hold a `-`) and saved at
  `<download dir>/<channel>/<title>_<id>.opus` (`sanitize_filename`d, like
  tracks' paths; `Unknown_Channel` without a channel).
- The stream is the provider's for `MediaQualityRequest::audio_only(quality)`
  (resolved through `files::get_media_source`, fetched by
  `files::passthrough_bytes` in bounded ranges, renewing refused URLs,
  resumable from the partial file). Opus in `WebM`/Matroska is fetched to
  `….webm` and remuxed to Ogg Opus (`.opus`): every Opus packet is copied as
  it is into `moosicbox_ogg_opus`'s `OggOpusWriter` (the pipeline's Ogg
  writer), the track's `OpusHead` (`CodecPrivate`, with the encoder delay as
  pre-skip) becomes the identification header, and the last block's
  `DiscardPadding` trims the end, so the file decodes to exactly the
  `WebM`'s samples. The Ogg file is written to `….opus.part` and renamed
  into place; a `.webm` that can't be remuxed is removed, so a retry fetches
  it afresh. AAC in MP4 is kept as `.m4a`. A stream with video, or any
  other codec, is refused.
- Tags: the title, the channel as the artist, the upload date
  (`YYYY-MM-DD`), and the largest JPEG/PNG thumbnail as the cover (WebP
  skipped; a cover that can't be fetched is logged, not fatal). Ogg Opus
  gets them as Vorbis comments in its `OpusTags` header (`TITLE`, `ARTIST`,
  `DATE`, `METADATA_BLOCK_PICTURE`), M4A as MP4 atoms
  (`moosicbox_audiotags`).
- The download announces where it saves (`GenericProgressEvent::Path`: the
  `.webm` while it is fetched, then the `.opus`), so cancelling removes the
  partial file and the task's `file_path` ends at the saved file.
- The video is added to the library (`moosicbox_library::video::add_video`,
  saved) and linked to its file (`db::video::set_video_file`): the
  `videos` row's `file` is set and its `source` becomes `LOCAL`, so the
  library video (`MediaRef { kind: VIDEO, id: <library id>, origin: LOCAL }`)
  plays the file through `LibraryVideoApi::video_source`. Local scans leave
  videos' files out (they're not music).

### Downloads you can find (Phase 22)

- Server: a task that fails keeps a readable reason
  (`ProcessDownloadQueueError::describe`, stored in `download_tasks.error`,
  migration `2026-12-08-120000_add_download_task_errors`, and sent with its
  state event); a finished task is 100% at the size of the file it saved
  (`record_saved_size`, `ApiDownloadTask::measured`); every task queued is
  announced as pending with what it downloads (`ApiProgressEvent::State
  { item, error }`), a retry runs on the queue clients hear from, and
  `POST /downloader/download` answers with the tasks it queued. A video
  already downloaded (its file there) isn't fetched again, and a finished
  download forgets the cached stream of its video, which plays from the
  file from then on (see spec/media's Phase 22 notes).
- App: rows, cards and the video page show where each video's download is
  (queued, a percent, downloaded, failed with a retry), from the app's
  `DownloadTracker` (the server's tasks and downloaded videos, then
  download events). Downloading answers with a toast ("Downloading “X” ·
  View downloads"). A video playlist's "Download all" and a channel tab's
  "Download all in this tab" ask to confirm how many first
  (`/download/confirm`, counting at most 500 of a tab; the counted ids are
  kept ten minutes for the confirmed download). The downloads page shows a
  finished task's size and a failed one's reason, and links Library →
  Videos (`/library-videos`, with a Downloaded tab), which the sidebar
  lists.

### Server and app wiring

- Features: `youtube` (in `all-sources`) in server, moosicbox,
  app/native(+bundled), app/state, and app/tauri; `youtube-api` (the
  `/youtube` routes) in server (in `app-apis`, which the bundled app uses)
  and moosicbox, like `tidal-api`/`qobuz-api`. The `yt*` features are
  removed.
- Startup (server `src/youtube.rs`): `YoutubeProfiles::for_data_dir` on the
  app's data directory (`~/.local/moosicbox/<app>`): the secret key is
  `YOUTUBE_SECRET_KEY`, else `youtube/secret.key` there (made `0600`), and
  managed yt-dlp goes under `youtube/yt-dlp`. A simulated server uses the
  variable or a key made for the run, and writes nothing.
  `YOUTUBE_INNERTUBE_URL` (`profiles::INNERTUBE_URL_ENV`, server-wide, not
  a config layer) points every profile's provider (and the server's browser
  detection's account lookup) at another InnerTube endpoint: a proxy, or the
  screenshot suite's stand-in YouTube. `YOUTUBE_OAUTH_URL`
  (`profiles::OAUTH_URL_ENV`) does the same for the phone sign-in's OAuth
  endpoints.
- Per profile (`profiles_event.rs`): `YoutubeProfiles::add` with the
  profile config file's `services.youtube` (a malformed file fails the
  profile, as a malformed global config fails the server), the provider
  (`.cached()`) into `MediaApis` as a video API, and its periodic sync;
  removing a profile removes it (stopping the sync). After each profile
  change, `apply_provisioning` runs in the background.
- The `/youtube` scope gets `YoutubeProfiles::api_state()` (the same
  sign-ins and providers); the status reports the profile provider's
  stream cache's outdated flag, and a new binary clears every provider's.
  OpenAPI nests `/youtube`.
- The native app registers the `Youtube` source, and its `youtube` feature
  turns on the secret and poll sign-in forms.

## Testing Strategy

- InnerTube parsers: golden JSON fixtures per endpoint and renderer variant
  (captured in Phase 0 into `packages/youtube/tests/fixtures/`, refreshed by
  its `capture.sh` and an `#[ignore]`d live-capture test)
- Format selection: table tests over captured yt-dlp `-J` fixtures
- Extractor: fake `YtDlpRunner` covering success, a missing binary, a timeout,
  "Sign in to confirm you're not a bot", age gating, and malformed JSON
- Provisioning: checksum mismatch is rejected, the swap is atomic, and
  auto-update interval logic runs under `switchy_time` simulation
- Playback (`tests/playback.rs`): a fake googlevideo (a local HTTP server
  answering ranges like googlevideo, scripted `403`s, every request
  recorded) behind the provider and the real `/files` routes: passthrough
  of itag 251/140 with client ranges, 10 MiB bounded upstream ranges, a
  `403` mid-stream (re-extract, resume at the byte offset), an outdated
  extractor, transcodes, and exact time seeks
- Downloads: the remux over the captured itag 251 (packets byte-identical,
  368 919 decoded frames, as FFmpeg) and synthetic `WebM`s (every lacing,
  unknown sizes, padding, malformed input); tags read back from Ogg Opus and
  M4A; `tests/download.rs` downloads itags 251 and 140 through the provider
  from the fake googlevideo (thumbnail included), directly and through the
  download queue, and checks the library video plays the file
- `#[ignore]`d live tests for manual and CI-nightly runs: `innertube_live`,
  `ytdlp_live`, `auth_live`, and the smoke tests (`tests/live_smoke.rs`):
  the provider as the server builds it (real InnerTube, yt-dlp from the
  `PATH`) searched, a channel browsed, and a video played through
  `/files/media` (the first 10 s decoded, a byte range, a time seek). The
  nightly `YouTube live` workflow runs them with the flake's pinned yt-dlp
  (`packages.yt-dlp`) and the latest release, and may fail (bot checks of
  the runners' addresses)

## Risks

- **YouTube changes and bot checks**: isolated behind the extractor trait, with
  yt-dlp upkeep and an auto-update option. Clear error surfaces in the UI.
- **Account bans with cookies or OAuth**: settings copy warns. Pacing and
  concurrency limits are configurable.
- **ToS**: personal-use self-hosted tool. No redistribution features.
- **Process spawn cost**: caching plus prefetch. A native extractor follows later.
