-- Verified ADV account type stored beside each device_registry row.
-- NULL means unknown. Existing rows stay NULL until a verified update
-- writes the row again.
ALTER TABLE device_registry ADD COLUMN adv_account_type INTEGER;
