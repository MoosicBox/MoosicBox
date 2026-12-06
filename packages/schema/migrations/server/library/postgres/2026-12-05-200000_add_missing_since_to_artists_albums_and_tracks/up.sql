-- When a scan found the track's file gone, or when every track of the album,
-- or every album of the artist, went missing; NULL while it's there
ALTER TABLE artists ADD COLUMN missing_since TIMESTAMP DEFAULT NULL;
ALTER TABLE albums ADD COLUMN missing_since TIMESTAMP DEFAULT NULL;
ALTER TABLE tracks ADD COLUMN missing_since TIMESTAMP DEFAULT NULL;
