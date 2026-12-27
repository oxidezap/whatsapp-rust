//! Bot directory and Muse (Hatch) bot identity feature.
//!
//! Not to be confused with [`crate::bot`], which is the framework for building
//! a client that answers messages. Protocol-level types live in
//! `wacore::iq::bot`.

use crate::client::Client;
use crate::request::IqError;
use log::debug;
use wacore::iq::abprops::web::AI_HATCH_INTEGRATION_BOT_PROFILE;
use wacore::iq::bot::GetBotListSpec;
pub use wacore::iq::bot::{
    BotDefault, BotList, BotListEntry, BotListSection, BotListVersion, BotSectionDisplayType,
    BotSectionType, BotTheme, BotThemeMode, HatchBotProfile, HatchIdentityUpdate,
    HatchMetadataError, HatchSecureMedia, HatchSecureMediaType, MUSE_BOT_USER, is_muse_bot_jid,
    muse_bot_jid, parse_hatch_identity_update,
};

/// Feature handle for bot directory and static bot identity operations.
pub struct Bots<'a> {
    client: &'a Client,
}

impl<'a> Bots<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    /// Fetch the bot directory.
    ///
    /// WhatsApp Web issues this once per session at startup and refreshes it on
    /// a `bonsai_update_interval` (24h) timer, then hydrates the returned
    /// persona ids via `WAWebFetchBotProfilesGQLQuery` over its canonical
    /// HTTP `/graphql/` endpoint (`WAWebRelayClient`, `environmentType: "whatsapp_web"`).
    /// There is no server push for the directory, so a caller that wants fresh
    /// data calls this again.
    ///
    /// Every section is returned. Presentation metadata (`type`, `display_type`,
    /// themes) is preserved rather than collapsed, because a bot can be carried
    /// by a `category` or `featured` section and by no other.
    pub async fn list(&self) -> Result<BotList, IqError> {
        debug!(target: "Bots", "Requesting bot directory");
        let list = self.client.execute(GetBotListSpec).await?;
        debug!(
            target: "Bots",
            "Bot directory returned {} sections",
            list.sections.len()
        );
        Ok(list)
    }

    /// Read the cached initial profile for the static Muse (Hatch) AI bot
    /// (`1807055946647697@bot`) from the `ai_hatch_integration_bot_profile`
    /// A/B prop (code 26190).
    ///
    /// Returns `None` before the A/B props catalog has been fetched, when the
    /// server omitted the prop for this account, or when its JSON payload
    /// contains neither a non-blank `name` nor a non-blank `profile_thumb`.
    ///
    /// Live name and encrypted avatar updates (`secure_image` and
    /// `secure_video_variants`) arrive separately in `ProtocolMessage`
    /// payloads of type `AI_METADATA_OPERATION` (`hatch_metadata_sync`) and
    /// can be decoded with [`parse_hatch_identity_update`].
    pub async fn hatch_profile(&self) -> Option<HatchBotProfile> {
        let raw = self
            .client
            .ab_prop_str(AI_HATCH_INTEGRATION_BOT_PROFILE)
            .await?;
        HatchBotProfile::parse_ab_prop(&raw)
    }
}

impl Client {
    #[inline]
    pub fn bots(&self) -> Bots<'_> {
        Bots::new(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::create_iq_test_client;

    #[tokio::test]
    async fn hatch_profile_reads_the_cached_ab_prop() {
        let (client, _transport) = create_iq_test_client().await;
        assert_eq!(client.bots().hatch_profile().await, None);

        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(
                    AI_HATCH_INTEGRATION_BOT_PROFILE.code,
                    r#"{"name":"Muse","profile_thumb":"https://static.whatsapp.net/avatar.png"}"#
                        .into(),
                )]
                .into_iter(),
            )
            .await;

        let profile = client
            .bots()
            .hatch_profile()
            .await
            .expect("cached Hatch profile");
        assert_eq!(profile.name.as_deref(), Some("Muse"));
        assert_eq!(
            profile.profile_thumb.as_deref(),
            Some("https://static.whatsapp.net/avatar.png")
        );

        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(AI_HATCH_INTEGRATION_BOT_PROFILE.code, "not-json".into())].into_iter(),
            )
            .await;
        assert_eq!(client.bots().hatch_profile().await, None);
    }
}
