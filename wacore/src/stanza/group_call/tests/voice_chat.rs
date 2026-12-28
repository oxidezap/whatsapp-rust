//! whatspec 2ff44531, WA Web 2.3000.1054751086, _tYBomLtLBk.wasm
//! SHA-256 a4df9edbda84bd9ace5ccf45fc25974fbd66060612d30a2af4c877945c44de31.
//! Function 12468 appends audio, silence (0x500195), net, destination and
//! group_info (0x500759). The same child receives phash at 0x500770.
//! Function 13910 reads the reason table at 1432936, slots 7 and 8.
//! Function 12506 creates lobby at 0x50752f, delegates identity to 12399
//! and adds query at 0x50755c when the flag at offset 96 is set.
//! The lobby ACK branch of function 561 reads group_info at 0x36b1a
//! and converts that child with function 520 at 0x36b6b.

use super::*;

#[test]
fn lightweight_phash_offer_allows_self_only_and_rejects_video() {
    let creator = jid("100001", 1);
    let group = Jid::new("1234567890-1111111111", Server::Group);
    let self_only = [participant("100001", 1, &CAPABILITY_OFFER)];
    let lids: Vec<Jid> = (1..=50)
        .map(|i| Jid::new(format!("{i}00000"), Server::Lid))
        .collect();
    let phash = compute_voice_chat_phash(&lids);
    assert_eq!(phash, "1:V0c9Bf/r");
    assert_eq!(
        phash,
        compute_voice_chat_phash(&lids.iter().rev().cloned().collect::<Vec<_>>()),
        "phashV1 is order-independent"
    );

    let node = build_voice_chat_offer(
        &InitialGroupOfferParams {
            call_id: "CID",
            id: "REQ-LW",
            call_creator: &creator,
            group_jid: Some(&group),
            participants: &self_only,
            audio_rate: 16_000,
            video: false,
        },
        VoiceChatOffer::WaveAll(&phash),
    )
    .expect("lightweight phash offer for 50-member group");
    let offer = action(&node);
    assert_eq!(
        offer
            .attrs
            .get("lightweight")
            .map(|v| v.as_str())
            .as_deref(),
        Some("1")
    );
    assert_eq!(child_tags(offer), ["audio", "silence", "net", "group_info"]);
    let offer_ref = offer.as_node_ref();
    assert_eq!(
        offer_ref
            .get_optional_child("group_info")
            .and_then(|g| g.attrs().optional_string("phash"))
            .as_deref(),
        Some(phash.as_str())
    );
    assert_eq!(
        offer_ref
            .get_optional_child("silence")
            .and_then(|s| s.attrs().optional_string("reason"))
            .as_deref(),
        Some("vc_wave_all")
    );

    // Video must be rejected on lightweight voice chats
    let err = build_voice_chat_offer(
        &InitialGroupOfferParams {
            call_id: "CID",
            id: "REQ-LW-VID",
            call_creator: &creator,
            group_jid: Some(&group),
            participants: &self_only,
            audio_rate: 16_000,
            video: true,
        },
        VoiceChatOffer::Group(&phash),
    )
    .expect_err("lightweight voice chat is audio-only");
    assert!(matches!(
        err,
        GroupCallBuildError::LightweightVideoNotSupported
    ));
}

#[test]
fn lobby_query_and_join_are_distinct() {
    let creator = jid("100001", 1);
    let lobby = build_lobby("CID", &creator, false, "REQ-LOBBY").expect("lobby");
    assert_eq!(action(&lobby).tag, "lobby");
    assert!(action(&lobby).attrs.get("query").is_none());
    let identity = action(&lobby).as_node_ref();
    assert_eq!(
        identity.attrs().optional_string("call-id").as_deref(),
        Some("CID")
    );
    assert_eq!(
        identity.attrs().optional_jid("call-creator"),
        Some(creator.clone())
    );

    let lobby_query = build_lobby("CID", &creator, true, "REQ-LOBBY-Q").expect("lobby query");
    assert_eq!(action(&lobby_query).tag, "lobby");
    assert_eq!(
        action(&lobby_query)
            .attrs
            .get("query")
            .map(|v| v.as_str())
            .as_deref(),
        Some("1")
    );
}

#[test]
fn wave_keeps_the_silence_reason_before_the_destination_and_roster() {
    let creator = jid("100001", 1);
    let target = Jid::lid("400004");
    let devices = [jid("400004", 4)];
    let roster = [participant("100001", 1, &CAPABILITY_OFFER)];
    let node = build_voice_chat_wave(&GroupInviteOfferParams {
        call_id: "CID",
        id: "REQ",
        to: &target,
        call_creator: &creator,
        target_devices: &devices,
        participants: &roster,
        video: false,
        device_orientation: 0,
    })
    .unwrap();
    let offer = action(&node);
    assert_eq!(
        child_tags(offer),
        ["audio", "silence", "net", "destination", "group_info"]
    );
    assert_eq!(
        offer
            .as_node_ref()
            .get_optional_child("silence")
            .unwrap()
            .attrs()
            .optional_string("reason")
            .as_deref(),
        Some("vc_wave")
    );
}
