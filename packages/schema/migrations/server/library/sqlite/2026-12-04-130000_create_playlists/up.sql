CREATE TABLE IF NOT EXISTS playlists (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `name` TEXT NOT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE IF NOT EXISTS playlist_tracks (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `playlist_id` INTEGER NOT NULL,
    `track_id` TEXT NOT NULL,
    `type` VARCHAR(64) NOT NULL,
    `duration` REAL NOT NULL DEFAULT 0,
    `data` TEXT NOT NULL
);
CREATE INDEX ix_playlist_tracks_playlist ON playlist_tracks(`playlist_id`, `id`);
