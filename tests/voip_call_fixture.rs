//! External-consumer coverage of the opt-in fixture and current handler policy.
#![cfg(all(feature = "test-support", not(target_arch = "wasm32")))]

use std::sync::Arc;
use std::time::Duration;
use wacore::types::events::Event;
use wacore_binary::{Jid, Node, Server, builder::NodeBuilder};
use whatsapp_rust::{test_support::CallFixture, voip::CallHandle};

type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;

fn start(
    fixture: &CallFixture,
) -> tokio::task::JoinHandle<Result<CallHandle, whatsapp_rust::CallError>> {
    start_with_video(fixture, true)
}

fn start_with_video(
    fixture: &CallFixture,
    video: bool,
) -> tokio::task::JoinHandle<Result<CallHandle, whatsapp_rust::CallError>> {
    let client = fixture.client().clone();
    let peer = fixture.peer().clone();
    tokio::spawn(async move {
        let (_mic, mic) = async_channel::bounded::<Vec<i16>>(1);
        let (speaker, _speaker) = async_channel::bounded::<Vec<i16>>(1);
        let (_video, video_rx) = async_channel::bounded::<Vec<u8>>(1);
        let (sink, _sink) = async_channel::bounded::<wacore::voip::VideoFrame>(1);
        let voip = client.voip();
        let builder = voip.call(&peer).audio(mic, speaker);
        let builder = if video {
            builder.video(video_rx, sink)
        } else {
            builder
        };
        builder.start().await
    })
}

fn action(
    fixture: &CallFixture,
    call_id: &str,
    from: Jid,
    tag: &'static str,
    reason: Option<&str>,
) -> Node {
    let mut action = NodeBuilder::new(tag)
        .attr("call-id", call_id)
        .attr("call-creator", fixture.client().lid().unwrap());
    if let Some(reason) = reason {
        action = action.attr("reason", reason);
    }
    if tag == "accept" {
        action = action.children([
            NodeBuilder::new("audio")
                .attr("enc", "opus")
                .attr("rate", "16000")
                .build(),
            NodeBuilder::new("video")
                .attr("dec", "H264")
                .attr("device_orientation", "0")
                .build(),
        ]);
    }
    NodeBuilder::new("call")
        .attr("from", from)
        .attr("id", "SYNTHETIC-ACTION")
        .attr("t", "1788840000")
        .children([action.build()])
        .build()
}

async fn dormant(fixture: &CallFixture) -> Result<CallHandle> {
    let start = start(fixture);
    fixture.next_offer().await?.complete()?;
    Ok(start.await??)
}

#[tokio::test]
async fn builder_returns_real_dormant_handle_only_after_offer_completion() -> Result<()> {
    let fixture = CallFixture::new().await?;
    assert!(fixture.client().is_socket_connected());
    assert!(fixture.client().is_logged_in());
    fixture
        .client()
        .wait_for_session_ready(Duration::from_secs(1))
        .await?;
    let start = start(&fixture);
    let offer = fixture.next_offer().await?;
    assert!(!start.is_finished());
    let node = offer.stanza().as_node_ref();
    let offer_node = node.get_optional_child("offer").unwrap();
    let id = offer_node
        .attrs()
        .optional_string("call-id")
        .unwrap()
        .into_owned();
    let video = offer_node.get_optional_child("video").unwrap();
    assert_eq!(
        video.attrs().optional_string("dec").as_deref(),
        Some("H264")
    );
    assert_eq!(
        video.attrs().optional_string("enc").as_deref(),
        Some("h.264")
    );
    assert!(offer_node.get_optional_child("destination").is_some());
    offer.complete()?;
    let handle = start.await??;
    assert_eq!(handle.call_id(), id);
    assert_eq!(handle.peer_jid(), *fixture.peer());
    assert!(
        handle
            .take_events()
            .expect("first acquisition")
            .try_recv()
            .is_err(),
        "no relay or media readiness was invented"
    );
    fixture.shutdown().await?;
    tokio::time::timeout(Duration::from_secs(1), handle.wait_ended()).await?;
    Ok(())
}

#[tokio::test]
async fn accept_before_builder_completion_selects_winner_through_handler() -> Result<()> {
    let fixture = Arc::new(CallFixture::new().await?);
    let _raw = fixture.client().acquire_raw_node_forwarding();
    let start = start(&fixture);
    let offer = fixture.next_offer().await?;
    let id = offer
        .stanza()
        .as_node_ref()
        .get_optional_child("offer")
        .unwrap()
        .attrs()
        .optional_string("call-id")
        .unwrap()
        .into_owned();
    let winner = fixture.peer().clone().with_device(2);
    let accept = action(&fixture, &id, winner.clone(), "accept", None);
    let injection = tokio::spawn({
        let fixture = fixture.clone();
        async move { fixture.inject(accept).await }
    });
    tokio::time::timeout(Duration::from_secs(1), async {
        while fixture
            .call_snapshot(&id)
            .and_then(|session| session.answering_device)
            .as_ref()
            != Some(&winner)
        {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert!(
        !start.is_finished(),
        "the handler chose the winner while the offer send remained blocked"
    );
    assert!(
        !injection.is_finished(),
        "sibling dismissal awaits the blocked transport"
    );
    offer.complete()?;
    let handle = start.await??;
    injection.await??;
    assert_eq!(handle.peer_jid(), winner);
    assert!(
        fixture.events()?.iter().any(|event| match &**event {
            Event::RawNode(node) => node
                .get()
                .get_optional_child("accept")
                .and_then(|accept| accept.get_optional_child("video"))
                .is_some_and(
                    |video| video.attrs().optional_string("dec").as_deref() == Some("H264")
                ),
            _ => false,
        }),
        "the real incoming advertisement is available through the standard raw-node lease"
    );
    assert!(
        fixture
            .events()?
            .iter()
            .any(|event| matches!(&**event, Event::IncomingCall(call)
        if call.action.call_id() == id && call.from == winner))
    );
    let dismissals: Vec<_> = fixture
        .outgoing_stanzas()?
        .into_iter()
        .filter(|node| node.as_node_ref().get_optional_child("terminate").is_some())
        .collect();
    assert_eq!(dismissals.len(), 1);
    assert_eq!(
        dismissals[0].as_node_ref().attrs().jid("to"),
        fixture.peer().clone().with_device(0)
    );
    assert_eq!(
        dismissals[0]
            .as_node_ref()
            .get_optional_child("terminate")
            .unwrap()
            .attrs()
            .optional_string("reason")
            .as_deref(),
        Some("accepted_elsewhere")
    );
    fixture
        .inject(action(
            &fixture,
            &id,
            fixture.peer().clone().with_device(0),
            "accept",
            None,
        ))
        .await?;
    assert_eq!(
        handle.peer_jid(),
        winner,
        "late accept must not replace first winner"
    );
    fixture.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn refused_offer_cleans_up_without_returning_a_handle() -> Result<()> {
    let fixture = CallFixture::new().await?;
    let start = start(&fixture);
    let offer = fixture.next_offer().await?;
    let id = offer
        .stanza()
        .as_node_ref()
        .get_optional_child("offer")
        .unwrap()
        .attrs()
        .optional_string("call-id")
        .unwrap()
        .into_owned();
    offer.fail()?;
    assert!(start.await?.is_err());
    assert!(fixture.call_snapshot(&id).is_none());
    fixture.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn initial_peer_survives_phone_cache_loss_and_early_spoofed_winner() -> Result<()> {
    for spoofed in [false, true] {
        let fixture = Arc::new(CallFixture::new().await?);
        let requested = fixture.cache_peer_phone("15550003333").await;
        let starting = tokio::spawn({
            let client = fixture.client().clone();
            let requested = requested.clone();
            async move {
                let (_mic, mic) = async_channel::bounded::<Vec<i16>>(1);
                let (speaker, _speaker) = async_channel::bounded::<Vec<i16>>(1);
                client
                    .voip()
                    .call(&requested)
                    .audio(mic, speaker)
                    .start()
                    .await
            }
        });
        let offer = fixture.next_offer().await?;
        let node = offer.stanza().as_node_ref();
        assert_eq!(
            node.attrs().optional_jid("to"),
            Some(fixture.peer().clone())
        );
        let id = node
            .get_optional_child("offer")
            .unwrap()
            .attrs()
            .optional_string("call-id")
            .unwrap()
            .into_owned();
        fixture.clear_lid_pn_cache().await;
        assert!(
            fixture
                .client()
                .get_lid_pn_entry(&requested)
                .await?
                .is_none()
        );
        let winner = if spoofed {
            Jid::lid("999999999999999").with_device(2)
        } else {
            fixture.peer().clone().with_device(2)
        };
        let accept = action(&fixture, &id, winner.clone(), "accept", None);
        let injection = tokio::spawn({
            let fixture = fixture.clone();
            async move { fixture.inject(accept).await }
        });
        // Preserve the initial-peer/cache-loss regression while rejecting the old characterization
        // of a foreign identity as the winner. Only a peer-authenticated accept may select it.
        let injection = if spoofed {
            injection.await??;
            None
        } else {
            Some(injection)
        };
        let expected = (!spoofed).then_some(&winner);
        tokio::time::timeout(Duration::from_secs(1), async {
            while fixture
                .call_snapshot(&id)
                .and_then(|session| session.answering_device)
                .as_ref()
                != expected
            {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        assert!(!starting.is_finished());
        offer.complete()?;
        let handle = starting.await??;
        if let Some(injection) = injection {
            injection.await??;
        }
        assert_eq!(
            handle.peer_jid(),
            expected.unwrap_or(fixture.peer()).clone()
        );
        assert_eq!(handle.initial_peer_jid(), fixture.peer());
        assert_eq!(handle.clone().initial_peer_jid(), fixture.peer());
        assert!(
            fixture
                .client()
                .get_lid_pn_entry(&requested)
                .await?
                .is_none()
        );
        assert!(futures::poll!(std::pin::pin!(handle.wait_ended())).is_pending());
        fixture.shutdown().await?;
        assert_eq!(handle.initial_peer_jid(), fixture.peer());
    }
    Ok(())
}

#[tokio::test]
async fn cancelling_the_real_builder_reaps_its_pending_offer() -> Result<()> {
    let fixture = CallFixture::new().await?;
    let starting = start(&fixture);
    let offer = fixture.next_offer().await?;
    let stanza_id = offer
        .stanza()
        .as_node_ref()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let id = offer
        .stanza()
        .as_node_ref()
        .get_optional_child("offer")
        .unwrap()
        .attrs()
        .optional_string("call-id")
        .unwrap()
        .into_owned();
    assert!(fixture.call_snapshot(&id).is_some());
    starting.abort();
    assert!(
        starting
            .await
            .err()
            .expect("cancelled startup")
            .is_cancelled()
    );
    assert!(fixture.call_snapshot(&id).is_none());
    // NoiseSocket owns an already queued transport write independently of its caller.
    // Its late success/ACK must not resurrect the cancelled generation.
    offer.complete()?;
    fixture
        .inject(
            NodeBuilder::new("ack")
                .attr("class", "call")
                .attr("type", "offer")
                .attr("id", stanza_id)
                .build(),
        )
        .await?;
    assert!(fixture.call_snapshot(&id).is_none());
    fixture.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn dropped_offer_refuses_send_and_dropped_fixture_reaps_a_real_handle() -> Result<()> {
    let fixture = CallFixture::new().await?;
    let first = start(&fixture);
    drop(fixture.next_offer().await?);
    assert!(first.await?.is_err());
    fixture.shutdown().await?;

    let fixture = CallFixture::new().await?;
    let handle = dormant(&fixture).await?;
    let client = fixture.client().clone();
    drop(fixture);
    tokio::time::timeout(Duration::from_secs(5), handle.wait_ended()).await?;
    assert!(!client.is_socket_connected());
    Ok(())
}

#[tokio::test]
async fn busy_sibling_keeps_ringing_but_late_nonbusy_reject_currently_ends_winner() -> Result<()> {
    let fixture = CallFixture::new().await?;
    let handle = dormant(&fixture).await?;
    let sibling = fixture.peer().clone().with_device(0);
    fixture
        .inject(action(
            &fixture,
            handle.call_id(),
            sibling.clone(),
            "reject",
            Some("busy"),
        ))
        .await?;
    assert_eq!(handle.peer_jid(), *fixture.peer());
    assert!(
        !fixture
            .outgoing_stanzas()?
            .iter()
            .any(|node| node.as_node_ref().get_optional_child("terminate").is_some())
    );
    let winner = fixture.peer().clone().with_device(2);
    fixture
        .inject(action(
            &fixture,
            handle.call_id(),
            winner.clone(),
            "accept",
            None,
        ))
        .await?;
    assert_eq!(handle.peer_jid(), winner);
    fixture
        .inject(action(
            &fixture,
            handle.call_id(),
            sibling,
            "reject",
            Some("declined"),
        ))
        .await?;
    tokio::time::timeout(Duration::from_secs(1), handle.wait_ended()).await?;
    assert!(
        handle.announce_video_enabled().await.is_err(),
        "characterization of current weak rejection policy, not desired security"
    );
    fixture.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn direct_accept_rejects_a_foreign_user_as_first_winner() -> Result<()> {
    let fixture = CallFixture::new().await?;
    let handle = dormant(&fixture).await?;
    let uninvited = Jid::new("444444444444444", Server::Lid).with_device(7);
    fixture
        .inject(action(
            &fixture,
            handle.call_id(),
            uninvited.clone(),
            "accept",
            None,
        ))
        .await?;
    assert_eq!(
        handle.peer_jid(),
        *fixture.peer(),
        "the production handler must reject a different user's answer"
    );
    fixture.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn peer_video_queue_keeps_sender_state_and_upgrade_token_in_order() -> Result<()> {
    use wacore::types::call::VideoState;
    use wacore::voip::CallEvent;

    let fixture = CallFixture::new().await?;
    let starting = start_with_video(&fixture, false);
    fixture.next_offer().await?.complete()?;
    let handle = starting.await??;
    let winner = fixture.peer().clone().with_device(2);
    let sibling = fixture.peer().clone().with_device(0);
    fixture
        .inject(action(
            &fixture,
            handle.call_id(),
            winner.clone(),
            "accept",
            None,
        ))
        .await?;
    let creator = fixture.client().lid().unwrap();
    let video_stanza = |source: &Jid, state: VideoState, orientation: u8| {
        NodeBuilder::new("call")
            .attr("from", source.clone())
            .attr("id", format!("VIDEO-{}", state.code()))
            .attr("t", "1788840000")
            .children([NodeBuilder::new("video")
                .attr("call-id", handle.call_id())
                .attr("call-creator", creator.clone())
                .attr("state", state.code().to_string())
                .attr("device_orientation", orientation.to_string())
                .attr("dec", "H264")
                .build()])
            .build()
    };
    let (_source_tx, source) = async_channel::bounded::<Vec<u8>>(1);
    let (sink, _sink_rx) = async_channel::bounded::<wacore::voip::VideoFrame>(1);
    handle.start_video(source.clone(), sink.clone()).await?;
    fixture
        .inject(video_stanza(&winner, VideoState::UpgradeAccept, 1))
        .await?;
    fixture
        .inject(video_stanza(&sibling, VideoState::Stopped, 2))
        .await?;
    handle.stop_video().await?;
    fixture
        .inject(video_stanza(&winner, VideoState::UpgradeRequestV2, 3))
        .await?;
    fixture
        .inject(video_stanza(&sibling, VideoState::Stopped, 0))
        .await?;

    let mut events = handle.take_events().expect("first acquisition");
    let queued: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert_eq!(
        queued.len(),
        4,
        "exactly one identity-bearing event per committed direct state"
    );
    let observed: Vec<_> = queued
        .iter()
        .map(|event| {
            let CallEvent::PeerVideoStateChanged {
                source,
                call_creator,
                state,
                orientation,
                upgrade_token,
                ..
            } = event
            else {
                panic!("expected source-bearing event, got {event:?}");
            };
            assert_eq!(call_creator, &creator);
            (source.clone(), *state, *orientation, *upgrade_token)
        })
        .collect();
    assert_eq!(
        observed.iter().map(|event| event.1).collect::<Vec<_>>(),
        [
            VideoState::UpgradeAccept,
            VideoState::Stopped,
            VideoState::UpgradeRequestV2,
            VideoState::Stopped,
        ]
    );
    assert_eq!(
        observed
            .iter()
            .map(|event| event.0.clone())
            .collect::<Vec<_>>(),
        [
            winner.clone(),
            sibling.clone(),
            winner.clone(),
            sibling.clone(),
        ],
        "the ordered handle queue must identify each actual sender without consulting the global event bus"
    );
    let request = observed[2]
        .3
        .expect("the source-bearing request must retain its token");
    assert_eq!(
        observed.iter().map(|event| event.2).collect::<Vec<_>>(),
        [Some(1), Some(2), Some(3), Some(0)]
    );
    assert!(
        observed
            .iter()
            .enumerate()
            .all(|(index, event)| (index == 2) == event.3.is_some())
    );
    assert!(matches!(
        handle.accept_video(request, source, sink).await,
        Err(whatsapp_rust::CallError::VideoUpgradeExpired)
    ));
    assert_eq!(
        handle.peer_jid(),
        winner,
        "metadata must not change current winner policy"
    );
    fixture.shutdown().await?;
    Ok(())
}

// A 1:1 `<video>` stanza is applied only for the current peer and the call's own creator.
// Participant metadata outside the call-service envelope, or a creator the call does not have,
// draws no event (and no typed ack); the peer's own stanza reports its device as the source.
#[tokio::test]
async fn peer_video_metadata_is_applied_only_for_the_direct_peer_and_call_creator() -> Result<()> {
    use wacore::types::call::VideoState;
    use wacore::voip::CallEvent;

    let fixture = CallFixture::new().await?;
    let handle = dormant(&fixture).await?;
    let winner = fixture.peer().clone().with_device(2);
    fixture
        .inject(action(
            &fixture,
            handle.call_id(),
            winner.clone(),
            "accept",
            None,
        ))
        .await?;
    let creator = fixture.client().lid().unwrap();
    let video = |participant: Option<Jid>, call_creator: Jid, state: VideoState| {
        let mut node = NodeBuilder::new("call")
            .attr("from", winner.clone())
            .attr("id", "ROUTED-VIDEO")
            .attr("t", "1788840000");
        if let Some(participant) = participant {
            node = node.attr("participant", participant);
        }
        node.children([NodeBuilder::new("video")
            .attr("call-id", handle.call_id())
            .attr("call-creator", call_creator)
            .attr("state", state.code().to_string())
            .build()])
            .build()
    };
    let mut events = handle.take_events().expect("first acquisition");
    // Participant metadata on a peer envelope cannot delegate the sender identity.
    fixture
        .inject(video(
            Some(fixture.peer().clone().with_device(0)),
            creator.clone(),
            VideoState::Stopped,
        ))
        .await?;
    // Nor can a stanza name a creator this call does not have.
    fixture
        .inject(video(
            None,
            Jid::new("444444444444444", Server::Lid),
            VideoState::Stopped,
        ))
        .await?;
    assert!(
        matches!(events.try_recv(), Err(async_channel::TryRecvError::Empty)),
        "an unauthorized video stanza must not publish an event"
    );
    fixture
        .inject(video(None, creator.clone(), VideoState::Stopped))
        .await?;
    assert_eq!(
        events.try_recv()?,
        CallEvent::PeerVideoStateChanged {
            source: winner.clone(),
            call_creator: creator.clone(),
            state: VideoState::Stopped,
            orientation: None,
            upgrade_token: None,
        }
    );
    assert!(
        matches!(events.try_recv(), Err(async_channel::TryRecvError::Empty)),
        "the committed notification must not have a compatibility companion"
    );
    fixture
        .inject(video(None, creator, VideoState::Unknown(99)))
        .await?;
    assert!(
        matches!(events.try_recv(), Err(async_channel::TryRecvError::Empty)),
        "an ignored transition must not publish an event"
    );
    assert_eq!(handle.peer_jid(), winner);
    fixture.shutdown().await?;
    Ok(())
}

// The upgrade timeout is a cross-crate contract: clients arm their own
// answer-wait against it, so it is published rather than hardcoded twice.
#[test]
fn upgrade_timeout_is_published_for_client_coordination() {
    assert_eq!(
        whatsapp_rust::voip::VIDEO_UPGRADE_TIMEOUT,
        Duration::from_secs(5)
    );
}

// Clients verify negotiation read-back through the handle: a video offer
// starts both directions enabled, an audio offer both disabled.
#[tokio::test]
async fn handle_reports_negotiation_states_for_read_back() -> Result<()> {
    use wacore::types::call::VideoState;

    let fixture = CallFixture::new().await?;
    let handle = dormant(&fixture).await?;
    assert_eq!(
        handle.video_states(),
        Some((VideoState::Enabled, VideoState::Enabled)),
        "a video offer starts both directions enabled"
    );
    fixture.shutdown().await?;

    let fixture = CallFixture::new().await?;
    let starting = start_with_video(&fixture, false);
    fixture.next_offer().await?.complete()?;
    let handle = starting.await??;
    assert_eq!(
        handle.video_states(),
        Some((VideoState::Disabled, VideoState::Disabled)),
        "an audio offer starts both directions disabled"
    );
    fixture.shutdown().await?;
    Ok(())
}

// In an established video call where our direction was stopped, resume_video
// re-attaches endpoints, emits a bare `Enabled` state stanza without upgrade
// handshake markers, and returns read-back to (Enabled, Enabled).
#[tokio::test]
async fn handle_resumes_local_video_direction_in_video_call() -> Result<()> {
    use wacore::types::call::VideoState;

    let fixture = CallFixture::new().await?;
    let handle = dormant(&fixture).await?;
    assert_eq!(
        handle.video_states(),
        Some((VideoState::Enabled, VideoState::Enabled))
    );

    handle.stop_video().await?;
    assert_eq!(
        handle.video_states(),
        Some((VideoState::Stopped, VideoState::Enabled))
    );

    let waiter = fixture
        .client()
        .wait_for_sent_node(whatsapp_rust::NodeFilter::tag("call"));

    let (_source_tx, source) = async_channel::bounded::<Vec<u8>>(1);
    let (sink, _sink_rx) = async_channel::bounded::<wacore::voip::VideoFrame>(1);
    handle.resume_video(source, sink).await?;

    assert_eq!(
        handle.video_states(),
        Some((VideoState::Enabled, VideoState::Enabled)),
        "resumed direction restores both directions enabled"
    );

    let sent = tokio::time::timeout(Duration::from_secs(2), waiter)
        .await
        .expect("must emit call node on resume")
        .expect("waiter");
    let video_child = sent
        .children()
        .unwrap_or_default()
        .iter()
        .find(|c| c.tag == "video")
        .expect("call node must have video child");
    assert_eq!(
        video_child.attrs().optional_string("state").as_deref(),
        Some("1")
    );
    assert_eq!(
        video_child.attrs().optional_string("dec").as_deref(),
        Some("H264")
    );
    assert_eq!(
        video_child.attrs().optional_string("voip_settings"),
        None,
        "resume must not carry the upgrade handshake marker"
    );

    fixture.shutdown().await?;
    Ok(())
}
