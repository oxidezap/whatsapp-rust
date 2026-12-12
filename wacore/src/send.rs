use crate::client::context::{GroupRoutingInfo, SendContextResolver};
use crate::libsignal::protocol::{
    CiphertextMessage, IdentityChange, ProtocolAddress, SenderKeyStore, SerializedCiphertext,
    UsePQRatchet, process_prekey_bundle,
};
use crate::libsignal::store::sender_key_name::SenderKeyName;
use crate::messages::MessageUtils;
use crate::reporting_token::{
    build_reporting_node, generate_reporting_token, generate_reporting_token_from_encoded,
    reporting_context_info,
};
use crate::runtime::{AbortHandle, Runtime};
use crate::types::jid::JidExt;
use crate::types::jid::make_sender_key_name_for_jid;
use crate::types::message::PeerMessageOptions;
use futures::stream::{FuturesUnordered, StreamExt};
use rand::{CryptoRng, Rng};
use std::collections::HashSet;
use std::future::Future;
use wacore_binary::Node;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{CompactString, Jid, JidExt as _};
use waproto::whatsapp as wa;

/// Wire-format constants (MsgCreateDeviceStanza.js).
pub(crate) mod stanza {
    pub const ENC_VERSION: &str = "2";
    pub const MSG_TYPE_TEXT: &str = "text";
    pub const MSG_TYPE_MEDIA: &str = "media";
    pub const MSG_TYPE_REACTION: &str = "reaction";
    pub const MSG_TYPE_POLL: &str = "poll";
    pub const MSG_TYPE_EVENT: &str = "event";
    pub const ENC_TYPE_MSG: &str = "msg";
    pub const ENC_TYPE_PKMSG: &str = "pkmsg";
    pub const ENC_TYPE_SKMSG: &str = "skmsg";
    pub const MSG_TYPE_PAY: &str = "pay";
    /// `<enc session_type>` of a message encrypted in a PQ session. The
    /// marker follows the session scope selected for the send, not the
    /// ciphertext version byte: a classic session stored at the ordinary
    /// address also produces version-4 ciphertexts and must not be marked.
    pub const PQ_SESSION_TYPE: &str = "pq";
}

/// Type-safe `<message type="...">` value for the send-time override.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StanzaType {
    Text,
    Media,
    Reaction,
    Poll,
    Event,
    Pay,
}

impl StanzaType {
    pub fn as_wire(self) -> &'static str {
        match self {
            Self::Text => stanza::MSG_TYPE_TEXT,
            Self::Media => stanza::MSG_TYPE_MEDIA,
            Self::Reaction => stanza::MSG_TYPE_REACTION,
            Self::Poll => stanza::MSG_TYPE_POLL,
            Self::Event => stanza::MSG_TYPE_EVENT,
            Self::Pay => stanza::MSG_TYPE_PAY,
        }
    }
}

mod chat_theme;
mod classify;
mod dm;
mod encrypt;
mod group;
mod peer;
mod resolved_devices;
mod status;

pub use chat_theme::*;
pub use classify::*;
#[cfg(test)]
pub(crate) use dm::partition_dm_devices;
pub use dm::*;
pub use encrypt::*;
pub use group::*;
pub use peer::*;
pub use resolved_devices::{DmSignalAddressing, ResolvedDmDevices, ResolvedGroupDevices};
pub use status::*;

debug_as_display!(
    DeviceEncryptionError,
    SessionSetupError,
    SessionPreflightError,
    PairwiseRetryError,
    PeerStanzaError,
    DmStanzaError,
    GroupStanzaError,
);

#[cfg(test)]
mod tests;
