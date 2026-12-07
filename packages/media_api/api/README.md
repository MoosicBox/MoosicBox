# MoosicBox Media API API

The HTTP API for MoosicBox media sources, music and video alike, under
`/media-api`.

## Endpoints

- `GET /media-api?offset=&limit=`: the profile's sources (`ApiMediaApi`):
  the kinds each offers (`TRACK`, `VIDEO`), sign-in state and method, account,
  settings, and what it supports
- `POST /media-api/auth?apiSource=<source>`: sign in, with a form whose
  `type` names the method:
    - `username-password` (`username`, `password`)
    - `poll`: start a device approval; `pasted-url` (`url`) finishes one
    - `secret`: a filled-in secret form, each value by field name (such as a
      pasted cookies file). Values that don't fit the form are a 400.
- `DELETE /media-api/auth?apiSource=<source>`: sign out
- `POST /media-api/settings?apiSource=<source>`: save settings, by name
- `GET /media-api/search?query=&apiSource=&offset=&limit=`: search every
  source that searches (or the comma-separated `apiSource`s), music and
  video; results are grouped by source

A secret sign-in method lists its fields:

```json
{"Secret": {"instructions": "Paste a cookies.txt", "fields": [
  {"name": "cookies", "label": "Cookies", "multiline": true, "secret": true, "required": true}
]}}
```

## Installation

```toml
[dependencies]
moosicbox_media_api_api = { version = "0.5.0", features = ["api", "all-auth"] }
```

## Features

- `api` (default): the Actix-Web endpoints
- `openapi` (default): `OpenAPI` schemas
- `all-auth` (default): `auth-poll`, `auth-secret`, and
  `auth-username-password`, each enabling that sign-in method
- `fail-on-warnings`: deny warnings
