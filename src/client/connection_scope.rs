use super::{Client, ClientError};
use crate::socket::NoiseSocket;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use wacore::runtime::ShutdownSignal;

/// A socket and shutdown signal captured from one authenticated connection.
pub(crate) struct BoundConnection<'a> {
    pub(crate) client: &'a Client,
    pub(crate) generation: u64,
    pub(crate) socket: Weak<NoiseSocket>,
    pub(crate) shutdown: ShutdownSignal,
}

/// Owned snapshot of one connection's generation, socket, and shutdown
/// signal, captured at dispatch for detached work. The weak socket
/// keeps a retired socket from being sent on after replacement.
#[derive(Clone)]
pub(crate) struct OwnedBoundConnection {
    pub(crate) generation: u64,
    pub(crate) socket: Weak<NoiseSocket>,
    pub(crate) shutdown: ShutdownSignal,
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
        })
    }

    pub(crate) fn bind<'a>(&self, client: &'a Client) -> BoundConnection<'a> {
        BoundConnection {
            client,
            generation: self.generation,
            socket: self.socket.clone(),
            shutdown: self.shutdown.clone(),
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
        {
            return Err(ClientError::StaleConnectionGeneration);
        }
        Ok(())
    }
}
