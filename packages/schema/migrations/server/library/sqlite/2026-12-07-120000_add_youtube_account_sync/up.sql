-- How often a signed-in account's library is synced (NULL = not set here),
-- and when it last was (seconds since the Unix epoch).
ALTER TABLE youtube_config ADD COLUMN `sync_interval_secs` INTEGER;
ALTER TABLE youtube_config ADD COLUMN `last_synced_at` INTEGER;

-- What the last account sync brought into the library: the YouTube ids of the
-- liked videos (`VIDEO`), subscriptions (`CHANNEL`), and playlists
-- (`VIDEO_PLAYLIST`) it saw. The next sync removes from the library what the
-- account no longer has, and only that.
CREATE TABLE IF NOT EXISTS youtube_synced_items (
    `kind` TEXT NOT NULL,
    `youtube_id` TEXT NOT NULL,
    PRIMARY KEY (`kind`, `youtube_id`)
);
