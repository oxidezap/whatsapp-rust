//! Test-only destructor/parked-I/O backend, retaining the backend's overrides.
use wacore::types::byte_roles::GroupRetirementToken;

use super::release::tests::ProbeBackend;
use super::traits::*;
use bytes::Bytes;
use std::sync::Arc;
use wacore::appstate::hash::HashState;
use wacore::appstate::processor::AppStateMutationMAC;
use wacore::runtime::BoxFuture;
use wacore::store::error::Result;

// Keep every override of the test's inner backend, while allowing the test
// to park chosen I/O methods. This decorator is never compiled in production.
macro_rules! forward_methods {
    ($(fn $method:ident<$($lt:lifetime),+>($receiver:ident: &$self_lt:lifetime Self $(, $arg:ident: $ty:ty)*) -> $out:ty;)+) => {
        $(fn $method<$($lt,)+ 'async_trait>(&$self_lt self $(, $arg: $ty)*) -> BoxFuture<'async_trait, $out>
        where $($lt: 'async_trait,)+ Self: 'async_trait {
            Box::pin(async move {
                self.before_call(stringify!($method)).await;
                if self.force_no_device_account_types
                    && matches!(
                        stringify!($method),
                        "get_device_account_type"
                            | "get_device_account_types"
                            | "update_device_list_with_account_type"
                            | "update_device_lists_with_account_types"
                    )
                {
                    self.typed_account_type_calls
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return Err(wacore::store::error::StoreError::Validation(
                        "typed account-type call on unsupported backend probe".into(),
                    ));
                }
                if stringify!($method) == "get_sent_message" && self.unsupported_get_sent_message {
                    return Err(wacore::store::error::StoreError::Io(std::io::Error::new(
                        std::io::ErrorKind::Unsupported,
                        "synthetic take-only backend",
                    )));
                }
                if self.should_fail_before(stringify!($method)) {
                    return Err(wacore::store::error::StoreError::Io(std::io::Error::other("synthetic failure before commit")));
                }
                let result = self.backend.$method($($arg),*).await;
                self.before_call(concat!("after:", stringify!($method))).await;
                if self.gate_method == concat!("after:", stringify!($method)) {
                    self.after_gate_exits
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                if self.should_fail_after(stringify!($method)) {
                    return Err(wacore::store::error::StoreError::Io(std::io::Error::other("synthetic failure after commit")));
                }
                result
            })
        })+
    };
}

macro_rules! forward_domains {
    ($owner:ty) => {
        impl SignalStore for $owner {
            fn put_identity<'s, 'a, 'async_trait>(
                &'s self,
                address: &'a str,
                key: crate::IdentityKeyBytes,
            ) -> BoxFuture<'async_trait, Result<()>>
            where
                's: 'async_trait,
                'a: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    let backend = self.backend.clone();
                    let address = address.to_owned();
                    let entered = self.entered.clone();
                    let gate = self.gate.clone();
                    let gate_method = self.gate_method;
                    let gated = self.identity_gate_key.is_none_or(|expected| expected == key);
                    let fail_before = self.fail_before_method.as_ref()
                        .filter(|(method, _)| *method == "put_identity")
                        .map(|(_, failing)| failing.clone());
                    let fail_after = self.fail_after_method == Some("put_identity");
                    let write = async move {
                        if gated && gate_method == "put_identity" {
                            if let Some(entered) = &entered { entered.send(()).await.expect("announce I/O"); }
                            if let Some(gate) = &gate { gate.recv().await.expect("unpark I/O"); }
                        }
                        if fail_before.as_ref().is_some_and(|failing| failing.load(std::sync::atomic::Ordering::Relaxed)) {
                            return Err(wacore::store::error::StoreError::Io(std::io::Error::other("synthetic failure before commit")));
                        }
                        let result = backend.put_identity(&address, key).await;
                        if gated && gate_method == "after:put_identity" {
                            if let Some(entered) = &entered { entered.send(()).await.expect("announce I/O"); }
                            if let Some(gate) = &gate { gate.recv().await.expect("unpark I/O"); }
                        }
                        if fail_after {
                            return Err(wacore::store::error::StoreError::Io(std::io::Error::other("synthetic failure after commit")));
                        }
                        result
                    };
                    if self.detach_identity_writes {
                        tokio::spawn(write).await.map_err(|error| wacore::store::error::StoreError::Io(std::io::Error::other(error.to_string())))?
                    } else {
                        write.await
                    }
                })
            }
            forward_methods! {
                fn put_identities_batch<'s, 'a>(this: &'s Self, identities: &'a [(Arc<str>, crate::IdentityKeyBytes)]) -> Result<()>;
                fn load_identity<'s, 'a>(this: &'s Self, address: &'a str) -> Result<Option<crate::IdentityKeyBytes>>;
                fn delete_identity<'s, 'a>(this: &'s Self, address: &'a str) -> Result<()>;
                fn delete_identities_batch<'s, 'a>(this: &'s Self, addresses: &'a [Arc<str>]) -> Result<()>;
                fn get_session<'s, 'a>(this: &'s Self, address: &'a str) -> Result<Option<Bytes>>;
                fn put_session<'s, 'a, 'b>(this: &'s Self, address: &'a str, session: &'b [u8]) -> Result<()>;
                fn put_sessions_batch<'s, 'a>(this: &'s Self, sessions: &'a [(Arc<str>, Bytes)]) -> Result<()>;
                fn put_sessions_and_retire_kyber_prekeys<'s, 'a, 'b>(this: &'s Self, sessions: &'a [(Arc<str>, Bytes)], consumed: &'b [u32]) -> Result<()>;
                fn get_sessions_batch<'s, 'a>(this: &'s Self, addresses: &'a [Arc<str>]) -> Result<Vec<(Arc<str>, Bytes)>>;
                fn delete_session<'s, 'a>(this: &'s Self, address: &'a str) -> Result<()>;
                fn delete_sessions_batch<'s, 'a>(this: &'s Self, addresses: &'a [Arc<str>]) -> Result<()>;
                fn has_session<'s, 'a>(this: &'s Self, address: &'a str) -> Result<bool>;
                fn has_signal_state_for_user<'s, 'a>(this: &'s Self, user: &'a str) -> Result<bool>;
                fn get_signal_addresses_for_user<'s, 'a>(this: &'s Self, user: &'a str) -> Result<Vec<Arc<str>>>;
                fn store_prekey<'s, 'a>(this: &'s Self, id: u32, record: &'a [u8], uploaded: PreKeyUploadState) -> Result<()>;
                fn store_prekeys_batch<'s, 'a>(this: &'s Self, keys: &'a [(u32, Bytes)], uploaded: PreKeyUploadState) -> Result<()>;
                fn load_prekey<'s>(this: &'s Self, id: u32) -> Result<Option<Bytes>>;
                fn load_prekeys_batch<'s, 'a>(this: &'s Self, ids: &'a [u32]) -> Result<Vec<(u32, Bytes)>>;
                fn mark_prekeys_uploaded<'s, 'a>(this: &'s Self, ids: &'a [u32]) -> Result<()>;
                fn remove_prekey<'s>(this: &'s Self, id: u32) -> Result<()>;
                fn remove_prekeys_batch<'s, 'a>(this: &'s Self, ids: &'a [u32]) -> Result<()>;
                fn get_max_prekey_id<'s>(this: &'s Self) -> Result<u32>;
                fn store_signed_prekey<'s, 'a>(this: &'s Self, id: u32, record: &'a [u8]) -> Result<()>;
                fn load_signed_prekey<'s>(this: &'s Self, id: u32) -> Result<Option<Vec<u8>>>;
                fn load_all_signed_prekeys<'s>(this: &'s Self) -> Result<Vec<(u32, Vec<u8>)>>;
                fn remove_signed_prekey<'s>(this: &'s Self, id: u32) -> Result<()>;
                fn put_sender_key<'s, 'a, 'b>(this: &'s Self, address: &'a str, record: &'b [u8]) -> Result<()>;
                fn put_sender_keys_batch<'s, 'a>(this: &'s Self, sender_keys: &'a [(Arc<str>, Bytes)]) -> Result<()>;
                fn get_sender_key<'s, 'a>(this: &'s Self, address: &'a str) -> Result<Option<Vec<u8>>>;
                fn delete_sender_key<'s, 'a>(this: &'s Self, address: &'a str) -> Result<()>;
                fn delete_sender_keys_batch<'s, 'a>(this: &'s Self, addresses: &'a [Arc<str>]) -> Result<()>;
                fn store_kyber_prekeys<'s, 'a>(this: &'s Self, keys: &'a [KyberPreKeyRow]) -> Result<()>;
                fn load_kyber_prekey<'s>(this: &'s Self, id: u32) -> Result<Option<KyberPreKeyRow>>;
                fn mark_kyber_prekeys_uploaded<'s, 'a>(this: &'s Self, ids: &'a [u32]) -> Result<()>;
                fn remove_kyber_prekeys<'s, 'a>(this: &'s Self, ids: &'a [u32]) -> Result<()>;
                fn load_latest_kyber_last_resort<'s>(this: &'s Self, uploaded: PreKeyUploadState) -> Result<Option<KyberPreKeyRow>>;
                fn reserve_kyber_prekey_ids<'s>(this: &'s Self, count: u32) -> Result<u32>;
                fn load_kyber_set_plan<'s>(this: &'s Self) -> Result<Option<wacore::store::traits::KyberSetPlan>>;
                fn set_kyber_set_plan<'s>(this: &'s Self, plan: Option<wacore::store::traits::KyberSetPlan>) -> Result<()>;
                fn load_pq_migrated<'s>(this: &'s Self) -> Result<bool>;
                fn set_pq_migrated<'s>(this: &'s Self, migrated: bool) -> Result<()>;
            }
            fn supports_atomic_kyber_retirement(&self) -> bool {
                self.backend.supports_atomic_kyber_retirement()
            }
            fn supports_kyber_prekeys(&self) -> bool {
                self.backend.supports_kyber_prekeys()
            }
        }
        impl AppSyncStore for $owner {
            forward_methods! {
                fn get_sync_key<'s, 'a>(this: &'s Self, key_id: &'a crate::AppStateKeyId) -> Result<Option<AppStateSyncKey>>;
                fn set_sync_key<'s, 'a>(this: &'s Self, key_id: &'a crate::AppStateKeyId, key: AppStateSyncKey) -> Result<()>;
                fn get_replaced_sync_keys<'s, 'a>(this: &'s Self, key_id: &'a crate::AppStateKeyId) -> Result<Vec<AppStateSyncKey>>;
                fn get_version<'s, 'a>(this: &'s Self, name: &'a str) -> Result<Option<HashState>>;
                fn delete_version<'s, 'a>(this: &'s Self, name: &'a str) -> Result<()>;
                fn set_version<'s, 'a>(this: &'s Self, name: &'a str, state: HashState) -> Result<()>;
                fn put_mutation_macs<'s, 'a, 'b>(this: &'s Self, name: &'a str, version: u64, mutations: &'b [AppStateMutationMAC]) -> Result<()>;
                fn get_mutation_mac<'s, 'a, 'b>(this: &'s Self, name: &'a str, index_mac: &'b wacore::appstate::processor::AppStateIndexMac) -> Result<Option<wacore::appstate::processor::AppStateValueMac>>;
                fn get_mutation_macs<'s, 'a, 'b>(this: &'s Self, name: &'a str, index_macs: &'b [[u8; 32]]) -> Result<std::collections::HashMap<[u8; 32], wacore::appstate::processor::AppStateValueMac>>;
                fn delete_mutation_macs<'s, 'a, 'b>(this: &'s Self, name: &'a str, index_macs: &'b [wacore::appstate::processor::AppStateIndexMac]) -> Result<()>;
                fn commit_patch<'s, 'a, 'b, 'c>(this: &'s Self, name: &'a str, state: HashState, removed_index_macs: &'b [wacore::appstate::processor::AppStateIndexMac], added: &'c [AppStateMutationMAC]) -> Result<()>;
                fn clear_mutation_macs<'s, 'a>(this: &'s Self, name: &'a str) -> Result<()>;
                fn get_latest_sync_key_id<'s>(this: &'s Self) -> Result<Option<crate::AppStateKeyId>>;
                fn commit_patch_with_labels<'s, 'a, 'b, 'c, 'd>(this: &'s Self, name: &'a str, state: HashState, removed_index_macs: &'b [wacore::appstate::processor::AppStateIndexMac], added: &'c [AppStateMutationMAC], label_commit: Option<wacore::types::labels::LabelCommit<'d>>) -> Result<()>;
                fn commit_snapshot_with_labels<'s, 'a, 'b, 'c>(this: &'s Self, name: &'a str, state: HashState, mutation_macs: &'b [AppStateMutationMAC], label_commit: Option<wacore::types::labels::LabelCommit<'c>>) -> Result<()>;
                fn set_version_with_labels<'s, 'a, 'b>(this: &'s Self, name: &'a str, state: HashState, label_commit: Option<wacore::types::labels::LabelCommit<'b>>) -> Result<()>;
                fn read_chat_labels<'s>(this: &'s Self) -> Result<wacore::types::labels::ChatLabelsView>;
                fn read_all_chat_labels<'s>(this: &'s Self) -> Result<wacore::types::labels::ChatLabelsView>;
            }
            fn commit_app_state_with_directory<'s, 'a, 'b, 'c, 'async_trait>(
                &'s self,
                name: &'a str,
                state: HashState,
                commit: wacore::store::traits::AppStateCommit<'b>,
                label_commit: Option<wacore::types::labels::LabelCommit<'c>>,
                directory: Option<Vec<u8>>,
            ) -> BoxFuture<'async_trait, Result<()>>
            where
                's: 'async_trait,
                'a: 'async_trait,
                'b: 'async_trait,
                'c: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    self.before_call("commit_app_state_with_directory").await;
                    if self.should_fail_before("commit_app_state_with_directory") {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure before commit",
                        )));
                    }
                    // Legacy modelling: cursor and labels advance, the
                    // directory payload is discarded. The leased commit
                    // reaches this method through the trait default.
                    let directory = if self
                        .drop_directory
                        .load(std::sync::atomic::Ordering::Relaxed)
                    {
                        None
                    } else {
                        directory
                    };
                    let result = self
                        .backend
                        .commit_app_state_with_directory(name, state, commit, label_commit, directory)
                        .await;
                    self.before_call("after:commit_app_state_with_directory")
                        .await;
                    if self.fail_after_method == Some("commit_app_state_with_directory") {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure after commit",
                        )));
                    }
                    result
                })
            }
            fn read_business_directory<'s, 'async_trait>(
                &'s self,
            ) -> BoxFuture<'async_trait, Result<Option<Vec<u8>>>>
            where
                's: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    self.before_call("read_business_directory").await;
                    if self.should_fail_before("read_business_directory") {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure before commit",
                        )));
                    }
                    if self
                        .fail_before_reads
                        .as_ref()
                        .is_some_and(|failing| failing.load(std::sync::atomic::Ordering::Relaxed))
                    {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure before directory read",
                        )));
                    }
                    if self.drop_directory.load(std::sync::atomic::Ordering::Relaxed) {
                        return Ok(None);
                    }
                    self.backend.read_business_directory().await
                })
            }
            fn replace_business_directory_if_match<'s, 'a, 'b, 'async_trait>(
                &'s self,
                expected: &'a [u8],
                replacement: &'b [u8],
            ) -> BoxFuture<'async_trait, Result<bool>>
            where
                's: 'async_trait,
                'a: 'async_trait,
                'b: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    self.before_call("replace_business_directory_if_match").await;
                    if self.should_fail_before("replace_business_directory_if_match") {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure before commit",
                        )));
                    }
                    if self.drop_directory.load(std::sync::atomic::Ordering::Relaxed) {
                        return Ok(false);
                    }
                    let result = self
                        .backend
                        .replace_business_directory_if_match(expected, replacement)
                        .await;
                    self.before_call("after:replace_business_directory_if_match")
                        .await;
                    if self.fail_after_method == Some("replace_business_directory_if_match") {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure after commit",
                        )));
                    }
                    result
                })
            }
        }
        impl ProtocolStore for $owner {
            #[cfg(feature = "instance-clock")]
            fn clock(&self) -> Option<&Arc<dyn wacore::time::Clock>> {
                self.backend.clock()
            }
            fn supports_device_account_types(&self) -> bool {
                self.backend.supports_device_account_types()
                    && !self.force_no_device_account_types
            }
            fn supports_signal_address_enumeration(&self) -> bool {
                self.backend.supports_signal_address_enumeration()
                    && !self.force_no_signal_enumeration
            }
            fn put_group_metadata<'s, 'a, 'b, 'async_trait>(
                &'s self,
                group_jid: &'a str,
                blob: &'b [u8],
            ) -> BoxFuture<'async_trait, Result<()>>
            where
                's: 'async_trait,
                'a: 'async_trait,
                'b: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    self.before_call("put_group_metadata").await;
                    if self.should_fail_before("put_group_metadata") {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other("synthetic failure before commit")));
                    }
                    if self.noop_group_metadata_put {
                        return Ok(());
                    }
                    let result = self.backend.put_group_metadata(group_jid, blob).await;
                    self.before_call("after:put_group_metadata").await;
                    if self.fail_after_method == Some("put_group_metadata") {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other("synthetic failure after commit")));
                    }
                    result
                })
            }
            forward_methods! {
                fn get_sender_key_devices<'s, 'a>(this: &'s Self, group_jid: &'a str) -> Result<Vec<(String, bool)>>;
                fn set_sender_key_status<'s, 'a, 'b, 'c>(this: &'s Self, group_jid: &'a str, entries: &'b [(&'c str, bool)]) -> Result<()>;
                fn clear_sender_key_devices<'s, 'a>(this: &'s Self, group_jid: &'a str) -> Result<()>;
                fn clear_all_sender_key_devices<'s>(this: &'s Self) -> Result<()>;
                fn get_lid_mapping<'s, 'a>(this: &'s Self, lid: &'a str) -> Result<Option<LidPnMappingEntry>>;
                fn get_pn_mapping<'s, 'a>(this: &'s Self, phone: &'a str) -> Result<Option<LidPnMappingEntry>>;
                fn put_lid_mapping<'s, 'a>(this: &'s Self, entry: &'a LidPnMappingEntry) -> Result<LidPnDelta>;
                fn put_lid_mappings<'s, 'a>(this: &'s Self, entries: &'a [LidPnMappingEntry]) -> Result<LidPnDelta>;
                fn get_all_lid_mappings<'s>(this: &'s Self) -> Result<Vec<LidPnMappingEntry>>;
                fn save_base_key<'s, 'a, 'b, 'c>(this: &'s Self, address: &'a str, message_id: &'b str, base_key: &'c [u8]) -> Result<()>;
                fn has_same_base_key<'s, 'a, 'b, 'c>(this: &'s Self, address: &'a str, message_id: &'b str, current_base_key: &'c [u8]) -> Result<bool>;
                fn delete_base_key<'s, 'a, 'b>(this: &'s Self, address: &'a str, message_id: &'b str) -> Result<()>;
                fn delete_expired_base_keys<'s>(this: &'s Self, cutoff_timestamp: i64) -> Result<u32>;
                fn update_device_list<'s>(this: &'s Self, record: DeviceListRecord) -> Result<DeviceRegistryDelta>;
                fn get_devices<'s, 'a>(this: &'s Self, user: &'a str) -> Result<Option<DeviceListRecord>>;
                fn get_devices_batch<'s, 'a, 'b>(this: &'s Self, users: &'a [&'b str]) -> Result<Vec<DeviceListRecord>>;
                fn get_device_account_type<'s, 'a>(this: &'s Self, user: &'a str) -> Result<Option<waproto::whatsapp::ADVEncryptionType>>;
                fn get_device_account_types<'s, 'a, 'b>(this: &'s Self, users: &'a [&'b str]) -> Result<Vec<Option<waproto::whatsapp::ADVEncryptionType>>>;
                fn update_device_list_with_account_type<'s>(this: &'s Self, record: DeviceListRecord, update: DeviceAccountTypeUpdate) -> Result<DeviceRegistryDelta>;
                fn get_group_metadata<'s, 'a>(this: &'s Self, group_jid: &'a str) -> Result<Option<Vec<u8>>>;
                fn put_group_retirement_intent<'s, 'a, 'b>(this: &'s Self, group_jid: &'a str, token: &'b GroupRetirementToken) -> Result<()>;
                fn group_retirement_intent<'s, 'a>(this: &'s Self, group_jid: &'a str) -> Result<Option<GroupRetirementToken>>;
                fn clear_group_retirement_intent<'s, 'a, 'b>(this: &'s Self, group_jid: &'a str, token: &'b GroupRetirementToken) -> Result<bool>;
                fn get_tc_token<'s, 'a>(this: &'s Self, jid: &'a str) -> Result<Option<TcTokenEntry>>;
                fn get_tc_tokens<'s, 'a>(this: &'s Self, jids: &'a [String]) -> Result<Vec<Option<TcTokenEntry>>>;
                fn put_tc_token<'s, 'a, 'b>(this: &'s Self, jid: &'a str, entry: &'b TcTokenEntry) -> Result<()>;
                fn delete_tc_token<'s, 'a>(this: &'s Self, jid: &'a str) -> Result<()>;
                fn get_all_tc_token_jids<'s>(this: &'s Self) -> Result<Vec<String>>;
                fn delete_expired_tc_tokens<'s>(this: &'s Self, token_cutoff: i64, sender_cutoff: i64) -> Result<u32>;
                fn touch_tc_token_sender_timestamp<'s, 'a>(this: &'s Self, jid: &'a str, sender_timestamp: i64) -> Result<()>;
                fn store_received_tc_token<'s, 'a, 'b>(this: &'s Self, jid: &'a str, token: &'b wacore::types::byte_roles::TcToken, token_timestamp: i64) -> Result<()>;
                fn store_sent_message<'s, 'a, 'b, 'c>(this: &'s Self, chat_jid: &'a str, message_id: &'b str, payload: &'c [u8]) -> Result<()>;
                fn get_sent_message<'s, 'a, 'b>(this: &'s Self, chat_jid: &'a str, message_id: &'b str) -> Result<Option<Vec<u8>>>;
                fn take_sent_message<'s, 'a, 'b>(this: &'s Self, chat_jid: &'a str, message_id: &'b str) -> Result<Option<Vec<u8>>>;
                fn delete_expired_sent_messages<'s>(this: &'s Self, cutoff_timestamp: i64) -> Result<u32>;
                fn store_pending_inbound<'s, 'a, 'b, 'c, 'd>(this: &'s Self, chat: &'a str, sender: &'b str, id: &'c str, message: &'d [u8]) -> Result<()>;
                fn get_pending_inbound<'s, 'a, 'b, 'c>(this: &'s Self, chat: &'a str, sender: &'b str, id: &'c str) -> Result<Option<Vec<u8>>>;
                fn delete_pending_inbound<'s, 'a, 'b, 'c>(this: &'s Self, chat: &'a str, sender: &'b str, id: &'c str) -> Result<()>;
                fn delete_expired_pending_inbound<'s>(this: &'s Self, cutoff_timestamp: i64) -> Result<u32>;
                fn read_pending_inbound_bounded<'s, 'a>(this: &'s Self, key: PendingInboundKey<'a>, max_bytes: usize, lease: PendingInboundLease) -> Result<Option<PendingInboundRecord>>;
                fn replace_pending_inbound_if<'s, 'a>(this: &'s Self, key: PendingInboundKey<'a>, expected: PendingInboundRevision, replacement: PendingInboundPayload, max_bytes: usize) -> Result<PendingInboundMutation>;
                fn delete_pending_inbound_if<'s, 'a>(this: &'s Self, key: PendingInboundKey<'a>, expected: PendingInboundRevision, max_bytes: usize, lease: PendingInboundLease) -> Result<PendingInboundMutation>;
                fn store_pending_inbound_batch<'s, 'a, 'b>(this: &'s Self, rows: &'a [PendingInboundRow<'b>]) -> Result<()>;
                fn delete_pending_inbound_batch<'s, 'a, 'b>(this: &'s Self, keys: &'a [PendingInboundKey<'b>]) -> Result<()>;
            }
            fn delete_group_metadata<'s, 'a, 'async_trait>(
                &'s self,
                group_jid: &'a str,
            ) -> BoxFuture<'async_trait, Result<()>>
            where
                's: 'async_trait,
                'a: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    self.before_call("delete_group_metadata").await;
                    if self.should_fail_before("delete_group_metadata") {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure before commit",
                        )));
                    }
                    let result = if self
                        .noop_group_delete
                        .load(std::sync::atomic::Ordering::Relaxed)
                    {
                        Ok(())
                    } else {
                        self.backend.delete_group_metadata(group_jid).await
                    };
                    self.before_call("after:delete_group_metadata").await;
                    if self.should_fail_after("delete_group_metadata") {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure after commit",
                        )));
                    }
                    result
                })
            }
            fn delete_sender_key_device_rows<'s, 'a, 'b, 'async_trait>(
                &'s self,
                device_jids: &'a [&'b str],
            ) -> BoxFuture<'async_trait, Result<()>>
            where
                's: 'async_trait,
                'a: 'async_trait,
                'b: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    self.before_call("delete_sender_key_device_rows").await;
                    if self.should_fail_before("delete_sender_key_device_rows") {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure before commit",
                        )));
                    }
                    if let Some((needle, failing)) = &self.fail_sender_key_delete_for
                        && failing.load(std::sync::atomic::Ordering::Relaxed)
                        && device_jids.iter().any(|jid| jid.contains(needle.as_str()))
                    {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure before commit",
                        )));
                    }
                    let result = self.backend.delete_sender_key_device_rows(device_jids).await;
                    self.before_call("after:delete_sender_key_device_rows").await;
                    if self.fail_after_method == Some("delete_sender_key_device_rows") {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure after commit",
                        )));
                    }
                    result
                })
            }
            fn delete_devices<'s, 'a, 'async_trait>(
                &'s self,
                user: &'a str,
            ) -> BoxFuture<'async_trait, Result<DeviceRegistryDelta>>
            where
                's: 'async_trait,
                'a: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    self.before_call("delete_devices").await;
                    if self.should_fail_before("delete_devices") {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure before commit",
                        )));
                    }
                    if let Some((needle, failing)) = &self.fail_delete_devices_for
                        && failing.load(std::sync::atomic::Ordering::Relaxed)
                        && user.contains(needle.as_str())
                    {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure before commit",
                        )));
                    }
                    let result = self.backend.delete_devices(user).await;
                    self.before_call("after:delete_devices").await;
                    if self.fail_after_method == Some("delete_devices") {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure after commit",
                        )));
                    }
                    result
                })
            }
            fn update_device_lists<'s, 'async_trait>(
                &'s self,
                records: Vec<DeviceListRecord>,
            ) -> BoxFuture<'async_trait, Result<DeviceRegistryDelta>>
            where
                's: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    let after = self
                        .fail_device_lists_after_limit
                        .as_ref()
                        .map(|limit| limit.load(std::sync::atomic::Ordering::SeqCst))
                        .or(self.fail_device_lists_after);
                    // One marker and fail-before shape for both branches,
                    // once per call rather than per record, so gated
                    // probes park once here exactly as in the direct
                    // branch and the partial prefix still lands. The
                    // after marker below fires on the injected-failure
                    // exit too, since the loop captures its result
                    // instead of returning early.

                    self.before_call("update_device_lists").await;
                    if self.should_fail_before("update_device_lists") {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure before commit",
                        )));
                    }
                    let result = if let Some(after) = after {
                        let mut result = Ok(());
                        let mut changes = Vec::new();
                        for (index, record) in records.into_iter().enumerate() {
                            if index == after {
                                result = Err(wacore::store::error::StoreError::Io(
                                    std::io::Error::other("synthetic partial device-list failure"),
                                ));
                                break;
                            }
                            match self.backend.update_device_list(record).await {
                                Ok(delta) => changes.extend(delta.into_changes()),
                                Err(error) => {
                                    result = Err(error);
                                    break;
                                }
                            }
                        }
                        let delta = DeviceRegistryDelta::from(changes);
                        match result {
                            Ok(_) => Ok(delta),
                            Err(error) => Err(delta.with_failure(error)),
                        }
                    } else {
                        self.backend.update_device_lists(records).await
                    };
                    self.before_call("after:update_device_lists").await;
                    if self.gate_method == "after:update_device_lists" {
                        self.after_gate_exits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    if self.fail_after_method == Some("update_device_lists") {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure after commit",
                        )));
                    }
                    result
                })
            }
            fn update_device_lists_with_account_types<'s, 'async_trait>(
                &'s self,
                records: Vec<DeviceListRecord>,
                updates: Vec<DeviceAccountTypeUpdate>,
            ) -> BoxFuture<'async_trait, Result<DeviceRegistryDelta>>
            where
                's: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    if self.force_no_device_account_types {
                        self.typed_account_type_calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        return Err(wacore::store::error::StoreError::Validation(
                            "typed account-type call on unsupported backend probe".into(),
                        ));
                    }
                    if records.len() != updates.len() {
                        return Err(wacore::store::error::StoreError::Validation(format!(
                            "device list and account type counts differ (records: {}, updates: {})",
                            records.len(), updates.len()
                        )));
                    }
                    self.before_call("update_device_lists").await;
                    self.before_call("update_device_lists_with_account_types").await;
                    if self.should_fail_before("update_device_lists")
                        || self.should_fail_before("update_device_lists_with_account_types")
                    {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure before commit",
                        )));
                    }
                    let after = self.fail_device_lists_after_limit.as_ref()
                        .map(|limit| limit.load(std::sync::atomic::Ordering::SeqCst))
                        .or(self.fail_device_lists_after);
                    let result = if let Some(after) = after {
                        let mut result = Ok(());
                        let mut changes = Vec::new();
                        for (index, (record, update)) in records.into_iter().zip(updates).enumerate() {
                            if index == after {
                                result = Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                                    "synthetic partial device-list failure",
                                )));
                                break;
                            }
                            match self.backend.update_device_list_with_account_type(record, update).await {
                                Ok(delta) => changes.extend(delta.into_changes()),
                                Err(error) => {
                                    result = Err(error);
                                    break;
                                }
                            }
                        }
                        let delta = DeviceRegistryDelta::from(changes);
                        match result {
                            Ok(_) => Ok(delta),
                            Err(error) => Err(delta.with_failure(error)),
                        }
                    } else {
                        self.backend.update_device_lists_with_account_types(records, updates).await
                    };
                    self.before_call("after:update_device_lists").await;
                    self.before_call("after:update_device_lists_with_account_types").await;
                    if matches!(self.gate_method, "after:update_device_lists" | "after:update_device_lists_with_account_types") {
                        self.after_gate_exits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    if matches!(self.fail_after_method, Some("update_device_lists" | "update_device_lists_with_account_types"))
                        && self.fail_after_enabled.as_ref().is_none_or(|enabled| enabled.load(std::sync::atomic::Ordering::Relaxed))
                    {
                        return Err(wacore::store::error::StoreError::Io(std::io::Error::other(
                            "synthetic failure after commit",
                        )));
                    }
                    result
                })
            }
        }
        impl MsgSecretStore for $owner {
            fn supports_wasa_active_root(&self) -> bool {
                self.backend.supports_wasa_active_root()
            }
            forward_methods! {
                fn put_msg_secret<'s, 'a, 'b, 'c, 'd>(this: &'s Self, chat: &'a str, sender: &'b str, msg_id: &'c str, secret: &'d MessageSecret) -> Result<()>;
                fn put_msg_secrets<'s>(this: &'s Self, entries: Vec<MsgSecretEntry>) -> Result<usize>;
                fn get_msg_secret<'s, 'a, 'b, 'c>(this: &'s Self, chat: &'a str, sender: &'b str, msg_id: &'c str) -> Result<Option<crate::MessageSecret>>;
                fn get_stored_msg_secret<'s, 'a, 'b, 'c>(this: &'s Self, chat: &'a str, sender: &'b str, msg_id: &'c str) -> Result<Option<StoredMessageSecret>>;
                fn delete_expired_msg_secrets<'s>(this: &'s Self, cutoff_timestamp: i64) -> Result<u32>;
                fn get_wasa_active_root_with_secret<'s, 'a>(this: &'s Self, bot_jid: &'a str) -> Result<Option<WasaHydratedRoot>>;
                fn apply_wasa_root_update<'s, 'a, 'b>(this: &'s Self, bot_jid: &'a str, update: &'b WasaRootUpdate, now: i64) -> Result<WasaApplyResult>;
            }
        }
    };
}

forward_domains!(ProbeBackend);
