CREATE TABLE IF NOT EXISTS chat_label_entries (
    device_id INTEGER NOT NULL,
    label_id TEXT NOT NULL,
    chat_jid TEXT NOT NULL,
    name TEXT,
    color INTEGER,
    predefined_id INTEGER,
    order_index INTEGER,
    is_active BOOLEAN,
    list_type INTEGER,
    is_immutable BOOLEAN,
    mute_end_time_ms BIGINT,
    action_timestamp_ms BIGINT,
    PRIMARY KEY (device_id, label_id, chat_jid),
    CHECK ((chat_jid = '') = (name IS NOT NULL))
) WITHOUT ROWID;
