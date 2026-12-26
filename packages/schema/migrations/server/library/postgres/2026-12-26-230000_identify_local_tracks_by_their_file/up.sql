-- The Postgres counterpart of the SQLite migration of the same name: a local
-- track is its file, so the pair of its source and file is unique. The rows that
-- were added for the same file before are merged into the newest that isn't
-- missing, and what refers to the others refers to that one. The next scan reads
-- every file again, as none has a `file_modified` yet, and corrects its tags.
-- transactional

-- `value` as JSON, or NULL when it isn't any
CREATE FUNCTION pg_temp.as_jsonb(value TEXT) RETURNS JSONB AS $$
BEGIN
    RETURN value::jsonb;
EXCEPTION WHEN others THEN
    RETURN NULL;
END
$$ LANGUAGE plpgsql;

-- Every row of a file, and the one of them that stays
CREATE TEMPORARY TABLE filed_tracks AS
SELECT
    id,
    album_id,
    number,
    title,
    duration,
    source,
    missing_since IS NOT NULL AS is_missing,
    first_value(id) OVER (
        PARTITION BY source, "file"
        ORDER BY missing_since IS NOT NULL, id DESC
    ) AS keep_id
FROM tracks
WHERE "file" IS NOT NULL;
CREATE UNIQUE INDEX ux_filed_tracks ON filed_tracks(id);
CREATE INDEX ix_filed_tracks_title ON filed_tracks(title);
ANALYZE filed_tracks;
-- Those that aren't what's in the file now: new tags alone don't change its length,
-- and another recording of a song keeps the title
CREATE TEMPORARY TABLE other_songs AS
SELECT dup.id, dup.keep_id
FROM filed_tracks AS dup
INNER JOIN filed_tracks AS keep ON keep.id = dup.keep_id
WHERE dup.id != dup.keep_id
    AND dup.title != keep.title
    AND abs(dup.duration - keep.duration) >= 0.01;
CREATE UNIQUE INDEX ux_other_songs ON other_songs(id);
ANALYZE other_songs;
-- When files were renumbered, such a song is in another file now: one with the same
-- title and length, and the number or, if none has that, the album
CREATE TEMPORARY TABLE same_songs AS
SELECT id, keep_id
FROM (
    SELECT
        dup.id,
        moved.id AS keep_id,
        rank() OVER (
            PARTITION BY dup.id
            ORDER BY moved.is_missing, moved.number != dup.number
        ) AS position
    FROM other_songs
    INNER JOIN filed_tracks AS dup ON dup.id = other_songs.id
    INNER JOIN filed_tracks AS moved
        ON moved.title = dup.title
        AND moved.source = dup.source
        AND moved.id = moved.keep_id
        AND moved.id != dup.keep_id
        AND abs(moved.duration - dup.duration) < 0.01
        AND (moved.number = dup.number OR moved.album_id = dup.album_id)
) AS candidates
WHERE position = 1;
CREATE TEMPORARY TABLE moved_songs AS
SELECT id, min(keep_id) AS keep_id FROM same_songs GROUP BY id HAVING count(*) = 1;
CREATE UNIQUE INDEX ux_moved_songs ON moved_songs(id);
-- One that no other file has, or several, was replaced. It's a missing track of its
-- own, at a path that's no file's: what refers to it isn't about the song that's in
-- its file now
CREATE TEMPORARY TABLE replaced_songs AS
SELECT id FROM other_songs WHERE id NOT IN (SELECT id FROM moved_songs);
UPDATE tracks
SET "file" = "file" || ' (replaced, track ' || id || ')',
    missing_since = coalesce(missing_since, now())
WHERE id IN (SELECT id FROM replaced_songs);

CREATE TEMPORARY TABLE track_duplicates AS
SELECT
    grouped.id AS dup_id,
    CAST(grouped.id AS TEXT) AS dup_media_id,
    keep.id AS keep_id,
    CAST(keep.id AS TEXT) AS keep_media_id,
    grouped.album_id AS dup_album_id,
    -- Hiding only one of the rows was a way to be rid of the duplicate
    dup.hidden = 0 AND moved_songs.id IS NULL AS is_shown,
    keep.duration AS keep_duration,
    -- What an item stored with the track has to say about it
    jsonb_build_object(
        'trackId', keep.id,
        'number', keep.number,
        'title', keep.title,
        'duration', keep.duration,
        'album', albums.title,
        'albumId', albums.id,
        'artist', artists.title,
        'artistId', artists.id
    ) AS snapshot
FROM filed_tracks AS grouped
INNER JOIN tracks AS dup ON dup.id = grouped.id
LEFT JOIN moved_songs ON moved_songs.id = grouped.id
INNER JOIN tracks AS keep ON keep.id = coalesce(moved_songs.keep_id, grouped.keep_id)
INNER JOIN albums ON albums.id = keep.album_id
INNER JOIN artists ON artists.id = albums.artist_id
WHERE grouped.id != grouped.keep_id
    AND grouped.id NOT IN (SELECT id FROM replaced_songs);
CREATE UNIQUE INDEX ux_track_duplicates ON track_duplicates(dup_id);
CREATE UNIQUE INDEX ux_track_duplicates_media ON track_duplicates(dup_media_id);
ANALYZE track_duplicates;

UPDATE tracks SET hidden = 0
WHERE hidden != 0
    AND id IN (SELECT keep_id FROM track_duplicates WHERE is_shown);

INSERT INTO api_sources (entity_type, entity_id, source, source_id)
SELECT 'tracks', track_duplicates.keep_id, api_sources.source, api_sources.source_id
FROM track_duplicates
INNER JOIN api_sources
    ON api_sources.entity_type = 'tracks' AND api_sources.entity_id = track_duplicates.dup_id
ON CONFLICT (entity_type, entity_id, source) DO NOTHING;
DELETE FROM api_sources
WHERE entity_type = 'tracks' AND entity_id IN (SELECT dup_id FROM track_duplicates);
UPDATE tracks SET api_sources = (
    SELECT coalesce(
        json_agg(
            json_build_object('id', api_sources.source_id, 'source', api_sources.source)
            ORDER BY api_sources.id
        )::text,
        '[]'
    )
    FROM api_sources
    WHERE api_sources.entity_type = 'tracks' AND api_sources.entity_id = tracks.id
)
WHERE id IN (SELECT keep_id FROM track_duplicates);

UPDATE playlist_items
SET media_id = keep_media_id,
    duration = keep_duration,
    data = coalesce((pg_temp.as_jsonb(data) || snapshot)::text, data)
FROM track_duplicates
WHERE media_type = 'TRACK' AND api_source = 'Library' AND media_id = dup_media_id;
UPDATE session_playlist_items
SET media_id = keep_media_id,
    data = coalesce((pg_temp.as_jsonb(data) || snapshot)::text, data)
FROM track_duplicates
WHERE media_type = 'TRACK' AND api_source = 'Library' AND media_id = dup_media_id;
UPDATE play_history
SET media_id = keep_media_id,
    data = coalesce((pg_temp.as_jsonb(data) || snapshot)::text, data)
FROM track_duplicates
WHERE media_type = 'TRACK' AND api_source = 'Library' AND media_id = dup_media_id;

-- Of the likes of one file, the first stays
DELETE FROM liked_items
WHERE id IN (
    SELECT id FROM (
        SELECT
            liked_items.id,
            row_number() OVER (
                PARTITION BY coalesce(track_duplicates.keep_media_id, liked_items.media_id)
                ORDER BY liked_items.id
            ) AS position
        FROM liked_items
        LEFT JOIN track_duplicates ON track_duplicates.dup_media_id = liked_items.media_id
        WHERE liked_items.media_type = 'TRACK' AND liked_items.api_source = 'Library'
    ) AS likes
    WHERE position > 1
);
UPDATE liked_items
SET media_id = keep_media_id,
    data = coalesce((pg_temp.as_jsonb(data) || snapshot)::text, data)
FROM track_duplicates
WHERE media_type = 'TRACK' AND api_source = 'Library' AND media_id = dup_media_id;

UPDATE session_schedules
SET media = 'TRACK:LOCAL:' || keep_media_id
FROM track_duplicates
WHERE media = 'TRACK:LOCAL:' || dup_media_id;

UPDATE sessions
SET shuffle = jsonb_set(pg_temp.as_jsonb(shuffle), '{unshuffled}', (
    SELECT jsonb_agg(
        CASE
            WHEN track_duplicates.keep_id IS NULL THEN item.value
            ELSE jsonb_set(item.value, '{id}', to_jsonb(track_duplicates.keep_id))
        END
        ORDER BY item.position
    )
    FROM jsonb_array_elements(pg_temp.as_jsonb(shuffle) -> 'unshuffled')
        WITH ORDINALITY AS item(value, position)
    LEFT JOIN track_duplicates
        ON item.value ->> 'kind' = 'TRACK'
        AND item.value ->> 'origin' = 'LOCAL'
        AND track_duplicates.dup_media_id = item.value ->> 'id'
))::text
WHERE EXISTS (SELECT 1 FROM track_duplicates)
    AND jsonb_path_exists(pg_temp.as_jsonb(shuffle), '$.unshuffled[0]');

DELETE FROM track_sizes WHERE track_id IN (SELECT dup_id FROM track_duplicates);
DELETE FROM tracks WHERE id IN (SELECT dup_id FROM track_duplicates);

CREATE INDEX ix_tracks_album ON tracks(album_id);

-- The albums and artists that only had duplicates
CREATE TEMPORARY TABLE emptied_albums AS
SELECT id, artist_id FROM albums
WHERE id IN (SELECT dup_album_id FROM track_duplicates)
    AND NOT EXISTS (SELECT 1 FROM tracks WHERE tracks.album_id = albums.id);
DELETE FROM api_sources
WHERE entity_type = 'albums' AND entity_id IN (SELECT id FROM emptied_albums);
DELETE FROM albums WHERE id IN (SELECT id FROM emptied_albums);
CREATE TEMPORARY TABLE emptied_artists AS
SELECT id FROM artists
WHERE id IN (SELECT artist_id FROM emptied_albums)
    AND NOT EXISTS (SELECT 1 FROM albums WHERE albums.artist_id = artists.id);
DELETE FROM api_sources
WHERE entity_type = 'artists' AND entity_id IN (SELECT id FROM emptied_artists);
DELETE FROM artists WHERE id IN (SELECT id FROM emptied_artists);

-- What's left with nothing but missing tracks is missing too
UPDATE albums SET missing_since = now()
WHERE missing_since IS NULL
    AND id IN (SELECT album_id FROM tracks WHERE id IN (SELECT id FROM replaced_songs))
    AND NOT EXISTS (
        SELECT 1 FROM tracks
        WHERE tracks.album_id = albums.id AND tracks.missing_since IS NULL
    );
UPDATE artists SET missing_since = now()
WHERE missing_since IS NULL
    AND id IN (
        SELECT albums.artist_id FROM albums
        INNER JOIN tracks ON tracks.album_id = albums.id
        WHERE tracks.id IN (SELECT id FROM replaced_songs)
    )
    AND NOT EXISTS (
        SELECT 1 FROM albums
        WHERE albums.artist_id = artists.id AND albums.missing_since IS NULL
    );

DROP TABLE emptied_artists;
DROP TABLE emptied_albums;
DROP TABLE track_duplicates;
DROP TABLE replaced_songs;
DROP TABLE moved_songs;
DROP TABLE same_songs;
DROP TABLE other_songs;
DROP TABLE filed_tracks;
DROP FUNCTION pg_temp.as_jsonb(TEXT);

-- A track has one size for each format, which changes as its file is replaced
DELETE FROM track_sizes
WHERE id IN (
    SELECT id FROM (
        SELECT id, row_number() OVER (PARTITION BY track_id, format ORDER BY id DESC) AS position
        FROM track_sizes
    ) AS sizes
    WHERE position > 1
);
DROP INDEX IF EXISTS ux_track_sizes_props;
CREATE UNIQUE INDEX ux_track_sizes_format ON track_sizes(track_id, format);

CREATE UNIQUE INDEX ux_tracks_source_file ON tracks("file", source);
CREATE INDEX ix_artists_title ON artists(title);
CREATE INDEX ix_playlist_items_media ON playlist_items(media_id);
CREATE INDEX ix_session_playlist_items_media ON session_playlist_items(media_id);
CREATE INDEX ix_play_history_media ON play_history(media_id);

-- The size in bytes and modification time in nanoseconds since the Unix epoch of
-- the track's file when a scan last saved what's in it. A file that still has both
-- isn't opened. Setting `file_modified` to NULL has the next scan read it again.
ALTER TABLE tracks ADD COLUMN file_size BIGINT DEFAULT NULL;
ALTER TABLE tracks ADD COLUMN file_modified BIGINT DEFAULT NULL;
-- A file that's moved before the next scan is found by its size
UPDATE tracks SET file_size = (
    SELECT bytes FROM track_sizes
    WHERE track_sizes.track_id = tracks.id AND track_sizes.format = tracks.format
)
WHERE file IS NOT NULL AND source = 'LOCAL';
