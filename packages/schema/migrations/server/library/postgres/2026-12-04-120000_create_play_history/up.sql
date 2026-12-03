CREATE TABLE IF NOT EXISTS play_history (
    "id" BIGSERIAL PRIMARY KEY NOT NULL,
    "session_id" BIGINT NOT NULL,
    "track_id" TEXT NOT NULL,
    "type" VARCHAR(64) NOT NULL,
    "data" TEXT NOT NULL,
    played_at TIMESTAMP NOT NULL DEFAULT NOW()
);
CREATE INDEX ix_play_history_session ON play_history("session_id", "id");
