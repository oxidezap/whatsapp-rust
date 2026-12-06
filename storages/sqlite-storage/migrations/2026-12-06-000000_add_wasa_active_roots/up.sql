CREATE TABLE wasa_active_roots (
    bot_jid TEXT NOT NULL,
    device_id INTEGER NOT NULL,
    root_id TEXT NOT NULL,
    epoch BIGINT,
    PRIMARY KEY (bot_jid, device_id)
);
