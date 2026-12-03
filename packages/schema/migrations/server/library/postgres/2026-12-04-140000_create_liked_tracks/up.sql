CREATE TABLE IF NOT EXISTS liked_tracks (
    "id" BIGSERIAL PRIMARY KEY NOT NULL,
    "track_id" TEXT NOT NULL,
    "type" VARCHAR(64) NOT NULL,
    "data" TEXT NOT NULL,
    created TIMESTAMP NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX ux_liked_tracks ON liked_tracks("type", "track_id");
