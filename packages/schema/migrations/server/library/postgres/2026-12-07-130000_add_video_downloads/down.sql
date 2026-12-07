DELETE FROM download_tasks WHERE "type" = 'VIDEO';
ALTER TABLE download_tasks DROP COLUMN IF EXISTS "channel";
ALTER TABLE download_tasks DROP COLUMN IF EXISTS "channel_id";
ALTER TABLE download_tasks DROP COLUMN IF EXISTS "video";
ALTER TABLE download_tasks DROP COLUMN IF EXISTS "video_id";
ALTER TABLE videos DROP COLUMN IF EXISTS "file";
