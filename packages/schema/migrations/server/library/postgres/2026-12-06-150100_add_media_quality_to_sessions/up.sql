-- The quality a session fetches its items at from their sources: an audio tier
-- (`AudioQualityTier`) and a video preference (`VideoPreference`).
ALTER TABLE sessions ADD COLUMN audio_quality VARCHAR(16) NOT NULL DEFAULT 'HIGHEST';
ALTER TABLE sessions ADD COLUMN video_quality VARCHAR(32) NOT NULL DEFAULT 'NONE';
