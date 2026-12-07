-- The InnerTube client an OAuth sign-in's account requests work through
-- (`WEB`, or `TV` when the web client rejects the token), so it isn't
-- rediscovered after a restart. NULL until one has worked.
ALTER TABLE youtube_config ADD COLUMN IF NOT EXISTS "account_client" TEXT;
