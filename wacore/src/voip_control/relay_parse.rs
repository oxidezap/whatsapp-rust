//! Parse the `<relay>` block from a call ack into [`RelayData`] (hbh_key, relay key,
//! indexed tokens, te2 endpoints) and select outbound relay candidates.
//!
//! wacrg spec: relay-candidates (REL-01), stun-relay (REL-02).
use crate::types::byte_roles::{HbhKey, RelayKey, RelayToken, VoipAuthToken, VoipIntegrityKey};

use base64::prelude::*;
use std::collections::HashMap;
use wacore_binary::NodeRef;

/// Length of the `<hbh_key>` material: a 14-byte salt seed plus a 16-byte key seed. A wire constant,
/// so it lives with the parser that validates it; the HBH SRTP module names it from here.
pub(crate) const HBH_KEY_LEN: usize = 30;

/// Default relay port from a te2 endpoint (0x0D96).
pub const WHATSAPP_RELAY_PORT: u16 = 3478;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayAddress {
    pub protocol: u8,
    pub ipv4: Option<String>,
    pub ipv6: Option<String>,
    pub port: u16,
}

#[derive(Clone, Debug, Default)]
pub struct RelayEndpoint {
    pub relay_id: u32,
    pub relay_name: String,
    pub token_id: u32,
    pub auth_token_id: u32,
    pub is_fna: bool,
    /// Raw 6-byte IPv4:port from the latest matching te2; used verbatim in relaylatency.
    pub ipv4_te2_bytes: Option<[u8; 6]>,
    pub addresses: Vec<RelayAddress>,
    pub c2r_rtt_ms: Option<u32>,
}

/// The two independently keyed entries carried by a relay's `te2` attributes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RelayCandidateKind {
    /// Candidate using `token_id`.
    Normal,
    /// Independent cross-region candidate using `xtoken_id`.
    Xpop,
}

/// A relay entry before projection into the legacy [`RelayData`] API.
///
/// Xpop RTT is metadata, not a priority: the native engine combines it with measured
/// connectivity and gated RTT weighting. The current Rust transport elects one endpoint.
#[derive(Clone, Debug)]
pub struct RelayCandidate {
    pub kind: RelayCandidateKind,
    pub endpoint: RelayEndpoint,
    pub xrtt_ms: Option<u32>,
    pub max_peer_c2r_rtt_ms: Option<u32>,
}

#[derive(Clone, Default)]
pub struct RelayData {
    pub hbh_key: Option<HbhKey>,
    /// Raw `<hbh_key>` content (ASCII base64); used as the STUN MESSAGE-INTEGRITY key.
    pub hbh_key_ascii: Option<VoipIntegrityKey>,
    pub relay_key: Option<RelayKey>,
    /// Raw `<key>` content before base64 decode; the STUN MESSAGE-INTEGRITY key material.
    pub relay_key_ascii: Option<VoipIntegrityKey>,
    pub warp_mi_tag_len: Option<u32>,
    pub uuid: Option<String>,
    pub self_pid: Option<u32>,
    pub peer_pid: Option<u32>,
    pub relay_tokens: Vec<RelayToken>,
    pub auth_tokens: Vec<VoipAuthToken>,
    pub endpoints: Vec<RelayEndpoint>,
}

// Manual Debug so a stray `{:?}` (e.g. on Event::IncomingCall, which carries this) can't leak the
// SRTP master key, the STUN MESSAGE-INTEGRITY key, or the relay/auth tokens. Matches the redaction
// the sibling key structs already apply (E2eSrtpKeys, SrtpKeyingMaterial, CallConfig).
impl core::fmt::Debug for RelayData {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        fn redact<T>(o: &Option<T>) -> Option<&'static str> {
            o.as_ref().map(|_| "[redacted]")
        }
        f.debug_struct("RelayData")
            .field("hbh_key", &redact(&self.hbh_key))
            .field("hbh_key_ascii", &redact(&self.hbh_key_ascii))
            .field("relay_key", &redact(&self.relay_key))
            .field("relay_key_ascii", &redact(&self.relay_key_ascii))
            .field("warp_mi_tag_len", &self.warp_mi_tag_len)
            .field("uuid", &self.uuid)
            .field("self_pid", &self.self_pid)
            .field("peer_pid", &self.peer_pid)
            .field(
                "relay_tokens",
                &format_args!("[{} redacted]", self.relay_tokens.len()),
            )
            .field(
                "auth_tokens",
                &format_args!("[{} redacted]", self.auth_tokens.len()),
            )
            .field("endpoints", &self.endpoints)
            .finish()
    }
}

fn looks_like_base64(txt: &str) -> bool {
    txt.len() >= 4
        && txt
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/' || c == b'=')
}

fn try_decode_base64(bytes: &[u8]) -> Option<Vec<u8>> {
    let txt = std::str::from_utf8(bytes).ok()?;
    if !looks_like_base64(txt) {
        return None;
    }
    BASE64_STANDARD.decode(txt).ok().or_else(|| {
        BASE64_STANDARD_NO_PAD
            .decode(txt.trim_end_matches('='))
            .ok()
    })
}

/// Bytes content of a node, accepting either Bytes or String (UTF-8) content.
fn node_content_bytes(node: &NodeRef<'_>) -> Option<Vec<u8>> {
    if let Some(b) = node.content_bytes() {
        return Some(b.to_vec());
    }
    node.content_str().map(|s| s.as_bytes().to_vec())
}

/// Decode `<hbh_key>` to its 14B salt seed + 16B key seed; handles double-base64.
pub fn decode_hbh_key(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.is_empty() {
        return None;
    }
    let mut decoded = try_decode_base64(bytes).unwrap_or_else(|| bytes.to_vec());
    if decoded.len() != HBH_KEY_LEN
        && let Some(inner) = try_decode_base64(&decoded)
        && inner.len() == HBH_KEY_LEN
    {
        decoded = inner;
    }
    (decoded.len() == HBH_KEY_LEN).then_some(decoded)
}

/// Decode `<key>` to its raw bytes (16B for STUN MI), falling back to the input.
pub fn decode_relay_key_content(bytes: &[u8]) -> Vec<u8> {
    try_decode_base64(bytes).unwrap_or_else(|| bytes.to_vec())
}

/// Decode `<raw_e2e>` (keygen v2): base64, min 32 bytes for the E2E SRTP IKM.
pub fn decode_raw_e2e_content(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.is_empty() {
        return None;
    }
    let decoded = try_decode_base64(bytes).unwrap_or_else(|| bytes.to_vec());
    (decoded.len() >= 32).then_some(decoded)
}

/// Bound on a relay-supplied `<token id=...>` index. The relay is untrusted, so an unbounded
/// id would let it force an arbitrarily large allocation.
const MAX_RELAY_TOKENS: usize = 64;

fn parse_indexed_tokens<T: From<Vec<u8>> + Default>(children: &[NodeRef<'_>], tag: &str) -> Vec<T> {
    let mut tokens: Vec<T> = Vec::new();
    for node in children.iter().filter(|c| c.tag.as_ref() == tag) {
        let Some(bytes) = node_content_bytes(node) else {
            continue;
        };
        let id = node
            .attrs()
            .optional_string("id")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(tokens.len());
        if id >= MAX_RELAY_TOKENS {
            continue;
        }
        while tokens.len() <= id {
            tokens.push(T::default());
        }
        tokens[id] = T::from(bytes);
    }
    tokens
}

fn parse_te2_address(bytes: &[u8], protocol: u8) -> Option<RelayAddress> {
    match bytes.len() {
        6 => Some(RelayAddress {
            protocol,
            ipv4: Some(format!(
                "{}.{}.{}.{}",
                bytes[0], bytes[1], bytes[2], bytes[3]
            )),
            ipv6: None,
            port: ((bytes[4] as u16) << 8) | bytes[5] as u16,
        }),
        18 => {
            let mut parts = Vec::with_capacity(8);
            for i in (0..16).step_by(2) {
                parts.push(format!(
                    "{:x}",
                    ((bytes[i] as u16) << 8) | bytes[i + 1] as u16
                ));
            }
            Some(RelayAddress {
                protocol,
                ipv4: None,
                ipv6: Some(parts.join(":")),
                port: ((bytes[16] as u16) << 8) | bytes[17] as u16,
            })
        }
        _ => None,
    }
}

/// Parse a `<relay>` node into [`RelayData`], rejecting conflicting candidate token bindings.
pub fn parse_relay_data(relay_node: &NodeRef<'_>) -> Option<RelayData> {
    let children = relay_node.children().unwrap_or_default();
    let find_bytes = |tag: &str| {
        children
            .iter()
            .find(|c| c.tag.as_ref() == tag)
            .and_then(node_content_bytes)
    };

    let key_bytes = find_bytes("key");
    let hbh_key_bytes = find_bytes("hbh_key");
    let warp_mi_tag_len = find_bytes("warp_mi_tag_len")
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&n| n > 0);

    let relay_tokens = parse_indexed_tokens(children, "token");
    let auth_tokens = parse_indexed_tokens(children, "auth_token");

    let endpoints = parse_relay_candidates(relay_node)?
        .into_iter()
        .map(|candidate| candidate.endpoint)
        .collect();

    let mut attrs = relay_node.attrs();
    Some(RelayData {
        hbh_key: hbh_key_bytes
            .as_deref()
            .and_then(decode_hbh_key)
            .map(HbhKey::from_vec),
        hbh_key_ascii: hbh_key_bytes.map(VoipIntegrityKey::from_vec),
        relay_key: key_bytes
            .as_deref()
            .map(|bytes| RelayKey::from_vec(decode_relay_key_content(bytes))),
        relay_key_ascii: key_bytes.map(VoipIntegrityKey::from_vec),
        warp_mi_tag_len,
        uuid: attrs.optional_string("uuid").map(|s| s.into_owned()),
        self_pid: attrs
            .optional_string("self_pid")
            .and_then(|s| s.parse().ok()),
        peer_pid: attrs
            .optional_string("peer_pid")
            .and_then(|s| s.parse().ok()),
        relay_tokens,
        auth_tokens,
        endpoints,
    })
}

/// Parse normal and xpop entries independently, keyed by `(relay_id, kind)`.
///
/// A valid normal token retains the existing Rust selection preference; an xpop token
/// is an additional candidate, including when both attributes are present. Without
/// either valid attribute, normal token 0 preserves the legacy default. Candidate
/// metadata is available here without adding fields to public legacy struct literals.
///
/// Conflicting tokens for the same identity reject the relay block instead of pairing
/// an address with a token from another entry. Address updates replace the same family
/// and protocol while preserving other families/protocols. See PR #1913 for the
/// pinned native evidence and the limits of this projection.
pub fn parse_relay_candidates(relay_node: &NodeRef<'_>) -> Option<Vec<RelayCandidate>> {
    let mut candidates: Vec<RelayCandidate> = Vec::new();
    let mut index_by_key = HashMap::new();
    for te2 in relay_node
        .children()
        .unwrap_or_default()
        .iter()
        .filter(|c| c.tag.as_ref() == "te2")
    {
        let Some(bytes) = node_content_bytes(te2) else {
            continue;
        };
        let mut attrs = te2.attrs();
        let relay_id = attrs
            .optional_string("relay_id")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let relay_name = attrs
            .optional_string("relay_name")
            .map(|s| s.into_owned())
            .unwrap_or_default();
        let normal = attrs
            .optional_string("token_id")
            .and_then(|s| s.parse::<u32>().ok());
        let xpop = attrs
            .optional_string("xtoken_id")
            .and_then(|s| s.parse::<u32>().ok());
        let auth_token_id = attrs
            .optional_string("auth_token_id")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let protocol = attrs
            .optional_string("protocol")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0);
        // Native relay entries support UDP (0) and TCP (1), never arbitrary transports.
        if !(0..=1).contains(&protocol) {
            continue;
        }
        let protocol = protocol as u8;
        let is_fna = attrs.optional_string("is_fna").as_deref() == Some("1");
        let c2r_rtt_ms = attrs
            .optional_string("c2r_rtt")
            .and_then(|s| s.parse().ok());
        let max_peer_c2r_rtt_ms = attrs
            .optional_string("max_peer_c2r_rtt")
            .and_then(|s| s.parse().ok());
        let xrtt_ms = attrs
            .optional_string("xrtt_ms")
            .and_then(|s| s.parse().ok())
            .unwrap_or(100);
        let Some(address) = parse_te2_address(&bytes, protocol) else {
            continue;
        };
        let normal = normal.or_else(|| xpop.is_none().then_some(0));
        let ipv4 = address.ipv4.is_some();
        let mut address = Some(address);
        for (kind, token_id) in [
            (RelayCandidateKind::Normal, normal),
            (RelayCandidateKind::Xpop, xpop),
        ] {
            let Some(token_id) = token_id else { continue };
            let idx = *index_by_key.entry((relay_id, kind)).or_insert_with(|| {
                candidates.push(RelayCandidate {
                    kind,
                    endpoint: RelayEndpoint {
                        relay_id,
                        relay_name: relay_name.clone(),
                        token_id,
                        auth_token_id,
                        is_fna,
                        ipv4_te2_bytes: None,
                        addresses: Vec::new(),
                        c2r_rtt_ms,
                    },
                    xrtt_ms: (kind == RelayCandidateKind::Xpop).then_some(xrtt_ms),
                    max_peer_c2r_rtt_ms,
                });
                candidates.len() - 1
            });
            let candidate = &mut candidates[idx];
            let endpoint = &mut candidate.endpoint;
            if endpoint.token_id != token_id {
                return None;
            }
            endpoint.relay_name.clone_from(&relay_name);
            endpoint.auth_token_id = auth_token_id;
            endpoint.is_fna = is_fna;
            endpoint.c2r_rtt_ms = c2r_rtt_ms;
            candidate.max_peer_c2r_rtt_ms = max_peer_c2r_rtt_ms;
            candidate.xrtt_ms = (kind == RelayCandidateKind::Xpop).then_some(xrtt_ms);
            // The native entry has one address slot per family and protocol.
            endpoint
                .addresses
                .retain(|old| old.protocol != protocol || old.ipv4.is_some() != ipv4);
            // Move the common single-candidate address; only dual entries need a clone.
            endpoint
                .addresses
                .push(if kind == RelayCandidateKind::Normal && xpop.is_some() {
                    address.as_ref()?.clone()
                } else {
                    address.take()?
                });
            if bytes.len() == 6 && protocol == 0 {
                let mut six = [0; 6];
                six.copy_from_slice(&bytes);
                endpoint.ipv4_te2_bytes = Some(six);
            }
        }
    }
    Some(candidates)
}

/// Find and parse the `<relay>` child of an ack node.
pub fn parse_relay_data_from_ack(ack_node: &NodeRef<'_>) -> Option<RelayData> {
    let relay = ack_node
        .children()?
        .iter()
        .find(|c| c.tag.as_ref() == "relay")?;
    parse_relay_data(relay)
}

/// Merge a patch (e.g. the accept ack's hbh_key) over an existing relay block.
pub fn merge_relay_data(base: RelayData, patch: RelayData) -> RelayData {
    RelayData {
        hbh_key: patch.hbh_key.or(base.hbh_key),
        hbh_key_ascii: patch.hbh_key_ascii.or(base.hbh_key_ascii),
        relay_key: patch.relay_key.or(base.relay_key),
        relay_key_ascii: patch.relay_key_ascii.or(base.relay_key_ascii),
        warp_mi_tag_len: patch.warp_mi_tag_len.or(base.warp_mi_tag_len),
        uuid: patch.uuid.or(base.uuid),
        self_pid: patch.self_pid.or(base.self_pid),
        peer_pid: patch.peer_pid.or(base.peer_pid),
        relay_tokens: if patch.relay_tokens.is_empty() {
            base.relay_tokens
        } else {
            patch.relay_tokens
        },
        auth_tokens: if patch.auth_tokens.is_empty() {
            base.auth_tokens
        } else {
            patch.auth_tokens
        },
        endpoints: if patch.endpoints.is_empty() {
            base.endpoints
        } else {
            patch.endpoints
        },
    }
}

/// The relay port WhatsApp Web uses when `shouldUseOriginalRelayPort()` is false.
///
/// In Web 2.3000.1047483476, `WAWebVoipSctpConnectionManager` uses the advertised port when that
/// gate is true and this port otherwise. It connects multiple relay candidates. A successful
/// handshake alone does not establish whether a port carries inbound media.
///
/// Preferring this port over an advertised port that also answers is a local hypothesis about
/// one-way calls, not a confirmed routing requirement. It still needs a same-host comparison of
/// both handshakes, the selected port and inbound packets before SRTP authentication.
pub const WEB_CLIENT_RELAY_PORT: u16 = 3480;

/// FNA relays (is_fna=1, auth_token_id=0) are inbound-only; not for outbound relaylatency.
pub fn is_outbound_relay_candidate(endpoint: &RelayEndpoint) -> bool {
    !endpoint.is_fna && endpoint.auth_token_id != 0
}

/// Outbound relay entries sorted by relay_id, retaining normal and xpop token bindings.
pub fn get_outbound_relay_endpoints(relay_data: &RelayData) -> Vec<RelayEndpoint> {
    let mut out: Vec<RelayEndpoint> = relay_data
        .endpoints
        .iter()
        .filter(|ep| is_outbound_relay_candidate(ep))
        .cloned()
        .collect();
    out.sort_by_key(|ep| ep.relay_id);
    out
}

/// The relay endpoint to connect the MEDIA transport to.
///
/// Prefer an endpoint on [`WEB_CLIENT_RELAY_PORT`]. See that constant for the evidence and limits
/// behind this local preference.
///
/// Below that: `auth_token_id` only gates relaylatency probes, so an offer that carries every
/// endpoint with `auth_token_id=0` has no relaylatency candidate yet must still connect for media.
/// Prefer a relaylatency candidate, else any non-FNA endpoint, else the first; otherwise the call is
/// dropped with no media.
///
/// At each tier prefer a USABLE endpoint -- one with an IPv4 address to dial AND a token we hold --
/// so a preferred-but-unusable endpoint doesn't drop a call that a later fallback endpoint in the
/// same relay block could carry. If nothing is usable, fall back to the prior selection so
/// `CallConfig::from_relay` still surfaces a precise NoRelayIpv4/NoRelayToken error.
pub fn get_media_relay_endpoint(relay_data: &RelayData) -> Option<&RelayEndpoint> {
    // A sparse `token id=...` block pads the missing lower indices with empty Vecs (parse_indexed_tokens),
    // so an endpoint referencing a never-sent token_id has a present-but-empty slot. Treat that as no
    // token, or a padded slot would mask a later endpoint whose token the relay actually provided.
    let usable = |e: &RelayEndpoint| {
        get_primary_ipv4_address(e).is_some()
            && relay_data
                .relay_tokens
                .get(e.token_id as usize)
                .is_some_and(|t| !t.is_empty())
    };
    // Judged on the IPv4 address the transport actually dials, not on any address the endpoint
    // happens to carry: an IPv6-only 3480 entry would not change where we connect.
    let on_web_client_port = |e: &RelayEndpoint| {
        get_primary_ipv4_address(e).is_some_and(|(_, port)| port == WEB_CLIENT_RELAY_PORT)
    };
    let pick = |usable_only: bool| {
        relay_data
            .endpoints
            .iter()
            .find(|e| on_web_client_port(e) && (!usable_only || usable(e)))
            .or_else(|| {
                relay_data
                    .endpoints
                    .iter()
                    .find(|e| is_outbound_relay_candidate(e) && (!usable_only || usable(e)))
            })
            .or_else(|| {
                relay_data
                    .endpoints
                    .iter()
                    .find(|e| !e.is_fna && (!usable_only || usable(e)))
            })
            .or_else(|| {
                relay_data
                    .endpoints
                    .iter()
                    .find(|e| !usable_only || usable(e))
            })
    };
    pick(true).or_else(|| pick(false))
}

/// Raw 6-byte IPv4:port for relaylatency (prefers the verbatim te2 bytes).
pub fn get_ipv4_address_bytes(endpoint: &RelayEndpoint) -> Option<[u8; 6]> {
    if let Some(bytes) = endpoint.ipv4_te2_bytes {
        return Some(bytes);
    }
    for addr in &endpoint.addresses {
        if addr.protocol != 0 {
            continue;
        }
        let Some(ipv4) = &addr.ipv4 else { continue };
        let Ok(ip) = ipv4.parse::<std::net::Ipv4Addr>() else {
            continue;
        };
        let mut buf = [0u8; 6];
        buf[..4].copy_from_slice(&ip.octets());
        buf[4] = (addr.port >> 8) as u8;
        buf[5] = addr.port as u8;
        return Some(buf);
    }
    None
}

/// The UDP IPv4 address supported by the current media transport.
pub fn get_primary_ipv4_address(endpoint: &RelayEndpoint) -> Option<(String, u16)> {
    endpoint
        .addresses
        .iter()
        .filter(|a| a.protocol == 0)
        .find_map(|a| a.ipv4.clone().map(|ip| (ip, a.port)))
}

/// The endpoint's `<auth_token>`, or empty when the relay carries no matching one.
///
/// No special case for id 0: it is an ordinary index that `auth_token_id` defaults to when the
/// attribute is absent, so skipping it would blank the credential for the most common shape of
/// offer. An empty or absent slot answers empty, the honest "there is no token here".
pub fn select_auth_token(auth_tokens: &[VoipAuthToken], auth_token_id: u32) -> VoipAuthToken {
    auth_tokens
        .get(auth_token_id as usize)
        .filter(|token| !token.is_empty())
        .cloned()
        .unwrap_or_default()
}

/// ice-ufrag for the synthetic SDP: base64 of the raw auth_token bytes.
pub fn token_to_ice_ufrag(token_bytes: &[u8]) -> String {
    if token_bytes.is_empty() {
        return String::new();
    }
    BASE64_STANDARD.encode(token_bytes)
}

/// ice-ufrag for the synthetic SDP of one relay endpoint: its `<auth_token>`, or the allocate
/// `<token>` when the relay carried no auth token for it. WA Web builds the SDP answer with
/// `authToken ?? token` (`WAWebVoipRelayConnectionUtils`, `USE_AUTH_TOKEN_FOR_ICE`), where
/// `authToken` is null when `auth_tokens` is absent or `auth_token_id` is out of range. An
/// offer ack without `<auth_token>` children (the shape an Android login sees) therefore still
/// gets a ufrag the relay accepts instead of an empty one.
///
/// The two are separately indexed sets (`auth_token_id` and `token_id`), and the `<token>` is
/// the STUN allocation credential that goes on the wire as `RELAY-TOKEN`. When an auth token
/// exists, a ufrag built from the allocate token instead is refused at the browser's first
/// connectivity check, which surfaces as a call that will not connect rather than as a bad
/// credential.
pub fn endpoint_ice_ufrag(auth_token: &VoipAuthToken, relay_token: &RelayToken) -> String {
    if auth_token.is_empty() {
        token_to_ice_ufrag(relay_token.as_slice())
    } else {
        token_to_ice_ufrag(auth_token.as_slice())
    }
}

/// ice-pwd for the synthetic SDP: base64 of the relay key.
pub fn get_relay_key_for_sdp(relay_data: &RelayData) -> String {
    match &relay_data.relay_key {
        Some(k) if !k.is_empty() => BASE64_STANDARD.encode(k.as_slice()),
        _ => String::new(),
    }
}

/// Find the first `<relay>` node anywhere in the subtree (the offer's relay may sit under `<call>`
/// or `<offer>` depending on server framing). Pure node walking, so it lives with the relay parser
/// and compiles without the engine.
pub fn find_relay<'a, 'b>(nr: &'b NodeRef<'a>) -> Option<&'b NodeRef<'a>> {
    if nr.tag.as_ref() == "relay" {
        return Some(nr);
    }
    nr.children().and_then(|cs| cs.iter().find_map(find_relay))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wacore_binary::Node;
    use wacore_binary::builder::NodeBuilder;

    #[test]
    fn ipv4_address_bytes_skip_malformed_and_pick_later_valid() {
        let addr = |ip: &str, port| RelayAddress {
            protocol: 0,
            ipv4: Some(ip.to_owned()),
            ipv6: None,
            port,
        };
        let mut ep = RelayEndpoint::default();
        for bad in ["1.2.bad.3.4", "1.2.256.3.4", "1.2..3.4"] {
            ep.addresses = vec![addr(bad, 3478)];
            assert_eq!(get_ipv4_address_bytes(&ep), None, "{bad:?}");
            ep.addresses.push(addr("5.6.7.8", 3479));
            assert_eq!(
                get_ipv4_address_bytes(&ep),
                Some([5, 6, 7, 8, 0x0d, 0x97]),
                "{bad:?}"
            );
        }
    }

    fn as_ref(n: &Node) -> NodeRef<'_> {
        n.as_node_ref()
    }

    fn sample_relay() -> Node {
        let hbh30: Vec<u8> = (0x40u8..0x5e).collect(); // 30 bytes
        let key16: Vec<u8> = (0x10u8..0x20).collect(); // 16 bytes
        NodeBuilder::new("relay")
            .attr("uuid", "relay-uuid")
            .attr("self_pid", "11")
            .attr("peer_pid", "22")
            .children([
                NodeBuilder::new("key")
                    .bytes(BASE64_STANDARD.encode(&key16).into_bytes())
                    .build(),
                NodeBuilder::new("hbh_key")
                    .bytes(BASE64_STANDARD.encode(&hbh30).into_bytes())
                    .build(),
                NodeBuilder::new("warp_mi_tag_len")
                    .bytes(b"4".to_vec())
                    .build(),
                NodeBuilder::new("token")
                    .attr("id", "0")
                    .bytes(vec![0xaa, 0xbb, 0xcc])
                    .build(),
                NodeBuilder::new("auth_token")
                    .attr("id", "1")
                    .bytes(vec![0x11, 0x22])
                    .build(),
                NodeBuilder::new("te2")
                    .attr("relay_id", "1")
                    .attr("relay_name", "gru1c02")
                    .attr("token_id", "0")
                    .attr("auth_token_id", "1")
                    .attr("c2r_rtt", "33")
                    .bytes(vec![157, 240, 226, 133, 0x0d, 0x96])
                    .build(),
                // FNA inbound-only endpoint (auth_token_id=0).
                NodeBuilder::new("te2")
                    .attr("relay_id", "2")
                    .attr("relay_name", "fldb1")
                    .attr("auth_token_id", "0")
                    .attr("is_fna", "1")
                    .bytes(vec![10, 0, 0, 1, 0x0d, 0x96])
                    .build(),
            ])
            .build()
    }

    #[test]
    fn parses_keys_tokens_and_endpoints() {
        let node = sample_relay();
        let rd = parse_relay_data(&as_ref(&node)).unwrap();

        let hbh30: Vec<u8> = (0x40u8..0x5e).collect();
        let key16: Vec<u8> = (0x10u8..0x20).collect();
        assert_eq!(rd.hbh_key, Some(HbhKey::from_vec(hbh30)));
        assert_eq!(rd.relay_key, Some(RelayKey::from_vec(key16)));
        assert_eq!(rd.warp_mi_tag_len, Some(4));
        assert_eq!(rd.uuid.as_deref(), Some("relay-uuid"));
        assert_eq!(rd.self_pid, Some(11));
        assert_eq!(rd.peer_pid, Some(22));
        assert_eq!(
            rd.relay_tokens[0],
            RelayToken::from_vec(vec![0xaa, 0xbb, 0xcc])
        );
        assert_eq!(rd.auth_tokens[1], VoipAuthToken::from_vec(vec![0x11, 0x22]));

        assert_eq!(rd.endpoints.len(), 2);
        let edge = &rd.endpoints[0];
        assert_eq!(edge.relay_name, "gru1c02");
        assert_eq!(edge.c2r_rtt_ms, Some(33));
        assert_eq!(edge.ipv4_te2_bytes, Some([157, 240, 226, 133, 0x0d, 0x96]));
        let addr = &edge.addresses[0];
        assert_eq!(addr.ipv4.as_deref(), Some("157.240.226.133"));
        assert_eq!(addr.port, 3478);
    }

    #[test]
    fn outbound_excludes_fna() {
        let node = sample_relay();
        let rd = parse_relay_data(&as_ref(&node)).unwrap();
        let outbound = get_outbound_relay_endpoints(&rd);
        assert_eq!(outbound.len(), 1);
        assert_eq!(outbound[0].relay_name, "gru1c02");
        assert!(is_outbound_relay_candidate(&rd.endpoints[0]));
        assert!(!is_outbound_relay_candidate(&rd.endpoints[1]));
    }

    #[test]
    fn media_relay_falls_back_when_no_relaylatency_candidate() {
        // Offer where every endpoint is non-FNA but auth_token_id=0 (only gates relaylatency):
        // get_outbound_relay_endpoints is empty, yet media must still connect to one.
        let node = NodeBuilder::new("relay")
            .children([
                NodeBuilder::new("auth_token")
                    .attr("id", "0")
                    .bytes(vec![0x01])
                    .build(),
                NodeBuilder::new("te2")
                    .attr("relay_id", "0")
                    .attr("relay_name", "for2c01")
                    .attr("token_id", "1")
                    .attr("auth_token_id", "0")
                    .bytes(vec![57, 144, 129, 57, 0x0d, 0x96])
                    .build(),
                NodeBuilder::new("te2")
                    .attr("relay_id", "1")
                    .attr("relay_name", "fra5c02")
                    .attr("token_id", "0")
                    .attr("auth_token_id", "0")
                    .bytes(vec![157, 240, 253, 133, 0x0d, 0x96])
                    .build(),
            ])
            .build();
        let rd = parse_relay_data(&as_ref(&node)).unwrap();
        assert!(get_outbound_relay_endpoints(&rd).is_empty());
        let media = get_media_relay_endpoint(&rd).expect("media relay must be selectable");
        assert_eq!(media.relay_name, "for2c01");
        assert!(!media.is_fna);
    }

    #[test]
    fn media_relay_skips_unusable_endpoint_for_a_usable_fallback() {
        let addr = |ip: &str| RelayAddress {
            protocol: 0,
            ipv4: Some(ip.into()),
            ipv6: None,
            port: 3478,
        };
        let ep = |name: &str, token_id: u32, ip: &str| RelayEndpoint {
            relay_name: name.into(),
            token_id,
            auth_token_id: 1, // outbound candidate
            addresses: vec![addr(ip)],
            ..RelayEndpoint::default()
        };
        // Only token index 0 exists; the preferred (first) endpoint references a missing token, so it
        // is unusable -- selection must skip it for the usable fallback rather than dropping the call.
        let rd = RelayData {
            relay_tokens: vec![RelayToken::from_vec(vec![0xAA])],
            endpoints: vec![ep("unusable", 5, "1.2.3.4"), ep("usable", 0, "5.6.7.8")],
            ..RelayData::default()
        };
        let selected = get_media_relay_endpoint(&rd).expect("a usable endpoint must be selectable");
        assert_eq!(selected.relay_name, "usable");
    }

    #[test]
    fn media_relay_treats_padded_empty_token_slot_as_missing() {
        let addr = |ip: &str| RelayAddress {
            protocol: 0,
            ipv4: Some(ip.into()),
            ipv6: None,
            port: 3478,
        };
        let ep = |name: &str, token_id: u32, ip: &str| RelayEndpoint {
            relay_name: name.into(),
            token_id,
            auth_token_id: 1,
            addresses: vec![addr(ip)],
            ..RelayEndpoint::default()
        };
        // Only `token id="1"` was provided; parse_indexed_tokens pads index 0 with an empty Vec. The
        // preferred endpoint references that padded slot, so it must be skipped for the real token at 1.
        let rd = RelayData {
            relay_tokens: vec![RelayToken::default(), RelayToken::from_vec(vec![0xAA])],
            endpoints: vec![ep("padded", 0, "1.2.3.4"), ep("real", 1, "5.6.7.8")],
            ..RelayData::default()
        };
        let selected =
            get_media_relay_endpoint(&rd).expect("the real-token endpoint must be picked");
        assert_eq!(selected.relay_name, "real");
    }

    /// Captured from a live outgoing call: the mix that matters is one endpoint on
    /// [`WEB_CLIENT_RELAY_PORT`] against lower-RTT ones on 3478.
    fn live_outgoing_relay() -> RelayData {
        let ep = |name: &str, id: u32, fna: bool, token_id: u32, auth: u32, ip: &str, port: u16| {
            RelayEndpoint {
                relay_id: id,
                relay_name: name.into(),
                token_id,
                auth_token_id: auth,
                is_fna: fna,
                addresses: vec![
                    RelayAddress {
                        protocol: 0,
                        ipv4: Some(ip.into()),
                        ipv6: None,
                        port,
                    },
                    RelayAddress {
                        protocol: 0,
                        ipv4: None,
                        ipv6: Some("2804:3504:ffff:1:face:b00c:3333:4df0".into()),
                        port,
                    },
                ],
                ..RelayEndpoint::default()
            }
        };
        RelayData {
            relay_tokens: vec![
                RelayToken::from_vec(vec![0xA0]),
                RelayToken::from_vec(vec![0xA1]),
                RelayToken::from_vec(vec![0xA2]),
            ],
            auth_tokens: vec![
                VoipAuthToken::from_vec(vec![0xB0]),
                VoipAuthToken::from_vec(vec![0xB1]),
            ],
            endpoints: vec![
                ep(
                    "fimp3c01",
                    0,
                    true,
                    0,
                    0,
                    "170.78.54.98",
                    WEB_CLIENT_RELAY_PORT,
                ),
                ep("for2c01", 1, false, 1, 1, "57.144.129.57", 3478),
                ep("bsb1c01", 2, false, 2, 1, "57.144.137.57", 3478),
            ],
            ..RelayData::default()
        }
    }

    /// Pins the local endpoint preference documented at [`WEB_CLIENT_RELAY_PORT`].
    /// This test does not establish whether either port carries inbound media.
    #[test]
    fn media_relay_prefers_the_web_client_port_endpoint() {
        let rd = live_outgoing_relay();
        let selected = get_media_relay_endpoint(&rd).expect("an endpoint must be selectable");
        assert_eq!(
            selected.relay_name, "fimp3c01",
            "selection follows the local preference documented at WEB_CLIENT_RELAY_PORT"
        );
        assert_eq!(
            get_primary_ipv4_address(selected),
            Some(("170.78.54.98".to_string(), WEB_CLIENT_RELAY_PORT))
        );
    }

    /// The preference must not override usability: an endpoint on the web client port whose token we
    /// don't hold is undialable, so a usable endpoint elsewhere in the block still wins.
    #[test]
    fn web_client_port_preference_yields_to_usability() {
        let mut rd = live_outgoing_relay();
        // Point the 3480 endpoint at a token index the block never sent.
        rd.endpoints[0].token_id = 9;
        let selected = get_media_relay_endpoint(&rd).expect("a usable endpoint must be selectable");
        assert_eq!(selected.relay_name, "for2c01");
    }

    /// No endpoint on the web client port (some blocks carry none): selection must fall back to the
    /// previous behavior rather than failing the call.
    #[test]
    fn falls_back_when_no_endpoint_uses_the_web_client_port() {
        let mut rd = live_outgoing_relay();
        rd.endpoints.remove(0);
        let selected = get_media_relay_endpoint(&rd).expect("an endpoint must still be selectable");
        assert_eq!(selected.relay_name, "for2c01");
    }

    /// An endpoint is only "on the web client port" if the address we would actually dial (IPv4) uses
    /// it; a block whose IPv6 alone sits on 3480 must not be picked on that basis, since the transport
    /// dials IPv4.
    #[test]
    fn web_client_port_is_judged_by_the_dialed_ipv4_address() {
        let mut rd = live_outgoing_relay();
        rd.endpoints[0].addresses[0].port = 3478; // IPv4 moved off 3480, IPv6 left on it
        let selected = get_media_relay_endpoint(&rd).expect("an endpoint must be selectable");
        assert_eq!(selected.relay_name, "for2c01");
    }

    #[test]
    fn ipv4_bytes_and_ufrag_and_pwd() {
        let node = sample_relay();
        let rd = parse_relay_data(&as_ref(&node)).unwrap();
        assert_eq!(
            get_ipv4_address_bytes(&rd.endpoints[0]),
            Some([157, 240, 226, 133, 0x0d, 0x96])
        );
        assert_eq!(
            get_primary_ipv4_address(&rd.endpoints[0]),
            Some(("157.240.226.133".to_string(), 3478))
        );
        assert_eq!(
            token_to_ice_ufrag(&[0xaa, 0xbb, 0xcc]),
            BASE64_STANDARD.encode([0xaa, 0xbb, 0xcc])
        );
        let key16: Vec<u8> = (0x10u8..0x20).collect();
        assert_eq!(get_relay_key_for_sdp(&rd), BASE64_STANDARD.encode(&key16));
    }

    #[test]
    fn te2_ipv6_and_raw_e2e() {
        let mut v6 = vec![0u8; 18];
        v6[0] = 0x20;
        v6[1] = 0x01;
        v6[16] = 0x0d;
        v6[17] = 0x96;
        let addr = parse_te2_address(&v6, 0).unwrap();
        assert_eq!(addr.ipv6.as_deref(), Some("2001:0:0:0:0:0:0:0"));
        assert_eq!(addr.port, 3478);
        assert!(parse_te2_address(&[1, 2, 3], 0).is_none());

        let raw: Vec<u8> = (0u8..40).collect();
        let b64 = BASE64_STANDARD.encode(&raw);
        assert_eq!(
            decode_raw_e2e_content(b64.as_bytes()).as_deref(),
            Some(raw.as_slice())
        );
        assert!(decode_raw_e2e_content(BASE64_STANDARD.encode([0u8; 8]).as_bytes()).is_none());
    }

    #[test]
    fn cross_region_relay_takes_its_xtoken_id() {
        // As the server sends it for a cross-region call: the third relay carries `xtoken_id`
        // and `xrtt_ms`, not `token_id`, and its token is the one the others don't use.
        let te2 = |relay_id: &str, name: &str, token_id: &str, auth: &str, ip: u8| {
            NodeBuilder::new("te2")
                .attr("relay_id", relay_id)
                .attr("relay_name", name)
                .attr("token_id", token_id)
                .attr("auth_token_id", auth)
                .bytes(vec![57, 144, ip, 57, 0x0d, 0x96])
                .build()
        };
        let cross = NodeBuilder::new("te2")
            .attr("relay_id", "2")
            .attr("relay_name", "bom5c01")
            .attr("xtoken_id", "2")
            .attr("xrtt_ms", "52")
            .attr("auth_token_id", "1")
            .bytes(vec![57, 144, 43, 57, 0x0d, 0x96])
            .build();
        let node = NodeBuilder::new("relay")
            .children([
                NodeBuilder::new("token")
                    .attr("id", "0")
                    .bytes(vec![0x00; 4])
                    .build(),
                NodeBuilder::new("token")
                    .attr("id", "1")
                    .bytes(vec![0x01; 4])
                    .build(),
                NodeBuilder::new("token")
                    .attr("id", "2")
                    .bytes(vec![0x02; 4])
                    .build(),
                NodeBuilder::new("auth_token")
                    .attr("id", "1")
                    .bytes(vec![0x11; 4])
                    .build(),
                te2("0", "maa3c02", "1", "0", 209),
                te2("1", "bom2c03", "0", "0", 125),
                cross,
            ])
            .build();
        let rd = parse_relay_data(&as_ref(&node)).unwrap();
        let picked = get_media_relay_endpoint(&rd).unwrap();
        assert_eq!(picked.relay_name, "bom5c01");
        assert_eq!(picked.token_id, 2);
        assert_eq!(
            rd.relay_tokens[picked.token_id as usize],
            RelayToken::from_vec(vec![0x02; 4])
        );
    }

    #[test]
    fn token_id_precedence_over_xtoken_id() {
        // (token_id, xtoken_id) as sent -> the token index the endpoint gets
        let cases: [(Option<&str>, Option<&str>, u32); 6] = [
            (Some("1"), Some("2"), 1),   // a valid ordinary token wins
            (None, Some("2"), 2),        // xtoken-only: the cross-region relay's own
            (Some("abc"), Some("2"), 2), // malformed ordinary: falls back to the xtoken
            (Some("-1"), Some("2"), 2),  // negative ordinary: likewise
            (None, Some("abc"), 0),      // malformed xtoken alone: the old default
            (None, None, 0),             // neither: the old default
        ];
        for (token_id, xtoken_id, expected) in cases {
            let mut te2 = NodeBuilder::new("te2")
                .attr("relay_id", "2")
                .attr("relay_name", "bom5c01")
                .attr("auth_token_id", "1");
            if let Some(id) = token_id {
                te2 = te2.attr("token_id", id);
            }
            if let Some(id) = xtoken_id {
                te2 = te2.attr("xtoken_id", id);
            }
            let node = NodeBuilder::new("relay")
                .children([te2.bytes(vec![57, 144, 43, 57, 0x0d, 0x96]).build()])
                .build();
            let rd = parse_relay_data(&as_ref(&node)).unwrap();
            assert_eq!(
                rd.endpoints[0].token_id, expected,
                "token_id={token_id:?} xtoken_id={xtoken_id:?}"
            );
        }
    }

    fn dual_relay(normal: &str, xpop: &str, tokens: Vec<Node>) -> Node {
        let mut children = tokens;
        children.push(
            NodeBuilder::new("te2")
                .attr("relay_id", "2")
                .attr("relay_name", "synthetic")
                .attr("token_id", normal)
                .attr("xtoken_id", xpop)
                .attr("auth_token_id", "1")
                .bytes(vec![192, 0, 2, 1, 0x0d, 0x96])
                .build(),
        );
        NodeBuilder::new("relay").children(children).build()
    }

    #[test]
    fn both_token_attributes_preserve_two_candidates_and_rtt_defaults() {
        let node = dual_relay("1", "2", vec![]);
        let candidates = parse_relay_candidates(&as_ref(&node)).unwrap();
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].kind, RelayCandidateKind::Normal);
        assert_eq!(candidates[0].endpoint.token_id, 1);
        assert_eq!(candidates[0].xrtt_ms, None);
        assert_eq!(candidates[1].kind, RelayCandidateKind::Xpop);
        assert_eq!(candidates[1].endpoint.token_id, 2);
        assert_eq!(candidates[1].xrtt_ms, Some(100));
        let data = parse_relay_data(&as_ref(&node)).unwrap();
        assert_eq!(data.endpoints.len(), 2);
        assert_eq!(get_outbound_relay_endpoints(&data).len(), 2);
    }

    #[test]
    fn invalid_attributes_do_not_create_phantom_normal_candidates() {
        let cases = [
            ("abc", "2", RelayCandidateKind::Xpop, 2),
            ("-1", "2", RelayCandidateKind::Xpop, 2),
            ("4294967296", "2", RelayCandidateKind::Xpop, 2),
            ("1", "abc", RelayCandidateKind::Normal, 1),
            ("1", "-1", RelayCandidateKind::Normal, 1),
            ("1", "4294967296", RelayCandidateKind::Normal, 1),
            ("abc", "abc", RelayCandidateKind::Normal, 0),
        ];
        for (normal, xpop, kind, token) in cases {
            let node = dual_relay(normal, xpop, vec![]);
            let candidates = parse_relay_candidates(&as_ref(&node)).unwrap();
            assert_eq!(candidates.len(), 1, "normal={normal} xpop={xpop}");
            assert_eq!(candidates[0].kind, kind);
            assert_eq!(candidates[0].endpoint.token_id, token);
        }
    }

    #[test]
    fn normal_and_xpop_with_the_same_token_are_still_distinct() {
        let node = dual_relay("1", "1", vec![]);
        assert_eq!(parse_relay_candidates(&as_ref(&node)).unwrap().len(), 2);
    }

    #[test]
    fn missing_empty_or_out_of_range_normal_token_can_use_xpop() {
        for normal in ["1", "63", "64", "4294967295"] {
            let node = dual_relay(
                normal,
                "2",
                vec![
                    NodeBuilder::new("token")
                        .attr("id", "2")
                        .bytes(vec![0x22; 4])
                        .build(),
                ],
            );
            let data = parse_relay_data(&as_ref(&node)).unwrap();
            let selected = get_media_relay_endpoint(&data).unwrap();
            assert_eq!(selected.token_id, 2, "normal={normal}");
            assert_eq!(
                data.relay_tokens[selected.token_id as usize],
                RelayToken::from_vec(vec![0x22; 4])
            );
            assert_eq!(
                get_primary_ipv4_address(selected),
                Some(("192.0.2.1".into(), 3478))
            );
        }
    }

    #[test]
    fn an_explicitly_empty_token_does_not_mask_the_other_candidate() {
        for normal_empty in [false, true] {
            let node = dual_relay(
                "1",
                "2",
                vec![
                    NodeBuilder::new("token")
                        .attr("id", "1")
                        .bytes(if normal_empty { vec![] } else { vec![0x11] })
                        .build(),
                    NodeBuilder::new("token")
                        .attr("id", "2")
                        .bytes(if normal_empty { vec![0x22] } else { vec![] })
                        .build(),
                ],
            );
            let data = parse_relay_data(&as_ref(&node)).unwrap();
            assert_eq!(
                get_media_relay_endpoint(&data).unwrap().token_id,
                if normal_empty { 2 } else { 1 }
            );
        }
    }

    #[test]
    fn usable_normal_token_retains_selection_preference() {
        let node = dual_relay(
            "1",
            "2",
            vec![
                NodeBuilder::new("token")
                    .attr("id", "1")
                    .bytes(vec![0x11])
                    .build(),
                NodeBuilder::new("token")
                    .attr("id", "2")
                    .bytes(vec![0x22])
                    .build(),
            ],
        );
        let data = parse_relay_data(&as_ref(&node)).unwrap();
        assert_eq!(get_media_relay_endpoint(&data).unwrap().token_id, 1);
    }

    #[test]
    fn candidate_updates_replace_address_and_preserve_other_family() {
        let te2 = |ip: Vec<u8>, name: &'static str| {
            NodeBuilder::new("te2")
                .attr("relay_id", "2")
                .attr("relay_name", name)
                .attr("token_id", "1")
                .attr("xtoken_id", "2")
                .attr("xrtt_ms", "52")
                .attr("max_peer_c2r_rtt", "31")
                .bytes(ip)
                .build()
        };
        let node = NodeBuilder::new("relay")
            .children([
                te2(vec![192, 0, 2, 1, 0x0d, 0x96], "first"),
                te2(vec![0; 18], "ipv6"),
                te2(vec![192, 0, 2, 2, 0x0d, 0x98], "latest"),
            ])
            .build();
        let candidates = parse_relay_candidates(&as_ref(&node)).unwrap();
        assert_eq!(candidates.len(), 2);
        for candidate in &candidates {
            assert_eq!(candidate.endpoint.addresses.len(), 2);
            assert_eq!(candidate.endpoint.relay_name, "latest");
            assert_eq!(
                get_primary_ipv4_address(&candidate.endpoint),
                Some(("192.0.2.2".into(), 3480))
            );
            assert_eq!(
                get_ipv4_address_bytes(&candidate.endpoint),
                Some([192, 0, 2, 2, 0x0d, 0x98])
            );
            assert_eq!(candidate.max_peer_c2r_rtt_ms, Some(31));
        }
        assert_eq!(candidates[1].xrtt_ms, Some(52));
    }

    #[test]
    fn tcp_and_unknown_protocols_are_not_dialed_as_udp() {
        for protocol in ["1", "2", "255", "256", "-1"] {
            let node = NodeBuilder::new("relay")
                .children([
                    NodeBuilder::new("token").bytes(vec![0x22]).build(),
                    NodeBuilder::new("te2")
                        .attr("relay_id", "2")
                        .attr("protocol", protocol)
                        .bytes(vec![192, 0, 2, 1, 0x0d, 0x98])
                        .build(),
                ])
                .build();
            let data = parse_relay_data(&as_ref(&node)).unwrap();
            if protocol == "1" {
                assert_eq!(data.endpoints.len(), 1, "retain TCP metadata");
                assert!(get_primary_ipv4_address(&data.endpoints[0]).is_none());
                assert!(get_ipv4_address_bytes(&data.endpoints[0]).is_none());
            } else {
                assert!(data.endpoints.is_empty());
            }
        }
    }

    #[test]
    fn conflicting_tokens_for_one_candidate_reject_the_block() {
        let node = NodeBuilder::new("relay")
            .children([
                NodeBuilder::new("te2")
                    .attr("relay_id", "2")
                    .attr("token_id", "1")
                    .bytes(vec![192, 0, 2, 1, 0x0d, 0x96])
                    .build(),
                NodeBuilder::new("te2")
                    .attr("relay_id", "2")
                    .attr("token_id", "2")
                    .bytes(vec![192, 0, 2, 2, 0x0d, 0x96])
                    .build(),
            ])
            .build();
        assert!(parse_relay_candidates(&as_ref(&node)).is_none());
        assert!(parse_relay_data(&as_ref(&node)).is_none());
    }

    #[test]
    fn rejects_out_of_bound_token_id() {
        // A malicious relay sending a huge `id` must not force a giant allocation; the token is
        // ignored and a valid in-range token still parses.
        let node = NodeBuilder::new("relay")
            .children([
                NodeBuilder::new("token")
                    .attr("id", "4000000000")
                    .bytes(vec![0xde, 0xad])
                    .build(),
                NodeBuilder::new("token")
                    .attr("id", "0")
                    .bytes(vec![0xaa, 0xbb])
                    .build(),
            ])
            .build();
        let rd = parse_relay_data(&as_ref(&node)).unwrap();
        assert!(rd.relay_tokens.len() <= MAX_RELAY_TOKENS);
        assert_eq!(rd.relay_tokens[0], RelayToken::from_vec(vec![0xaa, 0xbb]));
    }

    #[test]
    fn merge_prefers_patch() {
        let node = sample_relay();
        let base = parse_relay_data(&as_ref(&node)).unwrap();
        let patch = RelayData {
            hbh_key: Some(HbhKey::from_vec(vec![9u8; 30])),
            ..Default::default()
        };
        let merged = merge_relay_data(base.clone(), patch);
        assert_eq!(merged.hbh_key, Some(HbhKey::from_vec(vec![9u8; 30])));
        // Untouched fields fall back to base.
        assert_eq!(merged.relay_key, base.relay_key);
        assert_eq!(merged.endpoints.len(), base.endpoints.len());
    }
}
