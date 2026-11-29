ALTER TABLE app_state_versions DROP COLUMN label_flags;
ALTER TABLE app_state_versions DROP COLUMN label_version;
DROP TABLE IF EXISTS chat_label_entries;
