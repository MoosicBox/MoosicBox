CREATE TABLE IF NOT EXISTS session_schedules (
    "id" BIGSERIAL PRIMARY KEY NOT NULL,
    "session_id" BIGINT NOT NULL,
    "action" VARCHAR(16) NOT NULL,
    "run_at" BIGINT,
    "track" TEXT,
    created TIMESTAMP NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX ux_session_schedules ON session_schedules("session_id", "action");
