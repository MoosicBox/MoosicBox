# MoosicBox YouTube

The YouTube provider for MoosicBox: videos, channels, and playlists from
YouTube, played as audio.

## Overview

- **`API_SOURCE`**: the `Youtube` API source, shown as "YouTube"
- **Settings** (`YoutubeConfig`): auth mode, cookies, PO token, preferred
  audio format, yt-dlp provisioning, extraction limits, and request pacing.
  They layer the config file, the environment (`YOUTUBE_*` variables, see
  `moosicbox_youtube_models::config::env`), and the profile database, later
  layers winning field by field (`config::load_config`).
- **Persistence** (`db`): the `youtube_config` table holds a profile's
  settings, OAuth tokens, and InnerTube `visitorData`. Cookies and OAuth
  tokens are encrypted at rest (XChaCha20-Poly1305) with the server's secret
  key when it has one (`secrets`: `YOUTUBE_SECRET_KEY`, or a key file made
  on first use).
- **Auth modes** (`auth`, feature `db`): `YoutubeAuth` exposes the auth
  mode's shared `ApiAuth` (`moosicbox_api_auth`): the OAuth device flow
  (`Poll`, YouTube's TV sign-in, the primary one: the user opens
  `https://www.google.com/device?user_code=…` on their phone and approves;
  tokens are refreshed as they expire) while anonymous and in OAuth mode, a
  `Secret` form for a pasted `cookies.txt` in cookies mode (an uploaded one
  signs in from any mode), and none for cookies yt-dlp reads from a local
  browser (checked against yt-dlp's supported browsers and read once before
  it is saved). Signing out clears the profile's auth mode, cookies, and
  tokens. It is also the InnerTube client's `CredentialSource`: each request
  carries the jar's `SAPISIDHASH` or the OAuth bearer token, as the mode
  says. An OAuth token's account requests (liked videos, subscriptions,
  playlists) go through the `WEB` client, else the `TVHTML5` one when the
  web client rejects the token; the one that works is remembered per
  profile (`AuthStatus.accountClient`). yt-dlp can't use OAuth, so
  extraction stays anonymous in that mode: age-restricted videos need a
  browser's cookies.
- **Browser login detection** (`detect`, feature `detect`):
  `BrowserDetector` lists the browser profiles yt-dlp can read (Firefox's
  `profiles.ini` and profile directories, the Chromium browsers' `Local
  State`, Safari), has yt-dlp export each one's cookies, and classifies it
  signed in (an unexpired `SAPISID` and `__Secure-*PSID` session; YouTube's
  account menu names the account), signed out (no session, an expired one,
  or one YouTube rejects), or unreadable with the reason (Chrome's app-bound
  encryption on Windows, a keyring without the key, a locked database, no
  yt-dlp). `youtube_cookies` reads a signed-in profile's youtube.com
  cookies only, for a desktop app to upload to a remote server.
- **Session keep-alive and health** (`auth::session`): the cookies YouTube
  rotates (InnerTube `Set-Cookie` headers, and the jar yt-dlp rewrites after
  each run) are merged into the profile's live jar by name, domain, and
  path (expired ones delete), used at once, and saved 10 s later
  (`COOKIE_SAVE_DELAY`): a stored jar back into the profile database,
  encrypted; a cookie file back into the file. Jars from the config file,
  the environment, or a browser stay current in memory. A dead session (a
  signed-in request answered signed out or `LOGIN_REQUIRED`, yt-dlp saying
  the cookies are no longer valid, session cookies missing, expired, or
  cleared, an OAuth sign-in revoked or expired) flips the profile's
  `AuthHealth` to `NEEDS_RECONNECT` until a signed-in answer or a new
  sign-in; it is stored, reported in `AuthStatus.health`, and told to
  health listeners (the server broadcasts a `YOUTUBE_AUTH_HEALTH`
  websocket event). Requests are never quietly anonymous.
- **InnerTube client** (`innertube::InnerTubeClient`): YouTube's own JSON API
  as the web client calls it. Search (all, videos, channels, playlists,
  live), channel tabs, playlists, watch pages, player metadata, and a
  signed-in account's liked videos, Watch Later, subscriptions, and
  playlists. Continuation tokens page through `moosicbox_paging`; requests
  are paced and `429`s retried with backoff; a cookie jar signs requests
  with `SAPISIDHASH`; the session's `visitorData` is assigned by YouTube and
  persisted (`innertube::visitor`). `innertube::convert` maps the results
  onto `moosicbox_video_models`.

- **Streams** (`extract`): the `StreamExtractor` trait resolves a video id
  into its formats (`ExtractedVideo`, each format a
  `moosicbox_media_models::StreamFormat` with its URL, headers, size, and
  expiry). `extract::ytdlp::YtDlpExtractor` runs `yt-dlp -J` with a timeout
  and a bound on concurrent runs, passes cookies (a private temporary copy
  per run, or `--cookies-from-browser`), the PO token, and player clients,
  and classifies failures (`ExtractError`: not found, bot check, age
  restricted, unavailable, outdated, timeout, …). `extract::select_format`
  picks the format to play for a `MediaQualityRequest` and the preferred
  audio format, and `extract::StreamCache` keeps extractions until shortly
  before their URLs expire, re-extracting once on a googlevideo `403` before
  reporting the extractor outdated. The extractor's status reports yt-dlp's
  version and the JavaScript runtimes it finds (it needs one, normally Deno,
  for YouTube's challenges).

- **yt-dlp provisioning** (`extract::ytdlp::provision`): `YtDlpProvisioner`
  runs yt-dlp from the `PATH` (the Nix flake's devShells and server package
  put a current one there), an explicit path, or a managed install: the
  platform's standalone release binary downloaded into the data directory,
  verified against the release's `SHA2-256SUMS`, probed with `--version`,
  and swapped in atomically, with a background task checking for updates
  every update interval. The generic Linux builds don't run on NixOS; use
  the flake's yt-dlp there.

- **HTTP endpoints** (`api`, feature `api`): `GET /status` (extractor,
  provisioning, auth state, and sign-in health), `GET`/`PUT`/`DELETE /provisioning`,
  `POST /provisioning/update`, `GET`/`DELETE /auth`, `PUT /auth/mode`,
  `POST /auth/cookies` (upload a `cookies.txt`), `PUT /auth/browser-cookies`,
  `GET /auth/detected-browsers` (the server's browsers and whether each is
  signed in), and `POST /auth/use-browser` (sign in with one; these three
  only from the server's own machine), `POST /auth/device` (start a phone
  sign-in, the OAuth device flow, in any mode: the auth state's
  `deviceSignIn` carries the verification URL and the code until it is
  approved), `PUT /auth/po-token`, and
  `GET`/`POST /sync` (the account sync's state, and syncing now), over a
  `YoutubeApiState`. The auth state names the signed-in account (`account`:
  name, handle, avatar) when `YouTube`'s account menu does, asked once per
  sign-in through the profile's provider.

- **`VideoApi` provider** (`YoutubeVideoApi`, feature `video-api`): YouTube
  as a `moosicbox_video_api::VideoApi` source. Videos, channels, playlists,
  and search come from the InnerTube client; `video_source` resolves the
  video through the profile's `StreamCache` and maps the selected format to
  a `MediaStreamSource::RemoteUrl` with its headers and `expires_at`
  (`video_size` is the extraction's file size, else the server's); the
  user's videos, channels, and playlists are the library's YouTube items,
  added and removed through `moosicbox_library::video` and linked by their
  YouTube ids in `api_sources`. A signed-in account's subscriptions, liked
  videos, and playlists sync into the library when asked (`sync_account`,
  `POST /youtube/sync`) or every `syncIntervalSecs` in the background
  (`start_periodic_sync`); a later sync adds what is new, refreshes synced
  playlists, and removes what the account dropped. The provider's settings
  are the preferred audio format and the sync interval. `YoutubeVideoApis`
  holds each profile's provider for the `/youtube/sync` routes.

## Features

- `api`: the `/youtube` HTTP endpoints (enables `db`, `detect`,
  `video-api`, and `ytdlp`)
- `detect`: finding the local browsers signed in to YouTube (enables
  `ytdlp`)
- `db`: settings and credentials (encrypted at rest) in the profile
  database, and the auth modes
- `openapi`: `utoipa` schemas
- `video-api`: the `VideoApi` provider (`YoutubeVideoApi`), the library, and
  account sync (enables `db`)
- `ytdlp`: the yt-dlp stream extractor backend

## Installation

```toml
[dependencies]
moosicbox_youtube = { version = "0.5.0", features = ["db"] }
# The settings, status, and InnerTube types alone
moosicbox_youtube_models = { version = "0.5.0" }
```

A MoosicBox server gets the provider with its `youtube` feature (and the
`/youtube` endpoints with `youtube-api`, part of `app-apis`). The server needs
yt-dlp, see [yt-dlp](#yt-dlp).

## Usage

```rust,ignore
use moosicbox_youtube::{config::load_config, secrets::SecretKey};

// `db` is the profile's `LibraryDatabase`; `file` is the config file's
// `services.youtube` object, if any. The key opens stored cookies and tokens.
let key = SecretKey::from_env()?;
let config = load_config(&db, key.as_ref(), file).await?;
println!("yt-dlp: {}", config.ytdlp.kind());
```

```rust,ignore
use std::sync::Arc;

use moosicbox_youtube::innertube::{InnerTubeClient, visitor::LibraryVisitorDataStore};
use moosicbox_youtube_models::innertube::SearchFilter;

let client = InnerTubeClient::builder()
    .pacing(config.pacing)
    .visitor_store(Arc::new(LibraryVisitorDataStore::new(db.clone())))
    .build()?;

// The first 20 videos for "blender", fetching continuation pages as needed.
// The list's cursor is kept for 10 minutes: asking for the next 20 later
// continues from the last token instead of starting over.
let page = client.search_paged("blender", SearchFilter::Videos, 0, 20).await?;
for item in page.items() {
    println!("{}", item.id());
}
```

```rust,ignore
use std::sync::Arc;

use moosicbox_media_models::{AudioQualityTier, MediaQualityRequest};
use moosicbox_youtube::extract::{
    ExtractContext, StreamCache, select_format,
    ytdlp::{ProcessYtDlpRunner, YtDlpExtractor},
};

let extractor = YtDlpExtractor::with_config(
    Arc::new(ProcessYtDlpRunner::system()),
    &config.extraction,
);
let cache = StreamCache::new(Arc::new(extractor));

let video = cache
    .resolve("SkVqJ1SGeL0", &ExtractContext::from_config(&config))
    .await?;
let format = select_format(
    &video.formats,
    MediaQualityRequest::audio_only(AudioQualityTier::Highest),
    config.preferred_audio_format,
);
```

```rust,ignore
use std::sync::Arc;

use moosicbox_youtube::extract::ytdlp::{YtDlpExtractor, provision::YtDlpProvisioner};

// Managed binaries live under `<data dir>/youtube/yt-dlp/<channel>/`
let provisioner = YtDlpProvisioner::new(data_dir.join("youtube/yt-dlp"))?;
// Installs a managed binary if needed and starts its updater
provisioner.apply(&config.ytdlp).await?;
let extractor = YtDlpExtractor::with_config(provisioner.runner(&config.ytdlp), &config.extraction);
```

```rust,ignore
use std::sync::Arc;

use moosicbox_youtube::{YoutubeVideoApi, auth::YoutubeAuths, extract::StreamCache};

// The profile's sign-in, shared with the `/youtube` routes
let auth = auths.get(&profile, &db).await?;
let api = YoutubeVideoApi::builder(auth, Arc::new(StreamCache::new(extractor)))
    .build()
    .await?;
// Sync a signed-in account every `syncIntervalSecs`
api.start_periodic_sync();
let api = api.cached();
```

## Settings

Each profile has its own settings, merged from three layers (later layers
win field by field, and fields no layer sets take the defaults):

1. **The profile's config file**: `services.youtube` in the profile's
   `config.json5` (see `moosicbox_config`), in camelCase:

    ```json5
    {
        services: {
            youtube: {
                authMode: 'COOKIES',
                cookies: { type: 'FILE', path: '/secrets/youtube-cookies.txt' },
                preferredAudioFormat: 'OPUS',
                ytdlp: { type: 'MANAGED', channel: 'STABLE' },
                syncIntervalSecs: 21600,
            },
        },
    }
    ```

2. **The environment**: the server's `YOUTUBE_*` variables, a default for
   every profile. An empty variable counts as unset.
3. **The profile database**: what the app's settings and the `/youtube`
   endpoints save. A malformed value in any layer is an error that names the
   setting.

| Setting (config file)      | Environment                                | Values                                                                           | Default                 | App                                               |
| -------------------------- | ------------------------------------------ | -------------------------------------------------------------------------------- | ----------------------- | ------------------------------------------------- |
| `authMode`                 | `YOUTUBE_AUTH_MODE`                        | `ANONYMOUS`, `COOKIES`, `BROWSER_COOKIES`, `OAUTH` (the TV device flow)          | follows `cookies`       | YouTube: Sign-in                                  |
| `cookies`                  | `YOUTUBE_COOKIES` (a jar's text)           | `{type: 'NETSCAPE', contents}`                                                   | none                    | Music services (paste), YouTube: Sign-in (upload) |
|                            | `YOUTUBE_COOKIES_FILE` (a path)            | `{type: 'FILE', path}`: a Netscape `cookies.txt` on the server                   |                         | -                                                 |
|                            | `YOUTUBE_COOKIES_FROM_BROWSER`             | `{type: 'BROWSER', browser: 'BROWSER[+KEYRING][:PROFILE][::CONTAINER]'}`         |                         | YouTube: Sign-in                                  |
| `poToken`                  | `YOUTUBE_PO_TOKEN`                         | `NONE`, `STATIC:<token>`, `PROVIDER_URL:<url>`                                   | `NONE`                  | YouTube: PO token                                 |
| `preferredAudioFormat`     | `YOUTUBE_PREFERRED_AUDIO_FORMAT`           | `AUTO` (Opus), `OPUS` (itag 251, `WebM`), `AAC` (itag 140, MP4)                  | `AUTO`                  | Music services: YouTube                           |
| `ytdlp`                    | `YOUTUBE_YTDLP`                            | `{type: 'SYSTEM'}`, `{type: 'PATH', path}`, `{type: 'MANAGED', ...}`             | `SYSTEM`                | YouTube: yt-dlp                                   |
|                            | `YOUTUBE_YTDLP_PATH`                       | the binary, for `PATH` (setting it alone means `PATH`)                           |                         |                                                   |
|                            | `YOUTUBE_YTDLP_CHANNEL`                    | `STABLE` or `NIGHTLY`, for `MANAGED` (`channel`)                                 | `STABLE`                |                                                   |
|                            | `YOUTUBE_YTDLP_AUTO_UPDATE`                | `true`/`false`, `1`/`0`, `yes`/`no`, for `MANAGED` (`autoUpdate`)                | `true`                  |                                                   |
|                            | `YOUTUBE_YTDLP_UPDATE_INTERVAL_SECS`       | seconds between update checks, at least 60, for `MANAGED` (`updateIntervalSecs`) | `86400`                 |                                                   |
| `extractTimeoutSecs`       | `YOUTUBE_EXTRACT_TIMEOUT_SECS`             | seconds one yt-dlp extraction may run                                            | `60`                    | -                                                 |
| `maxConcurrentExtractions` | `YOUTUBE_MAX_CONCURRENT_EXTRACTIONS`       | yt-dlp extractions at once                                                       | `2`                     | -                                                 |
| `playerClients`            | `YOUTUBE_PLAYER_CLIENTS` (comma-separated) | yt-dlp `player_client`s to try, in order                                         | yt-dlp's own            | -                                                 |
| `minRequestIntervalMs`     | `YOUTUBE_MIN_REQUEST_INTERVAL_MS`          | milliseconds between two InnerTube requests, at least                            | `100`                   | -                                                 |
| `maxRetries`               | `YOUTUBE_MAX_RETRIES`                      | retries of a rate-limited (`429`) InnerTube request, with backoff                | `3`                     | -                                                 |
| `syncIntervalSecs`         | `YOUTUBE_SYNC_INTERVAL_SECS`               | seconds between syncs of a signed-in account's library, at least 300             | unset (sync when asked) | Music services: YouTube                           |

Only one of the three cookie variables can be set. With no `authMode`, a jar means
`COOKIES`, a browser `BROWSER_COOKIES`, and none `ANONYMOUS`; `COOKIES` and
`BROWSER_COOKIES` need a matching cookie source. In the native app, the
**Music services** settings hold YouTube's preferred audio format and sync
interval; the **YouTube** section under them holds the sign-in, top to
bottom: that signing in is optional (search, browse, and play work without
an account), why it needs a reconnect when it does, the signed-in account
(avatar, name or handle, how it signed in, and "Sign out"), and, when not
signed in or reconnecting, "Sign in with your phone" (a QR code of the
verification page with the code filled in, the code in text, and its
status) and the browsers signed in to YouTube as one-click buttons (the
server's browsers when it is on the same machine, else the desktop app's
own, whose youtube.com cookies it uploads). Then the account sync, whether
yt-dlp runs, and "Advanced": the auth mode, a pasted or uploaded
`cookies.txt`, a browser named by hand (only for a server on the same
machine), the PO token, and where yt-dlp comes from. When the sign-in
stops working, a banner across the app leads to it. Over HTTP the same
settings are `PUT /youtube/auth/mode`, `POST /youtube/auth/cookies`,
`PUT /youtube/auth/browser-cookies`, `POST /youtube/auth/device`,
`GET /youtube/auth/detected-browsers`, `POST /youtube/auth/use-browser`,
`PUT /youtube/auth/po-token`, `PUT /youtube/provisioning`, and the source's
settings (`GET /media-api`, `POST /media-api/settings`); `GET /youtube/status`
reports the merged result without cookies or tokens.

### Server-wide variables

| Variable                | Meaning                                                                                                                                                                                                                                                                 |
| ----------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `YOUTUBE_SECRET_KEY`    | The key that encrypts stored cookies and OAuth tokens: 64 hex digits or the base64 of 32 bytes. Unset, the server makes one in `<data dir>/youtube/secret.key` (readable by its owner only). Values stored before there was a key are encrypted when the profile loads. |
| `YOUTUBE_INNERTUBE_URL` | Another InnerTube endpoint for every profile (default `https://www.youtube.com/youtubei/v1`): a proxy, or a stand-in serving recorded responses (the screenshot tests' `fake_youtube.py`).                                                                              |
| `YOUTUBE_OAUTH_URL`     | Another base URL for the phone sign-in's OAuth device flow (default `https://www.youtube.com/o/oauth2`): a proxy, or a stand-in (the screenshot tests' `fake_youtube.py`).                                                                                              |

### yt-dlp

Streams come from [yt-dlp](https://github.com/yt-dlp/yt-dlp), which needs a
JavaScript runtime (normally [Deno](https://deno.com)) for YouTube's
signature and `n` challenges, and has to be recent: YouTube changes, and an
old yt-dlp extracts URLs that googlevideo cuts off.

- **`SYSTEM`** (default): `yt-dlp` on the server's `PATH`. The Nix flake's
  devShells and its server package (`nix build`) put the flake's pinned
  yt-dlp, wrapped with Deno, there; elsewhere install it with
  `pipx install 'yt-dlp[default]'` (or your package manager) and Deno.
- **`PATH`**: a binary you name.
- **`MANAGED`**: the server downloads the platform's standalone release into
  `<data dir>/youtube/yt-dlp/<channel>/`, verifies it against the release's
  `SHA2-256SUMS`, checks it runs, swaps it in atomically, and (with
  `autoUpdate`) checks for a new release every `updateIntervalSecs`.
  `POST /youtube/provisioning/update` (the app's "Update now") checks now.
  The standalone binaries bundle Python but not Deno.

## Troubleshooting

The YouTube settings section (or `GET /youtube/status`) shows which yt-dlp
runs, its version, the JavaScript runtimes it found, whether it looks
outdated, and how requests sign in. Playback errors name the cause.

- **"YouTube asked to confirm this isn't a bot"**: YouTube wants proof the
  requests come from a person, which it asks often of data-center and VPN
  addresses and of many requests from one address. Sign in with cookies
  (`COOKIES`: export `cookies.txt` for youtube.com from a browser that is
  signed in, with an extension such as "Get cookies.txt LOCALLY", then paste
  or upload it; or `BROWSER_COOKIES` when the server shares the machine with
  that browser), configure a PO token (below), or play from another address.
  A throwaway account is safer: YouTube can restrict accounts used this way.
- **PO tokens**: some clients' streams need a proof-of-origin token, without
  which yt-dlp falls back to clients that don't or googlevideo refuses the
  URLs. `PROVIDER_URL:<url>` points yt-dlp at a running
  [bgutil-ytdlp-pot-provider](https://github.com/Brainicism/bgutil-ytdlp-pot-provider)
  HTTP server (its yt-dlp plugin has to be installed where yt-dlp is);
  `STATIC:<token>` passes a token you got yourself (a bare token is used for
  `web.gvs`, or give its context, e.g. `mweb.gvs+TOKEN`). Tokens are bound
  to the session that made them: pair a static token with that session's
  cookies. Tokens can't contain whitespace, `;`, `,`, or `:`.
- **"The stream extractor is possibly outdated"** (the status shows
  `outdated`): yt-dlp failed YouTube's challenges, or googlevideo refused
  (`403`) a URL even after a fresh extraction. Update yt-dlp: with `MANAGED`
  press "Update now" (or wait for the auto-update; the `NIGHTLY` channel
  gets fixes first), with `SYSTEM` update the package (in the Nix flake, move
  the `nixpkgs-ytdlp` input). The flag clears when a new binary is
  provisioned.
- **No JavaScript runtime** (the status lists none): install Deno where
  yt-dlp can find it. Without one most videos have no playable format.
- **"The stream extractor 'yt-dlp' is not installed"**: put yt-dlp on the
  `PATH`, name it with `PATH`, or switch to `MANAGED`. On NixOS the generic
  Linux release can't run (no FHS loader): use the flake's yt-dlp.
- **"This YouTube video is age restricted"** or members-only: sign in with
  an account that may watch it.
- **"YouTube rate limited the extraction"**, or InnerTube `429`s: lower
  `maxConcurrentExtractions`, raise `minRequestIntervalMs`, and wait.
- **"Needs reconnect"** (`auth.health` is `NEEDS_RECONNECT`; liked videos
  and subscriptions stop syncing): the session died. Its `reason` says how:
  `SIGNED_OUT` or `LOGIN_REQUIRED` (YouTube answered a signed-in request as
  signed out), `EXTRACTOR_SIGNED_OUT` (yt-dlp said the cookies are no longer
  valid), `SESSION_COOKIES_MISSING` or `SESSION_COOKIES_EXPIRED` (the jar
  lost or outlived its session cookies), `TOKEN_REVOKED` or `TOKEN_EXPIRED`
  (OAuth). The server keeps a signed-in jar's rotated cookies, but a browser
  that keeps using the same session (or signs out of it) still ends it:
  export the cookies again from a fresh private window that you then close,
  or sign in again another way. The prompt clears on the next signed-in
  answer or sign-in.
- **OAuth sign-in fails, or "Google refused to renew the YouTube sign-in"**:
  Google may refuse the TV client's device flow or its token renewal. Sign
  in with your phone again, or use cookies.
- **"youtube_config.… doesn't decrypt with the server's secret key"** (or
  "… is encrypted, but the server has no secret key") after moving the
  server: stored cookies and tokens were encrypted with another
  `YOUTUBE_SECRET_KEY` or key file. Restore the key, or sign out and in
  again.
- **Extractions time out**: an extraction normally takes 2–4 s (it runs
  YouTube's challenges in Deno); raise `extractTimeoutSecs` on slow machines
  or networks.

## Testing

`cargo test -p moosicbox_youtube --all-features` runs everything against
fakes: captured InnerTube and yt-dlp fixtures (`tests/fixtures/`, refreshed by
their `capture.sh`), a fake googlevideo, and scripted extractors.

The live tests are ignored by default; they need the network, YouTube, and a
current yt-dlp with a JavaScript runtime on the `PATH` (`nix develop` has
one):

```sh
cargo test -p moosicbox_youtube --all-features \
    --test innertube_live --test ytdlp_live --test auth_live --test detect_live \
    --test live_smoke -- --ignored
```

- `innertube_live`: search paging and `visitorData`, channel tabs and
  playlists, watch pages, and that account feeds need a sign-in
- `ytdlp_live`: an extraction googlevideo serves, error classification, and a
  managed install from the real GitHub release
- `auth_live`: the OAuth device flow's endpoints, yt-dlp exporting a
  browser profile's cookies, and a made-up session YouTube clears through
  yt-dlp (its rewritten jar merged and saved, the profile needing a
  reconnect)
- `detect_live`: the real yt-dlp reading throwaway Firefox profiles (signed
  out, never signed in, and a made-up session YouTube's account menu
  rejects), and this machine's own browsers (printed, read only; never a
  cookie)
- `live_smoke`: the provider as the server builds it, searched, a channel
  browsed, and a video played through `/files/media` (the first 10 s decoded,
  a byte range from the middle, and a time seek to the last 10 s)

The `YouTube live` workflow (`.github/workflows/youtube-live.yml`) runs them
nightly with the flake's yt-dlp and with the latest release, and is allowed
to fail: GitHub's runners are often bot-checked.
