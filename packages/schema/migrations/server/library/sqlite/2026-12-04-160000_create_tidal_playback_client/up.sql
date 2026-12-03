-- The Tidal client a profile's sign-in plays under (one row, or none for the default)
CREATE TABLE IF NOT EXISTS tidal_playback_client (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `client_id` TEXT NOT NULL,
    `client_secret` TEXT,
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
