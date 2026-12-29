use super::*;
use std::time::Duration;
use wacore::runtime::{Runtime, timeout};

const MARKER_BUDGET: Duration = Duration::from_millis(250);
const REPAIR_BUDGET: Duration = Duration::from_secs(1);

fn marker_key(phone: &str, lid: Option<&str>) -> String {
    match lid {
        Some(lid) => format!("retired:{phone}:{lid}"),
        None => format!("retired:{phone}"),
    }
}

impl LidPnCache {
    pub(in super::super) fn attach_host_runtime(&mut self, runtime: &Arc<dyn Runtime>) {
        if self.has_custom_store() {
            self.mapping_aux
                .get_mut()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert_default()
                .host_runtime = Some(runtime.clone());
        }
    }

    async fn marker_io<T>(&self, budget: Duration, work: impl Future<Output = T>) -> Option<T> {
        use futures::FutureExt;
        let runtime = self
            .mapping_aux
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|aux| aux.host_runtime.clone());
        let work = std::pin::pin!(work);
        match runtime {
            Some(runtime) => timeout(&*runtime, budget, work).await.ok(),
            None => work.now_or_never(),
        }
    }

    // The phone key prevents discovery after the forward row expires. Each
    // former owner also needs an independent exclusion if that row survives.
    pub(super) async fn save_retirement(&self, row: Arc<CachedMapping>) {
        let phone = &row.phone_number;
        futures::future::join(
            self.write_marker(marker_key(phone, Some(&row.lid)).into(), &row),
            self.write_marker(marker_key(phone, None).into(), &row),
        )
        .await;
    }

    async fn write_marker(&self, key: Arc<str>, row: &Arc<CachedMapping>) {
        let write = || self.pn_to_entry.try_insert(key.clone(), row.clone());
        if matches!(self.marker_io(MARKER_BUDGET, write()).await, Some(Ok(()))) {
            return;
        }
        // A host may have accepted a timed-out write. Recheck before one
        // bounded retry and never roll a newer retirement back.
        let saved = self
            .marker_io(REPAIR_BUDGET, async {
                if let Ok(Some(stored)) = self.pn_to_entry.get_checked(key.as_ref()).await
                    && stored.is_retired_phone_observation()
                    && stored.phone_number == row.phone_number
                    && stored.created_at >= row.created_at
                    && (stored.lid == row.lid || stored.created_at > row.created_at)
                {
                    return true;
                }
                write().await.is_ok()
            })
            .await;
        if saved != Some(true) {
            log::warn!("Host cache could not confirm a phone retirement");
        }
    }

    async fn read_marker(&self, key: Option<String>) -> CacheResult<Option<Arc<CachedMapping>>> {
        let Some(key) = key else { return Ok(None) };
        self.marker_io(MARKER_BUDGET, self.pn_to_entry.get_checked(key.as_str()))
            .await
            .ok_or_else(|| {
                wacore::store::cache::CacheError::new(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "phone retirement lookup timed out",
                ))
            })?
    }

    pub(super) fn retained_retirement<'a>(
        &'a self,
        phone: &'a str,
        lid: Option<&'a str>,
        minimum: i64,
    ) -> impl Future<Output = CacheResult<Option<Arc<CachedMapping>>>> + 'a {
        use futures::future::Either;
        if self.is_unbounded_local() {
            return Either::Left(std::future::ready(Ok(None)));
        }
        Either::Right(Box::pin(async move {
            let applies = |row: &Arc<CachedMapping>| {
                row.is_retired_phone_observation()
                    && row.phone_number.as_ref() == phone
                    && lid.is_none_or(|lid| row.lid.as_ref() == lid)
                    && row.created_at >= minimum
            };
            let local = self.device_phone_entry(phone).await.filter(applies);
            if !self.pn_to_entry.is_custom() {
                return Ok(local);
            }
            // A partial write can leave either host record newer. Read both
            // within one deadline and retain the strongest matching exclusion.
            let (pair, any) = futures::future::join(
                self.read_marker(lid.map(|id| marker_key(phone, Some(id)))),
                self.read_marker(Some(marker_key(phone, None))),
            )
            .await;
            let mut newest = local;
            let mut failure = None;
            for result in [pair, any] {
                match result {
                    Ok(Some(row))
                        if applies(&row)
                            && newest
                                .as_ref()
                                .is_none_or(|old| old.created_at < row.created_at) =>
                    {
                        newest = Some(row);
                    }
                    Err(error) => failure = Some(error),
                    _ => {}
                }
            }
            match (newest, failure) {
                (None, Some(error)) => Err(error),
                (row, _) => Ok(row),
            }
        }))
    }
}
