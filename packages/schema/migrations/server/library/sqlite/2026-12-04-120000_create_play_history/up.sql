CREATE TABLE IF NOT EXISTS play_history (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `session_id` INTEGER NOT NULL,
    `track_id` TEXT NOT NULL,
    `type` VARCHAR(64) NOT NULL,
    `data` TEXT NOT NULL,
    `played_at` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE INDEX ix_play_history_session ON play_history(`session_id`, `id`);
