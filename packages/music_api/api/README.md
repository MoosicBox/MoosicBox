# MoosicBox Music API API

The HTTP endpoints only music sources have, under `/music-api`.

Listing sources, signing in and out, settings, and search are shared with
video sources and live under `/media-api` (`moosicbox_media_api_api`).

## Endpoints

- `POST /music-api/scan?apiSource=<source>`: scan a music source's library,
  answering with the source as `GET /media-api` lists it
- `POST /music-api/scan-origins?apiSource=<source>`: enable a source as a scan
  origin, answering the same way
- `GET /music-api/new-releases?apiSource=<source>&offset=&limit=`: the albums
  a music source features as new releases
- `GET /music-api/lyrics?trackId=<id>&source=<source>`: a track's lyrics,
  plain or time-synced (404 when it has none)

Every endpoint reads the profile's sources from
`moosicbox_media_api::profiles::PROFILES`.

## Installation

```toml
[dependencies]
moosicbox_music_api_api = { version = "0.5.0", features = ["api"] }
```

## Usage

```rust,ignore
use actix_web::{App, HttpServer, web};
use moosicbox_music_api_api::api::bind_services;

HttpServer::new(|| App::new().service(bind_services(web::scope("/music-api"))))
    .bind("127.0.0.1:8080")?
    .run()
    .await
```

## Features

- `api` (default): the Actix-Web endpoints
- `db` (default): database support in the music models
- `openapi` (default): `OpenAPI` schemas
- `fail-on-warnings`: deny warnings
