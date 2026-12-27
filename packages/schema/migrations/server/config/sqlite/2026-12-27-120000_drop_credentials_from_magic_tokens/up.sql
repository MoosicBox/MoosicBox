-- A magic token signs a device in with tokens of its own, so it no longer
-- keeps the tunnel's credentials to hand out.
ALTER TABLE magic_tokens DROP COLUMN client_id;
ALTER TABLE magic_tokens DROP COLUMN access_token;
