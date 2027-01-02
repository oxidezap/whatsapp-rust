//! Test backend delegation through public traits only.

use super::PendingBackend;
use std::sync::Arc;
use wacore::appstate::hash::HashState;
use wacore::appstate::processor::AppStateMutationMAC;
use wacore::runtime::BoxFuture;
use wacore::store::error::Result;
use wacore::store::traits::*;
use wacore::types::byte_roles::TcToken;
use whatsapp_rust::bytes::Bytes;

macro_rules! forward_methods {
    ($(fn $method:ident<$($lt:lifetime),+>($receiver:ident: &$self_lt:lifetime Self $(, $arg:ident: $ty:ty)*) -> $out:ty;)+) => {
        $(fn $method<$($lt,)+ 'async_trait>(&$self_lt self $(, $arg: $ty)*) -> BoxFuture<'async_trait, $out>
        where $($lt: 'async_trait,)+ Self: 'async_trait {
            Box::pin(async move {
                self.inner.$method($($arg),*).await
            })
        })+
    };
}

impl SignalStore for PendingBackend {
    forward_methods! {
        fn put_identity<'s, 'a>(this: &'s Self, address: &'a str, key: whatsapp_rust::IdentityKeyBytes) -> Result<()>;
        fn put_identities_batch<'s, 'a>(this: &'s Self, identities: &'a [(Arc<str>, whatsapp_rust::IdentityKeyBytes)]) -> Result<()>;
        fn load_identity<'s, 'a>(this: &'s Self, address: &'a str) -> Result<Option<whatsapp_rust::IdentityKeyBytes>>;
        fn delete_identity<'s, 'a>(this: &'s Self, address: &'a str) -> Result<()>;
        fn delete_identities_batch<'s, 'a>(this: &'s Self, addresses: &'a [Arc<str>]) -> Result<()>;
        fn get_session<'s, 'a>(this: &'s Self, address: &'a str) -> Result<Option<Bytes>>;
        fn put_session<'s, 'a, 'b>(this: &'s Self, address: &'a str, session: &'b [u8]) -> Result<()>;
        fn put_sessions_batch<'s, 'a>(this: &'s Self, sessions: &'a [(Arc<str>, Bytes)]) -> Result<()>;
        fn get_sessions_batch<'s, 'a>(this: &'s Self, addresses: &'a [Arc<str>]) -> Result<Vec<(Arc<str>, Bytes)>>;
        fn delete_session<'s, 'a>(this: &'s Self, address: &'a str) -> Result<()>;
        fn delete_sessions_batch<'s, 'a>(this: &'s Self, addresses: &'a [Arc<str>]) -> Result<()>;
        fn has_session<'s, 'a>(this: &'s Self, address: &'a str) -> Result<bool>;
        fn has_signal_state_for_user<'s, 'a>(this: &'s Self, user: &'a str) -> Result<bool>;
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
    }
}
impl AppSyncStore for PendingBackend {
    forward_methods! {
        fn get_sync_key<'s, 'a>(this: &'s Self, key_id: &'a whatsapp_rust::AppStateKeyId) -> Result<Option<AppStateSyncKey>>;
        fn set_sync_key<'s, 'a>(this: &'s Self, key_id: &'a whatsapp_rust::AppStateKeyId, key: AppStateSyncKey) -> Result<()>;
        fn get_replaced_sync_keys<'s, 'a>(this: &'s Self, key_id: &'a whatsapp_rust::AppStateKeyId) -> Result<Vec<AppStateSyncKey>>;
        fn get_version<'s, 'a>(this: &'s Self, name: &'a str) -> Result<Option<HashState>>;
        fn delete_version<'s, 'a>(this: &'s Self, name: &'a str) -> Result<()>;
        fn set_version<'s, 'a>(this: &'s Self, name: &'a str, state: HashState) -> Result<()>;
        fn put_mutation_macs<'s, 'a, 'b>(this: &'s Self, name: &'a str, version: u64, mutations: &'b [AppStateMutationMAC]) -> Result<()>;
        fn get_mutation_mac<'s, 'a, 'b>(this: &'s Self, name: &'a str, index_mac: &'b whatsapp_rust::wacore::appstate::processor::AppStateIndexMac) -> Result<Option<whatsapp_rust::wacore::appstate::processor::AppStateValueMac>>;
        fn get_mutation_macs<'s, 'a, 'b>(this: &'s Self, name: &'a str, index_macs: &'b [[u8; 32]]) -> Result<std::collections::HashMap<[u8; 32], whatsapp_rust::wacore::appstate::processor::AppStateValueMac>>;
        fn delete_mutation_macs<'s, 'a, 'b>(this: &'s Self, name: &'a str, index_macs: &'b [whatsapp_rust::wacore::appstate::processor::AppStateIndexMac]) -> Result<()>;
        fn commit_patch<'s, 'a, 'b, 'c>(this: &'s Self, name: &'a str, state: HashState, removed_index_macs: &'b [whatsapp_rust::wacore::appstate::processor::AppStateIndexMac], added: &'c [AppStateMutationMAC]) -> Result<()>;
        fn clear_mutation_macs<'s, 'a>(this: &'s Self, name: &'a str) -> Result<()>;
        fn get_latest_sync_key_id<'s>(this: &'s Self) -> Result<Option<whatsapp_rust::AppStateKeyId>>;
        fn commit_patch_with_labels<'s, 'a, 'b, 'c, 'd>(this: &'s Self, name: &'a str, state: HashState, removed_index_macs: &'b [whatsapp_rust::wacore::appstate::processor::AppStateIndexMac], added: &'c [AppStateMutationMAC], label_commit: Option<wacore::types::labels::LabelCommit<'d>>) -> Result<()>;
        fn commit_snapshot_with_labels<'s, 'a, 'b, 'c>(this: &'s Self, name: &'a str, state: HashState, mutation_macs: &'b [AppStateMutationMAC], label_commit: Option<wacore::types::labels::LabelCommit<'c>>) -> Result<()>;
        fn set_version_with_labels<'s, 'a, 'b>(this: &'s Self, name: &'a str, state: HashState, label_commit: Option<wacore::types::labels::LabelCommit<'b>>) -> Result<()>;
        fn read_chat_labels<'s>(this: &'s Self) -> Result<wacore::types::labels::ChatLabelsView>;
        fn read_all_chat_labels<'s>(this: &'s Self) -> Result<wacore::types::labels::ChatLabelsView>;
    }
}
impl ProtocolStore for PendingBackend {
    forward_methods! {
        fn get_sender_key_devices<'s, 'a>(this: &'s Self, group_jid: &'a str) -> Result<Vec<(String, bool)>>;
        fn set_sender_key_status<'s, 'a, 'b, 'c>(this: &'s Self, group_jid: &'a str, entries: &'b [(&'c str, bool)]) -> Result<()>;
        fn clear_sender_key_devices<'s, 'a>(this: &'s Self, group_jid: &'a str) -> Result<()>;
        fn delete_sender_key_device_rows<'s, 'a, 'b>(this: &'s Self, device_jids: &'a [&'b str]) -> Result<()>;
        fn clear_all_sender_key_devices<'s>(this: &'s Self) -> Result<()>;
        fn get_lid_mapping<'s, 'a>(this: &'s Self, lid: &'a str) -> Result<Option<LidPnMappingEntry>>;
        fn get_pn_mapping<'s, 'a>(this: &'s Self, phone: &'a str) -> Result<Option<LidPnMappingEntry>>;
        fn put_lid_mapping<'s, 'a>(this: &'s Self, entry: &'a LidPnMappingEntry) -> Result<()>;
        fn put_lid_mappings<'s, 'a>(this: &'s Self, entries: &'a [LidPnMappingEntry]) -> Result<()>;
        fn put_lid_mappings_reporting<'s, 'a>(this: &'s Self, entries: &'a [LidPnMappingEntry], reporting: whatsapp_rust::wacore::store::lid_pn_changes::LidPnChangeReporting) -> Result<Vec<whatsapp_rust::wacore::store::lid_pn_changes::LidPnStoredChange>>;
        fn get_all_lid_mappings<'s>(this: &'s Self) -> Result<Vec<LidPnMappingEntry>>;
        fn save_base_key<'s, 'a, 'b, 'c>(this: &'s Self, address: &'a str, message_id: &'b str, base_key: &'c [u8]) -> Result<()>;
        fn has_same_base_key<'s, 'a, 'b, 'c>(this: &'s Self, address: &'a str, message_id: &'b str, current_base_key: &'c [u8]) -> Result<bool>;
        fn delete_base_key<'s, 'a, 'b>(this: &'s Self, address: &'a str, message_id: &'b str) -> Result<()>;
        fn delete_expired_base_keys<'s>(this: &'s Self, cutoff_timestamp: i64) -> Result<u32>;
        fn update_device_list<'s>(this: &'s Self, record: DeviceListRecord) -> Result<()>;
        fn update_device_lists<'s>(this: &'s Self, records: Vec<DeviceListRecord>) -> Result<()>;
        fn get_devices<'s, 'a>(this: &'s Self, user: &'a str) -> Result<Option<DeviceListRecord>>;
        fn get_devices_batch<'s, 'a, 'b>(this: &'s Self, users: &'a [&'b str]) -> Result<Vec<DeviceListRecord>>;
        fn delete_devices<'s, 'a>(this: &'s Self, user: &'a str) -> Result<()>;
        fn get_group_metadata<'s, 'a>(this: &'s Self, group_jid: &'a str) -> Result<Option<Vec<u8>>>;
        fn put_group_metadata<'s, 'a, 'b>(this: &'s Self, group_jid: &'a str, blob: &'b [u8]) -> Result<()>;
        fn delete_group_metadata<'s, 'a>(this: &'s Self, group_jid: &'a str) -> Result<()>;
        fn get_tc_token<'s, 'a>(this: &'s Self, jid: &'a str) -> Result<Option<TcTokenEntry>>;
        fn get_tc_tokens<'s, 'a>(this: &'s Self, jids: &'a [String]) -> Result<Vec<Option<TcTokenEntry>>>;
        fn put_tc_token<'s, 'a, 'b>(this: &'s Self, jid: &'a str, entry: &'b TcTokenEntry) -> Result<()>;
        fn delete_tc_token<'s, 'a>(this: &'s Self, jid: &'a str) -> Result<()>;
        fn get_all_tc_token_jids<'s>(this: &'s Self) -> Result<Vec<String>>;
        fn delete_expired_tc_tokens<'s>(this: &'s Self, token_cutoff: i64, sender_cutoff: i64) -> Result<u32>;
        fn touch_tc_token_sender_timestamp<'s, 'a>(this: &'s Self, jid: &'a str, sender_timestamp: i64) -> Result<()>;
        fn store_received_tc_token<'s, 'a, 'b>(this: &'s Self, jid: &'a str, token: &'b TcToken, token_timestamp: i64) -> Result<()>;
        fn store_sent_message<'s, 'a, 'b, 'c>(this: &'s Self, chat_jid: &'a str, message_id: &'b str, payload: &'c [u8]) -> Result<()>;
        fn get_sent_message<'s, 'a, 'b>(this: &'s Self, chat_jid: &'a str, message_id: &'b str) -> Result<Option<Vec<u8>>>;
        fn take_sent_message<'s, 'a, 'b>(this: &'s Self, chat_jid: &'a str, message_id: &'b str) -> Result<Option<Vec<u8>>>;
        fn delete_expired_sent_messages<'s>(this: &'s Self, cutoff_timestamp: i64) -> Result<u32>;
        fn store_pending_inbound<'s, 'a, 'b, 'c, 'd>(this: &'s Self, chat: &'a str, sender: &'b str, id: &'c str, message: &'d [u8]) -> Result<()>;
        fn get_pending_inbound<'s, 'a, 'b, 'c>(this: &'s Self, chat: &'a str, sender: &'b str, id: &'c str) -> Result<Option<Vec<u8>>>;
        fn delete_pending_inbound<'s, 'a, 'b, 'c>(this: &'s Self, chat: &'a str, sender: &'b str, id: &'c str) -> Result<()>;
        fn delete_expired_pending_inbound<'s>(this: &'s Self, cutoff_timestamp: i64) -> Result<u32>;
        fn read_pending_inbound_bounded<'s, 'a>(this: &'s Self, key: PendingInboundKey<'a>, max_bytes: usize, lease: PendingInboundLease) -> Result<Option<PendingInboundRecord>>;
        fn read_pending_inbound_group_bounded<'s, 'a>(this: &'s Self, key: PendingInboundKey<'a>, max_bytes: usize, lease: PendingInboundLease) -> Result<Option<(String, PendingInboundRecord)>>;
        fn replace_pending_inbound_if<'s, 'a>(this: &'s Self, key: PendingInboundKey<'a>, expected: PendingInboundRevision, replacement: PendingInboundPayload, max_bytes: usize) -> Result<PendingInboundMutation>;
        fn delete_pending_inbound_if<'s, 'a>(this: &'s Self, key: PendingInboundKey<'a>, expected: PendingInboundRevision, max_bytes: usize, lease: PendingInboundLease) -> Result<PendingInboundMutation>;
        fn store_pending_inbound_batch<'s, 'a, 'b>(this: &'s Self, rows: &'a [PendingInboundRow<'b>]) -> Result<()>;
        fn delete_pending_inbound_batch<'s, 'a, 'b>(this: &'s Self, keys: &'a [PendingInboundKey<'b>]) -> Result<()>;
    }
}
impl MsgSecretStore for PendingBackend {
    fn supports_wasa_active_root(&self) -> bool {
        self.inner.supports_wasa_active_root()
    }
    forward_methods! {
        fn put_msg_secret<'s, 'a, 'b, 'c, 'd>(this: &'s Self, chat: &'a str, sender: &'b str, msg_id: &'c str, secret: &'d whatsapp_rust::MessageSecret) -> Result<()>;
        fn put_msg_secrets<'s>(this: &'s Self, entries: Vec<MsgSecretEntry>) -> Result<usize>;
        fn get_msg_secret<'s, 'a, 'b, 'c>(this: &'s Self, chat: &'a str, sender: &'b str, msg_id: &'c str) -> Result<Option<whatsapp_rust::MessageSecret>>;
        fn get_stored_msg_secret<'s, 'a, 'b, 'c>(this: &'s Self, chat: &'a str, sender: &'b str, msg_id: &'c str) -> Result<Option<StoredMessageSecret>>;
        fn delete_expired_msg_secrets<'s>(this: &'s Self, cutoff_timestamp: i64) -> Result<u32>;
        fn get_wasa_active_root_with_secret<'s, 'a>(this: &'s Self, bot_jid: &'a str) -> Result<Option<WasaHydratedRoot>>;
        fn apply_wasa_root_update<'s, 'a, 'b>(this: &'s Self, bot_jid: &'a str, update: &'b WasaRootUpdate, now: i64) -> Result<WasaApplyResult>;
    }
}
