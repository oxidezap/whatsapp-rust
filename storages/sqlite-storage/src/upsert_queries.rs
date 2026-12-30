use diesel::query_builder::{AstPass, Query, QueryFragment, QueryId};
use diesel::query_dsl::RunQueryDsl;
use diesel::result::QueryResult;
use diesel::sql_types::{BigInt, Binary, Bool, Integer, Nullable, Text};
use diesel::sqlite::Sqlite;

#[derive(QueryId)]
pub(crate) struct UpsertReceivedTcToken<'a> {
    pub jid: &'a str,
    pub token: &'a [u8],
    pub token_timestamp: i64,
    pub device_id: i32,
    pub updated_at: i64,
}

impl<Conn> RunQueryDsl<Conn> for UpsertReceivedTcToken<'_> {}

impl QueryFragment<Sqlite> for UpsertReceivedTcToken<'_> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        out.push_sql("INSERT INTO tc_tokens (jid, token, token_timestamp, sender_timestamp, device_id, updated_at) VALUES (");
        out.push_bind_param::<Text, _>(self.jid)?;
        out.push_sql(", ");
        out.push_bind_param::<Binary, _>(self.token)?;
        out.push_sql(", ");
        out.push_bind_param::<BigInt, _>(&self.token_timestamp)?;
        out.push_sql(", NULL, ");
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(", ");
        out.push_bind_param::<BigInt, _>(&self.updated_at)?;
        // A sender-only placeholder accepts the first real token at any timestamp.
        out.push_sql(
            ") ON CONFLICT (jid, device_id) DO UPDATE SET \
             token = excluded.token, token_timestamp = excluded.token_timestamp, \
             updated_at = excluded.updated_at \
             WHERE length(tc_tokens.token) = 0 OR excluded.token_timestamp >= tc_tokens.token_timestamp",
        );
        Ok(())
    }
}

#[derive(QueryId)]
pub(crate) struct UpsertChatLabel<'a> {
    pub device_id: i32,
    pub label: &'a wacore::types::labels::ChatLabel,
}

impl<Conn> RunQueryDsl<Conn> for UpsertChatLabel<'_> {}

impl QueryFragment<Sqlite> for UpsertChatLabel<'_> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        let label = self.label;
        out.push_sql(
            "INSERT INTO chat_label_entries \
             (device_id, label_id, chat_jid, name, color, predefined_id, order_index, is_active, \
              list_type, is_immutable, mute_end_time_ms, action_timestamp_ms) VALUES (",
        );
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(", ");
        out.push_bind_param::<Text, _>(&label.id)?;
        out.push_sql(", '', ");
        out.push_bind_param::<Text, _>(&label.name)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<Integer>, _>(&label.color)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<Integer>, _>(&label.predefined_id)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<Integer>, _>(&label.order_index)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<Bool>, _>(&label.is_active)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<Integer>, _>(&label.list_type)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<Bool>, _>(&label.is_immutable)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<BigInt>, _>(&label.mute_end_time_ms)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<BigInt>, _>(&label.action_timestamp_ms)?;
        out.push_sql(
            ") ON CONFLICT (device_id, label_id, chat_jid) DO UPDATE SET \
             name = excluded.name, color = excluded.color, predefined_id = excluded.predefined_id, \
             order_index = COALESCE(excluded.order_index, chat_label_entries.order_index), \
             is_active = excluded.is_active, list_type = excluded.list_type, \
             is_immutable = excluded.is_immutable, mute_end_time_ms = excluded.mute_end_time_ms, \
             action_timestamp_ms = excluded.action_timestamp_ms",
        );
        Ok(())
    }
}

#[derive(QueryId)]
pub(crate) struct UpsertChatLabelMembership<'a> {
    pub device_id: i32,
    pub label_id: &'a str,
    pub chat_jid: &'a str,
    pub action_timestamp_ms: Option<i64>,
}

impl<Conn> RunQueryDsl<Conn> for UpsertChatLabelMembership<'_> {}

impl QueryFragment<Sqlite> for UpsertChatLabelMembership<'_> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        out.push_sql(
            "INSERT INTO chat_label_entries (device_id, label_id, chat_jid, action_timestamp_ms) VALUES (",
        );
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(", ");
        out.push_bind_param::<Text, _>(&self.label_id)?;
        out.push_sql(", ");
        out.push_bind_param::<Text, _>(&self.chat_jid)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<BigInt>, _>(&self.action_timestamp_ms)?;
        out.push_sql(
            ") ON CONFLICT (device_id, label_id, chat_jid) DO UPDATE SET \
             action_timestamp_ms = excluded.action_timestamp_ms",
        );
        Ok(())
    }
}

#[derive(QueryId)]
pub(crate) struct UpsertAppStateVersion<'a> {
    pub name: &'a str,
    pub data: &'a [u8],
    pub device_id: i32,
}

impl<Conn> RunQueryDsl<Conn> for UpsertAppStateVersion<'_> {}

impl QueryFragment<Sqlite> for UpsertAppStateVersion<'_> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        out.unsafe_to_cache_prepared();
        out.push_sql("INSERT INTO app_state_versions (name, state_data, device_id) VALUES (");
        out.push_bind_param::<Text, _>(&self.name)?;
        out.push_sql(", ");
        out.push_bind_param::<Binary, _>(&self.data)?;
        out.push_sql(", ");
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(
            ") ON CONFLICT (name, device_id) DO UPDATE SET state_data = excluded.state_data",
        );
        Ok(())
    }
}

macro_rules! device_upsert {
    ($first:ident: $first_value:ty => $first_sql:ty, $($column:ident: $value:ty => $sql:ty,)*) => {
        pub(crate) struct DeviceWrite<'a, const UPSERT: bool> {
            pub id: Option<i32>,
            pub $first: $first_value,
            $(pub $column: $value,)*
        }

        impl<const UPSERT: bool> QueryId for DeviceWrite<'_, UPSERT> {
            type QueryId = DeviceWrite<'static, UPSERT>;
            const HAS_STATIC_QUERY_ID: bool = true;
        }

        impl<Conn, const UPSERT: bool> RunQueryDsl<Conn> for DeviceWrite<'_, UPSERT> {}

        impl<const UPSERT: bool> QueryFragment<Sqlite> for DeviceWrite<'_, UPSERT> {
            fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
                out.push_sql(concat!(
                    "INSERT INTO device (id, ", stringify!($first),
                    $(", ", stringify!($column),)*
                    ") VALUES ("
                ));
                out.push_bind_param::<Nullable<Integer>, _>(&self.id)?;
                out.push_sql(", ");
                out.push_bind_param::<$first_sql, _>(&self.$first)?;
                $(
                    out.push_sql(", ");
                    out.push_bind_param::<$sql, _>(&self.$column)?;
                )*
                out.push_sql(")");
                if UPSERT {
                    // Keep the device upsert transient, as with Diesel's DoUpdate.
                    out.unsafe_to_cache_prepared();
                    out.push_sql(concat!(
                        " ON CONFLICT (id) DO UPDATE SET ",
                        stringify!($first), " = excluded.", stringify!($first),
                        $(", ", stringify!($column), " = excluded.", stringify!($column),)*
                    ));
                }
                Ok(())
            }
        }
    };
}

device_upsert! {
    lid: &'a str => Text,
    pn: &'a str => Text,
    registration_id: i32 => Integer,
    noise_key: &'a [u8] => Binary,
    identity_key: &'a [u8] => Binary,
    signed_pre_key: &'a [u8] => Binary,
    signed_pre_key_id: i32 => Integer,
    signed_pre_key_signature: &'a [u8] => Binary,
    adv_secret_key: &'a [u8] => Binary,
    account: Option<&'a [u8]> => Nullable<Binary>,
    push_name: &'a str => Text,
    app_version_primary: i32 => Integer,
    app_version_secondary: i32 => Integer,
    app_version_tertiary: i64 => BigInt,
    app_version_last_fetched_ms: i64 => BigInt,
    edge_routing_info: Option<&'a [u8]> => Nullable<Binary>,
    props_hash: Option<&'a str> => Nullable<Text>,
    next_pre_key_id: i32 => Integer,
    first_unupload_pre_key_id: i32 => Integer,
    server_has_prekeys: bool => Bool,
    nct_salt: Option<&'a [u8]> => Nullable<Binary>,
    mobile_session_binding: Option<&'a [u8]> => Nullable<Binary>,
    status_privacy: Option<&'a [u8]> => Nullable<Binary>,
    server_cert_chain: Option<&'a [u8]> => Nullable<Binary>,
    login_counter: i32 => Integer,
    lid_migrated: bool => Bool,
    last_signed_pre_key_rotation_ms: i64 => BigInt,
    read_receipts_disabled: bool => Bool,
    server_client_expiration: Option<&'a str> => Nullable<Text>,
}

// Diesel scans column names from the start for each named field. Keep the
// positional decoder, SQL types and SELECT list in the same order by construction.
macro_rules! device_projection {
    ($($field:ident: $rust:ty => $sql:ty,)+) => {
        pub(crate) struct DeviceRow {
            $(pub $field: $rust,)+
            pub mobile_session_binding: crate::bounded_mobile_binding::GuardedMobileBinding,
        }

        impl diesel::QueryableByName<Sqlite> for DeviceRow {
            fn build<'a>(row: &impl diesel::row::NamedRow<'a, Sqlite>) -> diesel::deserialize::Result<Self> {
                let mut index = 0usize;
                $(
                    let $field = row.get_value::<$sql, $rust, _>(index)?;
                    index += 1;
                )+
                Ok(Self {
                    $($field,)+
                    mobile_session_binding: row.get_value::<Nullable<Binary>, _, _>(index)?,
                })
            }
        }

        impl QueryFragment<Sqlite> for LoadDevice {
            fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
                out.push_sql(concat!("SELECT ", $(stringify!($field), ", ",)+));
                crate::bounded_mobile_binding::GuardedMobileBindingExpression.walk_ast(out.reborrow())?;
                out.push_sql(" FROM device WHERE id = ");
                out.push_bind_param::<Integer, _>(&self.id)?;
                out.push_sql(" LIMIT 1");
                Ok(())
            }
        }
    };
}

#[derive(QueryId)]
pub(crate) struct LoadDevice {
    pub id: i32,
}

impl Query for LoadDevice {
    type SqlType = diesel::sql_types::Untyped;
}

impl<Conn> RunQueryDsl<Conn> for LoadDevice {}

// Read scalars before taking ownership of buffers so failures need fewer cleanup paths.
device_projection! {
    registration_id: i32 => Integer,
    signed_pre_key_id: i32 => Integer,
    app_version_primary: i32 => Integer,
    app_version_secondary: i32 => Integer,
    app_version_tertiary: i64 => BigInt,
    app_version_last_fetched_ms: i64 => BigInt,
    next_pre_key_id: i32 => Integer,
    server_has_prekeys: bool => Bool,
    login_counter: i32 => Integer,
    first_unupload_pre_key_id: i32 => Integer,
    lid_migrated: bool => Bool,
    last_signed_pre_key_rotation_ms: i64 => BigInt,
    read_receipts_disabled: bool => Bool,
    lid: String => Text,
    pn: String => Text,
    noise_key: Vec<u8> => Binary,
    identity_key: Vec<u8> => Binary,
    signed_pre_key: Vec<u8> => Binary,
    signed_pre_key_signature: Vec<u8> => Binary,
    adv_secret_key: Vec<u8> => Binary,
    account: Option<Vec<u8>> => Nullable<Binary>,
    push_name: String => Text,
    edge_routing_info: Option<Vec<u8>> => Nullable<Binary>,
    props_hash: Option<String> => Nullable<Text>,
    nct_salt: Option<Vec<u8>> => Nullable<Binary>,
    server_cert_chain: Option<Vec<u8>> => Nullable<Binary>,
    server_client_expiration: Option<String> => Nullable<Text>,
    status_privacy: Option<Vec<u8>> => Nullable<Binary>,
}

pub(crate) struct InsertMissingPendingId<const TIMED: bool>;

pub(crate) struct InsertMissingPending<'a, const TIMED: bool> {
    pub chat: &'a str,
    pub sender: &'a str,
    pub id: &'a str,
    pub message: &'a [u8],
    pub device_id: i32,
    pub timestamp: i64,
}

impl<const TIMED: bool> QueryId for InsertMissingPending<'_, TIMED> {
    type QueryId = InsertMissingPendingId<TIMED>;
    const HAS_STATIC_QUERY_ID: bool = true;
}

impl<Conn, const TIMED: bool> RunQueryDsl<Conn> for InsertMissingPending<'_, TIMED> {}

impl<const TIMED: bool> QueryFragment<Sqlite> for InsertMissingPending<'_, TIMED> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        out.push_sql("INSERT INTO pending_inbound_messages (chat, sender, id, message, device_id");
        if TIMED {
            out.push_sql(", inserted_at");
        }
        out.push_sql(") VALUES (");
        out.push_bind_param::<Text, _>(&self.chat)?;
        out.push_sql(", ");
        out.push_bind_param::<Text, _>(&self.sender)?;
        out.push_sql(", ");
        out.push_bind_param::<Text, _>(&self.id)?;
        out.push_sql(", ");
        out.push_bind_param::<Binary, _>(&self.message)?;
        out.push_sql(", ");
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        if TIMED {
            out.push_sql(", ");
            out.push_bind_param::<BigInt, _>(&self.timestamp)?;
        }
        out.push_sql(") ON CONFLICT (chat, sender, id, device_id) DO NOTHING");
        Ok(())
    }
}

/// Static query identifier for `UpsertSession`.
#[derive(Debug, Clone, Copy)]
pub struct UpsertSessionQuery;

impl QueryId for UpsertSessionQuery {
    type QueryId = Self;
    const HAS_STATIC_QUERY_ID: bool = true;
}

/// Typed UPSERT statement for the `sessions` table.
///
/// Invariant SQL and bind order ensure safe caching in Diesel's per-connection
/// statement cache. Uses SQLite `excluded.record` to avoid double-binding the
/// payload blob between `VALUES` and `DO UPDATE SET`.
#[derive(Debug)]
pub struct UpsertSession<'a> {
    pub address: &'a str,
    pub record: &'a [u8],
    pub device_id: i32,
}

impl<'a> QueryId for UpsertSession<'a> {
    type QueryId = UpsertSessionQuery;
    const HAS_STATIC_QUERY_ID: bool = true;
}

impl<Conn> RunQueryDsl<Conn> for UpsertSession<'_> {}

impl<'a> QueryFragment<Sqlite> for UpsertSession<'a> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        out.push_sql("INSERT INTO \"sessions\" (\"address\", \"record\", \"device_id\") VALUES (");
        out.push_bind_param::<Text, _>(&self.address)?;
        out.push_sql(", ");
        out.push_bind_param::<Binary, _>(&self.record)?;
        out.push_sql(", ");
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(
            ") ON CONFLICT (\"address\", \"device_id\") DO UPDATE SET \"record\" = excluded.\"record\"",
        );
        Ok(())
    }
}

/// Static query identifier for `UpsertLidPnMapping`.
#[derive(Debug, Clone, Copy)]
pub struct UpsertLidPnMappingQuery;

impl QueryId for UpsertLidPnMappingQuery {
    type QueryId = Self;
    const HAS_STATIC_QUERY_ID: bool = true;
}

/// Fixed SQL and bind order let the connection reuse the prepared statement.
#[derive(Debug)]
pub struct UpsertLidPnMapping<'a> {
    pub entry: &'a wacore::store::traits::LidPnMappingEntry,
    pub device_id: i32,
}

impl QueryId for UpsertLidPnMapping<'_> {
    type QueryId = UpsertLidPnMappingQuery;
    const HAS_STATIC_QUERY_ID: bool = true;
}

impl<Conn> RunQueryDsl<Conn> for UpsertLidPnMapping<'_> {}

impl QueryFragment<Sqlite> for UpsertLidPnMapping<'_> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        out.push_sql("INSERT INTO \"lid_pn_mapping\" (\"lid\", \"phone_number\", \"created_at\", \"learning_source\", \"updated_at\", \"device_id\") VALUES (");
        out.push_bind_param::<Text, _>(&self.entry.lid)?;
        out.push_sql(", ");
        out.push_bind_param::<Text, _>(&self.entry.phone_number)?;
        out.push_sql(", ");
        out.push_bind_param::<BigInt, _>(&self.entry.created_at)?;
        out.push_sql(", ");
        out.push_bind_param::<Text, _>(&self.entry.learning_source)?;
        out.push_sql(", ");
        out.push_bind_param::<BigInt, _>(&self.entry.updated_at)?;
        out.push_sql(", ");
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(") ON CONFLICT (\"lid\", \"device_id\") DO UPDATE SET \"phone_number\" = excluded.\"phone_number\", \"learning_source\" = excluded.\"learning_source\", \"updated_at\" = excluded.\"updated_at\"");
        Ok(())
    }
}

/// Static query identifier for `UpsertIdentity`.
#[derive(Debug, Clone, Copy)]
pub struct UpsertIdentityQuery;

impl QueryId for UpsertIdentityQuery {
    type QueryId = Self;
    const HAS_STATIC_QUERY_ID: bool = true;
}

/// Typed UPSERT statement for the `identities` table.
#[derive(Debug)]
pub struct UpsertIdentity<'a> {
    pub address: &'a str,
    pub key: &'a [u8],
    pub device_id: i32,
}

impl<'a> QueryId for UpsertIdentity<'a> {
    type QueryId = UpsertIdentityQuery;
    const HAS_STATIC_QUERY_ID: bool = true;
}

impl<Conn> RunQueryDsl<Conn> for UpsertIdentity<'_> {}

impl<'a> QueryFragment<Sqlite> for UpsertIdentity<'a> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        out.push_sql("INSERT INTO \"identities\" (\"address\", \"key\", \"device_id\") VALUES (");
        out.push_bind_param::<Text, _>(&self.address)?;
        out.push_sql(", ");
        out.push_bind_param::<Binary, _>(&self.key)?;
        out.push_sql(", ");
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(
            ") ON CONFLICT (\"address\", \"device_id\") DO UPDATE SET \"key\" = excluded.\"key\"",
        );
        Ok(())
    }
}

/// Static query identifier for `UpsertSenderKey`.
#[derive(Debug, Clone, Copy)]
pub struct UpsertSenderKeyQuery;

impl QueryId for UpsertSenderKeyQuery {
    type QueryId = Self;
    const HAS_STATIC_QUERY_ID: bool = true;
}

/// Typed UPSERT statement for the `sender_keys` table.
#[derive(Debug)]
pub struct UpsertSenderKey<'a> {
    pub address: &'a str,
    pub record: &'a [u8],
    pub device_id: i32,
}

impl<'a> QueryId for UpsertSenderKey<'a> {
    type QueryId = UpsertSenderKeyQuery;
    const HAS_STATIC_QUERY_ID: bool = true;
}

impl<Conn> RunQueryDsl<Conn> for UpsertSenderKey<'_> {}

impl<'a> QueryFragment<Sqlite> for UpsertSenderKey<'a> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        out.push_sql(
            "INSERT INTO \"sender_keys\" (\"address\", \"record\", \"device_id\") VALUES (",
        );
        out.push_bind_param::<Text, _>(&self.address)?;
        out.push_sql(", ");
        out.push_bind_param::<Binary, _>(&self.record)?;
        out.push_sql(", ");
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(
            ") ON CONFLICT (\"address\", \"device_id\") DO UPDATE SET \"record\" = excluded.\"record\"",
        );
        Ok(())
    }
}

/// Fixed SQL and bind order let Diesel cache the sender-key status upsert.
#[derive(Debug, QueryId)]
pub struct UpsertSenderKeyStatus<'a> {
    pub group_jid: &'a str,
    pub device_jid: &'a str,
    pub has_key: i32,
    pub device_id: i32,
    pub updated_at: i64,
}

impl<Conn> RunQueryDsl<Conn> for UpsertSenderKeyStatus<'_> {}

impl QueryFragment<Sqlite> for UpsertSenderKeyStatus<'_> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        out.push_sql("INSERT INTO sender_key_devices (group_jid, device_jid, has_key, device_id, updated_at) VALUES (");
        out.push_bind_param::<Text, _>(&self.group_jid)?;
        out.push_sql(", ");
        out.push_bind_param::<Text, _>(&self.device_jid)?;
        out.push_sql(", ");
        out.push_bind_param::<Integer, _>(&self.has_key)?;
        out.push_sql(", ");
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(", ");
        out.push_bind_param::<BigInt, _>(&self.updated_at)?;
        out.push_sql(") ON CONFLICT (group_jid, device_jid, device_id) DO UPDATE SET has_key = excluded.has_key, updated_at = excluded.updated_at");
        Ok(())
    }
}

#[derive(Debug, QueryId)]
pub(crate) struct UpsertSenderKeyStatusBatch<'a> {
    pub group_jid: &'a str,
    pub entries: &'a [(String, bool)],
    pub device_id: i32,
    pub updated_at: i64,
}

impl<Conn> RunQueryDsl<Conn> for UpsertSenderKeyStatusBatch<'_> {}

impl QueryFragment<Sqlite> for UpsertSenderKeyStatusBatch<'_> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        out.unsafe_to_cache_prepared();
        out.push_sql("INSERT INTO sender_key_devices (group_jid, device_id, updated_at, device_jid, has_key) VALUES ");
        for (index, (device_jid, has_key)) in self.entries.iter().enumerate() {
            if index == 0 {
                out.push_sql("(");
                out.push_bind_param::<Text, _>(&self.group_jid)?;
                out.push_sql(", ");
                out.push_bind_param::<Integer, _>(&self.device_id)?;
                out.push_sql(", ");
                out.push_bind_param::<BigInt, _>(&self.updated_at)?;
                out.push_sql(", ");
            } else {
                // SQLite reuses the first row's group, scope and timestamp.
                out.push_sql(", (?1, ?2, ?3, ");
            }
            out.push_bind_param::<Text, _>(device_jid)?;
            out.push_sql(", ");
            out.push_bind_param::<Bool, _>(has_key)?;
            out.push_sql(")");
        }
        out.push_sql(" ON CONFLICT (group_jid, device_jid, device_id) DO UPDATE SET has_key = excluded.has_key, updated_at = excluded.updated_at");
        Ok(())
    }
}

/// Static query identifier for `UpsertDeviceRegistry`.
#[derive(Debug, Clone, Copy)]
pub struct UpsertDeviceRegistryQuery;

impl QueryId for UpsertDeviceRegistryQuery {
    type QueryId = Self;
    const HAS_STATIC_QUERY_ID: bool = true;
}

/// Typed UPSERT statement for the `device_registry` table.
///
/// Invariant parameter count and types ensure that optional fields
/// (`phash`, `raw_id`, `adv_account_type`) generate the exact same SQL
/// placeholder sequence whether `Some` or `None`. The account type is
/// assigned directly from the excluded row, so `Store` writes its
/// value and `Clear` writes NULL in the same statement.
#[derive(Debug)]
pub struct UpsertDeviceRegistryTyped<'a> {
    pub user_id: &'a str,
    pub devices_json: &'a str,
    pub timestamp: i64,
    pub phash: Option<&'a str>,
    pub device_id: i32,
    pub updated_at: i32,
    pub raw_id: Option<i32>,
    pub adv_account_type: Option<i32>,
}

impl<'a> QueryId for UpsertDeviceRegistryTyped<'a> {
    type QueryId = UpsertDeviceRegistryQuery;
    const HAS_STATIC_QUERY_ID: bool = true;
}

impl<Conn> RunQueryDsl<Conn> for UpsertDeviceRegistryTyped<'_> {}

impl<'a> QueryFragment<Sqlite> for UpsertDeviceRegistryTyped<'a> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        out.push_sql(
            "INSERT INTO \"device_registry\" (\
             \"user_id\", \"devices_json\", \"timestamp\", \"phash\", \"device_id\", \"updated_at\", \"raw_id\", \"adv_account_type\"\
             ) VALUES (",
        );
        out.push_bind_param::<Text, _>(&self.user_id)?;
        out.push_sql(", ");
        out.push_bind_param::<Text, _>(&self.devices_json)?;
        out.push_sql(", ");
        out.push_bind_param::<BigInt, _>(&self.timestamp)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<Text>, _>(&self.phash)?;
        out.push_sql(", ");
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(", ");
        out.push_bind_param::<Integer, _>(&self.updated_at)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<Integer>, _>(&self.raw_id)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<Integer>, _>(&self.adv_account_type)?;
        out.push_sql(
            ") ON CONFLICT (\"user_id\", \"device_id\") DO UPDATE SET \
             \"devices_json\" = excluded.\"devices_json\", \
             \"timestamp\" = excluded.\"timestamp\", \
             \"phash\" = excluded.\"phash\", \
             \"updated_at\" = excluded.\"updated_at\", \
             \"raw_id\" = excluded.\"raw_id\", \
             \"adv_account_type\" = excluded.\"adv_account_type\"",
        );
        Ok(())
    }
}

/// Static query identifier for `UpsertDeviceRegistryPreserve`.
#[derive(Debug, Clone, Copy)]
pub struct UpsertDeviceRegistryPreserveQuery;

impl QueryId for UpsertDeviceRegistryPreserveQuery {
    type QueryId = Self;
    const HAS_STATIC_QUERY_ID: bool = true;
}

/// Preserve-shape UPSERT: the original seven-bind statement with no
/// account-type column anywhere, so SQLite prepares exactly the
/// pre-typing SQL and the stored value survives by omission.
#[derive(Debug)]
pub struct UpsertDeviceRegistryPreserve<'a> {
    pub user_id: &'a str,
    pub devices_json: &'a str,
    pub timestamp: i64,
    pub phash: Option<&'a str>,
    pub device_id: i32,
    pub updated_at: i32,
    pub raw_id: Option<i32>,
}

impl<'a> QueryId for UpsertDeviceRegistryPreserve<'a> {
    type QueryId = UpsertDeviceRegistryPreserveQuery;
    const HAS_STATIC_QUERY_ID: bool = true;
}

impl<Conn> RunQueryDsl<Conn> for UpsertDeviceRegistryPreserve<'_> {}

impl<'a> QueryFragment<Sqlite> for UpsertDeviceRegistryPreserve<'a> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        out.push_sql(
            "INSERT INTO \"device_registry\" (\
             \"user_id\", \"devices_json\", \"timestamp\", \"phash\", \"device_id\", \"updated_at\", \"raw_id\"\
             ) VALUES (",
        );
        out.push_bind_param::<Text, _>(&self.user_id)?;
        out.push_sql(", ");
        out.push_bind_param::<Text, _>(&self.devices_json)?;
        out.push_sql(", ");
        out.push_bind_param::<BigInt, _>(&self.timestamp)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<Text>, _>(&self.phash)?;
        out.push_sql(", ");
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(", ");
        out.push_bind_param::<Integer, _>(&self.updated_at)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<Integer>, _>(&self.raw_id)?;
        out.push_sql(
            ") ON CONFLICT (\"user_id\", \"device_id\") DO UPDATE SET \
             \"devices_json\" = excluded.\"devices_json\", \
             \"timestamp\" = excluded.\"timestamp\", \
             \"phash\" = excluded.\"phash\", \
             \"updated_at\" = excluded.\"updated_at\", \
             \"raw_id\" = excluded.\"raw_id\"",
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct UpsertPrekeyQuery;

impl QueryId for UpsertPrekeyQuery {
    type QueryId = Self;
    const HAS_STATIC_QUERY_ID: bool = true;
}

#[derive(Debug)]
pub struct UpsertPrekey<'a> {
    pub id: i32,
    pub key: &'a [u8],
    pub uploaded: bool,
    pub device_id: i32,
}

impl QueryId for UpsertPrekey<'_> {
    type QueryId = UpsertPrekeyQuery;
    const HAS_STATIC_QUERY_ID: bool = true;
}

impl<Conn> RunQueryDsl<Conn> for UpsertPrekey<'_> {}

impl QueryFragment<Sqlite> for UpsertPrekey<'_> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        out.push_sql("INSERT INTO prekeys (id, key, uploaded, device_id) VALUES (");
        out.push_bind_param::<Integer, _>(&self.id)?;
        out.push_sql(", ");
        out.push_bind_param::<Binary, _>(&self.key)?;
        out.push_sql(", ");
        out.push_bind_param::<Bool, _>(&self.uploaded)?;
        out.push_sql(", ");
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(
            ") ON CONFLICT (id, device_id) DO UPDATE SET \
             key = excluded.key, uploaded = excluded.uploaded",
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct UpsertMsgSecretQuery;

impl QueryId for UpsertMsgSecretQuery {
    type QueryId = Self;
    const HAS_STATIC_QUERY_ID: bool = true;
}

#[derive(Debug)]
pub struct UpsertMsgSecret<'a> {
    pub entry: &'a wacore::store::traits::MsgSecretEntry,
    pub device_id: i32,
}

impl QueryId for UpsertMsgSecret<'_> {
    type QueryId = UpsertMsgSecretQuery;
    const HAS_STATIC_QUERY_ID: bool = true;
}

impl<Conn> RunQueryDsl<Conn> for UpsertMsgSecret<'_> {}

impl QueryFragment<Sqlite> for UpsertMsgSecret<'_> {
    fn walk_ast<'b>(&'b self, out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        write_msg_secrets(
            out,
            &self.device_id,
            SecretRows::Messages(std::slice::from_ref(self.entry)),
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) enum SecretRows<'a> {
    Messages(&'a [wacore::store::traits::MsgSecretEntry]),
    Wasa {
        chat: &'a str,
        entries: &'a [(String, String, wacore::store::traits::MessageSecret)],
        timestamp: &'a i64,
    },
}

pub(crate) struct UpsertMsgSecretBatch<'a> {
    pub device_id: i32,
    pub rows: SecretRows<'a>,
}

impl QueryId for UpsertMsgSecretBatch<'_> {
    type QueryId = ();
    const HAS_STATIC_QUERY_ID: bool = false;
}

impl<Conn> RunQueryDsl<Conn> for UpsertMsgSecretBatch<'_> {}

impl QueryFragment<Sqlite> for UpsertMsgSecretBatch<'_> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        out.unsafe_to_cache_prepared();
        write_msg_secrets(out, &self.device_id, self.rows)
    }
}

fn write_msg_secrets<'b>(
    mut out: AstPass<'_, 'b, Sqlite>,
    device_id: &'b i32,
    rows: SecretRows<'b>,
) -> QueryResult<()> {
    out.push_sql("INSERT INTO msg_secrets (device_id, chat, sender, msg_id, secret, expires_at, message_ts) VALUES ");
    let mut first = true;
    let mut row = |chat: &'b str,
                   sender: &'b str,
                   id: &'b str,
                   secret: &'b [u8],
                   expires_at: &'b i64,
                   message_ts: &'b i64|
     -> QueryResult<()> {
        if first {
            first = false;
            out.push_sql("(");
            out.push_bind_param::<Integer, _>(device_id)?;
            out.push_sql(", ");
        } else {
            out.push_sql(", (?1, ");
        }
        out.push_bind_param::<Text, _>(chat)?;
        out.push_sql(", ");
        out.push_bind_param::<Text, _>(sender)?;
        out.push_sql(", ");
        out.push_bind_param::<Text, _>(id)?;
        out.push_sql(", ");
        out.push_bind_param::<Binary, _>(secret)?;
        out.push_sql(", ");
        out.push_bind_param::<BigInt, _>(expires_at)?;
        out.push_sql(", ");
        out.push_bind_param::<BigInt, _>(message_ts)?;
        out.push_sql(")");
        Ok(())
    };
    match rows {
        SecretRows::Messages(entries) => {
            for entry in entries {
                row(
                    &entry.chat,
                    &entry.sender,
                    &entry.msg_id,
                    entry.secret.as_bytes(),
                    &entry.expires_at,
                    &entry.message_ts,
                )?;
            }
        }
        SecretRows::Wasa {
            chat,
            entries,
            timestamp,
        } => {
            for (sender, root_id, secret) in entries {
                row(chat, sender, root_id, secret.as_bytes(), &0, timestamp)?;
            }
        }
    }
    // A zero expiry means forever. Replays can only extend a finite deadline.
    out.push_sql(
        " ON CONFLICT (chat, sender, msg_id, device_id) DO UPDATE SET \
         secret = excluded.secret, \
         expires_at = CASE WHEN msg_secrets.expires_at = 0 OR excluded.expires_at = 0 THEN 0 \
         ELSE MAX(msg_secrets.expires_at, excluded.expires_at) END, \
         message_ts = MAX(msg_secrets.message_ts, excluded.message_ts)",
    );
    Ok(())
}

#[derive(QueryId)]
pub(crate) struct LoadWasaRoot<'a> {
    pub device_id: i32,
    pub bot_jid: &'a str,
}

impl Query for LoadWasaRoot<'_> {
    type SqlType = (
        Nullable<Text>,
        Nullable<Text>,
        Nullable<BigInt>,
        Nullable<BigInt>,
        Text,
    );
}

impl<Conn> RunQueryDsl<Conn> for LoadWasaRoot<'_> {}

impl QueryFragment<Sqlite> for LoadWasaRoot<'_> {
    fn walk_ast<'a>(&'a self, mut out: AstPass<'_, 'a, Sqlite>) -> QueryResult<()> {
        out.push_sql(
            "SELECT root_id, sender_jid, epoch, live_ts, root_history \
             FROM wasa_active_roots WHERE device_id = ",
        );
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(" AND bot_jid = ");
        out.push_bind_param::<Text, _>(self.bot_jid)?;
        Ok(())
    }
}

#[derive(QueryId)]
pub(crate) struct UpsertWasaRoot<'a> {
    pub device_id: i32,
    pub bot_jid: &'a str,
    pub root_id: Option<&'a str>,
    pub sender_jid: Option<&'a str>,
    pub epoch: Option<i64>,
    pub live_ts: Option<i64>,
    pub history: &'a str,
}

impl<Conn> RunQueryDsl<Conn> for UpsertWasaRoot<'_> {}

impl QueryFragment<Sqlite> for UpsertWasaRoot<'_> {
    fn walk_ast<'a>(&'a self, mut out: AstPass<'_, 'a, Sqlite>) -> QueryResult<()> {
        out.push_sql(
            "INSERT INTO wasa_active_roots \
             (device_id, bot_jid, root_id, sender_jid, epoch, live_ts, root_history) VALUES (",
        );
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(", ");
        out.push_bind_param::<Text, _>(self.bot_jid)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<Text>, _>(&self.root_id)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<Text>, _>(&self.sender_jid)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<BigInt>, _>(&self.epoch)?;
        out.push_sql(", ");
        out.push_bind_param::<Nullable<BigInt>, _>(&self.live_ts)?;
        out.push_sql(", ");
        out.push_bind_param::<Text, _>(self.history)?;
        out.push_sql(
            ") ON CONFLICT (device_id, bot_jid) DO UPDATE SET \
             root_id = excluded.root_id, sender_jid = excluded.sender_jid, \
             epoch = excluded.epoch, live_ts = excluded.live_ts, \
             root_history = excluded.root_history",
        );
        Ok(())
    }
}

#[derive(QueryId)]
pub(crate) struct DeleteMsgSecret<'a> {
    pub device_id: i32,
    pub chat: &'a str,
    pub sender: &'a str,
    pub msg_id: &'a str,
}

impl<Conn> RunQueryDsl<Conn> for DeleteMsgSecret<'_> {}

impl QueryFragment<Sqlite> for DeleteMsgSecret<'_> {
    fn walk_ast<'a>(&'a self, mut out: AstPass<'_, 'a, Sqlite>) -> QueryResult<()> {
        out.push_sql("DELETE FROM msg_secrets WHERE device_id = ");
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(" AND chat = ");
        out.push_bind_param::<Text, _>(self.chat)?;
        out.push_sql(" AND sender = ");
        out.push_bind_param::<Text, _>(self.sender)?;
        out.push_sql(" AND msg_id = ");
        out.push_bind_param::<Text, _>(self.msg_id)?;
        Ok(())
    }
}

#[derive(QueryId)]
pub(crate) struct UpsertAppStateMacBatch<'a> {
    pub name: &'a str,
    pub version: i64,
    pub device_id: i32,
    pub first: &'a wacore::appstate::processor::AppStateMutationMAC,
    pub rest: &'a [wacore::appstate::processor::AppStateMutationMAC],
}

impl<Conn> RunQueryDsl<Conn> for UpsertAppStateMacBatch<'_> {}

impl QueryFragment<Sqlite> for UpsertAppStateMacBatch<'_> {
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
        out.unsafe_to_cache_prepared();
        out.push_sql(
            "INSERT INTO app_state_mutation_macs (name, version, device_id, index_mac, value_mac) VALUES (",
        );
        out.push_bind_param::<Text, _>(self.name)?;
        out.push_sql(", ");
        out.push_bind_param::<BigInt, _>(&self.version)?;
        out.push_sql(", ");
        out.push_bind_param::<Integer, _>(&self.device_id)?;
        out.push_sql(", ");
        out.push_bind_param::<Binary, _>(self.first.index_mac.as_slice())?;
        out.push_sql(", ");
        out.push_bind_param::<Binary, _>(self.first.value_mac.as_slice())?;
        out.push_sql(")");
        for row in self.rest {
            out.push_sql(", (?1, ?2, ?3, ");
            out.push_bind_param::<Binary, _>(row.index_mac.as_slice())?;
            out.push_sql(", ");
            out.push_bind_param::<Binary, _>(row.value_mac.as_slice())?;
            out.push_sql(")");
        }
        out.push_sql(
            " ON CONFLICT (name, index_mac, device_id) DO UPDATE SET \
             version = excluded.version, value_mac = excluded.value_mac",
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diesel::connection::SimpleConnection;
    use diesel::prelude::*;
    use diesel::sqlite::SqliteConnection;

    #[test]
    fn test_upsert_session_sql_invariance() {
        let q1 = UpsertSession {
            address: "1234@s.whatsapp.net",
            record: b"record1",
            device_id: 0,
        };
        let q2 = UpsertSession {
            address: "5678@s.whatsapp.net",
            record: b"record2_longer_than_before",
            device_id: 1,
        };
        let s1 = diesel::debug_query::<Sqlite, _>(&q1).to_string();
        let s2 = diesel::debug_query::<Sqlite, _>(&q2).to_string();
        let sql1 = s1.split(" -- binds:").next().unwrap();
        let sql2 = s2.split(" -- binds:").next().unwrap();
        assert_eq!(sql1, sql2);
        assert_eq!(
            sql1,
            "INSERT INTO \"sessions\" (\"address\", \"record\", \"device_id\") VALUES (?, ?, ?) \
             ON CONFLICT (\"address\", \"device_id\") DO UPDATE SET \"record\" = excluded.\"record\""
        );
    }

    #[test]
    fn test_upsert_identity_sql_invariance() {
        let q1 = UpsertIdentity {
            address: "user1",
            key: b"key1",
            device_id: 0,
        };
        let q2 = UpsertIdentity {
            address: "user2",
            key: b"key2",
            device_id: 2,
        };
        let s1 = diesel::debug_query::<Sqlite, _>(&q1).to_string();
        let s2 = diesel::debug_query::<Sqlite, _>(&q2).to_string();
        let sql1 = s1.split(" -- binds:").next().unwrap();
        let sql2 = s2.split(" -- binds:").next().unwrap();
        assert_eq!(sql1, sql2);
        assert_eq!(
            sql1,
            "INSERT INTO \"identities\" (\"address\", \"key\", \"device_id\") VALUES (?, ?, ?) \
             ON CONFLICT (\"address\", \"device_id\") DO UPDATE SET \"key\" = excluded.\"key\""
        );
    }

    #[test]
    fn test_upsert_sender_key_sql_invariance() {
        let q1 = UpsertSenderKey {
            address: "group1",
            record: b"sk1",
            device_id: 0,
        };
        let q2 = UpsertSenderKey {
            address: "group2",
            record: b"sk2",
            device_id: 3,
        };
        let s1 = diesel::debug_query::<Sqlite, _>(&q1).to_string();
        let s2 = diesel::debug_query::<Sqlite, _>(&q2).to_string();
        let sql1 = s1.split(" -- binds:").next().unwrap();
        let sql2 = s2.split(" -- binds:").next().unwrap();
        assert_eq!(sql1, sql2);
        assert_eq!(
            sql1,
            "INSERT INTO \"sender_keys\" (\"address\", \"record\", \"device_id\") VALUES (?, ?, ?) \
             ON CONFLICT (\"address\", \"device_id\") DO UPDATE SET \"record\" = excluded.\"record\""
        );
    }

    #[test]
    fn test_upsert_device_registry_sql_invariance_some_and_none() {
        let q_some = UpsertDeviceRegistryTyped {
            user_id: "user1",
            devices_json: "{}",
            timestamp: 100,
            phash: Some("phash1"),
            device_id: 0,
            updated_at: 200,
            raw_id: Some(42),
            adv_account_type: Some(1),
        };
        let q_none = UpsertDeviceRegistryTyped {
            user_id: "user2",
            devices_json: "[]",
            timestamp: 101,
            phash: None,
            device_id: 1,
            updated_at: 201,
            raw_id: None,
            adv_account_type: None,
        };

        let s_some = diesel::debug_query::<Sqlite, _>(&q_some).to_string();
        let s_none = diesel::debug_query::<Sqlite, _>(&q_none).to_string();
        let sql_template_some = s_some.split(" -- binds:").next().unwrap();
        let sql_template_none = s_none.split(" -- binds:").next().unwrap();
        assert_eq!(sql_template_some, sql_template_none);
        let preserve = UpsertDeviceRegistryPreserve {
            user_id: "user9",
            devices_json: "{}",
            timestamp: 102,
            phash: None,
            device_id: 2,
            updated_at: 202,
            raw_id: None,
        };
        let preserve_sql = diesel::debug_query::<Sqlite, _>(&preserve).to_string();
        let preserve_template = preserve_sql.split(" -- binds:").next().unwrap();
        assert!(
            !preserve_template.contains("adv_account_type"),
            "preserve shape carries no account-type column: {preserve_template}"
        );
        assert_eq!(
            sql_template_some,
            "INSERT INTO \"device_registry\" (\
             \"user_id\", \"devices_json\", \"timestamp\", \"phash\", \"device_id\", \"updated_at\", \"raw_id\", \"adv_account_type\"\
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (\"user_id\", \"device_id\") DO UPDATE SET \
             \"devices_json\" = excluded.\"devices_json\", \
             \"timestamp\" = excluded.\"timestamp\", \
             \"phash\" = excluded.\"phash\", \
             \"updated_at\" = excluded.\"updated_at\", \
             \"raw_id\" = excluded.\"raw_id\", \
             \"adv_account_type\" = excluded.\"adv_account_type\""
        );
    }

    #[test]
    fn test_static_query_ids_unique() {
        use std::any::TypeId;
        let ids = [
            TypeId::of::<<UpsertSession as QueryId>::QueryId>(),
            TypeId::of::<<UpsertIdentity as QueryId>::QueryId>(),
            TypeId::of::<<UpsertSenderKey as QueryId>::QueryId>(),
            TypeId::of::<<UpsertDeviceRegistryTyped as QueryId>::QueryId>(),
            TypeId::of::<<UpsertDeviceRegistryPreserve as QueryId>::QueryId>(),
            TypeId::of::<<UpsertPrekey as QueryId>::QueryId>(),
            TypeId::of::<<UpsertMsgSecret as QueryId>::QueryId>(),
        ];
        for (i, id) in ids.iter().enumerate() {
            for other in &ids[i + 1..] {
                assert_ne!(id, other);
            }
        }

        const { assert!(<UpsertSession as QueryId>::HAS_STATIC_QUERY_ID) };
        const { assert!(<UpsertIdentity as QueryId>::HAS_STATIC_QUERY_ID) };
        const { assert!(<UpsertSenderKey as QueryId>::HAS_STATIC_QUERY_ID) };
        const { assert!(<UpsertDeviceRegistryTyped as QueryId>::HAS_STATIC_QUERY_ID) };
        const { assert!(<UpsertPrekey as QueryId>::HAS_STATIC_QUERY_ID) };
        const { assert!(<UpsertMsgSecret as QueryId>::HAS_STATIC_QUERY_ID) };
    }

    #[test]
    fn test_diesel_upsert_execution_and_cache_reuse() {
        let mut conn = SqliteConnection::establish(":memory:").expect("in-memory db");
        conn.batch_execute(
            "CREATE TABLE sessions (
                address TEXT NOT NULL,
                record BLOB NOT NULL,
                device_id INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (address, device_id)
            );",
        )
        .expect("create table");

        // First execution - prepares and caches
        let rows1 = UpsertSession {
            address: "user@s.whatsapp.net",
            record: b"initial_session",
            device_id: 0,
        }
        .execute(&mut conn)
        .expect("execute 1");
        assert_eq!(rows1, 1);

        // Second execution - reuses cached prepared statement, updates row
        let rows2 = UpsertSession {
            address: "user@s.whatsapp.net",
            record: b"updated_session",
            device_id: 0,
        }
        .execute(&mut conn)
        .expect("execute 2");
        assert_eq!(rows2, 1);

        // Third execution - different device_id, inserts new row
        let rows3 = UpsertSession {
            address: "user@s.whatsapp.net",
            record: b"device_1_session",
            device_id: 1,
        }
        .execute(&mut conn)
        .expect("execute 3");
        assert_eq!(rows3, 1);

        // Verify data
        use diesel::dsl::sql;
        let count: i64 = diesel::select(sql::<BigInt>("count(*) FROM sessions"))
            .get_result(&mut conn)
            .expect("count");
        assert_eq!(count, 2);
    }

    #[test]
    fn test_device_registry_null_transitions() {
        let mut conn = SqliteConnection::establish(":memory:").expect("in-memory db");
        conn.batch_execute(
            "CREATE TABLE device_registry (
                user_id TEXT NOT NULL,
                devices_json TEXT NOT NULL,
                timestamp INTEGER NOT NULL,
                phash TEXT,
                device_id INTEGER NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL,
                raw_id INTEGER,
                adv_account_type INTEGER,
                PRIMARY KEY (user_id, device_id)
            );",
        )
        .expect("create table");

        // 1. Insert with Some(phash), Some(raw_id) and adv_account_type E2EE (0)
        UpsertDeviceRegistryTyped {
            user_id: "user1",
            devices_json: "[1,2]",
            timestamp: 100,
            phash: Some("phash_v1"),
            device_id: 0,
            updated_at: 1000,
            raw_id: Some(777),
            adv_account_type: Some(0),
        }
        .execute(&mut conn)
        .expect("insert");

        #[derive(QueryableByName, Debug, PartialEq)]
        struct RegistryRow {
            #[diesel(sql_type = Text)]
            devices_json: String,
            #[diesel(sql_type = Nullable<Text>)]
            phash: Option<String>,
            #[diesel(sql_type = Nullable<Integer>)]
            raw_id: Option<i32>,
            #[diesel(sql_type = Nullable<Integer>)]
            adv_account_type: Option<i32>,
        }

        let row: RegistryRow = diesel::sql_query(
            "SELECT devices_json, phash, raw_id, adv_account_type FROM device_registry WHERE user_id = 'user1'",
        )
        .get_result(&mut conn)
        .expect("read 1");
        assert_eq!(row.phash.as_deref(), Some("phash_v1"));
        assert_eq!(row.raw_id, Some(777));
        assert_eq!(row.adv_account_type, Some(0));

        // 2. Typed update with None writes NULL for every optional
        // field, including the account type (the Clear shape).
        UpsertDeviceRegistryTyped {
            user_id: "user1",
            devices_json: "[1,2,3]",
            timestamp: 200,
            phash: None,
            device_id: 0,
            updated_at: 2000,
            raw_id: None,
            adv_account_type: None,
        }
        .execute(&mut conn)
        .expect("update to None");

        let row2: RegistryRow = diesel::sql_query(
            "SELECT devices_json, phash, raw_id, adv_account_type FROM device_registry WHERE user_id = 'user1'",
        )
        .get_result(&mut conn)
        .expect("read 2");
        assert_eq!(row2.devices_json, "[1,2,3]");
        assert_eq!(row2.phash, None);
        assert_eq!(row2.raw_id, None);
        assert_eq!(row2.adv_account_type, None);

        // 3. A Some adv_account_type overwrites the cleared value.
        UpsertDeviceRegistryTyped {
            user_id: "user1",
            devices_json: "[1]",
            timestamp: 300,
            phash: Some("phash_v2"),
            device_id: 0,
            updated_at: 3000,
            raw_id: None,
            adv_account_type: Some(2),
        }
        .execute(&mut conn)
        .expect("update to Some/None");

        let row3: RegistryRow = diesel::sql_query(
            "SELECT devices_json, phash, raw_id, adv_account_type FROM device_registry WHERE user_id = 'user1'",
        )
        .get_result(&mut conn)
        .expect("read 3");
        assert_eq!(row3.phash.as_deref(), Some("phash_v2"));
        assert_eq!(row3.raw_id, None);
        assert_eq!(row3.adv_account_type, Some(2));

        // 4. The preserve shape updates the roster and leaves the
        // stored account type untouched by omission.
        UpsertDeviceRegistryPreserve {
            user_id: "user1",
            devices_json: "[9,9]",
            timestamp: 400,
            phash: None,
            device_id: 0,
            updated_at: 4000,
            raw_id: None,
        }
        .execute(&mut conn)
        .expect("preserve update");

        let row4: RegistryRow = diesel::sql_query(
            "SELECT devices_json, phash, raw_id, adv_account_type FROM device_registry WHERE user_id = 'user1'",
        )
        .get_result(&mut conn)
        .expect("read 4");
        assert_eq!(row4.devices_json, "[9,9]");
        assert_eq!(row4.adv_account_type, Some(2));
    }

    #[test]
    fn test_batch_rollback_leaves_connection_clean_for_reuse() {
        let mut conn = SqliteConnection::establish(":memory:").expect("in-memory db");
        conn.batch_execute(
            "CREATE TABLE sessions (
                address TEXT NOT NULL,
                record BLOB NOT NULL,
                device_id INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (address, device_id)
            );",
        )
        .expect("create table");

        // Seed 1 row
        UpsertSession {
            address: "user1",
            record: b"initial",
            device_id: 0,
        }
        .execute(&mut conn)
        .expect("initial seed");

        // Execute a transaction that aborts
        let result: Result<(), diesel::result::Error> = conn.transaction(|conn| {
            UpsertSession {
                address: "user2",
                record: b"rec2",
                device_id: 0,
            }
            .execute(conn)?;

            // Simulating mid-batch abort
            Err(diesel::result::Error::RollbackTransaction)
        });
        assert!(result.is_err());

        // Verify user2 was NOT committed
        let count: i64 = diesel::select(diesel::dsl::sql::<BigInt>("count(*) FROM sessions"))
            .get_result(&mut conn)
            .expect("count");
        assert_eq!(count, 1);

        // Connection statement cache is still healthy and prepared statement can be reused immediately
        UpsertSession {
            address: "user1",
            record: b"updated_after_rollback",
            device_id: 0,
        }
        .execute(&mut conn)
        .expect("reuse after rollback");

        #[derive(QueryableByName)]
        struct RecordRow {
            #[diesel(sql_type = Binary)]
            record: Vec<u8>,
        }
        let row: RecordRow =
            diesel::sql_query("SELECT record FROM sessions WHERE address = 'user1'")
                .get_result(&mut conn)
                .expect("query");
        assert_eq!(row.record, b"updated_after_rollback");
    }

    #[test]
    fn every_upsert_is_cached_once_per_connection_and_survives_statement_error() {
        use diesel::connection::InstrumentationEvent;
        use std::sync::{Arc, Mutex};

        for _ in 0..2 {
            let mut conn = SqliteConnection::establish(":memory:").unwrap();
            conn.batch_execute(
                "CREATE TABLE sessions (address TEXT, record BLOB CHECK(length(record) > 0), device_id INTEGER, PRIMARY KEY(address, device_id));
                 CREATE TABLE identities (address TEXT, key BLOB, device_id INTEGER, PRIMARY KEY(address, device_id));
                 CREATE TABLE sender_keys (address TEXT, record BLOB, device_id INTEGER, PRIMARY KEY(address, device_id));
                 CREATE TABLE sender_key_devices (group_jid TEXT, device_jid TEXT, has_key INTEGER, device_id INTEGER, updated_at INTEGER, PRIMARY KEY(group_jid, device_jid, device_id));
                 CREATE TABLE device_registry (user_id TEXT, devices_json TEXT, timestamp INTEGER, phash TEXT, device_id INTEGER, updated_at INTEGER, raw_id INTEGER, adv_account_type INTEGER, PRIMARY KEY(user_id, device_id));"
            ).unwrap();
            let cached = Arc::new(Mutex::new(Vec::<String>::new()));
            let events = Arc::clone(&cached);
            conn.set_instrumentation(move |event: InstrumentationEvent<'_>| {
                if let InstrumentationEvent::CacheQuery { sql, .. } = event {
                    events.lock().unwrap().push(sql.to_owned());
                }
            });

            for turn in 0..4 {
                for device_id in 0..2 {
                    UpsertSession {
                        address: "fictional",
                        record: &[turn + 1],
                        device_id,
                    }
                    .execute(&mut conn)
                    .unwrap();
                    UpsertIdentity {
                        address: "fictional",
                        key: &[turn + 2; 32],
                        device_id,
                    }
                    .execute(&mut conn)
                    .unwrap();
                    UpsertSenderKey {
                        address: "fictional",
                        record: &[turn + 3],
                        device_id,
                    }
                    .execute(&mut conn)
                    .unwrap();
                    UpsertSenderKeyStatus {
                        group_jid: "fixture@g.us",
                        device_jid: "15550000000:1@lid",
                        has_key: i32::from(turn % 2),
                        device_id,
                        updated_at: i64::from(turn),
                    }
                    .execute(&mut conn)
                    .unwrap();
                    UpsertDeviceRegistryTyped {
                        user_id: "fictional",
                        devices_json: "[]",
                        timestamp: i64::from(turn),
                        phash: (turn % 2 == 0).then_some("hash"),
                        device_id,
                        updated_at: i32::from(turn),
                        raw_id: (turn % 2 != 0).then_some(7),
                        adv_account_type: (turn % 2 == 0).then_some(1),
                    }
                    .execute(&mut conn)
                    .unwrap();
                }
            }
            let queries = cached.lock().unwrap().clone();
            assert_eq!(
                queries.len(),
                5,
                "exactly one cache insertion per query shape"
            );
            for table in ["sessions", "identities", "sender_keys", "device_registry"] {
                assert_eq!(
                    queries
                        .iter()
                        .filter(|sql| sql.starts_with(&format!("INSERT INTO \"{table}\"")))
                        .count(),
                    1
                );
            }
            assert_eq!(
                queries
                    .iter()
                    .filter(|sql| sql.starts_with("INSERT INTO sender_key_devices "))
                    .count(),
                1
            );

            let failed: QueryResult<()> = conn.transaction(|conn| {
                UpsertSession {
                    address: "rolled-back",
                    record: b"valid",
                    device_id: 0,
                }
                .execute(conn)?;
                UpsertSession {
                    address: "invalid",
                    record: b"",
                    device_id: 0,
                }
                .execute(conn)?;
                Ok(())
            });
            assert!(matches!(
                failed,
                Err(diesel::result::Error::DatabaseError(..))
            ));
            UpsertSession {
                address: "fictional",
                record: b"after-error",
                device_id: 0,
            }
            .execute(&mut conn)
            .unwrap();
            assert_eq!(
                cached.lock().unwrap().len(),
                5,
                "failed execution must not evict/reprepare the statement"
            );

            #[derive(QueryableByName)]
            struct Row {
                #[diesel(sql_type = Text)]
                address: String,
                #[diesel(sql_type = Binary)]
                record: Vec<u8>,
                #[diesel(sql_type = Integer)]
                device_id: i32,
            }
            let rows = diesel::sql_query(
                "SELECT address, record, device_id FROM sessions ORDER BY device_id",
            )
            .load::<Row>(&mut conn)
            .unwrap();
            assert_eq!(
                rows.len(),
                2,
                "the failed transaction must leave no partial rows"
            );
            assert!(rows.iter().all(|r| r.address == "fictional"));
            assert_eq!(
                (rows[0].device_id, rows[0].record.as_slice()),
                (0, b"after-error".as_slice())
            );
            assert_eq!(
                (rows[1].device_id, rows[1].record.as_slice()),
                (1, [4].as_slice())
            );
        }
    }
}
