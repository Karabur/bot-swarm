//! End-to-end test of the shipped headless launch path over real loopback TCP.
//!
//! Boots `bs-headless` through `HeadlessNodeRuntime::run_until_shutdown` with an ephemeral
//! federation port (no in-memory test server) and drives the real mobile peer client against it:
//! 1-time ticket pairing, mTLS WebSocket reconnect, World snapshot, task spin-off through the
//! `SessionScheduler` (observed by an injected executor), and a real git worktree merge.

use anyhow::{bail, Context, Result};
use bs_core::{
    BoxFuture, CancellationToken, SessionExecutor, SessionTurnContext, SessionTurnResult,
};
use bs_federation::{
    connect_mtls_ws_tcp, DeviceIdentity, PairedPeerRecord, PairedPeersRegistry, PairingTicket,
    PeerRole,
};
use bs_headless::{HeadlessBootOptions, HeadlessNodeRuntime};
use bs_mobile::mobile_identity::{
    DeterministicBiometricGate, FileProtectedKeyStore, MobileAdminIdentity,
};
use bs_mobile::peer_client::MobilePeerClient;
use bs_plugins::{CatalogItem, CatalogSpec};
use bs_proto::{
    BotId, NodeId, ProjectId, ProjectManifest, RemoteSessionControlAction, SessionId, SessionState,
};
use bs_storage::{ProjectRecord, StoredTrustStatus};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::mpsc;

/// What the injected executor saw for one task turn.
#[derive(Debug, Clone)]
struct ExecutedTurn {
    session_id: SessionId,
    prompt: String,
    worktree_path: Option<PathBuf>,
}

/// Test executor: reports each turn, and for prompts of the form `write <file>\n<content>` writes
/// and commits that file inside the task's worktree (standing in for an agent's work).
struct RecordingGitExecutor {
    turns: mpsc::UnboundedSender<ExecutedTurn>,
}

impl SessionExecutor for RecordingGitExecutor {
    fn execute_turn(
        &self,
        ctx: SessionTurnContext,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, bs_core::Result<SessionTurnResult>> {
        Box::pin(async move {
            let _ = self.turns.send(ExecutedTurn {
                session_id: ctx.session_id.clone(),
                prompt: ctx.input_prompt.clone(),
                worktree_path: ctx.worktree_path.clone(),
            });
            let (Some(wt), Some(rest)) = (
                ctx.worktree_path.as_ref(),
                ctx.input_prompt.strip_prefix("write "),
            ) else {
                return Ok(SessionTurnResult::completed("no file work requested"));
            };
            let (file, content) = rest.split_once('\n').unwrap_or((rest, ""));
            let outcome = async {
                tokio::fs::write(wt.join(file), content).await?;
                git(wt, &["add", file]).await?;
                git(wt, &["commit", "-m", &format!("task: write {file}")]).await?;
                Ok::<_, anyhow::Error>(())
            }
            .await;
            Ok(match outcome {
                Ok(()) => SessionTurnResult::completed(format!("committed {file}")),
                Err(err) => SessionTurnResult::failed(format!("{err:#}")),
            })
        })
    }
}

async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .await?;
    if !out.status.success() {
        bail!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn init_repo(dir: &Path) -> Result<()> {
    git(dir, &["init", "-b", "main"]).await?;
    git(dir, &["config", "user.name", "Bot Swarm Test"]).await?;
    git(dir, &["config", "user.email", "test@botswarm.local"]).await?;
    tokio::fs::write(dir.join("README.md"), "# Acme\n").await?;
    git(dir, &["add", "README.md"]).await?;
    git(dir, &["commit", "-m", "initial commit"]).await?;
    Ok(())
}

async fn next_turn(rx: &mut mpsc::UnboundedReceiver<ExecutedTurn>) -> Result<ExecutedTurn> {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .context("executor was never called for the spun-off task")?
        .context("executor channel closed")
}

/// Waits until the mobile aggregator shows `session_id` in `state` (streamed via WorldDelta).
async fn wait_for_session_state(
    client: &MobilePeerClient,
    session_id: &SessionId,
    state: SessionState,
) -> Result<()> {
    let mut deltas = client.subscribe_world_deltas();
    for _ in 0..50 {
        if client
            .world_snapshot()
            .sessions
            .iter()
            .any(|s| &s.id == session_id && s.state == state)
        {
            return Ok(());
        }
        let _ = tokio::time::timeout(Duration::from_millis(200), deltas.recv()).await;
    }
    bail!("session {session_id} never reached {state:?} on the mobile client")
}

#[tokio::test]
async fn shipped_daemon_listener_serves_mobile_pairing_ws_rpc_tasks_and_merges() -> Result<()> {
    let headless_dir = TempDir::new()?;
    let mobile_dir = TempDir::new()?;
    let repo_dir = TempDir::new()?;
    init_repo(repo_dir.path()).await?;

    // 1. Boot the node with an injected executor and run the normal daemon loop on port 0.
    let (turn_tx, mut turn_rx) = mpsc::unbounded_channel();
    let runtime = Arc::new(
        HeadlessNodeRuntime::boot_with_options(
            headless_dir.path(),
            HeadlessBootOptions {
                systemd_cred_dir: None,
                session_executor: Some(Arc::new(RecordingGitExecutor { turns: turn_tx })),
            },
        )
        .await?,
    );
    let node_id = runtime.identity().peer_id().clone();

    let proj_id = ProjectId::new("proj_acme");
    let repo_path = repo_dir.path().display().to_string();
    runtime
        .db()
        .projects()
        .upsert_project(&ProjectRecord {
            project_id: proj_id.clone(),
            name: "Acme".to_owned(),
            anchor_path: repo_path.clone(),
            repo_path: Some(repo_path),
            manifest: ProjectManifest {
                icon: None,
                project_id: proj_id.clone(),
                name: "Acme".to_owned(),
                bots: vec![BotId::new("bot_main")],
                context: Vec::new(),
            },
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: 1,
        })
        .await?;

    let rt_run = Arc::clone(&runtime);
    let run_handle =
        tokio::spawn(async move { rt_run.run_until_shutdown(None, Some("127.0.0.1:0")).await });
    let addr = tokio::time::timeout(
        Duration::from_secs(5),
        runtime.wait_for_federation_listen_addr(),
    )
    .await
    .context("federation listener never bound")??;

    let store = FileProtectedKeyStore::new(mobile_dir.path().join("admin_identity.json"));
    let identity = Arc::new(MobileAdminIdentity::load_or_create(&store)?);
    let client = MobilePeerClient::new(
        mobile_dir.path(),
        identity,
        Arc::new(DeterministicBiometricGate::new(true)),
    )?;

    // 2. Pairing requires a ticket the daemon actually issued.
    let now_ms = chrono::Utc::now().timestamp_millis();
    let forged = PairingTicket::generate(
        "127.0.0.1",
        addr.port(),
        PeerRole::AdminClient,
        runtime.identity(),
        now_ms,
    );
    assert!(
        client.pair_with_uri(&forged.to_uri()).await.is_err(),
        "a ticket the daemon never issued must not pair"
    );
    assert!(client.paired_peers().is_empty());

    // An unpaired device cannot open the RPC channel at all (rejected at the TLS handshake).
    let stranger = DeviceIdentity::generate(NodeId::new("client_stranger"), PeerRole::AdminClient)?;
    let stranger_registry = Arc::new(PairedPeersRegistry::from_records(vec![PairedPeerRecord {
        peer_id: node_id.clone(),
        role: PeerRole::PeerNode,
        ed25519_pubkey_hex: runtime.identity().ed25519_pubkey_hex(),
        cert_sha256_hex: runtime.identity().cert_sha256_hex().to_owned(),
        last_endpoint: None,
        paired_at_ms: now_ms,
    }]));
    let stranger_res = connect_mtls_ws_tcp(
        &addr.to_string(),
        &stranger,
        stranger_registry,
        Some(&node_id),
    )
    .await;
    let stranger_rejected = match stranger_res {
        Err(_) => true,
        // TLS 1.3 may report client-cert rejection on the first read instead of the handshake.
        Ok(mut conn) => conn.recv().await.is_err(),
    };
    assert!(stranger_rejected, "unpaired client must be rejected");

    // 3. Pair over TCP with a real ticket; it is single-use.
    let uri = runtime
        .issue_pairing_ticket("127.0.0.1", addr.port(), PeerRole::AdminClient)
        .to_uri();
    let paired = client.pair_with_uri(&uri).await?;
    assert_eq!(paired.peer_id, node_id);
    assert_eq!(
        paired.last_endpoint.as_deref(),
        Some(addr.to_string().as_str())
    );
    assert!(
        client.pair_with_uri(&uri).await.is_err(),
        "a consumed ticket must not pair twice"
    );

    // 4. Reconnect over the mTLS WebSocket on the same port and receive the World snapshot.
    client.connect_ws_tcp(&node_id).await?;
    assert!(client.is_connected(&node_id).await);
    let snap = client.world_snapshot();
    assert!(snap.nodes.iter().any(|n| n.id == node_id));
    assert_eq!(client.node_status(&node_id).await?.node_id, node_id);

    // 5. Spin off a worktree task: it must reach the scheduler and run on the injected executor.
    let task_id = client
        .spin_off_task(
            &node_id,
            Some(proj_id.clone()),
            BotId::new("bot_main"),
            None,
            "Add feature file".to_owned(),
            "write feature.txt\nhello from the task\n".to_owned(),
            true,
        )
        .await?;
    let turn = next_turn(&mut turn_rx).await?;
    assert_eq!(turn.session_id, task_id);
    assert!(turn.prompt.starts_with("write feature.txt"));
    let task_wt = turn
        .worktree_path
        .clone()
        .context("worktree task must run inside an isolated worktree")?;
    assert!(task_wt.starts_with(headless_dir.path().join("worktrees")));
    wait_for_session_state(&client, &task_id, SessionState::Completed).await?;

    // 6. Merge: the task's commit must land on the base branch and the worktree is removed.
    let (merged, detail) = client
        .control_session(
            &node_id,
            task_id.clone(),
            RemoteSessionControlAction::MergeWorktree,
        )
        .await?;
    assert!(merged, "merge failed: {detail:?}");
    assert!(detail
        .as_deref()
        .is_some_and(|d| d.starts_with("Merged bs/main/")));
    assert_eq!(
        git(repo_dir.path(), &["show", "main:feature.txt"]).await?,
        "hello from the task\n"
    );
    assert!(git(repo_dir.path(), &["log", "--format=%s", "main"])
        .await?
        .contains("task: write feature.txt"));
    assert!(!task_wt.exists(), "merged worktree should be cleaned up");

    // Merging again is refused honestly: the session no longer has a worktree.
    let (again, again_detail) = client
        .control_session(&node_id, task_id, RemoteSessionControlAction::MergeWorktree)
        .await?;
    assert!(!again);
    assert_eq!(
        again_detail.as_deref(),
        Some("session has no worktree to merge")
    );

    // 7. Conflict: the base branch moves after the task branched; merge must fail and keep the
    // worktree intact.
    let conflict_id = client
        .spin_off_task(
            &node_id,
            Some(proj_id.clone()),
            BotId::new("bot_main"),
            None,
            "Rewrite readme".to_owned(),
            "write README.md\n# Task version\n".to_owned(),
            true,
        )
        .await?;
    tokio::fs::write(repo_dir.path().join("README.md"), "# Main version\n").await?;
    git(repo_dir.path(), &["commit", "-am", "main edits readme"]).await?;
    let conflict_turn = next_turn(&mut turn_rx).await?;
    assert_eq!(conflict_turn.session_id, conflict_id);
    let conflict_wt = conflict_turn
        .worktree_path
        .context("conflict task must have a worktree")?;
    wait_for_session_state(&client, &conflict_id, SessionState::Completed).await?;

    let (ok, detail) = client
        .control_session(
            &node_id,
            conflict_id,
            RemoteSessionControlAction::MergeWorktree,
        )
        .await?;
    assert!(!ok, "conflicting merge must not report success");
    assert!(
        detail
            .as_deref()
            .is_some_and(|d| d.contains("merge conflict in README.md")),
        "unexpected detail: {detail:?}"
    );
    assert!(
        conflict_wt.exists(),
        "worktree must stay intact after a failed merge"
    );
    assert_eq!(
        tokio::fs::read_to_string(repo_dir.path().join("README.md")).await?,
        "# Main version\n"
    );
    assert!(git(repo_dir.path(), &["status", "--porcelain"])
        .await?
        .trim()
        .is_empty());

    // 8. Catalog launch (review-3 R20): a non-workflow catalog item runs a real turn in its own
    // worktree, with its seed persisted, and finishes; no phantom `Acting` session.
    runtime.extension_registry().register_catalog(CatalogSpec {
        catalog_id: "chores".to_owned(),
        plugin_id: "chores-plugin".to_owned(),
        agents: None,
        title: "Chores".to_owned(),
        icon: None,
        launch_schema: Vec::new(),
        list_items_fn: Arc::new(|| {
            Box::pin(async {
                Ok(vec![CatalogItem {
                    id: "notes".to_owned(),
                    title: "Write notes".to_owned(),
                    description: None,
                    metadata: serde_json::Value::Null,
                    inputs: Vec::new(),
                }])
            })
        }),
    })?;
    let (catalog_session, run_id) = client
        .launch_catalog_item(
            &node_id,
            "chores".to_owned(),
            "notes".to_owned(),
            Some(proj_id.clone()),
            Some(BotId::new("bot_main")),
            serde_json::json!({
                "prompt": "write notes.txt\nfrom the catalog\n",
                "isolate_worktree": true
            }),
        )
        .await?;
    assert!(run_id.is_none());
    let catalog_turn = next_turn(&mut turn_rx).await?;
    assert_eq!(catalog_turn.session_id, catalog_session);
    assert!(catalog_turn.prompt.starts_with("write notes.txt"));
    let catalog_wt = catalog_turn
        .worktree_path
        .context("an isolated catalog task runs in a worktree")?;
    assert!(catalog_wt.starts_with(headless_dir.path().join("worktrees")));
    wait_for_session_state(&client, &catalog_session, SessionState::Completed).await?;
    let events = runtime
        .db()
        .sessions()
        .list_session_events(&catalog_session, None, None)
        .await?;
    assert!(events.iter().any(|e| e.role == "task_seed"));
    let record = runtime
        .db()
        .sessions()
        .get_session(&catalog_session)
        .await?
        .context("catalog session row")?;
    assert_eq!(record.title, "Write notes");
    assert_eq!(
        record.worktree_path.as_deref(),
        Some(catalog_wt.to_string_lossy().as_ref())
    );
    assert!(record.worktree_branch.is_some());

    client.disconnect_node(&node_id).await;
    runtime.shutdown_token().cancel();
    run_handle.await??;
    Ok(())
}
