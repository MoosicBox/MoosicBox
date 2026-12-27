-- Direct connections: the server's own key, and the keys its signed-in devices
-- connect with, all as 64 hex digits.
CREATE TABLE IF NOT EXISTS direct_connection_keys (
    `secret_key` TEXT PRIMARY KEY NOT NULL
);

-- `device_id` is an ID in `auth_devices`. A device signed out loses its row.
CREATE TABLE IF NOT EXISTS direct_connection_devices (
    `device_id` TEXT PRIMARY KEY NOT NULL,
    `public_key` TEXT NOT NULL UNIQUE
);
