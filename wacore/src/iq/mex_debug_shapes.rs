// Auto-generated shared debug MEX shapes (WhatsApp 2.3000.1054751086). DO NOT EDIT.

pub mod shape_0 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AdminProfile<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<__MexField0>,
    }
}

pub mod shape_1 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Appeal<const __MEX_OPERATION: usize> {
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
}

pub mod shape_2 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct AppealReasonOptions<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reason: Option<String>,
    }
}

pub mod shape_3 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Availability<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub listing: Option<Vec<__MexField0>>,
    }
}

pub mod shape_4 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CallLink<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_waiting_room_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub media_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub token: Option<String>,
    }
}

pub mod shape_5 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Categories<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }
}

pub mod shape_6 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<__MexField0>>,
    }
}

pub mod shape_7 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses2<const __MEX_OPERATION: usize, __MexField0, __MexField1> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<__MexField0>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<__MexField1>>,
    }
}

pub mod shape_8 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses3<const __MEX_OPERATION: usize, __MexField0, __MexField1> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<__MexField0>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<__MexField1>>,
    }
}

pub mod shape_9 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses4<const __MEX_OPERATION: usize, __MexField0, __MexField1> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<__MexField0>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<__MexField1>>,
    }
}

pub mod shape_10 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses5<const __MEX_OPERATION: usize, __MexField0, __MexField1> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<__MexField0>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<__MexField1>>,
    }
}

pub mod shape_11 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses6<const __MEX_OPERATION: usize, __MexField0, __MexField1> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<__MexField0>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<__MexField1>>,
    }
}

pub mod shape_12 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Clauses7<const __MEX_OPERATION: usize, __MexField0, __MexField1> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<__MexField0>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<__MexField1>>,
    }
}

pub mod shape_13 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Code<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sensitive_string_value: Option<String>,
    }
}

pub mod shape_14 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ComplianceInfo<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country_code_origin: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub importer_address: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub importer_name: Option<String>,
    }
}

pub mod shape_15 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Content<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
    }
}

pub mod shape_16 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ContentAttributes<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_banner_background_color: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_eligible_duration_after_impression_in_seconds: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_primary_cta_alternative_url: Option<String>,
    }
}

pub mod shape_17 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ContextualFiltersForWaDoNotUse<
        const __MEX_OPERATION: usize,
        __MexField0,
        __MexField1,
    > {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clause_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub clauses: Option<Vec<__MexField0>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub filters: Option<Vec<__MexField1>>,
    }
}

pub mod shape_18 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Coordinates<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub latitude: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub longitude: Option<String>,
    }
}

pub mod shape_19 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CountByRsvpStatus<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub going: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub maybe: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub no_response: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub not_going: Option<String>,
    }
}

pub mod shape_20 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CoverImage<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_preset_image: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }
}

pub mod shape_21 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creator<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<__MexField0>,
    }
}

pub mod shape_22 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creator<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<__MexField0>,
    }
}

pub mod shape_23 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Creator2<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<__MexField0>,
    }
}

pub mod shape_24 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct CustomerCareDetails<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub email: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub landline_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub mobile_number: Option<i64>,
    }
}

pub mod shape_25 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }
}

pub mod shape_26 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Description<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }
}

pub mod shape_27 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges<const __MEX_OPERATION: usize, __MexField0, __MexField1> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub client_ttl_seconds: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_holdout: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub log_eligibility_waterfall: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub priority: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub time_range: Option<__MexField1>,
    }
}

pub mod shape_28 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_history_sent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub join_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }
}

pub mod shape_29 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_history_sent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub join_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participant: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }
}

pub mod shape_30 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<__MexField0>,
    }
}

pub mod shape_31 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Edges2<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub join_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub node: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }
}

pub mod shape_32 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct EligiblePromotions<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<__MexField0>>,
    }
}

pub mod shape_33 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Ephemeral<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expiration_time_in_sec: Option<String>,
    }
}

pub mod shape_34 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct GrievanceOfficerDetails<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub email: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub landline_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub mobile_number: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
    }
}

pub mod shape_35 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct GroupCustomReactions<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub default_reactions: Option<String>,
    }
}

pub mod shape_36 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct GrowthLocked2<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locked: Option<String>,
    }
}

pub mod shape_37 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct IconLarge<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }
}

pub mod shape_38 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct IconSmall<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }
}

pub mod shape_39 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Images<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_image_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_image_url: Option<String>,
    }
}

pub mod shape_40 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ImporterAddress<const __MEX_OPERATION: usize> {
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
}

pub mod shape_41 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input<const __MEX_OPERATION: usize> {}
}

pub mod shape_42 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub event_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invited_user_lids: Option<Vec<String>>,
    }
}

pub mod shape_43 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub flow_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_id: Option<String>,
    }
}

pub mod shape_44 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub view_role: Option<String>,
    }
}

pub mod shape_45 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message_ids: Option<Vec<String>>,
    }
}

pub mod shape_46 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Input<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_input: Option<Vec<__MexField0>>,
    }
}

pub mod shape_47 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct InvitationList<const __MEX_OPERATION: usize> {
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
}

pub mod shape_48 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Items<const __MEX_OPERATION: usize, __MexField0, __MexField1> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub address: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub location: Option<__MexField1>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub title: Option<String>,
    }
}

pub mod shape_49 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LidMigrationState<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub addressing_mode: Option<String>,
    }
}

pub mod shape_50 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LimitSharing<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit_companion_sharing_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit_sharing_enabled: Option<bool>,
    }
}

pub mod shape_51 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct LimitSharing<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit_sharing_enabled: Option<bool>,
    }
}

pub mod shape_52 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Listing<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_available: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub options: Option<Vec<__MexField0>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_id: Option<String>,
    }
}

pub mod shape_53 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ListingDetails<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lowest_price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub multi_price: Option<String>,
    }
}

pub mod shape_54 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Location<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub address: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub coordinates: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub web_url: Option<String>,
    }
}

pub mod shape_55 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Location<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub latitude: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub longitude: Option<String>,
    }
}

pub mod shape_56 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Media<const __MEX_OPERATION: usize, __MexField0, __MexField1> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub images: Option<Vec<__MexField0>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub videos: Option<Vec<__MexField1>>,
    }
}

pub mod shape_57 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Members<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count: Option<i64>,
    }
}

pub mod shape_58 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct MembershipApprovalRequests<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<__MexField0>>,
    }
}

pub mod shape_59 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct MerchantInfo<const __MEX_OPERATION: usize, __MexField0, __MexField1> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub customer_care_details: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entity_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entity_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub entity_type_custom: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub grievance_officer_details: Option<__MexField1>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_registered: Option<bool>,
    }
}

pub mod shape_60 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Name<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub update_time: Option<i64>,
    }
}

pub mod shape_61 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<__MexField0>,
    }
}

pub mod shape_62 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node<const __MEX_OPERATION: usize> {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
    }
}

pub mod shape_63 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Node2<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pn: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username_info: Option<__MexField0>,
    }
}

pub mod shape_64 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct NotABiz<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }
}

pub mod shape_65 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Options<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }
}

pub mod shape_66 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Options2<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thumbnail_media: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }
}

pub mod shape_67 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Org<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub members: Option<__MexField0>,
    }
}

pub mod shape_68 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct OriginalDimensions<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub height: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub width: Option<i64>,
    }
}

pub mod shape_69 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PageInfo<const __MEX_OPERATION: usize> {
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
}

pub mod shape_70 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Paging<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub after: Option<String>,
    }
}

pub mod shape_71 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ParentGroupSubject<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }
}

pub mod shape_72 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participant<const __MEX_OPERATION: usize, __MexField0> {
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
        pub username_info: Option<__MexField0>,
    }
}

pub mod shape_73 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participants<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<__MexField0>>,
    }
}

pub mod shape_74 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participants<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<__MexField0>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants_phash_match: Option<String>,
    }
}

pub mod shape_75 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Participants<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
    }
}

pub mod shape_76 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
    }
}

pub mod shape_77 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }
}

pub mod shape_78 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Picture<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub uri: Option<String>,
    }
}

pub mod shape_79 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PinnedMessages<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expiry_ts: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message_id: Option<String>,
    }
}

pub mod shape_80 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Preview<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub direct_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }
}

pub mod shape_81 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareEvent<
        const __MEX_OPERATION: usize,
        __MexField0,
        __MexField1,
        __MexField2,
    > {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub call_link: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cover_image: Option<__MexField1>,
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
        pub location: Option<__MexField2>,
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
}

pub mod shape_82 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct PrivacyAwareInvitation<const __MEX_OPERATION: usize, __MexField0, __MexField1> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub count_by_rsvp_status: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invitation_list: Option<Vec<__MexField1>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_updated_ts_usec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_invited_count: Option<i64>,
    }
}

pub mod shape_83 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Products<
        const __MEX_OPERATION: usize,
        __MexField0,
        __MexField1,
        __MexField2,
        __MexField3,
        __MexField4,
    > {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub belongs_to: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub compliance_category: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub compliance_info: Option<__MexField0>,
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
        pub media: Option<__MexField1>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub product_availability: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub retailer_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sale_price: Option<__MexField2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub shimmed_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_info: Option<__MexField3>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_info: Option<__MexField4>,
    }
}

pub mod shape_84 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Properties<
        const __MEX_OPERATION: usize,
        __MexField0,
        __MexField1,
        __MexField2,
        __MexField3,
        __MexField4,
    > {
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
        pub ephemeral: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub general_chat: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_custom_reactions: Option<__MexField1>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_safety_check: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub growth_locked2: Option<__MexField2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hidden_group: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid_migration_state: Option<__MexField3>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit_sharing: Option<__MexField4>,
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
}

pub mod shape_85 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Properties<
        const __MEX_OPERATION: usize,
        __MexField0,
        __MexField1,
        __MexField2,
        __MexField3,
        __MexField4,
    > {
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
        pub ephemeral: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub general_chat: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_custom_reactions: Option<__MexField1>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub growth_locked2: Option<__MexField2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub hidden_group: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid_migration_state: Option<__MexField3>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub limit_sharing: Option<__MexField4>,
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
}

pub mod shape_86 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Properties<const __MEX_OPERATION: usize, __MexField0, __MexField1, __MexField2> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub capi: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub closed_by_membership_approval_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub ephemeral: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub general_chat: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid_migration_state: Option<__MexField1>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_mode_enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub parent_group_jid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub parent_group_subject: Option<__MexField2>,
    }
}

pub mod shape_87 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct QueryParams<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locale: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub operation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub version: Option<i64>,
    }
}

pub mod shape_88 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct QuestionData<const __MEX_OPERATION: usize> {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_msg_id: Option<String>,
    }
}

pub mod shape_89 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ReactionCodes<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }
}

pub mod shape_90 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ReportedContentData<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub notify_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub question_data: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_msg_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_response_id: Option<String>,
    }
}

pub mod shape_91 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub whatsapp_catkit_typeahead_proxy: Option<__MexField0>,
    }
}

pub mod shape_92 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub whatsapp_maps_typeahead: Option<__MexField0>,
    }
}

pub mod shape_93 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_fetch_wa_users: Option<Vec<__MexField0>>,
    }
}

pub mod shape_94 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_group_query_by_id: Option<__MexField0>,
    }
}

pub mod shape_95 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter: Option<__MexField0>,
    }
}

pub mod shape_96 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_admin: Option<__MexField0>,
    }
}

pub mod shape_97 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa2_newsletter_update: Option<__MexField0>,
    }
}

pub mod shape_98 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_event_get: Option<__MexField0>,
    }
}

pub mod shape_99 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Response<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub xwa_org_get: Option<__MexField0>,
    }
}

pub mod shape_100 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Result<const __MEX_OPERATION: usize, __MexField0, __MexField1, __MexField2> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_metadata: Option<__MexField1>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thread_metadata: Option<__MexField2>,
    }
}

pub mod shape_101 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Result<const __MEX_OPERATION: usize, __MexField0, __MexField1> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status_metadata: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thread_metadata: Option<__MexField1>,
    }
}

pub mod shape_102 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SalePrice<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end_date: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub price: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start_date: Option<String>,
    }
}

pub mod shape_103 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Settings<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reaction_codes: Option<__MexField0>,
    }
}

pub mod shape_104 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Settings2<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }
}

pub mod shape_105 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct State<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub r#type: Option<String>,
    }
}

pub mod shape_106 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusInfo<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub can_appeal: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }
}

pub mod shape_107 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusInfo2<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub can_appeal: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub commerce_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub reject_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }
}

pub mod shape_108 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct StatusMetadata<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_status_sent_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_status_server_id: Option<String>,
    }
}

pub mod shape_109 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct SubGroups<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub edges: Option<Vec<__MexField0>>,
    }
}

pub mod shape_110 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Subject<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }
}

pub mod shape_111 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThreadMetadata<const __MEX_OPERATION: usize, __MexField0, __MexField1, __MexField2> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub invite: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<__MexField1>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub picture: Option<__MexField2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subscribers_count: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub verification: Option<String>,
    }
}

pub mod shape_112 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThreadMetadata<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub pinned_messages: Option<Vec<__MexField0>>,
    }
}

pub mod shape_113 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ThumbnailMedia<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_dimensions: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_image_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request_image_url: Option<String>,
    }
}

pub mod shape_114 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct TimeRange<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub end: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub start: Option<String>,
    }
}

pub mod shape_115 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Title<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
    }
}

pub mod shape_116 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct TriggerContext<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wa_smb_trigger_context: Option<__MexField0>,
    }
}

pub mod shape_117 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Types<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub options: Option<Vec<__MexField0>>,
    }
}

pub mod shape_118 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct UsernameInfo<const __MEX_OPERATION: usize> {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub username: Option<String>,
    }
}

pub mod shape_119 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize> {}
}

pub mod shape_120 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize> {
        #[serde(rename = "channelID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub channel_id: Option<String>,
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }
}

pub mod shape_121 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub data: Option<__MexField0>,
    }
}

pub mod shape_122 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fetch_status_metadata: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<__MexField0>,
    }
}

pub mod shape_123 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub gid: Option<String>,
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }
}

pub mod shape_124 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub group_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_context: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub sub_group_hint_id: Option<String>,
    }
}

pub mod shape_125 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub include_username: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants_phash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_context: Option<String>,
    }
}

pub mod shape_126 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<String>,
    }
}

pub mod shape_127 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<__MexField0>,
    }
}

pub mod shape_128 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub input: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }
}

pub mod shape_129 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lid: Option<String>,
    }
}

pub mod shape_130 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub server_id: Option<String>,
    }
}

pub mod shape_131 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
    }
}

pub mod shape_132 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub updates: Option<__MexField0>,
    }
}

pub mod shape_133 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub newsletter_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub user_id: Option<String>,
    }
}

pub mod shape_134 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub nux_ids: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub trigger_context: Option<__MexField0>,
    }
}

pub mod shape_135 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize> {
        #[serde(rename = "orgID")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_id: Option<String>,
    }
}

pub mod shape_136 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize> {
        #[serde(rename = "phoneNumber")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub phone_number: Option<String>,
    }
}

pub mod shape_137 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub query_params: Option<__MexField0>,
    }
}

pub mod shape_138 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<String>,
    }
}

pub mod shape_139 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Variables<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub request: Option<__MexField0>,
    }
}

pub mod shape_140 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantInfo<
        const __MEX_OPERATION: usize,
        __MexField0,
        __MexField1,
        __MexField2,
        __MexField3,
    > {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub availability: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub listing_details: Option<__MexField1>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub types: Option<Vec<__MexField2>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub variant_properties: Option<Vec<__MexField3>>,
    }
}

pub mod shape_141 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct VariantProperties<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }
}

pub mod shape_142 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Videos<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub original_video_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub thumbnail_url: Option<String>,
    }
}

pub mod shape_143 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct ViewerMetadata<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub settings: Option<Vec<__MexField0>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub wamo_sub_status: Option<String>,
    }
}

pub mod shape_144 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaBannerBackgroundColor<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub dark_mode_background_color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub dark_mode_highlight_color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub light_mode_background_color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub light_mode_highlight_color: Option<String>,
    }
}

pub mod shape_145 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaDarkModeMediaDetails<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jpeg_thumbnail: Option<String>,
    }
}

pub mod shape_146 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaLightModeMediaDetails<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub jpeg_thumbnail: Option<String>,
    }
}

pub mod shape_147 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaQpContentAttributesDoNotUse<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub value: Option<String>,
    }
}

pub mod shape_148 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WaSmbTriggerContext<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub app_version: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub country: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub is_from_wa_smb: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub locale: Option<String>,
    }
}

pub mod shape_149 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WamoSub<const __MEX_OPERATION: usize> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub plan_id: Option<String>,
    }
}

pub mod shape_150 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WhatsappCatkitTypeaheadProxy<const __MEX_OPERATION: usize, __MexField0, __MexField1> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub categories: Option<Vec<__MexField0>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub not_a_biz: Option<__MexField1>,
    }
}

pub mod shape_151 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct WhatsappMapsTypeahead<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub items: Option<Vec<__MexField0>>,
    }
}

pub mod shape_152 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupQueryById<
        const __MEX_OPERATION: usize,
        __MexField0,
        __MexField1,
        __MexField2,
        __MexField3,
        __MexField4,
        __MexField5,
    > {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<__MexField1>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_request: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_requests: Option<__MexField2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub missing_participant_identification: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub num_sub_groups: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants: Option<__MexField3>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub properties: Option<__MexField4>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<__MexField5>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_participants_count: Option<i64>,
    }
}

pub mod shape_153 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct Xwa2GroupQueryById<
        const __MEX_OPERATION: usize,
        __MexField0,
        __MexField1,
        __MexField2,
        __MexField3,
        __MexField4,
    > {
        #[serde(rename = "__typename")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub typename: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creation_time: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub creator: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub description: Option<__MexField1>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub membership_approval_request: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub missing_participant_identification: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub participants: Option<__MexField2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub properties: Option<__MexField3>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub subject: Option<__MexField4>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub total_participants_count: Option<i64>,
    }
}

pub mod shape_154 {
    use super::super::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    #[non_exhaustive]
    pub struct XwaOrgGet<const __MEX_OPERATION: usize, __MexField0> {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub org_info: Option<__MexField0>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub status: Option<String>,
    }
}
