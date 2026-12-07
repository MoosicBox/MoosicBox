-- Back to TrackAudioQuality names. STANDARD has no old name: it becomes the
-- nearest old quality below it, LOW (MP3 320 kbps). A STANDARD task that
-- would then duplicate a LOW one (the same download) is dropped first.
UPDATE download_tasks SET quality = 'FLAC_HIGHEST_RES' WHERE quality = 'HIGHEST';
UPDATE download_tasks SET quality = 'FLAC_HI_RES' WHERE quality = 'HI_RES';
UPDATE download_tasks SET quality = 'FLAC_LOSSLESS' WHERE quality = 'LOSSLESS';
DELETE FROM download_tasks
WHERE quality = 'STANDARD'
    AND EXISTS (
        SELECT 1 FROM download_tasks AS low
        WHERE low.quality = 'LOW'
            AND low."type" = download_tasks."type"
            AND coalesce(low."track_id", '') = coalesce(download_tasks."track_id", '')
            AND coalesce(low."album_id", '') = coalesce(download_tasks."album_id", '')
            AND coalesce(low."source", '') = coalesce(download_tasks."source", '')
            AND low."file_path" = download_tasks."file_path"
            AND coalesce(low."total_bytes", 0) = coalesce(download_tasks."total_bytes", 0)
    );
UPDATE download_tasks SET quality = 'LOW' WHERE quality = 'STANDARD';
