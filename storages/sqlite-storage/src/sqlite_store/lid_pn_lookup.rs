use super::*;
use wacore::store::lid_pn_changes::{LidPnBatchEntry, LidPnDeltaBuilder, lid_pn_batch};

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
            .order((
                lid_pn_mapping::updated_at.desc(),
                lid_pn_mapping::lid.desc(),
            ))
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

pub(super) fn put_lid_mappings_tx(
    conn: &mut SqliteConnection,
    device_id: i32,
    entries: &[LidPnMappingEntry],
) -> std::result::Result<LidPnDelta, DieselError> {
    let batch = lid_pn_batch(entries);
    conn.immediate_transaction(|conn| {
        let mut delta = LidPnDeltaBuilder::default();
        for LidPnBatchEntry {
            row: entry,
            created_at,
        } in batch
        {
            let Some((old_phone, old_rank, rival, rival_rank, fallback, fallback_rank)) =
                (crate::upsert_queries::UpsertLidPnMapping {
                    entry,
                    device_id,
                    created_at,
                })
                .get_result::<OwnerRows>(conn)
                .optional()?
            else {
                continue;
            };
            let lid = entry.lid.as_str();
            let old = old_rank.map(|rank| (rank, lid));
            let target = rival_rank.zip(rival.as_deref());
            let old_target = old.filter(|_| old_phone.as_deref() == Some(&entry.phone_number));
            delta.owners(
                entry.phone_number.clone(),
                owner(old_target, target),
                owner(Some((entry.updated_at, lid)), target),
            );
            if let Some(phone) = &old_phone
                && phone != &entry.phone_number
            {
                let rival = fallback_rank.zip(fallback.as_deref());
                delta.owners(phone.clone(), owner(old, rival), fallback);
            }
            delta.write(entry, old_phone);
        }
        Ok(delta.finish())
    })
}

type OwnerRows = (
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<i64>,
);

fn owner(left: Option<(i64, &str)>, right: Option<(i64, &str)>) -> Option<String> {
    left.max(right).map(|(_, lid)| lid.to_owned())
}
