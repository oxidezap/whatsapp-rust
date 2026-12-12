extern crate self as wacore;

pub use time::Timestamp;
pub use wacore_appstate as appstate;
pub use wacore_noise as noise;

// Re-export derive macros
pub use wacore_derive::{EmptyNode, ProtocolNode, WireEnum};

macro_rules! debug_as_display {
    ($($error:ty),+ $(,)?) => {
        $(impl std::fmt::Debug for $error {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                std::fmt::Display::fmt(self, formatter)
            }
        })+
    };
}

pub mod adv;
pub mod appstate_sync;
pub mod bot_message;
pub mod client;
pub mod client_profile;
pub mod companion_reg;
pub mod crypto;
pub mod diagnostics;
pub mod download;
pub mod error;
pub mod identity_verification;
pub mod iq;
pub mod protocol;
pub use wacore_noise::framing;
pub mod handshake;
pub mod history_sync;
pub mod ib;
pub use wacore_libsignal as libsignal;
pub mod comment;
pub mod event;
pub mod media_retry;
pub mod message_edit;
pub mod message_processing;
pub mod messages;
#[cfg(feature = "mobile")]
pub mod mobile;
pub mod msg_secret;
pub mod net;
pub mod pair;
pub mod pair_code;
pub mod poll;
pub mod prekeys;
pub mod proto_helpers;
pub mod reaction;
pub mod reporting_token;
pub mod request;
pub mod runtime;
pub mod scheduled;
pub mod secret_enc_addon;
pub mod send;
mod serde_helpers;
pub mod session;
pub mod session_engine;
pub mod shortcake;
pub mod socket;
pub mod stanza;
pub mod stats;
pub mod sticker_pack;

pub mod store;
pub mod sync_engine;
pub mod sync_marker;
pub mod telemetry;
pub mod time;
pub mod types;
pub mod upload;
pub mod usync;
#[cfg(feature = "voip")]
pub mod voip;
#[cfg(feature = "voip-control")]
pub mod voip_control;
pub mod webp;

pub mod version;
pub mod xml;
mod zip;

#[cfg(feature = "voip")]
wacore_derive::verify_generated_protobuf!(
    "src/voip/mlow/tables.proto",
    "src/voip/mlow/tables.desc",
    "src/voip/mlow/tables.generated.rs",
    "cargo xt tables-desc",
);
