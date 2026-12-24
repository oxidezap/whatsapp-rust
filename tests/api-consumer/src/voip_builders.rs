//! Compile-time contract for the call-builder typestate.
//!
//! The builder returned by `Voip::call` and friends has no `start`; only the ready builder
//! produced by `audio` (or `audio_opus` / `encoded_audio`) does. These functions are never
//! called. They pin the public chain types so a surface change fails here instead of in a
//! downstream consumer.
use whatsapp_rust::voip::{
    AcceptCall, CallLinkCall, GroupBoundCall, OutgoingCall, OutgoingGroupCall, ReadyAcceptCall,
    ReadyCallLinkCall, ReadyGroupBoundCall, ReadyOutgoingCall, ReadyOutgoingGroupCall,
};

type Mic = whatsapp_rust::async_channel::Receiver<Vec<i16>>;
type Speaker = whatsapp_rust::async_channel::Sender<Vec<i16>>;
type VideoIn = whatsapp_rust::async_channel::Receiver<Vec<u8>>;
type VideoOut = whatsapp_rust::async_channel::Sender<whatsapp_rust::voip::VideoFrame>;

pub fn outgoing_ready(
    builder: OutgoingCall<'_>,
    mic: Mic,
    speaker: Speaker,
) -> ReadyOutgoingCall<'_> {
    builder.audio(mic, speaker)
}

pub fn outgoing_video_before_audio(
    builder: OutgoingCall<'_>,
    mic: Mic,
    speaker: Speaker,
    video_in: VideoIn,
    video_out: VideoOut,
) -> ReadyOutgoingCall<'_> {
    builder.video(video_in, video_out).audio(mic, speaker)
}

pub fn outgoing_video_after_audio(
    builder: OutgoingCall<'_>,
    mic: Mic,
    speaker: Speaker,
    video_in: VideoIn,
    video_out: VideoOut,
) -> ReadyOutgoingCall<'_> {
    builder.audio(mic, speaker).video(video_in, video_out)
}

pub fn accept_ready(builder: AcceptCall<'_>, mic: Mic, speaker: Speaker) -> ReadyAcceptCall<'_> {
    builder.local_only_on_cancel().audio(mic, speaker)
}

pub fn accept_local_only_after_audio(
    builder: AcceptCall<'_>,
    mic: Mic,
    speaker: Speaker,
) -> ReadyAcceptCall<'_> {
    builder.audio(mic, speaker).local_only_on_cancel()
}

pub fn group_ready(
    builder: OutgoingGroupCall<'_>,
    mic: Mic,
    speaker: Speaker,
) -> ReadyOutgoingGroupCall<'_> {
    builder.audio(mic, speaker)
}

pub fn group_bound_ready(
    builder: GroupBoundCall<'_>,
    mic: Mic,
    speaker: Speaker,
) -> ReadyGroupBoundCall<'_> {
    builder.audio(mic, speaker)
}

pub fn call_link_ready(
    builder: CallLinkCall<'_>,
    mic: Mic,
    speaker: Speaker,
) -> ReadyCallLinkCall<'_> {
    builder.audio(mic, speaker)
}
