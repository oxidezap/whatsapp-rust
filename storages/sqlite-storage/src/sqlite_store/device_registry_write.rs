use super::*;

fn upsert_registry_record(
    conn: &mut SqliteConnection,
    device_id: i32,
    now: i32,
    record: &DeviceListRecord,
    devices_json: &str,
    update: DeviceAccountTypeUpdate,
) -> QueryResult<Option<DeviceRegistryChange>> {
    use crate::upsert_queries::{UpsertDeviceRegistryPreserve, UpsertDeviceRegistryTyped};

    let raw_id = record.raw_id.map(|id| id as i32);
    let query = UpsertDeviceRegistryPreserve {
        user_id: record.user.as_ref(),
        devices_json,
        timestamp: record.timestamp,
        phash: record.phash.as_deref(),
        device_id,
        updated_at: now,
        raw_id,
    };
    let account_type = match update {
        DeviceAccountTypeUpdate::Preserve => query.get_result::<Option<i32>>(conn),
        update => {
            let adv_account_type = match update {
                DeviceAccountTypeUpdate::Store(value) => Some(value.to_i32()),
                _ => None,
            };
            UpsertDeviceRegistryTyped {
                user_id: query.user_id,
                devices_json,
                timestamp: query.timestamp,
                phash: query.phash,
                device_id,
                updated_at: now,
                raw_id,
                adv_account_type,
            }
            .get_result::<Option<i32>>(conn)
        }
    }
    .optional()?;
    Ok(account_type.map(|value| DeviceRegistryChange::Stored {
        record: record.clone(),
        account_type: value.and_then(ADVEncryptionType::from_i32),
    }))
}

impl SqliteStore {
    pub(super) async fn update_device_list_rows(
        &self,
        records: Vec<DeviceListRecord>,
        updates: impl ExactSizeIterator<Item = DeviceAccountTypeUpdate> + DoubleEndedIterator,
        label: &'static str,
    ) -> Result<DeviceRegistryDelta> {
        if records.len() != updates.len() {
            return Err(StoreError::Validation(format!(
                "device list and account type counts differ (records: {}, updates: {})",
                records.len(),
                updates.len()
            )));
        }
        if records.is_empty() {
            return Ok(DeviceRegistryDelta::default());
        }
        let device_id = self.device_id;
        let now = self.wall_time_i32()?;
        let prepared = device_registry_batch(records, updates)
            .into_iter()
            .map(|(record, update)| {
                let json = serde_json::to_string(&*record.devices)
                    .map_err(|e| StoreError::Serialization(Box::new(e)))?;
                Ok((record, update, json))
            })
            .collect::<Result<Vec<_>>>()?;
        let prepared = Arc::new(prepared);
        self.with_retry(label, move || {
            let prepared = Arc::clone(&prepared);
            Box::new(move |conn: &mut SqliteConnection| {
                conn.transaction::<_, DieselError, _>(|conn| {
                    let mut changes = Vec::new();
                    for (record, update, json) in prepared.iter() {
                        changes.extend(upsert_registry_record(
                            conn, device_id, now, record, json, *update,
                        )?);
                    }
                    Ok(changes.into())
                })
            })
        })
        .await
    }

    pub(super) async fn update_device_list_inner(
        &self,
        record: DeviceListRecord,
        update: DeviceAccountTypeUpdate,
    ) -> Result<DeviceRegistryDelta> {
        let device_id = self.device_id;
        let json = serde_json::to_string(&*record.devices)
            .map_err(|e| StoreError::Serialization(Box::new(e)))?;
        let now = self.wall_time_i32()?;
        self.write_blocking(move |conn| {
            let change = upsert_registry_record(conn, device_id, now, &record, &json, update)
                .map_err(database_error)?;
            Ok(change.into_iter().collect::<Vec<_>>().into())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::create_test_store;
    use super::*;
    use diesel::connection::{InstrumentationEvent, SimpleConnection};
    use std::sync::Mutex;
    use wacore::store::InMemoryBackend;

    #[tokio::test]
    async fn registry_delta_is_the_final_record_and_uses_one_statement_per_key() {
        let store = create_test_store().await;
        store.create().await.unwrap();
        let memory = InMemoryBackend::new();
        let record = |user: &str, timestamp: i64| DeviceListRecord {
            user: user.into(),
            devices: vec![DeviceInfo::new(1, None)].into_boxed_slice(),
            timestamp,
            phash: None,
            raw_id: None,
        };
        let user = "12025550101";
        let other = "12025550102";
        let statements = Arc::new(Mutex::new(Vec::new()));
        {
            let mut conn = store.pool.get().unwrap();
            let observed = Arc::clone(&statements);
            conn.set_instrumentation(move |event: InstrumentationEvent<'_>| {
                if let InstrumentationEvent::StartQuery { query, .. } = event {
                    observed.lock().unwrap().push(query.to_string());
                }
            });
        }

        for expected in [2, 0] {
            let records = vec![record(user, 1), record(other, 1), record(user, 2)];
            let updates = vec![
                DeviceAccountTypeUpdate::Store(ADVEncryptionType::HOSTED),
                DeviceAccountTypeUpdate::Clear,
                DeviceAccountTypeUpdate::Preserve,
            ];
            statements.lock().unwrap().clear();
            let sqlite = store
                .update_device_lists_with_account_types(records.clone(), updates.clone())
                .await
                .unwrap();
            assert_eq!(
                sqlite,
                memory
                    .update_device_lists_with_account_types(records, updates)
                    .await
                    .unwrap()
            );
            assert_eq!(sqlite.changes().len(), expected);
            if expected != 0 {
                assert!(
                    matches!(&sqlite.changes()[0], DeviceRegistryChange::Stored { record, account_type: None }
                    if record.user.as_ref() == other)
                );
                assert!(
                    matches!(&sqlite.changes()[1], DeviceRegistryChange::Stored { record, account_type: Some(ADVEncryptionType::HOSTED) }
                    if record.user.as_ref() == user && record.timestamp == 2)
                );
            }
            let statements = statements.lock().unwrap();
            let writes: Vec<_> = statements
                .iter()
                .filter(|sql| sql.contains("device_registry"))
                .collect();
            assert_eq!(writes.len(), 2, "{statements:?}");
            assert!(writes.iter().all(|sql| sql.starts_with("INSERT")));
        }
        {
            let mut conn = store.pool.get().unwrap();
            conn.batch_execute(
                "CREATE TRIGGER test_failed_device_batch BEFORE UPDATE ON device_registry
                  WHEN NEW.user_id = '12025550102'
                  BEGIN SELECT RAISE(ABORT, 'failed registry write'); END",
            )
            .unwrap();
        }
        assert!(
            store
                .update_device_lists(vec![record(user, 3), record(other, 3)])
                .await
                .is_err()
        );
        assert_eq!(store.get_devices(user).await.unwrap().unwrap().timestamp, 2);
        for expected in [1, 0] {
            let delta = store.delete_devices(user).await.unwrap();
            assert_eq!(delta, memory.delete_devices(user).await.unwrap());
            assert_eq!(delta.changes().len(), expected);
        }
    }
}
