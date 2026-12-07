DROP TABLE IF EXISTS youtube_synced_items;
ALTER TABLE youtube_config DROP COLUMN `last_synced_at`;
ALTER TABLE youtube_config DROP COLUMN `sync_interval_secs`;
