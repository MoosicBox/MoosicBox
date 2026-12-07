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
  mode's shared `ApiAuth` (`moosicbox_api_auth`): a `Secret` form for a
  pasted `cookies.txt` while anonymous or in cookies mode, the experimental
  OAuth device flow (`Poll`, YouTube's TV sign-in, tokens refreshed as they
  expire), and none for cookies yt-dlp reads from a local browser (checked
  against yt-dlp's supported browsers and read once before it is saved).
  Signing out clears the profile's auth mode, cookies, and tokens. It is
  also the InnerTube client's `CredentialSource`: each request carries the
  jar's `SAPISIDHASH` or the OAuth bearer token, as the mode says.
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
  provisioning, and auth state), `GET`/`PUT`/`DELETE /provisioning`,
  `POST /provisioning/update`, `GET`/`DELETE /auth`, `PUT /auth/mode`,
  `POST /auth/cookies` (upload a `cookies.txt`), `PUT /auth/browser-cookies`
  (only from the server's own machine), `PUT /auth/po-token`, and
  `GET`/`POST /sync` (the account sync's state, and syncing now), over a
  `YoutubeApiState`.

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

- `api`: the `/youtube` HTTP endpoints (enables `db`, `video-api`, and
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
```

## Usage

```rust,ignore
use moosicbox_youtube::config::load_config;

// `db` is the profile's `LibraryDatabase`; `file` is the config file's
// `services.youtube` object, if any
let config = load_config(&db, file).await?;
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

// The first 20 videos for "blender", fetching continuation pages as needed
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

The live tests run against YouTube (the yt-dlp ones need a current yt-dlp
with a JavaScript runtime on the `PATH`):
`cargo test -p moosicbox_youtube --test innertube_live --test ytdlp_live -- --ignored`.
