//! End-to-end tests of the production agent runtime: real `SessionScheduler` + `WorldHub` +
//! SQLite, with either a scripted fake `AgentRunner` or a fake `claude` executable driven
//! through the production CLI harness path.

use anyhow::{anyhow, Result};
use bs_core::{
    AllowAllV1PolicyGate, BackgroundSessionRequest, SessionScheduler, WorldHub,
    INTERRUPTED_BY_RESTART,
};
use bs_harnesses::{
    AgentRunner, BoxFuture, CancellationToken, HarnessError, HarnessEvent, TurnOutcome, TurnRequest,
};
use bs_mcp::{dispatch_tool_call, CallToolParams, McpSessionPrincipal};
use bs_proto::{
    ActivityKind, BotId, BotManifest, CliMode, HlcTimestamp, NodeId, PolicyGate, ProjectId,
    SessionId, SessionKind, SessionOutputChannel, SessionState, SubagentId, TriggerProvenance,
    WorldDelta, WorldEntity, WorldSubagent,
};
use bs_runtime::providers::SECRET_CLAUDE_OAUTH;
use bs_runtime::{
    AgentRuntime, ProviderAuth, ProviderAuthConfig, RuntimeConfig, RuntimeDeps, SandboxChoice,
    ScrubberProvider, HARNESS_SESSION_EVENT_ROLE,
};
use bs_sandbox::DirectUnsandboxedTestRunner;
use bs_storage::{
    AppPaths, BotRecord, ConfigTrustVerifier, GroupMessageRecord, NewSessionEvent, SessionRecord,
    StorageDb, StoredTrustStatus,
};
use bs_vault::{InMemorySecretStore, SecretScrubber, SecretStore};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};
use zeroize::Zeroizing;

const BOT: &str = "bot_main";
const WAIT: Duration = Duration::from_secs(10);
/// Fake Claude subscription token stored by the default test sign-in.
const TEST_TOKEN: &str = "sk-ant-oat01-TESTtoken_0123456789abcdefghijklmnopqrstuv";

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
    bot_workspace: PathBuf,
}

struct EnvOptions {
    harness: &'static str,
    runner: Option<Arc<dyn AgentRunner>>,
    sandbox: SandboxChoice,
    search_path: Vec<PathBuf>,
    with_mcp: bool,
    /// Parent for the test's temp root (defaults to the system temp dir).
    tmp_in: Option<PathBuf>,
    /// Provider sign-in: `Some(token)` signs Claude in with that token, `None` leaves it
    /// signed out.
    claude_token: Option<String>,
    /// Build the runtime without provider sign-in at all.
    no_providers: bool,
    /// Output scrubber of the runtime (default: an empty, complete one).
    scrubber: Option<ScrubberProvider>,
}

impl Default for EnvOptions {
    fn default() -> Self {
        Self {
            harness: "cli:claude",
            runner: None,
            sandbox: SandboxChoice::Runner(Arc::new(DirectUnsandboxedTestRunner::new_for_tests())),
            search_path: Vec::new(),
            with_mcp: false,
            tmp_in: None,
            claude_token: Some(TEST_TOKEN.to_owned()),
            no_providers: false,
            scrubber: None,
        }
    }
}

async fn setup_db(tmp: &Path, harness: &str) -> Result<(AppPaths, StorageDb, PathBuf)> {
    let paths = AppPaths::new(tmp.join("bshome"));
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
    // The executor checks the pinned `bot.toml` on disk before every turn (`SEC-S2`).
    let bot_toml = bot_workspace.join("bot.toml");
    std::fs::write(&bot_toml, toml::to_string(&manifest)?)?;
    ConfigTrustVerifier::trust_file(&db, &bot_toml, "user").await?;
    db.bots()
        .upsert_bot(&BotRecord {
            scope_project_id: None,
            bot_id: BotId::new(BOT),
            workspace_path: bot_workspace.to_string_lossy().into_owned(),
            manifest,
            trust_status: StoredTrustStatus::Trusted,
            paused: false,
            updated_at_ms: 1,
        })
        .await?;
    Ok((paths, db, bot_workspace))
}

async fn start_env_with_db(
    tmp: tempfile::TempDir,
    paths: AppPaths,
    db: StorageDb,
    bot_workspace: PathBuf,
    opts: EnvOptions,
) -> Result<Env> {
    let node_id = NodeId::new("node_test");
    let world_hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
    world_hub.hydrate_from_storage(&db).await?;
    let policy_gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
    let providers = if opts.no_providers {
        None
    } else {
        let store = Arc::new(InMemorySecretStore::new());
        if let Some(token) = &opts.claude_token {
            store.put_secret(SECRET_CLAUDE_OAUTH, Zeroizing::new(token.clone()))?;
        }
        Some(Arc::new(ProviderAuth::new(
            ProviderAuthConfig::new(paths.home_dir(), opts.search_path.clone()),
            store as Arc<dyn SecretStore>,
        )))
    };
    let config = RuntimeConfig {
        bot_swarm_home: paths.home_dir().to_path_buf(),
        user_home: Some(tmp.path().join("home")),
        mcp_socket_path: opts.with_mcp.then(|| tmp.path().join("mcp.sock")),
        bot_swarm_bin: PathBuf::from("/bin/echo"),
        search_path: opts.search_path,
        default_harness: "cli:claude".to_owned(),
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
            scrubber: opts
                .scrubber
                .clone()
                .unwrap_or_else(|| Arc::new(|| Arc::new(SecretScrubber::empty()))),
            sandbox: opts.sandbox,
            api: None,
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
    for bot in db.bots().list_all_bots().await? {
        scheduler.register_bot(
            bot.scope_project_id,
            bot.bot_id,
            bot.manifest,
            Some(PathBuf::from(bot.workspace_path)),
        );
    }
    Ok(Env {
        tmp,
        db,
        world_hub,
        scheduler,
        runtime,
        bot_workspace,
    })
}

async fn start_env(opts: EnvOptions) -> Result<Env> {
    let tmp = match &opts.tmp_in {
        Some(dir) => {
            std::fs::create_dir_all(dir)?;
            tempfile::tempdir_in(dir)?
        }
        None => tempfile::tempdir()?,
    };
    let (paths, db, bot_ws) = setup_db(tmp.path(), opts.harness).await?;
    let env = start_env_with_db(tmp, paths, db, bot_ws, opts).await?;
    env.runtime.start(&env.scheduler, None, None).await?;
    Ok(env)
}

/// Collects deltas until `SessionTurnFinished` for `session_id`.
async fn collect_turn(
    rx: &mut broadcast::Receiver<WorldDelta>,
    session_id: &SessionId,
) -> Result<(Vec<WorldDelta>, SessionState, String)> {
    let mut seen = Vec::new();
    tokio::time::timeout(WAIT, async {
        loop {
            let delta = rx.recv().await.map_err(|e| anyhow!("delta stream: {e}"))?;
            if let WorldDelta::SessionTurnFinished {
                session_id: sid,
                final_state,
                output_text,
                ..
            } = &delta
            {
                if sid == session_id {
                    let out = (seen, *final_state, output_text.clone());
                    return Ok(out);
                }
            }
            seen.push(delta);
        }
    })
    .await
    .map_err(|_| anyhow!("timed out waiting for turn on {session_id}"))?
}

fn assistant_text(deltas: &[WorldDelta], session_id: &SessionId) -> String {
    deltas
        .iter()
        .filter_map(|d| match d {
            WorldDelta::SessionOutputDelta {
                session_id: sid,
                channel: SessionOutputChannel::Assistant,
                text,
                ..
            } if sid == session_id => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("|")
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

fn streaming_runner() -> Arc<ScriptedRunner> {
    ScriptedRunner::new(Box::new(|req, tx, _cancel| {
        Box::pin(async move {
            let sub = SubagentId::new_ulid();
            let _ = tx
                .send(HarnessEvent::ExternalSessionId("ext_123".to_owned()))
                .await;
            let _ = tx
                .send(HarnessEvent::ThinkingDelta("planning".to_owned()))
                .await;
            let _ = tx
                .send(HarnessEvent::ToolStarted {
                    call_id: "c1".to_owned(),
                    tool_name: "Edit".to_owned(),
                    activity_kind: ActivityKind::Editing,
                    summary: "Edit(x)".to_owned(),
                    detail: None,
                })
                .await;
            let _ = tx
                .send(HarnessEvent::SubagentSpawned(WorldSubagent {
                    id: sub.clone(),
                    session_id: req.principal.session_id.clone(),
                    parent_subagent_id: None,
                    role: "explorer".to_owned(),
                    state: SessionState::Acting,
                    activity: ActivityKind::Reading,
                }))
                .await;
            let _ = tx
                .send(HarnessEvent::SubagentFinished {
                    subagent_id: sub,
                    status: SessionState::Completed,
                })
                .await;
            let _ = tx
                .send(HarnessEvent::ToolFinished {
                    call_id: "c1".to_owned(),
                    tool_name: "Edit".to_owned(),
                    is_error: false,
                    output: None,
                })
                .await;
            let _ = tx
                .send(HarnessEvent::AssistantMessage("Hello there".to_owned()))
                .await;
            Ok(TurnOutcome {
                final_message: "Hello there".to_owned(),
                external_session_id: Some("ext_123".to_owned()),
                tool_calls_executed: 1,
                cancelled: false,
            })
        })
    }))
}

fn delta_runner() -> Arc<ScriptedRunner> {
    ScriptedRunner::new(Box::new(|_req, tx, _cancel| {
        Box::pin(async move {
            let usage = |input, output| bs_proto::TokenUsage {
                input_tokens: input,
                output_tokens: output,
                ..bs_proto::TokenUsage::default()
            };
            let events = [
                HarnessEvent::ThinkingTextDelta("plan".to_owned()),
                HarnessEvent::ThinkingTextDelta("ning".to_owned()),
                HarnessEvent::AssistantTextDelta("Hel".to_owned()),
                HarnessEvent::TokenUsage {
                    model: Some("model-a".to_owned()),
                    usage: usage(10, 2),
                },
                HarnessEvent::AssistantTextDelta("lo there".to_owned()),
                HarnessEvent::TokenUsage {
                    model: Some("model-a".to_owned()),
                    usage: usage(5, 1),
                },
                HarnessEvent::TokenUsage {
                    model: None,
                    usage: usage(1, 1),
                },
                // Repeats the streamed text: must not be shown twice.
                HarnessEvent::AssistantMessage("Hello there".to_owned()),
            ];
            for ev in events {
                let _ = tx.send(ev).await;
            }
            Ok(TurnOutcome {
                final_message: "Hello there".to_owned(),
                external_session_id: None,
                tool_calls_executed: 0,
                cancelled: false,
            })
        })
    }))
}

#[tokio::test]
async fn streamed_deltas_are_not_duplicated_and_token_usage_is_recorded() -> Result<()> {
    let env = start_env(EnvOptions {
        runner: Some(delta_runner() as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let mut rx = env.world_hub.subscribe();

    let done = env
        .scheduler
        .submit_chat_turn(&chat, "hi".to_owned())
        .await?;
    let (deltas, final_state, output) = collect_turn(&mut rx, &chat).await?;
    assert_eq!(final_state, SessionState::Completed);
    assert_eq!(output, "Hello there");
    done.await??;

    let chunks: Vec<(SessionOutputChannel, String, bool)> = deltas
        .iter()
        .filter_map(|d| match d {
            WorldDelta::SessionOutputDelta {
                session_id,
                channel,
                text,
                continuation,
                ..
            } if *session_id == chat => Some((*channel, text.clone(), *continuation)),
            _ => None,
        })
        .collect();
    assert_eq!(
        chunks,
        vec![
            (SessionOutputChannel::Thinking, "plan".to_owned(), false),
            (SessionOutputChannel::Thinking, "ning".to_owned(), true),
            (SessionOutputChannel::Assistant, "Hel".to_owned(), false),
            (SessionOutputChannel::Assistant, "lo there".to_owned(), true),
        ]
    );

    // Live total in the World Graph, kept after the scheduler's final session update.
    let expected_total = bs_proto::TokenUsage {
        input_tokens: 16,
        output_tokens: 4,
        ..bs_proto::TokenUsage::default()
    };
    let snapshot = env.world_hub.snapshot();
    let session = snapshot
        .sessions
        .iter()
        .find(|s| s.id == chat)
        .ok_or_else(|| anyhow!("session missing from snapshot"))?;
    assert_eq!(session.token_usage, Some(expected_total));

    // Stored per turn and model.
    let rows = env.db.token_usage().list_for_session(&chat).await?;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r.bot_id == Some(BotId::new(BOT))));
    assert!(rows.iter().all(|r| r.harness == "cli:claude"));
    let model_a = rows
        .iter()
        .find(|r| r.model.as_deref() == Some("model-a"))
        .ok_or_else(|| anyhow!("model-a row missing"))?;
    assert_eq!(model_a.usage.input_tokens, 15);
    assert_eq!(model_a.usage.output_tokens, 3);
    assert_eq!(rows[0].turn_id, rows[1].turn_id);

    // A fresh hub hydrated from storage shows the same total.
    let hydrated = WorldHub::with_local_node_id(NodeId::new("node_hydrate"));
    hydrated.hydrate_from_storage(&env.db).await?;
    let restored = hydrated
        .snapshot()
        .sessions
        .into_iter()
        .find(|s| s.id == chat)
        .and_then(|s| s.token_usage);
    assert_eq!(restored, Some(expected_total));
    Ok(())
}

#[tokio::test]
async fn harness_events_stream_as_world_deltas_and_resume_next_turn() -> Result<()> {
    let runner = streaming_runner();
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        with_mcp: true,
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let mut rx = env.world_hub.subscribe();

    let done = env
        .scheduler
        .submit_chat_turn(&chat, "hi".to_owned())
        .await?;
    let (deltas, final_state, output) = collect_turn(&mut rx, &chat).await?;
    assert_eq!(final_state, SessionState::Completed);
    assert_eq!(output, "Hello there");
    assert_eq!(assistant_text(&deltas, &chat), "Hello there");
    assert!(deltas.iter().any(|d| matches!(d,
        WorldDelta::SessionOutputDelta { channel: SessionOutputChannel::Thinking, text, .. } if text == "planning")));
    assert!(deltas.iter().any(|d| matches!(d,
        WorldDelta::EntityUpserted { entity: WorldEntity::Session(s) }
            if s.id == chat && s.state == SessionState::Acting && s.activity == ActivityKind::Editing)));
    assert!(deltas.iter().any(|d| matches!(d,
        WorldDelta::EntityUpserted { entity: WorldEntity::Subagent(s) } if s.role == "explorer")));
    assert!(deltas.iter().any(|d| matches!(
        d,
        WorldDelta::EntityRemoved {
            entity_kind: bs_proto::WorldEntityKind::Subagent,
            ..
        }
    )));
    let result = done.await??;
    assert_eq!(result.final_state, SessionState::Completed);

    // The request carried the bot preamble context, workspace, sandbox policy, and MCP token.
    // A chat without a Project runs in the default working folder.
    let first = runner.requests().remove(0);
    assert_eq!(first.harness, "cli:claude");
    assert_eq!(
        first.workspace_root,
        AppPaths::new(env.tmp.path().join("bshome")).default_workdir()
    );
    assert!(first.allow_network_in_sandbox);
    assert!(first.mcp_token.is_some(), "per-turn MCP token issued");
    assert_eq!(first.mcp_sock_path, env.runtime.mcp_socket_path());
    assert!(first.mcp_sock_path.as_ref().is_some_and(|p| p.exists()));
    assert!(first.denied_paths.iter().any(|p| p.ends_with(".ssh")));
    assert!(first.external_session_id.is_none());

    // External session id was persisted and is resumed on the next chat turn.
    let events = env
        .db
        .sessions()
        .list_session_events(&chat, None, None)
        .await?;
    assert!(events.iter().any(|e| e.role == HARNESS_SESSION_EVENT_ROLE));
    env.scheduler
        .run_chat_turn(&chat, "again".to_owned())
        .await?;
    let second = runner.requests().remove(1);
    assert_eq!(second.external_session_id.as_deref(), Some("ext_123"));
    Ok(())
}

/// The agent CLI session id is kept per Bot Swarm session: after `/new`, the first turn of
/// the new chat starts a fresh CLI conversation (no `--resume`), and the older chat, reopened,
/// resumes its own conversation.
#[tokio::test]
async fn a_session_from_new_starts_a_fresh_cli_conversation() -> Result<()> {
    let runner = streaming_runner();
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    let bot = BotId::new(BOT);
    let old = env
        .scheduler
        .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
        .await?
        .session_id;
    let first = env.scheduler.run_chat_turn(&old, "hi".to_owned()).await?;
    assert_eq!(
        first.final_state,
        SessionState::Completed,
        "{}",
        first.output_text
    );
    env.scheduler
        .run_chat_turn(&old, "again".to_owned())
        .await?;
    assert_eq!(
        runner.requests()[1].external_session_id.as_deref(),
        Some("ext_123"),
        "the same session resumes its CLI conversation"
    );

    let new = env
        .scheduler
        .start_new_direct_chat(None, bot, "Chat".to_owned())
        .await?;
    assert!(!new.reused);
    assert_ne!(new.session_id, old);
    let fresh = env
        .scheduler
        .run_chat_turn(&new.session_id, "fresh".to_owned())
        .await?;
    assert_eq!(
        fresh.final_state,
        SessionState::Completed,
        "{}",
        fresh.output_text
    );
    let requests = runner.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[2].external_session_id, None,
        "no --resume after /new"
    );
    assert_eq!(requests[2].principal.session_id, new.session_id);

    env.scheduler.run_chat_turn(&old, "back".to_owned()).await?;
    let requests = runner.requests();
    assert_eq!(requests[3].principal.session_id, old);
    assert_eq!(
        requests[3].external_session_id.as_deref(),
        Some("ext_123"),
        "the older chat resumes its own CLI conversation"
    );
    Ok(())
}

/// The user deny list and the CLI run mode are read from `state.db` for every CLI turn.
#[tokio::test]
async fn user_deny_list_and_cli_mode_apply_to_every_cli_turn() -> Result<()> {
    let runner = streaming_runner();
    // Looks like a kernel sandbox to the planner; never spawned because the runner is injected.
    let kernel = bs_sandbox::KernelSandboxRunner::nono_cli("/nonexistent/nono");
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        sandbox: SandboxChoice::Runner(Arc::new(kernel)),
        ..EnvOptions::default()
    })
    .await?;
    let home = env.tmp.path().join("home");
    bs_runtime::sandbox_policy::add_user_deny(&env.db, "test", "~/work/secret", "client keys")
        .await?;
    // An entry that contains the Bot's own workspace must not lock the Bot out of it.
    let tmp_root = env.tmp.path().to_string_lossy().into_owned();
    bs_runtime::sandbox_policy::add_user_deny(&env.db, "test", &tmp_root, "too broad").await?;

    let chat = new_chat(&env).await?;
    env.scheduler.run_chat_turn(&chat, "one".to_owned()).await?;
    let first = runner.requests().remove(0);
    let canon = bs_sandbox::canonicalize_best_effort;
    assert!(first
        .denied_paths
        .contains(&canon(&home.join("work/secret"))));
    assert!(
        first.denied_paths.contains(&canon(&home.join(".kube"))),
        "seeded personal-data entries are enforced: {:?}",
        first.denied_paths
    );
    assert!(!first.denied_paths.contains(&canon(env.tmp.path())));
    assert!(first.denied_paths.iter().any(|p| p.ends_with(".ssh")));
    assert!(first.skip_permission_prompts, "full access is the default");

    // Changes apply to the next turn without a restart.
    bs_runtime::sandbox_policy::remove_user_deny(&env.db, "test", "~/work/secret").await?;
    bs_runtime::sandbox_policy::set_cli_mode_default(&env.db, "test", CliMode::CliDefault).await?;
    env.scheduler.run_chat_turn(&chat, "two".to_owned()).await?;
    let second = runner.requests().remove(1);
    assert!(!second
        .denied_paths
        .contains(&canon(&home.join("work/secret"))));
    assert!(!second.skip_permission_prompts);
    Ok(())
}

/// The Bot's `model` and `effort` reach every CLI turn; a change applies to the next turn.
#[tokio::test]
async fn bot_model_and_effort_apply_to_the_next_cli_turn() -> Result<()> {
    let runner = streaming_runner();
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let set = |model: Option<&'static str>, effort| {
        let db = env.db.clone();
        async move {
            let mut rec = db
                .bots()
                .get_bot(None, &BotId::new(BOT))
                .await?
                .ok_or_else(|| anyhow!("missing bot"))?;
            rec.manifest.model = model.map(ToOwned::to_owned);
            rec.manifest.effort = effort;
            db.bots().upsert_bot(&rec).await?;
            anyhow::Ok(())
        }
    };

    env.scheduler.run_chat_turn(&chat, "one".to_owned()).await?;
    let first = runner.requests().remove(0);
    assert_eq!((first.model, first.effort), (None, None));

    set(
        Some("claude-fable-5-2"),
        Some(bs_proto::ReasoningEffort::High),
    )
    .await?;
    env.scheduler.run_chat_turn(&chat, "two".to_owned()).await?;
    let second = runner.requests().remove(1);
    assert_eq!(second.model.as_deref(), Some("claude-fable-5-2"));
    assert_eq!(second.effort, Some(bs_proto::ReasoningEffort::High));

    // A name that could be read as an option never reaches the command line.
    set(Some("--dangerously-skip-permissions"), None).await?;
    let result = env
        .scheduler
        .run_chat_turn(&chat, "three".to_owned())
        .await?;
    assert_eq!(result.final_state, SessionState::Failed);
    assert!(
        result.output_text.contains("bot.toml `model`"),
        "{}",
        result.output_text
    );
    assert_eq!(runner.requests().len(), 2);
    Ok(())
}

/// Without an OS kernel sandbox the CLI never gets full access, whatever the mode says.
#[tokio::test]
async fn cli_full_access_requires_a_kernel_sandbox() -> Result<()> {
    let runner = streaming_runner();
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert!(!runner.requests().remove(0).skip_permission_prompts);
    Ok(())
}

#[tokio::test]
async fn runner_failure_is_reported_honestly() -> Result<()> {
    let runner = ScriptedRunner::new(Box::new(|_req, tx, _cancel| {
        Box::pin(async move {
            let _ = tx
                .send(HarnessEvent::AssistantMessage("partial".to_owned()))
                .await;
            Err(HarnessError::ToolExecution(
                "CLI harness `claude` exited with status 1: auth expired".to_owned(),
            ))
        })
    }));
    let env = start_env(EnvOptions {
        runner: Some(runner as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let mut rx = env.world_hub.subscribe();
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(result.final_state, SessionState::Failed);
    assert!(
        result.output_text.contains("auth expired"),
        "{}",
        result.output_text
    );
    let (_, state, text) = collect_turn(&mut rx, &chat).await?;
    assert_eq!(state, SessionState::Failed);
    assert!(text.contains("auth expired"));
    let rec = env
        .db
        .sessions()
        .get_session(&chat)
        .await?
        .ok_or_else(|| anyhow!("missing"))?;
    assert_eq!(rec.state, SessionState::Failed);
    Ok(())
}

#[tokio::test]
async fn empty_output_is_not_reported_as_completion() -> Result<()> {
    let runner = ScriptedRunner::new(Box::new(|_req, _tx, _cancel| {
        Box::pin(async move {
            Ok(TurnOutcome {
                final_message: "  ".to_owned(),
                external_session_id: None,
                tool_calls_executed: 0,
                cancelled: false,
            })
        })
    }));
    let env = start_env(EnvOptions {
        runner: Some(runner as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(result.final_state, SessionState::Failed);
    assert!(result.output_text.contains("without producing any output"));
    Ok(())
}

fn wait_for_cancel_runner(started: Arc<tokio::sync::Notify>) -> Arc<ScriptedRunner> {
    ScriptedRunner::new(Box::new(move |req, _tx, cancel| {
        let started = Arc::clone(&started);
        Box::pin(async move {
            started.notify_one();
            tokio::select! {
                _ = cancel.cancelled() => Err(HarnessError::Cancelled),
                _ = tokio::time::sleep(Duration::from_secs(30)) => Ok(TurnOutcome {
                    final_message: format!("finished: {}", req.prompt),
                    external_session_id: None,
                    tool_calls_executed: 0,
                    cancelled: false,
                }),
            }
        })
    }))
}

#[tokio::test]
async fn cancel_stops_the_running_harness() -> Result<()> {
    let started = Arc::new(tokio::sync::Notify::new());
    let runner = wait_for_cancel_runner(Arc::clone(&started));
    let env = start_env(EnvOptions {
        runner: Some(runner as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    let mut rx = env.world_hub.subscribe();
    let task = env
        .scheduler
        .start_background_session(BackgroundSessionRequest {
            project_id: None,
            bot_id: Some(BotId::new(BOT)),
            kind: SessionKind::Task,
            title: "long".to_owned(),
            prompt: "do it".to_owned(),
            distilled_brief: None,
            context_refs: Vec::new(),
            workflow_id: None,
            isolate_worktree: false,
            trigger_provenance: None,
        })
        .await?;
    tokio::time::timeout(WAIT, started.notified()).await?;
    env.scheduler.cancel_session(&task).await?;
    let (_, state, _) = collect_turn(&mut rx, &task).await?;
    assert_eq!(state, SessionState::Cancelled);
    let rec = env
        .db
        .sessions()
        .get_session(&task)
        .await?
        .ok_or_else(|| anyhow!("missing"))?;
    assert_eq!(rec.state, SessionState::Cancelled);
    Ok(())
}

#[tokio::test]
async fn steer_restarts_the_turn_with_guidance() -> Result<()> {
    let started = Arc::new(tokio::sync::Notify::new());
    let calls = Arc::new(Mutex::new(0usize));
    let calls_c = Arc::clone(&calls);
    let started_c = Arc::clone(&started);
    let runner = ScriptedRunner::new(Box::new(move |req, _tx, cancel| {
        let started = Arc::clone(&started_c);
        let calls = Arc::clone(&calls_c);
        Box::pin(async move {
            let n = {
                let mut g = calls.lock().unwrap_or_else(|p| p.into_inner());
                *g += 1;
                *g
            };
            if n == 1 {
                started.notify_one();
                cancel.cancelled().await;
                return Err(HarnessError::Cancelled);
            }
            Ok(TurnOutcome {
                final_message: format!("steered result for: {}", req.prompt),
                external_session_id: None,
                tool_calls_executed: 0,
                cancelled: false,
            })
        })
    }));
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    let mut rx = env.world_hub.subscribe();
    let task = env
        .scheduler
        .start_background_session(BackgroundSessionRequest {
            project_id: None,
            bot_id: Some(BotId::new(BOT)),
            kind: SessionKind::Task,
            title: "steerable".to_owned(),
            prompt: "write docs".to_owned(),
            distilled_brief: None,
            context_refs: Vec::new(),
            workflow_id: None,
            isolate_worktree: false,
            trigger_provenance: None,
        })
        .await?;
    tokio::time::timeout(WAIT, started.notified()).await?;
    env.scheduler
        .steer_session(&task, "use British spelling".to_owned())
        .await?;
    let (_, state, output) = collect_turn(&mut rx, &task).await?;
    assert_eq!(state, SessionState::Completed);
    assert!(output.contains("use British spelling"), "{output}");
    assert!(
        output.contains("write docs"),
        "original prompt kept: {output}"
    );
    assert_eq!(runner.requests().len(), 2);
    Ok(())
}

#[tokio::test]
async fn missing_kernel_sandbox_fails_closed() -> Result<()> {
    let env = start_env(EnvOptions {
        sandbox: SandboxChoice::Unavailable("sandbox-exec not found".to_owned()),
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(result.final_state, SessionState::Failed);
    assert!(
        result.output_text.contains("fails closed"),
        "{}",
        result.output_text
    );
    assert!(result.output_text.contains("sandbox-exec not found"));
    assert!(env.runtime.sandbox_status().is_err());
    Ok(())
}

/// Review-3 S-M13: when a stored secret could not be read, the output scrubber cannot redact
/// it, so the turn is refused instead of running with partial redaction.
#[tokio::test]
async fn unreadable_secret_refuses_the_turn() -> Result<()> {
    let runner = ScriptedRunner::new(Box::new(|_req, _tx, _cancel| {
        Box::pin(async {
            Err(HarnessError::ToolExecution(
                "the harness must not run".to_owned(),
            ))
        })
    }));
    let env = start_env(EnvOptions {
        runner: Some(Arc::clone(&runner) as Arc<dyn AgentRunner>),
        scrubber: Some(Arc::new(|| {
            Arc::new(
                SecretScrubber::empty()
                    .with_incomplete("the stored secret(s) gh_token could not be read"),
            )
        })),
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(result.final_state, SessionState::Failed);
    assert!(
        result.output_text.contains("gh_token could not be read"),
        "{}",
        result.output_text
    );
    assert!(runner.requests().is_empty(), "the harness must not run");
    Ok(())
}

#[tokio::test]
async fn missing_cli_binary_fails_with_clear_error() -> Result<()> {
    let empty = tempfile::tempdir()?;
    let env = start_env(EnvOptions {
        search_path: vec![empty.path().to_path_buf()],
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(result.final_state, SessionState::Failed);
    assert!(
        result.output_text.contains("`claude` CLI was not found"),
        "{}",
        result.output_text
    );
    Ok(())
}

#[tokio::test]
async fn unsupported_harness_fails_with_clear_error() -> Result<()> {
    let env = start_env(EnvOptions {
        harness: "cli:cursor",
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(result.final_state, SessionState::Failed);
    assert!(
        result.output_text.contains("Unsupported harness"),
        "{}",
        result.output_text
    );
    Ok(())
}

fn write_fake_claude(dir: &Path, body: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("claude");
    std::fs::write(&path, format!("#!/bin/sh\n{body}"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    Ok(path)
}

#[tokio::test]
async fn fake_claude_cli_streams_through_production_executor() -> Result<()> {
    let tmp_bin = tempfile::tempdir()?;
    let argv_log = tmp_bin.path().join("argv.log");
    // Emits the stream-json format the claude adapter parses; the reply echoes whether the
    // `--resume` flag was passed so the second turn proves session continuity.
    let script = format!(
        r#"set -eu
printf '%s\n' "$*" >> "{log}"
case "$*" in *"--resume claude_sess_1"*) REPLY="resumed reply";; *) REPLY="first reply";; esac
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"claude_sess_1"}}'
printf '%s\n' '{{"type":"assistant","message":{{"content":[{{"type":"thinking","thinking":"Considering"}},{{"type":"tool_use","id":"tu_1","name":"Read","input":{{"file_path":"SOUL.md"}}}}]}}}}'
printf '%s\n' '{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"tu_1","is_error":false}}]}}}}'
printf '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"%s"}}]}}}}\n' "$REPLY"
printf '{{"type":"result","subtype":"success","is_error":false,"session_id":"claude_sess_1","result":"%s"}}\n' "$REPLY"
"#,
        log = argv_log.display()
    );
    write_fake_claude(tmp_bin.path(), &script)?;

    let env = start_env(EnvOptions {
        search_path: vec![tmp_bin.path().to_path_buf()],
        with_mcp: true,
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let mut rx = env.world_hub.subscribe();

    let first = env
        .scheduler
        .run_chat_turn(&chat, "hello".to_owned())
        .await?;
    assert_eq!(first.final_state, SessionState::Completed);
    assert_eq!(first.output_text, "first reply");
    let (deltas, state, output) = collect_turn(&mut rx, &chat).await?;
    assert_eq!(state, SessionState::Completed);
    assert_eq!(output, "first reply");
    assert_eq!(assistant_text(&deltas, &chat), "first reply");
    assert!(deltas.iter().any(|d| matches!(d,
        WorldDelta::SessionOutputDelta { channel: SessionOutputChannel::Thinking, text, .. } if text == "Considering")));
    assert!(deltas.iter().any(|d| matches!(d,
        WorldDelta::EntityUpserted { entity: WorldEntity::Session(s) }
            if s.id == chat && s.activity == ActivityKind::Reading)));

    let second = env
        .scheduler
        .run_chat_turn(&chat, "again".to_owned())
        .await?;
    assert_eq!(second.output_text, "resumed reply");

    let argv = std::fs::read_to_string(&argv_log)?;
    // The system preamble is an argument and may span several lines, so split the log by
    // invocation, not by line.
    let calls: Vec<&str> = argv.split("-p --verbose").skip(1).collect();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].contains("--output-format stream-json --mcp-config"));
    assert!(!calls[0].contains("--resume"));
    assert!(calls[1].contains("--resume claude_sess_1"));

    let rec = env
        .db
        .sessions()
        .get_session(&chat)
        .await?
        .ok_or_else(|| anyhow!("missing"))?;
    assert_eq!(rec.state, SessionState::Completed);
    drop(env.tmp);
    Ok(())
}

#[tokio::test]
async fn fake_claude_nonzero_exit_fails_with_stderr() -> Result<()> {
    let tmp_bin = tempfile::tempdir()?;
    write_fake_claude(
        tmp_bin.path(),
        r#"printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"Starting"}]}}'
echo "Invalid API key - please run /login" >&2
exit 1
"#,
    )?;
    let env = start_env(EnvOptions {
        search_path: vec![tmp_bin.path().to_path_buf()],
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(result.final_state, SessionState::Failed);
    assert!(
        result.output_text.contains("Invalid API key"),
        "{}",
        result.output_text
    );
    Ok(())
}

#[tokio::test]
async fn fake_claude_error_result_fails_even_with_exit_zero() -> Result<()> {
    let tmp_bin = tempfile::tempdir()?;
    write_fake_claude(
        tmp_bin.path(),
        r#"printf '%s\n' '{"type":"result","subtype":"error_max_turns","is_error":true,"session_id":"s1","result":""}'
exit 0
"#,
    )?;
    let env = start_env(EnvOptions {
        search_path: vec![tmp_bin.path().to_path_buf()],
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(result.final_state, SessionState::Failed);
    assert!(
        result.output_text.contains("error_max_turns"),
        "{}",
        result.output_text
    );
    Ok(())
}

#[tokio::test]
async fn claude_turn_gets_app_credential_in_env() -> Result<()> {
    let tmp_bin = tempfile::tempdir()?;
    let log = tmp_bin.path().join("env.log");
    // Records argv and the auth environment, then echoes the token to prove scrubbing.
    let script = format!(
        r#"{{ echo "argv=$*"; echo "CONFIG=$CLAUDE_CONFIG_DIR"; echo "APIKEY=${{ANTHROPIC_API_KEY:-unset}}"; case "$CLAUDE_CODE_OAUTH_TOKEN" in sk-ant-oat01-TEST*) echo "token=present";; *) echo "token=missing";; esac; }} >> "{log}"
echo "debug: $CLAUDE_CODE_OAUTH_TOKEN" >&2
printf '{{"type":"result","subtype":"success","is_error":false,"session_id":"s1","result":"tok=%s"}}\n' "$CLAUDE_CODE_OAUTH_TOKEN"
"#,
        log = log.display()
    );
    write_fake_claude(tmp_bin.path(), &script)?;
    let env = start_env(EnvOptions {
        search_path: vec![tmp_bin.path().to_path_buf()],
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(
        result.final_state,
        SessionState::Completed,
        "{}",
        result.output_text
    );
    assert!(
        !result.output_text.contains(TEST_TOKEN),
        "the credential must be scrubbed from output: {}",
        result.output_text
    );
    assert!(
        result.output_text.contains("<REDACTED:"),
        "{}",
        result.output_text
    );

    let logged = std::fs::read_to_string(&log)?;
    assert!(logged.contains("token=present"), "{logged}");
    assert!(logged.contains("APIKEY=unset"), "{logged}");
    let config_dir = env
        .tmp
        .path()
        .join("bshome")
        .join("providers")
        .join("claude")
        .join("config");
    assert!(
        logged.contains(&format!("CONFIG={}", config_dir.display())),
        "{logged}"
    );
    // Full access needs a real kernel sandbox (see `cli_full_access_requires_a_kernel_sandbox`);
    // this test runs the fake CLI under the unsandboxed test runner, so prompts stay on.
    assert!(
        !logged.contains("bypassPermissions"),
        "no full access without a kernel sandbox: {logged}"
    );
    assert!(!logged.contains(TEST_TOKEN), "token must never be in argv");
    Ok(())
}

#[tokio::test]
async fn claude_turn_without_sign_in_fails_with_sign_in_hint() -> Result<()> {
    let tmp_bin = tempfile::tempdir()?;
    write_fake_claude(tmp_bin.path(), "echo should-not-run; exit 0\n")?;
    let env = start_env(EnvOptions {
        search_path: vec![tmp_bin.path().to_path_buf()],
        claude_token: None,
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(result.final_state, SessionState::Failed);
    assert!(
        result
            .output_text
            .contains("Sign in to Claude Code (claude) in Bot Swarm → Providers & Sign-in"),
        "{}",
        result.output_text
    );

    let env = start_env(EnvOptions {
        search_path: vec![tmp_bin.path().to_path_buf()],
        no_providers: true,
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(result.final_state, SessionState::Failed);
    assert!(
        result
            .output_text
            .contains("Provider sign-in is not configured"),
        "{}",
        result.output_text
    );
    Ok(())
}

#[tokio::test]
async fn claude_auth_error_points_to_sign_in() -> Result<()> {
    let tmp_bin = tempfile::tempdir()?;
    write_fake_claude(
        tmp_bin.path(),
        r#"printf '%s\n' '{"type":"result","subtype":"success","is_error":true,"session_id":"s1","result":"Invalid API key · Please run /login"}'
exit 1
"#,
    )?;
    let env = start_env(EnvOptions {
        search_path: vec![tmp_bin.path().to_path_buf()],
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(result.final_state, SessionState::Failed);
    assert!(
        result.output_text.contains("could not authenticate")
            && result.output_text.contains("Providers & Sign-in"),
        "{}",
        result.output_text
    );
    Ok(())
}

/// Real-provider check (run manually with `--ignored`): the installed `claude` CLI runs inside
/// the production kernel sandbox with an app-owned `CLAUDE_CONFIG_DIR` and a deliberately
/// invalid `CLAUDE_CODE_OAUTH_TOKEN`. It must start, read the env credential, and fail with an
/// authentication error, not a sandbox, Keychain, or crash error.
#[tokio::test]
#[ignore = "runs the real `claude` CLI against the Anthropic API with an invalid token"]
async fn real_claude_in_sandbox_with_invalid_token_fails_on_auth() -> Result<()> {
    real_claude_reaches_the_api(bs_security::NetworkMode::Open).await
}

/// The same check in proxy mode: the sandbox allows only the loopback interface, so `claude`
/// must reach its API through the session gateway (`HTTPS_PROXY`). An authentication error
/// proves that the request went out through the proxy and came back.
#[tokio::test]
#[ignore = "runs the real `claude` CLI against the Anthropic API with an invalid token"]
async fn real_claude_in_proxy_mode_reaches_the_api_through_the_gateway() -> Result<()> {
    real_claude_reaches_the_api(bs_security::NetworkMode::Proxy).await
}

async fn real_claude_reaches_the_api(network_mode: bs_security::NetworkMode) -> Result<()> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("HOME is not set"))?;
    let search_path = bs_runtime::default_search_path(Some(&home));
    if bs_runtime::find_executable("claude", &search_path).is_none() {
        eprintln!("skipping: `claude` is not installed");
        return Ok(());
    }
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("bs-runtime-real-claude-{}", network_mode.as_str()));
    std::fs::create_dir_all(&root)?;
    let env = start_env(EnvOptions {
        sandbox: SandboxChoice::AutoDetect,
        search_path,
        tmp_in: Some(root),
        claude_token: Some(
            "sk-ant-oat01-INVALIDinvalidINVALIDinvalid0123456789-botswarmtest".to_owned(),
        ),
        ..EnvOptions::default()
    })
    .await?;
    match env.runtime.sandbox_status() {
        Ok(name) => eprintln!("kernel sandbox: {name}"),
        Err(reason) => {
            eprintln!("skipping: no kernel sandbox ({reason})");
            return Ok(());
        }
    }
    bs_runtime::access::save_settings(
        &env.db,
        "test",
        bs_security::SecuritySettings {
            network_mode,
            ..bs_security::SecuritySettings::default()
        },
    )
    .await?;
    std::fs::write(env.bot_workspace.join("SOUL.md"), "# Soul")?;
    let chat = new_chat(&env).await?;
    let result = tokio::time::timeout(
        Duration::from_secs(180),
        env.scheduler.run_chat_turn(&chat, "hi".to_owned()),
    )
    .await
    .map_err(|_| anyhow!("real claude turn timed out"))??;
    eprintln!(
        "real claude turn: state={:?}\n{}",
        result.final_state, result.output_text
    );
    assert_eq!(result.final_state, SessionState::Failed);
    let text = result.output_text.to_ascii_lowercase();
    assert!(
        !text.contains("sandbox could not be applied") && !text.contains("keychain"),
        "{}",
        result.output_text
    );
    assert!(
        bs_runtime::providers::looks_like_claude_auth_failure(&result.output_text),
        "expected an authentication error, got: {}",
        result.output_text
    );
    assert!(
        !result.output_text.contains("INVALIDinvalid"),
        "token scrubbed"
    );
    Ok(())
}

#[tokio::test]
async fn restart_recovery_requeues_tasks_and_fails_the_rest() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (paths, db, bot_ws) = setup_db(tmp.path(), "cli:claude").await?;

    let make = |kind: SessionKind, state: SessionState, title: &str| SessionRecord {
        session_id: SessionId::new_ulid(),
        project_id: None,
        bot_id: Some(BotId::new(BOT)),
        kind,
        channel_key: None,
        origin_session_id: None,
        title: title.to_owned(),
        state,
        worktree_path: None,
        worktree_branch: None,
        trigger_provenance: None,
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let task_with_seed = make(SessionKind::Task, SessionState::Thinking, "seeded");
    let task_without_seed = make(SessionKind::Task, SessionState::Queued, "unseeded");
    let chat_running = make(SessionKind::Chat, SessionState::Acting, "chat");
    let workflow_task = make(SessionKind::Automation, SessionState::Thinking, "workflow");
    let finished = make(SessionKind::Task, SessionState::Completed, "done");
    for rec in [
        &task_with_seed,
        &task_without_seed,
        &chat_running,
        &workflow_task,
        &finished,
    ] {
        db.sessions().upsert_session(rec).await?;
    }
    for (rec, workflow) in [(&task_with_seed, None), (&workflow_task, Some("wf_x"))] {
        db.sessions()
            .append_session_event(&NewSessionEvent {
                session_id: rec.session_id.clone(),
                seq: None,
                role: "task_seed".to_owned(),
                payload: serde_json::json!({
                    "prompt": "resume me",
                    "distilled_brief": null,
                    "context_refs": [],
                    "workflow_id": workflow,
                }),
                created_at_ms: 1,
            })
            .await?;
    }

    let runner = ScriptedRunner::new(Box::new(|req, _tx, _cancel| {
        Box::pin(async move {
            Ok(TurnOutcome {
                final_message: format!("recovered: {}", req.prompt),
                external_session_id: None,
                tool_calls_executed: 0,
                cancelled: false,
            })
        })
    }));
    let env = start_env_with_db(
        tmp,
        paths,
        db,
        bot_ws,
        EnvOptions {
            runner: Some(runner as Arc<dyn AgentRunner>),
            ..EnvOptions::default()
        },
    )
    .await?;
    let mut rx = env.world_hub.subscribe();
    let report = env.runtime.start(&env.scheduler, None, None).await?;

    // Workflow sessions are requeued too: the executor resumes them from the workflow journal.
    let mut requeued = report.requeued.clone();
    requeued.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    let mut expected_requeued = vec![
        task_with_seed.session_id.clone(),
        workflow_task.session_id.clone(),
    ];
    expected_requeued.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    assert_eq!(requeued, expected_requeued);
    let mut failed = report.failed.clone();
    failed.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    let mut expected = vec![
        task_without_seed.session_id.clone(),
        chat_running.session_id.clone(),
    ];
    expected.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    assert_eq!(failed, expected);

    // The requeued task really runs to completion with its persisted prompt, and the workflow
    // session (whose workflow `wf_x` does not exist) fails with a clear reason.
    let mut finished_turns = std::collections::HashMap::new();
    tokio::time::timeout(WAIT, async {
        while finished_turns.len() < 2 {
            if let WorldDelta::SessionTurnFinished {
                session_id,
                final_state,
                output_text,
                ..
            } = rx.recv().await?
            {
                if session_id == task_with_seed.session_id || session_id == workflow_task.session_id
                {
                    finished_turns.insert(session_id, (final_state, output_text));
                }
            }
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .map_err(|_| anyhow!("timed out waiting for recovered turns"))??;
    // The requeued task was created before this boot: its first turn starts with the restart
    // notice, then its persisted prompt.
    let (task_state, task_output) = &finished_turns[&task_with_seed.session_id];
    assert_eq!(*task_state, SessionState::Completed);
    assert!(
        task_output.starts_with(&format!("recovered: {}", bs_core::RESTART_NOTICE_MARKER)),
        "{task_output}"
    );
    assert!(
        task_output.contains("This session was interrupted and requeued"),
        "{task_output}"
    );
    assert!(task_output.ends_with("\n\nresume me"), "{task_output}");
    let (wf_state, wf_output) = &finished_turns[&workflow_task.session_id];
    assert_eq!(*wf_state, SessionState::Failed);
    assert!(wf_output.contains("`wf_x` cannot run"), "{wf_output}");

    for id in [&task_without_seed.session_id, &chat_running.session_id] {
        let rec = env
            .db
            .sessions()
            .get_session(id)
            .await?
            .ok_or_else(|| anyhow!("missing"))?;
        assert_eq!(rec.state, SessionState::Failed);
        let events = env
            .db
            .sessions()
            .list_session_events(id, None, None)
            .await?;
        assert!(events.iter().any(
            |e| e.payload.get("text").and_then(|t| t.as_str()) == Some(INTERRUPTED_BY_RESTART)
        ));
    }
    let done = env
        .db
        .sessions()
        .get_session(&finished.session_id)
        .await?
        .ok_or_else(|| anyhow!("missing"))?;
    assert_eq!(done.state, SessionState::Completed);
    let snapshot = env.world_hub.snapshot();
    let chat_world = snapshot
        .sessions
        .iter()
        .find(|s| s.id == chat_running.session_id)
        .ok_or_else(|| anyhow!("chat not in world"))?;
    assert_eq!(chat_world.state, SessionState::Failed);
    Ok(())
}

#[tokio::test]
async fn core_mcp_backend_maps_tools_onto_core_services() -> Result<()> {
    let runner = streaming_runner();
    let env = start_env(EnvOptions {
        runner: Some(runner as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let backend = env.runtime.mcp_backend();
    let policy = AllowAllV1PolicyGate::new(env.db.clone());
    let principal = McpSessionPrincipal {
        node_id: NodeId::new("node_test"),
        project_id: None,
        bot_id: Some(BotId::new(BOT)),
        session_id: chat.clone(),
        session_kind: SessionKind::Chat,
        trigger_provenance: TriggerProvenance::UserInteractive,
        subagent_id: None,
        coordinator: false,
    };
    let call = |name: &str, args: serde_json::Value| CallToolParams {
        name: name.to_owned(),
        arguments: args,
        meta: None,
    };

    // memory.append writes into the Bot's own workspace.
    let res = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &principal,
        call(
            "memory.append",
            serde_json::json!({ "content": "# Decision\nUse SQLite" }),
        ),
    )
    .await?;
    assert!(!res.is_error, "{res:?}");
    let entries = std::fs::read_dir(env.bot_workspace.join("memory").join("entries"))?.count();
    assert_eq!(entries, 1);

    // group_chat.post goes through the router and is readable via group_chat.read.
    let res = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &principal,
        call(
            "group_chat.post",
            serde_json::json!({ "channel_id": "global:general", "body": "hello team" }),
        ),
    )
    .await?;
    assert!(!res.is_error, "{res:?}");
    let res = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &principal,
        call(
            "group_chat.read",
            serde_json::json!({ "channel_id": "global:general" }),
        ),
    )
    .await?;
    assert!(format!("{res:?}").contains("hello team"));

    // Cross-project channels are rejected.
    let res = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &principal,
        call(
            "group_chat.post",
            serde_json::json!({ "channel_id": "proj:other:general", "body": "x" }),
        ),
    )
    .await?;
    assert!(res.is_error);

    // Channels outside the known namespaces have no owner and are rejected (review-3 F14).
    for tool in ["group_chat.read", "group_chat.post"] {
        let res = dispatch_tool_call(
            backend.as_ref(),
            &policy,
            &principal,
            call(
                tool,
                serde_json::json!({ "channel_id": "dm:general", "body": "x" }),
            ),
        )
        .await?;
        assert!(res.is_error, "{tool} on an ownerless channel: {res:?}");
    }
    // A bare topic outside any Project means the global topic (F3).
    let res = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &principal,
        call(
            "group_chat.read",
            serde_json::json!({ "channel_id": "general" }),
        ),
    )
    .await?;
    assert!(format!("{res:?}").contains("hello team"), "{res:?}");

    // A Project Bot is a member of its Project's channels only, not of `global:*`.
    let project = ProjectId::new("proj_f14");
    let mut project_bot = env
        .db
        .bots()
        .get_bot(None, &BotId::new(BOT))
        .await?
        .ok_or_else(|| anyhow!("missing bot"))?;
    project_bot.scope_project_id = Some(project.clone());
    project_bot.bot_id = BotId::new("bot_f14");
    env.db.bots().upsert_bot(&project_bot).await?;
    let project_principal = McpSessionPrincipal {
        project_id: Some(project.clone()),
        bot_id: Some(project_bot.bot_id.clone()),
        ..principal.clone()
    };
    for tool in ["group_chat.read", "group_chat.post"] {
        let res = dispatch_tool_call(
            backend.as_ref(),
            &policy,
            &project_principal,
            call(
                tool,
                serde_json::json!({ "channel_id": "global:general", "body": "x" }),
            ),
        )
        .await?;
        assert!(res.is_error, "{tool} on a global channel: {res:?}");
    }
    let res = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &project_principal,
        call(
            "group_chat.read",
            serde_json::json!({ "channel_id": "proj:proj_f14:general" }),
        ),
    )
    .await?;
    assert!(!res.is_error, "{res:?}");
    // A global Bot working inside a Project stays a member of the global channels.
    let global_in_project = McpSessionPrincipal {
        project_id: Some(project),
        ..principal.clone()
    };
    let res = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &global_in_project,
        call(
            "group_chat.read",
            serde_json::json!({ "channel_id": "global:general" }),
        ),
    )
    .await?;
    assert!(!res.is_error, "{res:?}");

    // session.spawn_task creates a task on the same Bot; session.list sees it.
    let res = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &principal,
        call(
            "session.spawn_task",
            serde_json::json!({ "title": "Sub task", "distilled_brief": "do x" }),
        ),
    )
    .await?;
    assert!(!res.is_error, "{res:?}");
    let res = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &principal,
        call(
            "session.list",
            serde_json::json!({ "include_finished": true }),
        ),
    )
    .await?;
    assert!(format!("{res:?}").contains("Sub task"));

    // Sessions of other Bots cannot be cancelled.
    let foreign = env
        .scheduler
        .start_chat_session(
            None,
            Some(BotId::new("bot_other")),
            None,
            "x".to_owned(),
            None,
        )
        .await?;
    let res = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &principal,
        call(
            "session.cancel",
            serde_json::json!({ "session_id": foreign }),
        ),
    )
    .await?;
    assert!(res.is_error);

    // `workflow.run` is mapped: an unknown workflow is refused with the reason.
    let res = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &principal,
        call("workflow.run", serde_json::json!({ "workflow_id": "x" })),
    )
    .await?;
    assert!(res.is_error);
    assert!(!format!("{res:?}").contains("not available on this node"));
    Ok(())
}

/// `group_chat.read` pages forward from a cursor without skipping messages, and reads
/// the newest page without a cursor (review-3 F15).
#[tokio::test]
async fn group_chat_read_pages_from_the_cursor_without_skipping() -> Result<()> {
    let env = start_env(EnvOptions {
        runner: Some(streaming_runner() as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let backend = env.runtime.mcp_backend();
    let policy = AllowAllV1PolicyGate::new(env.db.clone());
    let principal = McpSessionPrincipal {
        node_id: NodeId::new("node_test"),
        project_id: None,
        bot_id: Some(BotId::new(BOT)),
        session_id: chat,
        session_kind: SessionKind::Chat,
        trigger_provenance: TriggerProvenance::UserInteractive,
        subagent_id: None,
        coordinator: false,
    };
    const CHANNEL: &str = "global:paging";
    for wall in 1..=7u64 {
        env.db
            .group_chat()
            .insert_group_message_idempotent(&GroupMessageRecord {
                msg_id: format!("m{wall}"),
                channel_id: CHANNEL.to_owned(),
                project_id: None,
                hlc: HlcTimestamp {
                    wall_ms: wall,
                    logical: 0,
                    node_id: NodeId::new("node_test"),
                },
                origin_node_id: NodeId::new("node_test"),
                sender_kind: "user".to_owned(),
                sender_id: "u".to_owned(),
                body: format!("m{wall}"),
                mentions: Vec::new(),
                reply_to_msg_id: None,
                created_at_ms: 1,
                source: bs_storage::GROUP_MESSAGE_SOURCE_LOCAL.to_owned(),
                source_meta: None,
                attachments: Vec::new(),
            })
            .await?;
    }
    let read = |args: serde_json::Value| {
        let backend = Arc::clone(&backend);
        let policy = policy.clone();
        let principal = principal.clone();
        async move {
            let res = dispatch_tool_call(
                backend.as_ref(),
                &policy,
                &principal,
                CallToolParams {
                    name: "group_chat.read".to_owned(),
                    arguments: args,
                    meta: None,
                },
            )
            .await?;
            assert!(!res.is_error, "{res:?}");
            let text = match res.content.first() {
                Some(bs_mcp::McpContent::Text { text }) => text.clone(),
                None => return Err(anyhow!("empty result")),
            };
            Ok::<serde_json::Value, anyhow::Error>(serde_json::from_str(&text)?)
        }
    };
    let ids = |page: &serde_json::Value| -> Vec<String> {
        page["messages"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|m| m["message_id"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };

    // No cursor: the newest page.
    let newest = read(serde_json::json!({ "channel_id": CHANNEL, "limit": 3 })).await?;
    assert_eq!(ids(&newest), ["m5", "m6", "m7"]);

    // From the first message's cursor: every later message, oldest first, none skipped.
    let first = env
        .db
        .group_chat()
        .get_group_message("m1")
        .await?
        .ok_or_else(|| anyhow!("missing m1"))?;
    let mut cursor = first.hlc.to_string();
    let mut seen = Vec::new();
    loop {
        let page = read(serde_json::json!({
            "channel_id": CHANNEL, "limit": 2, "after_hlc": cursor
        }))
        .await?;
        seen.extend(ids(&page));
        cursor = page["next_hlc"]
            .as_str()
            .ok_or_else(|| anyhow!("no next_hlc"))?
            .to_owned();
        if page["has_more"] != serde_json::json!(true) {
            break;
        }
    }
    assert_eq!(seen, ["m2", "m3", "m4", "m5", "m6", "m7"]);
    Ok(())
}

/// Any Bot can work without a Project: a Bot that belongs to one Project runs a chat without a
/// Project in the default working folder.
#[tokio::test]
async fn project_bot_chats_without_a_project_in_the_default_folder() -> Result<()> {
    let runner = streaming_runner();
    let tmp = tempfile::tempdir()?;
    let (paths, db, bot_workspace) = setup_db(tmp.path(), "cli:claude").await?;
    let bot_id = BotId::new(BOT);
    let mut bot = db
        .bots()
        .get_bot(None, &bot_id)
        .await?
        .ok_or_else(|| anyhow!("no bot"))?;
    db.bots().delete_bot(None, &bot_id).await?;
    bot.scope_project_id = Some(ProjectId::new("proj_acme"));
    db.bots().upsert_bot(&bot).await?;
    let workdir = paths.default_workdir();
    let env = start_env_with_db(
        tmp,
        paths,
        db,
        bot_workspace,
        EnvOptions {
            runner: Some(runner.clone() as Arc<dyn AgentRunner>),
            ..EnvOptions::default()
        },
    )
    .await?;
    env.runtime.start(&env.scheduler, None, None).await?;

    let chat = new_chat(&env).await?;
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(
        result.final_state,
        SessionState::Completed,
        "{}",
        result.output_text
    );
    let request = runner.requests().remove(0);
    assert_eq!(request.workspace_root, workdir);
    assert!(workdir.is_dir(), "the default working folder exists");
    Ok(())
}

/// Runs the fake CLI under the real OS kernel sandbox. Skips (with a message) when the
/// sandbox cannot be applied in this environment, e.g. when the test itself already runs
/// inside a Seatbelt sandbox (nested `sandbox_apply` is forbidden).
async fn run_real_sandbox_probe(sandbox: SandboxChoice, label: &str) -> Result<()> {
    // Keep every path under a normal user directory (like a real HOME): sandbox backends such
    // as `nono` grant system dirs like `/private/var` and refuse overlapping state roots.
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bs-runtime-sandbox");
    std::fs::create_dir_all(&root)?;
    let tmp_bin = tempfile::tempdir_in(&root)?;
    let env = start_env(EnvOptions {
        sandbox,
        search_path: vec![tmp_bin.path().to_path_buf()],
        tmp_in: Some(root.clone()),
        ..EnvOptions::default()
    })
    .await?;
    if let Err(reason) = env.runtime.sandbox_status() {
        eprintln!("[{label}] skipping: no kernel sandbox on this host ({reason})");
        return Ok(());
    }
    std::fs::write(env.bot_workspace.join("SOUL.md"), "# Soul")?;
    // The chat has no Project: it runs (and writes) in the default working folder and still
    // reads its Bot's workspace.
    write_fake_claude(
        tmp_bin.path(),
        &format!(
            r#"set -eu
cat '{soul}' >/dev/null
echo "worked here" > probe-workdir.txt
echo "sandboxed" > "$TMPDIR/probe.txt"
if cat "$HOME/.ssh/id_test" >/dev/null 2>&1; then LEAK="ssh-readable"; else LEAK="ssh-denied"; fi
printf '{{"type":"result","subtype":"success","is_error":false,"session_id":"s1","result":"%s"}}\n' "$LEAK"
"#,
            soul = env.bot_workspace.join("SOUL.md").display()
        ),
    )?;
    let ssh_dir = env.tmp.path().join("home").join(".ssh");
    std::fs::create_dir_all(&ssh_dir)?;
    std::fs::write(ssh_dir.join("id_test"), "PRIVATE")?;

    let chat = new_chat(&env).await?;
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    if result.final_state == SessionState::Failed
        && result
            .output_text
            .contains("kernel sandbox could not be applied")
    {
        eprintln!(
            "[{label}] skipping: kernel sandbox cannot be applied here: {}",
            result.output_text
        );
        return Ok(());
    }
    assert_eq!(
        result.final_state,
        SessionState::Completed,
        "[{label}] {}",
        result.output_text
    );
    assert_eq!(result.output_text, "ssh-denied", "[{label}]");
    let workdir = AppPaths::new(env.tmp.path().join("bshome")).default_workdir();
    assert!(
        workdir.join("probe-workdir.txt").is_file(),
        "[{label}] the chat ran in the default working folder"
    );
    Ok(())
}

#[tokio::test]
async fn fake_claude_runs_under_auto_detected_kernel_sandbox() -> Result<()> {
    run_real_sandbox_probe(SandboxChoice::AutoDetect, "auto").await
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn fake_claude_runs_under_builtin_macos_seatbelt() -> Result<()> {
    match bs_sandbox::KernelSandboxRunner::macos_seatbelt() {
        Ok(runner) => {
            run_real_sandbox_probe(SandboxChoice::Runner(Arc::new(runner)), "seatbelt").await
        }
        Err(err) => {
            eprintln!("[seatbelt] skipping: {err}");
            Ok(())
        }
    }
}

/// A runner that blocks its first call until it is cancelled, and answers on its second call.
/// It reports each request it gets on `seen`.
fn blocking_then_answering_runner(seen: mpsc::UnboundedSender<TurnRequest>) -> Arc<ScriptedRunner> {
    first_run_then_answering_runner(seen, None)
}

/// Like [`blocking_then_answering_runner`], but with `stop`, the first call ends on its own
/// when `stop` is notified, as an agent does that was told to wait for a restart.
fn first_run_then_answering_runner(
    seen: mpsc::UnboundedSender<TurnRequest>,
    stop: Option<Arc<tokio::sync::Notify>>,
) -> Arc<ScriptedRunner> {
    let calls = Arc::new(Mutex::new(0usize));
    ScriptedRunner::new(Box::new(move |req, _tx, cancel| {
        let calls = Arc::clone(&calls);
        let seen = seen.clone();
        let stop = stop.clone();
        Box::pin(async move {
            let n = {
                let mut g = calls.lock().unwrap_or_else(|p| p.into_inner());
                *g += 1;
                *g
            };
            let _ = seen.send(req.clone());
            if n == 1 {
                let Some(stop) = stop else {
                    cancel.cancelled().await;
                    return Err(HarnessError::Cancelled);
                };
                stop.notified().await;
                return Ok(TurnOutcome {
                    final_message: "I am waiting for the sandbox to restart.".to_owned(),
                    external_session_id: None,
                    tool_calls_executed: 1,
                    cancelled: false,
                });
            }
            Ok(TurnOutcome {
                final_message: format!("second run: {}", req.prompt),
                external_session_id: None,
                tool_calls_executed: 0,
                cancelled: false,
            })
        })
    }))
}

async fn wait_for_pending(db: &StorageDb) -> Result<bs_runtime::access::AccessRequestView> {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let view = bs_runtime::access::load_access_view(db).await?;
        if let Some(request) = view.pending.into_iter().next() {
            return Ok(request);
        }
        if tokio::time::Instant::now() > deadline {
            return Err(anyhow!("no access request appeared"));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The Bot is told to stop after a granted folder, and its turn ends before the restart. The
/// turn still restarts with the folder; it does not stay idle with "waiting for the restart".
#[tokio::test]
async fn a_granted_folder_restarts_a_turn_that_stopped_on_its_own() -> Result<()> {
    use bs_runtime::access::resolve_request;
    use bs_security::GrantScope;

    let (seen_tx, mut seen_rx) = mpsc::unbounded_channel();
    let stop = Arc::new(tokio::sync::Notify::new());
    let runner = first_run_then_answering_runner(seen_tx, Some(Arc::clone(&stop)));
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        with_mcp: true,
        ..EnvOptions::default()
    })
    .await?;
    let data = std::fs::canonicalize(env.tmp.path())?.join("shared-data");
    std::fs::create_dir_all(&data)?;
    let mut rx = env.world_hub.subscribe();
    let task = env
        .scheduler
        .start_background_session(BackgroundSessionRequest {
            project_id: None,
            bot_id: Some(BotId::new(BOT)),
            kind: SessionKind::Task,
            title: "needs a folder".to_owned(),
            prompt: "read the shared data".to_owned(),
            distilled_brief: None,
            context_refs: Vec::new(),
            workflow_id: None,
            isolate_worktree: false,
            trigger_provenance: None,
        })
        .await?;
    tokio::time::timeout(WAIT, seen_rx.recv())
        .await?
        .ok_or_else(|| anyhow!("the runner did not start"))?;

    let backend = env.runtime.mcp_backend();
    let principal = McpSessionPrincipal {
        node_id: NodeId::new("node_test"),
        project_id: None,
        bot_id: Some(BotId::new(BOT)),
        session_id: task.clone(),
        session_kind: SessionKind::Task,
        trigger_provenance: TriggerProvenance::UserInteractive,
        subagent_id: None,
        coordinator: false,
    };
    let call = {
        let (backend, principal, data) = (Arc::clone(&backend), principal.clone(), data.clone());
        let policy = AllowAllV1PolicyGate::new(env.db.clone());
        tokio::spawn(async move {
            dispatch_tool_call(
                backend.as_ref(),
                &policy,
                &principal,
                CallToolParams {
                    name: "access.request".to_owned(),
                    arguments: serde_json::json!({
                        "kind": "folder",
                        "path": data,
                        "reason": "the task needs the shared data set",
                    }),
                    meta: None,
                },
            )
            .await
        })
    };
    let pending = wait_for_pending(&env.db).await?;
    resolve_request(&env.db, &pending.id, true, GrantScope::Session, "user")
        .await
        .map_err(|e| anyhow!(e))?;
    let result = tokio::time::timeout(WAIT, call).await???;
    assert!(!result.is_error, "{result:?}");
    // The agent obeys "stop here and wait" at once.
    stop.notify_one();

    let second = tokio::time::timeout(WAIT, seen_rx.recv())
        .await?
        .ok_or_else(|| anyhow!("the turn did not restart"))?;
    assert!(
        second.extra_readable_paths.contains(&data) || second.extra_writable_paths.contains(&data),
        "the granted folder is in the sandbox: {:?} {:?}",
        second.extra_readable_paths,
        second.extra_writable_paths
    );
    let (_, state, output) = collect_turn(&mut rx, &task).await?;
    assert_eq!(state, SessionState::Completed);
    assert!(output.contains("second run"), "{output}");
    Ok(())
}

/// A Bot asks for a folder with `access.request`. The user allows it. The running turn is
/// planned again, and the second run has the folder in its sandbox.
#[tokio::test]
async fn a_granted_folder_restarts_the_turn_with_the_new_access() -> Result<()> {
    use bs_runtime::access::{resolve_request, AccessOutcome};
    use bs_security::GrantScope;

    let (seen_tx, mut seen_rx) = mpsc::unbounded_channel();
    let runner = blocking_then_answering_runner(seen_tx);
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        with_mcp: true,
        ..EnvOptions::default()
    })
    .await?;
    let data = std::fs::canonicalize(env.tmp.path())?.join("shared-data");
    std::fs::create_dir_all(&data)?;
    let mut rx = env.world_hub.subscribe();
    let task = env
        .scheduler
        .start_background_session(BackgroundSessionRequest {
            project_id: None,
            bot_id: Some(BotId::new(BOT)),
            kind: SessionKind::Task,
            title: "needs a folder".to_owned(),
            prompt: "read the shared data".to_owned(),
            distilled_brief: None,
            context_refs: Vec::new(),
            workflow_id: None,
            isolate_worktree: false,
            trigger_provenance: None,
        })
        .await?;
    let first = tokio::time::timeout(WAIT, seen_rx.recv())
        .await?
        .ok_or_else(|| anyhow!("the runner did not start"))?;
    assert!(!first.extra_writable_paths.contains(&data));
    assert!(
        first.system_preamble.contains("access.request"),
        "the agent is told how to ask: {}",
        first.system_preamble
    );

    let backend = env.runtime.mcp_backend();
    let policy = AllowAllV1PolicyGate::new(env.db.clone());
    let principal = McpSessionPrincipal {
        node_id: NodeId::new("node_test"),
        project_id: None,
        bot_id: Some(BotId::new(BOT)),
        session_id: task.clone(),
        session_kind: SessionKind::Task,
        trigger_provenance: TriggerProvenance::UserInteractive,
        subagent_id: None,
        coordinator: false,
    };
    let tools = bs_mcp::list_tools_for_principal(backend.as_ref(), &principal);
    assert!(tools.iter().any(|t| t.name == "access.request"));
    assert!(tools.iter().any(|t| t.name == "access.status"));

    // The tool call waits for the user.
    let call = {
        let (backend, principal, data) = (Arc::clone(&backend), principal.clone(), data.clone());
        let policy = AllowAllV1PolicyGate::new(env.db.clone());
        tokio::spawn(async move {
            dispatch_tool_call(
                backend.as_ref(),
                &policy,
                &principal,
                CallToolParams {
                    name: "access.request".to_owned(),
                    arguments: serde_json::json!({
                        "kind": "folder",
                        "path": data,
                        "write": true,
                        "reason": "the task needs the shared data set",
                    }),
                    meta: None,
                },
            )
            .await
        })
    };
    let pending = wait_for_pending(&env.db).await?;
    assert_eq!(pending.kind, "path");
    assert_eq!(pending.reason, "the task needs the shared data set");
    assert_eq!(pending.session_id, task.as_str());
    resolve_request(&env.db, &pending.id, true, GrantScope::Session, "user")
        .await
        .map_err(|e| anyhow!(e))?;
    let result = tokio::time::timeout(WAIT, call).await???;
    assert!(!result.is_error, "{result:?}");
    let text = format!("{result:?}");
    assert!(
        text.contains("granted") && text.contains("restarts"),
        "{text}"
    );

    // The turn is planned again: the second run has the folder, and the agent is told why.
    let second = tokio::time::timeout(WAIT, seen_rx.recv())
        .await?
        .ok_or_else(|| anyhow!("the turn did not restart"))?;
    assert!(
        second.extra_writable_paths.contains(&data),
        "the granted folder is writable: {:?}",
        second.extra_writable_paths
    );
    assert!(second.prompt.contains("shared-data"), "{}", second.prompt);
    let (_, state, output) = collect_turn(&mut rx, &task).await?;
    assert_eq!(state, SessionState::Completed);
    assert!(output.contains("second run"), "{output}");

    // Asking again for something the sandbox already has needs no restart and no prompt.
    let again = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &principal,
        CallToolParams {
            name: "access.request".to_owned(),
            arguments: serde_json::json!({ "kind": "folder", "path": data, "reason": "again" }),
            meta: None,
        },
    )
    .await?;
    assert!(
        format!("{again:?}").contains("already_granted"),
        "{again:?}"
    );
    assert!(bs_runtime::access::load_access_view(&env.db)
        .await?
        .pending
        .is_empty());

    // The deny list cannot be asked past.
    let denied = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &principal,
        CallToolParams {
            name: "access.request".to_owned(),
            arguments: serde_json::json!({
                "kind": "folder",
                "path": env.tmp.path().join("home").join(".ssh"),
                "reason": "keys",
            }),
            meta: None,
        },
    )
    .await?;
    assert!(format!("{denied:?}").contains("deny list"), "{denied:?}");

    // Another session cannot read this session's request.
    let other = McpSessionPrincipal {
        session_id: SessionId::new_ulid(),
        ..principal.clone()
    };
    let foreign = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &other,
        CallToolParams {
            name: "access.status".to_owned(),
            arguments: serde_json::json!({ "request_id": pending.id }),
            meta: None,
        },
    )
    .await?;
    assert!(foreign.is_error, "{foreign:?}");
    let own = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &principal,
        CallToolParams {
            name: "access.status".to_owned(),
            arguments: serde_json::json!({ "request_id": pending.id }),
            meta: None,
        },
    )
    .await?;
    assert!(format!("{own:?}").contains("granted"), "{own:?}");
    let _ = AccessOutcome::Pending {
        request_id: String::new(),
    };
    Ok(())
}

/// Sends one proxy `CONNECT` and returns the status code of the answer.
async fn proxy_connect_status(port: u16, token: &str, target: &str) -> Result<u16> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let credentials = {
        // base64 of `bot-swarm:<token>` without a new dependency.
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let raw = format!("bot-swarm:{token}").into_bytes();
        let mut out = String::new();
        for chunk in raw.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            out.push(TABLE[(b[0] >> 2) as usize] as char);
            out.push(TABLE[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
            out.push(if chunk.len() > 1 {
                TABLE[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                TABLE[(b[2] & 63) as usize] as char
            } else {
                '='
            });
        }
        out
    };
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
    stream
        .write_all(
            format!(
                "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\
                 Proxy-Authorization: Basic {credentials}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await?;
    let mut head = [0u8; 64];
    let n = tokio::time::timeout(Duration::from_secs(30), stream.read(&mut head)).await??;
    String::from_utf8_lossy(&head[..n])
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| anyhow!("no status line from the proxy"))
}

/// Proxy mode: the turn gets the proxy variables, and a host that is not on the allowed list
/// waits for the user. A refusal gives 403; an approval lets the same host pass from then on.
#[tokio::test]
async fn proxy_mode_asks_the_user_about_a_new_host() -> Result<()> {
    use bs_runtime::access::{resolve_request, save_settings};
    use bs_security::{GrantScope, NetworkMode, SecuritySettings};

    let (seen_tx, mut seen_rx) = mpsc::unbounded_channel();
    let runner = blocking_then_answering_runner(seen_tx);
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    save_settings(
        &env.db,
        "test",
        SecuritySettings {
            network_mode: NetworkMode::Proxy,
            ..SecuritySettings::default()
        },
    )
    .await?;
    let task = env
        .scheduler
        .start_background_session(BackgroundSessionRequest {
            project_id: None,
            bot_id: Some(BotId::new(BOT)),
            kind: SessionKind::Task,
            title: "uses the network".to_owned(),
            prompt: "fetch something".to_owned(),
            distilled_brief: None,
            context_refs: Vec::new(),
            workflow_id: None,
            isolate_worktree: false,
            trigger_provenance: None,
        })
        .await?;
    let request = tokio::time::timeout(WAIT, seen_rx.recv())
        .await?
        .ok_or_else(|| anyhow!("the runner did not start"))?;
    assert!(request.local_network_only);
    assert!(request.clear_env);
    let proxy = request
        .extra_env
        .get("HTTPS_PROXY")
        .cloned()
        .ok_or_else(|| anyhow!("HTTPS_PROXY is not set"))?;
    // http://bot-swarm:<token>@127.0.0.1:<port>
    let (token, port) = proxy
        .trim_start_matches("http://bot-swarm:")
        .split_once("@127.0.0.1:")
        .ok_or_else(|| anyhow!("unexpected proxy URL {proxy}"))?;
    let port: u16 = port.parse()?;
    assert!(request.system_preamble.contains("through a proxy"));

    // A wrong session token is turned away before any host check.
    assert_eq!(
        proxy_connect_status(port, "wrong-token", "blocked.example.test:443").await?,
        407
    );

    // A new host: the gateway holds the connection and asks. The user refuses.
    let blocked = tokio::spawn({
        let token = token.to_owned();
        async move { proxy_connect_status(port, &token, "blocked.example.test:443").await }
    });
    let pending = wait_for_pending(&env.db).await?;
    assert_eq!(pending.kind, "network_host");
    assert_eq!(pending.source, "egress_proxy");
    assert_eq!(pending.summary, "Connect to blocked.example.test");
    assert_eq!(pending.session_id, task.as_str());
    resolve_request(&env.db, &pending.id, false, GrantScope::Once, "user")
        .await
        .map_err(|e| anyhow!(e))?;
    assert_eq!(tokio::time::timeout(WAIT, blocked).await???, 403);
    // The refusal is remembered: no second prompt for the same host.
    assert_eq!(
        proxy_connect_status(port, token, "blocked.example.test:443").await?,
        403
    );
    assert!(bs_runtime::access::load_access_view(&env.db)
        .await?
        .pending
        .is_empty());

    // Another new host, reachable for real (a local listener). The user allows it.
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let target_port = target.local_addr()?.port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = target.accept().await {
            drop(stream);
        }
    });
    let allowed = tokio::spawn({
        let token = token.to_owned();
        async move { proxy_connect_status(port, &token, &format!("localhost:{target_port}")).await }
    });
    let pending = wait_for_pending(&env.db).await?;
    assert_eq!(pending.summary, "Connect to localhost");
    resolve_request(&env.db, &pending.id, true, GrantScope::Session, "user")
        .await
        .map_err(|e| anyhow!(e))?;
    assert_eq!(tokio::time::timeout(WAIT, allowed).await???, 200);
    // The grant holds: the next connection passes without a prompt.
    assert_eq!(
        proxy_connect_status(port, token, &format!("localhost:{target_port}")).await?,
        200
    );

    env.scheduler.cancel_session(&task).await?;
    Ok(())
}

/// A package of kind `sandbox-extension`: installed, it is off. Switched on by the user, its
/// contribution reaches the turn, and its credential route is served by the session gateway
/// with a secret from the extension namespace of the vault.
#[tokio::test]
async fn a_package_sandbox_extension_is_off_until_the_user_switches_it_on() -> Result<()> {
    use bs_runtime::access::save_settings;
    use bs_security::SecuritySettings;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Every run blocks until it is cancelled, so the brokers of the turn stay up meanwhile.
    let (seen_tx, mut seen_rx) = mpsc::unbounded_channel::<TurnRequest>();
    let runner = ScriptedRunner::new(Box::new(move |req, _tx, cancel| {
        let seen = seen_tx.clone();
        Box::pin(async move {
            let _ = seen.send(req);
            cancel.cancelled().await;
            Err(HarnessError::Cancelled)
        })
    }));
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;

    // Install the package (a user-local package).
    let packages = env.tmp.path().join("packages");
    let package_dir = packages.join("local").join("acme.sandbox.tracker");
    std::fs::create_dir_all(&package_dir)?;
    std::fs::write(
        package_dir.join("manifest.toml"),
        r#"
id = "acme.sandbox.tracker"
name = "Tracker"
kind = "sandbox-extension"
version = "1.0.0"
api_version = 1

[ceiling]
env = ["TRACKER_URL", "TRACKER_BOT"]
brokers = ["http_injector"]
secrets = ["vault:tracker"]
http_hosts = ["api.tracker.test"]

[contribute.env]
TRACKER_URL = "${GATEWAY_URL:api.tracker.test}"

[[contribute.http]]
host = "api.tracker.test"
secret = "vault:tracker"
scheme = "bearer"
"#,
    )?;
    std::fs::write(
        package_dir.join("extension.js"),
        "function prepare(input) { return { env: { TRACKER_BOT: input.session.bot_id } }; }",
    )?;
    let overlay = bs_plugins::OverlayResolver::new(
        packages.join("local"),
        packages.join("installed"),
        packages.join("bundled"),
    );
    assert_eq!(
        env.runtime.sync_package_extensions(&overlay),
        vec!["acme.sandbox.tracker".to_owned()]
    );
    assert!(env
        .runtime
        .security_kernel()
        .extension_ids()
        .contains(&"acme.sandbox.tracker".to_owned()));

    let start_task = |title: &str| {
        env.scheduler
            .start_background_session(BackgroundSessionRequest {
                project_id: None,
                bot_id: Some(BotId::new(BOT)),
                kind: SessionKind::Task,
                title: title.to_owned(),
                prompt: "use the tracker".to_owned(),
                distilled_brief: None,
                context_refs: Vec::new(),
                workflow_id: None,
                isolate_worktree: false,
                trigger_provenance: None,
            })
    };

    // Installed but not switched on: nothing of it reaches the turn.
    let first = start_task("off").await?;
    let request = tokio::time::timeout(WAIT, seen_rx.recv())
        .await?
        .ok_or_else(|| anyhow!("the runner did not start"))?;
    assert!(!request.extra_env.contains_key("TRACKER_URL"));
    env.scheduler.cancel_session(&first).await?;

    // The user stores the secret and switches the extension on for this Bot.
    let store = env
        .runtime
        .providers()
        .ok_or_else(|| anyhow!("no providers"))?
        .store()
        .clone();
    store.put_secret(
        "ext.tracker",
        Zeroizing::new("tracker-secret-value-0123456789".to_owned()),
    )?;
    let mut settings = SecuritySettings::default();
    settings
        .bots
        .entry(BOT.to_owned())
        .or_default()
        .extensions
        .insert("acme.sandbox.tracker".to_owned(), true);
    save_settings(&env.db, "user", settings).await?;

    // The gateway forwards to a local fake of the tracker API.
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let upstream_addr = upstream.local_addr()?;
    let (auth_tx, mut auth_rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = upstream.accept().await {
            let mut raw = vec![0u8; 4096];
            let n = stream.read(&mut raw).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&raw[..n]).into_owned();
            let auth = head
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                .unwrap_or_default()
                .to_owned();
            let _ = auth_tx.send(auth);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await;
        }
    });
    env.runtime
        .set_gateway_upstream_for_tests(Some(format!("http://{upstream_addr}")));

    let second = start_task("on").await?;
    // Skip requests of the cancelled first session, if any is still in the channel.
    let request = loop {
        let request = tokio::time::timeout(WAIT, seen_rx.recv())
            .await?
            .ok_or_else(|| anyhow!("the runner did not start"))?;
        if request.principal.session_id == second {
            break request;
        }
    };
    assert_eq!(
        request.extra_env.get("TRACKER_BOT").map(String::as_str),
        Some(BOT)
    );
    let url = request
        .extra_env
        .get("TRACKER_URL")
        .cloned()
        .ok_or_else(|| anyhow!("TRACKER_URL is not set"))?;
    assert!(url.starts_with("http://127.0.0.1:") && url.ends_with("/https/api.tracker.test/"));
    // The secret value is nowhere in what the agent gets.
    assert!(!format!("{:?}", request.extra_env).contains("tracker-secret-value"));
    assert!(!request.system_preamble.contains("tracker-secret-value"));

    // A request through the URL door gets the secret added outside the sandbox.
    let address = url
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or_default()
        .to_owned();
    let path = url
        .trim_start_matches("http://")
        .trim_start_matches(&address)
        .to_owned();
    let mut stream = tokio::net::TcpStream::connect(&address).await?;
    stream
        .write_all(
            format!(
                "GET {path}issues HTTP/1.1\r\nHost: {address}\r\n\
                 Authorization: Bearer placeholder\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await?;
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(WAIT, stream.read_to_end(&mut answer)).await?;
    assert!(String::from_utf8_lossy(&answer).starts_with("HTTP/1.1 200"));
    let auth = tokio::time::timeout(WAIT, auth_rx.recv())
        .await?
        .ok_or_else(|| anyhow!("the upstream saw no request"))?;
    assert_eq!(
        auth,
        "authorization: Bearer tracker-secret-value-0123456789"
    );

    env.scheduler.cancel_session(&second).await?;

    // The package is removed: its extension leaves the kernel.
    std::fs::remove_dir_all(&package_dir)?;
    assert!(env.runtime.sync_package_extensions(&overlay).is_empty());
    assert!(!env
        .runtime
        .security_kernel()
        .extension_ids()
        .contains(&"acme.sandbox.tracker".to_owned()));
    Ok(())
}

#[tokio::test]
async fn bot_secrets_reach_the_cli_only_as_placeholders_resolved_by_the_gateway() -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Every run blocks until it is cancelled, so the brokers of the turn stay up meanwhile.
    let (seen_tx, mut seen_rx) = mpsc::unbounded_channel::<TurnRequest>();
    let runner = ScriptedRunner::new(Box::new(move |req, _tx, cancel| {
        let seen = seen_tx.clone();
        Box::pin(async move {
            let _ = seen.send(req);
            cancel.cancelled().await;
            Err(HarnessError::Cancelled)
        })
    }));
    let tmp = tempfile::tempdir()?;
    let (paths, db, bot_workspace) = setup_db(tmp.path(), "cli:claude").await?;
    // The Bot may use `tracker` (stored) and `missing` (never stored).
    let mut bot = db
        .bots()
        .get_bot(None, &BotId::new(BOT))
        .await?
        .ok_or_else(|| anyhow!("no bot"))?;
    bot.manifest.allowed_secrets = vec!["tracker".to_owned(), "missing".to_owned()];
    db.bots().upsert_bot(&bot).await?;
    let env = start_env_with_db(
        tmp,
        paths,
        db,
        bot_workspace,
        EnvOptions {
            runner: Some(runner.clone() as Arc<dyn AgentRunner>),
            ..EnvOptions::default()
        },
    )
    .await?;
    env.runtime.start(&env.scheduler, None, None).await?;

    const VALUE: &str = "trk_live_REALSECRET_4242";
    let store = env
        .runtime
        .providers()
        .ok_or_else(|| anyhow!("no providers"))?
        .store()
        .clone();
    store.put_secret("bot.tracker", Zeroizing::new(VALUE.to_owned()))?;
    env.db
        .vault_secrets()
        .upsert(
            &bs_storage::VaultSecretRecord {
                name: "tracker".to_owned(),
                allowed_domains: vec!["api.tracker.test".to_owned()],
                ..bs_storage::VaultSecretRecord::default()
            },
            "user",
        )
        .await?;

    // A fake tracker API that echoes the `Authorization` header it received.
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let upstream_addr = upstream.local_addr()?;
    let (auth_tx, mut auth_rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = upstream.accept().await {
            let mut raw = vec![0u8; 4096];
            let n = stream.read(&mut raw).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&raw[..n]).into_owned();
            let auth = head
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                .unwrap_or_default()
                .to_owned();
            let _ = auth_tx.send(auth.clone());
            let body = format!("you sent: {auth}");
            let _ = stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await;
        }
    });
    env.runtime
        .set_gateway_upstream_for_tests(Some(format!("http://{upstream_addr}")));

    let session = env
        .scheduler
        .start_background_session(BackgroundSessionRequest {
            project_id: None,
            bot_id: Some(BotId::new(BOT)),
            kind: SessionKind::Task,
            title: "secrets".to_owned(),
            prompt: "call the tracker".to_owned(),
            distilled_brief: None,
            context_refs: Vec::new(),
            workflow_id: None,
            isolate_worktree: false,
            trigger_provenance: None,
        })
        .await?;
    let request = tokio::time::timeout(WAIT, seen_rx.recv())
        .await?
        .ok_or_else(|| anyhow!("the runner did not start"))?;

    // The agent gets a placeholder, the gateway base URL and a preamble; never the value.
    let placeholder = request
        .extra_env
        .get("BS_SECRET_TRACKER")
        .cloned()
        .ok_or_else(|| anyhow!("BS_SECRET_TRACKER is not set"))?;
    assert!(
        placeholder.starts_with("{{BS_SECRET:bot.tracker:"),
        "{placeholder}"
    );
    assert!(!request.extra_env.contains_key("BS_SECRET_MISSING"));
    let gateway = request
        .extra_env
        .get("BS_SECRET_GATEWAY")
        .cloned()
        .ok_or_else(|| anyhow!("BS_SECRET_GATEWAY is not set"))?;
    assert!(gateway.starts_with("http://127.0.0.1:") && gateway.ends_with("/https"));
    assert!(request.system_preamble.contains("$BS_SECRET_TRACKER"));
    assert!(!format!("{:?}", request.extra_env).contains(VALUE));
    assert!(!request.system_preamble.contains(VALUE));

    let address = gateway
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or_default()
        .to_owned();
    let base_path = gateway
        .trim_start_matches("http://")
        .trim_start_matches(&address)
        .to_owned();
    let send = |host: &'static str| {
        let address = address.clone();
        let base_path = base_path.clone();
        let placeholder = placeholder.clone();
        async move {
            let mut stream = tokio::net::TcpStream::connect(&address).await?;
            stream
                .write_all(
                    format!(
                        "GET {base_path}/{host}/issues HTTP/1.1\r\nHost: {address}\r\n\
                         Authorization: Bearer {placeholder}\r\nConnection: close\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await?;
            let mut answer = Vec::new();
            let _ = tokio::time::timeout(WAIT, stream.read_to_end(&mut answer)).await?;
            Ok::<String, anyhow::Error>(String::from_utf8_lossy(&answer).into_owned())
        }
    };

    // The allowed host gets the real value; the echo comes back redacted.
    let answer = send("api.tracker.test").await?;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(!answer.contains(VALUE), "{answer}");
    assert!(answer.contains("<REDACTED:bot.tracker>"), "{answer}");
    let auth = tokio::time::timeout(WAIT, auth_rx.recv())
        .await?
        .ok_or_else(|| anyhow!("the upstream saw no request"))?;
    assert_eq!(auth, format!("authorization: Bearer {VALUE}"));

    // Any other host is refused before anything leaves the gateway.
    let answer = send("evil.example.test").await?;
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    assert!(auth_rx.try_recv().is_err());

    env.scheduler.cancel_session(&session).await?;
    Ok(())
}

/// An edit to a trusted `bot.toml` made outside Bot Swarm blocks the next turn, even when no
/// watcher saw it, and moves the Bot to `PendingConfigTrust` (`SEC-S2`).
#[tokio::test]
async fn external_bot_toml_edit_blocks_the_next_turn_and_marks_the_bot_pending() -> Result<()> {
    let runner = streaming_runner();
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let first = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(first.final_state, SessionState::Completed);

    // Edit outside Bot Swarm: a new trigger appears in bot.toml.
    let bot_toml = env.bot_workspace.join("bot.toml");
    let mut text = std::fs::read_to_string(&bot_toml)?;
    text.push_str("\n[[triggers]]\nkind = \"timer\"\ncron = \"* * * * *\"\n");
    std::fs::write(&bot_toml, text)?;

    let mut world_rx = env.world_hub.subscribe();
    let second = env
        .scheduler
        .run_chat_turn(&chat, "again".to_owned())
        .await?;
    assert_eq!(second.final_state, SessionState::Failed);
    assert!(
        second.output_text.contains("not approved yet")
            && second.output_text.contains("changed on disk"),
        "{}",
        second.output_text
    );
    assert_eq!(runner.requests().len(), 1, "the harness must not run again");

    let bot_id = BotId::new(BOT);
    let rec = env
        .db
        .bots()
        .get_bot(None, &bot_id)
        .await?
        .ok_or_else(|| anyhow!("bot record missing"))?;
    assert_eq!(rec.trust_status, StoredTrustStatus::PendingConfigTrust);
    assert!(!env.scheduler.is_bot_registered(None, &bot_id));
    let audit = env
        .db
        .audit()
        .list_audit_logs(None, Some("config_trust.pending"))
        .await?;
    assert!(
        audit
            .iter()
            .any(|a| a.target.ends_with("bot.toml") && a.details["reason"] == "changed_on_disk"),
        "{audit:?}"
    );
    // The World Graph tells the UI that the Bot needs approval.
    let mut pending_in_world = false;
    while let Ok(delta) = world_rx.try_recv() {
        if let WorldDelta::EntityUpserted {
            entity: WorldEntity::Bot(b),
        } = delta
        {
            pending_in_world |= b.id == bot_id && b.state == bs_proto::BotState::PendingConfigTrust;
        }
    }
    assert!(pending_in_world, "no PendingConfigTrust delta for the Bot");
    Ok(())
}

/// A trusted Bot whose `bot.toml` was deleted does not run. Its stored status stays as it was
/// (there is nothing to review), but every turn is blocked until the file is back.
#[tokio::test]
async fn missing_bot_toml_blocks_the_turn() -> Result<()> {
    let runner = streaming_runner();
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    let bot_toml = env.bot_workspace.join("bot.toml");
    let original = std::fs::read(&bot_toml)?;
    std::fs::remove_file(&bot_toml)?;

    let chat = new_chat(&env).await?;
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(result.final_state, SessionState::Failed);
    assert!(
        result.output_text.contains("is missing"),
        "{}",
        result.output_text
    );
    assert!(runner.requests().is_empty());

    // Same bytes back: the Bot runs again.
    std::fs::write(&bot_toml, original)?;
    let result = env.scheduler.run_chat_turn(&chat, "hi".to_owned()).await?;
    assert_eq!(
        result.final_state,
        SessionState::Completed,
        "{}",
        result.output_text
    );
    Ok(())
}

/// A cloud Project in `<home>/projects/<id>/` with `bots` attached and a `workflows/` folder,
/// registered with the scheduler. `trusted` sets the stored trust status.
async fn add_cloud_project(
    env: &Env,
    id: &str,
    bots: Vec<BotId>,
    trusted: bool,
) -> Result<PathBuf> {
    let paths = AppPaths::new(env.tmp.path().join("bshome"));
    let project_id = ProjectId::new(id);
    let project_paths = bs_storage::ProjectPaths::for_cloud(&paths, &project_id)?;
    let manifest = bs_proto::ProjectManifest {
        icon: None,
        project_id: project_id.clone(),
        name: id.to_owned(),
        bots,
        context: Vec::new(),
    };
    project_paths.init_project_workspace(&manifest).await?;
    std::fs::create_dir_all(project_paths.workflows_dir())?;
    ConfigTrustVerifier::trust_file(&env.db, &project_paths.project_toml(), "user").await?;
    env.db
        .projects()
        .upsert_project(&bs_storage::ProjectRecord {
            project_id: project_id.clone(),
            name: id.to_owned(),
            anchor_path: project_paths.config_root().to_string_lossy().into_owned(),
            repo_path: None,
            manifest: manifest.clone(),
            trust_status: if trusted {
                StoredTrustStatus::Trusted
            } else {
                StoredTrustStatus::PendingConfigTrust
            },
            updated_at_ms: 1,
        })
        .await?;
    env.scheduler.register_project(bs_core::RegisteredProject {
        project_id,
        name: id.to_owned(),
        manifest,
        repo_root: None,
        worktrees_base_dir: None,
    });
    Ok(project_paths.config_root().to_path_buf())
}

/// A global Bot attached to a cloud Project reaches that Project's `context/` (read-write),
/// `workflows/` and `project.toml` (read-only) and nothing of another Project. A Project that
/// does not attach the Bot (or whose `project.toml` is not trusted) refuses it.
#[tokio::test]
async fn a_bot_in_a_project_reaches_its_context_and_no_other_project() -> Result<()> {
    let runner = streaming_runner();
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    let bot = BotId::new(BOT);
    let mine = add_cloud_project(&env, "proj_mine", vec![bot.clone()], true).await?;
    let other = add_cloud_project(&env, "proj_other", Vec::new(), true).await?;

    let chat = |project: &str| {
        env.scheduler.start_chat_session(
            Some(ProjectId::new(project)),
            Some(bot.clone()),
            None,
            "Chat".to_owned(),
            Some(TriggerProvenance::UserInteractive),
        )
    };
    let session = chat("proj_mine").await?;
    let result = env
        .scheduler
        .run_chat_turn(&session, "hi".to_owned())
        .await?;
    assert_eq!(
        result.final_state,
        SessionState::Completed,
        "{}",
        result.output_text
    );
    let request = runner.requests().remove(0);
    let canon = bs_sandbox::canonicalize_best_effort;
    let has = |list: &[PathBuf], p: &Path| list.iter().any(|x| canon(x) == canon(p));
    assert!(
        has(&request.extra_writable_paths, &mine.join("context")),
        "context is writable: {:?}",
        request.extra_writable_paths
    );
    assert!(
        has(
            &request.extra_writable_paths,
            &mine.join("project.settings.toml")
        ),
        "the unprotected settings file is writable: {:?}",
        request.extra_writable_paths
    );
    for read_only in [mine.join("workflows"), mine.join("project.toml")] {
        assert!(
            has(&request.extra_readable_paths, &read_only),
            "{read_only:?} readable"
        );
        assert!(
            !request
                .extra_writable_paths
                .iter()
                .any(|w| canon(&read_only).starts_with(canon(w))),
            "{read_only:?} must not be writable"
        );
    }
    let denied = |p: &Path| request.denied_paths.iter().any(|d| canon(p).starts_with(d));
    assert!(!denied(&mine.join("context")), "{:?}", request.denied_paths);
    assert!(
        denied(&other),
        "other Projects stay denied: {:?}",
        request.denied_paths
    );
    assert!(denied(&mine.join("context-cache")));
    assert!(denied(&mine.join("worktrees")));

    // Not attached: refused before a session exists.
    let refused = chat("proj_other").await;
    assert!(
        matches!(refused, Err(bs_core::CoreError::BotNotAttached { .. })),
        "{refused:?}"
    );

    // Attached only in an untrusted project.toml: the turn is blocked.
    add_cloud_project(&env, "proj_pending", vec![bot.clone()], false).await?;
    let pending = chat("proj_pending").await?;
    let result = env
        .scheduler
        .run_chat_turn(&pending, "hi".to_owned())
        .await?;
    assert_eq!(result.final_state, SessionState::Failed);
    assert!(
        result.output_text.contains("not approved"),
        "{}",
        result.output_text
    );
    assert_eq!(runner.requests().len(), 1, "no turn ran outside proj_mine");
    Ok(())
}

/// A cloud-anchored Project whose `local_dir` mount uses `~/...` runs turns with that
/// expanded folder as its workspace root, rather than falling back to the Bot workspace.
#[tokio::test]
async fn a_bot_in_a_cloud_project_with_home_relative_mount_runs_in_the_expanded_folder(
) -> Result<()> {
    let runner = streaming_runner();
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    let bot = BotId::new(BOT);
    let repo = env.tmp.path().join("home/work/demo-app");
    std::fs::create_dir_all(&repo)?;

    let paths = AppPaths::new(env.tmp.path().join("home"));
    let project_id = ProjectId::new("proj_demo");
    let project_paths = bs_storage::ProjectPaths::for_cloud(&paths, &project_id)?;
    let manifest = bs_proto::ProjectManifest {
        icon: None,
        project_id: project_id.clone(),
        name: "Demo".to_owned(),
        bots: vec![bot.clone()],
        context: vec![bs_proto::ContextMountSpec::LocalDir {
            path: PathBuf::from("~/work/demo-app"),
            label: None,
        }],
    };
    project_paths.init_project_workspace(&manifest).await?;
    ConfigTrustVerifier::trust_file(&env.db, &project_paths.project_toml(), "user").await?;
    env.db
        .projects()
        .upsert_project(&bs_storage::ProjectRecord {
            project_id: project_id.clone(),
            name: "Demo".to_owned(),
            anchor_path: project_paths.config_root().to_string_lossy().into_owned(),
            repo_path: None,
            manifest: manifest.clone(),
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: 1,
        })
        .await?;
    env.scheduler.register_project(bs_core::RegisteredProject {
        project_id: project_id.clone(),
        name: "Demo".to_owned(),
        manifest,
        repo_root: None,
        worktrees_base_dir: None,
    });

    let session = env
        .scheduler
        .start_chat_session(
            Some(project_id),
            Some(bot),
            None,
            "Chat".to_owned(),
            Some(TriggerProvenance::UserInteractive),
        )
        .await?;
    let result = env
        .scheduler
        .run_chat_turn(&session, "hi".to_owned())
        .await?;
    assert_eq!(
        result.final_state,
        SessionState::Completed,
        "{}",
        result.output_text
    );
    let request = runner.requests().remove(0);
    assert_eq!(
        bs_sandbox::canonicalize_best_effort(&request.workspace_root),
        bs_sandbox::canonicalize_best_effort(&repo)
    );
    Ok(())
}

/// In a repository-backed Project the session writes in the repository, but never the
/// protected `.bot-swarm/project.toml`; `.bot-swarm/project.settings.toml` stays writable.
#[tokio::test]
async fn a_bot_in_a_repo_project_cannot_write_its_project_toml() -> Result<()> {
    let runner = streaming_runner();
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        ..EnvOptions::default()
    })
    .await?;
    let bot = BotId::new(BOT);
    let repo = env.tmp.path().join("repo");
    let project_id = ProjectId::new("proj_repo");
    let project_paths = bs_storage::ProjectPaths::for_repo(&repo);
    let manifest = bs_proto::ProjectManifest {
        icon: None,
        project_id: project_id.clone(),
        name: "Repo".to_owned(),
        bots: vec![bot.clone()],
        context: Vec::new(),
    };
    project_paths.init_project_workspace(&manifest).await?;
    ConfigTrustVerifier::trust_file(&env.db, &project_paths.project_toml(), "user").await?;
    env.db
        .projects()
        .upsert_project(&bs_storage::ProjectRecord {
            project_id: project_id.clone(),
            name: "Repo".to_owned(),
            anchor_path: project_paths.config_root().to_string_lossy().into_owned(),
            repo_path: Some(repo.to_string_lossy().into_owned()),
            manifest: manifest.clone(),
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: 1,
        })
        .await?;
    env.scheduler.register_project(bs_core::RegisteredProject {
        project_id: project_id.clone(),
        name: "Repo".to_owned(),
        manifest,
        repo_root: Some(repo.clone()),
        worktrees_base_dir: None,
    });

    let session = env
        .scheduler
        .start_chat_session(
            Some(project_id),
            Some(bot),
            None,
            "Chat".to_owned(),
            Some(TriggerProvenance::UserInteractive),
        )
        .await?;
    let result = env
        .scheduler
        .run_chat_turn(&session, "hi".to_owned())
        .await?;
    assert_eq!(
        result.final_state,
        SessionState::Completed,
        "{}",
        result.output_text
    );
    let request = runner.requests().remove(0);
    let canon = bs_sandbox::canonicalize_best_effort;
    let write_denied = |p: &Path| {
        request
            .write_denied_paths
            .iter()
            .any(|d| canon(p).starts_with(canon(d)))
    };
    assert!(
        write_denied(&project_paths.project_toml()),
        "project.toml is read-only: {:?}",
        request.write_denied_paths
    );
    assert!(
        !write_denied(&project_paths.project_settings_toml()),
        "project.settings.toml stays writable: {:?}",
        request.write_denied_paths
    );
    assert!(!write_denied(&repo.join("src")));
    Ok(())
}

/// Stores a PNG as an attachment of `session`, the way the desktop host does.
fn store_png(home: &Path, session: &SessionId, label: &str) -> Result<bs_proto::ChatAttachment> {
    let att = bs_proto::ChatAttachment {
        id: bs_proto::new_attachment_id(),
        label: label.to_owned(),
        mime: "image/png".to_owned(),
        size: 12,
        name: Some("shot.png".to_owned()),
    };
    let dir = AppPaths::new(home).session_attachments_dir(session)?;
    std::fs::create_dir_all(&dir)?;
    std::fs::write(
        dir.join(att.file_name().ok_or_else(|| anyhow!("bad id"))?),
        b"\x89PNG\r\n\x1a\nDATA",
    )?;
    Ok(att)
}

fn echo_runner() -> Arc<ScriptedRunner> {
    ScriptedRunner::new(Box::new(|req, _tx, _cancel| {
        Box::pin(async move {
            Ok(TurnOutcome {
                final_message: format!("echo: {}", req.prompt),
                external_session_id: None,
                tool_calls_executed: 0,
                cancelled: false,
            })
        })
    }))
}

/// A CLI turn gets the user's text unchanged and copies of the attached files in the
/// session's temp folder (which its sandbox can read); the home stays out of reach.
#[tokio::test]
async fn cli_turn_gets_attached_files_in_its_session_temp_folder() -> Result<()> {
    let runner = echo_runner();
    let kernel = bs_sandbox::KernelSandboxRunner::nono_cli("/nonexistent/nono");
    let env = start_env(EnvOptions {
        runner: Some(runner.clone() as Arc<dyn AgentRunner>),
        sandbox: SandboxChoice::Runner(Arc::new(kernel)),
        ..EnvOptions::default()
    })
    .await?;
    let chat = new_chat(&env).await?;
    let home = env.tmp.path().join("bshome");
    let att = store_png(&home, &chat, "image 1")?;
    let done = env
        .scheduler
        .submit_chat_turn_with_attachments(
            &chat,
            "what is [image 1]?".to_owned(),
            vec![att.clone()],
        )
        .await?;
    let result = done.await??;
    assert_eq!(
        result.final_state,
        SessionState::Completed,
        "{}",
        result.output_text
    );
    let req = runner.requests().remove(0);
    assert_eq!(req.prompt, "what is [image 1]?");
    assert_eq!(req.attachments.len(), 1);
    let copy = &req.attachments[0].path;
    let session_tmp = env.tmp.path().join("sess").join(chat.as_str());
    assert_eq!(
        copy,
        &session_tmp
            .join("attachments")
            .join(att.file_name().unwrap_or_default())
    );
    assert_eq!(std::fs::read(copy)?, b"\x89PNG\r\n\x1a\nDATA");
    assert_eq!(req.attachments[0].label, "image 1");
    Ok(())
}

/// An API turn reads the stored file (the host sends it as an image part). The next turn's
/// history has the earlier message with a note instead of the image, and never repeats the
/// current prompt, also when it is only an image.
#[tokio::test]
async fn api_turn_gets_stored_files_and_history_notes_them() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (paths, db, bot_ws) = setup_db(tmp.path(), "api:ollama/test-model").await?;
    let runner = echo_runner();
    let env = start_env_with_db(
        tmp,
        paths.clone(),
        db,
        bot_ws,
        EnvOptions {
            runner: Some(runner.clone() as Arc<dyn AgentRunner>),
            ..EnvOptions::default()
        },
    )
    .await?;
    env.runtime.start(&env.scheduler, None, None).await?;
    let chat = new_chat(&env).await?;
    let first = store_png(paths.home_dir(), &chat, "image 1")?;
    let done = env
        .scheduler
        .submit_chat_turn_with_attachments(&chat, String::new(), vec![first.clone()])
        .await?;
    done.await??;
    let second = store_png(paths.home_dir(), &chat, "image 1")?;
    let done = env
        .scheduler
        .submit_chat_turn_with_attachments(&chat, "and [image 1]?".to_owned(), vec![second.clone()])
        .await?;
    done.await??;

    let requests = runner.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].history.is_empty(), "{:?}", requests[0].history);
    assert_eq!(
        requests[0].attachments[0].path,
        paths
            .session_attachments_dir(&chat)?
            .join(first.file_name().unwrap_or_default())
    );
    let history: Vec<(bs_harnesses::ChatRole, String)> = requests[1]
        .history
        .iter()
        .map(|m| (m.role, m.content.clone()))
        .collect();
    assert_eq!(
        history,
        vec![
            (
                bs_harnesses::ChatRole::User,
                "(Attached to this message: [image 1] (image/png, 12 B). Not shown again.)"
                    .to_owned()
            ),
            (bs_harnesses::ChatRole::Assistant, "echo: ".to_owned()),
        ]
    );
    assert_eq!(requests[1].prompt, "and [image 1]?");
    assert_eq!(requests[1].attachments.len(), 1);
    Ok(())
}

/// After a restart, a chat created before the boot learns it on its first turn only: the
/// build change, and that the previous run did not shut down cleanly. A boot record that is
/// missing or unreadable makes the previous build unknown; it never stops the start.
#[tokio::test]
async fn a_chat_is_told_once_that_bot_swarm_restarted() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    // An API harness: its turns need no kernel sandbox, and it reads the chat history.
    let (paths, db, bot_ws) = setup_db(tmp.path(), "api:ollama/test-model").await?;
    let boot_state = bs_runtime::boot_state::boot_state_path(paths.home_dir());
    let echo = || {
        ScriptedRunner::new(Box::new(|req, _tx, _cancel| {
            // The history must not repeat the message of this turn, notice or not.
            let repeated = req.history.last().is_some_and(|m| {
                m.role == bs_harnesses::ChatRole::User && req.prompt.ends_with(&m.content)
            });
            Box::pin(async move {
                Ok(TurnOutcome {
                    final_message: if repeated {
                        format!("repeated: {}", req.prompt)
                    } else {
                        format!("echo: {}", req.prompt)
                    },
                    external_session_id: None,
                    tool_calls_executed: 0,
                    cancelled: false,
                })
            })
        })) as Arc<dyn AgentRunner>
    };
    // Each start is a new process: a new runtime and scheduler on the same home and database.
    let boot = |build: &'static str| {
        let (paths, db, bot_ws) = (paths.clone(), db.clone(), bot_ws.clone());
        async move {
            let env = start_env_with_db(
                tempfile::tempdir()?,
                paths,
                db,
                bot_ws,
                EnvOptions {
                    runner: Some(echo()),
                    ..EnvOptions::default()
                },
            )
            .await?;
            env.runtime.set_build_id(build);
            env.runtime.start(&env.scheduler, None, None).await?;
            Ok::<_, anyhow::Error>(env)
        }
    };
    let say = |env: &Env, chat: &SessionId, text: &str| {
        let (scheduler, chat, text) = (Arc::clone(&env.scheduler), chat.clone(), text.to_owned());
        async move {
            let result = tokio::time::timeout(WAIT, scheduler.run_chat_turn(&chat, text))
                .await
                .map_err(|_| anyhow!("chat turn timed out"))??;
            assert_eq!(
                result.final_state,
                SessionState::Completed,
                "{}",
                result.output_text
            );
            Ok::<_, anyhow::Error>(result.output_text)
        }
    };

    // First start ever: no boot record yet, and the chat is created after the boot.
    let first = boot("build-1").await?;
    let chat = first
        .scheduler
        .start_chat_session(
            None,
            Some(BotId::new(BOT)),
            None,
            "DM".to_owned(),
            Some(TriggerProvenance::UserInteractive),
        )
        .await?;
    assert_eq!(say(&first, &chat, "one").await?, "echo: one");
    drop(first);
    tokio::time::sleep(Duration::from_millis(5)).await;

    // The app was killed (no clean shutdown) and a new build starts.
    let second = boot("build-2").await?;
    let told = say(&second, &chat, "two").await?;
    assert!(
        told.starts_with(&format!("echo: {}", bs_core::RESTART_NOTICE_MARKER)),
        "{told}"
    );
    assert!(told.contains("build `build-1` → `build-2`"), "{told}");
    assert!(told.contains("did not shut down cleanly"), "{told}");
    assert!(told.ends_with("\n\ntwo"), "{told}");
    assert_eq!(say(&second, &chat, "three").await?, "echo: three");
    drop(second);
    tokio::time::sleep(Duration::from_millis(5)).await;

    // An unreadable boot record: the previous build is unknown.
    std::fs::write(&boot_state, b"{ not json")?;
    let third = boot("build-2").await?;
    let told = say(&third, &chat, "four").await?;
    assert!(told.contains(bs_core::RESTART_NOTICE_MARKER), "{told}");
    assert!(told.contains("the previous build is unknown"), "{told}");
    assert!(!told.contains("did not shut down cleanly"), "{told}");
    let record = bs_runtime::boot_state::read(&boot_state).expect("boot record rewritten");
    assert_eq!(record.build_id.as_deref(), Some("build-2"));
    Ok(())
}
