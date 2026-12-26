-- What a finished download task did with its file: DOWNLOADED (there was none),
-- REPLACED (the one there was replaced as a whole) or SKIPPED (the one there
-- was kept). NULL unless it finished.
ALTER TABLE download_tasks ADD COLUMN IF NOT EXISTS "outcome" TEXT DEFAULT NULL;
