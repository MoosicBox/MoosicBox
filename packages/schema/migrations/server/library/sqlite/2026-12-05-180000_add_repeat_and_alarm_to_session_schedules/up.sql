ALTER TABLE session_schedules ADD COLUMN `time_zone` TEXT;
ALTER TABLE session_schedules ADD COLUMN `repeat_days` TEXT;
ALTER TABLE session_schedules ADD COLUMN `repeat_hour` INTEGER;
ALTER TABLE session_schedules ADD COLUMN `repeat_minute` INTEGER;
ALTER TABLE session_schedules ADD COLUMN `fade_in_seconds` INTEGER;
ALTER TABLE session_schedules ADD COLUMN `stop_after_minutes` INTEGER;
