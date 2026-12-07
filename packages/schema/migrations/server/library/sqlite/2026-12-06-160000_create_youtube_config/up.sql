-- A profile's YouTube settings (NULL = not set here, lower layers show
-- through), OAuth tokens, and InnerTube visitorData. At most one row.
CREATE TABLE IF NOT EXISTS youtube_config (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `auth_mode` TEXT,
    `cookies` TEXT,
    `po_token` TEXT,
    `preferred_audio_format` TEXT,
    `ytdlp_provisioning` TEXT,
    `extract_timeout_secs` INTEGER,
    `max_concurrent_extractions` INTEGER,
    `player_clients` TEXT,
    `min_request_interval_ms` INTEGER,
    `max_retries` INTEGER,
    `oauth_access_token` TEXT,
    `oauth_refresh_token` TEXT,
    `oauth_token_type` TEXT,
    `oauth_expires_at` INTEGER,
    `visitor_data` TEXT,
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
