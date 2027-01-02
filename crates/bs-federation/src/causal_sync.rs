//! Leaderless HLC causal log sync for shared `ProjectId`s, Group Chat anti-entropy gossip,
//! and explicit cross-node context snippet handoffs (`T8.5`, `FR-U7`, `FR-S10`).

#[cfg(feature = "server")]
use crate::error::Result;
#[cfg(feature = "server")]
use crate::identity::{DeviceIdentity, PeerRole};
#[cfg(feature = "server")]
use crate::pairing::PairedPeersStore;
#[cfg(feature = "server")]
use crate::transport::{PeerConnection, PeerRpcMessage};
#[cfg(feature = "server")]
use bs_core::{
    is_broadcast_mention, parse_mentions, project_from_channel_id, slug_from_bot_id,
    GroupChatParticipant, NodeClock,
};
use bs_proto::{BotId, HlcTimestamp, NodeId, ProjectId};
#[cfg(feature = "server")]
use bs_storage::{
    GroupMessageHoldRecord, GroupMessageRecord, PeerSyncCursorRecord, StorageDb, StoredTrustStatus,
    HOLD_REASON_CLOCK_SKEW, HOLD_REASON_INVALID_PROJECT, HOLD_REASON_UNVERIFIED_ORIGIN,
};
#[cfg(feature = "server")]
use chrono::Utc;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
#[cfg(feature = "server")]
use std::collections::{HashMap, HashSet};
#[cfg(feature = "server")]
use std::sync::{Arc, Mutex, RwLock};
#[cfg(feature = "server")]
use tokio::io::{AsyncRead, AsyncWrite};
#[cfg(feature = "server")]
use tracing::{debug, info, warn};

/// Wire-serializable group chat message replicated across federated nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireGroupMessage {
    pub msg_id: String,
    pub channel_id: String,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    pub hlc: HlcTimestamp,
    pub origin_node_id: NodeId,
    pub sender_kind: String,
    pub sender_id: String,
    pub body: String,
    #[serde(default)]
    pub mentions: Vec<String>,
    #[serde(default)]
    pub reply_to_msg_id: Option<String>,
    pub created_at_ms: i64,
    /// Hex Ed25519 signature of [`group_message_signing_bytes`] by the origin node's identity key
    /// (review-3 F5). Relays pass it on unchanged, so any node that pinned the origin's key can
    /// verify the message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_sig: Option<String>,
}

/// Domain tag of [`group_message_signing_bytes`].
pub const GROUP_MESSAGE_SIG_DOMAIN: &str = "bot-swarm/group-message/v1";

/// The bytes an origin node signs for a group message: every field except `origin_sig`, as
/// JSON in a fixed field order, under [`GROUP_MESSAGE_SIG_DOMAIN`].
pub fn group_message_signing_bytes(msg: &WireGroupMessage) -> Vec<u8> {
    #[derive(Serialize)]
    struct Signed<'a> {
        domain: &'static str,
        msg_id: &'a str,
        channel_id: &'a str,
        project_id: Option<&'a str>,
        hlc: String,
        origin_node_id: &'a str,
        sender_kind: &'a str,
        sender_id: &'a str,
        body: &'a str,
        mentions: &'a [String],
        reply_to_msg_id: Option<&'a str>,
        created_at_ms: i64,
    }
    let signed = Signed {
        domain: GROUP_MESSAGE_SIG_DOMAIN,
        msg_id: &msg.msg_id,
        channel_id: &msg.channel_id,
        project_id: msg.project_id.as_ref().map(|p| p.as_str()),
        hlc: msg.hlc.to_string(),
        origin_node_id: msg.origin_node_id.as_str(),
        sender_kind: &msg.sender_kind,
        sender_id: &msg.sender_id,
        body: &msg.body,
        mentions: &msg.mentions,
        reply_to_msg_id: msg.reply_to_msg_id.as_deref(),
        created_at_ms: msg.created_at_ms,
    };
    // Serializing plain strings, integers and options cannot fail.
    serde_json::to_vec(&signed).unwrap_or_default()
}

/// Signs `msg` as its origin node.
pub fn sign_group_message(signing_key: &SigningKey, msg: &WireGroupMessage) -> String {
    hex::encode(
        signing_key
            .sign(&group_message_signing_bytes(msg))
            .to_bytes(),
    )
}

/// Returns `true` if `msg.origin_sig` is a valid signature of `msg` by `origin_key`.
pub fn verify_group_message(origin_key: &VerifyingKey, msg: &WireGroupMessage) -> bool {
    let Some(sig_hex) = msg.origin_sig.as_deref() else {
        return false;
    };
    let Ok(bytes) = hex::decode(sig_hex) else {
        return false;
    };
    let Ok(sig) = Signature::from_slice(&bytes) else {
        return false;
    };
    origin_key
        .verify_strict(&group_message_signing_bytes(msg), &sig)
        .is_ok()
}

/// One origin's entry in a per-origin sync frontier: the highest HLC the requester holds from
/// `origin_node_id` in the channel (review-3 F2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OriginFrontier {
    pub origin_node_id: NodeId,
    pub hlc: HlcTimestamp,
}

#[cfg(feature = "server")]
impl From<&GroupMessageRecord> for WireGroupMessage {
    fn from(rec: &GroupMessageRecord) -> Self {
        Self {
            msg_id: rec.msg_id.clone(),
            channel_id: rec.channel_id.clone(),
            project_id: rec.project_id.clone(),
            hlc: rec.hlc.clone(),
            origin_node_id: rec.origin_node_id.clone(),
            sender_kind: rec.sender_kind.clone(),
            sender_id: rec.sender_id.clone(),
            body: rec.body.clone(),
            mentions: rec.mentions.clone(),
            reply_to_msg_id: rec.reply_to_msg_id.clone(),
            created_at_ms: rec.created_at_ms,
            origin_sig: None,
        }
    }
}

#[cfg(feature = "server")]
impl From<WireGroupMessage> for GroupMessageRecord {
    fn from(msg: WireGroupMessage) -> Self {
        Self {
            msg_id: msg.msg_id,
            channel_id: msg.channel_id,
            project_id: msg.project_id,
            hlc: msg.hlc,
            origin_node_id: msg.origin_node_id,
            sender_kind: msg.sender_kind,
            sender_id: msg.sender_id,
            body: msg.body,
            mentions: msg.mentions,
            reply_to_msg_id: msg.reply_to_msg_id,
            created_at_ms: msg.created_at_ms,
            source: bs_storage::GROUP_MESSAGE_SOURCE_LOCAL.to_owned(),
            source_meta: None,
            attachments: Vec::new(),
        }
    }
}

/// Explicit cross-node Bot context snippet handoff (`federation.share_context_snippet`, `FR-U7`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSnippetHandoff {
    pub snippet_id: String,
    pub project_id: ProjectId,
    pub from_node_id: NodeId,
    pub from_bot_id: BotId,
    #[serde(default)]
    pub to_bot_id: Option<BotId>,
    pub title: String,
    pub summary: String,
    #[serde(default)]
    pub diff_or_excerpt: Option<String>,
    pub hlc: HlcTimestamp,
    pub created_at_ms: i64,
}

/// Notification emitted when a newly synced remote group chat message `@mentions` local Bot(s).
#[cfg(feature = "server")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotMentionWakeup {
    pub channel_id: String,
    pub project_id: Option<ProjectId>,
    pub msg_id: String,
    pub hlc: HlcTimestamp,
    pub origin_node_id: NodeId,
    pub sender_id: String,
    pub body: String,
    pub woken_bots: Vec<BotId>,
}

/// Summary returned after ingesting a batch of remote group chat messages.
#[cfg(feature = "server")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncIngestResult {
    pub channel_id: String,
    pub received_count: usize,
    /// Messages newly stored (including released held ones).
    pub inserted_count: usize,
    /// Messages held in `group_message_holds` instead of stored (review-3 F6).
    pub held_count: usize,
    /// Held messages that entered the log during this ingest.
    pub released_count: usize,
    /// Messages dropped: a forged or unverifiable origin signature, or a Project this node does
    /// not trust (review-3 F5).
    pub rejected_count: usize,
    pub new_cursor_hlc: Option<HlcTimestamp>,
    pub woken_bots: Vec<BotId>,
}

#[cfg(feature = "server")]
#[derive(Debug, Default)]
struct IngestTally {
    inserted: usize,
    held: usize,
    released: usize,
    rejected: usize,
    woken_bots: Vec<BotId>,
    woken_seen: HashSet<BotId>,
}

/// Verifying keys of origins looked up during one ingest (`None`: cannot verify).
#[cfg(feature = "server")]
#[derive(Default)]
struct OriginKeys(HashMap<NodeId, Option<VerifyingKey>>);

#[cfg(feature = "server")]
enum OriginCheck {
    Authentic,
    Unverifiable(String),
    Forged(String),
}

/// Returns why `msg`'s Project does not fit its channel, if it does not.
#[cfg(feature = "server")]
fn project_mismatch(msg: &WireGroupMessage) -> Option<String> {
    match (project_from_channel_id(&msg.channel_id), &msg.project_id) {
        (Some(channel_project), Some(project)) if &channel_project != project => Some(format!(
            "message Project {project} is not the channel's Project {channel_project}"
        )),
        (None, Some(project)) => Some(format!(
            "message names Project {project} on a non-Project channel"
        )),
        _ => None,
    }
}

#[cfg(feature = "server")]
type MentionCallback = Arc<dyn Fn(BotMentionWakeup) + Send + Sync>;
#[cfg(feature = "server")]
type SnippetCallback = Arc<dyn Fn(ContextSnippetHandoff) + Send + Sync>;
/// Live list of the local Bots in a scope (for example `GroupChatRouter::participants`).
#[cfg(feature = "server")]
pub type ParticipantSource =
    Arc<dyn Fn(Option<&ProjectId>) -> Vec<GroupChatParticipant> + Send + Sync>;

/// Leaderless HLC causal log anti-entropy engine (`FR-U7`, `FR-S10`).
///
/// Replicates `group_messages` using `peer_sync_cursors` and `HlcClock::observe`,
/// performs idempotent deduplicated inserts (`INSERT OR IGNORE`), invokes local `@mention`
/// wakeup hooks for newly arrived messages, and handles explicit `share_context_snippet` handoffs.
#[cfg(feature = "server")]
pub struct CausalSyncEngine {
    local_node_id: NodeId,
    db: StorageDb,
    clock: Arc<NodeClock>,
    signing_key: Option<SigningKey>,
    local_participants: RwLock<Vec<GroupChatParticipant>>,
    participant_source: RwLock<Option<ParticipantSource>>,
    mention_callback: RwLock<Option<MentionCallback>>,
    snippet_callback: RwLock<Option<SnippetCallback>>,
    received_snippets: Mutex<Vec<ContextSnippetHandoff>>,
}

#[cfg(feature = "server")]
impl std::fmt::Debug for CausalSyncEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CausalSyncEngine")
            .field("local_node_id", &self.local_node_id)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "server")]
impl CausalSyncEngine {
    /// Creates a new [`CausalSyncEngine`] for `local_node_id` backed by `db`, with its own
    /// [`NodeClock`]. A node that also posts group chat uses [`Self::with_clock`] instead.
    pub fn new(local_node_id: NodeId, db: StorageDb) -> Self {
        let clock = Arc::new(NodeClock::new(local_node_id.clone(), db.clone()));
        Self::with_clock(local_node_id, db, clock)
    }

    /// Creates a new [`CausalSyncEngine`] that shares the node's persisted `clock` (the group
    /// chat router's [`bs_core::GroupChatRouter::node_clock`]), so every ingested message
    /// moves the clock that stamps local posts (review-3 F4).
    pub fn with_clock(local_node_id: NodeId, db: StorageDb, clock: Arc<NodeClock>) -> Self {
        Self {
            local_node_id,
            db,
            clock,
            signing_key: None,
            local_participants: RwLock::new(Vec::new()),
            participant_source: RwLock::new(None),
            mention_callback: RwLock::new(None),
            snippet_callback: RwLock::new(None),
            received_snippets: Mutex::new(Vec::new()),
        }
    }

    /// Signs the messages this node originates with `identity`'s key when it serves them, so
    /// peers can relay them to nodes that verify against the pinned key (review-3 F5).
    pub fn with_signing_identity(mut self, identity: &DeviceIdentity) -> Self {
        self.signing_key = Some(identity.signing_key().clone());
        self
    }

    /// Returns the local [`NodeId`].
    pub fn local_node_id(&self) -> &NodeId {
        &self.local_node_id
    }

    /// Registers a local Bot participant so incoming remote `@mentions` can wake it.
    pub fn register_local_bot(&self, participant: GroupChatParticipant) {
        let mut guard = self
            .local_participants
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = guard
            .iter_mut()
            .find(|p| p.bot_id == participant.bot_id && p.project_id == participant.project_id)
        {
            *existing = participant;
        } else {
            guard.push(participant);
        }
    }

    /// Installs a live source of local Bots, consulted next to [`Self::register_local_bot`]
    /// entries when a synced message `@mentions` someone (the daemon passes its
    /// `GroupChatRouter`, so Bots registered later are found too).
    pub fn set_participant_source(&self, source: ParticipantSource) {
        let mut guard = self
            .participant_source
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(source);
    }

    /// Installs a callback invoked whenever newly synced remote messages `@mention` local Bots.
    pub fn set_mention_callback(&self, cb: MentionCallback) {
        let mut guard = self
            .mention_callback
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(cb);
    }

    /// Installs a callback invoked whenever a remote [`ContextSnippetHandoff`] arrives.
    pub fn set_snippet_callback(&self, cb: SnippetCallback) {
        let mut guard = self
            .snippet_callback
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(cb);
    }

    /// Returns the node clock this engine observes remote HLCs on.
    pub fn clock(&self) -> &Arc<NodeClock> {
        &self.clock
    }

    /// Advances the local HLC clock for a local event at `now_ms`.
    pub async fn tick_hlc(&self, now_ms: u64) -> Result<HlcTimestamp> {
        Ok(self.clock.tick(now_ms).await?)
    }

    /// Observes a remote [`HlcTimestamp`] against `now_ms`, rejecting excessive drift.
    pub async fn observe_hlc(&self, now_ms: u64, remote: &HlcTimestamp) -> Result<HlcTimestamp> {
        Ok(self.clock.observe(now_ms, remote).await??)
    }

    /// Returns the current persisted replication cursor for `(peer_node_id, channel_id)`.
    pub async fn get_cursor(
        &self,
        peer_node_id: &NodeId,
        channel_id: &str,
    ) -> Result<Option<HlcTimestamp>> {
        let rec = self
            .db
            .group_chat()
            .get_peer_sync_cursor(peer_node_id, channel_id)
            .await?;
        Ok(rec.map(|r| r.last_hlc))
    }

    /// Lists local `group_messages` in `channel_id` strictly after `since_hlc`, ordered by `HlcTimestamp`.
    pub async fn list_messages_since(
        &self,
        channel_id: &str,
        since_hlc: Option<&HlcTimestamp>,
        limit: Option<usize>,
    ) -> Result<Vec<WireGroupMessage>> {
        let records = self
            .db
            .group_chat()
            .list_group_messages_since_hlc(channel_id, since_hlc, limit)
            .await?;
        Ok(records.iter().map(WireGroupMessage::from).collect())
    }

    /// Returns this node's per-origin frontier for `channel_id`: the highest HLC held from every
    /// origin node.
    ///
    /// Held messages from origins this node cannot verify (not paired) count too, so they are not
    /// pulled again every round. Unverified holds of a paired origin do not: a peer could
    /// otherwise claim that origin with a high HLC and hide its real messages (review-3 F5).
    pub async fn channel_frontier(&self, channel_id: &str) -> Result<Vec<OriginFrontier>> {
        let mut frontier: Vec<(NodeId, HlcTimestamp)> =
            self.db.group_chat().channel_frontier(channel_id).await?;
        let unverified = self
            .db
            .group_chat()
            .unverified_hold_frontier(channel_id)
            .await?;
        let mut keys = OriginKeys::default();
        for (origin, hlc) in unverified {
            if self.origin_key(&origin, &mut keys).await?.is_some() {
                continue;
            }
            match frontier.iter_mut().find(|(o, _)| *o == origin) {
                Some((_, existing)) if *existing >= hlc => {}
                Some((_, existing)) => *existing = hlc,
                None => frontier.push((origin, hlc)),
            }
        }
        frontier.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(frontier
            .into_iter()
            .map(|(origin_node_id, hlc)| OriginFrontier {
                origin_node_id,
                hlc,
            })
            .collect())
    }

    /// Returns the Ed25519 key that signs `origin`'s messages: this node's own key, or the key
    /// pinned for a paired peer node. `None` when the origin cannot be verified here.
    async fn origin_key(
        &self,
        origin: &NodeId,
        keys: &mut OriginKeys,
    ) -> Result<Option<VerifyingKey>> {
        if let Some(known) = keys.0.get(origin) {
            return Ok(*known);
        }
        let key = if origin == &self.local_node_id {
            self.signing_key.as_ref().map(SigningKey::verifying_key)
        } else {
            PairedPeersStore::new(self.db.clone())
                .get_peer(origin)
                .await?
                .filter(|peer| peer.role == PeerRole::PeerNode)
                .and_then(|peer| {
                    crate::identity::parse_ed25519_pubkey_hex(&peer.ed25519_pubkey_hex).ok()
                })
        };
        keys.0.insert(origin.clone(), key);
        Ok(key)
    }

    /// Adds origin signatures to served messages: a fresh one for this node's own messages, the
    /// stored one for relayed messages.
    async fn attach_origin_sigs(&self, messages: &mut [WireGroupMessage]) -> Result<()> {
        let relayed: Vec<String> = messages
            .iter()
            .filter(|m| m.origin_node_id != self.local_node_id)
            .map(|m| m.msg_id.clone())
            .collect();
        let stored = self
            .db
            .group_chat()
            .list_group_message_sigs(&relayed)
            .await?;
        for msg in messages.iter_mut() {
            if msg.origin_node_id == self.local_node_id {
                if let Some(key) = &self.signing_key {
                    msg.origin_sig = Some(sign_group_message(key, msg));
                }
            } else {
                msg.origin_sig = stored.get(&msg.msg_id).cloned();
            }
        }
        Ok(())
    }

    /// Builds a `SyncGroupMessagesReq` with this node's per-origin frontier (review-3 F2).
    ///
    /// The legacy `since_hlc` watermark (`peer_sync_cursors`) is sent too, for peers that do not
    /// know `frontier` yet.
    pub async fn build_sync_request(
        &self,
        peer_node_id: &NodeId,
        channel_id: &str,
        project_id: Option<ProjectId>,
        limit: Option<usize>,
    ) -> Result<PeerRpcMessage> {
        let since_hlc = self.get_cursor(peer_node_id, channel_id).await?;
        let frontier = self.channel_frontier(channel_id).await?;
        Ok(PeerRpcMessage::SyncGroupMessagesReq {
            channel_id: channel_id.to_owned(),
            project_id,
            since_hlc,
            limit,
            frontier: Some(frontier),
        })
    }

    /// Handles an incoming `SyncGroupMessagesReq` and produces a `SyncGroupMessagesResp`.
    ///
    /// With a `frontier`, the response holds the messages above the requester's entry for each
    /// origin (all messages of origins it does not list), lowest HLC first. Without one, it holds
    /// the messages after the scalar `since_hlc` (mobile clients and older peers).
    pub async fn handle_sync_request(
        &self,
        channel_id: &str,
        since_hlc: Option<&HlcTimestamp>,
        frontier: Option<&[OriginFrontier]>,
        limit: Option<usize>,
    ) -> Result<PeerRpcMessage> {
        let messages = match frontier {
            Some(frontier) => {
                let frontier: Vec<(NodeId, HlcTimestamp)> = frontier
                    .iter()
                    .map(|f| (f.origin_node_id.clone(), f.hlc.clone()))
                    .collect();
                self.db
                    .group_chat()
                    .list_group_messages_after_frontier(channel_id, &frontier, limit)
                    .await?
                    .iter()
                    .map(WireGroupMessage::from)
                    .collect()
            }
            None => {
                self.list_messages_since(channel_id, since_hlc, limit)
                    .await?
            }
        };
        let mut messages = messages;
        self.attach_origin_sigs(&mut messages).await?;
        Ok(PeerRpcMessage::SyncGroupMessagesResp {
            channel_id: channel_id.to_owned(),
            messages,
        })
    }

    /// Ingests remote messages from `peer_node_id`, observing each HLC timestamp, inserting
    /// idempotently into SQLite, advancing `peer_sync_cursors`, and firing local `@mention` wakeups.
    ///
    /// A message whose HLC is too far ahead of `now_ms` does not stop the page (review-3 F6): it
    /// is held in `group_message_holds` with a recorded warning, counts in the sync frontier, and
    /// enters the log once the local clock allows it (held messages are retried first on every
    /// ingest of the channel, see [`Self::release_held_messages`]).
    pub async fn ingest_remote_messages(
        &self,
        peer_node_id: &NodeId,
        channel_id: &str,
        messages: &[WireGroupMessage],
        now_ms: u64,
    ) -> Result<SyncIngestResult> {
        let mut tally = IngestTally::default();
        if let Some(project_id) = project_from_channel_id(channel_id) {
            let trusted = self
                .db
                .projects()
                .get_project(&project_id)
                .await?
                .is_some_and(|p| p.trust_status == StoredTrustStatus::Trusted);
            if !trusted {
                warn!(channel = %channel_id, from_peer = %peer_node_id, "ignoring synced messages for a Project this node does not trust");
                return Ok(SyncIngestResult {
                    channel_id: channel_id.to_owned(),
                    received_count: messages.len(),
                    inserted_count: 0,
                    held_count: 0,
                    released_count: 0,
                    rejected_count: messages.len(),
                    new_cursor_hlc: self.get_cursor(peer_node_id, channel_id).await?,
                    woken_bots: Vec::new(),
                });
            }
        }
        self.release_held_into(channel_id, now_ms, &mut tally)
            .await?;

        let mut sorted = messages.to_vec();
        sorted.sort_by(|a, b| a.hlc.cmp(&b.hlc));

        let existing_cursor = self.get_cursor(peer_node_id, channel_id).await?;
        let mut max_hlc = existing_cursor.clone();
        let mut keys = OriginKeys::default();
        // Origins whose message in this page was rejected: their later messages wait, so each
        // origin's stored messages stay a prefix of its log (F2).
        let mut rejected_origins: HashSet<NodeId> = HashSet::new();

        for wire_msg in sorted {
            if wire_msg.channel_id != channel_id {
                continue;
            }
            // The cursor moves past held messages too, so one bad message never wedges it.
            if max_hlc.as_ref().is_none_or(|cur| &wire_msg.hlc > cur) {
                max_hlc = Some(wire_msg.hlc.clone());
            }
            if rejected_origins.contains(&wire_msg.origin_node_id) {
                tally.rejected += 1;
                continue;
            }
            match self
                .check_origin(peer_node_id, &wire_msg, &mut keys)
                .await?
            {
                OriginCheck::Authentic => {}
                OriginCheck::Unverifiable(detail) => {
                    debug!(msg_id = %wire_msg.msg_id, origin = %wire_msg.origin_node_id, from_peer = %peer_node_id, "holding synced group message from an unpaired origin");
                    self.hold(
                        peer_node_id,
                        &wire_msg,
                        HOLD_REASON_UNVERIFIED_ORIGIN,
                        false,
                        detail,
                        now_ms,
                    )
                    .await?;
                    tally.held += 1;
                    continue;
                }
                OriginCheck::Forged(detail) => {
                    warn!(msg_id = %wire_msg.msg_id, origin = %wire_msg.origin_node_id, from_peer = %peer_node_id, reason = %detail, "rejecting synced group message: origin not authenticated");
                    rejected_origins.insert(wire_msg.origin_node_id.clone());
                    tally.rejected += 1;
                    continue;
                }
            }
            if let Some(detail) = project_mismatch(&wire_msg) {
                warn!(msg_id = %wire_msg.msg_id, channel = %channel_id, reason = %detail, "holding synced group message with a wrong Project");
                self.hold(
                    peer_node_id,
                    &wire_msg,
                    HOLD_REASON_INVALID_PROJECT,
                    true,
                    detail,
                    now_ms,
                )
                .await?;
                tally.held += 1;
                continue;
            }
            self.accept_or_hold(peer_node_id, wire_msg, now_ms, &mut tally)
                .await?;
        }

        if let Some(ref last_hlc) = max_hlc {
            if existing_cursor.as_ref() != Some(last_hlc) {
                self.db
                    .group_chat()
                    .upsert_peer_sync_cursor(&PeerSyncCursorRecord {
                        peer_node_id: peer_node_id.clone(),
                        channel_id: channel_id.to_owned(),
                        last_hlc: last_hlc.clone(),
                    })
                    .await?;
            }
        }

        Ok(SyncIngestResult {
            channel_id: channel_id.to_owned(),
            received_count: messages.len(),
            inserted_count: tally.inserted,
            held_count: tally.held,
            released_count: tally.released,
            rejected_count: tally.rejected,
            new_cursor_hlc: max_hlc,
            woken_bots: tally.woken_bots,
        })
    }

    /// Moves held messages of `channel_id` whose HLC the local clock now accepts into the log.
    /// Returns how many entered it.
    pub async fn release_held_messages(&self, channel_id: &str, now_ms: u64) -> Result<usize> {
        let mut tally = IngestTally::default();
        self.release_held_into(channel_id, now_ms, &mut tally)
            .await?;
        Ok(tally.released)
    }

    async fn release_held_into(
        &self,
        channel_id: &str,
        now_ms: u64,
        tally: &mut IngestTally,
    ) -> Result<()> {
        let holds = self
            .db
            .group_chat()
            .list_group_message_holds(Some(channel_id))
            .await?;
        // An origin's later messages wait for its earlier held ones (prefix order, F2).
        let mut blocked: HashSet<NodeId> = HashSet::new();
        let mut keys = OriginKeys::default();
        for hold in holds {
            if blocked.contains(&hold.origin_node_id) {
                continue;
            }
            if hold.reason == HOLD_REASON_UNVERIFIED_ORIGIN {
                self.recheck_unverified_hold(&hold, now_ms, &mut keys, tally)
                    .await?;
                // Whatever happened, later messages of this origin wait for the next pass.
                blocked.insert(hold.origin_node_id.clone());
                continue;
            }
            if hold.reason != HOLD_REASON_CLOCK_SKEW {
                continue;
            }
            let wire_msg: WireGroupMessage = match serde_json::from_str(&hold.message_json) {
                Ok(msg) => msg,
                Err(err) => {
                    warn!(msg_id = %hold.msg_id, error = %err, "dropping unreadable held group message");
                    self.db
                        .group_chat()
                        .delete_group_message_hold(&hold.msg_id)
                        .await?;
                    continue;
                }
            };
            {
                let mut clock = self.clock.lock().await?;
                if clock.observe(now_ms, &wire_msg.hlc).is_err() {
                    blocked.insert(hold.origin_node_id.clone());
                    continue;
                }
                clock.persist().await?;
            }
            info!(msg_id = %hold.msg_id, channel = %channel_id, "releasing held group message");
            self.store_and_wake(wire_msg, tally).await?;
            self.db
                .group_chat()
                .delete_group_message_hold(&hold.msg_id)
                .await?;
            tally.released += 1;
        }
        Ok(())
    }

    /// Re-checks a message held because its origin was not paired. Once the origin is paired, a
    /// valid signature sends it through the normal path and a bad one drops it.
    async fn recheck_unverified_hold(
        &self,
        hold: &GroupMessageHoldRecord,
        now_ms: u64,
        keys: &mut OriginKeys,
        tally: &mut IngestTally,
    ) -> Result<()> {
        let Some(key) = self.origin_key(&hold.origin_node_id, keys).await? else {
            return Ok(());
        };
        let delete = |db: StorageDb, msg_id: String| async move {
            db.group_chat().delete_group_message_hold(&msg_id).await
        };
        let wire_msg: WireGroupMessage = match serde_json::from_str(&hold.message_json) {
            Ok(msg) => msg,
            Err(_) => {
                delete(self.db.clone(), hold.msg_id.clone()).await?;
                return Ok(());
            }
        };
        delete(self.db.clone(), hold.msg_id.clone()).await?;
        if !verify_group_message(&key, &wire_msg) {
            warn!(msg_id = %hold.msg_id, origin = %hold.origin_node_id, "dropping held group message: origin signature does not verify");
            return Ok(());
        }
        let before = tally.inserted;
        if let Some(detail) = project_mismatch(&wire_msg) {
            self.hold(
                &hold.from_peer_id,
                &wire_msg,
                HOLD_REASON_INVALID_PROJECT,
                true,
                detail,
                now_ms,
            )
            .await?;
            return Ok(());
        }
        self.accept_or_hold(&hold.from_peer_id, wire_msg, now_ms, tally)
            .await?;
        tally.released += tally.inserted - before;
        Ok(())
    }

    /// Decides whether `msg`, pulled from the authenticated `peer`, really comes from its
    /// claimed origin (review-3 F5):
    /// - the peer itself is the origin: accepted (mTLS authenticated the peer); a signature, if
    ///   present, must still verify;
    /// - another origin (this node or a paired peer node): the origin's signature must verify
    ///   against its pinned key, otherwise the message is forged;
    /// - an origin this node has not paired: it cannot be verified yet, so it is held.
    async fn check_origin(
        &self,
        peer: &NodeId,
        msg: &WireGroupMessage,
        keys: &mut OriginKeys,
    ) -> Result<OriginCheck> {
        let key = self.origin_key(&msg.origin_node_id, keys).await?;
        if &msg.origin_node_id == peer && msg.origin_node_id != self.local_node_id {
            return Ok(match (&msg.origin_sig, key) {
                (Some(_), Some(key)) if !verify_group_message(&key, msg) => {
                    OriginCheck::Forged("signature of the sending peer does not verify".to_owned())
                }
                _ => OriginCheck::Authentic,
            });
        }
        Ok(match key {
            Some(key) if verify_group_message(&key, msg) => OriginCheck::Authentic,
            Some(_) if msg.origin_sig.is_none() => {
                OriginCheck::Forged(format!("relayed by {peer} without an origin signature"))
            }
            Some(_) => OriginCheck::Forged(format!(
                "origin signature relayed by {peer} does not verify"
            )),
            None if msg.origin_node_id == self.local_node_id => OriginCheck::Forged(
                "claims this node as origin and this node cannot verify it".to_owned(),
            ),
            None => OriginCheck::Unverifiable(format!(
                "origin {} is not a paired peer node",
                msg.origin_node_id
            )),
        })
    }

    /// Observes the message's HLC and stores it, or holds it when its HLC is too far ahead.
    async fn accept_or_hold(
        &self,
        peer_node_id: &NodeId,
        wire_msg: WireGroupMessage,
        now_ms: u64,
        tally: &mut IngestTally,
    ) -> Result<()> {
        let observed = {
            let mut clock = self.clock.lock().await?;
            let res = clock.observe(now_ms, &wire_msg.hlc);
            clock.persist().await?;
            res
        };
        match observed {
            Ok(_) => self.store_and_wake(wire_msg, tally).await,
            Err(drift) => {
                warn!(
                    msg_id = %wire_msg.msg_id,
                    channel = %wire_msg.channel_id,
                    origin = %wire_msg.origin_node_id,
                    from_peer = %peer_node_id,
                    error = %drift,
                    "holding synced group message: its HLC is too far ahead of the local clock"
                );
                self.hold(
                    peer_node_id,
                    &wire_msg,
                    HOLD_REASON_CLOCK_SKEW,
                    true,
                    drift.to_string(),
                    now_ms,
                )
                .await?;
                tally.held += 1;
                Ok(())
            }
        }
    }

    async fn hold(
        &self,
        peer_node_id: &NodeId,
        wire_msg: &WireGroupMessage,
        reason: &str,
        authentic: bool,
        detail: String,
        now_ms: u64,
    ) -> Result<()> {
        self.db
            .group_chat()
            .insert_group_message_hold(&GroupMessageHoldRecord {
                msg_id: wire_msg.msg_id.clone(),
                channel_id: wire_msg.channel_id.clone(),
                origin_node_id: wire_msg.origin_node_id.clone(),
                hlc: wire_msg.hlc.clone(),
                reason: reason.to_owned(),
                authentic,
                from_peer_id: peer_node_id.clone(),
                detail,
                message_json: serde_json::to_string(wire_msg)?,
                held_at_ms: now_ms as i64,
            })
            .await?;
        Ok(())
    }

    /// Stores a message whose HLC was observed and fires `@mention` wakeups if it is new.
    async fn store_and_wake(
        &self,
        wire_msg: WireGroupMessage,
        tally: &mut IngestTally,
    ) -> Result<()> {
        let record = GroupMessageRecord::from(wire_msg.clone());
        let inserted = self
            .db
            .group_chat()
            .insert_group_message_idempotent(&record)
            .await?;
        if !inserted {
            return Ok(());
        }
        if let Some(sig) = &wire_msg.origin_sig {
            self.db
                .group_chat()
                .put_group_message_sig(&wire_msg.msg_id, sig)
                .await?;
        }
        tally.inserted += 1;
        let woken = self.resolve_local_mentions(&wire_msg);
        if woken.is_empty() {
            return Ok(());
        }
        for bot_id in &woken {
            if tally.woken_seen.insert(bot_id.clone()) {
                tally.woken_bots.push(bot_id.clone());
            }
        }
        let cb_opt = self
            .mention_callback
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(cb) = cb_opt {
            cb(BotMentionWakeup {
                channel_id: wire_msg.channel_id,
                project_id: wire_msg.project_id,
                msg_id: wire_msg.msg_id,
                hlc: wire_msg.hlc,
                origin_node_id: wire_msg.origin_node_id,
                sender_id: wire_msg.sender_id,
                body: wire_msg.body,
                woken_bots: woken,
            });
        }
        Ok(())
    }

    /// Pulls missing messages for `channel_id` from an authenticated [`PeerConnection`] and ingests them.
    pub async fn pull_channel_from_peer<S>(
        &self,
        conn: &mut PeerConnection<S>,
        channel_id: &str,
        project_id: Option<ProjectId>,
        limit: Option<usize>,
    ) -> Result<SyncIngestResult>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let peer_id = conn.peer().peer_id.clone();
        let req = self
            .build_sync_request(&peer_id, channel_id, project_id, limit)
            .await?;
        conn.send(&req).await?;

        let Some(resp) = conn.recv().await? else {
            return Err(crate::error::FederationError::Protocol(
                "peer closed connection before SyncGroupMessagesResp".to_owned(),
            ));
        };

        match resp {
            PeerRpcMessage::SyncGroupMessagesResp {
                channel_id: resp_channel,
                messages,
            } => {
                if resp_channel != channel_id {
                    return Err(crate::error::FederationError::Protocol(format!(
                        "mismatched channel_id in sync response: expected `{channel_id}`, got `{resp_channel}`"
                    )));
                }
                let now_ms = Utc::now().timestamp_millis().max(0) as u64;
                self.ingest_remote_messages(&peer_id, channel_id, &messages, now_ms)
                    .await
            }
            other => Err(crate::error::FederationError::Protocol(format!(
                "expected SyncGroupMessagesResp, got {other:?}"
            ))),
        }
    }

    /// Responds to a single `SyncGroupMessagesReq` arriving on an authenticated [`PeerConnection`].
    pub async fn serve_single_sync_request<S>(&self, conn: &mut PeerConnection<S>) -> Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let Some(req) = conn.recv().await? else {
            return Err(crate::error::FederationError::Protocol(
                "peer closed connection before SyncGroupMessagesReq".to_owned(),
            ));
        };
        match req {
            PeerRpcMessage::SyncGroupMessagesReq {
                channel_id,
                since_hlc,
                limit,
                frontier,
                ..
            } => {
                let resp = self
                    .handle_sync_request(
                        &channel_id,
                        since_hlc.as_ref(),
                        frontier.as_deref(),
                        limit,
                    )
                    .await?;
                conn.send(&resp).await?;
                Ok(())
            }
            other => Err(crate::error::FederationError::Protocol(format!(
                "expected SyncGroupMessagesReq, got {other:?}"
            ))),
        }
    }

    /// Handles an incoming `federation.share_context_snippet` handoff (`FR-U7`).
    pub async fn handle_share_context_snippet(
        &self,
        handoff: ContextSnippetHandoff,
        now_ms: u64,
    ) -> Result<PeerRpcMessage> {
        self.observe_hlc(now_ms, &handoff.hlc).await?;
        let snippet_id = handoff.snippet_id.clone();

        {
            let mut guard = self
                .received_snippets
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !guard.iter().any(|s| s.snippet_id == snippet_id) {
                guard.push(handoff.clone());
            }
        }

        let cb_opt = self
            .snippet_callback
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(cb) = cb_opt {
            cb(handoff);
        }

        Ok(PeerRpcMessage::ShareContextSnippetAck {
            snippet_id,
            accepted: true,
        })
    }

    /// Lists received cross-node [`ContextSnippetHandoff`] entries (optionally filtered by `project_id`).
    pub fn list_received_context_snippets(
        &self,
        project_id: Option<&ProjectId>,
    ) -> Vec<ContextSnippetHandoff> {
        let guard = self
            .received_snippets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .iter()
            .filter(|s| project_id.is_none_or(|pid| &s.project_id == pid))
            .cloned()
            .collect()
    }

    fn resolve_local_mentions(&self, msg: &WireGroupMessage) -> Vec<BotId> {
        let mut mentions = msg.mentions.clone();
        for parsed in parse_mentions(&msg.body) {
            if !mentions.iter().any(|m| m.eq_ignore_ascii_case(&parsed)) {
                mentions.push(parsed);
            }
        }
        if mentions.is_empty() {
            return Vec::new();
        }

        // A Bot on another node is a different Bot even when its id matches a local one.
        let exclude_sender = (msg.sender_kind == "bot" && msg.origin_node_id == self.local_node_id)
            .then_some(msg.sender_id.as_str());

        let mut scoped: Vec<GroupChatParticipant> = self
            .local_participants
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|p| p.project_id.as_ref() == msg.project_id.as_ref())
            .cloned()
            .collect();
        let source = self
            .participant_source
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(source) = source {
            for p in source(msg.project_id.as_ref()) {
                if !scoped.iter().any(|known| known.bot_id == p.bot_id) {
                    scoped.push(p);
                }
            }
        }

        let mut woken = Vec::new();
        let mut seen = HashSet::new();

        for mention in &mentions {
            if is_broadcast_mention(mention) {
                for p in &scoped {
                    if exclude_sender.is_some_and(|s| s == p.bot_id.as_str()) {
                        continue;
                    }
                    if seen.insert(p.bot_id.clone()) {
                        woken.push(p.bot_id.clone());
                    }
                }
                continue;
            }

            for p in &scoped {
                if exclude_sender.is_some_and(|s| s == p.bot_id.as_str()) {
                    continue;
                }
                let slug_match = p.slug.eq_ignore_ascii_case(mention);
                let id_match = p.bot_id.as_str().eq_ignore_ascii_case(mention);
                let bare_match = slug_from_bot_id(&p.bot_id).eq_ignore_ascii_case(mention);
                if (slug_match || id_match || bare_match) && seen.insert(p.bot_id.clone()) {
                    woken.push(p.bot_id.clone());
                }
            }
        }

        woken
    }
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;
    use crate::identity::{DeviceIdentity, PeerRole};
    use crate::pairing::{PairedPeerRecord, PairedPeersStore};
    use crate::transport::{accept_mtls, connect_mtls, PairedPeersRegistry};
    use anyhow::Result;
    use bs_core::{
        project_channel_id, AllowAllV1PolicyGate, GroupChatPost, GroupChatRouter, SenderKind,
        WorldHub,
    };
    use tempfile::TempDir;

    const CHANNEL: &str = "global:general";

    struct TestNode {
        _dir: TempDir,
        id: NodeId,
        identity: DeviceIdentity,
        db: StorageDb,
        sync: CausalSyncEngine,
    }

    async fn test_node(id: &str) -> Result<TestNode> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let id = NodeId::new(id);
        let identity = DeviceIdentity::generate(id.clone(), PeerRole::PeerNode)?;
        let sync = CausalSyncEngine::new(id.clone(), db.clone()).with_signing_identity(&identity);
        Ok(TestNode {
            _dir: dir,
            id,
            identity,
            db,
            sync,
        })
    }

    /// Pins `other` in `node`'s `paired_peers` as a peer node.
    async fn pair(node: &TestNode, other: &TestNode) -> Result<()> {
        PairedPeersStore::new(node.db.clone())
            .upsert_peer(&PairedPeerRecord {
                peer_id: other.id.clone(),
                role: PeerRole::PeerNode,
                ed25519_pubkey_hex: other.identity.ed25519_pubkey_hex(),
                cert_sha256_hex: other.identity.cert_sha256_hex().to_owned(),
                last_endpoint: None,
                paired_at_ms: 1,
            })
            .await?;
        Ok(())
    }

    async fn trust_project(db: &StorageDb, project_id: &ProjectId) -> Result<()> {
        db.projects()
            .upsert_project(&bs_storage::ProjectRecord {
                project_id: project_id.clone(),
                name: "Acme".to_owned(),
                anchor_path: "/tmp/acme".to_owned(),
                repo_path: None,
                manifest: bs_proto::ProjectManifest {
                    icon: None,
                    project_id: project_id.clone(),
                    name: "Acme".to_owned(),
                    bots: Vec::new(),
                    context: Vec::new(),
                },
                trust_status: StoredTrustStatus::Trusted,
                updated_at_ms: 1,
            })
            .await?;
        Ok(())
    }

    fn wire(id: &str, origin: &NodeId, wall_ms: u64) -> WireGroupMessage {
        WireGroupMessage {
            msg_id: id.to_owned(),
            channel_id: CHANNEL.to_owned(),
            project_id: None,
            hlc: HlcTimestamp {
                wall_ms,
                logical: 0,
                node_id: origin.clone(),
            },
            origin_node_id: origin.clone(),
            sender_kind: "user".to_owned(),
            sender_id: "user".to_owned(),
            body: format!("body of {id}"),
            mentions: Vec::new(),
            reply_to_msg_id: None,
            created_at_ms: wall_ms as i64,
            origin_sig: None,
        }
    }

    async fn store_local(node: &TestNode, msg: &WireGroupMessage) -> Result<()> {
        node.db
            .group_chat()
            .insert_group_message_idempotent(&GroupMessageRecord::from(msg.clone()))
            .await?;
        Ok(())
    }

    /// One pull of `CHANNEL` by `requester` from `server`, without a transport.
    async fn pull(
        requester: &TestNode,
        server: &TestNode,
        now_ms: u64,
    ) -> Result<SyncIngestResult> {
        let req = requester
            .sync
            .build_sync_request(&server.id, CHANNEL, None, Some(100))
            .await?;
        let PeerRpcMessage::SyncGroupMessagesReq {
            since_hlc,
            frontier,
            limit,
            ..
        } = req
        else {
            anyhow::bail!("unexpected request {req:?}");
        };
        let resp = server
            .sync
            .handle_sync_request(CHANNEL, since_hlc.as_ref(), frontier.as_deref(), limit)
            .await?;
        let PeerRpcMessage::SyncGroupMessagesResp { messages, .. } = resp else {
            anyhow::bail!("unexpected response {resp:?}");
        };
        Ok(requester
            .sync
            .ingest_remote_messages(&server.id, CHANNEL, &messages, now_ms)
            .await?)
    }

    async fn msg_ids(node: &TestNode) -> Result<Vec<String>> {
        Ok(node
            .db
            .group_chat()
            .list_group_messages_since_hlc(CHANNEL, None, None)
            .await?
            .into_iter()
            .map(|m| m.msg_id)
            .collect())
    }

    /// A message that reaches a relay after the requester already pulled later messages from it
    /// is still delivered (review-3 F2).
    #[tokio::test]
    async fn late_message_with_lower_hlc_still_reaches_the_requester() -> Result<()> {
        let a = test_node("node_a").await?;
        let b = test_node("node_b").await?;
        let c = test_node("node_c").await?;
        // A knows C's key but has no link to it: C's messages reach A only through B.
        for (x, y) in [(&a, &b), (&b, &a), (&b, &c), (&c, &b), (&a, &c)] {
            pair(x, y).await?;
        }
        let now_ms = 10_000;

        // C wrote m_c first (lower HLC); B wrote m_b later.
        let m_c = wire("m_c", &c.id, 1_000);
        let m_b = wire("m_b", &b.id, 2_000);
        store_local(&c, &m_c).await?;
        store_local(&b, &m_b).await?;

        // A pulls from B and gets m_b only: B has not seen m_c yet.
        assert_eq!(pull(&a, &b, now_ms).await?.inserted_count, 1);
        // B now pulls m_c from C. Its HLC is below everything A already pulled from B.
        assert_eq!(pull(&b, &c, now_ms).await?.inserted_count, 1);
        // A scalar watermark would skip m_c forever; the per-origin frontier asks for it.
        assert_eq!(pull(&a, &b, now_ms).await?.inserted_count, 1);
        assert_eq!(msg_ids(&a).await?, vec!["m_c", "m_b"]);
        // Nothing is left to send.
        assert_eq!(pull(&a, &b, now_ms).await?.received_count, 0);
        Ok(())
    }

    /// A message stamped far ahead of the local clock is held with a warning instead of failing
    /// the page; the rest of the page and the cursor move on, and the message enters the log
    /// once the clock allows it (review-3 F6).
    #[tokio::test]
    async fn clock_skewed_message_is_held_and_does_not_wedge_the_channel() -> Result<()> {
        let a = test_node("node_a").await?;
        let b = test_node("node_b").await?;
        let now_ms = 1_000_000;

        let early = wire("m_early", &b.id, now_ms - 10);
        let skewed = wire("m_skewed", &b.id, now_ms + 10 * 60_000);
        store_local(&b, &early).await?;
        store_local(&b, &skewed).await?;

        let res = pull(&a, &b, now_ms).await?;
        assert_eq!((res.inserted_count, res.held_count), (1, 1));
        assert_eq!(res.new_cursor_hlc, Some(skewed.hlc.clone()));
        let holds = a.db.group_chat().list_group_message_holds(None).await?;
        assert_eq!(holds.len(), 1);
        assert_eq!(holds[0].msg_id, "m_skewed");
        assert_eq!(holds[0].reason, HOLD_REASON_CLOCK_SKEW);
        assert!(
            holds[0].detail.contains("exceeds local wall clock"),
            "{}",
            holds[0].detail
        );

        // Later messages still arrive, and the held one is not sent again.
        let later = wire("m_later", &b.id, now_ms + 10 * 60_000 + 5);
        store_local(&b, &later).await?;
        let res = pull(&a, &b, now_ms + 1_000).await?;
        assert_eq!(res.received_count, 1, "only m_later is new");
        assert_eq!(res.held_count, 1, "m_later waits behind the held message");
        assert_eq!(msg_ids(&a).await?, vec!["m_early"]);

        // Once the local clock catches up, both enter the log in order.
        let released = a
            .sync
            .release_held_messages(CHANNEL, now_ms + 10 * 60_000)
            .await?;
        assert_eq!(released, 2);
        assert_eq!(msg_ids(&a).await?, vec!["m_early", "m_skewed", "m_later"]);
        assert!(a
            .db
            .group_chat()
            .list_group_message_holds(None)
            .await?
            .is_empty());
        let next = a.sync.tick_hlc(now_ms).await?;
        assert!(next > later.hlc, "the clock observed the released messages");
        Ok(())
    }

    /// A peer cannot write in another node's name: a relayed message needs the origin's
    /// signature, and a message from an unpaired origin waits until that origin is paired
    /// (review-3 F5).
    #[tokio::test]
    async fn relayed_messages_need_the_origin_signature() -> Result<()> {
        let a = test_node("node_a").await?;
        let b = test_node("node_b").await?;
        let c = test_node("node_c").await?;
        pair(&a, &b).await?;
        pair(&b, &a).await?;
        let now_ms = 10_000;

        // B sends messages in C's name and in A's name (no signature), one of its own with a
        // signature that is not B's, and a later one of its own.
        let forged_c = wire("forged_c", &c.id, 1_000);
        let forged_a = wire("forged_a", &a.id, 1_100);
        let mut bad_sig = wire("bad_sig_b", &b.id, 1_200);
        bad_sig.origin_sig = Some(sign_group_message(c.identity.signing_key(), &bad_sig));
        let own_b = wire("own_b", &b.id, 1_300);
        // B keeps the forged ones in its log too, as a malicious relay would.
        store_local(&b, &forged_c).await?;
        store_local(&b, &forged_a).await?;

        let res = a
            .sync
            .ingest_remote_messages(
                &b.id,
                CHANNEL,
                &[forged_c, forged_a, bad_sig, own_b],
                now_ms,
            )
            .await?;
        // C is not paired with A: held as unverifiable. A's own name: rejected. B's message with
        // a signature that is not B's: rejected, and B's later message waits behind it.
        assert_eq!(res.inserted_count, 0, "{res:?}");
        assert_eq!(res.held_count, 1, "{res:?}");
        assert_eq!(res.rejected_count, 3, "{res:?}");
        assert!(msg_ids(&a).await?.is_empty());
        let holds = a.db.group_chat().list_group_message_holds(None).await?;
        assert_eq!(holds.len(), 1);
        assert_eq!(holds[0].reason, HOLD_REASON_UNVERIFIED_ORIGIN);
        assert!(!holds[0].authentic);

        // Once A pairs C, the held message is checked against C's key and dropped.
        pair(&a, &c).await?;
        assert_eq!(a.sync.release_held_messages(CHANNEL, now_ms).await?, 0);
        assert!(a
            .db
            .group_chat()
            .list_group_message_holds(None)
            .await?
            .is_empty());

        // C's real message, relayed by an honest node D with C's signature, is accepted.
        let d = test_node("node_d").await?;
        for (x, y) in [(&a, &d), (&d, &a), (&d, &c), (&c, &d)] {
            pair(x, y).await?;
        }
        store_local(&c, &wire("real_c", &c.id, 2_000)).await?;
        assert_eq!(pull(&d, &c, now_ms).await?.inserted_count, 1);
        let res = pull(&a, &d, now_ms).await?;
        assert_eq!(res.inserted_count, 1, "{res:?}");
        assert_eq!(msg_ids(&a).await?, vec!["real_c"]);

        // A pull from the forging relay B still stores nothing.
        let res = pull(&a, &b, now_ms).await?;
        assert_eq!(res.inserted_count, 0, "{res:?}");
        assert_eq!(msg_ids(&a).await?, vec!["real_c"]);
        Ok(())
    }

    /// Messages must belong to the channel's Project, and a node only syncs Project channels of
    /// Projects it trusts (review-3 F5).
    #[tokio::test]
    async fn project_membership_is_checked_on_ingest() -> Result<()> {
        let a = test_node("node_a").await?;
        let b = test_node("node_b").await?;
        let project = ProjectId::new("proj_acme");
        let channel = bs_core::project_channel_id(&project, "general");
        let mut good = wire("good", &b.id, 1_000);
        good.channel_id = channel.clone();
        good.project_id = Some(project.clone());
        let mut wrong = wire("wrong", &b.id, 1_100);
        wrong.channel_id = channel.clone();
        wrong.project_id = Some(ProjectId::new("proj_other"));

        // A does not have the Project: nothing is stored.
        let res = a
            .sync
            .ingest_remote_messages(&b.id, &channel, &[good.clone(), wrong.clone()], 10_000)
            .await?;
        assert_eq!((res.inserted_count, res.rejected_count), (0, 2));

        trust_project(&a.db, &project).await?;
        let res = a
            .sync
            .ingest_remote_messages(&b.id, &channel, &[good, wrong], 10_000)
            .await?;
        assert_eq!((res.inserted_count, res.held_count), (1, 1));
        let holds = a.db.group_chat().list_group_message_holds(None).await?;
        assert_eq!(holds[0].reason, HOLD_REASON_INVALID_PROJECT);
        Ok(())
    }

    #[tokio::test]
    async fn network_partition_sync_converges_to_identical_hlc_transcript_and_wakes_bot_b(
    ) -> Result<()> {
        let dir_a = TempDir::new()?;
        let dir_b = TempDir::new()?;
        let db_a = StorageDb::open_and_migrate(dir_a.path().join("state_a.db")).await?;
        let db_b = StorageDb::open_and_migrate(dir_b.path().join("state_b.db")).await?;
        trust_project(&db_a, &ProjectId::new("proj_acme")).await?;
        trust_project(&db_b, &ProjectId::new("proj_acme")).await?;

        let node_a_id = NodeId::new("node_alpha");
        let node_b_id = NodeId::new("node_beta");
        let proj_id = ProjectId::new("proj_acme");
        let channel_id = project_channel_id(&proj_id, "general");

        let hub_a = Arc::new(WorldHub::with_local_node_id(node_a_id.clone()));
        let hub_b = Arc::new(WorldHub::with_local_node_id(node_b_id.clone()));
        let gate_a = Arc::new(AllowAllV1PolicyGate::new(db_a.clone()));
        let gate_b = Arc::new(AllowAllV1PolicyGate::new(db_b.clone()));

        let router_a = GroupChatRouter::new(node_a_id.clone(), db_a.clone(), hub_a, gate_a);
        let router_b = GroupChatRouter::new(node_b_id.clone(), db_b.clone(), hub_b, gate_b);

        let bot_a = BotId::new("bot_a");
        let bot_b = BotId::new("bot_b");
        router_a.register_participant(GroupChatParticipant::new(
            bot_a.clone(),
            Some(proj_id.clone()),
            true,
        ));
        router_b.register_participant(GroupChatParticipant::new(
            bot_b.clone(),
            Some(proj_id.clone()),
            false,
        ));

        // While partitioned (disconnected), post 5 messages on Node A (one mentioning @bot_b)
        // and 5 concurrent messages on Node B.
        for idx in 1..=5 {
            let body = if idx == 3 {
                format!("NodeA msg {idx}: hey @bot_b please review auth patch")
            } else {
                format!("NodeA msg {idx}")
            };
            router_a
                .post_message(GroupChatPost {
                    channel_id: channel_id.clone(),
                    project_id: Some(proj_id.clone()),
                    sender_kind: SenderKind::User,
                    sender_id: "user_a".to_owned(),
                    body,
                    reply_to_msg_id: None,
                })
                .await?;
        }
        for idx in 1..=5 {
            router_b
                .post_message(GroupChatPost {
                    channel_id: channel_id.clone(),
                    project_id: Some(proj_id.clone()),
                    sender_kind: SenderKind::User,
                    sender_id: "user_b".to_owned(),
                    body: format!("NodeB msg {idx}"),
                    reply_to_msg_id: None,
                })
                .await?;
        }

        // Pair Node A & Node B identities for mTLS transport.
        let id_a = DeviceIdentity::generate(node_a_id.clone(), PeerRole::PeerNode)?;
        let id_b = DeviceIdentity::generate(node_b_id.clone(), PeerRole::PeerNode)?;
        let store_a = PairedPeersStore::new(db_a.clone());
        let store_b = PairedPeersStore::new(db_b.clone());
        let now_ms = Utc::now().timestamp_millis();
        store_a
            .upsert_peer(&PairedPeerRecord {
                peer_id: node_b_id.clone(),
                role: PeerRole::PeerNode,
                ed25519_pubkey_hex: id_b.ed25519_pubkey_hex(),
                cert_sha256_hex: id_b.cert_sha256_hex().to_owned(),
                last_endpoint: None,
                paired_at_ms: now_ms,
            })
            .await?;
        store_b
            .upsert_peer(&PairedPeerRecord {
                peer_id: node_a_id.clone(),
                role: PeerRole::PeerNode,
                ed25519_pubkey_hex: id_a.ed25519_pubkey_hex(),
                cert_sha256_hex: id_a.cert_sha256_hex().to_owned(),
                last_endpoint: None,
                paired_at_ms: now_ms,
            })
            .await?;

        let reg_a = Arc::new(PairedPeersRegistry::load_from_store(store_a).await?);
        let reg_b = Arc::new(PairedPeersRegistry::load_from_store(store_b).await?);

        let sync_a = CausalSyncEngine::new(node_a_id.clone(), db_a.clone());
        let sync_b = CausalSyncEngine::new(node_b_id.clone(), db_b.clone());
        sync_a.register_local_bot(GroupChatParticipant::new(
            bot_a.clone(),
            Some(proj_id.clone()),
            true,
        ));
        sync_b.register_local_bot(GroupChatParticipant::new(
            bot_b.clone(),
            Some(proj_id.clone()),
            false,
        ));

        let wakeups_b = Arc::new(Mutex::new(Vec::<BotMentionWakeup>::new()));
        let wakeups_b_ref = Arc::clone(&wakeups_b);
        sync_b.set_mention_callback(Arc::new(move |evt| {
            wakeups_b_ref
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(evt);
        }));

        // Run bidirectional anti-entropy gossip over real mTLS on tokio::io::duplex.
        let (stream_a1, stream_b1) = tokio::io::duplex(65536);
        let (mut conn_a1, mut conn_b1) = {
            let (ra, rb) = tokio::join!(
                connect_mtls(stream_a1, &id_a, Arc::clone(&reg_a), Some(&node_b_id)),
                accept_mtls(stream_b1, &id_b, Arc::clone(&reg_b))
            );
            (ra?, rb?)
        };

        // Node A pulls from Node B.
        let (pull_a_res, serve_b_res) = tokio::join!(
            sync_a.pull_channel_from_peer(&mut conn_a1, &channel_id, Some(proj_id.clone()), None),
            sync_b.serve_single_sync_request(&mut conn_b1)
        );
        serve_b_res?;
        let pull_a = pull_a_res?;
        assert_eq!(pull_a.inserted_count, 5);

        // Node B pulls from Node A.
        let (pull_b_res, serve_a_res) = tokio::join!(
            sync_b.pull_channel_from_peer(&mut conn_b1, &channel_id, Some(proj_id.clone()), None),
            sync_a.serve_single_sync_request(&mut conn_a1)
        );
        serve_a_res?;
        let pull_b = pull_b_res?;
        assert_eq!(pull_b.inserted_count, 5);
        assert_eq!(pull_b.woken_bots, vec![bot_b.clone()]);

        // Verify @bot_b wakeup callback fired on Node B!
        {
            let woken_list = wakeups_b.lock().unwrap_or_else(|p| p.into_inner());
            assert_eq!(woken_list.len(), 1);
            assert_eq!(woken_list[0].woken_bots, vec![bot_b.clone()]);
            assert!(woken_list[0].body.contains("@bot_b"));
        }

        // Re-running pull produces 0 duplicate inserts (idempotent!).
        let (pull_b_again, serve_a_again) = tokio::join!(
            sync_b.pull_channel_from_peer(&mut conn_b1, &channel_id, Some(proj_id.clone()), None),
            sync_a.serve_single_sync_request(&mut conn_a1)
        );
        serve_a_again?;
        assert_eq!(pull_b_again?.inserted_count, 0);

        // Both SQLite DBs converge to the exact same 10-message HLC-ordered transcript!
        let transcript_a = db_a
            .group_chat()
            .list_group_messages_since_hlc(&channel_id, None, None)
            .await?;
        let transcript_b = db_b
            .group_chat()
            .list_group_messages_since_hlc(&channel_id, None, None)
            .await?;

        assert_eq!(transcript_a.len(), 10);
        assert_eq!(transcript_a, transcript_b);
        for pair in transcript_a.windows(2) {
            assert!(pair[0].hlc < pair[1].hlc);
        }

        // Verify share_context_snippet handoff over RPC.
        let snippet = ContextSnippetHandoff {
            snippet_id: "snip_01".to_owned(),
            project_id: proj_id,
            from_node_id: node_a_id,
            from_bot_id: bot_a,
            to_bot_id: Some(bot_b),
            title: "Auth middleware findings".to_owned(),
            summary: "Token refresh race occurs under concurrent 401s.".to_owned(),
            diff_or_excerpt: Some("@@ -10,3 +10,5 @@ ...".to_owned()),
            hlc: sync_a.tick_hlc(now_ms.max(0) as u64).await?,
            created_at_ms: now_ms,
        };
        let ack = sync_b
            .handle_share_context_snippet(snippet.clone(), now_ms.max(0) as u64)
            .await?;
        assert!(matches!(
            ack,
            PeerRpcMessage::ShareContextSnippetAck { accepted: true, .. }
        ));
        assert_eq!(sync_b.list_received_context_snippets(None), vec![snippet]);
        Ok(())
    }

    fn signed(id: &str, origin: &TestNode, wall_ms: u64) -> WireGroupMessage {
        let mut msg = wire(id, &origin.id, wall_ms);
        msg.origin_sig = Some(sign_group_message(origin.identity.signing_key(), &msg));
        msg
    }

    async fn holds(node: &TestNode) -> Result<Vec<String>> {
        Ok(node
            .db
            .group_chat()
            .list_group_message_holds(None)
            .await?
            .into_iter()
            .map(|h| h.msg_id)
            .collect())
    }

    /// Review-3 OPS-TESTS-B: a page that arrives twice stores and wakes once, and messages of
    /// another channel in the page are ignored.
    #[tokio::test]
    async fn the_same_page_twice_stores_and_wakes_once() -> Result<()> {
        let a = test_node("node_a").await?;
        let b = test_node("node_b").await?;
        a.sync.register_local_bot(GroupChatParticipant::new(
            BotId::new("bot_scout"),
            None,
            false,
        ));
        let woken = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = Arc::clone(&woken);
        a.sync
            .set_mention_callback(Arc::new(move |evt: BotMentionWakeup| {
                if let Ok(mut log) = seen.lock() {
                    log.push(evt.msg_id);
                }
            }));
        let mut ping = wire("ping", &b.id, 1_000);
        ping.mentions = vec!["bot_scout".to_owned()];
        let mut broadcast = wire("broadcast", &b.id, 1_050);
        broadcast.body = "@everyone check in".to_owned();
        let plain = wire("plain", &b.id, 1_100);
        let mut elsewhere = wire("elsewhere", &b.id, 1_200);
        elsewhere.channel_id = "global:random".to_owned();
        let page = vec![plain.clone(), elsewhere, ping, broadcast];

        let first = a
            .sync
            .ingest_remote_messages(&b.id, CHANNEL, &page, 10_000)
            .await?;
        assert_eq!((first.received_count, first.inserted_count), (4, 3));
        assert_eq!(first.woken_bots, vec![BotId::new("bot_scout")]);
        assert_eq!(first.new_cursor_hlc, Some(plain.hlc.clone()));

        let second = a
            .sync
            .ingest_remote_messages(&b.id, CHANNEL, &page, 10_000)
            .await?;
        assert_eq!(
            (
                second.inserted_count,
                second.held_count,
                second.rejected_count
            ),
            (0, 0, 0)
        );
        assert!(second.woken_bots.is_empty());
        assert_eq!(
            woken.lock().map(|l| l.clone()).unwrap_or_default(),
            vec!["ping", "broadcast"]
        );
        assert_eq!(msg_ids(&a).await?, vec!["ping", "broadcast", "plain"]);
        assert!(a
            .db
            .group_chat()
            .list_group_messages_since_hlc("global:random", None, None)
            .await?
            .is_empty());
        assert_eq!(a.sync.get_cursor(&b.id, CHANNEL).await?, Some(plain.hlc));
        Ok(())
    }

    /// Review-3 OPS-TESTS-B: with a per-origin frontier the server sends, lowest HLC first,
    /// what each origin is missing and everything of origins the requester does not list. Its
    /// own messages carry a fresh origin signature.
    #[tokio::test]
    async fn a_frontier_gets_what_each_origin_is_missing() -> Result<()> {
        let b = test_node("node_b").await?;
        let c = NodeId::new("node_c");
        let d = NodeId::new("node_d");
        let b1 = wire("b1", &b.id, 1_000);
        let b2 = wire("b2", &b.id, 3_000);
        let c1 = wire("c1", &c, 2_000);
        let c2 = wire("c2", &c, 4_000);
        let d1 = wire("d1", &d, 500);
        for msg in [&b1, &b2, &c1, &c2, &d1] {
            store_local(&b, msg).await?;
        }
        assert_eq!(
            b.sync.channel_frontier(CHANNEL).await?,
            vec![
                OriginFrontier {
                    origin_node_id: b.id.clone(),
                    hlc: b2.hlc.clone()
                },
                OriginFrontier {
                    origin_node_id: c.clone(),
                    hlc: c2.hlc.clone()
                },
                OriginFrontier {
                    origin_node_id: d.clone(),
                    hlc: d1.hlc.clone()
                },
            ]
        );

        let frontier = vec![
            OriginFrontier {
                origin_node_id: b.id.clone(),
                hlc: b1.hlc.clone(),
            },
            OriginFrontier {
                origin_node_id: c.clone(),
                hlc: c2.hlc.clone(),
            },
        ];
        let PeerRpcMessage::SyncGroupMessagesResp { messages, .. } = b
            .sync
            .handle_sync_request(CHANNEL, None, Some(&frontier), None)
            .await?
        else {
            anyhow::bail!("unexpected response");
        };
        let ids: Vec<&str> = messages.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(ids, vec!["d1", "b2"]);
        assert!(verify_group_message(
            &b.identity.signing_key().verifying_key(),
            &messages[1]
        ));
        assert_eq!(messages[0].origin_sig, None, "no stored signature to relay");

        // An older peer sends only the scalar watermark.
        let PeerRpcMessage::SyncGroupMessagesResp { messages, .. } = b
            .sync
            .handle_sync_request(CHANNEL, Some(&c1.hlc), None, None)
            .await?
        else {
            anyhow::bail!("unexpected response");
        };
        let ids: Vec<&str> = messages.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(ids, vec!["b2", "c2"]);
        Ok(())
    }

    /// Review-3 OPS-TESTS-B: messages of an unpaired origin wait in holds and count in the
    /// frontier. Once the origin is paired they no longer count, and they enter the log one per
    /// pass, in order, with their signature kept for relaying.
    #[tokio::test]
    async fn held_messages_of_an_unpaired_origin_enter_in_order_once_it_is_paired() -> Result<()> {
        let a = test_node("node_a").await?;
        let b = test_node("node_b").await?;
        let c = test_node("node_c").await?;
        pair(&a, &b).await?;
        let c1 = signed("c1", &c, 1_000);
        let c2 = signed("c2", &c, 1_100);

        let res = a
            .sync
            .ingest_remote_messages(&b.id, CHANNEL, &[c2.clone(), c1.clone()], 10_000)
            .await?;
        assert_eq!((res.inserted_count, res.held_count), (0, 2), "{res:?}");
        assert_eq!(holds(&a).await?, vec!["c1", "c2"]);
        assert_eq!(
            a.sync.channel_frontier(CHANNEL).await?,
            vec![OriginFrontier {
                origin_node_id: c.id.clone(),
                hlc: c2.hlc.clone()
            }]
        );
        // Nothing changes while the origin is still unknown.
        assert_eq!(a.sync.release_held_messages(CHANNEL, 10_000).await?, 0);

        pair(&a, &c).await?;
        assert!(a.sync.channel_frontier(CHANNEL).await?.is_empty());
        assert_eq!(a.sync.release_held_messages(CHANNEL, 10_000).await?, 1);
        assert_eq!(msg_ids(&a).await?, vec!["c1"]);
        assert_eq!(a.sync.release_held_messages(CHANNEL, 10_000).await?, 1);
        assert_eq!(msg_ids(&a).await?, vec!["c1", "c2"]);
        assert!(holds(&a).await?.is_empty());

        let PeerRpcMessage::SyncGroupMessagesResp { messages, .. } = a
            .sync
            .handle_sync_request(CHANNEL, None, None, None)
            .await?
        else {
            anyhow::bail!("unexpected response");
        };
        assert_eq!(messages[0].origin_sig, c1.origin_sig);
        assert_eq!(messages[1].origin_sig, c2.origin_sig);
        Ok(())
    }

    /// Review-3 OPS-TESTS-B: only a key pinned for a peer node signs group messages, and a
    /// forged message stops the rest of its origin's page but not other origins.
    #[tokio::test]
    async fn origin_checks_hold_or_reject_and_keep_each_origin_a_prefix() -> Result<()> {
        let a = test_node("node_a").await?;
        let b = test_node("node_b").await?;
        let c = test_node("node_c").await?;
        let admin = test_node("node_admin").await?;
        pair(&a, &b).await?;
        pair(&a, &c).await?;
        // A device pinned as an admin client is not a peer node: its key signs approvals,
        // not group messages.
        PairedPeersStore::new(a.db.clone())
            .upsert_peer(&PairedPeerRecord {
                peer_id: admin.id.clone(),
                role: PeerRole::AdminClient,
                ed25519_pubkey_hex: admin.identity.ed25519_pubkey_hex(),
                cert_sha256_hex: admin.identity.cert_sha256_hex().to_owned(),
                last_endpoint: None,
                paired_at_ms: 1,
            })
            .await?;

        let mut c_bad = wire("c_bad", &c.id, 1_000);
        c_bad.origin_sig = Some(sign_group_message(b.identity.signing_key(), &c_bad));
        let c_good = signed("c_good", &c, 1_100);
        let from_admin = signed("from_admin", &admin, 1_150);
        let b_own = signed("b_own", &b, 1_200);
        let res = a
            .sync
            .ingest_remote_messages(
                &b.id,
                CHANNEL,
                &[c_bad, c_good.clone(), from_admin, b_own],
                10_000,
            )
            .await?;
        assert_eq!(
            (res.inserted_count, res.held_count, res.rejected_count),
            (1, 1, 2),
            "{res:?}"
        );
        assert_eq!(msg_ids(&a).await?, vec!["b_own"]);
        let held = a.db.group_chat().list_group_message_holds(None).await?;
        assert_eq!(held.len(), 1);
        assert_eq!(
            (held[0].msg_id.as_str(), held[0].reason.as_str()),
            ("from_admin", HOLD_REASON_UNVERIFIED_ORIGIN)
        );

        // C stored nothing, so it has no frontier entry and the good message comes again.
        assert!(a
            .sync
            .channel_frontier(CHANNEL)
            .await?
            .iter()
            .all(|f| f.origin_node_id != c.id));
        let res = a
            .sync
            .ingest_remote_messages(&b.id, CHANNEL, &[c_good], 10_000)
            .await?;
        assert_eq!(res.inserted_count, 1, "{res:?}");
        assert_eq!(msg_ids(&a).await?, vec!["c_good", "b_own"]);
        Ok(())
    }
}
