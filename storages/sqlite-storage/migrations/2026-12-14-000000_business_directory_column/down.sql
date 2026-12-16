CREATE TABLE business_directory (
    device_id INTEGER PRIMARY KEY REFERENCES device(id) ON DELETE CASCADE,
    data BLOB NOT NULL
);
INSERT INTO business_directory (device_id, data)
SELECT id, business_directory FROM device WHERE business_directory IS NOT NULL;
ALTER TABLE device DROP COLUMN business_directory;
