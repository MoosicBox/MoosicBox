-- Downloads the server didn't finish are gone on with when it starts, which
-- they weren't before: those left over by then, however old, would all start
-- at once. They have failed instead, and can be retried.
UPDATE download_tasks
SET
    "state" = 'ERROR',
    "error" = 'Left unfinished by an earlier version of the server; retry to download it'
WHERE "state" IN ('PENDING', 'STARTED');

-- Which track each file a track was downloaded to is, kept when the download
-- history is cleared: another track with the same name gets a name of its own
-- rather than replacing it. `path` is in lower case, since some disks take
-- names that differ in case only for the same file.
CREATE TABLE IF NOT EXISTS download_files (
    "path" TEXT NOT NULL PRIMARY KEY,
    "source" TEXT NOT NULL,
    "track_id" TEXT NOT NULL
);

-- Of several tracks downloaded to a file, it's the last one's
INSERT INTO download_files ("path", "source", "track_id")
SELECT lower("file_path" COLLATE "C"), "source", CAST("track_id" AS TEXT)
FROM download_tasks
WHERE "type" = 'TRACK' AND "track_id" IS NOT NULL AND "source" IS NOT NULL
ORDER BY ("state" = 'FINISHED') DESC, "id" DESC
ON CONFLICT ("path") DO NOTHING;
