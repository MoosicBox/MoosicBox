# MoosicBox Media API

The registry of a profile's media sources. A source can offer music (a
`MusicApi`), video (a `VideoApi`), or both; `MediaApis` holds them side by
side.

- `MediaApis::resolve_source(&MediaRef, MediaQualityRequest)`: where an
  item's bytes come from, asking its source's API for its kind (a track's
  `MusicApi::media_source`, a video's `VideoApi::video_source`)
- `MediaApis::media_size`: the size of a resolved stream, the same way
- `MediaApis::search`: search every source that searches, music and video
- `MediaSource`: one source's APIs, with the auth and settings they share (a
  source offering both kinds signs in once)
- `profiles::PROFILES`: every profile's `MediaApis`; with the `api` feature,
  `MediaApis` is an Actix-Web extractor for the requesting profile's sources

## Installation

```toml
[dependencies]
moosicbox_media_api = { version = "0.5.0", features = ["api"] }
```

## Features

- `api` (default): the Actix-Web extractor
- `openapi` (default): `OpenAPI` schemas for the models it uses
- `test-utils`: `FakeMusicApi` and `FakeVideoApi` for tests of code built on
  `MediaApis`
- `fail-on-warnings`: deny warnings
