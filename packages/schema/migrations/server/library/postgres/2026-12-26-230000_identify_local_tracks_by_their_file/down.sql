ALTER TABLE tracks DROP COLUMN file_modified;
ALTER TABLE tracks DROP COLUMN file_size;
DROP INDEX IF EXISTS ix_play_history_media;
DROP INDEX IF EXISTS ix_session_playlist_items_media;
DROP INDEX IF EXISTS ix_playlist_items_media;
DROP INDEX IF EXISTS ix_artists_title;
DROP INDEX IF EXISTS ix_tracks_album;
DROP INDEX IF EXISTS ux_tracks_source_file;
DROP INDEX IF EXISTS ux_track_sizes_format;
CREATE UNIQUE INDEX ux_track_sizes_props ON track_sizes(
    track_id,
    coalesce("format", ''),
    coalesce("audio_bitrate", 0),
    coalesce("overall_bitrate", 0),
    coalesce("bit_depth", 0),
    coalesce("sample_rate", 0),
    coalesce("channels", 0)
);
