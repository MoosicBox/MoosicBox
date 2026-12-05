CREATE TABLE IF NOT EXISTS session_schedule_runs (
    "id" BIGSERIAL PRIMARY KEY NOT NULL,
    "session_id" BIGINT NOT NULL,
    "schedule_id" BIGINT NOT NULL,
    "action" VARCHAR(16) NOT NULL,
    "due_at" BIGINT NOT NULL,
    "ran_at" BIGINT NOT NULL,
    "result" VARCHAR(16) NOT NULL,
    "error" TEXT
);
CREATE INDEX ix_session_schedule_runs_session_id ON session_schedule_runs("session_id");
