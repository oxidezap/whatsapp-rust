//! Focused WASA (Muse AI) root-secret state, serialization, and cache ownership.

use crate::send::{SendError, SendInternalError};
use crate::store::traits::Backend;
use async_lock::{Mutex as AsyncMutex, MutexGuardArc};
use portable_atomic::{AtomicBool, AtomicU64, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock, Weak};
use wacore::store::traits::{
    MessageSecret, WasaHydratedRoot, WasaRootState, WasaRootUpdate, WasaSelectedRoot,
};
use wacore_binary::{Jid, Server};

enum CachedWasaRoot {
    Ready(WasaHydratedRoot),
    Pending(Arc<PendingRootUpdate>),
}

struct PendingRootUpdate {
    update: WasaRootUpdate,
    received_at: i64,
}

pub(crate) const MUSE_BOT_USER: &str = "1807055946647697";

pub(crate) fn is_muse_bot(jid: &Jid) -> bool {
    jid.server == Server::Bot && jid.user == MUSE_BOT_USER
}

impl super::Client {
    pub(crate) fn wasa(&self) -> &WasaRootManager {
        self.wasa.get_or_init(Box::default)
    }
}

/// Owns the per-bot in-memory WASA root cache, per-bot serialization lock, and
/// DB failure counter.
pub(crate) struct WasaRootManager {
    roots: RwLock<HashMap<String, CachedWasaRoot>>,
    locks: Mutex<HashMap<String, Weak<AsyncMutex<()>>>>,
    db_failures: AtomicU64,
    resync_attempted: AtomicBool,
}

impl Default for WasaRootManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WasaRootManager {
    pub(crate) fn new() -> Self {
        Self {
            roots: RwLock::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
            db_failures: AtomicU64::new(0),
            resync_attempted: AtomicBool::new(false),
        }
    }

    /// Claim the single `regular_high` replay this client may run to recover
    /// root state that was never synced. A replay is a full collection
    /// snapshot, so a bot the account never set up must not repeat it per send.
    pub(crate) fn claim_resync(&self) -> bool {
        !self.resync_attempted.swap(true, Ordering::AcqRel)
    }

    /// Return an unspent claim to the pool. Called only when a replay made
    /// no progress (offline, partial, or failed), so the next send may try
    /// again; a completed replay keeps the claim.
    pub(crate) fn release_resync(&self) {
        self.resync_attempted.store(false, Ordering::Release);
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn memory_counts(&self) -> (usize, usize, usize, usize) {
        let roots = self.roots.read().unwrap_or_else(|p| p.into_inner());
        let mut pending = 0;
        let mut history = 0;
        for root in roots.values() {
            match root {
                CachedWasaRoot::Ready(root) => {
                    history += root.state.history.known.len() + root.state.history.retired.len();
                }
                CachedWasaRoot::Pending(_) => pending += 1,
            }
        }
        let root_count = roots.len();
        drop(roots);
        let locks = self.locks.lock().unwrap_or_else(|p| p.into_inner()).len();
        (root_count, pending, history, locks)
    }

    /// Return the per-bot async mutex serializing backend WASA root operations
    /// with cache updates. Reclaims idle lock entries so the map stays bounded.
    #[cold]
    #[inline(never)]
    pub(crate) fn bot_lock(&self, bot_jid: &str) -> Arc<AsyncMutex<()>> {
        let mut guard = self.locks.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = guard.get(bot_jid).and_then(Weak::upgrade) {
            return existing;
        }
        guard.retain(|_, weak| weak.strong_count() > 0);
        let arc = Arc::new(AsyncMutex::new(()));
        guard.insert(bot_jid.to_owned(), Arc::downgrade(&arc));
        arc
    }

    pub(crate) fn cached(&self, bot_jid: &str) -> Option<WasaHydratedRoot> {
        match self
            .roots
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(bot_jid)
        {
            Some(CachedWasaRoot::Ready(root)) => Some(root.clone()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn clear_cache(&self, bot_jid: &str) {
        self.roots
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .remove(bot_jid);
        self.locks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|_, weak| weak.strong_count() > 0);
    }

    #[cfg(test)]
    pub(crate) fn db_failure_count(&self) -> u64 {
        self.db_failures.load(Ordering::Relaxed)
    }

    fn set_cached(&self, bot_jid: &str, value: CachedWasaRoot) {
        self.roots
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(bot_jid.to_owned(), value);
    }

    fn pending(&self, bot_jid: &str) -> Option<Arc<PendingRootUpdate>> {
        match self
            .roots
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(bot_jid)
        {
            Some(CachedWasaRoot::Pending(pending)) => Some(Arc::clone(pending)),
            _ => None,
        }
    }

    #[cold]
    #[inline(never)]
    async fn commit_pending(
        &self,
        backend: &dyn Backend,
        bot_jid: &str,
    ) -> wacore::store::error::Result<()> {
        if let Some(pending) = self.pending(bot_jid) {
            let result = match backend
                .apply_wasa_root_update(bot_jid, &pending.update, pending.received_at)
                .await
            {
                Ok(result) => result,
                Err(err) => {
                    self.db_failures.fetch_add(1, Ordering::Relaxed);
                    return Err(err);
                }
            };
            self.set_cached(bot_jid, CachedWasaRoot::Ready(result.hydrated));
        }
        Ok(())
    }

    /// Atomically apply a WASA root update through the backend (or cache-only
    /// when `!backend.supports_wasa_active_root()`) under the per-bot lock.
    ///
    /// On backend error, records the DB failure and never revives stale cache.
    #[cold]
    #[inline(never)]
    pub(crate) async fn apply_update(
        &self,
        backend: &dyn Backend,
        bot_jid: &str,
        update: WasaRootUpdate,
        now: i64,
    ) -> wacore::store::error::Result<()> {
        let lock = self.bot_lock(bot_jid);
        let _guard = lock.lock().await;

        if !backend.supports_wasa_active_root() {
            log::warn!(
                "Backend does not support durable WASA active-root persistence; keeping cache-only state for {} so AppState sync proceeds",
                bot_jid
            );
            let existing = self.cached(bot_jid);
            let outcome =
                WasaRootState::apply_transition(existing.as_ref().map(|h| &h.state), &update);
            let hydrated = if outcome.accepted {
                WasaHydratedRoot {
                    state: outcome.new_state.unwrap_or_default(),
                    active_secret: outcome.active_secret,
                }
            } else {
                existing.unwrap_or(WasaHydratedRoot {
                    state: WasaRootState::default(),
                    active_secret: None,
                })
            };
            self.set_cached(bot_jid, CachedWasaRoot::Ready(hydrated));
            return Ok(());
        }

        // The pending write may have committed just before cancellation. Its
        // replay must precede any newer update or send. A new update's caller
        // keeps ownership until this method succeeds.
        let replaying = self
            .pending(bot_jid)
            .is_some_and(|pending| pending.update == update);
        self.commit_pending(backend, bot_jid).await?;
        if replaying {
            return Ok(());
        }
        self.set_cached(
            bot_jid,
            CachedWasaRoot::Pending(Arc::new(PendingRootUpdate {
                update,
                received_at: now,
            })),
        );
        self.commit_pending(backend, bot_jid).await
    }

    /// Resolve the active WASA root and validated `MessageSecret` for outbound
    /// encryption, using the warm cache when populated and hydrating both
    /// together from the backend on a cold send.
    #[cold]
    #[inline(never)]
    pub(crate) async fn resolve_active_for_send(
        &self,
        backend: &dyn Backend,
        bot: &Jid,
        bot_str: &str,
    ) -> Result<(MutexGuardArc<()>, WasaSelectedRoot, MessageSecret), SendError> {
        let guard = self.bot_lock(bot_str).lock_arc().await;
        self.commit_pending(backend, bot_str).await?;
        if let Some(CachedWasaRoot::Ready(hydrated)) = self
            .roots
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(bot_str)
        {
            let (active, secret) = selected_root(bot, hydrated)?;
            return Ok((guard, active, secret));
        }

        if !backend.supports_wasa_active_root() {
            // Absent on an unsupported backend is the same never-synced
            // condition as `Ok(None)` below: its root row cannot exist, so
            // the `regular_high` replay is the only recovery and must see
            // the not-synced verdict, not a plain missing-secret one.
            return Err(SendInternalError::WasaRootNotSynced(bot.observe().to_string()).into());
        }

        let hydrated = match backend.get_wasa_active_root_with_secret(bot_str).await {
            Ok(Some(hydrated)) => hydrated,
            Ok(None) => {
                return Err(SendInternalError::WasaRootNotSynced(bot.observe().to_string()).into());
            }
            Err(err) => {
                self.db_failures.fetch_add(1, Ordering::Relaxed);
                return Err(err.into());
            }
        };

        let selected = selected_root(bot, &hydrated);
        self.set_cached(bot_str, CachedWasaRoot::Ready(hydrated));
        let (active, secret) = selected?;
        Ok((guard, active, secret))
    }
}

#[cold]
#[inline(never)]
fn selected_root(
    bot: &Jid,
    hydrated: &WasaHydratedRoot,
) -> Result<(WasaSelectedRoot, MessageSecret), SendError> {
    match (&hydrated.state.active, &hydrated.active_secret) {
        (Some(active), Some(secret)) => Ok((active.clone(), secret.clone())),
        (Some(active), None) => Err(SendInternalError::WasaRootSecretNotFound {
            root_id: active.root_id.clone(),
            bot: bot.observe().to_string(),
        }
        .into()),
        (None, _) => {
            Err(SendInternalError::MissingWasaRootSecret(bot.observe().to_string()).into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn idle_wasa_state_stays_uninitialized_during_memory_reporting() {
        let client = crate::test_utils::create_test_client().await;
        assert!(client.wasa.get().is_none());
        let report = client.memory_report().await;
        assert_eq!(report.wasa_roots, 0);
        assert_eq!(report.wasa_pending_updates, 0);
        assert!(client.wasa.get().is_none());
    }

    #[tokio::test]
    async fn absent_root_state_is_reported_apart_and_replayed_at_most_once() {
        use crate::store::commands::DeviceCommand;
        let client = crate::test_utils::create_test_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000010"))))
            .await;
        let bot: Jid = format!("{MUSE_BOT_USER}@bot").parse().unwrap();
        let mut msg = waproto::whatsapp::Message::default();
        msg.conversation = Some("hello muse".into());

        let is_not_synced = |error: &SendError| {
            matches!(
                error,
                SendError::Internal(inner)
                    if matches!(
                        inner.downcast_ref::<SendInternalError>(),
                        Some(SendInternalError::WasaRootNotSynced(_))
                    )
            )
        };

        let error = client
            .encrypt_wasa_message(&bot, "M-ABSENT", &msg, None)
            .await
            .unwrap_err();
        assert!(is_not_synced(&error), "unexpected error: {error}");

        // Offline, the replay cannot run: the caller keeps the original
        // not-synced error and the claim is released, so a later send after
        // reconnecting may still recover. The claim is spent only by a
        // completed replay.
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            client.encrypt_wasa_message_recovering(&bot, "M-ABSENT", &msg, None),
        )
        .await
        .expect("an offline replay must not wait for a connection")
        .unwrap_err();
        assert!(is_not_synced(&error), "unexpected error: {error}");
        assert!(
            client.wasa().claim_resync(),
            "a failed replay must release its claim"
        );
        client.wasa().release_resync();
    }

    #[tokio::test]
    async fn a_failed_write_keeps_one_pending_root_until_replayed() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::AtomicBool;

        let manager = WasaRootManager::new();
        let bot = "1@bot";
        let failing = Arc::new(AtomicBool::new(true));
        let (mut backend, _) = ProbeBackend::new();
        backend.fail_before_method = Some(("apply_wasa_root_update", Arc::clone(&failing)));
        let live = |id: &str, timestamp| WasaRootUpdate::Live {
            root_id: id.into(),
            sender_jid: "123@lid".into(),
            secret: MessageSecret::from_bytes([2; 32]),
            live_ts: timestamp,
        };
        let first = live("first", 1);
        let next = live("next", 2);
        assert!(
            manager
                .apply_update(&backend, bot, first.clone(), 1)
                .await
                .is_err()
        );
        assert!(
            manager
                .apply_update(&backend, bot, next.clone(), 2)
                .await
                .is_err()
        );
        assert_eq!(manager.memory_counts(), (1, 1, 0, 1));
        assert_eq!(manager.pending(bot).unwrap().update, first);
        assert!(manager.cached(bot).is_none());

        failing.store(false, Ordering::SeqCst);
        manager.apply_update(&backend, bot, next, 2).await.unwrap();
        let stored = manager.cached(bot).unwrap();
        assert_eq!(stored.state.active.unwrap().root_id, "next");
        assert_eq!(stored.state.history.known.len(), 2);
        assert_eq!(manager.memory_counts(), (1, 0, 2, 1));
    }

    #[test]
    fn is_muse_bot_targets_only_muse_bot_jid() {
        let muse: Jid = "1807055946647697@bot".parse().unwrap();
        let muse_dev: Jid = "1807055946647697:0@bot".parse().unwrap();
        let meta_ai: Jid = "867051314767696@bot".parse().unwrap();
        let regular_pn: Jid = "5511999999999@s.whatsapp.net".parse().unwrap();
        let regular_lid: Jid = "1234567890@lid".parse().unwrap();

        assert!(is_muse_bot(&muse));
        assert!(is_muse_bot(&muse_dev));
        assert!(!is_muse_bot(&meta_ai));
        assert!(!is_muse_bot(&regular_pn));
        assert!(!is_muse_bot(&regular_lid));
    }

    #[test]
    fn hydrated_root_debug_redacts_secret() {
        let entry = WasaHydratedRoot {
            state: WasaRootState {
                active: Some(WasaSelectedRoot {
                    root_id: "R1".to_string(),
                    sender_jid: "123@lid".to_string(),
                }),
                epoch: None,
                live_ts: Some(100),
                history: Default::default(),
            },
            active_secret: Some(MessageSecret::from_bytes([0xAB; 32])),
        };
        let dbg = format!("{entry:?}");
        assert!(!dbg.contains("171"));
        assert!(!dbg.contains("ab"));
    }

    #[test]
    fn bot_lock_reclaims_idle_entries_while_preserving_inflight_identity() {
        let mgr = WasaRootManager::new();
        let lock_a1 = mgr.bot_lock("1@bot");
        let lock_a2 = mgr.bot_lock("1@bot");
        assert!(Arc::ptr_eq(&lock_a1, &lock_a2));

        drop(lock_a1);
        drop(lock_a2);

        let lock_b = mgr.bot_lock("2@bot");
        {
            let guard = mgr.locks.lock().unwrap();
            assert!(!guard.contains_key("1@bot"));
            assert!(guard.contains_key("2@bot"));
        }
        drop(lock_b);
        mgr.clear_cache("2@bot");
        assert!(mgr.locks.lock().unwrap().is_empty());
    }
}
