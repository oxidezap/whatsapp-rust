ALTER TABLE app_state_versions DROP COLUMN label_complete;
ALTER TABLE app_state_versions DROP COLUMN label_version;
DROP TABLE IF EXISTS chat_label_memberships;
DROP TABLE IF EXISTS chat_labels;
