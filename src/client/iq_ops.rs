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
                response.delta_update,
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
        &self,
        generation: u64,
    ) -> Result<wacore::iq::privacy::PrivacySettingsResponse, crate::request::IqError> {
        let ticket = self
            .persistence_manager
            .begin_read_receipts_fetch(generation);
        let settings = self.fetch_privacy_settings().await?;
        if let Some(disabled) = privacy_read_receipts_disabled(&settings) {
            self.persistence_manager
                .publish_read_receipts(ticket, &self.connection_generation, disabled)
                .await;
        }
        Ok(settings)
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
        use wacore::iq::privacy::{PrivacyCategory, PrivacyValue, SetPrivacySettingSpec};

        // Only `readreceipts` has a local mirror, and only its two valid
        // values map onto it. The ticket marks this set pending for the
        // round trip, including on error or cancellation.
        let disabled = match (&category, &value) {
            (PrivacyCategory::ReadReceipts, PrivacyValue::All) => Some(false),
            (PrivacyCategory::ReadReceipts, PrivacyValue::None) => Some(true),
            _ => None,
        };
        let ticket = disabled.map(|_| {
            self.persistence_manager
                .begin_read_receipts_set(self.connection_generation.load(Ordering::Acquire))
        });

        let response = self
            .execute(SetPrivacySettingSpec::new(category, value))
            .await?;

        if let (Some(ticket), Some(disabled)) = (ticket, disabled) {
            self.persistence_manager
                .publish_read_receipts(ticket, &self.connection_generation, disabled)
                .await;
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
                "set_chat_disappearing_timer is 1:1-only; use Groups::set_ephemeral for groups"
                    .into(),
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
    use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use wacore::iq::privacy::{PrivacyCategory, PrivacyValue};
    use wacore_binary::Node;
    use wacore_binary::builder::NodeBuilder;
    use waproto::whatsapp as wa;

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
        let (client, transport) = create_iq_test_client().await;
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

        let (client, transport) = create_iq_test_client().await;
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
        let (client, transport) = create_iq_test_client().await;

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
        let (client, transport) = create_iq_test_client().await;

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
        let (client, transport) = create_iq_test_client().await;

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

        let (client, transport) = create_iq_test_client().await;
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

        let (client, transport) = create_iq_test_client().await;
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

        let (client, transport) = create_iq_test_client().await;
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

    #[tokio::test]
    async fn cancelled_set_does_not_suppress_later_fetch() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = create_iq_test_client().await;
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

        let (client, transport) = create_iq_test_client().await;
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
            !gate(&client),
            "with no set pending, an independent fetch opens the gate"
        );
    }

    /// A set pending on the old generation neither blocks the new
    /// scope's fetch nor settles new work when its guard finally drops.
    #[tokio::test]
    async fn old_scope_set_neither_blocks_nor_settles_new_scope() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = create_iq_test_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;

        let old_set = spawn_set(&client, PrivacyValue::All);
        let _old_id = sent_id(&transport, 0).await;

        client.connection_generation.fetch_add(1, Ordering::AcqRel);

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
        let (client, transport) = create_iq_test_client().await;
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

        let (client, transport) = create_iq_test_client().await;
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
    /// set is pending. It must not replace the live scope, or the
    /// pending protection vanishes and a stale `all` fetch opens the
    /// disabled gate.
    #[tokio::test]
    async fn stale_generation_begin_cannot_replace_live_scope() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = create_iq_test_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetReadReceiptsDisabled(true))
            .await;
        client.connection_generation.store(2, Ordering::SeqCst);

        let set = spawn_set(&client, PrivacyValue::All);
        let set_id = sent_id(&transport, 0).await;

        let stale_client = client.clone();
        let stale_fetch =
            tokio::spawn(async move { stale_client.refresh_privacy_settings(1).await });
        answer_settings(&client, &transport, 1, "all").await;
        stale_fetch
            .await
            .expect("stale fetch finishes")
            .expect("stale fetch succeeds");
        assert!(gate(&client));

        let fetch = spawn_refresh(&client);
        answer_settings(&client, &transport, 2, "all").await;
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

        let fetch = spawn_refresh(&client);
        answer_settings(&client, &transport, 3, "all").await;
        fetch
            .await
            .expect("fetch finishes")
            .expect("fetch succeeds");
        assert!(!gate(&client));
    }

    /// Account A, then B, then A again. The first A scope is retired, so
    /// its ticket cannot publish even though generation and identity
    /// match the second A scope.
    #[tokio::test]
    async fn retired_scope_ticket_cannot_publish_after_account_returns() {
        use wacore::store::commands::DeviceCommand;

        let (client, transport) = create_iq_test_client().await;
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

        let (client, transport) = create_iq_test_client().await;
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
