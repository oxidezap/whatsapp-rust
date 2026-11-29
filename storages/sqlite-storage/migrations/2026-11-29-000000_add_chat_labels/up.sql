CREATE TABLE chat_labels (
    device_id INTEGER NOT NULL,
    label_id TEXT NOT NULL,
    name TEXT NOT NULL,
    color INTEGER,
    predefined_id INTEGER,
    order_index INTEGER,
    is_active BOOLEAN,
    list_type INTEGER,
    is_immutable BOOLEAN,
    mute_end_time_ms BIGINT,
    action_timestamp_ms BIGINT,
    PRIMARY KEY (device_id, label_id)
);

CREATE TABLE chat_label_memberships (
    device_id INTEGER NOT NULL,
    label_id TEXT NOT NULL,
    chat_jid TEXT NOT NULL,
    action_timestamp_ms BIGINT,
    PRIMARY KEY (device_id, label_id, chat_jid)
);

CREATE TABLE app_state_label_state (
    device_id INTEGER NOT NULL PRIMARY KEY,
    version BIGINT NOT NULL,
    complete BOOLEAN NOT NULL
);
