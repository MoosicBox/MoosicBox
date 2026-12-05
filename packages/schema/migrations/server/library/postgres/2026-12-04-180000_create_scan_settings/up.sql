-- How a profile's library is scanned (one row, or none for the defaults)
CREATE TABLE IF NOT EXISTS scan_settings (
    "id" BIGSERIAL PRIMARY KEY NOT NULL,
    "auto_scan" BIGINT NOT NULL DEFAULT 0,
    updated TIMESTAMP NOT NULL DEFAULT NOW()
);
