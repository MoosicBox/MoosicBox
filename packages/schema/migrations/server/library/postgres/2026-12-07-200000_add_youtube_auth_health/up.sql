-- Whether the profile's YouTube sign-in still works: NULL while it does,
-- else the JSON of the health (`{"state": "NEEDS_RECONNECT", "reason": ...,
-- "since": ...}`), so the "needs reconnect" prompt survives a restart.
ALTER TABLE youtube_config ADD COLUMN IF NOT EXISTS "auth_health" TEXT;
