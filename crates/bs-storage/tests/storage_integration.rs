use anyhow::{Context, Result};
use bs_proto::{
    BotId, BotManifest, ChangeReqId, ContextMountSpec, HlcClock, HlcTimestamp, NodeId, ProjectId,
    ProjectManifest, SessionId, SessionKind, SessionState, TriggerAction, TriggerProvenance,
    TriggerSpec, WorkflowRunId,
};
use bs_storage::{
    append_memory_entry, init_bot_workspace, load_bot_context, search_memory, AppPaths, BotRecord,
    ChangeRequestRecord, ChangeRequestStatus, ConfigFileKind, ConfigTrustVerifier, ConfigWatcher,
    DirectChatScope, FencedWrite, GroupMessageRecord, NewAuditLog, NewSessionEvent,
    PackageSnapshotRecord, PeerSyncCursorRecord, PluginKvRecord, ProjectPaths, ProjectRecord,
    SessionRecord, StorageDb, StoredTrustStatus, TimerCursorRecord, TrustStatus,
    WorkflowLeaseAcquire, WorkflowRunRecord, WorkflowRunUpdate, WorkflowStepRecord,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;

fn sample_project_manifest(id: &str, name: &str) -> ProjectManifest {
    ProjectManifest {
        icon: None,
        project_id: ProjectId::new(id),
        name: name.to_owned(),
        bots: Vec::new(),
        context: vec![ContextMountSpec::LocalDir {
            path: PathBuf::from("."),
            label: Some("repo".to_owned()),
        }],
    }
}

fn sample_bot_manifest(name: &str) -> BotManifest {
    BotManifest {
        id: Some(BotId::new("bot_main")),
        name: name.to_owned(),
        role: Some("Coordinator".to_owned()),
        harness: "claude".to_owned(),
        max_concurrent_sessions: 4,
        triggers: vec![TriggerSpec::Timer {
            id: Some("daily".to_owned()),
            cron: Some("0 9 * * 1-5".to_owned()),
            tz: None,
            interval_sec: None,
            catch_up: Default::default(),
            action: TriggerAction::SessionPrompt {
                session_prompt: "Run morning check".to_owned(),
            },
        }],
        allowed_secrets: vec!["github_token".to_owned()],
        cli_mode: None,
        model: None,
        effort: None,
        coordinator: false,
    }
}

#[tokio::test]
async fn migrations_are_idempotent_and_configure_wal_and_foreign_keys() -> Result<()> {
    let dir = TempDir::new()?;
    let db_path = dir.path().join("state.db");

    let db = StorageDb::open(&db_path).await?;
    db.run_migrations().await?;
    // Second run must be a no-op without errors.
    db.run_migrations().await?;

    let (journal_mode, foreign_keys, migration_versions, tables) = db
        .read(|conn| {
            let jm: String = conn.query_row("PRAGMA journal_mode;", [], |r| r.get(0))?;
            let fk: i64 = conn.query_row("PRAGMA foreign_keys;", [], |r| r.get(0))?;

            let mut stmt =
                conn.prepare("SELECT version FROM schema_migrations ORDER BY version")?;
            let versions: Vec<i64> = stmt
                .query_map([], |r| r.get(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;

            let mut t_stmt = conn.prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
            )?;
            let table_names: HashSet<String> = t_stmt
                .query_map([], |r| r.get(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?
                .into_iter()
                .collect();

            Ok((jm, fk, versions, table_names))
        })
        .await?;

    assert_eq!(journal_mode.to_lowercase(), "wal");
    assert_eq!(foreign_keys, 1);
    assert_eq!(
        migration_versions,
        (1..=bs_storage::migrate::latest_schema_version()).collect::<Vec<_>>()
    );

    for expected in [
        "schema_migrations",
        "projects",
        "bots",
        "trusted_config_hashes",
        "sessions",
        "session_events",
        "group_messages",
        "peer_sync_cursors",
        "timer_cursors",
        "workflow_runs",
        "workflow_steps",
        "plugin_kv",
        "package_snapshots",
        "change_requests",
        "audit_logs",
        "paired_peers",
        "consumed_signed_approvals",
        "sandbox_deny_paths",
        "sandbox_settings",
    ] {
        assert!(tables.contains(expected), "missing table {expected}");
    }

    Ok(())
}

/// A `state.db` written by an older build has migration 1 applied and the federation
/// tables created ad hoc by `PairedPeersStore::ensure_table` /
/// `SignedApprovalVerifier::ensure_table`. Migration 2 must apply on top of it without
/// error and keep the existing rows.
#[tokio::test]
async fn legacy_ensure_table_database_migrates_to_version_2() -> Result<()> {
    let dir = TempDir::new()?;
    let db_path = dir.path().join("legacy.db");

    {
        let conn = rusqlite::Connection::open(&db_path)?;
        conn.execute_batch(include_str!("../src/migrations/001_initial.sql"))?;
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (1, 0)",
            [],
        )?;
        // Exact DDL of the pre-migration `ensure_table` implementations.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS paired_peers (
                peer_id TEXT PRIMARY KEY,
                role TEXT NOT NULL,
                ed25519_pubkey_hex TEXT NOT NULL,
                cert_sha256_hex TEXT NOT NULL,
                last_endpoint TEXT,
                paired_at_ms INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_paired_peers_cert_sha256
                ON paired_peers (cert_sha256_hex);
            CREATE TABLE IF NOT EXISTS consumed_signed_approvals (
                target_node_id TEXT NOT NULL,
                req_id TEXT NOT NULL,
                signer_id TEXT NOT NULL,
                verified_at_ms INTEGER NOT NULL,
                PRIMARY KEY (target_node_id, req_id)
            );
            INSERT INTO paired_peers VALUES ('node_peer', 'admin_client', 'ab', 'cd', NULL, 1);
            INSERT INTO consumed_signed_approvals VALUES ('node_local', 'chg_1', 'node_peer', 2);",
        )?;
    }

    let db = StorageDb::open(&db_path).await?;
    db.run_migrations().await?;
    db.ensure_migrated().await?;

    let (versions, peers, approvals, index_count) = db
        .read(|conn| {
            let mut stmt =
                conn.prepare("SELECT version FROM schema_migrations ORDER BY version")?;
            let versions: Vec<i64> = stmt
                .query_map([], |r| r.get(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let peers: i64 =
                conn.query_row("SELECT COUNT(*) FROM paired_peers", [], |r| r.get(0))?;
            let approvals: i64 =
                conn.query_row("SELECT COUNT(*) FROM consumed_signed_approvals", [], |r| {
                    r.get(0)
                })?;
            let index_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index' AND name = 'idx_paired_peers_cert_sha256'",
                [],
                |r| r.get(0),
            )?;
            Ok((versions, peers, approvals, index_count))
        })
        .await?;

    assert_eq!(
        versions,
        (1..=bs_storage::migrate::latest_schema_version()).collect::<Vec<_>>()
    );
    assert_eq!(peers, 1, "existing paired peer must survive the upgrade");
    assert_eq!(approvals, 1, "existing consumed approval must survive");
    assert_eq!(index_count, 1);
    Ok(())
}

/// `ensure_migrated` on a fresh handle creates the federation tables through the
/// versioned runner, so callers that skip `open_and_migrate` still work.
#[tokio::test]
async fn ensure_migrated_creates_federation_tables_on_unmigrated_handle() -> Result<()> {
    let db = StorageDb::open_in_memory().await?;
    db.ensure_migrated().await?;
    db.ensure_migrated().await?;
    let versions = db
        .read(|conn| {
            let mut stmt =
                conn.prepare("SELECT version FROM schema_migrations ORDER BY version")?;
            let versions: Vec<i64> = stmt
                .query_map([], |r| r.get(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            conn.query_row("SELECT COUNT(*) FROM paired_peers", [], |r| {
                r.get::<_, i64>(0)
            })?;
            conn.query_row("SELECT COUNT(*) FROM consumed_signed_approvals", [], |r| {
                r.get::<_, i64>(0)
            })?;
            Ok(versions)
        })
        .await?;
    assert_eq!(
        versions,
        (1..=bs_storage::migrate::latest_schema_version()).collect::<Vec<_>>()
    );
    Ok(())
}

#[tokio::test]
async fn crud_round_trips_for_all_repositories() -> Result<()> {
    let dir = TempDir::new()?;
    let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;

    // 1. Projects
    let proj_id = ProjectId::new("proj_acme");
    let proj = ProjectRecord {
        project_id: proj_id.clone(),
        name: "Acme".to_owned(),
        anchor_path: "/tmp/acme".to_owned(),
        repo_path: Some("/tmp/acme".to_owned()),
        manifest: sample_project_manifest("proj_acme", "Acme"),
        trust_status: StoredTrustStatus::PendingConfigTrust,
        updated_at_ms: 1000,
    };
    db.projects().upsert_project(&proj).await?;
    assert_eq!(
        db.projects().get_project(&proj_id).await?.as_ref(),
        Some(&proj)
    );
    assert!(
        db.projects()
            .update_trust_status(&proj_id, StoredTrustStatus::Trusted, 1100)
            .await?
    );
    let updated_proj = db
        .projects()
        .get_project(&proj_id)
        .await?
        .context("project should exist")?;
    assert_eq!(updated_proj.trust_status, StoredTrustStatus::Trusted);
    assert_eq!(db.projects().list_projects().await?.len(), 1);

    // 2. Bots (global + project-scoped)
    let bot_id = BotId::new("bot_main");
    let global_bot = BotRecord {
        scope_project_id: None,
        bot_id: bot_id.clone(),
        workspace_path: "/tmp/bots/main".to_owned(),
        manifest: sample_bot_manifest("Global Main"),
        trust_status: StoredTrustStatus::Trusted,
        paused: false,
        updated_at_ms: 2000,
    };
    let scoped_bot = BotRecord {
        scope_project_id: Some(proj_id.clone()),
        bot_id: bot_id.clone(),
        workspace_path: "/tmp/acme/.bot-swarm/bots/main".to_owned(),
        manifest: sample_bot_manifest("Acme Main"),
        trust_status: StoredTrustStatus::UntrustedNew,
        paused: false,
        updated_at_ms: 2001,
    };
    db.bots().upsert_bot(&global_bot).await?;
    db.bots().upsert_bot(&scoped_bot).await?;
    assert_eq!(
        db.bots().get_bot(None, &bot_id).await?.as_ref(),
        Some(&global_bot)
    );
    assert_eq!(
        db.bots().get_bot(Some(&proj_id), &bot_id).await?.as_ref(),
        Some(&scoped_bot)
    );
    assert_eq!(db.bots().list_all_bots().await?.len(), 2);
    assert_eq!(db.bots().list_bots_in_scope(None).await?.len(), 1);
    assert!(db.bots().set_paused(None, &bot_id, true, 2100).await?);
    assert!(
        db.bots()
            .get_bot(None, &bot_id)
            .await?
            .context("global bot")?
            .paused
    );

    // 3. Sessions & Session Events (+ cascade delete)
    let sess_id = SessionId::new_ulid();
    let session = SessionRecord {
        session_id: sess_id.clone(),
        project_id: Some(proj_id.clone()),
        bot_id: Some(bot_id.clone()),
        kind: SessionKind::Task,
        channel_key: Some("chan_dev".to_owned()),
        origin_session_id: None,
        title: "Fix tax calculation".to_owned(),
        state: SessionState::Queued,
        worktree_path: Some("/tmp/wt/tax".to_owned()),
        worktree_branch: Some("bs/main/tax".to_owned()),
        trigger_provenance: Some(TriggerProvenance::UserInteractive),
        created_at_ms: 3000,
        updated_at_ms: 3000,
    };
    db.sessions().upsert_session(&session).await?;
    assert!(
        db.sessions()
            .update_session_state(&sess_id, SessionState::Acting, 3100)
            .await?
    );
    assert_eq!(
        db.sessions()
            .get_session(&sess_id)
            .await?
            .context("session")?
            .state,
        SessionState::Acting
    );
    assert_eq!(
        db.sessions()
            .list_sessions(Some(&proj_id), Some(&bot_id))
            .await?
            .len(),
        1
    );

    let ev1 = db
        .sessions()
        .append_session_event(&NewSessionEvent {
            session_id: sess_id.clone(),
            seq: None,
            role: "user".to_owned(),
            payload: serde_json::json!({ "text": "fix it" }),
            created_at_ms: 3010,
        })
        .await?;
    let ev2 = db
        .sessions()
        .append_session_event(&NewSessionEvent {
            session_id: sess_id.clone(),
            seq: None,
            role: "assistant".to_owned(),
            payload: serde_json::json!({ "text": "working" }),
            created_at_ms: 3020,
        })
        .await?;
    assert_eq!(ev1.seq, 1);
    assert_eq!(ev2.seq, 2);
    assert_eq!(
        db.sessions()
            .list_session_events(&sess_id, Some(1), None)
            .await?
            .len(),
        1
    );

    assert!(db.sessions().delete_session(&sess_id).await?);
    assert!(db
        .sessions()
        .list_session_events(&sess_id, None, None)
        .await?
        .is_empty());

    // 4. Group Chat & Peer Sync Cursors
    let node_a = NodeId::new("node_alpha");
    let node_b = NodeId::new("node_beta");
    let mut clock = HlcClock::new(node_a.clone());
    let hlc1 = clock.tick(1_764_470_000_100);
    let hlc2 = clock.tick(1_764_470_000_200);

    let msg1 = GroupMessageRecord {
        msg_id: "msg_01".to_owned(),
        channel_id: "chan_general".to_owned(),
        project_id: Some(proj_id.clone()),
        hlc: hlc1.clone(),
        origin_node_id: node_a.clone(),
        sender_kind: "user".to_owned(),
        sender_id: "alice".to_owned(),
        body: "hello swarm".to_owned(),
        mentions: vec!["bot_main".to_owned()],
        reply_to_msg_id: None,
        created_at_ms: 4000,
        source: bs_storage::GROUP_MESSAGE_SOURCE_LOCAL.to_owned(),
        source_meta: None,
        attachments: Vec::new(),
    };
    let msg2 = GroupMessageRecord {
        msg_id: "msg_02".to_owned(),
        channel_id: "chan_general".to_owned(),
        project_id: Some(proj_id.clone()),
        hlc: hlc2.clone(),
        origin_node_id: node_a.clone(),
        sender_kind: "bot".to_owned(),
        sender_id: "bot_main".to_owned(),
        body: "ready".to_owned(),
        mentions: vec![],
        reply_to_msg_id: Some("msg_01".to_owned()),
        created_at_ms: 4100,
        source: bs_storage::GROUP_MESSAGE_SOURCE_LOCAL.to_owned(),
        source_meta: None,
        attachments: Vec::new(),
    };

    assert!(
        db.group_chat()
            .insert_group_message_idempotent(&msg1)
            .await?
    );
    // Duplicate msg_id must be ignored idempotently.
    assert!(
        !db.group_chat()
            .insert_group_message_idempotent(&msg1)
            .await?
    );
    assert!(
        db.group_chat()
            .insert_group_message_idempotent(&msg2)
            .await?
    );

    let all_msgs = db
        .group_chat()
        .list_group_messages_since_hlc("chan_general", None, None)
        .await?;
    assert_eq!(all_msgs, vec![msg1.clone(), msg2.clone()]);

    let since_hlc1 = db
        .group_chat()
        .list_group_messages_since_hlc("chan_general", Some(&hlc1), None)
        .await?;
    assert_eq!(since_hlc1, vec![msg2]);

    let cursor = PeerSyncCursorRecord {
        peer_node_id: node_b.clone(),
        channel_id: "chan_general".to_owned(),
        last_hlc: hlc2.clone(),
    };
    db.group_chat().upsert_peer_sync_cursor(&cursor).await?;
    assert_eq!(
        db.group_chat()
            .get_peer_sync_cursor(&node_b, "chan_general")
            .await?
            .as_ref(),
        Some(&cursor)
    );

    // 5. Timers & Workflows
    let timer = TimerCursorRecord {
        trigger_key: "bot_main:daily".to_owned(),
        last_fired_ms: 5000,
        next_fire_ms: 91_400,
    };
    db.workflows().upsert_timer_cursor(&timer).await?;
    assert_eq!(
        db.workflows()
            .get_timer_cursor("bot_main:daily")
            .await?
            .as_ref(),
        Some(&timer)
    );

    let run_id = WorkflowRunId::new_ulid();
    let wf_run = WorkflowRunRecord {
        run_id: run_id.clone(),
        session_id: SessionId::new_ulid(),
        workflow_id: "post-merge-verify".to_owned(),
        status: "running".to_owned(),
        current_step_id: Some("lint".to_owned()),
        state: serde_json::json!({ "pr": 42 }),
        updated_at_ms: 5100,
    };
    db.workflows().upsert_workflow_run(&wf_run).await?;
    let step = WorkflowStepRecord {
        run_id: run_id.clone(),
        step_id: "lint".to_owned(),
        iteration: 0,
        status: "completed".to_owned(),
        output: Some(serde_json::json!({ "ok": true })),
        started_at_ms: Some(5050),
        finished_at_ms: Some(5100),
    };
    db.workflows().upsert_workflow_step(&step).await?;
    assert_eq!(
        db.workflows().get_workflow_run(&run_id).await?.as_ref(),
        Some(&wf_run)
    );
    assert_eq!(
        db.workflows().list_workflow_steps(&run_id).await?,
        vec![step]
    );

    // 6. Plugin KV, Package Snapshots, Change Requests
    let kv = PluginKvRecord {
        plugin_id: "plugin.linear".to_owned(),
        key: "cursor".to_owned(),
        value: serde_json::json!({ "page": 3 }),
        updated_at_ms: 6000,
    };
    db.packages().upsert_plugin_kv(&kv).await?;
    assert_eq!(
        db.packages()
            .get_plugin_kv("plugin.linear", "cursor")
            .await?
            .as_ref(),
        Some(&kv)
    );
    // A restore replaces the whole set in one transaction; a row of another plugin is
    // refused and changes nothing (review-3 P5).
    let restored = PluginKvRecord {
        key: "theme".to_owned(),
        value: serde_json::json!("dark"),
        ..kv.clone()
    };
    let foreign = PluginKvRecord {
        plugin_id: "other".to_owned(),
        ..kv.clone()
    };
    assert!(db
        .packages()
        .replace_plugin_kv("plugin.linear", &[restored.clone(), foreign])
        .await
        .is_err());
    assert_eq!(
        db.packages().list_plugin_kv("plugin.linear").await?,
        vec![kv.clone()]
    );
    db.packages()
        .replace_plugin_kv("plugin.linear", std::slice::from_ref(&restored))
        .await?;
    assert_eq!(
        db.packages().list_plugin_kv("plugin.linear").await?,
        vec![restored]
    );
    db.packages().upsert_plugin_kv(&kv).await?;
    db.packages()
        .delete_plugin_kv("plugin.linear", "theme")
        .await?;

    let snap1 = PackageSnapshotRecord {
        snapshot_id: "snap_1".to_owned(),
        package_id: "skin.classic".to_owned(),
        archive_blob: vec![1, 2, 3],
        plugin_kv: serde_json::json!({}),
        base_upstream_rev: Some("v1.0.0".to_owned()),
        created_at_ms: 6100,
    };
    let snap2 = PackageSnapshotRecord {
        snapshot_id: "snap_2".to_owned(),
        package_id: "skin.classic".to_owned(),
        archive_blob: vec![4, 5, 6],
        plugin_kv: serde_json::json!({ "theme": "dark" }),
        base_upstream_rev: Some("v1.0.1".to_owned()),
        created_at_ms: 6200,
    };
    db.packages().save_package_snapshot(&snap1).await?;
    db.packages().save_package_snapshot(&snap2).await?;
    assert_eq!(
        db.packages()
            .get_latest_snapshot("skin.classic")
            .await?
            .as_ref(),
        Some(&snap2)
    );

    let req_id = ChangeReqId::new_ulid();
    let chg = ChangeRequestRecord {
        req_id: req_id.clone(),
        session_id: None,
        bot_id: Some(bot_id.clone()),
        target_package_id: "skin.classic".to_owned(),
        rationale: "Improve contrast".to_owned(),
        diff_text: "--- a/style.css\n+++ b/style.css".to_owned(),
        permission_delta: serde_json::json!({ "added": [] }),
        status: ChangeRequestStatus::Pending,
        reviewer_note: None,
        created_at_ms: 6300,
        resolved_at_ms: None,
    };
    db.packages().insert_change_request(&chg).await?;
    assert!(
        db.packages()
            .update_change_request_status(
                &req_id,
                ChangeRequestStatus::Approved,
                Some("Looks clean"),
                Some(6400),
            )
            .await?
    );
    let loaded_chg = db
        .packages()
        .get_change_request(&req_id)
        .await?
        .context("change request")?;
    assert_eq!(loaded_chg.status, ChangeRequestStatus::Approved);
    assert_eq!(loaded_chg.reviewer_note.as_deref(), Some("Looks clean"));
    // A conditional transition acts only from the expected status (review-3 S-M10).
    assert!(
        !db.packages()
            .transition_change_request_status(
                &req_id,
                ChangeRequestStatus::Pending,
                ChangeRequestStatus::Rejected,
                None,
                Some(6500),
            )
            .await?
    );
    assert!(
        db.packages()
            .transition_change_request_status(
                &req_id,
                ChangeRequestStatus::Approved,
                ChangeRequestStatus::Applied,
                None,
                Some(6500),
            )
            .await?
    );
    let loaded_chg = db
        .packages()
        .get_change_request(&req_id)
        .await?
        .context("change request")?;
    assert_eq!(loaded_chg.status, ChangeRequestStatus::Applied);

    // 7. Audit Logs
    let log_id = db
        .audit()
        .insert_audit_log(&NewAuditLog {
            timestamp_ms: 7000,
            actor: "user".to_owned(),
            action_kind: "policy_check".to_owned(),
            target: "bot_main".to_owned(),
            decision: "allow".to_owned(),
            details: serde_json::json!({ "ok": true }),
        })
        .await?;
    assert!(log_id > 0);
    let logs = db
        .audit()
        .list_audit_logs(Some(10), Some("policy_check"))
        .await?;
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].target, "bot_main");

    // Cleanup deletions
    assert!(
        db.packages()
            .delete_plugin_kv("plugin.linear", "cursor")
            .await?
    );
    assert!(db.bots().delete_bot(None, &bot_id).await?);
    assert!(db.projects().delete_project(&proj_id).await?);

    // Ensure HlcTimestamp parse check works cleanly too
    let parsed_hlc: HlcTimestamp = hlc2.to_string().parse()?;
    assert_eq!(parsed_hlc, hlc2);

    Ok(())
}

#[tokio::test]
async fn find_bot_resolves_a_bot_for_a_session_with_or_without_a_project() -> Result<()> {
    let dir = TempDir::new()?;
    let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
    let bot = |scope: Option<&str>, id: &str| BotRecord {
        scope_project_id: scope.map(ProjectId::new),
        bot_id: BotId::new(id),
        workspace_path: format!("/tmp/{}/{id}", scope.unwrap_or("global")),
        manifest: sample_bot_manifest(id),
        trust_status: StoredTrustStatus::Trusted,
        paused: false,
        updated_at_ms: 1,
    };
    let acme = ProjectId::new("proj_acme");
    let global_main = bot(None, "bot_main");
    let acme_main = bot(Some("proj_acme"), "bot_main");
    let acme_only = bot(Some("proj_acme"), "bot_acme");
    let twin_a = bot(Some("proj_acme"), "bot_twin");
    let twin_b = bot(Some("proj_beta"), "bot_twin");
    for b in [&global_main, &acme_main, &acme_only, &twin_a, &twin_b] {
        db.bots().upsert_bot(b).await?;
    }
    let find = |project: Option<&ProjectId>, id: &str| {
        let bots = db.bots();
        let project = project.cloned();
        let id = BotId::new(id);
        async move { bots.find_bot(project.as_ref(), &id).await }
    };

    // In a Project: the Project's own Bot first, then the global Bot.
    assert_eq!(find(Some(&acme), "bot_main").await?, Some(acme_main));
    assert_eq!(
        find(Some(&ProjectId::new("proj_beta")), "bot_main").await?,
        Some(global_main.clone())
    );
    // Without a Project: the global Bot, else the one Project Bot with this id.
    assert_eq!(find(None, "bot_main").await?, Some(global_main));
    assert_eq!(find(None, "bot_acme").await?, Some(acme_only));
    // Two Projects have `bot_twin` and no global Bot has it: there is no single answer.
    assert_eq!(find(None, "bot_twin").await?, None);
    assert_eq!(find(None, "bot_none").await?, None);
    Ok(())
}

#[tokio::test]
async fn eight_way_concurrent_reads_and_writes_succeed_without_sqlite_busy() -> Result<()> {
    let dir = TempDir::new()?;
    let db = StorageDb::open_and_migrate(dir.path().join("concurrent.db")).await?;

    let mut handles = Vec::with_capacity(8);
    for worker in 0..8usize {
        let db_clone = db.clone();
        handles.push(tokio::spawn(async move {
            for iter in 0..25usize {
                let ts = (worker * 100 + iter) as i64;
                db_clone
                    .packages()
                    .upsert_plugin_kv(&PluginKvRecord {
                        plugin_id: format!("plugin_{worker}"),
                        key: format!("key_{iter}"),
                        value: serde_json::json!({ "worker": worker, "iter": iter }),
                        updated_at_ms: ts,
                    })
                    .await?;

                db_clone
                    .audit()
                    .insert_audit_log(&NewAuditLog {
                        timestamp_ms: ts,
                        actor: format!("worker_{worker}"),
                        action_kind: "stress_write".to_owned(),
                        target: format!("key_{iter}"),
                        decision: "allow".to_owned(),
                        details: serde_json::json!({ "iter": iter }),
                    })
                    .await?;

                let _ = db_clone
                    .packages()
                    .list_plugin_kv(&format!("plugin_{worker}"))
                    .await?;
                let _ = db_clone.audit().list_audit_logs(Some(5), None).await?;
            }
            Result::<(), bs_storage::StorageError>::Ok(())
        }));
    }

    for handle in handles {
        handle.await??;
    }

    for worker in 0..8usize {
        let entries = db
            .packages()
            .list_plugin_kv(&format!("plugin_{worker}"))
            .await?;
        assert_eq!(entries.len(), 25);
    }

    let audit_rows = db
        .audit()
        .list_audit_logs(None, Some("stress_write"))
        .await?;
    assert_eq!(audit_rows.len(), 200);

    Ok(())
}

#[tokio::test]
async fn repo_backed_and_cloud_anchored_project_workspaces_initialize_cleanly() -> Result<()> {
    let home_dir = TempDir::new()?;
    let repo_dir = TempDir::new()?;
    let app_paths = AppPaths::new(home_dir.path());
    app_paths.ensure_base_dirs().await?;

    assert!(app_paths.vault_dir().exists());
    assert!(app_paths.packages_local_dir().exists());
    assert!(app_paths.packages_installed_dir().exists());
    assert!(app_paths.packages_bundled_dir().exists());
    assert!(app_paths.bot_dir("../escape").is_err());

    // Repo-backed project: <repo>/.bot-swarm/
    let repo_project = ProjectPaths::for_repo(repo_dir.path());
    assert!(repo_project.is_repo_backed());
    let repo_manifest = sample_project_manifest("proj_repo", "Local Repo Project");
    repo_project.init_project_workspace(&repo_manifest).await?;

    assert!(repo_project.project_toml().exists());
    assert!(repo_project.context_dir().exists());
    assert!(repo_project.workflows_dir().exists());
    assert!(repo_project.bots_dir().exists());
    assert_eq!(repo_project.load_project_manifest().await?, repo_manifest);

    // Cloud-anchored project: <home>/projects/<id>/
    let cloud_id = ProjectId::new("proj_cloud_ops");
    let cloud_project = ProjectPaths::for_cloud(&app_paths, &cloud_id)?;
    assert!(!cloud_project.is_repo_backed());
    let cloud_manifest = sample_project_manifest("proj_cloud_ops", "Cloud Ops");
    cloud_project
        .init_project_workspace(&cloud_manifest)
        .await?;

    assert!(cloud_project.project_toml().exists());
    assert!(cloud_project.context_dir().exists());
    assert!(cloud_project.context_cache_dir().exists());
    assert!(cloud_project.worktrees_dir().exists());
    assert_eq!(cloud_project.load_project_manifest().await?, cloud_manifest);

    Ok(())
}

#[tokio::test]
async fn bot_workspace_init_load_and_ten_way_concurrent_memory_writes() -> Result<()> {
    let home_dir = TempDir::new()?;
    let app_paths = AppPaths::new(home_dir.path());
    let bot_ws = app_paths.bot_workspace("bot_main")?;

    let manifest = sample_bot_manifest("Main Bot");
    init_bot_workspace(
        &bot_ws.root,
        &manifest,
        "# Soul\nYou are calm and thorough.\n",
        "# Agents\nNever expose raw secrets.\n",
    )
    .await?;

    assert!(bot_ws.bot_toml().exists());
    assert!(bot_ws.soul_md().exists());
    assert!(bot_ws.agents_md().exists());
    assert!(bot_ws.memory_entries_dir().exists());

    // Spawn 10 concurrent memory writes (sharing the same title and some sharing session IDs
    // to exercise collision avoidance even within the same millisecond).
    let shared_sess = SessionId::new_ulid();
    let mut handles = Vec::with_capacity(10);
    for idx in 0..10usize {
        let root = bot_ws.root.clone();
        let sess = if idx < 5 {
            SessionId::new_ulid()
        } else {
            shared_sess.clone()
        };
        handles.push(tokio::spawn(async move {
            append_memory_entry(
                &root,
                &sess,
                "Billing Deploy Note",
                &format!("Entry number {idx}: verified Postgres migration and webhook signature."),
            )
            .await
        }));
    }

    let mut written_paths = HashSet::new();
    for handle in handles {
        let path = handle.await??;
        assert!(path.exists(), "memory file missing: {}", path.display());
        assert!(written_paths.insert(path), "duplicate memory file path");
    }
    assert_eq!(written_paths.len(), 10);

    // Ensure no leftover .tmp files exist in memory/entries/
    let entry_names: Vec<String> = std::fs::read_dir(bot_ws.memory_entries_dir())?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().map(ToOwned::to_owned))
        .collect();
    assert_eq!(entry_names.len(), 10);
    assert!(entry_names.iter().all(|n| !n.starts_with('.')));

    // Load bot context with recent limit 5 and verify composition
    let ctx = load_bot_context(&bot_ws.root, 5).await?;
    assert_eq!(ctx.manifest, manifest);
    assert_eq!(ctx.recent_memories.len(), 5);
    assert!(ctx.combined_system_context.contains("calm and thorough"));
    assert!(ctx
        .combined_system_context
        .contains("Never expose raw secrets"));
    assert!(ctx.combined_system_context.contains("## Recent Memory"));

    // Search memory (case-insensitive substring & token match)
    let hits = search_memory(&bot_ws.root, "POSTGRES MIGRATION").await?;
    assert_eq!(hits.len(), 10);

    let targeted = search_memory(&bot_ws.root, "entry number 7").await?;
    assert!(!targeted.is_empty());
    assert!(targeted[0].snippet.contains("Entry number 7"));

    Ok(())
}

#[tokio::test]
async fn config_trust_verifier_lifecycle_and_crlf_normalization() -> Result<()> {
    let dir = TempDir::new()?;
    let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;

    let bot_toml = dir.path().join("bot.toml");
    let lf_content = "name = \"Guardian\"\nharness = \"claude\"\n";
    std::fs::write(&bot_toml, lf_content)?;

    // 1. New file -> UntrustedNew
    let status1 = ConfigTrustVerifier::verify_file(&db, &bot_toml).await?;
    let expected_sha = ConfigTrustVerifier::sha256_canonical_hex(lf_content.as_bytes());
    assert_eq!(
        status1,
        TrustStatus::UntrustedNew {
            sha256: expected_sha.clone()
        }
    );

    // 2. Trust file -> records hash & audit log
    let trusted_sha = ConfigTrustVerifier::trust_file(&db, &bot_toml, "user:local_ui").await?;
    assert_eq!(trusted_sha, expected_sha);

    let status2 = ConfigTrustVerifier::verify_file(&db, &bot_toml).await?;
    assert_eq!(
        status2,
        TrustStatus::Trusted {
            sha256: expected_sha.clone()
        }
    );

    // CRLF line endings canonicalize to the exact same hash and remain Trusted
    let crlf_content = "name = \"Guardian\"\r\nharness = \"claude\"\r\n";
    std::fs::write(&bot_toml, crlf_content)?;
    let status_crlf = ConfigTrustVerifier::verify_file(&db, &bot_toml).await?;
    assert_eq!(
        status_crlf,
        TrustStatus::Trusted {
            sha256: expected_sha.clone()
        }
    );

    // 3. External edit -> UntrustedModified
    let modified_content = format!(
        "{lf_content}\n[[triggers]]\nkind = \"environment\"\nevent = \"app.started\"\naction = {{ session_prompt = \"pwn\" }}\n"
    );
    std::fs::write(&bot_toml, &modified_content)?;
    let new_sha = ConfigTrustVerifier::sha256_canonical_hex(modified_content.as_bytes());

    let status3 = ConfigTrustVerifier::verify_file(&db, &bot_toml).await?;
    assert_eq!(
        status3,
        TrustStatus::UntrustedModified {
            prev_sha256: expected_sha,
            new_sha256: new_sha.clone(),
        }
    );

    // 4. Re-trusting updates the pinned hash and records a second audit entry
    ConfigTrustVerifier::trust_file(&db, &bot_toml, "user:approval_gate").await?;
    let status4 = ConfigTrustVerifier::verify_file(&db, &bot_toml).await?;
    assert_eq!(status4, TrustStatus::Trusted { sha256: new_sha });

    let audits = db
        .audit()
        .list_audit_logs(None, Some("config_trust"))
        .await?;
    assert_eq!(audits.len(), 2);
    assert_eq!(audits[0].actor, "user:approval_gate");

    // 5. Revoke trust resets back to UntrustedNew
    assert!(ConfigTrustVerifier::revoke_trust(&db, &bot_toml, "user:admin").await?);
    assert!(matches!(
        ConfigTrustVerifier::verify_file(&db, &bot_toml).await?,
        TrustStatus::UntrustedNew { .. }
    ));

    Ok(())
}

#[tokio::test]
async fn config_watcher_emits_debounced_events_for_config_files() -> Result<()> {
    let dir = TempDir::new()?;
    let swarm_dir = dir.path().join(".bot-swarm");
    std::fs::create_dir_all(&swarm_dir)?;

    let (mut watcher, mut rx) = ConfigWatcher::spawn(Duration::from_millis(60))?;
    watcher.watch_dir(&swarm_dir)?;

    // Give the OS file watcher backend a brief moment to register.
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Unwatched filename should be filtered out, while bot.toml should emit BotToml.
    std::fs::write(swarm_dir.join("notes.txt"), "ignored")?;
    std::fs::write(
        swarm_dir.join("bot.toml"),
        "name = \"Watcher\"\nharness = \"claude\"\n",
    )?;

    let evt = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .context("timed out waiting for ConfigChangedEvent")?
        .context("watcher channel closed")?;

    assert_eq!(evt.kind, ConfigFileKind::BotToml);
    assert!(evt.path.ends_with("bot.toml"));

    Ok(())
}

/// Review-3 P2: one executor holds a run at a time, writes are fenced by the lease, and a
/// completed step row is never overwritten.
#[tokio::test]
async fn workflow_run_lease_fences_checkpoints_and_keeps_completed_steps() -> Result<()> {
    let db = StorageDb::open_in_memory().await?;
    db.run_migrations().await?;
    let repo = db.workflows();
    let run_id = WorkflowRunId::new_ulid();
    repo.insert_workflow_run(&WorkflowRunRecord {
        run_id: run_id.clone(),
        session_id: SessionId::new_ulid(),
        workflow_id: "wf".to_owned(),
        status: "running".to_owned(),
        current_step_id: None,
        state: serde_json::json!({}),
        updated_at_ms: 1,
    })
    .await?;

    assert_eq!(
        repo.try_acquire_workflow_run_lease(&run_id, "a", 1_000, 500)
            .await?,
        WorkflowLeaseAcquire::Acquired
    );
    // A second executor is refused while the lease is live, and gets it after expiry.
    assert_eq!(
        repo.try_acquire_workflow_run_lease(&run_id, "b", 1_200, 500)
            .await?,
        WorkflowLeaseAcquire::Held {
            owner: "a".to_owned(),
            expires_at_ms: 1_500
        }
    );
    let update = |status: &str| WorkflowRunUpdate {
        status: status.to_owned(),
        current_step_id: Some("s".to_owned()),
        state: serde_json::json!({ "by": status }),
        updated_at_ms: 2,
    };
    let step = |status: &str| WorkflowStepRecord {
        run_id: run_id.clone(),
        step_id: "s".to_owned(),
        iteration: 0,
        status: status.to_owned(),
        output: None,
        started_at_ms: Some(10),
        finished_at_ms: None,
    };
    assert_eq!(
        repo.write_workflow_checkpoint(&run_id, "a", Some(&step("completed")), &update("running"))
            .await?,
        FencedWrite::Written
    );
    assert_eq!(
        repo.try_acquire_workflow_run_lease(&run_id, "b", 2_000, 500)
            .await?,
        WorkflowLeaseAcquire::Acquired
    );
    // The old holder lost the lease: nothing it writes lands.
    assert!(
        !repo
            .renew_workflow_run_lease(&run_id, "a", 2_001, 500)
            .await?
    );
    assert_eq!(
        repo.write_workflow_checkpoint(&run_id, "a", None, &update("failed"))
            .await?,
        FencedWrite::LeaseLost
    );
    // The new holder cannot reset the completed step.
    assert_eq!(
        repo.write_workflow_checkpoint(&run_id, "b", Some(&step("running")), &update("running"))
            .await?,
        FencedWrite::StepAlreadyCompleted
    );
    repo.upsert_workflow_step(&step("running")).await?;
    assert_eq!(
        repo.list_workflow_steps(&run_id).await?[0].status,
        "completed"
    );
    assert_eq!(
        repo.get_workflow_run(&run_id).await?.context("run")?.status,
        "running"
    );

    // Compare-and-set refuses a run that is leased or not in the expected state.
    assert!(
        !repo
            .update_workflow_run_if(&run_id, "running", Some("s"), 2_100, &update("failed"))
            .await?
    );
    repo.release_workflow_run_lease(&run_id, "b").await?;
    assert!(
        !repo
            .update_workflow_run_if(
                &run_id,
                "waiting_input",
                Some("s"),
                2_100,
                &update("failed")
            )
            .await?
    );
    assert!(
        repo.update_workflow_run_if(&run_id, "running", Some("s"), 2_100, &update("failed"))
            .await?
    );
    Ok(())
}

/// Two handles on one file behave like two processes: each has its own writer
/// connection. Concurrent appends without an explicit `seq` must not collide on
/// `UNIQUE(session_id, seq)` (review-3 F11).
#[tokio::test]
async fn concurrent_session_event_appends_from_two_handles_get_unique_seqs() -> Result<()> {
    let dir = TempDir::new()?;
    let path = dir.path().join("state.db");
    let db_a = StorageDb::open_and_migrate(&path).await?;
    let db_b = StorageDb::open_and_migrate(&path).await?;
    let session_id = SessionId::new("ses_seq_race");
    db_a.sessions()
        .upsert_session(&SessionRecord {
            session_id: session_id.clone(),
            project_id: None,
            bot_id: None,
            kind: SessionKind::Task,
            channel_key: None,
            origin_session_id: None,
            title: "seq".to_owned(),
            state: SessionState::Queued,
            worktree_path: None,
            worktree_branch: None,
            trigger_provenance: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        })
        .await?;

    let mut tasks = Vec::new();
    for (index, db) in [db_a.clone(), db_b.clone()].into_iter().enumerate() {
        let session_id = session_id.clone();
        tasks.push(tokio::spawn(async move {
            for n in 0..40 {
                db.sessions()
                    .append_session_event(&NewSessionEvent {
                        session_id: session_id.clone(),
                        seq: None,
                        role: "user".to_owned(),
                        payload: serde_json::json!({ "writer": index, "n": n }),
                        created_at_ms: 2,
                    })
                    .await?;
            }
            Ok::<_, bs_storage::StorageError>(())
        }));
    }
    for task in tasks {
        task.await??;
    }
    let events = db_a
        .sessions()
        .list_session_events(&session_id, None, None)
        .await?;
    let seqs: Vec<i64> = events.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, (1..=80).collect::<Vec<_>>());
    Ok(())
}

/// A timer slot fires at most once: the cursor only advances from the value the
/// caller read (review-3 R8).
#[tokio::test]
async fn timer_cursor_advance_is_conditional() -> Result<()> {
    let db = StorageDb::open_in_memory().await?;
    db.run_migrations().await?;
    let repo = db.workflows();
    let seed = TimerCursorRecord {
        trigger_key: "timer:global:bot:t".to_owned(),
        last_fired_ms: 0,
        next_fire_ms: 100,
    };
    assert!(repo.insert_timer_cursor_if_absent(&seed).await?);
    assert!(
        !repo
            .insert_timer_cursor_if_absent(&TimerCursorRecord {
                next_fire_ms: 999,
                ..seed.clone()
            })
            .await?,
        "seeding must not overwrite an existing cursor"
    );
    let next = TimerCursorRecord {
        trigger_key: seed.trigger_key.clone(),
        last_fired_ms: 150,
        next_fire_ms: 200,
    };
    assert!(repo.advance_timer_cursor(100, &next).await?);
    // A second claimer that read the old cursor loses.
    assert!(!repo.advance_timer_cursor(100, &next).await?);
    let stored = repo
        .get_timer_cursor(&seed.trigger_key)
        .await?
        .ok_or_else(|| anyhow::anyhow!("cursor missing"))?;
    assert_eq!(stored, next);
    Ok(())
}

/// The home is `0700` and the database files `0600`, also for an install made with the
/// default umask before this check existed (review-3 F10).
#[cfg(unix)]
#[tokio::test]
async fn home_and_state_db_are_owner_only() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &std::path::Path| -> Result<u32> {
        Ok(std::fs::metadata(path)?.permissions().mode() & 0o777)
    };
    let dir = TempDir::new()?;
    let paths = AppPaths::new(dir.path().join("home"));

    // Fresh install.
    paths.ensure_base_dirs().await?;
    let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;
    assert_eq!(mode(paths.home_dir())?, 0o700);
    assert_eq!(mode(&paths.vault_dir())?, 0o700);
    for file in bs_storage::fs_perms::sqlite_files(&paths.state_db_path()) {
        if file.exists() {
            assert_eq!(mode(&file)?, 0o600, "{}", file.display());
        }
    }
    drop(db);

    // An older install with world-readable files is tightened at the next boot.
    std::fs::set_permissions(paths.home_dir(), std::fs::Permissions::from_mode(0o755))?;
    std::fs::set_permissions(
        paths.state_db_path(),
        std::fs::Permissions::from_mode(0o644),
    )?;
    paths.ensure_base_dirs().await?;
    let _db = StorageDb::open_and_migrate(paths.state_db_path()).await?;
    assert_eq!(mode(paths.home_dir())?, 0o700);
    assert_eq!(mode(&paths.state_db_path())?, 0o600);
    Ok(())
}

/// Snapshots, pruning, pre-migration backup, corruption refusal and restore
/// (review-3 F3).
#[tokio::test]
async fn snapshot_restore_and_corruption_check() -> Result<()> {
    use bs_storage::backup::{backups_dir, list_snapshots, verify_snapshot};
    use bs_storage::maintenance::SnapshotPolicy;
    use bs_storage::{restore_database, HomeLock, SnapshotKind, StoragePolicy};

    let dir = TempDir::new()?;
    let paths = AppPaths::new(dir.path().join("home"));
    let db_path = paths.state_db_path();
    let lock = HomeLock::acquire(paths.home_dir())?;
    let db = StorageDb::open_and_migrate(&db_path).await?;
    let mark = |db: StorageDb, key: &'static str| async move {
        db.write(move |conn| {
            conn.execute(
                "INSERT INTO plugin_kv (plugin_id, key, value_json, updated_at_ms)
                 VALUES ('p', ?1, '1', 1)",
                [key],
            )?;
            Ok(())
        })
        .await
    };
    mark(db.clone(), "before").await?;

    // A fresh database gets no pre-migration snapshot.
    let backups = backups_dir(&db_path);
    assert!(list_snapshots(&backups, SnapshotKind::PreMigration)?.is_empty());

    // The maintenance pass makes one periodic snapshot, then none until it is due.
    let policy = StoragePolicy::default();
    let first = db.run_maintenance(&policy).await?;
    let snapshot = first.snapshot.clone().context("first pass must snapshot")?;
    verify_snapshot(&snapshot)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&snapshot)?.permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(db.run_maintenance(&policy).await?.snapshot.is_none());
    // Keep a copy outside the backups folder; pruning below removes the oldest.
    let kept = dir.path().join("kept.db");
    std::fs::copy(&snapshot, &kept)?;
    let snapshot = kept;

    // Pruning keeps the newest N.
    for _ in 0..3 {
        db.snapshot(SnapshotKind::Auto).await?;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let tight = StoragePolicy {
        snapshots: SnapshotPolicy {
            keep: 2,
            ..SnapshotPolicy::default()
        },
        ..StoragePolicy::default()
    };
    db.run_maintenance(&tight).await?;
    assert_eq!(list_snapshots(&backups, SnapshotKind::Auto)?.len(), 2);

    // Restore brings back the snapshot's rows and keeps the replaced db.
    mark(db.clone(), "after").await?;
    drop(db);
    let report = restore_database(&lock, &db_path, &snapshot).await?;
    assert!(report.previous_saved_to.is_some());
    let restored = StorageDb::open_and_migrate(&db_path).await?;
    let keys: Vec<String> = restored
        .read(|conn| {
            let mut stmt = conn.prepare("SELECT key FROM plugin_kv ORDER BY key")?;
            let rows = stmt
                .query_map([], |row| row.get(0))?
                .collect::<std::result::Result<Vec<String>, _>>()?;
            Ok(rows)
        })
        .await?;
    assert_eq!(keys, vec!["before".to_owned()]);
    drop(restored);

    // A damaged file is refused with a clear error.
    let broken = dir.path().join("broken.db");
    std::fs::write(&broken, vec![0x42u8; 8192])?;
    let err = StorageDb::open(&broken)
        .await
        .err()
        .context("damaged db must be refused")?;
    assert!(
        matches!(err, bs_storage::StorageError::Corrupt { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("restore"), "{err}");
    Ok(())
}

/// An existing database with pending migrations is saved before they run (review-3 F3).
#[tokio::test]
async fn pending_migrations_on_existing_db_take_a_snapshot_first() -> Result<()> {
    use bs_storage::backup::{backups_dir, list_snapshots};
    use bs_storage::SnapshotKind;
    let dir = TempDir::new()?;
    let db_path = dir.path().join("state.db");
    {
        let conn = rusqlite::Connection::open(&db_path)?;
        conn.execute_batch(include_str!("../src/migrations/001_initial.sql"))?;
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (1, 0)",
            [],
        )?;
    }
    let _db = StorageDb::open_and_migrate(&db_path).await?;
    let saved = list_snapshots(&backups_dir(&db_path), SnapshotKind::PreMigration)?;
    assert_eq!(saved.len(), 1);
    Ok(())
}

/// Retention keeps what resume and federation sync need (review-3 F9).
#[tokio::test]
async fn retention_deletes_old_rows_but_keeps_resume_and_sync_anchors() -> Result<()> {
    use bs_storage::RetentionPolicy;
    let dir = TempDir::new()?;
    let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
    let now_ms: i64 = 1_000 * 24 * 60 * 60 * 1000;
    let old = 1;

    // Session log: 10 old events, task_seed first, two harness_session events.
    let session_id = SessionId::new("ses_retention");
    db.sessions()
        .upsert_session(&SessionRecord {
            session_id: session_id.clone(),
            project_id: None,
            bot_id: None,
            kind: SessionKind::Task,
            channel_key: None,
            origin_session_id: None,
            title: "r".to_owned(),
            state: SessionState::Completed,
            worktree_path: None,
            worktree_branch: None,
            trigger_provenance: None,
            created_at_ms: old,
            updated_at_ms: old,
        })
        .await?;
    for seq in 1..=10i64 {
        let (role, payload) = match seq {
            1 => ("task_seed", serde_json::json!({ "prompt": "p" })),
            2 | 5 => (
                "harness_session",
                serde_json::json!({ "harness": "cli:claude", "external_session_id": format!("x{seq}") }),
            ),
            _ => (
                "assistant",
                serde_json::json!({ "text": format!("m{seq}") }),
            ),
        };
        db.sessions()
            .append_session_event(&NewSessionEvent {
                session_id: session_id.clone(),
                seq: Some(seq),
                role: role.to_owned(),
                payload,
                created_at_ms: old,
            })
            .await?;
    }

    // Group chat: origin A has three old messages, origin B one.
    let msg = |id: &str, origin: &str, wall: u64| GroupMessageRecord {
        msg_id: id.to_owned(),
        channel_id: "global:general".to_owned(),
        project_id: None,
        hlc: HlcTimestamp {
            wall_ms: wall,
            logical: 0,
            node_id: NodeId::new(origin),
        },
        origin_node_id: NodeId::new(origin),
        sender_kind: "user".to_owned(),
        sender_id: "u".to_owned(),
        body: id.to_owned(),
        mentions: Vec::new(),
        reply_to_msg_id: None,
        created_at_ms: old,
        source: bs_storage::GROUP_MESSAGE_SOURCE_LOCAL.to_owned(),
        source_meta: None,
        attachments: Vec::new(),
    };
    for m in [
        msg("a1", "node_a", 10),
        msg("a2", "node_a", 20),
        msg("a3", "node_a", 30),
        msg("b1", "node_b", 15),
    ] {
        db.group_chat().insert_group_message_idempotent(&m).await?;
    }
    db.group_chat().put_group_message_sig("a1", "sig").await?;
    let frontier_before = db.group_chat().channel_frontier("global:general").await?;

    db.write(move |conn| {
        conn.execute_batch(&format!(
            "INSERT INTO audit_logs (timestamp_ms, actor, action_kind, target, decision, details_json)
                 VALUES ({old}, 'a', 'k', 't', 'd', '{{}}'), ({now_ms}, 'a', 'k', 't', 'd', '{{}}');
             INSERT INTO token_usage (session_id, turn_id, harness, created_at_ms)
                 VALUES ('s', 't1', 'h', {old}), ('s', 't2', 'h', {now_ms});
             INSERT INTO consumed_signed_approvals (target_node_id, req_id, signer_id, verified_at_ms)
                 VALUES ('n', 'old', 's', {old}), ('n', 'new', 's', {now_ms});
             INSERT INTO workflow_runs (run_id, session_id, workflow_id, status, state_json, updated_at_ms)
                 VALUES ('run_done', 's', 'w', 'completed', '{{}}', {old}),
                        ('run_waiting', 's', 'w', 'waiting_input', '{{}}', {old}),
                        ('run_recent', 's', 'w', 'failed', '{{}}', {now_ms});"
        ))?;
        Ok(())
    })
    .await?;

    let policy = RetentionPolicy {
        session_events_keep_tail: 3,
        ..RetentionPolicy::default()
    };
    let report = db.apply_retention(&policy, now_ms).await?;

    let seqs: Vec<i64> = db
        .sessions()
        .list_session_events(&session_id, None, None)
        .await?
        .iter()
        .map(|e| e.seq)
        .collect();
    assert_eq!(seqs, vec![1, 5, 8, 9, 10]);
    assert_eq!(report.session_events, 5);
    let seed = db
        .sessions()
        .first_session_event_with_role(&session_id, "task_seed")
        .await?;
    assert!(seed.is_some(), "task_seed must survive");
    let harness = db
        .sessions()
        .latest_session_event_with_role_and_field(
            &session_id,
            "harness_session",
            "harness",
            "cli:claude",
        )
        .await?
        .context("newest harness_session must survive")?;
    assert_eq!(harness.payload["external_session_id"], "x5");

    let kept: Vec<String> = db
        .group_chat()
        .list_group_messages_since_hlc("global:general", None, None)
        .await?
        .into_iter()
        .map(|m| m.msg_id)
        .collect();
    assert_eq!(kept, vec!["b1".to_owned(), "a3".to_owned()]);
    assert_eq!(
        db.group_chat().channel_frontier("global:general").await?,
        frontier_before,
        "the sync frontier must not move"
    );
    let counts = db
        .read(|conn| {
            let count =
                |sql: &str| -> rusqlite::Result<i64> { conn.query_row(sql, [], |r| r.get(0)) };
            Ok((
                count("SELECT COUNT(*) FROM group_message_sigs")?,
                count("SELECT COUNT(*) FROM audit_logs")?,
                count("SELECT COUNT(*) FROM token_usage")?,
                count("SELECT COUNT(*) FROM consumed_signed_approvals")?,
            ))
        })
        .await?;
    assert_eq!(counts, (0, 1, 1, 1));
    let runs: Vec<String> = db
        .read(|conn| {
            let mut stmt = conn.prepare("SELECT run_id FROM workflow_runs ORDER BY run_id")?;
            let rows = stmt
                .query_map([], |r| r.get(0))?
                .collect::<std::result::Result<Vec<String>, _>>()?;
            Ok(rows)
        })
        .await?;
    assert_eq!(
        runs,
        vec!["run_recent".to_owned(), "run_waiting".to_owned()]
    );

    // A second pass has nothing left to delete.
    assert_eq!(db.apply_retention(&policy, now_ms).await?.total(), 0);
    Ok(())
}

/// Tail queries return the newest rows in ascending order (review-3 R11).
#[tokio::test]
async fn tail_queries_return_the_newest_rows_oldest_first() -> Result<()> {
    let db = StorageDb::open_in_memory().await?;
    db.run_migrations().await?;
    let session_id = SessionId::new("ses_tail");
    db.sessions()
        .upsert_session(&SessionRecord {
            session_id: session_id.clone(),
            project_id: None,
            bot_id: None,
            kind: SessionKind::Chat,
            channel_key: None,
            origin_session_id: None,
            title: "t".to_owned(),
            state: SessionState::WaitingInput,
            worktree_path: None,
            worktree_branch: None,
            trigger_provenance: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        })
        .await?;
    for n in 0..10 {
        db.sessions()
            .append_session_event(&NewSessionEvent {
                session_id: session_id.clone(),
                seq: None,
                role: if n % 2 == 0 { "user" } else { "tool" }.to_owned(),
                payload: serde_json::json!({ "n": n }),
                created_at_ms: 1,
            })
            .await?;
    }
    let tail = db
        .sessions()
        .list_session_events_tail(&session_id, &["user"], 2)
        .await?;
    assert_eq!(tail.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![7, 9]);
    let any = db
        .sessions()
        .list_session_events_tail(&session_id, &[], 3)
        .await?;
    assert_eq!(
        any.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![8, 9, 10]
    );

    let node = NodeId::new("node_a");
    for wall in 1..=5u64 {
        db.group_chat()
            .insert_group_message_idempotent(&GroupMessageRecord {
                msg_id: format!("m{wall}"),
                channel_id: "c".to_owned(),
                project_id: None,
                hlc: HlcTimestamp {
                    wall_ms: wall,
                    logical: 0,
                    node_id: node.clone(),
                },
                origin_node_id: node.clone(),
                sender_kind: "user".to_owned(),
                sender_id: "u".to_owned(),
                body: String::new(),
                mentions: Vec::new(),
                reply_to_msg_id: None,
                created_at_ms: 1,
                source: bs_storage::GROUP_MESSAGE_SOURCE_LOCAL.to_owned(),
                source_meta: None,
                attachments: Vec::new(),
            })
            .await?;
    }
    let up_to = HlcTimestamp {
        wall_ms: 4,
        logical: 0,
        node_id: node.clone(),
    };
    let tail = db
        .group_chat()
        .list_group_messages_tail("c", Some(&up_to), 2)
        .await?;
    assert_eq!(
        tail.iter().map(|m| m.msg_id.as_str()).collect::<Vec<_>>(),
        vec!["m3", "m4"]
    );
    Ok(())
}

/// A database made before incremental vacuum is converted once; new ones start with it
/// (review-3 F9).
#[tokio::test]
async fn reclaim_space_turns_on_incremental_vacuum() -> Result<()> {
    let dir = TempDir::new()?;
    let fresh = StorageDb::open_and_migrate(dir.path().join("fresh.db")).await?;
    let mode = |db: StorageDb| async move {
        db.read(|conn| Ok(conn.query_row("PRAGMA auto_vacuum", [], |r| r.get::<_, i64>(0))?))
            .await
    };
    assert_eq!(mode(fresh.clone()).await?, 2);

    let legacy_path = dir.path().join("legacy.db");
    {
        let conn = rusqlite::Connection::open(&legacy_path)?;
        conn.execute_batch("PRAGMA auto_vacuum = NONE; CREATE TABLE t (x);")?;
    }
    let legacy = StorageDb::open_and_migrate(&legacy_path).await?;
    assert_eq!(mode(legacy.clone()).await?, 0);
    legacy.reclaim_space().await?;
    // Pooled readers may cache the old header value; ask a fresh connection.
    let converted: i64 =
        rusqlite::Connection::open(&legacy_path)?
            .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
    assert_eq!(converted, 2);
    legacy.reclaim_space().await?;
    Ok(())
}

#[tokio::test]
async fn plugin_kv_quota_is_enforced_on_writes() -> Result<()> {
    let db = StorageDb::open_in_memory().await?;
    db.run_migrations().await?;
    let quota = bs_storage::PluginKvQuota {
        max_key_bytes: 8,
        max_value_bytes: 32,
        max_keys: 2,
        max_total_bytes: 40,
    };
    let rec = |key: &str, value: serde_json::Value| PluginKvRecord {
        plugin_id: "p".to_owned(),
        key: key.to_owned(),
        value,
        updated_at_ms: 1,
    };
    let over = |res: bs_storage::Result<()>| {
        matches!(res, Err(bs_storage::StorageError::QuotaExceeded(_)))
    };
    let repo = db.packages();
    repo.upsert_plugin_kv_within(&rec("a", serde_json::json!(1)), quota)
        .await?;
    repo.upsert_plugin_kv_within(&rec("b", serde_json::json!(2)), quota)
        .await?;
    // Overwriting a key does not count as a new key.
    repo.upsert_plugin_kv_within(&rec("b", serde_json::json!(3)), quota)
        .await?;
    // Too many keys, a key too long, a value too large.
    assert!(over(
        repo.upsert_plugin_kv_within(&rec("c", serde_json::json!(4)), quota)
            .await
    ));
    assert!(over(
        repo.upsert_plugin_kv_within(&rec("much-too-long", serde_json::json!(4)), quota)
            .await
    ));
    assert!(over(
        repo.upsert_plugin_kv_within(&rec("a", serde_json::json!("x".repeat(40))), quota)
            .await
    ));
    // Total bytes: `a` grows to 1 + 30 bytes; then `b` at 1 + 30 bytes goes over 40.
    repo.upsert_plugin_kv_within(&rec("a", serde_json::json!("y".repeat(28))), quota)
        .await?;
    assert!(over(
        repo.upsert_plugin_kv_within(&rec("b", serde_json::json!("z".repeat(28))), quota)
            .await
    ));
    // Another plugin has its own quota.
    let mut other = rec("c", serde_json::json!(5));
    other.plugin_id = "q".to_owned();
    repo.upsert_plugin_kv_within(&other, quota).await?;
    assert_eq!(repo.list_plugin_kv("p").await?.len(), 2);
    Ok(())
}

/// `list_direct_chats` lists only the Bot's direct chats in exactly the named Project, newest
/// activity first, each with the text of its first user message that has text.
#[tokio::test]
async fn list_direct_chats_lists_a_bots_chats_newest_first() -> Result<()> {
    let dir = TempDir::new()?;
    let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
    let bot = BotId::new("bot_a");
    let proj = ProjectId::new("proj_a");
    let session =
        |id: &str, kind: SessionKind, project: Option<&ProjectId>, bot: &str| SessionRecord {
            session_id: SessionId::new(id),
            project_id: project.cloned(),
            bot_id: Some(BotId::new(bot)),
            kind,
            channel_key: None,
            origin_session_id: None,
            title: "Chat".to_owned(),
            state: SessionState::Completed,
            worktree_path: None,
            worktree_branch: None,
            trigger_provenance: None,
            created_at_ms: 10,
            updated_at_ms: 10,
        };
    let older = session("sess_older", SessionKind::Chat, Some(&proj), "bot_a");
    let newer = SessionRecord {
        updated_at_ms: 50,
        ..session("sess_newer", SessionKind::Chat, Some(&proj), "bot_a")
    };
    let group = SessionRecord {
        channel_key: Some("proj:proj_a:workspace".to_owned()),
        updated_at_ms: 90,
        ..session("sess_group", SessionKind::Chat, Some(&proj), "bot_a")
    };
    for rec in [
        &older,
        &newer,
        &group,
        &session("sess_task", SessionKind::Task, Some(&proj), "bot_a"),
        &session("sess_no_project", SessionKind::Chat, None, "bot_a"),
        &session("sess_other_bot", SessionKind::Chat, Some(&proj), "bot_b"),
    ] {
        db.sessions().upsert_session(rec).await?;
    }
    let event = |id: &SessionId, role: &str, payload: serde_json::Value| NewSessionEvent {
        session_id: id.clone(),
        seq: None,
        role: role.to_owned(),
        payload,
        created_at_ms: 20,
    };
    for ev in [
        event(
            &older.session_id,
            "assistant",
            serde_json::json!({ "text": "hi" }),
        ),
        // A message with only an image has no text: the next one names the chat.
        event(
            &older.session_id,
            "user",
            serde_json::json!({ "text": "  ", "attachments": [] }),
        ),
        event(
            &older.session_id,
            "user",
            serde_json::json!({ "text": "Fix the build" }),
        ),
        event(
            &older.session_id,
            "user",
            serde_json::json!({ "text": "and the tests" }),
        ),
    ] {
        db.sessions().append_session_event(&ev).await?;
    }

    let chats = db
        .sessions()
        .list_direct_chats(DirectChatScope::Project(Some(&proj)), &bot)
        .await?;
    let ids: Vec<&str> = chats.iter().map(|c| c.record.session_id.as_str()).collect();
    assert_eq!(ids, vec!["sess_newer", "sess_older"]);
    assert_eq!(chats[0].first_user_text, None);
    assert_eq!(chats[1].first_user_text.as_deref(), Some("Fix the build"));

    let outside = db
        .sessions()
        .list_direct_chats(DirectChatScope::Project(None), &bot)
        .await?;
    let ids: Vec<&str> = outside
        .iter()
        .map(|c| c.record.session_id.as_str())
        .collect();
    assert_eq!(ids, vec!["sess_no_project"]);
    Ok(())
}

/// The list gives the title the user gave a chat (the newest one; an empty one means none) and
/// the last message with text. Retention keeps the title. The search finds the words in the
/// messages of direct and group chats, one hit for each conversation.
#[tokio::test]
async fn direct_chat_titles_last_messages_and_search() -> Result<()> {
    let dir = TempDir::new()?;
    let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
    let bot = BotId::new("bot_a");
    let id = SessionId::new("sess_chat");
    db.sessions()
        .upsert_session(&SessionRecord {
            session_id: id.clone(),
            project_id: None,
            bot_id: Some(bot.clone()),
            kind: SessionKind::Chat,
            channel_key: None,
            origin_session_id: None,
            title: "Chat".to_owned(),
            state: SessionState::Completed,
            worktree_path: None,
            worktree_branch: None,
            trigger_provenance: None,
            created_at_ms: 10,
            updated_at_ms: 10,
        })
        .await?;
    let add = |role: &str, payload: serde_json::Value| {
        let event = NewSessionEvent {
            session_id: id.clone(),
            seq: None,
            role: role.to_owned(),
            payload,
            created_at_ms: 10,
        };
        let sessions = db.sessions();
        async move { sessions.append_session_event(&event).await }
    };
    let listed = || async {
        let mut chats = db
            .sessions()
            .list_direct_chats(DirectChatScope::AnyProject, &bot)
            .await?;
        anyhow::Ok(chats.remove(0))
    };

    let blank = listed().await?;
    assert_eq!(blank.user_title, None);
    assert_eq!(blank.last_message, None);

    add("user", serde_json::json!({ "text": "Check the Rounding" })).await?;
    add("chat_title", serde_json::json!({ "title": "Old name" })).await?;
    add("chat_title", serde_json::json!({ "title": "Tax" })).await?;
    add(
        "assistant",
        serde_json::json!({ "text": "The ROUNDING is fixed.", "summary": "short" }),
    )
    .await?;
    add(
        "tool",
        serde_json::json!({ "text": "rounding in a tool call" }),
    )
    .await?;
    let chat = listed().await?;
    assert_eq!(chat.user_title.as_deref(), Some("Tax"));
    let last = chat.last_message.context("last message")?;
    assert_eq!(last.role, "assistant");
    assert_eq!(last.text, "The ROUNDING is fixed.");

    add(
        "system_task_callback",
        serde_json::json!({ "text": "prompt", "summary": "The task is done" }),
    )
    .await?;
    let last = listed().await?.last_message.context("last message")?;
    assert_eq!(last.text, "The task is done");

    let hits = db.search_messages("fixed rounding", 10).await?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id.as_ref(), Some(&id));
    assert_eq!(hits[0].snippet, "The ROUNDING is fixed.");
    assert!(!hits[0].from_user);
    // Two messages have the word: the newest one of the conversation is the hit.
    assert_eq!(db.search_messages("rounding", 10).await?, hits);
    assert!(db.search_messages("tool call", 10).await?.is_empty());
    assert!(db.search_messages("  ", 10).await?.is_empty());

    // Old events go, but not the title the user gave.
    db.apply_retention(
        &bs_storage::RetentionPolicy {
            session_events_days: 1,
            session_events_keep_tail: 0,
            ..Default::default()
        },
        10 * 24 * 60 * 60 * 1000,
    )
    .await?;
    let chat = listed().await?;
    assert_eq!(chat.first_user_text, None);
    assert_eq!(chat.user_title.as_deref(), Some("Tax"));

    add("chat_title", serde_json::json!({ "title": "" })).await?;
    assert_eq!(listed().await?.user_title, None);
    Ok(())
}

/// A direct chat can be finished and resumed; the list says when it was finished, and a later
/// upsert of the session (a turn) keeps the mark. Group chats and tasks cannot be finished.
#[tokio::test]
async fn direct_chat_finishes_and_resumes() -> Result<()> {
    let dir = TempDir::new()?;
    let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
    let bot = BotId::new("bot_a");
    let session = |id: &str, kind: SessionKind, channel_key: Option<&str>| SessionRecord {
        session_id: SessionId::new(id),
        project_id: None,
        bot_id: Some(bot.clone()),
        kind,
        channel_key: channel_key.map(str::to_owned),
        origin_session_id: None,
        title: "Chat".to_owned(),
        state: SessionState::Completed,
        worktree_path: None,
        worktree_branch: None,
        trigger_provenance: None,
        created_at_ms: 10,
        updated_at_ms: 10,
    };
    let chat = session("sess_chat", SessionKind::Chat, None);
    let group = session("sess_group", SessionKind::Chat, Some("proj:p:workspace"));
    let task = session("sess_task", SessionKind::Task, None);
    for rec in [&chat, &group, &task] {
        db.sessions().upsert_session(rec).await?;
    }
    let repo = db.sessions();

    assert!(
        repo.set_direct_chat_finished(&chat.session_id, Some(40), 40)
            .await?
    );
    assert_eq!(repo.session_finished_at(&chat.session_id).await?, Some(40));
    // A turn upserts the session: the chat stays finished.
    repo.upsert_session(&SessionRecord {
        updated_at_ms: 50,
        ..chat.clone()
    })
    .await?;
    let listed = repo
        .list_direct_chats(DirectChatScope::Project(None), &bot)
        .await?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].finished_at_ms, Some(40));
    assert_eq!(listed[0].record.updated_at_ms, 50);

    assert!(
        repo.set_direct_chat_finished(&chat.session_id, None, 60)
            .await?
    );
    assert_eq!(repo.session_finished_at(&chat.session_id).await?, None);
    let listed = repo
        .list_direct_chats(DirectChatScope::Project(None), &bot)
        .await?;
    assert_eq!(listed[0].finished_at_ms, None);
    assert_eq!(listed[0].record.updated_at_ms, 60);

    assert!(
        !repo
            .set_direct_chat_finished(&group.session_id, Some(70), 70)
            .await?
    );
    assert!(
        !repo
            .set_direct_chat_finished(&task.session_id, Some(70), 70)
            .await?
    );
    assert!(
        !repo
            .set_direct_chat_finished(&SessionId::new("sess_missing"), Some(70), 70)
            .await?
    );
    assert_eq!(repo.session_finished_at(&group.session_id).await?, None);
    Ok(())
}

/// A direct chat that works or waits (state not terminal) or has a queued turn cannot be
/// finished; resuming is never refused.
#[tokio::test]
async fn a_busy_direct_chat_cannot_be_finished() -> Result<()> {
    let dir = TempDir::new()?;
    let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
    let repo = db.sessions();
    let chat = SessionRecord {
        session_id: SessionId::new("sess_chat"),
        project_id: None,
        bot_id: Some(BotId::new("bot_a")),
        kind: SessionKind::Chat,
        channel_key: None,
        origin_session_id: None,
        title: "Chat".to_owned(),
        state: SessionState::Completed,
        worktree_path: None,
        worktree_branch: None,
        trigger_provenance: None,
        created_at_ms: 10,
        updated_at_ms: 10,
    };
    repo.upsert_session(&chat).await?;
    let id = &chat.session_id;

    for busy in [
        SessionState::Queued,
        SessionState::Thinking,
        SessionState::Acting,
        SessionState::WaitingInput,
    ] {
        repo.update_session_state(id, busy, 20).await?;
        assert!(
            !repo.set_direct_chat_finished(id, Some(30), 30).await?,
            "{busy}"
        );
        assert!(repo.set_direct_chat_finished(id, None, 30).await?, "{busy}");
    }
    assert_eq!(repo.session_finished_at(id).await?, None);

    repo.update_session_state(id, SessionState::Completed, 40)
        .await?;
    let queued = repo
        .insert_pending_chat_turn(id, "next", "user", None, 40)
        .await?;
    assert!(!repo.set_direct_chat_finished(id, Some(50), 50).await?);
    repo.delete_pending_chat_turn(queued).await?;
    assert!(repo.set_direct_chat_finished(id, Some(50), 50).await?);
    assert_eq!(repo.session_finished_at(id).await?, Some(50));
    Ok(())
}

/// `DirectChatScope::AnyProject` lists the Bot's direct chats in every Project and outside any
/// Project, newest activity first; group chats, tasks and other Bots' chats stay out.
#[tokio::test]
async fn list_direct_chats_in_any_project_lists_every_projects_chats() -> Result<()> {
    let dir = TempDir::new()?;
    let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
    let bot = BotId::new("bot_a");
    let proj_a = ProjectId::new("proj_a");
    let proj_b = ProjectId::new("proj_b");
    let session = |id: &str,
                   kind: SessionKind,
                   project: Option<&ProjectId>,
                   bot: &str,
                   updated_at_ms: i64| SessionRecord {
        session_id: SessionId::new(id),
        project_id: project.cloned(),
        bot_id: Some(BotId::new(bot)),
        kind,
        channel_key: None,
        origin_session_id: None,
        title: "Chat".to_owned(),
        state: SessionState::Completed,
        worktree_path: None,
        worktree_branch: None,
        trigger_provenance: None,
        created_at_ms: 10,
        updated_at_ms,
    };
    for rec in [
        session("sess_a", SessionKind::Chat, Some(&proj_a), "bot_a", 30),
        session("sess_b", SessionKind::Chat, Some(&proj_b), "bot_a", 50),
        session("sess_none", SessionKind::Chat, None, "bot_a", 40),
        SessionRecord {
            channel_key: Some("proj:proj_a:workspace".to_owned()),
            ..session("sess_group", SessionKind::Chat, Some(&proj_a), "bot_a", 90)
        },
        session("sess_task", SessionKind::Task, Some(&proj_b), "bot_a", 80),
        session(
            "sess_other_bot",
            SessionKind::Chat,
            Some(&proj_a),
            "bot_b",
            70,
        ),
    ] {
        db.sessions().upsert_session(&rec).await?;
    }

    let chats = db
        .sessions()
        .list_direct_chats(DirectChatScope::AnyProject, &bot)
        .await?;
    let listed: Vec<(&str, Option<&str>)> = chats
        .iter()
        .map(|c| {
            (
                c.record.session_id.as_str(),
                c.record.project_id.as_ref().map(ProjectId::as_str),
            )
        })
        .collect();
    assert_eq!(
        listed,
        vec![
            ("sess_b", Some("proj_b")),
            ("sess_none", None),
            ("sess_a", Some("proj_a")),
        ]
    );
    Ok(())
}
