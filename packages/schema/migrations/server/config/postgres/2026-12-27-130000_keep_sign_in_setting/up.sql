-- New servers require sign-in unless it's turned off. One that ran before, and so
-- has an identity, stays as it was: off unless it was turned on.
INSERT INTO auth_settings (require_sign_in)
SELECT 0
WHERE EXISTS (SELECT 1 FROM identity)
    AND NOT EXISTS (SELECT 1 FROM auth_settings);
