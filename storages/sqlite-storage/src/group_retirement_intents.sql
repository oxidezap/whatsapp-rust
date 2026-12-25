CREATE TABLE IF NOT EXISTS group_retirement_intents (
    device_id INTEGER NOT NULL REFERENCES device(id) ON DELETE CASCADE,
    group_jid TEXT NOT NULL,
    token BLOB NOT NULL,
    PRIMARY KEY (device_id, group_jid)
) WITHOUT ROWID;
