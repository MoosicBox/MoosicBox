# YouTube Provider - Preamble

MoosicBox has no working YouTube support. `packages/yt` is a copy of the Tidal
provider pointed at stubbed `music.youtube.com/youtubei/v1/` URLs. Its device
OAuth uses Tidal scopes and fields, its DB code and migration disagree on
columns, login isn't wired (`.without_auth()`), and stream URLs are never
resolved. Nothing in the workspace can decipher YouTube stream signatures,
handle PO tokens, or run YouTube's player JS.

This specification adds a **YouTube (video) provider**, `moosicbox_youtube`,
that implements the new `VideoApi` from `spec/media/`:

- **Native Rust InnerTube client** for search, channel, and playlist browsing,
  video metadata, and account library sync
- **Pluggable `StreamExtractor`** for playable stream URLs. The first backend
  is **yt-dlp**, with configurable provisioning: PATH, explicit path, Nix, or
  a managed download with optional auto-update. A native Rust extractor can
  follow later behind the same trait.
- **Configurable auth**: anonymous, cookies (pasted or uploaded cookies.txt,
  or yt-dlp `--cookies-from-browser`), and an opt-in OAuth device flow, plus
  optional PO-token provider settings

The broken `packages/yt` is deleted. Its eventual replacement, a YouTube Music
mode that implements `MusicApi` with real albums and tracks through the
`WEB_REMIX` client, will live in the same crate on top of the shared InnerTube
core, as a second `ApiSource`. That work is out of scope here.

The first shippable milestone is **audio-only presentation**:

- Search videos, channels, and playlists
- Browse channels (uploads, playlists) and playlists
- Play audio, proxied and optionally transcoded by the server
- Add videos, channels, and playlists to the library and favorites, and sync
  likes, subscriptions, and playlists when signed in
- Download, using audio-only extraction for now

Everything is modeled as video (`Video`, `Channel`, `VideoPlaylist`) so video
playback can be turned on later without remodeling.

## Prerequisites

- `spec/media/` Phases 1–6 complete (`MediaItem`, `VideoApi`, `MediaApis`,
  `StreamFormat`, `/files/media`, library video tables, shared auth with the
  secret/form kind)
- Follow MoosicBox coding conventions (BTreeMap/BTreeSet, workspace
  dependencies, `fail-on-warnings`, clippy pedantic/nursery, `_models` pattern)
- HTTP through `switchy_http`, time through `switchy_time`, async through
  `switchy_async`

## Context

- Specs use checkboxes (`- [ ]`) to track progress
- Four-phase workflow: preliminary check → deep analysis → execution → verification
- NO COMPROMISES - halt on any deviation from spec
    - Includes comprehensive test coverage for all business logic
    - Tests must be written alongside implementation, not deferred
    - Both success and failure paths must be tested
- Living documents that evolve during implementation
- After completing a checkbox, 'check' it and add details under it regarding the file/location updated as PROOF
