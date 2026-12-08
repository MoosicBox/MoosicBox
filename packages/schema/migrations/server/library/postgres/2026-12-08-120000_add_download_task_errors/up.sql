-- Why a download task failed, in words a person can act on (NULL unless it
-- failed).
ALTER TABLE download_tasks ADD COLUMN IF NOT EXISTS "error" TEXT DEFAULT NULL;
