//! End-to-end tests of recursive ad-hoc subagents (`T3.5`) and of the Core MCP server given to
//! the `codex` CLI (`T3.7`), through the production executor, scheduler and World Graph.

use anyhow::{anyhow, Result};
use bs_core::{AllowAllV1PolicyGate, SessionScheduler, WorldHub};
use bs_harnesses::{
    AgentRunner, BoxFuture, CancellationToken, HarnessError, HarnessEvent, TurnOutcome, TurnRequest,
};
use bs_mcp::{dispatch_tool_call, CallToolParams, CoreMcpBackend, McpContent};
use bs_proto::{
    BotId, BotManifest, NodeId, PolicyGate, SessionId, SessionState, TriggerProvenance, WorldDelta,
    WorldEntity, WorldEntityKind, WorldSubagent,
};
use bs_runtime::{
    AgentRuntime, ApiHarnessDeps, ProviderAuth, ProviderAuthConfig, RuntimeConfig, RuntimeDeps,
    SandboxChoice,
};
use bs_sandbox::DirectUnsandboxedTestRunner;
use bs_storage::{AppPaths, BotRecord, ConfigTrustVerifier, StorageDb, StoredTrustStatus};
use bs_vault::{
    HttpBoxFuture, HttpExchangeTransport, InMemorySecretStore, RawHttpResponse,
    ResolvedHttpRequest, SecretLeaseManager, SecretScrubber, SecretStore, VaultError,
    VaultHttpClient,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, Notify};

const BOT: &str = "bot_main";
const WAIT: Duration = Duration::from_secs(20);
const DEPTH_ERROR: &str = "maximum subagent depth exceeded: depth 5 > max 4";

type RunFn = dyn Fn(
        TurnRequest,
        mpsc::Sender<HarnessEvent>,
        CancellationToken,
    ) -> BoxFuture<'static, bs_harnesses::Result<TurnOutcome>>
    + Send
    + Sync;

/// Fake [`AgentRunner`] that records every request and delegates to a closure.
struct ScriptedRunner {
    requests: Mutex<Vec<TurnRequest>>,
    run: Box<RunFn>,
}

impl ScriptedRunner {
    fn new(run: Box<RunFn>) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            run,
        })
    }

    fn requests(&self) -> Vec<TurnRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

impl AgentRunner for ScriptedRunner {
    fn run_turn<'a>(
        &'a self,
        req: TurnRequest,
        events_tx: mpsc::Sender<HarnessEvent>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, bs_harnesses::Result<TurnOutcome>> {
        self.requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(req.clone());
        (self.run)(req, events_tx, cancel)
    }
}

struct Env {
    tmp: tempfile::TempDir,
    db: StorageDb,
    world_hub: Arc<WorldHub>,
    scheduler: Arc<SessionScheduler>,
    runtime: AgentRuntime,
}

#[derive(Default)]
struct EnvOptions {
    runner: Option<Arc<dyn AgentRunner>>,
    api: Option<ApiHarnessDeps>,
    search_path: Vec<PathBuf>,
    with_mcp: bool,
    /// Sign `codex` in (an `auth.json` in its app-owned `CODEX_HOME`).
    codex_signed_in: bool,
    /// `bot-swarm` binary (the MCP stdio bridge) for CLI harnesses.
    bot_swarm_bin: Option<PathBuf>,
}

async fn start_env(harness: &str, opts: EnvOptions) -> Result<Env> {
    let tmp = tempfile::tempdir()?;
    let paths = AppPaths::new(tmp.path().join("bshome"));
    paths.ensure_base_dirs().await?;
    let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;
    let bot_workspace = paths.bots_dir().join("main");
    std::fs::create_dir_all(&bot_workspace)?;
    let manifest = BotManifest {
        id: Some(BotId::new(BOT)),
        name: "Main".to_owned(),
        role: Some("Coordinator".to_owned()),
        harness: harness.to_owned(),
        max_concurrent_sessions: 2,
        triggers: Vec::new(),
        allowed_secrets: Vec::new(),
        cli_mode: None,
        model: None,
        effort: None,
        coordinator: false,
    };
    let bot_toml = bot_workspace.join("bot.toml");
    std::fs::write(&bot_toml, toml::to_string(&manifest)?)?;
    ConfigTrustVerifier::trust_file(&db, &bot_toml, "user").await?;
    db.bots()
        .upsert_bot(&BotRecord {
            scope_project_id: None,
            bot_id: BotId::new(BOT),
            workspace_path: bot_workspace.to_string_lossy().into_owned(),
            manifest: manifest.clone(),
            trust_status: StoredTrustStatus::Trusted,
            paused: false,
            updated_at_ms: 1,
        })
        .await?;

    let node_id = NodeId::new("node_test");
    let world_hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
    world_hub.hydrate_from_storage(&db).await?;
    let policy_gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
    let provider_config = ProviderAuthConfig::new(paths.home_dir(), opts.search_path.clone());
    if opts.codex_signed_in {
        let codex_home = provider_config.codex_home();
        std::fs::create_dir_all(&codex_home)?;
        std::fs::write(
            codex_home.join("auth.json"),
            r#"{"tokens":{"id_token":"x"}}"#,
        )?;
    }
    let providers = (opts.runner.is_none()).then(|| {
        Arc::new(ProviderAuth::new(
            provider_config,
            Arc::new(InMemorySecretStore::new()) as Arc<dyn SecretStore>,
        ))
    });
    let config = RuntimeConfig {
        bot_swarm_home: paths.home_dir().to_path_buf(),
        user_home: Some(tmp.path().join("home")),
        mcp_socket_path: opts.with_mcp.then(|| tmp.path().join("mcp.sock")),
        bot_swarm_bin: opts
            .bot_swarm_bin
            .unwrap_or_else(|| PathBuf::from("/bin/echo")),
        search_path: opts.search_path,
        default_harness: harness.to_owned(),
        mcp_config_dir: tmp.path().join("mcpcfg"),
        session_tmp_root: tmp.path().join("sess"),
    };
    let runtime = AgentRuntime::new(
        config,
        RuntimeDeps {
            node_id: node_id.clone(),
            db: db.clone(),
            world_hub: Arc::clone(&world_hub),
            policy_gate: Arc::clone(&policy_gate),
            scrubber: Arc::new(|| Arc::new(SecretScrubber::empty())),
            sandbox: SandboxChoice::Runner(Arc::new(DirectUnsandboxedTestRunner::new_for_tests())),
            api: opts.api,
            runner_override: opts.runner,
            providers,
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
    scheduler.register_bot(None, BotId::new(BOT), manifest, Some(bot_workspace));
    runtime.start(&scheduler, None, None).await?;
    Ok(Env {
        tmp,
        db,
        world_hub,
        scheduler,
        runtime,
    })
}

async fn new_chat(env: &Env) -> Result<SessionId> {
    Ok(env
        .scheduler
        .start_chat_session(
            None,
            Some(BotId::new(BOT)),
            None,
            "Chat".to_owned(),
            Some(TriggerProvenance::UserInteractive),
        )
        .await?)
}

/// Collects deltas until `SessionTurnFinished` for `session_id`.
async fn collect_turn(
    rx: &mut broadcast::Receiver<WorldDelta>,
    session_id: &SessionId,
) -> Result<Vec<WorldDelta>> {
    tokio::time::timeout(WAIT, async {
        let mut seen = Vec::new();
        loop {
            let delta = rx.recv().await.map_err(|e| anyhow!("delta stream: {e}"))?;
            if matches!(&delta, WorldDelta::SessionTurnFinished { session_id: sid, .. } if sid == session_id)
            {
                return Ok(seen);
            }
            seen.push(delta);
        }
    })
    .await
    .map_err(|_| anyhow!("timed out waiting for turn on {session_id}"))?
}

/// Subagents upserted into the World Graph, in order of first appearance.
fn spawned_subagents(deltas: &[WorldDelta]) -> Vec<WorldSubagent> {
    let mut out: Vec<WorldSubagent> = Vec::new();
    for delta in deltas {
        if let WorldDelta::EntityUpserted {
            entity: WorldEntity::Subagent(sub),
        } = delta
        {
            if !out.iter().any(|s| s.id == sub.id) {
                out.push(sub.clone());
            }
        }
    }
    out
}

fn removed_subagents(deltas: &[WorldDelta]) -> usize {
    deltas
        .iter()
        .filter(|d| {
            matches!(
                d,
                WorldDelta::EntityRemoved {
                    entity_kind: WorldEntityKind::Subagent,
                    ..
                }
            )
        })
        .count()
}

/// Checks a parent chain session -> 1 -> 2 -> 3 -> 4 in the World Graph.
fn assert_depth_chain(deltas: &[WorldDelta], session_id: &SessionId) {
    let subs = spawned_subagents(deltas);
    assert_eq!(subs.len(), 4, "{subs:?}");
    assert_eq!(subs[0].parent_subagent_id, None);
    for pair in subs.windows(2) {
        assert_eq!(pair[1].parent_subagent_id.as_ref(), Some(&pair[0].id));
    }
    assert!(subs.iter().all(|s| &s.session_id == session_id));
    let flows: Vec<(String, String)> = deltas
        .iter()
        .filter_map(|d| match d {
            WorldDelta::FlowEmitted { flow }
                if flow.kind == bs_proto::FlowKind::SubagentSpawned =>
            {
                Some((flow.from_id.clone(), flow.to_id.clone()))
            }
            _ => None,
        })
        .collect();
    assert!(flows.contains(&(session_id.to_string(), subs[0].id.to_string())));
    assert!(flows.contains(&(subs[0].id.to_string(), subs[1].id.to_string())));
    // Ephemeral subagents vanish from the graph when they finish.
    assert_eq!(removed_subagents(deltas), 4);
}

fn tool_text(res: &bs_mcp::CallToolResult) -> String {
    res.content
        .iter()
        .map(|McpContent::Text { text }| text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn call(name: &str, args: Value) -> CallToolParams {
    CallToolParams {
        name: name.to_owned(),
        arguments: args,
        meta: None,
    }
}

fn outcome(text: impl Into<String>) -> TurnOutcome {
    TurnOutcome {
        final_message: text.into(),
        external_session_id: None,
        tool_calls_executed: 1,
        cancelled: false,
    }
}

type BackendCell = Arc<OnceLock<(Arc<dyn CoreMcpBackend>, Arc<dyn PolicyGate>)>>;

#[tokio::test]
async fn mcp_subagent_spawn_nests_up_to_the_depth_limit_inside_the_session() -> Result<()> {
    let cell: BackendCell = Arc::new(OnceLock::new());
    let seen_status: Arc<Mutex<Vec<(usize, usize)>>> = Arc::default();
    type CancelAnswers = Vec<(bs_mcp::CallToolResult, bs_mcp::CallToolResult)>;
    let seen_cancel: Arc<Mutex<CancelAnswers>> = Arc::default();
    let runner_cell = Arc::clone(&cell);
    let status_log = Arc::clone(&seen_status);
    let cancel_log = Arc::clone(&seen_cancel);
    // Every run (the turn and each subagent) spawns one subagent through Core MCP and
    // answers with what it got back. The caller never names a parent: nesting follows the
    // caller's identity.
    let runner = ScriptedRunner::new(Box::new(move |req, _tx, _cancel| {
        let cell = Arc::clone(&runner_cell);
        let status_log = Arc::clone(&status_log);
        let cancel_log = Arc::clone(&cancel_log);
        Box::pin(async move {
            let (backend, policy) = cell.get().cloned().ok_or(HarnessError::Cancelled)?;
            let res = dispatch_tool_call(
                backend.as_ref(),
                policy.as_ref(),
                &req.principal,
                call(
                    "subagent.spawn",
                    json!({ "role": "digger", "prompt": "dig deeper" }),
                ),
            )
            .await
            .map_err(|e| HarnessError::ToolExecution(e.to_string()))?;
            let text = tool_text(&res);
            let mut spawned_id = None;
            let answer = if res.is_error {
                format!("refused: {text}")
            } else {
                let value: Value = serde_json::from_str(&text)?;
                spawned_id = value["subagent_id"].as_str().map(str::to_owned);
                format!("ok({})", value["output"].as_str().unwrap_or_default())
            };
            if req.principal.subagent_id.is_none() {
                // The session sees its own subagents; another session sees none of them.
                let mine = dispatch_tool_call(
                    backend.as_ref(),
                    policy.as_ref(),
                    &req.principal,
                    call("subagent.status", json!({})),
                )
                .await
                .map_err(|e| HarnessError::ToolExecution(e.to_string()))?;
                let mut other = req.principal.clone();
                other.session_id = SessionId::new_ulid();
                let theirs = dispatch_tool_call(
                    backend.as_ref(),
                    policy.as_ref(),
                    &other,
                    call("subagent.status", json!({})),
                )
                .await
                .map_err(|e| HarnessError::ToolExecution(e.to_string()))?;
                let count = |r: &bs_mcp::CallToolResult| {
                    serde_json::from_str::<Value>(&tool_text(r))
                        .ok()
                        .and_then(|v| v["subagents"].as_array().map(Vec::len))
                        .unwrap_or(usize::MAX)
                };
                status_log
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push((count(&mine), count(&theirs)));

                // The subagent finished: cancelling it says so and cancels nothing. Another
                // session cannot cancel it.
                let cancel_args = json!({ "subagent_id": spawned_id.unwrap_or_default() });
                let mine = dispatch_tool_call(
                    backend.as_ref(),
                    policy.as_ref(),
                    &req.principal,
                    call("subagent.cancel", cancel_args.clone()),
                )
                .await
                .map_err(|e| HarnessError::ToolExecution(e.to_string()))?;
                let theirs = dispatch_tool_call(
                    backend.as_ref(),
                    policy.as_ref(),
                    &other,
                    call("subagent.cancel", cancel_args),
                )
                .await
                .map_err(|e| HarnessError::ToolExecution(e.to_string()))?;
                cancel_log
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push((mine, theirs));
            }
            Ok(outcome(answer))
        })
    }));
    let env = start_env(
        "api:ollama/test-model",
        EnvOptions {
            runner: Some(Arc::clone(&runner) as Arc<dyn AgentRunner>),
            ..EnvOptions::default()
        },
    )
    .await?;
    let policy: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(env.db.clone()));
    let _ = cell.set((env.runtime.mcp_backend(), policy));

    let chat = new_chat(&env).await?;
    let mut rx = env.world_hub.subscribe();
    let result = env
        .scheduler
        .run_chat_turn(&chat, "start".to_owned())
        .await?;
    assert_eq!(result.final_state, SessionState::Completed);
    assert_eq!(
        result.output_text,
        format!("ok(ok(ok(ok(refused: {DEPTH_ERROR}))))")
    );

    // Each subagent ran with the session's harness and request, as itself, with a fresh
    // focused prompt.
    let requests = runner.requests();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[0].principal.subagent_id, None);
    for (depth, req) in requests.iter().enumerate().skip(1) {
        assert!(req.principal.subagent_id.is_some(), "depth {depth}");
        assert_eq!(req.principal.session_id, chat);
        assert_eq!(req.harness, "api:ollama/test-model");
        assert!(req.prompt.contains("role `digger`") && req.prompt.contains("dig deeper"));
        assert!(req.history.is_empty());
    }
    assert_eq!(
        seen_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_slice(),
        &[(4, 0)]
    );
    {
        let cancels = seen_cancel.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(cancels.len(), 1);
        let (mine, theirs) = &cancels[0];
        assert!(!mine.is_error, "{}", tool_text(mine));
        let answer: Value = serde_json::from_str(&tool_text(mine))?;
        assert_eq!(answer["cancelled"], false);
        assert_eq!(answer["state"], "completed");
        assert_eq!(
            answer["message"],
            "the subagent had already ended (completed)"
        );
        assert!(answer["subagent_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()));
        assert!(theirs.is_error && tool_text(theirs).contains("not found in this session"));
    }

    let deltas = collect_turn(&mut rx, &chat).await?;
    assert_depth_chain(&deltas, &chat);

    // The turn is over: its subagents are forgotten and cannot be spawned into.
    let (backend, policy) = cell.get().cloned().ok_or_else(|| anyhow!("no backend"))?;
    let principal = requests[0].principal.clone();
    let after = dispatch_tool_call(
        backend.as_ref(),
        policy.as_ref(),
        &principal,
        call("subagent.status", json!({})),
    )
    .await?;
    assert_eq!(
        serde_json::from_str::<Value>(&tool_text(&after))?["subagents"],
        json!([])
    );
    let late = dispatch_tool_call(
        backend.as_ref(),
        policy.as_ref(),
        &principal,
        call("subagent.spawn", json!({ "role": "late", "prompt": "x" })),
    )
    .await?;
    assert!(late.is_error && tool_text(&late).contains("turn is running"));
    drop(env.tmp);
    Ok(())
}

#[tokio::test]
async fn cancelling_the_session_turn_cancels_its_running_subagents() -> Result<()> {
    let cell: BackendCell = Arc::new(OnceLock::new());
    let sub_started = Arc::new(Notify::new());
    let sub_cancelled = Arc::new(Notify::new());
    let (runner_cell, started, cancelled) = (
        Arc::clone(&cell),
        Arc::clone(&sub_started),
        Arc::clone(&sub_cancelled),
    );
    let runner = ScriptedRunner::new(Box::new(move |req, _tx, cancel| {
        let cell = Arc::clone(&runner_cell);
        let started = Arc::clone(&started);
        let cancelled = Arc::clone(&cancelled);
        Box::pin(async move {
            if req.principal.subagent_id.is_some() {
                started.notify_one();
                cancel.cancelled().await;
                cancelled.notify_one();
                return Err(HarnessError::Cancelled);
            }
            let (backend, policy) = cell.get().cloned().ok_or(HarnessError::Cancelled)?;
            let res = dispatch_tool_call(
                backend.as_ref(),
                policy.as_ref(),
                &req.principal,
                call(
                    "subagent.spawn",
                    json!({ "role": "sleeper", "prompt": "wait", "wait": false }),
                ),
            )
            .await
            .map_err(|e| HarnessError::ToolExecution(e.to_string()))?;
            assert!(!res.is_error, "{res:?}");
            cancel.cancelled().await;
            Err(HarnessError::Cancelled)
        })
    }));
    let env = start_env(
        "api:ollama/test-model",
        EnvOptions {
            runner: Some(runner as Arc<dyn AgentRunner>),
            ..EnvOptions::default()
        },
    )
    .await?;
    let policy: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(env.db.clone()));
    let _ = cell.set((env.runtime.mcp_backend(), policy));

    let chat = new_chat(&env).await?;
    let mut rx = env.world_hub.subscribe();
    let scheduler = Arc::clone(&env.scheduler);
    let turn_chat = chat.clone();
    let turn =
        tokio::spawn(async move { scheduler.run_chat_turn(&turn_chat, "go".to_owned()).await });
    tokio::time::timeout(WAIT, sub_started.notified()).await?;

    env.scheduler.cancel_session(&chat).await?;
    tokio::time::timeout(Duration::from_secs(2), sub_cancelled.notified())
        .await
        .map_err(|_| anyhow!("the subagent was not cancelled with its session turn"))?;
    let _ = tokio::time::timeout(WAIT, turn).await?;

    let deltas = collect_turn(&mut rx, &chat).await?;
    assert_eq!(spawned_subagents(&deltas).len(), 1);
    assert_eq!(removed_subagents(&deltas), 1);
    Ok(())
}

/// Calls a Core MCP tool as `principal`: `(is_error, JSON answer or error text)`.
async fn mcp_call(
    cell: &BackendCell,
    principal: &bs_mcp::McpSessionPrincipal,
    name: &str,
    args: Value,
) -> bs_harnesses::Result<(bool, Value)> {
    let (backend, policy) = cell.get().cloned().ok_or(HarnessError::Cancelled)?;
    let res = dispatch_tool_call(
        backend.as_ref(),
        policy.as_ref(),
        principal,
        call(name, args),
    )
    .await
    .map_err(|e| HarnessError::ToolExecution(e.to_string()))?;
    let text = tool_text(&res);
    let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
    Ok((res.is_error, value))
}

/// Role of the run: `turn` for the session's own turn, else the subagent's role.
fn role_of(req: &TurnRequest) -> &'static str {
    if req.principal.subagent_id.is_none() {
        return "turn";
    }
    ["grandchild", "child", "parent"]
        .into_iter()
        .find(|role| req.prompt.contains(&format!("role `{role}`")))
        .unwrap_or("unknown")
}

/// Waits for the World Graph to show the subagent `role` in `state`.
async fn wait_for_subagent_state(
    rx: &mut broadcast::Receiver<WorldDelta>,
    role: &str,
    state: SessionState,
    seen: &mut Vec<WorldDelta>,
) -> Result<WorldSubagent> {
    tokio::time::timeout(WAIT, async {
        loop {
            let delta = rx.recv().await.map_err(|e| anyhow!("delta stream: {e}"))?;
            seen.push(delta.clone());
            if let WorldDelta::EntityUpserted {
                entity: WorldEntity::Subagent(sub),
            } = delta
            {
                if sub.role == role && sub.state == state {
                    return Ok(sub);
                }
            }
        }
    })
    .await
    .map_err(|_| anyhow!("subagent `{role}` never became {state}"))?
}

#[tokio::test]
async fn spawn_with_wait_returns_when_the_subagent_and_its_subagents_have_finished() -> Result<()> {
    let cell: BackendCell = Arc::new(OnceLock::new());
    let child_started = Arc::new(Notify::new());
    let release_child = Arc::new(Notify::new());
    let spawn_answer: Arc<Mutex<Option<(bool, Value)>>> = Arc::default();
    let (runner_cell, started, release, answer) = (
        Arc::clone(&cell),
        Arc::clone(&child_started),
        Arc::clone(&release_child),
        Arc::clone(&spawn_answer),
    );
    // The turn spawns `parent` and waits for it. `parent` starts `child` without waiting and
    // ends its own work at once; `child` runs until the test releases it.
    let runner = ScriptedRunner::new(Box::new(move |req, _tx, _cancel| {
        let (cell, started, release, answer) = (
            Arc::clone(&runner_cell),
            Arc::clone(&started),
            Arc::clone(&release),
            Arc::clone(&answer),
        );
        Box::pin(async move {
            match role_of(&req) {
                "turn" => {
                    let res = mcp_call(
                        &cell,
                        &req.principal,
                        "subagent.spawn",
                        json!({ "role": "parent", "prompt": "delegate", "wait": true }),
                    )
                    .await?;
                    *answer.lock().unwrap_or_else(|p| p.into_inner()) = Some(res);
                    Ok(outcome("turn done"))
                }
                "parent" => {
                    let (is_error, _) = mcp_call(
                        &cell,
                        &req.principal,
                        "subagent.spawn",
                        json!({ "role": "child", "prompt": "work", "wait": false }),
                    )
                    .await?;
                    assert!(!is_error);
                    Ok(outcome("parent done"))
                }
                _ => {
                    started.notify_one();
                    release.notified().await;
                    Ok(outcome("child done"))
                }
            }
        })
    }));
    let env = start_env(
        "api:ollama/test-model",
        EnvOptions {
            runner: Some(runner as Arc<dyn AgentRunner>),
            ..EnvOptions::default()
        },
    )
    .await?;
    let policy: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(env.db.clone()));
    let _ = cell.set((env.runtime.mcp_backend(), policy));

    let chat = new_chat(&env).await?;
    let mut rx = env.world_hub.subscribe();
    let scheduler = Arc::clone(&env.scheduler);
    let turn_chat = chat.clone();
    let turn =
        tokio::spawn(async move { scheduler.run_chat_turn(&turn_chat, "go".to_owned()).await });
    tokio::time::timeout(WAIT, child_started.notified()).await?;

    // `parent`'s own work is done, but its subagent runs: the World Graph shows it waiting,
    // and `subagent.spawn` (wait) has not answered yet.
    let mut deltas = Vec::new();
    let waiting = wait_for_subagent_state(
        &mut rx,
        "parent",
        SessionState::WaitingSubagents,
        &mut deltas,
    )
    .await?;
    assert!(spawn_answer
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_none());
    assert!(!turn.is_finished());

    release_child.notify_one();
    let result = tokio::time::timeout(WAIT, turn).await???;
    assert_eq!(result.final_state, SessionState::Completed);
    let (is_error, answer) = spawn_answer
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .ok_or_else(|| anyhow!("the turn did not record the spawn answer"))?;
    assert!(!is_error, "{answer}");
    assert_eq!(answer["state"], "completed");
    assert_eq!(answer["output"], "parent done");
    assert_eq!(answer["subagent_id"], waiting.id.as_str());

    // `child` left the World Graph before `parent`.
    deltas.extend(collect_turn(&mut rx, &chat).await?);
    let removed: Vec<String> = deltas
        .iter()
        .filter_map(|d| match d {
            WorldDelta::EntityRemoved {
                entity_kind: WorldEntityKind::Subagent,
                id,
            } => Some(id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(removed.len(), 2, "{removed:?}");
    assert_eq!(removed[1], waiting.id.as_str());
    Ok(())
}

/// What the cancel-cascade runs saw.
#[derive(Default)]
struct CascadeLog {
    cancelled_roles: Mutex<Vec<&'static str>>,
    cancel_answer: Mutex<Option<(bool, Value)>>,
    final_status: Mutex<Option<Value>>,
}

/// The turn starts `parent` -> `child` -> `grandchild`, then cancels `parent` through
/// `subagent.cancel` when the test says so. With `parent_finishes`, `parent` ends its own work
/// right after starting `child` (so it waits for it); otherwise it runs until it is cancelled.
async fn run_cancel_cascade(parent_finishes: bool) -> Result<Arc<CascadeLog>> {
    let cell: BackendCell = Arc::new(OnceLock::new());
    let grandchild_started = Arc::new(Notify::new());
    let go_cancel = Arc::new(Notify::new());
    let log = Arc::new(CascadeLog::default());
    let (runner_cell, started, go, runner_log) = (
        Arc::clone(&cell),
        Arc::clone(&grandchild_started),
        Arc::clone(&go_cancel),
        Arc::clone(&log),
    );
    let runner = ScriptedRunner::new(Box::new(move |req, _tx, cancel| {
        let (cell, started, go, log) = (
            Arc::clone(&runner_cell),
            Arc::clone(&started),
            Arc::clone(&go),
            Arc::clone(&runner_log),
        );
        Box::pin(async move {
            let role = role_of(&req);
            let next = match role {
                "turn" => "parent",
                "parent" => "child",
                "child" => "grandchild",
                _ => "",
            };
            let mut spawned = Value::Null;
            if !next.is_empty() {
                let (is_error, value) = mcp_call(
                    &cell,
                    &req.principal,
                    "subagent.spawn",
                    json!({ "role": next, "prompt": "work", "wait": false }),
                )
                .await?;
                assert!(!is_error, "{value}");
                spawned = value["subagent_id"].clone();
            }
            match role {
                "turn" => {
                    go.notified().await;
                    let answer = mcp_call(
                        &cell,
                        &req.principal,
                        "subagent.cancel",
                        json!({ "subagent_id": spawned }),
                    )
                    .await?;
                    *log.cancel_answer.lock().unwrap_or_else(|p| p.into_inner()) = Some(answer);
                    // `parent` ends once it and everything below it have stopped.
                    let status = tokio::time::timeout(WAIT, async {
                        loop {
                            let (_, status) = mcp_call(
                                &cell,
                                &req.principal,
                                "subagent.status",
                                json!({ "subagent_id": spawned }),
                            )
                            .await?;
                            let item = status["subagents"][0].clone();
                            if ["completed", "failed", "cancelled"]
                                .contains(&item["state"].as_str().unwrap_or_default())
                            {
                                return Ok::<_, HarnessError>(item);
                            }
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    })
                    .await
                    .map_err(|_| HarnessError::ToolExecution("parent never ended".into()))??;
                    *log.final_status.lock().unwrap_or_else(|p| p.into_inner()) = Some(status);
                    Ok(outcome("turn done"))
                }
                "parent" if parent_finishes => Ok(outcome("parent done")),
                _ => {
                    if role == "grandchild" {
                        started.notify_one();
                    }
                    cancel.cancelled().await;
                    log.cancelled_roles
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(role);
                    Err(HarnessError::Cancelled)
                }
            }
        })
    }));
    let env = start_env(
        "api:ollama/test-model",
        EnvOptions {
            runner: Some(runner as Arc<dyn AgentRunner>),
            ..EnvOptions::default()
        },
    )
    .await?;
    let policy: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(env.db.clone()));
    let _ = cell.set((env.runtime.mcp_backend(), policy));

    let chat = new_chat(&env).await?;
    let mut rx = env.world_hub.subscribe();
    let scheduler = Arc::clone(&env.scheduler);
    let turn_chat = chat.clone();
    let turn =
        tokio::spawn(async move { scheduler.run_chat_turn(&turn_chat, "go".to_owned()).await });
    tokio::time::timeout(WAIT, grandchild_started.notified()).await?;
    if parent_finishes {
        let mut seen = Vec::new();
        wait_for_subagent_state(&mut rx, "parent", SessionState::WaitingSubagents, &mut seen)
            .await?;
    }
    go_cancel.notify_one();
    let result = tokio::time::timeout(WAIT, turn).await???;
    assert_eq!(result.final_state, SessionState::Completed);
    Ok(log)
}

fn cancelled_roles(log: &CascadeLog) -> Vec<&'static str> {
    let mut roles = log
        .cancelled_roles
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    roles.sort_unstable();
    roles
}

#[tokio::test]
async fn cancelling_a_running_subagent_cancels_its_subagents_and_theirs() -> Result<()> {
    let log = run_cancel_cascade(false).await?;
    let (is_error, answer) = log
        .cancel_answer
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .ok_or_else(|| anyhow!("no cancel answer"))?;
    assert!(!is_error, "{answer}");
    assert_eq!(answer["cancelled"], true);
    assert_eq!(answer["state"], "acting");
    assert_eq!(cancelled_roles(&log), ["child", "grandchild", "parent"]);
    let status = log
        .final_status
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .ok_or_else(|| anyhow!("no final status"))?;
    assert_eq!(status["state"], "cancelled");
    Ok(())
}

#[tokio::test]
async fn cancelling_a_waiting_subagent_cancels_its_subagents_and_ends_it_cancelled() -> Result<()> {
    let log = run_cancel_cascade(true).await?;
    let (is_error, answer) = log
        .cancel_answer
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .ok_or_else(|| anyhow!("no cancel answer"))?;
    assert!(!is_error, "{answer}");
    assert_eq!(answer["cancelled"], true);
    assert_eq!(answer["state"], "waiting_subagents");
    assert_eq!(cancelled_roles(&log), ["child", "grandchild"]);
    let status = log
        .final_status
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .ok_or_else(|| anyhow!("no final status"))?;
    assert_eq!(status["state"], "cancelled");
    // Its own answer stays visible.
    assert_eq!(status["output"], "parent done");
    Ok(())
}

/// Scripted OpenAI-compatible (`api:ollama/*`) responses, recorded request bodies.
struct ScriptedTransport {
    responses: Mutex<VecDeque<Value>>,
    bodies: Mutex<Vec<Value>>,
}

impl HttpExchangeTransport for ScriptedTransport {
    fn execute<'a>(
        &'a self,
        req: ResolvedHttpRequest,
    ) -> HttpBoxFuture<'a, std::result::Result<RawHttpResponse, VaultError>> {
        Box::pin(async move {
            let body = req
                .body
                .as_ref()
                .and_then(|b| serde_json::from_slice::<Value>(b.as_slice()).ok())
                .unwrap_or(Value::Null);
            self.bodies
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(body);
            let next = self
                .responses
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .pop_front()
                .ok_or_else(|| VaultError::HttpTransport("no scripted response left".into()))?;
            Ok(RawHttpResponse {
                status: http::StatusCode::OK,
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                body: serde_json::to_vec(&next).unwrap_or_default(),
            })
        })
    }
}

fn spawn_call(id: &str) -> Value {
    json!({ "choices": [{ "message": { "content": null, "tool_calls": [{
        "id": id,
        "type": "function",
        "function": {
            "name": "subagent.spawn",
            "arguments": json!({ "role": "digger", "prompt": "dig deeper" }).to_string(),
        }
    }]}}]})
}

fn final_text(text: &str) -> Value {
    json!({ "choices": [{ "message": { "content": text } }] })
}

#[tokio::test]
async fn api_harness_spawns_nested_subagents_through_the_subagent_manager() -> Result<()> {
    // The turn and subagents 1-4 each ask for a subagent; the fifth is refused (depth limit),
    // then every level answers in turn. The runs are sequential, so the script is ordered.
    let mut responses: Vec<Value> = (0..5).map(|i| spawn_call(&format!("c{i}"))).collect();
    for level in (1..=4).rev() {
        responses.push(final_text(&format!("level {level} done")));
    }
    responses.push(final_text("root done"));
    let transport = Arc::new(ScriptedTransport {
        responses: Mutex::new(responses.into()),
        bodies: Mutex::new(Vec::new()),
    });
    let store: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
    let leases = Arc::new(SecretLeaseManager::new(Arc::clone(&store)));
    let http_client = Arc::new(VaultHttpClient::new(
        Arc::clone(&leases),
        Arc::new(SecretScrubber::empty()),
        Arc::clone(&transport) as Arc<dyn HttpExchangeTransport>,
    ));
    let env = start_env(
        "api:ollama/test-model",
        EnvOptions {
            api: Some(ApiHarnessDeps {
                http_client,
                leases,
            }),
            ..EnvOptions::default()
        },
    )
    .await?;
    let chat = new_chat(&env).await?;
    let mut rx = env.world_hub.subscribe();
    let result = env
        .scheduler
        .run_chat_turn(&chat, "start".to_owned())
        .await?;
    assert_eq!(
        result.final_state,
        SessionState::Completed,
        "{}",
        result.output_text
    );
    assert_eq!(result.output_text, "root done");

    let bodies = transport
        .bodies
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    assert_eq!(bodies.len(), 10);
    // Subagents start with a fresh, focused conversation.
    let first_user = |body: &Value| -> String {
        body["messages"]
            .as_array()
            .and_then(|m| m.iter().find(|msg| msg["role"] == "user"))
            .and_then(|m| m["content"].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    assert_eq!(first_user(&bodies[0]), "start");
    assert!(first_user(&bodies[1]).contains("role `digger`"));
    // Level 4 got the depth refusal as its tool result; level 3 got level 4's answer.
    let tool_results = |body: &Value| -> Vec<String> {
        body["messages"]
            .as_array()
            .map(|m| {
                m.iter()
                    .filter(|msg| msg["role"] == "tool")
                    .filter_map(|msg| msg["content"].as_str().map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    assert!(tool_results(&bodies[5])[0].contains(DEPTH_ERROR));
    assert!(tool_results(&bodies[6])[0].contains("level 4 done"));
    assert!(tool_results(&bodies[9])[0].contains("level 1 done"));

    let deltas = collect_turn(&mut rx, &chat).await?;
    assert_depth_chain(&deltas, &chat);
    // A subagent's text is its answer to its parent, not session output.
    assert!(!deltas.iter().any(|d| matches!(d,
        WorldDelta::SessionOutputDelta { text, .. } if text.contains("level 1 done"))));
    drop(env.tmp);
    Ok(())
}

fn write_script(path: &Path, body: &str) -> Result<()> {
    std::fs::write(path, format!("#!/bin/sh\n{body}"))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

#[tokio::test]
async fn fake_codex_gets_the_core_mcp_server_and_spawns_a_subagent_through_it() -> Result<()> {
    if std::process::Command::new("perl")
        .args(["-MIO::Socket::UNIX", "-e", "1"])
        .status()
        .map(|s| !s.success())
        .unwrap_or(true)
    {
        eprintln!("skipping: perl with IO::Socket::UNIX is needed for the fake MCP bridge");
        return Ok(());
    }
    let bin = tempfile::tempdir()?;
    let log = bin.path().join("codex.log");
    let bridge_log = bin.path().join("bridge.log");

    // Fake `bot-swarm internal-mcp-stdio`: one real Core MCP call over the Unix socket,
    // authenticated with the forwarded per-run token.
    let bridge = bin.path().join("bot-swarm");
    write_script(
        &bridge,
        &format!(
            r#"echo "bridge argv=$* call=$BS_FAKE_CALL" >> "{blog}"
perl -MIO::Socket::UNIX -e '
my $s = IO::Socket::UNIX->new(Peer => $ENV{{BS_MCP_SOCK}}) or die "connect: $!";
my $call = $ENV{{BS_FAKE_CALL}} eq "spawn"
  ? q({{"name":"subagent.spawn","arguments":{{"role":"checker","prompt":"check the build"}}}})
  : q({{"name":"subagent.status","arguments":{{}}}});
$call =~ s/\}}$/,"_meta":{{"auth_token":"$ENV{{BS_MCP_TOKEN}}"}}}}/;
print $s qq({{"jsonrpc":"2.0","id":1,"method":"tools/call","params":$call}}\n);
my $line = <$s>; print $line;' | tee -a "{blog}"
"#,
            blog = bridge_log.display()
        ),
    )?;

    // Fake `codex exec --json`: records argv and env, starts the MCP server named by its `-c`
    // overrides with only the `env_vars` it lists (as codex does), then streams JSONL.
    write_script(
        &bin.path().join("codex"),
        &format!(
            r#"set -eu
{{ printf 'ARGV:'; for a in "$@"; do printf ' [%s]' "$a"; done; printf '\n'
  echo "SOCK=${{BS_MCP_SOCK:-unset}} TOKEN=$([ -n "${{BS_MCP_TOKEN:-}}" ] && echo set || echo unset) CODEX_HOME=${{CODEX_HOME:-unset}}"; }} >> "{log}"
cmd=""; envs=""; prev=""
for a in "$@"; do
  if [ "$prev" = "-c" ]; then
    case "$a" in
      mcp_servers.bot-swarm.command=*) cmd=$(printf '%s' "${{a#*=}}" | sed 's/^"//; s/"$//');;
      mcp_servers.bot-swarm.env_vars=*) envs="${{a#*=}}";;
    esac
  fi
  prev="$a"
done
[ "$envs" = '["BS_MCP_SOCK","BS_MCP_TOKEN"]' ] || {{ echo "bad env_vars: $envs" >&2; exit 3; }}
case "$*" in
  *"You are an ad-hoc subagent with the role"*) CALL=status; THREAD=codex_thread_sub; REPLY="build is green";;
  *"resume codex_thread_1"*) CALL=status; THREAD=codex_thread_1; REPLY="resumed";;
  *) CALL=spawn; THREAD=codex_thread_1; REPLY="";;
esac
OUT=$(env -i BS_MCP_SOCK="$BS_MCP_SOCK" BS_MCP_TOKEN="$BS_MCP_TOKEN" BS_FAKE_CALL="$CALL" PATH="$PATH" "$cmd" internal-mcp-stdio)
if [ "$CALL" = spawn ]; then
  case "$OUT" in *"build is green"*) REPLY="subagent says build is green";; *) REPLY="no subagent answer";; esac
fi
printf '{{"type":"thread.started","thread_id":"%s"}}\n' "$THREAD"
printf '%s\n' '{{"type":"item.started","item":{{"id":"i1","type":"mcp_tool_call","tool":"subagent.spawn","arguments":{{}}}}}}'
printf '%s\n' '{{"type":"item.completed","item":{{"id":"i1","type":"mcp_tool_call","status":"completed"}}}}'
printf '{{"type":"item.completed","item":{{"id":"i2","type":"agent_message","text":"%s"}}}}\n' "$REPLY"
"#,
            log = log.display()
        ),
    )?;

    let env = start_env(
        "cli:codex",
        EnvOptions {
            search_path: vec![bin.path().to_path_buf()],
            with_mcp: true,
            codex_signed_in: true,
            bot_swarm_bin: Some(bridge.clone()),
            ..EnvOptions::default()
        },
    )
    .await?;
    let socket = env
        .runtime
        .mcp_socket_path()
        .ok_or_else(|| anyhow!("Core MCP socket not bound"))?;
    let chat = new_chat(&env).await?;
    let mut rx = env.world_hub.subscribe();

    let first = env
        .scheduler
        .run_chat_turn(&chat, "hello".to_owned())
        .await?;
    assert_eq!(
        first.final_state,
        SessionState::Completed,
        "{}",
        first.output_text
    );
    assert_eq!(first.output_text, "subagent says build is green");
    let deltas = collect_turn(&mut rx, &chat).await?;
    let subs = spawned_subagents(&deltas);
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].role, "checker");
    assert_eq!(removed_subagents(&deltas), 1);

    // The second turn resumes the session's own codex thread, not the subagent's.
    let second = env
        .scheduler
        .run_chat_turn(&chat, "again".to_owned())
        .await?;
    assert_eq!(second.output_text, "resumed");

    let argv = std::fs::read_to_string(&log)?;
    // Prompts span several lines: split the log by invocation.
    let runs: Vec<&str> = argv.split("ARGV:").skip(1).collect();
    assert_eq!(runs.len(), 3, "{argv}");
    let expected_command = format!("[mcp_servers.bot-swarm.command=\"{}\"]", bridge.display());
    for run in &runs {
        assert!(run.starts_with(" [exec] [--json]"), "{run}");
        assert!(run.contains(&expected_command), "{run}");
        assert!(run.contains("[mcp_servers.bot-swarm.args=[\"internal-mcp-stdio\"]]"));
        assert!(
            !run.contains("BS_MCP_TOKEN="),
            "token must stay out of argv: {run}"
        );
    }
    assert!(!runs[0].contains("[resume]"));
    assert!(runs[1].contains("role `checker`") && !runs[1].contains("[resume]"));
    assert!(runs[2].contains("[resume] [codex_thread_1]"), "{}", runs[2]);
    let sock_line = format!("SOCK={} TOKEN=set", socket.display());
    assert_eq!(argv.matches(&sock_line).count(), 3, "{argv}");
    assert!(argv.contains("CODEX_HOME="));

    // Every bridge call authenticated and reached the subagent tools.
    let bridge_out = std::fs::read_to_string(&bridge_log)?;
    assert_eq!(
        bridge_out.matches("bridge argv=internal-mcp-stdio").count(),
        3
    );
    assert!(!bridge_out.contains("\"error\""), "{bridge_out}");
    assert!(!bridge_out.contains("isError\":true"), "{bridge_out}");
    assert!(bridge_out.contains("build is green"), "{bridge_out}");
    drop(env.tmp);
    Ok(())
}
