use crate::iq::prekeys::{PreKeyFetchReason, PreKeyFetchSpec};
use crate::iq::spec::IqSpec;
use crate::request::InfoQuery;
use subtle::ConstantTimeEq;
use wacore_binary::Jid;
use wacore_binary::NodeRef;

use super::{
    PrimaryLinkError, SignedCompanionIdentity, validate_accounts, validate_companion,
    verify_companion_proof,
};
use crate::types::byte_roles::{DeviceIdentityBytes, IdentityKeyBytes};

/// Account- and reference-bound pending approval. Hosts retain this alongside
/// their request journal; it contains public signed material, never the QR secret.
/// Dropping it cancels local approval rather than marking a device linked.
pub struct PendingCompanion {
    reference: Vec<u8>,
    own_accounts: Vec<Jid>,
    peer_identity: IdentityKeyBytes,
    issued: SignedCompanionIdentity,
}

impl PendingCompanion {
    pub fn new(
        reference: &[u8],
        own_accounts: &[Jid],
        peer_identity: &IdentityKeyBytes,
        issued: SignedCompanionIdentity,
    ) -> Result<Self, PrimaryLinkError> {
        validate_accounts(own_accounts)?;
        if issued.device_identity.is_empty()
            || issued.device_identity.len() > 16384
            || issued.key_index_list.is_empty()
            || issued.key_index_list.len() > 16384
        {
            return Err(PrimaryLinkError::InvalidInput("signed companion identity"));
        }
        if reference.is_empty() || reference.len() > 4096 {
            return Err(PrimaryLinkError::InvalidInput("pairing reference"));
        }
        Ok(Self {
            reference: reference.to_vec(),
            own_accounts: own_accounts.to_vec(),
            peer_identity: *peer_identity,
            issued,
        })
    }

    /// Associate the device address returned by this operation's IQ response.
    /// Correlation of the transport request ID remains the IQ executor's job.
    pub fn acknowledge(self, device_jid: &Jid) -> Result<AcknowledgedCompanion, PrimaryLinkError> {
        validate_companion(device_jid, &self.own_accounts)?;
        Ok(AcknowledgedCompanion {
            pending: self,
            device_jid: device_jid.clone(),
        })
    }
}

/// Server acknowledgement alone cannot produce a proof-verified device.
pub struct AcknowledgedCompanion {
    pending: PendingCompanion,
    device_jid: Jid,
}
impl AcknowledgedCompanion {
    pub fn device_jid(&self) -> &Jid {
        &self.device_jid
    }

    /// Bind the independently received notification to this exchange before
    /// checking signatures. On failure the host may retry a valid notification.
    pub fn verify(
        &self,
        reference: &[u8],
        device_jid: &Jid,
        proof: &[u8],
    ) -> Result<VerifiedCompanion, PrimaryLinkError> {
        if !bool::from(self.pending.reference.as_slice().ct_eq(reference))
            || device_jid != &self.device_jid
        {
            return Err(PrimaryLinkError::Authentication);
        }
        verify_companion_proof(
            &self.pending.issued,
            proof,
            &self.pending.peer_identity,
            &self.pending.own_accounts,
            device_jid,
        )?;
        Ok(VerifiedCompanion {
            device_jid: device_jid.clone(),
            peer_identity: self.pending.peer_identity,
            proof: DeviceIdentityBytes::from_vec(proof.to_vec()),
        })
    }
}

/// Recover the companion's signed proof from the existing prekey response.
/// The response is tied to the accepted invitation and trusted primary key;
/// an IQ acknowledgement cannot substitute for either signature.
pub struct CompanionProofSpec {
    acknowledged: AcknowledgedCompanion,
    reference: Vec<u8>,
    request: PreKeyFetchSpec,
}

impl CompanionProofSpec {
    pub fn new(
        acknowledged: AcknowledgedCompanion,
        reference: &[u8],
        primary_identity: &IdentityKeyBytes,
    ) -> Result<Self, PrimaryLinkError> {
        if !bool::from(acknowledged.pending.reference.as_slice().ct_eq(reference)) {
            return Err(PrimaryLinkError::Authentication);
        }
        let envelope = waproto::codec::adv_signed_device_identity_hmac_decode(
            acknowledged.pending.issued.device_identity.as_slice(),
        )?;
        let signed = waproto::codec::adv_signed_device_identity_decode(
            envelope
                .details
                .as_deref()
                .ok_or(PrimaryLinkError::Authentication)?,
        )?;
        if signed
            .account_signature_key
            .as_deref()
            .is_none_or(|key| !bool::from(key.ct_eq(primary_identity.as_bytes() as &[u8])))
        {
            return Err(PrimaryLinkError::Authentication);
        }
        let mut accounts = std::collections::HashMap::new();
        for account in &acknowledged.pending.own_accounts {
            let mut alias = account.clone();
            alias.device = acknowledged.device_jid.device;
            accounts.insert(alias, *primary_identity);
        }
        let request = PreKeyFetchSpec::with_reason(
            vec![acknowledged.device_jid.clone()],
            PreKeyFetchReason::Identity,
        )
        .with_account_identities(accounts);
        Ok(Self {
            acknowledged,
            reference: reference.to_vec(),
            request,
        })
    }

    fn is_target(&self, jid: &Jid) -> bool {
        jid.device == self.acknowledged.device_jid.device
            && validate_companion(jid, &self.acknowledged.pending.own_accounts).is_ok()
    }
}

impl IqSpec for CompanionProofSpec {
    type Response = VerifiedCompanion;
    type Error = PrimaryLinkError;

    fn build_iq(&self) -> InfoQuery<'static> {
        self.request.build_iq()
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        super::iq::result(response)?;
        let list = response
            .get_optional_child("list")
            .ok_or(PrimaryLinkError::InvalidResponse(
                "missing companion key list",
            ))?;
        let mut selected = None;
        for user in list.get_children_by_tag("user") {
            if user
                .attrs()
                .optional_jid("jid")
                .as_ref()
                .is_some_and(|jid| self.is_target(jid))
            {
                if selected.is_some() {
                    return Err(PrimaryLinkError::InvalidResponse(
                        "ambiguous companion key result",
                    ));
                }
                selected = Some(user);
            }
        }
        let selected = selected.ok_or(PrimaryLinkError::CompanionKeyUnavailable { code: None })?;
        if selected.get_optional_child("error").is_none()
            && crate::prekeys::companion_identity_bytes(selected)
                .is_some_and(|proof| proof.len() > 16384)
        {
            return Err(PrimaryLinkError::InvalidResponse(
                "companion proof exceeds size budget",
            ));
        }
        let outcome = self
            .request
            .parse_response(response)
            .map_err(|_| PrimaryLinkError::InvalidResponse("malformed companion key list"))?;
        if let Some(rejected) = outcome
            .rejected
            .iter()
            .find(|entry| self.is_target(&entry.jid))
        {
            return Err(PrimaryLinkError::CompanionKeyUnavailable {
                code: Some(rejected.code),
            });
        }
        let bundle = outcome
            .bundles
            .iter()
            .find(|(jid, _)| self.is_target(jid))
            .map(|(_, bundle)| bundle)
            .ok_or(PrimaryLinkError::CompanionKeyUnavailable { code: None })?;
        let identity = bundle
            .identity_key()
            .map_err(|_| PrimaryLinkError::Authentication)?;
        if !bool::from(
            identity
                .public_key()
                .public_key_bytes()
                .ct_eq(self.acknowledged.pending.peer_identity.as_bytes()),
        ) {
            return Err(PrimaryLinkError::Authentication);
        }
        let proof = crate::prekeys::companion_identity_bytes(selected)
            .filter(|bytes| bytes.len() <= 16384)
            .ok_or(PrimaryLinkError::CompanionKeyUnavailable { code: None })?;
        self.acknowledged
            .verify(&self.reference, &self.acknowledged.device_jid, proof)
    }
}

/// Authenticated material awaiting the host's durable DeviceCommand publication.
/// This type deliberately makes no claim about storage or bootstrap completion.
pub struct VerifiedCompanion {
    device_jid: Jid,
    peer_identity: IdentityKeyBytes,
    proof: DeviceIdentityBytes,
}
impl VerifiedCompanion {
    pub fn device_jid(&self) -> &Jid {
        &self.device_jid
    }
    pub fn peer_identity(&self) -> &IdentityKeyBytes {
        &self.peer_identity
    }
    pub fn signed_identity(&self) -> &DeviceIdentityBytes {
        &self.proof
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::libsignal::protocol::KeyPair;
    use crate::mobile::primary::{
        AdvDefaultEncoding, IdentityParameters, build_signed_companion_identity,
    };
    use crate::pair::{DeviceState, PairUtils};
    use rand::SeedableRng;
    use wacore_binary::{Node, builder::NodeBuilder};

    struct Fixture {
        primary: KeyPair,
        peer: DeviceState,
        signed: SignedCompanionIdentity,
        proof: Vec<u8>,
        skey: KeyPair,
        skey_signature: Vec<u8>,
        accounts: Vec<Jid>,
        device: Jid,
    }
    impl Fixture {
        fn new() -> Self {
            let mut rng = rand::rngs::StdRng::seed_from_u64(2171);
            let primary = KeyPair::generate(&mut rng);
            let peer = DeviceState {
                identity_key: KeyPair::generate(&mut rng),
                noise_key: KeyPair::generate(&mut rng),
                adv_secret_key: crate::types::byte_roles::AdvSecretKey::from_bytes([7; 32]),
            };
            let signed = build_signed_companion_identity(
                &primary,
                &IdentityKeyBytes::from_bytes(*peer.identity_key.public_key.public_key_bytes()),
                &peer.adv_secret_key,
                &IdentityParameters {
                    raw_id: 3,
                    timestamp_seconds: 100,
                    key_index: 1,
                    valid_indexes: &[0, 1],
                    default_encoding: AdvDefaultEncoding::Omit,
                },
                &mut rng,
            )
            .unwrap();
            let (proof, _) =
                PairUtils::do_pair_crypto(&peer, signed.device_identity.as_slice()).unwrap();
            let skey = KeyPair::generate(&mut rng);
            let skey_signature = peer
                .identity_key
                .private_key
                .calculate_signature(&skey.public_key.serialize(), &mut rng)
                .unwrap()
                .to_vec();
            Self {
                primary,
                peer,
                signed,
                proof,
                skey,
                skey_signature,
                accounts: vec![
                    "99910000000@s.whatsapp.net".parse().unwrap(),
                    "99900000000@lid".parse().unwrap(),
                ],
                device: "99910000000:7@s.whatsapp.net".parse().unwrap(),
            }
        }
        fn acknowledged(&self) -> AcknowledgedCompanion {
            PendingCompanion::new(
                b"synthetic-reference",
                &self.accounts,
                &IdentityKeyBytes::from_bytes(
                    *self.peer.identity_key.public_key.public_key_bytes(),
                ),
                self.signed.clone(),
            )
            .unwrap()
            .acknowledge(&self.device)
            .unwrap()
        }
        fn spec(&self) -> CompanionProofSpec {
            CompanionProofSpec::new(
                self.acknowledged(),
                b"synthetic-reference",
                &IdentityKeyBytes::from_bytes(*self.primary.public_key.public_key_bytes()),
            )
            .unwrap()
        }
        fn user(&self, jid: &str, proof: Vec<u8>) -> Node {
            NodeBuilder::new("user")
                .attr("jid", jid)
                .children([
                    NodeBuilder::new("registration").bytes([0, 0, 0, 1]).build(),
                    NodeBuilder::new("type").bytes([5]).build(),
                    NodeBuilder::new("identity")
                        .bytes(
                            self.peer
                                .identity_key
                                .public_key
                                .public_key_bytes()
                                .as_slice(),
                        )
                        .build(),
                    NodeBuilder::new("skey")
                        .children([
                            NodeBuilder::new("id").bytes([0, 0, 1]).build(),
                            NodeBuilder::new("value")
                                .bytes(self.skey.public_key.public_key_bytes().as_slice())
                                .build(),
                            NodeBuilder::new("signature")
                                .bytes(self.skey_signature.clone())
                                .build(),
                        ])
                        .build(),
                    NodeBuilder::new("device-identity").bytes(proof).build(),
                ])
                .build()
        }
        fn response(&self, users: Vec<Node>) -> Node {
            NodeBuilder::new("iq")
                .attr("type", "result")
                .children([NodeBuilder::new("list").children(users).build()])
                .build()
        }
    }

    #[test]
    fn fetched_proof_is_bound_to_the_invitation_primary_and_known_account_aliases() {
        let fixture = Fixture::new();
        for jid in ["99910000000:7@s.whatsapp.net", "99900000000:7@lid"] {
            let response = fixture.response(vec![fixture.user(jid, fixture.proof.clone())]);
            let verified = fixture
                .spec()
                .parse_response(&response.as_node_ref())
                .unwrap();
            assert_eq!(verified.device_jid(), &fixture.device);
            assert_eq!(
                verified.peer_identity().as_bytes(),
                fixture.peer.identity_key.public_key.public_key_bytes()
            );
        }
        assert!(matches!(
            CompanionProofSpec::new(
                fixture.acknowledged(),
                b"different-reference",
                &IdentityKeyBytes::from_bytes(*fixture.primary.public_key.public_key_bytes())
            ),
            Err(PrimaryLinkError::Authentication)
        ));
        assert!(matches!(
            CompanionProofSpec::new(
                fixture.acknowledged(),
                b"synthetic-reference",
                &IdentityKeyBytes::from_bytes([9; 32]),
            ),
            Err(PrimaryLinkError::Authentication)
        ));
        let mut trimmed =
            waproto::codec::adv_signed_device_identity_decode(&fixture.proof).unwrap();
        trimmed.account_signature_key = None;
        let response = fixture.response(vec![fixture.user(
            "99910000000:7@s.whatsapp.net",
            waproto::codec::adv_signed_device_identity_to_vec(&trimmed),
        )]);
        fixture
            .spec()
            .parse_response(&response.as_node_ref())
            .unwrap();
    }

    #[test]
    fn oversized_companion_proof_is_rejected_before_general_prekey_validation() {
        let fixture = Fixture::new();
        let response = fixture.response(vec![
            fixture.user("99910000000:7@s.whatsapp.net", vec![0; 16385]),
        ]);
        assert!(matches!(
            fixture.spec().parse_response(&response.as_node_ref()),
            Err(PrimaryLinkError::InvalidResponse(
                "companion proof exceeds size budget"
            ))
        ));
    }

    #[test]
    fn duplicate_foreign_rejected_or_tampered_key_results_cannot_confirm_a_device() {
        let fixture = Fixture::new();
        let duplicate = fixture.response(vec![
            fixture.user("99910000000:7@s.whatsapp.net", fixture.proof.clone()),
            fixture.user("99900000000:7@lid", fixture.proof.clone()),
        ]);
        assert!(
            fixture
                .spec()
                .parse_response(&duplicate.as_node_ref())
                .is_err()
        );
        let foreign = fixture.response(vec![
            fixture.user("99920000000:7@s.whatsapp.net", fixture.proof.clone()),
        ]);
        assert!(
            fixture
                .spec()
                .parse_response(&foreign.as_node_ref())
                .is_err()
        );
        let rejected = fixture.response(vec![
            NodeBuilder::new("user")
                .attr("jid", "99910000000:7@s.whatsapp.net")
                .children([NodeBuilder::new("error").attr("code", "406").build()])
                .build(),
        ]);
        assert!(matches!(
            fixture.spec().parse_response(&rejected.as_node_ref()),
            Err(PrimaryLinkError::CompanionKeyUnavailable { code: Some(406) })
        ));
        let mut proof = fixture.proof.clone();
        *proof.last_mut().unwrap() ^= 1;
        let response = fixture.response(vec![fixture.user("99910000000:7@s.whatsapp.net", proof)]);
        assert!(
            fixture
                .spec()
                .parse_response(&response.as_node_ref())
                .is_err()
        );
    }
}
