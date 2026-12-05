CREATE TABLE IF NOT EXISTS session_schedule_runs (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `session_id` INTEGER NOT NULL,
    `schedule_id` INTEGER NOT NULL,
    `action` VARCHAR(16) NOT NULL,
    `due_at` INTEGER NOT NULL,
    `ran_at` INTEGER NOT NULL,
    `result` VARCHAR(16) NOT NULL,
    `error` TEXT
);
CREATE INDEX ix_session_schedule_runs_session_id ON session_schedule_runs(`session_id`);
