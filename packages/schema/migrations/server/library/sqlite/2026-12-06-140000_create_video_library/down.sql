DELETE FROM api_sources WHERE entity_type IN ('videos', 'channels', 'video_playlists');
DROP TABLE IF EXISTS video_playlist_items;
DROP TABLE IF EXISTS video_playlists;
DROP TABLE IF EXISTS videos;
DROP TABLE IF EXISTS channels;
