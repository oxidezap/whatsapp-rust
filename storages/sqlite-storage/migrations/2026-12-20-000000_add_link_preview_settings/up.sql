-- Persisted link-preview account state, one row per device: the
-- disable-link-previews preference with its sync timestamp, and the
-- primary link-preview feature bits with theirs. NULL preference
-- means sync has never established it for this account. Kept off the
-- device row so the public Device record shape does not carry it.
CREATE TABLE link_preview_settings (
    device_id INTEGER PRIMARY KEY REFERENCES device(id) ON DELETE CASCADE,
    disabled BOOL,
    disabled_at_ms BIGINT NOT NULL DEFAULT 0,
    flags INTEGER NOT NULL DEFAULT 0,
    flags_at_ms BIGINT NOT NULL DEFAULT 0
);
