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
    /// The account's trusted primary. Once the pair is known the LID slot
    /// is the canonical one; a phone-number key left behind by a reinstall
    /// is not evidence against it and counts only while the LID slot is empty.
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

    /// Hold every slot the companion anchor may read, so the key it returns
    /// cannot be replaced before the companion session is installed. Same
    /// order as device-list publication: session locks, then the mapping
    /// mutation guard, held through the install so mapping learning cannot
    /// move the account to another alias between the anchor check and
    /// committing the session. Only a reciprocal alias can carry the anchor,
    /// so a stale forward mapping left by a number change does not make the
    /// install wait on another account's lock. The pair is validated by the
    /// cache's direction-write generation, sampled before the alias read
    /// and rechecked under the guard: a writer that changed a direction
    /// bumps it on guard drop, after the write is visible, in every cache
    /// configuration. No cache read runs under the guard, so a custom
    /// store callback cannot deadlock learning a mapping through it. The
    /// returned alias binds the anchor check to the locked pair.
    pub(crate) async fn lock_companion_anchor<'a>(
        &'a self,
        jid: &Jid,
    ) -> (
        Vec<async_lock::MutexGuardArc<()>>,
        Option<crate::lid_pn_cache::LidPnMutationGuard<'a>>,
        Option<Jid>,
    ) {
        if jid.device == 0 {
            return (Vec::new(), None, None);
        }
        let account = wacore::types::jid::adv_account_jid(jid);
        loop {
            let generation = self.lid_pn_cache.mutation_generation();
            let alias = self.reciprocal_identity_alias(&account).await;
            let mut slots = vec![account.clone()];
            slots.extend(alias.iter().map(wacore::types::jid::adv_account_jid));
            slots.sort_unstable_by(wacore::types::jid::cmp_for_lock_order);
            let guards = self.session_guards_for(&slots).await;
            let mapping = self.lid_pn_cache.lock_mutation().await;
            if generation.is_multiple_of(2) && self.lid_pn_cache.mutation_generation() == generation
            {
                return (guards, Some(mapping), alias);
            }
            drop(mapping);
            drop(guards);
            crate::lid_pn_cache::yield_once().await;
        }
    }

    /// The alias only while the pair resolves both ways, matching the pairs
    /// [`Self::device_list_account_identity`] will read across.
    pub(crate) async fn reciprocal_identity_alias(&self, account: &Jid) -> Option<Jid> {
        let alias = self.device_list_identity_alias(account).await?;
        (self.device_list_identity_alias(&alias).await.as_ref() == Some(&account.with_device(0)))
            .then_some(alias)
    }

    /// The primary a companion's prekey bundle must be certified by: the one
    /// its device list was verified against, even when the bundle is fetched
    /// under the other namespace's address. A pair that does not resolve both
    /// ways proves nothing about the other slot. An empty LID slot falls back
    /// to the reciprocal phone-number key, the same fallback device-list
    /// verification uses while the identity predates the migration; an empty
    /// phone-number slot stays a miss, so a cold companion still bootstraps
    /// its primary behind any publication or reset in flight. A hosted LID
    /// companion anchors on the ordinary LID primary like a LID one, without
    /// reading the phone-number slot at all.
    pub(crate) async fn companion_account_identity(
        &self,
        jid: &Jid,
    ) -> Result<Option<[u8; 32]>, crate::prekeys::CachedAdvIdentityError> {
        let account = wacore::types::jid::adv_account_jid(jid);
        let own = self.cached_adv_account_identity(jid).await?;
        if own.is_some() && account.is_lid() || own.is_none() && !account.is_lid() {
            return Ok(own);
        }
        let alias = self.reciprocal_identity_alias(&account).await;
        self.companion_anchor_identity(jid, alias.as_ref()).await
    }

    /// [`Self::companion_account_identity`] with the alias slot the key was
    /// read from, when it came from the other namespace: a caller
    /// remembering that key under this account must refuse the write if
    /// the mapping has since moved off the source alias.
    pub(crate) async fn companion_account_identity_with_alias(
        &self,
        jid: &Jid,
    ) -> Result<Option<([u8; 32], Option<Jid>)>, crate::prekeys::CachedAdvIdentityError> {
        let account = wacore::types::jid::adv_account_jid(jid);
        let own = self.cached_adv_account_identity(jid).await?;
        if own.is_some() && account.is_lid() || own.is_none() && !account.is_lid() {
            return Ok(own.map(|key| (key, None)));
        }
        let alias = self.reciprocal_identity_alias(&account).await;
        let key = self.companion_anchor_identity(jid, alias.as_ref()).await?;
        Ok(key.map(|key| (key, alias)))
    }

    /// [`Self::companion_account_identity`] bound to the alias
    /// [`Self::lock_companion_anchor`] locked, reading only identity slots:
    /// no mapping-cache read runs under the mutation guard.
    pub(crate) async fn companion_anchor_identity(
        &self,
        jid: &Jid,
        alias: Option<&Jid>,
    ) -> Result<Option<[u8; 32]>, crate::prekeys::CachedAdvIdentityError> {
        let account = wacore::types::jid::adv_account_jid(jid);
        let own = self.cached_adv_account_identity(jid).await?;
        if account.is_lid() {
            if own.is_some() {
                return Ok(own);
            }
            return match alias {
                Some(alias) => self.cached_adv_account_identity(alias).await,
                None => Ok(None),
            };
        }
        if own.is_none() {
            return Ok(None);
        }
        match alias {
            Some(alias) => {
                let other = self.cached_adv_account_identity(alias).await?;
                Ok(lid_slot_first(&account, own, other))
            }
            None => Ok(own),
        }
    }
}
