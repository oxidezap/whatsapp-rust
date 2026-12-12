CREATE TABLE business_directory (
    device_id INTEGER PRIMARY KEY REFERENCES device(id) ON DELETE CASCADE,
    data BLOB NOT NULL
);
