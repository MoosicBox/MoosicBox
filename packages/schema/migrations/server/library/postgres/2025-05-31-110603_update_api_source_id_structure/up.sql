-- The Postgres counterpart of the SQLite migration of the same name: the
-- Tidal and Qobuz ids on artists, albums and tracks move into one api_sources
-- table, and the old upper case source names are renamed.
CREATE TABLE IF NOT EXISTS api_sources (
    id BIGSERIAL PRIMARY KEY NOT NULL,
    entity_type VARCHAR(32) NOT NULL, -- 'tracks', 'albums', or 'artists'
    entity_id BIGINT NOT NULL,
    source TEXT NOT NULL,             -- 'Tidal' or 'Qobuz'
    source_id TEXT NOT NULL,
    UNIQUE (entity_type, entity_id, source)
);

DELETE FROM api_sources;

-- Migrate tracks data
INSERT INTO api_sources (entity_type, entity_id, source, source_id)
SELECT 'tracks', id, 'Tidal', CAST(tidal_id AS TEXT)
FROM tracks
WHERE tidal_id IS NOT NULL;

INSERT INTO api_sources (entity_type, entity_id, source, source_id)
SELECT 'tracks', id, 'Qobuz', CAST(qobuz_id AS TEXT)
FROM tracks
WHERE qobuz_id IS NOT NULL;

-- Without the Tidal and Qobuz ids in the unique index, tracks that only
-- differed by them are duplicates. The newest of each set is kept, and the
-- others' sources and session entries move to it. Session entries may already
-- use the new 'Library' name when this runs on a database that was created
-- before this migration existed for Postgres.
CREATE TEMPORARY TABLE track_duplicates AS
SELECT id AS dup_id, keep_id
FROM (
    SELECT
        id,
        MAX(id) OVER (
            PARTITION BY
                coalesce("file", ''),
                "album_id",
                "title",
                "duration",
                "number",
                coalesce("format", ''),
                "source"
        ) AS keep_id
    FROM tracks
) AS grouped
WHERE id != keep_id;

INSERT INTO api_sources (entity_type, entity_id, source, source_id)
SELECT 'tracks', track_duplicates.keep_id, api_sources.source, api_sources.source_id
FROM api_sources
INNER JOIN track_duplicates ON track_duplicates.dup_id = api_sources.entity_id
WHERE api_sources.entity_type = 'tracks'
ON CONFLICT (entity_type, entity_id, source) DO NOTHING;

DELETE FROM api_sources
USING track_duplicates
WHERE api_sources.entity_type = 'tracks'
    AND api_sources.entity_id = track_duplicates.dup_id;

UPDATE session_playlist_tracks
SET track_id = CAST(track_duplicates.keep_id AS VARCHAR(64))
FROM track_duplicates
WHERE session_playlist_tracks.type IN ('LIBRARY', 'Library')
    AND session_playlist_tracks.track_id = CAST(track_duplicates.dup_id AS VARCHAR(64));

DELETE FROM track_sizes
USING track_duplicates
WHERE track_sizes.track_id = track_duplicates.dup_id;

DELETE FROM tracks
USING track_duplicates
WHERE tracks.id = track_duplicates.dup_id;

DROP TABLE track_duplicates;

-- Update the tracks unique index
DROP INDEX IF EXISTS ux_tracks_file;
CREATE UNIQUE INDEX ux_tracks_file ON tracks(
    coalesce("file", ''),
    "album_id",
    "title",
    "duration",
    "number",
    coalesce("format", ''),
    "source"
);

ALTER TABLE tracks DROP COLUMN tidal_id;
ALTER TABLE tracks DROP COLUMN qobuz_id;

-- Migrate albums data
INSERT INTO api_sources (entity_type, entity_id, source, source_id)
SELECT 'albums', id, 'Tidal', CAST(tidal_id AS TEXT)
FROM albums
WHERE tidal_id IS NOT NULL;

INSERT INTO api_sources (entity_type, entity_id, source, source_id)
SELECT 'albums', id, 'Qobuz', CAST(qobuz_id AS TEXT)
FROM albums
WHERE qobuz_id IS NOT NULL;

ALTER TABLE albums DROP COLUMN tidal_id;
ALTER TABLE albums DROP COLUMN qobuz_id;

-- Migrate artists data
INSERT INTO api_sources (entity_type, entity_id, source, source_id)
SELECT 'artists', id, 'Tidal', CAST(tidal_id AS TEXT)
FROM artists
WHERE tidal_id IS NOT NULL;

INSERT INTO api_sources (entity_type, entity_id, source, source_id)
SELECT 'artists', id, 'Qobuz', CAST(qobuz_id AS TEXT)
FROM artists
WHERE qobuz_id IS NOT NULL;

ALTER TABLE artists DROP COLUMN tidal_id;
ALTER TABLE artists DROP COLUMN qobuz_id;

-- Create indexes for better query performance
CREATE INDEX IF NOT EXISTS idx_api_sources_entity ON api_sources(entity_type, entity_id);
CREATE INDEX IF NOT EXISTS idx_api_sources_source ON api_sources(source, source_id);

UPDATE session_playlist_tracks SET data = replace(data, '"apiSource":"LIBRARY"', '"apiSource":"Library"');
UPDATE session_playlist_tracks SET data = replace(data, '"apiSource":"TIDAL"', '"apiSource":"Tidal"');
UPDATE session_playlist_tracks SET data = replace(data, '"apiSource":"QOBUZ"', '"apiSource":"Qobuz"');
UPDATE session_playlist_tracks SET data = replace(data, '"apiSource":"YT"', '"apiSource":"Yt"');
UPDATE session_playlist_tracks SET data = replace(data, '"trackSource":"TIDAL"', '"trackSource":"API:Tidal"');
UPDATE session_playlist_tracks SET data = replace(data, '"trackSource":"QOBUZ"', '"trackSource":"API:Qobuz"');
UPDATE session_playlist_tracks SET data = replace(data, '"trackSource":"YT"', '"trackSource":"API:Yt"');
UPDATE session_playlist_tracks SET type = 'Library' WHERE type = 'LIBRARY';
UPDATE session_playlist_tracks SET type = 'Qobuz' WHERE type = 'QOBUZ';
UPDATE session_playlist_tracks SET type = 'Tidal' WHERE type = 'TIDAL';
UPDATE session_playlist_tracks SET type = 'Yt' WHERE type = 'YT';

UPDATE tracks SET source = 'API:Qobuz' WHERE source = 'QOBUZ';
UPDATE tracks SET source = 'API:Tidal' WHERE source = 'TIDAL';
UPDATE tracks SET source = 'API:Yt' WHERE source = 'YT';

DELETE FROM download_tasks;
