-- Files and folders the last scan of their folder left out, and why
CREATE TABLE IF NOT EXISTS scan_issues (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `path` TEXT NOT NULL,
    `kind` VARCHAR(16) NOT NULL,
    `reason` TEXT NOT NULL,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE UNIQUE INDEX ux_scan_issues_path ON scan_issues(`path`);
