-- Signed ML-KEM-1024 (Kyber) prekeys for post-quantum (PQXDH) sessions.
-- IDs are 3 bytes on the wire and stay below 2^24 - 1.
CREATE TABLE kyber_prekeys (
    id INTEGER NOT NULL CHECK (id >= 0 AND id < 16777215),
    record BLOB NOT NULL,
    last_resort BOOLEAN NOT NULL,
    uploaded BOOLEAN NOT NULL DEFAULT FALSE,
    created_at BIGINT NOT NULL,
    device_id INTEGER NOT NULL,
    PRIMARY KEY (id, device_id)
);

-- The wrapping ID counter and whether the Kyber upload followed the last
-- classic prekey SET.
CREATE TABLE kyber_state (
    device_id INTEGER PRIMARY KEY NOT NULL,
    next_key_id INTEGER NOT NULL,
    migrated BOOLEAN NOT NULL
);
