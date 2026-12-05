-- The tunnel settings changed while the server runs (one row, or none).
-- A NULL setting was never changed, so the server's environment decides.
CREATE TABLE IF NOT EXISTS tunnel_settings (
    "id" BIGSERIAL PRIMARY KEY NOT NULL,
    "enabled" BIGINT DEFAULT NULL,
    "server_url" TEXT DEFAULT NULL,
    updated TIMESTAMP NOT NULL DEFAULT NOW()
);
