# Media Model - Preamble

MoosicBox models everything playable as a music `Track`: it requires an album,
carries only audio stream properties (`AudioFormat`, bit depth, sample rate,
channels), and every playback path (queue, session, playlists, history, player,
`/files/track`, downloader, UPnP, tunnel, websocket) is typed and serialized as
`Track`/`ApiTrack`. There's no way to represent a YouTube video, a podcast
episode, or a movie without forcing it into a fake album. The `TrackSource`
stream description can't express a container that holds video, and the
source-quality enum (`TrackAudioQuality`) is named after FLAC tiers.

This specification introduces a **media layer above `Track`**. `Track` stays
music-shaped and unchanged in meaning. A new `Video` type, with `Channel` and
`VideoPlaylist`, models video catalogs. A tagged `MediaItem` enum
(`Track | Video`, extensible later to `Episode`, `Movie`, and so on) is what
everything playable flows through. Stream descriptions become container-aware:
a container plus an audio codec plus an optional video codec. Provider traits
split into `MusicApi` (music catalogs, unchanged in spirit) and a new
`VideoApi`, under one `MediaApis` registry.

The change is a **hard break** on the wire and in the DB. Stored queue,
playlist, liked, and history JSON is migrated to tagged `MediaItem` JSON. HTTP,
WS, and tunnel APIs switch from `track*` to `media*` names. Every in-repo client
(native hyperchad app, Tauri app, UPnP, tunnel, CLI) is updated in the same
series. No deprecated aliases are kept.

**Display stays audio-only in this spec.** Video items render like tracks,
with the thumbnail as artwork and the channel shown as the artist. The player
demuxes the audio track out of video containers. Video decoding and rendering
are a later spec, and nothing here may block them.

This spec is a prerequisite of `spec/youtube/`.

## Prerequisites

- Follow MoosicBox coding conventions (BTreeMap/BTreeSet, workspace dependencies,
  `fail-on-warnings`, clippy pedantic/nursery, `_models` pattern)
- The audio pipeline spec (`spec/audio-pipeline/`) is complete. This spec builds
  on `moosicbox_audio_pipeline` nodes rather than legacy decode loops.

## Context

- Specs use checkboxes (`- [ ]`) to track progress
- Four-phase workflow: preliminary check → deep analysis → execution → verification
- NO COMPROMISES - halt on any deviation from spec
    - Includes comprehensive test coverage for all business logic
    - Tests must be written alongside implementation, not deferred
    - Both success and failure paths must be tested
- Living documents that evolve during implementation
- After completing a checkbox, 'check' it and add details under it regarding the file/location updated as PROOF
