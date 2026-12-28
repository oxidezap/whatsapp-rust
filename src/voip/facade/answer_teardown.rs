use super::*;

impl AnswerTeardown {
    pub(super) async fn terminate(&mut self, client: &dyn DirectCallHost) {
        if !self.armed {
            return;
        }
        if self.peer_jid.server != Server::Call {
            return self.finish(client).await;
        }
        // Bound the caller's entire wait, including lock and leave capacity. Default
        // cleanup owns its task. Local-only cancellation must never start another one.
        if wacore::runtime::timeout(
            &*client.runtime(),
            super::super::group_control::CALL_SERVICE_REQUEST_TIMEOUT,
            self.finish(client),
        )
        .await
        .is_err()
            && self.armed
        {
            cancel_start_registration(&self.registry, &self.call_id, self.generation);
            self.disarm();
        }
    }

    async fn finish(&mut self, client: &dyn DirectCallHost) {
        if self.local_only_on_cancel {
            terminate_abandoned(
                client,
                &self.call_id,
                &self.peer_jid,
                &self.call_creator,
                self.epoch,
                Abandoned::LocalAnswer(self.generation),
            )
            .await;
            self.disarm();
            return;
        }
        let (done, wait) = futures::channel::oneshot::channel();
        self.start_cleanup(Some(done));
        let _ = wait.await;
    }

    // Cancellation must not schedule a second write while the first is in flight.
    fn start_cleanup(&mut self, done: Option<futures::channel::oneshot::Sender<()>>) {
        self.armed = false;
        let client: Option<Arc<dyn DirectCallHost>> = self
            .host
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .or_else(|| {
                self.client
                    .upgrade()
                    .map(|client| client as Arc<dyn DirectCallHost>)
            });
        let Some(client) = client else {
            return;
        };
        let epoch = self.epoch;
        let call_id = std::mem::take(&mut self.call_id);
        let peer_jid = self.peer_jid.clone();
        let call_creator = self.call_creator.clone();
        let generation = self.generation;
        #[cfg(test)]
        let completed = self.cleanup_completed.take();
        let runtime = client.runtime();
        runtime
            .spawn(Box::pin(async move {
                terminate_abandoned(
                    &*client,
                    &call_id,
                    &peer_jid,
                    &call_creator,
                    epoch,
                    Abandoned::Answer(generation),
                )
                .await;
                if let Some(done) = done {
                    let _ = done.send(());
                }
                #[cfg(test)]
                if let Some(completed) = completed {
                    let _ = completed.try_send(());
                }
            }))
            .detach();
    }
}

impl Drop for AnswerTeardown {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.local_only_on_cancel {
            cancel_start_registration(&self.registry, &self.call_id, self.generation);
            self.disarm();
        } else {
            self.start_cleanup(None);
        }
    }
}
