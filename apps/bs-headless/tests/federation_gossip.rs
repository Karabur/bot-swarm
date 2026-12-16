//! Two headless nodes on loopback TCP gossip group chat over the shipped federation listener
//! (`T8.4`, `T8.5`): LAN discovery (a shared in-memory mDNS bus) finds the paired peer, the pull
//! runs over framed mTLS, a remote `@mention` wakes the Bot on the receiving node through its
//! `GroupChatRouter` and scheduler (scripted executor), and the Bot's answer flows back.
//! An unpaired node that announces itself on the LAN is never dialed.

use anyhow::{bail, Context, Result};
use bs_core::{
    project_channel_id, BoxFuture, CancellationToken, GroupChatPost, SenderKind, SessionExecutor,
    SessionTurnContext, SessionTurnResult,
};
use bs_federation::{
    GossipConfig, InMemoryLanDiscoveryBackend, LanDiscoveryBackend, MdnsServiceAnnouncement,
    PairedPeerRecord, PeerRole,
};
use bs_headless::{FederationServices, HeadlessBootOptions, HeadlessNodeRuntime, LanDiscoveryMode};
use bs_proto::{BotId, BotManifest, NodeId, ProjectId, ProjectManifest};
use bs_storage::{ProjectRecord, StoredTrustStatus};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::mpsc;

const WAIT: Duration = Duration::from_secs(10);
const REPLY: &str = "On it: the token refresh race is in middleware.rs.";

#[derive(Debug, Clone)]
struct Turn {
    bot_id: Option<BotId>,
    prompt: String,
}

/// Records each turn and answers with [`REPLY`].
struct ScriptedExecutor {
    turns: mpsc::UnboundedSender<Turn>,
}

impl SessionExecutor for ScriptedExecutor {
    fn execute_turn(
        &self,
        ctx: SessionTurnContext,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, bs_core::Result<SessionTurnResult>> {
        Box::pin(async move {
            let _ = self.turns.send(Turn {
                bot_id: ctx.bot_id.clone(),
                prompt: ctx.input_prompt.clone(),
            });
            Ok(SessionTurnResult::completed(REPLY))
        })
    }
}

struct Node {
    _dir: TempDir,
    runtime: Arc<HeadlessNodeRuntime>,
    turns: mpsc::UnboundedReceiver<Turn>,
    run: tokio::task::JoinHandle<Result<()>>,
    addr: SocketAddr,
}

async fn boot_node(project: &ProjectId, lan: Arc<dyn LanDiscoveryBackend>) -> Result<Node> {
    let dir = TempDir::new()?;
    let (tx, turns) = mpsc::unbounded_channel();
    let runtime = Arc::new(
        HeadlessNodeRuntime::boot_with_options(
            dir.path(),
            HeadlessBootOptions {
                systemd_cred_dir: None,
                session_executor: Some(Arc::new(ScriptedExecutor { turns: tx })),
            },
        )
        .await?,
    );
    runtime
        .db()
        .projects()
        .upsert_project(&ProjectRecord {
            project_id: project.clone(),
            name: "Acme".to_owned(),
            anchor_path: dir.path().display().to_string(),
            repo_path: None,
            manifest: ProjectManifest {
                icon: None,
                project_id: project.clone(),
                name: "Acme".to_owned(),
                bots: Vec::new(),
                context: Vec::new(),
            },
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: 1,
        })
        .await?;
    runtime.configure_federation(FederationServices {
        lan: LanDiscoveryMode::Custom(lan),
        tailscale_socket: None,
        gossip: GossipConfig {
            io_timeout: Duration::from_secs(5),
            ..GossipConfig::default()
        },
        // Rounds run when the test asks, so the order of events is fixed.
        gossip_loop: false,
    });
    let rt = Arc::clone(&runtime);
    let run = tokio::spawn(async move { rt.run_until_shutdown(None, Some("127.0.0.1:0")).await });
    let addr = tokio::time::timeout(WAIT, runtime.wait_for_federation_listen_addr())
        .await
        .context("federation listener never bound")??;
    Ok(Node {
        _dir: dir,
        runtime,
        turns,
        run,
        addr,
    })
}

/// Pins `other` in `node`'s `paired_peers` as a peer node, without a known endpoint (the LAN
/// announcement supplies it).
async fn pin_peer(node: &HeadlessNodeRuntime, other: &HeadlessNodeRuntime) -> Result<()> {
    node.peers_registry()
        .upsert_and_cache(&PairedPeerRecord {
            peer_id: other.identity().peer_id().clone(),
            role: PeerRole::PeerNode,
            ed25519_pubkey_hex: other.identity().ed25519_pubkey_hex(),
            cert_sha256_hex: other.identity().cert_sha256_hex().to_owned(),
            last_endpoint: None,
            paired_at_ms: chrono::Utc::now().timestamp_millis(),
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn paired_nodes_gossip_group_chat_and_remote_mention_wakes_bot() -> Result<()> {
    let project = ProjectId::new("proj_acme");
    let channel = project_channel_id(&project, "general");
    let lan = Arc::new(InMemoryLanDiscoveryBackend::new());

    let node_a = boot_node(&project, lan.clone()).await?;
    let mut node_b = boot_node(&project, lan.clone()).await?;
    let a = Arc::clone(&node_a.runtime);
    let b = Arc::clone(&node_b.runtime);
    let a_id = a.identity().peer_id().clone();

    // Both listeners announced themselves on the shared LAN bus.
    let announced = lan.browse().await?;
    assert!(announced
        .iter()
        .any(|ann| ann.node_id == a_id && ann.port == node_a.addr.port()));

    // Before pairing, discovery yields nothing to dial.
    let unpaired = b.run_gossip_round().await;
    assert!(unpaired.pulled.is_empty() && unpaired.failed.is_empty());

    // An unpaired stranger on the LAN must never be dialed, even pointing at a live listener.
    lan.announce(MdnsServiceAnnouncement::new(
        NodeId::new("node_stranger"),
        node_a.addr.port(),
        vec!["127.0.0.1".to_owned()],
    ))
    .await?;

    pin_peer(&a, &b).await?;
    pin_peer(&b, &a).await?;

    // The reviewer Bot lives on node B only.
    let reviewer = BotId::new("bot_reviewer");
    b.session_scheduler().register_bot(
        Some(project.clone()),
        reviewer.clone(),
        BotManifest {
            id: Some(reviewer.clone()),
            name: "Reviewer".to_owned(),
            role: Some("Reviews patches".to_owned()),
            harness: "cli:claude".to_owned(),
            max_concurrent_sessions: 1,
            triggers: Vec::new(),
            allowed_secrets: Vec::new(),
            cli_mode: None,
            model: None,
            effort: None,
            coordinator: false,
        },
        None,
    );

    // A user on node A mentions the reviewer.
    let posted = a
        .group_chat()
        .post_message(GroupChatPost {
            channel_id: channel.clone(),
            project_id: Some(project.clone()),
            sender_kind: SenderKind::User,
            sender_id: "user_anton".to_owned(),
            body: "@reviewer please check the auth patch".to_owned(),
            reply_to_msg_id: None,
        })
        .await?;
    assert!(posted.woken_bots.is_empty(), "no reviewer on node A");
    let msg_id = posted.message.msg_id.clone();
    assert!(b
        .db()
        .group_chat()
        .get_group_message(&msg_id)
        .await?
        .is_none());

    // Node B pulls from node A over mTLS.
    let round = b.run_gossip_round().await;
    assert!(round.failed.is_empty(), "failures: {:?}", round.failed);
    assert_eq!(round.pulled.len(), 1, "only the paired node is dialed");
    let pulled = &round.pulled[0];
    assert_eq!(pulled.peer_id, a_id);
    assert_eq!(pulled.endpoint, node_a.addr.to_string());
    assert_eq!(pulled.inserted_count(), 1);
    let on_b = b
        .db()
        .group_chat()
        .get_group_message(&msg_id)
        .await?
        .context("message posted on A is missing on B")?;
    assert_eq!(on_b.origin_node_id, a_id);
    assert_eq!(on_b.body, "@reviewer please check the auth patch");

    // The discovered endpoint is remembered for the next round.
    assert_eq!(
        b.peers_registry()
            .lookup_by_peer_id(&a_id)
            .and_then(|r| r.last_endpoint),
        Some(node_a.addr.to_string())
    );

    // The remote mention woke the reviewer on B through its scheduler.
    let turn = tokio::time::timeout(WAIT, node_b.turns.recv())
        .await
        .context("reviewer was never woken on node B")?
        .context("executor channel closed")?;
    assert_eq!(turn.bot_id.as_ref(), Some(&reviewer));
    assert!(turn.prompt.contains("please check the auth patch"));
    assert!(
        node_a.turns.is_empty(),
        "nothing runs on node A for the mention"
    );

    // The reviewer's answer is posted on B, and node A pulls it back.
    let mut reply_on_b = None;
    for _ in 0..100 {
        let messages = b
            .db()
            .group_chat()
            .list_group_messages_since_hlc(&channel, None, None)
            .await?;
        if let Some(reply) = messages.into_iter().find(|m| m.sender_kind == "bot") {
            reply_on_b = Some(reply);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let reply_on_b = reply_on_b.context("reviewer reply never posted on node B")?;
    assert_eq!(reply_on_b.sender_id, reviewer.as_str());
    assert_eq!(reply_on_b.reply_to_msg_id.as_deref(), Some(msg_id.as_str()));

    let back = a.run_gossip_round().await;
    assert!(back.failed.is_empty(), "failures: {:?}", back.failed);
    assert_eq!(back.pulled.len(), 1);
    assert_eq!(back.pulled[0].inserted_count(), 1);
    let transcript_a = a
        .db()
        .group_chat()
        .list_group_messages_since_hlc(&channel, None, None)
        .await?;
    let transcript_b = b
        .db()
        .group_chat()
        .list_group_messages_since_hlc(&channel, None, None)
        .await?;
    assert_eq!(transcript_a.len(), 2);
    assert_eq!(transcript_a, transcript_b);
    assert_eq!(transcript_a[1].body, REPLY);

    // A second round is a no-op (cursor and idempotent insert).
    let again = b.run_gossip_round().await;
    assert_eq!(again.pulled.len(), 1);
    assert_eq!(again.pulled[0].inserted_count(), 0);

    // Shutdown withdraws the LAN announcements.
    a.shutdown_token().cancel();
    b.shutdown_token().cancel();
    node_a.run.await??;
    node_b.run.await??;
    let remaining = lan.browse().await?;
    if remaining.iter().any(|ann| ann.node_id == a_id) {
        bail!("node A still announced after shutdown");
    }
    Ok(())
}
