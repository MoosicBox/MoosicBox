-- Files and folders the last scan of their folder left out, and why
CREATE TABLE IF NOT EXISTS scan_issues (
    "id" BIGSERIAL PRIMARY KEY NOT NULL,
    "path" TEXT NOT NULL,
    "kind" VARCHAR(16) NOT NULL,
    "reason" TEXT NOT NULL,
    "created" TIMESTAMP NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX ux_scan_issues_path ON scan_issues("path");
