CREATE TABLE wasa_active_roots (
    device_id INTEGER NOT NULL,
    bot_jid TEXT NOT NULL,
    root_id TEXT,
    sender_jid TEXT,
    source TEXT,
    epoch BIGINT,
    live_ts BIGINT,
    known_root_ids TEXT NOT NULL DEFAULT '[]',
    PRIMARY KEY (device_id, bot_jid),
    FOREIGN KEY(device_id) REFERENCES device(id) ON DELETE CASCADE
);
