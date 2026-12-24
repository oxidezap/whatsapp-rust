use crate::client::Client;
use crate::types::events::{Event, EventKind, Receipt};
use crate::types::message::MessageInfo;
use crate::types::presence::ReceiptType;
use log::debug;
use std::sync::Arc;
use wacore::protocol::nack::NackReason;
use wacore::types::message::MessageCategory;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::encoder::{ByteWriter, EncodeNode, Encoder};
use wacore_binary::{Jid, JidExt as _, NodeRef, NodeValue};

use wacore::stanza::wire_tags::StanzaTag;
use wacore_binary::OwnedNodeRef;

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum ReceiptError {
    #[error("{0}")]
    MessageRef(#[from] crate::MessageRefError),
    #[error("Failed to send read receipt: {0}")]
    Read(#[source] crate::client::ClientError),
    #[error("Failed to send played receipt: {0}")]
    Played(#[source] crate::client::ClientError),
}

impl std::fmt::Debug for ReceiptError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// Who learns of a read or played receipt: the sender (`read`/`played`) or only
/// the account's own devices (`read-self`/`played-self`). Both forms mark the
/// messages read on the account's other devices.
///
/// | Destination | `AccountPrivacy` | `Visible` | `SelfOnly` |
/// |---|---|---|---|
/// | Direct chat | `*-self` while `readreceipts` is `none`, else visible | visible | `*-self` |
/// | Group | visible | visible | `*-self` |
/// | Status, broadcast list | `*-self` while `readreceipts` is `none`, else visible | visible | `*-self` |
/// | Newsletter | `*-self` | `*-self` | `*-self` |
///
/// The default follows the persisted `readreceipts` value. A group stays
/// visible under `AccountPrivacy`. A newsletter always takes `*-self`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ReceiptVisibility {
    /// Follows the account's persisted `readreceipts` privacy. Used by
    /// [`Client::mark_as_read`] and [`Client::mark_as_played`].
    #[default]
    AccountPrivacy,
    /// The sender is told, whatever the stored privacy says. For a caller
    /// that has decided from its own read of the privacy setting.
    Visible,
    /// Only the account's own devices are told, in every chat. For a client
    /// whose own "send read receipts" choice is off while the account's
    /// privacy has them on, or that keeps its reads from a group. For a group
    /// this is Baileys' behaviour, not WA Web's.
    SelfOnly,
}

impl ReceiptVisibility {
    /// Whether a read/played receipt to `chat` takes the `-self` form.
    /// `account_hides` is the persisted `readreceipts == none` value and
    /// only `AccountPrivacy` reads it, for every non-group chat.
    fn self_only(self, chat: &Jid, account_hides: bool) -> bool {
        if chat.is_newsletter() {
            return true;
        }
        match self {
            Self::AccountPrivacy => account_hides && !chat.is_group(),
            Self::Visible => false,
            Self::SelfOnly => true,
        }
    }
}

/// Max message ids per read/played `<receipt>` stanza. WA Web's
/// `sendAggregateReceipts` splices ids into chunks of 256 and emits one receipt
/// per chunk, so a large catch-up doesn't produce one oversized stanza.
const MAX_RECEIPT_IDS_PER_STANZA: usize = 256;

/// Whether `chat` names a DM thread — the shape WA Web hands to
/// `handleChatSimpleReceipt`. Same exclusions as
/// [`MessageSource::is_self_fanout`](crate::types::message::MessageSource::is_self_fanout),
/// so the two cannot disagree on what counts as one.
fn is_peer_thread(chat: &Jid) -> bool {
    !chat.is_group() && !chat.is_status_broadcast() && !chat.is_newsletter()
}

fn is_receipt_user(jid: &Jid) -> bool {
    !jid.user.is_empty() && (jid.server.is_pn_family() || jid.server.is_lid_family())
}

fn receipt_sender_alt(sender: &Jid, pn: Option<Jid>) -> Option<Jid> {
    pn.filter(|pn| {
        sender.server.is_lid_family()
            && !sender.user.is_empty()
            && pn.server.is_pn_family()
            && !pn.user.is_empty()
    })
}

/// How a simple `<receipt>` is addressed once the author is known.
struct ReceiptAddressing {
    chat: Jid,
    recipient: Option<Jid>,
    is_from_me: bool,
    receipt_type: ReceiptType,
}

impl ReceiptAddressing {
    /// The receipt exactly as it arrived on the wire, for every shape this
    /// classification does not act on. `is_from_me` stays unset there rather
    /// than half-classifying: a consumer would otherwise find a receipt flagged
    /// as ours and still addressed to our own account.
    fn as_received(from: Jid, receipt_type: ReceiptType) -> Self {
        Self {
            chat: from,
            recipient: None,
            is_from_me: false,
            receipt_type,
        }
    }
}

/// Classify a simple `<receipt>` the way WA Web's `handleChatSimpleReceipt` and
/// `handleGroupSimpleReceipt` do — `h = !isSender && isMeAccount(author)`, where
/// the author is `from` on a DM and `participant` on a group. Extracted from the
/// handler so the addressing can be asserted without spinning a transport;
/// `author_is_own_account` is the caller's `is_own_jid` verdict on that author.
fn address_receipt(
    from: Jid,
    recipient: Option<Jid>,
    receipt_type: ReceiptType,
    is_group: bool,
    author_is_own_account: bool,
) -> ReceiptAddressing {
    // WAWebHandleStatusReceipt keeps the Status conversation and uses
    // `recipient` as the post author. The participant is the receipt actor,
    // including on own-device delivery receipts, not necessarily that author.
    if from.is_status_broadcast() {
        let receipt_type = if author_is_own_account {
            match receipt_type {
                ReceiptType::Read => ReceiptType::ReadSelf,
                ReceiptType::Played => ReceiptType::PlayedSelf,
                receipt_type => receipt_type,
            }
        } else {
            receipt_type
        };
        return ReceiptAddressing {
            chat: from,
            recipient: recipient.filter(is_receipt_user),
            is_from_me: author_is_own_account,
            receipt_type,
        };
    }
    if !author_is_own_account {
        return ReceiptAddressing::as_received(from, receipt_type);
    }

    // Only a read or a play is actionable when we authored it: WA Web gates the
    // self branch on `isReadOrPlayedReceipt` and drops every other flavour. Two
    // of the ones it drops matter here.
    //
    // A delivery we authored says one of our own devices received the message,
    // not that the peer did, so re-addressing it would put a delivered tick on
    // the peer's thread on our own device's behalf.
    //
    // A retry is the one receipt whose target another pipeline re-derives for
    // itself: `resolve_retry_chat_info` reads `chat` as the wire `from` to spot a
    // retry from one of our own devices, so handing it a chat we already
    // re-addressed makes it aim the re-encryption at the peer thread instead of
    // the device that asked for it.
    if !matches!(
        receipt_type,
        ReceiptType::Read | ReceiptType::ReadSelf | ReceiptType::Played | ReceiptType::PlayedSelf
    ) {
        return ReceiptAddressing::as_received(from, receipt_type);
    }

    // On a DM the thread is the peer named by `recipient`; `from` is our own
    // account, so keeping it would file the read under a thread with ourselves.
    // On a group the thread is already `from`, and the attribute names the author
    // of the read message rather than a recipient, so it is not carried as one.
    let (chat, recipient) = if is_group {
        (from, None)
    } else {
        match recipient {
            // WA Web rejects a self receipt that names no peer thread. We keep
            // the event rather than drop it, but exactly as it arrived: a
            // `ReadSelf` still addressed to our own account would advance read
            // state on a thread that is really us.
            None => {
                log::warn!(
                    "Own-account receipt from {} names no peer thread; leaving it unclassified",
                    from.observe()
                );
                return ReceiptAddressing::as_received(from, receipt_type);
            }
            Some(peer) if !is_peer_thread(&peer) => {
                log::warn!(
                    "Own-account receipt from {} names {} as its peer thread; \
                     leaving it unclassified",
                    from.observe(),
                    peer.observe()
                );
                return ReceiptAddressing::as_received(from, receipt_type);
            }
            Some(peer) => (peer.to_non_ad(), Some(peer)),
        }
    };

    // WA Web maps `read` and `read-self` onto one ack (`RECEIPT_TYPES_TO_ACK`):
    // the wire type does not carry self-ness, the author does. Folding it in
    // keeps that fact in the type consumers already branch on, so a read synced
    // from another device reaches the same handler whether or not this account
    // has read receipts enabled.
    let receipt_type = match receipt_type {
        ReceiptType::Read => ReceiptType::ReadSelf,
        ReceiptType::Played => ReceiptType::PlayedSelf,
        receipt_type => receipt_type,
    };

    ReceiptAddressing {
        chat,
        recipient,
        is_from_me: true,
        receipt_type,
    }
}

/// Pure builder for the delivery `<receipt>` node. Extracted so unit tests
/// can assert wire shape without spinning a transport. Mirrors WA Web's
/// `Send/DeliveryReceiptJob.js` — the participant gate there is
/// `(t.isGroup() || t.isBroadcast()) && r ? DEVICE_JID(r) : DROP_ATTR`, so
/// status broadcasts (isBroadcast = true) also carry the original poster's
/// JID. Without it the server can't map the ack back to the status owner.
/// `active=false` sends `type="inactive"` (not rendered as ticks), matching
/// whatsmeow's background companion. Peer/status keep their own type/context.
///
/// Self-fanout (`is_from_me` + a `recipient`) gets `type="sender"` + the
/// `recipient`, matching WA Web (`isMeAccount` author => SENDER) and whatsmeow.
/// The server's offline queue only drops a self-fanout on this sender receipt;
/// a bare transport `<ack>` is ignored and the stanza is replayed until a
/// ~50min GC closes the stream.
/// Builds a `<receipt type="played"|"played-self">` for voice/video notes,
/// mirroring WA Web `WAWebSendPlayedReceiptJob`: newsletters use `played-self`,
/// everything else `played`. The `participant` attr is set only for
/// group/broadcast chats; in DMs WA Web drops it (`r.isUser() ? null : author`).
/// `self_only` picks `played-self` (see [`ReceiptVisibility`]).
fn build_played_receipt_node(
    chat: &Jid,
    sender: Option<&Jid>,
    message_ids: &[&str],
    timestamp: &str,
    self_only: bool,
) -> wacore_binary::Node {
    let receipt_type = if self_only {
        ReceiptType::PlayedSelf
    } else {
        ReceiptType::Played
    };

    let mut builder = NodeBuilder::new("receipt")
        .attr("to", chat)
        .attr("type", receipt_type.as_wire_str())
        .attr("id", message_ids[0])
        .attr("t", timestamp);

    if (chat.is_group() || chat.is_status_broadcast() || chat.is_broadcast_list())
        && let Some(sender) = sender
    {
        builder = builder.attr("participant", sender);
    }

    if message_ids.len() > 1 {
        let items: Vec<wacore_binary::Node> = message_ids[1..]
            .iter()
            .map(|id| NodeBuilder::new("item").attr("id", *id).build())
            .collect();
        builder = builder.children(vec![NodeBuilder::new("list").children(items).build()]);
    }

    builder.build()
}

/// Pure builder for the read `<receipt>` node. Mirrors WA Web
/// `WAWebSendReadReceiptJob` + `sendAggregateReceipts`: newsletters use
/// `read-self`, everything else `read`; status reads carry `class="status"`
/// and, for a LID author, `peer_participant_pn` (the resolved LID->PN).
/// `self_only` picks `read-self` (see [`ReceiptVisibility`]).
/// Stamps the status marker onto a `<receipt>`, on both the read and the
/// delivery path.
///
/// The marker is the `class` attribute, not `context`. `sendAggregateReceipts`
/// computes `h = isStatusReceipt || to == STATUS_JID ? "status" : null` and
/// emits it as `class`; `WAWebSendDeliveryReceiptJob` reaches the same shape
/// from its own flag (`class: isStatusContext ? CUSTOM_STRING("status") :
/// DROP_ATTR`), and the IR carries the `class="status"` const of
/// `WASmaxOutReceiptStatusClassMixin`. `context` is a `<usync>` attribute in
/// WA Web and appears on no `<receipt>`.
///
/// Both builders go through here because writing the marker twice is how it
/// came to be wrong in both places at once.
fn with_status_class(builder: NodeBuilder) -> NodeBuilder {
    builder.attr(STATUS_RECEIPT_CLASS.0, STATUS_RECEIPT_CLASS.1)
}

const STATUS_RECEIPT_CLASS: (&str, &str) = ("class", "status");

fn build_read_receipt_node(
    chat: &Jid,
    sender: Option<&Jid>,
    message_ids: &[&str],
    timestamp: &str,
    peer_participant_pn: Option<&Jid>,
    self_only: bool,
) -> wacore_binary::Node {
    let receipt_type = if self_only {
        ReceiptType::ReadSelf
    } else {
        ReceiptType::Read
    };

    let mut builder = NodeBuilder::new("receipt")
        .attr("to", chat)
        .attr("type", receipt_type.as_wire_str())
        .attr("id", message_ids[0])
        .attr("t", timestamp);

    if let Some(sender) = sender {
        builder = builder.attr("participant", sender);
    }

    if chat.is_status_broadcast() {
        builder = with_status_class(builder);
        if let Some(pn) = peer_participant_pn {
            builder = builder.attr("peer_participant_pn", pn);
        }
    }

    if message_ids.len() > 1 {
        let items: Vec<wacore_binary::Node> = message_ids[1..]
            .iter()
            .map(|id| NodeBuilder::new("item").attr("id", *id).build())
            .collect();
        builder = builder.children(vec![NodeBuilder::new("list").children(items).build()]);
    }

    builder.build()
}

/// The `type` attr a delivery receipt carries for `info`, as a static wire
/// string (`None` = plain delivered, which omits the attr). Single source of
/// truth for both the receipt builder and the aggregation grouping key, so the
/// two can't drift apart.
fn delivery_receipt_type(info: &MessageInfo, active: bool) -> Option<&'static str> {
    let is_status = info.has_status_receipt_class();
    if info.category == MessageCategory::Peer {
        Some("peer_msg")
    } else if info.source.is_self_fanout() {
        Some("sender")
    } else if !active && !is_status {
        Some("inactive")
    } else {
        None
    }
}

enum DeliveryAttr<'a> {
    Jid(&'a Jid),
    Recipient(&'a Jid),
    Text(&'a str),
}

struct DeliveryReceipt<'a> {
    to: &'a Jid,
    receipt_type: Option<&'static str>,
    recipient: Option<&'a Jid>,
    participant: Option<&'a Jid>,
    status: bool,
    id: &'a str,
}

impl<'a> DeliveryReceipt<'a> {
    fn new(info: &'a MessageInfo, active: bool) -> Self {
        let status = info.has_status_receipt_class();
        let group_or_status = info.source.is_group || status;
        // Peer sync omits recipient. Sender receipts use a device-stripped JID.
        let recipient = if info.category != MessageCategory::Peer && info.source.is_self_fanout() {
            info.source.recipient.as_ref()
        } else {
            None
        };
        Self {
            // For DMs, echo the sender with its device qualifier.
            to: if group_or_status {
                &info.source.chat
            } else {
                &info.source.sender
            },
            receipt_type: delivery_receipt_type(info, active),
            recipient,
            participant: group_or_status.then_some(&info.source.sender),
            status,
            id: &info.id,
        }
    }

    fn base_attrs(&self) -> impl Iterator<Item = (&'static str, DeliveryAttr<'_>)> {
        [
            Some(("to", DeliveryAttr::Jid(self.to))),
            self.receipt_type
                .map(|value| ("type", DeliveryAttr::Text(value))),
            self.recipient
                .map(|jid| ("recipient", DeliveryAttr::Recipient(jid))),
            self.participant
                .map(|jid| ("participant", DeliveryAttr::Jid(jid))),
            self.status.then_some((
                STATUS_RECEIPT_CLASS.0,
                DeliveryAttr::Text(STATUS_RECEIPT_CLASS.1),
            )),
        ]
        .into_iter()
        .flatten()
    }

    fn builder(&self) -> NodeBuilder {
        NodeBuilder::new("receipt").attrs(self.base_attrs().map(|(key, value)| {
            let value = match value {
                DeliveryAttr::Jid(jid) => NodeValue::from(jid),
                DeliveryAttr::Recipient(jid) => NodeValue::from(jid.to_non_ad()),
                DeliveryAttr::Text(text) => NodeValue::from(text),
            };
            (key, value)
        }))
    }

    fn pack(&self) -> wacore_binary::Result<Vec<u8>> {
        let capacity = if self.participant.is_some() || self.recipient.is_some() {
            96
        } else {
            64
        };
        let mut payload = Vec::with_capacity(capacity);
        Encoder::new_vec(&mut payload)?.write_node(self)?;
        Ok(payload)
    }
}

impl EncodeNode for DeliveryReceipt<'_> {
    fn tag(&self) -> &str {
        "receipt"
    }

    fn attrs_len(&self) -> usize {
        2 + usize::from(self.receipt_type.is_some())
            + usize::from(self.recipient.is_some())
            + usize::from(self.participant.is_some())
            + usize::from(self.status)
    }

    fn has_content(&self) -> bool {
        false
    }

    fn encode_attrs<'a, W: ByteWriter>(
        &self,
        encoder: &mut Encoder<'a, W>,
    ) -> wacore_binary::Result<()> {
        for (key, value) in self.base_attrs() {
            encoder.write_string(key)?;
            match value {
                DeliveryAttr::Jid(jid) => encoder.write_jid_owned(jid)?,
                DeliveryAttr::Recipient(jid) => encoder.write_jid_owned(&jid.to_non_ad())?,
                DeliveryAttr::Text(text) => encoder.write_string(text)?,
            }
        }
        encoder.write_string("id")?;
        encoder.write_string(self.id)
    }

    fn encode_content<'a, W: ByteWriter>(
        &self,
        _: &mut Encoder<'a, W>,
    ) -> wacore_binary::Result<()> {
        Ok(())
    }
}

fn build_delivery_receipt_node(info: &MessageInfo, active: bool) -> wacore_binary::Node {
    DeliveryReceipt::new(info, active)
        .builder()
        .attr("id", &info.id)
        .build()
}

/// Delivery receipts buffered during an offline drain. The entries live
/// behind a pointer that stays `None` outside the offline window, so an
/// idle client retains no buffer storage; the epoch that fences a failed
/// flush's requeue lives on the client instead, because it must survive
/// the buffer being taken back: `clear` (connection reset, non-durable
/// tail) bumps it under the same lock that empties the entries, so a
/// flush task that fails after the clear cannot resurrect its receipts
/// into the next connection's aggregate — the server redelivers those
/// messages and they are re-acked fresh there.
#[derive(Default)]
pub(crate) struct OfflineReceiptBuffer {
    entries: Vec<Arc<MessageInfo>>,
}

impl OfflineReceiptBuffer {
    pub(crate) fn push(&mut self, info: Arc<MessageInfo>) {
        self.entries.push(info);
    }

    /// Take every entry.
    fn take(&mut self) -> Vec<Arc<MessageInfo>> {
        std::mem::take(&mut self.entries)
    }

    fn take_matching(&mut self, infos: &[usize]) -> Vec<Arc<MessageInfo>> {
        let mut taken = Vec::new();
        self.entries.retain(|entry| {
            if infos.contains(&(Arc::as_ptr(entry) as usize)) {
                taken.push(Arc::clone(entry));
                false
            } else {
                true
            }
        });
        taken
    }

    /// Put failed entries back ahead of newer ones.
    fn requeue(&mut self, mut failed: Vec<Arc<MessageInfo>>) {
        failed.append(&mut self.entries);
        self.entries = failed;
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn capacity(&self) -> usize {
        self.entries.capacity()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Arc<MessageInfo>> {
        self.entries.iter()
    }
}

/// One buffered-offline delivery group: every entry shares identical
/// receipt-level attrs, derived from the representative `rep`. Entries are
/// indices into the flushed batch, so a failed chunk requeues exactly its
/// own messages. Peer groups always contain a single message in `rep`, so
/// their `indices` stays empty and `rep_index` names it.
struct DeliveryReceiptGroup<'a> {
    rep: &'a MessageInfo,
    rep_index: usize,
    indices: Vec<usize>,
}

/// Group buffered offline messages in first-appearance order. Non-peer groups
/// map to aggregate `<receipt>` stanzas (WA Web `sendAggregateOfflineReceipts`
/// groups by chat and author); peer groups map to individual receipts.
/// The key covers every input that varies the receipt-level attrs
/// for a fixed `active`: the `to` JID, the participant (group/status author),
/// the type attr, and the self-fanout recipient. Splitting more finely than
/// WA Web (e.g. on recipient device) is always wire-safe; merging across any
/// of these would corrupt the receipt. Keys are borrowed, no per-entry
/// allocation beyond the non-peer indices vec.
fn group_delivery_receipts<'a>(
    infos: &'a [Arc<MessageInfo>],
    active: bool,
) -> Vec<DeliveryReceiptGroup<'a>> {
    #[derive(PartialEq, Eq, Hash)]
    struct Key<'a> {
        status_class: bool,
        to: &'a Jid,
        participant: Option<&'a Jid>,
        receipt_type: Option<&'static str>,
        recipient: Option<&'a Jid>,
    }

    let mut index: std::collections::HashMap<Key, usize> = std::collections::HashMap::new();
    // An offline backlog is many messages over few chats, so growing each
    // group's indices one entry at a time was this function's churn. Counting
    // first lets every indices vec be allocated once at its final length.
    let mut heads: Vec<(&'a MessageInfo, usize, usize)> = Vec::new();
    let mut slots: Vec<usize> = Vec::with_capacity(infos.len());
    for (entry_index, info) in infos.iter().enumerate() {
        // Aggregate syntax supports peer_msg, but that does not establish that
        // the server consumes its list ids in this offline flow (issue #1619).
        // Keep peers buffered until the same durable flush, then preserve each
        // original id at the receipt root, as on the live peer path.
        if info.category == MessageCategory::Peer {
            slots.push(heads.len());
            heads.push((info, entry_index, 0));
            continue;
        }
        let is_status = info.has_status_receipt_class();
        let is_group_like = info.source.is_group || is_status;
        let sender_receipt = info.source.is_self_fanout() && info.category != MessageCategory::Peer;
        let key = Key {
            status_class: is_status,
            to: if is_group_like {
                &info.source.chat
            } else {
                &info.source.sender
            },
            participant: is_group_like.then_some(&info.source.sender),
            receipt_type: delivery_receipt_type(info, active),
            recipient: if sender_receipt {
                info.source.recipient.as_ref()
            } else {
                None
            },
        };
        let slot = match index.entry(key) {
            std::collections::hash_map::Entry::Occupied(e) => *e.get(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let slot = heads.len();
                e.insert(slot);
                heads.push((info, entry_index, 0));
                slot
            }
        };
        heads[slot].2 += 1;
        slots.push(slot);
    }

    let mut groups: Vec<DeliveryReceiptGroup<'a>> = heads
        .iter()
        .map(|&(rep, rep_index, count)| DeliveryReceiptGroup {
            rep,
            rep_index,
            indices: Vec::with_capacity(count),
        })
        .collect();
    for (entry_index, (info, &slot)) in infos.iter().zip(&slots).enumerate() {
        if info.category != MessageCategory::Peer {
            groups[slot].indices.push(entry_index);
        }
    }
    groups
}

/// Aggregate delivery `<receipt>` nodes for one group, chunked at
/// [`MAX_RECEIPT_IDS_PER_STANZA`]: per chunk the first id is the `id` attr and
/// the rest become `<list><item id=.../></list>`, the same shape WA Web's
/// `sendAggregateReceipts` emits and `collect_simple_message_ids` parses on
/// ingest. `t` mirrors the offline aggregate path passing `unixTime()`.
fn build_aggregate_delivery_receipt_node(
    rep: &MessageInfo,
    infos: &[Arc<MessageInfo>],
    chunk: &[usize],
    active: bool,
    timestamp: &str,
) -> wacore_binary::Node {
    let mut builder = DeliveryReceipt::new(rep, active)
        .builder()
        .attr("id", &infos[chunk[0]].id)
        .attr("t", timestamp);
    if chunk.len() > 1 {
        let items: Vec<wacore_binary::Node> = chunk[1..]
            .iter()
            .map(|&index| {
                NodeBuilder::new("item")
                    .attr("id", &infos[index].id)
                    .build()
            })
            .collect();
        builder = builder.children(vec![NodeBuilder::new("list").children(items).build()]);
    }
    builder.build()
}

#[cfg(test)]
fn build_aggregate_delivery_receipt_nodes(
    rep: &MessageInfo,
    infos: &[Arc<MessageInfo>],
    indices: &[usize],
    active: bool,
    timestamp: &str,
) -> Vec<wacore_binary::Node> {
    indices
        .chunks(MAX_RECEIPT_IDS_PER_STANZA)
        .map(|chunk| build_aggregate_delivery_receipt_node(rep, infos, chunk, active, timestamp))
        .collect()
}

trait NackSource {
    fn class(&self, reason: NackReason) -> Result<&str, crate::features::StanzaResponseError>;
    fn id(&self) -> Result<NodeValue, crate::features::StanzaResponseError>;
    fn to(&self) -> Result<NodeValue, crate::features::StanzaResponseError>;
    fn participant(&self) -> Option<NodeValue>;
    fn stanza_type(&self) -> Option<NodeValue>;
}

impl NackSource for NodeRef<'_> {
    fn class(&self, reason: NackReason) -> Result<&str, crate::features::StanzaResponseError> {
        if reason == NackReason::UnrecognizedStanza
            || matches!(
                StanzaTag::try_from(self.tag.as_ref()),
                Ok(StanzaTag::Message
                    | StanzaTag::Status
                    | StanzaTag::Notification
                    | StanzaTag::Receipt)
            )
        {
            Ok(self.tag.as_ref())
        } else {
            Err(crate::features::StanzaResponseError::UnsupportedStanzaClass)
        }
    }

    fn id(&self) -> Result<NodeValue, crate::features::StanzaResponseError> {
        crate::features::required_stanza_attr(self, "id").map(|value| value.to_node_value())
    }

    fn to(&self) -> Result<NodeValue, crate::features::StanzaResponseError> {
        crate::features::required_stanza_attr(self, "from").map(|value| value.to_node_value())
    }

    fn participant(&self) -> Option<NodeValue> {
        self.get_attr("participant")
            .map(|value| value.to_node_value())
    }

    fn stanza_type(&self) -> Option<NodeValue> {
        self.get_attr("type").map(|value| value.to_node_value())
    }
}

impl NackSource for MessageInfo {
    fn class(&self, _reason: NackReason) -> Result<&str, crate::features::StanzaResponseError> {
        Ok(if self.is_status_stanza {
            "status"
        } else {
            "message"
        })
    }

    fn id(&self) -> Result<NodeValue, crate::features::StanzaResponseError> {
        if self.id.is_empty() {
            Err(crate::features::StanzaResponseError::MissingAttribute("id"))
        } else {
            Ok(NodeValue::from(&self.id))
        }
    }

    fn to(&self) -> Result<NodeValue, crate::features::StanzaResponseError> {
        Ok(NodeValue::from(&self.source.chat))
    }

    fn participant(&self) -> Option<NodeValue> {
        (self.source.is_group || self.source.chat.is_status_broadcast())
            .then(|| NodeValue::from(&self.source.sender))
    }

    fn stanza_type(&self) -> Option<NodeValue> {
        self.r#type
            .as_ref()
            .map(|stanza_type| NodeValue::from(stanza_type.as_str()))
    }
}

/// Build the canonical rejection for either an original stanza or parsed
/// message metadata. `failure_reason` is valid only for `InvalidProtobuf`.
fn build_nack_node<S: NackSource + ?Sized>(
    source: &S,
    own_pn: &Jid,
    reason: NackReason,
    failure_reason: Option<i32>,
) -> Result<wacore_binary::Node, crate::features::StanzaResponseError> {
    let mut builder = NodeBuilder::new("ack")
        .attr("class", source.class(reason)?)
        .attr("id", source.id()?)
        .attr("from", own_pn)
        .attr("to", source.to()?)
        .attr("error", reason.code());

    if let Some(participant) = source.participant() {
        builder = builder.attr("participant", participant);
    }

    if let Some(stanza_type) = source.stanza_type() {
        builder = builder.attr("type", stanza_type);
    }

    if reason == NackReason::InvalidProtobuf
        && let Some(code) = failure_reason
    {
        let meta = NodeBuilder::new("meta")
            .attr("failure_reason", code)
            .build();
        builder = builder.children(vec![meta]);
    }

    Ok(builder.build())
}

impl Client {
    pub(crate) fn should_send_delivery_receipt(info: &MessageInfo) -> bool {
        if info.id.is_empty() || info.source.chat.is_newsletter() {
            return false;
        }

        // WA Web sends type="peer_msg" delivery receipts for self-synced
        // messages (category="peer").  These tell the primary phone that
        // this companion device received the message.
        // For all other messages, skip receipts for our own messages.
        //
        // status@broadcast: WA Web sends `<receipt class="status">`; the
        // marker is stamped by `with_status_class`, which says why.
        //
        // Self-fanout (own message echoed back, carrying a `recipient`) needs a
        // sender receipt to drain the offline queue; without it the server
        // replays it until a ~50min GC closes the stream. A recipient-less own
        // message (self-note) stays skipped. See `build_delivery_receipt_node`.
        info.category == MessageCategory::Peer
            || !info.source.is_from_me
            || info.source.is_self_fanout()
    }

    #[cfg(test)]
    async fn handle_receipt(self: &Arc<Self>, node: Arc<OwnedNodeRef>) {
        self.handle_receipt_inline(node);
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(name = "wa.receipt.handle", level = "debug", skip_all)
    )]
    pub(crate) fn handle_receipt_inline(self: &Arc<Self>, node: Arc<OwnedNodeRef>) {
        let nr = node.get();
        let mut attrs = nr.attrs();
        // `type` is read before anything else because it is the only attribute
        // the subscriber gate below needs, and this runs on the read loop: a
        // client with no Receipt handler is meant to leave here having parsed
        // one attribute, not the whole stanza. `<receipt>` reaches this
        // function inline exactly when nothing is subscribed
        // (`processes_inline`), so that is the common case, not the rare one.
        let receipt_type_cow = attrs.optional_string("type");
        let receipt_type_str = receipt_type_cow.as_deref().unwrap_or("delivery");
        let receipt_type = ReceiptType::parse(receipt_type_str);
        // `id` is the one other attribute read ahead of the gate: a receipt
        // without one is a protocol error worth the warning whether or not
        // anything is subscribed, and the read is a single inline copy.
        let stanza_id = match attrs.optional_string("id") {
            Some(id) => wacore_binary::MessageId::from(id.as_ref()),
            None => {
                log::warn!("Receipt stanza missing required 'id' attribute");
                return;
            }
        };
        // Retries feed the resend pipeline whether or not anything listens.
        // Every other receipt, `enc_rekey_retry` included (its branch below
        // only logs and dispatches), exists only to become an `Event::Receipt`,
        // which `dispatch` drops on the floor without a subscriber — so
        // without one, stop before the `from` JID, the `<participants>` scan
        // (one `Jid` pair per member of a group read) and the message-id list.
        //
        // Gating on the raw parsed type is what lets the gate come first:
        // `downgrade_for_feature_incapable` below only ever rewrites
        // `Delivered` to `Sent`, so no stanza it touches can turn into the
        // `Retry` this gate lets through.
        if receipt_type != ReceiptType::Retry
            && !self.core.event_bus.has_handler_for(EventKind::Receipt)
        {
            return;
        }
        let from = attrs.jid("from");
        let participant = attrs.optional_jid("participant");
        let recipient = attrs.optional_jid("recipient");
        // Explicit alternate of the receipt actor; never infer a missing PN.
        let participant_pn = attrs.optional_jid("participant_pn");
        // Present when this receipt was drained from the offline queue on reconnect.
        let offline = attrs.optional_string("offline").is_some();
        let stanza_ts = attrs
            .optional_u64("t")
            .and_then(|t| i64::try_from(t).ok())
            .and_then(wacore::time::from_secs)
            .unwrap_or_else(|| self.runtime.wall_time_utc());

        // WA Web downgrades a delivery ack to "sent" (not delivered) when the receipt carries
        // <error reason="lid" type="feature-incapable"> (the LID peer can't receive it).
        let receipt_type =
            wacore::stanza::receipt::downgrade_for_feature_incapable(nr, receipt_type);
        let is_view = receipt_type_str == "view";
        let is_group = from.is_group();
        let default_sender = if is_group {
            participant.unwrap_or_else(|| from.clone())
        } else if from.is_status_broadcast() {
            participant
                .filter(is_receipt_user)
                .unwrap_or_else(|| from.clone())
        } else {
            from.clone()
        };

        // Aggregated shape (`<participants>` child): WAWebHandleMsgReceiptParser
        // produces one entry per `<user>`. Fan out into one Receipt event per
        // user so per-user type/timestamp/sender are not lost. Retries and
        // enc_rekey_retry never use the aggregated shape, so this short-circuits
        // before the retry pipeline below.
        //
        // Aggregate parsing never reads `recipient`. Status and group
        // deaggregation still classify each actor through the same handler as
        // the simple shape, so a read our own account authored in a group is
        // a `ReadSelf` there too; no stanza-level recipient may be assigned
        // to those individual receipts.
        if let Some(part_node) = nr.get_optional_child("participants") {
            let (agg_msg_id, agg_key, users) =
                wacore::stanza::receipt::parse_participants(part_node);
            // The event's `message_ids` are owned `MessageId`s, so the borrowed
            // id is copied into one (inline on 64-bit targets for an ordinary
            // 22-character id) once here instead of cloning both candidates
            // first.
            let fan_out_id: wacore_binary::MessageId = agg_msg_id
                .as_deref()
                .or(agg_key.as_deref())
                .map(wacore_binary::MessageId::from)
                .unwrap_or_else(|| stanza_id.clone());
            debug!(
                "Aggregated receipt from {}: stanza={stanza_id} \
                 message_id={agg_msg_id:?} key={agg_key:?} users={}",
                from.observe(),
                users.len()
            );
            for user in users {
                // Missing `<user t>` means the server didn't disambiguate the
                // per-user time; fall back to the stanza-level `t`.
                let user_ts = user
                    .timestamp
                    .and_then(|t| i64::try_from(t).ok())
                    .and_then(wacore::time::from_secs)
                    .unwrap_or(stanza_ts);
                // aggregated_by_message: each <user> carries its own type;
                // aggregated_by_type: all users share the receipt-level type.
                let effective_type = match user.r#type.as_deref() {
                    // Apply the receipt-level feature-incapable downgrade to the per-user type
                    // too, so an aggregated delivery receipt with a feature-incapable LID
                    // participant doesn't re-emit a delivered tick for it.
                    Some(t) => wacore::stanza::receipt::downgrade_for_feature_incapable(
                        nr,
                        ReceiptType::parse(t),
                    ),
                    None => receipt_type.clone(),
                };
                let addressing = if from.is_status_broadcast() || is_group {
                    address_receipt(
                        from.clone(),
                        None,
                        effective_type,
                        is_group,
                        self.is_own_jid(&user.jid),
                    )
                } else {
                    ReceiptAddressing::as_received(from.clone(), effective_type)
                };
                let sender_alt = receipt_sender_alt(&user.jid, user.participant_pn);
                let r = Receipt::builder()
                    .message_ids(vec![fan_out_id.clone()])
                    .source(crate::types::message::MessageSource {
                        chat: addressing.chat,
                        sender: user.jid,
                        sender_alt,
                        is_from_me: addressing.is_from_me,
                        recipient: addressing.recipient,
                        ..Default::default()
                    })
                    .timestamp(user_ts)
                    .r#type(addressing.receipt_type)
                    .offline(offline)
                    .build();
                self.core.event_bus.dispatch(Event::Receipt(r));
            }
            return;
        }

        // Simple receipt: collect `<list><item id=.../>` items plus the stanza
        // id (for non-view receipts), matching the JS p() branch.
        let message_ids =
            wacore::stanza::receipt::collect_simple_message_ids(nr, stanza_id, is_view);

        debug!(
            "Received receipt type '{receipt_type:?}' for {} message(s) from {}",
            message_ids.len(),
            from.observe()
        );

        // A chat read on another of our own devices comes back as a receipt our
        // own account authored: `from` on a DM, `participant` on a group/Status —
        // which is exactly what `default_sender` already holds.
        let addressing = address_receipt(
            from,
            recipient,
            receipt_type,
            is_group,
            self.is_own_jid(&default_sender),
        );

        let sender_alt = receipt_sender_alt(&default_sender, participant_pn);
        let receipt = Receipt::builder()
            .message_ids(message_ids)
            .source(crate::types::message::MessageSource {
                chat: addressing.chat,
                sender: default_sender,
                is_from_me: addressing.is_from_me,
                recipient: addressing.recipient,
                sender_alt,
                ..Default::default()
            })
            .timestamp(stanza_ts)
            .r#type(addressing.receipt_type)
            .offline(offline)
            .build();

        if receipt.r#type == ReceiptType::Retry {
            self.spawn_admitted_retry_task(move |permit| {
                let client_clone = Arc::clone(self);
                async move {
                    if let Err(e) = client_clone
                        .handle_admitted_retry_receipt(&receipt, &node, &permit)
                        .await
                    {
                        log::warn!(
                            "Failed to handle retry receipt for {}: {:?}",
                            receipt.message_ids[0],
                            e
                        );
                    }
                }
            });
        } else if receipt.r#type == ReceiptType::EncRekeyRetry {
            // WA Web: both "retry" and "enc_rekey_retry" route through
            // handleMessageRetryRequest, but enc_rekey_retry branches to the
            // VoIP stack's resendEncRekeyRetry(peerJid, retryCount).
            // Since we don't have a VoIP stack yet, log and dispatch as a
            // Receipt event so consumers can observe it. When VoIP is
            // implemented (#345), this will route to the VoIP re-key handler.
            if let Some(child) = nr.get_optional_child("enc_rekey") {
                let mut child_attrs = child.attrs();
                log::debug!(
                    "Received enc_rekey_retry receipt for call-id={} from {} \
                     (call-creator={}, count={}). VoIP not implemented, forwarding as event.",
                    child_attrs
                        .optional_string("call-id")
                        .as_deref()
                        .unwrap_or_default(),
                    receipt.source.chat.observe(),
                    child_attrs
                        .optional_string("call-creator")
                        .as_deref()
                        .unwrap_or_default(),
                    child_attrs
                        .optional_string("count")
                        .and_then(|s| s.parse::<u8>().ok())
                        .unwrap_or(1),
                );
            }
            self.core.event_bus.dispatch(Event::Receipt(receipt));
        } else {
            self.core.event_bus.dispatch(Event::Receipt(receipt));
        }
    }

    /// Sends a delivery receipt to the sender of a message.
    ///
    /// Eligibility lives in [`Self::should_send_delivery_receipt`]; the wire
    /// shape is assembled by [`build_delivery_receipt_node`]. Coverage:
    ///
    /// - Direct messages (DMs) — `<receipt>` to the sender's JID.
    /// - Group messages — `<receipt participant=...>` to the group JID.
    /// - Peer device messages (`category="peer"`) — `<receipt type="peer_msg">`
    ///   to acknowledge self-synced messages from the primary phone.
    /// - Status broadcasts — `<receipt class="status">`; these are NOT
    ///   skipped anymore. Why `class` and not `context` is stated once, at
    ///   `with_status_class`.
    /// - Newsletters and messages without an ID are skipped (newsletters are
    ///   handled by the ack gate, not here).
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.receipt.send_delivery", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), sender = %info.source.sender.observe(), msg_id = %info.id)))]
    pub(crate) async fn send_delivery_receipt(&self, info: &MessageInfo) {
        let Some(frame) = self.prepare_delivery_receipt(info) else {
            return;
        };
        if let Err(e) = self.send_raw_bytes(frame).await
            && !matches!(e, crate::client::ClientError::NotConnected)
        {
            log::warn!(target: "Client/Receipt", "Failed to send delivery receipt for message {}: {:?}", info.id, e);
        }
    }

    /// Everything [`Self::send_delivery_receipt`] does short of the send: the
    /// eligibility, logging and wire encoding. Returns
    /// `None` when no receipt is owed. Split out so the receipt worker can
    /// prepare a whole burst before touching the socket.
    pub(crate) fn prepare_delivery_receipt(&self, info: &MessageInfo) -> Option<Vec<u8>> {
        if !Self::should_send_delivery_receipt(info) {
            return None;
        }

        let active = self.receipts_are_active();

        // Mirror build_delivery_receipt_node's type selection so the log is
        // accurate (a passive companion emits `inactive`, not `delivery`).
        let receipt_kind = if info.category == MessageCategory::Peer {
            ReceiptType::PeerMsg
        } else if info.source.is_self_fanout() {
            ReceiptType::Sender
        } else if !active && !info.source.chat.is_status_broadcast() {
            ReceiptType::Inactive
        } else {
            ReceiptType::Delivered
        };
        debug!(target: "Client/Receipt", "Sending {} receipt for message {} to {}",
            receipt_kind.as_wire_str(), info.id, info.source.sender.observe());

        let packed = if self.sent_node_observed() {
            self.marshal_node_for_send(build_delivery_receipt_node(info, active))
        } else {
            DeliveryReceipt::new(info, active)
                .pack()
                .map_err(|error| crate::socket::SocketError::Marshal(error).into())
        };
        packed.inspect_err(|e| {
                log::warn!(target: "Client/Receipt", "Failed to marshal delivery receipt for message {}: {:?}", info.id, e);
            })
            .ok()
    }

    /// Buffer an offline-drained message's delivery receipt until a durable
    /// drain flush. Returns `false` once the batcher is live, so the caller
    /// falls back to the live 1:1 receipt. The batcher mode is checked under
    /// the buffer lock; the processing permit serializes receipt admission
    /// with the drain finisher's durable flush and mode transition.
    pub(crate) fn try_buffer_offline_receipt(&self, info: &Arc<MessageInfo>) -> bool {
        let mut buffer = self
            .offline_receipt_buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Batcher still active covers the deferred drain→live window: the
        // completion flag is already set there, but SKDM-only stanzas keep
        // mutating cache-only sender-key state, and a 1:1 receipt for one of
        // them before the deferred retry flushes would trade a redeliverable
        // failure for a crash-permanent one. Completion of the deferred
        // transition flushes this buffer (after its durable flush).
        if !self.inbound_commit_batch.is_active() {
            return false;
        }
        buffer
            .get_or_insert_with(Default::default)
            .push(Arc::clone(info));
        true
    }

    /// Drain the offline receipt buffer, sending peer receipts individually
    /// and other receipts aggregated per (chat, author, type, recipient),
    /// chunked at 256 ids. The drain takes the buffer so no capacity is
    /// retained between offline windows, and the send runs as an
    /// `outbound_flush` task so shutdown flushes it like any other receipt
    /// (issue #571). A stanza whose send fails requeues exactly its own
    /// entries for the next flush (the next drain snapshot, or the
    /// teardown/shutdown drain); successes are never resent.
    pub(crate) fn flush_offline_receipts(&self) {
        let (epoch, infos) = {
            let mut buffer = self
                .offline_receipt_buffer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let epoch = self
                .offline_receipt_epoch
                .load(std::sync::atomic::Ordering::Acquire);
            let infos = buffer
                .take()
                .map_or_else(Vec::new, |mut buffer| buffer.take());
            (epoch, infos)
        };
        self.flush_offline_receipt_batch(epoch, infos);
    }

    /// Flush only the named buffered receipts, leaving newer entries
    /// buffered until their own durable boundary.
    pub(crate) fn flush_offline_receipts_for(&self, infos: &[usize]) -> bool {
        let (epoch, infos) = {
            let mut buffer = self
                .offline_receipt_buffer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let epoch = self
                .offline_receipt_epoch
                .load(std::sync::atomic::Ordering::Acquire);
            let infos = buffer
                .as_deref_mut()
                .map_or_else(Vec::new, |buffer| buffer.take_matching(infos));
            if buffer.as_ref().is_some_and(|buffer| buffer.is_empty()) {
                *buffer = None;
            }
            (epoch, infos)
        };
        let flushed = !infos.is_empty();
        self.flush_offline_receipt_batch(epoch, infos);
        flushed
    }

    fn flush_offline_receipt_batch(&self, epoch: u64, infos: Vec<Arc<MessageInfo>>) {
        if infos.is_empty() {
            return;
        }
        let Some(client) = self.self_weak.get().and_then(std::sync::Weak::upgrade) else {
            // Shutdown teardown: receipts stay unsent and the server
            // redelivers the messages on the next connect.
            return;
        };
        self.outbound_flush.spawn(&*self.runtime, async move {
            let active = client.receipts_are_active();
            let timestamp = client.runtime.wall_time_secs().to_string();
            let groups = group_delivery_receipts(&infos, active);
            debug!(
                target: "Client/Receipt",
                "Flushing {} offline delivery receipts as {} stanza group(s)",
                infos.len(),
                groups.len()
            );
            let mut failed: Vec<usize> = Vec::new();
            for group in &groups {
                if group.rep.category == MessageCategory::Peer {
                    if let Err(e) = client
                        .send_node(build_delivery_receipt_node(group.rep, active))
                        .await
                    {
                        if !matches!(e, crate::client::ClientError::NotConnected) {
                            log::warn!(
                                target: "Client/Receipt",
                                "Failed to send offline peer delivery receipt for message {} in chat {}: {:?}",
                                group.rep.id,
                                group.rep.source.chat.observe(),
                                e
                            );
                        }
                        failed.push(group.rep_index);
                    }
                    continue;
                }
                // One chunk built at a time: a large backlog must not
                // materialize every stanza before the first send.
                for chunk in group.indices.chunks(MAX_RECEIPT_IDS_PER_STANZA) {
                    let node = build_aggregate_delivery_receipt_node(
                        group.rep,
                        &infos,
                        chunk,
                        active,
                        &timestamp,
                    );
                    if let Err(e) = client.send_node(node).await {
                        if !matches!(e, crate::client::ClientError::NotConnected) {
                            log::warn!(
                                target: "Client/Receipt",
                                "Failed to send offline delivery receipt for chat {}: {:?}",
                                group.rep.source.chat.observe(),
                                e
                            );
                        }
                        failed.extend_from_slice(chunk);
                    }
                }
            }
            if !failed.is_empty() {
                // Restore original arrival order.
                failed.sort_unstable();
                let failed = failed
                    .into_iter()
                    .map(|index| Arc::clone(&infos[index]))
                    .collect();
                client.requeue_failed_offline_receipts(epoch, failed);
            }
        });
    }

    fn requeue_failed_offline_receipts(&self, epoch: u64, failed: Vec<Arc<MessageInfo>>) {
        let count = failed.len();
        let mut buffer = self
            .offline_receipt_buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let fenced = self
            .offline_receipt_epoch
            .load(std::sync::atomic::Ordering::Acquire)
            != epoch;
        if self.outbound_flush.is_closed() || fenced {
            drop(buffer);
            debug!(
                target: "Client/Receipt",
                "Dropping {count} offline delivery receipt(s) whose flush failed after teardown or a connection reset"
            );
            return;
        }
        buffer.get_or_insert_with(Default::default).requeue(failed);
        debug!(
            target: "Client/Receipt",
            "Requeued {count} offline delivery receipt(s) whose flush failed"
        );
    }

    /// Drop receipts a teardown drain missed. Called from the connection-state
    /// resets: a receipt buffered after `disconnect()`'s drain belongs to a
    /// message that was never acked, so the server redelivers it on the next
    /// connect and it gets re-acked fresh there. Carrying the stale entry over
    /// would mix a dead connection's receipts into the next connection's
    /// aggregate flush.
    pub(crate) fn clear_offline_receipt_buffer(&self) {
        let mut buffer = self
            .offline_receipt_buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *buffer = None;
        self.offline_receipt_epoch
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    #[cfg(test)]
    pub(crate) fn offline_receipt_buffer_len(&self) -> usize {
        self.offline_receipt_buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map_or(0, |buffer| buffer.len())
    }

    #[cfg(test)]
    pub(crate) fn offline_receipt_buffer_capacity(&self) -> usize {
        self.offline_receipt_buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map_or(0, |buffer| buffer.capacity())
    }

    /// Spawn an async nack so the caller doesn't await network I/O while
    /// holding a session lock. Mirrors `spawn_retry_receipt`.
    pub(crate) fn spawn_nack(
        self: &Arc<Self>,
        info: &Arc<MessageInfo>,
        reason: NackReason,
        failure_reason: Option<i32>,
    ) {
        if (info.is_status_stanza || info.source.chat.is_status_broadcast())
            && !info
                .meta_info
                .as_deref()
                .is_some_and(|meta| meta.status_can_nack)
        {
            self.spawn_message_ack(info);
            return;
        }
        let client = Arc::clone(self);
        let info = Arc::clone(info);
        self.outbound_flush.spawn(&*self.runtime, async move {
            client.send_nack(&info, reason, failure_reason).await;
        });
    }

    fn build_nack_from_snapshot<S: NackSource + ?Sized>(
        &self,
        source: &S,
        reason: NackReason,
        failure_reason: Option<i32>,
    ) -> Result<wacore_binary::Node, crate::features::StanzaResponseError> {
        let device = self.persistence_manager.get_device_snapshot();
        let own_pn = device
            .pn
            .as_ref()
            .ok_or(crate::features::StanzaResponseError::MissingLocalIdentity)?;
        let nack = build_nack_node(source, own_pn, reason, failure_reason);
        drop(device);
        nack
    }

    /// Reject a malformed stanza without retaining or cloning its decoded tree.
    pub(crate) fn spawn_stanza_nack(
        self: &Arc<Self>,
        stanza: &NodeRef<'_>,
        reason: NackReason,
        failure_reason: Option<i32>,
    ) {
        let nack = match self.build_nack_from_snapshot(stanza, reason, failure_reason) {
            Ok(nack) => nack,
            Err(error) => {
                log::warn!(target: "Client/Receipt", "Failed to build stanza nack: {error}");
                return;
            }
        };
        let client = Arc::clone(self);
        self.outbound_flush.spawn(&*self.runtime, async move {
            if let Err(error) = client.send_node(nack).await
                && !matches!(error, crate::client::ClientError::NotConnected)
            {
                log::warn!(target: "Client/Receipt", "Failed to send stanza nack: {error:?}");
            }
        });
    }

    /// Emits a nack so the server stops retransmitting an unrecoverable
    /// failure. Prefer [`Client::send_retry_receipt`] for recoverable
    /// errors (BadMac, NoSession, etc).
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.receipt.send_nack", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), sender = %info.source.sender.observe(), msg_id = %info.id, reason = ?reason)))]
    pub(crate) async fn send_nack(
        &self,
        info: &MessageInfo,
        reason: NackReason,
        failure_reason: Option<i32>,
    ) {
        if info.id.is_empty() {
            return;
        }
        let nack = match self.build_nack_from_snapshot(info, reason, failure_reason) {
            Ok(nack) => nack,
            Err(crate::features::StanzaResponseError::MissingLocalIdentity) => {
                log::debug!(
                    "[msg:{}] Skipping nack ({:?}): own PN not yet set",
                    info.id,
                    reason
                );
                return;
            }
            Err(error) => {
                log::warn!(target: "Client/Receipt",
                    "Failed to build nack for message {}: {error}", info.id);
                return;
            }
        };
        debug!(target: "Client/Receipt",
            "Sending nack (reason={:?}, code={}) for message {} from {}",
            reason, reason.code(), info.id, info.source.sender.observe());

        if let Err(e) = self.send_node(nack).await
            && !matches!(e, crate::client::ClientError::NotConnected)
        {
            log::warn!(target: "Client/Receipt",
                "Failed to send nack for message {}: {:?}", info.id, e);
        }
    }

    /// Reject a received stanza using its original borrowed representation.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.receipt.reject_stanza",
            level = "debug",
            skip_all,
            err(Debug)
        )
    )]
    pub async fn reject_stanza(
        &self,
        stanza: &NodeRef<'_>,
        rejection: crate::features::StanzaRejection,
    ) -> Result<(), crate::features::StanzaResponseError> {
        let nack =
            self.build_nack_from_snapshot(stanza, rejection.reason(), rejection.failure_reason())?;
        self.send_node(nack).await?;
        Ok(())
    }

    /// Mark one referenced incoming message read, deriving the receipt's
    /// participant from its origin. Raw batched receipts remain available via
    /// `mark_as_read`. Own-message references are rejected before sending.
    pub async fn mark_message_read(
        &self,
        target: &crate::MessageRef<'_>,
    ) -> Result<(), ReceiptError> {
        self.mark_message_read_with_visibility(target, ReceiptVisibility::AccountPrivacy)
            .await
    }

    /// [`mark_message_read`](Self::mark_message_read) with the receipt's
    /// [`ReceiptVisibility`] chosen by the caller.
    pub async fn mark_message_read_with_visibility(
        &self,
        target: &crate::MessageRef<'_>,
        visibility: ReceiptVisibility,
    ) -> Result<(), ReceiptError> {
        if target.from_me() {
            return Err(crate::MessageRefError::ExpectedIncoming.into());
        }
        self.mark_as_read_with_visibility(
            target.chat(),
            target.receipt_sender(),
            &[target.id().as_str()],
            visibility,
        )
        .await
    }

    /// Mark one referenced incoming voice/video message played. This validates
    /// addressing, not its media body; raw batching uses `mark_as_played`.
    pub async fn mark_message_played(
        &self,
        target: &crate::MessageRef<'_>,
    ) -> Result<(), ReceiptError> {
        self.mark_message_played_with_visibility(target, ReceiptVisibility::AccountPrivacy)
            .await
    }

    /// [`mark_message_played`](Self::mark_message_played) with the receipt's
    /// [`ReceiptVisibility`] chosen by the caller.
    pub async fn mark_message_played_with_visibility(
        &self,
        target: &crate::MessageRef<'_>,
        visibility: ReceiptVisibility,
    ) -> Result<(), ReceiptError> {
        if target.from_me() {
            return Err(crate::MessageRefError::ExpectedIncoming.into());
        }
        self.mark_as_played_with_visibility(
            target.chat(),
            target.receipt_sender(),
            &[target.id().as_str()],
            visibility,
        )
        .await
    }

    /// Sends read receipts for one or more messages.
    ///
    /// For group messages, pass the message sender as `sender`. The receipt
    /// follows the account's read-receipt privacy
    /// ([`ReceiptVisibility::AccountPrivacy`]); use
    /// [`mark_as_read_with_visibility`](Self::mark_as_read_with_visibility) to
    /// choose it.
    pub async fn mark_as_read(
        &self,
        chat: &Jid,
        sender: Option<&Jid>,
        message_ids: &[&str],
    ) -> Result<(), ReceiptError> {
        self.mark_as_read_with_visibility(
            chat,
            sender,
            message_ids,
            ReceiptVisibility::AccountPrivacy,
        )
        .await
    }

    /// Sends read receipts for one or more messages as `read` or `read-self`,
    /// as `visibility` says (see [`ReceiptVisibility`] for each destination).
    ///
    /// For group, Status and broadcast-list messages, pass the message sender
    /// as `sender`.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.receipt.mark_as_read", level = "debug", skip_all, fields(chat = %chat.observe()), err(Debug)))]
    pub async fn mark_as_read_with_visibility(
        &self,
        chat: &Jid,
        sender: Option<&Jid>,
        message_ids: &[&str],
        visibility: ReceiptVisibility,
    ) -> Result<(), ReceiptError> {
        if message_ids.is_empty() {
            return Ok(());
        }

        let timestamp = self.runtime.wall_time_secs_u64().to_string();

        // Status reads from a LID author carry peer_participant_pn (the resolved
        // LID->PN), matching WA Web's LidMigrationUtils.toPn.
        let peer_participant_pn = if chat.is_status_broadcast()
            && let Some(sender) = sender
            && sender.is_lid()
        {
            self.get_lid_pn_entry(sender)
                .await
                .ok()
                .flatten()
                .map(|e| Jid::new(&*e.phone_number, wacore_binary::Server::Pn))
        } else {
            None
        };

        debug!(target: "Client/Receipt", "Sending read receipt for {} message(s) to {}", message_ids.len(), chat.observe());

        let self_only = visibility.self_only(
            chat,
            self.persistence_manager
                .get_device_snapshot()
                .read_receipts_disabled,
        );

        // WA Web's sendAggregateReceipts caps each <receipt> at 256 ids (one <list>
        // per chunk), so a large catch-up read (post-reconnect / history scroll)
        // doesn't emit one oversized stanza the server may reject.
        for chunk in message_ids.chunks(MAX_RECEIPT_IDS_PER_STANZA) {
            let node = build_read_receipt_node(
                chat,
                sender,
                chunk,
                &timestamp,
                peer_participant_pn.as_ref(),
                self_only,
            );
            self.send_node(node).await.map_err(ReceiptError::Read)?;
        }
        Ok(())
    }

    /// Marks one or more voice/video notes as played (`<receipt type="played">`).
    ///
    /// Mirrors WA Web `WAWebSendPlayedReceiptJob`. For group/broadcast chats pass
    /// the message sender as `sender` so the receipt carries `participant`; in DMs
    /// pass `None`. Newsletters emit `played-self`. When `readreceipts` privacy is
    /// `none`, a DM, Status or broadcast list emits `played-self` too (the sender
    /// is not notified), matching [`mark_as_read`](Self::mark_as_read). Use
    /// [`mark_as_played_with_visibility`](Self::mark_as_played_with_visibility)
    /// to choose the form.
    pub async fn mark_as_played(
        &self,
        chat: &Jid,
        sender: Option<&Jid>,
        message_ids: &[&str],
    ) -> Result<(), ReceiptError> {
        self.mark_as_played_with_visibility(
            chat,
            sender,
            message_ids,
            ReceiptVisibility::AccountPrivacy,
        )
        .await
    }

    /// Marks one or more voice/video notes as played, as `played` or
    /// `played-self` as `visibility` says (see [`ReceiptVisibility`]).
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.receipt.mark_as_played", level = "debug", skip_all, fields(chat = %chat.observe()), err(Debug)))]
    pub async fn mark_as_played_with_visibility(
        &self,
        chat: &Jid,
        sender: Option<&Jid>,
        message_ids: &[&str],
        visibility: ReceiptVisibility,
    ) -> Result<(), ReceiptError> {
        if message_ids.is_empty() {
            return Ok(());
        }

        let timestamp = self.runtime.wall_time_secs_u64().to_string();

        debug!(target: "Client/Receipt", "Sending played receipt for {} message(s) to {}", message_ids.len(), chat.observe());

        let self_only = visibility.self_only(
            chat,
            self.persistence_manager
                .get_device_snapshot()
                .read_receipts_disabled,
        );

        // Same 256-id cap per stanza as read receipts (WA Web sendAggregateReceipts).
        for chunk in message_ids.chunks(MAX_RECEIPT_IDS_PER_STANZA) {
            let node = build_played_receipt_node(chat, sender, chunk, &timestamp, self_only);
            self.send_node(node).await.map_err(ReceiptError::Played)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::persistence_manager::PersistenceManager;
    use crate::test_utils::{MockHttpClient, TestEventCollector};
    use crate::types::message::{MessageInfo, MessageSource};

    #[test]
    fn group_status_receipts_keep_class_and_do_not_aggregate_with_group_messages() {
        let ordinary = Arc::new(info_with(
            "120363000000000001@g.us",
            "100000000000002@lid",
            true,
        ));
        let mut status = (*ordinary).clone();
        status.is_status_stanza = true;
        status.meta_info = Some(Box::new(wacore::types::message::MsgMetaInfo {
            is_group_status: true,
            ..Default::default()
        }));
        let status = Arc::new(status);
        let receipt = build_delivery_receipt_node(&status, false);
        assert_eq!(
            receipt.attrs.get("class").map(|v| v.as_str()).as_deref(),
            Some("status")
        );
        assert!(receipt.attrs.get("type").is_none());
        assert_eq!(
            NackSource::class(&*status, NackReason::ParsingError).unwrap(),
            "status"
        );
        assert_eq!(
            NackSource::class(&*ordinary, NackReason::ParsingError).unwrap(),
            "message"
        );
        assert_eq!(group_delivery_receipts(&[ordinary, status], false).len(), 2);
    }

    fn node_to_arc(node: wacore_binary::Node) -> Arc<OwnedNodeRef> {
        crate::test_utils::node_to_owned_ref(&node)
    }

    fn info_with(chat: &str, sender: &str, is_group: bool) -> MessageInfo {
        MessageInfo {
            id: "MID".into(),
            source: MessageSource {
                chat: chat.parse().expect("test chat JID"),
                sender: sender.parse().expect("test sender JID"),
                is_from_me: false,
                is_group,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn packed_delivery_receipt_matches_owned_encoding() {
        let dm = info_with(
            "15550000100@s.whatsapp.net",
            "15550000100:4@s.whatsapp.net",
            false,
        );
        let group = info_with("12345@g.us", "100000000000001:2@lid", true);
        let status = info_with("status@broadcast", "100000000000001:2@lid", false);
        let mut group_status = group.clone();
        group_status.is_status_stanza = true;
        group_status.meta_info = Some(Box::new(wacore::types::message::MsgMetaInfo {
            is_group_status: true,
            ..Default::default()
        }));
        assert!(group_status.has_status_receipt_class());
        let mut sender = dm.clone();
        sender.source.is_from_me = true;
        sender.source.recipient = Some("15550000101:3@s.whatsapp.net".parse().unwrap());
        let mut peer = sender.clone();
        peer.category = MessageCategory::Peer;

        for info in [dm, group, status, group_status, sender, peer] {
            for active in [false, true] {
                let owned = build_delivery_receipt_node(&info, active);
                assert_eq!(
                    DeliveryReceipt::new(&info, active).pack().unwrap(),
                    wacore_binary::marshal::marshal_shallow(&owned).unwrap()
                );
            }
        }
    }

    #[test]
    fn delivery_receipt_for_status_broadcast_carries_class_status_and_participant() {
        // Status broadcasts must carry BOTH the class and the participant, so
        // the server can map the ack back to the status owner.
        let info = info_with("status@broadcast", "12345@s.whatsapp.net", false);
        let node = build_delivery_receipt_node(&info, true);
        assert_eq!(node.tag, "receipt");
        assert_eq!(
            node.attrs.get("class").map(|v| v.as_str()).as_deref(),
            Some("status")
        );
        assert!(
            node.attrs.get("context").is_none(),
            "the marker moved to `class`; emitting both would let the old attr survive"
        );
        assert_eq!(
            node.attrs.get("participant").map(|v| v.as_str()).as_deref(),
            Some("12345@s.whatsapp.net")
        );
    }

    #[test]
    fn delivery_receipt_for_dm_has_no_class_no_participant() {
        let info = info_with("12345@s.whatsapp.net", "12345@s.whatsapp.net", false);
        let node = build_delivery_receipt_node(&info, true);
        assert!(node.attrs.get("class").is_none());
        assert!(node.attrs.get("participant").is_none());
        assert!(node.attrs.get("type").is_none());
    }

    #[test]
    fn delivery_receipt_for_self_fanout_to_bot_is_sender_with_recipient() {
        // Own prompt to a @bot, echoed back: <receipt type="sender" to=ourLID
        // recipient=@bot>, `to` preserving the sender's device. Mirrors WA Web
        // DeliveryReceiptJob (SENDER + USER_JID(recipient)) and whatsmeow.
        let info = MessageInfo {
            id: "FANOUT_BOT".into(),
            source: MessageSource {
                sender: "100000000000001:11@lid".parse().expect("sender"),
                chat: "200000000000002@bot".parse().expect("chat"),
                recipient: Some("200000000000002@bot".parse().expect("recipient")),
                is_from_me: true,
                is_group: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let node = build_delivery_receipt_node(&info, true);
        assert_eq!(node.tag, "receipt");
        assert_eq!(
            node.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("sender")
        );
        assert_eq!(
            node.attrs.get("to").map(|v| v.as_str()).as_deref(),
            Some("100000000000001:11@lid"),
            "`to` must preserve the own device or the LID server rejects it"
        );
        assert_eq!(
            node.attrs.get("recipient").map(|v| v.as_str()).as_deref(),
            Some("200000000000002@bot")
        );
        assert!(node.attrs.get("participant").is_none());
        assert!(node.attrs.get("class").is_none());
    }

    #[test]
    fn delivery_receipt_for_self_fanout_strips_recipient_device() {
        // WA Web's `USER_JID` strips the device from `recipient`; a fanout to a
        // multi-device user echoes the non-AD recipient.
        let info = MessageInfo {
            id: "FANOUT_DEV".into(),
            source: MessageSource {
                sender: "100000000000001:5@lid".parse().expect("sender"),
                chat: "300000000000003@lid".parse().expect("chat"),
                recipient: Some("300000000000003:7@lid".parse().expect("recipient")),
                is_from_me: true,
                is_group: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let node = build_delivery_receipt_node(&info, true);
        assert_eq!(
            node.attrs.get("recipient").map(|v| v.as_str()).as_deref(),
            Some("300000000000003@lid"),
            "recipient device must be stripped (USER_JID semantics)"
        );
    }

    #[test]
    fn peer_self_fanout_is_peer_msg_without_recipient() {
        // A peer-synced message that also looks like a self-fanout (is_from_me +
        // recipient) must keep `type="peer_msg"` and carry NO recipient (WA Web
        // `!l` guard), never `type="sender"`.
        let info = MessageInfo {
            id: "PEER_FANOUT".into(),
            source: MessageSource {
                sender: "100000000000001@lid".parse().expect("sender"),
                chat: "300000000000003@lid".parse().expect("chat"),
                recipient: Some("300000000000003@lid".parse().expect("recipient")),
                is_from_me: true,
                is_group: false,
                ..Default::default()
            },
            category: MessageCategory::Peer,
            ..Default::default()
        };
        let node = build_delivery_receipt_node(&info, true);
        assert_eq!(
            node.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("peer_msg")
        );
        assert!(
            node.attrs.get("recipient").is_none(),
            "a peer_msg receipt must not carry a recipient"
        );
    }

    #[test]
    fn self_fanout_is_sender_even_when_inactive() {
        // type=sender takes precedence over the inactive (passive companion)
        // branch: a self-fanout is always acknowledged as sender.
        let info = MessageInfo {
            id: "FANOUT_INACTIVE".into(),
            source: MessageSource {
                sender: "100000000000001@lid".parse().expect("sender"),
                chat: "200000000000002@bot".parse().expect("chat"),
                recipient: Some("200000000000002@bot".parse().expect("recipient")),
                is_from_me: true,
                is_group: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let node = build_delivery_receipt_node(&info, false);
        assert_eq!(
            node.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("sender"),
            "self-fanout must stay type=sender, not become inactive"
        );
        assert_eq!(
            node.attrs.get("recipient").map(|v| v.as_str()).as_deref(),
            Some("200000000000002@bot")
        );
    }

    #[test]
    fn delivery_receipt_is_inactive_when_not_active() {
        let info = info_with("12345@s.whatsapp.net", "12345@s.whatsapp.net", false);
        let inactive = build_delivery_receipt_node(&info, false);
        assert_eq!(
            inactive.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("inactive"),
            "a passive companion sends inactive delivery receipts"
        );
        let active = build_delivery_receipt_node(&info, true);
        assert!(active.attrs.get("type").is_none());
    }

    #[test]
    fn status_and_peer_receipts_ignore_inactive() {
        let status = info_with("status@broadcast", "12345@s.whatsapp.net", false);
        let node = build_delivery_receipt_node(&status, false);
        // status keeps class="status", never type=inactive
        assert!(node.attrs.get("type").is_none());
        assert_eq!(
            node.attrs.get("class").map(|v| v.as_str()).as_deref(),
            Some("status")
        );

        let mut peer = info_with("12345@s.whatsapp.net", "12345@s.whatsapp.net", false);
        peer.category = MessageCategory::Peer;
        let node = build_delivery_receipt_node(&peer, false);
        assert_eq!(
            node.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("peer_msg")
        );
    }

    #[test]
    fn delivery_receipt_for_group_carries_participant() {
        let info = info_with(
            "120363021033254949@g.us",
            "15551234567@s.whatsapp.net",
            true,
        );
        let node = build_delivery_receipt_node(&info, true);
        assert_eq!(
            node.attrs.get("participant").map(|v| v.as_str()).as_deref(),
            Some("15551234567@s.whatsapp.net")
        );
        assert!(node.attrs.get("class").is_none());
    }

    #[test]
    fn should_send_delivery_receipt_allows_status_broadcast() {
        let info = info_with("status@broadcast", "12345@s.whatsapp.net", false);
        assert!(Client::should_send_delivery_receipt(&info));
    }

    /// Regression: LID DM with explicit device must echo the device in `to`
    /// (matches whatsmeow buildBaseReceipt + WA Web JID encoding). Stripping
    /// the device caused <stream:error><ack/> for multi-device LID senders.
    #[test]
    fn delivery_receipt_for_lid_dm_preserves_device_in_to() {
        let info = MessageInfo {
            id: "LID_DEV_RECEIPT".into(),
            source: MessageSource {
                // chat is the non-AD form (matches parse_message_info's
                // chat = from.to_non_ad()).
                chat: "156535032389744@lid".parse().expect("chat"),
                // sender preserves device (matches parse_message_info's
                // sender = from.clone()).
                sender: "156535032389744:7@lid".parse().expect("sender"),
                is_from_me: false,
                is_group: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let node = build_delivery_receipt_node(&info, true);
        assert_eq!(
            node.attrs.get("to").map(|v| v.as_str()).as_deref(),
            Some("156535032389744:7@lid"),
            "LID DM receipt must preserve the device or the server rejects the ack"
        );
        assert!(node.attrs.get("participant").is_none());
    }

    /// LID DM without device stays as-is (no-op for the common case).
    #[test]
    fn delivery_receipt_for_lid_dm_no_device_unchanged() {
        let info = MessageInfo {
            id: "LID_NO_DEV".into(),
            source: MessageSource {
                chat: "185323896221943@lid".parse().expect("chat"),
                sender: "185323896221943@lid".parse().expect("sender"),
                is_from_me: false,
                is_group: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let node = build_delivery_receipt_node(&info, true);
        assert_eq!(
            node.attrs.get("to").map(|v| v.as_str()).as_deref(),
            Some("185323896221943@lid")
        );
    }

    /// Group: `to` must remain the group JID, participant carries the device.
    #[test]
    fn delivery_receipt_for_group_to_is_group_not_sender() {
        let info = MessageInfo {
            id: "GRP_RECEIPT".into(),
            source: MessageSource {
                chat: "120363021033254949@g.us".parse().expect("group"),
                sender: "156535032389744:7@lid".parse().expect("sender"),
                is_from_me: false,
                is_group: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let node = build_delivery_receipt_node(&info, true);
        assert_eq!(
            node.attrs.get("to").map(|v| v.as_str()).as_deref(),
            Some("120363021033254949@g.us")
        );
        assert_eq!(
            node.attrs.get("participant").map(|v| v.as_str()).as_deref(),
            Some("156535032389744:7@lid")
        );
    }

    /// peer_msg: `to` echoes from (us with device), no participant.
    #[test]
    fn delivery_receipt_for_peer_dm_to_preserves_device() {
        let mut info = MessageInfo {
            id: "PEER_DEV".into(),
            source: MessageSource {
                chat: "9999999999@lid".parse().expect("chat"),
                sender: "9999999999:3@lid".parse().expect("sender"),
                is_from_me: true,
                is_group: false,
                ..Default::default()
            },
            ..Default::default()
        };
        info.category = MessageCategory::Peer;
        let node = build_delivery_receipt_node(&info, true);
        assert_eq!(
            node.attrs.get("to").map(|v| v.as_str()).as_deref(),
            Some("9999999999:3@lid")
        );
        assert_eq!(
            node.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("peer_msg")
        );
        assert!(node.attrs.get("participant").is_none());
    }

    /// status@broadcast: `to` must stay status@broadcast (chat), participant
    /// carries the original sender device.
    #[test]
    fn delivery_receipt_for_status_to_is_status_not_sender() {
        let info = MessageInfo {
            id: "STATUS_RECEIPT".into(),
            source: MessageSource {
                chat: "status@broadcast".parse().expect("status"),
                sender: "156535032389744:7@lid".parse().expect("sender"),
                is_from_me: false,
                is_group: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let node = build_delivery_receipt_node(&info, true);
        assert_eq!(
            node.attrs.get("to").map(|v| v.as_str()).as_deref(),
            Some("status@broadcast")
        );
        assert_eq!(
            node.attrs.get("participant").map(|v| v.as_str()).as_deref(),
            Some("156535032389744:7@lid")
        );
        assert_eq!(
            node.attrs.get("class").map(|v| v.as_str()).as_deref(),
            Some("status")
        );
    }

    #[test]
    fn delivery_receipt_for_peer_dm_carries_type_peer_msg() {
        // category=Peer + DM (self device sync) → type="peer_msg", no
        // participant, no class. Matches WA Web's DROP_ATTR gating.
        let mut info = info_with("12345@s.whatsapp.net", "12345@s.whatsapp.net", false);
        info.category = MessageCategory::Peer;
        let node = build_delivery_receipt_node(&info, true);
        assert_eq!(
            node.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("peer_msg")
        );
        assert!(node.attrs.get("participant").is_none());
        assert!(node.attrs.get("class").is_none());
    }

    #[test]
    fn delivery_receipt_for_status_broadcast_keeps_participant_even_with_peer_type() {
        // Defensive: if a status broadcast ever surfaces with category=Peer,
        // the participant attr must still be there — server identifies the
        // status owner from it regardless of the peer_msg type.
        let mut info = info_with("status@broadcast", "12345@s.whatsapp.net", false);
        info.category = MessageCategory::Peer;
        let node = build_delivery_receipt_node(&info, true);
        assert_eq!(
            node.attrs.get("participant").map(|v| v.as_str()).as_deref(),
            Some("12345@s.whatsapp.net")
        );
        assert_eq!(
            node.attrs.get("class").map(|v| v.as_str()).as_deref(),
            Some("status")
        );
    }

    // --- read/played receipt visibility ---

    fn type_of(node: &wacore_binary::Node) -> Option<String> {
        node.attrs.get("type").map(|v| v.as_str().to_string())
    }

    /// The `type` of the read and the played receipt sent to `chat` under
    /// `visibility`, with the account's `readreceipts == none` as `account_hides`.
    fn receipt_types(
        chat: &Jid,
        sender: Option<&Jid>,
        visibility: ReceiptVisibility,
        account_hides: bool,
    ) -> (Option<String>, Option<String>) {
        let self_only = visibility.self_only(chat, account_hides);
        let read = build_read_receipt_node(chat, sender, &["MID"], "1", None, self_only);
        let played = build_played_receipt_node(chat, sender, &["MID"], "1", self_only);
        (type_of(&read), type_of(&played))
    }

    fn visible() -> (Option<String>, Option<String>) {
        (Some("read".into()), Some("played".into()))
    }

    fn self_only() -> (Option<String>, Option<String>) {
        (Some("read-self".into()), Some("played-self".into()))
    }

    fn dm() -> Jid {
        "12025550143@s.whatsapp.net".parse().expect("dm jid")
    }

    fn group() -> Jid {
        "120363021033254949@g.us".parse().expect("group jid")
    }

    fn broadcast_list() -> Jid {
        "120363000000000001@broadcast"
            .parse()
            .expect("broadcast list jid")
    }

    fn newsletter() -> Jid {
        "120363298765432100@newsletter"
            .parse()
            .expect("newsletter jid")
    }

    #[test]
    fn dm_read_receipt_gates_to_read_self_when_disabled() {
        let types = receipt_types(&dm(), None, ReceiptVisibility::AccountPrivacy, true);
        assert_eq!(types, self_only());
    }

    #[test]
    fn dm_receipts_stay_plain_when_privacy_enabled() {
        let types = receipt_types(&dm(), None, ReceiptVisibility::AccountPrivacy, false);
        assert_eq!(types, visible());
    }

    #[test]
    fn group_receipts_ignore_privacy_gate() {
        // Privacy does not apply to groups: still `read`/`played` even when disabled.
        let sender = dm();
        let types = receipt_types(
            &group(),
            Some(&sender),
            ReceiptVisibility::AccountPrivacy,
            true,
        );
        assert_eq!(types, visible());
    }

    #[test]
    fn status_and_broadcast_list_receipts_follow_the_privacy_gate() {
        let sender = dm();
        for chat in [Jid::status_broadcast(), broadcast_list()] {
            for (disabled, expected) in [(true, self_only()), (false, visible())] {
                assert_eq!(
                    receipt_types(
                        &chat,
                        Some(&sender),
                        ReceiptVisibility::AccountPrivacy,
                        disabled,
                    ),
                    expected,
                    "{chat}",
                );
            }
        }
    }

    #[tokio::test]
    async fn status_and_broadcast_receipts_follow_account_privacy_on_the_wire() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let sender = dm();
        let mut index = transport.sent().len();
        for (chat, disabled, read_type, played_type) in [
            (Jid::status_broadcast(), true, "read-self", "played-self"),
            (broadcast_list(), true, "read-self", "played-self"),
            (Jid::status_broadcast(), false, "read", "played"),
            (broadcast_list(), false, "read", "played"),
        ] {
            client
                .persistence_manager
                .process_command(
                    crate::store::commands::DeviceCommand::SetReadReceiptsDisabled(disabled),
                )
                .await;
            client
                .mark_as_read(&chat, Some(&sender), &["MID"])
                .await
                .unwrap();
            let node = crate::test_utils::decode_sent_iq(&transport, index).await;
            let read = node.get();
            assert_eq!(
                read.attrs().optional_string("type").as_deref(),
                Some(read_type)
            );
            assert_eq!(read.attrs().optional_jid("to"), Some(chat.clone()));
            assert_eq!(
                read.attrs().optional_jid("participant"),
                Some(sender.clone())
            );
            assert_eq!(
                read.attrs().optional_string("class").as_deref(),
                chat.is_status_broadcast().then_some("status")
            );
            index += 1;

            client
                .mark_as_played(&chat, Some(&sender), &["MID"])
                .await
                .unwrap();
            let node = crate::test_utils::decode_sent_iq(&transport, index).await;
            let played = node.get();
            assert_eq!(
                played.attrs().optional_string("type").as_deref(),
                Some(played_type)
            );
            assert_eq!(played.attrs().optional_jid("to"), Some(chat.clone()));
            assert_eq!(
                played.attrs().optional_jid("participant"),
                Some(sender.clone())
            );
            index += 1;
        }
        assert_eq!(transport.sent().len(), index);
    }

    #[test]
    fn newsletter_receipts_are_self_regardless_of_flag() {
        for visibility in [
            ReceiptVisibility::AccountPrivacy,
            ReceiptVisibility::Visible,
            ReceiptVisibility::SelfOnly,
        ] {
            for disabled in [false, true] {
                let types = receipt_types(&newsletter(), None, visibility, disabled);
                assert_eq!(types, self_only());
            }
        }
    }

    #[test]
    fn self_only_visibility_hides_receipts_everywhere_whatever_the_privacy() {
        let sender = dm();
        for chat in [dm(), group(), Jid::status_broadcast(), broadcast_list()] {
            let sender = (!chat.is_pn()).then_some(&sender);
            for disabled in [false, true] {
                let types = receipt_types(&chat, sender, ReceiptVisibility::SelfOnly, disabled);
                assert_eq!(types, self_only(), "{chat}");
            }
        }
    }

    #[test]
    fn visible_visibility_tells_the_sender_whatever_the_privacy() {
        let sender = dm();
        for chat in [dm(), group(), Jid::status_broadcast(), broadcast_list()] {
            let sender = (!chat.is_pn()).then_some(&sender);
            for disabled in [false, true] {
                let types = receipt_types(&chat, sender, ReceiptVisibility::Visible, disabled);
                assert_eq!(types, visible(), "{chat}");
            }
        }
    }

    #[test]
    fn self_only_receipts_keep_participant_and_status_class() {
        // Only the type changes: the rest of the stanza is addressed as before.
        let sender = dm();
        let pn: Jid = "12025550199@s.whatsapp.net".parse().expect("pn jid");
        let group_read =
            build_read_receipt_node(&group(), Some(&sender), &["A", "B"], "1", None, true);
        assert_eq!(type_of(&group_read).as_deref(), Some("read-self"));
        assert_eq!(
            group_read
                .attrs
                .get("participant")
                .map(|v| v.as_str().to_string()),
            Some(sender.to_string())
        );
        assert!(group_read.get_optional_child("list").is_some());

        let status = Jid::status_broadcast();
        let status_read =
            build_read_receipt_node(&status, Some(&sender), &["A"], "1", Some(&pn), true);
        assert_eq!(type_of(&status_read).as_deref(), Some("read-self"));
        assert_eq!(
            status_read
                .attrs
                .get("class")
                .map(|v| v.as_str().to_string())
                .as_deref(),
            Some("status")
        );
        assert_eq!(
            status_read
                .attrs
                .get("peer_participant_pn")
                .map(|v| v.as_str().to_string()),
            Some(pn.to_string())
        );

        let group_played = build_played_receipt_node(&group(), Some(&sender), &["A"], "1", true);
        assert_eq!(type_of(&group_played).as_deref(), Some("played-self"));
        assert_eq!(
            group_played
                .attrs
                .get("participant")
                .map(|v| v.as_str().to_string()),
            Some(sender.to_string())
        );
    }

    #[test]
    fn default_visibility_is_account_privacy() {
        assert_eq!(
            ReceiptVisibility::default(),
            ReceiptVisibility::AccountPrivacy
        );
    }

    fn own_pn() -> Jid {
        "5511000000001:0@s.whatsapp.net"
            .parse()
            .expect("own PN should parse")
    }

    #[test]
    fn nack_from_original_stanza_preserves_each_supported_class() {
        for tag in ["message", "receipt", "notification"] {
            let stanza = NodeBuilder::new(tag)
                .attr("id", "STANZA-ID")
                .attr("from", "120363021033254949@g.us")
                .attr("participant", "12025550111:4@s.whatsapp.net")
                .attr("type", "test-type")
                .build();
            let nack = build_nack_node(
                &stanza.as_node_ref(),
                &own_pn(),
                NackReason::ParsingError,
                None,
            )
            .expect("supported stanza should produce a nack");

            assert_eq!(
                nack.attrs
                    .get("class")
                    .map(|value| value.as_str())
                    .as_deref(),
                Some(tag)
            );
            assert_eq!(
                nack.attrs.get("id").map(|value| value.as_str()).as_deref(),
                Some("STANZA-ID")
            );
            assert_eq!(
                nack.attrs.get("to").map(|value| value.as_str()).as_deref(),
                Some("120363021033254949@g.us")
            );
            assert_eq!(
                nack.attrs
                    .get("participant")
                    .map(|value| value.as_str())
                    .as_deref(),
                Some("12025550111:4@s.whatsapp.net")
            );
            assert_eq!(
                nack.attrs
                    .get("type")
                    .map(|value| value.as_str())
                    .as_deref(),
                Some("test-type")
            );
            assert_eq!(
                nack.attrs
                    .get("from")
                    .map(|value| value.as_str())
                    .as_deref(),
                Some("5511000000001@s.whatsapp.net")
            );
        }
    }

    #[test]
    fn unrecognized_stanza_rejection_preserves_custom_class() {
        let stanza = NodeBuilder::new("future-stanza")
            .attr("id", "FUTURE-ID")
            .attr("from", "12025550111@s.whatsapp.net")
            .build();
        let nack = build_nack_node(
            &stanza.as_node_ref(),
            &own_pn(),
            NackReason::UnrecognizedStanza,
            None,
        )
        .expect("unrecognized stanza reason supports arbitrary classes");

        assert_eq!(
            nack.attrs
                .get("class")
                .map(|value| value.as_str())
                .as_deref(),
            Some("future-stanza")
        );
        assert!(matches!(
            build_nack_node(
                &stanza.as_node_ref(),
                &own_pn(),
                NackReason::ParsingError,
                None
            ),
            Err(crate::features::StanzaResponseError::UnsupportedStanzaClass)
        ));
    }

    #[test]
    fn nack_does_not_apply_the_receipt_ack_participant_rule() {
        let stanza = NodeBuilder::new("receipt")
            .attr("id", "NACK-DUPLICATE-PARTICIPANT")
            .attr("from", "12025550111@s.whatsapp.net")
            .attr("participant", "12025550111@s.whatsapp.net")
            .build();
        let nack = build_nack_node(
            &stanza.as_node_ref(),
            &own_pn(),
            NackReason::ParsingError,
            None,
        )
        .expect("supported stanza should produce a nack");

        assert!(
            nack.attrs
                .get("participant")
                .is_some_and(|value| value == "12025550111@s.whatsapp.net"),
            "nack must preserve participant even when a receipt ack would omit it"
        );
    }

    #[test]
    fn nack_from_original_stanza_requires_id_and_from() {
        let without_id = NodeBuilder::new("message")
            .attr("from", "12025550111@s.whatsapp.net")
            .build();
        assert!(matches!(
            build_nack_node(
                &without_id.as_node_ref(),
                &own_pn(),
                NackReason::ParsingError,
                None
            ),
            Err(crate::features::StanzaResponseError::MissingAttribute("id"))
        ));

        let without_from = NodeBuilder::new("message")
            .attr("id", "MISSING-FROM")
            .build();
        assert!(matches!(
            build_nack_node(
                &without_from.as_node_ref(),
                &own_pn(),
                NackReason::ParsingError,
                None
            ),
            Err(crate::features::StanzaResponseError::MissingAttribute(
                "from"
            ))
        ));
    }

    #[test]
    fn nack_preserves_unknown_numeric_reason() {
        let stanza = NodeBuilder::new("message")
            .attr("id", "UNKNOWN-REASON")
            .attr("from", "12025550111@s.whatsapp.net")
            .build();
        let nack = build_nack_node(
            &stanza.as_node_ref(),
            &own_pn(),
            NackReason::Unknown(599),
            None,
        )
        .expect("known stanza supports unknown future error codes");

        assert_eq!(
            nack.attrs
                .get("error")
                .map(|value| value.as_str())
                .as_deref(),
            Some("599")
        );
    }

    #[test]
    fn nack_for_dm_carries_class_message_and_error_code() {
        let info = info_with("12345@s.whatsapp.net", "12345@s.whatsapp.net", false);
        let node = build_nack_node(&info, &own_pn(), NackReason::ParsingError, None)
            .expect("valid DM should produce a nack");

        assert_eq!(node.tag, "ack");
        assert_eq!(
            node.attrs.get("class").map(|v| v.as_str()).as_deref(),
            Some("message")
        );
        assert_eq!(
            node.attrs.get("error").map(|v| v.as_str()).as_deref(),
            Some("487")
        );
        assert_eq!(
            node.attrs.get("id").map(|v| v.as_str()).as_deref(),
            Some("MID")
        );
        assert!(node.attrs.get("from").is_some());
        assert!(node.attrs.get("to").is_some());
        assert!(node.attrs.get("participant").is_none());
    }

    #[test]
    fn nack_for_group_carries_participant() {
        let info = info_with(
            "120363021033254949@g.us",
            "15551234567@s.whatsapp.net",
            true,
        );
        let node = build_nack_node(&info, &own_pn(), NackReason::UnhandledError, None)
            .expect("valid group message should produce a nack");

        assert_eq!(
            node.attrs.get("participant").map(|v| v.as_str()).as_deref(),
            Some("15551234567@s.whatsapp.net")
        );
        assert_eq!(
            node.attrs.get("error").map(|v| v.as_str()).as_deref(),
            Some("500")
        );
    }

    #[test]
    fn nack_for_status_broadcast_carries_participant() {
        let info = info_with("status@broadcast", "12345@s.whatsapp.net", false);
        let node = build_nack_node(&info, &own_pn(), NackReason::ParsingError, None)
            .expect("valid status message should produce a nack");

        assert_eq!(
            node.attrs.get("participant").map(|v| v.as_str()).as_deref(),
            Some("12345@s.whatsapp.net")
        );
    }

    #[test]
    fn nack_invalid_protobuf_includes_meta_failure_reason() {
        let info = info_with("12345@s.whatsapp.net", "12345@s.whatsapp.net", false);
        let node = build_nack_node(&info, &own_pn(), NackReason::InvalidProtobuf, Some(42))
            .expect("valid message should produce a nack");

        assert_eq!(
            node.attrs.get("error").map(|v| v.as_str()).as_deref(),
            Some("491")
        );
        let meta = node
            .get_optional_child("meta")
            .expect("InvalidProtobuf nack must have <meta> child");
        assert_eq!(
            meta.attrs
                .get("failure_reason")
                .map(|v| v.as_str())
                .as_deref(),
            Some("42")
        );
    }

    #[test]
    fn nack_invalid_protobuf_without_failure_reason_omits_meta() {
        let info = info_with("12345@s.whatsapp.net", "12345@s.whatsapp.net", false);
        let node = build_nack_node(&info, &own_pn(), NackReason::InvalidProtobuf, None)
            .expect("valid message should produce a nack");
        assert!(node.get_optional_child("meta").is_none());
    }

    /// failure_reason only applies to InvalidProtobuf.
    #[test]
    fn nack_omits_meta_for_non_invalid_protobuf_even_with_failure_reason() {
        let info = info_with("12345@s.whatsapp.net", "12345@s.whatsapp.net", false);
        let node = build_nack_node(&info, &own_pn(), NackReason::ParsingError, Some(99))
            .expect("valid message should produce a nack");
        assert!(node.get_optional_child("meta").is_none());
    }

    #[test]
    fn nack_includes_type_when_present() {
        let mut info = info_with("12345@s.whatsapp.net", "12345@s.whatsapp.net", false);
        info.r#type = Some(wacore::types::message::StanzaMessageType::Text);
        let node = build_nack_node(&info, &own_pn(), NackReason::ParsingError, None)
            .expect("valid message should produce a nack");
        assert_eq!(
            node.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("text")
        );
    }

    #[test]
    fn nack_omits_type_when_absent() {
        let mut info = info_with("12345@s.whatsapp.net", "12345@s.whatsapp.net", false);
        info.r#type = None;
        let node = build_nack_node(&info, &own_pn(), NackReason::ParsingError, None)
            .expect("valid message should produce a nack");
        assert!(node.attrs.get("type").is_none());
    }

    #[test]
    fn should_send_delivery_receipt_skips_newsletter() {
        let info = info_with(
            "120363298765432100@newsletter",
            "120363298765432100@newsletter",
            false,
        );
        assert!(!Client::should_send_delivery_receipt(&info));
    }

    #[test]
    fn should_send_delivery_receipt_skips_empty_id() {
        let mut info = info_with("12345@s.whatsapp.net", "12345@s.whatsapp.net", false);
        info.id = Default::default();
        assert!(!Client::should_send_delivery_receipt(&info));
    }

    #[test]
    fn should_send_delivery_receipt_skips_own_dm() {
        // Self-sent message with NO `recipient` (a self-note where from==to):
        // not a fanout, so no receipt. Peer-category self-sync and self-fanouts
        // (which carry a `recipient`) are handled by the cases below.
        let mut info = info_with("12345@s.whatsapp.net", "12345@s.whatsapp.net", false);
        info.source.is_from_me = true;
        assert!(info.source.recipient.is_none());
        assert!(!Client::should_send_delivery_receipt(&info));
    }

    #[test]
    fn should_send_delivery_receipt_allows_self_fanout_to_user() {
        // Own outgoing DM to another user, echoed back to this device
        // (is_from_me + recipient). WA Web emits a `<receipt type="sender">`.
        let mut info = info_with("300000000000003@lid", "100000000000001@lid", false);
        info.source.is_from_me = true;
        info.source.recipient = Some("300000000000003@lid".parse().expect("recipient"));
        assert!(Client::should_send_delivery_receipt(&info));
    }

    #[test]
    fn should_send_delivery_receipt_allows_self_fanout_to_bot() {
        // The reported disconnect-loop case: our own prompt to a @bot, echoed
        // back. Must get a sender receipt or the server replays it forever.
        let mut info = info_with("200000000000002@bot", "100000000000001@lid", false);
        info.source.is_from_me = true;
        info.source.recipient = Some("200000000000002@bot".parse().expect("recipient"));
        assert!(Client::should_send_delivery_receipt(&info));
    }

    #[test]
    fn should_send_delivery_receipt_skips_own_status_and_group_fanout() {
        // Regression guard: the self-fanout allowance must NOT leak into our own
        // status broadcasts or group messages (WA Web does not send a DM-style
        // sender receipt there).
        let mut own_status = info_with("status@broadcast", "100000000000001@lid", false);
        own_status.source.is_from_me = true;
        own_status.source.recipient = Some("100000000000001@lid".parse().expect("recipient"));
        assert!(!Client::should_send_delivery_receipt(&own_status));

        let mut own_group = info_with("120363021033254949@g.us", "100000000000001@lid", true);
        own_group.source.is_from_me = true;
        own_group.source.recipient = Some("100000000000001@lid".parse().expect("recipient"));
        assert!(!Client::should_send_delivery_receipt(&own_group));
    }

    #[test]
    fn should_send_delivery_receipt_allows_own_peer_msg() {
        // Self-synced messages from the primary phone (category=Peer) DO need
        // a receipt with type="peer_msg", per the WA Web `OUR_OWN_DEVICE` ack.
        let mut info = info_with("12345@s.whatsapp.net", "12345@s.whatsapp.net", false);
        info.source.is_from_me = true;
        info.category = MessageCategory::Peer;
        assert!(Client::should_send_delivery_receipt(&info));
    }

    #[tokio::test]
    async fn test_send_delivery_receipt_dm() {
        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        let (client, _rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm)
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let info = MessageInfo {
            id: "TEST-ID-123".into(),
            source: MessageSource {
                chat: "12345@s.whatsapp.net"
                    .parse()
                    .expect("test JID should be valid"),
                sender: "12345@s.whatsapp.net"
                    .parse()
                    .expect("test JID should be valid"),
                is_from_me: false,
                is_group: false,
                ..Default::default()
            },
            ..Default::default()
        };

        // This should complete without panicking. The actual node sending
        // would fail since we're not connected, but the function should
        // handle that gracefully and log a warning.
        client.send_delivery_receipt(&info).await;

        // If we got here, the function executed successfully.
        // In a real scenario, we'd need to mock the transport to verify
        // the exact node sent, but basic functionality testing confirms
        // the method doesn't panic and logs appropriately.
    }

    #[tokio::test]
    async fn test_send_delivery_receipt_group() {
        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        let (client, _rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm)
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let info = MessageInfo {
            id: "GROUP-MSG-ID".into(),
            source: MessageSource {
                chat: "120363021033254949@g.us"
                    .parse()
                    .expect("test JID should be valid"),
                sender: "15551234567@s.whatsapp.net"
                    .parse()
                    .expect("test JID should be valid"),
                is_from_me: false,
                is_group: true,
                ..Default::default()
            },
            ..Default::default()
        };

        // Should complete without panicking for group messages too.
        client.send_delivery_receipt(&info).await;
    }

    #[tokio::test]
    async fn test_skip_delivery_receipt_for_own_messages() {
        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        let (client, _rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm)
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let info = MessageInfo {
            id: "OWN-MSG-ID".into(),
            source: MessageSource {
                chat: "12345@s.whatsapp.net"
                    .parse()
                    .expect("test JID should be valid"),
                sender: "12345@s.whatsapp.net"
                    .parse()
                    .expect("test JID should be valid"),
                is_from_me: true, // Own message
                is_group: false,
                ..Default::default()
            },
            ..Default::default()
        };

        // Should return early without attempting to send.
        // We can't easily assert that send_node was not called without
        // refactoring, but at least verify the function completes.
        client.send_delivery_receipt(&info).await;
    }

    #[tokio::test]
    async fn test_skip_delivery_receipt_for_empty_id() {
        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        let (client, _rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm)
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let info = MessageInfo {
            id: "".into(), // Empty ID
            source: MessageSource {
                chat: "12345@s.whatsapp.net"
                    .parse()
                    .expect("test JID should be valid"),
                sender: "12345@s.whatsapp.net"
                    .parse()
                    .expect("test JID should be valid"),
                is_from_me: false,
                is_group: false,
                ..Default::default()
            },
            ..Default::default()
        };

        // Should return early without attempting to send.
        client.send_delivery_receipt(&info).await;
    }

    #[tokio::test]
    async fn test_skip_delivery_receipt_for_status_broadcast() {
        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        let (client, _rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm)
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let info = MessageInfo {
            id: "STATUS-MSG-ID".into(),
            source: MessageSource {
                chat: "status@broadcast"
                    .parse()
                    .expect("test JID should be valid"), // Status broadcast
                sender: "12345@s.whatsapp.net"
                    .parse()
                    .expect("test JID should be valid"),
                is_from_me: false,
                is_group: true,
                ..Default::default()
            },
            ..Default::default()
        };

        // Should return early without attempting to send for status broadcasts.
        client.send_delivery_receipt(&info).await;
    }

    #[test]
    fn test_should_skip_delivery_receipt_for_newsletter() {
        let info = MessageInfo {
            id: "NEWSLETTER-MSG-ID".into(),
            source: MessageSource {
                chat: "120363173003902460@newsletter"
                    .parse()
                    .expect("newsletter JID should be valid"),
                sender: "120363173003902460@newsletter"
                    .parse()
                    .expect("newsletter JID should be valid"),
                is_from_me: false,
                is_group: false,
                ..Default::default()
            },
            ..Default::default()
        };

        assert!(
            !Client::should_send_delivery_receipt(&info),
            "generic delivery receipts must be skipped for newsletters"
        );
    }

    #[test]
    fn test_should_send_peer_msg_receipt_for_self_synced_messages() {
        // Self-synced messages (category="peer") should get delivery receipts
        // even though is_from_me is true.  WA Web sends type="peer_msg" for these.
        let info = MessageInfo {
            id: "PEER-MSG-ID".into(),
            source: MessageSource {
                chat: "155500012345@s.whatsapp.net"
                    .parse()
                    .expect("own PN JID should be valid"),
                sender: "155500012345@s.whatsapp.net"
                    .parse()
                    .expect("own PN JID should be valid"),
                is_from_me: true,
                is_group: false,
                ..Default::default()
            },
            category: MessageCategory::Peer,
            ..Default::default()
        };

        assert!(
            Client::should_send_delivery_receipt(&info),
            "peer device messages must get delivery receipts even when is_from_me"
        );
    }

    /// Create a test client with an event collector registered.
    async fn setup_client_with_collector() -> (Arc<Client>, Arc<TestEventCollector>) {
        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        let (client, _rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm)
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        let collector = Arc::new(TestEventCollector::default());
        client.subscribe_handler(collector.clone()).detach();
        (client, collector)
    }

    #[tokio::test]
    async fn receipt_send_errors_preserve_connection_failure() {
        let (client, _) = setup_client_with_collector().await;
        let chat = Jid::pn("15550001000");
        assert!(matches!(
            client.mark_as_read(&chat, None, &["message"]).await,
            Err(ReceiptError::Read(crate::client::ClientError::NotConnected))
        ));
        assert!(matches!(
            client.mark_as_played(&chat, None, &["message"]).await,
            Err(ReceiptError::Played(
                crate::client::ClientError::NotConnected
            ))
        ));
    }

    async fn setup_client_with_identities() -> (Arc<Client>, Arc<TestEventCollector>) {
        let (client, collector) = setup_client_with_collector().await;
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetId(Some(jid(
                "5511000000001@s.whatsapp.net",
            ))))
            .await;
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetLid(Some(jid(
                "100000000000001@lid",
            ))))
            .await;
        (client, collector)
    }

    /// A DM read we authored names the peer thread it belongs to, so the event
    /// has to move there: `from` is our own account, and a read filed under it
    /// lands on a thread with ourselves.
    #[test]
    fn a_read_we_authored_moves_to_the_peer_thread() {
        let addressing = address_receipt(
            jid("5511000000001:3@s.whatsapp.net"),
            Some(jid("5511999990000@s.whatsapp.net")),
            ReceiptType::Read,
            false,
            true,
        );

        assert_eq!(addressing.chat, jid("5511999990000@s.whatsapp.net"));
        assert_eq!(
            addressing.recipient,
            Some(jid("5511999990000@s.whatsapp.net"))
        );
        assert!(addressing.is_from_me);
        assert_eq!(addressing.receipt_type, ReceiptType::ReadSelf);
    }

    /// `chat` is a thread key and `recipient` is the wire value, so a device on
    /// the attribute is dropped from one and kept on the other — the same split
    /// `parse_message_info` makes for a message we sent.
    #[test]
    fn the_peer_thread_key_drops_a_device_the_recipient_keeps() {
        let addressing = address_receipt(
            jid("5511000000001@s.whatsapp.net"),
            Some(jid("5511999990000:12@s.whatsapp.net")),
            ReceiptType::Read,
            false,
            true,
        );

        assert_eq!(addressing.chat, jid("5511999990000@s.whatsapp.net"));
        assert_eq!(
            addressing.recipient,
            Some(jid("5511999990000:12@s.whatsapp.net"))
        );
    }

    #[test]
    fn a_played_we_authored_becomes_a_self_play() {
        let addressing = address_receipt(
            jid("100000000000001:7@lid"),
            Some(jid("200000000000002@lid")),
            ReceiptType::Played,
            false,
            true,
        );

        assert_eq!(addressing.chat, jid("200000000000002@lid"));
        assert_eq!(addressing.receipt_type, ReceiptType::PlayedSelf);
    }

    /// With read receipts turned off the primary already sends `read-self`, so
    /// there is nothing to promote — but the thread is still ours and still has
    /// to move to the peer before the read state is applied to it.
    #[test]
    fn a_read_self_we_authored_still_moves_to_the_peer_thread() {
        let addressing = address_receipt(
            jid("5511000000001:3@s.whatsapp.net"),
            Some(jid("5511999990000@s.whatsapp.net")),
            ReceiptType::ReadSelf,
            false,
            true,
        );

        assert_eq!(addressing.chat, jid("5511999990000@s.whatsapp.net"));
        assert!(addressing.is_from_me);
        assert_eq!(addressing.receipt_type, ReceiptType::ReadSelf);
    }

    /// A delivery we authored says one of our own devices received the message,
    /// not that the peer did. Re-addressing it would put a delivered tick on the
    /// peer's thread that no peer earned.
    #[test]
    fn a_delivery_we_authored_is_left_alone() {
        let addressing = address_receipt(
            jid("5511000000001@s.whatsapp.net"),
            Some(jid("5511999990000@s.whatsapp.net")),
            ReceiptType::Delivered,
            false,
            true,
        );

        assert_eq!(addressing.chat, jid("5511000000001@s.whatsapp.net"));
        assert_eq!(addressing.recipient, None);
        assert!(!addressing.is_from_me);
        assert_eq!(addressing.receipt_type, ReceiptType::Delivered);
    }

    /// WA Web rejects a self receipt that names no peer thread. We keep the
    /// event but must not promote it: a `ReadSelf` addressed to our own account
    /// would advance read state on a thread that does not exist.
    #[test]
    fn a_read_we_authored_without_a_peer_thread_is_left_alone() {
        let addressing = address_receipt(
            jid("5511000000001@s.whatsapp.net"),
            None,
            ReceiptType::Read,
            false,
            true,
        );

        assert_eq!(addressing.chat, jid("5511000000001@s.whatsapp.net"));
        assert_eq!(addressing.recipient, None);
        assert!(!addressing.is_from_me);
        assert_eq!(addressing.receipt_type, ReceiptType::Read);
    }

    /// A DM `recipient` is a user JID on every shape WA Web produces. If one
    /// ever names a thread that is not a DM, it is not the peer chat this
    /// re-addressing is for.
    #[test]
    fn a_read_we_authored_naming_a_non_peer_thread_is_left_alone() {
        for not_a_peer in [
            "120363000000000001@g.us",
            "status@broadcast",
            "120363000000000002@newsletter",
        ] {
            let addressing = address_receipt(
                jid("5511000000001@s.whatsapp.net"),
                Some(jid(not_a_peer)),
                ReceiptType::Read,
                false,
                true,
            );

            assert_eq!(
                addressing.chat,
                jid("5511000000001@s.whatsapp.net"),
                "{not_a_peer} should not be taken for a peer thread"
            );
            assert_eq!(addressing.receipt_type, ReceiptType::Read);
            assert!(!addressing.is_from_me);
        }
    }

    /// In a group the thread is already the group. WA Web's
    /// `handleGroupSimpleReceipt` reads `recipient` as the author of the message
    /// that was read, not as a chat, so it is not carried as a recipient either.
    #[test]
    fn a_group_read_we_authored_keeps_the_group_as_its_chat() {
        let addressing = address_receipt(
            jid("120363000000000001@g.us"),
            Some(jid("5511999990000@s.whatsapp.net")),
            ReceiptType::Read,
            true,
            true,
        );

        assert_eq!(addressing.chat, jid("120363000000000001@g.us"));
        assert_eq!(addressing.recipient, None);
        assert!(addressing.is_from_me);
        assert_eq!(addressing.receipt_type, ReceiptType::ReadSelf);
    }

    /// A retry from another of our own devices carries a `recipient` too, and
    /// `resolve_retry_chat_info` reads `chat` as the wire `from` to spot exactly
    /// that shape. Re-addressing it here would make the retry pipeline take the
    /// peer for the requester and re-encrypt to the wrong device.
    #[test]
    fn a_retry_we_authored_keeps_the_wire_from() {
        let addressing = address_receipt(
            jid("5511000000001:3@s.whatsapp.net"),
            Some(jid("5511999990000@s.whatsapp.net")),
            ReceiptType::Retry,
            false,
            true,
        );

        assert_eq!(addressing.chat, jid("5511000000001:3@s.whatsapp.net"));
        assert_eq!(addressing.recipient, None);
        assert!(!addressing.is_from_me);
        assert_eq!(addressing.receipt_type, ReceiptType::Retry);
    }

    #[test]
    fn a_receipt_someone_else_authored_is_untouched() {
        let addressing = address_receipt(
            jid("5511888880000@s.whatsapp.net"),
            Some(jid("5511999990000@s.whatsapp.net")),
            ReceiptType::Read,
            false,
            false,
        );

        assert_eq!(addressing.chat, jid("5511888880000@s.whatsapp.net"));
        assert_eq!(addressing.recipient, None);
        assert!(!addressing.is_from_me);
        assert_eq!(addressing.receipt_type, ReceiptType::Read);
    }

    fn dispatched_receipts(collector: &TestEventCollector) -> Vec<Receipt> {
        collector
            .events()
            .iter()
            .filter_map(|event| match &**event {
                Event::Receipt(receipt) => Some(receipt.clone()),
                _ => None,
            })
            .collect()
    }

    /// The reported shape: the primary reads a DM, the server fans its `read`
    /// back to this companion addressed from our own account, and the chat
    /// store only clears the badge for a self receipt.
    #[tokio::test]
    async fn a_primary_device_read_reaches_the_companion_as_a_self_read() {
        let (client, collector) = setup_client_with_identities().await;
        client
            .handle_receipt(node_to_arc(
                NodeBuilder::new("receipt")
                    .attr("from", "5511000000001:3@s.whatsapp.net")
                    .attr("recipient", "5511999990000@s.whatsapp.net")
                    .attr("id", "READ-OWN")
                    .attr("type", "read")
                    .children([NodeBuilder::new("list")
                        .children([
                            NodeBuilder::new("item").attr("id", "READ-1").build(),
                            NodeBuilder::new("item").attr("id", "READ-2").build(),
                        ])
                        .build()])
                    .build(),
            ))
            .await;

        let receipts = dispatched_receipts(&collector);
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].r#type, ReceiptType::ReadSelf);
        assert_eq!(receipts[0].source.chat, jid("5511999990000@s.whatsapp.net"));
        assert!(receipts[0].source.is_from_me);
        assert_eq!(
            receipts[0].source.sender,
            jid("5511000000001:3@s.whatsapp.net")
        );
        assert_eq!(
            receipts[0].message_ids,
            vec!["READ-1", "READ-2", "READ-OWN"]
        );
    }

    /// The same fan-out addressed from our own LID, which is how a LID-migrated
    /// account sees it: `is_own_jid` has to match on that identity as well as
    /// the PN, or the classification only ever works for half the accounts.
    #[tokio::test]
    async fn a_primary_device_read_from_our_own_lid_is_recognized() {
        let (client, collector) = setup_client_with_identities().await;
        client
            .handle_receipt(node_to_arc(
                NodeBuilder::new("receipt")
                    .attr("from", "100000000000001:2@lid")
                    .attr("recipient", "200000000000002@lid")
                    .attr("id", "READ-OWN-LID")
                    .attr("type", "read")
                    .build(),
            ))
            .await;

        let receipts = dispatched_receipts(&collector);
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].r#type, ReceiptType::ReadSelf);
        assert_eq!(receipts[0].source.chat, jid("200000000000002@lid"));
        assert!(receipts[0].source.is_from_me);
    }

    /// In a group the author is the `participant`, so the `from` check alone
    /// would never see it.
    #[tokio::test]
    async fn a_group_read_from_our_own_participant_is_a_self_read() {
        let (client, collector) = setup_client_with_identities().await;
        client
            .handle_receipt(node_to_arc(
                NodeBuilder::new("receipt")
                    .attr("from", "120363000000000001@g.us")
                    .attr("participant", "100000000000001:2@lid")
                    .attr("recipient", "200000000000002@lid")
                    .attr("id", "READ-OWN-GROUP")
                    .attr("type", "read")
                    .build(),
            ))
            .await;

        let receipts = dispatched_receipts(&collector);
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].r#type, ReceiptType::ReadSelf);
        assert_eq!(receipts[0].source.chat, jid("120363000000000001@g.us"));
        assert!(receipts[0].source.is_from_me);
    }

    /// An ordinary peer read keeps every field it had before this classification
    /// existed, `recipient` attribute or not.
    #[tokio::test]
    async fn a_peer_read_is_dispatched_unchanged() {
        let (client, collector) = setup_client_with_identities().await;
        client
            .handle_receipt(node_to_arc(
                NodeBuilder::new("receipt")
                    .attr("from", "5511888880000@s.whatsapp.net")
                    .attr("recipient", "5511999990000@s.whatsapp.net")
                    .attr("id", "PEER-READ")
                    .attr("type", "read")
                    .build(),
            ))
            .await;

        let receipts = dispatched_receipts(&collector);
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].r#type, ReceiptType::Read);
        assert_eq!(receipts[0].source.chat, jid("5511888880000@s.whatsapp.net"));
        assert!(!receipts[0].source.is_from_me);
        assert_eq!(receipts[0].source.recipient, None);
    }

    #[tokio::test]
    async fn an_aggregated_dm_receipt_is_never_classified_as_ours() {
        let (client, collector) = setup_client_with_identities().await;
        client
            .handle_receipt(node_to_arc(
                NodeBuilder::new("receipt")
                    .attr("from", "5511000000001@s.whatsapp.net")
                    .attr("recipient", "5511999990000@s.whatsapp.net")
                    .attr("id", "AGG-STANZA")
                    .attr("type", "read")
                    .children([NodeBuilder::new("participants")
                        .attr("message_id", "AGG-MESSAGE")
                        .children([
                            NodeBuilder::new("user")
                                .attr("jid", "5511999990000@s.whatsapp.net")
                                .build(),
                            NodeBuilder::new("user")
                                .attr("jid", "5511888880000@s.whatsapp.net")
                                .attr("type", "played")
                                .build(),
                        ])
                        .build()])
                    .build(),
            ))
            .await;

        let receipts = dispatched_receipts(&collector);
        assert_eq!(receipts.len(), 2);
        assert_eq!(receipts[0].r#type, ReceiptType::Read);
        assert_eq!(receipts[1].r#type, ReceiptType::Played);
        for receipt in receipts {
            assert_eq!(receipt.source.chat, jid("5511000000001@s.whatsapp.net"));
            assert!(!receipt.source.is_from_me);
            assert_eq!(receipt.message_ids, vec!["AGG-MESSAGE"]);
        }
    }

    #[tokio::test]
    async fn an_aggregated_group_receipt_classifies_our_own_user_like_the_simple_shape() {
        let (client, collector) = setup_client_with_identities().await;
        client
            .handle_receipt(node_to_arc(
                NodeBuilder::new("receipt")
                    .attr("from", "120363000000000001@g.us")
                    .attr("id", "AGG-GROUP-STANZA")
                    .attr("t", "1700000000")
                    .children([NodeBuilder::new("participants")
                        .attr("message_id", "AGG-GROUP-MESSAGE")
                        .children([
                            NodeBuilder::new("user")
                                .attr("jid", "100000000000001:2@lid")
                                .attr("type", "read")
                                .build(),
                            NodeBuilder::new("user")
                                .attr("jid", "5511000000001:3@s.whatsapp.net")
                                .attr("type", "played")
                                .build(),
                            NodeBuilder::new("user")
                                .attr("jid", "100000000000001@lid")
                                .attr("type", "delivery")
                                .build(),
                            NodeBuilder::new("user")
                                .attr("jid", "200000000000002@lid")
                                .attr("type", "read")
                                .build(),
                        ])
                        .build()])
                    .build(),
            ))
            .await;
        // Aggregated by type: the receipt-level type is ours to classify too.
        client
            .handle_receipt(node_to_arc(
                NodeBuilder::new("receipt")
                    .attr("from", "120363000000000001@g.us")
                    .attr("id", "AGG-GROUP-BY-TYPE")
                    .attr("type", "read")
                    .attr("t", "1700000000")
                    .children([NodeBuilder::new("participants")
                        .attr("key", "AGG-GROUP-KEY")
                        .children([NodeBuilder::new("user")
                            .attr("jid", "100000000000001@lid")
                            .build()])
                        .build()])
                    .build(),
            ))
            .await;

        let receipts = dispatched_receipts(&collector);
        assert_eq!(receipts.len(), 5);
        let expected = [
            (ReceiptType::ReadSelf, true),
            (ReceiptType::PlayedSelf, true),
            (ReceiptType::Delivered, false),
            (ReceiptType::Read, false),
            (ReceiptType::ReadSelf, true),
        ];
        for (receipt, (receipt_type, is_from_me)) in receipts.iter().zip(expected) {
            assert_eq!(receipt.r#type, receipt_type);
            assert_eq!(receipt.source.is_from_me, is_from_me);
            assert_eq!(receipt.source.chat, jid("120363000000000001@g.us"));
            assert_eq!(receipt.source.recipient, None);
        }
        assert_eq!(receipts[0].message_ids, vec!["AGG-GROUP-MESSAGE"]);
        assert_eq!(receipts[4].message_ids, vec!["AGG-GROUP-KEY"]);
        assert_eq!(receipts[0].source.sender, jid("100000000000001:2@lid"));
    }

    /// Verify that enc_rekey_retry receipt is dispatched as a Receipt event
    /// with EncRekeyRetry type so consumers can observe it.
    #[tokio::test]
    async fn test_enc_rekey_retry_receipt_dispatches_event() {
        let (client, collector) = setup_client_with_collector().await;

        // Build an enc_rekey_retry receipt node matching WA Web structure
        let node = node_to_arc(
            NodeBuilder::new("receipt")
                .attr("from", "5511999999999@s.whatsapp.net")
                .attr("id", "3EB0AABBCCDD")
                .attr("type", "enc_rekey_retry")
                .children([
                    NodeBuilder::new("enc_rekey")
                        .attr("call-creator", "5511888888888@s.whatsapp.net")
                        .attr("call-id", "CALL-123")
                        .attr("count", "1")
                        .build(),
                    NodeBuilder::new("registration")
                        .bytes(12345u32.to_be_bytes().to_vec())
                        .build(),
                ])
                .build(),
        );

        client.handle_receipt(node).await;

        // Must dispatch exactly one Receipt event with EncRekeyRetry type
        let events = collector.events();
        let receipt_events: Vec<_> = events
            .iter()
            .filter_map(|e| match &**e {
                Event::Receipt(r) => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(
            receipt_events.len(),
            1,
            "enc_rekey_retry must dispatch exactly one Receipt event"
        );
        assert_eq!(
            receipt_events[0].r#type,
            ReceiptType::EncRekeyRetry,
            "dispatched receipt must have EncRekeyRetry type"
        );
        assert_eq!(receipt_events[0].message_ids, vec!["3EB0AABBCCDD"]);
    }

    /// The ordinary listless delivery receipt: its stanza id is the single
    /// entry in `message_ids`, and the id string is moved into that vector
    /// rather than copied into it.
    #[tokio::test]
    async fn simple_delivery_receipt_carries_only_its_stanza_id() {
        let (client, collector) = setup_client_with_collector().await;

        let node = node_to_arc(
            NodeBuilder::new("receipt")
                .attr("from", "5511999999999@s.whatsapp.net")
                .attr("id", "3EB0A1B2C3D4E5F60718")
                .attr("t", "1758000000")
                .build(),
        );
        client.handle_receipt(node).await;

        let events = collector.events();
        let receipts: Vec<_> = events
            .iter()
            .filter_map(|e| match &**e {
                Event::Receipt(r) => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(receipts.len(), 1, "one receipt event");
        assert_eq!(receipts[0].message_ids, vec!["3EB0A1B2C3D4E5F60718"]);
        assert_eq!(receipts[0].r#type, ReceiptType::Delivered);
    }

    /// Failure shape: a receipt with no `id` is still dropped without an event,
    /// which is what the id string being consumed downstream must not change.
    #[tokio::test]
    async fn receipt_without_an_id_dispatches_nothing() {
        let (client, collector) = setup_client_with_collector().await;

        let node = node_to_arc(
            NodeBuilder::new("receipt")
                .attr("from", "5511999999999@s.whatsapp.net")
                .attr("t", "1758000000")
                .build(),
        );
        client.handle_receipt(node).await;

        assert!(
            !collector
                .events()
                .iter()
                .any(|e| matches!(&**e, Event::Receipt(_))),
            "an id-less receipt must not reach consumers"
        );
    }

    /// Verify that enc_rekey_retry without <enc_rekey> child still dispatches
    /// the Receipt event (graceful degradation, no crash).
    #[tokio::test]
    async fn test_enc_rekey_retry_receipt_without_child_still_dispatches() {
        let (client, collector) = setup_client_with_collector().await;

        // Malformed: no <enc_rekey> child
        let node = node_to_arc(
            NodeBuilder::new("receipt")
                .attr("from", "5511999999999@s.whatsapp.net")
                .attr("id", "3EB0AABBCCDD")
                .attr("type", "enc_rekey_retry")
                .build(),
        );

        client.handle_receipt(node).await;

        // Should still dispatch the Receipt event even without <enc_rekey> child
        let events = collector.events();
        let receipt_events: Vec<_> = events
            .iter()
            .filter_map(|e| match &**e {
                Event::Receipt(r) => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(
            receipt_events.len(),
            1,
            "malformed enc_rekey_retry must still dispatch Receipt event"
        );
        assert_eq!(receipt_events[0].r#type, ReceiptType::EncRekeyRetry);
    }

    #[test]
    fn test_should_skip_non_peer_self_messages() {
        // Normal self messages (no category) should still be skipped.
        let info = MessageInfo {
            id: "SELF-MSG-ID".into(),
            source: MessageSource {
                chat: "155500012345@s.whatsapp.net"
                    .parse()
                    .expect("own PN JID should be valid"),
                sender: "155500012345@s.whatsapp.net"
                    .parse()
                    .expect("own PN JID should be valid"),
                is_from_me: true,
                is_group: false,
                ..Default::default()
            },
            ..Default::default()
        };

        assert!(
            !Client::should_send_delivery_receipt(&info),
            "non-peer self messages must not get delivery receipts"
        );
    }

    /// Aggregated-by-message receipt: fan out one Receipt event per `<user>`
    /// with that user's type, and use the `message_id` attr (not the stanza
    /// id) as the message id. Matches `WAWebHandleMsgReceiptParser` m() branch.
    #[tokio::test]
    async fn test_aggregated_by_message_receipt_fans_out_per_user() {
        let (client, collector) = setup_client_with_collector().await;

        let node = node_to_arc(
            NodeBuilder::new("receipt")
                .attr("from", "120363000000000001@g.us")
                .attr("id", "STANZA-AGG-XYZ")
                .attr("t", "1700000000")
                .children([NodeBuilder::new("participants")
                    .attr("message_id", "REAL-MSG-ID")
                    .children([
                        NodeBuilder::new("user")
                            .attr("jid", "99000000000001@lid")
                            .attr("t", "1700000001")
                            .attr("type", "delivery")
                            .build(),
                        NodeBuilder::new("user")
                            .attr("jid", "99000000000002@lid")
                            .attr("t", "1700000002")
                            .attr("type", "read")
                            .build(),
                        NodeBuilder::new("user")
                            .attr("jid", "99000000000003@lid")
                            .attr("t", "1700000003")
                            .attr("type", "inactive")
                            .build(),
                    ])
                    .build()])
                .build(),
        );
        client.handle_receipt(node).await;

        let events = collector.events();
        let receipts: Vec<_> = events
            .iter()
            .filter_map(|e| match &**e {
                Event::Receipt(r) => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(receipts.len(), 3, "must dispatch one event per <user>");
        for r in &receipts {
            assert_eq!(
                r.message_ids,
                vec!["REAL-MSG-ID"],
                "fan-out events must use participants.message_id, not stanza id"
            );
            assert_eq!(r.source.chat.user, "120363000000000001");
        }
        assert_eq!(receipts[0].r#type, ReceiptType::Delivered);
        assert_eq!(receipts[0].source.sender.user, "99000000000001");
        assert_eq!(receipts[1].r#type, ReceiptType::Read);
        assert_eq!(receipts[2].r#type, ReceiptType::Inactive);
    }

    /// participant_pn must land in the Receipt event's sender_alt on both shapes.
    #[tokio::test]
    async fn test_receipt_threads_participant_pn_into_sender_alt() {
        let (client, collector) = setup_client_with_collector().await;

        // Aggregated shape: per-user participant_pn.
        client
            .handle_receipt(node_to_arc(
                NodeBuilder::new("receipt")
                    .attr("from", "120363000000000001@g.us")
                    .attr("id", "STANZA-PPN")
                    .attr("t", "1700000000")
                    .children([NodeBuilder::new("participants")
                        .attr("message_id", "MSG-PPN")
                        .children([NodeBuilder::new("user")
                            .attr("jid", "99000000000001@lid")
                            .attr("participant_pn", "15551234567@s.whatsapp.net")
                            .attr("type", "read")
                            .build()])
                        .build()])
                    .build(),
            ))
            .await;

        // Simple shape: receipt-level participant_pn.
        client
            .handle_receipt(node_to_arc(
                NodeBuilder::new("receipt")
                    .attr("from", "99000000000002@lid")
                    .attr("id", "STANZA-PPN-SIMPLE")
                    .attr("participant_pn", "15557654321@s.whatsapp.net")
                    .attr("t", "1700000000")
                    .build(),
            ))
            .await;

        let events = collector.events();
        let receipts: Vec<_> = events
            .iter()
            .filter_map(|e| match &**e {
                Event::Receipt(r) => Some(r),
                _ => None,
            })
            .collect();

        let agg = receipts
            .iter()
            .find(|r| r.message_ids.iter().any(|id| id == "MSG-PPN"))
            .expect("aggregated receipt dispatched");
        assert_eq!(
            agg.source.sender_alt.as_ref().expect("sender_alt set").user,
            "15551234567",
            "aggregated receipt must thread per-user participant_pn into sender_alt"
        );

        let simple = receipts
            .iter()
            .find(|r| r.message_ids.iter().any(|id| id == "STANZA-PPN-SIMPLE"))
            .expect("simple receipt dispatched");
        assert_eq!(
            simple
                .source
                .sender_alt
                .as_ref()
                .expect("sender_alt set")
                .user,
            "15557654321",
            "simple receipt must thread receipt-level participant_pn into sender_alt"
        );
    }

    #[tokio::test]
    async fn status_receipt_names_actor_and_keeps_post_author_separate() {
        for (participant, own, kind, normalized) in [
            ("100000000000002@lid", false, "read", ReceiptType::Read),
            (
                "15550000002@s.whatsapp.net",
                false,
                "read",
                ReceiptType::Read,
            ),
            ("100000000000001:2@lid", true, "read", ReceiptType::ReadSelf),
            (
                "5511000000001:2@s.whatsapp.net",
                true,
                "played",
                ReceiptType::PlayedSelf,
            ),
            (
                "100000000000001@lid",
                true,
                "delivery",
                ReceiptType::Delivered,
            ),
        ] {
            let (client, collector) = setup_client_with_identities().await;
            client
                .handle_receipt(node_to_arc(
                    NodeBuilder::new("receipt")
                        .attr("id", "STATUS-ACTOR")
                        .attr("from", "status@broadcast")
                        .attr("type", kind)
                        .attr("participant", participant)
                        .attr(
                            "participant_pn",
                            if own {
                                "5511000000001@s.whatsapp.net"
                            } else {
                                "15550000002@s.whatsapp.net"
                            },
                        )
                        .attr("participant_username", "synthetic_user")
                        .attr("recipient", "100000000000003@lid")
                        .attr("t", "1700000000")
                        .build(),
                ))
                .await;
            let events = collector.events();
            let receipt = events
                .iter()
                .find_map(|e| match &**e {
                    Event::Receipt(r) => Some(r),
                    _ => None,
                })
                .unwrap();
            assert_eq!(receipt.source.chat, jid("status@broadcast"));
            assert_eq!(receipt.source.sender, jid(participant));
            assert_eq!(receipt.source.is_from_me, own);
            assert_eq!(receipt.source.recipient, Some(jid("100000000000003@lid")));
            assert_eq!(receipt.r#type, normalized);
            assert_eq!(
                receipt.source.sender_alt.is_some(),
                participant.contains("@lid")
            );
            assert!(
                client
                    .lid_pn_cache
                    .get_phone_number("100000000000002")
                    .await
                    .is_none(),
                "receipt identity does not add a learning policy"
            );
        }
    }

    #[tokio::test]
    async fn status_receipt_missing_or_invalid_identity_never_binds_an_alias() {
        for (participant, pn, recipient, has_actor, has_alias) in [
            (None, Some("15550000002@s.whatsapp.net"), None, false, false),
            (
                Some("invalid"),
                Some("15550000002@s.whatsapp.net"),
                None,
                false,
                false,
            ),
            (
                Some("120363000000001@g.us"),
                Some("15550000002@s.whatsapp.net"),
                None,
                false,
                false,
            ),
            (Some("100000000000002@lid"), None, None, true, false),
            (
                Some("100000000000002@lid"),
                Some("invalid"),
                None,
                true,
                false,
            ),
            (
                Some("100000000000002@lid"),
                Some("100000000000004@lid"),
                Some("status@broadcast"),
                true,
                false,
            ),
            (
                Some("100000000000002@lid"),
                Some("@s.whatsapp.net"),
                Some("invalid"),
                true,
                false,
            ),
            (
                Some("100000000000002@lid"),
                Some("15550000002@s.whatsapp.net"),
                None,
                true,
                true,
            ),
        ] {
            let (client, collector) = setup_client_with_collector().await;
            let mut node = NodeBuilder::new("receipt")
                .attr("id", "STATUS-OPTIONAL")
                .attr("from", "status@broadcast")
                .attr("type", "read")
                .attr("t", "1700000000");
            if let Some(p) = participant {
                node = node.attr("participant", p);
            }
            if let Some(p) = pn {
                node = node.attr("participant_pn", p);
            }
            if let Some(p) = recipient {
                node = node.attr("recipient", p);
            }
            client.handle_receipt(node_to_arc(node.build())).await;
            let events = collector.events();
            let receipt = events
                .iter()
                .find_map(|e| match &**e {
                    Event::Receipt(r) => Some(r),
                    _ => None,
                })
                .unwrap();
            assert_eq!(
                receipt.source.sender,
                if has_actor {
                    jid(participant.unwrap())
                } else {
                    jid("status@broadcast")
                }
            );
            assert_eq!(receipt.source.sender_alt.is_some(), has_alias);
            assert!(receipt.source.recipient.is_none());
            assert!(!receipt.source.is_from_me);
        }
    }

    #[tokio::test]
    async fn status_receipt_aggregate_classifies_each_actor_without_stanza_recipient() {
        let (client, collector) = setup_client_with_identities().await;
        client
            .handle_receipt(node_to_arc(
                NodeBuilder::new("receipt")
                    .attr("from", "status@broadcast")
                    .attr("id", "STATUS-AGG")
                    .attr("recipient", "100000000000099@lid")
                    .attr("t", "1700000000")
                    .children([NodeBuilder::new("participants")
                        .attr("message_id", "STATUS-POST")
                        .children(["100000000000001@lid", "100000000000002@lid"].map(|p| {
                            NodeBuilder::new("user")
                                .attr("jid", p)
                                .attr("type", "read")
                                .attr("t", "1700000001")
                                .build()
                        }))
                        .build()])
                    .build(),
            ))
            .await;
        let events = collector.events();
        let receipts: Vec<_> = events
            .iter()
            .filter_map(|e| match &**e {
                Event::Receipt(r) => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(receipts.len(), 2);
        for (r, own) in receipts.iter().zip([true, false]) {
            assert_eq!(r.source.chat, jid("status@broadcast"));
            assert_eq!(r.source.is_from_me, own);
            assert_eq!(
                r.r#type,
                if own {
                    ReceiptType::ReadSelf
                } else {
                    ReceiptType::Read
                }
            );
            assert!(r.source.recipient.is_none());
            assert!(r.source.sender_alt.is_none());
        }
    }

    #[tokio::test]
    async fn test_receipt_offline_attr_propagated() {
        let (client, collector) = setup_client_with_collector().await;

        // Drained from the offline queue: carries the `offline` attr.
        client
            .handle_receipt(node_to_arc(
                NodeBuilder::new("receipt")
                    .attr("from", "15551234567@s.whatsapp.net")
                    .attr("id", "OFFLINE-RCPT")
                    .attr("offline", "1")
                    .attr("t", "1700000000")
                    .build(),
            ))
            .await;

        // Live delivery: no `offline` attr.
        client
            .handle_receipt(node_to_arc(
                NodeBuilder::new("receipt")
                    .attr("from", "15551234567@s.whatsapp.net")
                    .attr("id", "LIVE-RCPT")
                    .attr("t", "1700000000")
                    .build(),
            ))
            .await;

        let events = collector.events();
        let receipts: Vec<_> = events
            .iter()
            .filter_map(|e| match &**e {
                Event::Receipt(r) => Some(r),
                _ => None,
            })
            .collect();

        let offline = receipts
            .iter()
            .find(|r| r.message_ids.iter().any(|id| id == "OFFLINE-RCPT"))
            .expect("offline receipt dispatched");
        assert!(
            offline.offline,
            "receipt with the offline attr sets offline=true"
        );

        let live = receipts
            .iter()
            .find(|r| r.message_ids.iter().any(|id| id == "LIVE-RCPT"))
            .expect("live receipt dispatched");
        assert!(
            !live.offline,
            "receipt without the offline attr sets offline=false"
        );
    }

    /// Missing per-user `t`: the fan-out event's timestamp falls back to
    /// the stanza-level `t` rather than collapsing to epoch zero (which
    /// was the previous behavior).
    #[tokio::test]
    async fn test_aggregated_user_missing_t_uses_stanza_timestamp() {
        let (client, collector) = setup_client_with_collector().await;

        let node = node_to_arc(
            NodeBuilder::new("receipt")
                .attr("from", "120363000000000001@g.us")
                .attr("id", "STANZA-AGG-NOT")
                .attr("t", "1700000000")
                .children([NodeBuilder::new("participants")
                    .attr("message_id", "REAL-MSG-NOT")
                    .children([NodeBuilder::new("user")
                        .attr("jid", "99000000000001@lid")
                        .attr("type", "delivery")
                        .build()])
                    .build()])
                .build(),
        );
        client.handle_receipt(node).await;

        let events = collector.events();
        let r = events
            .iter()
            .find_map(|e| match &**e {
                Event::Receipt(r) => Some(r),
                _ => None,
            })
            .expect("expected Receipt");
        let expected = wacore::time::from_secs(1700000000).expect("valid ts");
        assert_eq!(r.timestamp, expected);
    }

    /// Aggregated-by-type receipt: `<participants key="...">` without
    /// `message_id`. All users inherit the receipt-level type. Mirrors d() branch.
    #[tokio::test]
    async fn test_aggregated_by_type_receipt_uses_receipt_level_type() {
        let (client, collector) = setup_client_with_collector().await;

        let node = node_to_arc(
            NodeBuilder::new("receipt")
                .attr("from", "120363000000000001@g.us")
                .attr("id", "STANZA-KEY")
                .attr("type", "read")
                .attr("t", "1700000000")
                .children([NodeBuilder::new("participants")
                    .attr("key", "AGG-KEY")
                    .children([NodeBuilder::new("user")
                        .attr("jid", "99000000000001@lid")
                        .attr("t", "1700000001")
                        .build()])
                    .build()])
                .build(),
        );
        client.handle_receipt(node).await;

        let events = collector.events();
        let receipts: Vec<_> = events
            .iter()
            .filter_map(|e| match &**e {
                Event::Receipt(r) => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].r#type, ReceiptType::Read);
        assert_eq!(receipts[0].message_ids, vec!["AGG-KEY"]);
    }

    /// `<list><item id=.../>` batched read receipt: all items plus the stanza
    /// id (appended last) must end up in `message_ids`. Pre-fix only the
    /// stanza id was kept.
    #[tokio::test]
    async fn test_simple_receipt_with_list_collects_all_ids() {
        let (client, collector) = setup_client_with_collector().await;

        let node = node_to_arc(
            NodeBuilder::new("receipt")
                .attr("from", "99000000000001@s.whatsapp.net")
                .attr("id", "MSG-A")
                .attr("type", "read")
                .attr("t", "1700000000")
                .children([NodeBuilder::new("list")
                    .children([
                        NodeBuilder::new("item").attr("id", "MSG-B").build(),
                        NodeBuilder::new("item").attr("id", "MSG-C").build(),
                    ])
                    .build()])
                .build(),
        );
        client.handle_receipt(node).await;

        let events = collector.events();
        let r = events
            .iter()
            .find_map(|e| match &**e {
                Event::Receipt(r) => Some(r),
                _ => None,
            })
            .expect("expected Receipt");
        // Stanza id is appended LAST per WAWebHandleMsgReceiptParser.
        assert_eq!(r.message_ids, vec!["MSG-B", "MSG-C", "MSG-A"]);
        assert_eq!(r.r#type, ReceiptType::Read);
    }

    /// Simple receipt without `<list>`: only the stanza id is in message_ids.
    #[tokio::test]
    async fn test_simple_receipt_without_list_uses_stanza_id() {
        let (client, collector) = setup_client_with_collector().await;

        let node = node_to_arc(
            NodeBuilder::new("receipt")
                .attr("from", "99000000000001@s.whatsapp.net")
                .attr("id", "SOLO-MSG")
                .attr("t", "1700000000")
                .build(),
        );
        client.handle_receipt(node).await;

        let events = collector.events();
        let r = events
            .iter()
            .find_map(|e| match &**e {
                Event::Receipt(r) => Some(r),
                _ => None,
            })
            .expect("expected Receipt");
        assert_eq!(r.message_ids, vec!["SOLO-MSG"]);
        assert_eq!(r.r#type, ReceiptType::Delivered);
    }

    /// Verify that receipt nodes use JID-typed attrs for `to` and `participant`,
    /// ensuring the NodeValue::Jid optimization is not accidentally regressed to to_string.
    #[test]
    fn test_receipt_node_uses_jid_attrs() {
        use wacore_binary::NodeValue;

        let chat_jid: Jid = "120363021033254949@g.us"
            .parse()
            .expect("test JID should be valid");
        let sender_jid: Jid = "15551234567@s.whatsapp.net"
            .parse()
            .expect("test JID should be valid");

        // Build a group receipt node using the same pattern as send_delivery_receipt
        let node = NodeBuilder::new("receipt")
            .attr("id", "MSG-123")
            .attr("to", chat_jid.clone())
            .attr("participant", sender_jid.clone())
            .build();

        // "to" must be stored as NodeValue::Jid, not NodeValue::String
        let to_attr = node.attrs.get("to").expect("receipt must have 'to' attr");
        assert!(
            matches!(to_attr, NodeValue::Jid(_)),
            "'to' attr should be JID-typed, got: {:?}",
            to_attr
        );
        assert_eq!(to_attr.to_jid().unwrap(), chat_jid);

        // "participant" must also be JID-typed
        let participant_attr = node
            .attrs
            .get("participant")
            .expect("group receipt must have 'participant' attr");
        assert!(
            matches!(participant_attr, NodeValue::Jid(_)),
            "'participant' attr should be JID-typed, got: {:?}",
            participant_attr
        );
        assert_eq!(participant_attr.to_jid().unwrap(), sender_jid);
    }

    fn jid(s: &str) -> Jid {
        s.parse().expect("test JID")
    }

    #[test]
    fn played_receipt_group_is_played_with_participant() {
        let node = build_played_receipt_node(
            &jid("123@g.us"),
            Some(&jid("456@s.whatsapp.net")),
            &["M1"],
            "100",
            false,
        );
        assert_eq!(node.tag, "receipt");
        assert_eq!(
            node.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("played")
        );
        assert_eq!(
            node.attrs
                .get("participant")
                .and_then(|v| v.to_jid().map(|j| j.to_string()))
                .as_deref(),
            Some("456@s.whatsapp.net")
        );
    }

    #[test]
    fn played_receipt_dm_is_played_without_participant() {
        // WA Web drops `participant` in DMs (PlayedReceiptJob `r.isUser() ? null`).
        let node =
            build_played_receipt_node(&jid("456@s.whatsapp.net"), None, &["M1"], "100", false);
        assert_eq!(
            node.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("played")
        );
        assert!(node.attrs.get("participant").is_none());
    }

    #[test]
    fn played_receipt_newsletter_is_played_self() {
        let chat = jid("123@newsletter");
        let self_only = ReceiptVisibility::AccountPrivacy.self_only(&chat, false);
        let node = build_played_receipt_node(&chat, None, &["M1"], "100", self_only);
        assert_eq!(
            node.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("played-self")
        );
        assert!(node.attrs.get("participant").is_none());
    }

    #[test]
    fn played_receipt_extra_ids_go_into_list() {
        let node = build_played_receipt_node(
            &jid("456@s.whatsapp.net"),
            None,
            &["M1", "M2", "M3"],
            "100",
            false,
        );
        assert_eq!(
            node.attrs.get("id").map(|v| v.as_str()).as_deref(),
            Some("M1")
        );
        let list = node
            .get_optional_child("list")
            .expect("extra ids must produce a <list>");
        assert_eq!(list.children().map(|c| c.len()).unwrap_or(0), 2);
    }

    #[test]
    fn played_receipt_status_broadcast_carries_participant() {
        let node = build_played_receipt_node(
            &jid("status@broadcast"),
            Some(&jid("456@s.whatsapp.net")),
            &["M1"],
            "100",
            false,
        );
        assert_eq!(
            node.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("played")
        );
        assert_eq!(
            node.attrs
                .get("participant")
                .and_then(|v| v.to_jid().map(|j| j.to_string()))
                .as_deref(),
            Some("456@s.whatsapp.net")
        );
    }

    #[test]
    fn played_receipt_broadcast_list_carries_participant() {
        let node = build_played_receipt_node(
            &jid("120363000000000001@broadcast"),
            Some(&jid("456@s.whatsapp.net")),
            &["M1"],
            "100",
            false,
        );
        assert_eq!(
            node.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("played")
        );
        assert_eq!(
            node.attrs
                .get("participant")
                .and_then(|v| v.to_jid().map(|j| j.to_string()))
                .as_deref(),
            Some("456@s.whatsapp.net")
        );
    }

    #[test]
    fn read_receipt_dm_is_read_without_class() {
        let node = build_read_receipt_node(
            &jid("456@s.whatsapp.net"),
            None,
            &["M1"],
            "100",
            None,
            false,
        );
        assert_eq!(
            node.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("read")
        );
        assert!(node.attrs.get("class").is_none());
        assert!(node.attrs.get("peer_participant_pn").is_none());
    }

    #[test]
    fn read_receipt_newsletter_is_read_self() {
        let chat = jid("123@newsletter");
        let self_only = ReceiptVisibility::AccountPrivacy.self_only(&chat, false);
        let node = build_read_receipt_node(&chat, None, &["M1"], "100", None, self_only);
        assert_eq!(
            node.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("read-self")
        );
    }

    #[test]
    fn read_receipt_status_carries_class_and_peer_pn() {
        let pn = jid("559980000001@s.whatsapp.net");
        let node = build_read_receipt_node(
            &jid("status@broadcast"),
            Some(&jid("100000012345678@lid")),
            &["M1"],
            "100",
            Some(&pn),
            false,
        );
        assert_eq!(
            node.attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("read")
        );
        assert_eq!(
            node.attrs.get("class").map(|v| v.as_str()).as_deref(),
            Some("status")
        );
        assert!(
            node.attrs.get("context").is_none(),
            "the marker moved to `class`; emitting both would let the old attr survive"
        );
        assert_eq!(
            node.attrs
                .get("peer_participant_pn")
                .and_then(|v| v.to_jid().map(|j| j.to_string()))
                .as_deref(),
            Some("559980000001@s.whatsapp.net")
        );
    }

    fn offline_info(id: &str, chat: &str, sender: &str, is_group: bool) -> Arc<MessageInfo> {
        let mut info = info_with(chat, sender, is_group);
        info.id = id.into();
        info.is_offline = true;
        Arc::new(info)
    }

    /// Counterfactual for issue #1619: changing only the offline path must not
    /// turn the live peer receipts' original ids into aggregate list items.
    #[tokio::test]
    async fn offline_peer_receipts_are_sent_individually() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let infos: Vec<_> = ["PEER_A", "PEER_B", "PEER_C"]
            .into_iter()
            .map(|id| {
                let mut info = info_with("99000000000001@lid", "99000000000001:7@lid", false);
                info.id = id.into();
                info.category = MessageCategory::Peer;
                info.source.is_from_me = true;
                info.source.recipient = Some(jid("99000000000002:9@lid"));
                Arc::new(info)
            })
            .collect();

        // Proven wire control: the live receipt worker sends all three ids
        // individually, with no additional transport ack.
        for info in &infos {
            client.ack_received_message(info);
        }
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        let live = crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
        assert_eq!(live.len(), 3);

        client.inbound_commit_batch.reset();
        client.swap_message_semaphore(1);
        for info in &infos {
            let mut offline = (**info).clone();
            offline.is_offline = true;
            client.ack_received_message(&Arc::new(offline));
        }
        assert_eq!(client.offline_receipt_buffer_len(), 3);
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        assert_eq!(
            transport.sent().len(),
            3,
            "no early peer bypass of the buffer"
        );

        // A failed durable flush cannot release even these already-processed
        // messages' receipts; the successful retry drains the actual buffer.
        client
            .inbound_commit_batch
            .fail_flushes
            .store(true, std::sync::atomic::Ordering::Release);
        assert!(
            !client
                .flush_inbound_commits_under_permit(false, None, None)
                .await
        );
        assert_eq!(client.offline_receipt_buffer_len(), 3);
        assert_eq!(transport.sent().len(), 3);
        client
            .inbound_commit_batch
            .fail_flushes
            .store(false, std::sync::atomic::Ordering::Release);
        assert!(
            client
                .flush_inbound_commits_under_permit(true, None, None)
                .await
        );
        assert_eq!(
            client.outbound_flush.pending(),
            1,
            "one tracked flush owns the batch"
        );
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        assert_eq!(client.outbound_flush.pending(), 0);
        assert_eq!(client.offline_receipt_buffer_capacity(), 0);

        let frames = crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
        assert_eq!(
            frames.len(),
            6,
            "offline peers A/B/C each need their own receipt"
        );
        for (frame, id) in frames
            .iter()
            .zip(["PEER_A", "PEER_B", "PEER_C"].into_iter().cycle())
        {
            let node = wacore_binary::marshal::unmarshal_packed_ref(frame).unwrap();
            assert_eq!(node.tag.as_ref(), "receipt", "no extra transport ack");
            assert_eq!(node.get_attr("id").unwrap().as_str(), id);
            assert_eq!(node.get_attr("type").unwrap().as_str(), "peer_msg");
            assert_eq!(
                node.get_attr("to").unwrap().as_str(),
                "99000000000001:7@lid"
            );
            assert!(node.get_attr("recipient").is_none());
            assert!(node.get_attr("participant").is_none());
            assert!(
                node.get_attr("t").is_none(),
                "individual receipt convention"
            );
            assert!(node.children().is_none(), "no aggregate list");
        }
    }

    #[tokio::test]
    async fn mixed_offline_receipts_keep_routing_and_aggregation_through_shutdown() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.set_force_active_delivery_receipts(true);
        client.inbound_commit_batch.reset();
        client.swap_message_semaphore(1);
        let own = "99000000000001:7@lid";
        let chat = "99000000000001@lid";
        let mut peer_a = (*offline_info("PEER_A", chat, own, false)).clone();
        peer_a.category = MessageCategory::Peer;
        peer_a.source.is_from_me = true;
        peer_a.source.recipient = Some(jid("99000000000002:9@lid"));
        let mut peer_b = peer_a.clone();
        peer_b.id = "PEER_B".into();
        let mut peer_c = peer_a.clone();
        peer_c.id = "PEER_C".into();
        peer_c.source.chat = jid("120363000000000081@g.us");
        peer_c.source.is_group = true;
        let mut fanout = peer_a.clone();
        fanout.id = "FANOUT_A".into();
        fanout.category = MessageCategory::Empty;
        let mut fanout_b = fanout.clone();
        fanout_b.id = "FANOUT_B".into();
        let mut other_recipient = fanout.clone();
        other_recipient.id = "FANOUT_C".into();
        other_recipient.source.recipient = Some(jid("99000000000003:11@lid"));
        for info in [
            offline_info("NORMAL_A", chat, own, false),
            Arc::new(peer_a),
            offline_info("NORMAL_B", chat, own, false),
            Arc::new(peer_b),
            Arc::new(peer_c),
            offline_info("NORMAL_C", chat, own, false),
            Arc::new(fanout),
            Arc::new(fanout_b),
            Arc::new(other_recipient),
        ] {
            client.ack_received_message(&info);
        }
        assert_eq!(client.offline_receipt_buffer_len(), 9);
        assert!(transport.sent().is_empty());
        let report = client.shutdown().await;
        assert_eq!(report.inbound, crate::flush_scope::DrainOutcome::Completed);
        assert_eq!(report.outbound, crate::flush_scope::DrainOutcome::Completed);
        assert!(report.device.is_ok());
        assert_eq!(client.outbound_flush.pending(), 0);
        let frames = crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
        let nodes: Vec<_> = frames
            .iter()
            .map(|frame| wacore_binary::marshal::unmarshal_packed_ref(frame).unwrap())
            .collect();
        assert_eq!(nodes.len(), 6);
        assert!(nodes.iter().all(|node| node.tag.as_ref() == "receipt"));
        assert_eq!(
            nodes
                .iter()
                .map(|node| node.get_attr("id").unwrap().as_str())
                .collect::<Vec<_>>(),
            [
                "NORMAL_A", "PEER_A", "PEER_B", "PEER_C", "FANOUT_A", "FANOUT_C"
            ]
        );
        let list_ids = |index: usize| {
            nodes[index]
                .get_optional_child("list")
                .unwrap()
                .children()
                .unwrap()
                .iter()
                .map(|item| item.get_attr("id").unwrap().as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(list_ids(0), ["NORMAL_B", "NORMAL_C"]);
        assert!(nodes[0].get_attr("type").is_none());
        assert_eq!(list_ids(4), ["FANOUT_B"]);
        let timestamp = nodes[0].get_attr("t").unwrap().as_str();
        assert!(timestamp.parse::<i64>().is_ok());
        for (index, recipient) in [(4, "99000000000002@lid"), (5, "99000000000003@lid")] {
            assert_eq!(nodes[index].get_attr("to").unwrap().as_str(), own);
            assert_eq!(nodes[index].get_attr("type").unwrap().as_str(), "sender");
            assert_eq!(
                nodes[index].get_attr("recipient").unwrap().as_str(),
                recipient
            );
            assert_eq!(nodes[index].get_attr("t").unwrap().as_str(), timestamp);
        }
        for node in &nodes[1..4] {
            assert_eq!(node.get_attr("type").unwrap().as_str(), "peer_msg");
            assert!(node.children().is_none());
            assert!(node.get_attr("t").is_none());
            assert!(node.get_attr("recipient").is_none());
        }
        assert_eq!(nodes[1].get_attr("to").unwrap().as_str(), own);
        assert_eq!(nodes[2].get_attr("to").unwrap().as_str(), own);
        assert!(nodes[1].get_attr("participant").is_none());
        assert_eq!(
            nodes[3].get_attr("to").unwrap().as_str(),
            "120363000000000081@g.us"
        );
        assert_eq!(nodes[3].get_attr("participant").unwrap().as_str(), own);
    }

    #[tokio::test]
    async fn offline_peer_receipts_drop_on_closed_scope_and_reset() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.inbound_commit_batch.reset();
        let mut info = (*offline_info(
            "OLD_PEER",
            "99000000000001@lid",
            "99000000000001:7@lid",
            false,
        ))
        .clone();
        info.category = MessageCategory::Peer;
        client.ack_received_message(&Arc::new(info.clone()));
        client.outbound_flush.close();
        client.flush_offline_receipts();
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        assert!(transport.sent().is_empty());
        assert_eq!(client.outbound_flush.pending(), 0);
        assert_eq!(client.offline_receipt_buffer_capacity(), 0);

        client.ack_received_message(&Arc::new(info.clone()));
        assert_eq!(client.offline_receipt_buffer_len(), 1);
        client.clear_offline_receipt_buffer();
        client.inbound_commit_batch.reset();
        client.outbound_flush.reopen();
        info.id = "NEW_PEER".into();
        client.ack_received_message(&Arc::new(info));
        assert!(
            client
                .flush_inbound_commits_under_permit(true, None, None)
                .await
        );
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        let frames = crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
        assert_eq!(
            frames.len(),
            1,
            "no stale receipt leaks into the next offline window"
        );
        let node = wacore_binary::marshal::unmarshal_packed_ref(&frames[0]).unwrap();
        assert_eq!(node.tag.as_ref(), "receipt");
        assert_eq!(node.get_attr("id").unwrap().as_str(), "NEW_PEER");
        assert_eq!(node.get_attr("type").unwrap().as_str(), "peer_msg");
        assert!(node.children().is_none());
    }

    fn buffered_receipt_ids(client: &Client) -> Vec<String> {
        client
            .offline_receipt_buffer
            .lock()
            .unwrap()
            .iter()
            .flat_map(|buffer| buffer.iter())
            .map(|info| info.id.to_string())
            .collect()
    }

    /// A transport failure poisons the sender, so every stanza after
    /// the failed one fails locally and requeues with it.
    #[tokio::test]
    async fn a_failed_offline_flush_requeues_only_the_failed_stanzas() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.inbound_commit_batch.reset();
        let chat_a = "5511999990000@s.whatsapp.net";
        let chat_b = "5511888880000@s.whatsapp.net";
        let mut peer =
            (*offline_info("PEER_1", chat_a, "5511999990000:7@s.whatsapp.net", false)).clone();
        peer.category = MessageCategory::Peer;
        peer.source.is_from_me = true;
        for info in [
            offline_info("A1", chat_a, chat_a, false),
            offline_info("A2", chat_a, chat_a, false),
            offline_info("B1", chat_b, chat_b, false),
            Arc::new(peer),
        ] {
            client.ack_received_message(&info);
        }
        assert_eq!(buffered_receipt_ids(&client), ["A1", "A2", "B1", "PEER_1"]);
        assert!(transport.sent().is_empty());

        // The chat-A aggregate lands; the chat-B stanza fails on the
        // transport and the peer stanza behind it fails locally on the
        // poisoned sender. Only those two requeue, in arrival order.
        transport.fail_sends_after(1, 1);
        client.flush_offline_receipts();
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        assert_eq!(transport.failed_sends(), 1);
        let frames = crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
        assert_eq!(frames.len(), 1, "only the chat-A aggregate went out");
        let sent = wacore_binary::marshal::unmarshal_packed_ref(&frames[0]).unwrap();
        assert_eq!(sent.get_attr("id").unwrap().as_str(), "A1");
        let list_ids: Vec<String> = sent
            .get_optional_child("list")
            .unwrap()
            .children()
            .unwrap()
            .iter()
            .map(|item| item.get_attr("id").unwrap().as_str().into_owned())
            .collect();
        assert_eq!(list_ids, ["A2"]);
        assert_eq!(
            buffered_receipt_ids(&client),
            ["B1", "PEER_1"],
            "the succeeded stanza is gone; the failed ones requeue"
        );

        // A newer entry buffers behind the requeued ones, and failing the
        // retry on the poisoned sender requeues everything again intact.
        client.ack_received_message(&offline_info("A3", chat_a, chat_a, false));
        assert_eq!(buffered_receipt_ids(&client), ["B1", "PEER_1", "A3"]);
        client.flush_offline_receipts();
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        assert_eq!(
            transport.failed_sends(),
            1,
            "the poisoned sender rejects locally without touching transport"
        );
        assert_eq!(buffered_receipt_ids(&client), ["B1", "PEER_1", "A3"]);

        // The fixture's replacement socket stands in for a send path that
        // recovers without a connection reset clearing the buffer: the
        // requeued entries flush once, regrouped, with nothing duplicated.
        let transport = Arc::new(crate::transport::mock::CapturingMockTransport::new());
        crate::test_utils::install_iq_test_socket(&client, transport.clone());
        client.flush_offline_receipts();
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        let frames = crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
        assert_eq!(frames.len(), 3);
        let nodes: Vec<_> = frames
            .iter()
            .map(|frame| wacore_binary::marshal::unmarshal_packed_ref(frame).unwrap())
            .collect();
        assert_eq!(
            nodes
                .iter()
                .map(|node| node.get_attr("id").unwrap().as_str())
                .collect::<Vec<_>>(),
            ["B1", "PEER_1", "A3"],
            "the already-sent A1/A2 aggregate is not resent"
        );
        assert!(buffered_receipt_ids(&client).is_empty());
        assert_eq!(client.offline_receipt_buffer_capacity(), 0);
    }

    /// The peer branch requeues its single entry the same way, and a
    /// connection reset after the requeue drops it for redelivery instead
    /// of leaking it into the next connection's flush.
    #[tokio::test]
    async fn a_failed_offline_peer_flush_requeues_until_a_reset_drops_it() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.inbound_commit_batch.reset();
        let mut peer = (*offline_info(
            "PEER_1",
            "99000000000001@lid",
            "99000000000001:7@lid",
            false,
        ))
        .clone();
        peer.category = MessageCategory::Peer;
        peer.source.is_from_me = true;
        client.ack_received_message(&Arc::new(peer));
        assert_eq!(buffered_receipt_ids(&client), ["PEER_1"]);

        transport.fail_next_sends(1);
        client.flush_offline_receipts();
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        assert_eq!(transport.failed_sends(), 1);
        assert!(transport.sent().is_empty());
        assert_eq!(buffered_receipt_ids(&client), ["PEER_1"]);

        client.clear_offline_receipt_buffer();
        client.flush_offline_receipts();
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        assert!(transport.sent().is_empty());
        assert!(buffered_receipt_ids(&client).is_empty());
    }

    /// Chunk granularity across a failure and its retry: 257 ids in one
    /// group fail as two chunks, requeue whole, and flush again as the
    /// same 256 + 1 split with no id lost or duplicated.
    #[tokio::test]
    async fn a_failed_offline_flush_requeues_every_chunk() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.inbound_commit_batch.reset();
        let chat = "5511999990000@s.whatsapp.net";
        for i in 0..257 {
            client.ack_received_message(&offline_info(&format!("M{i:03}"), chat, chat, false));
        }
        assert_eq!(client.offline_receipt_buffer_len(), 257);

        transport.fail_next_sends(1);
        client.flush_offline_receipts();
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        assert!(transport.sent().is_empty());
        let buffered = buffered_receipt_ids(&client);
        assert_eq!(buffered.len(), 257);
        assert_eq!(buffered.first().map(String::as_str), Some("M000"));
        assert_eq!(buffered.last().map(String::as_str), Some("M256"));

        let transport = Arc::new(crate::transport::mock::CapturingMockTransport::new());
        crate::test_utils::install_iq_test_socket(&client, transport.clone());
        client.flush_offline_receipts();
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        let frames = crate::test_utils::decrypt_wire_frames(&transport.sent(), &[0; 32]);
        assert_eq!(frames.len(), 2, "the retry keeps the 256 + 1 chunk split");
        let first = wacore_binary::marshal::unmarshal_packed_ref(&frames[0]).unwrap();
        assert_eq!(first.get_attr("id").unwrap().as_str(), "M000");
        assert_eq!(
            first
                .get_optional_child("list")
                .unwrap()
                .children()
                .unwrap()
                .len(),
            255
        );
        let tail = wacore_binary::marshal::unmarshal_packed_ref(&frames[1]).unwrap();
        assert_eq!(tail.get_attr("id").unwrap().as_str(), "M256");
        assert!(buffered_receipt_ids(&client).is_empty());
    }

    /// Requeue prepends ahead of newer entries, keeping arrival order.
    #[test]
    fn offline_receipt_buffer_requeue_prepends() {
        let chat = "5511999990000@s.whatsapp.net";
        let mut buffer = OfflineReceiptBuffer::default();
        buffer.push(offline_info("FAILED", chat, chat, false));
        let taken = buffer.take();
        buffer.push(offline_info("NEWER", chat, chat, false));
        buffer.requeue(taken);
        let ids: Vec<String> = buffer.iter().map(|info| info.id.to_string()).collect();
        assert_eq!(ids, ["FAILED", "NEWER"]);
    }

    /// The epoch fence at the client boundary, where the epoch lives:
    /// a requeue stamped before a clear is refused even after a newer
    /// receipt buffers, so a dead connection's receipts never leak
    /// into the next window's aggregate.
    #[tokio::test]
    async fn stale_epoch_requeue_is_refused_after_clear() {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        client.inbound_commit_batch.reset();
        let chat = "5511999990000@s.whatsapp.net";
        let stale_epoch = client
            .offline_receipt_epoch
            .load(std::sync::atomic::Ordering::Acquire);
        client.clear_offline_receipt_buffer();
        client.ack_received_message(&offline_info("NEWER", chat, chat, false));
        assert_eq!(buffered_receipt_ids(&client), ["NEWER"]);

        client.requeue_failed_offline_receipts(
            stale_epoch,
            vec![offline_info("FAILED", chat, chat, false)],
        );
        assert_eq!(buffered_receipt_ids(&client), ["NEWER"]);

        // The current epoch still requeues, ahead of the newer entry.
        let epoch = client
            .offline_receipt_epoch
            .load(std::sync::atomic::Ordering::Acquire);
        client.requeue_failed_offline_receipts(
            epoch,
            vec![offline_info("FAILED", chat, chat, false)],
        );
        assert_eq!(buffered_receipt_ids(&client), ["FAILED", "NEWER"]);
    }

    #[test]
    fn aggregate_delivery_receipts_group_by_chat_author_and_type() {
        let group_chat = "120363000000000001@g.us";
        let mut peer = info_with(
            "5511999990000@s.whatsapp.net",
            "5511999990000@s.whatsapp.net",
            false,
        );
        peer.id = "M6".into();
        peer.source.is_from_me = true;
        peer.category = MessageCategory::Peer;
        let mut peer2 = peer.clone();
        peer2.id = "M7".into();

        let infos = vec![
            offline_info(
                "M1",
                "5511999990000@s.whatsapp.net",
                "5511999990000@s.whatsapp.net",
                false,
            ),
            offline_info(
                "M2",
                "5511999990000@s.whatsapp.net",
                "5511999990000@s.whatsapp.net",
                false,
            ),
            offline_info("M3", group_chat, "5511888880000@s.whatsapp.net", true),
            offline_info("M4", group_chat, "5511888880000@s.whatsapp.net", true),
            offline_info("M5", group_chat, "5511777770000@s.whatsapp.net", true),
            Arc::new(peer),
            Arc::new(peer2),
        ];

        let groups = group_delivery_receipts(&infos, true);

        // Ordinary DM/group receipts coalesce, but even peers with identical
        // receipt attrs must retain separate original ids (the old singleton
        // peer fixture masked this distinction).
        assert_eq!(groups.len(), 5);
        assert_eq!(groups[0].indices, vec![0, 1]);
        assert_eq!(groups[1].indices, vec![2, 3]);
        assert_eq!(groups[2].indices, vec![4]);
        assert_eq!(groups[3].rep.id, "M6");
        assert_eq!(groups[4].rep.id, "M7");
        assert!(groups[3].indices.is_empty());
        assert_eq!(groups[3].rep_index, 5);
        assert!(groups[4].indices.is_empty());
        assert_eq!(groups[4].rep_index, 6);
        assert_eq!(
            delivery_receipt_type(groups[3].rep, true),
            Some("peer_msg"),
            "peer messages must not coalesce into the plain delivered group"
        );
    }

    #[test]
    fn aggregate_delivery_receipt_node_shape_and_ingest_roundtrip() {
        let infos = vec![
            offline_info(
                "M1",
                "120363000000000001@g.us",
                "5511888880000@s.whatsapp.net",
                true,
            ),
            offline_info(
                "M2",
                "120363000000000001@g.us",
                "5511888880000@s.whatsapp.net",
                true,
            ),
            offline_info(
                "M3",
                "120363000000000001@g.us",
                "5511888880000@s.whatsapp.net",
                true,
            ),
        ];
        let groups = group_delivery_receipts(&infos, true);
        assert_eq!(groups.len(), 1);

        let nodes = build_aggregate_delivery_receipt_nodes(
            groups[0].rep,
            &infos,
            &groups[0].indices,
            true,
            "1760000000",
        );
        assert_eq!(nodes.len(), 1);
        let node = &nodes[0];

        // WA Web sendAggregateReceipts: id = first, rest in <list><item>,
        // DELIVERY drops the type attr, t carries the flush timestamp.
        assert_eq!(node.tag, "receipt");
        assert_eq!(
            node.attrs.get("id").map(|v| v.as_str()).as_deref(),
            Some("M1")
        );
        assert_eq!(
            node.attrs.get("t").map(|v| v.as_str()).as_deref(),
            Some("1760000000")
        );
        assert!(node.attrs.get("type").is_none());
        assert_eq!(
            node.attrs.get("to").map(|v| v.as_str()).as_deref(),
            Some("120363000000000001@g.us")
        );
        assert_eq!(
            node.attrs.get("participant").map(|v| v.as_str()).as_deref(),
            Some("5511888880000@s.whatsapp.net")
        );

        // The shape must round-trip through our own ingest parser (the same
        // form WA Web sends us): list items first, stanza id appended last.
        let owned = node_to_arc(node.clone());
        let parsed =
            wacore::stanza::receipt::collect_simple_message_ids(owned.get(), "M1".into(), false);
        assert_eq!(
            parsed,
            vec!["M2".to_string(), "M3".to_string(), "M1".to_string()]
        );
    }

    #[test]
    fn aggregate_delivery_receipt_chunks_at_256_ids() {
        let chat = "5511999990000@s.whatsapp.net";
        let infos: Vec<Arc<MessageInfo>> = (0..257)
            .map(|i| offline_info(&format!("M{i:03}"), chat, chat, false))
            .collect();
        let groups = group_delivery_receipts(&infos, true);
        assert_eq!(groups.len(), 1);

        let nodes = build_aggregate_delivery_receipt_nodes(
            groups[0].rep,
            &infos,
            &groups[0].indices,
            true,
            "1760000000",
        );
        assert_eq!(nodes.len(), 2, "257 ids must split into 256 + 1 stanzas");

        let first_list_len = nodes[0]
            .children()
            .and_then(|c| c.iter().find(|n| n.tag == "list"))
            .and_then(|l| l.children())
            .map(|items| items.len());
        assert_eq!(first_list_len, Some(255), "id attr + 255 list items = 256");
        assert_eq!(
            nodes[1].attrs.get("id").map(|v| v.as_str()).as_deref(),
            Some("M256")
        );
        assert!(
            nodes[1].children().is_none(),
            "a single-id chunk must not carry an empty <list>"
        );
    }

    #[test]
    fn aggregate_delivery_receipts_handle_no_messages() {
        assert!(group_delivery_receipts(&[], true).is_empty());
    }

    /// Pre-sizing the index vectors must not disturb what the grouping produces:
    /// groups still come out in first-appearance order and each keeps its ids
    /// in arrival order, at a batch size where the old code reallocated its
    /// way up instead of allocating once.
    #[test]
    fn aggregate_delivery_receipts_keep_order_over_a_large_batch() {
        let chats = [
            "5511999990000@s.whatsapp.net",
            "5511888880000@s.whatsapp.net",
            "5511777770000@s.whatsapp.net",
        ];
        let infos: Vec<Arc<MessageInfo>> = (0..900)
            .map(|i| {
                let chat = chats[i % 3];
                offline_info(&format!("M{i:04}"), chat, chat, false)
            })
            .collect();

        let groups = group_delivery_receipts(&infos, true);

        assert_eq!(groups.len(), 3);
        for (offset, group) in groups.iter().enumerate() {
            let expected: Vec<String> = (0..300)
                .map(|n| format!("M{:04}", n * 3 + offset))
                .collect();
            let ids: Vec<&str> = group
                .indices
                .iter()
                .map(|&i| infos[i].id.as_str())
                .collect();
            assert_eq!(ids, expected);
            assert_eq!(group.rep.id, expected[0]);
        }
    }

    /// The shape this grouping is sized for: a backlog of many messages over
    /// few chats must cost a handful of allocations, not one realloc per id.
    #[test]
    fn grouping_a_backlog_allocates_a_constant_number_of_blocks() {
        let infos: Vec<Arc<MessageInfo>> = (0..1024)
            .map(|i| {
                let chat = format!("55119999{:05}@s.whatsapp.net", i % 8);
                offline_info(&format!("M{i:05}"), &chat, &chat, false)
            })
            .collect();

        // Slot list, group vec, one index vec per group, index map growth: 15.
        let allocs = crate::test_alloc::min_allocs(16, || group_delivery_receipts(&infos, true));
        assert!(
            allocs <= 16,
            "grouping 1024 messages over 8 chats took {allocs} allocations"
        );
    }

    #[test]
    fn grouping_peers_does_not_allocate_per_message_index_vectors() {
        let infos: Vec<Arc<MessageInfo>> = (0..64)
            .map(|i| {
                let mut info = info_with("99000000000001@lid", "99000000000001:7@lid", false);
                info.id = format!("PEER_{i:03}").into();
                info.is_offline = true;
                info.category = MessageCategory::Peer;
                Arc::new(info)
            })
            .collect();
        // Slots, growing heads and final groups, not an id allocation per
        // peer: the original id already lives in each representative.
        let allocs = crate::test_alloc::min_allocs(12, || group_delivery_receipts(&infos, true));
        assert!(allocs <= 12, "grouping 64 peers took {allocs} allocations");
        let groups = group_delivery_receipts(&infos, true);
        assert_eq!(groups.len(), infos.len());
        for (group, info) in groups.iter().zip(&infos) {
            assert_eq!(group.rep.id, info.id);
            assert!(group.indices.is_empty());
        }
    }

    /// The opposite shape: every message lands in its own group, so no index
    /// vector holds more than the single entry it was sized for.
    #[test]
    fn aggregate_delivery_receipts_handle_all_distinct_groups() {
        let infos: Vec<Arc<MessageInfo>> = (0..64)
            .map(|i| {
                let chat = format!("55119999{i:05}@s.whatsapp.net");
                offline_info(&format!("M{i:03}"), &chat, &chat, false)
            })
            .collect();

        let groups = group_delivery_receipts(&infos, true);

        assert_eq!(groups.len(), 64);
        for (i, group) in groups.iter().enumerate() {
            assert_eq!(group.indices, vec![i]);
        }
    }

    /// `agent_docs/observability.md` makes reporting every retained collection
    /// the rule, and this is the drain's largest transient after the commit
    /// batch itself. Empty must read as zero, not as absent.
    #[tokio::test]
    async fn memory_report_accounts_for_the_offline_receipt_buffer() {
        // Built like `offline_receipt_buffer_protocol`'s client, not through the
        // test helper: a fresh client is in drain mode, which is what makes an
        // offline message buffer instead of acking 1:1.
        let pm = Arc::new(
            PersistenceManager::new(crate::test_utils::create_test_backend().await)
                .await
                .expect("persistence manager should initialize"),
        );
        let (client, _rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm)
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        assert_eq!(
            client.memory_report().await.offline_receipt_buffer.entries,
            0
        );

        let peer = "19045550180@s.whatsapp.net";
        for id in ["OFFR1", "OFFR2", "OFFR3"] {
            client.ack_received_message(&offline_info(id, peer, peer, false));
        }

        let reported = client.memory_report().await.offline_receipt_buffer;
        assert_eq!(reported.entries, 3);
        assert!(
            reported.bytes >= 3 * size_of::<MessageInfo>() as u64,
            "each buffered MessageInfo must be charged, got {} B",
            reported.bytes,
        );

        client.clear_offline_receipt_buffer();
        assert_eq!(
            client.memory_report().await.offline_receipt_buffer.entries,
            0
        );
    }

    #[tokio::test]
    async fn offline_receipt_buffer_protocol() {
        let backend = crate::test_utils::create_test_backend().await;
        let pm = Arc::new(
            PersistenceManager::new(backend)
                .await
                .expect("persistence manager should initialize"),
        );
        let (client, _rx) = Client::builder()
            .with_runtime_arc(Arc::new(crate::runtime_impl::TokioRuntime))
            .with_persistence_manager(pm)
            .with_transport_factory_arc(Arc::new(
                crate::transport::mock::MockTransportFactory::new(),
            ))
            .with_http_client_arc(Arc::new(MockHttpClient))
            .build()
            .await
            .expect("test client should build")
            .into_parts();

        // Offline messages buffer instead of sending 1:1.
        let info = offline_info(
            "OFF1",
            "5511999990000@s.whatsapp.net",
            "5511999990000@s.whatsapp.net",
            false,
        );
        client.ack_received_message(&info);
        let info2 = offline_info(
            "OFF2",
            "5511999990000@s.whatsapp.net",
            "5511999990000@s.whatsapp.net",
            false,
        );
        client.ack_received_message(&info2);
        assert_eq!(client.offline_receipt_buffer_len(), 2);

        // A live (non-offline) message never touches the buffer.
        let mut live = info_with(
            "5511999990000@s.whatsapp.net",
            "5511999990000@s.whatsapp.net",
            false,
        );
        live.id = "LIVE1".into();
        client.ack_received_message(&Arc::new(live));
        assert_eq!(client.offline_receipt_buffer_len(), 2);

        // The completion flag alone is NOT enough to go 1:1: during a
        // deferred drain-to-live transition the flag is set while the batcher
        // stays active, and receipts must keep buffering (their SKDM state
        // may still be cache-only until the deferred flush).
        client
            .offline_sync_completed
            .store(true, std::sync::atomic::Ordering::Release);
        let deferred = offline_info(
            "OFF2B",
            "5511999990000@s.whatsapp.net",
            "5511999990000@s.whatsapp.net",
            false,
        );
        assert!(client.try_buffer_offline_receipt(&deferred));
        assert_eq!(client.offline_receipt_buffer_len(), 3);

        // Once the batcher goes live too, late offline receipts fall back to
        // 1:1 instead of stranding in the buffer (the exact race this guards).
        client.enter_live_mode_for_tests();
        let late = offline_info(
            "OFF3",
            "5511999990000@s.whatsapp.net",
            "5511999990000@s.whatsapp.net",
            false,
        );
        assert!(!client.try_buffer_offline_receipt(&late));
        assert_eq!(client.offline_receipt_buffer_len(), 3);

        // Flush drains everything and releases the backing capacity, so no
        // memory is held between offline windows.
        client.flush_offline_receipts();
        {
            assert_eq!(client.offline_receipt_buffer_len(), 0);
            assert_eq!(
                client.offline_receipt_buffer_capacity(),
                0,
                "drained buffer must not retain capacity"
            );
        }

        // Teardown straggler: a receipt buffered after disconnect()'s drain
        // (flag still false on the next connection) must be dropped by the
        // connection-state reset instead of leaking into the next
        // connection's aggregate flush; the server redelivers its message.
        client
            .offline_sync_completed
            .store(false, std::sync::atomic::Ordering::Release);
        assert!(
            !client.try_buffer_offline_receipt(&late),
            "a completed drain must not buffer while its completion event is still pending"
        );
        client.inbound_commit_batch.reset();
        let straggler = offline_info(
            "OFF4",
            "5511999990000@s.whatsapp.net",
            "5511999990000@s.whatsapp.net",
            false,
        );
        assert!(client.try_buffer_offline_receipt(&straggler));
        client.clear_offline_receipt_buffer();
        assert!(
            client.offline_receipt_buffer_len() == 0,
            "connection reset must drop stale buffered receipts"
        );
    }
}
