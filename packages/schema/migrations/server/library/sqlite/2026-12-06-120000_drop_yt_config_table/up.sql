-- The broken moosicbox_yt provider was removed; its YouTube Music config
-- table has no reader left. The new YouTube provider keeps its own config.
DROP TABLE IF EXISTS yt_config;
