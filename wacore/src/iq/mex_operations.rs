//! Auto-generated typed mex operations (WhatsApp 2.3000.1054751086). DO NOT EDIT.
//!
//! One module per persisted GraphQL operation: typed `Variables` + `Response`
//! plus `DOC_ID`/`OPERATION_KIND`/`NAME`. Depends only on `serde`.
//!
//! Construct with `Default` and assign fields. New optional fields preserve this
//! construction path. `None` omits a key; it supplies no protocol default.
//! Shapes are inferred from a Web capture, not server-requiredness validation.

#![allow(clippy::all)]

use serde::{Deserialize, Serialize};

// Contracts absent from the pinned capture, kept at their public paths; see the sibling's provenance.
pub use super::mex_operations_unlisted::{
    biz_custom_url_get_user_graphql, create_labyrinth_backup, debug_labyrinth_inbox_snapshot,
    debug_labyrinth_range, eb_message_metadata_query, fetch_about_status,
    fetch_newsletters_admin_capabilities, internal_directory_fetch_members, rotate_labyrinth_epoch,
    team_link_create_invitation, team_link_list_invitations, team_link_remove_invitation,
    upload_labyrinth_messages,
};

#[cfg(all(debug_assertions, not(doc)))]
mod __mex_shared_shapes {
    include!("mex_debug_shapes.rs");
}

/// `WAWebACSServerProviderConfigQuery` (query).
pub mod acs_server_provider_config {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebACSServerProviderConfigQuery";
    pub const DOC_ID: &str = "25133761326299603";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["project_name"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub project_name: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaWaAcsConfig {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cipher_suite: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expire_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_evals: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub public_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub redemption_limit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub token_ttl: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_wa_acs_config: Option<XwaWaAcsConfig>,
    }
}

/// `WAWebACSServerProviderIssuanceMutation` (mutation).
pub mod acs_server_provider_issuance {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebACSServerProviderIssuanceMutation";
    pub const DOC_ID: &str = "26039599689054760";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub config_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub issue_element: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub project_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_proof: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<1, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Evaluation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub data: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Proof {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub c: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub s: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creds {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub evaluation: Option<Vec<Evaluation>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub proof: Option<Vec<Proof>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaWaAcsIssueCredentials {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creds: Option<Creds>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_wa_acs_issue_credentials: Option<XwaWaAcsIssueCredentials>,
    }
}

/// `WAWebAECompanionOffboardMutation` (mutation).
pub mod ae_companion_offboard {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebAECompanionOffboardMutation";
    pub const DOC_ID: &str = "28559481720386041";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["phoneNumber"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_136::Variables<2>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "phoneNumber")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbWhatsappCoexistenceOffboardProduct {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_whatsapp_coexistence_offboard_product:
            Option<XfbWhatsappCoexistenceOffboardProduct>,
    }
}

/// `WAWebAECompanionOnboardMutation` (mutation).
pub mod ae_companion_onboard {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebAECompanionOnboardMutation";
    pub const DOC_ID: &str = "28609245015427378";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["phoneNumber"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_136::Variables<3>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "phoneNumber")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbWhatsappCoexistenceProcessNativeOnboarding {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_whatsapp_coexistence_process_native_onboarding:
            Option<XfbWhatsappCoexistenceProcessNativeOnboarding>,
    }
}

/// `WAWebMexAcceptNewsletterAdminInviteJobMutation` (mutation).
pub mod accept_newsletter_admin_invite {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexAcceptNewsletterAdminInviteJobMutation";
    pub const DOC_ID: &str = "9580828702035549";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["newsletter_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_131::Variables<4>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterAdminInviteAccept {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_admin_invite_accept: Option<Xwa2NewsletterAdminInviteAccept>,
    }
}

/// `WAWebAccountLinkingAPIGetCertsQuery` (query).
pub mod account_linking_api_get_certs {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebAccountLinkingAPIGetCertsQuery";
    pub const DOC_ID: &str = "28704962082445420";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<5>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PasswordEncryption {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cert_chain_pem: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub key_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ttl_seconds: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PayloadEncryption {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cert_chain_pem: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub key_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ttl_seconds: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaffleGetCerts {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub password_encryption: Option<PasswordEncryption>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub payload_encryption: Option<PayloadEncryption>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_get_certs: Option<WaffleGetCerts>,
    }
}

/// `WAWebAddLabyrinthPeerDeviceJobMutation` (mutation).
pub mod add_labyrinth_peer_device {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebAddLabyrinthPeerDeviceJobMutation";
    pub const DOC_ID: &str = "28391075017241740";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<6>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaLabyrinthAddPeerDevice {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub backup_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub device_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_labyrinth_add_peer_device: Option<WaLabyrinthAddPeerDevice>,
    }
}

/// `WAWebAiAgentAutoReplyControlMutation` (mutation).
pub mod ai_agent_auto_reply_control {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebAiAgentAutoReplyControlMutation";
    pub const DOC_ID: &str = "27338647792432014";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["consumer_lid", "phone_number", "thread_status"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub consumer_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thread_status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbWhatsappSmbMaibaStatusUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_timestamp_ms: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_whatsapp_smb_maiba_status_update: Option<XfbWhatsappSmbMaibaStatusUpdate>,
    }
}

/// `WAWebAuthAgentFeaturePolicyQuery` (query).
pub mod auth_agent_feature_policy {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebAuthAgentFeaturePolicyQuery";
    pub const DOC_ID: &str = "26467789126176720";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<8>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WhatsappAuthorizedAgentFeaturePolicy {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub disabled_features: Option<bool>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub whatsapp_authorized_agent_feature_policy: Option<WhatsappAuthorizedAgentFeaturePolicy>,
    }
}

/// `WAWebBPAccessTokenAndSessionCookiesMutation` (mutation).
pub mod bp_access_token_and_session_cookies {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebBPAccessTokenAndSessionCookiesMutation";
    pub const DOC_ID: &str = "26756198580685447";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["application_id", "code"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub application_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub code: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaBpAccessTokenAndSessionCookies {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub access_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub access_token_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub bp_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub email_attr: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub session_cookies: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_bp_access_token_and_session_cookies: Option<XwaBpAccessTokenAndSessionCookies>,
    }
}

/// `WAWebBizCreateOrderJobMutation` (mutation).
pub mod biz_create_order {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebBizCreateOrderJobMutation";
    pub const DOC_ID: &str = "26486627094287046";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Order {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub products: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub order: Option<Order>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<10, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Price {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub currency: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subtotal_amount: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_amount: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Order2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub order_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<Price>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub token: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaCheckoutPlaceOrder {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub order: Option<Order2>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_checkout_place_order: Option<XwaCheckoutPlaceOrder>,
    }
}

/// `WAWebBizGetCategoriesQuery` (query).
pub mod biz_get_categories {
    #[cfg(any(not(debug_assertions), doc))]
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebBizGetCategoriesQuery";
    pub const DOC_ID: &str = "26266473919627648";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["query_params"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type QueryParams = super::__mex_shared_shapes::shape_87::QueryParams<11>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct QueryParams {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locale: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub operation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub version: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_137::Variables<11, QueryParams>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_params: Option<QueryParams>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Categories = super::__mex_shared_shapes::shape_5::Categories<11>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Categories {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type NotABiz = super::__mex_shared_shapes::shape_64::NotABiz<11>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct NotABiz {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WhatsappCatkitTypeaheadProxy =
        super::__mex_shared_shapes::shape_150::WhatsappCatkitTypeaheadProxy<
            11,
            Categories,
            NotABiz,
        >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WhatsappCatkitTypeaheadProxy {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub categories: Option<Vec<Categories>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub not_a_biz: Option<NotABiz>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response =
        super::__mex_shared_shapes::shape_91::Response<11, WhatsappCatkitTypeaheadProxy>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub whatsapp_catkit_typeahead_proxy: Option<WhatsappCatkitTypeaheadProxy>,
    }
}

/// `WAWebBizGetCategoriesV2Query` (query).
pub mod biz_get_categories_v2 {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebBizGetCategoriesV2Query";
    pub const DOC_ID: &str = "26869203922665622";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["query_params"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type QueryParams = super::__mex_shared_shapes::shape_87::QueryParams<12>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct QueryParams {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locale: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub operation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub version: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_137::Variables<12, QueryParams>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_params: Option<QueryParams>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Categories = super::__mex_shared_shapes::shape_5::Categories<12>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Categories {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Categories2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub categories: Option<Vec<Categories>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Categories3 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub categories: Option<Vec<Categories2>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type NotABiz = super::__mex_shared_shapes::shape_64::NotABiz<12>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct NotABiz {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WhatsappCatkitTypeaheadProxy =
        super::__mex_shared_shapes::shape_150::WhatsappCatkitTypeaheadProxy<
            12,
            Categories3,
            NotABiz,
        >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WhatsappCatkitTypeaheadProxy {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub categories: Option<Vec<Categories3>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub not_a_biz: Option<NotABiz>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response =
        super::__mex_shared_shapes::shape_91::Response<12, WhatsappCatkitTypeaheadProxy>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub whatsapp_catkit_typeahead_proxy: Option<WhatsappCatkitTypeaheadProxy>,
    }
}

/// `WAWebBizGetCustomUrlUserGraphqlQuery` (query).
pub mod biz_get_custom_url_user_graphql {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebBizGetCustomUrlUserGraphqlQuery";
    pub const DOC_ID: &str = "WAWebBizGetCustomUrlUserGraphqlQuery";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["data"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CustomUrl {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub path: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Data {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub custom_url: Option<CustomUrl>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_121::Variables<13, Data>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub data: Option<Data>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct User {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaCustomUrlGetUser {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub user: Option<User>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_custom_url_get_user: Option<XwaCustomUrlGetUser>,
    }
}

/// `WAWebBizGetMerchantComplianceQuery` (query).
pub mod biz_get_merchant_compliance {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebBizGetMerchantComplianceQuery";
    pub const DOC_ID: &str = "25960403573553316";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["request"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_138::Variables<14>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CustomerCareDetails = super::__mex_shared_shapes::shape_24::CustomerCareDetails<14>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CustomerCareDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub email: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub landline_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub mobile_number: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type GrievanceOfficerDetails =
        super::__mex_shared_shapes::shape_34::GrievanceOfficerDetails<14>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct GrievanceOfficerDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub email: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub landline_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub mobile_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type MerchantInfo = super::__mex_shared_shapes::shape_59::MerchantInfo<
        14,
        CustomerCareDetails,
        GrievanceOfficerDetails,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct MerchantInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub customer_care_details: Option<CustomerCareDetails>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entity_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entity_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entity_type_custom: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub grievance_officer_details: Option<GrievanceOfficerDetails>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_registered: Option<bool>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbWhatsappBizMerchantComplianceInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub merchant_info: Option<MerchantInfo>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_whatsapp_biz_merchant_compliance_info: Option<XfbWhatsappBizMerchantComplianceInfo>,
    }
}

/// `WAWebBizGetPriceTiersQuery` (query).
pub mod biz_get_price_tiers {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebBizGetPriceTiersQuery";
    pub const DOC_ID: &str = "25362864436721857";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["request"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locale: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_139::Variables<15, Request>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<Request>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PriceTiers {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub symbol: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaWhatsappGetPricingTiers {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price_tiers: Option<Vec<PriceTiers>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_whatsapp_get_pricing_tiers: Option<XwaWhatsappGetPricingTiers>,
    }
}

/// `WAWebBizGetProfileShimlinksQuery` (query).
pub mod biz_get_profile_shimlinks {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebBizGetProfileShimlinksQuery";
    pub const DOC_ID: &str = "24491258413796282";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["bizJid"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "bizJid")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub biz_jid: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaWhatsappSmbGetProfileLinkshims {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub shimmed_website_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub website: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_whatsapp_smb_get_profile_linkshims: Option<Vec<XwaWhatsappSmbGetProfileLinkshims>>,
    }
}

/// `WAWebBizGraphQLRefreshCartJobQuery` (query).
pub mod biz_graph_ql_refresh_cart {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebBizGraphQLRefreshCartJobQuery";
    pub const DOC_ID: &str = "WAWebBizGraphQLRefreshCartJobQuery";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["request"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_138::Variables<17>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PriceDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub currency: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subtotal_amount: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_amount: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ImporterAddress = super::__mex_shared_shapes::shape_40::ImporterAddress<17>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ImporterAddress {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub city: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub postal_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub region: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub street1: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub street2: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ComplianceInfo =
        super::__mex_shared_shapes::shape_14::ComplianceInfo<17, ImporterAddress>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ComplianceInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_code_origin: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub importer_address: Option<ImporterAddress>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub importer_name: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type OriginalDimensions = super::__mex_shared_shapes::shape_68::OriginalDimensions<17>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OriginalDimensions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub width: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Images {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_dimensions: Option<OriginalDimensions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_image_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Videos = super::__mex_shared_shapes::shape_142::Videos<17>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Videos {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_video_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thumbnail_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Media = super::__mex_shared_shapes::shape_56::Media<17, Images, Videos>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Media {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub images: Option<Vec<Images>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub videos: Option<Vec<Videos>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type SalePrice = super::__mex_shared_shapes::shape_102::SalePrice<17>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SalePrice {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_date: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_date: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub can_appeal: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub commerce_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reject_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Options = super::__mex_shared_shapes::shape_65::Options<17>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Options {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Listing = super::__mex_shared_shapes::shape_52::Listing<17, Options>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Listing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_available: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub options: Option<Vec<Options>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Availability = super::__mex_shared_shapes::shape_3::Availability<17, Listing>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Availability {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub listing: Option<Vec<Listing>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ListingDetails = super::__mex_shared_shapes::shape_53::ListingDetails<17>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ListingDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lowest_price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub multi_price: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ThumbnailMedia =
        super::__mex_shared_shapes::shape_113::ThumbnailMedia<17, OriginalDimensions>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThumbnailMedia {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_dimensions: Option<OriginalDimensions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_image_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_image_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Options2 = super::__mex_shared_shapes::shape_66::Options2<17, ThumbnailMedia>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Options2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thumbnail_media: Option<ThumbnailMedia>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Types = super::__mex_shared_shapes::shape_117::Types<17, Options2>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Types {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub options: Option<Vec<Options2>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type VariantProperties = super::__mex_shared_shapes::shape_141::VariantProperties<17>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantProperties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type VariantInfo = super::__mex_shared_shapes::shape_140::VariantInfo<
        17,
        Availability,
        ListingDetails,
        Types,
        VariantProperties,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub availability: Option<Availability>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub listing_details: Option<ListingDetails>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub types: Option<Vec<Types>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_properties: Option<Vec<VariantProperties>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Products {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub availability: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub belongs_to: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub compliance_category: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub compliance_info: Option<ComplianceInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub currency: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub image_fetch_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_hidden: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_available: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub media: Option<Media>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_availability: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub retailer_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sale_price: Option<SalePrice>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_info: Option<StatusInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_info: Option<VariantInfo>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Cart {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price_details: Option<PriceDetails>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub products: Option<Vec<Products>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaCheckoutRefreshCart {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cart: Option<Cart>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_checkout_refresh_cart: Option<XwaCheckoutRefreshCart>,
    }
}

/// `WAWebBizProfileAddressAutocompleteQuery` (query).
pub mod biz_profile_address_autocomplete {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebBizProfileAddressAutocompleteQuery";
    pub const DOC_ID: &str = "34963438739971331";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub center: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub use_case_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<18, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Address {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub city: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub postalcode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub stateprovince: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub streetaddress: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Location = super::__mex_shared_shapes::shape_55::Location<18>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Location {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub latitude: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub longitude: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Items = super::__mex_shared_shapes::shape_48::Items<18, Address, Location>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Items {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub address: Option<Address>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub location: Option<Location>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub title: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WhatsappMapsTypeahead =
        super::__mex_shared_shapes::shape_151::WhatsappMapsTypeahead<18, Items>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WhatsappMapsTypeahead {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub items: Option<Vec<Items>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_92::Response<18, WhatsappMapsTypeahead>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub whatsapp_maps_typeahead: Option<WhatsappMapsTypeahead>,
    }
}

/// `WAWebBizQueryOrderJobQuery` (query).
pub mod biz_query_order {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebBizQueryOrderJobQuery";
    pub const DOC_ID: &str = "26593811266898374";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["request"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ImageDimensions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub width: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Token {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sensitive_string_value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Order {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_connection_encrypted_info: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub image_dimensions: Option<ImageDimensions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub token: Option<Token>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub order: Option<Order>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_139::Variables<19, Request>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<Request>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PriceDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub currency: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subtotal_amount: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_amount: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Images {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_image_url: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Media {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub images: Option<Vec<Images>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type VariantProperties = super::__mex_shared_shapes::shape_141::VariantProperties<19>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantProperties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_properties: Option<Vec<VariantProperties>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Products {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub currency: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub media: Option<Media>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub quantity: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_info: Option<VariantInfo>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Order2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time_stamp: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price_details: Option<PriceDetails>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub products: Option<Vec<Products>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaCheckoutGetOrderInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub order: Option<Order2>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_checkout_get_order_info: Option<XwaCheckoutGetOrderInfo>,
    }
}

/// `WAWebBizSetMerchantComplianceMutation` (mutation).
pub mod biz_set_merchant_compliance {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebBizSetMerchantComplianceMutation";
    pub const DOC_ID: &str = "25188352884120072";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<20>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CustomerCareDetails = super::__mex_shared_shapes::shape_24::CustomerCareDetails<20>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CustomerCareDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub email: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub landline_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub mobile_number: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type GrievanceOfficerDetails =
        super::__mex_shared_shapes::shape_34::GrievanceOfficerDetails<20>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct GrievanceOfficerDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub email: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub landline_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub mobile_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type MerchantInfo = super::__mex_shared_shapes::shape_59::MerchantInfo<
        20,
        CustomerCareDetails,
        GrievanceOfficerDetails,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct MerchantInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub customer_care_details: Option<CustomerCareDetails>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entity_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entity_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entity_type_custom: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub grievance_officer_details: Option<GrievanceOfficerDetails>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_registered: Option<bool>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbWhatsappBizMerchantSetComplianceInfo {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub merchant_info: Option<MerchantInfo>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_whatsapp_biz_merchant_set_compliance_info:
            Option<XfbWhatsappBizMerchantSetComplianceInfo>,
    }
}

/// `WAWebBrResolvePaymentAccountLinkQuery` (query).
pub mod br_resolve_payment_account_link {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebBrResolvePaymentAccountLinkQuery";
    pub const DOC_ID: &str = "28887515270916004";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["request"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Code = super::__mex_shared_shapes::shape_13::Code<21>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Code {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sensitive_string_value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub code: Option<Code>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_139::Variables<21, Request>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<Request>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PaymentAccount {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub account_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub holder_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub identifier_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub identifier_value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaResolvePaymentAccountLink {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub business_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub payment_account: Option<PaymentAccount>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub verified_name: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_resolve_payment_account_link: Option<XwaResolvePaymentAccountLink>,
    }
}

/// `WAWebMexCachedTokenJobMutation` (mutation).
pub mod cached_token {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexCachedTokenJobMutation";
    pub const DOC_ID: &str = "27013462064904056";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub client_pub_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<22, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EncryptedAccessTokens {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub algorithm: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub data: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub nonce: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub tag: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2EntTradeCanonicalNonceForAccessTokens {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub encrypted_access_tokens: Option<EncryptedAccessTokens>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_ent_trade_canonical_nonce_for_access_tokens:
            Option<Xwa2EntTradeCanonicalNonceForAccessTokens>,
    }
}

/// `WAWebCanonicalUserValidQuery` (query).
pub mod canonical_user_valid {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebCanonicalUserValidQuery";
    pub const DOC_ID: &str = "25995999653397511";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<23>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaCanonicalUserValid {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_canonical_user_valid: Option<XwaCanonicalUserValid>,
    }
}

/// `WAWebMexChangeNewsletterOwnerJobMutation` (mutation).
pub mod change_newsletter_owner {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexChangeNewsletterOwnerJobMutation";
    pub const DOC_ID: &str = "9546742745432473";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["newsletter_id", "user_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_133::Variables<24>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub user_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterChangeOwner {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_change_owner: Option<Xwa2NewsletterChangeOwner>,
    }
}

/// `WAWebCoexCanonicalStateQuery` (query).
pub mod coex_canonical_state {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebCoexCanonicalStateQuery";
    pub const DOC_ID: &str = "38737092685936550";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["request"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_139::Variables<25, Request>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<Request>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CoexConnectionDescriptor {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub provider_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct States {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub coex_connection_descriptor: Option<CoexConnectionDescriptor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub onboarding_status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ProductStates {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub states: Option<Vec<States>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbWhatsappCoexistenceBspInfoQuery {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_states: Option<ProductStates>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_whatsapp_coexistence_bsp_info_query: Option<XfbWhatsappCoexistenceBspInfoQuery>,
    }
}

/// `WAWebConsumerFetchQuickPromotionsQuery` (query).
pub mod consumer_fetch_quick_promotions {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebConsumerFetchQuickPromotionsQuery";
    pub const DOC_ID: &str = "35462584533386409";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["nux_ids", "trigger_context"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WaSmbTriggerContext = super::__mex_shared_shapes::shape_148::WaSmbTriggerContext<26>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaSmbTriggerContext {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub app_version: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_from_wa_smb: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locale: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type TriggerContext =
        super::__mex_shared_shapes::shape_116::TriggerContext<26, WaSmbTriggerContext>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct TriggerContext {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_smb_trigger_context: Option<WaSmbTriggerContext>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_134::Variables<26, TriggerContext>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub nux_ids: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub trigger_context: Option<TriggerContext>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WaBannerBackgroundColor =
        super::__mex_shared_shapes::shape_144::WaBannerBackgroundColor<26>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaBannerBackgroundColor {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub dark_mode_background_color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub dark_mode_highlight_color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub light_mode_background_color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub light_mode_highlight_color: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ContentAttributes =
        super::__mex_shared_shapes::shape_16::ContentAttributes<26, WaBannerBackgroundColor>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ContentAttributes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_banner_background_color: Option<WaBannerBackgroundColor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_eligible_duration_after_impression_in_seconds: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_primary_cta_alternative_url: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Filters {}

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Clauses = super::__mex_shared_shapes::shape_6::Clauses<26, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Clauses2 = super::__mex_shared_shapes::shape_7::Clauses2<26, Clauses, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<Clauses>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Clauses3 = super::__mex_shared_shapes::shape_8::Clauses3<26, Clauses2, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses3 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<Clauses2>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Clauses4 = super::__mex_shared_shapes::shape_9::Clauses4<26, Clauses3, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses4 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<Clauses3>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Clauses5 = super::__mex_shared_shapes::shape_10::Clauses5<26, Clauses4, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses5 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<Clauses4>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Clauses6 = super::__mex_shared_shapes::shape_11::Clauses6<26, Clauses5, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses6 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<Clauses5>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Clauses7 = super::__mex_shared_shapes::shape_12::Clauses7<26, Clauses6, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses7 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<Clauses6>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ContextualFiltersForWaDoNotUse =
        super::__mex_shared_shapes::shape_17::ContextualFiltersForWaDoNotUse<26, Clauses7, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ContextualFiltersForWaDoNotUse {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<Clauses7>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Content = super::__mex_shared_shapes::shape_15::Content<26>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Content {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct DismissAction {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Title = super::__mex_shared_shapes::shape_115::Title<26>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Title {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrimaryAction {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub title: Option<Title>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WaDarkModeMediaDetails =
        super::__mex_shared_shapes::shape_145::WaDarkModeMediaDetails<26>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaDarkModeMediaDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jpeg_thumbnail: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WaLightModeMediaDetails =
        super::__mex_shared_shapes::shape_146::WaLightModeMediaDetails<26>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaLightModeMediaDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jpeg_thumbnail: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creatives {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub accessibility_text_for_image: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub content: Option<Content>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub dismiss_action: Option<DismissAction>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_dismissible: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub primary_action: Option<PrimaryAction>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub title: Option<Title>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_dark_mode_media_details: Option<WaDarkModeMediaDetails>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_light_mode_media_details: Option<WaLightModeMediaDetails>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WaQpContentAttributesDoNotUse =
        super::__mex_shared_shapes::shape_147::WaQpContentAttributesDoNotUse<26>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaQpContentAttributesDoNotUse {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ab_prop_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub client_side_dry_run: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub content_attributes: Option<ContentAttributes>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub contextual_filters_for_wa_do_not_use: Option<ContextualFiltersForWaDoNotUse>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creatives: Option<Vec<Creatives>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub encrypted_logging_data: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_server_force_pass: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_impressions: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub promotion_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub surface_delay_in_seconds: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_qp_content_attributes_do_not_use: Option<Vec<WaQpContentAttributesDoNotUse>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type TimeRange = super::__mex_shared_shapes::shape_114::TimeRange<26>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct TimeRange {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Edges = super::__mex_shared_shapes::shape_27::Edges<26, Node, TimeRange>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub client_ttl_seconds: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_holdout: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub log_eligibility_waterfall: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub priority: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub time_range: Option<TimeRange>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type EligiblePromotions =
        super::__mex_shared_shapes::shape_32::EligiblePromotions<26, Edges>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EligiblePromotions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct QuickPromotionMultiverseBatchFetchRoot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub eligible_promotions: Option<EligiblePromotions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub surface_nux_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub quick_promotion_multiverse_batch_fetch_root:
            Option<Vec<QuickPromotionMultiverseBatchFetchRoot>>,
    }
}

/// `WAWebConsumerQuickPromotionActionGraphQLMutation` (mutation).
pub mod consumer_quick_promotion_action_graph_ql {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebConsumerQuickPromotionActionGraphQLMutation";
    pub const DOC_ID: &str = "25690382143972563";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<27>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaConsumerQuickPromotionLogEvent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub client_mutation_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_consumer_quick_promotion_log_event: Option<WaConsumerQuickPromotionLogEvent>,
    }
}

/// `WAWebContactManagerCustomerProfileQuery` (query).
pub mod contact_manager_customer_profile {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebContactManagerCustomerProfileQuery";
    pub const DOC_ID: &str = "29469025239347803";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["lid"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_129::Variables<28>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LastUpdates {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub field_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ts: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbWaCustomerProfile {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub acquisition_date: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub acquisition_source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub address: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ai_summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub confirmed_appointment_date: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub dob: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub email: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub etag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_order: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_order_date: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updates: Option<Vec<LastUpdates>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lead_stage: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub order_preferences: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_wa_customer_profile: Option<XfbWaCustomerProfile>,
    }
}

/// `WAWebContactManagerCustomerProfileDeleteMutation` (mutation).
pub mod contact_manager_customer_profile_delete {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebContactManagerCustomerProfileDeleteMutation";
    pub const DOC_ID: &str = "27993814970320462";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["lid"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_129::Variables<29>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbWaDeleteCustomerProfile {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub deleted_lid: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_wa_delete_customer_profile: Option<XfbWaDeleteCustomerProfile>,
    }
}

/// `WAWebContactManagerCustomerProfileUpsertMutation` (mutation).
pub mod contact_manager_customer_profile_upsert {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebContactManagerCustomerProfileUpsertMutation";
    pub const DOC_ID: &str = "29102382062699337";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Vec<String>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Conflicts {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid_jid: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Profiles {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid_jid: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbWaUpsertCustomerProfiles {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub conflicts: Option<Vec<Conflicts>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub profiles: Option<Vec<Profiles>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub unresolved_lids: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_wa_upsert_customer_profiles: Option<XfbWaUpsertCustomerProfiles>,
    }
}

/// `WAWebContactManagerCustomerProfilesQuery` (query).
pub mod contact_manager_customer_profiles {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebContactManagerCustomerProfilesQuery";
    pub const DOC_ID: &str = "29693690733569730";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["includeCustomFields", "input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Filters {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub field_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filter_text: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub candidate_lids: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cursor: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub page_size: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sort_column: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sort_descending: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "includeCustomFields")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub include_custom_fields: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CustomFieldDefinition {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub currency: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub currency_decimal_places: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enum_option_keys: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enum_values: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub field_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CustomFieldValues {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub custom_field_definition: Option<CustomFieldDefinition>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub date_value: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enum_option_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub money_amount: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub numeric_value: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text_value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LastUpdates {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ts: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Profiles {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub acquisition_source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub address: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub custom_field_values: Option<Vec<CustomFieldValues>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub dob: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub email: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_order: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_order_date: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updates: Option<Vec<LastUpdates>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lead_stage: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbWaCustomerProfiles {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cursor: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub profiles: Option<Vec<Profiles>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_wa_customer_profiles: Option<XfbWaCustomerProfiles>,
    }
}

/// `WAWebMexCreateEnforcementAppealJobMutation` (mutation).
pub mod create_enforcement_appeal {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexCreateEnforcementAppealJobMutation";
    pub const DOC_ID: &str = "9848815108513025";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub additional_appeal_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entity_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locale: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<32, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2CreateEnforcementAppeal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_state: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_create_enforcement_appeal: Option<Xwa2CreateEnforcementAppeal>,
    }
}

/// `WAWebMexCreateInviteCodeJobMutation` (mutation).
pub mod create_invite_code {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexCreateInviteCodeJobMutation";
    pub const DOC_ID: &str = "28250338504572715";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entry_point: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub receiver: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_send_sms: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<33, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GrowthCreateInviteCode {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_growth_create_invite_code: Option<Xwa2GrowthCreateInviteCode>,
    }
}

/// `WAWebCreateMarketingCampaignActionMutation` (mutation).
pub mod create_marketing_campaign_action {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebCreateMarketingCampaignActionMutation";
    pub const DOC_ID: &str = "26304826652483067";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<34>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WhatsappMarketingMessagesCreate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ad_campaign_group_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ad_campaign_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ad_creative_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ad_group_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ad_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub campaign_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lifetime_budget: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub whatsapp_marketing_messages_create: Option<WhatsappMarketingMessagesCreate>,
    }
}

/// `WAWebMexCreateNewsletterJobMutation` (mutation).
pub mod create_newsletter {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexCreateNewsletterJobMutation";
    pub const DOC_ID: &str = "25149874324715067";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<35, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type State = super::__mex_shared_shapes::shape_105::State<35>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct State {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Description = super::__mex_shared_shapes::shape_26::Description<35>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Name = super::__mex_shared_shapes::shape_60::Name<35>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Name {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Picture = super::__mex_shared_shapes::shape_77::Picture<35>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Preview = super::__mex_shared_shapes::shape_80::Preview<35>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Preview {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThreadMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invite: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<Name>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<Picture>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub preview: Option<Preview>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subscribers_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub verification: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Settings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ViewerMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub settings: Option<Vec<Settings>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterCreate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<State>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thread_metadata: Option<ThreadMetadata>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub viewer_metadata: Option<ViewerMetadata>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_create: Option<Xwa2NewsletterCreate>,
    }
}

/// `WAWebMexCreateNewsletterAdminInviteJobMutation` (mutation).
pub mod create_newsletter_admin_invite {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexCreateNewsletterAdminInviteJobMutation";
    pub const DOC_ID: &str = "9387141988078609";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["newsletter_id", "user_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_133::Variables<36>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub user_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterAdminInviteCreate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invite_expiration_time: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_admin_invite_create: Option<Xwa2NewsletterAdminInviteCreate>,
    }
}

/// `WAWebMexCreateReportAppealJobMutation` (mutation).
pub mod create_report_appeal {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexCreateReportAppealJobMutation";
    pub const DOC_ID: &str = "27103316329328467";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["reason", "report_id"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub report_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Appeal = super::__mex_shared_shapes::shape_1::Appeal<37>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Appeal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub report_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type AppealReasonOptions = super::__mex_shared_shapes::shape_2::AppealReasonOptions<37>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AppealReasonOptions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reason: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type QuestionData = super::__mex_shared_shapes::shape_88::QuestionData<37>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct QuestionData {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_msg_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ReportedContentData =
        super::__mex_shared_shapes::shape_90::ReportedContentData<37, QuestionData>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ReportedContentData {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub notify_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub question_data: Option<QuestionData>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_msg_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_response_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2CreateChannelReportAppealV2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal: Option<Appeal>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_reason_options: Option<Vec<AppealReasonOptions>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub channel_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub channel_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_update_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub report_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reported_content_data: Option<ReportedContentData>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_create_channel_report_appeal_v2: Option<Xwa2CreateChannelReportAppealV2>,
    }
}

/// `WAWebCreateWhatsAppAdsIdentityMutation` (mutation).
pub mod create_whats_app_ads_identity {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebCreateWhatsAppAdsIdentityMutation";
    pub const DOC_ID: &str = "28563449513306594";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["code", "lid", "phone_number"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Code = super::__mex_shared_shapes::shape_13::Code<38>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Code {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sensitive_string_value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PhoneNumber {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sensitive_string_value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub code: Option<Code>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<PhoneNumber>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CreateOrUpdateWhatsappAdsIdentity {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub create_or_update_whatsapp_ads_identity: Option<CreateOrUpdateWhatsappAdsIdentity>,
    }
}

/// `WAWebCustomLabel3pdEventQuery` (query).
pub mod custom_label3pd_event {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebCustomLabel3pdEventQuery";
    pub const DOC_ID: &str = "24247439618185103";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["custom_labels", "expt_group"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub custom_labels: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expt_group: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaGet3pdEvent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ctwa_3pd_conversion_metadata: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ctwa_3pd_conversion_subtype: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ctwa_3pd_conversion_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub custom_label: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_get_3pd_event: Option<Vec<XwaGet3pdEvent>>,
    }
}

/// `WAWebCustomerManagerAccessStateQuery` (query).
pub mod customer_manager_access_state {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebCustomerManagerAccessStateQuery";
    pub const DOC_ID: &str = "28677428258581927";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<40>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbWaContactManagerAccessState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub trial_end_time: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_wa_contact_manager_access_state: Option<XfbWaContactManagerAccessState>,
    }
}

/// `WAWebCustomerManagerCustomerProfileCustomFieldCreateMutation` (mutation).
pub mod customer_manager_customer_profile_custom_field_create {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebCustomerManagerCustomerProfileCustomFieldCreateMutation";
    pub const DOC_ID: &str = "29247696401505705";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<41>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaCustomerProfileCustomField {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub currency: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub currency_decimal_places: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enum_option_keys: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enum_values: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub field_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbWaCreateCustomerProfileCustomField {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_customer_profile_custom_field: Option<WaCustomerProfileCustomField>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_wa_create_customer_profile_custom_field:
            Option<XfbWaCreateCustomerProfileCustomField>,
    }
}

/// `WAWebCustomerManagerStartTrialMutation` (mutation).
pub mod customer_manager_start_trial {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebCustomerManagerStartTrialMutation";
    pub const DOC_ID: &str = "28905083339086977";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Input = super::__mex_shared_shapes::shape_41::Input<42>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {}

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<42, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AccessState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub trial_end_time: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbWaStartContactManagerTrial {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub access_state: Option<AccessState>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_wa_start_contact_manager_trial: Option<XfbWaStartContactManagerTrial>,
    }
}

/// `WAWebMexDeleteNewsletterJobMutation` (mutation).
pub mod delete_newsletter {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexDeleteNewsletterJobMutation";
    pub const DOC_ID: &str = "30062808666639665";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["newsletter_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_131::Variables<43>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type State = super::__mex_shared_shapes::shape_105::State<43>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct State {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterDeleteV2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<State>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_delete_v2: Option<Xwa2NewsletterDeleteV2>,
    }
}

/// `WAWebMexDemoteNewsletterAdminJobMutation` (mutation).
pub mod demote_newsletter_admin {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexDemoteNewsletterAdminJobMutation";
    pub const DOC_ID: &str = "9880997548630971";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["newsletter_id", "user_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_133::Variables<44>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub user_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterAdminDemote {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_admin_demote: Option<Xwa2NewsletterAdminDemote>,
    }
}

/// `WAWebEditBizProfileMutation` (mutation).
pub mod edit_biz_profile {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebEditBizProfileMutation";
    pub const DOC_ID: &str = "26652989367627867";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input", "lid"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edit_wa_web_biz_profile: Option<String>,
    }
}

/// `WAWebEmailInviteSendGroupMutation` (mutation).
pub mod email_invite_send_group {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebEmailInviteSendGroupMutation";
    pub const DOC_ID: &str = "28484430131216234";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub emails: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub inviter_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub target_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub target_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub utm_campaign: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<46, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Results {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub email: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaSendEmailInvites {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub results: Option<Vec<Results>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_send_email_invites: Option<XwaSendEmailInvites>,
    }
}

/// `WAWebExternalCtxAuthoriseWAChatMutation` (mutation).
pub mod external_ctx_authorise_wa_chat {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebExternalCtxAuthoriseWAChatMutation";
    pub const DOC_ID: &str = "9790465291023292";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<47>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaExternalCtxAuthoriseWaChat {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub partner_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_external_ctx_authorise_wa_chat: Option<XwaExternalCtxAuthoriseWaChat>,
    }
}

/// `WAWebMexFetchAllNewslettersMetadataJobQuery` (query).
pub mod fetch_all_newsletters_metadata {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchAllNewslettersMetadataJobQuery";
    pub const DOC_ID: &str = "25399611239711790";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["fetch_status_metadata", "fetch_wamo_sub"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_status_metadata: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_wamo_sub: Option<bool>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type State = super::__mex_shared_shapes::shape_105::State<48>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct State {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type StatusMetadata = super::__mex_shared_shapes::shape_108::StatusMetadata<48>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_status_sent_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_status_server_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Description = super::__mex_shared_shapes::shape_26::Description<48>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Name = super::__mex_shared_shapes::shape_60::Name<48>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Name {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Picture = super::__mex_shared_shapes::shape_77::Picture<48>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Preview = super::__mex_shared_shapes::shape_80::Preview<48>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Preview {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ReactionCodes = super::__mex_shared_shapes::shape_89::ReactionCodes<48>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ReactionCodes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Settings = super::__mex_shared_shapes::shape_103::Settings<48, ReactionCodes>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Settings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reaction_codes: Option<ReactionCodes>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WamoSub = super::__mex_shared_shapes::shape_149::WamoSub<48>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WamoSub {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub plan_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThreadMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invite: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<Name>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<Picture>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub preview: Option<Preview>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub settings: Option<Settings>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub verification: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wamo_sub: Option<WamoSub>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Settings2 = super::__mex_shared_shapes::shape_104::Settings2<48>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Settings2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ViewerMetadata = super::__mex_shared_shapes::shape_143::ViewerMetadata<48, Settings2>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ViewerMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub settings: Option<Vec<Settings2>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wamo_sub_status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterSubscribed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<State>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_metadata: Option<StatusMetadata>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thread_metadata: Option<ThreadMetadata>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub viewer_metadata: Option<ViewerMetadata>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_subscribed: Option<Vec<Xwa2NewsletterSubscribed>>,
    }
}

/// `WAWebMexFetchAllSubgroupsJobQuery` (query).
pub mod fetch_all_subgroups {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchAllSubgroupsJobQuery";
    pub const DOC_ID: &str = "9935467776504344";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["group_id", "query_context", "sub_group_hint_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_124::Variables<49>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_context: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sub_group_hint_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Subject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct DefaultSubGroup {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<Subject>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct MembershipApprovalRequests {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_count: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Properties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub general_chat: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hidden_group: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_mode_enabled: Option<bool>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_requests: Option<MembershipApprovalRequests>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub properties: Option<Properties>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<Subject>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Edges = super::__mex_shared_shapes::shape_30::Edges<49, Node>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type SubGroups = super::__mex_shared_shapes::shape_109::SubGroups<49, Edges>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SubGroups {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupQueryById {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub default_sub_group: Option<DefaultSubGroup>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sub_groups: Option<SubGroups>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_94::Response<49, Xwa2GroupQueryById>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_query_by_id: Option<Xwa2GroupQueryById>,
    }
}

/// `WAWebMexFetchBotCertificateRevocationListQuery` (query).
pub mod fetch_bot_certificate_revocation_list {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchBotCertificateRevocationListQuery";
    pub const DOC_ID: &str = "35807917542188393";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["crl_name"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub crl_name: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2FetchFeaturePkiCrl {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub crl: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub next_update: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_fetch_feature_pki_crl: Option<Xwa2FetchFeaturePkiCrl>,
    }
}

/// `WAWebFetchBotProfilesGQLQuery` (query).
pub mod fetch_bot_profiles_gql {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebFetchBotProfilesGQLQuery";
    pub const DOC_ID: &str = "26368585139502858";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["ids"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ids: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creator {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub profile_uri: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LatestPublishedVersionForViewer {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub icebreaker_prompt_list: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub posing_as_professional: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbFetchGenaiPersonas {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_meta_created: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub latest_published_version_for_viewer: Option<LatestPublishedVersionForViewer>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_fetch_genai_personas: Option<Vec<XfbFetchGenaiPersonas>>,
    }
}

/// `WAWebFetchDynamicAIModesQuery` (query).
pub mod fetch_dynamic_ai_modes {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebFetchDynamicAIModesQuery";
    pub const DOC_ID: &str = "25335662402775799";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<52>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbMetaAiModes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_experimental: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub mode_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subtitle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_meta_ai_modes: Option<Vec<XfbMetaAiModes>>,
    }
}

/// `WAWebMexFetchGroupInfoJobQuery` (query).
pub mod fetch_group_info {
    #[cfg(any(not(debug_assertions), doc))]
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchGroupInfoJobQuery";
    pub const DOC_ID: &str = "29024140840540682";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[
        "id",
        "include_username",
        "participants_phash",
        "query_context",
    ];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_125::Variables<53>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub include_username: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants_phash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_context: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type UsernameInfo = super::__mex_shared_shapes::shape_118::UsernameInfo<53>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct UsernameInfo {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Creator = super::__mex_shared_shapes::shape_21::Creator<53, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creator {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Description = super::__mex_shared_shapes::shape_25::Description<53, Creator>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Node = super::__mex_shared_shapes::shape_61::Node<53, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Edges = super::__mex_shared_shapes::shape_28::Edges<53, Node>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_history_sent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub join_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Participants = super::__mex_shared_shapes::shape_74::Participants<53, Edges>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participants {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants_phash_match: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Ephemeral = super::__mex_shared_shapes::shape_33::Ephemeral<53>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Ephemeral {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expiration_time_in_sec: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type GroupCustomReactions = super::__mex_shared_shapes::shape_35::GroupCustomReactions<53>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct GroupCustomReactions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub default_reactions: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type GrowthLocked2 = super::__mex_shared_shapes::shape_36::GrowthLocked2<53>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct GrowthLocked2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locked: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type LidMigrationState = super::__mex_shared_shapes::shape_49::LidMigrationState<53>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LidMigrationState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub addressing_mode: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type LimitSharing = super::__mex_shared_shapes::shape_51::LimitSharing<53>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LimitSharing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit_sharing_enabled: Option<bool>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Properties = super::__mex_shared_shapes::shape_85::Properties<
        53,
        Ephemeral,
        GroupCustomReactions,
        GrowthLocked2,
        LidMigrationState,
        LimitSharing,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Properties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub allow_admin_reports: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub allow_non_admin_sub_group_creation: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub announcement: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_update_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub auto_add_disabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub capi: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub closed_by_membership_approval_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ephemeral: Option<Ephemeral>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub general_chat: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_custom_reactions: Option<GroupCustomReactions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub growth_locked2: Option<GrowthLocked2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hidden_group: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid_migration_state: Option<LidMigrationState>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit_sharing: Option<LimitSharing>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locked: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_add_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_link_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_share_group_history_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_mode_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub parent_group_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub support: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Subject = super::__mex_shared_shapes::shape_110::Subject<53, Creator>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Subject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Xwa2GroupQueryById = super::__mex_shared_shapes::shape_153::Xwa2GroupQueryById<
        53,
        Creator,
        Description,
        Participants,
        Properties,
        Subject,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupQueryById {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_request: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub missing_participant_identification: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants: Option<Participants>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub properties: Option<Properties>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<Subject>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_participants_count: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_94::Response<53, Xwa2GroupQueryById>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_query_by_id: Option<Xwa2GroupQueryById>,
    }
}

/// `WAWebMexFetchGroupInfoIncludBotsJobQuery` (query).
pub mod fetch_group_info_includ_bots {
    #[cfg(any(not(debug_assertions), doc))]
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchGroupInfoIncludBotsJobQuery";
    pub const DOC_ID: &str = "28713479051667101";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[
        "id",
        "include_username",
        "participants_phash",
        "query_context",
    ];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_125::Variables<54>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub include_username: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants_phash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_context: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type UsernameInfo = super::__mex_shared_shapes::shape_118::UsernameInfo<54>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct UsernameInfo {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Creator = super::__mex_shared_shapes::shape_21::Creator<54, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creator {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Description = super::__mex_shared_shapes::shape_25::Description<54, Creator>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Participant = super::__mex_shared_shapes::shape_72::Participant<54, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participant {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Edges = super::__mex_shared_shapes::shape_29::Edges<54, Participant>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_history_sent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub join_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participant: Option<Participant>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Participants = super::__mex_shared_shapes::shape_74::Participants<54, Edges>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participants {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants_phash_match: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Ephemeral = super::__mex_shared_shapes::shape_33::Ephemeral<54>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Ephemeral {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expiration_time_in_sec: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type GroupCustomReactions = super::__mex_shared_shapes::shape_35::GroupCustomReactions<54>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct GroupCustomReactions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub default_reactions: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type GrowthLocked2 = super::__mex_shared_shapes::shape_36::GrowthLocked2<54>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct GrowthLocked2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locked: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type LidMigrationState = super::__mex_shared_shapes::shape_49::LidMigrationState<54>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LidMigrationState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub addressing_mode: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type LimitSharing = super::__mex_shared_shapes::shape_51::LimitSharing<54>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LimitSharing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit_sharing_enabled: Option<bool>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Properties = super::__mex_shared_shapes::shape_84::Properties<
        54,
        Ephemeral,
        GroupCustomReactions,
        GrowthLocked2,
        LidMigrationState,
        LimitSharing,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Properties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub allow_admin_reports: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub allow_non_admin_sub_group_creation: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub announcement: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_update_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub auto_add_disabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub capi: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub closed_by_membership_approval_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ephemeral: Option<Ephemeral>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub general_chat: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_custom_reactions: Option<GroupCustomReactions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_safety_check: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub growth_locked2: Option<GrowthLocked2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hidden_group: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid_migration_state: Option<LidMigrationState>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit_sharing: Option<LimitSharing>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locked: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_add_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_link_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_share_group_history_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_mode_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub support: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Subject = super::__mex_shared_shapes::shape_110::Subject<54, Creator>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Subject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Xwa2GroupQueryById = super::__mex_shared_shapes::shape_153::Xwa2GroupQueryById<
        54,
        Creator,
        Description,
        Participants,
        Properties,
        Subject,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupQueryById {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_request: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub missing_participant_identification: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants: Option<Participants>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub properties: Option<Properties>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<Subject>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_participants_count: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_94::Response<54, Xwa2GroupQueryById>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_query_by_id: Option<Xwa2GroupQueryById>,
    }
}

/// `WAWebMexFetchGroupInfoIncludBotsJobAcp2Query` (query).
pub mod fetch_group_info_includ_bots_job_acp2 {
    #[cfg(any(not(debug_assertions), doc))]
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchGroupInfoIncludBotsJobAcp2Query";
    pub const DOC_ID: &str = "29507325772288344";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[
        "id",
        "include_username",
        "participants_phash",
        "query_context",
    ];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_125::Variables<55>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub include_username: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants_phash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_context: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type UsernameInfo = super::__mex_shared_shapes::shape_118::UsernameInfo<55>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct UsernameInfo {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Creator = super::__mex_shared_shapes::shape_21::Creator<55, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creator {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Description = super::__mex_shared_shapes::shape_25::Description<55, Creator>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Participant = super::__mex_shared_shapes::shape_72::Participant<55, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participant {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Edges = super::__mex_shared_shapes::shape_29::Edges<55, Participant>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_history_sent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub join_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participant: Option<Participant>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Participants = super::__mex_shared_shapes::shape_74::Participants<55, Edges>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participants {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants_phash_match: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Ephemeral = super::__mex_shared_shapes::shape_33::Ephemeral<55>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Ephemeral {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expiration_time_in_sec: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type GroupCustomReactions = super::__mex_shared_shapes::shape_35::GroupCustomReactions<55>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct GroupCustomReactions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub default_reactions: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type GrowthLocked2 = super::__mex_shared_shapes::shape_36::GrowthLocked2<55>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct GrowthLocked2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locked: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type LidMigrationState = super::__mex_shared_shapes::shape_49::LidMigrationState<55>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LidMigrationState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub addressing_mode: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type LimitSharing = super::__mex_shared_shapes::shape_50::LimitSharing<55>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LimitSharing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit_companion_sharing_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit_sharing_enabled: Option<bool>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Properties = super::__mex_shared_shapes::shape_84::Properties<
        55,
        Ephemeral,
        GroupCustomReactions,
        GrowthLocked2,
        LidMigrationState,
        LimitSharing,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Properties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub allow_admin_reports: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub allow_non_admin_sub_group_creation: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub announcement: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_update_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub auto_add_disabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub capi: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub closed_by_membership_approval_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ephemeral: Option<Ephemeral>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub general_chat: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_custom_reactions: Option<GroupCustomReactions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_safety_check: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub growth_locked2: Option<GrowthLocked2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hidden_group: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid_migration_state: Option<LidMigrationState>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit_sharing: Option<LimitSharing>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locked: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_add_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_link_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_share_group_history_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_mode_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub support: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Subject = super::__mex_shared_shapes::shape_110::Subject<55, Creator>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Subject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Xwa2GroupQueryById = super::__mex_shared_shapes::shape_153::Xwa2GroupQueryById<
        55,
        Creator,
        Description,
        Participants,
        Properties,
        Subject,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupQueryById {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_request: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub missing_participant_identification: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants: Option<Participants>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub properties: Option<Properties>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<Subject>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_participants_count: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_94::Response<55, Xwa2GroupQueryById>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_query_by_id: Option<Xwa2GroupQueryById>,
    }
}

/// `WAWebMexFetchGroupInfoJobAcp2Query` (query).
pub mod fetch_group_info_job_acp2 {
    #[cfg(any(not(debug_assertions), doc))]
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchGroupInfoJobAcp2Query";
    pub const DOC_ID: &str = "29680065408278914";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[
        "id",
        "include_username",
        "participants_phash",
        "query_context",
    ];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_125::Variables<56>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub include_username: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants_phash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_context: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type UsernameInfo = super::__mex_shared_shapes::shape_118::UsernameInfo<56>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct UsernameInfo {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Creator = super::__mex_shared_shapes::shape_21::Creator<56, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creator {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Description = super::__mex_shared_shapes::shape_25::Description<56, Creator>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Node = super::__mex_shared_shapes::shape_61::Node<56, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Edges = super::__mex_shared_shapes::shape_28::Edges<56, Node>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_history_sent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub join_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Participants = super::__mex_shared_shapes::shape_74::Participants<56, Edges>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participants {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants_phash_match: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Ephemeral = super::__mex_shared_shapes::shape_33::Ephemeral<56>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Ephemeral {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expiration_time_in_sec: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type GroupCustomReactions = super::__mex_shared_shapes::shape_35::GroupCustomReactions<56>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct GroupCustomReactions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub default_reactions: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type GrowthLocked2 = super::__mex_shared_shapes::shape_36::GrowthLocked2<56>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct GrowthLocked2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locked: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type LidMigrationState = super::__mex_shared_shapes::shape_49::LidMigrationState<56>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LidMigrationState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub addressing_mode: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type LimitSharing = super::__mex_shared_shapes::shape_50::LimitSharing<56>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LimitSharing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit_companion_sharing_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit_sharing_enabled: Option<bool>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Properties = super::__mex_shared_shapes::shape_85::Properties<
        56,
        Ephemeral,
        GroupCustomReactions,
        GrowthLocked2,
        LidMigrationState,
        LimitSharing,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Properties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub allow_admin_reports: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub allow_non_admin_sub_group_creation: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub announcement: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_update_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub auto_add_disabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub capi: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub closed_by_membership_approval_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ephemeral: Option<Ephemeral>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub general_chat: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_custom_reactions: Option<GroupCustomReactions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub growth_locked2: Option<GrowthLocked2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hidden_group: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid_migration_state: Option<LidMigrationState>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit_sharing: Option<LimitSharing>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locked: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_add_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_link_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_share_group_history_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_mode_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub parent_group_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub support: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Subject = super::__mex_shared_shapes::shape_110::Subject<56, Creator>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Subject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Xwa2GroupQueryById = super::__mex_shared_shapes::shape_153::Xwa2GroupQueryById<
        56,
        Creator,
        Description,
        Participants,
        Properties,
        Subject,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupQueryById {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_request: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub missing_participant_identification: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants: Option<Participants>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub properties: Option<Properties>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<Subject>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_participants_count: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_94::Response<56, Xwa2GroupQueryById>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_query_by_id: Option<Xwa2GroupQueryById>,
    }
}

/// `WAWebMexFetchGroupInviteCodeJobQuery` (query).
pub mod fetch_group_invite_code {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchGroupInviteCodeJobQuery";
    pub const DOC_ID: &str = "29247029834912157";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["id", "query_context"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_context: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupQueryById {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invite_code: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_94::Response<57, Xwa2GroupQueryById>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_query_by_id: Option<Xwa2GroupQueryById>,
    }
}

/// `WAWebMexFetchGroupInviteInfoJobQuery` (query).
pub mod fetch_group_invite_info {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchGroupInviteInfoJobQuery";
    pub const DOC_ID: &str = "40409254805339535";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["include_username", "invite_code"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub include_username: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invite_code: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type UsernameInfo = super::__mex_shared_shapes::shape_118::UsernameInfo<58>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct UsernameInfo {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Creator = super::__mex_shared_shapes::shape_22::Creator<58, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creator {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Creator2 = super::__mex_shared_shapes::shape_23::Creator2<58, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creator2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Description = super::__mex_shared_shapes::shape_25::Description<58, Creator2>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Node = super::__mex_shared_shapes::shape_62::Node<58>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Edges = super::__mex_shared_shapes::shape_30::Edges<58, Node>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type MembershipApprovalRequests =
        super::__mex_shared_shapes::shape_58::MembershipApprovalRequests<58, Edges>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct MembershipApprovalRequests {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Node2 = super::__mex_shared_shapes::shape_63::Node2<58, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Edges2 = super::__mex_shared_shapes::shape_31::Edges2<58, Node2>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub join_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Participants = super::__mex_shared_shapes::shape_73::Participants<58, Edges2>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participants {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges2>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Ephemeral = super::__mex_shared_shapes::shape_33::Ephemeral<58>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Ephemeral {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expiration_time_in_sec: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type LidMigrationState = super::__mex_shared_shapes::shape_49::LidMigrationState<58>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LidMigrationState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub addressing_mode: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ParentGroupSubject = super::__mex_shared_shapes::shape_71::ParentGroupSubject<58>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ParentGroupSubject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Properties = super::__mex_shared_shapes::shape_86::Properties<
        58,
        Ephemeral,
        LidMigrationState,
        ParentGroupSubject,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Properties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub capi: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub closed_by_membership_approval_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ephemeral: Option<Ephemeral>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub general_chat: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid_migration_state: Option<LidMigrationState>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_mode_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub parent_group_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub parent_group_subject: Option<ParentGroupSubject>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Subject = super::__mex_shared_shapes::shape_110::Subject<58, Creator>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Subject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Xwa2GroupQueryById = super::__mex_shared_shapes::shape_152::Xwa2GroupQueryById<
        58,
        Creator,
        Description,
        MembershipApprovalRequests,
        Participants,
        Properties,
        Subject,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupQueryById {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_request: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_requests: Option<MembershipApprovalRequests>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub missing_participant_identification: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub num_sub_groups: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants: Option<Participants>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub properties: Option<Properties>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<Subject>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_participants_count: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_94::Response<58, Xwa2GroupQueryById>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_query_by_id: Option<Xwa2GroupQueryById>,
    }
}

/// `WAWebMexFetchGroupInviteInfoJobAddRequestQuery` (query).
pub mod fetch_group_invite_info_job_add_request {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchGroupInviteInfoJobAddRequestQuery";
    pub const DOC_ID: &str = "30474441202158153";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["add_request", "group_jid", "include_username"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AddRequest {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub admin: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expiration: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub add_request: Option<AddRequest>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub include_username: Option<bool>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type UsernameInfo = super::__mex_shared_shapes::shape_118::UsernameInfo<59>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct UsernameInfo {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Creator = super::__mex_shared_shapes::shape_22::Creator<59, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creator {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Creator2 = super::__mex_shared_shapes::shape_23::Creator2<59, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creator2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Description = super::__mex_shared_shapes::shape_25::Description<59, Creator2>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Node = super::__mex_shared_shapes::shape_62::Node<59>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Edges = super::__mex_shared_shapes::shape_30::Edges<59, Node>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type MembershipApprovalRequests =
        super::__mex_shared_shapes::shape_58::MembershipApprovalRequests<59, Edges>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct MembershipApprovalRequests {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Node2 = super::__mex_shared_shapes::shape_63::Node2<59, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Edges2 = super::__mex_shared_shapes::shape_31::Edges2<59, Node2>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub join_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Participants = super::__mex_shared_shapes::shape_73::Participants<59, Edges2>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participants {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges2>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Ephemeral = super::__mex_shared_shapes::shape_33::Ephemeral<59>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Ephemeral {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expiration_time_in_sec: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type LidMigrationState = super::__mex_shared_shapes::shape_49::LidMigrationState<59>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LidMigrationState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub addressing_mode: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ParentGroupSubject = super::__mex_shared_shapes::shape_71::ParentGroupSubject<59>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ParentGroupSubject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Properties = super::__mex_shared_shapes::shape_86::Properties<
        59,
        Ephemeral,
        LidMigrationState,
        ParentGroupSubject,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Properties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub capi: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub closed_by_membership_approval_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ephemeral: Option<Ephemeral>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub general_chat: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid_migration_state: Option<LidMigrationState>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_mode_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub parent_group_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub parent_group_subject: Option<ParentGroupSubject>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Subject = super::__mex_shared_shapes::shape_110::Subject<59, Creator>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Subject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Xwa2GroupQueryById = super::__mex_shared_shapes::shape_152::Xwa2GroupQueryById<
        59,
        Creator,
        Description,
        MembershipApprovalRequests,
        Participants,
        Properties,
        Subject,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupQueryById {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_request: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_requests: Option<MembershipApprovalRequests>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub missing_participant_identification: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub num_sub_groups: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants: Option<Participants>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub properties: Option<Properties>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<Subject>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_participants_count: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_94::Response<59, Xwa2GroupQueryById>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_query_by_id: Option<Xwa2GroupQueryById>,
    }
}

/// `WAWebMexFetchGroupIsInternalJobQuery` (query).
pub mod fetch_group_is_internal {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchGroupIsInternalJobQuery";
    pub const DOC_ID: &str = "34119218944390847";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["id"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Properties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub internal: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupQueryById {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub properties: Option<Properties>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_94::Response<60, Xwa2GroupQueryById>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_query_by_id: Option<Xwa2GroupQueryById>,
    }
}

/// `WAWebMexFetchIntegritySignalsQuery` (query).
pub mod fetch_integrity_signals {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchIntegritySignalsQuery";
    pub const DOC_ID: &str = "28951872044481435";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct IntegritySignals {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub use_case: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct QueryInput {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub integrity_signals: Option<IntegritySignals>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Telemetry {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub context: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_input: Option<Vec<QueryInput>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub telemetry: Option<Telemetry>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<61, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct IntegritySignalsInfo {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_new_account: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_suspicious_start_chat: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub join_date_ms: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2FetchWaUsers {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub integrity_signals_info: Option<IntegritySignalsInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_93::Response<61, Xwa2FetchWaUsers>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_fetch_wa_users: Option<Vec<Xwa2FetchWaUsers>>,
    }
}

/// `WAWebFetchLabyrinthEpochChainJobQuery` (query).
pub mod fetch_labyrinth_epoch_chain {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebFetchLabyrinthEpochChainJobQuery";
    pub const DOC_ID: &str = "28763143453350226";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<62>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaLabyrinthFetchEpochChain {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub active_epoch_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub backup_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_labyrinth_fetch_epoch_chain: Option<WaLabyrinthFetchEpochChain>,
    }
}

/// `WAWebMexFetchLinkedGroupInfoJobQuery` (query).
pub mod fetch_linked_group_info {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchLinkedGroupInfoJobQuery";
    pub const DOC_ID: &str = "29608014298802449";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["group_jid", "include_username", "sub_group_jid_hint"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub include_username: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sub_group_jid_hint: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type UsernameInfo = super::__mex_shared_shapes::shape_118::UsernameInfo<63>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct UsernameInfo {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Creator = super::__mex_shared_shapes::shape_22::Creator<63, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creator {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Description = super::__mex_shared_shapes::shape_25::Description<63, Creator>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Node = super::__mex_shared_shapes::shape_61::Node<63, UsernameInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub join_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Participants = super::__mex_shared_shapes::shape_73::Participants<63, Edges>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participants {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Properties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub admin_request_required: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hidden_group: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_mode_enabled: Option<bool>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Subject = super::__mex_shared_shapes::shape_110::Subject<63, Creator>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Subject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupQueryById {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_request: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants: Option<Participants>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub properties: Option<Properties>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<Subject>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_participants_count: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_94::Response<63, Xwa2GroupQueryById>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_query_by_id: Option<Xwa2GroupQueryById>,
    }
}

/// `WAWebMexFetchMembershipApprovalRequestsJobQuery` (query).
pub mod fetch_membership_approval_requests {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchMembershipApprovalRequestsJobQuery";
    pub const DOC_ID: &str = "40086730520941352";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["id", "include_username", "query_context"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub include_username: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_context: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type UsernameInfo = super::__mex_shared_shapes::shape_118::UsernameInfo<64>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct UsernameInfo {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Requestor {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct User {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_method: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub requestor: Option<Requestor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub user: Option<User>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Edges = super::__mex_shared_shapes::shape_30::Edges<64, Node>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type MembershipApprovalRequests =
        super::__mex_shared_shapes::shape_58::MembershipApprovalRequests<64, Edges>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct MembershipApprovalRequests {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupQueryById {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_requests: Option<MembershipApprovalRequests>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_94::Response<64, Xwa2GroupQueryById>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_query_by_id: Option<Xwa2GroupQueryById>,
    }
}

/// `WAWebFetchMetaOnePromoEligibilityQuery` (query).
pub mod fetch_meta_one_promo_eligibility {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebFetchMetaOnePromoEligibilityQuery";
    pub const DOC_ID: &str = "29257892627140750";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["request"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub promo_platforms: Option<Vec<String>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_139::Variables<65, Request>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<Request>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SubscriptionPromos {
        #[serde(rename = "isEligible")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_eligible: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub platform: Option<String>,
        #[serde(rename = "promoType")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub promo_type: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Eligibility {
        #[serde(rename = "subscriptionPromos")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subscription_promos: Option<Vec<SubscriptionPromos>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub eligibility: Option<Eligibility>,
    }
}

/// `WAWebMexFetchNewChatMessageCappingInfoJobQuery` (query).
pub mod fetch_new_chat_message_capping_info {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewChatMessageCappingInfoJobQuery";
    pub const DOC_ID: &str = "27910975521856601";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<66, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SubscriptionStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2MessageCappingInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub capping_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cycle_end_timestamp: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cycle_start_timestamp: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub mv_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ote_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_sent_timestamp: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subscription_status: Option<SubscriptionStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_quota: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub used_quota: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_message_capping_info: Option<Xwa2MessageCappingInfo>,
    }
}

/// `WAWebMexFetchNewsletterJobQuery` (query).
pub mod fetch_newsletter {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewsletterJobQuery";
    pub const DOC_ID: &str = "27456920720571478";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[
        "fetch_creation_time",
        "fetch_full_image",
        "fetch_pinned_messages",
        "fetch_status_metadata",
        "fetch_viewer_metadata",
        "fetch_wamo_sub",
        "input",
    ];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Input = super::__mex_shared_shapes::shape_44::Input<67>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub view_role: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_creation_time: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_full_image: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_pinned_messages: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_status_metadata: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_viewer_metadata: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_wamo_sub: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type State = super::__mex_shared_shapes::shape_105::State<67>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct State {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type StatusMetadata = super::__mex_shared_shapes::shape_108::StatusMetadata<67>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_status_sent_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_status_server_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Description = super::__mex_shared_shapes::shape_26::Description<67>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Name = super::__mex_shared_shapes::shape_60::Name<67>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Name {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Picture = super::__mex_shared_shapes::shape_77::Picture<67>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PinnedMessages = super::__mex_shared_shapes::shape_79::PinnedMessages<67>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PinnedMessages {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expiry_ts: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Preview = super::__mex_shared_shapes::shape_80::Preview<67>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Preview {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ReactionCodes = super::__mex_shared_shapes::shape_89::ReactionCodes<67>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ReactionCodes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Settings = super::__mex_shared_shapes::shape_103::Settings<67, ReactionCodes>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Settings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reaction_codes: Option<ReactionCodes>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WamoSub = super::__mex_shared_shapes::shape_149::WamoSub<67>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WamoSub {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub plan_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThreadMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invite: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<Name>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<Picture>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pinned_messages: Option<Vec<PinnedMessages>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub preview: Option<Preview>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub settings: Option<Settings>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subscribers_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub verification: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wamo_sub: Option<WamoSub>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Settings2 = super::__mex_shared_shapes::shape_104::Settings2<67>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Settings2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ViewerMetadata = super::__mex_shared_shapes::shape_143::ViewerMetadata<67, Settings2>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ViewerMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub settings: Option<Vec<Settings2>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wamo_sub_status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2Newsletter {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<State>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_metadata: Option<StatusMetadata>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thread_metadata: Option<ThreadMetadata>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub viewer_metadata: Option<ViewerMetadata>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_95::Response<67, Xwa2Newsletter>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter: Option<Xwa2Newsletter>,
    }
}

/// `WAWebMexFetchNewsletterAdminCapabilitiesJobQuery` (query).
pub mod fetch_newsletter_admin_capabilities {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewsletterAdminCapabilitiesJobQuery";
    pub const DOC_ID: &str = "9801384413216421";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["newsletter_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_131::Variables<68>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterAdmin {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub capabilities: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_96::Response<68, Xwa2NewsletterAdmin>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_admin: Option<Xwa2NewsletterAdmin>,
    }
}

/// `WAWebMexFetchNewsletterAdminInfoJobQuery` (query).
pub mod fetch_newsletter_admin_info {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewsletterAdminInfoJobQuery";
    pub const DOC_ID: &str = "26278439461859188";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["newsletter_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_131::Variables<69>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Picture = super::__mex_shared_shapes::shape_76::Picture<69>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type AdminProfile = super::__mex_shared_shapes::shape_0::AdminProfile<69, Picture>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AdminProfile {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<Picture>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AdminSettings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub admin_profiles_enabled: Option<bool>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterAdmin {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub admin_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub admin_profile: Option<AdminProfile>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub admin_settings: Option<AdminSettings>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_96::Response<69, Xwa2NewsletterAdmin>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_admin: Option<Xwa2NewsletterAdmin>,
    }
}

/// `WAWebMexFetchNewsletterDehydratedJobQuery` (query).
pub mod fetch_newsletter_dehydrated {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewsletterDehydratedJobQuery";
    pub const DOC_ID: &str = "26944199458535748";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["fetch_pinned_messages", "fetch_wamo_sub", "input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Input = super::__mex_shared_shapes::shape_44::Input<70>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub view_role: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_pinned_messages: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_wamo_sub: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PinnedMessages = super::__mex_shared_shapes::shape_79::PinnedMessages<70>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PinnedMessages {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expiry_ts: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ReactionCodes = super::__mex_shared_shapes::shape_89::ReactionCodes<70>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ReactionCodes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Settings = super::__mex_shared_shapes::shape_103::Settings<70, ReactionCodes>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Settings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reaction_codes: Option<ReactionCodes>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WamoSub = super::__mex_shared_shapes::shape_149::WamoSub<70>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WamoSub {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub plan_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThreadMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pinned_messages: Option<Vec<PinnedMessages>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub settings: Option<Settings>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subscribers_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub verification: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wamo_sub: Option<WamoSub>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ViewerMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wamo_sub_status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2Newsletter {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thread_metadata: Option<ThreadMetadata>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub viewer_metadata: Option<ViewerMetadata>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_95::Response<70, Xwa2Newsletter>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter: Option<Xwa2Newsletter>,
    }
}

/// `WAWebMexFetchNewsletterDirectoryCategoriesPreviewJobQuery` (query).
pub mod fetch_newsletter_directory_categories_preview {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewsletterDirectoryCategoriesPreviewJobQuery";
    pub const DOC_ID: &str = "35266481849605779";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["fetch_status_metadata", "input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub categories: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub per_category_limit: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_122::Variables<71, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_status_metadata: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type StatusMetadata = super::__mex_shared_shapes::shape_108::StatusMetadata<71>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_status_sent_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_status_server_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Description = super::__mex_shared_shapes::shape_26::Description<71>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Name = super::__mex_shared_shapes::shape_60::Name<71>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Name {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Picture = super::__mex_shared_shapes::shape_77::Picture<71>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ThreadMetadata =
        super::__mex_shared_shapes::shape_111::ThreadMetadata<71, Description, Name, Picture>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThreadMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invite: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<Name>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<Picture>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subscribers_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub verification: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Newsletters {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_metadata: Option<StatusMetadata>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thread_metadata: Option<ThreadMetadata>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Result {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub category: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub category_title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletters: Option<Vec<Newsletters>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewslettersDirectoryCategoryPreview {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub result: Option<Vec<Result>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletters_directory_category_preview:
            Option<Xwa2NewslettersDirectoryCategoryPreview>,
    }
}

/// `WAWebMexFetchNewsletterDirectoryListJobQuery` (query).
pub mod fetch_newsletter_directory_list {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewsletterDirectoryListJobQuery";
    pub const DOC_ID: &str = "26125047313831973";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["fetch_status_metadata", "input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Filters {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub categories: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_codes: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Filters>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_cursor: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub view: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_122::Variables<72, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_status_metadata: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PageInfo = super::__mex_shared_shapes::shape_69::PageInfo<72>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PageInfo {
        #[serde(rename = "endCursor")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_cursor: Option<String>,
        #[serde(rename = "hasNextPage")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub has_next_page: Option<String>,
        #[serde(rename = "hasPreviousPage")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub has_previous_page: Option<String>,
        #[serde(rename = "startCursor")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_cursor: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type StatusMetadata = super::__mex_shared_shapes::shape_108::StatusMetadata<72>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_status_sent_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_status_server_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Description = super::__mex_shared_shapes::shape_26::Description<72>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Name = super::__mex_shared_shapes::shape_60::Name<72>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Name {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Picture = super::__mex_shared_shapes::shape_77::Picture<72>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ThreadMetadata =
        super::__mex_shared_shapes::shape_111::ThreadMetadata<72, Description, Name, Picture>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThreadMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invite: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<Name>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<Picture>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subscribers_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub verification: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Result =
        super::__mex_shared_shapes::shape_101::Result<72, StatusMetadata, ThreadMetadata>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Result {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_metadata: Option<StatusMetadata>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thread_metadata: Option<ThreadMetadata>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewslettersDirectoryList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub page_info: Option<PageInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub result: Option<Vec<Result>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletters_directory_list: Option<Xwa2NewslettersDirectoryList>,
    }
}

/// `WAWebMexFetchNewsletterDirectorySearchResultsJobQuery` (query).
pub mod fetch_newsletter_directory_search_results {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewsletterDirectorySearchResultsJobQuery";
    pub const DOC_ID: &str = "26301059626252132";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["fetch_status_metadata", "input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub categories: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub search_text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_cursor: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_122::Variables<73, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_status_metadata: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PageInfo = super::__mex_shared_shapes::shape_69::PageInfo<73>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PageInfo {
        #[serde(rename = "endCursor")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_cursor: Option<String>,
        #[serde(rename = "hasNextPage")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub has_next_page: Option<String>,
        #[serde(rename = "hasPreviousPage")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub has_previous_page: Option<String>,
        #[serde(rename = "startCursor")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_cursor: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type StatusMetadata = super::__mex_shared_shapes::shape_108::StatusMetadata<73>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_status_sent_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_status_server_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Description = super::__mex_shared_shapes::shape_26::Description<73>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Name = super::__mex_shared_shapes::shape_60::Name<73>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Name {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Picture = super::__mex_shared_shapes::shape_77::Picture<73>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ThreadMetadata =
        super::__mex_shared_shapes::shape_111::ThreadMetadata<73, Description, Name, Picture>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThreadMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invite: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<Name>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<Picture>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subscribers_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub verification: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Result =
        super::__mex_shared_shapes::shape_101::Result<73, StatusMetadata, ThreadMetadata>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Result {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_metadata: Option<StatusMetadata>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thread_metadata: Option<ThreadMetadata>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewslettersDirectorySearch {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub page_info: Option<PageInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub result: Option<Vec<Result>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletters_directory_search: Option<Xwa2NewslettersDirectorySearch>,
    }
}

/// `WAWebMexFetchNewsletterEnforcementsJobQuery` (query).
pub mod fetch_newsletter_enforcements {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewsletterEnforcementsJobQuery";
    pub const DOC_ID: &str = "27835373536068060";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["locale", "newsletter_id"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locale: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type AppealReasonOptions = super::__mex_shared_shapes::shape_2::AppealReasonOptions<74>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AppealReasonOptions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reason: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Picture = super::__mex_shared_shapes::shape_76::Picture<74>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EnforcementTargetData {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<Picture>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct IpViolationReportData {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_form_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub report_fbid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reporter_email: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reporter_name: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EnforcementExtraData {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_target_data: Option<EnforcementTargetData>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ip_violation_report_data: Option<IpViolationReportData>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EnforcementPolicyInformation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub admin_disclaimer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub explanation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub headline: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub overview: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subtitle: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AdminProfiles {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_reason_options: Option<Vec<AppealReasonOptions>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_extra_data: Option<EnforcementExtraData>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_policy_information: Option<EnforcementPolicyInformation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_violation_category: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AppealExtraData {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_form_url: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EnforcementTargetData2 {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_msg_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EnforcingEntityData {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EnforcementExtraData2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_extra_data: Option<AppealExtraData>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_origin_legal_basis: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_origin_workflow: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_target_data: Option<EnforcementTargetData2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcing_entity_data: Option<EnforcingEntityData>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ip_violation_report_data: Option<IpViolationReportData>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct BaseEnforcementData {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_reason_options: Option<Vec<AppealReasonOptions>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_extra_data: Option<EnforcementExtraData2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_policy_information: Option<EnforcementPolicyInformation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_violation_category: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Geosuspensions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub base_enforcement_data: Option<BaseEnforcementData>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_codes: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EnforcementExtraData3 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ip_violation_report_data: Option<IpViolationReportData>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ProfilePictureDeletions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_reason_options: Option<Vec<AppealReasonOptions>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_extra_data: Option<EnforcementExtraData3>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_policy_information: Option<EnforcementPolicyInformation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_violation_category: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EnforcementExtraData4 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_extra_data: Option<AppealExtraData>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_target_data: Option<EnforcementTargetData2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ip_violation_report_data: Option<IpViolationReportData>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Suspensions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_reason_options: Option<Vec<AppealReasonOptions>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_extra_data: Option<EnforcementExtraData4>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_policy_information: Option<EnforcementPolicyInformation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_violation_category: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct BaseEnforcementData2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_reason_options: Option<Vec<AppealReasonOptions>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_extra_data: Option<EnforcementExtraData3>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_policy_information: Option<EnforcementPolicyInformation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_violation_category: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ContentData {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_msg_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ViolatingMessages {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub base_enforcement_data: Option<BaseEnforcementData2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub content_data: Option<ContentData>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2ChannelEnforcements {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub admin_profiles: Option<Vec<AdminProfiles>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub geosuspensions: Option<Vec<Geosuspensions>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub profile_picture_deletions: Option<Vec<ProfilePictureDeletions>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub suspensions: Option<Vec<Suspensions>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub violating_messages: Option<Vec<ViolatingMessages>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_channel_enforcements: Option<Xwa2ChannelEnforcements>,
    }
}

/// `WAWebMexFetchNewsletterFollowersJobQuery` (query).
pub mod fetch_newsletter_followers {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewsletterFollowersJobQuery";
    pub const DOC_ID: &str = "27472091235714801";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<75, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Picture = super::__mex_shared_shapes::shape_76::Picture<75>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type AdminProfile = super::__mex_shared_shapes::shape_0::AdminProfile<75, Picture>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AdminProfile {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<Picture>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type UsernameInfo = super::__mex_shared_shapes::shape_118::UsernameInfo<75>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct UsernameInfo {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub admin_profile: Option<AdminProfile>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub follow_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Followers {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterFollowers {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub followers: Option<Followers>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_followers: Option<Xwa2NewsletterFollowers>,
    }
}

/// `WAWebMexFetchNewsletterInsightsJobQuery` (query).
pub mod fetch_newsletter_insights {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewsletterInsightsJobQuery";
    pub const DOC_ID: &str = "9853618868050977";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub metrics: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<76, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Values {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub timestamp: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Result {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub values: Option<Vec<Values>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type State = super::__mex_shared_shapes::shape_105::State<76>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct State {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterAdminInsights {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_update_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub metrics_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub result: Option<Vec<Result>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<State>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_admin_insights: Option<Xwa2NewsletterAdminInsights>,
    }
}

/// `WAWebMexFetchNewsletterIsDomainPreviewableJobQuery` (query).
pub mod fetch_newsletter_is_domain_previewable {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewsletterIsDomainPreviewableJobQuery";
    pub const DOC_ID: &str = "9849510985088294";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["url_domains"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub url_domains: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct UrlPreviews {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_previewable: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub url_domain: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterMessageIntegrity {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub url_previews: Option<Vec<UrlPreviews>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_message_integrity: Option<Xwa2NewsletterMessageIntegrity>,
    }
}

/// `WAWebMexFetchNewsletterMessageReactionSenderListJobQuery` (query).
pub mod fetch_newsletter_message_reaction_sender_list {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewsletterMessageReactionSenderListJobQuery";
    pub const DOC_ID: &str = "29575462448733991";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<78, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub profile_pic_direct_path: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Edges = super::__mex_shared_shapes::shape_30::Edges<78, Node>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SenderList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Reactions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reaction_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sender_list: Option<SenderList>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewslettersReactionSenderList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reactions: Option<Vec<Reactions>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletters_reaction_sender_list: Option<Xwa2NewslettersReactionSenderList>,
    }
}

/// `WAWebMexFetchNewsletterPendingInvitesJobQuery` (query).
pub mod fetch_newsletter_pending_invites {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewsletterPendingInvitesJobQuery";
    pub const DOC_ID: &str = "28049623068067370";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["newsletter_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_131::Variables<79>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct User {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PendingAdminInvites {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub user: Option<User>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterAdmin {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pending_admin_invites: Option<Vec<PendingAdminInvites>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_96::Response<79, Xwa2NewsletterAdmin>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_admin: Option<Xwa2NewsletterAdmin>,
    }
}

/// `WAWebMexFetchNewsletterPollVotersJobQuery` (query).
pub mod fetch_newsletter_poll_voters {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewsletterPollVotersJobQuery";
    pub const DOC_ID: &str = "9407762219322536";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub vote_hash: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<80, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub action_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VoterList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Votes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub vote_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub voter_list: Option<VoterList>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VoterList2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub votes: Option<Vec<Votes>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub voter_list: Option<VoterList2>,
    }
}

/// `WAWebMexFetchNewsletterReportsJobQuery` (query).
pub mod fetch_newsletter_reports {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchNewsletterReportsJobQuery";
    pub const DOC_ID: &str = "35936238352686172";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["locale"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locale: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Appeal = super::__mex_shared_shapes::shape_1::Appeal<81>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Appeal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub report_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type AppealReasonOptions = super::__mex_shared_shapes::shape_2::AppealReasonOptions<81>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AppealReasonOptions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reason: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type QuestionData = super::__mex_shared_shapes::shape_88::QuestionData<81>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct QuestionData {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_msg_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ReportedContentData =
        super::__mex_shared_shapes::shape_90::ReportedContentData<81, QuestionData>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ReportedContentData {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub notify_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub question_data: Option<QuestionData>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_msg_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_response_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ChannelsReports {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal: Option<Appeal>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_reason_options: Option<Vec<AppealReasonOptions>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub channel_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub channel_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_update_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub report_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reported_content_data: Option<ReportedContentData>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2ChannelsReports {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub channels_reports: Option<Vec<ChannelsReports>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_channels_reports: Option<Xwa2ChannelsReports>,
    }
}

/// `WAWebFetchOHAIKeyConfigJobQuery` (query).
pub mod fetch_ohai_key_config {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebFetchOHAIKeyConfigJobQuery";
    pub const DOC_ID: &str = "29366514836329275";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<82>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OhaiConfigs {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub aead_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expiration_date: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub kdf_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub kem_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub key_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub public_key: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2OhaiConfigurations {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ohai_configs: Option<Vec<OhaiConfigs>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_ohai_configurations: Option<Xwa2OhaiConfigurations>,
    }
}

/// `WAWebFetchOIDCStateQuery` (query).
pub mod fetch_oidc_state {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebFetchOIDCStateQuery";
    pub const DOC_ID: &str = "24622479247368194";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<83>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_wa_biz_get_oidc_state: Option<String>,
    }
}

/// `WAWebFetchPhoneNumberSharingSettingsQuery` (query).
pub mod fetch_phone_number_sharing_settings {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebFetchPhoneNumberSharingSettingsQuery";
    pub const DOC_ID: &str = "29271621015855816";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct DenyList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub dhash: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub deny_list: Option<DenyList>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<84, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Entries {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub user_jid: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct DenyList2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub dhash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entries: Option<Vec<Entries>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2PrivacyPhoneNumberSharingGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub deny_list: Option<DenyList2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub setting: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_privacy_phone_number_sharing_get: Option<Xwa2PrivacyPhoneNumberSharingGet>,
    }
}

/// `WAWebMexFetchPlaintextLinkPreviewJobQuery` (query).
pub mod fetch_plaintext_link_preview {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchPlaintextLinkPreviewJobQuery";
    pub const DOC_ID: &str = "9101130456653613";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<85, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterLinkPreview {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub preview_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thumb_data: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub width: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_link_preview: Option<Xwa2NewsletterLinkPreview>,
    }
}

/// `WAWebFetchQuickPromotionsQuery` (query).
pub mod fetch_quick_promotions {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebFetchQuickPromotionsQuery";
    pub const DOC_ID: &str = "27262639366727460";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["nux_ids", "trigger_context"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WaSmbTriggerContext = super::__mex_shared_shapes::shape_148::WaSmbTriggerContext<86>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaSmbTriggerContext {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub app_version: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_from_wa_smb: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locale: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type TriggerContext =
        super::__mex_shared_shapes::shape_116::TriggerContext<86, WaSmbTriggerContext>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct TriggerContext {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_smb_trigger_context: Option<WaSmbTriggerContext>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_134::Variables<86, TriggerContext>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub nux_ids: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub trigger_context: Option<TriggerContext>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WaBannerBackgroundColor =
        super::__mex_shared_shapes::shape_144::WaBannerBackgroundColor<86>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaBannerBackgroundColor {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub dark_mode_background_color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub dark_mode_highlight_color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub light_mode_background_color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub light_mode_highlight_color: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ContentAttributes =
        super::__mex_shared_shapes::shape_16::ContentAttributes<86, WaBannerBackgroundColor>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ContentAttributes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_banner_background_color: Option<WaBannerBackgroundColor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_eligible_duration_after_impression_in_seconds: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_primary_cta_alternative_url: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Parameters {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Filters {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filter_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filter_result: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub parameters: Option<Vec<Parameters>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub passes_if_client_not_supported: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Clauses = super::__mex_shared_shapes::shape_6::Clauses<86, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Clauses2 = super::__mex_shared_shapes::shape_7::Clauses2<86, Clauses, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<Clauses>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Clauses3 = super::__mex_shared_shapes::shape_8::Clauses3<86, Clauses2, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses3 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<Clauses2>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Clauses4 = super::__mex_shared_shapes::shape_9::Clauses4<86, Clauses3, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses4 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<Clauses3>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Clauses5 = super::__mex_shared_shapes::shape_10::Clauses5<86, Clauses4, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses5 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<Clauses4>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Clauses6 = super::__mex_shared_shapes::shape_11::Clauses6<86, Clauses5, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses6 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<Clauses5>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Clauses7 = super::__mex_shared_shapes::shape_12::Clauses7<86, Clauses6, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses7 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<Clauses6>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ContextualFiltersForWaDoNotUse =
        super::__mex_shared_shapes::shape_17::ContextualFiltersForWaDoNotUse<86, Clauses7, Filters>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ContextualFiltersForWaDoNotUse {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<Clauses7>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<Filters>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Content = super::__mex_shared_shapes::shape_15::Content<86>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Content {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Title = super::__mex_shared_shapes::shape_115::Title<86>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Title {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrimaryAction {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub title: Option<Title>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WaDarkModeMediaDetails =
        super::__mex_shared_shapes::shape_145::WaDarkModeMediaDetails<86>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaDarkModeMediaDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jpeg_thumbnail: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WaLightModeMediaDetails =
        super::__mex_shared_shapes::shape_146::WaLightModeMediaDetails<86>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaLightModeMediaDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jpeg_thumbnail: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creatives {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub accessibility_text_for_image: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub content: Option<Content>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_dismissible: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub primary_action: Option<PrimaryAction>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub title: Option<Title>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_dark_mode_media_details: Option<WaDarkModeMediaDetails>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_light_mode_media_details: Option<WaLightModeMediaDetails>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WaQpContentAttributesDoNotUse =
        super::__mex_shared_shapes::shape_147::WaQpContentAttributesDoNotUse<86>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaQpContentAttributesDoNotUse {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ab_prop_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub client_side_dry_run: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub content_attributes: Option<ContentAttributes>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub contextual_filters_for_wa_do_not_use: Option<ContextualFiltersForWaDoNotUse>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creatives: Option<Vec<Creatives>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub encrypted_logging_data: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_server_force_pass: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub promotion_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub surface_delay_in_seconds: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_qp_content_attributes_do_not_use: Option<Vec<WaQpContentAttributesDoNotUse>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type TimeRange = super::__mex_shared_shapes::shape_114::TimeRange<86>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct TimeRange {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Edges = super::__mex_shared_shapes::shape_27::Edges<86, Node, TimeRange>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub client_ttl_seconds: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_holdout: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub log_eligibility_waterfall: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub priority: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub time_range: Option<TimeRange>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type EligiblePromotions =
        super::__mex_shared_shapes::shape_32::EligiblePromotions<86, Edges>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EligiblePromotions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct QuickPromotionBatchFetchRoot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub eligible_promotions: Option<EligiblePromotions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub surface_nux_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub quick_promotion_batch_fetch_root: Option<Vec<QuickPromotionBatchFetchRoot>>,
    }
}

/// `WAWebMexFetchReachoutTimelockJobQuery` (query).
pub mod fetch_reachout_timelock {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchReachoutTimelockJobQuery";
    pub const DOC_ID: &str = "23983697327930364";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<87>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2FetchAccountReachoutTimelock {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enforcement_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_active: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub time_enforcement_ends: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_fetch_account_reachout_timelock: Option<Xwa2FetchAccountReachoutTimelock>,
    }
}

/// `WAWebMexFetchRecommendedNewslettersJobQuery` (query).
pub mod fetch_recommended_newsletters {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchRecommendedNewslettersJobQuery";
    pub const DOC_ID: &str = "25806748772361516";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["fetch_status_metadata", "input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_codes: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_122::Variables<88, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_status_metadata: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PageInfo = super::__mex_shared_shapes::shape_69::PageInfo<88>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PageInfo {
        #[serde(rename = "endCursor")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_cursor: Option<String>,
        #[serde(rename = "hasNextPage")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub has_next_page: Option<String>,
        #[serde(rename = "hasPreviousPage")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub has_previous_page: Option<String>,
        #[serde(rename = "startCursor")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_cursor: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type State = super::__mex_shared_shapes::shape_105::State<88>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct State {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type StatusMetadata = super::__mex_shared_shapes::shape_108::StatusMetadata<88>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_status_sent_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_status_server_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Description = super::__mex_shared_shapes::shape_26::Description<88>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Name = super::__mex_shared_shapes::shape_60::Name<88>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Name {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Preview = super::__mex_shared_shapes::shape_80::Preview<88>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Preview {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThreadMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invite: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<Name>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub preview: Option<Preview>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subscribers_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub verification: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Result =
        super::__mex_shared_shapes::shape_100::Result<88, State, StatusMetadata, ThreadMetadata>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Result {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<State>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_metadata: Option<StatusMetadata>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thread_metadata: Option<ThreadMetadata>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewslettersRecommended {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub page_info: Option<PageInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub result: Option<Vec<Result>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletters_recommended: Option<Xwa2NewslettersRecommended>,
    }
}

/// `WAWebMexFetchSimilarNewslettersJobQuery` (query).
pub mod fetch_similar_newsletters {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchSimilarNewslettersJobQuery";
    pub const DOC_ID: &str = "26217043484590756";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["fetch_status_metadata", "input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_codes: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_122::Variables<89, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_status_metadata: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type State = super::__mex_shared_shapes::shape_105::State<89>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct State {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_status_server_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Name = super::__mex_shared_shapes::shape_60::Name<89>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Name {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Picture = super::__mex_shared_shapes::shape_77::Picture<89>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThreadMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<Name>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<Picture>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub verification: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Result =
        super::__mex_shared_shapes::shape_100::Result<89, State, StatusMetadata, ThreadMetadata>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Result {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<State>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_metadata: Option<StatusMetadata>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thread_metadata: Option<ThreadMetadata>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewslettersSimilar {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub result: Option<Vec<Result>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletters_similar: Option<Xwa2NewslettersSimilar>,
    }
}

/// `WAWebMexFetchSubgroupSuggestionsJobQuery` (query).
pub mod fetch_subgroup_suggestions {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchSubgroupSuggestionsJobQuery";
    pub const DOC_ID: &str = "23972005349071865";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["group_id", "query_context", "sub_group_hint_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_124::Variables<90>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_context: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sub_group_hint_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creator {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Subject {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<Creator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hidden_group: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_existing_group: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<Subject>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_participants_count: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Edges = super::__mex_shared_shapes::shape_30::Edges<90, Node>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SubGroupSuggestions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupQueryById {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sub_group_suggestions: Option<SubGroupSuggestions>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_94::Response<90, Xwa2GroupQueryById>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_query_by_id: Option<Xwa2GroupQueryById>,
    }
}

/// `WAWebFetchSubscriptionEntryPointsQuery` (query).
pub mod fetch_subscription_entry_points {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebFetchSubscriptionEntryPointsQuery";
    pub const DOC_ID: &str = "28640361858996486";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["subscriptionTypes"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SubscriptionTypes {
        #[serde(rename = "subscriptionType")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subscription_type: Option<String>,
        #[serde(rename = "webEntryPointEligibility")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub web_entry_point_eligibility: Option<String>,
        #[serde(rename = "webEntryPointRedirectionUri")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub web_entry_point_redirection_uri: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "subscriptionTypes")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subscription_types: Option<Vec<SubscriptionTypes>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SubscriptionEntryPoints {
        #[serde(rename = "subscriptionType")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subscription_type: Option<String>,
        #[serde(rename = "webEntryPointEligibility")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub web_entry_point_eligibility: Option<String>,
        #[serde(rename = "webEntryPointRedirectionUri")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub web_entry_point_redirection_uri: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaSubscriptionEntryPoints {
        #[serde(rename = "subscriptionEntryPoints")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subscription_entry_points: Option<Vec<SubscriptionEntryPoints>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(rename = "waSubscriptionEntryPoints")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_subscription_entry_points: Option<WaSubscriptionEntryPoints>,
    }
}

/// `WAWebFetchSubscriptionsQuery` (query).
pub mod fetch_subscriptions {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebFetchSubscriptionsQuery";
    pub const DOC_ID: &str = "29102521762691581";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["data"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Data {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub platform: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_121::Variables<92, Data>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub data: Option<Data>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct FeatureFlags {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expiration_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Subscriptions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_platform_changed: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub tier: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaGetSubscriptions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub feature_flags: Option<Vec<FeatureFlags>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subscriptions: Option<Vec<Subscriptions>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_get_subscriptions: Option<XwaGetSubscriptions>,
    }
}

/// `WAWebMexFetchTextStatusListJobQuery` (query).
pub mod fetch_text_status_list {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexFetchTextStatusListJobQuery";
    pub const DOC_ID: &str = "24072923595647473";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<93>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Emoji {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub content: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2TextStatusList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub emoji: Option<Emoji>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ephemeral_duration_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_update_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_text_status_list: Option<Vec<Xwa2TextStatusList>>,
    }
}

/// `WAWebFetchWassBotListProfilesGQLQuery` (query).
pub mod fetch_wass_bot_list_profiles_gql {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebFetchWassBotListProfilesGQLQuery";
    pub const DOC_ID: &str = "39261984743449137";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<94>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WassAccountListProfiles {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub bot_fbid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub generated_emoji: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hca_entrypoint_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_deprecated: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub profile_pic_full_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub profile_pic_thumb_url: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wass_account_list_profiles: Option<Vec<WassAccountListProfiles>>,
    }
}

/// `WAWebFetchWassBotProfileGQLQuery` (query).
pub mod fetch_wass_bot_profile_gql {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebFetchWassBotProfileGQLQuery";
    pub const DOC_ID: &str = "29031553939815852";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["botFbid", "groupJid"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "botFbid")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub bot_fbid: Option<String>,
        #[serde(rename = "groupJid")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_jid: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Group {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub blocking: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Tos {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group: Option<Vec<Group>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct GetWassAccountProfile {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub generated_emoji: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hca_entrypoint_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_deprecated: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub profile_pic_full_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub profile_pic_thumb_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub tos: Option<Tos>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub get_wass_account_profile: Option<GetWassAccountProfile>,
    }
}

/// `WAWebGetAccessTokenFromOIDCCodeMutation` (mutation).
pub mod get_access_token_from_oidc_code {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebGetAccessTokenFromOIDCCodeMutation";
    pub const DOC_ID: &str = "25278212845117908";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["code", "state"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbWaBizGetTokenFromOidcCode {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub access_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fb_user_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_wa_biz_get_token_from_oidc_code: Option<XfbWaBizGetTokenFromOidcCode>,
    }
}

/// `WAWebGetAccountNonceMutation` (mutation).
pub mod get_account_nonce {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebGetAccountNonceMutation";
    pub const DOC_ID: &str = "25091178200467555";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Identifier {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub scope: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub identifier: Option<Identifier>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<97, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Detail {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub nonce: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<Request>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbWaBizAccountNonce {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub detail: Option<Detail>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_wa_biz_account_nonce: Option<XfbWaBizAccountNonce>,
    }
}

/// `WAWebMexGetDsbInfoJobMutation` (mutation).
pub mod get_dsb_info {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexGetDsbInfoJobMutation";
    pub const DOC_ID: &str = "9982897848413251";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entity_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<98, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GetDsbInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reference_number: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_get_dsb_info: Option<Xwa2GetDsbInfo>,
    }
}

/// `WAWebGetFBAccountPagesQuery` (query).
pub mod get_fb_account_pages {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebGetFBAccountPagesQuery";
    pub const DOC_ID: &str = "24564518546541529";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["userId"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "userId")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub user_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ProfilePicture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Nodes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub permitted_tasks: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub profile_picture: Option<ProfilePicture>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct FacebookPages {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub nodes: Option<Vec<Nodes>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct User {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub facebook_pages: Option<FacebookPages>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub user: Option<User>,
    }
}

/// `WAWebGetNumbersForBrandIdsJobQuery` (query).
pub mod get_numbers_for_brand_ids {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebGetNumbersForBrandIdsJobQuery";
    pub const DOC_ID: &str = "28724500483870087";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub brand_ids: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid_based_response: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<100, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct BrandIdsData {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub brand_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lids: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_numbers: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaGetNumbersForBrandIds {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub brand_ids_data: Option<Vec<BrandIdsData>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_get_numbers_for_brand_ids: Option<XwaGetNumbersForBrandIds>,
    }
}

/// `WAWebMexGetPrivacyListsQuery` (query).
pub mod get_privacy_lists {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexGetPrivacyListsQuery";
    pub const DOC_ID: &str = "26806428515612550";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyContactListType {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub category: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub dhash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct QueryInput {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_contact_list_type: Option<PrivacyContactListType>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Input = super::__mex_shared_shapes::shape_46::Input<101, QueryInput>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_input: Option<Vec<QueryInput>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<101, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type UsernameInfo = super::__mex_shared_shapes::shape_118::UsernameInfo<101>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct UsernameInfo {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Contacts {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyContactList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub contacts: Option<Vec<Contacts>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub dhash: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2FetchWaUsers {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_contact_list: Option<PrivacyContactList>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_93::Response<101, Xwa2FetchWaUsers>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_fetch_wa_users: Option<Vec<Xwa2FetchWaUsers>>,
    }
}

/// `WAWebMexGetPrivacySettingsQuery` (query).
pub mod get_privacy_settings {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexGetPrivacySettingsQuery";
    pub const DOC_ID: &str = "29205276772462415";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct QueryInput {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_features: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Input = super::__mex_shared_shapes::shape_46::Input<102, QueryInput>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_input: Option<Vec<QueryInput>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<102, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Settings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub feature: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub setting: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacySettings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub settings: Option<Vec<Settings>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2FetchWaUsers {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_settings: Option<PrivacySettings>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_93::Response<102, Xwa2FetchWaUsers>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_fetch_wa_users: Option<Vec<Xwa2FetchWaUsers>>,
    }
}

/// `WAWebMexGetUsernameJobQuery` (query).
pub mod get_username {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexGetUsernameJobQuery";
    pub const DOC_ID: &str = "25347099718279209";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<103>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct UsernameInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pin: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2UsernameGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_username_get: Option<Xwa2UsernameGet>,
    }
}

/// `WAWebGetWAAEligibilityQuery` (query).
pub mod get_waa_eligibility {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebGetWAAEligibilityQuery";
    pub const DOC_ID: &str = "24346676171620002";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Input = super::__mex_shared_shapes::shape_43::Input<104>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub flow_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<104, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EvalWaAdAccountEligibilityRules {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub eligibility_result: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub eval_wa_ad_account_eligibility_rules: Option<EvalWaAdAccountEligibilityRules>,
    }
}

/// `WAWebMexGetWoasAgeSignalQuery` (query).
pub mod get_woas_age_signal {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexGetWoasAgeSignalQuery";
    pub const DOC_ID: &str = "38845990424986108";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct QueryInput {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Input = super::__mex_shared_shapes::shape_46::Input<105, QueryInput>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_input: Option<Vec<QueryInput>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<105, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Assets {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ttl_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AgeCollectionInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub assets: Option<Vec<Assets>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2FetchWaUsers {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub age_collection_info: Option<AgeCollectionInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_93::Response<105, Xwa2FetchWaUsers>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_fetch_wa_users: Option<Vec<Xwa2FetchWaUsers>>,
    }
}

/// `WAWebGraphQLProductCatalogGetPublicKeyJobQuery` (query).
pub mod graph_ql_product_catalog_get_public_key {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebGraphQLProductCatalogGetPublicKeyJobQuery";
    pub const DOC_ID: &str = "WAWebGraphQLProductCatalogGetPublicKeyJobQuery";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["request"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PublicKey {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub biz_jid: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub public_key: Option<PublicKey>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_139::Variables<106, Request>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<Request>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PublicKeyWithSignature {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub public_key_pem: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub public_key_signature: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaProductCatalogGetPublicKey {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub public_key_certificate_pem: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub public_key_with_signature: Option<PublicKeyWithSignature>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_product_catalog_get_public_key: Option<XwaProductCatalogGetPublicKey>,
    }
}

/// `WAWebGraphQLVerifyPostcodeJobQuery` (query).
pub mod graph_ql_verify_postcode {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebGraphQLVerifyPostcodeJobQuery";
    pub const DOC_ID: &str = "WAWebGraphQLVerifyPostcodeJobQuery";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["request"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VerifyPostcode {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub biz_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_connection_encrypted_info: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub verify_postcode: Option<VerifyPostcode>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_139::Variables<107, Request>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<Request>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PostcodeVerificationResult {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub encrypted_location_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub result_code: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaProductCatalogGetVerifyPostcode {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub postcode_verification_result: Option<PostcodeVerificationResult>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_product_catalog_get_verify_postcode: Option<XwaProductCatalogGetVerifyPostcode>,
    }
}

/// `WAWebMexGroupStoreAndSendInviteSmsJobMutation` (mutation).
pub mod group_store_and_send_invite_sms {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexGroupStoreAndSendInviteSmsJobMutation";
    pub const DOC_ID: &str = "29313771494886407";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participants {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participant: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_sent_sms: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entry_point: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants: Option<Vec<Participants>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<108, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ParticipantResponses {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_sent: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupStoreAndSendInvitesSms {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participant_responses: Option<Vec<ParticipantResponses>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_store_and_send_invites_sms: Option<Xwa2GroupStoreAndSendInvitesSms>,
    }
}

/// `WAWebMexGroupStoreInviteSmsJobMutation` (mutation).
pub mod group_store_invite_sms {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexGroupStoreInviteSmsJobMutation";
    pub const DOC_ID: &str = "26810859745268181";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub partcipants: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<109, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ParticipantResponses {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_code: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupStoreInvitesSms {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participant_responses: Option<Vec<ParticipantResponses>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_store_invites_sms: Option<Xwa2GroupStoreInvitesSms>,
    }
}

/// `WAWebGroupSuspensionAppealMutation` (mutation).
pub mod group_suspension_appeal {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebGroupSuspensionAppealMutation";
    pub const DOC_ID: &str = "25946115325088226";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub debug_info: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_jid: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<110, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaCreateGroupSuspensionAppeal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub appeal_creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub response_code: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_create_group_suspension_appeal: Option<WaCreateGroupSuspensionAppeal>,
    }
}

/// `WAWebMexIntegrityChallengeResponseMutation` (mutation).
pub mod integrity_challenge_response {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexIntegrityChallengeResponseMutation";
    pub const DOC_ID: &str = "26230331493320650";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PasskeyResponse {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub prf_available: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub signed_challenge: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub challenge_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub passkey_response: Option<PasskeyResponse>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<111, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2SubmitIntegrityChallengeResponse {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_submit_integrity_challenge_response: Option<Xwa2SubmitIntegrityChallengeResponse>,
    }
}

/// `WAWebMexJoinNewsletterJobMutation` (mutation).
pub mod join_newsletter {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexJoinNewsletterJobMutation";
    pub const DOC_ID: &str = "24404358912487870";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["newsletter_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_131::Variables<112>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type State = super::__mex_shared_shapes::shape_105::State<112>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct State {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterJoinV2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<State>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_join_v2: Option<Xwa2NewsletterJoinV2>,
    }
}

/// `WAWebMexLeaveNewsletterJobMutation` (mutation).
pub mod leave_newsletter {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexLeaveNewsletterJobMutation";
    pub const DOC_ID: &str = "9767147403369991";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["newsletter_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_131::Variables<113>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type State = super::__mex_shared_shapes::shape_105::State<113>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct State {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterLeaveV2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<State>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_leave_v2: Option<Xwa2NewsletterLeaveV2>,
    }
}

/// `WAWebMexLidChangeNotificationQuery` (query).
pub mod lid_change_notification {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexLidChangeNotificationQuery";
    pub const DOC_ID: &str = "9892367127524985";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<114>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NotifyLidChange {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub new: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub old: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_notify_lid_change: Option<Xwa2NotifyLidChange>,
    }
}

/// `WAWebMexLogNewsletterExposuresJobMutation` (mutation).
pub mod log_newsletter_exposures {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexLogNewsletterExposuresJobMutation";
    pub const DOC_ID: &str = "25260800823586918";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Exposures {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub capability: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub exposures: Option<Vec<Exposures>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<115, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterLogExposures {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_log_exposures: Option<Xwa2NewsletterLogExposures>,
    }
}

/// `WAWebMexLogServerSentInviteIntentJobMutation` (mutation).
pub mod log_server_sent_invite_intent {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexLogServerSentInviteIntentJobMutation";
    pub const DOC_ID: &str = "28486062674347663";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entry_point: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub receiver: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<116, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_growth_log_server_sent_invite_intent: Option<String>,
    }
}

/// `WAWebNativeMLModelQuery` (query).
pub mod native_ml_model {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebNativeMLModelQuery";
    pub const DOC_ID: &str = "32743078615336512";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["client_capability_metadata", "model_request_metadatas"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub client_capability_metadata: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub model_request_metadatas: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Assets {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub asset_handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub asset_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cache_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub compression_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filesize_bytes: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub md5_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub source_content_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Properties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Models {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub assets: Option<Vec<Assets>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub properties: Option<Vec<Properties>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub version: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AimModelBatchedManifest {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub asset_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entry_point: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub model_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub models: Option<Vec<Models>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_details: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub aim_model_batched_manifest: Option<AimModelBatchedManifest>,
    }
}

/// `WAWebMexNewsletterAddPaidPartnershipLabelJobMutation` (mutation).
pub mod newsletter_add_paid_partnership_label {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexNewsletterAddPaidPartnershipLabelJobMutation";
    pub const DOC_ID: &str = "26102375079404865";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["message_type", "newsletter_id", "server_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_130::Variables<118>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterLabelPaidPartnership {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_label_paid_partnership: Option<Xwa2NewsletterLabelPaidPartnership>,
    }
}

/// `WAWebMexNewsletterLabelAiContentJobMutation` (mutation).
pub mod newsletter_label_ai_content {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexNewsletterLabelAiContentJobMutation";
    pub const DOC_ID: &str = "27909718265289596";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["message_type", "newsletter_id", "server_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_130::Variables<119>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterLabelAiContent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_label_ai_content: Option<Xwa2NewsletterLabelAiContent>,
    }
}

/// `WAWebMexNewsletterPinMessagesJobMutation` (mutation).
pub mod newsletter_pin_messages {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexNewsletterPinMessagesJobMutation";
    pub const DOC_ID: &str = "27165709459706559";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input", "newsletter_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Input = super::__mex_shared_shapes::shape_45::Input<120>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message_ids: Option<Vec<String>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_128::Variables<120, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PinnedMessages = super::__mex_shared_shapes::shape_79::PinnedMessages<120>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PinnedMessages {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expiry_ts: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ThreadMetadata =
        super::__mex_shared_shapes::shape_112::ThreadMetadata<120, PinnedMessages>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThreadMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pinned_messages: Option<Vec<PinnedMessages>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterPinMessages {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thread_metadata: Option<ThreadMetadata>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_pin_messages: Option<Xwa2NewsletterPinMessages>,
    }
}

/// `WAWebMexNewsletterQuestionResponseStateUpdateJobMutation` (mutation).
pub mod newsletter_question_response_state_update {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexNewsletterQuestionResponseStateUpdateJobMutation";
    pub const DOC_ID: &str = "24636260219323456";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] =
        &["newsletter_id", "response_server_id", "server_id", "state"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub response_server_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterQuestionResponseStateUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_question_response_state_update:
            Option<Xwa2NewsletterQuestionResponseStateUpdate>,
    }
}

/// `WAWebMexNewsletterUnpinMessagesJobMutation` (mutation).
pub mod newsletter_unpin_messages {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexNewsletterUnpinMessagesJobMutation";
    pub const DOC_ID: &str = "28007176042216937";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input", "newsletter_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Input = super::__mex_shared_shapes::shape_45::Input<122>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message_ids: Option<Vec<String>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_128::Variables<122, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PinnedMessages = super::__mex_shared_shapes::shape_79::PinnedMessages<122>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PinnedMessages {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expiry_ts: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ThreadMetadata =
        super::__mex_shared_shapes::shape_112::ThreadMetadata<122, PinnedMessages>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThreadMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pinned_messages: Option<Vec<PinnedMessages>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterUnpinMessages {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thread_metadata: Option<ThreadMetadata>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_unpin_messages: Option<Xwa2NewsletterUnpinMessages>,
    }
}

/// `WAWebOrgAdminGraphQLAddChannelMutation` (mutation).
pub mod org_admin_graph_ql_add_channel {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLAddChannelMutation";
    pub const DOC_ID: &str = "28447256928278589";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["channelID", "orgID"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_120::Variables<123>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "channelID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub channel_id: Option<String>,
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Picture = super::__mex_shared_shapes::shape_78::Picture<123>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Channel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_timestamp_s: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub follower_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invite_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<Picture>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgManagedChannelAdd {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub channel: Option<Channel>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_managed_channel_add: Option<XwaOrgManagedChannelAdd>,
    }
}

/// `WAWebOrgAdminGraphQLAddGroupMutation` (mutation).
pub mod org_admin_graph_ql_add_group {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLAddGroupMutation";
    pub const DOC_ID: &str = "28671827069172109";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["gid", "orgID"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_123::Variables<124>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub gid: Option<String>,
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Group {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_timestamp_s: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub gid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participant_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgManagedGroupAdd {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group: Option<Group>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_managed_group_add: Option<XwaOrgManagedGroupAdd>,
    }
}

/// `WAWebOrgAdminGraphQLAdminRosterQuery` (query).
pub mod org_admin_graph_ql_admin_roster {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLAdminRosterQuery";
    pub const DOC_ID: &str = "29083233177980933";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["orgID"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_135::Variables<125>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Entries {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub email_address: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invite_expiry: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub secondary_member_tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AdminRoster {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entries: Option<Vec<Entries>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_truncated: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub version: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OrgInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub admin_roster: Option<AdminRoster>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub secondary_member_tag_name: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type XwaOrgGet = super::__mex_shared_shapes::shape_154::XwaOrgGet<125, OrgInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_info: Option<OrgInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_99::Response<125, XwaOrgGet>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_get: Option<XwaOrgGet>,
    }
}

/// `WAWebOrgAdminGraphQLApplyAdminRosterChangesMutation` (mutation).
pub mod org_admin_graph_ql_apply_admin_roster_changes {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLApplyAdminRosterChangesMutation";
    pub const DOC_ID: &str = "40256649857252491";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub adds: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub changes: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expected_version: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<126, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct InvalidChange {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub index: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub kind: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgAdminRosterApplyChanges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub added_entry_ids: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invalid_change: Option<InvalidChange>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub version: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_admin_roster_apply_changes: Option<XwaOrgAdminRosterApplyChanges>,
    }
}

/// `WAWebOrgAdminGraphQLDirectoryPageQuery` (query).
pub mod org_admin_graph_ql_directory_page {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLDirectoryPageQuery";
    pub const DOC_ID: &str = "29733500879600698";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["first", "orgID"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub first: Option<String>,
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Nodes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_last_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PageInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub has_next_page: Option<bool>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Members {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub nodes: Option<Vec<Nodes>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub page_info: Option<PageInfo>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OrgInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub members: Option<Members>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_member_updated_ts_usec: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type XwaOrgGet = super::__mex_shared_shapes::shape_154::XwaOrgGet<127, OrgInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_info: Option<OrgInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_99::Response<127, XwaOrgGet>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_get: Option<XwaOrgGet>,
    }
}

/// `WAWebOrgAdminGraphQLEventRsvpCountsQuery` (query).
pub mod org_admin_graph_ql_event_rsvp_counts {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLEventRsvpCountsQuery";
    pub const DOC_ID: &str = "30041328192122316";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["eventID"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "eventID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub event_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CountByRsvpStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub going: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub maybe: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub no_response: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareInvitation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count_by_rsvp_status: Option<CountByRsvpStatus>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaEventGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_invitation: Option<PrivacyAwareInvitation>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_98::Response<128, XwaEventGet>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_event_get: Option<XwaEventGet>,
    }
}

/// `WAWebOrgAdminGraphQLGroupQuery` (query).
pub mod org_admin_graph_ql_group {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLGroupQuery";
    pub const DOC_ID: &str = "28395729336786789";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["gid", "orgID"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_123::Variables<129>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub gid: Option<String>,
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Participants = super::__mex_shared_shapes::shape_75::Participants<129>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participants {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Picture = super::__mex_shared_shapes::shape_78::Picture<129>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ManagedGroup {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_timestamp_s: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub gid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participant_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants: Option<Vec<Participants>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<Picture>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub roster_partial: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OrgInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub managed_group: Option<ManagedGroup>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type XwaOrgGet = super::__mex_shared_shapes::shape_154::XwaOrgGet<129, OrgInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_info: Option<OrgInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_99::Response<129, XwaOrgGet>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_get: Option<XwaOrgGet>,
    }
}

/// `WAWebOrgAdminGraphQLInviteMembersMutation` (mutation).
pub mod org_admin_graph_ql_invite_members {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLInviteMembersMutation";
    pub const DOC_ID: &str = "28796979909930872";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["orgID", "resend", "rosterEntryIDs"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Resend {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub icon_blob: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag_options: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub secondary_member_tag_name: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub resend: Option<Resend>,
        #[serde(rename = "rosterEntryIDs")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub roster_entry_i_ds: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgInviteMembers {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_invite_members: Option<XwaOrgInviteMembers>,
    }
}

/// `WAWebOrgAdminGraphQLLeaveMutation` (mutation).
pub mod org_admin_graph_ql_leave {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLLeaveMutation";
    pub const DOC_ID: &str = "29001080236228055";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["orgID"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_135::Variables<131>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgLeave {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_leave: Option<XwaOrgLeave>,
    }
}

/// `WAWebOrgAdminGraphQLManagedChannelAdminsQuery` (query).
pub mod org_admin_graph_ql_managed_channel_admins {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLManagedChannelAdminsQuery";
    pub const DOC_ID: &str = "29593944580197266";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["channelID", "orgID"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_120::Variables<132>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "channelID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub channel_id: Option<String>,
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Members {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Admins {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub members: Option<Vec<Members>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub outside_organization_count: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ManagedChannel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub admins: Option<Admins>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OrgInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub managed_channel: Option<ManagedChannel>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type XwaOrgGet = super::__mex_shared_shapes::shape_154::XwaOrgGet<132, OrgInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_info: Option<OrgInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_99::Response<132, XwaOrgGet>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_get: Option<XwaOrgGet>,
    }
}

/// `WAWebOrgAdminGraphQLManagedChannelsQuery` (query).
pub mod org_admin_graph_ql_managed_channels {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLManagedChannelsQuery";
    pub const DOC_ID: &str = "39052330251080657";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["orgID"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_135::Variables<133>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Picture = super::__mex_shared_shapes::shape_78::Picture<133>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Nodes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_timestamp_s: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub follower_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invite_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<Picture>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ManagedChannels {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub nodes: Option<Vec<Nodes>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OrgInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub managed_channels: Option<ManagedChannels>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type XwaOrgGet = super::__mex_shared_shapes::shape_154::XwaOrgGet<133, OrgInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_info: Option<OrgInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_99::Response<133, XwaOrgGet>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_get: Option<XwaOrgGet>,
    }
}

/// `WAWebOrgAdminGraphQLManagedEventsQuery` (query).
pub mod org_admin_graph_ql_managed_events {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLManagedEventsQuery";
    pub const DOC_ID: &str = "39566074213037984";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["orgID"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_135::Variables<134>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Nodes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_timestamp_s: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_timestamp_s: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ManagedEvents {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub nodes: Option<Vec<Nodes>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OrgInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub managed_events: Option<ManagedEvents>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type XwaOrgGet = super::__mex_shared_shapes::shape_154::XwaOrgGet<134, OrgInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_info: Option<OrgInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_99::Response<134, XwaOrgGet>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_get: Option<XwaOrgGet>,
    }
}

/// `WAWebOrgAdminGraphQLManagedGroupsQuery` (query).
pub mod org_admin_graph_ql_managed_groups {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLManagedGroupsQuery";
    pub const DOC_ID: &str = "28885446151060025";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["orgID"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_135::Variables<135>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Participants = super::__mex_shared_shapes::shape_75::Participants<135>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participants {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Nodes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_timestamp_s: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub gid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participant_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants: Option<Vec<Participants>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub roster_partial: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ManagedGroups {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub nodes: Option<Vec<Nodes>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OrgInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub managed_groups: Option<ManagedGroups>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type XwaOrgGet = super::__mex_shared_shapes::shape_154::XwaOrgGet<135, OrgInfo>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_info: Option<OrgInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_99::Response<135, XwaOrgGet>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_get: Option<XwaOrgGet>,
    }
}

/// `WAWebOrgAdminGraphQLMemberSearchQuery` (query).
pub mod org_admin_graph_ql_member_search {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLMemberSearchQuery";
    pub const DOC_ID: &str = "29953677947553394";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["after", "first", "memberTag", "orgID", "query"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct MemberTag {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub icon_blob: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag_options: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub secondary_member_tag_name: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub after: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub first: Option<String>,
        #[serde(rename = "memberTag")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag: Option<MemberTag>,
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Member {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_last_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Nodes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member: Option<Member>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PageInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_cursor: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub has_next_page: Option<bool>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgMemberSearch {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub nodes: Option<Vec<Nodes>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub page_info: Option<PageInfo>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_member_search: Option<XwaOrgMemberSearch>,
    }
}

/// `WAWebOrgAdminGraphQLOrgsQuery` (query).
pub mod org_admin_graph_ql_orgs {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLOrgsQuery";
    pub const DOC_ID: &str = "28528010626842072";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<137>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[cfg(all(debug_assertions, not(doc)))]
    pub type IconLarge = super::__mex_shared_shapes::shape_37::IconLarge<137>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct IconLarge {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type IconSmall = super::__mex_shared_shapes::shape_38::IconSmall<137>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct IconSmall {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Members = super::__mex_shared_shapes::shape_57::Members<137>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Members {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Orgs {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub icon_large: Option<IconLarge>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub icon_small: Option<IconSmall>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_member_directory_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag_options: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub members: Option<Members>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_member_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub viewer_role: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub orgs: Option<Vec<Orgs>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_list: Option<XwaOrgList>,
    }
}

/// `WAWebOrgAdminGraphQLRemoveMemberMutation` (mutation).
pub mod org_admin_graph_ql_remove_member {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLRemoveMemberMutation";
    pub const DOC_ID: &str = "28986698047634303";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<138, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Members = super::__mex_shared_shapes::shape_57::Members<138>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Members {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Org = super::__mex_shared_shapes::shape_67::Org<138, Members>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Org {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub members: Option<Members>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgMemberRemove {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org: Option<Org>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_member_remove: Option<XwaOrgMemberRemove>,
    }
}

/// `WAWebOrgAdminGraphQLSendManagedGroupEmailInvitesMutation` (mutation).
pub mod org_admin_graph_ql_send_managed_group_email_invites {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLSendManagedGroupEmailInvitesMutation";
    pub const DOC_ID: &str = "29088707084112709";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["gid", "orgID", "rosterEntryIDs", "utmCampaign"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct RosterEntryIDs {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub icon_blob: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag_options: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub secondary_member_tag_name: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub gid: Option<String>,
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
        #[serde(rename = "rosterEntryIDs")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub roster_entry_i_ds: Option<RosterEntryIDs>,
        #[serde(rename = "utmCampaign")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub utm_campaign: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Results {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgManagedGroupSendEmailInvites {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub results: Option<Vec<Results>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_managed_group_send_email_invites: Option<XwaOrgManagedGroupSendEmailInvites>,
    }
}

/// `WAWebOrgAdminGraphQLSetMemberRoleMutation` (mutation).
pub mod org_admin_graph_ql_set_member_role {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLSetMemberRoleMutation";
    pub const DOC_ID: &str = "28722796247384351";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Role {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub icon_blob: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag_options: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub secondary_member_tag_name: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<Role>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<140, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Members = super::__mex_shared_shapes::shape_57::Members<140>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Members {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Org = super::__mex_shared_shapes::shape_67::Org<140, Members>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Org {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub members: Option<Members>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgMemberSetRole {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org: Option<Org>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_member_set_role: Option<XwaOrgMemberSetRole>,
    }
}

/// `WAWebOrgAdminGraphQLSubmitBulkGroupRequestMutation` (mutation).
pub mod org_admin_graph_ql_submit_bulk_group_request {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLSubmitBulkGroupRequestMutation";
    pub const DOC_ID: &str = "27966707869675123";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["createGroupsPlan", "operation", "orgID"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CreateGroupsPlan {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub announcement: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locked: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_add_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participant_roster_entry_ids: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "createGroupsPlan")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub create_groups_plan: Option<Vec<CreateGroupsPlan>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub operation: Option<String>,
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgBulkGroupRequestSubmit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invalid_group_index: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_bulk_group_request_submit: Option<XwaOrgBulkGroupRequestSubmit>,
    }
}

/// `WAWebOrgAdminGraphQLUpdateOrgMutation` (mutation).
pub mod org_admin_graph_ql_update_org {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebOrgAdminGraphQLUpdateOrgMutation";
    pub const DOC_ID: &str = "26730170143346991";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub icon_blob: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag_options: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub secondary_member_tag_name: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<142, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type IconLarge = super::__mex_shared_shapes::shape_37::IconLarge<142>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct IconLarge {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type IconSmall = super::__mex_shared_shapes::shape_38::IconSmall<142>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct IconSmall {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Members = super::__mex_shared_shapes::shape_57::Members<142>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Members {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Org {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub icon_large: Option<IconLarge>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub icon_small: Option<IconSmall>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_member_directory_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag_options: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub members: Option<Members>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_member_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub viewer_role: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org: Option<Org>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_update: Option<XwaOrgUpdate>,
    }
}

/// `WAWebMexOrgMemberUpdateNotificationHandlerQuery` (query).
pub mod org_member_update_notification_handler {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexOrgMemberUpdateNotificationHandlerQuery";
    pub const DOC_ID: &str = "29436659042625391";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<143>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Members {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_last_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_action: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NotifyOrgOnMemberUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub members: Option<Vec<Members>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_member_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phash: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_notify_org_on_member_update: Option<Xwa2NotifyOrgOnMemberUpdate>,
    }
}

/// `WAWebMexPaymentsPasskeyHasCredentialJobQuery` (query).
pub mod payments_passkey_has_credential {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexPaymentsPasskeyHasCredentialJobQuery";
    pub const DOC_ID: &str = "36878915648418618";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<144>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2PaymentsPasskeyHasCredential {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub has_passkey: Option<bool>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_payments_passkey_has_credential: Option<Xwa2PaymentsPasskeyHasCredential>,
    }
}

/// `WAWebQueryCatalogQuery` (query).
pub mod query_catalog {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebQueryCatalogQuery";
    pub const DOC_ID: &str = "29516483177936279";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["request"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ProductCatalog {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub after: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub allow_shop_source: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub catalog_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_connection_encrypted_info: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_info_fields: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_thumbnail_height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_thumbnail_width: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub width: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_catalog: Option<ProductCatalog>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_139::Variables<145, Request>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<Request>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Paging {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub after: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub before: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ImporterAddress = super::__mex_shared_shapes::shape_40::ImporterAddress<145>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ImporterAddress {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub city: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub postal_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub region: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub street1: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub street2: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ComplianceInfo =
        super::__mex_shared_shapes::shape_14::ComplianceInfo<145, ImporterAddress>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ComplianceInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_code_origin: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub importer_address: Option<ImporterAddress>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub importer_name: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Images = super::__mex_shared_shapes::shape_39::Images<145>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Images {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_image_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_image_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Videos = super::__mex_shared_shapes::shape_142::Videos<145>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Videos {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_video_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thumbnail_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Media = super::__mex_shared_shapes::shape_56::Media<145, Images, Videos>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Media {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub images: Option<Vec<Images>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub videos: Option<Vec<Videos>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type SalePrice = super::__mex_shared_shapes::shape_102::SalePrice<145>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SalePrice {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_date: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_date: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type StatusInfo = super::__mex_shared_shapes::shape_106::StatusInfo<145>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub can_appeal: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Options = super::__mex_shared_shapes::shape_65::Options<145>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Options {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Listing = super::__mex_shared_shapes::shape_52::Listing<145, Options>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Listing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_available: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub options: Option<Vec<Options>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Availability = super::__mex_shared_shapes::shape_3::Availability<145, Listing>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Availability {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub listing: Option<Vec<Listing>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ListingDetails = super::__mex_shared_shapes::shape_53::ListingDetails<145>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ListingDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lowest_price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub multi_price: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type OriginalDimensions = super::__mex_shared_shapes::shape_68::OriginalDimensions<145>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OriginalDimensions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub width: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ThumbnailMedia =
        super::__mex_shared_shapes::shape_113::ThumbnailMedia<145, OriginalDimensions>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThumbnailMedia {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_dimensions: Option<OriginalDimensions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_image_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_image_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Options2 = super::__mex_shared_shapes::shape_66::Options2<145, ThumbnailMedia>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Options2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thumbnail_media: Option<ThumbnailMedia>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Types = super::__mex_shared_shapes::shape_117::Types<145, Options2>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Types {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub options: Option<Vec<Options2>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type VariantProperties = super::__mex_shared_shapes::shape_141::VariantProperties<145>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantProperties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type VariantInfo = super::__mex_shared_shapes::shape_140::VariantInfo<
        145,
        Availability,
        ListingDetails,
        Types,
        VariantProperties,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub availability: Option<Availability>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub listing_details: Option<ListingDetails>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub types: Option<Vec<Types>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_properties: Option<Vec<VariantProperties>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Products = super::__mex_shared_shapes::shape_83::Products<
        145,
        ComplianceInfo,
        Media,
        SalePrice,
        StatusInfo,
        VariantInfo,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Products {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub belongs_to: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub compliance_category: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub compliance_info: Option<ComplianceInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub currency: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_hidden: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_sanctioned: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_available: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub media: Option<Media>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_availability: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub retailer_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sale_price: Option<SalePrice>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub shimmed_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_info: Option<StatusInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_info: Option<VariantInfo>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ProductCatalog2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub paging: Option<Paging>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub products: Option<Vec<Products>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaProductCatalogGetProductCatalog {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_catalog: Option<ProductCatalog2>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_product_catalog_get_product_catalog: Option<XwaProductCatalogGetProductCatalog>,
    }
}

/// `WAWebQueryCatalogHasCategoriesQuery` (query).
pub mod query_catalog_has_categories {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebQueryCatalogHasCategoriesQuery";
    pub const DOC_ID: &str = "29139727815639514";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["request"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Categories {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub biz_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub catalog_session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_connection_encrypted_info: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub image_dimensions: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub categories: Option<Categories>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_139::Variables<146, Request>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<Request>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Categories2 {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaProductCatalogGetCategories {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub categories: Option<Vec<Categories2>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_product_catalog_get_categories: Option<XwaProductCatalogGetCategories>,
    }
}

/// `WAWebQueryCatalogProductQuery` (query).
pub mod query_catalog_product {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebQueryCatalogProductQuery";
    pub const DOC_ID: &str = "28846496438335971";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["request"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Product {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_connection_encrypted_info: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_compliance_info: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_info_fields: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_thumbnail_height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_thumbnail_width: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub width: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product: Option<Product>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_139::Variables<147, Request>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<Request>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ImporterAddress = super::__mex_shared_shapes::shape_40::ImporterAddress<147>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ImporterAddress {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub city: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub postal_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub region: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub street1: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub street2: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ComplianceInfo =
        super::__mex_shared_shapes::shape_14::ComplianceInfo<147, ImporterAddress>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ComplianceInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_code_origin: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub importer_address: Option<ImporterAddress>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub importer_name: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Images = super::__mex_shared_shapes::shape_39::Images<147>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Images {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_image_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_image_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Videos = super::__mex_shared_shapes::shape_142::Videos<147>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Videos {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_video_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thumbnail_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Media = super::__mex_shared_shapes::shape_56::Media<147, Images, Videos>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Media {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub images: Option<Vec<Images>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub videos: Option<Vec<Videos>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type SalePrice = super::__mex_shared_shapes::shape_102::SalePrice<147>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SalePrice {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_date: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_date: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type StatusInfo = super::__mex_shared_shapes::shape_106::StatusInfo<147>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub can_appeal: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Options = super::__mex_shared_shapes::shape_65::Options<147>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Options {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Listing = super::__mex_shared_shapes::shape_52::Listing<147, Options>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Listing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_available: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub options: Option<Vec<Options>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Availability = super::__mex_shared_shapes::shape_3::Availability<147, Listing>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Availability {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub listing: Option<Vec<Listing>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ListingDetails = super::__mex_shared_shapes::shape_53::ListingDetails<147>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ListingDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lowest_price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub multi_price: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type OriginalDimensions = super::__mex_shared_shapes::shape_68::OriginalDimensions<147>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OriginalDimensions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub width: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ThumbnailMedia =
        super::__mex_shared_shapes::shape_113::ThumbnailMedia<147, OriginalDimensions>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThumbnailMedia {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_dimensions: Option<OriginalDimensions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_image_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_image_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Options2 = super::__mex_shared_shapes::shape_66::Options2<147, ThumbnailMedia>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Options2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thumbnail_media: Option<ThumbnailMedia>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Types = super::__mex_shared_shapes::shape_117::Types<147, Options2>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Types {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub options: Option<Vec<Options2>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type VariantProperties = super::__mex_shared_shapes::shape_141::VariantProperties<147>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantProperties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type VariantInfo = super::__mex_shared_shapes::shape_140::VariantInfo<
        147,
        Availability,
        ListingDetails,
        Types,
        VariantProperties,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub availability: Option<Availability>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub listing_details: Option<ListingDetails>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub types: Option<Vec<Types>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_properties: Option<Vec<VariantProperties>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Product2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub belongs_to: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub compliance_category: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub compliance_info: Option<ComplianceInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub currency: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_hidden: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_sanctioned: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_available: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub media: Option<Media>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_availability: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub retailer_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sale_price: Option<SalePrice>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub shimmed_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_info: Option<StatusInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_info: Option<VariantInfo>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ProductCatalog {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product: Option<Product2>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaProductCatalogGetProduct {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_catalog: Option<ProductCatalog>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_product_catalog_get_product: Option<XwaProductCatalogGetProduct>,
    }
}

/// `WAWebQueryProductCollectionsQuery` (query).
pub mod query_product_collections {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebQueryProductCollectionsQuery";
    pub const DOC_ID: &str = "29398139243143451";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["request"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Collections {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub after: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub biz_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub collection_limit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_connection_encrypted_info: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub item_limit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_info_fields: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_thumbnail_height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_thumbnail_width: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub width: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub collections: Option<Collections>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_139::Variables<148, Request>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<Request>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ImporterAddress = super::__mex_shared_shapes::shape_40::ImporterAddress<148>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ImporterAddress {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub city: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub postal_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub region: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub street1: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub street2: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ComplianceInfo =
        super::__mex_shared_shapes::shape_14::ComplianceInfo<148, ImporterAddress>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ComplianceInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_code_origin: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub importer_address: Option<ImporterAddress>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub importer_name: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Images = super::__mex_shared_shapes::shape_39::Images<148>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Images {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_image_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_image_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Videos = super::__mex_shared_shapes::shape_142::Videos<148>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Videos {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_video_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thumbnail_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Media = super::__mex_shared_shapes::shape_56::Media<148, Images, Videos>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Media {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub images: Option<Vec<Images>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub videos: Option<Vec<Videos>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type SalePrice = super::__mex_shared_shapes::shape_102::SalePrice<148>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SalePrice {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_date: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_date: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type StatusInfo = super::__mex_shared_shapes::shape_106::StatusInfo<148>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub can_appeal: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Options = super::__mex_shared_shapes::shape_65::Options<148>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Options {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Listing = super::__mex_shared_shapes::shape_52::Listing<148, Options>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Listing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_available: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub options: Option<Vec<Options>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Availability = super::__mex_shared_shapes::shape_3::Availability<148, Listing>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Availability {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub listing: Option<Vec<Listing>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ListingDetails = super::__mex_shared_shapes::shape_53::ListingDetails<148>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ListingDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lowest_price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub multi_price: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type OriginalDimensions = super::__mex_shared_shapes::shape_68::OriginalDimensions<148>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OriginalDimensions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub width: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ThumbnailMedia =
        super::__mex_shared_shapes::shape_113::ThumbnailMedia<148, OriginalDimensions>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThumbnailMedia {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_dimensions: Option<OriginalDimensions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_image_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_image_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Options2 = super::__mex_shared_shapes::shape_66::Options2<148, ThumbnailMedia>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Options2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thumbnail_media: Option<ThumbnailMedia>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Types = super::__mex_shared_shapes::shape_117::Types<148, Options2>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Types {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub options: Option<Vec<Options2>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type VariantProperties = super::__mex_shared_shapes::shape_141::VariantProperties<148>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantProperties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type VariantInfo = super::__mex_shared_shapes::shape_140::VariantInfo<
        148,
        Availability,
        ListingDetails,
        Types,
        VariantProperties,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub availability: Option<Availability>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub listing_details: Option<ListingDetails>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub types: Option<Vec<Types>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_properties: Option<Vec<VariantProperties>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Products = super::__mex_shared_shapes::shape_83::Products<
        148,
        ComplianceInfo,
        Media,
        SalePrice,
        StatusInfo,
        VariantInfo,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Products {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub belongs_to: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub compliance_category: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub compliance_info: Option<ComplianceInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub currency: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_hidden: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_sanctioned: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_available: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub media: Option<Media>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_availability: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub retailer_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sale_price: Option<SalePrice>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub shimmed_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_info: Option<StatusInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_info: Option<VariantInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type StatusInfo2 = super::__mex_shared_shapes::shape_107::StatusInfo2<148>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusInfo2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub can_appeal: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub commerce_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reject_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Collections2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub products: Option<Vec<Products>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_info: Option<StatusInfo2>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Paging = super::__mex_shared_shapes::shape_70::Paging<148>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Paging {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub after: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaProductCatalogGetCollections {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub collections: Option<Vec<Collections2>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub paging: Option<Paging>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_product_catalog_get_collections: Option<XwaProductCatalogGetCollections>,
    }
}

/// `WAWebQueryProductListCatalogJobQuery` (query).
pub mod query_product_list_catalog {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebQueryProductListCatalogJobQuery";
    pub const DOC_ID: &str = "29053768057577183";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["request"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Products {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ProductList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_connection_encrypted_info: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub products: Option<Vec<Products>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub width: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_list: Option<ProductList>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_139::Variables<149, Request>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<Request>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ImporterAddress = super::__mex_shared_shapes::shape_40::ImporterAddress<149>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ImporterAddress {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub city: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub postal_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub region: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub street1: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub street2: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ComplianceInfo =
        super::__mex_shared_shapes::shape_14::ComplianceInfo<149, ImporterAddress>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ComplianceInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_code_origin: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub importer_address: Option<ImporterAddress>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub importer_name: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Images = super::__mex_shared_shapes::shape_39::Images<149>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Images {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_image_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_image_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Videos = super::__mex_shared_shapes::shape_142::Videos<149>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Videos {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_video_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thumbnail_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Media = super::__mex_shared_shapes::shape_56::Media<149, Images, Videos>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Media {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub images: Option<Vec<Images>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub videos: Option<Vec<Videos>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type SalePrice = super::__mex_shared_shapes::shape_102::SalePrice<149>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SalePrice {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_date: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_date: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type StatusInfo = super::__mex_shared_shapes::shape_106::StatusInfo<149>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub can_appeal: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Options = super::__mex_shared_shapes::shape_65::Options<149>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Options {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Listing = super::__mex_shared_shapes::shape_52::Listing<149, Options>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Listing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_available: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub options: Option<Vec<Options>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Availability = super::__mex_shared_shapes::shape_3::Availability<149, Listing>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Availability {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub listing: Option<Vec<Listing>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ListingDetails = super::__mex_shared_shapes::shape_53::ListingDetails<149>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ListingDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lowest_price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub multi_price: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type OriginalDimensions = super::__mex_shared_shapes::shape_68::OriginalDimensions<149>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OriginalDimensions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub width: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ThumbnailMedia =
        super::__mex_shared_shapes::shape_113::ThumbnailMedia<149, OriginalDimensions>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThumbnailMedia {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_dimensions: Option<OriginalDimensions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_image_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_image_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Options2 = super::__mex_shared_shapes::shape_66::Options2<149, ThumbnailMedia>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Options2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thumbnail_media: Option<ThumbnailMedia>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Types = super::__mex_shared_shapes::shape_117::Types<149, Options2>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Types {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub options: Option<Vec<Options2>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type VariantProperties = super::__mex_shared_shapes::shape_141::VariantProperties<149>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantProperties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type VariantInfo = super::__mex_shared_shapes::shape_140::VariantInfo<
        149,
        Availability,
        ListingDetails,
        Types,
        VariantProperties,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub availability: Option<Availability>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub listing_details: Option<ListingDetails>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub types: Option<Vec<Types>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_properties: Option<Vec<VariantProperties>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Products2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub belongs_to: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub compliance_category: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub compliance_info: Option<ComplianceInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub currency: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_hidden: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_sanctioned: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_available: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub media: Option<Media>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_availability: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub retailer_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sale_price: Option<SalePrice>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub shimmed_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_info: Option<StatusInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_info: Option<VariantInfo>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ProductList2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub products: Option<Vec<Products2>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaProductCatalogGetProductList {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_list: Option<ProductList2>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_product_catalog_get_product_list: Option<XwaProductCatalogGetProductList>,
    }
}

/// `WAWebQueryProductSingleCollectionQuery` (query).
pub mod query_product_single_collection {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebQueryProductSingleCollectionQuery";
    pub const DOC_ID: &str = "40688642257401415";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["request"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Collection {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub after: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub biz_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_connection_encrypted_info: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_info_fields: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_thumbnail_height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_thumbnail_width: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub width: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Request {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub collection: Option<Collection>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_139::Variables<150, Request>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<Request>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ImporterAddress = super::__mex_shared_shapes::shape_40::ImporterAddress<150>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ImporterAddress {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub city: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub postal_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub region: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub street1: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub street2: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ComplianceInfo =
        super::__mex_shared_shapes::shape_14::ComplianceInfo<150, ImporterAddress>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ComplianceInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_code_origin: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub importer_address: Option<ImporterAddress>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub importer_name: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Images = super::__mex_shared_shapes::shape_39::Images<150>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Images {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_image_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_image_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Videos = super::__mex_shared_shapes::shape_142::Videos<150>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Videos {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_video_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thumbnail_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Media = super::__mex_shared_shapes::shape_56::Media<150, Images, Videos>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Media {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub images: Option<Vec<Images>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub videos: Option<Vec<Videos>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type SalePrice = super::__mex_shared_shapes::shape_102::SalePrice<150>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SalePrice {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_date: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_date: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type StatusInfo = super::__mex_shared_shapes::shape_106::StatusInfo<150>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub can_appeal: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Options = super::__mex_shared_shapes::shape_65::Options<150>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Options {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Listing = super::__mex_shared_shapes::shape_52::Listing<150, Options>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Listing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_available: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub options: Option<Vec<Options>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Availability = super::__mex_shared_shapes::shape_3::Availability<150, Listing>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Availability {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub listing: Option<Vec<Listing>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ListingDetails = super::__mex_shared_shapes::shape_53::ListingDetails<150>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ListingDetails {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lowest_price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub multi_price: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type OriginalDimensions = super::__mex_shared_shapes::shape_68::OriginalDimensions<150>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OriginalDimensions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub width: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ThumbnailMedia =
        super::__mex_shared_shapes::shape_113::ThumbnailMedia<150, OriginalDimensions>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThumbnailMedia {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_dimensions: Option<OriginalDimensions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_image_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_image_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Options2 = super::__mex_shared_shapes::shape_66::Options2<150, ThumbnailMedia>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Options2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thumbnail_media: Option<ThumbnailMedia>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Types = super::__mex_shared_shapes::shape_117::Types<150, Options2>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Types {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub options: Option<Vec<Options2>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type VariantProperties = super::__mex_shared_shapes::shape_141::VariantProperties<150>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantProperties {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type VariantInfo = super::__mex_shared_shapes::shape_140::VariantInfo<
        150,
        Availability,
        ListingDetails,
        Types,
        VariantProperties,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantInfo {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub availability: Option<Availability>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub listing_details: Option<ListingDetails>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub types: Option<Vec<Types>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_properties: Option<Vec<VariantProperties>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Products = super::__mex_shared_shapes::shape_83::Products<
        150,
        ComplianceInfo,
        Media,
        SalePrice,
        StatusInfo,
        VariantInfo,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Products {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub belongs_to: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub compliance_category: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub compliance_info: Option<ComplianceInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub currency: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_hidden: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_sanctioned: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_available: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub media: Option<Media>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_availability: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub retailer_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sale_price: Option<SalePrice>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub shimmed_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_info: Option<StatusInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_info: Option<VariantInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type StatusInfo2 = super::__mex_shared_shapes::shape_107::StatusInfo2<150>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusInfo2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub can_appeal: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub commerce_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reject_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Collection2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub products: Option<Vec<Products>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_info: Option<StatusInfo2>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Paging = super::__mex_shared_shapes::shape_70::Paging<150>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Paging {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub after: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaProductCatalogGetSingleCollection {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub collection: Option<Collection2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub paging: Option<Paging>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_product_catalog_get_single_collection: Option<XwaProductCatalogGetSingleCollection>,
    }
}

/// `WAWebMexQuerySubgroupParticipantCountJobQuery` (query).
pub mod query_subgroup_participant_count {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexQuerySubgroupParticipantCountJobQuery";
    pub const DOC_ID: &str = "24079399904996141";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_context: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sub_group_jid_hint: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<151, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_participants_count: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Edges = super::__mex_shared_shapes::shape_30::Edges<151, Node>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<Node>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type SubGroups = super::__mex_shared_shapes::shape_109::SubGroups<151, Edges>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SubGroups {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<Edges>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupQueryById {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sub_groups: Option<SubGroups>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_94::Response<151, Xwa2GroupQueryById>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_query_by_id: Option<Xwa2GroupQueryById>,
    }
}

/// `WAWebQuickPromotionActionMutation` (mutation).
pub mod quick_promotion_action {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebQuickPromotionActionMutation";
    pub const DOC_ID: &str = "9741612265875562";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<152>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaQuickPromotionLogEvent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub client_mutation_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_quick_promotion_log_event: Option<WaQuickPromotionLogEvent>,
    }
}

/// `WAWebReportProductJobMutation` (mutation).
pub mod report_product {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebReportProductJobMutation";
    pub const DOC_ID: &str = "27419506181072609";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<153, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaWhatsappCatalogReportProduct {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_whatsapp_catalog_report_product: Option<XwaWhatsappCatalogReportProduct>,
    }
}

/// `WAWebMexRequestClientLogsForBugJobMutation` (mutation).
pub mod request_client_logs_for_bug {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexRequestClientLogsForBugJobMutation";
    pub const DOC_ID: &str = "27135500612803533";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub bug_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participant_ids: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reporter_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub up_to_timestamp_secs: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<154, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_request_client_logs_for_bug: Option<String>,
    }
}

/// `WAWebResolveAccountTypeAndAdPageMutation` (mutation).
pub mod resolve_account_type_and_ad_page {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebResolveAccountTypeAndAdPageMutation";
    pub const DOC_ID: &str = "24732033759799062";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<155>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_wa_biz_clear_oidc_preference: Option<String>,
    }
}

/// `WAWebResolveAccountTypeAndAdPageQuery` (query).
pub mod resolve_account_type_and_ad_page_query {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebResolveAccountTypeAndAdPageQuery";
    pub const DOC_ID: &str = "24856134350695832";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["pageId"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "pageId")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub page_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Page {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub can_viewer_do_actions: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub page: Option<Page>,
    }
}

/// `WAWebMexRevokeNewsletterAdminInviteJobMutation` (mutation).
pub mod revoke_newsletter_admin_invite {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexRevokeNewsletterAdminInviteJobMutation";
    pub const DOC_ID: &str = "9656078347839416";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["newsletter_id", "user_id"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_133::Variables<157>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub user_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterAdminInviteRevoke {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_admin_invite_revoke: Option<Xwa2NewsletterAdminInviteRevoke>,
    }
}

/// `WAWebMexSetUsernameJobMutation` (mutation).
pub mod set_username {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexSetUsernameJobMutation";
    pub const DOC_ID: &str = "25757341163897635";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input", "reserved", "session_id", "source"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reserved: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub source: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2UsernameSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub result: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_username_set: Option<Xwa2UsernameSet>,
    }
}

/// `WAWebMexSetUsernameKeyJobMutation` (mutation).
pub mod set_username_key {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexSetUsernameKeyJobMutation";
    pub const DOC_ID: &str = "9749436995157074";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["pin"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pin: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2UsernamePinSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub result: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_username_pin_set: Option<Xwa2UsernamePinSet>,
    }
}

/// `WAWebSharableEventAddInvitationsJobMutation` (mutation).
pub mod sharable_event_add_invitations {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSharableEventAddInvitationsJobMutation";
    pub const DOC_ID: &str = "29278149721778873";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Input = super::__mex_shared_shapes::shape_42::Input<160>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub event_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invited_user_lids: Option<Vec<String>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<160, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct InvitationAddOutcome {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub failed_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invalid_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_retryable: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newly_added_lids: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub successful_count: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CountByRsvpStatus = super::__mex_shared_shapes::shape_19::CountByRsvpStatus<160>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CountByRsvpStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub going: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub maybe: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub no_response: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub not_going: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type InvitationList = super::__mex_shared_shapes::shape_47::InvitationList<160>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct InvitationList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub created_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub extra_guest_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub guest_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitee_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_wa_user: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub rsvp_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PrivacyAwareInvitation = super::__mex_shared_shapes::shape_82::PrivacyAwareInvitation<
        160,
        CountByRsvpStatus,
        InvitationList,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareInvitation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count_by_rsvp_status: Option<CountByRsvpStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitation_list: Option<Vec<InvitationList>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_invited_count: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EventAddInvitations {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitation_add_outcome: Option<InvitationAddOutcome>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_invitation: Option<PrivacyAwareInvitation>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub event_add_invitations: Option<EventAddInvitations>,
    }
}

/// `WAWebSharableEventCreateJobMutation` (mutation).
pub mod sharable_event_create {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSharableEventCreateJobMutation";
    pub const DOC_ID: &str = "29484741347800001";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<161>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CallLink = super::__mex_shared_shapes::shape_4::CallLink<161>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CallLink {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_waiting_room_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub media_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub token: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CoverImage = super::__mex_shared_shapes::shape_20::CoverImage<161>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CoverImage {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_preset_image: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Coordinates = super::__mex_shared_shapes::shape_18::Coordinates<161>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Coordinates {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub latitude: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub longitude: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Location = super::__mex_shared_shapes::shape_54::Location<161, Coordinates>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Location {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub address: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub coordinates: Option<Coordinates>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub web_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PrivacyAwareEvent = super::__mex_shared_shapes::shape_81::PrivacyAwareEvent<
        161,
        CallLink,
        CoverImage,
        Location,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareEvent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub call_link: Option<CallLink>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cover_image: Option<CoverImage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cover_image_handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub created_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub location: Option<Location>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_additional_guests: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reminder_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CountByRsvpStatus = super::__mex_shared_shapes::shape_19::CountByRsvpStatus<161>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CountByRsvpStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub going: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub maybe: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub no_response: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub not_going: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type InvitationList = super::__mex_shared_shapes::shape_47::InvitationList<161>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct InvitationList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub created_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub extra_guest_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub guest_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitee_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_wa_user: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub rsvp_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PrivacyAwareInvitation = super::__mex_shared_shapes::shape_82::PrivacyAwareInvitation<
        161,
        CountByRsvpStatus,
        InvitationList,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareInvitation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count_by_rsvp_status: Option<CountByRsvpStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitation_list: Option<Vec<InvitationList>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_invited_count: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaEventCreate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_event: Option<PrivacyAwareEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_invitation: Option<PrivacyAwareInvitation>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_event_create: Option<XwaEventCreate>,
    }
}

/// `WAWebSharableEventDeleteJobMutation` (mutation).
pub mod sharable_event_delete {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSharableEventDeleteJobMutation";
    pub const DOC_ID: &str = "28495617843470831";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub event_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<162, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaEventDelete {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_event_delete: Option<XwaEventDelete>,
    }
}

/// `WAWebSharableEventGetJobQuery` (query).
pub mod sharable_event_get {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSharableEventGetJobQuery";
    pub const DOC_ID: &str = "28647847534844030";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub event_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub event_last_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitation_last_updated_ts_usec: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<163, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CallLink = super::__mex_shared_shapes::shape_4::CallLink<163>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CallLink {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_waiting_room_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub media_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub token: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CoverImage = super::__mex_shared_shapes::shape_20::CoverImage<163>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CoverImage {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_preset_image: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Coordinates = super::__mex_shared_shapes::shape_18::Coordinates<163>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Coordinates {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub latitude: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub longitude: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Location = super::__mex_shared_shapes::shape_54::Location<163, Coordinates>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Location {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub address: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub coordinates: Option<Coordinates>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub web_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PrivacyAwareEvent = super::__mex_shared_shapes::shape_81::PrivacyAwareEvent<
        163,
        CallLink,
        CoverImage,
        Location,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareEvent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub call_link: Option<CallLink>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cover_image: Option<CoverImage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cover_image_handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub created_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub location: Option<Location>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_additional_guests: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reminder_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CountByRsvpStatus = super::__mex_shared_shapes::shape_19::CountByRsvpStatus<163>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CountByRsvpStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub going: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub maybe: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub no_response: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub not_going: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type InvitationList = super::__mex_shared_shapes::shape_47::InvitationList<163>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct InvitationList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub created_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub extra_guest_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub guest_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitee_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_wa_user: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub rsvp_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PrivacyAwareInvitation = super::__mex_shared_shapes::shape_82::PrivacyAwareInvitation<
        163,
        CountByRsvpStatus,
        InvitationList,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareInvitation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count_by_rsvp_status: Option<CountByRsvpStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitation_list: Option<Vec<InvitationList>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_invited_count: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaEventGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_event_metadata_unchanged: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_invitation_metadata_unchanged: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_event: Option<PrivacyAwareEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_invitation: Option<PrivacyAwareInvitation>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_98::Response<163, XwaEventGet>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_event_get: Option<XwaEventGet>,
    }
}

/// `WAWebMexSharableEventGuestJoinedWaNotificationsQuery` (query).
pub mod sharable_event_guest_joined_wa_notifications {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexSharableEventGuestJoinedWaNotificationsQuery";
    pub const DOC_ID: &str = "28828665613459115";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<164>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NotifyEventOnGuestJoinedWa {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub event_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub event_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub guest_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_user_visible: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_notify_event_on_guest_joined_wa: Option<Xwa2NotifyEventOnGuestJoinedWa>,
    }
}

/// `WAWebSharableEventJoinViaLinkJobMutation` (mutation).
pub mod sharable_event_join_via_link {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSharableEventJoinViaLinkJobMutation";
    pub const DOC_ID: &str = "29149501904676456";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<165>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CallLink = super::__mex_shared_shapes::shape_4::CallLink<165>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CallLink {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_waiting_room_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub media_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub token: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CoverImage = super::__mex_shared_shapes::shape_20::CoverImage<165>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CoverImage {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_preset_image: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Coordinates = super::__mex_shared_shapes::shape_18::Coordinates<165>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Coordinates {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub latitude: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub longitude: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Location = super::__mex_shared_shapes::shape_54::Location<165, Coordinates>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Location {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub address: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub coordinates: Option<Coordinates>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub web_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PrivacyAwareEvent = super::__mex_shared_shapes::shape_81::PrivacyAwareEvent<
        165,
        CallLink,
        CoverImage,
        Location,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareEvent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub call_link: Option<CallLink>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cover_image: Option<CoverImage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cover_image_handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub created_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub location: Option<Location>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_additional_guests: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reminder_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CountByRsvpStatus = super::__mex_shared_shapes::shape_19::CountByRsvpStatus<165>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CountByRsvpStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub going: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub maybe: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub no_response: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub not_going: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type InvitationList = super::__mex_shared_shapes::shape_47::InvitationList<165>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct InvitationList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub created_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub extra_guest_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub guest_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitee_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_wa_user: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub rsvp_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PrivacyAwareInvitation = super::__mex_shared_shapes::shape_82::PrivacyAwareInvitation<
        165,
        CountByRsvpStatus,
        InvitationList,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareInvitation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count_by_rsvp_status: Option<CountByRsvpStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitation_list: Option<Vec<InvitationList>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_invited_count: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaEventJoinViaLink {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_event: Option<PrivacyAwareEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_invitation: Option<PrivacyAwareInvitation>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_event_join_via_link: Option<XwaEventJoinViaLink>,
    }
}

/// `WAWebSharableEventLinkPreviewJobQuery` (query).
pub mod sharable_event_link_preview {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSharableEventLinkPreviewJobQuery";
    pub const DOC_ID: &str = "29420835400939876";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub link_token: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<166, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CallLink = super::__mex_shared_shapes::shape_4::CallLink<166>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CallLink {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_waiting_room_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub media_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub token: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CoverImage = super::__mex_shared_shapes::shape_20::CoverImage<166>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CoverImage {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_preset_image: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Coordinates = super::__mex_shared_shapes::shape_18::Coordinates<166>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Coordinates {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub latitude: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub longitude: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Location = super::__mex_shared_shapes::shape_54::Location<166, Coordinates>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Location {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub address: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub coordinates: Option<Coordinates>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub web_url: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareEvent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub call_link: Option<CallLink>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cover_image: Option<CoverImage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cover_image_handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub created_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub location: Option<Location>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_additional_guests: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub region: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reminder_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CountByRsvpStatus = super::__mex_shared_shapes::shape_19::CountByRsvpStatus<166>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CountByRsvpStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub going: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub maybe: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub no_response: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub not_going: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type InvitationList = super::__mex_shared_shapes::shape_47::InvitationList<166>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct InvitationList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub created_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub extra_guest_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub guest_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitee_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_wa_user: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub rsvp_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PrivacyAwareInvitation = super::__mex_shared_shapes::shape_82::PrivacyAwareInvitation<
        166,
        CountByRsvpStatus,
        InvitationList,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareInvitation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count_by_rsvp_status: Option<CountByRsvpStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitation_list: Option<Vec<InvitationList>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_invited_count: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareMyInvitation {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaEventGetLinkPreview {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator_pushname: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_event: Option<PrivacyAwareEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_invitation: Option<PrivacyAwareInvitation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_my_invitation: Option<PrivacyAwareMyInvitation>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_event_get_link_preview: Option<XwaEventGetLinkPreview>,
    }
}

/// `WAWebSharableEventListJobQuery` (query).
pub mod sharable_event_list {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSharableEventListJobQuery";
    pub const DOC_ID: &str = "28535944269435609";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct TimeRange {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_ts_sec: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub categories: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub page_size: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub time_range: Option<TimeRange>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<167, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CallLink = super::__mex_shared_shapes::shape_4::CallLink<167>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CallLink {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_waiting_room_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub media_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub token: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CoverImage = super::__mex_shared_shapes::shape_20::CoverImage<167>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CoverImage {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_preset_image: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Coordinates = super::__mex_shared_shapes::shape_18::Coordinates<167>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Coordinates {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub latitude: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub longitude: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Location = super::__mex_shared_shapes::shape_54::Location<167, Coordinates>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Location {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub address: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub coordinates: Option<Coordinates>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub web_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PrivacyAwareEvent = super::__mex_shared_shapes::shape_81::PrivacyAwareEvent<
        167,
        CallLink,
        CoverImage,
        Location,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareEvent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub call_link: Option<CallLink>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cover_image: Option<CoverImage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cover_image_handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub created_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub location: Option<Location>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_additional_guests: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reminder_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareMyInvitation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub created_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub extra_guest_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub guest_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitee_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_wa_user: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub rsvp_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Past {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_event: Option<PrivacyAwareEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_my_invitation: Option<PrivacyAwareMyInvitation>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ScheduledCalls {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_event: Option<PrivacyAwareEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_my_invitation: Option<PrivacyAwareMyInvitation>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Upcoming {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_event: Option<PrivacyAwareEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_my_invitation: Option<PrivacyAwareMyInvitation>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaEventList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub past: Option<Vec<Past>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub scheduled_calls: Option<Vec<ScheduledCalls>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub upcoming: Option<Vec<Upcoming>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_event_list: Option<XwaEventList>,
    }
}

/// `WAWebSharableEventPlaceSearchJobQuery` (query).
pub mod sharable_event_place_search {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSharableEventPlaceSearchJobQuery";
    pub const DOC_ID: &str = "29474105825541283";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Center {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub latitude: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub longitude: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub center: Option<Center>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub use_case_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<168, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Address {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub city: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub stateprovince: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub streetaddress: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Location = super::__mex_shared_shapes::shape_55::Location<168>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Location {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub latitude: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub longitude: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Items = super::__mex_shared_shapes::shape_48::Items<168, Address, Location>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Items {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub address: Option<Address>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub location: Option<Location>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub title: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type WhatsappMapsTypeahead =
        super::__mex_shared_shapes::shape_151::WhatsappMapsTypeahead<168, Items>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WhatsappMapsTypeahead {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub items: Option<Vec<Items>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_92::Response<168, WhatsappMapsTypeahead>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub whatsapp_maps_typeahead: Option<WhatsappMapsTypeahead>,
    }
}

/// `WAWebSharableEventPresetCoversJobQuery` (query).
pub mod sharable_event_preset_covers {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSharableEventPresetCoversJobQuery";
    pub const DOC_ID: &str = "28576224488725983";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Input = super::__mex_shared_shapes::shape_41::Input<169>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {}

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<169, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CoverImage {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PresetImages {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub category: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cover_image: Option<CoverImage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cover_image_handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_order: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaEventListPresetCoverImages {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub preset_images: Option<Vec<PresetImages>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_event_list_preset_cover_images: Option<XwaEventListPresetCoverImages>,
    }
}

/// `WAWebSharableEventReconcileJobQuery` (query).
pub mod sharable_event_reconcile {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSharableEventReconcileJobQuery";
    pub const DOC_ID: &str = "26914147061616374";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub event_ids: Option<Vec<String>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<170, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaEventValidateCachedEventIds {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub retained_event_ids: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_event_validate_cached_event_ids: Option<XwaEventValidateCachedEventIds>,
    }
}

/// `WAWebSharableEventRemoveInvitationsJobMutation` (mutation).
pub mod sharable_event_remove_invitations {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSharableEventRemoveInvitationsJobMutation";
    pub const DOC_ID: &str = "28792445590414542";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Input = super::__mex_shared_shapes::shape_42::Input<171>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub event_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invited_user_lids: Option<Vec<String>>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<171, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CountByRsvpStatus = super::__mex_shared_shapes::shape_19::CountByRsvpStatus<171>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CountByRsvpStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub going: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub maybe: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub no_response: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub not_going: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type InvitationList = super::__mex_shared_shapes::shape_47::InvitationList<171>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct InvitationList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub created_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub extra_guest_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub guest_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitee_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_wa_user: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub rsvp_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PrivacyAwareInvitation = super::__mex_shared_shapes::shape_82::PrivacyAwareInvitation<
        171,
        CountByRsvpStatus,
        InvitationList,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareInvitation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count_by_rsvp_status: Option<CountByRsvpStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitation_list: Option<Vec<InvitationList>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_invited_count: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaEventRemoveInvitations {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_invitation: Option<PrivacyAwareInvitation>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_event_remove_invitations: Option<XwaEventRemoveInvitations>,
    }
}

/// `WAWebSharableEventUpdateJobMutation` (mutation).
pub mod sharable_event_update {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSharableEventUpdateJobMutation";
    pub const DOC_ID: &str = "40284114741201878";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<172>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CallLink = super::__mex_shared_shapes::shape_4::CallLink<172>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CallLink {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_waiting_room_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub media_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub token: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CoverImage = super::__mex_shared_shapes::shape_20::CoverImage<172>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CoverImage {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_preset_image: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Coordinates = super::__mex_shared_shapes::shape_18::Coordinates<172>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Coordinates {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub latitude: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub longitude: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Location = super::__mex_shared_shapes::shape_54::Location<172, Coordinates>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Location {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub address: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub coordinates: Option<Coordinates>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub web_url: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PrivacyAwareEvent = super::__mex_shared_shapes::shape_81::PrivacyAwareEvent<
        172,
        CallLink,
        CoverImage,
        Location,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareEvent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub call_link: Option<CallLink>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cover_image: Option<CoverImage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cover_image_handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub created_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub location: Option<Location>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub max_additional_guests: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reminder_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaEventUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_event: Option<PrivacyAwareEvent>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_event_update: Option<XwaEventUpdate>,
    }
}

/// `WAWebSharableEventUpdateRsvpJobMutation` (mutation).
pub mod sharable_event_update_rsvp {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSharableEventUpdateRsvpJobMutation";
    pub const DOC_ID: &str = "29299336146421342";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<173>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type CountByRsvpStatus = super::__mex_shared_shapes::shape_19::CountByRsvpStatus<173>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CountByRsvpStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub going: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub maybe: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub no_response: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub not_going: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type InvitationList = super::__mex_shared_shapes::shape_47::InvitationList<173>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct InvitationList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub created_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub extra_guest_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub guest_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitee_lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_wa_user: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_sec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub rsvp_status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type PrivacyAwareInvitation = super::__mex_shared_shapes::shape_82::PrivacyAwareInvitation<
        173,
        CountByRsvpStatus,
        InvitationList,
    >;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareInvitation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count_by_rsvp_status: Option<CountByRsvpStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitation_list: Option<Vec<InvitationList>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_invited_count: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EventUpdateRsvp {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_aware_invitation: Option<PrivacyAwareInvitation>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub event_update_rsvp: Option<EventUpdateRsvp>,
    }
}

/// `WAWebSignupMetadataQuery` (query).
pub mod signup_metadata {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSignupMetadataQuery";
    pub const DOC_ID: &str = "28516250088045061";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["phone_number", "signup_id"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub signup_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaSignupMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub privacy_policy_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub signup_message: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_signup_metadata: Option<WaSignupMetadata>,
    }
}

/// `WAWebSubscriptionWaffleAgeCheckQuery` (query).
pub mod subscription_waffle_age_check {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSubscriptionWaffleAgeCheckQuery";
    pub const DOC_ID: &str = "38399102469704585";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<175>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pass_age_check_for_wa_meta_one_v2: Option<String>,
    }
}

/// `WAWebSupportBugReportCreateDogfoodingTaskMutation` (mutation).
pub mod support_bug_report_create_dogfooding_task {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSupportBugReportCreateDogfoodingTaskMutation";
    pub const DOC_ID: &str = "28720207430973409";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub category: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<176, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaSupportBugReportCreateDogfoodingTask {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub task_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_support_bug_report_create_dogfooding_task:
            Option<WaSupportBugReportCreateDogfoodingTask>,
    }
}

/// `WAWebSupportBugReportSubmitMutation` (mutation).
pub mod support_bug_report_submit {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSupportBugReportSubmitMutation";
    pub const DOC_ID: &str = "25952242091096312";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<177>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaWaSupportBugReportSubmit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub bug_report_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub task_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_wa_support_bug_report_submit: Option<XwaWaSupportBugReportSubmit>,
    }
}

/// `WAWebSupportChatAuthRefreshMutation` (mutation).
pub mod support_chat_auth_refresh {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSupportChatAuthRefreshMutation";
    pub const DOC_ID: &str = "39847245038253740";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<178>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaWaSupportChatAuthRefresh {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_wa_support_chat_auth_refresh: Option<XwaWaSupportChatAuthRefresh>,
    }
}

/// `WAWebSupportContactFormSubmitMutation` (mutation).
pub mod support_contact_form_submit {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSupportContactFormSubmitMutation";
    pub const DOC_ID: &str = "26494666453460666";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<179>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaWaSupportContactFormSubmit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub support_phone_number_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ticket_id: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_wa_support_contact_form_submit: Option<XwaWaSupportContactFormSubmit>,
    }
}

/// `WAWebSupportMessageFeedbackSubmitMutation` (mutation).
pub mod support_message_feedback_submit {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebSupportMessageFeedbackSubmitMutation";
    pub const DOC_ID: &str = "25772720305756789";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<180>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaWaSupportMessageFeedbackSubmit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_wa_support_message_feedback_submit: Option<XwaWaSupportMessageFeedbackSubmit>,
    }
}

/// `WAWebMexTransferCommunityOwnershipJobMutation` (mutation).
pub mod transfer_community_ownership {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexTransferCommunityOwnershipJobMutation";
    pub const DOC_ID: &str = "29643783178598899";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<181>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type LidMigrationState = super::__mex_shared_shapes::shape_49::LidMigrationState<181>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LidMigrationState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub addressing_mode: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupUpdateUsersRole {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid_migration_state: Option<LidMigrationState>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_update_users_role: Option<Xwa2GroupUpdateUsersRole>,
    }
}

/// `WAWebMexUpdateGroupPropertyJobMutation` (mutation).
pub mod update_group_property {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexUpdateGroupPropertyJobMutation";
    pub const DOC_ID: &str = "9418211574894172";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["group_id", "update"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupUpdateProperty {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_update_property: Option<Xwa2GroupUpdateProperty>,
    }
}

/// `WAWebMexUpdateNewsletterJobMutation` (mutation).
pub mod update_newsletter {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexUpdateNewsletterJobMutation";
    pub const DOC_ID: &str = "24250201037901610";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["newsletter_id", "updates"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Updates {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub settings: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_132::Variables<183, Updates>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub updates: Option<Updates>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type State = super::__mex_shared_shapes::shape_105::State<183>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct State {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Description = super::__mex_shared_shapes::shape_26::Description<183>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Name = super::__mex_shared_shapes::shape_60::Name<183>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Name {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Picture = super::__mex_shared_shapes::shape_77::Picture<183>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Preview = super::__mex_shared_shapes::shape_80::Preview<183>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Preview {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type ReactionCodes = super::__mex_shared_shapes::shape_89::ReactionCodes<183>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ReactionCodes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Settings = super::__mex_shared_shapes::shape_103::Settings<183, ReactionCodes>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Settings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reaction_codes: Option<ReactionCodes>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThreadMetadata {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<Description>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invite: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<Name>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<Picture>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub preview: Option<Preview>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub settings: Option<Settings>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub verification: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<State>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thread_metadata: Option<ThreadMetadata>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_97::Response<183, Xwa2NewsletterUpdate>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_update: Option<Xwa2NewsletterUpdate>,
    }
}

/// `WAWebMexUpdateNewsletterAdminProfileJobMutation` (mutation).
pub mod update_newsletter_admin_profile {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexUpdateNewsletterAdminProfileJobMutation";
    pub const DOC_ID: &str = "27871895895845117";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["admin_profile", "newsletter_id"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub admin_profile: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Picture = super::__mex_shared_shapes::shape_76::Picture<184>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type AdminProfile = super::__mex_shared_shapes::shape_0::AdminProfile<184, Picture>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AdminProfile {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<Picture>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type State = super::__mex_shared_shapes::shape_105::State<184>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct State {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterAdminProfileUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub admin_profile: Option<AdminProfile>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<State>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_admin_profile_update: Option<Xwa2NewsletterAdminProfileUpdate>,
    }
}

/// `WAWebMexUpdateNewsletterAdminProfileSettingJobMutation` (mutation).
pub mod update_newsletter_admin_profile_setting {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexUpdateNewsletterAdminProfileSettingJobMutation";
    pub const DOC_ID: &str = "28226671310350649";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["newsletter_id", "updates"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Settings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub admin_profiles_enabled: Option<bool>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Updates {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub settings: Option<Settings>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_132::Variables<185, Updates>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub updates: Option<Updates>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type State = super::__mex_shared_shapes::shape_105::State<185>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct State {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<State>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_97::Response<185, Xwa2NewsletterUpdate>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_update: Option<Xwa2NewsletterUpdate>,
    }
}

/// `WAWebMexUpdateNewsletterUserSettingJobMutation` (mutation).
pub mod update_newsletter_user_setting {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexUpdateNewsletterUserSettingJobMutation";
    pub const DOC_ID: &str = "31938993655691868";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<186>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type State = super::__mex_shared_shapes::shape_105::State<186>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct State {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2NewsletterUpdateUserSetting {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<State>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_update_user_setting: Option<Xwa2NewsletterUpdateUserSetting>,
    }
}

/// `WAWebMexUpdateTextStatusJobMutation` (mutation).
pub mod update_text_status {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexUpdateTextStatusJobMutation";
    pub const DOC_ID: &str = "9152604461510864";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<187>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2UpdateTextStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub result: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_update_text_status: Option<Xwa2UpdateTextStatus>,
    }
}

/// `WAWebMexUsernameAvailabilityQuery` (query).
pub mod username_availability {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexUsernameAvailabilityQuery";
    pub const DOC_ID: &str = "26122779627399568";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["input", "session_id", "source"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub source: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2UsernameCheck {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub result: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub suggestions: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_username_check: Option<Xwa2UsernameCheck>,
    }
}

/// `WAWebMexUsyncQuery` (query).
pub mod usync {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebMexUsyncQuery";
    pub const DOC_ID: &str = "28340427968970000";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[
        "include_about_status",
        "include_country_code",
        "include_orgs",
        "include_username",
        "input",
    ];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_input: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub telemetry: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub include_about_status: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub include_country_code: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub include_orgs: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub include_username: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AboutStatusInfo {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub timestamp: Option<i64>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Orgs {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_last_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub member_tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OrgsInfo {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub orgs: Option<Vec<Orgs>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct UsernameInfo {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pin: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub timestamp: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2FetchWaUsers {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub about_status_info: Option<AboutStatusInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub orgs_info: Option<OrgsInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<UsernameInfo>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Response = super::__mex_shared_shapes::shape_93::Response<189, Xwa2FetchWaUsers>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_fetch_wa_users: Option<Vec<Xwa2FetchWaUsers>>,
    }
}

/// `WAWebWAAOnboardingMutation` (mutation).
pub mod waa_onboarding {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebWAAOnboardingMutation";
    pub const DOC_ID: &str = "25173295938976172";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Input = super::__mex_shared_shapes::shape_43::Input<190>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub flow_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_id: Option<String>,
    }

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_127::Variables<190, Input>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<Input>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CreateOrOnboardWaAdAccount {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ad_account_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub create_or_onboard_wa_ad_account: Option<CreateOrOnboardWaAdAccount>,
    }
}

/// `WAWebWaffleFXServiceDataQueryV2Mutation` (mutation).
pub mod waffle_fx_service_data_query_v2 {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebWaffleFXServiceDataQueryV2Mutation";
    pub const DOC_ID: &str = "9475021792620702";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<191>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct FoaToWaLinkEligibility {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_eligible_to_link_to_linked_fb: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_eligible_to_link_to_linked_ig: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_eligible_to_link_to_linked_rl: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_eligible_to_link_to_unlinked_fb: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_eligible_to_link_to_unlinked_ig: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_eligible_to_link_to_unlinked_rl: Option<bool>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaffleAfs {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_wes: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaffleXss {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_iaxe: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_x_surface: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaffleSxs {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_da: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_di: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_xss: Option<Vec<WaffleXss>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Services {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub foa_to_wa_link_eligibility: Option<FoaToWaLinkEligibility>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_afs: Option<WaffleAfs>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_sxs: Option<Vec<WaffleSxs>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaffleFxServiceData {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub services: Option<Services>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_fx_service_data: Option<WaffleFxServiceData>,
    }
}

/// `WAWebWaffleFXWAMOUpdateUOOMMutation` (mutation).
pub mod waffle_fxwamo_update_uoom {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebWaffleFXWAMOUpdateUOOMMutation";
    pub const DOC_ID: &str = "10031635203620145";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &[];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_119::Variables<192>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {}

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_waffle_fx_wamo_update_uoom: Option<String>,
    }
}

/// `WAWebWaffleXEQuery` (mutation).
pub mod waffle_xe {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "WAWebWaffleXEQuery";
    pub const DOC_ID: &str = "32172601809054525";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<193>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PurposePublicKeys {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub purpose_dummy_ciphertext: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub purpose_dummy_nonce: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub purpose_public_ek: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub purpose_public_ik: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub purpose_public_ik_enc_certificate: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub purpose_public_ik_sig: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaffleXas {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_xan: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_xs: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaffleD {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_di: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_xas: Option<WaffleXas>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaffleXps {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_hcbc: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_xas: Option<WaffleXas>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaffleXeRoot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub purpose_public_keys: Option<PurposePublicKeys>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_d: Option<Vec<WaffleD>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_unique_ids: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_xps: Option<Vec<WaffleXps>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub waffle_xe_root: Option<WaffleXeRoot>,
    }
}

/// `usePasskeyUpsellEligibilityCheckMutation` (mutation).
pub mod use_passkey_upsell_eligibility_check {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "usePasskeyUpsellEligibilityCheckMutation";
    pub const DOC_ID: &str = "24998666569801021";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["encryptedContext"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "encryptedContext")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub encrypted_context: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_upsell_passkey_post_reauth: Option<String>,
    }
}

/// `useWAWebEstimatedDailyReachQuery` (query).
pub mod use_wa_web_estimated_daily_reach {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "useWAWebEstimatedDailyReachQuery";
    pub const DOC_ID: &str = "28449519141342172";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &[
        "audienceOptionAudience",
        "configuredPlacementSpec",
        "currency",
        "fetchOfsForecast",
        "flow",
        "flowID",
        "forecastRequest",
        "legacyAdAccountID",
        "optimizationGoalInput",
        "postID",
        "targetingSpecAudience",
        "useOfsForecast",
    ];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "audienceOptionAudience")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub audience_option_audience: Option<String>,
        #[serde(rename = "configuredPlacementSpec")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub configured_placement_spec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub currency: Option<String>,
        #[serde(rename = "fetchOfsForecast")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_ofs_forecast: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub flow: Option<String>,
        #[serde(rename = "flowID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub flow_id: Option<String>,
        #[serde(rename = "forecastRequest")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub forecast_request: Option<String>,
        #[serde(rename = "legacyAdAccountID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub legacy_ad_account_id: Option<String>,
        #[serde(rename = "optimizationGoalInput")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub optimization_goal_input: Option<String>,
        #[serde(rename = "postID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub post_id: Option<String>,
        #[serde(rename = "targetingSpecAudience")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub targeting_spec_audience: Option<String>,
        #[serde(rename = "useOfsForecast")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub use_ofs_forecast: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct DailyOutcomesCurve {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub actions: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub actions_lower_bound: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub actions_upper_bound: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub bid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub impressions: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reach: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reach_lower_bound: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reach_upper_bound: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub spend: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct BudgetEstimateDataV2 {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub daily_outcomes_curve: Option<Vec<DailyOutcomesCurve>>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Lwi {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub budget_estimate_data_v2: Option<BudgetEstimateDataV2>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EstimatedDailyImpressions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lower_bound: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub upper_bound: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WhatsappCtwaPreflightForecast {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub estimated_daily_impressions: Option<EstimatedDailyImpressions>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lwi: Option<Lwi>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub whatsapp_ctwa_preflight_forecast: Option<WhatsappCtwaPreflightForecast>,
    }
}

/// `useWAWebEstimatedDailyReachShadowQuery` (query).
pub mod use_wa_web_estimated_daily_reach_shadow {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "useWAWebEstimatedDailyReachShadowQuery";
    pub const DOC_ID: &str = "28286021457733285";
    pub const OPERATION_KIND: &str = "query";
    pub const VARIABLE_KEYS: &[&str] = &["forecastRequest"];

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(rename = "forecastRequest")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub forecast_request: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WhatsappCtwaPreflightForecast {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub whatsapp_ctwa_preflight_forecast: Option<WhatsappCtwaPreflightForecast>,
    }
}

/// `useWAWebSmartComposerCoachSuggestedReplyMutation` (mutation).
pub mod use_wa_web_smart_composer_coach_suggested_reply {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "useWAWebSmartComposerCoachSuggestedReplyMutation";
    pub const DOC_ID: &str = "29123261517274723";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<197>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XfbMetaAiBizAgentWaCoachSuggestedReply {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xfb_meta_ai_biz_agent_wa_coach_suggested_reply:
            Option<XfbMetaAiBizAgentWaCoachSuggestedReply>,
    }
}

/// `useWAWebSmartComposerReportThreadEventMutation` (mutation).
pub mod use_wa_web_smart_composer_report_thread_event {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "useWAWebSmartComposerReportThreadEventMutation";
    pub const DOC_ID: &str = "28777618758528424";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<198>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct MetaAiBizAgentWaSuggestedReplyThreadEvent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub meta_ai_biz_agent_wa_suggested_reply_thread_event:
            Option<MetaAiBizAgentWaSuggestedReplyThreadEvent>,
    }
}

/// `useWAWebSmartComposerReportUsedMutation` (mutation).
pub mod use_wa_web_smart_composer_report_used {
    use super::{Deserialize, Serialize};

    pub const NAME: &str = "useWAWebSmartComposerReportUsedMutation";
    pub const DOC_ID: &str = "27016039438072594";
    pub const OPERATION_KIND: &str = "mutation";
    pub const VARIABLE_KEYS: &[&str] = &["input"];

    #[cfg(all(debug_assertions, not(doc)))]
    pub type Variables = super::__mex_shared_shapes::shape_126::Variables<199>;
    #[cfg(any(not(debug_assertions), doc))]
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct MetaAiBizAgentWaSuggestedReplyUsed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub success: Option<String>,
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub meta_ai_biz_agent_wa_suggested_reply_used: Option<MetaAiBizAgentWaSuggestedReplyUsed>,
    }
}
