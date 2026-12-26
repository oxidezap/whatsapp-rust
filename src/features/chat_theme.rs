//! Shared chat themes: set or clear the theme everyone in a DM or group
//! sees (wallpaper + bubble color scheme).
use wacore::types::byte_roles::ProfilePictureBytes;

use thiserror::Error;
use wacore::download::MediaType;
use wacore::types::chat_theme::{ChatTheme, ChatThemeValidationError, ChatWallpaper};
use wacore_binary::{Jid, JidExt as _};

use crate::client::Client;
use crate::send::{SendError, SendResult};
use crate::upload::{ClientUploadError, UploadOptions};

/// Errors from shared-chat-theme operations.
#[derive(Error)]
#[non_exhaustive]
pub enum ChatThemeError {
    /// The request was malformed (non-DM/group chat, invalid theme).
    #[error("invalid chat theme request: {0}")]
    InvalidRequest(String),
    /// Sending the `CHAT_THEME_SETTING` protocol message failed.
    #[error("{0}")]
    Send(#[from] SendError),
    /// Uploading a custom wallpaper image failed.
    #[error("{0}")]
    Upload(#[from] ClientUploadError),
    /// Theme validation failed.
    #[error("{0}")]
    Validation(#[from] ChatThemeValidationError),
}

impl std::fmt::Debug for ChatThemeError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// Shared chat themes for DMs and groups, via [`Client::chat_themes`].
pub struct ChatThemes<'a> {
    client: &'a Client,
}

impl<'a> ChatThemes<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    /// Set the shared theme of a DM or group: it applies to everyone in
    /// the chat, immediately, whoever set it — in a group any member may
    /// change it, not only admins. Other participants' clients render a
    /// system message naming the sender; this library surfaces the same
    /// change inbound as `Event::ChatThemeUpdate`.
    ///
    /// A partial theme (only a color scheme, or only a wallpaper) is sent
    /// exactly as constructed. Whether receivers preserve the omitted
    /// half or reset it is not verified against a live client, so set
    /// both halves for a deterministic result. Color scheme IDs are
    /// opaque catalog strings such as `"Default-Blue@Minimal"` or
    /// `"Royal-Blue@Tonal"`.
    ///
    /// ```no_run
    /// # use whatsapp_rust::{ChatTheme, ChatWallpaper, Client, Jid};
    /// # async fn example(client: &Client, chat: Jid) -> Result<(), Box<dyn std::error::Error>> {
    /// let theme = ChatTheme::color_scheme("Royal-Blue@Tonal").with_wallpaper(
    ///     ChatWallpaper::Stock {
    ///         stock_image_id: "00002".into(),
    ///         dim_level: Some(0.5),
    ///     },
    /// );
    /// client.chat_themes().set(chat, theme).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn set(
        &self,
        chat: impl Into<Jid>,
        theme: ChatTheme,
    ) -> Result<SendResult, ChatThemeError> {
        let chat = validate_chat(chat.into())?;
        let msg =
            wacore::send::build_chat_theme_message(&theme, self.client.runtime.wall_time_millis())?;
        Ok(self.client.send_message(chat, msg).await?)
    }

    /// Ask receivers to drop the chat's shared theme.
    pub async fn clear(&self, chat: impl Into<Jid>) -> Result<SendResult, ChatThemeError> {
        let chat = validate_chat(chat.into())?;
        let msg =
            wacore::send::build_clear_chat_theme_message(self.client.runtime.wall_time_millis());
        Ok(self.client.send_message(chat, msg).await?)
    }

    /// Upload `image` as a custom wallpaper and set it as the chat's
    /// shared theme, optionally with a color scheme. `dim_level` is the
    /// overlay dimming, `0.0..=1.0`.
    ///
    /// The upload uses the `chat-wallpaper-image` media type and the
    /// `WhatsApp Chat Wallpaper Keys` HKDF context. WA Web does not
    /// implement shared themes, so those wire values come from the mobile
    /// behavior as implemented by Baileys forks rather than from a WA Web
    /// capture.
    pub async fn set_custom_image(
        &self,
        chat: impl Into<Jid>,
        image: ProfilePictureBytes,
        color_scheme_id: Option<String>,
        dim_level: Option<f32>,
    ) -> Result<SendResult, ChatThemeError> {
        let chat = validate_chat(chat.into())?;
        if image.is_empty() {
            return Err(ChatThemeError::InvalidRequest(
                "custom wallpaper image must not be empty".into(),
            ));
        }
        // Validate everything knowable before uploading, so a malformed
        // request does not leave an orphaned upload behind.
        ChatTheme::new(
            color_scheme_id.clone(),
            Some(ChatWallpaper::Custom {
                direct_path: "pending-upload".into(),
                media_key: wacore::download::MediaKey::default(),
                file_enc_sha256: wacore::download::FileEncSha256::default(),
                file_sha256: wacore::download::FileSha256::default(),
                dim_level,
            }),
        )
        .validate()?;
        let upload = self
            .client
            .upload(
                image.into_vec(),
                MediaType::ChatWallpaperImage,
                UploadOptions::new(),
            )
            .await?;
        let theme = ChatTheme::new(
            color_scheme_id,
            Some(ChatWallpaper::Custom {
                direct_path: upload.direct_path,
                media_key: upload.media_key,
                file_enc_sha256: upload.file_enc_sha256,
                file_sha256: upload.file_sha256,
                dim_level,
            }),
        );
        self.set(chat, theme).await
    }
}

impl Client {
    /// Shared chat themes (set/clear for DMs and groups).
    pub fn chat_themes(&self) -> ChatThemes<'_> {
        ChatThemes::new(self)
    }
}

/// Shared themes exist only for DMs and groups; sending the setting to a
/// newsletter/status/broadcast chat would produce a message that changes
/// nothing, so fail fast instead (same shape as the disappearing-timer
/// gate in `set_chat_disappearing_timer`).
fn validate_chat(chat: Jid) -> Result<Jid, ChatThemeError> {
    if chat.server.is_pn_family() || chat.server.is_lid_family() || chat.is_group() {
        Ok(chat)
    } else {
        Err(ChatThemeError::InvalidRequest(format!(
            "shared chat themes require a DM or group JID, got {chat}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_theme_validate_chat_accepts_dm_and_group_only() {
        for accepted in [
            "12025550111@s.whatsapp.net",
            "100000000000024@lid",
            "12345@hosted",
            "12345@hosted.lid",
            "120363000000000001@g.us",
        ] {
            let jid: Jid = accepted.parse().unwrap();
            assert!(validate_chat(jid).is_ok(), "{accepted}");
        }
        for rejected in [
            "120363000000000001@newsletter",
            "status@broadcast",
            "12025550111@broadcast",
        ] {
            let jid: Jid = rejected.parse().unwrap();
            assert!(
                matches!(validate_chat(jid), Err(ChatThemeError::InvalidRequest(_))),
                "{rejected}"
            );
        }
    }

    #[tokio::test]
    async fn custom_image_validation_fails_before_upload() {
        let client = crate::test_utils::create_test_client().await;
        let themes = client.chat_themes();
        let chat: Jid = "12025550111@s.whatsapp.net".parse().unwrap();
        let error = themes
            .set_custom_image(
                chat.clone(),
                ProfilePictureBytes::from_vec(vec![1, 2, 3]),
                None,
                Some(2.0),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            ChatThemeError::Validation(ChatThemeValidationError::InvalidDimLevel(2.0))
        ));
        let error = themes
            .set_custom_image(chat, ProfilePictureBytes::from_vec(Vec::new()), None, None)
            .await
            .unwrap_err();
        assert!(matches!(error, ChatThemeError::InvalidRequest(_)));
    }
}
