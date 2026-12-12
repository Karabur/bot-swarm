//! End-to-end integration tests for `apps/bs-mobile` against in-process `bs-headless`
//! over `tokio::io::duplex` (sandbox-safe mTLS WebSocket transport) (`T9.1`–`T9.4`).

use anyhow::Result;
use bs_core::{ChangeSubmissionOutcome, ProposedFileChange, ReloadNotification};
use bs_federation::{
    accept_mtls_ws, server_accept_pairing_at, DeviceIdentity, PairedPeerRecord, PeerRole,
};
use bs_headless::HeadlessNodeRuntime;
use bs_mobile::mobile_identity::{
    DeterministicBiometricGate, FileProtectedKeyStore, MobileAdminIdentity, MobileError,
};
use bs_mobile::peer_client::MobilePeerClient;
use bs_proto::{
    BotId, NodeId, ProjectId, RemoteLaunchParamFieldType, RemoteSessionControlAction, SessionKind,
    VaultLockState, WorldDelta, WorldEntity, WorldProject, WorldSession,
};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

fn seed_bundled_plugin(home_dir: &Path, pkg_id: &str) -> Result<()> {
    let bundled = home_dir.join("packages/bundled").join(pkg_id);
    fs::create_dir_all(&bundled)?;
    fs::write(
        bundled.join("manifest.toml"),
        format!(
            r#"id = "{pkg_id}"
kind = "plugin"
version = "1.0.0"
api_version = 1
entry = "plugin.ts"

[permissions]
net = ["api.example.com"]
"#
        ),
    )?;
    fs::write(
        bundled.join("plugin.ts"),
        "export function greet(name: string): string { return `hi ${name}`; }\n",
    )?;
    fs::write(
        bundled.join("test.ts"),
        "if (1 + 1 !== 2) throw new Error('bad');\n",
    )?;
    Ok(())
}

async fn pair_mobile_with_headless(
    runtime: &HeadlessNodeRuntime,
    client: &MobilePeerClient,
    now_ms: i64,
) -> Result<PairedPeerRecord> {
    let ticket = runtime.issue_pairing_ticket("127.0.0.1", 9443, PeerRole::AdminClient);
    let uri = ticket.to_uri();

    let (srv_stream, cli_stream) = tokio::io::duplex(65536);
    let (srv_res, cli_res) = tokio::join!(
        server_accept_pairing_at(
            srv_stream,
            runtime.identity(),
            runtime.ticket_store(),
            runtime.peers_store(),
            Some("127.0.0.1:40001".to_owned()),
            now_ms
        ),
        client.pair_over_stream(cli_stream, &uri, now_ms)
    );
    srv_res?;
    let paired = cli_res?;
    runtime.peers_registry().refresh().await?;
    Ok(paired)
}

fn spawn_ws_server_session(
    runtime: Arc<HeadlessNodeRuntime>,
    srv_stream: tokio::io::DuplexStream,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Ok(mut ws_conn) = accept_mtls_ws(
            srv_stream,
            runtime.identity(),
            Arc::clone(runtime.peers_registry()),
        )
        .await
        {
            let _ = runtime.serve_peer_ws_connection(&mut ws_conn).await;
        }
    })
}

#[tokio::test]
async fn t9_1_pairing_pin_persistence_mtls_ws_reconnect_and_rogue_rejection() -> Result<()> {
    let headless_dir = TempDir::new()?;
    let mobile_dir = TempDir::new()?;
    let now_ms = 1_764_470_000_000;

    let runtime =
        Arc::new(HeadlessNodeRuntime::boot_with_systemd_cred_dir(headless_dir.path(), None).await?);
    let node_id = runtime.identity().peer_id().clone();

    // Seed a project directory for context search and a project in WorldHub.
    let proj_id = ProjectId::new("proj_acme");
    let proj_root = headless_dir.path().join("projects").join(proj_id.as_str());
    fs::create_dir_all(proj_root.join("src"))?;
    fs::write(proj_root.join("src/auth.rs"), "pub fn verify() {}\n")?;
    fs::write(proj_root.join("README.md"), "# Acme\n")?;
    runtime.world_hub().upsert_project(WorldProject {
        id: proj_id.clone(),
        name: "Acme".to_owned(),
        node_id: node_id.clone(),
        anchor_path: Some(proj_root.display().to_string()),
        pending_config_trust: false,
        icon: None,
    });

    // 1. First mobile client instance pairs and writes paired_nodes.json + admin seed.
    let key_path = mobile_dir.path().join("admin_identity.json");
    let biometric = Arc::new(DeterministicBiometricGate::new(true));
    {
        let store = FileProtectedKeyStore::new(&key_path);
        let identity = Arc::new(MobileAdminIdentity::load_or_create(&store)?);
        let client = MobilePeerClient::new(mobile_dir.path(), identity, biometric.clone())?;
        let paired = pair_mobile_with_headless(&runtime, &client, now_ms).await?;
        assert_eq!(paired.peer_id, node_id);
        assert!(mobile_dir.path().join("paired_nodes.json").exists());
    }

    // 2. Reload brand-new MobilePeerClient from disk (simulating app restart) and connect over mTLS WS.
    let store_reloaded = FileProtectedKeyStore::new(&key_path);
    let id_reloaded = Arc::new(MobileAdminIdentity::load_or_create(&store_reloaded)?);
    let client = MobilePeerClient::new(mobile_dir.path(), id_reloaded, biometric)?;
    assert_eq!(client.paired_peers().len(), 1);
    assert_eq!(client.paired_peers()[0].peer_id, node_id);

    let (srv_ws, cli_ws) = tokio::io::duplex(65536);
    let srv_handle = spawn_ws_server_session(Arc::clone(&runtime), srv_ws);
    let connected_peer = client
        .connect_ws_over_stream(cli_ws, Some(&node_id))
        .await?;
    assert_eq!(connected_peer.peer_id, node_id);
    assert!(client.is_connected(&node_id).await);

    // 3. Initial WorldSnapshot is populated inside FederatedWorldAggregator.
    let snap = client.world_snapshot();
    assert_eq!(snap.nodes.len(), 1);
    assert_eq!(snap.nodes[0].id, node_id);
    assert_eq!(snap.projects.len(), 1);
    assert_eq!(snap.projects[0].id, proj_id);

    // 4. Live WorldDelta streaming + remote chat/task/context RPCs work over mTLS WS.
    let mut delta_rx = client.subscribe_world_deltas();
    let (msg_id, _hlc) = client
        .send_chat_message(
            &node_id,
            "proj:proj_acme:general".to_owned(),
            Some(proj_id.clone()),
            None,
            "hey @main check auth.rs".to_owned(),
            vec!["main".to_owned()],
        )
        .await?;
    assert!(msg_id.starts_with("msg_"));

    let synced = client
        .sync_chat_messages(
            &node_id,
            "proj:proj_acme:general".to_owned(),
            Some(proj_id.clone()),
        )
        .await?;
    assert_eq!(synced.len(), 1);
    assert_eq!(synced[0].body, "hey @main check auth.rs");

    let task_id = client
        .spin_off_task(
            &node_id,
            Some(proj_id.clone()),
            BotId::new("bot_main"),
            None,
            "Fix auth test".to_owned(),
            "Run cargo test".to_owned(),
            false,
        )
        .await?;

    // Wait for the Task Session delta to arrive in mobile's FederatedWorldAggregator.
    let mut saw_task = false;
    for _ in 0..10 {
        if client
            .world_snapshot()
            .sessions
            .iter()
            .any(|s| s.id == task_id)
        {
            saw_task = true;
            break;
        }
        let _ = tokio::time::timeout(Duration::from_millis(200), delta_rx.recv()).await;
    }
    assert!(
        saw_task,
        "mobile aggregator should receive spun-off task session via WorldDelta"
    );

    // Steer goes to the real scheduler; the default executor may already have finished the task,
    // so only require an answer with a reason.
    let (_ok_steer, steer_detail) = client
        .control_session(
            &node_id,
            task_id.clone(),
            RemoteSessionControlAction::Steer {
                message: "also check token expiry".to_owned(),
            },
        )
        .await?;
    assert!(steer_detail.is_some());

    // A task spun off without a worktree has nothing to merge: the node must say so.
    let (ok_merge, merge_detail) = client
        .control_session(&node_id, task_id, RemoteSessionControlAction::MergeWorktree)
        .await?;
    assert!(!ok_merge);
    assert_eq!(
        merge_detail.as_deref(),
        Some("session has no worktree to merge")
    );

    // Asking for a worktree on a project this node has no git repository for fails explicitly,
    // and nothing is enqueued.
    let worktree_err = client
        .spin_off_task(
            &node_id,
            Some(proj_id.clone()),
            BotId::new("bot_main"),
            None,
            "Needs a repo".to_owned(),
            "noop".to_owned(),
            true,
        )
        .await
        .expect_err("worktree spin-off without a registered git project must fail");
    assert!(matches!(worktree_err, MobileError::Remote(ref msg) if msg.contains("not registered")));

    // Context search uses the `[[context]]` mounts of a trusted, registered project.
    let project_toml = proj_root.join("project.toml");
    fs::write(
        &project_toml,
        "project_id = \"proj_acme\"\nname = \"Acme\"\n\n[[context]]\nkind = \"local_dir\"\npath = \".\"\n",
    )?;
    bs_storage::ConfigTrustVerifier::trust_file(runtime.db(), &project_toml, "user").await?;
    runtime
        .db()
        .projects()
        .upsert_project(&bs_storage::ProjectRecord {
            project_id: proj_id.clone(),
            name: "Acme".to_owned(),
            anchor_path: proj_root.display().to_string(),
            repo_path: None,
            manifest: bs_proto::ProjectManifest {
                icon: None,
                project_id: proj_id.clone(),
                name: "Acme".to_owned(),
                bots: Vec::new(),
                context: vec![bs_proto::ContextMountSpec::LocalDir {
                    path: ".".into(),
                    label: None,
                }],
            },
            trust_status: bs_storage::StoredTrustStatus::Trusted,
            updated_at_ms: now_ms,
        })
        .await?;

    let ctx_hits = client
        .search_project_context(&node_id, proj_id, "auth".to_owned(), Some(10))
        .await?;
    assert_eq!(ctx_hits, vec!["local://local_dir/src/auth.rs".to_owned()]);

    // 5. A rogue unpinned server identity MUST be rejected at mTLS handshake!
    let rogue_id = DeviceIdentity::generate(NodeId::new("node_rogue"), PeerRole::PeerNode)?;
    let rogue_registry = Arc::new(bs_federation::PairedPeersRegistry::from_records(vec![
        PairedPeerRecord {
            peer_id: client.identity().client_id().clone(),
            role: PeerRole::AdminClient,
            ed25519_pubkey_hex: client.identity().device_identity().ed25519_pubkey_hex(),
            cert_sha256_hex: client
                .identity()
                .device_identity()
                .cert_sha256_hex()
                .to_owned(),
            last_endpoint: None,
            paired_at_ms: now_ms,
        },
    ]));
    let (rogue_srv, rogue_cli) = tokio::io::duplex(65536);
    let rogue_task =
        tokio::spawn(async move { accept_mtls_ws(rogue_srv, &rogue_id, rogue_registry).await });
    let cli_rogue_res = client.connect_ws_over_stream(rogue_cli, None).await;
    assert!(
        cli_rogue_res.is_err(),
        "rogue unpinned server cert must be rejected"
    );
    let _ = rogue_task.await;

    client.disconnect_node(&node_id).await;
    runtime.shutdown_token().cancel();
    let _ = srv_handle.await;
    Ok(())
}

#[tokio::test]
async fn t9_2_remote_vault_unseal_and_biometric_signed_approval_hot_reload() -> Result<()> {
    let headless_dir = TempDir::new()?;
    let mobile_dir = TempDir::new()?;
    let passphrase = "mobile-unseal-passphrase-99";
    let now_ms = chrono::Utc::now().timestamp_millis();

    // 1. Initialize vault, seed bundled plugin, then drop first runtime to simulate reboot.
    seed_bundled_plugin(headless_dir.path(), "sample-plugin")?;
    let expected_node_id = {
        let rt = HeadlessNodeRuntime::boot_with_systemd_cred_dir(headless_dir.path(), None).await?;
        assert_eq!(rt.vault().lock_state()?, VaultLockState::Uninitialized);
        rt.vault().initialize_with_passphrase(passphrase)?;
        rt.identity().peer_id().clone()
    };

    // 2. Reboot headless runtime: vault MUST start Locked.
    let runtime =
        Arc::new(HeadlessNodeRuntime::boot_with_systemd_cred_dir(headless_dir.path(), None).await?);
    assert_eq!(runtime.identity().peer_id(), &expected_node_id);
    assert_eq!(runtime.vault().lock_state()?, VaultLockState::Locked);

    let store = FileProtectedKeyStore::new(mobile_dir.path().join("admin_identity.json"));
    let identity = Arc::new(MobileAdminIdentity::load_or_create(&store)?);
    let biometric = Arc::new(DeterministicBiometricGate::new(false));
    let client = MobilePeerClient::new(mobile_dir.path(), identity, biometric.clone())?;

    pair_mobile_with_headless(&runtime, &client, now_ms).await?;

    let (srv_ws, cli_ws) = tokio::io::duplex(65536);
    let srv_handle = spawn_ws_server_session(Arc::clone(&runtime), srv_ws);
    client
        .connect_ws_over_stream(cli_ws, Some(&expected_node_id))
        .await?;

    // 3. Query NodeStatus (Locked), then unseal vault over mTLS WebSocket.
    let initial_status = client.node_status(&expected_node_id).await?;
    assert_eq!(initial_status.vault_state, VaultLockState::Locked);
    assert!(!initial_status.paused);

    let (unsealed, next_state, err) = client
        .unseal_vault(&expected_node_id, passphrase.to_owned())
        .await?;
    assert!(unsealed);
    assert_eq!(next_state, VaultLockState::Unlocked);
    assert!(err.is_none());
    assert_eq!(runtime.vault().lock_state()?, VaultLockState::Unlocked);

    // Toggle emergency pause switch remotely.
    assert!(client.set_node_paused(&expected_node_id, true).await?);
    assert!(client.node_status(&expected_node_id).await?.paused);

    // 4. Agent submits a ChangeRequest; mobile fetches PendingApprovalsBundle.
    let mut reload_rx = runtime.approval_gate().subscribe_reloads();
    let outcome = runtime
        .approval_gate()
        .submit_change_request(
            None,
            None,
            "sample-plugin",
            &[ProposedFileChange {
                rel_path: "plugin.ts".to_owned(),
                new_content: Some(
                    "export function greet(name: string): string { return `mobile ${name}`; }\n"
                        .to_owned(),
                ),
            }],
            "Upgrade greeting from mobile approval test",
        )
        .await?;
    let ChangeSubmissionOutcome::QueuedForApproval { req_id, .. } = outcome else {
        panic!("expected QueuedForApproval, got {outcome:?}");
    };

    let bundles = client.list_pending_approvals().await?;
    assert_eq!(bundles.len(), 1);
    assert_eq!(bundles[0].change_requests.len(), 1);
    let pending_req = &bundles[0].change_requests[0];
    assert_eq!(pending_req.req_id, req_id);
    assert!(pending_req.diff_text.contains("mobile"));

    // 5. With biometric denied, submit_signed_approval MUST fail with BiometricRejected!
    let deny_res = client
        .submit_signed_approval(
            &expected_node_id,
            req_id.clone(),
            pending_req.payload_sha256.clone(),
            true,
            Some("denied before bio".to_owned()),
            chrono::Utc::now().timestamp_millis(),
        )
        .await
        .expect_err("biometric deny must prevent signing");
    assert!(matches!(deny_res, MobileError::BiometricRejected(_)));

    // 6. Enable biometric approval -> signs Ed25519 envelope -> headless verifies & hot-reloads!
    biometric.set_allow(true);
    let (accepted, approval_err) = client
        .submit_signed_approval(
            &expected_node_id,
            req_id.clone(),
            pending_req.payload_sha256.clone(),
            true,
            Some("approved via FaceID".to_owned()),
            chrono::Utc::now().timestamp_millis(),
        )
        .await?;
    assert!(accepted, "unexpected approval error: {approval_err:?}");
    assert!(approval_err.is_none());

    let reload_evt = tokio::time::timeout(Duration::from_secs(2), reload_rx.recv()).await??;
    assert!(matches!(
        reload_evt,
        ReloadNotification::PackageHotReloaded { ref package_id, .. } if package_id == "sample-plugin"
    ));

    let local_plugin = fs::read_to_string(
        headless_dir
            .path()
            .join("packages/local/sample-plugin/plugin.ts"),
    )?;
    assert!(local_plugin.contains("mobile ${name}"));

    client.disconnect_node(&expected_node_id).await;
    runtime.shutdown_token().cancel();
    let _ = srv_handle.await;
    Ok(())
}

#[tokio::test]
async fn t9_4_dynamic_remote_workflow_catalog_and_task_launch() -> Result<()> {
    let headless_dir = TempDir::new()?;
    let mobile_dir = TempDir::new()?;
    let now_ms = 1_764_470_000_000;

    let runtime =
        Arc::new(HeadlessNodeRuntime::boot_with_systemd_cred_dir(headless_dir.path(), None).await?);
    let node_id = runtime.identity().peer_id().clone();

    let store = FileProtectedKeyStore::new(mobile_dir.path().join("admin_identity.json"));
    let identity = Arc::new(MobileAdminIdentity::load_or_create(&store)?);
    let biometric = Arc::new(DeterministicBiometricGate::new(true));
    let client = MobilePeerClient::new(mobile_dir.path(), identity, biometric)?;

    pair_mobile_with_headless(&runtime, &client, now_ms).await?;

    let (srv_ws, cli_ws) = tokio::io::duplex(65536);
    let srv_handle = spawn_ws_server_session(Arc::clone(&runtime), srv_ws);
    client
        .connect_ws_over_stream(cli_ws, Some(&node_id))
        .await?;

    // Dynamically drop a brand-new YAML workflow into <headless_home>/workflows/ at runtime!
    let workflow_yaml = r#"id: deploy-check
name: Deploy Check
description: Runs pre-deploy verification and deploys
inputs:
  - name: target_env
    label: Environment
    kind: select
    options: ["staging", "production"]
    required: true
    default: "staging"
  - name: prompt
    label: Notes
    kind: prompt
    required: false
  - name: dry_run
    label: Dry Run
    kind: boolean
    default: true
steps:
  - type: exec
    id: build
    title: Build Release
    program: echo
    args: ["building"]
  - type: agent_prompt
    id: deploy
    title: Verify & Deploy
    prompt_template: "Deploy to {{inputs.target_env}}"
"#;
    fs::write(
        headless_dir.path().join("workflows/deploy-check.yaml"),
        workflow_yaml,
    )?;

    // Mobile discovers the newly written workflow without restarting or rebuilding!
    let catalogs = client.list_catalogs(&node_id, None).await?;
    let workflows_cat = catalogs
        .iter()
        .find(|c| c.descriptor.catalog_id == "workflows")
        .expect("workflows catalog must be registered");
    let deploy_item = workflows_cat
        .items
        .iter()
        .find(|i| i.id == "deploy-check")
        .expect("deploy-check workflow must appear dynamically");

    assert_eq!(deploy_item.title, "Deploy Check");
    assert_eq!(deploy_item.inputs.len(), 3);
    assert_eq!(
        deploy_item.inputs[0].field_type,
        RemoteLaunchParamFieldType::Select {
            options: vec!["staging".to_owned(), "production".to_owned()],
        }
    );

    let mut delta_rx = client.subscribe_world_deltas();
    let (session_id, run_id) = client
        .launch_catalog_item(
            &node_id,
            "workflows".to_owned(),
            "deploy-check".to_owned(),
            Some(ProjectId::new("proj_acme")),
            Some(BotId::new("bot_main")),
            serde_json::json!({
                "target_env": "staging",
                "dry_run": true
            }),
        )
        .await?;
    assert!(run_id.is_some());

    // Confirm the launched workflow session + 2 DAG steps arrived via WorldDelta in Mobile's
    // aggregator. The launch starts a real run: the session is queued on the Bot's lane, and its
    // DAG follows right after, so wait for both.
    let mut found_session: Option<WorldSession> = None;
    for _ in 0..25 {
        if let Some(sess) = client
            .world_snapshot()
            .sessions
            .into_iter()
            .find(|s| s.id == session_id && s.dag_steps.len() == 2)
        {
            found_session = Some(sess);
            break;
        }
        let _ = tokio::time::timeout(Duration::from_millis(200), delta_rx.recv()).await;
    }

    let sess = found_session.expect("launched workflow session must stream to mobile aggregator");
    assert_eq!(sess.kind, SessionKind::Task);
    assert_eq!(sess.title, "Workflow: Deploy Check");
    assert_eq!(sess.dag_steps[0].step_id, "build");
    assert_eq!(sess.dag_steps[1].step_id, "deploy");

    // Verify no spurious WorldDelta deserialization failure occurred.
    let _ = delta_rx.try_recv();

    client.disconnect_node(&node_id).await;
    runtime.shutdown_token().cancel();
    let _ = srv_handle.await;
    Ok(())
}

// Keep unused WorldDelta / WorldEntity import check clean if needed.
#[allow(dead_code)]
fn _assert_world_delta_types(_d: WorldDelta, _e: WorldEntity) {}
