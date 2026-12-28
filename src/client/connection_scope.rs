use super::{Client, ClientError};
use crate::socket::NoiseSocket;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use wacore::runtime::ShutdownSignal;

/// Account ownership carried through socket queue admission.
#[derive(Clone)]
pub(crate) enum AccountBinding {
    PendingSync {
        account: Option<wacore_binary::Jid>,
        epoch: u64,
        account_revision: u64,
    },
    PairedSender {
        sender: Arc<crate::usync::GroupSenderRoster>,
        account_revision: u64,
    },
}

impl AccountBinding {
    pub(crate) fn pending_sync_epoch(&self) -> Option<u64> {
        match self {
            Self::PendingSync { epoch, .. } => Some(*epoch),
            Self::PairedSender { .. } => None,
        }
    }
}

/// A socket and shutdown signal captured from one authenticated connection.
pub(crate) struct BoundConnection<'a> {
    pub(crate) client: &'a Client,
    pub(crate) generation: u64,
    pub(crate) socket: Weak<NoiseSocket>,
    pub(crate) shutdown: ShutdownSignal,
    pub(crate) account_binding: Option<AccountBinding>,
}

/// Owned snapshot of one connection's generation, socket, and shutdown
/// signal, captured at dispatch for detached work. The weak socket
/// keeps a retired socket from being sent on after replacement.
#[derive(Clone)]
pub(crate) struct OwnedBoundConnection {
    pub(crate) generation: u64,
    pub(crate) socket: Weak<NoiseSocket>,
    pub(crate) shutdown: ShutdownSignal,
    pub(crate) account_binding: Option<AccountBinding>,
}

impl OwnedBoundConnection {
    pub(crate) fn capture(
        client: &Client,
        generation: u64,
        shutdown: ShutdownSignal,
    ) -> Option<Self> {
        let socket = client.get_noise_socket().ok()?;
        Some(Self {
            generation,
            socket: Arc::downgrade(&socket),
            shutdown,
            account_binding: None,
        })
    }

    pub(crate) fn bind<'a>(&self, client: &'a Client) -> BoundConnection<'a> {
        BoundConnection {
            client,
            generation: self.generation,
            socket: self.socket.clone(),
            shutdown: self.shutdown.clone(),
            account_binding: self.account_binding.clone(),
        }
    }
}

impl Client {
    pub(crate) fn capture_connection_scope(&self) -> Result<BoundConnection<'_>, ClientError> {
        if !self.can_reach_server() {
            return Err(ClientError::NotConnected);
        }
        let generation = self.connection_generation.load(Ordering::SeqCst);
        let shutdown = self.connection_shutdown_signal();
        let socket = self.get_noise_socket()?;
        let scope = BoundConnection {
            client: self,
            generation,
            socket: Arc::downgrade(&socket),
            shutdown,
            account_binding: None,
        };
        scope.ensure_current()?;
        Ok(scope)
    }
}

impl BoundConnection<'_> {
    pub(crate) fn ensure_current(&self) -> Result<(), ClientError> {
        let Some(socket) = self.socket.upgrade() else {
            return Err(ClientError::StaleConnectionGeneration);
        };
        if self.shutdown.is_fired()
            || self.client.connection_generation.load(Ordering::SeqCst) != self.generation
            || self.client.authenticated_generation.load(Ordering::SeqCst) != self.generation
            || !self.client.can_reach_server()
            || !self
                .client
                .get_noise_socket()
                .is_ok_and(|current| Arc::ptr_eq(&current, &socket))
            || !self.account_binding_current()
        {
            return Err(ClientError::StaleConnectionGeneration);
        }
        Ok(())
    }

    /// Whether the binding still matches the identity and revision
    /// under a held published-snapshot guard. Send admission checks
    /// this inside the guard so no paired-identity publication can
    /// land between the check and the queue insertion it fences.
    pub(crate) fn account_binding_matches(
        &self,
        snapshot: &crate::store::persistence_manager::PublishedSnapshot<'_>,
    ) -> bool {
        match &self.account_binding {
            None => true,
            Some(AccountBinding::PendingSync {
                account,
                account_revision,
                ..
            }) => {
                let current = crate::store::persistence_manager::effective_paired_identity(
                    snapshot.device().pn.as_ref(),
                    snapshot.device().lid.as_ref(),
                )
                .map(|jid| jid.to_non_ad());
                current.as_ref() == account.as_ref()
                    && snapshot.account_revision() == *account_revision
            }
            Some(AccountBinding::PairedSender {
                sender,
                account_revision,
            }) => {
                snapshot.account_revision() == *account_revision
                    && sender.matches_device(
                        snapshot.device(),
                        self.client.persistence_manager.group_sender_revision(),
                    )
            }
        }
    }

    pub(crate) fn account_binding_current(&self) -> bool {
        match &self.account_binding {
            None => true,
            Some(AccountBinding::PendingSync {
                account,
                epoch,
                account_revision,
            }) => self
                .client
                .device_sync_binding_current(account, *epoch, *account_revision),
            Some(AccountBinding::PairedSender { .. }) => self.account_binding_matches(
                &self.client.persistence_manager.lock_published_snapshot(),
            ),
        }
    }

    /// Completes when the account binding retires. Each round
    /// registers on the snapshot publication notification before
    /// checking, so an account change landing in between is seen by
    /// that check; unrelated publications rearm and keep waiting.
    /// Callers race this against socket queue admission: whichever
    /// completes first decides, so a grant that lands while the
    /// binding is still current is admitted and a retirement that
    /// lands first keeps the frame out of the queue. Without a
    /// binding this never completes.
    pub(crate) async fn wait_account_binding_retired(&self) {
        if self.account_binding.is_none() {
            std::future::pending::<()>().await;
            return;
        }
        loop {
            let changed = self.client.persistence_manager.save_notification().listen();
            if !self.account_binding_current() {
                return;
            }
            changed.await;
        }
    }
}
