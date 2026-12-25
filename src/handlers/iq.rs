use crate::client::Client;
use crate::logging::StanzaSummary;
use log::{debug, warn};
use std::sync::Arc;

/// Handler for `<iq>` (Info/Query) stanzas.
///
/// Processes various query types including:
/// - Ping/pong exchanges
/// - Pairing requests
/// - Feature queries
/// - Settings updates
#[derive(Default)]
pub(crate) struct IqHandler;

impl IqHandler {
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.recv.iq", level = "debug", skip_all)
    )]
    pub(crate) async fn handle_scoped(
        client: &Arc<Client>,
        node: &Arc<wacore_binary::OwnedNodeRef>,
        shutdown: &wacore::runtime::ShutdownSignal,
    ) {
        let nr = node.get();
        if !client.handle_iq_scoped(nr, shutdown).await {
            if nr.get_attr("type").is_some_and(|s| s.as_str() == "result") {
                debug!(
                    "Received late IQ response (waiter already removed): {}",
                    StanzaSummary::from(nr)
                );
            } else {
                warn!("Received unhandled IQ: {}", StanzaSummary::from(nr));
            }
        }
    }
}
