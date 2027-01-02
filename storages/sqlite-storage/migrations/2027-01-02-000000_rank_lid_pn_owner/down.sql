DROP INDEX idx_lid_pn_mapping_phone;
CREATE INDEX idx_lid_pn_mapping_phone ON lid_pn_mapping(phone_number, device_id);
