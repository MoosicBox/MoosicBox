-- Back to track rows: only tracks are kept (the old tables can't hold videos), and their
-- `data` loses the `{"type":"TRACK",` tag.

DELETE FROM session_playlist_items
WHERE media_type <> 'TRACK' OR data NOT LIKE '{"type":"TRACK"%';
UPDATE session_playlist_items
SET data = CASE
    WHEN data = '{"type":"TRACK"}' THEN '{}'
    ELSE '{' || substr(data, length('{"type":"TRACK",') + 1)
END;
DROP INDEX ix_session_playlist_items_playlist;
ALTER TABLE session_playlist_items DROP COLUMN media_type;
ALTER TABLE session_playlist_items ALTER COLUMN data DROP NOT NULL;
ALTER TABLE session_playlist_items ALTER COLUMN media_id DROP NOT NULL;
ALTER TABLE session_playlist_items ALTER COLUMN media_id TYPE VARCHAR(64);
ALTER TABLE session_playlist_items ALTER COLUMN api_source SET DEFAULT 'LIBRARY';
ALTER TABLE session_playlist_items RENAME COLUMN api_source TO "type";
ALTER TABLE session_playlist_items RENAME COLUMN media_id TO track_id;
ALTER TABLE session_playlist_items RENAME TO session_playlist_tracks;

DELETE FROM playlist_items WHERE media_type <> 'TRACK' OR data NOT LIKE '{"type":"TRACK"%';
UPDATE playlist_items
SET data = CASE
    WHEN data = '{"type":"TRACK"}' THEN '{}'
    ELSE '{' || substr(data, length('{"type":"TRACK",') + 1)
END;
ALTER TABLE playlist_items DROP COLUMN media_type;
ALTER TABLE playlist_items RENAME COLUMN api_source TO "type";
ALTER TABLE playlist_items RENAME COLUMN media_id TO track_id;
ALTER TABLE playlist_items RENAME TO playlist_tracks;
ALTER INDEX ix_playlist_items_playlist RENAME TO ix_playlist_tracks_playlist;

DELETE FROM liked_items WHERE media_type <> 'TRACK' OR data NOT LIKE '{"type":"TRACK"%';
UPDATE liked_items
SET data = CASE
    WHEN data = '{"type":"TRACK"}' THEN '{}'
    ELSE '{' || substr(data, length('{"type":"TRACK",') + 1)
END;
DROP INDEX ux_liked_items;
ALTER TABLE liked_items DROP COLUMN media_type;
ALTER TABLE liked_items RENAME COLUMN api_source TO "type";
ALTER TABLE liked_items RENAME COLUMN media_id TO track_id;
ALTER TABLE liked_items RENAME TO liked_tracks;
CREATE UNIQUE INDEX ux_liked_tracks ON liked_tracks("type", "track_id");

DELETE FROM play_history WHERE media_type <> 'TRACK' OR data NOT LIKE '{"type":"TRACK"%';
UPDATE play_history
SET data = CASE
    WHEN data = '{"type":"TRACK"}' THEN '{}'
    ELSE '{' || substr(data, length('{"type":"TRACK",') + 1)
END;
ALTER TABLE play_history DROP COLUMN media_type;
ALTER TABLE play_history RENAME COLUMN api_source TO "type";
ALTER TABLE play_history RENAME COLUMN media_id TO track_id;

-- A shuffle order with a video in it can't be told as tracks: it is dropped (shuffle off).
UPDATE sessions SET shuffle = NULL WHERE shuffle LIKE '%"kind":"VIDEO"%';
UPDATE sessions
SET shuffle = replace(
    replace(
        replace(shuffle, '"kind":"TRACK","id":', '"trackId":'),
        '"origin":"LOCAL"',
        '"apiSource":"Library"'
    ),
    '"origin":"API:',
    '"apiSource":"'
)
WHERE shuffle IS NOT NULL;

-- A sleep timer waiting for the end of a video can't wait for a track: it is cancelled.
DELETE FROM session_schedules WHERE media IS NOT NULL AND media NOT LIKE 'TRACK:%';
UPDATE session_schedules
SET media = CASE
    WHEN media LIKE 'TRACK:LOCAL:%' THEN 'Library:' || substr(media, length('TRACK:LOCAL:') + 1)
    ELSE substr(media, length('TRACK:API:') + 1)
END
WHERE media IS NOT NULL;
ALTER TABLE session_schedules RENAME COLUMN media TO track;
