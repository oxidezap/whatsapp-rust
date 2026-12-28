use super::*;

impl GroupOfferAttempt {
    pub(super) fn discard_remaining(&mut self) {
        self.discarded
            .extend(self.controls.drain(..).filter_map(|(call, _)| {
                matches!(call.action, CallAction::EncRekey { .. }).then_some(call)
            }));
    }

    pub(super) async fn answer_discarded(&mut self, host: &Arc<dyn DirectCallHost>) {
        if self.discarded.is_empty() {
            return;
        }
        let (done, wait) = futures::channel::oneshot::channel();
        self.send_discarded(host, Some(done));
        let _ = wait.await;
    }

    // The first receipt may already be in the socket queue on cancellation.
    // Transfer the whole batch once so no retry has to guess which writes landed.
    fn send_discarded(
        &mut self,
        host: &Arc<dyn DirectCallHost>,
        done: Option<futures::channel::oneshot::Sender<()>>,
    ) {
        let epoch = self.epoch;
        let pending = std::mem::take(&mut self.discarded);
        let host = Arc::clone(host);
        self.runtime.spawn_detached(Box::pin(async move {
            for call in pending {
                if host.call_state().ensure_epoch(epoch).is_err() || !host.is_connected() {
                    break;
                }
                let CallAction::EncRekey { rekey } = &call.action else {
                    continue;
                };
                let receipt = wacore::stanza::group_call::build_enc_rekey_receipt(
                    &call.from,
                    &call.stanza_id,
                    rekey,
                );
                if let Err(error) = host.send_node_in_epoch(receipt, epoch).await {
                    warn!("call: discarded rekey receipt failed: {error}");
                }
            }
            if let Some(done) = done {
                let _ = done.send(());
            }
        }));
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
            self.send_discarded(host, None);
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
