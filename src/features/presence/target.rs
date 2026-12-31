use crate::client::Client;
use log::{debug, warn};
use wacore_binary::Jid;

/// One resolved presence subscription: the stanza addressee and the tcToken
/// storage keys that belong to that same contact, in lookup order.
///
/// Addressee and token keys come from a single mapping read. Resolving them
/// separately let a mapping change in between pair one LID's address with
/// another LID's token, or drop a token whose row the addressee resolution
/// had just found in storage.
pub(super) struct PresenceTarget {
    pub(super) addressee: Jid,
    /// Primary key first, then — only while the mapping's token-row
    /// migration is still owed (storage-only mapping, or cache entry
    /// with migration pending), so the legacy PN row has not moved yet
    /// — that PN row, unless those digits are already known as another
    /// contact's LID. Once migration ran, a PN-keyed row can only be a
    /// different contact whose LID digits spell this phone number.
    /// Non-user addressees (group, newsletter, ...) carry no token at
    /// all, matching WhatsApp Web's group subscription, which sends no
    /// tctoken.
    token_keys: [Option<String>; 2],
}

impl PresenceTarget {
    fn user(addressee: Jid, fallback_key: Option<String>) -> Self {
        let primary = addressee.user.to_string();
        Self {
            addressee,
            token_keys: [Some(primary), fallback_key],
        }
    }

    fn bare(addressee: Jid) -> Self {
        Self {
            addressee,
            token_keys: [None, None],
        }
    }

    /// An addressee proven outside the mapping: a notification's sender
    /// LID.
    pub(super) fn proven_lid(lid: &Jid, fallback_key: Option<String>) -> Self {
        Self::user(Jid::lid(lid.user.as_str()), fallback_key)
    }

    pub(super) fn token_keys(&self) -> impl Iterator<Item = &str> {
        self.token_keys.iter().flatten().map(String::as_str)
    }

    pub(super) async fn token(
        &self,
        client: &Client,
    ) -> Option<wacore::types::byte_roles::TcToken> {
        for key in self.token_keys() {
            if let Some(token) = client.lookup_tc_token_for_key(&self.addressee, key).await {
                return Some(token);
            }
        }
        None
    }
}

impl Client {
    /// Resolve who a presence subscription is addressed to.
    ///
    /// WhatsApp Web keys 1:1 presence by account LID and refuses a non-LID
    /// key (`WAWebPresenceCollection._subscribe`); the stanza goes to that
    /// LID with the tcToken from the chat record stored under it
    /// (`WAWebSendPresenceSubscriptionJob`). A PN-family caller (PN or
    /// hosted) is therefore resolved through the LID mapping, fetching it
    /// over USync on the initial subscribe when asked. With no mapping
    /// available the caller JID is kept, so a contact whose LID is unknown
    /// still gets a subscription attempt instead of none.
    pub(super) async fn presence_target(&self, jid: &Jid, fetch_missing: bool) -> PresenceTarget {
        if jid.server.is_lid_family() {
            return PresenceTarget::user(Jid::lid(jid.user.as_str()), None);
        }
        if !jid.server.is_pn_family() {
            return PresenceTarget::bare(jid.clone());
        }
        if let Some((lid, legacy_row)) = self.known_presence_lid(jid).await {
            let fallback = legacy_row.then(|| jid.user.to_string());
            return PresenceTarget::user(Jid::lid(lid), fallback);
        }
        if fetch_missing
            && self.is_socket_connected()
            && let Some((lid, legacy_row)) = self.fetch_presence_lid(jid).await
        {
            let fallback = legacy_row.then(|| jid.user.to_string());
            return PresenceTarget::user(Jid::lid(lid), fallback);
        }
        PresenceTarget::user(jid.clone(), None)
    }

    /// Whether the legacy PN token row may still be this contact's: its
    /// migration is owed and the phone digits are not already known as
    /// a different contact's LID (that contact's row shares the key).
    async fn legacy_pn_row(&self, jid: &Jid, lid: &str, migration_owed: bool) -> bool {
        migration_owed
            && self
                .lid_pn_cache
                .get_phone_number(&jid.user)
                .await
                .is_none_or(|owner| owner.as_str() == jid.user.as_str())
            && !lid.is_empty()
    }

    /// The known LID, plus whether a legacy PN token row may still exist.
    /// A storage hit fills the cache but leaves token migration pending,
    /// so repeat lookups must keep the fallback until it runs.
    async fn known_presence_lid(&self, jid: &Jid) -> Option<(String, bool)> {
        if let Some(lid) = self.lid_pn_cache.get_current_lid(&jid.user).await {
            let owed = self
                .lid_pn_cache
                .has_pending_discovery_migration(&jid.user, &lid)
                .await;
            let legacy = self.legacy_pn_row(jid, &lid, owed).await;
            return Some((lid.to_string(), legacy));
        }
        match self.get_lid_pn_entry(jid).await {
            Ok(entry) => {
                let lid = entry.map(|entry| entry.lid.to_string())?;
                if lid.is_empty() {
                    return None;
                }
                // The storage read just warmed the cache; migration is
                // owed unless that fill already completed it.
                let owed = self
                    .lid_pn_cache
                    .has_pending_discovery_migration(&jid.user, &lid)
                    .await;
                let legacy = self.legacy_pn_row(jid, &lid, owed).await;
                Some((lid, legacy))
            }
            Err(err) => {
                warn!("Failed to read the LID mapping for presence: {err}");
                None
            }
        }
    }

    async fn fetch_presence_lid(&self, jid: &Jid) -> Option<(String, bool)> {
        let generation = self
            .connection_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        let sid = self.generate_request_id();
        // The lid query is keyed by phone number, hosted callers included.
        let spec = wacore::iq::usync::LidQuerySpec::new(vec![Jid::pn(jid.user.as_str())], sid);
        let response = self.execute(spec).await;
        // Another source may have learned a mapping while the query was in flight.
        if let Some(lid) = self.lid_pn_cache.get_current_lid(&jid.user).await {
            let owed = self
                .lid_pn_cache
                .has_pending_discovery_migration(&jid.user, &lid)
                .await;
            let legacy = self.legacy_pn_row(jid, &lid, owed).await;
            return Some((lid.to_string(), legacy));
        }
        if self
            .connection_generation
            .load(std::sync::atomic::Ordering::SeqCst)
            != generation
        {
            return None;
        }
        match response {
            Ok(response) => {
                let mapping = response
                    .lid_mappings
                    .iter()
                    .find(|m| m.phone_number == jid.user && !m.lid.is_empty())?;
                let saved = self
                    .add_lid_pn_mapping(
                        &mapping.lid,
                        &mapping.phone_number,
                        crate::lid_pn_cache::LearningSource::Usync,
                    )
                    .await;
                if let Err(err) = &saved {
                    warn!("Failed to save the LID mapping for a presence subscription: {err}");
                }
                // A concurrent learn wins over the answer just saved.
                if let Some(lid) = self.lid_pn_cache.get_current_lid(&jid.user).await {
                    let owed = self
                        .lid_pn_cache
                        .has_pending_discovery_migration(&jid.user, &lid)
                        .await;
                    let legacy = self.legacy_pn_row(jid, &lid, owed).await;
                    return Some((lid.to_string(), legacy));
                }
                // Saving migrates the legacy row; a failed save leaves it
                // where the fallback can still read it.
                let legacy = self.legacy_pn_row(jid, &mapping.lid, saved.is_err()).await;
                Some((mapping.lid.to_string(), legacy))
            }
            Err(err) => {
                debug!("Failed to fetch the LID for a presence subscription: {err:?}");
                None
            }
        }
    }
}
