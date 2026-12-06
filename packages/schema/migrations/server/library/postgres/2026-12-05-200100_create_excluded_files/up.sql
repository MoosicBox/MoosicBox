-- Music files removed from the library, which scans leave out until they're
-- let back in
CREATE TABLE IF NOT EXISTS excluded_files (
    "id" BIGSERIAL PRIMARY KEY NOT NULL,
    "path" TEXT NOT NULL,
    created TIMESTAMP NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX ux_excluded_files_path ON excluded_files("path");
