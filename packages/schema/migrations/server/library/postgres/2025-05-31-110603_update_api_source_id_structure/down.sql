-- Tracks merged as duplicates and cleared download tasks are not restored.
UPDATE tracks SET source = 'TIDAL' WHERE source = 'API:Tidal';
UPDATE tracks SET source = 'QOBUZ' WHERE source = 'API:Qobuz';
UPDATE tracks SET source = 'YT' WHERE source = 'API:Yt';

UPDATE session_playlist_tracks SET type = 'LIBRARY' WHERE type = 'Library';
UPDATE session_playlist_tracks SET type = 'QOBUZ' WHERE type = 'Qobuz';
UPDATE session_playlist_tracks SET type = 'TIDAL' WHERE type = 'Tidal';
UPDATE session_playlist_tracks SET type = 'YT' WHERE type = 'Yt';
UPDATE session_playlist_tracks SET data = replace(data, '"apiSource":"Library"', '"apiSource":"LIBRARY"');
UPDATE session_playlist_tracks SET data = replace(data, '"apiSource":"Tidal"', '"apiSource":"TIDAL"');
UPDATE session_playlist_tracks SET data = replace(data, '"apiSource":"Qobuz"', '"apiSource":"QOBUZ"');
UPDATE session_playlist_tracks SET data = replace(data, '"apiSource":"Yt"', '"apiSource":"YT"');
UPDATE session_playlist_tracks SET data = replace(data, '"trackSource":"API:Tidal"', '"trackSource":"TIDAL"');
UPDATE session_playlist_tracks SET data = replace(data, '"trackSource":"API:Qobuz"', '"trackSource":"QOBUZ"');
UPDATE session_playlist_tracks SET data = replace(data, '"trackSource":"API:Yt"', '"trackSource":"YT"');

ALTER TABLE artists ADD COLUMN tidal_id BIGINT DEFAULT NULL;
ALTER TABLE artists ADD COLUMN qobuz_id BIGINT DEFAULT NULL;
ALTER TABLE albums ADD COLUMN tidal_id BIGINT DEFAULT NULL;
ALTER TABLE albums ADD COLUMN qobuz_id VARCHAR(64) DEFAULT NULL;
ALTER TABLE tracks ADD COLUMN tidal_id BIGINT DEFAULT NULL;
ALTER TABLE tracks ADD COLUMN qobuz_id BIGINT DEFAULT NULL;

UPDATE artists SET tidal_id = CAST(api_sources.source_id AS BIGINT)
FROM api_sources
WHERE api_sources.entity_type = 'artists' AND api_sources.entity_id = artists.id
    AND api_sources.source = 'Tidal' AND api_sources.source_id ~ '^[0-9]+$';
UPDATE artists SET qobuz_id = CAST(api_sources.source_id AS BIGINT)
FROM api_sources
WHERE api_sources.entity_type = 'artists' AND api_sources.entity_id = artists.id
    AND api_sources.source = 'Qobuz' AND api_sources.source_id ~ '^[0-9]+$';
UPDATE albums SET tidal_id = CAST(api_sources.source_id AS BIGINT)
FROM api_sources
WHERE api_sources.entity_type = 'albums' AND api_sources.entity_id = albums.id
    AND api_sources.source = 'Tidal' AND api_sources.source_id ~ '^[0-9]+$';
UPDATE albums SET qobuz_id = api_sources.source_id
FROM api_sources
WHERE api_sources.entity_type = 'albums' AND api_sources.entity_id = albums.id
    AND api_sources.source = 'Qobuz';
UPDATE tracks SET tidal_id = CAST(api_sources.source_id AS BIGINT)
FROM api_sources
WHERE api_sources.entity_type = 'tracks' AND api_sources.entity_id = tracks.id
    AND api_sources.source = 'Tidal' AND api_sources.source_id ~ '^[0-9]+$';
UPDATE tracks SET qobuz_id = CAST(api_sources.source_id AS BIGINT)
FROM api_sources
WHERE api_sources.entity_type = 'tracks' AND api_sources.entity_id = tracks.id
    AND api_sources.source = 'Qobuz' AND api_sources.source_id ~ '^[0-9]+$';

DROP INDEX IF EXISTS ux_tracks_file;
CREATE UNIQUE INDEX ux_tracks_file ON tracks(
    coalesce("file", ''),
    "album_id",
    "title",
    "duration",
    "number",
    coalesce("format", ''),
    "source",
    coalesce("tidal_id", 0),
    coalesce("qobuz_id", 0)
);

DROP TABLE IF EXISTS api_sources;
