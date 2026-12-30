use super::*;
use std::time::Duration;
use wacore::runtime::{Runtime, timeout};

const MARKER_BUDGET: Duration = Duration::from_millis(250);
pub(super) const REPAIR_BUDGET: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
pub(super) enum RetirementQuery<'a> {
    Session(&'a CachedMapping),
    Ownership(Option<&'a str>),
    Historical(&'a str),
}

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

    pub(super) async fn host_io<T>(
        &self,
        budget: Duration,
        work: impl Future<Output = T>,
    ) -> Option<T> {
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
    pub(super) fn save_retirement(
        &self,
        row: Arc<CachedMapping>,
    ) -> wacore::runtime::BoxFuture<'_, ()> {
        Box::pin(async move {
            let phone = &row.phone_number;
            let Ok(write) = self.pn_to_entry.ordered_write(&row, row.created_at) else {
                log::warn!("Could not prepare phone retirement");
                return;
            };
            futures::future::join(
                self.write_marker(marker_key(phone, Some(&row.lid)), &row, &write),
                self.write_marker(marker_key(phone, None), &row, &write),
            )
            .await;
        })
    }

    async fn write_marker(
        &self,
        key: String,
        row: &CachedMapping,
        write: &crate::cache_store::ordered::OrderedWrite<'_>,
    ) {
        if matches!(
            self.host_io(MARKER_BUDGET, write.set(&key)).await,
            Some(Ok(()))
        ) {
            return;
        }
        // Read-back can avoid a duplicate retry. Only the host can order
        // an already submitted write that completes after this deadline.
        let saved = self
            .host_io(REPAIR_BUDGET, async {
                if let Ok(Some(stored)) = self.pn_to_entry.get_checked(key.as_str()).await
                    && stored.is_retired_phone_observation()
                    && stored.phone_number == row.phone_number
                    && stored.created_at >= row.created_at
                    && (stored.lid == row.lid || stored.created_at > row.created_at)
                {
                    return true;
                }
                write.set(&key).await.is_ok()
            })
            .await;
        if saved != Some(true) {
            log::warn!("Host cache could not confirm a phone retirement");
        }
    }

    async fn read_marker(&self, key: Option<String>) -> CacheResult<Option<Arc<CachedMapping>>> {
        let Some(key) = key else { return Ok(None) };
        self.host_io(MARKER_BUDGET, self.pn_to_entry.get_checked(key.as_str()))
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
        query: RetirementQuery<'a>,
    ) -> impl Future<Output = CacheResult<Option<Arc<CachedMapping>>>> + 'a {
        use futures::future::Either;
        if self.is_unbounded_local() {
            return Either::Left(std::future::ready(Ok(None)));
        }
        Either::Right(Box::pin(async move {
            let lid = match query {
                RetirementQuery::Session(entry) => Some(entry.lid.as_ref()),
                RetirementQuery::Ownership(lid) => lid,
                RetirementQuery::Historical(lid) => Some(lid),
            };
            let applies = |row: &Arc<CachedMapping>| {
                row.is_retired_phone_observation()
                    && row.phone_number.as_ref() == phone
                    && (matches!(query, RetirementQuery::Historical(_))
                        || lid.is_none_or(|lid| row.lid.as_ref() == lid))
                    && !matches!(query, RetirementQuery::Session(entry) if row.created_at < entry.created_at)
            };
            let local = self.device_phone_entry(phone).await;
            if !self.pn_to_entry.is_custom() {
                return Ok(local.filter(applies));
            }
            // A partial write can leave either host record newer. Read both
            // within one deadline and retain the strongest matching exclusion.
            let (pair, any) = futures::future::join(
                self.read_marker(lid.map(|id| marker_key(phone, Some(id)))),
                self.read_marker(Some(marker_key(phone, None))),
            )
            .await;
            // A local exclusion proves prior ownership even when the phone
            // index is down. It cannot establish the rank of a specific pair.
            if lid.is_none() && any.is_err() && local.as_ref().is_some_and(applies) {
                return Ok(local);
            }
            // Only an independently retained live device route can confirm a
            // session during a partial outage. Restoration needs both ranks.
            let witnessed = matches!(query, RetirementQuery::Session(entry)
                if local.as_ref().is_some_and(|row| !row.is_retired_phone_observation()
                    && row.lid == entry.lid && row.created_at == entry.created_at));
            let (pair, any) = if witnessed && (pair.is_ok() || any.is_ok()) {
                (pair.ok().flatten(), any.ok().flatten())
            } else {
                (pair?, any?)
            };
            // On equal ranks the phone-wide record survives a restart.
            let mut newest = local.filter(applies);
            for row in [pair, any] {
                if let Some(row) = row.filter(applies)
                    && newest
                        .as_ref()
                        .is_none_or(|old| old.created_at <= row.created_at)
                {
                    newest = Some(row);
                }
            }
            Ok(newest)
        }))
    }
}
