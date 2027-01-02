use super::*;

pub(super) enum LidPnLookupDirection {
    Lid,
    Phone,
}

pub(super) enum LidPnMappingLookup<'a> {
    Lid(&'a str),
    Phone(&'a str),
}

#[inline(never)]
pub(super) fn read_lid_pn_mapping(
    conn: &mut SqliteConnection,
    device_id: i32,
    lookup: LidPnMappingLookup<'_>,
) -> Result<Option<LidPnMappingEntry>> {
    read_lid_pn_mapping_diesel(conn, device_id, lookup).map_err(database_error)
}

pub(super) fn read_lid_pn_mapping_diesel(
    conn: &mut SqliteConnection,
    device_id: i32,
    lookup: LidPnMappingLookup<'_>,
) -> std::result::Result<Option<LidPnMappingEntry>, DieselError> {
    let query = lid_pn_mapping::table
        .filter(lid_pn_mapping::device_id.eq(device_id))
        .select((
            lid_pn_mapping::lid,
            lid_pn_mapping::phone_number,
            lid_pn_mapping::created_at,
            lid_pn_mapping::learning_source,
            lid_pn_mapping::updated_at,
        ));
    let row: Option<(String, String, i64, String, i64)> = match lookup {
        LidPnMappingLookup::Lid(lid) => query.filter(lid_pn_mapping::lid.eq(lid)).first(conn),
        LidPnMappingLookup::Phone(phone) => query
            .filter(lid_pn_mapping::phone_number.eq(phone))
            .order(lid_pn_mapping::updated_at.desc())
            .first(conn),
    }
    .optional()?;
    Ok(row.map(
        |(lid, phone_number, created_at, learning_source, updated_at)| LidPnMappingEntry {
            lid,
            phone_number,
            created_at,
            updated_at,
            learning_source,
        },
    ))
}

pub(super) fn lid_pn_owner_snapshot(
    conn: &mut SqliteConnection,
    device_id: i32,
    phones: &[String],
    lids: &[String],
) -> std::result::Result<wacore::store::lid_pn_changes::LidPnOwnerSnapshot, DieselError> {
    let mut snapshot = wacore::store::lid_pn_changes::LidPnOwnerSnapshot::default();
    for lid in lids {
        let row = read_lid_pn_mapping_diesel(conn, device_id, LidPnMappingLookup::Lid(lid))?;
        snapshot.by_lid.insert(lid.clone(), row);
    }
    for phone in phones {
        let row = read_lid_pn_mapping_diesel(conn, device_id, LidPnMappingLookup::Phone(phone))?;
        snapshot.by_phone.insert(phone.clone(), row);
    }
    Ok(snapshot)
}

pub(super) fn put_lid_mappings_reporting_tx(
    conn: &mut SqliteConnection,
    device_id: i32,
    entries: &[LidPnMappingEntry],
    reporting: wacore::store::lid_pn_changes::LidPnChangeReporting,
) -> std::result::Result<Vec<wacore::store::lid_pn_changes::LidPnStoredChange>, DieselError> {
    use wacore::store::lid_pn_changes::{LidPnChangeReporting, LidPnOwnerSnapshot};
    conn.immediate_transaction::<_, DieselError, _>(|conn| {
        if reporting == LidPnChangeReporting::Disabled {
            for entry in entries {
                crate::upsert_queries::UpsertLidPnMapping { entry, device_id }.execute(conn)?;
            }
            return Ok(Vec::new());
        }
        let (mut phones, lids) = LidPnOwnerSnapshot::probe_keys(entries);
        let mut before = lid_pn_owner_snapshot(conn, device_id, &[], &lids)?;
        for phone in before.previous_phones(entries) {
            if !phones.contains(&phone) {
                phones.push(phone);
            }
        }
        before.by_phone = lid_pn_owner_snapshot(conn, device_id, &phones, &[])?.by_phone;
        for entry in entries {
            crate::upsert_queries::UpsertLidPnMapping { entry, device_id }.execute(conn)?;
        }
        let after = lid_pn_owner_snapshot(conn, device_id, &phones, &lids)?;
        Ok(before.diff(&after, entries))
    })
}
