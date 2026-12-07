-- A profile's YouTube settings (NULL = not set here, lower layers show
-- through), OAuth tokens, and InnerTube visitorData. At most one row.
CREATE TABLE IF NOT EXISTS youtube_config (
    "id" BIGSERIAL PRIMARY KEY NOT NULL,
    "auth_mode" TEXT,
    "cookies" TEXT,
    "po_token" TEXT,
    "preferred_audio_format" TEXT,
    "ytdlp_provisioning" TEXT,
    "extract_timeout_secs" BIGINT,
    "max_concurrent_extractions" BIGINT,
    "player_clients" TEXT,
    "min_request_interval_ms" BIGINT,
    "max_retries" BIGINT,
    "oauth_access_token" TEXT,
    "oauth_refresh_token" TEXT,
    "oauth_token_type" TEXT,
    "oauth_expires_at" BIGINT,
    "visitor_data" TEXT,
    updated TIMESTAMP NOT NULL DEFAULT NOW()
);
