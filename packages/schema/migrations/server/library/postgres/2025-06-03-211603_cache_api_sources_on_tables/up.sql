-- The Postgres counterpart of the SQLite migration of the same name: each
-- artist, album and track keeps a JSON copy of its api_sources rows.
ALTER TABLE tracks ADD COLUMN api_sources TEXT NOT NULL DEFAULT '[]';
ALTER TABLE albums ADD COLUMN api_sources TEXT NOT NULL DEFAULT '[]';
ALTER TABLE artists ADD COLUMN api_sources TEXT NOT NULL DEFAULT '[]';

UPDATE tracks SET api_sources =
    (
        SELECT coalesce(
            json_agg(
                json_build_object(
                    'id', api_sources.source_id,
                    'source', api_sources.source
                )
                ORDER BY api_sources.id
            )::text,
            '[]'
        )
        FROM api_sources
        WHERE api_sources.entity_type = 'tracks' AND api_sources.entity_id = tracks.id
    );

UPDATE albums SET api_sources =
    (
        SELECT coalesce(
            json_agg(
                json_build_object(
                    'id', api_sources.source_id,
                    'source', api_sources.source
                )
                ORDER BY api_sources.id
            )::text,
            '[]'
        )
        FROM api_sources
        WHERE api_sources.entity_type = 'albums' AND api_sources.entity_id = albums.id
    );

UPDATE artists SET api_sources =
    (
        SELECT coalesce(
            json_agg(
                json_build_object(
                    'id', api_sources.source_id,
                    'source', api_sources.source
                )
                ORDER BY api_sources.id
            )::text,
            '[]'
        )
        FROM api_sources
        WHERE api_sources.entity_type = 'artists' AND api_sources.entity_id = artists.id
    );
