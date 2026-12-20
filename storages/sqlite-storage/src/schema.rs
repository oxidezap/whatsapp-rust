// @generated automatically by Diesel CLI.

diesel::table! {
    app_state_keys (key_id, device_id) {
        key_id -> Binary,
        key_data -> Binary,
        device_id -> Integer,
    }
}

diesel::table! {
    app_state_mutation_macs (name, index_mac, device_id) {
        name -> Text,
        version -> BigInt,
        index_mac -> Binary,
        value_mac -> Binary,
        device_id -> Integer,
    }
}

diesel::table! {
    app_state_versions (name, device_id) {
        name -> Text,
        state_data -> Binary,
        device_id -> Integer,
        label_version -> Nullable<BigInt>,
        label_flags -> Nullable<Integer>,
    }
}

diesel::table! {
    base_keys (address, message_id, device_id) {
        address -> Text,
        message_id -> Text,
        base_key -> Binary,
        device_id -> Integer,
        created_at -> Integer,
    }
}

diesel::table! {
    device_registry (user_id, device_id) {
        user_id -> Text,
        devices_json -> Text,
        timestamp -> BigInt,
        phash -> Nullable<Text>,
        device_id -> Integer,
        updated_at -> Integer,
        raw_id -> Nullable<Integer>,
        adv_account_type -> Nullable<Integer>,
    }
}

diesel::table! {
    group_metadata (group_jid, device_id) {
        group_jid -> Text,
        info -> Binary,
        device_id -> Integer,
        updated_at -> BigInt,
    }
}

diesel::table! {
    device (id) {
        id -> Integer,
        lid -> Text,
        pn -> Text,
        push_name -> Text,
        status_privacy -> Nullable<Binary>,
        mobile_session_binding -> Nullable<Binary>,
    }
}

diesel::table! {
    link_preview_settings (device_id) {
        device_id -> Integer,
        disabled -> Nullable<Bool>,
        disabled_at_ms -> BigInt,
        flags -> Integer,
        flags_at_ms -> BigInt,
    }
}

diesel::table! {
    identities (address, device_id) {
        address -> Text,
        key -> Binary,
        device_id -> Integer,
    }
}

diesel::table! {
    lid_pn_mapping (lid, device_id) {
        lid -> Text,
        phone_number -> Text,
        created_at -> BigInt,
        learning_source -> Text,
        updated_at -> BigInt,
        device_id -> Integer,
    }
}

diesel::table! {
    kyber_prekeys (id, device_id) {
        id -> Integer,
        record -> Binary,
        last_resort -> Bool,
        uploaded -> Bool,
        created_at -> BigInt,
        device_id -> Integer,
    }
}

diesel::table! {
    kyber_state (device_id) {
        device_id -> Integer,
        next_key_id -> Integer,
        migrated -> Bool,
        set_start -> Nullable<Integer>,
        set_max_keys -> Nullable<Integer>,
        set_batch -> Nullable<Integer>,
    }
}

diesel::table! {
    prekeys (id, device_id) {
        id -> Integer,
        key -> Binary,
        uploaded -> Bool,
        device_id -> Integer,
    }
}

diesel::table! {
    sender_key_devices (group_jid, device_jid, device_id) {
        group_jid -> Text,
        device_jid -> Text,
        has_key -> Integer,
        device_id -> Integer,
        updated_at -> BigInt,
    }
}

diesel::table! {
    sender_keys (address, device_id) {
        address -> Text,
        record -> Binary,
        device_id -> Integer,
    }
}

diesel::table! {
    sessions (address, device_id) {
        address -> Text,
        record -> Binary,
        device_id -> Integer,
    }
}

diesel::table! {
    signed_prekeys (id, device_id) {
        id -> Integer,
        record -> Binary,
        device_id -> Integer,
    }
}

diesel::table! {
    tc_tokens (jid, device_id) {
        jid -> Text,
        token -> Binary,
        token_timestamp -> BigInt,
        sender_timestamp -> Nullable<BigInt>,
        device_id -> Integer,
        updated_at -> BigInt,
    }
}

diesel::table! {
    sent_messages (chat_jid, message_id, device_id) {
        chat_jid -> Text,
        message_id -> Text,
        payload -> Binary,
        device_id -> Integer,
        created_at -> BigInt,
    }
}

diesel::table! {
    pending_inbound_messages (chat, sender, id, device_id) {
        chat -> Text,
        sender -> Text,
        id -> Text,
        message -> Binary,
        device_id -> Integer,
        inserted_at -> BigInt,
    }
}

diesel::table! {
    msg_secrets (chat, sender, msg_id, device_id) {
        chat -> Text,
        sender -> Text,
        msg_id -> Text,
        secret -> Binary,
        device_id -> Integer,
        expires_at -> BigInt,
        message_ts -> BigInt,
    }
}

diesel::table! {
    wasa_active_roots (device_id, bot_jid) {
        device_id -> Integer,
        bot_jid -> Text,
        root_id -> Nullable<Text>,
        sender_jid -> Nullable<Text>,
        epoch -> Nullable<BigInt>,
        live_ts -> Nullable<BigInt>,
        root_history -> Text,
    }
}

diesel::allow_tables_to_appear_in_same_query!(
    app_state_keys,
    app_state_mutation_macs,
    app_state_versions,
    base_keys,
    device,
    device_registry,
    group_metadata,
    identities,
    kyber_prekeys,
    kyber_state,
    lid_pn_mapping,
    link_preview_settings,
    msg_secrets,
    pending_inbound_messages,
    prekeys,
    sender_key_devices,
    sender_keys,
    sent_messages,
    sessions,
    signed_prekeys,
    tc_tokens,
    wasa_active_roots,
);
