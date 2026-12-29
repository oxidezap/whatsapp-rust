use super::*;
use crate::send_observer::InternalSendObserver;
use std::sync::Arc;
use wacore_binary::CompactString;

#[derive(Clone)]
pub(crate) struct NativePhonePublication {
    cache: Arc<crate::lid_pn_cache::LidPnCache>,
    phone: CompactString,
    retired: CompactString,
    snapshot: Option<u64>,
    generation: u64,
    revision: u64,
}

impl NativePhonePublication {
    pub(in crate::send) fn new(
        client: &Client,
        to: &Jid,
        retired: CompactString,
        scope: &ColdLidScopeRef<'_>,
    ) -> Self {
        Self {
            cache: client.lid_pn_cache.clone(),
            phone: to.user.clone(),
            retired,
            snapshot: client.lid_pn_cache.mapping_write_snapshot(),
            generation: scope.generation,
            revision: scope.account_revision,
        }
    }

    pub(crate) fn is_current(&self) -> bool {
        self.cache
            .mapping_writes_unchanged_for(self.snapshot, [self.phone.as_str()])
    }

    // A remap can arrive during session setup or persistence. Re-read ownership
    // before enqueue, then let the writer reject a later change to this number.
    pub(crate) async fn validate(&self, client: &Client) -> Result<(), SendError> {
        let (device, revision) = client
            .persistence_manager
            .get_device_snapshot_and_account_revision();
        let scope = client.cold_lid_scope_from_snapshot(&device, revision);
        if self.generation != scope.generation || self.revision != revision {
            return Err(ClientError::StaleConnectionGeneration.into());
        }
        if !self.is_current()
            || !matches!(
                client
                    .native_phone_precedence(&Jid::pn(self.phone.as_str()), &self.retired, &scope)
                    .await?,
                NativePhonePrecedence::Stable
            )
        {
            return Err(SendInternalError::DmRecipientIdentityConflict.into());
        }
        Ok(())
    }

    pub(crate) fn observe(
        self,
        inner: Option<Box<InternalSendObserver>>,
    ) -> Box<InternalSendObserver> {
        Box::new(InternalSendObserver::NativePhone { route: self, inner })
    }
}

#[derive(Clone, Copy)]
pub(crate) enum DmRepairFence<'a> {
    Upgrade(&'a DmRepairUpgrade),
    Native(&'a NativePhonePublication),
}

impl DmRepairFence<'_> {
    pub(crate) fn is_current(self, client: &Client) -> bool {
        match self {
            Self::Upgrade(upgrade) => upgrade.identity_is_current(client),
            Self::Native(route) => route.is_current(),
        }
    }

    pub(crate) async fn observer(
        client: &Client,
        fence: Option<Self>,
    ) -> Result<Option<Box<InternalSendObserver>>, SendError> {
        let Some(Self::Native(route)) = fence else {
            return Ok(None);
        };
        Box::pin(route.validate(client)).await?;
        Ok(Some(route.clone().observe(None)))
    }
}
