//! Multi-node group chat sync over real mTLS (review-3 F19): three-node relay with a late
//! message, a node restart that keeps its HLC, and a clock-skewed peer that does not wedge the
//! channel. Each node has its own SQLite DB, `GroupChatRouter`, and `CausalSyncEngine` sharing
//! the router's persisted node clock, as the headless daemon wires them.

use anyhow::Result;
use bs_core::{
    AllowAllV1PolicyGate, GroupChatParticipant, GroupChatPost, GroupChatRouter, SenderKind,
    WorldHub,
};
use bs_federation::{
    accept_mtls, connect_mtls, BotMentionWakeup, CausalSyncEngine, DeviceIdentity,
    PairedPeerRecord, PairedPeersRegistry, PairedPeersStore, PeerRole, SyncIngestResult,
};
use bs_proto::{BotId, HlcTimestamp, NodeId};
use bs_storage::{GroupMessageRecord, StorageDb, HOLD_REASON_CLOCK_SKEW};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

const CHANNEL: &str = "global:general";

struct Node {
    dir: TempDir,
    identity: DeviceIdentity,
    db: StorageDb,
    router: Arc<GroupChatRouter>,
    sync: Arc<CausalSyncEngine>,
}

impl Node {
    async fn boot(name: &str) -> Result<Self> {
        let dir = TempDir::new()?;
        let identity = DeviceIdentity::generate(NodeId::new(name), PeerRole::PeerNode)?;
        Self::open(dir, identity).await
    }

    fn db_path(dir: &TempDir) -> PathBuf {
        dir.path().join("state.db")
    }

    async fn open(dir: TempDir, identity: DeviceIdentity) -> Result<Self> {
        let db = StorageDb::open_and_migrate(Self::db_path(&dir)).await?;
        let node_id = identity.peer_id().clone();
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let router = Arc::new(GroupChatRouter::new(node_id.clone(), db.clone(), hub, gate));
        let sync = Arc::new(
            CausalSyncEngine::with_clock(node_id, db.clone(), router.node_clock())
                .with_signing_identity(&identity),
        );
        Ok(Self {
            dir,
            identity,
            db,
            router,
            sync,
        })
    }

    /// Stops the node (drops router, engine and DB handle) and boots it again on the same files.
    async fn restart(self) -> Result<Self> {
        let Self { dir, identity, .. } = self;
        Self::open(dir, identity).await
    }

    fn id(&self) -> &NodeId {
        self.identity.peer_id()
    }

    async fn post(&self, body: &str) -> Result<GroupMessageRecord> {
        Ok(self
            .router
            .post_message(GroupChatPost {
                channel_id: CHANNEL.to_owned(),
                project_id: None,
                sender_kind: SenderKind::User,
                sender_id: format!("user@{}", self.id()),
                body: body.to_owned(),
                reply_to_msg_id: None,
            })
            .await?
            .message)
    }

    async fn transcript(&self) -> Result<Vec<GroupMessageRecord>> {
        Ok(self
            .db
            .group_chat()
            .list_group_messages_since_hlc(CHANNEL, None, None)
            .await?)
    }

    async fn bodies(&self) -> Result<Vec<String>> {
        Ok(self
            .transcript()
            .await?
            .into_iter()
            .map(|m| m.body)
            .collect())
    }
}

/// Pins `other` in `node`'s `paired_peers` as a peer node.
async fn pair(node: &Node, other: &Node) -> Result<()> {
    PairedPeersStore::new(node.db.clone())
        .upsert_peer(&PairedPeerRecord {
            peer_id: other.id().clone(),
            role: PeerRole::PeerNode,
            ed25519_pubkey_hex: other.identity.ed25519_pubkey_hex(),
            cert_sha256_hex: other.identity.cert_sha256_hex().to_owned(),
            last_endpoint: None,
            paired_at_ms: 1,
        })
        .await?;
    Ok(())
}

async fn pair_both(x: &Node, y: &Node) -> Result<()> {
    pair(x, y).await?;
    pair(y, x).await
}

/// `requester` pulls `CHANNEL` from `server` over a fresh mTLS connection.
async fn pull(requester: &Node, server: &Node) -> Result<SyncIngestResult> {
    let reg_r = Arc::new(
        PairedPeersRegistry::load_from_store(PairedPeersStore::new(requester.db.clone())).await?,
    );
    let reg_s = Arc::new(
        PairedPeersRegistry::load_from_store(PairedPeersStore::new(server.db.clone())).await?,
    );
    let (stream_r, stream_s) = tokio::io::duplex(1 << 20);
    let (conn_r, conn_s) = tokio::join!(
        connect_mtls(stream_r, &requester.identity, reg_r, Some(server.id())),
        accept_mtls(stream_s, &server.identity, reg_s)
    );
    let (mut conn_r, mut conn_s) = (conn_r?, conn_s?);
    let (pulled, served) = tokio::join!(
        requester
            .sync
            .pull_channel_from_peer(&mut conn_r, CHANNEL, None, Some(100)),
        server.sync.serve_single_sync_request(&mut conn_s)
    );
    served?;
    Ok(pulled?)
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

/// C's message reaches A only through B, after A already pulled a later message from B; it is
/// relayed with C's signature, wakes A's Bot, and all three nodes converge.
#[tokio::test]
async fn three_nodes_relay_a_late_message_and_converge() -> Result<()> {
    let a = Node::boot("node_a").await?;
    let b = Node::boot("node_b").await?;
    let c = Node::boot("node_c").await?;
    pair_both(&a, &b).await?;
    pair_both(&b, &c).await?;
    // A trusts C's key but has no link to C.
    pair_both(&a, &c).await?;

    let alice = BotId::new("bot_alice");
    a.sync
        .register_local_bot(GroupChatParticipant::new(alice.clone(), None, false));
    let wakeups = Arc::new(Mutex::new(Vec::<BotMentionWakeup>::new()));
    let sink = Arc::clone(&wakeups);
    a.sync.set_mention_callback(Arc::new(move |w| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(w);
    }));

    let from_c = c.post("from C: @alice see the auth patch").await?;
    let from_b = b.post("from B, written later").await?;
    assert!(from_c.hlc < from_b.hlc);

    // A pulls from B before B has C's message.
    assert_eq!(pull(&a, &b).await?.inserted_count, 1);
    // B pulls from C: C's message has a lower HLC than what A already has from B.
    assert_eq!(pull(&b, &c).await?.inserted_count, 1);
    // A pulls from B again and gets the late, relayed message.
    let res = pull(&a, &b).await?;
    assert_eq!(res.inserted_count, 1, "{res:?}");
    assert_eq!(res.woken_bots, vec![alice.clone()]);
    {
        let woken = wakeups.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(woken.len(), 1);
        assert_eq!(&woken[0].origin_node_id, c.id());
    }

    // A writes; C gets A's and B's messages through B.
    a.post("from A").await?;
    pull(&b, &a).await?;
    pull(&c, &b).await?;
    let transcript_a = a.transcript().await?;
    assert_eq!(transcript_a.len(), 3);
    assert_eq!(transcript_a, b.transcript().await?);
    assert_eq!(transcript_a, c.transcript().await?);
    for pair in transcript_a.windows(2) {
        assert!(pair[0].hlc < pair[1].hlc);
    }
    // Nothing more moves.
    assert_eq!(pull(&a, &b).await?.received_count, 0);
    assert_eq!(pull(&c, &b).await?.received_count, 0);
    Ok(())
}

/// A restarted node resumes its clock above everything it stored, even when the stored HLC is
/// ahead of the wall clock, so its new messages sort after them on every node.
#[tokio::test]
async fn restarted_node_keeps_its_hlc() -> Result<()> {
    let a = Node::boot("node_a").await?;
    let b = Node::boot("node_b").await?;
    pair_both(&a, &b).await?;

    // B's clock runs 30 s ahead (within the drift limit); A observes it on pull.
    let ahead = HlcTimestamp {
        wall_ms: now_ms() + 30_000,
        logical: 0,
        node_id: b.id().clone(),
    };
    b.db.group_chat()
        .insert_group_message_idempotent(&GroupMessageRecord {
            msg_id: "msg_b_ahead".to_owned(),
            channel_id: CHANNEL.to_owned(),
            project_id: None,
            hlc: ahead.clone(),
            origin_node_id: b.id().clone(),
            sender_kind: "user".to_owned(),
            sender_id: "user@b".to_owned(),
            body: "from B, clock ahead".to_owned(),
            mentions: Vec::new(),
            reply_to_msg_id: None,
            created_at_ms: 1,
            source: bs_storage::GROUP_MESSAGE_SOURCE_LOCAL.to_owned(),
            source_meta: None,
            attachments: Vec::new(),
        })
        .await?;
    assert_eq!(pull(&a, &b).await?.inserted_count, 1);

    let a = a.restart().await?;
    let after_restart = a.post("from A after restart").await?;
    assert!(
        after_restart.hlc > ahead,
        "{} must sort after {}",
        after_restart.hlc,
        ahead
    );

    // B sees A's new message after its own.
    assert_eq!(pull(&b, &a).await?.inserted_count, 1);
    assert_eq!(
        b.bodies().await?,
        vec!["from B, clock ahead", "from A after restart"]
    );
    // And the restarted A does not pull anything again.
    assert_eq!(pull(&a, &b).await?.received_count, 0);
    Ok(())
}

/// A peer whose clock is ten minutes ahead does not stop sync: its message is held with a
/// warning, messages from other nodes keep flowing, and nothing is pulled twice.
#[tokio::test]
async fn clock_skewed_peer_does_not_wedge_the_channel() -> Result<()> {
    let a = Node::boot("node_a").await?;
    let b = Node::boot("node_b").await?;
    let c = Node::boot("node_c").await?;
    pair_both(&a, &b).await?;
    pair_both(&b, &c).await?;
    pair_both(&a, &c).await?;

    // C's clock is ten minutes ahead when it writes this message.
    let skewed = HlcTimestamp {
        wall_ms: now_ms() + 10 * 60_000,
        logical: 0,
        node_id: c.id().clone(),
    };
    c.db.group_chat()
        .insert_group_message_idempotent(&GroupMessageRecord {
            msg_id: "msg_c_skewed".to_owned(),
            channel_id: CHANNEL.to_owned(),
            project_id: None,
            hlc: skewed.clone(),
            origin_node_id: c.id().clone(),
            sender_kind: "user".to_owned(),
            sender_id: "user@c".to_owned(),
            body: "from C, clock far ahead".to_owned(),
            mentions: Vec::new(),
            reply_to_msg_id: None,
            created_at_ms: 1,
            source: bs_storage::GROUP_MESSAGE_SOURCE_LOCAL.to_owned(),
            source_meta: None,
            attachments: Vec::new(),
        })
        .await?;
    // B's clock is right, so B holds it and relays nothing of it.
    let res = pull(&b, &c).await?;
    assert_eq!((res.inserted_count, res.held_count), (0, 1));
    // A pulls C's message directly and holds it as well.
    let res = pull(&a, &c).await?;
    assert_eq!((res.inserted_count, res.held_count), (0, 1));
    let holds = a.db.group_chat().list_group_message_holds(None).await?;
    assert_eq!(holds.len(), 1);
    assert_eq!(holds[0].reason, HOLD_REASON_CLOCK_SKEW);

    // B keeps talking; A still gets it, and C's held message is not sent again.
    b.post("from B, after the skewed message").await?;
    let res = pull(&a, &b).await?;
    assert_eq!(res.inserted_count, 1, "{res:?}");
    assert_eq!(pull(&a, &c).await?.received_count, 0);
    assert_eq!(a.bodies().await?, vec!["from B, after the skewed message"]);

    // When A's clock reaches the skewed stamp, the held message enters the log.
    assert_eq!(
        a.sync
            .release_held_messages(CHANNEL, skewed.wall_ms)
            .await?,
        1
    );
    assert_eq!(
        a.bodies().await?,
        vec![
            "from B, after the skewed message",
            "from C, clock far ahead"
        ]
    );
    Ok(())
}
