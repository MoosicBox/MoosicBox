-- What a profile's downloads include when a request doesn't say (one row, or none for the defaults)
CREATE TABLE IF NOT EXISTS downloader_settings (
    "id" BIGSERIAL PRIMARY KEY NOT NULL,
    "download_album_cover" BIGINT NOT NULL DEFAULT 1,
    "download_artist_cover" BIGINT NOT NULL DEFAULT 1,
    updated TIMESTAMP NOT NULL DEFAULT NOW()
);
