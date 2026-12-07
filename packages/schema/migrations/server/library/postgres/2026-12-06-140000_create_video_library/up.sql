-- The Postgres counterpart of the SQLite migration of the same name: the
-- library's video catalog (videos, channels, video playlists, and the videos
-- each playlist holds, in order). Their ids at their sources are
-- `api_sources` rows whose `entity_type` is the table name (`videos`,
-- `channels`, or `video_playlists`), with a JSON copy in each row's own
-- `api_sources` column. `saved` marks the videos and channels the user added
-- themselves, rather than with a playlist (its videos) or a video (its channel).
CREATE TABLE IF NOT EXISTS channels (
    "id" BIGSERIAL PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "handle" TEXT,
    "description" TEXT,
    "thumbnails" TEXT NOT NULL DEFAULT '[]',
    "banner" TEXT,
    "subscriber_count" BIGINT,
    "source" TEXT NOT NULL,
    "api_sources" TEXT NOT NULL DEFAULT '[]',
    "hidden" BIGINT NOT NULL DEFAULT 0,
    "saved" BIGINT NOT NULL DEFAULT 0,
    created TIMESTAMP NOT NULL DEFAULT NOW(),
    updated TIMESTAMP NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS videos (
    "id" BIGSERIAL PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "duration" DOUBLE PRECISION NOT NULL DEFAULT 0,
    "channel_id" BIGINT,
    "channel_title" TEXT,
    "published_at" TIMESTAMP,
    "description" TEXT,
    "thumbnails" TEXT NOT NULL DEFAULT '[]',
    "view_count" BIGINT,
    "is_live" BIGINT NOT NULL DEFAULT 0,
    "source" TEXT NOT NULL,
    "api_sources" TEXT NOT NULL DEFAULT '[]',
    "hidden" BIGINT NOT NULL DEFAULT 0,
    "saved" BIGINT NOT NULL DEFAULT 0,
    created TIMESTAMP NOT NULL DEFAULT NOW(),
    updated TIMESTAMP NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS ix_videos_channel ON videos("channel_id");

CREATE TABLE IF NOT EXISTS video_playlists (
    "id" BIGSERIAL PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "description" TEXT,
    "owner_channel_id" BIGINT,
    "owner_channel_title" TEXT,
    "item_count" BIGINT,
    "thumbnails" TEXT NOT NULL DEFAULT '[]',
    "source" TEXT NOT NULL,
    "api_sources" TEXT NOT NULL DEFAULT '[]',
    "hidden" BIGINT NOT NULL DEFAULT 0,
    created TIMESTAMP NOT NULL DEFAULT NOW(),
    updated TIMESTAMP NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS ix_video_playlists_owner ON video_playlists("owner_channel_id");

CREATE TABLE IF NOT EXISTS video_playlist_items (
    "playlist_id" BIGINT NOT NULL,
    "video_id" BIGINT NOT NULL,
    "position" BIGINT NOT NULL,
    PRIMARY KEY ("playlist_id", "position")
);
CREATE INDEX IF NOT EXISTS ix_video_playlist_items_video ON video_playlist_items("video_id");
