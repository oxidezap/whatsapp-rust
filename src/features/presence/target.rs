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
    has_token: bool,
    fallback_key: Option<String>,
}

impl PresenceTarget {
    fn user(addressee: Jid, fallback_key: Option<String>) -> Self {
        Self {
            addressee,
            has_token: true,
            fallback_key,
        }
    }

    fn bare(addressee: Jid) -> Self {
        Self {
            addressee,
            has_token: false,
            fallback_key: None,
        }
    }

    /// An addressee proven outside the mapping: a notification's sender
    /// LID.
    pub(super) fn proven_lid(lid: &Jid, fallback_key: Option<String>) -> Self {
        Self::user(Jid::lid(lid.user.as_str()), fallback_key)
    }

    pub(super) fn token_keys(&self) -> impl Iterator<Item = &str> {
        [
            self.has_token.then_some(self.addressee.user.as_str()),
            self.fallback_key.as_deref(),
        ]
        .into_iter()
        .flatten()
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
    /// Boxed: this resolution is awaited from subscribe, retry,
    /// unsubscribe and every reconnect-walk caller; keeping its
    /// future behind one outlined poll avoids inlining the whole
    /// mapping/token-key state machine into each of them.
    #[inline(never)]
    pub(super) fn presence_target<'a>(
        &'a self,
        jid: &'a Jid,
        fetch_missing: bool,
    ) -> wacore::runtime::BoxFuture<'a, PresenceTarget> {
        Box::pin(self.presence_target_inner(jid, fetch_missing))
    }

    async fn presence_target_inner(&self, jid: &Jid, fetch_missing: bool) -> PresenceTarget {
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
        if !migration_owed || lid.is_empty() {
            return false;
        }
        if let Some(owner) = self.lid_pn_cache.get_phone_number(&jid.user).await {
            return owner.as_str() == jid.user.as_str();
        }
        // Reverse cache miss is not proof: a same-digit LID belonging to
        // another contact may exist only in storage, and its token row
        // shares this key. Fail closed on a storage read error.
        match self.get_lid_pn_entry(&Jid::lid(jid.user.as_str())).await {
            Ok(Some(entry)) => &*entry.phone_number == jid.user.as_str(),
            Ok(None) => true,
            Err(_) => false,
        }
    }

    /// The cached LID, plus whether a legacy PN token row may still
    /// exist for it. A storage hydration marks the legacy row pending,
    /// so repeat lookups keep the fallback until migration runs.
    async fn cached_presence_lid(&self, jid: &Jid) -> Option<(String, bool)> {
        let lid = self.lid_pn_cache.get_current_lid(&jid.user).await?;
        let owed = self
            .lid_pn_cache
            .has_pending_legacy_token(&jid.user, &lid)
            .await;
        let legacy = self.legacy_pn_row(jid, &lid, owed).await;
        Some((lid.to_string(), legacy))
    }

    async fn known_presence_lid(&self, jid: &Jid) -> Option<(String, bool)> {
        if let Some(known) = self.cached_presence_lid(jid).await {
            return Some(known);
        }
        match self.get_lid_pn_entry(jid).await {
            Ok(Some(entry)) if !entry.lid.is_empty() => {
                // Hydration usually warms the cache (and marks the legacy
                // row); a confirmed owner may not refill it. Either way the
                // entry just read is the answer, never discarded for a
                // cache miss. Uncached, its token-row state is unknown, so
                // the legacy PN row may still belong to it.
                match self.cached_presence_lid(jid).await {
                    Some(known) => Some(known),
                    None => {
                        let legacy = self.legacy_pn_row(jid, &entry.lid, true).await;
                        Some((entry.lid.to_string(), legacy))
                    }
                }
            }
            Ok(_) => None,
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
        if let Some(known) = self.cached_presence_lid(jid).await {
            return Some(known);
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
                if let Some(known) = self.cached_presence_lid(jid).await {
                    return Some(known);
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
