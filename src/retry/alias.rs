use super::{Client, RetryPrepareError, SendError};
use std::time::Duration;
use wacore::store::error::StoreError;

pub(crate) struct RetryAlias {
    pub(crate) pn: wacore_binary::CompactString,
    pub(crate) lid: wacore_binary::CompactString,
}

impl RetryAlias {
    pub(crate) fn agrees_with(&self, roster: &wacore::client::context::GroupRoutingInfo) -> bool {
        roster
            .phone_jid_for_lid_user(&self.lid)
            .is_none_or(|pn| pn.is_pn() && pn.user == self.pn)
            && roster
                .lid_user_for_phone_user(&self.pn)
                .is_none_or(|lid| lid == self.lid)
    }

    pub(crate) fn confirmed_by(&self, roster: &wacore::client::context::GroupRoutingInfo) -> bool {
        self.agrees_with(roster)
            && (roster.addressing_mode == wacore::types::message::AddressingMode::Pn
                || roster.phone_jid_for_lid_user(&self.lid).is_some())
    }

    async fn validate<'a>(
        &self,
        client: &'a Client,
    ) -> Result<Option<crate::lid_pn_cache::LidPnMutationGuard<'a>>, StoreError> {
        let guard = client.lid_pn_cache.lock_mutation().await;
        client
            .mapping_pair_is_current_guarded(&self.pn, &self.lid, true, &guard)
            .await
            .map(|current| current.then_some(guard))
    }
}

pub(super) async fn admit<'a, T>(
    client: &'a Client,
    chat: &'a super::Jid,
    alias: Option<&RetryAlias>,
    expected: &crate::features::RetrySnapshot,
    mut guard: crate::features::GroupMetadataGuard<'a>,
    enqueue: impl Future<Output = Result<T, wacore::socket::EncryptSendError>>,
) -> Result<T, SendError> {
    use std::task::{Poll, ready};
    enum Attempt<T> {
        Enqueued(T),
        Retry(StoreError),
    }
    let mut enqueue = std::pin::pin!(enqueue);
    let mut delays = [50, 150].into_iter();
    let mut validation = alias.map(|pair| (pair, Box::pin(pair.validate(client))));
    loop {
        let attempt = {
            let mut roster = std::pin::pin!(guard.matches_retry_snapshot(expected));
            std::future::poll_fn(|cx| {
                // A pending roster read or queue wait releases the mapping
                // guard. Validate both again on the next poll.
                let _mutation = if let Some((pair, check)) = &mut validation {
                    let result = ready!(check.as_mut().poll(cx));
                    check.as_mut().set(pair.validate(client));
                    match result {
                        Ok(Some(lock)) => Some(lock),
                        Ok(None) => {
                            return Poll::Ready(Err(
                                RetryPrepareError::GroupRecipientUnauthorized.into()
                            ));
                        }
                        Err(error @ StoreError::Io(_)) => {
                            return Poll::Ready(Ok(Attempt::Retry(error)));
                        }
                        Err(error) => return Poll::Ready(Err(error.into())),
                    }
                } else {
                    None
                };
                if !ready!(roster.as_mut().poll(cx)) {
                    return Poll::Ready(Err(RetryPrepareError::GroupRecipientUnauthorized.into()));
                }
                roster.as_mut().set(guard.matches_retry_snapshot(expected));
                enqueue
                    .as_mut()
                    .poll(cx)
                    .map(|sent| sent.map(Attempt::Enqueued).map_err(SendError::from))
            })
            .await?
        };
        let error = match attempt {
            Attempt::Enqueued(receiver) => return Ok(receiver),
            Attempt::Retry(error) => error,
        };
        let Some(delay) = delays.next() else {
            return Err(error.into());
        };
        // Re-enter through the same lock order and recheck the snapshot
        // after allowing membership changes during backoff.
        drop(guard);
        client.runtime.sleep(Duration::from_millis(delay)).await;
        guard = client.lock_group_metadata(chat).await;
        if alias.is_some_and(|pair| client.groups().retry_alias_pending(chat, pair)) {
            return Err(RetryPrepareError::GroupRecipientUnauthorized.into());
        }
    }
}
