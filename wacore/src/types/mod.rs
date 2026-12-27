pub mod byte_roles;
pub mod call;
pub mod chat_theme;
pub mod events;
pub mod group_call;
pub mod jid;
pub mod labels;
pub mod lid_pn;
pub mod link_preview;
pub mod message;
pub mod message_ref;
pub mod message_secret;
pub mod presence;
pub mod relay_latency;
pub mod spam_report;
pub mod user;
pub mod wire_enums;

pub use lid_pn::{LearningSource, LidPnEntry};
pub use spam_report::{SpamFlow, SpamReportRequest, SpamReportResult, build_spam_list_node};

impl wire_enums::GroupParticipantType {
    pub fn is_admin(self) -> bool {
        matches!(self, Self::Admin | Self::SuperAdmin)
    }

    pub fn is_super_admin(self) -> bool {
        self == Self::SuperAdmin
    }
}
