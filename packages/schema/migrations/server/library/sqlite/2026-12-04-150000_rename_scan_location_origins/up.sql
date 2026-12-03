-- 2025-05-31-110603_update_api_source_id_structure renamed sources everywhere
-- but here, leaving origins that no longer parse. An old origin whose new name
-- already exists is a duplicate, so it goes rather than breaking the unique index.
DELETE FROM scan_locations WHERE origin = 'TIDAL' AND EXISTS (SELECT 1 FROM scan_locations renamed WHERE renamed.origin = 'API:Tidal' AND coalesce(renamed.path, '') = coalesce(scan_locations.path, ''));
UPDATE scan_locations SET origin = 'API:Tidal' WHERE origin = 'TIDAL';
DELETE FROM scan_locations WHERE origin = 'QOBUZ' AND EXISTS (SELECT 1 FROM scan_locations renamed WHERE renamed.origin = 'API:Qobuz' AND coalesce(renamed.path, '') = coalesce(scan_locations.path, ''));
UPDATE scan_locations SET origin = 'API:Qobuz' WHERE origin = 'QOBUZ';
DELETE FROM scan_locations WHERE origin = 'YT' AND EXISTS (SELECT 1 FROM scan_locations renamed WHERE renamed.origin = 'API:Yt' AND coalesce(renamed.path, '') = coalesce(scan_locations.path, ''));
UPDATE scan_locations SET origin = 'API:Yt' WHERE origin = 'YT';
