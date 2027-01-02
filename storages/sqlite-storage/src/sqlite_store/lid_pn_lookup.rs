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
            .then_order_by(lid_pn_mapping::lid.desc())
            .first(conn),
    }
    .optional()
    .map_err(database_error)?;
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
