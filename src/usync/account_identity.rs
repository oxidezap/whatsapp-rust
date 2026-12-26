//! Which stored key is an account's trusted primary.

use super::*;
use wacore::libsignal::protocol::ProtocolAddress;

/// The LID slot's key, or the phone-number one while that slot is empty. `own`
/// is the key stored under `user` and `alias` the one under its counterpart.
pub(super) fn lid_slot_first(
    user: &Jid,
    own: Option<[u8; 32]>,
    alias: Option<[u8; 32]>,
) -> Option<[u8; 32]> {
    if user.is_lid() {
        own.or(alias)
    } else {
        alias.or(own)
    }
}

/// The account key `identity` replaces, however the reply addressed the
/// account. `None` when it already was the account's key: overwriting a stale
/// phone-number slot is cleanup, not an identity change. `slots` holds `user`'s
/// key then its alias'.
pub(super) fn replaced_identity(
    user: &Jid,
    slots: &[(ProtocolAddress, Option<[u8; 32]>)],
    identity: [u8; 32],
) -> Option<[u8; 32]> {
    let stored = |index: usize| slots.get(index).and_then(|(_, key)| *key);
    lid_slot_first(user, stored(0), stored(1)).filter(|previous| *previous != identity)
}

impl Client {
    /// The account's trusted primary. WA Web resolves a phone-number wid to its
    /// current LID before addressing the identity store
    /// (`WAWebSignalAddress.toString`), so once the pair is known the LID slot is
    /// the only one it reads. A phone-number key left behind by a reinstall is
    /// not evidence against it; it counts only while the LID slot is empty.
    /// Only a known reciprocal alias can carry the primary across namespaces.
    /// Callers hold the mapping mutation guard through the live reads and
    /// publication or cold CAS/ACK. That same guard excludes companion bootstrap
    /// without reacquiring session locks its caller may already own.
    pub(crate) async fn device_list_account_identity(
        &self,
        user: &Jid,
    ) -> Result<Option<[u8; 32]>, DeviceListIdentityError> {
        let primary = self.cached_adv_account_identity(user).await?;
        let Some(alias) = self.device_list_identity_alias(user).await else {
            return Ok(primary);
        };
        if self.device_list_identity_alias(&alias).await.as_ref() != Some(&user.with_device(0)) {
            return Err(DeviceListIdentityConflict::Alias.into());
        }
        let other = self.cached_adv_account_identity(&alias).await?;
        Ok(lid_slot_first(user, primary, other))
    }

    /// Whether both slots of the account hold a key and they disagree. A
    /// cache-preferred group send does not wait on this contact's recovery: it
    /// keeps the previous devices, and the explicit refresh its retry receipt
    /// starts recovers it detached. An explicit refresh recovers it inline.
    pub(super) async fn identity_slots_differ(&self, user: &Jid) -> bool {
        let Some(alias) = self.device_list_identity_alias(user).await else {
            return false;
        };
        let own = self.cached_adv_account_identity(user).await;
        let other = self.cached_adv_account_identity(&alias).await;
        matches!((own, other), (Ok(Some(own)), Ok(Some(other))) if own != other)
    }

    /// Hold every slot [`Self::companion_account_identity`] may read, so the key
    /// it returns cannot be replaced before the companion session is installed.
    /// Same order as device-list publication: session locks, then the mapping
    /// mutation guard, which a phone-number companion also holds through the
    /// install so mapping learning cannot move the account to another LID
    /// between the anchor check and committing the session. Only a reciprocal
    /// alias can carry the anchor, so a stale forward mapping left by a number
    /// change does not make the install wait on another account's lock; the
    /// pair is rechecked once locked because a mapping can be learned while
    /// waiting for the session locks.
    pub(crate) async fn lock_companion_anchor<'a>(
        &'a self,
        jid: &Jid,
    ) -> (
        Vec<async_lock::MutexGuardArc<()>>,
        Option<crate::lid_pn_cache::LidPnMutationGuard<'a>>,
    ) {
        if jid.device == 0 {
            return (Vec::new(), None);
        }
        let account = wacore::types::jid::adv_account_jid(jid);
        if account.is_lid() {
            return (
                self.session_guards_for(std::slice::from_ref(&account))
                    .await,
                None,
            );
        }
        loop {
            let alias = self.reciprocal_identity_alias(&account).await;
            let mut slots = vec![account.clone()];
            slots.extend(alias.iter().map(wacore::types::jid::adv_account_jid));
            slots.sort_unstable_by(wacore::types::jid::cmp_for_lock_order);
            let guards = self.session_guards_for(&slots).await;
            let mapping = self.lid_pn_cache.lock_mutation().await;
            if self.reciprocal_identity_alias(&account).await == alias {
                return (guards, Some(mapping));
            }
        }
    }

    /// The alias only while the pair resolves both ways, matching the pairs
    /// [`Self::device_list_account_identity`] will read across.
    async fn reciprocal_identity_alias(&self, account: &Jid) -> Option<Jid> {
        let alias = self.device_list_identity_alias(account).await?;
        (self.device_list_identity_alias(&alias).await.as_ref() == Some(&account.with_device(0)))
            .then_some(alias)
    }

    /// The primary a companion's prekey bundle must be certified by: the one its
    /// device list was verified against, even when the bundle is fetched under
    /// the phone-number address. An empty slot stays a miss, so a cold companion
    /// still bootstraps its primary behind any publication or reset in flight.
    /// A pair that does not resolve both ways proves nothing about the other slot.
    pub(crate) async fn companion_account_identity(
        &self,
        jid: &Jid,
    ) -> Result<Option<[u8; 32]>, crate::prekeys::CachedAdvIdentityError> {
        let own = self.cached_adv_account_identity(jid).await?;
        if own.is_none() || jid.is_lid() {
            return Ok(own);
        }
        let account = wacore::types::jid::adv_account_jid(jid);
        match self.device_list_account_identity(&account).await {
            Ok(identity) => Ok(identity),
            Err(DeviceListIdentityError::Cached(error)) => Err(error),
            Err(DeviceListIdentityError::Conflict(_)) => Ok(own),
        }
    }
}
