DROP TABLE IF EXISTS youtube_synced_items;
ALTER TABLE youtube_config DROP COLUMN IF EXISTS "last_synced_at";
ALTER TABLE youtube_config DROP COLUMN IF EXISTS "sync_interval_secs";
