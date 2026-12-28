use super::*;

impl GroupOfferAttempt {
    pub(super) fn discard_remaining(&mut self) {
        self.discarded
            .extend(self.controls.drain(..).filter_map(|(call, _)| {
                matches!(call.action, CallAction::EncRekey { .. }).then_some(call)
            }));
    }

    pub(super) async fn answer_discarded(&mut self, host: &dyn DirectCallHost) {
        while let Some(call) = self.discarded.pop_front() {
            if host.call_state().ensure_epoch(self.epoch).is_err() {
                break;
            }
            answer_undecrypted_enc_rekey(host, &call).await;
        }
    }

    fn return_controls(&mut self, host: &Arc<dyn DirectCallHost>) {
        if !self.controls.is_empty() {
            let rekey = self
                .controls
                .iter()
                .any(|(call, _)| matches!(call.action, CallAction::EncRekey { .. }));
            if !self.registry.try_restore_initial_group_controls(
                &self.call_id,
                self.generation,
                &mut self.controls,
            ) {
                self.discard_remaining();
            } else if rekey {
                // The sweeper can exit while this attempt holds the last rekey.
                schedule_initial_rekey_sweep(host);
            }
        }
        if !self.discarded.is_empty() {
            let epoch = self.epoch;
            let pending = std::mem::take(&mut self.discarded);
            let host = Arc::clone(host);
            self.runtime.spawn_detached(Box::pin(async move {
                for call in pending {
                    if host.call_state().ensure_epoch(epoch).is_err() || !host.is_connected() {
                        break;
                    }
                    answer_undecrypted_enc_rekey(&*host, &call).await;
                }
            }));
        }
    }
}

impl Drop for GroupOfferAttempt {
    fn drop(&mut self) {
        let host = self.host.upgrade();
        if let Some(host) = &host
            && host.call_state().ensure_epoch(self.epoch).is_ok()
        {
            self.return_controls(host);
        }
        self.end_replay();
        use wacore::voip_control::registry::GroupOfferFinish;
        let chats = host.as_ref().map(|host| &host.call_state().voice_chats);
        // Transfer before decrementing the attempt count. Either concurrent
        // owner may perform the last release, including during cancellation.
        if let Some(chats) = chats
            && let Some(lobby) = self.lobby.take()
        {
            chats.defer_leave(self.generation, lobby);
        }
        let finish =
            self.registry
                .finish_group_delivery(&self.call_id, self.generation, self.presented);
        if finish != GroupOfferFinish::Pending
            && let Some(chats) = chats
        {
            chats.settle_leave(self.generation, finish == GroupOfferFinish::Released);
        }
    }
}
