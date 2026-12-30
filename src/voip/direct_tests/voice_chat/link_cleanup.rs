use super::*;
use crate::voip::{call_link::join_registration, direct_control::leave_group_locked};
use wacore::types::group_call::CallLinkMedia;
use wacore::voip_control::MediaAudioFormat;

pub(in crate::voip::direct_tests) fn join_ack(id: &str, call_id: &str) -> Node {
    NodeBuilder::new("ack")
        .attr("class", "call")
        .attr("type", "link_join")
        .attr("id", id)
        .children([NodeBuilder::new("group_info")
            .attr("call-id", call_id.to_owned())
            .attr("call-creator", peer())
            .attr("transaction-id", "5")
            .attr("media", "audio")
            .attr("connected-limit", "8")
            .build()])
        .build()
}

#[tokio::test(start_paused = true)]
async fn lobby_leave_cannot_claim_the_id_of_an_in_flight_join() {
    let host = Host::new();
    ingest(&host, voice_offer(false, true)).await;
    let dyn_host: Arc<dyn DirectCallHost> = host.clone();
    let id = "GROUP-CALL";
    let creator = peer();
    let target = Jid::new(id, Server::Call);
    let epoch = host.state.epoch();
    let entry = host.state.voice_chats.get(id, &creator, epoch).unwrap();
    let mut joining = std::pin::pin!(join_registration(
        &dyn_host,
        "TEST-CALL-LINK",
        CallLinkMedia::Audio,
        MediaAudioFormat::MLOW_16KHZ_60MS
    ));
    assert!(futures::poll!(joining.as_mut()).is_pending());
    let mut leaving = std::pin::pin!(crate::voip::direct_control::terminate_abandoned(
        &*host,
        id,
        &target,
        &creator,
        epoch,
        crate::voip::direct_control::Abandoned::Lobby(&entry)
    ));
    assert!(futures::poll!(leaving.as_mut()).is_pending());
    assert!(!host.call_registry().group_leave_pending(id));
    answer_next_call_request(&host, "link_join", |request| join_ack(request, id)).await;
    let joined = joining.await.unwrap();
    leaving.await;
    assert!(host.call_registry().is_current(id, joined.generation));
    assert_eq!(sent_actions(&host), ["link_join"]);
}

#[tokio::test(start_paused = true)]
async fn a_rejected_link_ack_waits_for_the_prior_leave_to_settle() {
    for writing in [false, true] {
        let host = Host::new();
        let registry = host.call_registry();
        let id = "GROUP-CALL";
        let token = registry.reserve_group_leave(id).unwrap();
        let held = writing.then(|| host.state.transition(id).try_lock_arc().unwrap());
        let dyn_host: Arc<dyn DirectCallHost> = host.clone();
        let mut joining = std::pin::pin!(join_registration(
            &dyn_host,
            "TEST-CALL-LINK",
            CallLinkMedia::Audio,
            MediaAudioFormat::MLOW_16KHZ_60MS
        ));
        assert!(futures::poll!(joining.as_mut()).is_pending());
        answer_next_call_request(&host, "link_join", |request| join_ack(request, id)).await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), joining)
                .await
                .unwrap()
                .is_err()
        );
        assert!(host.state.pending_call_link_join_lane.try_lock().is_some());
        drop(held);
        tokio::task::yield_now().await;
        let _lane = host.lock_answer_transition(id).await;
        assert_eq!(sent_actions(&host), ["link_join"]);
        assert!(registry.settle_terminal_ringing_offer(id, token));
        drop(_lane);
        wait_for("readmitted link cleanup", || {
            (sent_actions(&host).len() == 2).then_some(())
        })
        .await;
        assert_eq!(sent_actions(&host), ["link_join", "terminate"]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_capacity_blocked_leave_cannot_overtake_an_in_flight_link_join() {
    check_link_cleanup(true).await;
}

#[tokio::test(start_paused = true)]
async fn a_capacity_blocked_leave_releases_the_lane_for_join_publication() {
    check_link_cleanup(false).await;
}

async fn check_link_cleanup(release_before_ack: bool) {
    let host = Host::new();
    let registry = host.call_registry();
    let first = registry.reserve_group_leave("BUSY-0").unwrap();
    for i in 1..256 {
        registry.reserve_group_leave(&format!("BUSY-{i}")).unwrap();
    }
    let id = "GROUP-CALL";
    let creator = peer();
    let lane = host.state.transition(id).lock_arc().await;
    let mut leaving = std::pin::pin!(leave_group_locked(
        &*host,
        id,
        &creator,
        host.state.epoch(),
        lane
    ));
    assert!(futures::poll!(leaving.as_mut()).is_pending());
    let dyn_host: Arc<dyn DirectCallHost> = host.clone();
    let mut join = std::pin::pin!(join_registration(
        &dyn_host,
        "TEST-CALL-LINK",
        CallLinkMedia::Audio,
        MediaAudioFormat::MLOW_16KHZ_60MS
    ));
    assert!(futures::poll!(join.as_mut()).is_pending());
    if release_before_ack {
        assert!(registry.settle_terminal_ringing_offer("BUSY-0", first));
        assert!(futures::poll!(leaving.as_mut()).is_pending());
        assert_eq!(sent_actions(&host), ["link_join"]);
    }
    answer_next_call_request(&host, "link_join", |request| join_ack(request, id)).await;
    let admitted = tokio::time::timeout(std::time::Duration::from_secs(1), join)
        .await
        .unwrap()
        .unwrap();
    assert!(host.state.pending_call_link_join_lane.try_lock().is_some());
    tokio::time::timeout(std::time::Duration::from_secs(1), leaving)
        .await
        .unwrap();
    assert!(registry.is_current(id, admitted.generation));
    assert_eq!(sent_actions(&host), ["link_join"]);
}
