-- Queues, playlists, likes, and history hold media items (tracks and videos), stored as
-- tagged `ApiMediaItem` JSON. Each row was an `ApiTrack`, and an `ApiTrack` is an item
-- once it is tagged: `{"type":"TRACK",` followed by the same fields. The rewrite is
-- textual so it needs no registered sources to parse the stored JSON.
--
-- `session_playlist_tracks` rows without `data` (library track ids written by
-- `create_session`, whose `type` is the old 'LIBRARY' default) were never read back,
-- so they are dropped.

CREATE TABLE session_playlist_items (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `session_playlist_id` INTEGER NOT NULL,
    `media_type` VARCHAR(16) NOT NULL,
    `media_id` TEXT NOT NULL,
    `api_source` VARCHAR(64) NOT NULL,
    `data` TEXT NOT NULL,
    FOREIGN KEY (session_playlist_id) REFERENCES session_playlists(id)
);
INSERT INTO session_playlist_items (id, session_playlist_id, media_type, media_id, api_source, data)
SELECT
    id,
    session_playlist_id,
    'TRACK',
    track_id,
    CASE WHEN `type` = 'LIBRARY' THEN 'Library' ELSE `type` END,
    CASE
        WHEN ltrim(data) = '{}' THEN '{"type":"TRACK"}'
        ELSE '{"type":"TRACK",' || substr(ltrim(data), 2)
    END
FROM session_playlist_tracks
WHERE data IS NOT NULL AND track_id IS NOT NULL AND ltrim(data) LIKE '{%';
DROP TABLE session_playlist_tracks;
CREATE INDEX ix_session_playlist_items_playlist ON session_playlist_items(`session_playlist_id`, `id`);

CREATE TABLE playlist_items (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `playlist_id` INTEGER NOT NULL,
    `media_type` VARCHAR(16) NOT NULL,
    `media_id` TEXT NOT NULL,
    `api_source` VARCHAR(64) NOT NULL,
    `duration` REAL NOT NULL DEFAULT 0,
    `data` TEXT NOT NULL
);
INSERT INTO playlist_items (id, playlist_id, media_type, media_id, api_source, duration, data)
SELECT
    id,
    playlist_id,
    'TRACK',
    track_id,
    `type`,
    duration,
    CASE
        WHEN ltrim(data) = '{}' THEN '{"type":"TRACK"}'
        ELSE '{"type":"TRACK",' || substr(ltrim(data), 2)
    END
FROM playlist_tracks
WHERE ltrim(data) LIKE '{%';
DROP TABLE playlist_tracks;
CREATE INDEX ix_playlist_items_playlist ON playlist_items(`playlist_id`, `id`);

CREATE TABLE liked_items (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `media_type` VARCHAR(16) NOT NULL,
    `media_id` TEXT NOT NULL,
    `api_source` VARCHAR(64) NOT NULL,
    `data` TEXT NOT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
INSERT INTO liked_items (id, media_type, media_id, api_source, data, created)
SELECT
    id,
    'TRACK',
    track_id,
    `type`,
    CASE
        WHEN ltrim(data) = '{}' THEN '{"type":"TRACK"}'
        ELSE '{"type":"TRACK",' || substr(ltrim(data), 2)
    END,
    created
FROM liked_tracks
WHERE ltrim(data) LIKE '{%';
DROP TABLE liked_tracks;
CREATE UNIQUE INDEX ux_liked_items ON liked_items(`api_source`, `media_type`, `media_id`);

CREATE TABLE play_history_items (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `session_id` INTEGER NOT NULL,
    `media_type` VARCHAR(16) NOT NULL,
    `media_id` TEXT NOT NULL,
    `api_source` VARCHAR(64) NOT NULL,
    `data` TEXT NOT NULL,
    `played_at` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
INSERT INTO play_history_items (id, session_id, media_type, media_id, api_source, data, played_at)
SELECT
    id,
    session_id,
    'TRACK',
    track_id,
    `type`,
    CASE
        WHEN ltrim(data) = '{}' THEN '{"type":"TRACK"}'
        ELSE '{"type":"TRACK",' || substr(ltrim(data), 2)
    END,
    played_at
FROM play_history
WHERE ltrim(data) LIKE '{%';
DROP TABLE play_history;
ALTER TABLE play_history_items RENAME TO play_history;
CREATE INDEX ix_play_history_session ON play_history(`session_id`, `id`);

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
ALTER TABLE session_schedules RENAME COLUMN `track` TO `media`;
UPDATE session_schedules
SET media = CASE
    WHEN media LIKE 'Library:%' THEN 'TRACK:LOCAL:' || substr(media, 9)
    ELSE 'TRACK:API:' || media
END
WHERE media IS NOT NULL;
