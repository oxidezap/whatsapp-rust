//! Deterministic client costs sampled from the paced workloads.
//! Sender rows end at an encrypted sink. The live runner checks every recipient.
//! Media is profiled separately so a large document cannot hide text costs.
use bench_integration::plan::{Action, Chat, File, Kind, Plan};
use bench_integration::traffic::{quote, send_edit, text};
use divan::{Bencher, black_box};
use whatsapp_rust::{
    bench_support::{DmAddressing, DmSendHarness, GroupSendHarness},
    wacore::{
        download::{DownloadUtils, MediaKey, MediaType},
        proto_helpers::{MessageBuilderExt, build_reaction_message},
        upload::encrypt_media_owned,
    },
    waproto::whatsapp as wa,
};

#[global_allocator]
static ALLOC: divan::AllocProfiler = divan::AllocProfiler::system();

fn main() {
    divan::main()
}

fn window(n: usize, name: &str) -> Vec<Action> {
    let phase = Plan::load(n)
        .expect("schedule")
        .phases
        .into_iter()
        .find(|p| p.name == name)
        .expect("phase");
    phase
        .events
        .into_iter()
        .filter(|e| e.at >= phase.warm && e.message())
        .collect()
}
fn direct() -> DmSendHarness {
    DmSendHarness::new(1, DmAddressing::Lid)
}

#[divan::bench(args=[50,250,500],sample_count=3,sample_size=1)]
fn direct_text_batch(b: Bencher, n: usize) {
    let events = window(n, "dm");
    b.with_inputs(direct).bench_local_refs(|dm| {
        for e in &events[..32] {
            dm.send_payload(wa::Message::text(text(black_box(*e))));
        }
    });
}

#[divan::bench(args=[50,250,500],sample_count=3,sample_size=1)]
fn group_32_batch(b: Bencher, n: usize) {
    let events = window(n, "group-32");
    b.with_inputs(|| GroupSendHarness::new(31))
        .bench_local_refs(|sender| {
            for e in &events[..16] {
                sender.send_payload(wa::Message::text(text(black_box(*e))));
            }
        });
}

/// One of the eight independent first sends, with the sender included in 256.
#[divan::bench(args=[50,250,500],sample_count=2,sample_size=1)]
fn first_group_256(b: Bencher, n: usize) {
    let events = window(n, "first-256");
    assert_eq!(events.len(), 8);
    b.with_inputs(|| GroupSendHarness::unsent(255))
        .bench_local_refs(|sender| {
            sender.send_payload(wa::Message::text(text(black_box(events[0]))));
        });
}

#[divan::bench(args=[50,250,500],sample_count=3,sample_size=1)]
fn mixed_chat_batch(b: Bencher, n: usize) {
    let plan = Plan::load(n).expect("schedule");
    let events: Vec<_> = window(n, "mixed")
        .into_iter()
        .filter(|e| !matches!(e.kind, Kind::Media(_)))
        .take(128)
        .collect();
    assert_eq!(events.len(), 128);
    b.with_inputs(|| {
        (
            direct(),
            GroupSendHarness::new(7),
            GroupSendHarness::new(31),
        )
    })
    .bench_local_refs(|(dm, small, medium)| {
        for e in &events {
            match e.chat {
                Chat::Group(i) => {
                    let group = match plan.groups[i].size {
                        8 => &*small,
                        32 => &*medium,
                        _ => unreachable!(),
                    };
                    match e.kind {
                        Kind::Text => group.send_payload(wa::Message::text(text(black_box(*e)))),
                        Kind::Quote { target, .. } => group.send_payload(quote(
                            *e,
                            target,
                            &whatsapp_rust::Jid::pn("12025550100"),
                        )),
                        _ => unreachable!("group action outside the frozen prefix"),
                    }
                }
                Chat::Direct(_) => match e.kind {
                    Kind::Text => dm.send_payload(wa::Message::text(text(black_box(*e)))),
                    Kind::Edit { target } => dm
                        .with_peer(async |client, to| send_edit(client, to, *e, target).await)
                        .expect("scheduled edit"),
                    Kind::Quote { target, .. } => dm.send_payload(quote(
                        *e,
                        target,
                        &whatsapp_rust::Jid::lid("100000000000002"),
                    )),
                    Kind::Reaction { target, .. } => {
                        let mut key = wa::MessageKey::default();
                        key.id = Some(format!("3EB0{target:018X}"));
                        key.from_me = Some(false);
                        key.remote_jid = Some("100000000000002@lid".into());
                        dm.send_payload(build_reaction_message(key, "👍", 1_700_000_000_000));
                    }
                    _ => unreachable!(),
                },
            }
        }
    });
}

#[divan::bench(args=[100_000,2_000_000,16_000_000],sample_count=3,sample_size=1)]
fn media_roundtrip(b: Bencher, len: usize) {
    let (kind, ty) = match len {
        100_000 => (File::Image, MediaType::Image),
        2_000_000 => (File::Video, MediaType::Video),
        16_000_000 => (File::Document, MediaType::Document),
        _ => unreachable!(),
    };
    let input: Vec<_> = (0..kind.len_bytes()).map(|i| i as u8).collect();
    let key = MediaKey::from_bytes([33; 32]);
    b.counter(divan::counter::BytesCount::new(len)).bench(|| {
        let blob =
            encrypt_media_owned(black_box(input.clone()), ty, Some(&key), None).expect("encrypt");
        let mut body = blob.data_to_upload;
        DownloadUtils::verify_and_decrypt_in_place_with_hashes(
            &mut body,
            key.as_bytes(),
            ty,
            Some(blob.file_enc_sha256.as_bytes()),
            Some(blob.file_sha256.as_bytes()),
        )
        .expect("authenticate");
        assert_eq!(body.len(), len);
        black_box(body)
    });
}
