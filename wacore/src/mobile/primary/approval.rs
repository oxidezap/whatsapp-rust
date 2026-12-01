use serde::{Deserialize, Serialize};
use wacore_binary::{Node, NodeRef, builder::NodeBuilder};

use super::{PairDeviceAcknowledgement, PrimaryLinkError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, crate::WireEnum)]
#[non_exhaustive]
pub enum CompanionPairingMethod {
    #[wire = "qr-code"]
    QrCode,
    #[wire = "shortcake-with-passkeys"]
    ShortcakeWithPasskeys,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, crate::WireEnum)]
#[non_exhaustive]
pub enum PairingChallengeKind {
    #[wire = "passkey-create"]
    PasskeyCreate,
    #[wire = "friction"]
    Friction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, crate::WireEnum)]
enum ContinuationTag {
    #[wire = "retry-ts"]
    Timestamp,
    #[wire = "retry-with-method"]
    Method,
    #[wire = "retry-after-challenges"]
    Challenges,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "LocationWire")]
pub struct PairingLocation {
    latitude: f64,
    longitude: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocationWire {
    latitude: f64,
    longitude: f64,
}

impl TryFrom<LocationWire> for PairingLocation {
    type Error = PrimaryLinkError;
    fn try_from(value: LocationWire) -> Result<Self, Self::Error> {
        Self::new(value.latitude, value.longitude)
    }
}

impl PairingLocation {
    pub fn new(latitude: f64, longitude: f64) -> Result<Self, PrimaryLinkError> {
        if !latitude.is_finite()
            || !longitude.is_finite()
            || !(-90.0..=90.0).contains(&latitude)
            || !(-180.0..=180.0).contains(&longitude)
        {
            return Err(PrimaryLinkError::InvalidInput("pairing location"));
        }
        Ok(Self {
            latitude,
            longitude,
        })
    }
    pub fn latitude(self) -> f64 {
        self.latitude
    }
    pub fn longitude(self) -> f64 {
        self.longitude
    }
}

impl std::fmt::Debug for PairingLocation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PairingLocation")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum PairingChallenge {
    PasskeyCreate { already_created: bool },
    Friction { location: Option<PairingLocation> },
}

impl PairingChallenge {
    pub fn kind(&self) -> PairingChallengeKind {
        match self {
            Self::PasskeyCreate { .. } => PairingChallengeKind::PasskeyCreate,
            Self::Friction { .. } => PairingChallengeKind::Friction,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum PairingChallengeCompletion {
    PasskeyCreate { created: bool },
    Friction,
}

impl PairingChallengeCompletion {
    pub fn kind(&self) -> PairingChallengeKind {
        match self {
            Self::PasskeyCreate { .. } => PairingChallengeKind::PasskeyCreate,
            Self::Friction => PairingChallengeKind::Friction,
        }
    }
    fn node(&self) -> Node {
        match self {
            Self::PasskeyCreate { created } => {
                NodeBuilder::new(PairingChallengeKind::PasskeyCreate.as_str())
                    .attr("created", if *created { "1" } else { "0" })
                    .build()
            }
            Self::Friction => NodeBuilder::new(PairingChallengeKind::Friction.as_str())
                .attr("variant", "1")
                .build(),
        }
    }
}

/// Only capabilities backed by the host's real passkey or confirmation UI may
/// be advertised. No challenge is supported by default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PairingChallengeSupport(u8);

impl PairingChallengeSupport {
    pub const fn with(self, kind: PairingChallengeKind) -> Self {
        Self(self.0 | bit(kind))
    }
    pub const fn contains(self, kind: PairingChallengeKind) -> bool {
        self.0 & bit(kind) != 0
    }
}

const fn bit(kind: PairingChallengeKind) -> u8 {
    match kind {
        PairingChallengeKind::PasskeyCreate => 1,
        PairingChallengeKind::Friction => 2,
    }
}

pub struct PairingChallengeResponse {
    support: PairingChallengeSupport,
    completed: Vec<PairingChallengeCompletion>,
}

impl PairingChallengeResponse {
    pub fn new(
        support: PairingChallengeSupport,
        completed: Vec<PairingChallengeCompletion>,
    ) -> Result<Self, PrimaryLinkError> {
        if completed.len() > 2 {
            return Err(PrimaryLinkError::InvalidInput("challenge completions"));
        }
        let mut seen = 0;
        for completion in &completed {
            let kind = completion.kind();
            if !support.contains(kind) || seen & bit(kind) != 0 {
                return Err(PrimaryLinkError::InvalidInput(
                    "unsupported or duplicate completion",
                ));
            }
            seen |= bit(kind);
        }
        Ok(Self { support, completed })
    }

    pub(super) fn node(&self) -> Option<Node> {
        let mut supported = Vec::new();
        for kind in [
            PairingChallengeKind::PasskeyCreate,
            PairingChallengeKind::Friction,
        ] {
            if self.support.contains(kind) {
                let mut node = NodeBuilder::new(kind.as_str());
                if kind == PairingChallengeKind::Friction {
                    node = node.attr("variant", "1");
                }
                supported.push(node.build());
            }
        }
        if supported.is_empty() {
            return None;
        }
        let mut children = vec![NodeBuilder::new("supported").children(supported).build()];
        if !self.completed.is_empty() {
            children.push(
                NodeBuilder::new("completed")
                    .children(
                        self.completed
                            .iter()
                            .map(PairingChallengeCompletion::node)
                            .collect::<Vec<_>>(),
                    )
                    .build(),
            );
        }
        Some(NodeBuilder::new("challenges").children(children).build())
    }
}

/// A service reply that has not assigned a companion address. These states
/// never authorize proof publication or bootstrap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum PairDeviceContinuation {
    CorrectTimestamp {
        timestamp_seconds: u64,
    },
    ChangeMethod {
        methods: Vec<CompanionPairingMethod>,
    },
    CompleteChallenges {
        challenges: Vec<PairingChallenge>,
    },
}

impl PairDeviceContinuation {
    pub fn validate(&self) -> Result<(), PrimaryLinkError> {
        let invalid = PrimaryLinkError::InvalidInput("pair-device continuation");
        match self {
            Self::CorrectTimestamp { timestamp_seconds } => {
                if *timestamp_seconds == 0 || *timestamp_seconds > i64::MAX as u64 {
                    return Err(invalid);
                }
            }
            Self::ChangeMethod { methods } => {
                if methods.is_empty()
                    || methods.len() > 2
                    || methods.len() == 2 && methods[0] == methods[1]
                {
                    return Err(invalid);
                }
            }
            Self::CompleteChallenges { challenges } => {
                if challenges.is_empty()
                    || challenges.len() > 2
                    || challenges.len() == 2 && challenges[0].kind() == challenges[1].kind()
                {
                    return Err(invalid);
                }
            }
        }
        Ok(())
    }

    pub(super) fn parse(response: &NodeRef<'_>) -> Result<Option<Self>, PrimaryLinkError> {
        let mut continuation = None;
        let mut has_device = false;
        for child in response.children().unwrap_or_default() {
            has_device |= child.tag == "device" || child.get_optional_child("device").is_some();
            if let Ok(tag) = ContinuationTag::try_from(child.tag.as_ref()) {
                if continuation.is_some() {
                    return Err(PrimaryLinkError::InvalidResponse(
                        "ambiguous pairing continuation",
                    ));
                }
                continuation = Some(parse_continuation(tag, child)?);
            }
        }
        if has_device && continuation.is_some() {
            return Err(PrimaryLinkError::InvalidResponse(
                "device and continuation in one result",
            ));
        }
        Ok(continuation)
    }
}

#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum PairDeviceOutcome {
    Acknowledged(PairDeviceAcknowledgement),
    Continue(PairDeviceContinuation),
}

/// The APK admits a positive correction no more than a day beyond its selected
/// clock. The correction is for signatures and does not change the host clock.
pub fn validate_pairing_timestamp(
    timestamp_seconds: u64,
    now_seconds: u64,
) -> Result<(), PrimaryLinkError> {
    if timestamp_seconds == 0
        || timestamp_seconds > now_seconds.saturating_add(86400)
        || timestamp_seconds > i64::MAX as u64
    {
        return Err(PrimaryLinkError::InvalidInput(
            "pairing timestamp correction",
        ));
    }
    Ok(())
}

fn parse_continuation(
    tag: ContinuationTag,
    node: &NodeRef<'_>,
) -> Result<PairDeviceContinuation, PrimaryLinkError> {
    let invalid = || PrimaryLinkError::InvalidResponse("invalid pairing continuation");
    let value = match tag {
        ContinuationTag::Timestamp => PairDeviceContinuation::CorrectTimestamp {
            timestamp_seconds: node
                .get_attr("ts")
                .ok_or_else(invalid)?
                .as_str()
                .parse()
                .map_err(|_| invalid())?,
        },
        ContinuationTag::Method => {
            let children = node.children().ok_or_else(invalid)?;
            if children.len() > 8 {
                return Err(invalid());
            }
            let mut methods = Vec::new();
            for child in children {
                if let Ok(method) = CompanionPairingMethod::try_from(child.tag.as_ref())
                    && !methods.contains(&method)
                {
                    methods.push(method);
                }
            }
            PairDeviceContinuation::ChangeMethod { methods }
        }
        ContinuationTag::Challenges => {
            let children = node.children().ok_or_else(invalid)?;
            if children.len() > 8 {
                return Err(invalid());
            }
            let mut challenges = Vec::new();
            for child in children {
                let kind = PairingChallengeKind::try_from(child.tag.as_ref())
                    .map_err(|_| PrimaryLinkError::UnsupportedPairingChallenge)?;
                let challenge = match kind {
                    PairingChallengeKind::PasskeyCreate => {
                        let already_created = match child
                            .get_attr("created")
                            .map(|value| value.as_str())
                            .as_deref()
                        {
                            None | Some("0") => false,
                            Some("1") => true,
                            _ => return Err(invalid()),
                        };
                        PairingChallenge::PasskeyCreate { already_created }
                    }
                    PairingChallengeKind::Friction => {
                        if child
                            .get_attr("variant")
                            .map(|value| value.as_str())
                            .as_deref()
                            != Some("1")
                        {
                            return Err(PrimaryLinkError::UnsupportedPairingChallenge);
                        }
                        let location = child
                            .get_attr("location")
                            .map(|value| {
                                let text = value.as_str();
                                if text.len() > 128 {
                                    return Err(invalid());
                                }
                                let (latitude, longitude) =
                                    text.split_once(',').ok_or_else(invalid)?;
                                PairingLocation::new(
                                    latitude.parse().map_err(|_| invalid())?,
                                    longitude.parse().map_err(|_| invalid())?,
                                )
                                .map_err(|_| invalid())
                            })
                            .transpose()?;
                        PairingChallenge::Friction { location }
                    }
                };
                if challenges
                    .iter()
                    .any(|old: &PairingChallenge| old.kind() == kind)
                {
                    return Err(invalid());
                }
                challenges.push(challenge);
            }
            PairDeviceContinuation::CompleteChallenges { challenges }
        }
    };
    value.validate().map_err(|_| invalid())?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(child: Node) -> Node {
        NodeBuilder::new("iq")
            .attr("type", "result")
            .children([child])
            .build()
    }

    #[test]
    fn continuations_are_distinct_and_cannot_coexist_with_an_acknowledgement() {
        let node = reply(NodeBuilder::new("retry-ts").attr("ts", "100").build());
        assert_eq!(
            PairDeviceContinuation::parse(&node.as_node_ref()).unwrap(),
            Some(PairDeviceContinuation::CorrectTimestamp {
                timestamp_seconds: 100
            })
        );
        for timestamp in [0, 100 + 86401, u64::MAX] {
            assert!(validate_pairing_timestamp(timestamp, 100).is_err());
        }
        assert!(validate_pairing_timestamp(100 + 86400, 100).is_ok());
        let mixed = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([
                NodeBuilder::new("device")
                    .attr("jid", "99910000000:1@s.whatsapp.net")
                    .build(),
                NodeBuilder::new("retry-ts").attr("ts", "100").build(),
            ])
            .build();
        assert!(PairDeviceContinuation::parse(&mixed.as_node_ref()).is_err());
    }

    #[test]
    fn challenge_parsing_rejects_unknown_variants_duplicates_and_invalid_coordinates() {
        let node = reply(
            NodeBuilder::new("retry-after-challenges")
                .children([
                    NodeBuilder::new("passkey-create")
                        .attr("created", "1")
                        .build(),
                    NodeBuilder::new("friction")
                        .attr("variant", "1")
                        .attr("location", "0,0")
                        .build(),
                ])
                .build(),
        );
        let Some(PairDeviceContinuation::CompleteChallenges { challenges }) =
            PairDeviceContinuation::parse(&node.as_node_ref()).unwrap()
        else {
            panic!("challenges")
        };
        assert!(matches!(
            challenges[0],
            PairingChallenge::PasskeyCreate {
                already_created: true
            }
        ));
        for coordinates in ["NaN,0", "0,inf", "91,0", "0,-181", "0,0,0", "", "1"] {
            let node = reply(
                NodeBuilder::new("retry-after-challenges")
                    .children([NodeBuilder::new("friction")
                        .attr("variant", "1")
                        .attr("location", coordinates)
                        .build()])
                    .build(),
            );
            assert!(PairDeviceContinuation::parse(&node.as_node_ref()).is_err());
        }
        let node = reply(
            NodeBuilder::new("retry-after-challenges")
                .children([NodeBuilder::new("friction").attr("variant", "2").build()])
                .build(),
        );
        assert!(matches!(
            PairDeviceContinuation::parse(&node.as_node_ref()),
            Err(PrimaryLinkError::UnsupportedPairingChallenge)
        ));
    }

    #[test]
    fn challenge_advertising_and_completion_are_explicit() {
        assert!(
            PairingChallengeResponse::new(PairingChallengeSupport::default(), vec![])
                .unwrap()
                .node()
                .is_none()
        );
        let support = PairingChallengeSupport::default()
            .with(PairingChallengeKind::PasskeyCreate)
            .with(PairingChallengeKind::Friction);
        let response = PairingChallengeResponse::new(
            support,
            vec![
                PairingChallengeCompletion::PasskeyCreate { created: false },
                PairingChallengeCompletion::Friction,
            ],
        )
        .unwrap();
        let node = response.node().unwrap();
        let node = node.as_node_ref();
        assert_eq!(
            node.get_optional_child_by_tag(&["completed", "passkey-create"])
                .unwrap()
                .get_attr("created")
                .unwrap()
                .as_str(),
            "0"
        );
        assert!(
            PairingChallengeResponse::new(
                PairingChallengeSupport::default(),
                vec![PairingChallengeCompletion::Friction]
            )
            .is_err()
        );
        assert!(
            PairingChallengeResponse::new(
                support,
                vec![
                    PairingChallengeCompletion::Friction,
                    PairingChallengeCompletion::Friction
                ]
            )
            .is_err()
        );
    }
}
