//! Production MCP backend regression test for sandboxed browser launch and deny-list separation
//! (`Plan 13` / P0.1).
//!
//! Exercises `browser.open` and `browser.upload_file` through `AgentRuntime::mcp_backend()` with
//! the default `<home>/.bot-swarm` layout and seeded user denies:
//! 1. Launching a Bot browser succeeds when the Bot's own deny policy denies `browsers/`, because
//!    the browser process receives `default_browser_denied_paths` (which denies `browsers/profiles`
//!    and all other Bot Swarm state without denying `browsers/active` or `browsers/runtimes`).
//! 2. The Bot itself is STILL denied access to `<bot_swarm_home>/browsers` when attempting file
//!    exchange (`browser.upload_file`).
//! 3. Adding an explicit conflicting user deny (`~/.bot-swarm/browsers`) still fails closed and
//!    blocks browser launch.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use bs_browser::BrowserRuntime;
use bs_core::{AllowAllV1PolicyGate, ApprovalGate, SessionScheduler, WorldHub};
use bs_mcp::{dispatch_tool_call, CallToolParams, CallToolResult, McpContent, McpSessionPrincipal};
use bs_plugins::OverlayResolver;
use bs_proto::{BotId, BotManifest, NodeId, SessionId, SessionKind, TriggerProvenance};
use bs_runtime::providers::{ProviderAuth, ProviderAuthConfig};
use bs_runtime::{AgentRuntime, RuntimeConfig, RuntimeDeps, SandboxChoice};
use bs_sandbox::DirectUnsandboxedTestRunner;
use bs_storage::{AppPaths, BotRecord, StorageDb, StoredTrustStatus};
use bs_vault::{InMemorySecretStore, SecretScrubber};
use serde_json::{json, Value};

fn principal_for(bot_id: &str) -> McpSessionPrincipal {
    McpSessionPrincipal {
        node_id: NodeId::new("node_test"),
        project_id: None,
        bot_id: Some(BotId::new(bot_id)),
        session_id: SessionId::new_ulid(),
        session_kind: SessionKind::Chat,
        trigger_provenance: TriggerProvenance::UserInteractive,
        subagent_id: None,
        coordinator: false,
    }
}

fn text_of(res: &CallToolResult) -> String {
    res.content
        .iter()
        .map(|item| match item {
            McpContent::Text { text } => text.as_str(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn call_mcp(
    runtime: &AgentRuntime,
    db: &StorageDb,
    principal: &McpSessionPrincipal,
    tool: &str,
    args: Value,
) -> Result<CallToolResult> {
    let backend = runtime.mcp_backend();
    let policy = AllowAllV1PolicyGate::new(db.clone());
    Ok(dispatch_tool_call(
        backend.as_ref(),
        &policy,
        principal,
        CallToolParams {
            name: tool.to_owned(),
            arguments: args,
            meta: None,
        },
    )
    .await?)
}

#[tokio::test]
async fn production_mcp_browser_open_separates_bot_denies_from_browser_sandbox_and_respects_user_denies(
) -> Result<()> {
    if BrowserRuntime::discover(None).is_err() {
        eprintln!(
            "skipping production MCP browser launch test: no chrome-headless-shell installed"
        );
        return Ok(());
    }

    let tmp = tempfile::tempdir()?;
    let user_home = tmp.path().join("home");
    let bs_home = user_home.join(".bot-swarm");
    std::fs::create_dir_all(&user_home)?;
    let paths = AppPaths::new(bs_home.clone());
    paths.ensure_base_dirs().await?;
    let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;

    for bot_id in ["bot_main", "bot_blocked"] {
        let ws = paths.bots_dir().join(bot_id);
        std::fs::create_dir_all(&ws)?;
        let manifest: BotManifest = toml::from_str(&format!(
            "id = \"{bot_id}\"\nname = \"{bot_id}\"\nharness = \"cli:claude\"\n"
        ))?;
        db.bots()
            .upsert_bot(&BotRecord {
                scope_project_id: None,
                bot_id: BotId::new(bot_id),
                workspace_path: ws.to_string_lossy().into_owned(),
                manifest,
                trust_status: StoredTrustStatus::Trusted,
                paused: false,
                updated_at_ms: 1,
            })
            .await?;
    }

    let node_id = NodeId::new("node_test");
    let world_hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
    let policy_gate: Arc<dyn bs_proto::PolicyGate> =
        Arc::new(AllowAllV1PolicyGate::new(db.clone()));
    let secret_store = Arc::new(InMemorySecretStore::new());
    let providers = Arc::new(ProviderAuth::new(
        ProviderAuthConfig::new(&bs_home, Vec::new()),
        secret_store,
    ));

    let runtime = AgentRuntime::new(
        RuntimeConfig {
            bot_swarm_home: bs_home.clone(),
            user_home: Some(user_home.clone()),
            mcp_socket_path: None,
            bot_swarm_bin: PathBuf::from("/bin/echo"),
            search_path: Vec::new(),
            default_harness: "cli:claude".to_owned(),
            mcp_config_dir: tmp.path().join("mcpcfg"),
            session_tmp_root: tmp.path().join("sess"),
        },
        RuntimeDeps {
            node_id: node_id.clone(),
            db: db.clone(),
            world_hub: Arc::clone(&world_hub),
            policy_gate: Arc::clone(&policy_gate),
            scrubber: Arc::new(|| Arc::new(SecretScrubber::empty())),
            sandbox: SandboxChoice::Runner(Arc::new(DirectUnsandboxedTestRunner::new_for_tests())),
            api: None,
            runner_override: None,
            providers: Some(providers),
        },
    );
    let scheduler = Arc::new(SessionScheduler::new(
        node_id,
        db.clone(),
        Arc::clone(&world_hub),
        policy_gate,
        runtime.executor(),
        Arc::new(bs_sandbox::WorktreeManager::new()),
    ));
    let gate = Arc::new(ApprovalGate::new(
        db.clone(),
        Arc::clone(&world_hub),
        OverlayResolver::from_app_paths(&paths),
    ));
    runtime.start(&scheduler, None, Some(gate)).await?;
    let browser = runtime
        .browser()
        .ok_or_else(|| anyhow!("expected BrowserManager to be initialized"))?;

    // 1. Default configuration with seeded user denies: `browser.open` succeeds.
    let main_principal = principal_for("bot_main");
    let open_res = call_mcp(&runtime, &db, &main_principal, "browser.open", json!({})).await?;
    if open_res.is_error {
        browser.shutdown_all().await;
        return Err(anyhow!("browser.open failed: {}", text_of(&open_res)));
    }
    let opened: Value = serde_json::from_str(&text_of(&open_res))?;
    assert_eq!(opened["profile_id"], "prof_bot_bot_main");
    let tab_id = opened["tab_id"]
        .as_str()
        .ok_or_else(|| anyhow!("missing tab_id in browser.open response"))?
        .to_owned();

    // 2. The Bot itself is STILL blocked from accessing `<bot_swarm_home>/browsers` via file exchange.
    let probe_file = bs_home.join("browsers/active/prof_bot_bot_main/user-data/probe.txt");
    std::fs::write(&probe_file, b"secret-cookie-data")?;
    let upload_res = call_mcp(
        &runtime,
        &db,
        &main_principal,
        "browser.upload_file",
        json!({
            "tab_id": tab_id,
            "ref_id": "e1",
            "path": probe_file.to_string_lossy(),
        }),
    )
    .await?;
    assert!(
        upload_res.is_error,
        "Bot upload from browsers/ must be denied"
    );
    let upload_err = text_of(&upload_res);
    assert!(
        upload_err.contains("blocked by the sandbox deny list"),
        "expected Bot deny-list rejection, got: {upload_err}"
    );

    // 3. An explicit user deny covering `~/.bot-swarm/browsers` (using `~/` expansion) MUST still
    //    block launching a new browser profile.
    bs_runtime::sandbox_policy::add_user_deny(
        &db,
        "test",
        "~/.bot-swarm/browsers",
        "explicit user block on browser storage",
    )
    .await?;
    let blocked_principal = principal_for("bot_blocked");
    let blocked_res =
        call_mcp(&runtime, &db, &blocked_principal, "browser.open", json!({})).await?;
    assert!(
        blocked_res.is_error,
        "explicit user deny on ~/.bot-swarm/browsers must block browser.open"
    );
    let blocked_err = text_of(&blocked_res);
    assert!(
        blocked_err.contains("overlaps denied path"),
        "expected sandbox overlap error for conflicting user deny, got: {blocked_err}"
    );

    browser.shutdown_all().await;
    Ok(())
}
