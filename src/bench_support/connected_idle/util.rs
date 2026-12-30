//! Synthetic peer setup, bounded polling and owned SQLite-file cleanup.

use super::{
    Arc, DeviceCommand, Instant, Jid, KeyPair, Node, NodeBuilder, OnceLock, Ordering, Peer,
    PersistenceManager, Server, Session,
};
use std::time::Duration;

pub type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;

pub trait ContextExt<T> {
    fn context<C: std::fmt::Display>(self, msg: C) -> Result<T>;
    fn with_context<C: std::fmt::Display, F: FnOnce() -> C>(self, f: F) -> Result<T>;
}

impl<T> ContextExt<T> for Option<T> {
    fn context<C: std::fmt::Display>(self, msg: C) -> Result<T> {
        self.ok_or_else(|| msg.to_string().into())
    }
    fn with_context<C: std::fmt::Display, F: FnOnce() -> C>(self, f: F) -> Result<T> {
        self.ok_or_else(|| f().to_string().into())
    }
}

impl<T, E: std::fmt::Display> ContextExt<T> for std::result::Result<T, E> {
    fn context<C: std::fmt::Display>(self, msg: C) -> Result<T> {
        self.map_err(|e| format!("{msg}: {e}").into())
    }
    fn with_context<C: std::fmt::Display, F: FnOnce() -> C>(self, f: F) -> Result<T> {
        self.map_err(|e| format!("{}: {e}", f()).into())
    }
}

#[allow(unused_macros)]
macro_rules! ensure {
    ($cond:expr $(,)?) => {
        if !$cond {
            return Err(concat!("condition failed: ", stringify!($cond)).into())
        }
    };
    ($cond:expr, $msg:literal $(,)?) => {
        if !$cond {
            return Err($msg.into())
        }
    };
    ($cond:expr, $fmt:expr, $($arg:tt)*) => {
        if !$cond {
            return Err(format!($fmt, $($arg)*).into())
        }
    };
}

#[allow(unused_macros)]
macro_rules! bail {
    ($msg:literal $(,)?) => {
        return Err($msg.into())
    };
    ($fmt:expr, $($arg:tt)*) => {
        return Err(format!($fmt, $($arg)*).into())
    };
}

pub(super) enum Greeting {
    Login(Jid),
    PairDevice(OnceLock<()>),
}

impl Peer {
    pub(super) fn seeded(index: u16, greeting: Greeting) -> Self {
        use rand::SeedableRng;
        let mut rng = rand::rngs::StdRng::seed_from_u64(u64::from(index));
        Self {
            greeting,
            identity: KeyPair::generate(&mut rng),
            ephemeral: KeyPair::generate(&mut rng),
            hello: OnceLock::new(),
            success: OnceLock::new(),
            active: OnceLock::new(),
        }
    }
}

pub(super) fn greeting(peer: Option<&Peer>) -> Result<Node> {
    let lid = match peer {
        Some(Peer {
            greeting: Greeting::PairDevice(_),
            ..
        }) => {
            return Ok(NodeBuilder::new("iq")
                .attr("from", Jid::new("", Server::Pn))
                .attr("type", "set")
                .attr("id", "pair-1")
                .attr("xmlns", "md")
                .children([NodeBuilder::new("pair-device")
                    .children((0..6).map(|i| {
                        NodeBuilder::new("ref")
                            .bytes(format!("2@fixture-{i}").into_bytes())
                            .build()
                    }))
                    .build()])
                .build());
        }
        Some(Peer {
            greeting: Greeting::Login(lid),
            success,
            ..
        }) => {
            success.set(Instant::now()).map_err(|_| "duplicate login")?;
            lid.to_string()
        }
        None => "100000000000001:1@lid".to_owned(),
    };
    Ok(NodeBuilder::new("success").attr("lid", lid).build())
}

/// Fresh identity and server keys prepared before the first QR measurement.
pub struct Pairing {
    pm: Arc<PersistenceManager>,
    peer: Box<Peer>,
}

impl Pairing {
    pub async fn prepare(index: u16) -> Result<Self> {
        let pm = Arc::new(
            PersistenceManager::new(Arc::new(wacore::store::InMemoryBackend::new())).await?,
        );
        pm.process_command(DeviceCommand::SetAppVersion((2, 3000, 0)))
            .await;
        Ok(Self {
            pm,
            peer: Box::new(Peer::seeded(index, Greeting::PairDevice(OnceLock::new()))),
        })
    }

    pub async fn first_qr(self) -> Result<Session> {
        let (session, _) = Session::start(self.pm, None, Some(self.peer)).await?;
        session
            .wait_until(|| session.counts.qr_codes.load(Ordering::Relaxed) > 0)
            .await?;
        let peer = session.wire.peer.as_ref().context("missing peer")?;
        ensure!(matches!(&peer.greeting, Greeting::PairDevice(ack) if ack.get().is_some()));
        ensure!(session.counts.qr_codes.load(Ordering::Relaxed) == 1);
        ensure!(!session.client.is_session_ready());
        Ok(session)
    }
}

pub(crate) async fn wait_until(timeout: Duration, ready: impl Fn() -> bool) -> Result<()> {
    tokio::time::timeout(timeout, async {
        while !ready() {
            // A runnable yield-loop prevents paused Tokio time from advancing.
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .context("connected fixture condition timed out")
}

#[cfg(feature = "sqlite-storage")]
pub(crate) fn cleanup_database(path: &std::path::Path) -> Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        let file = format!("{}{suffix}", path.display());
        match std::fs::remove_file(&file) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("removing fixture file {file}"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn false_condition_reaches_the_virtual_deadline() {
        let start = Instant::now();
        let timeout = Duration::from_millis(10);
        let error = wait_until(timeout, || false)
            .await
            .expect_err("must time out");
        assert!(start.elapsed() >= timeout);
        assert!(error.to_string().contains("condition timed out"));
    }

    #[cfg(feature = "sqlite-storage")]
    #[test]
    fn cleanup_reports_io_failures_and_accepts_missing_sidecars() -> Result<()> {
        let root = std::env::var_os("CARGO_TARGET_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("target"))
            .join("connected-idle");
        std::fs::create_dir_all(&root)?;
        let path = root.join(format!(
            "cleanup-{}-{}.db",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir(&path)?;
        struct OwnedPath(std::path::PathBuf);
        impl Drop for OwnedPath {
            fn drop(&mut self) {
                // Best effort on test failure only; the successful path below
                // explicitly checks cleanup. Never remove someone else's path.
                let _ = std::fs::remove_file(&self.0);
                let _ = std::fs::remove_dir(&self.0);
            }
        }
        let _owned = OwnedPath(path.clone());
        let failure = cleanup_database(&path);
        std::fs::remove_dir(&path)?;
        assert!(
            failure.is_err(),
            "a directory cannot be silently removed as a file"
        );
        std::fs::write(&path, b"fictitious fixture")?;
        cleanup_database(&path)?;
        assert!(!path.exists());
        cleanup_database(&path)?;
        Ok(())
    }
}
