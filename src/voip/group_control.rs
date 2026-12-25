//! Group and call-link controls driven through any call host: raise hand, screen share, the
//! waiting room and the call-service requests they share. `Voip` and `CallHandle` wrap these.

use std::sync::Arc;
use std::time::Duration;

use log::warn;
use wacore::stanza::group_call::{
    build_raise_hand, build_screen_share, build_waiting_room_admit, build_waiting_room_deny,
    build_waiting_room_heartbeat, build_waiting_room_toggle, parse_waiting_room_admit_ack,
    parse_waiting_room_deny_ack, parse_waiting_room_toggle_ack,
};
use wacore::types::call::VideoState;
use wacore::types::group_call::{ScreenShare, ScreenShareState};
use wacore::voip_control::control::VideoControl;
use wacore::voip_control::{CallEvent, CallPhase};
use wacore_binary::{Jid, Node, Server};

use super::direct::DirectCallHost;
use crate::client::CallError;

pub(crate) const CALL_SERVICE_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const WAITING_ROOM_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
const WAITING_ROOM_HEARTBEAT_MAX_CONSECUTIVE_FAILURES: u8 = 3;

#[derive(Clone, Copy)]
pub(crate) enum WaitingRoomUserAction {
    Admit,
    Deny,
}

/// Group controls over one host. Borrowed for the length of a call; it owns nothing.
pub(crate) struct GroupControl<'a> {
    client: &'a Arc<dyn DirectCallHost>,
}

impl<'a> GroupControl<'a> {
    pub(crate) fn new(client: &'a Arc<dyn DirectCallHost>) -> Self {
        Self { client }
    }

    /// Keep a pending call-link admission alive.
    pub(crate) async fn waiting_room_heartbeat(
        &self,
        call_id: &str,
        call_creator: &Jid,
    ) -> Result<(), CallError> {
        self.send_group_control(
            call_id,
            build_waiting_room_heartbeat(call_id, call_creator, &self.client.generate_request_id())
                .map_err(|error| CallError::Response(error.to_string()))?,
        )
        .await
    }

    pub(crate) async fn set_approval_required_for_generation(
        &self,
        call_id: &str,
        call_creator: &Jid,
        generation: u64,
        enabled: bool,
    ) -> Result<(), CallError> {
        let registry = self.client.call_registry();
        let transition_lock = registry
            .group_transition_lock(call_id, generation)
            .ok_or(CallError::Media("call is no longer active"))?;
        let _transition_guard = transition_lock.lock().await;
        self.ensure_waiting_room_admin_if_current(call_id, generation)?;
        let request_id = self.client.generate_request_id();
        execute_call_service_request(
            &**self.client,
            &request_id,
            build_waiting_room_toggle(call_id, call_creator, enabled, &request_id)
                .map_err(|error| CallError::Response(error.to_string()))?,
            parse_waiting_room_toggle_ack,
        )
        .await?;
        if registry.set_waiting_room_enabled_if_current(call_id, generation, enabled) {
            Ok(())
        } else {
            Err(CallError::Media(
                "call was replaced while applying group control",
            ))
        }
    }

    pub(crate) async fn admit_waiting_user_for_generation(
        &self,
        call_id: &str,
        call_creator: &Jid,
        generation: u64,
        user: &Jid,
    ) -> Result<(), CallError> {
        self.waiting_room_user_action_for_generation(
            call_id,
            call_creator,
            generation,
            user,
            WaitingRoomUserAction::Admit,
        )
        .await
    }

    pub(crate) async fn deny_waiting_user_for_generation(
        &self,
        call_id: &str,
        call_creator: &Jid,
        generation: u64,
        user: &Jid,
    ) -> Result<(), CallError> {
        self.waiting_room_user_action_for_generation(
            call_id,
            call_creator,
            generation,
            user,
            WaitingRoomUserAction::Deny,
        )
        .await
    }

    pub(crate) async fn waiting_room_user_action_for_generation(
        &self,
        call_id: &str,
        call_creator: &Jid,
        generation: u64,
        user: &Jid,
        action: WaitingRoomUserAction,
    ) -> Result<(), CallError> {
        self.ensure_waiting_room_admin_if_current(call_id, generation)?;
        let request_id = self.client.generate_request_id();
        let (request, parse) = match action {
            WaitingRoomUserAction::Admit => (
                build_waiting_room_admit(call_id, call_creator, user, &request_id),
                parse_waiting_room_admit_ack
                    as fn(
                        &wacore_binary::NodeRef<'_>,
                    )
                        -> Result<(), wacore::stanza::group_call::GroupCallParseError>,
            ),
            WaitingRoomUserAction::Deny => (
                build_waiting_room_deny(call_id, call_creator, user, &request_id),
                parse_waiting_room_deny_ack
                    as fn(
                        &wacore_binary::NodeRef<'_>,
                    )
                        -> Result<(), wacore::stanza::group_call::GroupCallParseError>,
            ),
        };
        execute_call_service_request(
            &**self.client,
            &request_id,
            request.map_err(|error| CallError::Response(error.to_string()))?,
            parse,
        )
        .await?;
        if self.client.call_registry().is_current(call_id, generation) {
            Ok(())
        } else {
            Err(CallError::Media(
                "call was replaced while applying group control",
            ))
        }
    }

    pub(crate) async fn set_hand_raised_for_generation(
        &self,
        call_id: &str,
        call_creator: &Jid,
        generation: u64,
        raised: bool,
    ) -> Result<(), CallError> {
        let registry = self.client.call_registry();
        let transition_lock = registry
            .group_transition_lock(call_id, generation)
            .ok_or(CallError::Media("call is no longer active"))?;
        let _transition_guard = transition_lock.lock().await;
        if !registry.group_creator_matches_if_current(call_id, generation, call_creator) {
            return Err(CallError::Media(
                "call creator does not match the active group call",
            ));
        }
        let participant = self
            .client
            .own_lid()
            .ok_or(CallError::Media("no own LID"))?
            .to_non_ad();
        let target = Jid::new(call_id, Server::Call);
        self.send_group_control(
            call_id,
            build_raise_hand(
                call_id,
                &target,
                call_creator,
                &self.client.generate_request_id(),
                raised,
            )
            .map_err(|error| CallError::Response(error.to_string()))?,
        )
        .await?;
        if registry.set_raised_hand_if_current(call_id, generation, &participant, raised) {
            registry.send_call_event_if_current(
                call_id,
                generation,
                CallEvent::HandRaised {
                    participant,
                    raised,
                },
            );
            Ok(())
        } else {
            Err(CallError::Media(
                "call was replaced while applying group control",
            ))
        }
    }

    pub(crate) async fn set_screen_share_for_generation(
        &self,
        call_id: &str,
        call_creator: &Jid,
        generation: u64,
        state: ScreenShareState,
        screen_share_id: Option<u32>,
    ) -> Result<(), CallError> {
        let registry = self.client.call_registry();
        let transition_lock = registry
            .group_transition_lock(call_id, generation)
            .ok_or(CallError::Media("call is no longer active"))?;
        let _transition_guard = transition_lock.lock().await;
        if !registry.group_creator_matches_if_current(call_id, generation, call_creator) {
            return Err(CallError::Media(
                "call creator does not match the active group call",
            ));
        }
        let group = registry
            .group_state_if_current(call_id, generation)
            .ok_or(CallError::Media("call is not an active group call"))?;
        if state == ScreenShareState::Started
            && (group
                .snapshot()
                .is_none_or(|snapshot| snapshot.media != "video")
                || !matches!(
                    registry.video_states(call_id, generation),
                    Some((VideoState::Enabled, _))
                ))
        {
            return Err(CallError::Media(
                "screen sharing requires an active local video plane",
            ));
        }
        let participant = self
            .client
            .own_lid()
            .ok_or(CallError::Media("no own LID"))?
            .to_non_ad();
        let target = Jid::new(call_id, Server::Call);
        self.send_group_control(
            call_id,
            build_screen_share(
                call_id,
                &target,
                call_creator,
                &self.client.generate_request_id(),
                state,
                screen_share_id,
            )
            .map_err(|error| CallError::Response(error.to_string()))?,
        )
        .await?;
        let screen_share = ScreenShare::new(state, screen_share_id);
        if registry.set_screen_share_if_current(
            call_id,
            generation,
            &participant,
            screen_share.clone(),
        ) {
            registry.send_call_event_if_current(
                call_id,
                generation,
                CallEvent::ScreenShareChanged {
                    participant,
                    screen_share,
                },
            );
        } else {
            return Err(CallError::Media(
                "call was replaced while applying group control",
            ));
        }
        // Both directions swap the encoder source, so the peer needs an IDR before either stream
        // can safely resume.
        registry.send_video_ctl(call_id, generation, VideoControl::RequireKeyframe);
        Ok(())
    }

    pub(crate) async fn send_group_control(
        &self,
        call_id: &str,
        node: Node,
    ) -> Result<(), CallError> {
        if call_id.is_empty() {
            return Err(CallError::EmptyCallId);
        }
        self.client.send_node(node).await
    }

    pub(crate) fn ensure_waiting_room_admin_if_current(
        &self,
        call_id: &str,
        generation: u64,
    ) -> Result<(), CallError> {
        let room = self
            .client
            .call_registry()
            .group_state_if_current(call_id, generation)
            .and_then(|state| state.waiting_room().cloned())
            .ok_or(CallError::Media("call has no waiting-room state"))?;
        if !room.is_admin {
            return Err(CallError::Media(
                "waiting-room control requires an administrator",
            ));
        }
        Ok(())
    }

    pub(crate) fn start_waiting_room_heartbeat(
        &self,
        call_id: String,
        call_creator: Jid,
        generation: u64,
    ) {
        // Weak so a heartbeat never keeps a dropped host (or its socket) alive.
        let weak_client = Arc::downgrade(self.client);
        let runtime = self.client.runtime();
        let sleeper = runtime.clone();
        let heartbeat_call_id = call_id.clone();
        let task = runtime.spawn(Box::pin(async move {
            let mut consecutive_failures = 0;
            loop {
                sleeper.sleep(WAITING_ROOM_HEARTBEAT_INTERVAL).await;
                let Some(client) = weak_client.upgrade() else {
                    break;
                };
                if client
                    .call_registry()
                    .phase_if_current(&heartbeat_call_id, generation)
                    != Some(CallPhase::WaitingRoom)
                {
                    break;
                }
                let request_id = client.generate_request_id();
                let heartbeat = match build_waiting_room_heartbeat(
                    &heartbeat_call_id,
                    &call_creator,
                    &request_id,
                ) {
                    Ok(heartbeat) => heartbeat,
                    Err(error) => {
                        warn!(
                            "voip: invalid waiting-room heartbeat for call {}: {error}",
                            heartbeat_call_id
                        );
                        break;
                    }
                };
                // Bounded so a write that never completes counts as a failed heartbeat instead of
                // stalling the loop (and its teardown) forever.
                if let Err(error) = wacore::runtime::timeout(
                    &*sleeper,
                    CALL_SERVICE_REQUEST_TIMEOUT,
                    client.send_node(heartbeat),
                )
                .await
                .unwrap_or(Err(CallError::ResponseTimeout))
                {
                    consecutive_failures += 1;
                    warn!(
                        "voip: waiting-room heartbeat failed for call {} ({consecutive_failures}/{WAITING_ROOM_HEARTBEAT_MAX_CONSECUTIVE_FAILURES}): {error}",
                        heartbeat_call_id,
                    );
                    if consecutive_failures >= WAITING_ROOM_HEARTBEAT_MAX_CONSECUTIVE_FAILURES {
                        // Admission can commit while the failed send was in flight. Give up only
                        // on a generation still waiting; an admitted call no longer heartbeats.
                        client.call_registry().end_if_current_in_phase(
                            &heartbeat_call_id,
                            generation,
                            CallPhase::WaitingRoom,
                            CallEvent::WaitingRoomHeartbeatFailed,
                        );
                        break;
                    }
                    continue;
                }
                consecutive_failures = 0;
            }
        }));
        self.client
            .call_registry()
            .set_waiting_room_task(&call_id, generation, task);
    }
}

pub(crate) async fn execute_call_service_request<T>(
    client: &dyn DirectCallHost,
    request_id: &str,
    request: Node,
    parse: impl FnOnce(
        &wacore_binary::NodeRef<'_>,
    ) -> Result<T, wacore::stanza::group_call::GroupCallParseError>,
) -> Result<T, CallError> {
    execute_call_service_request_with_late_ack(client, request_id, request, parse, |_| {}).await
}

/// [`execute_call_service_request`], handing the still-pending ACK waiter to `on_late` when the
/// deadline expires or the caller drops the request, so a request whose ACK can still commit
/// server-side state (a call-link join admitting this device) keeps an owner for it.
pub(crate) async fn execute_call_service_request_with_late_ack<T>(
    client: &dyn DirectCallHost,
    request_id: &str,
    request: Node,
    parse: impl FnOnce(
        &wacore_binary::NodeRef<'_>,
    ) -> Result<T, wacore::stanza::group_call::GroupCallParseError>,
    on_late: impl FnOnce(super::direct::CallAckFuture),
) -> Result<T, CallError> {
    use futures::FutureExt;

    // Watch before writing so a fast ACK is never missed. The deadline covers the write too: a
    // stalled transport must not hold the waiter (or a link join's lane) open indefinitely.
    // Owned by a guard from here on: a timeout or a cancelled caller hands the waiter to
    // `on_late`; only an exchange that settles here takes it back.
    let mut late = LateAck {
        response: Some(client.watch_ack(request_id)?),
        on_late: Some(on_late),
    };
    let exchange = async {
        let response = late
            .response
            .as_mut()
            .expect("the waiter stays in the guard until the exchange settles");
        // The ACK, not write completion, is what proves the service took the request: a host can
        // deliver it while `send_node` is still pending. Take it as soon as it arrives, so a join
        // the service admitted is never reported as a timeout with nobody owning its cleanup.
        let send = client.send_node(request);
        futures::pin_mut!(send);
        match futures::future::select(send, &mut *response).await {
            futures::future::Either::Left((Ok(()), response)) => response.await,
            // A write error does not outrank an ACK that is already there: the service took the
            // request either way.
            futures::future::Either::Left((Err(error), response)) => {
                match response.now_or_never() {
                    Some(Ok(ack)) => Ok(ack),
                    _ => Err(error),
                }
            }
            futures::future::Either::Right((response, _unfinished_send)) => response,
        }
    };
    let response =
        match wacore::runtime::timeout(&*client.runtime(), CALL_SERVICE_REQUEST_TIMEOUT, exchange)
            .await
        {
            Ok(response) => {
                late.settle();
                response?
            }
            // Dropping the guard hands the waiter over.
            Err(_) => return Err(CallError::ResponseTimeout),
        };
    parse(&response.as_node_ref()).map_err(|error| CallError::Response(error.to_string()))
}

/// The ACK waiter of a call-service request and who takes it if the request stops waiting.
struct LateAck<F: FnOnce(super::direct::CallAckFuture)> {
    response: Option<super::direct::CallAckFuture>,
    on_late: Option<F>,
}

impl<F: FnOnce(super::direct::CallAckFuture)> LateAck<F> {
    /// The exchange settled with an ACK or an error; nothing is left to hand over.
    fn settle(&mut self) {
        self.on_late = None;
    }
}

impl<F: FnOnce(super::direct::CallAckFuture)> Drop for LateAck<F> {
    fn drop(&mut self) {
        if let (Some(response), Some(on_late)) = (self.response.take(), self.on_late.take()) {
            on_late(response);
        }
    }
}
