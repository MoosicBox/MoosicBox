-- The library's video catalog: videos, channels, video playlists, and the
-- videos each playlist holds, in order. Rows are what was added to the library
-- from a video source; each one's ids at its sources are `api_sources` rows
-- whose `entity_type` is the table name (`videos`, `channels`, or
-- `video_playlists`), with a JSON copy in the row's own `api_sources` column.
-- A video's channel and a playlist's owner are library channels, with their
-- title kept on the row so it reads without a join. `saved` marks the videos
-- and channels the user added themselves, rather than with a playlist (its
-- videos) or a video (its channel).
CREATE TABLE IF NOT EXISTS channels (
    `id` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    `title` TEXT NOT NULL,
    `handle` TEXT,
    `description` TEXT,
    `thumbnails` TEXT NOT NULL DEFAULT '[]',
    `banner` TEXT,
    `subscriber_count` INTEGER,
    `source` TEXT NOT NULL,
    `api_sources` TEXT NOT NULL DEFAULT '[]',
    `hidden` INTEGER NOT NULL DEFAULT 0,
    `saved` INTEGER NOT NULL DEFAULT 0,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);

CREATE TABLE IF NOT EXISTS videos (
    `id` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    `title` TEXT NOT NULL,
    `duration` REAL NOT NULL DEFAULT 0,
    `channel_id` INTEGER,
    `channel_title` TEXT,
    `published_at` TEXT,
    `description` TEXT,
    `thumbnails` TEXT NOT NULL DEFAULT '[]',
    `view_count` INTEGER,
    `is_live` INTEGER NOT NULL DEFAULT 0,
    `source` TEXT NOT NULL,
    `api_sources` TEXT NOT NULL DEFAULT '[]',
    `hidden` INTEGER NOT NULL DEFAULT 0,
    `saved` INTEGER NOT NULL DEFAULT 0,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE INDEX IF NOT EXISTS ix_videos_channel ON videos(`channel_id`);

CREATE TABLE IF NOT EXISTS video_playlists (
    `id` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    `title` TEXT NOT NULL,
    `description` TEXT,
    `owner_channel_id` INTEGER,
    `owner_channel_title` TEXT,
    `item_count` INTEGER,
    `thumbnails` TEXT NOT NULL DEFAULT '[]',
    `source` TEXT NOT NULL,
    `api_sources` TEXT NOT NULL DEFAULT '[]',
    `hidden` INTEGER NOT NULL DEFAULT 0,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE INDEX IF NOT EXISTS ix_video_playlists_owner ON video_playlists(`owner_channel_id`);

CREATE TABLE IF NOT EXISTS video_playlist_items (
    `playlist_id` INTEGER NOT NULL,
    `video_id` INTEGER NOT NULL,
    `position` INTEGER NOT NULL,
    PRIMARY KEY (`playlist_id`, `position`)
);
CREATE INDEX IF NOT EXISTS ix_video_playlist_items_video ON video_playlist_items(`video_id`);
