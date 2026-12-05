-- How a profile's library is scanned (one row, or none for the defaults)
CREATE TABLE IF NOT EXISTS scan_settings (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `auto_scan` INTEGER NOT NULL DEFAULT 0,
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
