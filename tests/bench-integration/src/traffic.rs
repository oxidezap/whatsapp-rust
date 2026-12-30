use super::service::request;
use super::{
    Fleet,
    plan::{Action, Chat, File, Kind, Phase, Plan},
};
use anyhow::{Context, Result, bail, ensure};
use futures::{TryStreamExt, stream};
use rand::{RngExt, SeedableRng, rngs::StdRng};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};
use tokio::time::{Instant, sleep_until, timeout};
use whatsapp_rust::{
    Client, EditOptions, Jid, MessageId, SendOptions, SendRequest, StanzaId, media,
    wacore::{
        download::MediaType,
        proto_helpers::{MessageBuilderExt, build_reaction_message},
        types::events::{Event, InboundMessage},
    },
    waproto::{protobuf::MessageField, whatsapp as wa},
};

pub struct Traffic<'a> {
    fleet: &'a Fleet,
    plan: &'a Plan,
    groups: Vec<Jid>,
    extra: Vec<Jid>,
    pool: Vec<(Vec<u8>, [u8; 32])>,
}

fn stanza(id: usize) -> String {
    format!("3EB0{id:018X}")
}

pub fn text(e: Action) -> String {
    let mut body = format!("#{} {} ", e.id, e.size);
    body.extend(
        "order update ready shipping address "
            .chars()
            .cycle()
            .take(e.size.saturating_sub(body.len())),
    );
    body
}

pub fn quote(event: Action, target: usize, author: &Jid) -> wa::Message {
    let mut context = wa::ContextInfo::default();
    context.stanza_id = Some(stanza(target));
    context.participant = Some(author.to_string());
    context.quoted_message = MessageField::some(wa::Message::text("quoted"));
    wa::Message::text_with_context(text(event), context)
}

pub async fn send_edit(client: &Client, to: &Jid, e: Action, target: usize) -> Result<()> {
    client
        .edit_message_raw(
            to.clone(),
            stanza(target),
            wa::Message::text(text(e)),
            EditOptions::default().with_stanza_id(StanzaId::try_from(stanza(e.id))?),
        )
        .await?;
    Ok(())
}

fn slot(kind: File, index: usize) -> usize {
    match kind {
        File::Image => index,
        File::Video => 4 + index,
        File::Document => 6,
    }
}

#[derive(Default)]
pub struct Delivery {
    pub notices: Vec<Duration>,
    pub downloads: Vec<Duration>,
    pub messages: Vec<Duration>,
    pub sends: usize,
    pub arrivals: usize,
    pub usage: crate::usage::Usage,
    pub late: bool,
}

impl<'a> Traffic<'a> {
    pub async fn prepare(fleet: &'a Fleet, plan: &'a Plan) -> Result<Self> {
        ensure!(fleet.clients.len() == plan.size);
        #[derive(Deserialize)]
        struct Groups {
            groups: Vec<String>,
        }
        #[derive(Deserialize)]
        struct Extra {
            accounts: Vec<String>,
        }
        let phones = fleet
            .clients
            .iter()
            .map(|c| c.pn().map(|p| p.user.to_string()).context("phone"))
            .collect::<Result<Vec<_>>>()?;
        #[derive(Deserialize)]
        struct Addresses {
            addresses: Vec<String>,
        }
        let ids: Addresses = request(json!({"op":"addresses", "accounts":phones})).await?;
        ensure!(
            ids.addresses
                .iter()
                .map(String::as_str)
                .eq(fleet.addresses.iter().map(|jid| jid.user.as_str())),
            "address mismatch"
        );
        let requested = plan
            .groups
            .iter()
            .enumerate()
            .map(|(i, g)| {
                json!({
                    "name":format!("group-{i}"),
                    "members":g.members.iter().map(|&j|&phones[j]).collect::<Vec<_>>(),
                    "extra":g.size-g.members.len(),
                })
            })
            .collect::<Vec<_>>();
        let ids: Groups = request(json!({"op":"groups","groups":requested})).await?;
        ensure!(
            ids.groups.len() == plan.groups.len()
                && ids
                    .groups
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    == ids.groups.len(),
            "group provisioning"
        );
        let groups = ids
            .groups
            .iter()
            .map(|s| s.parse::<Jid>())
            .collect::<Result<Vec<_>, _>>()?;
        let extra: Extra = request(json!({"op":"extra","count":groups.len()})).await?;
        ensure!(extra.accounts.len() == groups.len());
        ensure!(
            extra
                .accounts
                .iter()
                .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        );
        let extra = extra.accounts.into_iter().map(Jid::lid).collect();
        let pool = tokio::task::spawn_blocking(|| {
            let mut rng = StdRng::seed_from_u64(20261223);
            let mut pool = Vec::new();
            for file in [File::Image, File::Video, File::Document] {
                for _ in 0..match file {
                    File::Image => 4,
                    File::Video => 2,
                    File::Document => 1,
                } {
                    let mut data = vec![0; file.len_bytes()];
                    rng.fill(data.as_mut_slice());
                    let hash = Sha256::digest(&data).into();
                    pool.push((data, hash));
                }
            }
            pool
        })
        .await?;
        Ok(Self {
            fleet,
            plan,
            groups,
            pool,
            extra,
        })
    }

    fn destination(&self, chat: Chat) -> &Jid {
        match chat {
            Chat::Direct(i) => &self.fleet.addresses[i],
            Chat::Group(i) => &self.groups[i],
        }
    }

    async fn send(&self, e: Action) -> Result<()> {
        let client = &self.fleet.clients[e.from];
        let to = self.destination(e.chat);
        let msg = match e.kind {
            Kind::Text => wa::Message::text(text(e)),
            Kind::Typing => return Ok(client.chatstate().send_composing(to).await?),
            Kind::Add | Kind::Remove => {
                let Chat::Group(g) = e.chat else {
                    bail!("membership outside group")
                };
                let extra = [self
                    .extra
                    .get(g)
                    .context("missing inactive member")?
                    .clone()];
                let reply = if e.kind == Kind::Add {
                    client.groups().add_participants(to, &extra).await?
                } else {
                    client.groups().remove_participants(to, &extra).await?
                };
                ensure!(
                    reply.len() == 1 && reply[0].is_ok(),
                    "member change refused"
                );
                return Ok(());
            }
            Kind::Edit { target } => return send_edit(client, to, e, target).await,
            Kind::Reaction { target, author } => {
                let mut key = wa::MessageKey::default();
                key.remote_jid = Some(to.to_string());
                key.from_me = Some(false);
                key.id = Some(stanza(target));
                if matches!(e.chat, Chat::Group(_)) {
                    key.participant = Some(self.fleet.addresses[author].to_string())
                }
                build_reaction_message(key, "👍", whatsapp_rust::time::now_millis())
            }
            Kind::Quote { target, author } => quote(e, target, &self.fleet.addresses[author]),
            Kind::Media(kind) => {
                let ty = match kind {
                    File::Image => MediaType::Image,
                    File::Video => MediaType::Video,
                    File::Document => MediaType::Document,
                };
                let upload = client
                    .upload(
                        self.pool[slot(kind, e.size)].0.clone(),
                        ty,
                        Default::default(),
                    )
                    .await?;
                let caption = Some(format!("#{} {kind:?}", e.id));
                let thumbnail = || {
                    let mut bytes = vec![0; 1404];
                    bytes[..4].copy_from_slice(&[0xff, 0xd8, 0xff, 0xe0]);
                    Some(whatsapp_rust::wacore::types::byte_roles::JpegThumbnail::from_vec(bytes))
                };
                match kind {
                    File::Image => {
                        let mut o = media::ImageOptions::default();
                        o.caption = caption;
                        o.jpeg_thumbnail = thumbnail();
                        media::image_message(upload, o)
                    }
                    File::Video => {
                        let mut o = media::VideoOptions::default();
                        o.caption = caption;
                        o.jpeg_thumbnail = thumbnail();
                        media::video_message(upload, o)
                    }
                    File::Document => {
                        let mut o = media::DocumentOptions::default();
                        o.caption = caption;
                        o.file_name = Some("fixture.pdf".into());
                        o.mimetype = Some("application/pdf".into());
                        media::document_message(upload, o)
                    }
                }
            }
        };
        client
            .send(SendRequest::new(to, msg).with_options(
                SendOptions::default().with_message_id(MessageId::try_from(stanza(e.id))?),
            ))
            .await?;
        Ok(())
    }
}

impl Traffic<'_> {
    pub async fn run(&self, phase: &Phase) -> Result<Delivery> {
        let mut lanes = BTreeMap::new();
        let mut expected = HashMap::new();
        let mut report = Delivery::default();
        for &e in &phase.events {
            lanes
                .entry((e.from, e.chat, e.kind == Kind::Typing))
                .or_insert_with(Vec::new)
                .push(e);
            if !e.message() {
                continue;
            }
            if e.at >= phase.warm {
                report.sends += 1;
            }
            let mut add = |i| {
                expected.insert((e.id, i), e);
            };
            match e.chat {
                Chat::Direct(to) => add(to),
                Chat::Group(g) => {
                    for &member in &self.plan.groups[g].members {
                        if member != e.from {
                            add(member);
                        }
                    }
                }
            }
        }
        let sampler = crate::usage::Sampler::prepare().await?;
        let mut arrivals = Vec::with_capacity(expected.len());
        let start = Instant::now();
        let cold = phase.name == "first-256";
        let (drained, done) = tokio::sync::oneshot::channel();
        let lateness = std::cell::RefCell::new(Vec::new());
        let delays = &lateness;
        let send = stream::iter(lanes.into_values().map(Ok)).try_for_each_concurrent(
            None,
            |lane| async move {
                for e in lane {
                    sleep_until(start + e.at).await;
                    if e.message() && e.at + Duration::from_secs(5) >= phase.warm + phase.window {
                        delays
                            .borrow_mut()
                            .push(Instant::now().saturating_duration_since(start + e.at));
                    }
                    Box::pin(self.send(e))
                        .await
                        .with_context(|| format!("send {} {:?}", e.id, e.kind))?;
                }
                Ok::<_, anyhow::Error>(())
            },
        );
        let receive = async {
            let mut last = HashMap::new();
            let mut downloads = tokio::task::JoinSet::new();
            let mut reads = tokio::task::JoinSet::new();
            while !expected.is_empty() {
                let (receiver, at, event) = self.fleet.inbox.recv().await?;
                for (id, m) in deliveries(&event)? {
                    let e = expected.remove(&(id, receiver)).with_context(|| {
                        format!("unexpected or repeated delivery {id} to {receiver}")
                    })?;
                    let previous = last.insert((e.from, e.chat, receiver), e.at);
                    ensure!(
                        previous.is_none_or(|p| p <= e.at),
                        "out of order delivery {id}"
                    );
                    let client = &self.fleet.clients[receiver];
                    // CPU is charged to arrivals in the window, latency to sends due in it.
                    arrivals.push(at);
                    let latency = at.saturating_duration_since(start + e.at);
                    if let Kind::Media(file) = e.kind {
                        if e.at >= phase.warm {
                            report.notices.push(latency);
                        }
                        let client = client.clone();
                        let message = m.message.clone();
                        let hash = self.pool[slot(file, e.size)].1;
                        downloads.spawn(async move {
                            let data = download(&client, file, &message).await?;
                            let received = Instant::now();
                            let valid = tokio::task::spawn_blocking(move || {
                                data.len() == file.len_bytes()
                                    && Sha256::digest(data).as_slice() == hash
                            })
                            .await?;
                            ensure!(valid, "wrong media for {id}");
                            Ok::<_, anyhow::Error>((e.at, received))
                        });
                    } else {
                        check_payload(m, e)?;
                        if e.at >= phase.warm {
                            report.messages.push(latency);
                        }
                    }
                    if e.read() {
                        while let Some(r) = reads.try_join_next() {
                            r??;
                        }
                        let info = m.info.clone();
                        let client = client.clone();
                        reads.spawn(async move {
                            let source = &info.source;
                            client
                                .mark_as_read(
                                    &source.chat,
                                    source.is_group.then_some(&source.sender),
                                    &[info.id.as_ref()],
                                )
                                .await
                        });
                    }
                }
            }
            while let Some(r) = reads.join_next().await {
                r??;
            }
            while let Some(r) = downloads.join_next().await {
                let (due, done) = r??;
                if due >= phase.warm {
                    report.downloads.push(done.duration_since(start + due));
                }
            }
            Ok::<_, anyhow::Error>(())
        };
        let limit = phase.events.last().context("empty phase")?.at + Duration::from_secs(180);
        let replay = async {
            timeout(limit, async { tokio::try_join!(send, receive) })
                .await
                .with_context(|| format!("{} failed to drain within 180s", phase.name))??;
            let _ = drained.send(());
            Ok::<(), anyhow::Error>(())
        };
        let observe = sampler.observe(start + phase.warm, phase.window, cold.then_some(done));
        let (_, usage) = tokio::try_join!(replay, observe)?;
        // Leave the late-delivery grace period outside the measured window.
        validate_tail(
            &self.fleet.inbox,
            Instant::now() + Duration::from_millis(1200),
        )
        .await?;
        report.arrivals = arrivals
            .into_iter()
            .filter(|at| usage.contains(*at))
            .count();
        report.usage = usage;
        let mut lateness = lateness.into_inner();
        lateness.sort_unstable();
        report.late = lateness
            .get(lateness.len() / 2)
            .is_some_and(|&lag| lag > Duration::from_secs(1));
        Ok(report)
    }
}

fn message_number(id: &str) -> Option<usize> {
    (id.len() == 22)
        .then(|| id.strip_prefix("3EB0"))
        .flatten()
        .and_then(|s| usize::from_str_radix(s, 16).ok())
}

fn check_payload(m: &InboundMessage, e: Action) -> Result<()> {
    use whatsapp_rust::wacore::proto_helpers::MessageExt;
    let msg = &m.message;
    match e.kind {
        Kind::Text => ensure!(
            msg.text_content() == Some(text(e).as_str()),
            "wrong body {}",
            e.id
        ),
        Kind::Quote { target, .. } => {
            ensure!(msg.text_content() == Some(text(e).as_str()));
            ensure!(
                msg.context_info()
                    .and_then(|c| c.stanza_id.as_deref())
                    .and_then(message_number)
                    == Some(target)
            );
        }
        Kind::Edit { target } => {
            let inner = msg
                .edited_message
                .as_option()
                .and_then(|m| m.message.as_option())
                .unwrap_or(msg);
            let edit = inner.protocol_message.as_option().context("missing edit")?;
            ensure!(
                edit.key
                    .as_option()
                    .and_then(|k| k.id.as_deref())
                    .and_then(message_number)
                    == Some(target)
            );
            ensure!(
                edit.edited_message
                    .as_option()
                    .and_then(|m| m.text_content())
                    == Some(text(e).as_str())
            );
        }
        Kind::Reaction { target, .. } => {
            let reaction = msg
                .reaction_message
                .as_option()
                .context("missing reaction")?;
            ensure!(
                reaction.text.as_deref() == Some("👍")
                    && reaction
                        .key
                        .as_option()
                        .and_then(|k| k.id.as_deref())
                        .and_then(message_number)
                        == Some(target)
            );
        }
        _ => bail!("unexpected payload"),
    }
    Ok(())
}

async fn download(client: &Client, kind: File, msg: &wa::Message) -> Result<Vec<u8>> {
    let media: &dyn whatsapp_rust::download::Downloadable = match kind {
        File::Image => msg.image_message.as_option().context("image")?,
        File::Video => msg.video_message.as_option().context("video")?,
        File::Document => msg
            .document_message
            .as_option()
            .or_else(|| {
                msg.document_with_caption_message
                    .as_option()?
                    .message
                    .as_option()?
                    .document_message
                    .as_option()
            })
            .context("document")?,
    };
    Ok(client.download(media, Default::default()).await?)
}

fn deliveries(event: &Event) -> Result<impl Iterator<Item = (usize, &InboundMessage)>> {
    ensure!(
        !matches!(event, Event::UndecryptableMessage(_)),
        "undecryptable delivery"
    );
    Ok(event
        .messages()
        .filter(|m| !m.info.source.is_from_me)
        .filter_map(|m| Some((message_number(m.info.id.as_ref())?, m))))
}

async fn validate_tail(inbox: &super::Inbox, end: Instant) -> Result<()> {
    let check = |receiver: usize, event: &Event| {
        if let Some((id, _)) = deliveries(event)?.next() {
            bail!("unexpected or repeated delivery {id} to {receiver}");
        }
        Ok::<(), anyhow::Error>(())
    };
    while Instant::now() < end {
        let Ok(next) = tokio::time::timeout_at(end, inbox.recv()).await else {
            break;
        };
        let (receiver, _, event) = next?;
        check(receiver, &event)?;
    }
    // Bound the final pass to the backlog at the deadline, even under load.
    for _ in 0..inbox.len() {
        let (receiver, _, event) = inbox.try_recv()?;
        check(receiver, &event)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use whatsapp_rust::wacore::types::{
        events::{BatchOrigin, MessageBatch, UndecryptableMessage},
        message::MessageInfo,
    };

    #[tokio::test]
    async fn queued_failures_after_the_last_delivery_fail_the_phase() -> Result<()> {
        let info = Arc::new(MessageInfo {
            id: stanza(7).into(),
            ..Default::default()
        });
        let item = InboundMessage::builder()
            .info(info.clone())
            .message(Arc::new(wa::Message::text("repeat")))
            .build();
        let repeated = Event::Messages(
            MessageBatch::builder()
                .origin(BatchOrigin::Live)
                .messages(Arc::from([item]))
                .build(),
        );
        let failure = Event::UndecryptableMessage(
            UndecryptableMessage::builder()
                .info(info)
                .is_unavailable(false)
                .unavailable_type(Default::default())
                .decrypt_fail_mode(Default::default())
                .build(),
        );
        let (tx, rx) = async_channel::bounded(2);
        for event in [repeated, failure] {
            tx.send((0, Instant::now(), Arc::new(event))).await?;
            assert!(validate_tail(&rx, Instant::now()).await.is_err());
        }
        validate_tail(&rx, Instant::now()).await
    }
}
