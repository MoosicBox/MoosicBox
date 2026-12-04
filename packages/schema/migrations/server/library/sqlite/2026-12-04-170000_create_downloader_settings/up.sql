-- What a profile's downloads include when a request doesn't say (one row, or none for the defaults)
CREATE TABLE IF NOT EXISTS downloader_settings (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `download_album_cover` INTEGER NOT NULL DEFAULT 1,
    `download_artist_cover` INTEGER NOT NULL DEFAULT 1,
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
