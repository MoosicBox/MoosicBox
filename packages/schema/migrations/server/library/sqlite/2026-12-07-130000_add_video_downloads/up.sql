-- A downloaded video's audio file. A library video with a file plays it: its
-- source becomes `LOCAL` when the download links it.
ALTER TABLE videos ADD COLUMN `file` TEXT;

-- Video download tasks: the video's id at the task's source, its title, and
-- its channel's id and name (NULL for track and cover tasks).
ALTER TABLE download_tasks ADD COLUMN `video_id` VARCHAR(64) DEFAULT NULL;
ALTER TABLE download_tasks ADD COLUMN `video` VARCHAR(256) DEFAULT NULL;
ALTER TABLE download_tasks ADD COLUMN `channel_id` VARCHAR(64) DEFAULT NULL;
ALTER TABLE download_tasks ADD COLUMN `channel` VARCHAR(256) DEFAULT NULL;
