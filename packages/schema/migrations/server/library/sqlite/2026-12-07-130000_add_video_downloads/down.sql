DELETE FROM download_tasks WHERE `type` = 'VIDEO';
ALTER TABLE download_tasks DROP COLUMN `channel`;
ALTER TABLE download_tasks DROP COLUMN `channel_id`;
ALTER TABLE download_tasks DROP COLUMN `video`;
ALTER TABLE download_tasks DROP COLUMN `video_id`;
ALTER TABLE videos DROP COLUMN `file`;
