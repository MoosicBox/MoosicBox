# Legacy wire and DB fixtures

Captured in spec/media Phase 0, before the media model existed, at commit
`e9b95348d`. They are what the server wrote and sent for three queued tracks
(a library track, a Tidal track, and a Qobuz track with a string album id), so
the Phase 5 migrations and the hard-break wire changes can be tested against
real data. They are inputs: don't regenerate them from newer code.

## How they were captured

Throwaway tests (not committed) ran the real code paths against an in-memory
SQLite library database migrated with `moosicbox_schema::migrate_library_sqlite`:

* `moosicbox_session`: `create_session`, then `update_session` with the three
  tracks as the playlist and `playing` at position 1, then position 0. That
  wrote `session_playlist_tracks` and two `play_history` rows. One legacy row
  was inserted the way `session::db::create_session` inserts library track ids
  (only `session_playlist_id` and `track_id`; `type` takes its default and
  `data` is NULL).
* `moosicbox_playlist`: `create_playlist` with the three tracks, then
  `like_track` for each in reverse.
* `moosicbox_ws`: the session JSON wrapped in `InboundPayload::UpdateSession`,
  `OutboundPayload::SessionUpdated`, and `OutboundPayload::Sessions`.
* `moosicbox_files`: `TrackInfo::from(Track::from(api_track))` for
  `/files/track/info` and `/files/tracks/info`.

The JSON was written with `serde_json::to_string_pretty` of a `serde_json::Value`,
so object keys are sorted; the `data` column strings are byte-for-byte what was
stored, field order included.

## Files

### `wire/`

* `api_tracks.json`: the three `ApiTrack`s
* `update_session.json`, `api_update_session.json`: the session update
  (`UpdateSession`, and its `ApiUpdateSession` form)
* `ws_inbound_update_session.json`: the WS `UPDATE_SESSION` message
* `ws_outbound_session_updated.json`: the WS `SESSION_UPDATED` message
* `ws_outbound_sessions.json`: the WS `SESSIONS` message
* `api_sessions.json`: `ApiSession[]`, as `GET /session/sessions` returns it
* `play_history.json`: `ApiPlayedTrack[]` (`GET /session/play-history`)
* `api_playlist.json`, `playlist_tracks.json`: `ApiPlaylist` and its tracks
* `files_track_info.json`, `files_tracks_info.json`: `/files/track/info` and
  `/files/tracks/info` bodies

### `db/`

Each file is `{"table": ..., "rows": [{column: value, ...}]}` with every column
of every row (`DatabaseValue` strings, integers, reals, and NULLs as JSON):

* `session_playlist_tracks.json`: three tracks plus the legacy NULL-`data` row
  (`type` `LIBRARY`)
* `play_history.json`
* `playlists.json`, `playlist_tracks.json`
* `liked_tracks.json`

Timestamps (`played_at`, `created`, `updated`) are the capture time. Postgres
stores the same `data` strings; its timestamp columns are `TIMESTAMP`.
