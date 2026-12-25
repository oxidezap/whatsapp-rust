//! Spam reporting feature.
//!
//! Types and IQ specification are defined in `wacore::iq::spam_report`.

use crate::client::Client;
use crate::request::IqError;
use wacore::iq::spam_report::SpamReportSpec;

// Re-export types from wacore
pub use wacore::types::{SpamFlow, SpamReportRequest, SpamReportResult, build_spam_list_node};

impl Client {
    /// Send a spam report to WhatsApp.
    ///
    /// This sends a `spam_list` IQ stanza to report one or more messages as spam.
    ///
    /// # Arguments
    /// * `request` - The spam report request containing message details
    ///
    /// # Returns
    /// * `Ok(SpamReportResult)` - If the report was successfully submitted
    /// * `Err` - If there was an error sending or processing the report
    ///
    /// # Example
    /// ```rust,ignore
    /// let result = client.send_spam_report(SpamReportRequest {
    ///     message_id: "MSG_ID".to_string(),
    ///     message_timestamp: 1234567890,
    ///     from_jid: Some(sender_jid),
    ///     spam_flow: SpamFlow::MessageMenu,
    ///     ..Default::default()
    /// }).await?;
    /// ```
    pub async fn send_spam_report(
        &self,
        request: SpamReportRequest,
    ) -> Result<SpamReportResult, IqError> {
        use wacore::iq::abprops::web;

        let mut spec = SpamReportSpec::new(request);

        // Attach the reported contact's tctoken so the report is accepted for a
        // privacy-restricted account, matching WA Web's OutSpamTCTokenMixin.
        if self
            .ab_props()
            .is_enabled(web::ENABLE_SPAM_REPORT_IQ_WITH_PRIVACY_TOKEN)
            .await
            && let Some(reported) = spec.request.from_jid.clone()
            && let Some(token) = self.lookup_tc_token_for_jid(&reported).await
        {
            spec = spec.with_tc_token(token);
        }

        self.execute(spec).await
    }
}
