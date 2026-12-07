-- download_tasks.quality held TrackAudioQuality names; the downloader now
-- stores AudioQualityTier names (spec/media Phase 2).
UPDATE download_tasks SET quality = 'HIGHEST' WHERE quality = 'FLAC_HIGHEST_RES';
UPDATE download_tasks SET quality = 'HI_RES' WHERE quality = 'FLAC_HI_RES';
UPDATE download_tasks SET quality = 'LOSSLESS' WHERE quality = 'FLAC_LOSSLESS';
