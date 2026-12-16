//! End-to-end Group Chat routing (`T3.3`): a post that mentions a Bot wakes it through the
//! production runtime (scheduler + harness executor + scripted `AgentRunner`), its answer is
//! posted back to the channel, and the anti-loop guard stops a Bot-to-Bot ping-pong.

use anyhow::{anyhow, Result};
use bs_core::{
    group_session_channel_key, AllowAllV1PolicyGate, GroupChatPost, GroupChatRouter, SenderKind,
    SessionScheduler, WorldHub, DEFAULT_MAX_AUTONOMOUS_TURNS,
};
use bs_harnesses::{
    AgentRunner, BoxFuture, CancellationToken, HarnessEvent, TurnOutcome, TurnRequest,
};
use bs_mcp::{dispatch_tool_call, CallToolParams, CoreMcpBackend};
use bs_proto::{BotId, BotManifest, NodeId, PolicyGate, SessionKind};
use bs_runtime::{providers::SECRET_CLAUDE_OAUTH, SandboxChoice};
use bs_runtime::{AgentRuntime, ProviderAuth, ProviderAuthConfig, RuntimeConfig, RuntimeDeps};
use bs_sandbox::DirectUnsandboxedTestRunner;
use bs_storage::{
    AppPaths, BotRecord, ConfigTrustVerifier, GroupMessageRecord, StorageDb, StoredTrustStatus,
};
use bs_vault::{InMemorySecretStore, SecretScrubber, SecretStore};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

const CHANNEL: &str = "global:general";
const WAIT: Duration = Duration::from_secs(10);
const TEST_TOKEN: &str = "sk-ant-oat01-TESTtoken_0123456789abcdefghijklmnopqrstuv";

type Reply = dyn Fn(&TurnRequest) -> String + Send + Sync;
/// The Core MCP backend and policy gate a scripted turn uses, set once the runtime exists.
type McpSlot = Arc<OnceLock<(Arc<dyn CoreMcpBackend>, Arc<dyn PolicyGate>)>>;

/// Fake [`AgentRunner`]: records every request and answers with `reply(request)`.
struct ScriptedRunner {
    requests: Mutex<Vec<TurnRequest>>,
    reply: Box<Reply>,
    /// Called during the turn (before the answer), for example to call Core MCP tools.
    during_turn: Option<Box<dyn Fn(TurnRequest) -> BoxFuture<'static, ()> + Send + Sync>>,
}

impl ScriptedRunner {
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
        _events_tx: mpsc::Sender<HarnessEvent>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, bs_harnesses::Result<TurnOutcome>> {
        self.requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(req.clone());
        let answer = (self.reply)(&req);
        let during = self.during_turn.as_ref().map(|f| f(req));
        Box::pin(async move {
            if let Some(during) = during {
                during.await;
            }
            Ok(TurnOutcome {
                final_message: answer,
                external_session_id: None,
                tool_calls_executed: 0,
                cancelled: false,
            })
        })
    }
}

struct Env {
    _tmp: tempfile::TempDir,
    db: StorageDb,
    scheduler: Arc<SessionScheduler>,
    router: Arc<GroupChatRouter>,
    runtime: AgentRuntime,
}

async fn add_bot(paths: &AppPaths, db: &StorageDb, slug: &str, role: &str) -> Result<()> {
    let workspace = paths.bots_dir().join(slug);
    std::fs::create_dir_all(&workspace)?;
    let bot_id = BotId::new(format!("bot_{slug}"));
    let manifest = BotManifest {
        id: Some(bot_id.clone()),
        name: slug.to_owned(),
        role: Some(role.to_owned()),
        harness: "cli:claude".to_owned(),
        max_concurrent_sessions: 2,
        triggers: Vec::new(),
        allowed_secrets: Vec::new(),
        cli_mode: None,
        model: None,
        effort: None,
        coordinator: false,
    };
    let bot_toml = workspace.join("bot.toml");
    std::fs::write(&bot_toml, toml::to_string(&manifest)?)?;
    std::fs::write(workspace.join("SOUL.md"), format!("I am {slug}."))?;
    ConfigTrustVerifier::trust_file(db, &bot_toml, "user").await?;
    db.bots()
        .upsert_bot(&BotRecord {
            scope_project_id: None,
            bot_id,
            workspace_path: workspace.to_string_lossy().into_owned(),
            manifest,
            trust_status: StoredTrustStatus::Trusted,
            paused: false,
            updated_at_ms: 1,
        })
        .await?;
    Ok(())
}

async fn start_env(runner: Arc<ScriptedRunner>) -> Result<Env> {
    let tmp = tempfile::tempdir()?;
    let paths = AppPaths::new(tmp.path().join("bshome"));
    paths.ensure_base_dirs().await?;
    let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;
    add_bot(&paths, &db, "alice", "Writer").await?;
    add_bot(&paths, &db, "bob", "Reviewer").await?;

    let node_id = NodeId::new("node_test");
    let world_hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
    world_hub.hydrate_from_storage(&db).await?;
    let policy_gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
    let store = Arc::new(InMemorySecretStore::new());
    store.put_secret(SECRET_CLAUDE_OAUTH, Zeroizing::new(TEST_TOKEN.to_owned()))?;
    let providers = Arc::new(ProviderAuth::new(
        ProviderAuthConfig::new(paths.home_dir(), Vec::new()),
        store as Arc<dyn SecretStore>,
    ));
    let config = RuntimeConfig {
        bot_swarm_home: paths.home_dir().to_path_buf(),
        user_home: Some(tmp.path().join("home")),
        mcp_socket_path: None,
        bot_swarm_bin: PathBuf::from("/bin/echo"),
        search_path: Vec::new(),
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
            scrubber: Arc::new(|| Arc::new(SecretScrubber::empty())),
            sandbox: SandboxChoice::Runner(Arc::new(DirectUnsandboxedTestRunner::new_for_tests())),
            api: None,
            runner_override: Some(runner as Arc<dyn AgentRunner>),
            providers: Some(providers),
        },
    );
    let scheduler = Arc::new(SessionScheduler::new(
        node_id.clone(),
        db.clone(),
        Arc::clone(&world_hub),
        Arc::clone(&policy_gate),
        runtime.executor(),
        Arc::new(bs_sandbox::WorktreeManager::new()),
    ));
    // Same order as the apps: register Bots, then start the runtime with the router.
    for bot in db.bots().list_all_bots().await? {
        scheduler.register_bot(
            bot.scope_project_id,
            bot.bot_id,
            bot.manifest,
            Some(PathBuf::from(bot.workspace_path)),
        );
    }
    let router = Arc::new(GroupChatRouter::new(
        node_id,
        db.clone(),
        world_hub,
        policy_gate,
    ));
    runtime
        .start(&scheduler, Some(Arc::clone(&router)), None)
        .await?;
    Ok(Env {
        _tmp: tmp,
        db,
        scheduler,
        router,
        runtime,
    })
}

fn user_post(body: &str) -> GroupChatPost {
    GroupChatPost {
        channel_id: CHANNEL.to_owned(),
        project_id: None,
        sender_kind: SenderKind::User,
        sender_id: "user".to_owned(),
        body: body.to_owned(),
        reply_to_msg_id: None,
    }
}

async fn messages(db: &StorageDb) -> Result<Vec<GroupMessageRecord>> {
    Ok(db
        .group_chat()
        .list_group_messages_since_hlc(CHANNEL, None, None)
        .await?)
}

/// Waits until the channel holds at least `count` messages.
async fn wait_for_messages(db: &StorageDb, count: usize) -> Result<Vec<GroupMessageRecord>> {
    tokio::time::timeout(WAIT, async {
        loop {
            let msgs = messages(db).await?;
            if msgs.len() >= count {
                return Ok::<_, anyhow::Error>(msgs);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| anyhow!("timed out waiting for {count} channel messages"))?
}

fn bot_of(req: &TurnRequest) -> String {
    req.principal
        .bot_id
        .as_ref()
        .map(|b| b.to_string())
        .unwrap_or_default()
}

#[tokio::test]
async fn mention_wakes_bot_reply_lands_in_channel_and_guard_stops_ping_pong() -> Result<()> {
    // Each Bot answers by mentioning the other one: an endless ping-pong without the guard.
    let runner = Arc::new(ScriptedRunner {
        requests: Mutex::new(Vec::new()),
        reply: Box::new(|req| match bot_of(req).as_str() {
            "bot_bob" => "Looks good. @alice over to you".to_owned(),
            _ => "Thanks @bob, next round".to_owned(),
        }),
        during_turn: None,
    });
    let env = start_env(Arc::clone(&runner)).await?;

    // Registered Bots are channel participants without any explicit registration.
    let participants: Vec<String> = env
        .router
        .participants(None)
        .into_iter()
        .map(|p| p.slug)
        .collect();
    assert_eq!(participants, vec!["alice", "bob"]);

    let outcome = env
        .router
        .post_message(user_post("@bob please review the draft"))
        .await?;
    assert_eq!(outcome.woken_bots, vec![BotId::new("bot_bob")]);
    assert_eq!(outcome.woken_sessions.len(), 1);

    // 1 user message + 6 Bot turns, then the guard pauses the channel.
    let max = DEFAULT_MAX_AUTONOMOUS_TURNS as usize;
    let msgs = wait_for_messages(&env.db, 1 + max).await?;
    // Give a runaway loop time to show itself.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let msgs_after = messages(&env.db).await?;
    assert_eq!(msgs_after.len(), 1 + max, "{msgs_after:#?}");
    assert!(env.router.is_channel_paused(CHANNEL));
    assert_eq!(runner.requests().len(), max);

    // Bob's answer lands in the channel as Bob's message, replying to the user's post.
    let first_reply = &msgs[1];
    assert_eq!(first_reply.sender_kind, "bot");
    assert_eq!(first_reply.sender_id, "bot_bob");
    assert_eq!(first_reply.body, "Looks good. @alice over to you");
    assert_eq!(
        first_reply.reply_to_msg_id.as_deref(),
        Some(outcome.message.msg_id.as_str())
    );
    let senders: Vec<&str> = msgs[1..].iter().map(|m| m.sender_id.as_str()).collect();
    assert_eq!(
        senders,
        vec![
            "bot_bob",
            "bot_alice",
            "bot_bob",
            "bot_alice",
            "bot_bob",
            "bot_alice"
        ]
    );

    // Bob's first turn got the channel context as its prompt and the PromptBuilder preamble.
    let first = &runner.requests()[0];
    assert_eq!(bot_of(first), "bot_bob");
    assert!(first.prompt.contains("@bob please review the draft"));
    assert!(first.prompt.contains(CHANNEL));
    assert!(first.system_preamble.contains("I am bob."));
    assert!(first.system_preamble.contains("## Sibling Bots in Scope"));
    assert!(first.system_preamble.contains("`@alice`"));
    assert!(first.system_preamble.contains("node_test"));

    // Each Bot keeps one chat session per channel across turns.
    for bot in ["bot_alice", "bot_bob"] {
        let bot_id = BotId::new(bot);
        let key = group_session_channel_key(CHANNEL, &bot_id);
        let sessions: Vec<_> = env
            .db
            .sessions()
            .list_sessions(None, Some(&bot_id))
            .await?
            .into_iter()
            .filter(|s| s.kind == SessionKind::Chat && s.channel_key.as_deref() == Some(&key))
            .collect();
        assert_eq!(sessions.len(), 1, "{bot}: {sessions:#?}");
    }

    // A user reply resets the guard and wakes the mentioned Bot again.
    let resumed = env
        .router
        .post_message(user_post("@alice stop here"))
        .await?;
    assert!(!env.router.is_channel_paused(CHANNEL));
    assert_eq!(resumed.woken_bots, vec![BotId::new("bot_alice")]);
    wait_for_messages(&env.db, 1 + max + 2).await?;
    assert!(runner.requests().len() > max);

    // An unregistered Bot is no longer a participant and is not woken.
    assert!(env.scheduler.unregister_bot(None, &BotId::new("bot_alice")));
    let participants: Vec<String> = env
        .router
        .participants(None)
        .into_iter()
        .map(|p| p.slug)
        .collect();
    assert_eq!(participants, vec!["bob"]);
    drop(env.runtime);
    Ok(())
}

#[tokio::test]
async fn bot_that_posts_or_declines_itself_gets_no_duplicate_reply() -> Result<()> {
    let backend: McpSlot = Arc::new(OnceLock::new());
    let backend_in_turn = Arc::clone(&backend);
    let runner = Arc::new(ScriptedRunner {
        requests: Mutex::new(Vec::new()),
        reply: Box::new(|req| match bot_of(req).as_str() {
            // Bob posts through the MCP tool during the turn; the final text must not post again.
            "bot_bob" => "I posted through the tool already".to_owned(),
            // Alice declines to answer.
            _ => "NO_REPLY".to_owned(),
        }),
        during_turn: Some(Box::new(move |req| {
            let backend = Arc::clone(&backend_in_turn);
            Box::pin(async move {
                if bot_of(&req) != "bot_bob" {
                    return;
                }
                let Some((backend, policy)) = backend.get() else {
                    return;
                };
                let res = dispatch_tool_call(
                    backend.as_ref(),
                    policy.as_ref(),
                    &req.principal,
                    CallToolParams {
                        name: "group_chat.post".to_owned(),
                        arguments: serde_json::json!({
                            "channel_id": CHANNEL,
                            "body": "Reviewed via tool"
                        }),
                        meta: None,
                    },
                )
                .await;
                assert!(res.is_ok_and(|r| !r.is_error));
            })
        })),
    });
    let env = start_env(Arc::clone(&runner)).await?;
    let policy: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(env.db.clone()));
    let _ = backend.set((env.runtime.mcp_backend(), policy));

    env.router
        .post_message(user_post("@bob and @alice, any comments?"))
        .await?;
    tokio::time::timeout(WAIT, async {
        while runner.requests().len() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| anyhow!("woken bots did not run"))?;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let msgs = messages(&env.db).await?;
    let bodies: Vec<&str> = msgs.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(
        bodies,
        vec!["@bob and @alice, any comments?", "Reviewed via tool"],
        "{msgs:#?}"
    );
    Ok(())
}
