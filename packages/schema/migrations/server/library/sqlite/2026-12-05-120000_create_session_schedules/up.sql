CREATE TABLE IF NOT EXISTS session_schedules (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `session_id` INTEGER NOT NULL,
    `action` VARCHAR(16) NOT NULL,
    `run_at` INTEGER,
    `track` TEXT,
    `created` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE UNIQUE INDEX ux_session_schedules ON session_schedules(`session_id`, `action`);
