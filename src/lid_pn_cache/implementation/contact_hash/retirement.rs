use super::*;
use std::time::Duration;
use wacore::runtime::{Runtime, timeout};

const MARKER_BUDGET: Duration = Duration::from_millis(250);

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

    async fn marker_io<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        use futures::FutureExt;
        let runtime = self
            .mapping_aux
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|aux| aux.host_runtime.clone());
        match runtime {
            Some(runtime) => timeout(&*runtime, MARKER_BUDGET, work).await.ok(),
            None => work.now_or_never(),
        }
    }

    // The phone key prevents discovery after the forward row expires. Each
    // former owner also needs an independent exclusion if that row survives.
    pub(super) async fn save_retirement(&self, row: Arc<CachedMapping>) {
        let phone = &row.phone_number;
        let pair = marker_key(phone, Some(&row.lid));
        let any = marker_key(phone, None);
        self.marker_io(async {
            futures::join!(
                self.pn_to_entry.try_insert(pair.into(), row.clone()),
                self.pn_to_entry.try_insert(any.into(), row),
            )
        })
        .await;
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
            if let Some(row) = self.device_phone_entry(phone).await.filter(applies) {
                return Ok(Some(row));
            }
            if !self.pn_to_entry.is_custom() {
                return Ok(None);
            }
            self.marker_io(async {
                if lid.is_some()
                    && let Some(row) = self
                        .pn_to_entry
                        .get_checked(marker_key(phone, lid).as_str())
                        .await?
                        .filter(applies)
                {
                    return Ok(Some(row));
                }
                Ok(self
                    .pn_to_entry
                    .get_checked(marker_key(phone, None).as_str())
                    .await?
                    .filter(applies))
            })
            .await
            .ok_or_else(|| {
                wacore::store::cache::CacheError::new(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "phone retirement lookup timed out",
                ))
            })?
        }))
    }
}
