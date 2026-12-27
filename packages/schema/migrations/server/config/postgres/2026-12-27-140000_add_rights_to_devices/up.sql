-- What a device may do: LISTEN_ONLY, PLAYER or FULL. Every device could do
-- everything before, and still can.
ALTER TABLE auth_devices ADD COLUMN rights VARCHAR(16) NOT NULL DEFAULT 'FULL';
ALTER TABLE client_access_tokens ADD COLUMN rights VARCHAR(16) NOT NULL DEFAULT 'FULL';
