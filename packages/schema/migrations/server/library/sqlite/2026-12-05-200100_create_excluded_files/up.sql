-- Music files removed from the library, which scans leave out until they're
-- let back in
CREATE TABLE IF NOT EXISTS excluded_files (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `path` TEXT NOT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE UNIQUE INDEX ux_excluded_files_path ON excluded_files(`path`);
