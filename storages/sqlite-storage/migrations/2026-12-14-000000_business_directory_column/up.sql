ALTER TABLE device ADD COLUMN business_directory BLOB;
UPDATE device
SET business_directory = (
    SELECT data FROM business_directory
    WHERE business_directory.device_id = device.id
)
WHERE EXISTS (
    SELECT 1 FROM business_directory
    WHERE business_directory.device_id = device.id
);
DROP TABLE business_directory;
