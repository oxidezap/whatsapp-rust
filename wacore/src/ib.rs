//! IB stanza types for unified session telemetry.
//!
//! Wire format: `<ib><unified_session id="..."/></ib>`

use crate::protocol::{ProtocolNodeError, ProtocolNodeErrorFactory};

/// Unified session telemetry node.
///
/// Session ID formula: `(now_ms + server_offset_ms + 3_DAYS_MS) % 7_DAYS_MS`
#[derive(Debug, Clone, PartialEq, Eq, crate::ProtocolNode)]
#[protocol(tag = "unified_session")]
pub struct UnifiedSession {
    #[attr(name = "id")]
    pub id: String,
}

impl UnifiedSession {
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into() }
    }

    /// Calculate session ID from server time offset.
    pub fn calculate_id(server_time_offset_ms: i64) -> String {
        Self::calculate_id_at(server_time_offset_ms, crate::time::now_millis())
    }

    pub fn calculate_id_at(server_time_offset_ms: i64, now: i64) -> String {
        const DAY_MS: i64 = 24 * 60 * 60 * 1000;
        const WEEK_MS: i64 = 7 * DAY_MS;
        const OFFSET_MS: i64 = 3 * DAY_MS;
        match now
            .checked_add(server_time_offset_ms)
            .and_then(|time| time.checked_add(OFFSET_MS))
        {
            Some(time) => (time % WEEK_MS).to_string(),
            None => ((i128::from(now) + i128::from(server_time_offset_ms) + i128::from(OFFSET_MS))
                % i128::from(WEEK_MS))
            .to_string(),
        }
    }

    pub fn from_offset(server_time_offset_ms: i64) -> Self {
        Self::new(Self::calculate_id(server_time_offset_ms))
    }
}

/// IB stanza content types.
#[derive(Debug, Clone, crate::ProtocolNode)]
#[protocol(tag = "ib", error = "IbParseError")]
pub enum IbContent {
    #[child(name = "unified_session")]
    UnifiedSession(UnifiedSession),
}

/// IB (Information Broadcast) stanza container.
#[derive(Debug, Clone, crate::ProtocolNode)]
#[protocol(transparent, error = "IbParseError")]
pub struct IbStanza {
    pub content: IbContent,
}

impl IbStanza {
    pub fn unified_session(session: UnifiedSession) -> Self {
        Self {
            content: IbContent::UnifiedSession(session),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum IbParseError {
    #[error("{0}")]
    Node(#[from] ProtocolNodeError),
    #[error("unknown or missing <ib> content")]
    MissingContent,
}

impl ProtocolNodeErrorFactory for IbParseError {
    fn from_node_error(_tag: &'static str, error: ProtocolNodeError) -> Self {
        match error {
            ProtocolNodeError::MissingChild { tag: "ib" } => Self::MissingContent,
            other => Self::Node(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ProtocolNode;
    use wacore_binary::builder::NodeBuilder;

    #[test]
    fn ib_parser_reports_missing_or_invalid_content() {
        let empty = NodeBuilder::new("ib").build();
        assert!(matches!(
            IbStanza::try_from_node(&empty),
            Err(IbParseError::MissingContent)
        ));
        let invalid = NodeBuilder::new("ib")
            .children([NodeBuilder::new("unified_session").build()])
            .build();
        assert!(matches!(
            IbStanza::try_from_node(&invalid),
            Err(IbParseError::Node(ProtocolNodeError::Binary(_)))
        ));
    }

    #[test]
    fn test_unified_session_into_node() {
        let session = UnifiedSession::new("123456789");
        let node = session.into_node();

        assert_eq!(node.tag, "unified_session");
        assert!(node.attrs.get("id").is_some_and(|v| v == "123456789"));
    }

    #[test]
    fn test_unified_session_try_from_node() {
        let node = NodeBuilder::new("unified_session")
            .attr("id", "123456789")
            .build();

        let session = UnifiedSession::try_from_node(&node).unwrap();
        assert_eq!(session.id, "123456789");
    }

    #[test]
    fn test_ib_stanza_into_node() {
        let stanza = IbStanza::unified_session(UnifiedSession::new("123456789"));
        let node = stanza.into_node();

        assert_eq!(node.tag, "ib");
        let children = node.children().unwrap();
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].tag, "unified_session");
        assert!(
            children[0]
                .attrs
                .get("id")
                .is_some_and(|v| v == "123456789")
        );
    }

    #[test]
    fn test_unified_session_calculate_id() {
        const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;

        let id = UnifiedSession::calculate_id(0);
        let id_num: i64 = id.parse().unwrap();
        assert!(id_num >= 0);
        assert!(id_num < WEEK_MS);

        let id_positive = UnifiedSession::calculate_id(5000);
        let id_positive_num: i64 = id_positive.parse().unwrap();
        assert!(id_positive_num >= 0);
        assert!(id_positive_num < WEEK_MS);

        let id_negative = UnifiedSession::calculate_id(-5000);
        let id_negative_num: i64 = id_negative.parse().unwrap();
        assert!(id_negative_num >= 0);
        assert!(id_negative_num < WEEK_MS);
    }

    #[test]
    fn test_unified_session_from_offset() {
        let session = UnifiedSession::from_offset(1000);
        assert!(!session.id.is_empty());
    }
}
