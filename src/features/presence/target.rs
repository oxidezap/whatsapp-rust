use crate::client::Client;
use log::{debug, warn};
use wacore_binary::Jid;

impl Client {
    /// WhatsApp answers presence subscriptions addressed to a LID. Keep the
    /// caller's JID in the tracking set so unsubscribe matches what was passed.
    pub(super) async fn presence_target(&self, jid: &Jid, fetch_missing: bool) -> Jid {
        if !jid.is_pn() {
            return jid.clone();
        }
        let known = match self.get_lid_pn_entry(jid).await {
            Ok(entry) => entry.map(|entry| entry.lid.to_string()),
            Err(err) => {
                warn!("Failed to read the LID mapping for presence: {err}");
                None
            }
        };
        if let Some(lid) = known.filter(|lid| !lid.is_empty()) {
            return Jid::lid(lid);
        }
        if !fetch_missing || !self.is_socket_connected() {
            return jid.clone();
        }

        let generation = self
            .connection_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        let sid = self.generate_request_id();
        let spec = wacore::iq::usync::LidQuerySpec::new(vec![jid.to_non_ad()], sid);
        let response = self.execute(spec).await;
        // Another source may have learned a mapping while the query was in flight.
        if let Some(lid) = self.lid_pn_cache.get_current_lid(&jid.user).await {
            return Jid::lid(lid);
        }
        if self
            .connection_generation
            .load(std::sync::atomic::Ordering::SeqCst)
            != generation
        {
            return jid.clone();
        }
        match response {
            Ok(response) => {
                if let Some(mapping) = response
                    .lid_mappings
                    .iter()
                    .find(|m| m.phone_number == jid.user && !m.lid.is_empty())
                {
                    if let Err(err) = self
                        .add_lid_pn_mapping(
                            &mapping.lid,
                            &mapping.phone_number,
                            crate::lid_pn_cache::LearningSource::Usync,
                        )
                        .await
                    {
                        warn!("Failed to save the LID mapping for a presence subscription: {err}");
                    }
                    if let Some(lid) = self.lid_pn_cache.get_current_lid(&jid.user).await {
                        return Jid::lid(lid);
                    }
                    return Jid::lid(mapping.lid.as_str());
                }
            }
            Err(err) => {
                debug!("Failed to fetch the LID for a presence subscription: {err:?}");
            }
        }
        jid.clone()
    }
}
