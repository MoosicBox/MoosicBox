-- Older versions let every device do everything, so those that may not are
-- signed out
DELETE FROM auth_refresh_tokens
WHERE device_id IN (SELECT id FROM auth_devices WHERE rights <> 'FULL');
UPDATE auth_devices SET revoked = last_used WHERE rights <> 'FULL' AND revoked IS NULL;
DELETE FROM client_access_tokens WHERE rights <> 'FULL';
ALTER TABLE auth_devices DROP COLUMN rights;
ALTER TABLE client_access_tokens DROP COLUMN rights;
