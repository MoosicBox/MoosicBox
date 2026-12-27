-- Off is what older versions do without a setting
DELETE FROM auth_settings WHERE require_sign_in = 0;
