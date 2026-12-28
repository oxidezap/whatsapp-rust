use super::*;

impl Drop for GroupOfferAttempt {
    fn drop(&mut self) {
        if !self.controls.is_empty() {
            let returns_rekey = self
                .controls
                .iter()
                .any(|(call, _)| matches!(call.action, CallAction::EncRekey { .. }));
            let restored = self.registry.restore_initial_group_controls_if_current(
                &self.call_id,
                self.generation,
                std::mem::take(&mut self.controls).into(),
            );
            // The sweeper may have exited while this delivery held the only buffered rekey;
            // without it a returned one would outlive its deadline with no receipt sent.
            if restored
                && returns_rekey
                && let Some(host) = self.host.upgrade()
            {
                schedule_initial_rekey_sweep(&host);
            }
        }
        self.end_replay();
        use wacore::voip_control::registry::GroupOfferFinish;
        let host = self.host.upgrade();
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
