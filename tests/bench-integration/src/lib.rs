//! Client workloads against the loopback test service.
#![recursion_limit = "512"]
#[cfg(feature = "calls")]
pub mod calls;
pub mod plan;
pub mod service;
pub mod traffic;
pub mod usage;

use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use std::{sync::Arc, time::Duration};
use tokio::time::{Instant, timeout};
use whatsapp_rust::{
    BotRunOutcome, Client, Jid, RunCompletionReason, TokioRuntime,
    bot::{Bot, BotHandle, EventDelivery},
    download::MediaHost,
    handshake::NoiseCertPolicy,
    http::UreqHttpClient,
    store::{Backend, SqliteDatabase, SqliteDatabaseConfig, Synchronous},
    transport::TokioWebSocketTransportFactory,
    wacore::{
        store::InMemoryBackend,
        types::events::{Event, EventKind},
    },
};

pub enum Store {
    Memory,
    Sqlite {
        database: SqliteDatabase,
        _dir: tempfile::TempDir,
    },
}

impl Store {
    pub async fn sqlite() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("accounts.db");
        let database = SqliteDatabase::open(
            path.to_str().context("database path")?,
            SqliteDatabaseConfig {
                synchronous: Synchronous::Normal,
                ..Default::default()
            },
        )
        .await?;
        Ok(Self::Sqlite {
            database,
            _dir: dir,
        })
    }

    fn backend(&self, index: usize) -> Result<Arc<dyn Backend>> {
        Ok(match self {
            Self::Memory => Arc::new(InMemoryBackend::new()),
            Self::Sqlite { database, .. } => Arc::new(database.store(i32::try_from(index + 1)?)),
        })
    }
}

type Inbox = async_channel::Receiver<(usize, Instant, Arc<Event>)>;

pub struct Fleet {
    clients: Vec<Arc<Client>>,
    bots: Vec<BotHandle>,
    addresses: Vec<Jid>,
    inbox: Inbox,
    pub login_times: Vec<Duration>,
    _store: Store,
}

impl Fleet {
    pub async fn connect(count: usize, store: Store) -> Result<Self> {
        Self::open(count, store, None).await
    }
    pub async fn bulk(count: usize, store: Store, service: &service::Bulk) -> Result<Self> {
        Self::open(count, store, Some(service)).await
    }
    async fn open(count: usize, store: Store, service: Option<&service::Bulk>) -> Result<Self> {
        ensure!((1..=500).contains(&count));
        let url = match service {
            Some(_) => String::from("ws://127.0.0.1:8080/ws/chat"),
            None => e2e_tests::mock_server_url(),
        };
        let addr = url
            .strip_prefix(if service.is_some() { "ws://" } else { "wss://" })
            .and_then(|s| s.strip_suffix("/ws/chat"))
            .context("expected wss://127.0.0.1:PORT/ws/chat")?
            .parse::<std::net::SocketAddr>()?;
        ensure!(
            addr.ip().is_loopback(),
            "only loopback mock servers are allowed"
        );
        // The service assigns an account by push name. Concurrent fleets and
        // later samples need disjoint identities even on the same service.
        let namespace = e2e_tests::unique_push_name("load");
        let (tx, inbox) = async_channel::bounded(8192);
        let mut accounts: Vec<_> = stream::iter(0..count)
            .map(|index| {
                let tx = tx.clone();
                let url = url.clone();
                let store = &store;
                let namespace = &namespace;
                async move {
                    let start = Instant::now();
                    let (qr_tx, qr_rx) = async_channel::bounded(1);
                    let builder = Bot::builder()
                        .with_backend_arc(store.backend(index)?)
                        .with_transport_factory(TokioWebSocketTransportFactory::new().with_url(url))
                        .with_runtime(TokioRuntime)
                        .with_http_client(
                            service.map_or_else(UreqHttpClient::new, service::Bulk::http),
                        )
                        .with_noise_cert_policy(NoiseCertPolicy::DangerSkipCertChainVerify)
                        .with_push_name(format!("{namespace}-{index:03}"))
                        .with_version((2, 3000, 0));
                    let mut options = builder.client_options().clone();
                    if service.is_none() {
                        options.additional_static_media_hosts =
                            vec![MediaHost::new(addr.to_string())];
                    }
                    let bot = builder
                        .with_client_options(options)
                        .with_event_delivery(EventDelivery::Ordered { capacity: 256 })
                        .on_event_for(
                            &[
                                EventKind::PairingQrCode,
                                EventKind::Connected,
                                EventKind::Messages,
                                EventKind::UndecryptableMessage,
                                #[cfg(feature = "calls")]
                                EventKind::IncomingCall,
                            ],
                            move |event, client| {
                                let tx = tx.clone();
                                let qr_tx = qr_tx.clone();
                                async move {
                                    match &*event {
                                        Event::Connected(_) => {
                                            tokio::spawn(async move {
                                                let _ = client.presence().set_available().await;
                                            });
                                        }
                                        Event::PairingQrCode(qr) => {
                                            let _ = qr_tx.try_send(qr.code.clone());
                                        }
                                        _ => {
                                            let _ = tx.send((index, Instant::now(), event)).await;
                                        }
                                    }
                                }
                            },
                        )
                        .build()
                        .await?;
                    let client = bot.client();
                    let handle = bot.spawn();
                    let limit = Duration::from_secs(90);
                    timeout(limit, async {
                        let qr = qr_rx.recv().await?;
                        if service.is_some() {
                            service::scan(qr).await?;
                        } else {
                            e2e_tests::scan_pairing_qr(&qr).await?;
                        }
                        client.wait_for_session_ready(limit).await?;
                        e2e_tests::wait_for_initial_prekeys(&client, limit).await
                    })
                    .await
                    .context("login timed out")??;
                    Ok::<_, anyhow::Error>((index, client, handle, start.elapsed()))
                }
            })
            .buffer_unordered(16)
            .try_collect()
            .await?;
        accounts.sort_unstable_by_key(|a| a.0);
        let mut clients = Vec::with_capacity(count);
        let mut bots = Vec::with_capacity(count);
        let mut addresses = Vec::with_capacity(count);
        let mut login_times = Vec::with_capacity(count);
        for (_, client, handle, took) in accounts {
            login_times.push(took);
            let address = client.lid().context("missing LID")?.to_non_ad();
            addresses.push(address);
            clients.push(client);
            bots.push(handle);
        }
        ensure!(
            addresses
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
                == count,
            "duplicate account"
        );
        Ok(Self {
            login_times,
            clients,
            bots,
            addresses,
            inbox,
            _store: store,
        })
    }

    pub async fn close(self) -> Result<()> {
        self.inbox.close();
        let results = stream::iter(self.clients.into_iter().zip(self.bots).enumerate())
            .map(|(index, (client, bot))| async move {
                // Let the reader retire its transport first. Otherwise it can
                // invalidate the cleanup ticket while shutdown waits for it.
                client.pause().await;
                let offline = e2e_tests::wait_for_disconnected(&client, 5).await;
                let report = client.shutdown().await;
                let run = timeout(Duration::from_secs(15), bot).await;
                ensure!(
                    offline.is_ok()
                        && report.is_clean()
                        && matches!(
                            run,
                            Ok(BotRunOutcome::Completed(
                                RunCompletionReason::ShutdownRequested
                            ))
                        ),
                    "incomplete shutdown for account {index}, {offline:?}, {report:?}, {run:?}"
                );
                Ok::<_, anyhow::Error>(())
            })
            .buffer_unordered(16)
            .collect::<Vec<_>>()
            .await;
        results.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn close_rejects_aborted_supervision() -> Result<()> {
        let bot = Bot::builder()
            .with_backend_arc(Store::Memory.backend(0)?)
            .with_transport_factory(
                TokioWebSocketTransportFactory::new().with_url("ws://127.0.0.1:1/ws/chat"),
            )
            .with_http_client(UreqHttpClient::new())
            .with_runtime(TokioRuntime)
            .with_version((2, 3000, 0))
            .build()
            .await?;
        let client = bot.client();
        client.pause().await;
        let handle = bot.spawn();
        handle.abort();
        let fleet = Fleet {
            clients: vec![client],
            bots: vec![handle],
            addresses: Vec::new(),
            login_times: Vec::new(),
            inbox: async_channel::bounded(1).1,
            _store: Store::Memory,
        };
        let error = fleet.close().await.expect_err("aborted bot");
        assert!(error.to_string().contains("AbortRequested"));
        Ok(())
    }
}
