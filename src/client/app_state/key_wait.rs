//! Waiting for missing app-state keys without parking the request that
//! may hold the store permit the key lookup needs.

use super::*;

impl Client {
    pub(super) async fn await_app_state_key_request<F>(
        &self,
        backend: &dyn crate::store::traits::Backend,
        missing: &[crate::AppStateKeyId],
        deadline: wacore::time::Instant,
        mut listener: event_listener::EventListener,
        request: F,
    ) -> AppStateKeyRequestProgress
    where
        F: Future<Output = AppStateKeyRequestSchedule>,
    {
        use futures::future::{Either, select};

        // The request can hold or be queued for the same store permit as the
        // key lookup. Keep polling it during the lookup and drop it before
        // the final check at the deadline.
        {
            let mut request = std::pin::pin!(request);
            loop {
                let remaining = deadline.saturating_duration_since(self.runtime.monotonic_time());
                if remaining.is_zero() {
                    break;
                }
                let notified = std::pin::pin!(rt_timeout(&*self.runtime, remaining, listener));
                // Deadline first: at expiry the request must not get one
                // more poll that could start fanout the caller gave up on.
                match select(notified, request.as_mut()).await {
                    Either::Right((schedule, _)) => {
                        return AppStateKeyRequestProgress::Scheduled(schedule);
                    }
                    Either::Left((Err(_), _)) => break,
                    Either::Left((Ok(()), _)) => {}
                }

                listener = self.initial_keys_synced_notifier.listen();
                // Bound the lookup by the same deadline: polling the request
                // past it could start peer fanout the caller already gave up
                // on, and a lookup queued behind a third party would never
                // observe the deadline at all.
                let remaining = deadline.saturating_duration_since(self.runtime.monotonic_time());
                if remaining.is_zero() {
                    break;
                }
                let check = std::pin::pin!(app_state_keys_available(backend, missing));
                let lookup = std::pin::pin!(async {
                    match select(check, request.as_mut()).await {
                        Either::Left((ready, _)) => (ready, None),
                        Either::Right((schedule, check)) => (check.await, Some(schedule)),
                    }
                });
                let expiry = std::pin::pin!(rt_timeout(
                    &*self.runtime,
                    remaining,
                    futures::future::pending::<()>(),
                ));
                let (ready, schedule) = match select(expiry, lookup).await {
                    Either::Left(_) => break,
                    Either::Right((outcome, _)) => outcome,
                };
                if ready {
                    return AppStateKeyRequestProgress::KeysReady;
                }
                if let Some(schedule) = schedule {
                    return AppStateKeyRequestProgress::Scheduled(schedule);
                }
            }
        }
        if app_state_keys_available(backend, missing).await {
            AppStateKeyRequestProgress::KeysReady
        } else {
            AppStateKeyRequestProgress::TimedOut
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{SqliteDatabase, SqliteDatabaseConfig, traits::AppSyncStore};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[tokio::test]
    async fn key_notification_keeps_polling_a_request_holding_the_write_permit() {
        let client = crate::test_utils::create_test_client_with_name("appstate_permit").await;
        let notifier = client.initial_keys_synced_notifier.clone();
        let config = SqliteDatabaseConfig::default().with_commit_barrier(Arc::new(move || {
            // Wake the key check while the write still needs a poll to release its permit.
            notifier.notify(usize::MAX);
            Box::pin(async {
                tokio::task::yield_now().await;
                Ok(())
            })
        }));
        let uri = "file:appstate-permit?mode=memory&cache=shared";
        let database = SqliteDatabase::open(uri, config).await.unwrap();
        let backend = database.create_device().await.unwrap();
        let key_id = crate::AppStateKeyId::from_vec(vec![1, 2, 3, 4]);
        let request = async {
            backend
                .set_sync_key(
                    &key_id,
                    crate::store::traits::AppStateSyncKey {
                        key_data: crate::AppStateKeyData::from_vec(vec![7; 32]),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            std::future::pending::<AppStateKeyRequestSchedule>().await
        };

        let wait = client.await_app_state_key_request(
            &backend,
            std::slice::from_ref(&key_id),
            client.runtime.monotonic_time() + Duration::from_secs(10),
            client.initial_keys_synced_notifier.listen(),
            request,
        );
        let progress = tokio::time::timeout(Duration::from_secs(2), wait)
            .await
            .expect("key lookup blocked behind the parked request");
        assert!(matches!(progress, AppStateKeyRequestProgress::KeysReady));
    }

    #[tokio::test]
    async fn key_lookup_deadline_drops_a_request_holding_the_write_permit() {
        let client = crate::test_utils::create_test_client_with_name("appstate_deadline").await;
        let notifier = client.initial_keys_synced_notifier.clone();
        // Setup commits through the same barrier; arm the park only after it.
        let armed = Arc::new(AtomicBool::new(false));
        let barrier_armed = armed.clone();
        let config = SqliteDatabaseConfig::default().with_commit_barrier(Arc::new(move || {
            if !barrier_armed.load(Ordering::SeqCst) {
                return Box::pin(async { Ok(()) });
            }
            // Wake the key check, then park the write holding its permit:
            // only the deadline dropping the request can free the lookup.
            notifier.notify(usize::MAX);
            Box::pin(async {
                std::future::pending::<()>().await;
                Ok(())
            })
        }));
        let uri = "file:appstate-deadline?mode=memory&cache=shared";
        let database = SqliteDatabase::open(uri, config).await.unwrap();
        let backend = database.create_device().await.unwrap();
        armed.store(true, Ordering::SeqCst);
        let key_id = crate::AppStateKeyId::from_vec(vec![1, 2, 3, 4]);
        // Park an unrelated write: the requested key stays absent, so the
        // final check after the drop must report the timeout.
        let parked_key_id = crate::AppStateKeyId::from_vec(vec![9, 9]);
        let request = async {
            backend
                .set_sync_key(
                    &parked_key_id,
                    crate::store::traits::AppStateSyncKey {
                        key_data: crate::AppStateKeyData::from_vec(vec![7; 32]),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            std::future::pending::<AppStateKeyRequestSchedule>().await
        };

        let wait = client.await_app_state_key_request(
            &backend,
            std::slice::from_ref(&key_id),
            client.runtime.monotonic_time() + Duration::from_millis(300),
            client.initial_keys_synced_notifier.listen(),
            request,
        );
        let progress = tokio::time::timeout(Duration::from_secs(2), wait)
            .await
            .expect("key lookup ignored the deadline behind the parked request");
        assert!(matches!(progress, AppStateKeyRequestProgress::TimedOut));
    }
}
