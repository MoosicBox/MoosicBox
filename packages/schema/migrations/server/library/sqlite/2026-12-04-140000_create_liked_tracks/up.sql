CREATE TABLE IF NOT EXISTS liked_tracks (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `track_id` TEXT NOT NULL,
    `type` VARCHAR(64) NOT NULL,
    `data` TEXT NOT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE UNIQUE INDEX ux_liked_tracks ON liked_tracks(`type`, `track_id`);
