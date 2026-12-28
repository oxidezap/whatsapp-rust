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
pub(crate) struct Announcements(Mutex<Entries>);

#[derive(Default)]
struct Entries {
    live: VecDeque<Arc<Announcement>>,
    pending: Vec<Arc<Delivery>>,
    deferred: Vec<(u64, PendingLobby)>,
}

struct Delivery {
    from: Jid,
    stanza_id: String,
    reason: Option<String>,
    published: std::sync::atomic::AtomicBool,
    epoch: u64,
    id: String,
    creator: Jid,
}

pub(crate) struct PendingAnnouncement<'a> {
    owner: &'a Announcements,
    delivery: Arc<Delivery>,
}

impl Drop for PendingAnnouncement<'_> {
    fn drop(&mut self) {
        let mut entries = self.owner.entries();
        if let Some(index) = entries
            .pending
            .iter()
            .position(|item| Arc::ptr_eq(item, &self.delivery))
        {
            entries.pending.swap_remove(index);
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Publication {
    Accepted,
    Retry,
    Ended,
}

impl PendingAnnouncement<'_> {
    pub(crate) fn publish(self, call: &IncomingCall) -> Publication {
        let mut entries = self.owner.entries();
        if !entries
            .pending
            .iter()
            .any(|item| Arc::ptr_eq(item, &self.delivery))
        {
            return Publication::Ended;
        }
        if self
            .delivery
            .published
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            return Publication::Retry;
        }
        if Announcements::announce(&mut entries.live, call, self.delivery.epoch) {
            Publication::Accepted
        } else {
            Publication::Retry
        }
    }
}

impl Announcements {
    fn entries(&self) -> std::sync::MutexGuard<'_, Entries> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn begin(&self, call: &IncomingCall, epoch: u64) -> Option<PendingAnnouncement<'_>> {
        let mut entries = self.entries();
        if entries.pending.len() >= 256 {
            return None;
        }
        let delivery = entries
            .pending
            .iter()
            .find(|item| {
                item.epoch == epoch
                    && item.id == call.action.call_id()
                    && item.creator == *call.action.call_creator()
                    && item.from == call.from
                    && item.stanza_id == call.stanza_id
                    && item.reason == call.silence_reason
            })
            .cloned()
            .unwrap_or_else(|| {
                Arc::new(Delivery {
                    epoch,
                    id: call.action.call_id().to_owned(),
                    creator: call.action.call_creator().clone(),
                    from: call.from.clone(),
                    stanza_id: call.stanza_id.clone(),
                    reason: call.silence_reason.clone(),
                    published: false.into(),
                })
            });
        entries.pending.push(delivery.clone());
        Some(PendingAnnouncement {
            owner: self,
            delivery,
        })
    }

    pub(crate) fn defer_leave(&self, generation: u64, mut lobby: PendingLobby) {
        lobby.sent = false;
        self.entries().deferred.push((generation, lobby));
    }

    pub(crate) fn settle_leave(&self, generation: u64, released: bool) {
        let mut entries = self.entries();
        if let Some(index) = entries
            .deferred
            .iter()
            .position(|(id, _)| *id == generation)
        {
            let (_, mut lobby) = entries.deferred.swap_remove(index);
            drop(entries);
            lobby.sent = released;
        }
    }

    fn announce(
        entries: &mut VecDeque<Arc<Announcement>>,
        call: &IncomingCall,
        epoch: u64,
    ) -> bool {
        let CallAction::Offer {
            call_id,
            call_creator,
            group_jid,
            is_video: false,
            ..
        } = &call.action
        else {
            return true;
        };
        let Some(group) = group_jid
            .as_ref()
            .or_else(|| call.group.as_ref()?.group_jid.as_ref())
        else {
            return true;
        };
        if group.server != wacore_binary::Server::Group || group.user.is_empty() {
            return true;
        }
        if entries
            .iter()
            .any(|item| item.epoch == epoch && item.id == *call_id)
        {
            return true;
        }
        if entries.len() == 256 {
            // A reserved lobby needs its entry until admission or its leave.
            let Some(index) = entries.iter().position(|item| Arc::strong_count(item) == 1) else {
                return false;
            };
            entries.remove(index);
        }
        entries.push_back(Arc::new(Announcement {
            epoch,
            id: call_id.clone(),
            creator: call_creator.clone(),
            group: group.clone(),
            joining: Arc::new(AsyncMutex::new(())),
        }));
        true
    }

    pub(crate) fn get(&self, id: &str, creator: &Jid, epoch: u64) -> Option<Arc<Announcement>> {
        self.entries()
            .live
            .iter()
            .find(|item| item.epoch == epoch && item.id == id && item.creator == *creator)
            .cloned()
    }

    pub(crate) fn end(&self, call: &IncomingCall, epoch: u64) {
        let sender = routed_call_sender(call);
        let id = call.action.call_id();
        let keep = |item_epoch, item_id: &str, creator: &Jid| {
            item_epoch != epoch
                || item_id != id
                || !(is_call_service_sender(&sender, id)
                    || (sender.to_non_ad() == creator.to_non_ad()
                        && call.action.call_creator().to_non_ad() == creator.to_non_ad()))
        };
        let mut entries = self.entries();
        entries
            .live
            .retain(|item| keep(item.epoch, &item.id, &item.creator));
        entries
            .pending
            .retain(|item| keep(item.epoch, &item.id, &item.creator));
    }

    pub(super) fn clear(&self) {
        *self.entries() = Entries::default();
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
