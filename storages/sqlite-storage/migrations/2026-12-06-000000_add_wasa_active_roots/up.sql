CREATE TABLE wasa_active_roots (
    device_id INTEGER NOT NULL,
    bot_jid TEXT NOT NULL,
    root_id TEXT,
    sender_jid TEXT,
    epoch BIGINT,
    live_ts BIGINT,
    root_history TEXT NOT NULL DEFAULT '{"known":{},"retired":[]}',
    PRIMARY KEY (device_id, bot_jid),
    FOREIGN KEY(device_id) REFERENCES device(id) ON DELETE CASCADE
) WITHOUT ROWID;
