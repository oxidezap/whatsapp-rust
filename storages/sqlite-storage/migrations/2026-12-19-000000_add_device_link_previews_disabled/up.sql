-- Persisted link-preview account state beside each device row: the
-- disable-link-previews preference with its sync timestamp, and the
-- primary's link-preview feature bits with theirs. NULL preference
-- means sync has never established it for this account.
ALTER TABLE device ADD COLUMN link_previews_disabled BOOL;
ALTER TABLE device ADD COLUMN link_previews_disabled_at_ms BIGINT NOT NULL DEFAULT 0;
ALTER TABLE device ADD COLUMN primary_link_preview_flags INTEGER NOT NULL DEFAULT 0;
ALTER TABLE device ADD COLUMN primary_link_preview_flags_at_ms BIGINT NOT NULL DEFAULT 0;
