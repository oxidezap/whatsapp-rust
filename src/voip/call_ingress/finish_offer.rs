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

/// Replay the controls one offer's admission drained, only onto that offer's own generation: a
/// same-id replacement registered meanwhile must not commit (or see) controls buffered for it.
pub(super) async fn replay_initial_group_controls(
    host: &Arc<dyn DirectCallHost>,
    attempt: &mut GroupOfferAttempt,
) -> Vec<IncomingCall> {
    let registry = host.call_registry();
    let generation = attempt.generation;
    let mut applied = Vec::new();
    // Each control leaves the attempt only once applied, so a cancelled replay can hand the rest
    // back to the next delivery.
    while let Some((call, _)) = attempt.controls.front() {
        let call_id = call.action.call_id();
        let Some((current, lock)) = registry.current_group_transition(call_id) else {
            break;
        };
        if current != generation {
            break;
        }
        let _guard = lock.lock().await;
        if !registry.is_current(call_id, generation) {
            break;
        }
        if let CallAction::EncRekey { rekey } = &call.action {
            let answer =
                prepare_rekey_answer(&**host, call, rekey, generation, &routed_call_sender(call))
                    .await;
            // After decryption only this exact answer is owed. Returning the
            // ciphertext to the queue could turn a retry into a success receipt.
            attempt.controls.pop_front();
            if let Some(answer) = answer {
                let host = Arc::clone(host);
                let epoch = attempt.epoch;
                let send = Box::pin(async move {
                    if let Err(error) = host.send_node_in_epoch(answer, epoch).await {
                        warn!("call: failed to answer buffered rekey: {error}");
                    }
                });
                let mut pending =
                    scopeguard::guard(send, |send| attempt.runtime.spawn_detached(send));
                pending.as_mut().await;
                drop(scopeguard::ScopeGuard::into_inner(pending));
            }
            continue;
        }
        let committed = apply_group_control(host, call, generation).await;
        if let Some((call, _)) = attempt.controls.pop_front()
            && committed
        {
            applied.push(call);
        }
    }
    // Whatever is left belongs to a generation that is no longer this call id's. Its rekeys are
    // still owed a receipt.
    attempt.discard_remaining();
    attempt.answer_discarded(host).await;
    applied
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
