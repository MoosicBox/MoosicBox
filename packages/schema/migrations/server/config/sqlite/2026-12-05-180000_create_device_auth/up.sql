-- Device sign-in: the keys access tokens are signed with, the devices that
-- paired, their refresh tokens (only as SHA-256 hashes) and whether the server
-- requires sign-in. Times are seconds since the Unix epoch.
CREATE TABLE IF NOT EXISTS auth_signing_keys (
    `id` TEXT PRIMARY KEY NOT NULL,
    `secret_key` TEXT NOT NULL,
    `created` INTEGER NOT NULL
);

-- A signed-out device keeps its row, with the time it was signed out in
-- `revoked`, so the list of devices shows who had access.
CREATE TABLE IF NOT EXISTS auth_devices (
    `id` TEXT PRIMARY KEY NOT NULL,
    `name` TEXT NOT NULL,
    `owner` INTEGER NOT NULL DEFAULT 0,
    `created` INTEGER NOT NULL,
    `last_used` INTEGER NOT NULL,
    `revoked` INTEGER DEFAULT NULL
);

-- A refresh token works once: `used` is set when it's exchanged, and using it
-- again signs its device out.
CREATE TABLE IF NOT EXISTS auth_refresh_tokens (
    `token_hash` TEXT PRIMARY KEY NOT NULL,
    `device_id` TEXT NOT NULL,
    `created` INTEGER NOT NULL,
    `expires` INTEGER NOT NULL,
    `used` INTEGER DEFAULT NULL
);

CREATE INDEX IF NOT EXISTS auth_refresh_tokens_device_id ON auth_refresh_tokens (`device_id`);

-- One row, or none for the defaults.
CREATE TABLE IF NOT EXISTS auth_settings (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `require_sign_in` INTEGER NOT NULL DEFAULT 0
);
