use super::*;

#[cfg(feature = "mobile-core")]
#[tokio::test]
async fn mobile_primary_uses_its_bound_identity_as_its_own_account_anchor() {
    let (client, transport) = crate::test_utils::create_primary_iq_test_client_with_backend(
        crate::test_utils::primary_test_backend(),
    )
    .await;
    let snapshot = client.persistence_manager.get_device_snapshot();
    assert!(snapshot.account.is_none());
    let expected =
        IdentityKeyBytes::from_bytes(*snapshot.identity_key.public_key.public_key_bytes());
    assert_eq!(
        client
            .cached_adv_account_identity(snapshot.pn.as_ref().unwrap())
            .await
            .unwrap(),
        Some(expected)
    );
    let mut changed = expected;
    changed.as_mut_bytes()[0] ^= 1;
    client
        .signal_cache
        .put_identity(
            &snapshot.pn.as_ref().unwrap().to_protocol_address(),
            changed.as_bytes(),
        )
        .await;
    assert!(matches!(
        client
            .cached_adv_account_identity(snapshot.pn.as_ref().unwrap())
            .await,
        Err(CachedAdvIdentityError::InvalidStored)
    ));
    assert!(transport.sent().is_empty());
}
use crate::test_utils::{
    create_iq_test_client, decode_sent_iq, node_to_owned_ref, poll_until, wait_for_lock_waiter,
};
use std::time::Duration;
use wacore::iq::prekeys::PreKeyBundleUserNode;
use wacore::libsignal::protocol::{IdentityKey, PreKeyBundle};
use wacore::protocol::ProtocolNode;
use wacore::types::jid::JidExt;
use wacore_binary::builder::NodeBuilder;

/// Repeated cancelled bursts release flight allocations without accumulating retained map capacity.
#[test]
fn adv_bootstrap_memory_reports_retained_capacity_after_cancelled_flights() {
    let budgets = crate::inbound_queue::QueueBudgets::default();
    let baseline = budgets.memory_stats().0;
    let registry = budgets.adv_bootstrap();
    let initialized = budgets.memory_stats().0;
    assert!(initialized.bytes > baseline.bytes);
    let mut first_peak = None;
    for _ in 0..16 {
        let leases: Vec<_> = (0..8)
            .map(|index| {
                registry
                    .claim(0, &Jid::pn(format!("1202555{:04}", 100 + index)))
                    .ok()
                    .expect("independent account flight")
            })
            .collect();
        let active = budgets.memory_stats().0;
        assert!(active.bytes > initialized.bytes);
        assert_eq!(active.entries, baseline.entries);
        let first_peak = *first_peak.get_or_insert(active.bytes);
        drop(leases);
        assert!(registry.flights.lock().unwrap().is_empty());
        let retained = budgets.memory_stats().0;
        assert_eq!(retained.entries, baseline.entries);
        assert!(
            retained.bytes > initialized.bytes,
            "empty map retains its buffer"
        );
        assert!(
            retained.bytes < active.bytes,
            "cancelled flights release their allocations"
        );
        assert!(
            retained.bytes <= first_peak,
            "repeated bursts must not accumulate retained bytes"
        );
    }
}

/// Spawn a caller whose cancellation can be controlled independently of the shared flight.
fn request(
    client: &Arc<Client>,
    companion: Jid,
) -> tokio::task::JoinHandle<Result<IdentityKeyBytes, AdvBootstrapError>> {
    let client = client.clone();
    tokio::spawn(async move { client.ensure_adv_account_identity(&companion).await })
}

/// Hosted and ordinary devices share one IQ and persist only their ordinary account anchor.
#[tokio::test]
async fn hosted_and_ordinary_companions_share_one_canonical_cold_bootstrap() {
    for primary in [Jid::pn("12025550185"), Jid::lid("100000000000185")] {
        let (client, transport) = create_iq_test_client().await;
        let hosted = primary.with_device_hosting(99, true);
        let leader = request(&client, hosted.clone());
        let iq = decode_sent_iq(&transport, 0).await;
        let node = iq.get();
        let requested = node
            .get_optional_child("key")
            .unwrap()
            .get_optional_child("user")
            .unwrap()
            .attrs()
            .optional_jid("jid")
            .unwrap();
        assert_eq!(requested, primary);
        let id = node.attrs().optional_string("id").unwrap().into_owned();
        let joined = request(&client, primary.with_device(7));
        wait_for_joiner(&client).await;
        let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        answer(&client, &id, &primary, &account, true).await;
        assert_eq!(
            leader.await.unwrap().unwrap().as_bytes(),
            account.public_key.public_key_bytes()
        );
        assert_eq!(
            joined.await.unwrap().unwrap().as_bytes(),
            account.public_key.public_key_bytes()
        );
        assert_eq!(transport.sent_count(), 1);
        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend
                .load_identity(primary.to_protocol_address().as_str())
                .await
                .unwrap(),
            Some(IdentityKeyBytes::from_bytes(
                *account.public_key.public_key_bytes()
            ))
        );
        assert!(
            backend
                .load_identity(hosted.with_device(0).to_protocol_address().as_str())
                .await
                .unwrap()
                .is_none()
        );
        assert!(client.adv_bootstrap().flights.lock().unwrap().is_empty());
        client.signal_shutdown_sync();
    }
}

/// A mixed prekey response authenticates hosted devices against its ordinary primary bundle.
#[tokio::test]
async fn cold_hosted_prekey_fetch_authenticates_and_persists_only_the_ordinary_anchor() {
    for primary in [Jid::pn("12025550189"), Jid::lid("100000000000189")] {
        let (client, transport) = create_iq_test_client().await;
        let hosted = primary.with_device_hosting(99, true);
        let ordinary = primary.with_device(7);
        let requested = vec![hosted.clone(), ordinary.clone()];
        let fetch = {
            let client = client.clone();
            let requested = requested.clone();
            tokio::spawn(async move { client.fetch_pre_keys(&requested, None).await })
        };
        let iq = decode_sent_iq(&transport, 0).await;
        let node = iq.get();
        let users: Vec<_> = node
            .get_optional_child("key")
            .unwrap()
            .children()
            .unwrap()
            .iter()
            .map(|user| user.attrs().optional_jid("jid").unwrap())
            .collect();
        assert_eq!(
            users,
            vec![hosted.clone(), ordinary.clone(), primary.clone()]
        );
        let id = node.attrs().optional_string("id").unwrap().into_owned();
        let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        let make_bundle = |key: &KeyPair| {
            let mut rng = rand::make_rng::<rand::rngs::StdRng>();
            let signed = KeyPair::generate(&mut rng);
            PreKeyBundle::new(
                1,
                0u32.into(),
                None,
                1u32.into(),
                signed.public_key,
                key.private_key
                    .calculate_signature(&signed.public_key.serialize(), &mut rng)
                    .unwrap()
                    .to_vec(),
                IdentityKey::new(key.public_key),
            )
            .unwrap()
        };
        let mut replies = Vec::new();
        for jid in &requested {
            let device = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
            let certificate = waproto::codec::adv_signed_device_identity_to_vec(
                &wacore::adv::test_util::signed_identity(
                    &account,
                    &device,
                    b"\x18\x07",
                    &[6, 0],
                    Some(if jid == &hosted { &[6, 6] } else { &[6, 1] }),
                    false,
                ),
            );
            replies.push(
                PreKeyBundleUserNode::from_bundle(
                    jid.clone(),
                    &make_bundle(&device),
                    Some(crate::DeviceIdentityBytes::from_vec(certificate)),
                )
                .unwrap()
                .into_node(),
            );
        }
        replies.push(
            PreKeyBundleUserNode::from_bundle(primary.clone(), &make_bundle(&account), None)
                .unwrap()
                .into_node(),
        );
        client
            .process_node(node_to_owned_ref(
                &NodeBuilder::new("iq")
                    .attr("id", id)
                    .attr("type", "result")
                    .children([NodeBuilder::new("list").children(replies).build()])
                    .build(),
            ))
            .await;
        let result = fetch.await.unwrap().unwrap();
        assert_eq!(
            result.bundles.len(),
            2,
            "bootstrap primary is not an unsolicited result"
        );
        for jid in requested {
            assert_eq!(
                result
                    .bundles
                    .get(&jid)
                    .unwrap()
                    .account_identity()
                    .unwrap()
                    .public_key()
                    .public_key_bytes(),
                account.public_key.public_key_bytes()
            );
        }
        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend
                .load_identity(primary.to_protocol_address().as_str())
                .await
                .unwrap(),
            Some(IdentityKeyBytes::from_bytes(
                *account.public_key.public_key_bytes()
            ))
        );
        assert!(
            backend
                .load_identity(hosted.with_device(0).to_protocol_address().as_str())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(transport.sent_count(), 1);
        client.signal_shutdown_sync();
    }
}

/// Wait for a second owner of the registered flight before exercising cancellation or shared results.
async fn wait_for_joiner(client: &Client) {
    poll_until("another caller to join the ADV flight", || {
        client
            .adv_bootstrap()
            .flights
            .lock()
            .unwrap()
            .values()
            .any(|flight| Arc::strong_count(flight) > 2)
    })
    .await;
}

/// Trust conflicts stay downcastable through sharing; storage errors retain their original source chain.
#[test]
fn shared_adv_bootstrap_preserves_typed_conflicts_and_other_error_sources() {
    use crate::error::ErrorChainExt;
    use crate::usync::DeviceListIdentityConflict as Conflict;
    for conflict in [Conflict::Alias, Conflict::Primary, Conflict::Bootstrap] {
        let message = conflict.to_string();
        let shared = Arc::new(AdvBootstrapError::Conflict(conflict));
        for _ in 0..2 {
            let error = shared_adv_bootstrap_error(shared.clone());
            assert!(matches!(error, AdvBootstrapError::Conflict(c) if c == conflict));
            assert_eq!(error.to_string(), message);
        }
    }
    let shared = Arc::new(AdvBootstrapError::Cached(
        CachedAdvIdentityError::InvalidStored,
    ));
    let error = shared_adv_bootstrap_error(shared);
    assert!(!matches!(error, AdvBootstrapError::Conflict(_)));
    assert!(
        error
            .sources()
            .any(|source| source.is::<CachedAdvIdentityError>())
    );
}

/// An alias losing reciprocity during an IQ must produce the same typed rejection for both callers.
#[tokio::test]
async fn adv_bootstrap_alias_conflict_remains_typed_for_leader_and_joiner() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::pn("12025550191");
    let lid = Jid::lid("100000000000191");
    let leader = request(&client, primary.with_device(7));
    let iq = decode_sent_iq(&transport, 0).await;
    let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
    let joiner = request(&client, primary.with_device(9));
    wait_for_joiner(&client).await;
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::new(
            lid.user.to_string(),
            primary.user.to_string(),
            crate::lid_pn_cache::LearningSource::Usync,
        ))
        .await;
    client.lid_pn_cache.evict_reverse_for_tests(&lid.user).await;
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    answer(&client, &id, &primary, &account, true).await;
    for caller in [leader, joiner] {
        let error = caller.await.unwrap().unwrap_err();
        assert!(matches!(
            error,
            AdvBootstrapError::Conflict(crate::usync::DeviceListIdentityConflict::Alias)
        ));
    }
    assert_eq!(transport.sent_count(), 1);
    assert!(
        client
            .cached_adv_account_identity(&primary)
            .await
            .unwrap()
            .is_none()
    );
    client.signal_shutdown_sync();
}

/// Deliver a signed primary bundle through the IQ correlator, optionally corrupting its signature.
async fn answer(client: &Arc<Client>, id: &str, primary: &Jid, account: &KeyPair, valid: bool) {
    let mut rng = rand::make_rng::<rand::rngs::StdRng>();
    let signed = KeyPair::generate(&mut rng);
    let mut signature = account
        .private_key
        .calculate_signature(&signed.public_key.serialize(), &mut rng)
        .unwrap()
        .to_vec();
    if !valid {
        signature[0] ^= 1;
    }
    let bundle = PreKeyBundle::new(
        1,
        0u32.into(),
        None,
        1u32.into(),
        signed.public_key,
        signature,
        IdentityKey::new(account.public_key),
    )
    .unwrap();
    // The identity query carries no signature; a refused user is the failure.
    let user = if valid {
        PreKeyBundleUserNode::from_bundle(primary.clone(), &bundle, None)
            .unwrap()
            .into_node()
    } else {
        NodeBuilder::new("user")
            .attr("jid", primary)
            .children([NodeBuilder::new("error")
                .attr("code", "404")
                .attr("text", "item-not-found")
                .build()])
            .build()
    };
    // Exercise the actual IQ correlator, not direct waiter completion.
    client
        .process_node(node_to_owned_ref(
            &NodeBuilder::new("iq")
                .attr("id", id)
                .attr("type", "result")
                .children([NodeBuilder::new("list").children([user]).build()])
                .build(),
        ))
        .await;
}

/// Answer the identity-query fallback a refused bundle fetch spends, refusing it too.
async fn answer_fallback_refusal(
    client: &Arc<Client>,
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    primary: &Jid,
) {
    let fallback = decode_sent_iq(transport, 1).await;
    let id = fallback
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    answer(client, &id, primary, &account, false).await;
}

/// Answer an IQ with a whole-request 400 refusal.
async fn answer_whole_iq_refusal(client: &Arc<Client>, id: &str) {
    client
        .process_node(node_to_owned_ref(
            &NodeBuilder::new("iq")
                .attr("id", id)
                .attr("type", "error")
                .attr("from", "s.whatsapp.net")
                .children([NodeBuilder::new("error")
                    .attr("code", "400")
                    .attr("text", "bad-request")
                    .build()])
                .build(),
        ))
        .await;
}

fn request_jid(iq: &Arc<wacore_binary::OwnedNodeRef>, child: &str) -> Jid {
    iq.get()
        .get_optional_child(child)
        .unwrap_or_else(|| panic!("IQ should carry a <{child}> request"))
        .get_optional_child("user")
        .unwrap()
        .attrs()
        .optional_jid("jid")
        .unwrap()
}

async fn seed_lid_alias(client: &Arc<Client>, pn: &Jid, lid: &Jid) {
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::new(
            lid.user.to_string(),
            pn.user.to_string(),
            crate::lid_pn_cache::LearningSource::Usync,
        ))
        .await;
}

/// Concurrent callers share both success and a per-user refusal without refetching per caller.
async fn refuse_group_lookup(
    client: &Arc<Client>,
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    primary: &Jid,
    learn_alias: Option<&Jid>,
) {
    let first = transport.sent_count();
    let (result, ()) = tokio::join!(
        client.ensure_adv_account_identity_for_refresh(primary, true, None),
        async {
            let bundle = decode_sent_iq(transport, first).await;
            assert_eq!(request_jid(&bundle, "key"), *primary);
            answer_whole_iq_refusal(client, &iq_id(&bundle)).await;
            let identity = decode_sent_iq(transport, first + 1).await;
            assert_eq!(request_jid(&identity, "identity"), *primary);
            if let Some(alias) = learn_alias {
                seed_lid_alias(client, primary, alias).await;
            }
            answer_list(
                client,
                &iq_id(&identity),
                vec![refused_identity_user(primary)],
            )
            .await;
        }
    );
    assert!(result.is_err());
}

#[tokio::test]
async fn group_identity_misses_bound_retained_memory() {
    let (client, _) = create_iq_test_client().await;
    let registry = client.adv_bootstrap();
    let empty = registry.retained_bytes();
    let miss = GroupIdentityMiss {
        generation: 0,
        primary_epoch: 0,
        mapping_epoch: 0,
        topology_generation: 0,
        answered_absent: true,
    };
    for index in 0..2 * GROUP_IDENTITY_MISS_CAPACITY {
        client.remember_group_identity_miss(&Jid::lid(format!("10000000000{index:04}")), miss);
    }
    let retained = registry.retained_bytes();
    assert!(retained > empty);
    assert_eq!(
        registry.group_misses.get().unwrap().entry_count(),
        GROUP_IDENTITY_MISS_CAPACITY
    );
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn group_identity_miss_excludes_backoff_throttling_and_faults() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::lid("100000000000417");
    for code in ["400", "429", "503"] {
        let first = transport.sent_count();
        let (result, ()) = tokio::join!(
            client.ensure_adv_account_identity_for_refresh(&primary, true, None),
            async {
                let bundle = decode_sent_iq(&transport, first).await;
                answer_whole_iq_refusal(&client, &iq_id(&bundle)).await;
                let identity = decode_sent_iq(&transport, first + 1).await;
                let mut error = NodeBuilder::new("error").attr("code", code);
                if code == "400" {
                    error = error.attr("backoff", "30");
                }
                crate::test_utils::answer_iq(
                    &client,
                    &iq_id(&identity),
                    &NodeBuilder::new("iq")
                        .attr("type", "error")
                        .children([error.build()])
                        .build(),
                )
                .await;
            }
        );
        assert!(result.is_err());
        assert!(client.adv_bootstrap().group_misses.get().is_none());
    }
    assert_eq!(transport.sent_count(), 6);
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn group_identity_miss_yields_to_parked_and_stored_keys() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::lid("100000000000411");
    refuse_group_lookup(&client, &transport, &primary, None).await;
    let generation = client.connection_generation.load(Ordering::Acquire);
    assert!(
        client
            .group_identity_missing(&primary, generation, false)
            .await
    );
    let key = IdentityKeyBytes::from_bytes(
        *crate::test_utils::adv_test_account()
            .public_key
            .public_key_bytes(),
    );
    client.adv_bootstrap().park_identity_keys(
        client.signal_cache.identity_continuity.primary_snapshot(),
        generation,
        client.runtime.monotonic_time(),
        [(primary.clone(), key)],
    );
    for _ in 0..2 {
        assert_eq!(
            client
                .ensure_adv_account_identity_for_refresh(&primary, true, None)
                .await
                .unwrap(),
            key
        );
    }
    assert_eq!(transport.sent_count(), 2);
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn group_identity_miss_does_not_block_an_ordinary_bootstrap() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::lid("100000000000412");
    refuse_group_lookup(&client, &transport, &primary, None).await;
    let leader = request(&client, primary.with_device(7));
    let bundle = decode_sent_iq(&transport, 2).await;
    assert_eq!(request_jid(&bundle, "key"), primary);
    let account = crate::test_utils::adv_test_account();
    answer(&client, &iq_id(&bundle), &primary, account, true).await;
    assert_eq!(
        leader.await.unwrap().unwrap(),
        IdentityKeyBytes::from_bytes(*account.public_key.public_key_bytes())
    );
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn group_identity_miss_cannot_cover_an_alias_learned_during_the_query() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::pn("12025550413");
    let lid = Jid::lid("100000000000413");
    refuse_group_lookup(&client, &transport, &primary, Some(&lid)).await;
    let account = crate::test_utils::adv_test_account();
    let (result, ()) = tokio::join!(
        client.ensure_adv_account_identity_for_refresh(&primary, true, None),
        async {
            let bundle = decode_sent_iq(&transport, 2).await;
            answer_whole_iq_refusal(&client, &iq_id(&bundle)).await;
            let alias = decode_sent_iq(&transport, 3).await;
            assert_eq!(request_jid(&alias, "identity"), lid);
            answer_list(&client, &iq_id(&alias), vec![identity_user(&lid, account)]).await;
        }
    );
    assert_eq!(
        result.unwrap(),
        IdentityKeyBytes::from_bytes(*account.public_key.public_key_bytes())
    );
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn group_identity_miss_tracks_only_the_same_account_and_connection() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::lid("100000000000414");
    let generation = client.connection_generation.load(Ordering::Acquire);
    refuse_group_lookup(&client, &transport, &primary, None).await;
    let continuity = &client.signal_cache.identity_continuity;
    drop(continuity.changing_primary(["100000000000415"]));
    assert!(
        client
            .group_identity_missing(&primary, generation, false)
            .await
    );
    assert!(
        !client
            .group_identity_missing(&primary, generation + 1, false)
            .await
    );
    drop(continuity.changing_primary([primary.user.as_str()]));
    refuse_group_lookup(&client, &transport, &primary, None).await;
    assert_eq!(transport.sent_count(), 4);
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn group_identity_miss_waits_for_a_primary_install_in_progress() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::lid("100000000000429");
    refuse_group_lookup(&client, &transport, &primary, None).await;
    let key = IdentityKeyBytes::from_bytes(
        *crate::test_utils::adv_test_account()
            .public_key
            .public_key_bytes(),
    );
    let address = primary.to_protocol_address();
    let lock = client.session_lock_for(address.as_str()).await;
    let guard = lock.lock().await;
    let lookup = client.ensure_adv_account_identity_for_refresh(&primary, true, None);
    tokio::pin!(lookup);
    assert!(futures::poll!(&mut lookup).is_pending());
    client
        .signal_cache
        .persist_identity_if_absent_or_equal(&address, key, &*client.persistence_manager.backend())
        .await
        .unwrap();
    drop(guard);
    assert_eq!(lookup.await.unwrap(), key);
    assert_eq!(transport.sent_count(), 2);
    client.signal_shutdown_sync();
}

/// What lands while the batch absent check is parked reading B, after A
/// has already passed. A primary forget removes A's verdict and records
/// the topology touch without taking the session or mapping guards the
/// check holds, exactly like a device notification.
#[derive(Clone, Copy)]
enum AbsentBatchTouch {
    None,
    PrimaryForget,
    AliasTouch,
    UnrelatedForget,
}

/// Seed answered-absent verdicts for A (PN with a known LID alias) and
/// B at the current epochs, then run one batch check parked inside
/// B's identity read. The read gate announces A, its alias, and B in
/// order; the first two are released so A passes before the touch.
async fn absent_batch_decision(touch: AbsentBatchTouch) -> bool {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    use std::sync::atomic::{AtomicBool, Ordering};
    let gate_enabled = Arc::new(AtomicBool::new(false));
    let (mut probe, _) = ProbeBackend::new();
    let (entered_tx, entered_rx) = async_channel::unbounded();
    let (release_tx, release_rx) = async_channel::unbounded();
    probe.gate_method = "load_identity";
    probe.gate_enabled = Some(gate_enabled.clone());
    probe.entered = Some(entered_tx);
    probe.gate = Some(release_rx);
    let (client, _transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let a_pn = Jid::pn("12025550711");
    let a_lid = Jid::lid("100000000000711");
    let b_pn = Jid::pn("12025550712");
    let unrelated = Jid::pn("12025550713");
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::new(
            a_lid.user.as_str(),
            a_pn.user.as_str(),
            crate::lid_pn_cache::LearningSource::DeviceNotification,
        ))
        .await;
    let generation = client.connection_generation.load(Ordering::Acquire);
    let miss = GroupIdentityMiss {
        generation,
        primary_epoch: client
            .signal_cache
            .identity_continuity
            .primary_snapshot()
            .unwrap(),
        mapping_epoch: client.lid_pn_cache.identity_continuity.snapshot().unwrap(),
        topology_generation: client.device_topology.current(),
        answered_absent: true,
    };
    client.remember_group_identity_miss(&a_pn, miss);
    client.remember_group_identity_miss(&b_pn, miss);
    let users = vec![a_pn.clone(), b_pn.clone()];
    gate_enabled.store(true, Ordering::Release);
    let victim = tokio::spawn({
        let running = client.clone();
        let users = users.clone();
        let shutdown = running.connection_shutdown_signal();
        async move {
            running
                .group_absent_confirmed(&users, generation, &shutdown)
                .await
        }
    });
    // A speaks first, then its alias, then B. Release A and its alias
    // so A passes its per-member check, then hold B parked.
    for _ in 0..2 {
        tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("identity read must reach the gate")
            .expect("gate channel open");
        release_tx.send(()).await.unwrap();
    }
    tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
        .await
        .expect("B's identity read must reach the gate")
        .expect("gate channel open");
    match touch {
        AbsentBatchTouch::None => {}
        AbsentBatchTouch::PrimaryForget => {
            client
                .forget_group_identity_misses_for(&a_pn, Some(&a_lid))
                .await;
        }
        AbsentBatchTouch::AliasTouch => {
            client.device_topology.record([a_lid.user.as_str()]);
        }
        AbsentBatchTouch::UnrelatedForget => {
            client
                .forget_group_identity_misses_for(&unrelated, None)
                .await;
        }
    }
    release_tx.send(()).await.unwrap();
    let decision = tokio::time::timeout(Duration::from_secs(5), victim)
        .await
        .expect("batch check must finish once B's read is released")
        .unwrap();
    client.signal_shutdown_sync();
    decision
}

#[tokio::test]
async fn absent_batch_without_touch_still_skips_the_fetch() {
    assert!(absent_batch_decision(AbsentBatchTouch::None).await);
}

#[tokio::test]
async fn absent_batch_forgetting_an_earlier_member_forces_the_fetch() {
    assert!(
        !absent_batch_decision(AbsentBatchTouch::PrimaryForget).await,
        "a forget landing after A passed must invalidate the whole batch"
    );
}

#[tokio::test]
async fn absent_batch_touching_an_earlier_alias_forces_the_fetch() {
    assert!(
        !absent_batch_decision(AbsentBatchTouch::AliasTouch).await,
        "a topology touch on A's alias must invalidate the whole batch"
    );
}

#[tokio::test]
async fn absent_batch_unrelated_touch_keeps_the_skip() {
    assert!(
        absent_batch_decision(AbsentBatchTouch::UnrelatedForget).await,
        "a touch on an unrelated user must not invalidate the batch"
    );
}

#[cfg(feature = "instance-clock")]
#[tokio::test]
async fn group_identity_miss_evicts_expired_entries_before_a_fresh_one() {
    let clock = Arc::new(crate::VirtualClock::new(1000, wacore::time::Instant::ZERO).unwrap());
    let (client, _) = crate::test_utils::create_iq_test_client_with_runtime(
        Arc::new(wacore::store::InMemoryBackend::new().with_clock(clock.clone())),
        Arc::new(crate::ClockedRuntime::new(
            Arc::new(crate::TokioRuntime),
            clock.clone(),
        )),
    )
    .await;
    let miss = GroupIdentityMiss {
        generation: 0,
        primary_epoch: 0,
        mapping_epoch: 0,
        topology_generation: 0,
        answered_absent: true,
    };
    let old = Jid::lid("100000000000430");
    let fresh = Jid::lid("100000000000431");
    let cache = client.adv_bootstrap().group_misses.get_or_init(|| {
        Box::new(
            GroupIdentityMisses::new(2, Some(GROUP_IDENTITY_MISS_TTL)).on_runtime(&client.runtime),
        )
    });
    client.remember_group_identity_miss(&old, miss);
    clock
        .advance(GROUP_IDENTITY_MISS_TTL - Duration::from_secs(1))
        .unwrap();
    assert!(cache.get(&old).is_some());
    client.remember_group_identity_miss(&fresh, miss);
    clock.advance(Duration::from_secs(2)).unwrap();
    client.remember_group_identity_miss(&Jid::lid("100000000000432"), miss);
    assert!(cache.get(&fresh).is_some());
    assert_eq!(cache.entry_count(), 2);
}

#[cfg(feature = "instance-clock")]
#[tokio::test]
async fn group_identity_miss_expires_on_the_client_clock_without_sliding() {
    let clock = Arc::new(crate::VirtualClock::new(1000, wacore::time::Instant::ZERO).unwrap());
    let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime(
        Arc::new(wacore::store::InMemoryBackend::new().with_clock(clock.clone())),
        Arc::new(crate::ClockedRuntime::new(
            Arc::new(crate::TokioRuntime),
            clock.clone(),
        )),
    )
    .await;
    let primary = Jid::lid("100000000000416");
    refuse_group_lookup(&client, &transport, &primary, None).await;
    clock
        .advance(GROUP_IDENTITY_MISS_TTL - Duration::from_secs(1))
        .unwrap();
    let generation = client.connection_generation.load(Ordering::Acquire);
    assert!(
        client
            .group_identity_missing(&primary, generation, false)
            .await
    );
    clock.advance(Duration::from_secs(1)).unwrap();
    refuse_group_lookup(&client, &transport, &primary, None).await;
    assert_eq!(transport.sent_count(), 4);
    client.signal_shutdown_sync();
}

/// A refusal spends one shared identity-query fallback.
#[tokio::test]
async fn adv_bootstrap_shares_success_and_refusal_without_refetching() {
    for valid in [true, false] {
        let (client, transport) = create_iq_test_client().await;
        let primary = Jid::pn("12025550170");
        let leader = request(&client, primary.with_device(7));
        let iq = decode_sent_iq(&transport, 0).await;
        let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
        let joined = request(&client, primary.with_device(9));
        wait_for_joiner(&client).await;
        let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        answer(&client, &id, &primary, &account, valid).await;
        if !valid {
            answer_fallback_refusal(&client, &transport, &primary).await;
        }
        let first = leader.await.unwrap();
        let second = joined.await.unwrap();
        assert_eq!(first.is_ok(), valid);
        assert_eq!(second.is_ok(), valid);
        if valid {
            assert_eq!(first.unwrap(), second.unwrap());
        }
        assert_eq!(transport.sent_count(), if valid { 1 } else { 2 });
        let persisted = client
            .persistence_manager
            .backend()
            .load_identity(primary.to_protocol_address().as_str())
            .await
            .unwrap();
        assert_eq!(persisted.is_some(), valid);
        assert!(client.adv_bootstrap().flights.lock().unwrap().is_empty());
        assert!(client.response_waiters_guard().is_empty());
        client.signal_shutdown_sync();
    }
}

/// A shared IQ timeout must release the flight and every query admission slot.
#[tokio::test(start_paused = true)]
async fn adv_bootstrap_shares_timeout_and_releases_all_admission() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::pn("12025550171");
    let leader = request(&client, primary.with_device(7));
    let _iq = decode_sent_iq(&transport, 0).await;
    let joined = request(&client, primary.with_device(9));
    wait_for_joiner(&client).await;
    tokio::time::advance(Duration::from_secs(76)).await;
    assert!(leader.await.unwrap().is_err());
    assert!(joined.await.unwrap().is_err());
    assert_eq!(transport.sent_count(), 1);
    assert!(client.adv_bootstrap().flights.lock().unwrap().is_empty());
    assert!(client.response_waiters_guard().is_empty());
    assert!(
        client
            .cached_adv_account_identity(&primary)
            .await
            .unwrap()
            .is_none()
    );
    client.signal_shutdown_sync();
}

/// At most eight cold IQs may run; cancelling callers releases slots for queued accounts.
#[tokio::test]
async fn adv_bootstrap_caps_queries_and_cancellation_releases_slots() {
    let (client, transport) = create_iq_test_client().await;
    let mut tasks = Vec::new();
    for index in 0..10 {
        tasks.push(request(
            &client,
            Jid::pn_device(format!("1202555{:04}", 110 + index), 7),
        ));
    }
    poll_until("all cold accounts to enter admission", || {
        client.adv_bootstrap().flights.lock().unwrap().len() == 10
    })
    .await;
    poll_until("eight ADV queries to reach the transport", || {
        transport.sent_count() == 8
    })
    .await;
    assert_eq!(client.response_waiters_guard().len(), 8);
    for task in &tasks {
        task.abort();
    }
    for task in tasks {
        assert!(task.await.unwrap_err().is_cancelled());
    }
    assert!(client.adv_bootstrap().flights.lock().unwrap().is_empty());
    assert!(client.response_waiters_guard().is_empty());
    let permits: Vec<_> = (0..8)
        .map(|_| client.adv_bootstrap().queries.try_acquire().unwrap())
        .collect();
    assert!(client.adv_bootstrap().queries.try_acquire().is_none());
    drop(permits);
    client.signal_shutdown_sync();
}

/// A surviving joiner reclaims a result-less flight instead of inheriting its leader's cancellation.
#[tokio::test]
async fn adv_bootstrap_cancelled_leader_allows_valid_joiner_to_take_over() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::pn("12025550172");
    let leader = request(&client, primary.with_device(7));
    let _first = decode_sent_iq(&transport, 0).await;
    let joined = request(&client, primary.with_device(9));
    wait_for_joiner(&client).await;
    leader.abort();
    assert!(leader.await.unwrap_err().is_cancelled());

    let iq = decode_sent_iq(&transport, 1).await;
    let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    answer(&client, &id, &primary, &account, true).await;
    assert_eq!(
        joined.await.unwrap().unwrap(),
        IdentityKeyBytes::from_bytes(*account.public_key.public_key_bytes())
    );
    assert!(client.adv_bootstrap().flights.lock().unwrap().is_empty());
    client.signal_shutdown_sync();
}

/// Delayed IQ results cannot overwrite newer trust or publish into a retired connection.
#[tokio::test]
async fn adv_bootstrap_rechecks_current_trust_and_connection_before_publication() {
    for (retire_connection, fire_shutdown) in [(false, false), (true, false), (false, true)] {
        let (client, transport) = create_iq_test_client().await;
        let primary = Jid::pn("12025550173");
        let address = primary.to_protocol_address();
        let lock = client.session_lock_for(address.as_str()).await;
        let bootstrap = request(&client, primary.with_device(7));
        let iq = decode_sent_iq(&transport, 0).await;
        let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
        let guard = lock.lock().await;
        let baseline = Arc::strong_count(&lock);
        let stale = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        answer(&client, &id, &primary, &stale, true).await;
        wait_for_lock_waiter(&lock, baseline).await;
        let current = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        if fire_shutdown {
            client.notify_connection_shutdown();
        } else if retire_connection {
            client.connection_generation.fetch_add(1, Ordering::AcqRel);
        } else {
            client
                .signal_cache
                .persist_identity_if_absent_or_equal(
                    &address,
                    IdentityKeyBytes::from_bytes(*current.public_key.public_key_bytes()),
                    &*client.persistence_manager.backend(),
                )
                .await
                .unwrap();
        }
        drop(guard);
        let result = bootstrap.await.unwrap();
        let persisted = client
            .persistence_manager
            .backend()
            .load_identity(address.as_str())
            .await
            .unwrap();
        if retire_connection || fire_shutdown {
            assert!(result.is_err());
            assert!(persisted.is_none());
        } else {
            assert_eq!(
                result.unwrap(),
                IdentityKeyBytes::from_bytes(*current.public_key.public_key_bytes())
            );
            assert_eq!(
                persisted,
                Some(IdentityKeyBytes::from_bytes(
                    *current.public_key.public_key_bytes()
                ))
            );
        }
        assert!(client.adv_bootstrap().flights.lock().unwrap().is_empty());
        client.signal_shutdown_sync();
    }
}

/// Caller cancellation cannot release the account fence or drain ticket before backend completion.
#[tokio::test]
async fn adv_bootstrap_owned_writer_keeps_primary_fence_after_caller_cancellation() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;

    for gate_method in ["put_identity", "after:put_identity"] {
        let (mut probe, _) = ProbeBackend::new();
        let (release, gate) = async_channel::unbounded();
        let (entered, arrived) = async_channel::unbounded();
        probe.gate = Some(gate);
        probe.entered = Some(entered);
        probe.gate_method = gate_method;
        let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
        let primary = Jid::pn("12025550174");
        let address = primary.to_protocol_address();
        let lock = client.session_lock_for(address.as_str()).await;
        let bootstrap = request(&client, primary.with_device(7));
        let iq = decode_sent_iq(&transport, 0).await;
        let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
        let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        answer(&client, &id, &primary, &account, true).await;
        tokio::time::timeout(Duration::from_secs(5), arrived.recv())
            .await
            .unwrap()
            .unwrap();
        bootstrap.abort();
        assert!(bootstrap.await.unwrap_err().is_cancelled());
        assert!(client.adv_bootstrap().flights.lock().unwrap().is_empty());
        assert!(
            lock.try_lock().is_none(),
            "the actual writer still owns the account fence"
        );
        assert_eq!(client.inbound_queues().work.pending(), 1);
        release.send(()).await.unwrap();
        poll_until("the owned ADV writer to finish", || {
            client.inbound_queues().work.pending() == 0
        })
        .await;
        assert!(lock.try_lock().is_some());
        assert_eq!(
            client
                .persistence_manager
                .backend()
                .load_identity(address.as_str())
                .await
                .unwrap(),
            Some(IdentityKeyBytes::from_bytes(
                *account.public_key.public_key_bytes()
            ))
        );
        client.signal_shutdown_sync();
    }
}

/// Dropping all callers cannot release storage while the admitted write owns it.
#[tokio::test]
async fn adv_bootstrap_writer_delays_store_release_after_client_drop() {
    use crate::store::release::tests::ProbeBackend;
    use crate::test_utils::create_iq_test_client_with_backend;
    let (mut probe, dropped) = ProbeBackend::new();
    let (release, gate) = async_channel::unbounded();
    let (entered, arrived) = async_channel::unbounded();
    probe.gate = Some(gate);
    probe.entered = Some(entered);
    probe.gate_method = "put_identity";
    let (client, transport) = create_iq_test_client_with_backend(Arc::new(probe)).await;
    let released = client.store_release();
    let primary = Jid::pn("12025550179");
    let bootstrap = request(&client, primary.with_device(7));
    let iq = decode_sent_iq(&transport, 0).await;
    let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    answer(&client, &id, &primary, &account, true).await;
    tokio::time::timeout(Duration::from_secs(5), arrived.recv())
        .await
        .unwrap()
        .unwrap();
    bootstrap.abort();
    assert!(bootstrap.await.unwrap_err().is_cancelled());
    client.signal_shutdown_sync();
    drop(client);
    let mut wait = Box::pin(released.wait());
    assert!(futures::poll!(&mut wait).is_pending());
    assert!(!dropped.load(Ordering::SeqCst));
    release.send(()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .unwrap();
    assert!(dropped.load(Ordering::SeqCst));
}

/// A refused contact is a missing primary; throttling or a server fault stays a lookup failure.
#[tokio::test]
async fn cold_bootstrap_maps_only_refusals_to_a_missing_primary() {
    use crate::error::ErrorChainExt;
    for (code, refusal) in [("404", true), ("429", false), ("500", false)] {
        let (client, transport) = create_iq_test_client().await;
        let primary = Jid::lid("100000000000190");
        let leader = request(&client, primary.with_device(7));
        let iq = decode_sent_iq(&transport, 0).await;
        let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
        client
            .process_node(node_to_owned_ref(
                &NodeBuilder::new("iq")
                    .attr("id", id.as_str())
                    .attr("type", "result")
                    .children([NodeBuilder::new("list")
                        .children([NodeBuilder::new("user")
                            .attr("jid", &primary)
                            .children([NodeBuilder::new("error")
                                .attr("code", code)
                                .attr("text", "test")
                                .build()])
                            .build()])
                        .build()])
                    .build(),
            ))
            .await;
        if refusal {
            answer_fallback_refusal(&client, &transport, &primary).await;
        }
        let error = leader.await.unwrap().unwrap_err();
        assert_eq!(
            error
                .sources()
                .any(|cause| cause.is::<AdvPrimaryBundleError>()),
            refusal,
            "code {code}: {error}"
        );
        assert_eq!(
            error
                .sources()
                .any(|cause| cause.is::<wacore::iq::prekeys::IdentityKeyUserError>()),
            !refusal,
            "code {code}: {error}"
        );
        // Only a refusal spends the identity-query fallback IQ.
        assert_eq!(
            transport.sent_count(),
            if refusal { 2 } else { 1 },
            "code {code}"
        );
        client.signal_shutdown_sync();
    }
}

/// The bootstrap IQ names one contact: a whole-IQ refusal leaves only it out, throttling does not.
#[tokio::test]
async fn cold_bootstrap_treats_a_whole_iq_refusal_as_that_contact_missing() {
    use crate::error::ErrorChainExt;
    for (code, backoff, refusal) in [
        ("400", None, true),
        ("404", None, true),
        ("400", Some("30"), false),
        ("429", None, false),
        ("503", None, false),
    ] {
        let (client, transport) = create_iq_test_client().await;
        let primary = Jid::lid("100000000000191");
        let leader = request(&client, primary.with_device(7));
        let iq = decode_sent_iq(&transport, 0).await;
        let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
        let mut error = NodeBuilder::new("error")
            .attr("code", code)
            .attr("text", "bad-request");
        if let Some(backoff) = backoff {
            error = error.attr("backoff", backoff);
        }
        client
            .process_node(node_to_owned_ref(
                &NodeBuilder::new("iq")
                    .attr("id", id.as_str())
                    .attr("type", "error")
                    .attr("from", "s.whatsapp.net")
                    .children([error.build()])
                    .build(),
            ))
            .await;
        if refusal {
            answer_fallback_refusal(&client, &transport, &primary).await;
        }
        let error = leader.await.unwrap().unwrap_err();
        assert_eq!(
            error
                .sources()
                .any(|cause| cause.is::<AdvPrimaryBundleError>()),
            refusal,
            "code {code} backoff {backoff:?}: {error}"
        );
        // Throttling and faults must not spend the identity-query fallback IQ.
        assert_eq!(
            transport.sent_count(),
            if refusal { 2 } else { 1 },
            "code {code} backoff {backoff:?}"
        );
        client.signal_shutdown_sync();
    }
}

/// A server that refuses the single-primary bundle fetch (the real server
/// since 2026-12-07) still anchors the contact through the identity query.
#[tokio::test]
async fn cold_bootstrap_falls_back_to_the_identity_query_when_bundle_is_refused() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::lid("100000000000192");
    let leader = request(&client, primary.with_device(7));
    let iq = decode_sent_iq(&transport, 0).await;
    let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
    client
        .process_node(node_to_owned_ref(
            &NodeBuilder::new("iq")
                .attr("id", id.as_str())
                .attr("type", "error")
                .attr("from", "s.whatsapp.net")
                .children([NodeBuilder::new("error")
                    .attr("code", "400")
                    .attr("text", "bad-request")
                    .build()])
                .build(),
        ))
        .await;
    let fallback = decode_sent_iq(&transport, 1).await;
    let fallback_id = fallback
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    answer(&client, &fallback_id, &primary, &account, true).await;
    let key = leader.await.unwrap().unwrap();
    assert_eq!(key.as_bytes(), account.public_key.public_key_bytes());
    assert_eq!(
        client.cached_adv_account_identity(&primary).await.unwrap(),
        Some(key)
    );
    assert_eq!(transport.sent_count(), 2);
    client.signal_shutdown_sync();
}

/// The server refuses both single-contact IQs under a phone-number JID and
/// accepts the same account under its LID. A cold phone-number primary with
/// a reciprocal LID alias bootstraps through the alias and persists warm.
#[tokio::test]
async fn cold_pn_bootstrap_uses_trusted_lid_alias_when_phone_number_queries_are_refused() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::pn("12025550197");
    let lid = Jid::lid("100000000000197");
    seed_lid_alias(&client, &primary, &lid).await;
    let leader = request(&client, primary.with_device(7));
    let bundle = decode_sent_iq(&transport, 0).await;
    assert_eq!(request_jid(&bundle, "key"), primary);
    answer_whole_iq_refusal(&client, &iq_id(&bundle)).await;

    let alias_identity = decode_sent_iq(&transport, 1).await;
    assert!(
        alias_identity
            .get()
            .get_optional_child("identity")
            .is_some()
    );
    assert_eq!(request_jid(&alias_identity, "identity"), lid);
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    answer(&client, &iq_id(&alias_identity), &lid, &account, true).await;

    let key = leader.await.unwrap().unwrap();
    assert_eq!(key.as_bytes(), account.public_key.public_key_bytes());
    assert_eq!(
        client.cached_adv_account_identity(&primary).await.unwrap(),
        Some(key)
    );
    let backend = client.persistence_manager.backend();
    assert_eq!(
        backend
            .load_identity(primary.to_protocol_address().as_str())
            .await
            .unwrap(),
        Some(key)
    );
    // Warm now. A later cold-looking lookup reads the persisted anchor and
    // spends no further IQ under either namespace.
    assert_eq!(
        client
            .ensure_adv_account_identity(&primary.with_device(9))
            .await
            .unwrap(),
        key
    );
    assert_eq!(transport.sent_count(), 2);
    assert!(client.adv_bootstrap().flights.lock().unwrap().is_empty());
    client.signal_shutdown_sync();
}

/// A phone-number primary with no known LID keeps the previous verdict.
/// Both phone-number queries are refused and nothing is persisted.
#[tokio::test]
async fn cold_pn_bootstrap_without_a_lid_alias_keeps_the_phone_number_verdict() {
    use crate::error::ErrorChainExt;
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::pn("12025550198");
    let leader = request(&client, primary.with_device(7));
    let bundle = decode_sent_iq(&transport, 0).await;
    assert_eq!(request_jid(&bundle, "key"), primary);
    answer_whole_iq_refusal(&client, &iq_id(&bundle)).await;

    let identity = decode_sent_iq(&transport, 1).await;
    assert_eq!(request_jid(&identity, "identity"), primary);
    answer_whole_iq_refusal(&client, &iq_id(&identity)).await;

    let error = leader.await.unwrap().unwrap_err();
    assert!(
        error
            .sources()
            .any(|cause| cause.is::<AdvPrimaryBundleError>()),
        "{error}"
    );
    assert_eq!(transport.sent_count(), 2);
    assert!(
        client
            .cached_adv_account_identity(&primary)
            .await
            .unwrap()
            .is_none()
    );
    client.signal_shutdown_sync();
}

/// One-way mapping state names no verified account. The LID is not queried
/// at all and the phone-number identity query carries the verdict.
#[tokio::test]
async fn cold_pn_bootstrap_never_queries_a_nonreciprocal_lid_alias() {
    use crate::error::ErrorChainExt;
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::pn("12025550199");
    let lid = Jid::lid("100000000000199");
    seed_lid_alias(&client, &primary, &lid).await;
    client.lid_pn_cache.evict_reverse_for_tests(&lid.user).await;
    let leader = request(&client, primary.with_device(7));
    let bundle = decode_sent_iq(&transport, 0).await;
    assert_eq!(request_jid(&bundle, "key"), primary);
    answer_whole_iq_refusal(&client, &iq_id(&bundle)).await;

    let identity = decode_sent_iq(&transport, 1).await;
    assert_eq!(request_jid(&identity, "identity"), primary);
    answer_whole_iq_refusal(&client, &iq_id(&identity)).await;

    let error = leader.await.unwrap().unwrap_err();
    assert!(
        error
            .sources()
            .any(|cause| cause.is::<AdvPrimaryBundleError>()),
        "{error}"
    );
    assert_eq!(transport.sent_count(), 2);
    assert!(
        client
            .cached_adv_account_identity(&primary)
            .await
            .unwrap()
            .is_none()
    );
    client.signal_shutdown_sync();
}

/// When the LID alias refuses too, the phone-number identity query remains
/// the last resort and its answer anchors the account.
#[tokio::test]
async fn cold_pn_bootstrap_falls_back_to_the_phone_identity_when_the_lid_alias_refuses() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::pn("12025550200");
    let lid = Jid::lid("100000000000200");
    seed_lid_alias(&client, &primary, &lid).await;
    let leader = request(&client, primary.with_device(7));
    let bundle = decode_sent_iq(&transport, 0).await;
    answer_whole_iq_refusal(&client, &iq_id(&bundle)).await;

    let alias_identity = decode_sent_iq(&transport, 1).await;
    assert_eq!(request_jid(&alias_identity, "identity"), lid);
    let refused = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    answer(&client, &iq_id(&alias_identity), &lid, &refused, false).await;

    let identity = decode_sent_iq(&transport, 2).await;
    assert_eq!(request_jid(&identity, "identity"), primary);
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    answer(&client, &iq_id(&identity), &primary, &account, true).await;

    let key = leader.await.unwrap().unwrap();
    assert_eq!(key.as_bytes(), account.public_key.public_key_bytes());
    assert_eq!(
        client.cached_adv_account_identity(&primary).await.unwrap(),
        Some(key)
    );
    assert_eq!(transport.sent_count(), 3);
    client.signal_shutdown_sync();
}

/// A warm phone-number anchor answers before any alias lookup is considered.
#[tokio::test]
async fn warm_pn_identity_short_circuits_the_lid_alias_lookup() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::pn("12025550201");
    let lid = Jid::lid("100000000000201");
    seed_lid_alias(&client, &primary, &lid).await;
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    client
        .signal_cache
        .put_identity(
            &primary.to_protocol_address(),
            account.public_key.public_key_bytes(),
        )
        .await;
    assert_eq!(
        client
            .ensure_adv_account_identity(&primary.with_device(7))
            .await
            .unwrap(),
        IdentityKeyBytes::from_bytes(*account.public_key.public_key_bytes())
    );
    assert_eq!(transport.sent_count(), 0);
    client.signal_shutdown_sync();
}

/// The batch companion path recovers a refused phone-number primary through
/// its LID alias, then keys the companion on the re-fetch.
#[tokio::test]
async fn cold_pn_batch_fetch_recovers_a_refused_primary_through_the_lid_alias() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::pn("12025550202");
    let lid = Jid::lid("100000000000202");
    let companion = primary.with_device(7);
    seed_lid_alias(&client, &primary, &lid).await;
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let device = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let fetch = {
        let client = client.clone();
        let companion = companion.clone();
        tokio::spawn(async move { client.fetch_pre_keys(&[companion], None).await })
    };
    let batch = decode_sent_iq(&transport, 0).await;
    assert!(batch.get().get_optional_child("key").is_some());
    answer_list(
        &client,
        &iq_id(&batch),
        vec![
            companion_user(&account, &device, &companion, false),
            refused_user(&primary, "400"),
        ],
    )
    .await;

    let bundle = decode_sent_iq(&transport, 1).await;
    assert_eq!(request_jid(&bundle, "key"), primary);
    answer_whole_iq_refusal(&client, &iq_id(&bundle)).await;

    let alias_identity = decode_sent_iq(&transport, 2).await;
    assert_eq!(request_jid(&alias_identity, "identity"), lid);
    answer(&client, &iq_id(&alias_identity), &lid, &account, true).await;

    let refetch = decode_sent_iq(&transport, 3).await;
    assert_eq!(request_jid(&refetch, "key"), companion);
    answer_list(
        &client,
        &iq_id(&refetch),
        vec![companion_user(&account, &device, &companion, false)],
    )
    .await;

    let outcome = fetch.await.unwrap().unwrap();
    let bundle = outcome.bundles.get(&companion).expect("companion keyed");
    assert_eq!(
        bundle
            .account_identity()
            .unwrap()
            .public_key()
            .public_key_bytes()
            .as_slice(),
        account.public_key.public_key_bytes().as_slice()
    );
    assert_eq!(
        client.cached_adv_account_identity(&primary).await.unwrap(),
        Some(IdentityKeyBytes::from_bytes(
            *account.public_key.public_key_bytes()
        ))
    );
    assert_eq!(transport.sent_count(), 4);
    client.signal_shutdown_sync();
}

/// A LID companion whose alias is learned while its fetch is in flight,
/// with the primary omitted from the reply, keys on the re-fetch and the
/// recovered anchor lands in the LID slot: a caller whose locks bound no
/// alias for the account validates the bundle against that slot instead
/// of dropping it as unanchored.
#[tokio::test]
async fn cold_lid_batch_fetch_anchors_a_mid_fetch_alias_in_the_lid_slot() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::lid("100000000000207");
    let pn = Jid::pn("12025550207");
    let companion = primary.with_device(7);
    let sibling = primary.with_device(9);
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let device = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let fetch = {
        let client = client.clone();
        let requested = vec![companion.clone(), sibling.clone()];
        tokio::spawn(async move { client.fetch_pre_keys(&requested, None).await })
    };
    let batch = decode_sent_iq(&transport, 0).await;
    // Learned mid-fetch: reciprocal mapping plus the PN slot's key, while
    // the LID slot is still empty.
    seed_lid_alias(&client, &pn, &primary).await;
    client
        .signal_cache
        .put_identity(
            &pn.to_protocol_address(),
            account.public_key.public_key_bytes(),
        )
        .await;
    assert_eq!(
        client.cached_adv_account_identity(&primary).await.unwrap(),
        None
    );
    answer_list(&client, &iq_id(&batch), vec![]).await;

    // Both companions re-fetch: remembering the anchor for the first must
    // not make the sibling read the filled slot as a reason to skip.
    let refetch = decode_sent_iq(&transport, 1).await;
    let refetched: Vec<_> = refetch
        .get()
        .get_optional_child("key")
        .unwrap()
        .children()
        .unwrap()
        .iter()
        .map(|user| user.attrs().optional_jid("jid").unwrap())
        .collect();
    assert_eq!(refetched.len(), 2);
    assert!(refetched.contains(&companion) && refetched.contains(&sibling));
    answer_list(
        &client,
        &iq_id(&refetch),
        vec![
            companion_user(&account, &device, &companion, false),
            companion_user(&account, &device, &sibling, false),
        ],
    )
    .await;

    let outcome = fetch.await.unwrap().unwrap();
    assert!(outcome.bundles.contains_key(&sibling), "sibling keyed");
    let bundle = outcome.bundles.get(&companion).expect("companion keyed");
    assert_eq!(
        client.cached_adv_account_identity(&primary).await.unwrap(),
        Some(IdentityKeyBytes::from_bytes(
            *account.public_key.public_key_bytes()
        ))
    );
    let bound_no_alias =
        wacore::client::context::SessionLockGuard::with_anchors(vec![(primary.clone(), None)]);
    <Client as wacore::client::context::SendContextResolver>::validate_prekey_account_identity(
        &client,
        &companion,
        bundle,
        &bound_no_alias,
    )
    .await
    .expect("bundle validates against the anchored LID slot");
    assert_eq!(transport.sent_count(), 2);
    client.signal_shutdown_sync();
}

/// A backoff verdict on the LID identity query is throttling, not a refusal.
/// It propagates and spends no phone-number identity IQ.
#[tokio::test]
async fn cold_pn_bootstrap_propagates_a_lid_alias_backoff_verdict() {
    use crate::error::ErrorChainExt;
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::pn("12025550203");
    let lid = Jid::lid("100000000000203");
    seed_lid_alias(&client, &primary, &lid).await;
    let leader = request(&client, primary.with_device(7));
    let bundle = decode_sent_iq(&transport, 0).await;
    answer_whole_iq_refusal(&client, &iq_id(&bundle)).await;

    let alias_identity = decode_sent_iq(&transport, 1).await;
    assert_eq!(request_jid(&alias_identity, "identity"), lid);
    client
        .process_node(node_to_owned_ref(
            &NodeBuilder::new("iq")
                .attr("id", iq_id(&alias_identity).as_str())
                .attr("type", "error")
                .attr("from", "s.whatsapp.net")
                .children([NodeBuilder::new("error")
                    .attr("code", "400")
                    .attr("text", "bad-request")
                    .attr("backoff", "30")
                    .build()])
                .build(),
        ))
        .await;

    let error = leader.await.unwrap().unwrap_err();
    assert!(
        error
            .sources()
            .any(|cause| cause.is::<crate::request::IqError>()),
        "{error}"
    );
    assert_eq!(transport.sent_count(), 2);
    assert!(
        client
            .cached_adv_account_identity(&primary)
            .await
            .unwrap()
            .is_none()
    );
    client.signal_shutdown_sync();
}

/// The mapping moves to a second LID while the first LID identity query is
/// in flight. The superseded answer is rejected at persistence and never
/// anchors the phone-number account. The key cached for the new LID stays
/// untouched trusted state under its own address.
#[tokio::test]
async fn cold_pn_bootstrap_rejects_a_key_whose_lid_alias_moved_during_the_query() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::pn("12025550204");
    let lid = Jid::lid("100000000000204");
    let moved_lid = Jid::lid("100000000000214");
    seed_lid_alias(&client, &primary, &lid).await;
    let leader = request(&client, primary.with_device(7));
    let bundle = decode_sent_iq(&transport, 0).await;
    answer_whole_iq_refusal(&client, &iq_id(&bundle)).await;

    let alias_identity = decode_sent_iq(&transport, 1).await;
    assert_eq!(request_jid(&alias_identity, "identity"), lid);
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    seed_lid_alias(&client, &primary, &moved_lid).await;
    client
        .signal_cache
        .put_identity(
            &moved_lid.to_protocol_address(),
            account.public_key.public_key_bytes(),
        )
        .await;
    answer(&client, &iq_id(&alias_identity), &lid, &account, true).await;

    let error = leader.await.unwrap().unwrap_err();
    assert!(
        matches!(
            error,
            AdvBootstrapError::Conflict(crate::usync::DeviceListIdentityConflict::Bootstrap)
        ),
        "{error}"
    );
    assert_eq!(transport.sent_count(), 2);
    assert!(
        client
            .cached_adv_account_identity(&primary)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        client
            .cached_adv_account_identity(&moved_lid)
            .await
            .unwrap(),
        Some(IdentityKeyBytes::from_bytes(
            *account.public_key.public_key_bytes()
        ))
    );
    client.signal_shutdown_sync();
}

/// The batch path rejects the same superseded alias answer at persistence.
/// The companion stays unkeyed this round and no re-fetch is spent.
#[tokio::test]
async fn cold_pn_batch_fetch_rejects_a_key_whose_lid_alias_moved_during_the_query() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::pn("12025550205");
    let lid = Jid::lid("100000000000205");
    let moved_lid = Jid::lid("100000000000215");
    let companion = primary.with_device(7);
    seed_lid_alias(&client, &primary, &lid).await;
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let device = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let fetch = {
        let client = client.clone();
        let companion = companion.clone();
        tokio::spawn(async move { client.fetch_pre_keys(&[companion], None).await })
    };
    let batch = decode_sent_iq(&transport, 0).await;
    answer_list(
        &client,
        &iq_id(&batch),
        vec![
            companion_user(&account, &device, &companion, false),
            refused_user(&primary, "400"),
        ],
    )
    .await;

    let bundle = decode_sent_iq(&transport, 1).await;
    assert_eq!(request_jid(&bundle, "key"), primary);
    answer_whole_iq_refusal(&client, &iq_id(&bundle)).await;

    let alias_identity = decode_sent_iq(&transport, 2).await;
    assert_eq!(request_jid(&alias_identity, "identity"), lid);
    seed_lid_alias(&client, &primary, &moved_lid).await;
    client
        .signal_cache
        .put_identity(
            &moved_lid.to_protocol_address(),
            account.public_key.public_key_bytes(),
        )
        .await;
    answer(&client, &iq_id(&alias_identity), &lid, &account, true).await;

    let outcome = fetch.await.unwrap().unwrap();
    assert!(
        !outcome.bundles.contains_key(&companion),
        "a superseded alias answer must not key the companion"
    );
    assert_eq!(transport.sent_count(), 3);
    assert!(
        client
            .cached_adv_account_identity(&primary)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        client
            .cached_adv_account_identity(&moved_lid)
            .await
            .unwrap(),
        Some(IdentityKeyBytes::from_bytes(
            *account.public_key.public_key_bytes()
        ))
    );
    client.signal_shutdown_sync();
}

/// A malformed bundle answer reaches the identity fallback through the IQ
/// parser, not just a refusal: no `<list>` at all, and a short `<identity>`.
#[tokio::test]
async fn cold_bootstrap_falls_back_to_the_identity_query_when_bundle_is_malformed() {
    for malformed in ["missing-list", "short-identity"] {
        let (client, transport) = create_iq_test_client().await;
        let primary = Jid::lid("100000000000193");
        let leader = request(&client, primary.with_device(7));
        let iq = decode_sent_iq(&transport, 0).await;
        let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
        let response = NodeBuilder::new("iq")
            .attr("id", id.as_str())
            .attr("type", "result");
        let response = match malformed {
            "missing-list" => response.build(),
            _ => response
                .children([NodeBuilder::new("list")
                    .children([NodeBuilder::new("user")
                        .attr("jid", &primary)
                        .children([NodeBuilder::new("identity").bytes(vec![7; 31]).build()])
                        .build()])
                    .build()])
                .build(),
        };
        client.process_node(node_to_owned_ref(&response)).await;
        let fallback = decode_sent_iq(&transport, 1).await;
        let fallback_id = fallback
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        answer(&client, &fallback_id, &primary, &account, true).await;
        let key = leader.await.unwrap().unwrap();
        assert_eq!(
            key.as_bytes(),
            account.public_key.public_key_bytes(),
            "{malformed}"
        );
        assert_eq!(
            client.cached_adv_account_identity(&primary).await.unwrap(),
            Some(key),
            "{malformed}"
        );
        assert_eq!(transport.sent_count(), 2, "{malformed}");
        client.signal_shutdown_sync();
    }
}

/// A companion bundle whose identity key is `device`, signed accordingly.
fn bundle_for(device: &KeyPair) -> PreKeyBundle {
    let mut rng = rand::make_rng::<rand::rngs::StdRng>();
    let signed = KeyPair::generate(&mut rng);
    PreKeyBundle::new(
        1,
        0u32.into(),
        None,
        1u32.into(),
        signed.public_key,
        device
            .private_key
            .calculate_signature(&signed.public_key.serialize(), &mut rng)
            .unwrap()
            .to_vec(),
        IdentityKey::new(device.public_key),
    )
    .unwrap()
}

/// The `<user>` node for one companion, with a trimmed certificate unless
/// `include_account_key` asks for the in-blob account key.
fn companion_user(
    account: &KeyPair,
    device: &KeyPair,
    companion: &Jid,
    include_account_key: bool,
) -> wacore_binary::Node {
    let certificate = waproto::codec::adv_signed_device_identity_to_vec(
        &wacore::adv::test_util::signed_identity(
            account,
            device,
            b"\x18\x07",
            &[6, 0],
            Some(&[6, 1]),
            include_account_key,
        ),
    );
    PreKeyBundleUserNode::from_bundle(
        companion.clone(),
        &bundle_for(device),
        Some(crate::DeviceIdentityBytes::from_vec(certificate)),
    )
    .unwrap()
    .into_node()
}

fn refused_user(jid: &Jid, code: &str) -> wacore_binary::Node {
    NodeBuilder::new("user")
        .attr("jid", jid)
        .children([NodeBuilder::new("error")
            .attr("code", code)
            .attr("text", "refused")
            .build()])
        .build()
}

async fn answer_list(client: &Arc<Client>, id: &str, users: Vec<wacore_binary::Node>) {
    client
        .process_node(node_to_owned_ref(
            &NodeBuilder::new("iq")
                .attr("id", id)
                .attr("type", "result")
                .children([NodeBuilder::new("list").children(users).build()])
                .build(),
        ))
        .await;
}

fn iq_id(iq: &Arc<wacore_binary::OwnedNodeRef>) -> String {
    iq.get().attrs().optional_string("id").unwrap().into_owned()
}

/// A batch that refuses the primary drops the trimmed companion bundle in
/// the parser; the identity-query recovery anchors a re-fetch that keys it.
#[tokio::test]
async fn cold_batch_fetch_recovers_a_refused_primary_through_the_identity_query() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::lid("100000000000194");
    let companion = primary.with_device(7);
    let sibling = primary.with_device(9);
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let device = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let fetch = {
        let client = client.clone();
        let requested = vec![companion.clone(), sibling.clone()];
        tokio::spawn(async move { client.fetch_pre_keys(&requested, None).await })
    };
    let batch = decode_sent_iq(&transport, 0).await;
    assert!(batch.get().get_optional_child("key").is_some());
    answer_list(
        &client,
        &iq_id(&batch),
        vec![
            refused_user(&companion, "406"),
            refused_user(&primary, "400"),
        ],
    )
    .await;
    let bundle_query = decode_sent_iq(&transport, 1).await;
    assert!(bundle_query.get().get_optional_child("key").is_some());
    answer_list(
        &client,
        &iq_id(&bundle_query),
        vec![refused_user(&primary, "400")],
    )
    .await;
    // A per-user refusal in the single bundle answer spends the identity
    // query, whose answer carries the account key.
    let identity_query = decode_sent_iq(&transport, 2).await;
    assert!(
        identity_query
            .get()
            .get_optional_child("identity")
            .is_some()
    );
    answer(&client, &iq_id(&identity_query), &primary, &account, true).await;
    let refetch = decode_sent_iq(&transport, 3).await;
    let refetched: Vec<_> = refetch
        .get()
        .get_optional_child("key")
        .unwrap()
        .children()
        .unwrap()
        .iter()
        .map(|user| user.attrs().optional_jid("jid").unwrap())
        .collect();
    // The recovered anchor also re-fetches the omitted sibling.
    assert_eq!(refetched, vec![companion.clone(), sibling.clone()]);
    answer_list(
        &client,
        &iq_id(&refetch),
        vec![
            companion_user(&account, &device, &companion, false),
            companion_user(&account, &device, &sibling, false),
        ],
    )
    .await;
    let outcome = fetch.await.unwrap().unwrap();
    let bundle = outcome.bundles.get(&companion).expect("companion keyed");
    assert_eq!(
        bundle
            .account_identity()
            .unwrap()
            .public_key()
            .public_key_bytes()
            .as_slice(),
        account.public_key.public_key_bytes().as_slice()
    );
    assert_eq!(
        client.cached_adv_account_identity(&primary).await.unwrap(),
        Some(IdentityKeyBytes::from_bytes(
            *account.public_key.public_key_bytes()
        ))
    );
    assert!(
        !outcome.rejected.iter().any(|entry| entry.jid == companion),
        "the recovered bundle supersedes the first batch's 406 for the companion"
    );
    assert_eq!(transport.sent_count(), 4);
    client.signal_shutdown_sync();
}

/// The companion re-fetch after primary recovery carries the same
/// `pqsupport` as the first request, so a PQ-capable companion does not
/// silently downgrade to a classic-only bundle.
#[tokio::test]
async fn cold_batch_refetch_preserves_pq_support() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::lid("100000000000196");
    let companion = primary.with_device(7);
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let device = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let fetch = {
        let client = client.clone();
        let companion = companion.clone();
        tokio::spawn(async move { client.fetch_pre_keys_scoped(&[companion], None, true).await })
    };
    let batch = decode_sent_iq(&transport, 0).await;
    assert_eq!(
        batch
            .get()
            .get_optional_child("key")
            .unwrap()
            .attrs()
            .optional_string("pqsupport")
            .as_deref(),
        Some("true")
    );
    answer_list(
        &client,
        &iq_id(&batch),
        vec![
            refused_user(&companion, "406"),
            refused_user(&primary, "400"),
        ],
    )
    .await;
    let bundle_query = decode_sent_iq(&transport, 1).await;
    answer_list(
        &client,
        &iq_id(&bundle_query),
        vec![refused_user(&primary, "400")],
    )
    .await;
    let identity_query = decode_sent_iq(&transport, 2).await;
    answer(&client, &iq_id(&identity_query), &primary, &account, true).await;
    let refetch = decode_sent_iq(&transport, 3).await;
    assert_eq!(
        refetch
            .get()
            .get_optional_child("key")
            .unwrap()
            .attrs()
            .optional_string("pqsupport")
            .as_deref(),
        Some("true"),
        "the companion re-fetch must keep pqsupport"
    );
    answer_list(
        &client,
        &iq_id(&refetch),
        vec![companion_user(&account, &device, &companion, false)],
    )
    .await;
    let outcome = fetch.await.unwrap().unwrap();
    assert!(outcome.bundles.contains_key(&companion));
    assert_eq!(transport.sent_count(), 4);
    client.signal_shutdown_sync();
}

/// A companion whose embedded account key matches the recovered primary
/// stays keyed without a second fetch; a mismatching embedded key would not.
#[tokio::test]
async fn cold_batch_fetch_keeps_companion_when_recovered_primary_matches_embedded_key() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::lid("100000000000195");
    let companion = primary.with_device(7);
    let sibling = primary.with_device(9);
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let device = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let fetch = {
        let client = client.clone();
        let requested = vec![companion.clone(), sibling.clone()];
        tokio::spawn(async move { client.fetch_pre_keys(&requested, None).await })
    };
    let batch = decode_sent_iq(&transport, 0).await;
    answer_list(
        &client,
        &iq_id(&batch),
        vec![
            companion_user(&account, &device, &companion, true),
            refused_user(&primary, "400"),
        ],
    )
    .await;
    let bundle_query = decode_sent_iq(&transport, 1).await;
    assert!(bundle_query.get().get_optional_child("key").is_some());
    answer(&client, &iq_id(&bundle_query), &primary, &account, true).await;
    // The omitted sibling re-fetches under the recovered anchor.
    let refetch = decode_sent_iq(&transport, 2).await;
    answer_list(
        &client,
        &iq_id(&refetch),
        vec![companion_user(&account, &device, &sibling, false)],
    )
    .await;
    let outcome = fetch.await.unwrap().unwrap();
    assert!(outcome.bundles.contains_key(&companion));
    assert!(outcome.bundles.contains_key(&sibling));
    assert_eq!(
        client.cached_adv_account_identity(&primary).await.unwrap(),
        Some(IdentityKeyBytes::from_bytes(
            *account.public_key.public_key_bytes()
        ))
    );
    assert_eq!(transport.sent_count(), 3);
    client.signal_shutdown_sync();
}

/// Recovery of many refused primaries stays within the bootstrap query
/// bound instead of spending one in-flight IQ per primary.
#[tokio::test]
async fn cold_batch_recovery_caps_queries_at_the_bootstrap_bound() {
    let (client, transport) = create_iq_test_client().await;
    let mut accounts = std::collections::HashMap::new();
    let mut devices = std::collections::HashMap::new();
    let mut companions = Vec::new();
    for index in 0..10 {
        let primary = Jid::lid(format!("1000000000002{index:02}"));
        let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        let device = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
        let companion = primary.with_device(7);
        companions.push(companion.clone());
        accounts.insert(primary, account);
        devices.insert(companion, device);
    }
    let fetch = {
        let client = client.clone();
        let requested = companions.clone();
        tokio::spawn(async move { client.fetch_pre_keys(&requested, None).await })
    };
    let batch = decode_sent_iq(&transport, 0).await;
    let mut users = Vec::new();
    for companion in &companions {
        let primary = companion.to_non_ad();
        users.push(companion_user(
            &accounts[&primary],
            &devices[companion],
            companion,
            false,
        ));
        users.push(refused_user(&primary, "400"));
    }
    answer_list(&client, &iq_id(&batch), users).await;
    // Eight recovery bundle queries fly; the ninth primary stays queued.
    poll_until("eight recovery queries in flight", || {
        transport.sent_count() == 9 && client.response_waiters_guard().len() == 8
    })
    .await;
    for index in 1..9 {
        let query = decode_sent_iq(&transport, index).await;
        assert!(query.get().get_optional_child("key").is_some());
        answer_list(
            &client,
            &iq_id(&query),
            vec![refused_user(
                &query
                    .get()
                    .get_optional_child("key")
                    .unwrap()
                    .get_optional_child("user")
                    .unwrap()
                    .attrs()
                    .optional_jid("jid")
                    .unwrap(),
                "400",
            )],
        )
        .await;
    }
    // Each refusal spends its identity query inside the same slot.
    poll_until("eight identity queries in flight", || {
        transport.sent_count() == 17
    })
    .await;
    for index in 9..17 {
        let query = decode_sent_iq(&transport, index).await;
        let primary = query
            .get()
            .get_optional_child("identity")
            .unwrap()
            .get_optional_child("user")
            .unwrap()
            .attrs()
            .optional_jid("jid")
            .unwrap();
        answer(&client, &iq_id(&query), &primary, &accounts[&primary], true).await;
    }
    // Freed slots start the remaining two primaries the same way.
    poll_until("remaining recovery queries", || {
        transport.sent_count() == 19
    })
    .await;
    for index in 17..19 {
        let query = decode_sent_iq(&transport, index).await;
        let primary = query
            .get()
            .get_optional_child("key")
            .unwrap()
            .get_optional_child("user")
            .unwrap()
            .attrs()
            .optional_jid("jid")
            .unwrap();
        answer_list(&client, &iq_id(&query), vec![refused_user(&primary, "400")]).await;
    }
    poll_until("remaining identity queries", || {
        transport.sent_count() == 21
    })
    .await;
    for index in 19..21 {
        let query = decode_sent_iq(&transport, index).await;
        let primary = query
            .get()
            .get_optional_child("identity")
            .unwrap()
            .get_optional_child("user")
            .unwrap()
            .attrs()
            .optional_jid("jid")
            .unwrap();
        answer(&client, &iq_id(&query), &primary, &accounts[&primary], true).await;
    }
    // One re-fetch for every recovered companion, then all ten key.
    let refetch = decode_sent_iq(&transport, 21).await;
    let refetched: Vec<_> = refetch
        .get()
        .get_optional_child("key")
        .unwrap()
        .children()
        .unwrap()
        .iter()
        .map(|user| user.attrs().optional_jid("jid").unwrap())
        .collect();
    assert_eq!(refetched.len(), 10);
    assert!(refetched.iter().all(|jid| companions.contains(jid)));
    let users = companions
        .iter()
        .map(|companion| {
            companion_user(
                &accounts[&companion.to_non_ad()],
                &devices[companion],
                companion,
                false,
            )
        })
        .collect();
    answer_list(&client, &iq_id(&refetch), users).await;
    let outcome = fetch.await.unwrap().unwrap();
    assert_eq!(outcome.bundles.len(), 10);
    for companion in &companions {
        assert!(outcome.bundles.contains_key(companion));
    }
    assert_eq!(transport.sent_count(), 22);
    assert!(client.response_waiters_guard().is_empty());
    client.signal_shutdown_sync();
}

/// A throttling refusal on the primary is not a verdict on the contact:
/// recovery round trips stay unspent and the batch answer stands as-is.
#[tokio::test]
async fn cold_batch_fetch_does_not_recover_a_throttled_primary() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::lid("100000000000196");
    let companion = primary.with_device(7);
    let sibling = primary.with_device(9);
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let device = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let fetch = {
        let client = client.clone();
        let requested = vec![companion.clone(), sibling.clone()];
        tokio::spawn(async move { client.fetch_pre_keys(&requested, None).await })
    };
    let batch = decode_sent_iq(&transport, 0).await;
    answer_list(
        &client,
        &iq_id(&batch),
        vec![
            companion_user(&account, &device, &companion, false),
            refused_user(&primary, "429"),
        ],
    )
    .await;
    let outcome = tokio::time::timeout(Duration::from_secs(5), fetch)
        .await
        .expect("a throttled primary must not spend recovery round trips")
        .unwrap()
        .unwrap();
    assert!(
        !outcome.bundles.contains_key(&companion),
        "without an anchor the companion stays unkeyed this round"
    );
    assert_eq!(transport.sent_count(), 1);
    client.signal_shutdown_sync();
}

fn identity_user(primary: &Jid, account: &KeyPair) -> wacore_binary::Node {
    NodeBuilder::new("user")
        .attr("jid", primary)
        .children([
            NodeBuilder::new("type").bytes([5u8]).build(),
            NodeBuilder::new("identity")
                .bytes(*account.public_key.public_key_bytes())
                .build(),
        ])
        .build()
}

fn refused_identity_user(primary: &Jid) -> wacore_binary::Node {
    NodeBuilder::new("user")
        .attr("jid", primary)
        .children([NodeBuilder::new("error")
            .attr("code", "404")
            .attr("text", "item-not-found")
            .build()])
        .build()
}

/// Cold group members share one batched identity IQ; each per-account
/// bootstrap consumes its parked key with no further IQ at all — no
/// signed-bundle IQ first (the Web path, #2265) and no single identity
/// IQ. Bootstraps run sequentially here, so persisting each member
/// advances the global identity journal before the next member takes
/// its key: an epoch-equality check would discard the rest of the
/// batch, which is the regression this pins.
#[tokio::test]
async fn batched_cold_identity_keys_are_consumed_by_each_bootstrap() {
    let (client, transport) = create_iq_test_client().await;
    let primaries: Vec<Jid> = (0..3)
        .map(|index| Jid::lid(format!("10000000000030{index}")))
        .collect();
    let accounts: Vec<KeyPair> = (0..3)
        .map(|_| KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>()))
        .collect();
    let parking = {
        let client = client.clone();
        let primaries = primaries.clone();
        tokio::spawn(async move { client.park_cold_identity_keys(&primaries).await })
    };
    let batch = decode_sent_iq(&transport, 0).await;
    let asked: Vec<Jid> = batch
        .get()
        .get_optional_child("identity")
        .unwrap()
        .get_children_by_tag("user")
        .map(|user| user.attrs().optional_jid("jid").unwrap())
        .collect();
    assert_eq!(asked, primaries, "one IQ asks for every cold member");
    answer_list(
        &client,
        &iq_id(&batch),
        primaries
            .iter()
            .zip(&accounts)
            .map(|(primary, account)| identity_user(primary, account))
            .collect(),
    )
    .await;
    parking.await.unwrap();

    for (primary, account) in primaries.iter().zip(&accounts) {
        let key = request(&client, primary.with_device(7))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(key.as_bytes(), account.public_key.public_key_bytes());
        assert_eq!(
            client.cached_adv_account_identity(primary).await.unwrap(),
            Some(key)
        );
    }
    assert_eq!(
        transport.sent_count(),
        1,
        "the batch alone: no bundle IQ and no single identity IQ per member"
    );
    client.signal_shutdown_sync();
}

/// A member the batch refused or omitted keeps the single-lookup path,
/// verdict included.
#[tokio::test]
async fn batched_identity_misses_fall_through_to_the_single_lookup() {
    let (client, transport) = create_iq_test_client().await;
    let primaries: Vec<Jid> = (0..3)
        .map(|index| Jid::lid(format!("10000000000031{index}")))
        .collect();
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let parking = {
        let client = client.clone();
        let primaries = primaries.clone();
        tokio::spawn(async move { client.park_cold_identity_keys(&primaries).await })
    };
    let batch = decode_sent_iq(&transport, 0).await;
    // First member answered, second refused per-user, third omitted.
    answer_list(
        &client,
        &iq_id(&batch),
        vec![
            identity_user(&primaries[0], &account),
            refused_identity_user(&primaries[1]),
        ],
    )
    .await;
    parking.await.unwrap();

    for (offset, primary) in primaries[1..].iter().enumerate() {
        let leader = request(&client, primary.with_device(7));
        let bundle = decode_sent_iq(&transport, 1 + offset * 2).await;
        answer_whole_iq_refusal(&client, &iq_id(&bundle)).await;
        let single = decode_sent_iq(&transport, 2 + offset * 2).await;
        assert_eq!(
            request_jid(&single, "identity"),
            *primary,
            "a batch miss spends its own identity IQ"
        );
        answer_list(
            &client,
            &iq_id(&single),
            vec![identity_user(primary, &account)],
        )
        .await;
        assert_eq!(
            leader.await.unwrap().unwrap().as_bytes(),
            account.public_key.public_key_bytes()
        );
    }
    client.signal_shutdown_sync();
}

/// Phone-number members join the batch only under a trusted reciprocal LID
/// alias; without one they are not asked at all.
#[tokio::test]
async fn batched_identity_keys_ask_phone_numbers_only_under_their_lid_alias() {
    let (client, transport) = create_iq_test_client().await;
    let aliased = Jid::pn("12025550320");
    let alias = Jid::lid("100000000000320");
    seed_lid_alias(&client, &aliased, &alias).await;
    let unaliased = Jid::pn("12025550321");
    let lid_member = Jid::lid("100000000000322");
    let parking = {
        let client = client.clone();
        let members = vec![aliased.clone(), unaliased.clone(), lid_member.clone()];
        tokio::spawn(async move { client.park_cold_identity_keys(&members).await })
    };
    let batch = decode_sent_iq(&transport, 0).await;
    let asked: Vec<Jid> = batch
        .get()
        .get_optional_child("identity")
        .unwrap()
        .get_children_by_tag("user")
        .map(|user| user.attrs().optional_jid("jid").unwrap())
        .collect();
    assert_eq!(asked, vec![alias.clone(), lid_member.clone()]);
    answer_whole_iq_refusal(&client, &iq_id(&batch)).await;
    parking.await.unwrap();
    assert_eq!(transport.sent_count(), 1, "a refused batch parks nothing");
    assert!(client.adv_bootstrap().parked.lock().unwrap().is_empty());
    client.signal_shutdown_sync();
}

/// A parked key is single-use, carries the epoch its batch fetched it
/// in, and expires with its TTL. Whether that epoch still covers the
/// account is the per-account check at consumption, not equality here.
#[test]
fn parked_identity_keys_are_single_use_epoch_carrying_and_expiring() {
    let registry = AdvBootstrapRegistry::default();
    let primary = Jid::lid("100000000000330");
    registry.park_identity_keys(
        Some(7),
        3,
        wacore::time::Instant::now(),
        [(primary.clone(), IdentityKeyBytes::from_bytes([1u8; 32]))],
    );
    assert_eq!(
        registry.take_parked_identity_key(&primary, 3, wacore::time::Instant::now()),
        Some((IdentityKeyBytes::from_bytes([1u8; 32]), Some(7)))
    );
    assert_eq!(
        registry.take_parked_identity_key(&primary, 3, wacore::time::Instant::now()),
        None,
        "consumed once"
    );
    registry.park_identity_keys(
        Some(7),
        3,
        wacore::time::Instant::now(),
        [(primary.clone(), IdentityKeyBytes::from_bytes([2u8; 32]))],
    );
    registry
        .parked
        .lock()
        .unwrap()
        .get_mut(&primary)
        .unwrap()
        .expires_at = wacore::time::Instant::ZERO;
    assert_eq!(
        registry.take_parked_identity_key(&primary, 3, wacore::time::Instant::now()),
        None,
        "past the TTL the key is discarded"
    );
    assert_eq!(
        registry.parked_identity_epoch(&primary, 3, wacore::time::Instant::now()),
        None,
        "an expired answer does not cover an overlapping refresh"
    );
    registry.park_identity_keys(
        Some(7),
        3,
        wacore::time::Instant::now(),
        [(primary.clone(), IdentityKeyBytes::from_bytes([3u8; 32]))],
    );
    assert_eq!(
        registry.parked_identity_epoch(&primary, 4, wacore::time::Instant::now()),
        None,
        "an answer from a previous connection does not cover a refresh"
    );
    assert_eq!(
        registry.take_parked_identity_key(&primary, 4, wacore::time::Instant::now()),
        None,
        "nor is it consumed under the new connection"
    );
    assert_eq!(
        registry.take_parked_identity_key(&primary, 3, wacore::time::Instant::now()),
        Some((IdentityKeyBytes::from_bytes([3u8; 32]), Some(7))),
        "a generation-mismatched take leaves the parked key for its own connection"
    );
}

/// A retired refresh scope refuses the identity query before the
/// parked key is consumed, so the entry stays parked for a live
/// caller instead of being spent by work from the dead connection.
#[tokio::test]
async fn retired_scope_does_not_consume_parked_identity_key_in_identity_query() {
    let (client, _transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let primary = Jid::lid("100000000000418");
    let (account, revision) = client.device_sync_account_and_revision();
    assert!(
        client
            .pending_device_sync
            .add_offline(&primary, account.as_ref(), revision, || client
                .device_sync_account_and_revision(),)
    );
    let epoch = client.pending_device_sync.current_epoch_for_test();
    let generation = client.connection_generation.load(Ordering::Acquire);
    let scope = client
        .capture_device_refresh_scope(&account, epoch, revision, generation)
        .expect("live scope captured");
    assert!(scope.is_live(&client));
    let parked_epoch = client.signal_cache.identity_continuity.primary_snapshot();
    client.adv_bootstrap().park_identity_keys(
        parked_epoch,
        generation,
        client.runtime.monotonic_time(),
        [(primary.clone(), IdentityKeyBytes::from_bytes([9u8; 32]))],
    );

    client.advance_generation_for_test(1, Ordering::SeqCst);
    assert!(
        !scope.is_live(&client),
        "generation rotation retires the scope"
    );
    let result = client
        .query_identity_key_only(&primary, None, Some(&scope))
        .await;
    assert!(
        result.is_err(),
        "retired scope refuses before any parked-key fast path"
    );
    assert_eq!(
        client.adv_bootstrap().parked_identity_epoch(
            &primary,
            generation,
            client.runtime.monotonic_time()
        ),
        Some(parked_epoch),
        "the parked key was not consumed by the retired scope"
    );
    client.signal_shutdown_sync();
}

/// A bootstrap whose scope retired before the parked take starts
/// must not consume the replacement connection's parked key: the
/// take compares against the caller's captured scope generation,
/// not the live generation at entry.
#[tokio::test]
async fn retired_scope_generation_does_not_consume_replacement_parked_key() {
    let (client, _transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let primary = Jid::lid("100000000000419");
    let epoch = client.pending_device_sync.current_epoch_for_test();
    let (account, revision) = client.device_sync_account_and_revision();
    let generation = client.connection_generation.load(Ordering::Acquire);
    let scope = client
        .capture_device_refresh_scope(&account, epoch, revision, generation)
        .expect("live scope captured");

    // The connection retires and is replaced before this bootstrap
    // reaches the parked take; the replacement parks its own answer.
    client.advance_generation_for_test(1, Ordering::SeqCst);
    let replacement_generation = client.connection_generation.load(Ordering::Acquire);
    assert_ne!(replacement_generation, generation);
    let parked_epoch = client.signal_cache.identity_continuity.primary_snapshot();
    client.adv_bootstrap().park_identity_keys(
        parked_epoch,
        replacement_generation,
        client.runtime.monotonic_time(),
        [(primary.clone(), IdentityKeyBytes::from_bytes([3u8; 32]))],
    );

    let taken = client
        .take_parked_account_identity(&primary, scope.generation(), Some(&scope))
        .await;
    assert!(
        taken.is_none(),
        "retired scope generation must not match the replacement entry"
    );
    assert_eq!(
        client.adv_bootstrap().parked_identity_epoch(
            &primary,
            replacement_generation,
            client.runtime.monotonic_time()
        ),
        Some(parked_epoch),
        "the replacement key stays parked for its own connection"
    );
    client.signal_shutdown_sync();
}

/// Losing the account binding while the connection generation still
/// matches must not spend the one-shot parked key: the parked take
/// rechecks the full refresh scope before the direct LID take and
/// again after the PN alias resolution, so the next live lookup
/// still finds the entry parked.
#[tokio::test]
async fn scope_binding_loss_does_not_consume_parked_identity_key() {
    let (client, _transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let pn = Jid::pn("12025550420");
    let lid = Jid::lid("100000000000420");
    let lid_direct = Jid::lid("100000000000421");
    let (account, revision) = client.device_sync_account_and_revision();
    assert!(
        client
            .pending_device_sync
            .add_offline(&pn, account.as_ref(), revision, || {
                client.device_sync_account_and_revision()
            })
    );
    let epoch = client.pending_device_sync.current_epoch_for_test();
    let generation = client.connection_generation.load(Ordering::Acquire);
    let scope = client
        .capture_device_refresh_scope(&account, epoch, revision, generation)
        .expect("live scope captured");
    seed_lid_alias(&client, &pn, &lid).await;
    let parked_epoch = client.signal_cache.identity_continuity.primary_snapshot();
    client.adv_bootstrap().park_identity_keys(
        parked_epoch,
        generation,
        client.runtime.monotonic_time(),
        [
            (lid.clone(), IdentityKeyBytes::from_bytes([4; 32])),
            (lid_direct.clone(), IdentityKeyBytes::from_bytes([5; 32])),
        ],
    );
    assert!(scope.is_live(&client), "scope starts live");

    // The account binding moves underneath the scope while the
    // connection generation stays put.
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(Jid::pn("12025550421"))))
        .await;
    assert!(
        !scope.is_live(&client),
        "account rebinding retires the scope"
    );
    assert_eq!(
        client.connection_generation.load(Ordering::Acquire),
        scope.generation(),
        "only the binding was lost, not the generation"
    );

    let taken = client
        .take_parked_account_identity(&pn, scope.generation(), Some(&scope))
        .await;
    assert!(
        taken.is_none(),
        "binding loss after alias resolution must refuse the PN take"
    );
    assert_eq!(
        client.adv_bootstrap().parked_identity_epoch(
            &lid,
            generation,
            client.runtime.monotonic_time()
        ),
        Some(parked_epoch),
        "the alias parked key remains for the next live lookup"
    );

    let taken_direct = client
        .take_parked_account_identity(&lid_direct, scope.generation(), Some(&scope))
        .await;
    assert!(
        taken_direct.is_none(),
        "binding loss must refuse the direct LID take before consuming"
    );
    assert_eq!(
        client.adv_bootstrap().parked_identity_epoch(
            &lid_direct,
            generation,
            client.runtime.monotonic_time()
        ),
        Some(parked_epoch),
        "the directly parked key remains for the next live lookup"
    );
    client.signal_shutdown_sync();
}

/// A member whose primary identity changed after the batch loses its
/// parked key and falls through to the ordinary bundle-first lookup;
/// the rest of the batch is unaffected.
#[tokio::test]
async fn parked_key_is_discarded_when_the_account_identity_changed() {
    let (client, transport) = create_iq_test_client().await;
    let primaries: Vec<Jid> = (0..2)
        .map(|index| Jid::lid(format!("10000000000034{index}")))
        .collect();
    let accounts: Vec<KeyPair> = (0..2)
        .map(|_| KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>()))
        .collect();
    let parking = {
        let client = client.clone();
        let primaries = primaries.clone();
        tokio::spawn(async move { client.park_cold_identity_keys(&primaries).await })
    };
    let batch = decode_sent_iq(&transport, 0).await;
    answer_list(
        &client,
        &iq_id(&batch),
        primaries
            .iter()
            .zip(&accounts)
            .map(|(primary, account)| identity_user(primary, account))
            .collect(),
    )
    .await;
    parking.await.unwrap();
    // The first member's primary identity rotates after the batch.
    drop(
        client
            .signal_cache
            .identity_continuity
            .changing_primary([primaries[0].user.as_str()]),
    );

    let leader = request(&client, primaries[0].with_device(7));
    let bundle = decode_sent_iq(&transport, 1).await;
    assert_eq!(request_jid(&bundle, "key"), primaries[0]);
    answer_whole_iq_refusal(&client, &iq_id(&bundle)).await;
    let single = decode_sent_iq(&transport, 2).await;
    assert_eq!(request_jid(&single, "identity"), primaries[0]);
    answer_list(
        &client,
        &iq_id(&single),
        vec![identity_user(&primaries[0], &accounts[0])],
    )
    .await;
    assert_eq!(
        leader.await.unwrap().unwrap().as_bytes(),
        accounts[0].public_key.public_key_bytes()
    );

    // The untouched member still consumes its parked key with no IQ.
    let key = request(&client, primaries[1].with_device(7))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(key.as_bytes(), accounts[1].public_key.public_key_bytes());
    assert_eq!(transport.sent_count(), 3);
    client.signal_shutdown_sync();
}

/// A phone-number member consumes the key parked under its trusted LID
/// alias, with the alias as provenance and no bundle IQ.
#[tokio::test]
async fn parked_key_under_lid_alias_bootstraps_the_phone_number() {
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550340");
    let alias = Jid::lid("100000000000350");
    seed_lid_alias(&client, &phone, &alias).await;
    let lid_member = Jid::lid("100000000000351");
    let accounts: Vec<KeyPair> = (0..2)
        .map(|_| KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>()))
        .collect();
    let parking = {
        let client = client.clone();
        let members = vec![phone.clone(), lid_member.clone()];
        tokio::spawn(async move { client.park_cold_identity_keys(&members).await })
    };
    let batch = decode_sent_iq(&transport, 0).await;
    answer_list(
        &client,
        &iq_id(&batch),
        vec![
            identity_user(&alias, &accounts[0]),
            identity_user(&lid_member, &accounts[1]),
        ],
    )
    .await;
    parking.await.unwrap();

    let key = request(&client, phone.with_device(7))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(key.as_bytes(), accounts[0].public_key.public_key_bytes());
    assert_eq!(
        client.cached_adv_account_identity(&phone).await.unwrap(),
        Some(key)
    );
    assert_eq!(
        transport.sent_count(),
        1,
        "the batch alone: no bundle IQ for the phone-number member"
    );
    client.signal_shutdown_sync();
}

/// The parked answers of a cold refresh persist in one batch before
/// per-member preparation: every member (the phone-number one under its
/// alias provenance) reads warm afterwards, with no IQ beyond the batch.
#[tokio::test]
async fn parked_cold_identities_persist_in_one_batch() {
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550360");
    let alias = Jid::lid("100000000000360");
    seed_lid_alias(&client, &phone, &alias).await;
    let lid_members: Vec<Jid> = (361..364)
        .map(|index| Jid::lid(format!("100000000000{index}")))
        .collect();
    let accounts: Vec<KeyPair> = (0..4)
        .map(|_| KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>()))
        .collect();
    let members: Vec<Jid> = std::iter::once(phone.clone())
        .chain(lid_members.iter().cloned())
        .collect();
    let parking = {
        let client = client.clone();
        let members = members.clone();
        tokio::spawn(async move { client.park_cold_identity_keys(&members).await })
    };
    let batch = decode_sent_iq(&transport, 0).await;
    answer_list(
        &client,
        &iq_id(&batch),
        std::iter::once(alias.clone())
            .chain(lid_members.iter().cloned())
            .zip(&accounts)
            .map(|(primary, account)| identity_user(&primary, account))
            .collect(),
    )
    .await;
    parking.await.unwrap();

    client
        .persist_parked_cold_identities(&members)
        .await
        .unwrap();
    for (member, account) in members.iter().zip(&accounts) {
        assert_eq!(
            client.cached_adv_account_identity(member).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes(
                *account.public_key.public_key_bytes()
            )),
            "{member} anchors from the batch persist"
        );
    }
    assert!(client.adv_bootstrap().parked.lock().unwrap().is_empty());
    assert_eq!(transport.sent_count(), 1, "the batch IQ alone");
    client.signal_shutdown_sync();
}

/// A member rotated after the batch is skipped by the batch persist and
/// falls through to the ordinary bundle-first bootstrap; the rest of
/// the batch still lands.
#[tokio::test]
async fn batch_persist_skips_a_rotated_member_without_holding_the_rest() {
    let (client, transport) = create_iq_test_client().await;
    let primaries: Vec<Jid> = (370..373)
        .map(|index| Jid::lid(format!("100000000000{index}")))
        .collect();
    let accounts: Vec<KeyPair> = (0..3)
        .map(|_| KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>()))
        .collect();
    let parking = {
        let client = client.clone();
        let primaries = primaries.clone();
        tokio::spawn(async move { client.park_cold_identity_keys(&primaries).await })
    };
    let batch = decode_sent_iq(&transport, 0).await;
    answer_list(
        &client,
        &iq_id(&batch),
        primaries
            .iter()
            .zip(&accounts)
            .map(|(primary, account)| identity_user(primary, account))
            .collect(),
    )
    .await;
    parking.await.unwrap();
    drop(
        client
            .signal_cache
            .identity_continuity
            .changing_primary([primaries[0].user.as_str()]),
    );

    client
        .persist_parked_cold_identities(&primaries)
        .await
        .unwrap();
    assert_eq!(
        client
            .cached_adv_account_identity(&primaries[0])
            .await
            .unwrap(),
        None,
        "the rotated member is not anchored from the stale batch"
    );
    for (member, account) in primaries[1..].iter().zip(&accounts[1..]) {
        assert_eq!(
            client.cached_adv_account_identity(member).await.unwrap(),
            Some(IdentityKeyBytes::from_bytes(
                *account.public_key.public_key_bytes()
            ))
        );
    }

    // Its bootstrap re-asks bundle-first, as an unparked member would.
    let leader = request(&client, primaries[0].with_device(7));
    let bundle = decode_sent_iq(&transport, 1).await;
    assert_eq!(request_jid(&bundle, "key"), primaries[0]);
    answer_whole_iq_refusal(&client, &iq_id(&bundle)).await;
    let single = decode_sent_iq(&transport, 2).await;
    assert_eq!(request_jid(&single, "identity"), primaries[0]);
    answer_list(
        &client,
        &iq_id(&single),
        vec![identity_user(&primaries[0], &accounts[0])],
    )
    .await;
    assert_eq!(
        leader.await.unwrap().unwrap().as_bytes(),
        accounts[0].public_key.public_key_bytes()
    );
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn group_identity_miss_fails_closed_after_topology_log_overflow() {
    let (client, transport) = create_iq_test_client().await;
    let primary = Jid::lid("100000000000440");
    refuse_group_lookup(&client, &transport, &primary, None).await;
    let generation = client.connection_generation.load(Ordering::Acquire);
    assert!(
        client
            .group_identity_missing(&primary, generation, false)
            .await,
        "fresh verdict is reusable before overflow"
    );
    let guard = client.device_topology.lock_registry().await;
    for index in 0..(crate::client::device_topology::TOPOLOGY_LOG_CAPACITY + 64) {
        let user = format!("1999{index:05}");
        client
            .device_topology
            .record_registry(&guard, [user.as_str()]);
    }
    drop(guard);
    assert!(
        !client
            .group_identity_missing(&primary, generation, false)
            .await,
        "overflowed topology log must fail closed for the old snapshot"
    );
    client.signal_shutdown_sync();
}

/// A scoped bootstrap whose account moved after the identity reply
/// arrived must not publish the stale anchor. The account moves on the
/// same generation while persistence waits on the session lock.
#[tokio::test]
async fn scoped_bootstrap_does_not_publish_anchor_after_account_move() {
    use crate::store::commands::DeviceCommand;

    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let account_a = Jid::pn("12025550901");
    let primary = Jid::pn("12025550941");
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(account_a.clone())))
        .await;
    let (_, account_revision) = client.device_sync_account_and_revision();
    assert!(client.pending_device_sync.add_offline(
        &primary,
        Some(&account_a),
        account_revision,
        || client.device_sync_account_and_revision(),
    ));
    let epoch = client.pending_device_sync.current_epoch_for_test();
    let generation = client.connection_generation.load(Ordering::SeqCst);
    let scope = client
        .capture_device_refresh_scope(
            &Some(account_a.clone()),
            epoch,
            account_revision,
            generation,
        )
        .expect("live scope captured");

    let scoped_client = client.clone();
    let primary_owned = primary.clone();
    let leader = tokio::spawn(async move {
        scoped_client
            .ensure_adv_account_identity_for_refresh(&primary_owned, false, Some(&scope))
            .await
    });
    let bundle = decode_sent_iq(&transport, 0).await;
    assert_eq!(request_jid(&bundle, "key"), primary);

    let session_lock = client
        .session_lock_for(primary.to_protocol_address().as_str())
        .await;
    let session_guard = session_lock.lock().await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(Jid::pn("12025550902"))))
        .await;
    let account = crate::test_utils::adv_test_account();
    answer(&client, &iq_id(&bundle), &primary, account, true).await;
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
    assert!(
        !leader.is_finished(),
        "bootstrap parks on the session lock before persistence"
    );
    drop(session_guard);

    let result = tokio::time::timeout(Duration::from_secs(5), leader)
        .await
        .expect("bootstrap settles after the lock releases")
        .unwrap();
    assert!(result.is_err(), "stale scoped bootstrap must not succeed");
    assert_eq!(
        client.cached_adv_account_identity(&primary).await.unwrap(),
        None,
        "no stale anchor is published"
    );
    assert_eq!(transport.sent_count(), 1, "only the bundle query was sent");
    client.signal_shutdown_sync();
}
