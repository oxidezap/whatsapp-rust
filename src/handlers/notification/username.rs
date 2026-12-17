//! Typed events for the username `mex` notifications.
//!
//! WA Web routes these by `op_name` in `WAWebUsernameMexNotificationHandlers`.
//! `UsernameUpdateNotification` carries only a contact hash, which this client
//! has nothing to match against, so it stays raw-only.

use std::sync::Arc;

use log::{debug, warn};
use serde::Deserialize as _;
use serde_json::Value;
use wacore::types::events::{
    Event, EventKind, OwnUsernameInfo, OwnUsernameUpdate, UsernameDelete, UsernameSet,
};
use wacore_binary::{Jid, Server};

use crate::client::Client;

/// The source fields every typed twin copies from the raw notification.
pub(super) struct MexSource<'a> {
    pub from: &'a Option<Jid>,
    pub stanza_id: &'a Option<String>,
    pub offline: &'a Option<String>,
}

/// `WAWebWidFactory.createUserLidOrThrow`: a full `…@lid` user JID with no
/// device. Anything else is dropped there, so no typed event is built from it.
fn user_lid(raw: Option<&Value>) -> Option<Jid> {
    let raw = raw?.as_str()?;
    // The JID parser reads a malformed or overflowing device suffix as device
    // 0, so `…:abc@lid` would pass the device check below. A user LID carries
    // no device part at all, so any `:` already rules it out.
    if raw.contains(':') {
        return None;
    }
    let jid: Jid = raw.parse().ok()?;
    (jid.server == Server::Lid && jid.device == 0 && !jid.user.is_empty()).then_some(jid)
}

fn string(value: Option<&Value>) -> Option<String> {
    value?.as_str().map(str::to_owned)
}

/// Dispatches the typed event for a username notification. The caller still
/// dispatches the raw `MexNotification` twin afterwards.
pub(super) fn dispatch(client: &Arc<Client>, op_name: &str, payload: &Value, src: MexSource<'_>) {
    let data = payload.get("data");
    let bus = &client.core.event_bus;
    match op_name {
        "UsernameSetNotification" if bus.has_handler_for(EventKind::UsernameSet) => {
            let body = data.and_then(|data| data.get("xwa2_notify_username_on_change"));
            let lid = user_lid(body.and_then(|body| body.get("lid")));
            let username = string(body.and_then(|body| body.get("username")));
            let (Some(lid), Some(username)) = (lid, username) else {
                warn!(target: "Client/Mex", "mex notification op={op_name} has no valid lid and username");
                return;
            };
            bus.dispatch(Event::UsernameSet(
                UsernameSet::builder()
                    .lid(lid)
                    .username(username)
                    .maybe_from(src.from.clone())
                    .maybe_stanza_id(src.stanza_id.clone())
                    .maybe_offline(src.offline.clone())
                    .build(),
            ));
        }
        "UsernameDeleteNotification" if bus.has_handler_for(EventKind::UsernameDelete) => {
            let body = data.and_then(|data| data.get("xwa2_notify_username_delete"));
            let Some(lid) = user_lid(body.and_then(|body| body.get("lid"))) else {
                warn!(target: "Client/Mex", "mex notification op={op_name} has no valid lid");
                return;
            };
            bus.dispatch(Event::UsernameDelete(
                UsernameDelete::builder()
                    .lid(lid)
                    .maybe_display_name(string(body.and_then(|body| body.get("display_name"))))
                    .maybe_from(src.from.clone())
                    .maybe_stanza_id(src.stanza_id.clone())
                    .maybe_offline(src.offline.clone())
                    .build(),
            ));
        }
        "AccountSyncUsernameNotification" if bus.has_handler_for(EventKind::OwnUsernameUpdate) => {
            let body = data.and_then(|data| data.get("xwa2_notify_wa_user"));
            let Some(lid) = user_lid(body.and_then(|body| body.get("lid_jid"))) else {
                warn!(target: "Client/Mex", "mex notification op={op_name} has no valid lid_jid");
                return;
            };
            // WA Web applies this only to its own account: any other LID is
            // logged as "wrong LID for self" and dropped.
            let snapshot = client.persistence_manager.get_device_snapshot();
            if snapshot.lid.as_ref().is_none_or(|own| own.user != lid.user) {
                warn!(target: "Client/Mex", "mex notification op={op_name} is not for this account's LID");
                return;
            }
            let info = match body.and_then(|body| body.get("username_info")) {
                None | Some(Value::Null) => None,
                // Serde also reads a struct from a positional array, which
                // would turn `[null, null, null, null]` into removed settings.
                Some(info) if !info.is_object() => {
                    warn!(target: "Client/Mex", "mex notification op={op_name} username_info is not an object");
                    return;
                }
                Some(info) => match OwnUsernameInfo::deserialize(info) {
                    Ok(info) => Some(info),
                    // The serde message quotes the rejected value, which
                    // can be the username key, so log only its category.
                    Err(e) => {
                        warn!(target: "Client/Mex", "mex notification op={op_name} invalid username_info: {:?}", e.classify());
                        return;
                    }
                },
            };
            bus.dispatch(Event::OwnUsernameUpdate(
                OwnUsernameUpdate::builder()
                    .lid(lid)
                    .maybe_info(info)
                    .maybe_from(src.from.clone())
                    .maybe_stanza_id(src.stanza_id.clone())
                    .maybe_offline(src.offline.clone())
                    .build(),
            ));
        }
        "UsernameUpdateNotification" => {
            debug!(target: "Client/Mex", "mex notification op={op_name} carries only a contact hash");
        }
        _ => {}
    }
}
