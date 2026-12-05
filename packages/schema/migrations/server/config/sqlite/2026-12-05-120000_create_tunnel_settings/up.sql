-- The tunnel settings changed while the server runs (one row, or none).
-- A NULL setting was never changed, so the server's environment decides.
CREATE TABLE IF NOT EXISTS tunnel_settings (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `enabled` INTEGER DEFAULT NULL,
    `server_url` TEXT DEFAULT NULL,
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
