use super::*;
use crate::voip::direct_ingress::{is_call_service_sender, routed_call_sender};
use std::collections::VecDeque;
use wacore::types::call::{CallAction, IncomingCall};

pub(crate) struct Announcement {
    epoch: u64,
    id: String,
    creator: Jid,
    pub(crate) group: Jid,
    joining: Arc<AsyncMutex<()>>,
}

/// A group audio lobby alone is not proof of a voice chat. Keep a bounded set of
/// lightweight announcements and revoke them on a matching terminal control.
#[derive(Default)]
pub(crate) struct Announcements(Mutex<VecDeque<Arc<Announcement>>>);

impl Announcements {
    fn entries(&self) -> std::sync::MutexGuard<'_, VecDeque<Arc<Announcement>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn announce(&self, call: &IncomingCall, epoch: u64) {
        let CallAction::Offer {
            call_id,
            call_creator,
            group_jid,
            is_video: false,
            ..
        } = &call.action
        else {
            return;
        };
        let Some(group) = group_jid
            .as_ref()
            .or_else(|| call.group.as_ref()?.group_jid.as_ref())
        else {
            return;
        };
        if group.server != wacore_binary::Server::Group || group.user.is_empty() {
            return;
        }
        let mut entries = self.entries();
        if entries
            .iter()
            .any(|item| item.epoch == epoch && item.id == *call_id)
        {
            return;
        }
        if entries.len() == 256 {
            entries.pop_front();
        }
        entries.push_back(Arc::new(Announcement {
            epoch,
            id: call_id.clone(),
            creator: call_creator.clone(),
            group: group.clone(),
            joining: Arc::new(AsyncMutex::new(())),
        }));
    }

    pub(crate) fn get(&self, id: &str, creator: &Jid, epoch: u64) -> Option<Arc<Announcement>> {
        self.entries()
            .iter()
            .find(|item| item.epoch == epoch && item.id == id && item.creator == *creator)
            .cloned()
    }

    pub(crate) fn end(&self, call: &IncomingCall, epoch: u64) {
        let sender = routed_call_sender(call);
        let id = call.action.call_id();
        self.entries().retain(|item| {
            item.epoch != epoch
                || item.id != id
                || !(is_call_service_sender(&sender, id)
                    || (sender.to_non_ad() == item.creator.to_non_ad()
                        && call.action.call_creator().to_non_ad() == item.creator.to_non_ad()))
        });
    }

    pub(super) fn clear(&self) {
        self.entries().clear();
    }
}

/// Keep same-call retries out until admission takes over or the abandoned request is cleared.
pub(crate) struct PendingLobby {
    host: std::sync::Weak<dyn DirectCallHost>,
    announcement: Arc<Announcement>,
    slot: Option<async_lock::MutexGuardArc<()>>,
    pub(crate) sent: bool,
}

impl Announcement {
    pub(crate) fn reserve(
        self: &Arc<Self>,
        host: &Arc<dyn DirectCallHost>,
    ) -> Result<PendingLobby, CallError> {
        let slot = self
            .joining
            .try_lock_arc()
            .ok_or(CallError::CallEndedDuringSetup)?;
        Ok(PendingLobby {
            host: Arc::downgrade(host),
            announcement: self.clone(),
            slot: Some(slot),
            sent: false,
        })
    }
}

impl Drop for PendingLobby {
    fn drop(&mut self) {
        if !self.sent {
            return;
        }
        let Some(host) = self.host.upgrade() else {
            return;
        };
        let entry = self.announcement.clone();
        let slot = self.slot.take();
        host.runtime()
            .spawn(Box::pin(async move {
                let _slot = slot;
                let state = host.call_state();
                let _lane = state.transition(&entry.id).lock_arc().await;
                if state.ensure_epoch(entry.epoch).is_err()
                    || host.call_registry().generation_of(&entry.id).is_some()
                    || !state
                        .voice_chats
                        .get(&entry.id, &entry.creator, entry.epoch)
                        .is_some_and(|current| Arc::ptr_eq(&current, &entry))
                {
                    return;
                }
                let target = Jid::new(entry.id.as_str(), wacore_binary::Server::Call);
                let leave = crate::voip::facade::send_answer_terminate(
                    &*host,
                    &entry.id,
                    &target,
                    &entry.creator,
                );
                let _ = wacore::runtime::timeout(
                    &*host.runtime(),
                    crate::voip::group_control::CALL_SERVICE_REQUEST_TIMEOUT,
                    leave,
                )
                .await;
            }))
            .detach();
    }
}
