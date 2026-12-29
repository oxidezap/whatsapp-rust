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
        match runtime {
            Some(runtime) => timeout(&*runtime, budget, work).await.ok(),
            None => work.now_or_never(),
        }
    }

    // The phone key prevents discovery after the forward row expires. Each
    // former owner also needs an independent exclusion if that row survives.
    pub(super) async fn save_retirement(&self, row: Arc<CachedMapping>) {
        let phone = &row.phone_number;
        futures::join!(
            self.write_marker(marker_key(phone, Some(&row.lid)).into(), &row),
            self.write_marker(marker_key(phone, None).into(), &row),
        );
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

    async fn read_marker(
        &self,
        phone: &str,
        lid: Option<&str>,
    ) -> CacheResult<Option<Arc<CachedMapping>>> {
        let key = marker_key(phone, lid);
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
            let (pair, any) = futures::join!(
                async {
                    match lid {
                        Some(_) => self.read_marker(phone, lid).await,
                        None => Ok(None),
                    }
                },
                self.read_marker(phone, None),
            );
            let newest = local
                .into_iter()
                .chain(pair.as_ref().ok().and_then(|r| r.clone()))
                .chain(any.as_ref().ok().and_then(|r| r.clone()))
                .filter(applies)
                .max_by_key(|row| row.created_at);
            if newest.is_none() {
                pair?;
                any?;
            }
            Ok(newest)
        }))
    }
}
