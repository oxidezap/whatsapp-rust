//! Pre-key IQ specifications.
//!
//! ## Fetch Pre-Keys Wire Format
//! ```xml
//! <!-- Request -->
//! <iq xmlns="encrypt" type="get" to="s.whatsapp.net" id="...">
//!   <key>
//!     <user jid="1234567890:0@s.whatsapp.net"/>
//!     <user jid="0987654321:0@s.whatsapp.net"/>
//!   </key>
//! </iq>
//!
//! <!-- Response -->
//! <iq from="s.whatsapp.net" id="..." type="result">
//!   <list>
//!     <user jid="1234567890:0@s.whatsapp.net">
//!       <registration>...</registration>
//!       <type>...</type>
//!       <identity>...</identity>
//!       <key><id>...</id><value>...</value></key>
//!       <skey><id>...</id><value>...</value><signature>...</signature></skey>
//!     </user>
//!   </list>
//! </iq>
//! ```
//!
//! ## Pre-Key Count Wire Format
//! ```xml
//! <!-- Request -->
//! <iq xmlns="encrypt" type="get" to="s.whatsapp.net" id="...">
//!   <count/>
//! </iq>
//!
//! <!-- Response -->
//! <iq from="s.whatsapp.net" id="..." type="result">
//!   <count value="42"/>
//! </iq>
//! ```
use crate::types::byte_roles::{
    DeviceIdentityBytes, IdentityKeyBytes, KyberPreKeySignature, KyberPublicKey,
    OneTimePreKeyPublicKey, PreKeyBundleHash, SignedPreKeyPublicKey, SignedPreKeySignature,
};

use crate::iq::node::{extract_content_bytes, extract_content_uint, required_child};
use crate::iq::spec::IqSpec;
use crate::prekeys::PreKeyUtils;
use crate::protocol::ProtocolNode;
use crate::request::InfoQuery;

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum PreKeyParseError {
    #[error("{0}")]
    Structure(#[from] crate::iq::node::IqParseError),
    #[error("expected <{expected}>, got <{actual}>")]
    UnexpectedTag {
        expected: &'static str,
        actual: String,
    },
    #[error("Missing <count> node in response")]
    MissingCount,
    #[error("missing <digest> child in response")]
    MissingDigest,
    #[error("missing or empty bytes in <{0}>")]
    MissingOrEmptyBytes(&'static str),
    #[error("missing bytes in <{0}>")]
    MissingBytes(&'static str),
    #[error("Expected 3 bytes for ID, got {0}")]
    InvalidIdLength(usize),
    #[error("{name} must be {length} bytes")]
    InvalidLength { name: &'static str, length: usize },
    #[error("missing required attribute jid")]
    MissingJid,
    #[error("device-identity must be bytes")]
    InvalidDeviceIdentity,
}

debug_as_display!(PreKeyParseError);
use wacore_binary::builder::NodeBuilder;
use wacore_binary::encoder::{ByteWriter, EncodeNode, Encoder};
use wacore_binary::{Jid, Server};
use wacore_binary::{Node, NodeContent, NodeContentRef, NodeRef};

// Re-export PreKeyBundle for convenience
pub use crate::libsignal::protocol::{PreKeyBundle, PublicKey};

/// Pre-key count response.
#[derive(Debug, Clone)]
pub struct PreKeyCountResponse {
    pub count: usize,
}

/// Queries the server for how many pre-keys are currently stored.
#[derive(Debug, Clone, Default)]
pub struct PreKeyCountSpec;

impl PreKeyCountSpec {
    pub fn new() -> Self {
        Self
    }
}

impl IqSpec for PreKeyCountSpec {
    type Response = PreKeyCountResponse;
    type Error = PreKeyParseError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let count_node = NodeBuilder::new("count").build();

        InfoQuery::get(
            "encrypt",
            Jid::new("", Server::Pn),
            Some(NodeContent::Nodes(vec![count_node])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let count_node = response
            .get_optional_child("count")
            .ok_or(PreKeyParseError::MissingCount)?;

        // Server may return <count/> without value attribute when count is 0,
        // or return an unparseable value. Default to 0 in these cases.
        let count_str = count_node.attrs().optional_string("value");
        let count_str = count_str.as_deref().unwrap_or("0");
        let count = count_str.parse::<usize>().unwrap_or(0);

        Ok(PreKeyCountResponse { count })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, crate::WireEnum)]
pub enum PreKeyFetchReason {
    #[wire = "identity"]
    Identity,
    #[wire = "retry"]
    Retry,
    #[wire_fallback]
    Other(String),
}

/// Fetches pre-key bundles for a list of JIDs.
#[derive(Debug, Clone)]
pub struct PreKeyFetchSpec {
    pub jids: Vec<Jid>,
    pub reason: Option<PreKeyFetchReason>,
    /// Per-companion-JID account (device 0) identity keys, used as the ADV
    /// `account_signature_key` fallback when the server omits it from
    /// `<device-identity>`. Empty when the caller has no stored fallback.
    pub account_identities: std::collections::HashMap<Jid, IdentityKeyBytes>,
    /// Ask for each device's signed Kyber prekey (`<key pqsupport="true">`).
    pub pq_support: bool,
}

impl PreKeyFetchSpec {
    pub fn new(jids: Vec<Jid>) -> Self {
        Self {
            jids,
            reason: None,
            account_identities: std::collections::HashMap::new(),
            pq_support: false,
        }
    }

    pub fn with_reason(jids: Vec<Jid>, reason: PreKeyFetchReason) -> Self {
        Self {
            jids,
            reason: Some(reason),
            account_identities: std::collections::HashMap::new(),
            pq_support: false,
        }
    }

    /// Request Kyber prekeys as well. WhatsApp Web sets `pqsupport="true"`
    /// (`WASmaxPreKeysFetchKeyBundlesRPC`) only when the fetched bundles may
    /// build a PQXDH session; without it the server returns classic bundles.
    pub fn with_pq_support(mut self, pq_support: bool) -> Self {
        self.pq_support = pq_support;
        self
    }

    /// Attach the ADV account-identity fallbacks (see [`Self::account_identities`]).
    pub fn with_account_identities(
        mut self,
        account_identities: std::collections::HashMap<Jid, IdentityKeyBytes>,
    ) -> Self {
        self.account_identities = account_identities;
        self
    }
}

impl IqSpec for PreKeyFetchSpec {
    type Response = crate::prekeys::PreKeyFetchOutcome;
    type Error = crate::prekeys::MissingPreKeyList;

    fn build_iq(&self) -> InfoQuery<'static> {
        let content = PreKeyUtils::build_fetch_prekeys_request_with_pq(
            &self.jids,
            self.reason.as_ref().map(|r| r.as_str()),
            self.pq_support,
        );

        InfoQuery::get(
            "encrypt",
            Jid::new("", Server::Pn),
            Some(NodeContent::Nodes(vec![content])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        PreKeyUtils::parse_prekeys_response(response, &self.account_identities)
    }
}

/// Identity Keys Wire Format
/// ```xml
/// <!-- Request -->
/// <iq xmlns="encrypt" type="get" to="s.whatsapp.net" id="...">
///   <identity>
///     <user jid="100000000000001@lid"/>
///   </identity>
/// </iq>
///
/// <!-- Response -->
/// <iq from="s.whatsapp.net" id="..." type="result">
///   <list>
///     <user jid="100000000000001@lid">
///       <type>[1 byte]</type>
///       <identity>[32-byte identity public key]</identity>
///     </user>
///     <user jid="..."><error code="..." text="..."/></user>
///   </list>
/// </iq>
/// ```
///
/// What WhatsApp Web sends for a contact whose identity it does not store
/// yet, before trusting the contact's signed device list
/// (`WAWebGetIdentityKeysJob.getAndStoreIdentityKeys`, called from
/// `WAWebAdvSyncDeviceListApi`). It carries no pre-key and consumes none.
#[derive(Debug, Clone)]
pub struct IdentityKeysSpec {
    pub jids: Vec<Jid>,
}

impl IdentityKeysSpec {
    pub fn new(jids: Vec<Jid>) -> Self {
        Self { jids }
    }
}

/// One `<user>` of an identity-keys answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityKeyEntry {
    pub jid: Jid,
    pub identity: Result<IdentityKeyBytes, IdentityKeyUserError>,
}

/// Why one `<user>` of an otherwise successful identity-keys answer has no key.
#[derive(Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum IdentityKeyUserError {
    /// The server's per-user `<error>`.
    #[error("identity key refused for user: code={code}, text={}", wacore_binary::diagnostics::ProtocolText::new(.text))]
    Server { code: u16, text: String },
    /// No 32-byte `<identity>` to read; only this user's entry is unusable.
    #[error("malformed identity for user")]
    Malformed,
}

// The server text stays on the typed error, but logs only ever see it as a protocol atom.
impl std::fmt::Debug for IdentityKeyUserError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Server { code, text } => f
                .debug_struct("Server")
                .field("code", code)
                .field("text", &wacore_binary::diagnostics::ProtocolText::new(text))
                .finish(),
            Self::Malformed => f.write_str("Malformed"),
        }
    }
}

impl IdentityKeyUserError {
    /// A verdict about this contact, unlike throttling (429) or a server fault (5xx).
    pub fn is_refusal(&self) -> bool {
        matches!(
            self,
            Self::Malformed
                | Self::Server {
                    code: 400 | 403 | 404 | 406,
                    ..
                }
        )
    }
}

impl IqSpec for IdentityKeysSpec {
    type Response = Vec<IdentityKeyEntry>;
    type Error = PreKeyParseError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let users = self
            .jids
            .iter()
            .map(|jid| NodeBuilder::new("user").attr("jid", jid).build());
        InfoQuery::get(
            "encrypt",
            Jid::new("", Server::Pn),
            Some(NodeContent::Nodes(vec![
                NodeBuilder::new("identity").children(users).build(),
            ])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let list = required_child(response, "list")?;
        let mut entries = Vec::new();
        for user in list.get_children_by_tag("user") {
            // A user the answer cannot attribute is left for the caller to miss.
            let Some(jid) = user.attrs().optional_jid("jid") else {
                continue;
            };
            let identity = if let Some(error) = user.get_optional_child("error") {
                let mut attrs = error.attrs();
                Err(IdentityKeyUserError::Server {
                    code: attrs
                        .optional_string("code")
                        .and_then(|code| code.parse().ok())
                        .unwrap_or(0),
                    text: attrs
                        .optional_string("text")
                        .map(|text| text.into_owned())
                        .unwrap_or_default(),
                })
            } else {
                match user
                    .get_optional_child("identity")
                    .map(|node| node.content.as_ref())
                {
                    Some(Some(NodeContentRef::Bytes(bytes))) => {
                        IdentityKeyBytes::try_from(bytes.as_ref())
                            .map_err(|_| IdentityKeyUserError::Malformed)
                    }
                    _ => Err(IdentityKeyUserError::Malformed),
                }
            };
            entries.push(IdentityKeyEntry { jid, identity });
        }
        Ok(entries)
    }
}

/// Digest Key Bundle Wire Format
/// ```xml
/// <!-- Request -->
/// <iq xmlns="encrypt" type="get" to="s.whatsapp.net" id="...">
///   <digest/>
/// </iq>
///
/// <!-- Response -->
/// <iq from="s.whatsapp.net" id="..." type="result">
///   <digest>
///     <registration>[4-byte BE registration ID]</registration>
///     <type>[1-byte: 5]</type>
///     <identity>[32-byte identity public key]</identity>
///     <skey>
///       <id>[3-byte BE signed pre-key ID]</id>
///       <value>[32-byte signed pre-key public]</value>
///       <signature>[64-byte signature]</signature>
///     </skey>
///     <list>
///       <id>[3-byte BE prekey ID]</id>
///       ...
///     </list>
///     <hash>[20-byte SHA-1 hash]</hash>
///   </digest>
/// </iq>
/// ```
///
/// Used to validate that the server-side key bundle matches local keys.
/// If the hash doesn't match, prekeys need to be re-uploaded.
///
/// Verified against WhatsApp Web JS (WAWebDigestKeyJob).
#[derive(Debug, Clone, Default)]
pub struct DigestKeyBundleSpec;

impl DigestKeyBundleSpec {
    pub fn new() -> Self {
        Self
    }
}

/// Response from digest key bundle query.
///
/// Verified against WhatsApp Web JS `digestResponseParser` in WAWebDigestKeyJob.
/// The server returns the full key bundle along with a SHA-1 hash for validation.
#[derive(Debug, Clone)]
pub struct DigestKeyBundleResponse {
    /// Registration ID (4-byte big-endian uint).
    pub reg_id: u32,
    /// Identity public key (32 bytes).
    pub identity: IdentityKeyBytes,
    /// Signed pre-key ID (3-byte big-endian uint).
    pub skey_id: u32,
    /// Signed pre-key public key (32 bytes).
    pub skey_pubkey: Option<SignedPreKeyPublicKey>,
    /// Signed pre-key signature (64 bytes).
    pub skey_signature: Option<SignedPreKeySignature>,
    /// List of pre-key IDs currently on the server (each 3-byte big-endian uint).
    pub prekey_ids: Vec<u32>,
    /// One-time Kyber prekey IDs on the server (`<pq_list>`), in server order.
    pub pq_prekey_ids: Vec<u32>,
    /// The Kyber last-resort key ID on the server (`<pq_last_resort_key>`).
    pub pq_last_resort_id: Option<u32>,
    /// Hash of the key bundle: 20 bytes (SHA-1, classic keys only) or 32
    /// bytes (SHA-256, classic and Kyber keys).
    pub hash: PreKeyBundleHash,
}

impl DigestKeyBundleResponse {
    /// A 32-byte hash covers the Kyber keys too (`KeysHashPQSupport` in
    /// `WASmaxPreKeysFetchDigestRPC`); a 20-byte one is the legacy SHA-1.
    pub fn is_pq_hash(&self) -> bool {
        self.hash.len() == 32
    }
}

impl IqSpec for DigestKeyBundleSpec {
    type Response = DigestKeyBundleResponse;
    type Error = PreKeyParseError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let digest_node = NodeBuilder::new("digest").build();

        InfoQuery::get(
            "encrypt",
            Jid::new("", Server::Pn),
            Some(NodeContent::Nodes(vec![digest_node])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let digest_node = response
            .get_optional_child("digest")
            .ok_or(PreKeyParseError::MissingDigest)?;

        // Required fields — error if missing node or empty content
        let reg_node = required_child(digest_node, "registration")?;
        let reg_id = extract_content_uint(Some(reg_node));

        let identity_node = required_child(digest_node, "identity")?;
        let identity = match identity_node.content.as_ref() {
            Some(NodeContentRef::Bytes(b)) if !b.is_empty() => {
                IdentityKeyBytes::try_from(b.as_ref()).map_err(|_| {
                    PreKeyParseError::InvalidLength {
                        name: "identity key",
                        length: 32,
                    }
                })?
            }
            _ => return Err(PreKeyParseError::MissingOrEmptyBytes("identity")),
        };

        let skey_node = digest_node.get_optional_child("skey");
        let (skey_id, skey_pubkey, skey_signature) = if let Some(skey) = skey_node {
            (
                extract_content_uint(skey.get_optional_child("id")),
                SignedPreKeyPublicKey::try_from(
                    extract_content_bytes(skey.get_optional_child("value")).as_slice(),
                )
                .ok(),
                SignedPreKeySignature::try_from(
                    extract_content_bytes(skey.get_optional_child("signature")).as_slice(),
                )
                .ok(),
            )
        } else {
            (0, None, None)
        };

        // Parse all children of <list> as 3-byte prekey IDs.
        // Server sends them as <id> nodes (not <key>), matching WA Web's
        // mapChildren which iterates all children without tag filtering.
        let prekey_ids = digest_node
            .get_optional_child("list")
            .and_then(|list| list.children())
            .map(|children| {
                children
                    .iter()
                    .map(|child| extract_content_uint(Some(child)))
                    .collect()
            })
            .unwrap_or_default();

        let pq_prekey_ids = digest_node
            .get_optional_child("pq_list")
            .and_then(|list| list.children())
            .map(|children| {
                children
                    .iter()
                    .map(|child| extract_content_uint(Some(child)))
                    .collect()
            })
            .unwrap_or_default();
        let pq_last_resort_id = digest_node
            .get_optional_child("pq_last_resort_key")
            .and_then(|key| key.get_optional_child("id"))
            .map(|id| extract_content_uint(Some(id)));

        let hash_node = required_child(digest_node, "hash")?;
        let hash = match hash_node.content.as_ref() {
            Some(NodeContentRef::Bytes(b)) if !b.is_empty() => {
                PreKeyBundleHash::from_vec(b.to_vec())
            }
            _ => return Err(PreKeyParseError::MissingOrEmptyBytes("hash")),
        };

        Ok(DigestKeyBundleResponse {
            reg_id,
            identity,
            skey_id,
            skey_pubkey,
            skey_signature,
            prekey_ids,
            pq_prekey_ids,
            pq_last_resort_id,
            hash,
        })
    }
}

/// Pre-Key Upload Wire Format
/// ```xml
/// <!-- Request -->
/// <iq xmlns="encrypt" type="set" to="s.whatsapp.net" id="...">
///   <registration>[4-byte BE registration ID]</registration>
///   <type>[1-byte: 5 for Signal protocol]</type>
///   <identity>[32-byte identity public key]</identity>
///   <list>
///     <key><id>[3-byte BE key ID]</id><value>[32-byte public key]</value></key>
///     ...
///   </list>
///   <skey>
///     <id>[3-byte BE signed pre-key ID]</id>
///     <value>[32-byte signed pre-key public]</value>
///     <signature>[64-byte signature]</signature>
///   </skey>
/// </iq>
///
/// <!-- Response -->
/// <iq from="s.whatsapp.net" id="..." type="result"/>
/// ```
///
/// Verified against WhatsApp Web JS (WAWebUploadPreKeysJob).
#[derive(Debug, Clone)]
pub struct PreKeyUploadSpec {
    /// 4-byte registration ID
    pub registration_id: u32,
    /// Identity public key
    pub identity_key: PublicKey,
    /// Signed pre-key ID (uses lower 3 bytes)
    pub signed_pre_key_id: u32,
    /// Signed pre-key public
    pub signed_pre_key_public: PublicKey,
    /// 64-byte signature
    pub signed_pre_key_signature: SignedPreKeySignature,
    /// Pre-keys to upload: (id, public key)
    pub pre_keys: Vec<(u32, PublicKey)>,
}

impl PreKeyUploadSpec {
    /// Create a new pre-key upload spec.
    pub fn new(
        registration_id: u32,
        identity_key: PublicKey,
        signed_pre_key_id: u32,
        signed_pre_key_public: PublicKey,
        signed_pre_key_signature: SignedPreKeySignature,
        pre_keys: Vec<(u32, PublicKey)>,
    ) -> Self {
        Self {
            registration_id,
            identity_key,
            signed_pre_key_id,
            signed_pre_key_public,
            signed_pre_key_signature,
            pre_keys,
        }
    }
}

/// EncodeNode adapter that writes the prekey upload IQ inline, bypassing
/// the intermediate Node tree. This is the hot path during registration
/// (812 prekeys * ~35 bytes each = significant allocation savings).
struct PreKeyUploadIqNode<'a> {
    request_id: &'a str,
    spec: &'a PreKeyUploadSpec,
}

impl EncodeNode for PreKeyUploadIqNode<'_> {
    fn tag(&self) -> &str {
        "iq"
    }

    fn attrs_len(&self) -> usize {
        4 // type, xmlns, to, id
    }

    fn has_content(&self) -> bool {
        true
    }

    fn encode_attrs<'a, W: ByteWriter>(
        &self,
        encoder: &mut Encoder<'a, W>,
    ) -> wacore_binary::Result<()> {
        // Attr order matches build_iq_node: id, xmlns, type, to
        encoder.write_string("id")?;
        encoder.write_string(self.request_id)?;
        encoder.write_string("xmlns")?;
        encoder.write_string("encrypt")?;
        encoder.write_string("type")?;
        encoder.write_string("set")?;
        encoder.write_string("to")?;
        encoder.write_jid_owned(&Jid::new("", Server::Pn))?;
        Ok(())
    }

    fn encode_content<'a, W: ByteWriter>(
        &self,
        encoder: &mut Encoder<'a, W>,
    ) -> wacore_binary::Result<()> {
        let spec = self.spec;

        // 5 children: registration, type, identity, list, skey
        encoder.write_list_start(5)?;

        // <registration>[4-byte BE registration_id]</registration>
        encoder.write_list_start(2)?; // tag + content
        encoder.write_string("registration")?;
        encoder.write_bytes_with_len(&spec.registration_id.to_be_bytes())?;

        // <type>[5]</type>
        encoder.write_list_start(2)?;
        encoder.write_string("type")?;
        encoder.write_bytes_with_len(&[5u8])?;

        // <identity>[32-byte identity public key]</identity>
        encoder.write_list_start(2)?;
        encoder.write_string("identity")?;
        encoder.write_bytes_with_len(spec.identity_key.public_key_bytes())?;

        // <list> with N <key> children
        encoder.write_list_start(2)?; // tag + content
        encoder.write_string("list")?;
        encoder.write_list_start(spec.pre_keys.len())?;
        for &(id, ref pk) in &spec.pre_keys {
            // <key><id>[3-byte BE]</id><value>[32-byte pub]</value></key>
            encoder.write_list_start(2)?; // tag + content
            encoder.write_string("key")?;
            encoder.write_list_start(2)?; // 2 children: id, value
            encoder.write_list_start(2)?; // <id> tag + content
            encoder.write_string("id")?;
            encoder.write_bytes_with_len(&id.to_be_bytes()[1..])?;
            encoder.write_list_start(2)?; // <value> tag + content
            encoder.write_string("value")?;
            encoder.write_bytes_with_len(pk.public_key_bytes())?;
        }

        // <skey><id/><value/><signature/></skey>
        encoder.write_list_start(2)?; // tag + content
        encoder.write_string("skey")?;
        encoder.write_list_start(3)?; // 3 children: id, value, signature
        encoder.write_list_start(2)?;
        encoder.write_string("id")?;
        encoder.write_bytes_with_len(&spec.signed_pre_key_id.to_be_bytes()[1..])?;
        encoder.write_list_start(2)?;
        encoder.write_string("value")?;
        encoder.write_bytes_with_len(spec.signed_pre_key_public.public_key_bytes())?;
        encoder.write_list_start(2)?;
        encoder.write_string("signature")?;
        encoder.write_bytes_with_len(spec.signed_pre_key_signature.as_bytes())?;

        Ok(())
    }
}

impl IqSpec for PreKeyUploadSpec {
    type Response = ();
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        let content = PreKeyUtils::build_upload_prekeys_request(
            self.registration_id,
            self.identity_key.public_key_bytes(),
            self.signed_pre_key_id,
            self.signed_pre_key_public.public_key_bytes(),
            self.signed_pre_key_signature.as_bytes(),
            self.pre_keys
                .iter()
                .map(|(id, pk)| (*id, pk.public_key_bytes().as_slice())),
        );

        InfoQuery::set(
            "encrypt",
            Jid::new("", Server::Pn),
            Some(NodeContent::Nodes(content)),
        )
    }

    fn encode_iq_direct(
        &self,
        request_id: &str,
        out: &mut Vec<u8>,
    ) -> Result<bool, wacore_binary::error::BinaryError> {
        // Each key uses four short list headers, three tokens, two length
        // headers, and 35 bytes of payload.
        out.reserve(self.pre_keys.len() * 50 + 256);

        let node = PreKeyUploadIqNode {
            request_id,
            spec: self,
        };
        let mut encoder = Encoder::new_vec(out)?;
        encoder.write_node(&node)?;
        Ok(true)
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        // Pre-key upload just needs a successful response
        Ok(())
    }
}

/// Signed Pre-Key Rotation Wire Format (WA Web `RotateKeyJob`)
/// ```xml
/// <iq xmlns="encrypt" type="set" to="s.whatsapp.net" id="...">
///   <rotate>
///     <skey>
///       <id>[3-byte BE signed pre-key ID]</id>
///       <value>[32-byte signed pre-key public]</value>
///       <signature>[64-byte signature]</signature>
///     </skey>
///   </rotate>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct RotateSignedPreKeySpec {
    pub id: u32,
    pub public: PublicKey,
    pub signature: SignedPreKeySignature,
}

impl RotateSignedPreKeySpec {
    pub fn new(id: u32, public: PublicKey, signature: SignedPreKeySignature) -> Self {
        Self {
            id,
            public,
            signature,
        }
    }
}

impl IqSpec for RotateSignedPreKeySpec {
    type Response = ();
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        // Reuse the upload path's <skey> shape (id 3-byte BE, value 32-byte,
        // signature 64-byte) so the two wire encoders can never drift.
        let skey = SignedPreKeyNode::new(
            self.id,
            SignedPreKeyPublicKey::from_bytes(*self.public.public_key_bytes()),
            self.signature.clone(),
        )
        .into_node();
        let rotate_node = NodeBuilder::new("rotate").children([skey]).build();

        InfoQuery::set(
            "encrypt",
            Jid::new("", Server::Pn),
            Some(NodeContent::Nodes(vec![rotate_node])),
        )
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        Ok(())
    }
}

/// A signed Kyber prekey on the wire (`WASmaxOutPreKeysPQPreKeyContentsMixin`):
/// `<tag><id>[3-byte BE]</id><value>[1568 bytes]</value><signature>[64 bytes]</signature></tag>`.
/// The tag is `key` inside `<pq_list>`, `pq_last_resort_key` in an upload,
/// and `pqkey` in a fetched bundle or a retry receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KyberPreKeyNode {
    pub id: u32,
    pub public: KyberPublicKey,
    pub signature: KyberPreKeySignature,
}

impl KyberPreKeyNode {
    pub fn from_record(record: &crate::libsignal::protocol::KyberPreKeyRecord) -> Self {
        Self {
            id: record.id().into(),
            public: KyberPublicKey::from_vec(record.public_key()),
            signature: KyberPreKeySignature::from_bytes(*record.signature()),
        }
    }

    pub fn to_node(&self, tag: &'static str) -> Node {
        NodeBuilder::new(tag)
            .children([
                NodeBuilder::new("id")
                    .bytes(truncate_to_3bytes(self.id))
                    .build(),
                NodeBuilder::new("value")
                    .bytes(self.public.clone().into_vec())
                    .build(),
                NodeBuilder::new("signature")
                    .bytes(self.signature.as_bytes().to_vec())
                    .build(),
            ])
            .build()
    }

    /// Read a Kyber prekey entry, or `None` when any field is malformed.
    /// WhatsApp Web treats a malformed entry as absent in both the fetch
    /// (`WASmaxInPreKeysDeviceSuccessMixin`) and the retry receipt
    /// (`WAWebRetryRequestParser`), which leaves a classic bundle.
    pub fn parse(node: &NodeRef<'_>) -> Option<Self> {
        fn bytes<'a>(node: &'a NodeRef<'_>, tag: &str) -> Option<&'a [u8]> {
            match node.get_optional_child(tag)?.content.as_ref()? {
                NodeContentRef::Bytes(b) => Some(b.as_ref()),
                _ => None,
            }
        }
        let id = expand_from_3bytes(bytes(node, "id")?).ok()?;
        if id >= crate::libsignal::protocol::KYBER_PRE_KEY_ID_LIMIT {
            return None;
        }
        let public = bytes(node, "value")?;
        if public.len() != crate::libsignal::protocol::KYBER_PUBLIC_KEY_SIZE {
            return None;
        }
        let signature = bytes(node, "signature")?.try_into().ok()?;
        Some(Self {
            id,
            public: KyberPublicKey::from_vec(public.to_vec()),
            signature: KyberPreKeySignature::from_bytes(signature),
        })
    }

    /// The `<pqkey>` child of a bundle node, else the deprecated `<pq>`.
    pub fn from_bundle_node(node: &NodeRef<'_>) -> Option<Self> {
        node.get_optional_child("pqkey")
            .or_else(|| node.get_optional_child("pq"))
            .and_then(Self::parse)
    }
}

fn pq_list_node(keys: &[KyberPreKeyNode]) -> Node {
    NodeBuilder::new("pq_list")
        .children(keys.iter().map(|key| key.to_node("key")))
        .build()
}

/// First PQ prekey upload (`WASmaxPreKeysSetRPC`, PQ key bundle arm):
/// ```xml
/// <iq xmlns="encrypt" type="set" to="s.whatsapp.net" id="...">
///   <pq_last_resort_key><id/><value/><signature/></pq_last_resort_key>
///   <pq_list><key><id/><value/><signature/></key>...</pq_list>
/// </iq>
/// ```
/// The order follows `WASmaxMixins.mergeStanzas`, which places the merged
/// mixin's children before the ones already present.
#[derive(Debug, Clone)]
pub struct PqPreKeySetSpec {
    pub last_resort: KyberPreKeyNode,
    pub keys: Vec<KyberPreKeyNode>,
}

impl IqSpec for PqPreKeySetSpec {
    type Response = ();
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::set(
            "encrypt",
            Jid::new("", Server::Pn),
            Some(NodeContent::Nodes(vec![
                self.last_resort.to_node("pq_last_resort_key"),
                pq_list_node(&self.keys),
            ])),
        )
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        Ok(())
    }
}

/// Additional one-time PQ prekeys (`WASmaxPreKeysAddRPC`):
/// ```xml
/// <iq xmlns="encrypt" type="set" to="s.whatsapp.net" id="...">
///   <op mode="add"/>
///   <pq_list><key><id/><value/><signature/></key>...</pq_list>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct PqPreKeyAddSpec {
    pub keys: Vec<KyberPreKeyNode>,
}

impl IqSpec for PqPreKeyAddSpec {
    type Response = ();
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::set(
            "encrypt",
            Jid::new("", Server::Pn),
            Some(NodeContent::Nodes(vec![
                NodeBuilder::new("op").attr("mode", "add").build(),
                pq_list_node(&self.keys),
            ])),
        )
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        Ok(())
    }
}

// ============================================================================
// Bidirectional ProtocolNode Types for PreKey Responses
// ============================================================================
//
// These types implement ProtocolNode for both building (server-side) and
// parsing (client-side) prekey bundle responses. The mock-server uses
// `into_node()` to build responses, while the client can use `try_from_node()`
// to parse them.

/// Helper function to truncate u32 to 3-byte big-endian representation.
fn truncate_to_3bytes(id: u32) -> Vec<u8> {
    debug_assert!(id <= 0x00FF_FFFF, "prekey id exceeds 3-byte range: {id}");
    id.to_be_bytes()[1..].to_vec()
}

/// Helper function to expand 3-byte big-endian to u32.
fn expand_from_3bytes(bytes: &[u8]) -> Result<u32, PreKeyParseError> {
    if bytes.len() != 3 {
        return Err(PreKeyParseError::InvalidIdLength(bytes.len()));
    }
    Ok(u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]))
}

/// Signed prekey node: `<skey><id/><value/><signature/></skey>`
///
/// Wire format:
/// ```xml
/// <skey>
///   <id>[3-byte BE u32]</id>
///   <value>[32-byte public key]</value>
///   <signature>[64-byte signature]</signature>
/// </skey>
/// ```
#[derive(Debug, Clone)]
pub struct SignedPreKeyNode {
    pub id: u32,
    pub public_bytes: SignedPreKeyPublicKey,
    pub signature: SignedPreKeySignature,
}

impl SignedPreKeyNode {
    pub fn new(
        id: u32,
        public_bytes: SignedPreKeyPublicKey,
        signature: SignedPreKeySignature,
    ) -> Self {
        Self {
            id,
            public_bytes,
            signature,
        }
    }
}

impl ProtocolNode for SignedPreKeyNode {
    type Error = PreKeyParseError;

    fn tag(&self) -> &'static str {
        "skey"
    }

    fn into_node(self) -> Node {
        NodeBuilder::new("skey")
            .children([
                NodeBuilder::new("id")
                    .bytes(truncate_to_3bytes(self.id))
                    .build(),
                NodeBuilder::new("value")
                    .bytes(self.public_bytes.as_bytes().to_vec())
                    .build(),
                NodeBuilder::new("signature")
                    .bytes(self.signature.as_bytes().to_vec())
                    .build(),
            ])
            .build()
    }

    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        if node.tag != "skey" {
            return Err(PreKeyParseError::UnexpectedTag {
                expected: "skey",
                actual: node.tag.to_string(),
            });
        }

        let id_node = required_child(node, "id")?;
        let id_bytes = match id_node.content.as_ref() {
            Some(NodeContentRef::Bytes(b)) => b,
            _ => return Err(PreKeyParseError::MissingBytes("id")),
        };
        let id = expand_from_3bytes(id_bytes)?;

        let value_node = required_child(node, "value")?;
        let public_bytes = match value_node.content.as_ref() {
            Some(NodeContentRef::Bytes(b)) => b.to_vec(),
            _ => return Err(PreKeyParseError::MissingBytes("value")),
        };
        if public_bytes.len() != 32 {
            return Err(PreKeyParseError::InvalidLength {
                name: "signed prekey public key",
                length: 32,
            });
        }

        let sig_node = required_child(node, "signature")?;
        let signature = match sig_node.content.as_ref() {
            Some(NodeContentRef::Bytes(b)) => b.to_vec(),
            _ => return Err(PreKeyParseError::MissingBytes("signature")),
        };
        if signature.len() != 64 {
            return Err(PreKeyParseError::InvalidLength {
                name: "signed prekey signature",
                length: 64,
            });
        }

        Ok(Self {
            id,
            public_bytes: SignedPreKeyPublicKey::try_from(public_bytes.as_slice())
                .expect("length checked above"),
            signature: SignedPreKeySignature::try_from(signature.as_slice())
                .expect("length checked above"),
        })
    }
}

/// One-time prekey node: `<key><id/><value/></key>`
///
/// Wire format:
/// ```xml
/// <key>
///   <id>[3-byte BE u32]</id>
///   <value>[32-byte public key]</value>
/// </key>
/// ```
#[derive(Debug, Clone)]
pub struct OneTimePreKeyNode {
    pub id: u32,
    pub public_bytes: OneTimePreKeyPublicKey,
}

impl OneTimePreKeyNode {
    pub fn new(id: u32, public_bytes: OneTimePreKeyPublicKey) -> Self {
        Self { id, public_bytes }
    }
}

impl ProtocolNode for OneTimePreKeyNode {
    type Error = PreKeyParseError;

    fn tag(&self) -> &'static str {
        "key"
    }

    fn into_node(self) -> Node {
        NodeBuilder::new("key")
            .children([
                NodeBuilder::new("id")
                    .bytes(truncate_to_3bytes(self.id))
                    .build(),
                NodeBuilder::new("value")
                    .bytes(self.public_bytes.as_bytes().to_vec())
                    .build(),
            ])
            .build()
    }

    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        if node.tag != "key" {
            return Err(PreKeyParseError::UnexpectedTag {
                expected: "key",
                actual: node.tag.to_string(),
            });
        }

        let id_node = required_child(node, "id")?;
        let id_bytes = match id_node.content.as_ref() {
            Some(NodeContentRef::Bytes(b)) => b,
            _ => return Err(PreKeyParseError::MissingBytes("id")),
        };
        let id = expand_from_3bytes(id_bytes)?;

        let value_node = required_child(node, "value")?;
        let public_bytes = match value_node.content.as_ref() {
            Some(NodeContentRef::Bytes(b)) => b.to_vec(),
            _ => return Err(PreKeyParseError::MissingBytes("value")),
        };
        if public_bytes.len() != 32 {
            return Err(PreKeyParseError::InvalidLength {
                name: "one-time prekey public key",
                length: 32,
            });
        }

        Ok(Self {
            id,
            public_bytes: OneTimePreKeyPublicKey::try_from(public_bytes.as_slice())
                .expect("length checked above"),
        })
    }
}

/// Complete prekey bundle user node: `<user jid="..." type="result">...</user>`
///
/// Wire format:
/// ```xml
/// <user jid="..." type="result">
///   <registration>[4-byte BE u32]</registration>
///   <type>[0x05 = Curve25519]</type>
///   <identity>[32-byte raw public key]</identity>
///   <skey>...</skey>
///   <key>...</key>                              <!-- optional -->
///   <device-identity>...</device-identity>       <!-- optional, companion only -->
/// </user>
/// ```
///
/// This node represents a complete prekey bundle response for a single user/device.
/// Both client and server can use this type:
/// - **Server**: Use `from_bundle()` + `into_node()` to build responses
/// - **Client**: Use `try_from_node()` to parse responses
#[derive(Debug, Clone)]
pub struct PreKeyBundleUserNode {
    pub jid: Jid,
    pub registration_id: u32,
    pub identity_key: IdentityKeyBytes,
    pub signed_pre_key: SignedPreKeyNode,
    pub one_time_pre_key: Option<OneTimePreKeyNode>,
    /// Signed Kyber prekey (`<pqkey>`), sent only for a `pqsupport` fetch.
    pub kyber_pre_key: Option<KyberPreKeyNode>,
    pub device_identity: Option<DeviceIdentityBytes>,
}

impl PreKeyBundleUserNode {
    /// Create a PreKeyBundleUserNode from a PreKeyBundle.
    ///
    /// The `device_identity` parameter should be provided for companion devices
    /// (device ID != 0) and contains the ADVSignedDeviceIdentity protobuf bytes.
    pub fn from_bundle(
        jid: Jid,
        bundle: &PreKeyBundle,
        device_identity: Option<DeviceIdentityBytes>,
    ) -> Result<Self, crate::libsignal::protocol::SignalProtocolError> {
        let registration_id = bundle.registration_id()?;

        // Identity key must be 32 bytes (raw key).
        // PublicKey::public_key_bytes() returns the raw 32-byte key without the 0x05 prefix.
        let identity_key =
            IdentityKeyBytes::from_bytes(*bundle.identity_key()?.public_key().public_key_bytes());

        let signed_pre_key_id: u32 = bundle.signed_pre_key_id()?.into();
        let signed_pre_key_public =
            SignedPreKeyPublicKey::from_bytes(*bundle.signed_pre_key_public()?.public_key_bytes());
        let signed_pre_key_signature =
            SignedPreKeySignature::try_from(bundle.signed_pre_key_signature()?)
                .expect("bundle signature is 64 bytes");

        let signed_pre_key = SignedPreKeyNode::new(
            signed_pre_key_id,
            signed_pre_key_public,
            signed_pre_key_signature,
        );

        // Optional one-time prekey
        let one_time_pre_key = match (bundle.pre_key_id()?, bundle.pre_key_public()?) {
            (Some(id), Some(pk)) => {
                let pre_key_id: u32 = id.into();
                let public_bytes = OneTimePreKeyPublicKey::from_bytes(*pk.public_key_bytes());
                Some(OneTimePreKeyNode::new(pre_key_id, public_bytes))
            }
            _ => None,
        };

        let kyber_pre_key = match (
            bundle.kyber_pre_key_id(),
            bundle.kyber_pre_key_public(),
            bundle.kyber_pre_key_signature(),
        ) {
            (Some(id), Some(public), Some(signature)) => Some(KyberPreKeyNode {
                id: id.into(),
                public: KyberPublicKey::from_vec(public.to_vec()),
                signature: KyberPreKeySignature::from_bytes(*signature),
            }),
            _ => None,
        };

        Ok(Self {
            jid,
            registration_id,
            identity_key,
            signed_pre_key,
            one_time_pre_key,
            kyber_pre_key,
            device_identity,
        })
    }
}

impl ProtocolNode for PreKeyBundleUserNode {
    type Error = PreKeyParseError;

    fn tag(&self) -> &'static str {
        "user"
    }

    fn into_node(self) -> Node {
        let mut children = vec![
            // Registration ID (4 bytes big-endian)
            NodeBuilder::new("registration")
                .bytes(self.registration_id.to_be_bytes().to_vec())
                .build(),
            // Key type: 0x05 = Curve25519
            NodeBuilder::new("type").bytes(vec![5]).build(),
            // Identity key (32 bytes raw public key)
            NodeBuilder::new("identity")
                .bytes(self.identity_key.as_bytes().to_vec())
                .build(),
            // Signed prekey
            self.signed_pre_key.into_node(),
        ];

        // Add optional one-time prekey
        if let Some(otpk) = self.one_time_pre_key {
            children.push(otpk.into_node());
        }

        if let Some(kyber) = self.kyber_pre_key {
            children.push(kyber.to_node("pqkey"));
        }

        // Add optional device identity (required for companion devices)
        if let Some(dev_id) = self.device_identity {
            children.push(
                NodeBuilder::new("device-identity")
                    .bytes(dev_id.into_vec())
                    .build(),
            );
        }

        NodeBuilder::new("user")
            .attr("jid", self.jid)
            .attr("type", "result")
            .children(children)
            .build()
    }

    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        if node.tag != "user" {
            return Err(PreKeyParseError::UnexpectedTag {
                expected: "user",
                actual: node.tag.to_string(),
            });
        }

        let jid = node
            .attrs()
            .optional_jid("jid")
            .ok_or(PreKeyParseError::MissingJid)?;

        // Parse registration ID (4 bytes big-endian)
        let reg_node = required_child(node, "registration")?;
        let reg_bytes = match reg_node.content.as_ref() {
            Some(NodeContentRef::Bytes(b)) => b,
            _ => return Err(PreKeyParseError::MissingBytes("registration")),
        };
        if reg_bytes.len() != 4 {
            return Err(PreKeyParseError::InvalidLength {
                name: "registration ID",
                length: 4,
            });
        }
        let registration_id =
            u32::from_be_bytes([reg_bytes[0], reg_bytes[1], reg_bytes[2], reg_bytes[3]]);

        // Parse identity key (32 bytes)
        let identity_node = required_child(node, "identity")?;
        let identity_key = match identity_node.content.as_ref() {
            Some(NodeContentRef::Bytes(b)) => {
                IdentityKeyBytes::try_from(b.as_ref()).map_err(|_| {
                    PreKeyParseError::InvalidLength {
                        name: "identity key",
                        length: 32,
                    }
                })?
            }
            _ => return Err(PreKeyParseError::MissingBytes("identity")),
        };
        // Parse signed prekey
        let skey_node = required_child(node, "skey")?;
        let signed_pre_key = SignedPreKeyNode::try_from_node_ref(skey_node)?;

        // Parse optional one-time prekey
        let one_time_pre_key = match node.get_optional_child("key") {
            Some(n) => Some(OneTimePreKeyNode::try_from_node_ref(n)?),
            None => None,
        };

        let kyber_pre_key = KyberPreKeyNode::from_bundle_node(node);

        // Parse optional device identity
        let device_identity = match node.get_optional_child("device-identity") {
            Some(n) => match n.content.as_ref() {
                Some(NodeContentRef::Bytes(b)) => Some(DeviceIdentityBytes::from_vec(b.to_vec())),
                _ => return Err(PreKeyParseError::InvalidDeviceIdentity),
            },
            None => None,
        };

        Ok(Self {
            jid,
            registration_id,
            identity_key,
            signed_pre_key,
            one_time_pre_key,
            kyber_pre_key,
            device_identity,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_keys_spec_asks_identity_without_key_or_reason() {
        let jid: Jid = "100000000000001@lid".parse().unwrap();
        let iq = IdentityKeysSpec::new(vec![jid.clone()]).build_iq();
        assert_eq!(iq.namespace, "encrypt");
        assert_eq!(iq.query_type, crate::request::InfoQueryType::Get);
        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("Expected NodeContent::Nodes");
        };
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].tag, "identity");
        let users: Vec<_> = nodes[0].get_children_by_tag("user").collect();
        assert_eq!(users.len(), 1);
        assert_eq!(users[0].attrs().optional_jid("jid"), Some(jid));
        assert!(users[0].attrs().optional_string("reason").is_none());
    }

    #[test]
    fn identity_keys_spec_reads_keys_and_per_user_errors() {
        let ok: Jid = "100000000000001@lid".parse().unwrap();
        let refused: Jid = "100000000000002@lid".parse().unwrap();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("list")
                .children([
                    NodeBuilder::new("user")
                        .attr("jid", &ok)
                        .children([
                            NodeBuilder::new("type").bytes(vec![5]).build(),
                            NodeBuilder::new("identity").bytes(vec![7; 32]).build(),
                        ])
                        .build(),
                    NodeBuilder::new("user")
                        .attr("jid", &refused)
                        .children([NodeBuilder::new("error")
                            .attr("code", "404")
                            .attr("text", "item-not-found")
                            .build()])
                        .build(),
                ])
                .build()])
            .build();
        let entries = IdentityKeysSpec::new(vec![ok.clone(), refused.clone()])
            .parse_response(&response.as_node_ref())
            .unwrap();
        assert_eq!(
            entries,
            vec![
                IdentityKeyEntry {
                    jid: ok,
                    identity: Ok(IdentityKeyBytes::from_bytes([7; 32])),
                },
                IdentityKeyEntry {
                    jid: refused,
                    identity: Err(IdentityKeyUserError::Server {
                        code: 404,
                        text: "item-not-found".into(),
                    }),
                },
            ]
        );
    }

    #[test]
    fn identity_keys_spec_keeps_a_malformed_identity_to_its_user() {
        let short: Jid = "100000000000001@lid".parse().unwrap();
        let ok: Jid = "100000000000002@lid".parse().unwrap();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("list")
                .children([
                    NodeBuilder::new("user")
                        .attr("jid", &short)
                        .children([NodeBuilder::new("identity").bytes(vec![7; 31]).build()])
                        .build(),
                    NodeBuilder::new("user").build(),
                    NodeBuilder::new("user")
                        .attr("jid", &ok)
                        .children([NodeBuilder::new("identity").bytes(vec![9; 32]).build()])
                        .build(),
                ])
                .build()])
            .build();
        let entries = IdentityKeysSpec::new(vec![short.clone(), ok.clone()])
            .parse_response(&response.as_node_ref())
            .unwrap();
        let identity = |jid: &Jid| {
            entries
                .iter()
                .find(|entry| entry.jid == *jid)
                .map(|entry| entry.identity.clone())
        };
        assert_eq!(identity(&short), Some(Err(IdentityKeyUserError::Malformed)));
        assert_eq!(
            identity(&ok),
            Some(Ok(IdentityKeyBytes::from_bytes([9; 32])))
        );
    }

    #[test]
    fn identity_key_error_text_is_not_a_log_payload() {
        let error = IdentityKeyUserError::Server {
            code: 500,
            text: "secret detail from the server".into(),
        };
        for shown in [error.to_string(), format!("{error:?}")] {
            assert!(shown.contains("500"), "{shown}");
            assert!(!shown.contains("secret detail"), "{shown}");
        }
        assert!(
            matches!(&error, IdentityKeyUserError::Server { text, .. } if text == "secret detail from the server")
        );
    }

    #[test]
    fn identity_key_refusals_exclude_throttling_and_server_faults() {
        let server = |code| IdentityKeyUserError::Server {
            code,
            text: String::new(),
        };
        assert!(IdentityKeyUserError::Malformed.is_refusal());
        for code in [400, 403, 404, 406] {
            assert!(server(code).is_refusal(), "{code}");
        }
        for code in [0, 429, 500, 503] {
            assert!(!server(code).is_refusal(), "{code}");
        }
    }

    #[test]
    fn test_prekey_count_spec_build_iq() {
        let spec = PreKeyCountSpec::new();
        let iq = spec.build_iq();

        assert_eq!(iq.namespace, "encrypt");
        assert_eq!(iq.query_type, crate::request::InfoQueryType::Get);

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes.len(), 1);
            assert_eq!(nodes[0].tag, "count");
        } else {
            panic!("Expected NodeContent::Nodes");
        }
    }

    #[test]
    fn test_prekey_count_spec_parse_response() {
        let spec = PreKeyCountSpec::new();

        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("count").attr("value", "42").build()])
            .build();

        let result = spec.parse_response(&response.as_node_ref()).unwrap();
        assert_eq!(result.count, 42);
    }

    #[test]
    fn test_prekey_count_spec_parse_response_missing_value() {
        let spec = PreKeyCountSpec::new();

        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("count").build()])
            .build();

        let result = spec.parse_response(&response.as_node_ref()).unwrap();
        assert_eq!(result.count, 0); // Default to 0 if missing
    }

    #[test]
    fn test_prekey_fetch_spec_build_iq() {
        let jids = vec![
            "1234567890:0@s.whatsapp.net".parse().unwrap(),
            "0987654321:0@s.whatsapp.net".parse().unwrap(),
        ];
        let spec = PreKeyFetchSpec::new(jids);
        let iq = spec.build_iq();

        assert_eq!(iq.namespace, "encrypt");
        assert_eq!(iq.query_type, crate::request::InfoQueryType::Get);

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes.len(), 1);
            assert_eq!(nodes[0].tag, "key");
        } else {
            panic!("Expected NodeContent::Nodes");
        }
    }

    #[test]
    fn test_prekey_fetch_spec_with_reason() {
        let jids = vec!["1234567890:0@s.whatsapp.net".parse().unwrap()];
        let spec = PreKeyFetchSpec::with_reason(jids, PreKeyFetchReason::Retry);

        assert_eq!(spec.reason, Some(PreKeyFetchReason::Retry));
    }

    #[test]
    fn test_digest_key_bundle_spec_build_iq() {
        let spec = DigestKeyBundleSpec::new();
        let iq = spec.build_iq();

        assert_eq!(iq.namespace, "encrypt");
        assert_eq!(iq.query_type, crate::request::InfoQueryType::Get);

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes.len(), 1);
            assert_eq!(nodes[0].tag, "digest");
        } else {
            panic!("Expected NodeContent::Nodes");
        }
    }

    #[test]
    fn test_digest_key_bundle_spec_parse_response() {
        let spec = DigestKeyBundleSpec::new();
        let hash_bytes = vec![0xAA; 20]; // SHA-1 hash

        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("digest")
                .children([
                    NodeBuilder::new("registration")
                        .bytes(12345u32.to_be_bytes().to_vec())
                        .build(),
                    NodeBuilder::new("type").bytes(vec![5]).build(),
                    NodeBuilder::new("identity").bytes(vec![0x01; 32]).build(),
                    NodeBuilder::new("skey")
                        .children([
                            NodeBuilder::new("id").bytes(vec![0x00, 0x00, 0x01]).build(),
                            NodeBuilder::new("value").bytes(vec![0x02; 32]).build(),
                            NodeBuilder::new("signature").bytes(vec![0x03; 64]).build(),
                        ])
                        .build(),
                    NodeBuilder::new("list")
                        .children([
                            NodeBuilder::new("id").bytes(vec![0x00, 0x00, 0x0A]).build(),
                            NodeBuilder::new("id").bytes(vec![0x00, 0x00, 0x0B]).build(),
                        ])
                        .build(),
                    NodeBuilder::new("hash").bytes(hash_bytes.clone()).build(),
                ])
                .build()])
            .build();

        let result = spec.parse_response(&response.as_node_ref()).unwrap();
        assert_eq!(result.reg_id, 12345);
        assert_eq!(result.identity, IdentityKeyBytes::from_bytes([0x01; 32]));
        assert_eq!(result.skey_id, 1);
        assert_eq!(
            result.skey_pubkey,
            Some(SignedPreKeyPublicKey::from_bytes([0x02; 32]))
        );
        assert_eq!(
            result.skey_signature,
            Some(SignedPreKeySignature::from_bytes([0x03; 64]))
        );
        assert_eq!(result.prekey_ids, vec![10, 11]);
        assert_eq!(result.hash, PreKeyBundleHash::from_vec(hash_bytes));
    }

    #[test]
    fn test_digest_key_bundle_spec_parse_response_empty() {
        let spec = DigestKeyBundleSpec::new();

        let response = NodeBuilder::new("iq").attr("type", "result").build();

        // Missing <digest> child should error
        assert!(spec.parse_response(&response.as_node_ref()).is_err());
    }

    #[test]
    fn test_prekey_upload_spec_build_iq() {
        let pk = |b| PublicKey::from_djb_public_key_bytes(&[b; 32]).unwrap();

        let spec = PreKeyUploadSpec::new(
            12345,                                        // registration_id
            pk(1),                                        // identity_key
            1,                                            // signed_pre_key_id
            pk(2),                                        // signed_pre_key_public
            SignedPreKeySignature::from_bytes([3u8; 64]), // signed_pre_key_signature
            vec![(100, pk(4)), (101, pk(5))],             // pre_keys
        );
        let iq = spec.build_iq();

        assert_eq!(iq.namespace, "encrypt");
        assert_eq!(iq.query_type, crate::request::InfoQueryType::Set);

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            // Expected: registration, type, identity, list, skey
            assert_eq!(nodes.len(), 5);
            assert_eq!(nodes[0].tag, "registration");
            assert_eq!(nodes[1].tag, "type");
            assert_eq!(nodes[2].tag, "identity");
            assert_eq!(nodes[3].tag, "list");
            assert_eq!(nodes[4].tag, "skey");

            // Check that list has 2 pre-keys
            if let Some(list_children) = nodes[3].children() {
                assert_eq!(list_children.len(), 2);
                assert_eq!(list_children[0].tag, "key");
                assert_eq!(list_children[1].tag, "key");
            } else {
                panic!("Expected list to have children");
            }
        } else {
            panic!("Expected NodeContent::Nodes");
        }
    }

    #[test]
    fn test_prekey_upload_spec_parse_response() {
        let pk = |b| PublicKey::from_djb_public_key_bytes(&[b; 32]).unwrap();

        let spec = PreKeyUploadSpec::new(
            12345,
            pk(1),
            1,
            pk(2),
            SignedPreKeySignature::from_bytes([3u8; 64]),
            vec![(100, pk(4))],
        );

        let response = NodeBuilder::new("iq").attr("type", "result").build();

        let result = spec.parse_response(&response.as_node_ref());
        assert!(result.is_ok());
    }

    // ========================================================================
    // Tests for bidirectional ProtocolNode types
    // ========================================================================

    #[test]
    fn test_truncate_to_3bytes() {
        assert_eq!(truncate_to_3bytes(0x00345678), vec![0x34, 0x56, 0x78]);
        assert_eq!(truncate_to_3bytes(0x00000001), vec![0x00, 0x00, 0x01]);
        assert_eq!(truncate_to_3bytes(0x00ABCDEF), vec![0xAB, 0xCD, 0xEF]);
    }

    #[test]
    fn test_expand_from_3bytes() {
        assert_eq!(expand_from_3bytes(&[0x34, 0x56, 0x78]).unwrap(), 0x00345678);
        assert_eq!(expand_from_3bytes(&[0x00, 0x00, 0x01]).unwrap(), 0x00000001);
        assert_eq!(expand_from_3bytes(&[0xAB, 0xCD, 0xEF]).unwrap(), 0x00ABCDEF);
    }

    #[test]
    fn test_signed_prekey_node_round_trip() {
        // Use an ID that fits in 3 bytes (0x00XXXXXX)
        let original = SignedPreKeyNode::new(
            0x00345678,
            SignedPreKeyPublicKey::from_bytes([1; 32]),
            SignedPreKeySignature::from_bytes([2; 64]),
        );
        let node = original.clone().into_node();

        assert_eq!(node.tag, "skey");

        let parsed = SignedPreKeyNode::try_from_node(&node).unwrap();
        assert_eq!(parsed.id, original.id);
        assert_eq!(parsed.public_bytes, original.public_bytes);
        assert_eq!(parsed.signature, original.signature);
    }

    #[test]
    fn test_onetime_prekey_node_round_trip() {
        let original =
            OneTimePreKeyNode::new(0xABCDEF, OneTimePreKeyPublicKey::from_bytes([3; 32]));
        let node = original.clone().into_node();

        assert_eq!(node.tag, "key");

        let parsed = OneTimePreKeyNode::try_from_node(&node).unwrap();
        assert_eq!(parsed.id, original.id);
        assert_eq!(parsed.public_bytes, original.public_bytes);
    }

    #[test]
    fn test_prekey_bundle_user_node_structure() {
        let jid: Jid = "1234567890:33@s.whatsapp.net".parse().unwrap();
        let user_node = PreKeyBundleUserNode {
            jid: jid.clone(),
            registration_id: 12345,
            identity_key: IdentityKeyBytes::from_bytes([1; 32]),
            signed_pre_key: SignedPreKeyNode::new(
                100,
                SignedPreKeyPublicKey::from_bytes([2; 32]),
                SignedPreKeySignature::from_bytes([3; 64]),
            ),
            one_time_pre_key: Some(OneTimePreKeyNode::new(
                200,
                OneTimePreKeyPublicKey::from_bytes([4; 32]),
            )),
            kyber_pre_key: None,
            device_identity: Some(DeviceIdentityBytes::from_vec(vec![5; 128])),
        };

        let node = user_node.into_node();

        assert_eq!(node.tag, "user");
        assert_eq!(node.attrs().optional_jid("jid"), Some(jid));
        assert_eq!(
            node.attrs().optional_string("type").as_deref(),
            Some("result")
        );

        // Verify children count (registration, type, identity, skey, key, device-identity)
        if let Some(children) = node.children() {
            assert_eq!(children.len(), 6);
            assert_eq!(children[0].tag, "registration");
            assert_eq!(children[1].tag, "type");
            assert_eq!(children[2].tag, "identity");
            assert_eq!(children[3].tag, "skey");
            assert_eq!(children[4].tag, "key");
            assert_eq!(children[5].tag, "device-identity");
        } else {
            panic!("Expected user node to have children");
        }
    }

    #[test]
    fn test_prekey_bundle_user_node_round_trip() {
        let jid: Jid = "1234567890:33@s.whatsapp.net".parse().unwrap();
        let original = PreKeyBundleUserNode {
            jid: jid.clone(),
            registration_id: 12345,
            identity_key: IdentityKeyBytes::from_bytes([1; 32]),
            signed_pre_key: SignedPreKeyNode::new(
                100,
                SignedPreKeyPublicKey::from_bytes([2; 32]),
                SignedPreKeySignature::from_bytes([3; 64]),
            ),
            one_time_pre_key: Some(OneTimePreKeyNode::new(
                200,
                OneTimePreKeyPublicKey::from_bytes([4; 32]),
            )),
            kyber_pre_key: None,
            device_identity: Some(DeviceIdentityBytes::from_vec(vec![5; 128])),
        };

        let node = original.clone().into_node();
        let parsed = PreKeyBundleUserNode::try_from_node(&node).unwrap();

        assert_eq!(parsed.jid, original.jid);
        assert_eq!(parsed.registration_id, original.registration_id);
        assert_eq!(parsed.identity_key, original.identity_key);
        assert_eq!(parsed.signed_pre_key.id, original.signed_pre_key.id);
        assert_eq!(
            parsed.signed_pre_key.public_bytes,
            original.signed_pre_key.public_bytes
        );
        assert_eq!(
            parsed.signed_pre_key.signature,
            original.signed_pre_key.signature
        );
        assert!(parsed.one_time_pre_key.is_some());
        assert_eq!(
            parsed.one_time_pre_key.as_ref().unwrap().id,
            original.one_time_pre_key.as_ref().unwrap().id
        );
        assert_eq!(parsed.device_identity, original.device_identity);
    }

    #[test]
    fn test_prekey_bundle_user_node_without_optional_fields() {
        let jid: Jid = "1234567890:0@s.whatsapp.net".parse().unwrap();
        let original = PreKeyBundleUserNode {
            jid: jid.clone(),
            registration_id: 54321,
            identity_key: IdentityKeyBytes::from_bytes([9; 32]),
            signed_pre_key: SignedPreKeyNode::new(
                500,
                SignedPreKeyPublicKey::from_bytes([8; 32]),
                SignedPreKeySignature::from_bytes([7; 64]),
            ),
            one_time_pre_key: None,
            kyber_pre_key: None,
            device_identity: None,
        };

        let node = original.clone().into_node();

        // Verify structure
        if let Some(children) = node.children() {
            // Should have 4 children (registration, type, identity, skey) - no key, no device-identity
            assert_eq!(children.len(), 4);
            assert_eq!(children[0].tag, "registration");
            assert_eq!(children[1].tag, "type");
            assert_eq!(children[2].tag, "identity");
            assert_eq!(children[3].tag, "skey");
        } else {
            panic!("Expected user node to have children");
        }

        // Round-trip test
        let parsed = PreKeyBundleUserNode::try_from_node(&node).unwrap();
        assert_eq!(parsed.jid, original.jid);
        assert_eq!(parsed.registration_id, original.registration_id);
        assert!(parsed.one_time_pre_key.is_none());
        assert!(parsed.device_identity.is_none());
    }

    /// Helper: assert direct encode produces identical bytes to build_iq + marshal.
    fn assert_direct_encode_matches_marshal(num_prekeys: u32) {
        use crate::iq::spec::IqSpec;
        use crate::libsignal::protocol::KeyPair;

        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let identity = KeyPair::generate(&mut rng);
        let signed_prekey = KeyPair::generate(&mut rng);
        let sig = identity
            .private_key
            .calculate_signature(&signed_prekey.public_key.serialize(), &mut rng)
            .unwrap();

        let pre_keys: Vec<(u32, PublicKey)> = (1..=num_prekeys)
            .map(|id| {
                let kp = KeyPair::generate(&mut rng);
                (id, kp.public_key)
            })
            .collect();

        let spec = PreKeyUploadSpec::new(
            12345,
            identity.public_key,
            1,
            signed_prekey.public_key,
            SignedPreKeySignature::from_bytes(sig),
            pre_keys,
        );

        let request_id = "test-req-id-123";

        let mut direct_buf = Vec::new();
        let used = spec
            .encode_iq_direct(request_id, &mut direct_buf)
            .expect("encode_iq_direct should succeed");
        assert!(used);

        let iq = spec.build_iq();
        let iq_node = NodeBuilder::new("iq")
            .attr("id", request_id)
            .attr("xmlns", iq.namespace)
            .attr("type", iq.query_type.as_str())
            .attr("to", iq.to)
            .apply_content(iq.content)
            .build();
        let marshal_buf =
            wacore_binary::marshal_auto(&iq_node).expect("marshal_auto should succeed");

        assert_eq!(
            direct_buf, marshal_buf,
            "encode_iq_direct must match build_iq + marshal for {num_prekeys} prekeys"
        );
    }

    #[test]
    fn test_rotate_signed_pre_key_spec_node_shape() {
        let public = PublicKey::from_djb_public_key_bytes(&[0x42; 32]).unwrap();
        let spec = RotateSignedPreKeySpec::new(
            0x00AB_CDEF,
            public,
            SignedPreKeySignature::from_bytes([0x11; 64]),
        );
        let iq = spec.build_iq();

        assert_eq!(iq.namespace, "encrypt");
        assert_eq!(iq.query_type, crate::request::InfoQueryType::Set);

        let nodes = match &iq.content {
            Some(NodeContent::Nodes(n)) => n,
            _ => panic!("expected NodeContent::Nodes"),
        };
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].tag, "rotate");

        let rotate_children = nodes[0].children().expect("rotate has children");
        assert_eq!(rotate_children.len(), 1);
        let skey = &rotate_children[0];
        assert_eq!(skey.tag, "skey");

        let bytes_of = |tag: &str| -> Vec<u8> {
            let child = skey.get_optional_child(tag).expect("skey child present");
            match child.content.as_ref() {
                Some(NodeContent::Bytes(b)) => b.clone(),
                _ => panic!("{tag} must be bytes"),
            }
        };
        assert_eq!(bytes_of("id").len(), 3);
        assert_eq!(bytes_of("id"), vec![0xAB, 0xCD, 0xEF]);
        assert_eq!(bytes_of("value").len(), 32);
        assert_eq!(bytes_of("signature").len(), 64);
    }

    #[test]
    fn test_encode_iq_direct_matches_marshal_5_keys() {
        assert_direct_encode_matches_marshal(5);
    }

    #[test]
    fn test_encode_iq_direct_matches_marshal_0_keys() {
        assert_direct_encode_matches_marshal(0);
    }

    #[test]
    fn test_encode_iq_direct_matches_marshal_1_key() {
        assert_direct_encode_matches_marshal(1);
    }
    fn kyber_entry(id: u32) -> KyberPreKeyNode {
        KyberPreKeyNode {
            id,
            public: KyberPublicKey::from_vec(vec![
                7;
                crate::libsignal::protocol::KYBER_PUBLIC_KEY_SIZE
            ]),
            signature: KyberPreKeySignature::from_bytes([9; 64]),
        }
    }

    fn content_nodes<'a>(iq: &'a InfoQuery<'_>) -> &'a [Node] {
        match &iq.content {
            Some(NodeContent::Nodes(nodes)) => nodes,
            _ => panic!("expected child nodes"),
        }
    }

    fn tags(nodes: &[Node]) -> Vec<&str> {
        nodes.iter().map(|node| node.tag.as_ref()).collect()
    }

    #[test]
    fn kyber_prekey_node_round_trips_with_a_three_byte_id() {
        let key = kyber_entry(0x01_02_03);
        let node = key.to_node("pqkey");
        assert_eq!(tags(node.children().unwrap()), ["id", "value", "signature"]);
        assert_eq!(
            node.get_optional_child("id").unwrap().content,
            Some(NodeContent::Bytes(vec![1, 2, 3]))
        );
        assert_eq!(KyberPreKeyNode::parse(&node.as_node_ref()), Some(key));
    }

    #[test]
    fn malformed_kyber_prekey_entries_read_as_absent() {
        let short_key = KyberPreKeyNode {
            public: KyberPublicKey::from_vec(vec![
                7;
                crate::libsignal::protocol::KYBER_PUBLIC_KEY_SIZE
                    - 1
            ]),
            ..kyber_entry(1)
        };
        let reserved_id = kyber_entry(crate::libsignal::protocol::KYBER_PRE_KEY_ID_LIMIT);
        let short_signature = NodeBuilder::new("pqkey")
            .children([
                NodeBuilder::new("id").bytes(vec![0, 0, 1]).build(),
                NodeBuilder::new("value")
                    .bytes(vec![7; crate::libsignal::protocol::KYBER_PUBLIC_KEY_SIZE])
                    .build(),
                NodeBuilder::new("signature").bytes(vec![9; 63]).build(),
            ])
            .build();
        let long_id = NodeBuilder::new("pqkey")
            .children([
                NodeBuilder::new("id").bytes(vec![0, 0, 0, 1]).build(),
                NodeBuilder::new("value")
                    .bytes(vec![7; crate::libsignal::protocol::KYBER_PUBLIC_KEY_SIZE])
                    .build(),
                NodeBuilder::new("signature").bytes(vec![9; 64]).build(),
            ])
            .build();
        for node in [
            short_key.to_node("pqkey"),
            reserved_id.to_node("pqkey"),
            short_signature,
            long_id,
        ] {
            assert_eq!(KyberPreKeyNode::parse(&node.as_node_ref()), None);
        }
    }

    #[test]
    fn a_bundle_reads_pqkey_before_the_deprecated_pq() {
        let user = |children: Vec<Node>| NodeBuilder::new("user").children(children).build();
        let both = user(vec![
            kyber_entry(5).to_node("pq"),
            kyber_entry(6).to_node("pqkey"),
        ]);
        assert_eq!(
            KyberPreKeyNode::from_bundle_node(&both.as_node_ref()).map(|key| key.id),
            Some(6)
        );
        let legacy = user(vec![kyber_entry(5).to_node("pq")]);
        assert_eq!(
            KyberPreKeyNode::from_bundle_node(&legacy.as_node_ref()).map(|key| key.id),
            Some(5)
        );
        // WAWebRetryRequestParser takes `pqkey ?? pq` first and only then
        // parses, so a malformed `pqkey` hides a valid `pq`.
        let malformed = user(vec![
            kyber_entry(5).to_node("pq"),
            KyberPreKeyNode {
                public: KyberPublicKey::from_vec(vec![1; 10]),
                ..kyber_entry(6)
            }
            .to_node("pqkey"),
        ]);
        assert_eq!(
            KyberPreKeyNode::from_bundle_node(&malformed.as_node_ref()),
            None
        );
        assert_eq!(
            KyberPreKeyNode::from_bundle_node(&user(vec![]).as_node_ref()),
            None
        );
    }

    #[test]
    fn pq_set_and_add_follow_the_wa_web_stanza_order() {
        let set = PqPreKeySetSpec {
            last_resort: kyber_entry(201),
            keys: vec![kyber_entry(1), kyber_entry(2)],
        }
        .build_iq();
        assert_eq!(set.namespace, "encrypt");
        assert_eq!(set.query_type, crate::request::InfoQueryType::Set);
        let nodes = content_nodes(&set);
        assert_eq!(tags(nodes), ["pq_last_resort_key", "pq_list"]);
        assert_eq!(tags(nodes[1].children().unwrap()), ["key", "key"]);
        assert_eq!(
            KyberPreKeyNode::parse(&nodes[0].as_node_ref()),
            Some(kyber_entry(201))
        );

        let add = PqPreKeyAddSpec {
            keys: vec![kyber_entry(3)],
        }
        .build_iq();
        let nodes = content_nodes(&add);
        assert_eq!(tags(nodes), ["op", "pq_list"]);
        assert_eq!(
            nodes[0]
                .as_node_ref()
                .attrs()
                .optional_string("mode")
                .as_deref(),
            Some("add")
        );
        assert_eq!(
            KyberPreKeyNode::parse(&nodes[1].children().unwrap()[0].as_node_ref()),
            Some(kyber_entry(3))
        );
    }

    #[test]
    fn a_prekey_fetch_asks_for_kyber_keys_only_when_told_to() {
        let jids = vec!["1234567890:1@lid".parse().unwrap()];
        let pqsupport = |spec: PreKeyFetchSpec| {
            let iq = spec.build_iq();
            content_nodes(&iq)[0]
                .as_node_ref()
                .attrs()
                .optional_string("pqsupport")
                .map(|value| value.into_owned())
        };
        assert_eq!(pqsupport(PreKeyFetchSpec::new(jids.clone())), None);
        assert_eq!(
            pqsupport(PreKeyFetchSpec::new(jids).with_pq_support(true)).as_deref(),
            Some("true")
        );
    }

    #[test]
    fn a_pq_digest_response_names_its_kyber_keys() {
        let id = |value: u8| NodeBuilder::new("id").bytes(vec![0, 0, value]).build();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("digest")
                .children([
                    NodeBuilder::new("registration")
                        .bytes(12345u32.to_be_bytes().to_vec())
                        .build(),
                    NodeBuilder::new("type").bytes(vec![5]).build(),
                    NodeBuilder::new("identity").bytes(vec![0x01; 32]).build(),
                    NodeBuilder::new("skey")
                        .children([
                            id(1),
                            NodeBuilder::new("value").bytes(vec![0x02; 32]).build(),
                            NodeBuilder::new("signature").bytes(vec![0x03; 64]).build(),
                        ])
                        .build(),
                    NodeBuilder::new("list").children([id(10)]).build(),
                    NodeBuilder::new("pq_list").children([id(8), id(7)]).build(),
                    NodeBuilder::new("pq_last_resort_key")
                        .children([id(201)])
                        .build(),
                    NodeBuilder::new("hash").bytes(vec![0xAA; 32]).build(),
                ])
                .build()])
            .build();
        let result = DigestKeyBundleSpec::new()
            .parse_response(&response.as_node_ref())
            .unwrap();
        assert!(result.is_pq_hash());
        assert_eq!(result.prekey_ids, [10]);
        assert_eq!(result.pq_prekey_ids, [8, 7]);
        assert_eq!(result.pq_last_resort_id, Some(201));
    }
}
