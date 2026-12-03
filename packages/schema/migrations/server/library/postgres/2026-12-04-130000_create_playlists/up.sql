CREATE TABLE IF NOT EXISTS playlists (
    "id" BIGSERIAL PRIMARY KEY NOT NULL,
    "name" TEXT NOT NULL,
    created TIMESTAMP NOT NULL DEFAULT NOW(),
    updated TIMESTAMP NOT NULL DEFAULT NOW()
);
CREATE TABLE IF NOT EXISTS playlist_tracks (
    "id" BIGSERIAL PRIMARY KEY NOT NULL,
    "playlist_id" BIGINT NOT NULL,
    "track_id" TEXT NOT NULL,
    "type" VARCHAR(64) NOT NULL,
    "duration" DOUBLE PRECISION NOT NULL DEFAULT 0,
    "data" TEXT NOT NULL
);
CREATE INDEX ix_playlist_tracks_playlist ON playlist_tracks("playlist_id", "id");
