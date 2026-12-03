//! Leaderless HLC causal log sync for shared `ProjectId`s, Group Chat anti-entropy gossip,
//! and explicit cross-node context snippet handoffs (`T8.5`, `FR-U7`, `FR-S10`).

#[cfg(feature = "server")]
use crate::error::Result;
#[cfg(feature = "server")]
use crate::transport::{PeerConnection, PeerRpcMessage};
#[cfg(feature = "server")]
use bs_core::{parse_mentions, slug_from_bot_id, GroupChatParticipant, NodeClock};
use bs_proto::{BotId, HlcTimestamp, NodeId, ProjectId};
#[cfg(feature = "server")]
use bs_storage::{GroupMessageRecord, PeerSyncCursorRecord, StorageDb};
#[cfg(feature = "server")]
use chrono::Utc;
use serde::{Deserialize, Serialize};
#[cfg(feature = "server")]
use std::collections::HashSet;
#[cfg(feature = "server")]
use std::sync::{Arc, Mutex, RwLock};
#[cfg(feature = "server")]
use tokio::io::{AsyncRead, AsyncWrite};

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
    pub inserted_count: usize,
    pub new_cursor_hlc: Option<HlcTimestamp>,
    pub woken_bots: Vec<BotId>,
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
            local_participants: RwLock::new(Vec::new()),
            participant_source: RwLock::new(None),
            mention_callback: RwLock::new(None),
            snippet_callback: RwLock::new(None),
            received_snippets: Mutex::new(Vec::new()),
        }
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
    pub async fn channel_frontier(&self, channel_id: &str) -> Result<Vec<OriginFrontier>> {
        Ok(self
            .db
            .group_chat()
            .channel_frontier(channel_id)
            .await?
            .into_iter()
            .map(|(origin_node_id, hlc)| OriginFrontier {
                origin_node_id,
                hlc,
            })
            .collect())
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
        Ok(PeerRpcMessage::SyncGroupMessagesResp {
            channel_id: channel_id.to_owned(),
            messages,
        })
    }

    /// Ingests remote messages from `peer_node_id`, observing each HLC timestamp, inserting
    /// idempotently into SQLite, advancing `peer_sync_cursors`, and firing local `@mention` wakeups.
    pub async fn ingest_remote_messages(
        &self,
        peer_node_id: &NodeId,
        channel_id: &str,
        messages: &[WireGroupMessage],
        now_ms: u64,
    ) -> Result<SyncIngestResult> {
        let mut sorted = messages.to_vec();
        sorted.sort_by(|a, b| a.hlc.cmp(&b.hlc));

        let existing_cursor = self.get_cursor(peer_node_id, channel_id).await?;
        let mut max_hlc = existing_cursor.clone();
        let mut inserted_count = 0usize;
        let mut all_woken_bots = Vec::new();
        let mut woken_seen = HashSet::new();

        for wire_msg in sorted {
            if wire_msg.channel_id != channel_id {
                continue;
            }
            self.observe_hlc(now_ms, &wire_msg.hlc).await?;

            let record = GroupMessageRecord::from(wire_msg.clone());
            let inserted = self
                .db
                .group_chat()
                .insert_group_message_idempotent(&record)
                .await?;

            if max_hlc.as_ref().is_none_or(|cur| &wire_msg.hlc > cur) {
                max_hlc = Some(wire_msg.hlc.clone());
            }

            if inserted {
                inserted_count += 1;
                let woken = self.resolve_local_mentions(&wire_msg);
                if !woken.is_empty() {
                    for bot_id in &woken {
                        if woken_seen.insert(bot_id.clone()) {
                            all_woken_bots.push(bot_id.clone());
                        }
                    }
                    let cb_opt = self
                        .mention_callback
                        .read()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone();
                    if let Some(cb) = cb_opt {
                        cb(BotMentionWakeup {
                            channel_id: wire_msg.channel_id.clone(),
                            project_id: wire_msg.project_id.clone(),
                            msg_id: wire_msg.msg_id.clone(),
                            hlc: wire_msg.hlc.clone(),
                            origin_node_id: wire_msg.origin_node_id.clone(),
                            sender_id: wire_msg.sender_id.clone(),
                            body: wire_msg.body.clone(),
                            woken_bots: woken,
                        });
                    }
                }
            }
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
            inserted_count,
            new_cursor_hlc: max_hlc,
            woken_bots: all_woken_bots,
        })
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
            if mention.eq_ignore_ascii_case("all") {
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
        db: StorageDb,
        sync: CausalSyncEngine,
    }

    async fn test_node(id: &str) -> Result<TestNode> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let id = NodeId::new(id);
        let sync = CausalSyncEngine::new(id.clone(), db.clone());
        Ok(TestNode {
            _dir: dir,
            id,
            db,
            sync,
        })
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

    #[tokio::test]
    async fn network_partition_sync_converges_to_identical_hlc_transcript_and_wakes_bot_b(
    ) -> Result<()> {
        let dir_a = TempDir::new()?;
        let dir_b = TempDir::new()?;
        let db_a = StorageDb::open_and_migrate(dir_a.path().join("state_a.db")).await?;
        let db_b = StorageDb::open_and_migrate(dir_b.path().join("state_b.db")).await?;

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
}
