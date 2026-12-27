//! IQ-based operations: props, privacy settings, profiles and assorted requests.

use super::*;

/// The local `read_receipts_disabled` value a settings response proves, or
/// `None` when it proves none: the category is absent, or carries a value
/// outside the `all`/`none` pair `readreceipts` accepts.
fn privacy_read_receipts_disabled(
    settings: &wacore::iq::privacy::PrivacySettingsResponse,
) -> Option<bool> {
    use wacore::iq::privacy::{PrivacyCategory, PrivacyValue};

    match settings.get_value(&PrivacyCategory::ReadReceipts) {
        Some(PrivacyValue::None) => Some(true),
        Some(PrivacyValue::All) => Some(false),
        _ => None,
    }
}

/// What a dropped read-receipts guard must release. The three detached
/// privacy tasks each arm one of these; a single guard type keeps one
/// `Drop` copy instead of one per task.
enum ReadReceiptsGuardKind {
    SaveDrive,
    AccountSyncRefresh { token: u64 },
    Retry { token: u64, episode: u64 },
}

struct ReadReceiptsGuard {
    pm: Arc<PersistenceManager>,
    kind: ReadReceiptsGuardKind,
    armed: bool,
}

impl ReadReceiptsGuard {
    fn new(pm: Arc<PersistenceManager>, kind: ReadReceiptsGuardKind) -> Self {
        Self {
            pm,
            kind,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ReadReceiptsGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        match self.kind {
            ReadReceiptsGuardKind::SaveDrive => self.pm.release_read_receipts_save_drive(),
            ReadReceiptsGuardKind::AccountSyncRefresh { token } => {
                self.pm.abandon_account_sync_refresh(token)
            }
            ReadReceiptsGuardKind::Retry { token, episode } => {
                self.pm.clear_read_receipts_retry(token, episode)
            }
        }
    }
}

struct ReadReceiptsRetryEpisode {
    token: u64,
    stamp: u64,
    generation: u64,
    episode: u64,
    pn: Option<Jid>,
    lid: Option<Jid>,
    bound: Option<OwnedBoundConnection>,
}

impl Client {
    pub async fn set_passive(&self, passive: bool) -> Result<(), crate::request::IqError> {
        use wacore::iq::passive::PassiveModeSpec;
        self.execute(PassiveModeSpec::new(passive)).await
    }

    pub async fn fetch_props(&self) -> Result<(), crate::request::IqError> {
        let _fetch = self.ab_props.lock_fetch().await;
        self.fetch_props_inner().await
    }

    pub(crate) async fn fetch_initial_props(&self) -> Result<(), crate::request::IqError> {
        let _fetch = self.ab_props.lock_fetch().await;
        if self.ab_props.is_seeded() {
            return Ok(());
        }
        self.fetch_props_inner().await
    }

    async fn fetch_props_inner(&self) -> Result<(), crate::request::IqError> {
        use wacore::iq::props::PropsSpec;
        use wacore::store::commands::DeviceCommand;

        let generation = self.connection_generation.load(Ordering::Acquire);
        let stored_hash = self
            .persistence_manager
            .get_device_snapshot()
            .props_hash
            .clone();

        // Deltas only contain changed props, so they're invalid against an empty cache.
        let spec = match &stored_hash {
            Some(hash) if self.ab_props.is_seeded() => {
                debug!("Fetching props with hash for delta update...");
                PropsSpec::with_hash(hash)
            }
            _ => {
                debug!("Fetching props (full)...");
                PropsSpec::new()
            }
        };

        // Streamed, keeping only the watched codes: a full response is a few
        // thousand props, and as a decoded tree it is the largest thing a
        // login allocates by an order of magnitude (about 700 KB on a 64-bit
        // host for a 34 KB payload; more than a microcontroller's whole heap).
        // `apply_props` filters against the same set again, cheaply, so the
        // cache stays the one place that decides what is kept.
        let interest_revision = self.ab_props.interest_revision();
        let spec = spec.retaining(self.ab_props.interest().await);
        let response = self.execute_streaming(spec).await?;

        if response.delta_update {
            debug!(
                "Props delta update received ({} changed props)",
                response.experiment_props.len()
            );
        } else {
            debug!(
                "Props full update received ({} props, hash={:?})",
                response.experiment_props.len(),
                response.hash
            );
        }

        let Some(accepted) = self
            .ab_props
            .apply_props_for_generation(
                generation,
                interest_revision,
                wacore::store::ab_props::PropsUpdate::from_delta_update(response.delta_update),
                response.experiment_props.into_iter(),
            )
            .await
        else {
            debug!("Discarding stale props response from connection generation {generation}");
            return Ok(());
        };
        self.latch_lid_migrated_observation(
            accepted.is_enabled(wacore::iq::abprops::web::LID_ONE_ON_ONE_MIGRATION_ENABLED),
        )
        .await;

        if let Some(new_hash) = response.hash {
            self.persistence_manager
                .process_command(DeviceCommand::SetPropsHash(Some(new_hash)))
                .await;
        }

        Ok(())
    }

    pub(crate) fn ab_props(&self) -> &wacore::store::ab_props::AbPropsCache {
        &self.ab_props
    }

    /// The server's value for a boolean A/B prop, or `None` when the client
    /// holds none: the prop is not watched (see
    /// [`ClientBuilder::with_watched_ab_props`](crate::ClientBuilder::with_watched_ab_props)),
    /// the catalog has not been fetched yet (it is on every connect, unless
    /// [`with_ab_props_fetch`](crate::ClientBuilder::with_ab_props_fetch)
    /// turned that off), or the server did not send it. WA Web falls back to
    /// the registry default in that case, which is `prop.default`.
    pub async fn ab_prop_enabled(&self, prop: wacore::iq::abprops::AbProp) -> Option<bool> {
        self.ab_props.get_bool(prop).await
    }

    /// The server's raw string value for an A/B prop, or `None` when the client
    /// holds none: the prop is not watched (see
    /// [`ClientBuilder::with_watched_ab_props`](crate::ClientBuilder::with_watched_ab_props)),
    /// the catalog has not been fetched yet (it is on every connect, unless
    /// [`with_ab_props_fetch`](crate::ClientBuilder::with_ab_props_fetch)
    /// turned that off), or the server did not send it.
    pub async fn ab_prop_str(
        &self,
        prop: wacore::iq::abprops::AbProp,
    ) -> Option<wacore_binary::CompactString> {
        self.ab_props.get(prop).await
    }

    pub async fn fetch_privacy_settings(
        &self,
    ) -> Result<wacore::iq::privacy::PrivacySettingsResponse, crate::request::IqError> {
        use wacore::iq::privacy::PrivacySettingsSpec;

        debug!("Fetching privacy settings...");

        self.execute(PrivacySettingsSpec::new()).await
    }

    /// Fetch privacy settings and publish the `readreceipts` value to the
    /// local gate. This is the one path that refreshes the gate from the
    /// server, used by connect-time init. It mirrors WA Web, where the
    /// query job itself is a pure fetch and its callers write the result
    /// to local prefs (`setUserPrivacySettings`).
    ///
    /// `generation` is the connection generation the fetch belongs to,
    /// captured by the caller when its task started. Publication
    /// re-checks it against the live generation on the locked device, so
    /// a superseded connection cannot publish.
    pub(crate) async fn refresh_privacy_settings(
        self: &Arc<Self>,
        generation: u64,
    ) -> Result<wacore::iq::privacy::PrivacySettingsResponse, crate::request::IqError> {
        if self.connection_generation.load(Ordering::Acquire) != generation {
            return Err(crate::request::IqError::NotConnected);
        }
        let ticket = self
            .persistence_manager
            .begin_read_receipts_fetch(generation, &self.connection_generation);
        self.fetch_and_publish_read_receipts(ticket, generation, None)
            .await
    }

    /// Scoped privacy fetch for work bound to one connection. The
    /// scope checks generation, socket, and shutdown before enqueue,
    /// so a retired connection sends nothing.
    async fn fetch_privacy_settings_bound(
        &self,
        bound: &OwnedBoundConnection,
    ) -> Result<wacore::iq::privacy::PrivacySettingsResponse, crate::request::IqError> {
        use wacore::iq::privacy::PrivacySettingsSpec;
        use wacore::iq::spec::IqSpec;

        let scope = bound.bind(self);
        let node = self
            .send_iq_in_scope(PrivacySettingsSpec::new().build_iq(), &scope)
            .await?;
        PrivacySettingsSpec::new()
            .parse_response(node.get())
            .map_err(|e| crate::request::IqError::ParseError(Box::new(e)))
    }

    /// Fetch settings and publish them under an already-admitted ticket.
    async fn fetch_and_publish_read_receipts(
        self: &Arc<Self>,
        ticket: crate::store::persistence_manager::ReadReceiptsPrefTicket,
        generation: u64,
        bound: Option<&OwnedBoundConnection>,
    ) -> Result<wacore::iq::privacy::PrivacySettingsResponse, crate::request::IqError> {
        use crate::store::persistence_manager::ReadReceiptsPublishOutcome;

        if self.connection_generation.load(Ordering::Acquire) != generation {
            return Err(crate::request::IqError::NotConnected);
        }
        {
            let snapshot = self.persistence_manager.get_device_snapshot();
            if !ticket.identity_compatible(&snapshot) {
                return Err(crate::request::IqError::NotConnected);
            }
        }
        let settings = match bound {
            Some(bound) => self.fetch_privacy_settings_bound(bound).await?,
            None => self.fetch_privacy_settings().await?,
        };
        if let Some(disabled) = privacy_read_receipts_disabled(&settings) {
            let bound_scope = bound.map(|bound| bound.bind(self));
            let (outcome, drive_save) = self
                .persistence_manager
                .publish_read_receipts(
                    ticket,
                    &self.connection_generation,
                    disabled,
                    bound_scope.as_ref(),
                )
                .await;
            if drive_save {
                self.drive_read_receipts_save();
            }
            if let ReadReceiptsPublishOutcome::SuppressedPendingOpen {
                token,
                stamp,
                generation,
                episode,
                pn,
                lid,
            } = outcome
            {
                self.spawn_read_receipts_retry(ReadReceiptsRetryEpisode {
                    token,
                    stamp,
                    generation,
                    episode,
                    pn,
                    lid,
                    bound: bound.cloned(),
                });
            }
        }
        Ok(settings)
    }

    /// Drive the coalesced persistence save without waiting on it. One
    /// claim at a time. A publication that arrives while a drive runs
    /// records a request the running drive honors after its attempt,
    /// success or failure, with one more flush. The loop rechecks
    /// dirty after each flush, so a mutation that landed during a
    /// parked save is driven afterward.
    fn drive_read_receipts_save(&self) {
        if !self
            .persistence_manager
            .claim_or_request_read_receipts_save_drive()
        {
            return;
        }
        let guard = ReadReceiptsGuard::new(
            self.persistence_manager.clone(),
            ReadReceiptsGuardKind::SaveDrive,
        );
        self.runtime.spawn_detached(Box::pin(async move {
            let mut guard = guard;
            loop {
                let failed = match guard.pm.flush().await {
                    Ok(()) => false,
                    Err(e) => {
                        warn!(
                            target: "Client/Privacy",
                            "Failed to persist readreceipts privacy: {}",
                            Self::store_error_class(&e)
                        );
                        true
                    }
                };
                if guard.pm.finish_read_receipts_save_drive(failed) {
                    continue;
                }
                break;
            }
            guard.disarm();
        }));
    }

    /// Schedule a coalesced background privacy refresh for an
    /// account_sync `<privacy>` notification bound to the connection
    /// that delivered it. Claims the lead or records one trailing
    /// refresh under the manager slot lock. The leader fetches and
    /// publishes off the dispatch lane through the scoped send, then
    /// claims the trailing ticket if a later notification queued one.
    pub(crate) fn schedule_account_sync_refresh(
        self: &Arc<Self>,
        bound: OwnedBoundConnection,
        snapshot: Arc<crate::store::Device>,
    ) {
        let generation = bound.generation;
        let Some((ticket, token)) = self.persistence_manager.claim_account_sync_refresh(
            generation,
            &self.connection_generation,
            &bound,
            &snapshot.pn,
            &snapshot.lid,
            || bound.bind(self).ensure_current().is_ok(),
        ) else {
            return;
        };
        // Admission validated the captured identity under the slot
        // lock. The leader rechecks each ticket's own identity before
        // sending, so the stale snapshot is not pinned for the loop.
        drop(snapshot);
        let guard = ReadReceiptsGuard::new(
            self.persistence_manager.clone(),
            ReadReceiptsGuardKind::AccountSyncRefresh { token },
        );
        let client = Arc::clone(self);
        self.runtime.spawn_detached(Box::pin(async move {
            let mut guard = guard;
            let mut ticket = ticket;
            loop {
                let _ = client
                    .fetch_and_publish_read_receipts(ticket, generation, Some(&bound))
                    .await;
                match client.persistence_manager.next_account_sync_refresh(
                    token,
                    &client.connection_generation,
                    &bound.socket,
                    &bound.shutdown,
                ) {
                    Some(next) => ticket = next,
                    None => break,
                }
            }
            guard.disarm();
        }));
    }

    /// One bounded retry per suppressed-opening episode. Waits for the
    /// pending sets to settle without holding the client, then runs
    /// the ticket reserved at the decision under the original scope
    /// generation and identity. Stops when the scope retires or a
    /// confirmed set intervenes.
    fn spawn_read_receipts_retry(self: &Arc<Self>, episode: ReadReceiptsRetryEpisode) {
        let ReadReceiptsRetryEpisode {
            token,
            stamp,
            generation: scope_generation,
            episode,
            pn,
            lid,
            bound,
        } = episode;
        use crate::store::persistence_manager::ReadReceiptsRetryDecision;

        let weak = Arc::downgrade(self);
        let guard = ReadReceiptsGuard::new(
            self.persistence_manager.clone(),
            ReadReceiptsGuardKind::Retry { token, episode },
        );
        self.runtime.spawn_detached(Box::pin(async move {
            let mut guard = guard;
            let identity = (pn, lid);
            loop {
                let Some(client) = weak.upgrade() else {
                    return;
                };
                let identity_refs = (identity.0.as_ref(), identity.1.as_ref());
                match guard.pm.read_receipts_retry_decision(
                    token,
                    stamp,
                    &client.connection_generation,
                    &identity_refs,
                ) {
                    ReadReceiptsRetryDecision::Due(ticket) => {
                        guard.disarm();
                        let _ = client
                            .fetch_and_publish_read_receipts(
                                ticket,
                                scope_generation,
                                bound.as_ref(),
                            )
                            .await;
                        return;
                    }
                    ReadReceiptsRetryDecision::Gone => {
                        guard.disarm();
                        return;
                    }
                    ReadReceiptsRetryDecision::Wait(listener) => {
                        drop(client);
                        listener.await;
                    }
                }
            }
        }));
    }

    fn store_error_class(e: &crate::store::error::StoreError) -> String {
        use crate::store::error::StoreError;

        match e {
            StoreError::Io(io) => format!("io({:?})", io.kind()),
            StoreError::Serialization(_) => "serialization".into(),
            StoreError::Validation(_) => "validation".into(),
            StoreError::InvalidMessageSecret(_) => "invalid-message-secret".into(),
            StoreError::Connection(_) => "connection".into(),
            StoreError::Database(_) => "database".into(),
            StoreError::RetriesExhausted { .. } => "retries-exhausted".into(),
            StoreError::Migration(_) => "migration".into(),
            StoreError::InvalidConfig(_) => "invalid-config".into(),
            StoreError::DeviceNotFound(_) => "device-not-found".into(),
            _ => "other".into(),
        }
    }

    /// Set a privacy setting.
    ///
    /// Use [`PrivacyCategory::is_valid_value`](wacore::iq::privacy::PrivacyCategory::is_valid_value)
    /// to check valid combinations.
    ///
    /// A successful `readreceipts` set also updates the local receipt
    /// gate, so the next default-visibility receipt follows the new
    /// setting without waiting for a reconnect. A rejected set changes
    /// nothing locally.
    ///
    /// # Example
    /// ```ignore
    /// use wacore::iq::privacy::{PrivacyCategory, PrivacyValue};
    /// client.set_privacy_setting(PrivacyCategory::Last, PrivacyValue::Contacts).await?;
    /// ```
    pub async fn set_privacy_setting(
        &self,
        category: wacore::iq::privacy::PrivacyCategory,
        value: wacore::iq::privacy::PrivacyValue,
    ) -> Result<wacore::iq::privacy::SetPrivacySettingResponse, crate::request::IqError> {
        use wacore::iq::privacy::SetPrivacySettingSpec;

        // Only `readreceipts` has a local mirror, and only its two valid
        // values map onto it. Compared as wire strings so the fallback
        // spellings serialize and apply identically. The ticket marks
        // this set pending for the round trip, including on error or
        // cancellation, and the scope gate holds from allocation until
        // the IQ is submitted, so ticket order is wire order.
        let disabled = match (category.as_str(), value.as_str()) {
            ("readreceipts", "all") => Some(false),
            ("readreceipts", "none") => Some(true),
            _ => None,
        };
        // The originating authenticated connection is captured before
        // admission, so the gate wait cannot silently rebind this set
        // to a successor socket. Ranking and the scoped submission
        // both revalidate it; publication rechecks it again under the
        // device lock.
        let bound = match disabled {
            Some(_) => Some(
                self.capture_connection_scope()
                    .map_err(|_| crate::request::IqError::NotConnected)?,
            ),
            None => None,
        };
        let (mut ticket, gate) = match disabled {
            Some(_) => {
                let generation = bound
                    .as_ref()
                    .expect("bound captured alongside a readreceipts set")
                    .generation;
                let (ticket, gate) = self
                    .persistence_manager
                    .begin_read_receipts_set(generation, &self.connection_generation);
                (Some(ticket), gate)
            }
            None => (None, None),
        };
        let gate_guard = match &gate {
            Some(gate) => Some(gate.lock_arc().await),
            None => None,
        };
        // Rank is assigned only after the gate is held, so rank order
        // is submission order. A waiter parked across a retirement
        // fails revalidation here and sends nothing.
        if let Some(ticket) = ticket.as_mut()
            && !self
                .persistence_manager
                .assign_read_receipts_set_rank(ticket, &self.connection_generation)
        {
            return Err(crate::request::IqError::NotConnected);
        }
        if let Some(bound) = bound.as_ref() {
            bound
                .ensure_current()
                .map_err(|_| crate::request::IqError::NotConnected)?;
        }

        // The scoped send revalidates the bound socket immediately
        // before enqueue and sends only on it. The on-sent hook
        // releases the send gate at submission, as the typed execute
        // path did, so a queued setter submits behind this one without
        // waiting for its answer.
        let response = match (bound.as_ref(), gate_guard) {
            (Some(bound), Some(guard)) => {
                self.execute_in_scope_then(
                    SetPrivacySettingSpec::new(category, value),
                    bound,
                    Box::new(move || drop(guard)),
                )
                .await?
            }
            (None, None) => {
                self.execute(SetPrivacySettingSpec::new(category, value))
                    .await?
            }
            // A readreceipts set without its bound scope and send gate
            // is stale by construction; reject it rather than silently
            // submitting unscoped on whatever connection is current.
            _ => return Err(crate::request::IqError::NotConnected),
        };

        if let (Some(ticket), Some(disabled)) = (ticket, disabled) {
            let (_outcome, drive_save) = self
                .persistence_manager
                .publish_read_receipts(
                    ticket,
                    &self.connection_generation,
                    disabled,
                    bound.as_ref(),
                )
                .await;
            if drive_save {
                self.drive_read_receipts_save();
            }
        }
        Ok(response)
    }

    /// Set a privacy setting to `contact_blacklist` with a disallowed list update.
    ///
    /// Only `Last`, `Profile`, `Status`, `GroupAdd` support disallowed lists.
    /// Returns the server's updated dhash for use in subsequent updates.
    pub async fn set_privacy_disallowed_list(
        &self,
        category: wacore::iq::privacy::PrivacyCategory,
        update: wacore::iq::privacy::DisallowedListUpdate,
    ) -> Result<wacore::iq::privacy::SetPrivacySettingResponse, crate::request::IqError> {
        use wacore::iq::privacy::SetPrivacySettingSpec;
        self.execute(SetPrivacySettingSpec::with_disallowed_list(
            category, update,
        ))
        .await
    }

    /// Set the default disappearing messages duration (seconds). Pass 0 to disable.
    pub async fn set_default_disappearing_mode(
        &self,
        duration: u32,
    ) -> Result<(), crate::request::IqError> {
        use wacore::iq::privacy::SetDefaultDisappearingModeSpec;
        self.execute(SetDefaultDisappearingModeSpec::new(duration))
            .await
    }

    /// Turn disappearing messages on or off for a 1:1 chat (`duration` in
    /// seconds; `0` disables).
    ///
    /// Sends an `EPHEMERAL_SETTING` protocol message, mirroring WA Web's
    /// `WAWebUpdateEphemeralSettingChatAction`. For groups use
    /// [`Groups::set_ephemeral`](crate::Groups::set_ephemeral); for the account
    /// default use [`Client::set_default_disappearing_mode`].
    pub async fn set_chat_disappearing_timer(
        &self,
        chat: Jid,
        duration: u32,
    ) -> Result<crate::send::SendResult, crate::send::SendError> {
        // 1:1 only: groups use Groups::set_ephemeral (a separate IQ). Sending the
        // EPHEMERAL_SETTING body to a group/status/newsletter would produce a
        // message that does not change the chat's timer, so fail fast instead.
        if !(chat.is_pn() || chat.is_lid()) {
            return Err(crate::send::SendError::InvalidRequest(
                crate::error::InvalidSendRequest::WrongChatKind {
                    operation: "set_chat_disappearing_timer",
                    jid: Some(chat.clone()),
                    required: crate::error::ChatRequirement::OneToOneChat,
                },
            ));
        }
        let msg =
            build_ephemeral_setting_message(duration, self.runtime.wall_time_secs_u64() as i64);
        self.send_message(chat, msg).await
    }

    /// Get business profile for a WhatsApp Business account.
    pub async fn get_business_profile(
        &self,
        jid: &Jid,
    ) -> Result<Option<wacore::iq::business::BusinessProfile>, crate::request::IqError> {
        use wacore::iq::business::BusinessProfileSpec;
        self.execute(BusinessProfileSpec::new(jid)).await
    }

    pub async fn send_digest_key_bundle(&self) -> Result<(), crate::request::IqError> {
        use wacore::iq::prekeys::DigestKeyBundleSpec;

        debug!("Sending digest key bundle...");

        self.execute(DigestKeyBundleSpec::new()).await.map(|_| ())
    }

    /// Override `DeviceProps` fields before the initial pairing. Only fields
    /// with `Some` are changed. In-memory only — WA Web regenerates
    /// `device_props` at each registration, and it has no wire effect after
    /// pairing. Call before `connect()` on every process start that still
    /// needs to pair.
    pub async fn set_device_props(&self, override_: wacore::store::DevicePropsOverride) {
        use wacore::store::commands::DeviceCommand;
        if override_.is_empty() {
            return;
        }
        if self.persistence_manager.get_device_snapshot().pn.is_some() {
            warn!(
                target: "Client/DeviceProps",
                "set_device_props called after pairing — stored but not sent on the wire"
            );
        }
        self.persistence_manager
            .process_command(DeviceCommand::SetDeviceProps(override_))
            .await;
    }

    /// Set the noise-handshake `ClientPayload` profile. In-memory only;
    /// call before each `connect()` on a fresh process.
    pub async fn set_client_profile(&self, profile: wacore::client_profile::ClientProfile) {
        use wacore::store::commands::DeviceCommand;
        self.persistence_manager
            .process_command(DeviceCommand::SetClientProfile(profile))
            .await;
    }
}

/// Builds the `EPHEMERAL_SETTING` protocol message that turns a 1:1 chat's
/// disappearing timer on/off. The timer data lives directly on `ProtocolMessage`
/// (`ephemeral_expiration`, `ephemeral_setting_timestamp`, `disappearing_mode`);
/// there is no `ephemeral_setting` field. Timestamp is unix seconds. Mirrors
/// WA Web's `MsgChatActionUtils` (`disappearingModeInitiator: ChangedInChat`,
/// `disappearingModeTrigger: Unknown`).
fn build_ephemeral_setting_message(duration: u32, now_secs: i64) -> waproto::whatsapp::Message {
    use waproto::whatsapp as wa;
    {
        let mut proto_ = wa::Message::default();
        proto_.protocol_message = waproto::protobuf::MessageField::some({
            let mut proto_ = wa::message::ProtocolMessage::default();
            proto_.r#type = Some(wa::message::protocol_message::Type::EphemeralSetting);
            proto_.ephemeral_expiration = Some(duration);
            proto_.ephemeral_setting_timestamp = Some(now_secs);
            proto_.disappearing_mode = waproto::protobuf::MessageField::some({
                let mut proto = wa::DisappearingMode::default();
                proto.initiator = Some(wa::disappearing_mode::Initiator::ChangedInChat);
                proto.trigger = Some(wa::disappearing_mode::Trigger::Unknown);
                proto
            });
            proto_
        });
        proto_
    }
}

#[cfg(test)]
mod tests {
    use super::build_ephemeral_setting_message;
    use crate::test_utils::{
        answer_iq, authenticate_iq_test_client, create_iq_test_client, decode_sent_iq,
    };
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use wacore::iq::privacy::{PrivacyCategory, PrivacyValue};
    use wacore_binary::Node;
    use wacore_binary::builder::NodeBuilder;
    use waproto::whatsapp as wa;

    /// Read-receipts sets bind to the originating authenticated
    /// connection, so these fixtures authenticate like a connected
    /// client rather than only installing a socket.
    async fn authenticated_iq_client() -> (
        Arc<crate::client::Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        let (client, transport) = create_iq_test_client().await;
        authenticate_iq_test_client(&client);
        (client, transport)
    }

    fn gate(client: &Arc<crate::client::Client>) -> bool {
        client
            .persistence_manager
            .get_device_snapshot()
            .read_receipts_disabled
    }

    fn generation(client: &Arc<crate::client::Client>) -> u64 {
        client.connection_generation.load(Ordering::Acquire)
    }

    async fn sent_id(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
    ) -> String {
        decode_sent_iq(transport, index)
            .await
            .get()
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned()
    }

    fn iq_result(id: &str) -> Node {
        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", id)
            .attr("from", "s.whatsapp.net")
            .build()
    }

    fn iq_error(id: &str) -> Node {
        NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", id)
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("error")
                .attr("code", "500")
                .attr("text", "test error")
                .build()])
            .build()
    }

    fn settings_reply(id: &str, categories: &[(&str, &str)]) -> Node {
        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", id)
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("privacy")
                .children(
                    categories
                        .iter()
                        .map(|(name, value)| {
                            NodeBuilder::new("category")
                                .attr("name", *name)
                                .attr("value", *value)
                                .build()
                        })
                        .collect::<Vec<_>>(),
                )
                .build()])
            .build()
    }

    /// Drive one set at frame `index` against a mocked answer.
    async fn run_set(
        client: &Arc<crate::client::Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
        category: PrivacyCategory,
        value: PrivacyValue,
        answer: impl FnOnce(&str) -> Node,
    ) -> Result<wacore::iq::privacy::SetPrivacySettingResponse, crate::request::IqError> {
        let request = client.set_privacy_setting(category, value);
        let server = async {
            let id = sent_id(transport, index).await;
            answer_iq(client, &id, &answer(&id)).await;
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(request, server)
        })
        .await
        .expect("set round trip must finish");
        result
    }

    fn spawn_refresh(
        client: &Arc<crate::client::Client>,
    ) -> tokio::task::JoinHandle<
        Result<wacore::iq::privacy::PrivacySettingsResponse, crate::request::IqError>,
    > {
        let refresh_client = client.clone();
        let ticket_generation = generation(client);
        tokio::spawn(async move {
            refresh_client
                .refresh_privacy_settings(ticket_generation)
                .await
        })
    }

    fn spawn_set(
        client: &Arc<crate::client::Client>,
        value: PrivacyValue,
    ) -> tokio::task::JoinHandle<
        Result<wacore::iq::privacy::SetPrivacySettingResponse, crate::request::IqError>,
    > {
        let set_client = client.clone();
        tokio::spawn(async move {
            set_client
                .set_privacy_setting(PrivacyCategory::ReadReceipts, value)
                .await
        })
    }

    async fn answer_settings(
        client: &Arc<crate::client::Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
        readreceipts: &str,
    ) {
        let id = sent_id(transport, index).await;
        answer_iq(
            client,
            &id,
            &settings_reply(&id, &[("readreceipts", readreceipts)]),
        )
        .await;
    }

    async fn next_dm_receipt_type(
        client: &Arc<crate::client::Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
        msg_id: &str,
    ) -> String {
        let chat: wacore_binary::Jid = "12025550101@s.whatsapp.net".parse().unwrap();
        client
            .mark_as_read(&chat, None, &[msg_id])
            .await
            .expect("receipt sends");
        let receipt = decode_sent_iq(transport, index).await;
        receipt
            .get()
            .attrs()
            .optional_string("type")
            .expect("receipt carries a type")
            .into_owned()
    }

    #[tokio::test]
    async fn set_none_applies_to_next_dm_receipt() {
        let (client, transport) = authenticated_iq_client().await;
        assert!(!gate(&client));

        run_set(
            &client,
            &transport,
            0,
            PrivacyCategory::ReadReceipts,
            PrivacyValue::None,
            iq_result,
        )
        .await
        .expect("mocked set succeeds");

        assert!(gate(&client), "a successful set to none updates the gate");
        assert_eq!(
            next_dm_receipt_type(&client, &transport, 1, "SYNTHETIC-1").await,
            "read-self"
        );
    }

    #[tokio::test]
    async fn set_all_applies_to_next_dm_receipt() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        assert!(gate(&client));

        run_set(
            &client,
            &transport,
            0,
            PrivacyCategory::ReadReceipts,
            PrivacyValue::All,
            iq_result,
        )
        .await
        .expect("mocked set succeeds");

        assert!(!gate(&client), "a successful set to all reopens the gate");
        assert_eq!(
            next_dm_receipt_type(&client, &transport, 1, "SYNTHETIC-2").await,
            "read"
        );
    }

    #[tokio::test]
    async fn unrelated_set_leaves_gate_alone() {
        let (client, transport) = authenticated_iq_client().await;

        run_set(
            &client,
            &transport,
            0,
            PrivacyCategory::Last,
            PrivacyValue::None,
            iq_result,
        )
        .await
        .expect("mocked set succeeds");

        assert!(!gate(&client));
    }

    #[tokio::test]
    async fn failed_set_leaves_gate_alone() {
        let (client, transport) = authenticated_iq_client().await;

        let result = run_set(
            &client,
            &transport,
            0,
            PrivacyCategory::ReadReceipts,
            PrivacyValue::None,
            iq_error,
        )
        .await;

        assert!(result.is_err());
        assert!(!gate(&client));
    }

    #[tokio::test]
    async fn stale_fetch_cannot_overwrite_set() {
        let (client, transport) = authenticated_iq_client().await;

        let fetch = spawn_refresh(&client);
        let fetch_id = sent_id(&transport, 0).await;

        run_set(
            &client,
            &transport,
            1,
            PrivacyCategory::ReadReceipts,
            PrivacyValue::None,
            iq_result,
        )
        .await
        .expect("mocked set succeeds");
        assert!(gate(&client));

        answer_iq(
            &client,
            &fetch_id,
            &settings_reply(&fetch_id, &[("readreceipts", "all")]),
        )
        .await;
        fetch
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");

        assert!(gate(&client), "the pre-set fetch answer must be dropped");
    }

    /// The gate starts disabled. A set to `all` starts first, then a fetch
    /// answers `all` while the set is still pending. The fetch must not
    /// open the gate, because the set may fail and leave `none` as the
    /// last confirmed state. When the set then succeeds, it applies.
    #[tokio::test]
    async fn fetch_cannot_open_gate_over_pending_set() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;

        let set_client = client.clone();
        let set = tokio::spawn(async move {
            set_client
                .set_privacy_setting(PrivacyCategory::ReadReceipts, PrivacyValue::All)
                .await
        });
        let set_id = sent_id(&transport, 0).await;

        let fetch = spawn_refresh(&client);
        let fetch_id = sent_id(&transport, 1).await;
        answer_iq(
            &client,
            &fetch_id,
            &settings_reply(&fetch_id, &[("readreceipts", "all")]),
        )
        .await;
        fetch
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(
            gate(&client),
            "a fetch must not open a disabled gate while a set is pending"
        );

        answer_iq(&client, &set_id, &iq_result(&set_id)).await;
        set.await.expect("set finishes").expect("set succeeds");
        assert!(!gate(&client), "the confirmed set then applies");
    }

    /// Same overlap, but the pending set fails. The stale `all` fetch was
    /// suppressed, so the disabled gate survives the failure.
    #[tokio::test]
    async fn failed_pending_set_keeps_disabled_gate_over_stale_fetch() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;

        let set_client = client.clone();
        let set = tokio::spawn(async move {
            set_client
                .set_privacy_setting(PrivacyCategory::ReadReceipts, PrivacyValue::All)
                .await
        });
        let set_id = sent_id(&transport, 0).await;

        let fetch = spawn_refresh(&client);
        let fetch_id = sent_id(&transport, 1).await;
        answer_iq(
            &client,
            &fetch_id,
            &settings_reply(&fetch_id, &[("readreceipts", "all")]),
        )
        .await;
        fetch
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(gate(&client));

        answer_iq(&client, &set_id, &iq_error(&set_id)).await;
        let outcome = set.await.expect("set finishes");
        assert!(outcome.is_err());
        assert!(
            gate(&client),
            "neither the stale fetch nor the failed set may open the gate"
        );
    }

    #[tokio::test]
    async fn later_set_wins_when_sets_complete_in_reverse_order() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;

        let first_client = client.clone();
        let first = tokio::spawn(async move {
            first_client
                .set_privacy_setting(PrivacyCategory::ReadReceipts, PrivacyValue::None)
                .await
        });
        let first_id = sent_id(&transport, 0).await;

        let second_client = client.clone();
        let second = tokio::spawn(async move {
            second_client
                .set_privacy_setting(PrivacyCategory::ReadReceipts, PrivacyValue::All)
                .await
        });
        let second_id = sent_id(&transport, 1).await;

        answer_iq(&client, &second_id, &iq_result(&second_id)).await;
        second
            .await
            .expect("second set finishes")
            .expect("second set succeeds");
        assert!(!gate(&client));

        answer_iq(&client, &first_id, &iq_result(&first_id)).await;
        first
            .await
            .expect("first set finishes")
            .expect("first set succeeds");
        assert!(
            !gate(&client),
            "the earlier set must not overwrite the later confirmed set"
        );
    }

    async fn frame_set_value(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
    ) -> String {
        let frame = decode_sent_iq(transport, index).await;
        let category = frame
            .get()
            .get_optional_child("privacy")
            .expect("privacy child")
            .get_children_by_tag("category")
            .next()
            .expect("category child");
        category
            .attrs()
            .optional_string("value")
            .expect("category value")
            .into_owned()
    }

    /// Two setters race the socket queue. Polling `all` first every round
    /// lets it barge ahead of the parked `none` setter on the unfixed
    /// path. The gate must keep ticket order and wire order identical:
    /// `none` first, then `all`, and the local gate ends at `all`.
    #[tokio::test(flavor = "current_thread")]
    async fn queued_setters_keep_wire_order_with_local_gate() {
        let (client, transport) = authenticated_iq_client().await;
        assert!(!gate(&client));

        // Fill the noise socket queue (capacity 8) by polling sends
        // manually. The writer task cannot run while this thread only
        // polls, so both setters park before enqueue, deterministically.
        let dummy = NodeBuilder::new("receipt")
            .attr("to", "12025550101@s.whatsapp.net")
            .attr("type", "read")
            .build();
        let mut fillers = Vec::new();
        for _ in 0..8 {
            let mut filler = Box::pin(client.send_node(dummy.clone()));
            assert!(futures::poll!(filler.as_mut()).is_pending());
            fillers.push(filler);
        }
        assert!(transport.sent().is_empty(), "the writer has not run yet");

        let mut none_set =
            Box::pin(client.set_privacy_setting(PrivacyCategory::ReadReceipts, PrivacyValue::None));
        assert!(
            futures::poll!(none_set.as_mut()).is_pending(),
            "the none setter parks before enqueue on the full queue"
        );
        let mut all_set =
            Box::pin(client.set_privacy_setting(PrivacyCategory::ReadReceipts, PrivacyValue::All));
        assert!(futures::poll!(all_set.as_mut()).is_pending());

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let _ = futures::poll!(all_set.as_mut());
                if transport.sent().len() == 10 {
                    break;
                }
                let _ = futures::poll!(none_set.as_mut());
                if transport.sent().len() == 10 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both setters reach the wire");

        assert_eq!(
            frame_set_value(&transport, 8).await,
            "none",
            "the earlier setter must reach the wire first"
        );
        assert_eq!(frame_set_value(&transport, 9).await, "all");

        for index in [8usize, 9] {
            let id = sent_id(&transport, index).await;
            answer_iq(&client, &id, &iq_result(&id)).await;
        }
        let (none_outcome, all_outcome) =
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(none_set, all_set)
            })
            .await
            .expect("both setters finish");
        none_outcome.expect("none setter succeeds");
        all_outcome.expect("all setter succeeds");

        assert!(
            !gate(&client),
            "the local gate follows the last setter on the wire"
        );
        assert_eq!(
            next_dm_receipt_type(&client, &transport, 10, "SYNTHETIC-WIRE").await,
            "read"
        );
    }

    /// Cancelling a setter queued on the send gate releases its place.
    /// The setter holding the gate still submits first and applies.
    #[tokio::test(flavor = "current_thread")]
    async fn cancelled_gate_waiter_releases_queue_for_next_set() {
        let (client, transport) = authenticated_iq_client().await;

        let dummy = NodeBuilder::new("receipt")
            .attr("to", "12025550101@s.whatsapp.net")
            .attr("type", "read")
            .build();
        let mut fillers = Vec::new();
        for _ in 0..8 {
            let mut filler = Box::pin(client.send_node(dummy.clone()));
            assert!(futures::poll!(filler.as_mut()).is_pending());
            fillers.push(filler);
        }

        let mut none_set =
            Box::pin(client.set_privacy_setting(PrivacyCategory::ReadReceipts, PrivacyValue::None));
        assert!(futures::poll!(none_set.as_mut()).is_pending());
        let mut all_set =
            Box::pin(client.set_privacy_setting(PrivacyCategory::ReadReceipts, PrivacyValue::All));
        assert!(futures::poll!(all_set.as_mut()).is_pending());

        drop(all_set);

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if transport.sent().len() == 9 {
                    break;
                }
                let _ = futures::poll!(none_set.as_mut());
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the holding setter submits after the waiter drops");
        assert_eq!(frame_set_value(&transport, 8).await, "none");

        let id = sent_id(&transport, 8).await;
        answer_iq(&client, &id, &iq_result(&id)).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if futures::poll!(none_set.as_mut()).is_ready() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the holding setter finishes");
        assert!(gate(&client));

        let third = spawn_set(&client, PrivacyValue::All);
        crate::test_utils::poll_until("the third set reaches the transport", || {
            transport.sent().len() == 10
        })
        .await;
        let third_id = sent_id(&transport, 9).await;
        answer_iq(&client, &third_id, &iq_result(&third_id)).await;
        third
            .await
            .expect("third finishes")
            .expect("third succeeds");
        assert!(!gate(&client));
    }

    /// The gate releases at submission, so a queued setter sends right
    /// after the first. Its publish still waits for its own answer, and
    /// the first setter failing does not block it.
    #[tokio::test]
    async fn failed_first_set_releases_gate_for_queued_set() {
        use crate::test_utils::poll_until;
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;

        let first = spawn_set(&client, PrivacyValue::None);
        poll_until("the first set reaches the transport", || {
            transport.sent().len() == 1
        })
        .await;
        let second = spawn_set(&client, PrivacyValue::All);
        poll_until("the queued set reaches the transport", || {
            transport.sent().len() == 2
        })
        .await;

        let first_id = sent_id(&transport, 0).await;
        answer_iq(&client, &first_id, &iq_error(&first_id)).await;
        assert!(first.await.expect("first finishes").is_err());
        assert!(gate(&client));

        let second_id = sent_id(&transport, 1).await;
        answer_iq(&client, &second_id, &iq_result(&second_id)).await;
        second
            .await
            .expect("second finishes")
            .expect("second succeeds");
        assert!(!gate(&client));
    }

    /// A setter parked on the send gate across a generation retirement
    /// revalidates after acquiring the gate and sends nothing.
    #[tokio::test(flavor = "current_thread")]
    async fn stale_gate_waiter_sends_nothing_after_generation_retires() {
        use std::sync::atomic::Ordering;

        let (client, transport) = authenticated_iq_client().await;
        assert!(!gate(&client));

        let dummy = NodeBuilder::new("receipt")
            .attr("to", "12025550101@s.whatsapp.net")
            .attr("type", "read")
            .build();
        let mut fillers = Vec::new();
        for _ in 0..8 {
            let mut filler = Box::pin(client.send_node(dummy.clone()));
            assert!(futures::poll!(filler.as_mut()).is_pending());
            fillers.push(filler);
        }

        let mut none_set =
            Box::pin(client.set_privacy_setting(PrivacyCategory::ReadReceipts, PrivacyValue::None));
        assert!(futures::poll!(none_set.as_mut()).is_pending());
        let mut all_set =
            Box::pin(client.set_privacy_setting(PrivacyCategory::ReadReceipts, PrivacyValue::All));
        assert!(futures::poll!(all_set.as_mut()).is_pending());
        assert!(transport.sent().is_empty());

        client.connection_generation.fetch_add(1, Ordering::AcqRel);

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if transport.sent().len() == 9 {
                    break;
                }
                let _ = futures::poll!(none_set.as_mut());
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the holding setter submits");
        assert_eq!(frame_set_value(&transport, 8).await, "none");

        let id = sent_id(&transport, 8).await;
        answer_iq(&client, &id, &iq_result(&id)).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if futures::poll!(none_set.as_mut()).is_ready() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the holding setter finishes");
        assert!(!gate(&client), "the retired generation cannot publish");

        let mut all_outcome = None;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let std::task::Poll::Ready(result) = futures::poll!(all_set.as_mut()) {
                    all_outcome = Some(result);
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the stale waiter resolves without sending");
        assert!(
            all_outcome.expect("waiter outcome").is_err(),
            "revalidation failure sends nothing"
        );
        assert_eq!(
            transport.sent().len(),
            9,
            "the stale waiter never reached the wire"
        );
        assert!(!gate(&client));

        let fetch = spawn_refresh(&client);
        answer_settings(&client, &transport, 9, "none").await;
        fetch
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(gate(&client), "the new generation scope works normally");
    }

    async fn build_shared_client(
        pm: Arc<crate::store::persistence_manager::PersistenceManager>,
    ) -> (
        Arc<crate::client::Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        use crate::runtime_impl::TokioRuntime;
        use crate::test_utils::{MockHttpClient, install_iq_test_socket};

        let factory = crate::transport::mock::CapturingMockTransportFactory::new();
        let transport = factory.transport();
        let (client, _rx) = crate::client::Client::builder()
            .with_runtime_arc(Arc::new(TokioRuntime))
            .with_persistence_manager(pm)
            .with_transport_factory_arc(Arc::new(factory))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .build()
            .await
            .expect("client should build")
            .into_parts();
        install_iq_test_socket(&client, transport.clone());
        authenticate_iq_test_client(&client);
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        (client, transport)
    }

    async fn shared_manager_pair() -> (
        Arc<crate::store::persistence_manager::PersistenceManager>,
        Arc<crate::client::Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Arc<crate::client::Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        use crate::store::persistence_manager::PersistenceManager;
        use wacore::store::commands::DeviceCommand;
        use wacore::store::traits::Backend;

        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend as Arc<dyn Backend>)
                .await
                .expect("manager should build"),
        );
        pm.process_command(DeviceCommand::SetId(Some(
            "12025550199@s.whatsapp.net".parse().unwrap(),
        )))
        .await;
        let (client_a, transport_a) = build_shared_client(pm.clone()).await;
        let (client_b, transport_b) = build_shared_client(pm.clone()).await;
        (pm, client_a, transport_a, client_b, transport_b)
    }

    /// Two clients sharing one persistence manager keep independent
    /// generation domains. Ordering and stale rejection hold per owner.
    #[tokio::test]
    async fn shared_manager_owners_keep_independent_generation_domains() {
        let (_pm, client_a, transport_a, client_b, transport_b) = shared_manager_pair().await;
        assert!(!gate(&client_a));

        let fetch_b = spawn_refresh(&client_b);
        answer_settings(&client_b, &transport_b, 0, "none").await;
        fetch_b
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(gate(&client_a));

        let set_a = spawn_set(&client_a, PrivacyValue::All);
        let set_a_id = sent_id(&transport_a, 0).await;
        answer_iq(&client_a, &set_a_id, &iq_result(&set_a_id)).await;
        set_a.await.expect("set finishes").expect("set succeeds");
        assert!(!gate(&client_b), "A's set applies in its own domain");

        let set_b = spawn_set(&client_b, PrivacyValue::None);
        let set_b_id = sent_id(&transport_b, 1).await;
        answer_iq(&client_b, &set_b_id, &iq_result(&set_b_id)).await;
        set_b.await.expect("set finishes").expect("set succeeds");
        assert!(gate(&client_a), "B's set applies in its own domain");

        client_b.connection_generation.store(5, Ordering::SeqCst);
        let fetch_b = spawn_refresh(&client_b);
        answer_settings(&client_b, &transport_b, 2, "all").await;
        fetch_b
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(!gate(&client_a));

        let set_a = spawn_set(&client_a, PrivacyValue::None);
        let set_a_id = sent_id(&transport_a, 1).await;
        answer_iq(&client_a, &set_a_id, &iq_result(&set_a_id)).await;
        set_a.await.expect("set finishes").expect("set succeeds");
        assert!(
            gate(&client_b),
            "A's lower-generation set is not detached by B's counter"
        );
    }

    #[tokio::test]
    async fn other_category_spellings_apply_and_unknown_values_do_not() {
        let (client, transport) = authenticated_iq_client().await;
        assert!(!gate(&client));

        run_set(
            &client,
            &transport,
            0,
            PrivacyCategory::Other("readreceipts".into()),
            PrivacyValue::Other("none".into()),
            iq_result,
        )
        .await
        .expect("mocked set succeeds");

        let frame = decode_sent_iq(&transport, 0).await;
        let category = frame
            .get()
            .get_optional_child("privacy")
            .expect("privacy child")
            .get_children_by_tag("category")
            .next()
            .expect("category child");
        let mut attrs = category.attrs();
        assert_eq!(
            attrs.optional_string("name").as_deref(),
            Some("readreceipts")
        );
        assert_eq!(attrs.optional_string("value").as_deref(), Some("none"));
        assert!(gate(&client), "the Other spelling maps to the same gate");
        assert_eq!(
            next_dm_receipt_type(&client, &transport, 1, "SYNTHETIC-OTHER").await,
            "read-self"
        );

        run_set(
            &client,
            &transport,
            2,
            PrivacyCategory::Other("readreceipts".into()),
            PrivacyValue::Other("contacts".into()),
            iq_result,
        )
        .await
        .expect("mocked set succeeds");
        assert!(
            gate(&client),
            "a value outside all/none leaves the gate alone"
        );
    }

    /// Learning the LID mid-flight must not orphan the pending set or
    /// its scope, even when a refresh intervenes.
    #[tokio::test]
    async fn lid_learned_mid_set_preserves_pending_scope() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(
                "12025550199@s.whatsapp.net".parse().unwrap(),
            )))
            .await;

        let set = spawn_set(&client, PrivacyValue::All);
        let set_id = sent_id(&transport, 0).await;

        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(
                "100000000000099@lid".parse().unwrap(),
            )))
            .await;

        let fetch = spawn_refresh(&client);
        answer_settings(&client, &transport, 1, "all").await;
        fetch
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(
            gate(&client),
            "the pending set survives the LID arriving and blocks the fetch"
        );

        answer_iq(&client, &set_id, &iq_result(&set_id)).await;
        set.await.expect("set finishes").expect("set succeeds");
        assert!(!gate(&client), "the preserved set publishes");

        assert_eq!(
            next_dm_receipt_type(&client, &transport, 2, "SYNTHETIC-LID").await,
            "read"
        );
    }

    #[tokio::test]
    async fn known_lid_replacement_rejects_pending_set() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(
                "12025550199@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(
                "100000000000099@lid".parse().unwrap(),
            )))
            .await;

        let set = spawn_set(&client, PrivacyValue::All);
        let set_id = sent_id(&transport, 0).await;

        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(
                "100000000000098@lid".parse().unwrap(),
            )))
            .await;

        answer_iq(&client, &set_id, &iq_result(&set_id)).await;
        set.await.expect("set finishes").expect("set succeeds");
        assert!(
            gate(&client),
            "a changed known LID is a real replacement and rejects"
        );
    }

    async fn gated_save_client() -> (
        Arc<crate::client::Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Arc<dyn wacore::store::traits::Backend>,
        async_channel::Receiver<()>,
        async_channel::Sender<()>,
        Arc<std::sync::atomic::AtomicBool>,
    ) {
        use crate::store::release::tests::ProbeBackend;
        use wacore::store::traits::Backend;

        let (mut backend, _dropped) = ProbeBackend::new();
        let failing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        backend.fail_before_method = Some(("save", failing.clone()));
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (gate_tx, gate_rx) = async_channel::bounded(1);
        backend.entered = Some(entered_tx);
        backend.gate = Some(gate_rx);
        let backend: Arc<dyn Backend> = Arc::new(backend);
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(backend.clone()).await;
        authenticate_iq_test_client(&client);
        (client, transport, backend, entered_rx, gate_tx, failing)
    }

    /// The setter returns on the in-memory gate while the real backend
    /// save is parked. The drive task the setter started carries the
    /// save through once the gate releases, with no test-driven flush.
    #[tokio::test]
    async fn set_returns_while_save_is_gated() {
        use crate::store::persistence_manager::PersistenceManager;
        use crate::test_utils::poll_until;

        let (client, transport, backend, entered_rx, gate_tx, _failing) = gated_save_client().await;

        let set = spawn_set(&client, PrivacyValue::None);
        let set_id = sent_id(&transport, 0).await;
        answer_iq(&client, &set_id, &iq_result(&set_id)).await;

        let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), set)
            .await
            .expect("the setter must not wait on the gated save");
        outcome.expect("set finishes").expect("set succeeds");
        assert!(
            gate(&client),
            "the in-memory gate applies before persistence completes"
        );

        entered_rx
            .recv()
            .await
            .expect("the setter's drive reached the backend save");
        gate_tx.send(()).await.expect("release the save");

        poll_until("the driven save finishes", || {
            !client.persistence_manager.read_receipts_save_in_flight()
        })
        .await;
        let reopened = PersistenceManager::new(backend).await.unwrap();
        assert!(reopened.get_device_snapshot().read_receipts_disabled);
    }

    /// A second confirmed change during a parked save is honored after
    /// the first save completes. The latest value is what persists.
    #[tokio::test]
    async fn second_update_during_parked_save_persists_latest() {
        use crate::store::persistence_manager::PersistenceManager;
        use crate::test_utils::poll_until;

        let (client, transport, backend, entered_rx, gate_tx, _failing) = gated_save_client().await;

        let first = spawn_set(&client, PrivacyValue::None);
        let first_id = sent_id(&transport, 0).await;
        answer_iq(&client, &first_id, &iq_result(&first_id)).await;
        first
            .await
            .expect("first finishes")
            .expect("first succeeds");
        assert!(gate(&client));
        entered_rx.recv().await.expect("the first save is parked");

        let second = spawn_set(&client, PrivacyValue::All);
        let second_id = sent_id(&transport, 1).await;
        answer_iq(&client, &second_id, &iq_result(&second_id)).await;
        second
            .await
            .expect("second finishes")
            .expect("second succeeds");
        assert!(!gate(&client), "the second change applies in memory");

        gate_tx.send(()).await.expect("release the first save");
        entered_rx
            .recv()
            .await
            .expect("the second change drives another save");
        gate_tx.send(()).await.expect("release the second save");

        poll_until("both saves finish", || {
            !client.persistence_manager.read_receipts_save_in_flight()
        })
        .await;
        let reopened = PersistenceManager::new(backend).await.unwrap();
        assert!(
            !reopened.get_device_snapshot().read_receipts_disabled,
            "the latest confirmed value is the persisted one"
        );
    }

    /// A save that fails twice (initial drive plus the requested retry)
    /// leaves the dirty flag set. A later same-value retry drives the
    /// save again and persists, behind no other work.
    #[tokio::test]
    async fn failed_save_then_same_value_retry_persists() {
        use crate::store::persistence_manager::PersistenceManager;
        use crate::test_utils::poll_until;
        use std::sync::atomic::Ordering;

        let (client, transport, backend, entered_rx, gate_tx, failing) = gated_save_client().await;

        let first = spawn_set(&client, PrivacyValue::None);
        let first_id = sent_id(&transport, 0).await;
        answer_iq(&client, &first_id, &iq_result(&first_id)).await;
        first
            .await
            .expect("first finishes")
            .expect("first succeeds");
        entered_rx.recv().await.expect("the first save is parked");

        let second = spawn_set(&client, PrivacyValue::All);
        let second_id = sent_id(&transport, 1).await;
        answer_iq(&client, &second_id, &iq_result(&second_id)).await;
        second
            .await
            .expect("second finishes")
            .expect("second succeeds");
        assert!(!gate(&client), "the second change applies in memory");

        failing.store(true, Ordering::SeqCst);
        gate_tx.send(()).await.expect("release the first save");
        entered_rx
            .recv()
            .await
            .expect("the queued request retries the save after failure");
        gate_tx.send(()).await.expect("release the retry save");

        poll_until("the failed drive stops", || {
            !client.persistence_manager.read_receipts_save_in_flight()
        })
        .await;
        assert!(!gate(&client), "the in-memory gate never regressed");

        failing.store(false, Ordering::SeqCst);
        let third = spawn_set(&client, PrivacyValue::All);
        let third_id = sent_id(&transport, 2).await;
        answer_iq(&client, &third_id, &iq_result(&third_id)).await;
        third
            .await
            .expect("third finishes")
            .expect("third succeeds");
        entered_rx
            .recv()
            .await
            .expect("the same-value retry drives the save");
        gate_tx.send(()).await.expect("release the retry save");

        poll_until("the retry save finishes", || {
            !client.persistence_manager.read_receipts_save_in_flight()
        })
        .await;
        let reopened = PersistenceManager::new(backend).await.unwrap();
        assert!(!reopened.get_device_snapshot().read_receipts_disabled);
    }

    /// A same-value confirmation that lands while the first save is
    /// parked in the backend (dirty already consumed by that save)
    /// must still queue the drive: when the parked save then fails,
    /// the running drive retries and persists with no third set and
    /// no manual flush.
    #[tokio::test]
    async fn same_value_confirmation_during_failed_save_drives_retry() {
        use crate::store::persistence_manager::PersistenceManager;
        use crate::test_utils::poll_until;
        use std::sync::atomic::Ordering;

        let (client, transport, backend, entered_rx, gate_tx, failing) = gated_save_client().await;

        let first = spawn_set(&client, PrivacyValue::None);
        let first_id = sent_id(&transport, 0).await;
        answer_iq(&client, &first_id, &iq_result(&first_id)).await;
        first
            .await
            .expect("first finishes")
            .expect("first succeeds");
        assert!(gate(&client));
        entered_rx.recv().await.expect("the first save is parked");

        failing.store(true, Ordering::SeqCst);
        let second = spawn_set(&client, PrivacyValue::None);
        let second_id = sent_id(&transport, 1).await;
        answer_iq(&client, &second_id, &iq_result(&second_id)).await;
        second
            .await
            .expect("second finishes")
            .expect("second succeeds");
        assert!(gate(&client), "the same-value confirmation applies");

        gate_tx.send(()).await.expect("release the failing save");
        tokio::time::timeout(std::time::Duration::from_secs(2), entered_rx.recv())
            .await
            .expect("the same-value confirmation queued a retry drive")
            .expect("the retry reached the backend");
        failing.store(false, Ordering::SeqCst);
        gate_tx.send(()).await.expect("release the retry save");

        poll_until("the retry drive finishes", || {
            !client.persistence_manager.read_receipts_save_in_flight()
        })
        .await;
        let reopened = PersistenceManager::new(backend).await.unwrap();
        assert!(
            reopened.get_device_snapshot().read_receipts_disabled,
            "the drive persisted the value with no third set or manual flush"
        );
    }

    /// A setter ranked on one socket must never submit on a successor
    /// installed on the same generation while it waits. The holder's
    /// frame goes only to its originating socket and its publication
    /// is rechecked against that socket; the queued waiter is rejected
    /// at ranking after the gate wait instead of sending on the
    /// replacement, and the gate is free for a fresh set afterwards.
    #[tokio::test(flavor = "current_thread")]
    async fn set_ranked_on_replaced_socket_never_reaches_successor() {
        use crate::test_utils::{install_iq_test_socket, poll_until};

        let (client, transport) = authenticated_iq_client().await;
        assert!(!gate(&client));

        let dummy = NodeBuilder::new("receipt")
            .attr("to", "12025550101@s.whatsapp.net")
            .attr("type", "read")
            .build();
        let mut fillers = Vec::new();
        for _ in 0..8 {
            let mut filler = Box::pin(client.send_node(dummy.clone()));
            assert!(futures::poll!(filler.as_mut()).is_pending());
            fillers.push(filler);
        }

        let mut holder =
            Box::pin(client.set_privacy_setting(PrivacyCategory::ReadReceipts, PrivacyValue::None));
        assert!(
            futures::poll!(holder.as_mut()).is_pending(),
            "the holder ranks and parks before enqueue"
        );
        let mut waiter =
            Box::pin(client.set_privacy_setting(PrivacyCategory::ReadReceipts, PrivacyValue::All));
        assert!(futures::poll!(waiter.as_mut()).is_pending());

        let factory = crate::transport::mock::CapturingMockTransportFactory::new();
        let transport_b = factory.transport();
        install_iq_test_socket(&client, transport_b.clone());

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if transport.sent().len() == 9 {
                    break;
                }
                let _ = futures::poll!(holder.as_mut());
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the holder submits after the queue drains");
        assert_eq!(frame_set_value(&transport, 8).await, "none");
        assert!(
            transport_b.sent().is_empty(),
            "nothing reached the successor socket"
        );

        let mut waiter_outcome = None;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let _ = futures::poll!(holder.as_mut());
                if let std::task::Poll::Ready(result) = futures::poll!(waiter.as_mut()) {
                    waiter_outcome = Some(result);
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the waiter resolves at ranking without sending");
        assert!(
            matches!(
                waiter_outcome.expect("waiter outcome"),
                Err(crate::request::IqError::NotConnected)
            ),
            "a scope stale at ranking is rejected, not sent to the successor"
        );
        assert!(
            transport_b.sent().is_empty(),
            "the waiter never reached the successor socket"
        );

        let holder_id = sent_id(&transport, 8).await;
        answer_iq(&client, &holder_id, &iq_result(&holder_id)).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if futures::poll!(holder.as_mut()).is_ready() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the holder finishes");
        assert!(
            !gate(&client),
            "the holder publication rechecks its originating socket and is suppressed"
        );

        let fresh = spawn_set(&client, PrivacyValue::None);
        poll_until("the fresh set reaches the successor transport", || {
            transport_b.sent().len() == 1
        })
        .await;
        let fresh_id = sent_id(&transport_b, 0).await;
        answer_iq(&client, &fresh_id, &iq_result(&fresh_id)).await;
        fresh
            .await
            .expect("fresh finishes")
            .expect("fresh succeeds on the successor scope");
        assert!(gate(&client));
    }

    #[tokio::test]
    async fn suppressed_startup_fetch_retries_after_pending_set_fails() {
        use crate::test_utils::poll_until;
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;

        let set = spawn_set(&client, PrivacyValue::All);
        let set_id = sent_id(&transport, 0).await;

        let fetch = spawn_refresh(&client);
        answer_settings(&client, &transport, 1, "all").await;
        fetch
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(
            gate(&client),
            "the pending set suppresses the opening fetch"
        );

        answer_iq(&client, &set_id, &iq_error(&set_id)).await;
        assert!(set.await.expect("set finishes").is_err());

        poll_until("the retry fetch reaches the transport", || {
            transport.sent().len() == 3
        })
        .await;
        answer_settings(&client, &transport, 2, "none").await;
        poll_until("the retry scope is released", || {
            client.persistence_manager.read_receipts_live_scope_count() == 0
        })
        .await;
        assert!(
            gate(&client),
            "the fresh reply (none), not the suppressed all, decides"
        );
    }

    #[tokio::test]
    async fn suppressed_startup_fetch_does_not_retry_after_set_succeeds() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;

        let set = spawn_set(&client, PrivacyValue::All);
        let set_id = sent_id(&transport, 0).await;

        let fetch = spawn_refresh(&client);
        answer_settings(&client, &transport, 1, "all").await;
        fetch
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(gate(&client));

        answer_iq(&client, &set_id, &iq_result(&set_id)).await;
        set.await.expect("set finishes").expect("set succeeds");
        assert!(!gate(&client));

        crate::test_utils::poll_until("the watcher scope is released", || {
            client.persistence_manager.read_receipts_live_scope_count() == 0
        })
        .await;
        assert_eq!(
            transport.sent().len(),
            2,
            "a successful set leaves nothing suppressed to retry"
        );
    }

    /// A ticket admitted with LID X must not publish after the device
    /// identity moves to Y, even though the scope was created before X
    /// was known. The earlier ticket admitted with no LID still applies.
    #[tokio::test]
    async fn ticket_identity_is_pinned_against_later_lid_change() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(
                "12025550199@s.whatsapp.net".parse().unwrap(),
            )))
            .await;

        let first = spawn_set(&client, PrivacyValue::All);
        let first_id = sent_id(&transport, 0).await;

        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(
                "100000000000099@lid".parse().unwrap(),
            )))
            .await;
        let second = spawn_set(&client, PrivacyValue::None);
        let second_id = sent_id(&transport, 1).await;

        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(
                "100000000000098@lid".parse().unwrap(),
            )))
            .await;

        answer_iq(&client, &second_id, &iq_result(&second_id)).await;
        second
            .await
            .expect("second finishes")
            .expect("second succeeds");
        assert!(
            gate(&client),
            "the ticket admitted with the old LID cannot publish"
        );

        answer_iq(&client, &first_id, &iq_result(&first_id)).await;
        first
            .await
            .expect("first finishes")
            .expect("first succeeds");
        assert!(
            !gate(&client),
            "the ticket admitted before any LID was known still applies"
        );
    }

    /// While A has a pending set on the shared gate, B's startup fetch
    /// must not open it. A confirming keeps it closed with no retry. A
    /// failing earns B exactly one fresh retry fetch.
    #[tokio::test]
    async fn cross_owner_pending_set_blocks_other_owner_opening_fetch() {
        use crate::test_utils::poll_until;
        use wacore::store::commands::DeviceCommand;

        let (pm, client_a, transport_a, client_b, transport_b) = shared_manager_pair().await;
        pm.process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        assert!(gate(&client_a));

        let set_a = spawn_set(&client_a, PrivacyValue::None);
        let set_a_id = sent_id(&transport_a, 0).await;

        client_b.connection_generation.store(5, Ordering::SeqCst);
        let fetch_b = spawn_refresh(&client_b);
        answer_settings(&client_b, &transport_b, 0, "all").await;
        fetch_b
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(
            gate(&client_a),
            "B's fetch must not open over A's pending set"
        );

        answer_iq(&client_a, &set_a_id, &iq_result(&set_a_id)).await;
        set_a.await.expect("set finishes").expect("set succeeds");
        assert!(gate(&client_b), "A confirmed none, gate stays closed");
        poll_until("all watcher scopes are released", || {
            client_a
                .persistence_manager
                .read_receipts_live_scope_count()
                == 0
        })
        .await;
        assert_eq!(
            transport_b.sent().len(),
            1,
            "no retry frame after the confirmed set"
        );

        let set_a = spawn_set(&client_a, PrivacyValue::None);
        let set_a_id = sent_id(&transport_a, 1).await;
        let fetch_b = spawn_refresh(&client_b);
        answer_settings(&client_b, &transport_b, 1, "all").await;
        fetch_b
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(gate(&client_a));

        answer_iq(&client_a, &set_a_id, &iq_error(&set_a_id)).await;
        assert!(set_a.await.expect("set finishes").is_err());

        poll_until("B's retry fetch reaches the transport", || {
            transport_b.sent().len() == 3
        })
        .await;
        answer_settings(&client_b, &transport_b, 2, "all").await;
        poll_until("the retry applies", || !gate(&client_a)).await;
        assert_eq!(transport_b.sent().len(), 3, "exactly one retry fetch");
    }

    #[tokio::test]
    async fn cancelled_set_does_not_suppress_later_fetch() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        assert!(gate(&client));

        let set = spawn_set(&client, PrivacyValue::All);
        let _set_id = sent_id(&transport, 0).await;
        set.abort();
        let _ = set.await;

        let fetch = spawn_refresh(&client);
        let fetch_id = sent_id(&transport, 1).await;
        answer_iq(
            &client,
            &fetch_id,
            &settings_reply(&fetch_id, &[("readreceipts", "all")]),
        )
        .await;
        fetch
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");

        assert!(
            !gate(&client),
            "a cancelled set settles, so the fresh fetch may open the gate"
        );
    }

    /// Two sets are pending. Settling the second must not unpend the
    /// first, so a fetch still cannot open the gate. Once the first
    /// settles too, a fresh fetch opens it.
    #[tokio::test]
    async fn settling_second_set_does_not_unpend_first() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;

        let first = spawn_set(&client, PrivacyValue::All);
        let first_id = sent_id(&transport, 0).await;
        let second = spawn_set(&client, PrivacyValue::All);
        let second_id = sent_id(&transport, 1).await;

        answer_iq(&client, &second_id, &iq_error(&second_id)).await;
        assert!(second.await.expect("second finishes").is_err());

        let fetch = spawn_refresh(&client);
        let fetch_id = sent_id(&transport, 2).await;
        answer_iq(
            &client,
            &fetch_id,
            &settings_reply(&fetch_id, &[("readreceipts", "all")]),
        )
        .await;
        fetch
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(
            gate(&client),
            "the first set is still pending, so the fetch cannot open the gate"
        );

        answer_iq(&client, &first_id, &iq_error(&first_id)).await;
        assert!(first.await.expect("first finishes").is_err());

        // The suppressed fetch's watcher now retries with a fresh fetch.
        crate::test_utils::poll_until("the retry fetch reaches the transport", || {
            transport.sent().len() == 4
        })
        .await;
        answer_settings(&client, &transport, 3, "all").await;
        crate::test_utils::poll_until("the retry fetch applies", || !gate(&client)).await;
    }

    /// A set pending on the old generation neither blocks the new
    /// scope's fetch nor settles new work when its guard finally drops.
    #[tokio::test]
    async fn old_scope_set_neither_blocks_nor_settles_new_scope() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;

        let old_set = spawn_set(&client, PrivacyValue::All);
        let _old_id = sent_id(&transport, 0).await;

        client.connection_generation.fetch_add(1, Ordering::AcqRel);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );

        let fetch = spawn_refresh(&client);
        let fetch_id = sent_id(&transport, 1).await;
        answer_iq(
            &client,
            &fetch_id,
            &settings_reply(&fetch_id, &[("readreceipts", "all")]),
        )
        .await;
        fetch
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(
            !gate(&client),
            "the old scope pending set must not block the new scope fetch"
        );

        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        let new_set = spawn_set(&client, PrivacyValue::None);
        let _new_id = sent_id(&transport, 2).await;

        old_set.abort();
        let _ = old_set.await;

        let fetch = spawn_refresh(&client);
        let fetch_id = sent_id(&transport, 3).await;
        answer_iq(
            &client,
            &fetch_id,
            &settings_reply(&fetch_id, &[("readreceipts", "all")]),
        )
        .await;
        fetch
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(
            gate(&client),
            "releasing the old guard must not settle the live new set"
        );

        new_set.abort();
        let _ = new_set.await;
        assert!(gate(&client));
    }

    /// A confirmed set whose value already matches the gate still stamps
    /// applied order, without churning the snapshot. An earlier fetch
    /// answering the opposite value afterwards loses to that stamp. A
    /// later unchanged fetch also leaves the snapshot alone.
    #[tokio::test]
    async fn unchanged_set_stamps_without_snapshot_churn() {
        let (client, transport) = authenticated_iq_client().await;
        assert!(!gate(&client));

        let fetch = spawn_refresh(&client);
        let fetch_id = sent_id(&transport, 0).await;

        let before_set = client.persistence_manager.get_device_snapshot();
        run_set(
            &client,
            &transport,
            1,
            PrivacyCategory::ReadReceipts,
            PrivacyValue::All,
            iq_result,
        )
        .await
        .expect("mocked set succeeds");
        assert!(
            Arc::ptr_eq(
                &before_set,
                &client.persistence_manager.get_device_snapshot()
            ),
            "an unchanged set must not republish the device snapshot"
        );

        answer_iq(
            &client,
            &fetch_id,
            &settings_reply(&fetch_id, &[("readreceipts", "none")]),
        )
        .await;
        fetch
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(
            !gate(&client),
            "the earlier fetch cannot overwrite the confirmed unchanged set"
        );

        let before_fetch = client.persistence_manager.get_device_snapshot();
        let fetch = spawn_refresh(&client);
        let fetch_id = sent_id(&transport, 2).await;
        answer_iq(
            &client,
            &fetch_id,
            &settings_reply(&fetch_id, &[("readreceipts", "all")]),
        )
        .await;
        fetch
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(
            Arc::ptr_eq(
                &before_fetch,
                &client.persistence_manager.get_device_snapshot()
            ),
            "an unchanged fetch must not republish the device snapshot"
        );
    }

    #[tokio::test]
    async fn publication_after_identity_change_cannot_land() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(
                "12025550199@s.whatsapp.net".parse().unwrap(),
            )))
            .await;

        let set = spawn_set(&client, PrivacyValue::All);
        let set_id = sent_id(&transport, 0).await;

        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(
                "12025550198@s.whatsapp.net".parse().unwrap(),
            )))
            .await;

        answer_iq(&client, &set_id, &iq_result(&set_id)).await;
        set.await.expect("set finishes").expect("set succeeds");

        assert!(
            gate(&client),
            "the locked identity changed, so the stale set cannot publish"
        );
    }

    /// A delayed begin from generation 1 arrives while a generation 2
    /// set is pending. It sends nothing and cannot replace the live
    /// scope, so the pending protection survives for the gen2 fetch.
    #[tokio::test]
    async fn stale_generation_begin_cannot_replace_live_scope() {
        use crate::test_utils::poll_until;
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        client.connection_generation.store(2, Ordering::SeqCst);
        client.authenticated_generation.store(2, Ordering::SeqCst);

        let set = spawn_set(&client, PrivacyValue::All);
        let set_id = sent_id(&transport, 0).await;

        let stale_client = client.clone();
        let stale_fetch =
            tokio::spawn(async move { stale_client.refresh_privacy_settings(1).await });
        assert!(
            stale_fetch.await.expect("stale fetch finishes").is_err(),
            "a retired generation refuses before sending"
        );
        assert_eq!(transport.sent().len(), 1, "the stale fetch sent nothing");

        let fetch = spawn_refresh(&client);
        answer_settings(&client, &transport, 1, "all").await;
        fetch
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(
            gate(&client),
            "the live generation 2 scope still holds the pending set"
        );

        answer_iq(&client, &set_id, &iq_error(&set_id)).await;
        assert!(set.await.expect("set finishes").is_err());

        poll_until("the retry fetch reaches the transport", || {
            transport.sent().len() == 3
        })
        .await;
        answer_settings(&client, &transport, 2, "all").await;
        poll_until("the retry fetch applies", || !gate(&client)).await;
    }

    /// Account A, then B, then A again. The first A scope is retired, so
    /// its ticket cannot publish even though generation and identity
    /// match the second A scope.
    #[tokio::test]
    async fn retired_scope_ticket_cannot_publish_after_account_returns() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        let set_id_to = |user: &'static str| {
            DeviceCommand::SetId(Some(format!("{user}@s.whatsapp.net").parse().unwrap()))
        };
        client
            .persistence_manager
            .process_command(set_id_to("12025550199"))
            .await;

        let first = spawn_refresh(&client);
        let _first_id = sent_id(&transport, 0).await;

        client
            .persistence_manager
            .process_command(set_id_to("12025550198"))
            .await;
        let second = spawn_refresh(&client);
        answer_settings(&client, &transport, 1, "none").await;
        second
            .await
            .expect("second finishes")
            .expect("second succeeds");

        client
            .persistence_manager
            .process_command(set_id_to("12025550199"))
            .await;
        let third = spawn_refresh(&client);
        answer_settings(&client, &transport, 2, "none").await;
        third
            .await
            .expect("third finishes")
            .expect("third succeeds");

        answer_settings(&client, &transport, 0, "all").await;
        first
            .await
            .expect("first finishes")
            .expect("first succeeds");

        assert!(
            gate(&client),
            "the retired first scope must not publish over the second"
        );
    }

    #[tokio::test]
    async fn refresh_without_usable_value_leaves_gate_alone() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = authenticated_iq_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;

        for (index, categories) in [
            (0, &[("last", "all")][..]),
            (1, &[("readreceipts", "brand_new_value")][..]),
        ] {
            let fetch = spawn_refresh(&client);
            let id = sent_id(&transport, index).await;
            answer_iq(&client, &id, &settings_reply(&id, categories)).await;
            fetch
                .await
                .expect("refresh finishes")
                .expect("refresh succeeds");
            assert!(
                gate(&client),
                "categories {categories:?} prove no readreceipts value"
            );
        }
    }

    #[test]
    fn ephemeral_setting_message_shape() {
        let msg = build_ephemeral_setting_message(86400, 1_700_000_000);
        let pm = msg
            .protocol_message
            .as_option()
            .expect("protocol_message set");
        assert_eq!(
            pm.r#type,
            Some(wa::message::protocol_message::Type::EphemeralSetting)
        );
        assert_eq!(pm.ephemeral_expiration, Some(86400));
        assert_eq!(pm.ephemeral_setting_timestamp, Some(1_700_000_000));
        let dm = pm
            .disappearing_mode
            .as_option()
            .expect("disappearing_mode set");
        assert_eq!(
            dm.initiator,
            Some(wa::disappearing_mode::Initiator::ChangedInChat)
        );
        assert_eq!(dm.trigger, Some(wa::disappearing_mode::Trigger::Unknown));
    }

    #[test]
    fn ephemeral_setting_disable_uses_zero_duration() {
        let msg = build_ephemeral_setting_message(0, 1);
        assert_eq!(
            msg.protocol_message
                .as_option()
                .unwrap()
                .ephemeral_expiration,
            Some(0)
        );
    }
}
