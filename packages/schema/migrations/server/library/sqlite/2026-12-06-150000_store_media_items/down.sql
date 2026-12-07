-- Back to track rows: only tracks are kept (the old tables can't hold videos), and their
-- `data` loses the `{"type":"TRACK",` tag.

CREATE TABLE session_playlist_tracks (
    id INTEGER PRIMARY KEY NOT NULL,
    session_playlist_id INTEGER NOT NULL,
    `type` VARCHAR(64) NOT NULL DEFAULT 'LIBRARY',
    `data` TEXT DEFAULT NULL,
    track_id VARCHAR(64) DEFAULT NULL,
    FOREIGN KEY (session_playlist_id) REFERENCES session_playlists(id)
);
INSERT INTO session_playlist_tracks (id, session_playlist_id, `type`, data, track_id)
SELECT
    id,
    session_playlist_id,
    api_source,
    CASE
        WHEN data = '{"type":"TRACK"}' THEN '{}'
        ELSE '{' || substr(data, length('{"type":"TRACK",') + 1)
    END,
    media_id
FROM session_playlist_items
WHERE media_type = 'TRACK' AND data LIKE '{"type":"TRACK"%';
DROP TABLE session_playlist_items;

CREATE TABLE playlist_tracks (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `playlist_id` INTEGER NOT NULL,
    `track_id` TEXT NOT NULL,
    `type` VARCHAR(64) NOT NULL,
    `duration` REAL NOT NULL DEFAULT 0,
    `data` TEXT NOT NULL
);
INSERT INTO playlist_tracks (id, playlist_id, track_id, `type`, duration, data)
SELECT
    id,
    playlist_id,
    media_id,
    api_source,
    duration,
    CASE
        WHEN data = '{"type":"TRACK"}' THEN '{}'
        ELSE '{' || substr(data, length('{"type":"TRACK",') + 1)
    END
FROM playlist_items
WHERE media_type = 'TRACK' AND data LIKE '{"type":"TRACK"%';
DROP TABLE playlist_items;
CREATE INDEX ix_playlist_tracks_playlist ON playlist_tracks(`playlist_id`, `id`);

CREATE TABLE liked_tracks (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `track_id` TEXT NOT NULL,
    `type` VARCHAR(64) NOT NULL,
    `data` TEXT NOT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
INSERT INTO liked_tracks (id, track_id, `type`, data, created)
SELECT
    id,
    media_id,
    api_source,
    CASE
        WHEN data = '{"type":"TRACK"}' THEN '{}'
        ELSE '{' || substr(data, length('{"type":"TRACK",') + 1)
    END,
    created
FROM liked_items
WHERE media_type = 'TRACK' AND data LIKE '{"type":"TRACK"%';
DROP TABLE liked_items;
CREATE UNIQUE INDEX ux_liked_tracks ON liked_tracks(`type`, `track_id`);

CREATE TABLE play_history_tracks (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `session_id` INTEGER NOT NULL,
    `track_id` TEXT NOT NULL,
    `type` VARCHAR(64) NOT NULL,
    `data` TEXT NOT NULL,
    `played_at` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
INSERT INTO play_history_tracks (id, session_id, track_id, `type`, data, played_at)
SELECT
    id,
    session_id,
    media_id,
    api_source,
    CASE
        WHEN data = '{"type":"TRACK"}' THEN '{}'
        ELSE '{' || substr(data, length('{"type":"TRACK",') + 1)
    END,
    played_at
FROM play_history
WHERE media_type = 'TRACK' AND data LIKE '{"type":"TRACK"%';
DROP TABLE play_history;
ALTER TABLE play_history_tracks RENAME TO play_history;
CREATE INDEX ix_play_history_session ON play_history(`session_id`, `id`);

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
    WHEN media LIKE 'TRACK:API:%' THEN substr(media, length('TRACK:API:') + 1)
    ELSE NULL
END
WHERE media IS NOT NULL;
ALTER TABLE session_schedules RENAME COLUMN `media` TO `track`;
