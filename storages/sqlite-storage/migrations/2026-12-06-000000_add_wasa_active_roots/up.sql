CREATE TABLE wasa_active_roots (
    bot_jid TEXT NOT NULL,
    device_id INTEGER NOT NULL,
    root_id TEXT NOT NULL,
    epoch BIGINT,
    live_ts BIGINT,
    PRIMARY KEY (bot_jid, device_id),
    FOREIGN KEY(device_id) REFERENCES device(id) ON DELETE CASCADE
);
