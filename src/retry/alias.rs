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

    pub(super) async fn validate<'a>(
        &self,
        client: &'a Client,
    ) -> Result<crate::lid_pn_cache::LidPnMutationGuard<'a>, SendError> {
        // Retry only the read before enqueue. Release the mapping lock so
        // a correction can land while the host recovers.
        let mut delays = [50, 150].into_iter();
        loop {
            let guard = client.lid_pn_cache.lock_mutation().await;
            match client
                .mapping_pair_is_current_guarded(&self.pn, &self.lid, true, &guard)
                .await
            {
                Ok(true) => return Ok(guard),
                Ok(false) => return Err(RetryPrepareError::GroupRecipientUnauthorized.into()),
                Err(error @ StoreError::Io(_)) => {
                    let Some(delay) = delays.next() else {
                        return Err(error.into());
                    };
                    drop(guard);
                    client.runtime.sleep(Duration::from_millis(delay)).await;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}
