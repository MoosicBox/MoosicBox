-- Older versions can't use the tokens that are left
DELETE FROM magic_tokens;
ALTER TABLE magic_tokens ADD COLUMN client_id VARCHAR(64) NOT NULL DEFAULT '';
ALTER TABLE magic_tokens ADD COLUMN access_token VARCHAR(64) NOT NULL DEFAULT '';
