-- Queues, playlists, likes, and history hold media items (tracks and videos), stored as
-- tagged `ApiMediaItem` JSON. Each row was an `ApiTrack`, and an `ApiTrack` is an item
-- once it is tagged: `{"type":"TRACK",` followed by the same fields. The rewrite is
-- textual so it needs no registered sources to parse the stored JSON.
--
-- `session_playlist_tracks` rows without `data` (library track ids written by
-- `create_session`, whose `type` is the old 'LIBRARY' default) were never read back,
-- so they are dropped. The tables are renamed in place so their id sequences carry on.

DELETE FROM session_playlist_tracks
WHERE data IS NULL OR track_id IS NULL OR ltrim(data) NOT LIKE '{%';
ALTER TABLE session_playlist_tracks RENAME TO session_playlist_items;
ALTER TABLE session_playlist_items RENAME COLUMN track_id TO media_id;
ALTER TABLE session_playlist_items RENAME COLUMN "type" TO api_source;
ALTER TABLE session_playlist_items ADD COLUMN media_type VARCHAR(16) NOT NULL DEFAULT 'TRACK';
ALTER TABLE session_playlist_items ALTER COLUMN media_type DROP DEFAULT;
ALTER TABLE session_playlist_items ALTER COLUMN api_source DROP DEFAULT;
ALTER TABLE session_playlist_items ALTER COLUMN media_id TYPE TEXT;
ALTER TABLE session_playlist_items ALTER COLUMN media_id SET NOT NULL;
ALTER TABLE session_playlist_items ALTER COLUMN data SET NOT NULL;
UPDATE session_playlist_items SET api_source = 'Library' WHERE api_source = 'LIBRARY';
UPDATE session_playlist_items
SET data = CASE
    WHEN ltrim(data) = '{}' THEN '{"type":"TRACK"}'
    ELSE '{"type":"TRACK",' || substr(ltrim(data), 2)
END;
CREATE INDEX ix_session_playlist_items_playlist ON session_playlist_items(session_playlist_id, id);

DELETE FROM playlist_tracks WHERE ltrim(data) NOT LIKE '{%';
ALTER TABLE playlist_tracks RENAME TO playlist_items;
ALTER TABLE playlist_items RENAME COLUMN track_id TO media_id;
ALTER TABLE playlist_items RENAME COLUMN "type" TO api_source;
ALTER TABLE playlist_items ADD COLUMN media_type VARCHAR(16) NOT NULL DEFAULT 'TRACK';
ALTER TABLE playlist_items ALTER COLUMN media_type DROP DEFAULT;
UPDATE playlist_items
SET data = CASE
    WHEN ltrim(data) = '{}' THEN '{"type":"TRACK"}'
    ELSE '{"type":"TRACK",' || substr(ltrim(data), 2)
END;
ALTER INDEX ix_playlist_tracks_playlist RENAME TO ix_playlist_items_playlist;

DELETE FROM liked_tracks WHERE ltrim(data) NOT LIKE '{%';
DROP INDEX ux_liked_tracks;
ALTER TABLE liked_tracks RENAME TO liked_items;
ALTER TABLE liked_items RENAME COLUMN track_id TO media_id;
ALTER TABLE liked_items RENAME COLUMN "type" TO api_source;
ALTER TABLE liked_items ADD COLUMN media_type VARCHAR(16) NOT NULL DEFAULT 'TRACK';
ALTER TABLE liked_items ALTER COLUMN media_type DROP DEFAULT;
UPDATE liked_items
SET data = CASE
    WHEN ltrim(data) = '{}' THEN '{"type":"TRACK"}'
    ELSE '{"type":"TRACK",' || substr(ltrim(data), 2)
END;
CREATE UNIQUE INDEX ux_liked_items ON liked_items(api_source, media_type, media_id);

DELETE FROM play_history WHERE ltrim(data) NOT LIKE '{%';
ALTER TABLE play_history RENAME COLUMN track_id TO media_id;
ALTER TABLE play_history RENAME COLUMN "type" TO api_source;
ALTER TABLE play_history ADD COLUMN media_type VARCHAR(16) NOT NULL DEFAULT 'TRACK';
ALTER TABLE play_history ALTER COLUMN media_type DROP DEFAULT;
UPDATE play_history
SET data = CASE
    WHEN ltrim(data) = '{}' THEN '{"type":"TRACK"}'
    ELSE '{"type":"TRACK",' || substr(ltrim(data), 2)
END;

-- A shuffled session remembers its unshuffled order: `{"trackId":<id>,"apiSource":<source>}`
-- becomes the item's `MediaRef`, `{"kind":"TRACK","id":<id>,"origin":<origin>}`, where the
-- library's origin is `LOCAL` and another source's is `API:<source>`.
UPDATE sessions
SET shuffle = replace(
    replace(
        replace(shuffle, '"trackId":', '"kind":"TRACK","id":'),
        '"apiSource":"Library"',
        '"origin":"LOCAL"'
    ),
    '"apiSource":"',
    '"origin":"API:'
)
WHERE shuffle IS NOT NULL;

-- An end-of-track sleep timer waits for the item it was set on, keyed by its `MediaRef`
-- (`TRACK:LOCAL:<id>`, `TRACK:API:<source>:<id>`) instead of `<source>:<id>`.
ALTER TABLE session_schedules RENAME COLUMN track TO media;
UPDATE session_schedules
SET media = CASE
    WHEN media LIKE 'Library:%' THEN 'TRACK:LOCAL:' || substr(media, 9)
    ELSE 'TRACK:API:' || media
END
WHERE media IS NOT NULL;
